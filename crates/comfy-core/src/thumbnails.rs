//! Bounded, prioritized, single-flight thumbnail pipeline with SIMD resize and JPEG DCT scaling.

use std::collections::{HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{BufWriter, Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fast_image_resize::images::Image as FirImage;
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, RgbImage, RgbaImage};
use rayon::prelude::*;

use crate::paths::normalize_path;

static PART_SEQ: AtomicU64 = AtomicU64::new(0);
const STALE_PART_MAX_AGE: Duration = Duration::from_secs(60);
const RECENT_WRITE_GRACE: Duration = Duration::from_secs(2);
const JPEG_QUALITY: u8 = 85;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ThumbPriority {
    Prefetch = 0,
    Visible = 1,
    Main = 2,
}

#[derive(Default)]
struct CancelInner {
    flag: AtomicBool,
    waiters: Mutex<Vec<Weak<Condvar>>>,
}

/// Cooperative cancellation token shared across Tauri and GPUI callers.
#[derive(Clone, Default)]
pub struct ThumbCancelToken(Arc<CancelInner>);

impl ThumbCancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.flag.store(true, Ordering::Release);
        let waiters = {
            let mut guard = self.0.waiters.lock().unwrap();
            std::mem::take(&mut *guard)
        };
        for w in waiters {
            if let Some(cv) = w.upgrade() {
                cv.notify_all();
            }
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.flag.load(Ordering::Acquire)
    }

    fn register_waiter(&self, cv: &Arc<Condvar>) {
        let mut waiters = self.0.waiters.lock().unwrap();
        if self.is_cancelled() {
            return;
        }
        let mut already_registered = false;
        waiters.retain(|w| match w.upgrade() {
            Some(strong) => {
                if Arc::ptr_eq(&strong, cv) {
                    already_registered = true;
                }
                true
            }
            None => false,
        });
        if !already_registered {
            waiters.push(Arc::downgrade(cv));
        }
    }
}

#[derive(Clone, Debug)]
pub struct ThumbConfig {
    pub cache_dir: PathBuf,
    pub max_cache_bytes: u64,
    pub max_concurrent_decodes: usize,
}

impl Default for ThumbConfig {
    fn default() -> Self {
        Self {
            cache_dir: default_cache_dir(),
            max_cache_bytes: 1024 * 1024 * 1024, // 1 GiB
            max_concurrent_decodes: max_decodes(),
        }
    }
}

/// Decoded RGBA thumbnail payload for GPUI zero-copy `RenderImage` upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaThumbnail {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub cache_path: Option<PathBuf>,
}

pub fn max_decodes() -> usize {
    thread::available_parallelism()
        .map(|n| n.get() / 2)
        .unwrap_or(2)
        .clamp(2, 4)
}

pub fn default_cache_dir() -> PathBuf {
    let dir = std::env::temp_dir().join("comfyview_v4_cache");
    if !dir.exists() {
        let _ = fs::create_dir_all(&dir);
    }
    dir
}

/// Deterministic 64-bit FNV-1a hash (stable across Rust releases).
fn fnv1a_64(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for part in parts {
        for &b in *part {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        // Domain separator between fields.
        h ^= 0xff;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn local_cache_hash(
    norm_path: &str,
    file_size: u64,
    mtime: SystemTime,
    target_size: u32,
) -> u64 {
    let dur = mtime.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = dur.as_secs();
    let nanos = dur.subsec_nanos();
    fnv1a_64(&[
        b"local",
        norm_path.as_bytes(),
        &file_size.to_le_bytes(),
        &secs.to_le_bytes(),
        &nanos.to_le_bytes(),
        &target_size.to_le_bytes(),
    ])
}

pub fn remote_cache_path_in(
    cache_dir: &Path,
    path: &str,
    target_size: u32,
    file_size: u64,
    mtime_secs: u64,
) -> PathBuf {
    let norm = normalize_path(path);
    let hash = fnv1a_64(&[
        b"nas",
        norm.as_bytes(),
        &file_size.to_le_bytes(),
        &mtime_secs.to_le_bytes(),
        &target_size.to_le_bytes(),
    ]);
    cache_dir.join(format!("{:016x}.jpg", hash))
}

pub fn remote_cache_path(path: &str, target_size: u32, file_size: u64, mtime_secs: u64) -> PathBuf {
    remote_cache_path_in(
        shared_scheduler().cache_dir(),
        path,
        target_size,
        file_size,
        mtime_secs,
    )
}

fn unique_part_path(cache_dir: &Path, stem: &str) -> PathBuf {
    let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
    cache_dir.join(format!("{}.{}.{}.part", stem, std::process::id(), seq))
}

fn sweep_stale_parts(cache_dir: &Path, max_age: Duration) {
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("part") {
            continue;
        }
        let stale = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| now.duration_since(t).ok())
            .map(|age| age >= max_age)
            .unwrap_or(true);
        if stale {
            let _ = fs::remove_file(path);
        }
    }
}

struct LruEntry {
    size: u64,
    seq: u64,
}

struct DiskLru {
    cache_dir: PathBuf,
    max_bytes: u64,
    entries: HashMap<String, LruEntry>,
    total_bytes: u64,
    next_seq: u64,
    pins: HashMap<String, usize>,
    recent_writes: HashMap<String, Instant>,
}

impl DiskLru {
    fn scan(cache_dir: &Path, max_bytes: u64) -> Self {
        let _ = fs::create_dir_all(cache_dir);
        let mut disk_items: Vec<(String, u64, SystemTime)> = Vec::new();
        if let Ok(read_dir) = fs::read_dir(cache_dir) {
            for entry in read_dir.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("jpg") {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) else {
                    continue;
                };
                let modified = meta.modified().unwrap_or(UNIX_EPOCH);
                disk_items.push((name, meta.len(), modified));
            }
        }
        disk_items.sort_by_key(|item| item.2);

        let mut entries = HashMap::with_capacity(disk_items.len());
        let mut total_bytes = 0u64;
        let mut next_seq = 1u64;
        for (name, size, _) in disk_items {
            total_bytes = total_bytes.saturating_add(size);
            entries.insert(
                name,
                LruEntry {
                    size,
                    seq: next_seq,
                },
            );
            next_seq += 1;
        }

        let mut lru = Self {
            cache_dir: cache_dir.to_path_buf(),
            max_bytes,
            entries,
            total_bytes,
            next_seq,
            pins: HashMap::new(),
            recent_writes: HashMap::new(),
        };
        lru.evict_if_needed(None);
        lru
    }

    fn pin(&mut self, filename: &str) {
        *self.pins.entry(filename.to_string()).or_insert(0) += 1;
    }

    fn unpin(&mut self, filename: &str) {
        if let Some(count) = self.pins.get_mut(filename) {
            if *count <= 1 {
                self.pins.remove(filename);
            } else {
                *count -= 1;
            }
        }
    }

    fn touch(&mut self, filename: &str, size_hint: Option<u64>) {
        let seq = self.next_seq;
        self.next_seq += 1;
        if let Some(entry) = self.entries.get_mut(filename) {
            entry.seq = seq;
        } else if let Some(size) = size_hint {
            self.total_bytes = self.total_bytes.saturating_add(size);
            self.entries
                .insert(filename.to_string(), LruEntry { size, seq });
        }
    }

    fn record_write(&mut self, filename: &str, size: u64) {
        let seq = self.next_seq;
        self.next_seq += 1;
        if let Some(prev) = self
            .entries
            .insert(filename.to_string(), LruEntry { size, seq })
        {
            self.total_bytes = self.total_bytes.saturating_sub(prev.size);
        }
        self.total_bytes = self.total_bytes.saturating_add(size);
        self.recent_writes
            .insert(filename.to_string(), Instant::now());
        self.evict_if_needed(Some(filename));
    }

    fn evict_if_needed(&mut self, protect: Option<&str>) {
        if self.max_bytes == 0 || self.total_bytes <= self.max_bytes {
            return;
        }
        let now = Instant::now();
        self.recent_writes
            .retain(|_, ts| now.saturating_duration_since(*ts) < RECENT_WRITE_GRACE);

        let target = (self.max_bytes.saturating_mul(85)) / 100;

        // Pass 1: evict oldest unpinned entries outside the recent-write grace window.
        let mut candidates: Vec<(u64, String, u64)> = self
            .entries
            .iter()
            .filter(|(name, _)| {
                protect != Some(name.as_str())
                    && !self.pins.contains_key(name.as_str())
                    && !self.recent_writes.contains_key(name.as_str())
            })
            .map(|(name, e)| (e.seq, name.clone(), e.size))
            .collect();
        candidates.sort_by_key(|c| c.0);

        for (_, name, size) in candidates {
            if self.total_bytes <= target {
                break;
            }
            let path = self.cache_dir.join(&name);
            let _ = fs::remove_file(&path);
            self.entries.remove(&name);
            self.recent_writes.remove(&name);
            self.total_bytes = self.total_bytes.saturating_sub(size);
        }

        // Pass 2: if a <2s write burst still keeps total_bytes > max_bytes, enforce the
        // hard cap by evicting oldest unpinned entries (excluding `protect`) down to 85%.
        if self.total_bytes > self.max_bytes {
            let mut burst_candidates: Vec<(u64, String, u64)> = self
                .entries
                .iter()
                .filter(|(name, _)| {
                    protect != Some(name.as_str()) && !self.pins.contains_key(name.as_str())
                })
                .map(|(name, e)| (e.seq, name.clone(), e.size))
                .collect();
            burst_candidates.sort_by_key(|c| c.0);

            for (_, name, size) in burst_candidates {
                if self.total_bytes <= target {
                    break;
                }
                let path = self.cache_dir.join(&name);
                let _ = fs::remove_file(&path);
                self.entries.remove(&name);
                self.recent_writes.remove(&name);
                self.total_bytes = self.total_bytes.saturating_sub(size);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct JobKey {
    hash: u64,
    want_rgba: bool,
}

#[derive(Clone)]
enum JobOutput {
    File(PathBuf),
    Rgba(RgbaThumbnail),
}

struct InFlightJob {
    key: JobKey,
    src_path: PathBuf,
    cache_path: PathBuf,
    target_size: u32,
    priority: Mutex<ThumbPriority>,
    tokens: Mutex<Vec<ThumbCancelToken>>,
    done: (Mutex<Option<Result<JobOutput, String>>>, Arc<Condvar>),
}

impl InFlightJob {
    fn current_priority(&self) -> ThumbPriority {
        *self.priority.lock().unwrap()
    }

    fn upgrade_priority(&self, p: ThumbPriority) {
        let mut guard = self.priority.lock().unwrap();
        if p > *guard {
            *guard = p;
        }
    }

    fn add_token(&self, token: ThumbCancelToken) {
        self.tokens.lock().unwrap().push(token);
    }

    fn all_cancelled(&self) -> bool {
        let guard = self.tokens.lock().unwrap();
        !guard.is_empty() && guard.iter().all(|t| t.is_cancelled())
    }

    fn finish(&self, res: Result<JobOutput, String>) {
        let mut guard = self.done.0.lock().unwrap();
        *guard = Some(res);
        self.done.1.notify_all();
    }
}

struct QueueState {
    shutdown: bool,
    queued: VecDeque<Arc<InFlightJob>>,
    in_flight: HashMap<JobKey, Arc<InFlightJob>>,
}

struct SchedulerInner {
    config: ThumbConfig,
    lru: Mutex<DiskLru>,
    queue: Mutex<QueueState>,
    queue_cv: Condvar,
    decode_count: AtomicU64,
}

/// Unified priority thumbnail scheduler shared by Phase 1 Tauri, mobile server, and Phase 2 GPUI.
pub struct ThumbScheduler {
    inner: Arc<SchedulerInner>,
    workers: Mutex<Vec<JoinHandle<()>>>,
}

impl ThumbScheduler {
    pub fn new(config: ThumbConfig) -> Self {
        let _ = fs::create_dir_all(&config.cache_dir);
        sweep_stale_parts(&config.cache_dir, STALE_PART_MAX_AGE);
        let lru = DiskLru::scan(&config.cache_dir, config.max_cache_bytes);
        let worker_count = config.max_concurrent_decodes.max(1);

        let inner = Arc::new(SchedulerInner {
            config,
            lru: Mutex::new(lru),
            queue: Mutex::new(QueueState {
                shutdown: false,
                queued: VecDeque::new(),
                in_flight: HashMap::new(),
            }),
            queue_cv: Condvar::new(),
            decode_count: AtomicU64::new(0),
        });

        let mut workers = Vec::with_capacity(worker_count);
        for idx in 0..worker_count {
            let shared = Arc::clone(&inner);
            let handle = thread::Builder::new()
                .name(format!("comfy-thumb-{idx}"))
                .spawn(move || worker_loop(shared))
                .expect("spawn thumbnail worker");
            workers.push(handle);
        }

        Self {
            inner,
            workers: Mutex::new(workers),
        }
    }

    pub fn cache_dir(&self) -> &Path {
        &self.inner.config.cache_dir
    }

    /// Number of full decode+resize jobs executed by this scheduler (diagnostic / test metric).
    pub fn decoded_count(&self) -> u64 {
        self.inner.decode_count.load(Ordering::Relaxed)
    }

    /// Current `(entry_count, total_bytes)` tracked in the bounded disk LRU.
    pub fn cache_stats(&self) -> (usize, u64) {
        let guard = self.inner.lru.lock().unwrap();
        (guard.entries.len(), guard.total_bytes)
    }

    /// Pin an entry name (e.g. `"abcd.jpg"`) so LRU eviction cannot delete it while held.
    pub fn pin_cache_file(&self, path: &Path) {
        if let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) {
            self.inner.lru.lock().unwrap().pin(&name);
        }
    }

    pub fn unpin_cache_file(&self, path: &Path) {
        if let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) {
            self.inner.lru.lock().unwrap().unpin(&name);
        }
    }

    /// Cancel all queued (not-yet-started) jobs strictly below `min_priority`.
    pub fn cancel_below(&self, min_priority: ThumbPriority) {
        let mut q = self.inner.queue.lock().unwrap();
        let mut kept = VecDeque::with_capacity(q.queued.len());
        let mut cancelled_jobs = Vec::new();
        while let Some(job) = q.queued.pop_front() {
            if job.current_priority() < min_priority {
                q.in_flight.remove(&job.key);
                cancelled_jobs.push(job);
            } else {
                kept.push_back(job);
            }
        }
        q.queued = kept;
        drop(q);

        for job in cancelled_jobs {
            let tokens = job.tokens.lock().unwrap().clone();
            for t in tokens {
                t.cancel();
            }
            job.finish(Err("Cancelled".to_string()));
        }
    }

    /// Store pre-encoded JPEG bytes (e.g. from NAS server) atomically into the bounded LRU cache.
    pub fn store_remote_bytes(&self, cache_path: &Path, bytes: &[u8]) -> Result<(), String> {
        let parent = cache_path.parent().unwrap_or(&self.inner.config.cache_dir);
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let filename = cache_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "remote.jpg".to_string());
        let stem = cache_path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "remote".to_string());

        {
            self.inner.lru.lock().unwrap().pin(&filename);
        }

        let partial = unique_part_path(parent, &stem);
        let write_res = (|| -> Result<(), String> {
            let mut file = File::create(&partial).map_err(|e| e.to_string())?;
            file.write_all(bytes).map_err(|e| e.to_string())?;
            file.flush().map_err(|e| e.to_string())?;
            drop(file);
            fs::rename(&partial, cache_path).map_err(|e| e.to_string())?;
            Ok(())
        })();

        let mut lru = self.inner.lru.lock().unwrap();
        lru.unpin(&filename);
        if write_res.is_ok() {
            lru.record_write(&filename, bytes.len() as u64);
        } else {
            let _ = fs::remove_file(&partial);
        }
        write_res
    }

    /// Cached JPEG thumbnail path for `path` at `target_size` (for Phase 1 Tauri / mobile feed).
    pub fn request_file(
        &self,
        path: &str,
        target_size: u32,
        priority: ThumbPriority,
        cancel: Option<&ThumbCancelToken>,
    ) -> Result<PathBuf, String> {
        if cancel.is_some_and(|c| c.is_cancelled()) {
            return Err("Cancelled".to_string());
        }
        let target_size = target_size.max(1);
        let p = Path::new(path);
        let meta = fs::metadata(p).map_err(|_| "File not found".to_string())?;
        let f_size = meta.len();
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        let norm = normalize_path(path);
        let hash = local_cache_hash(&norm, f_size, mtime, target_size);
        let filename = format!("{:016x}.jpg", hash);
        let cache_path = self.inner.config.cache_dir.join(&filename);

        if cache_path.exists() {
            let size_hint = fs::metadata(&cache_path).map(|m| m.len()).ok();
            self.inner.lru.lock().unwrap().touch(&filename, size_hint);
            return Ok(cache_path);
        }

        match self.submit_and_wait(
            JobKey {
                hash,
                want_rgba: false,
            },
            p.to_path_buf(),
            cache_path,
            target_size,
            priority,
            cancel,
        )? {
            JobOutput::File(out) => Ok(out),
            JobOutput::Rgba(_) => Err("Unexpected thumbnail output variant".to_string()),
        }
    }

    /// Decoded & SIMD-resized RGBA thumbnail buffer for Phase 2 GPUI zero-copy `RenderImage`.
    pub fn request_rgba(
        &self,
        path: &str,
        target_size: u32,
        priority: ThumbPriority,
        cancel: Option<&ThumbCancelToken>,
    ) -> Result<RgbaThumbnail, String> {
        if cancel.is_some_and(|c| c.is_cancelled()) {
            return Err("Cancelled".to_string());
        }
        let target_size = target_size.max(1);
        let p = Path::new(path);
        let meta = fs::metadata(p).map_err(|_| "File not found".to_string())?;
        let f_size = meta.len();
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        let norm = normalize_path(path);
        let hash = local_cache_hash(&norm, f_size, mtime, target_size);
        let filename = format!("{:016x}.jpg", hash);
        let cache_path = self.inner.config.cache_dir.join(&filename);

        if cache_path.exists() {
            if let Ok(img) = image::open(&cache_path) {
                let rgba = img.to_rgba8();
                let (width, height) = rgba.dimensions();
                let size_hint = fs::metadata(&cache_path).map(|m| m.len()).ok();
                self.inner.lru.lock().unwrap().touch(&filename, size_hint);
                return Ok(RgbaThumbnail {
                    width,
                    height,
                    pixels: rgba.into_raw(),
                    cache_path: Some(cache_path),
                });
            }
        }

        match self.submit_and_wait(
            JobKey {
                hash,
                want_rgba: true,
            },
            p.to_path_buf(),
            cache_path,
            target_size,
            priority,
            cancel,
        )? {
            JobOutput::Rgba(rgba) => Ok(rgba),
            JobOutput::File(_) => Err("Unexpected thumbnail output variant".to_string()),
        }
    }

    fn submit_and_wait(
        &self,
        key: JobKey,
        src_path: PathBuf,
        cache_path: PathBuf,
        target_size: u32,
        priority: ThumbPriority,
        cancel: Option<&ThumbCancelToken>,
    ) -> Result<JobOutput, String> {
        let token = cancel.cloned().unwrap_or_default();

        let job = {
            let mut q = self.inner.queue.lock().unwrap();
            if q.shutdown {
                return Err("Thumbnail scheduler shutting down".to_string());
            }
            if let Some(existing) = q.in_flight.get(&key) {
                existing.upgrade_priority(priority);
                existing.add_token(token.clone());
                Arc::clone(existing)
            } else {
                let job = Arc::new(InFlightJob {
                    key,
                    src_path,
                    cache_path,
                    target_size,
                    priority: Mutex::new(priority),
                    tokens: Mutex::new(vec![token.clone()]),
                    done: (Mutex::new(None), Arc::new(Condvar::new())),
                });
                q.in_flight.insert(key, Arc::clone(&job));
                q.queued.push_back(Arc::clone(&job));
                Arc::clone(&job)
            }
        };
        self.inner.queue_cv.notify_all();

        token.register_waiter(&job.done.1);
        let mut guard = job.done.0.lock().unwrap();
        loop {
            if let Some(res) = guard.as_ref() {
                return res.clone();
            }
            if token.is_cancelled() {
                drop(guard);
                self.inner.queue_cv.notify_all();
                return Err("Cancelled".to_string());
            }
            guard = job.done.1.wait(guard).unwrap();
        }
    }
}

impl Drop for ThumbScheduler {
    fn drop(&mut self) {
        {
            let mut q = self.inner.queue.lock().unwrap();
            q.shutdown = true;
            while let Some(job) = q.queued.pop_front() {
                q.in_flight.remove(&job.key);
                job.finish(Err("Thumbnail scheduler shutting down".to_string()));
            }
        }
        self.inner.queue_cv.notify_all();
        let mut workers = self.workers.lock().unwrap();
        for handle in workers.drain(..) {
            let _ = handle.join();
        }
    }
}

fn pop_highest_priority_job(q: &mut QueueState) -> Option<Arc<InFlightJob>> {
    loop {
        if q.queued.is_empty() {
            return None;
        }
        let mut best_idx = 0usize;
        let mut best_prio = q.queued[0].current_priority();
        for (idx, job) in q.queued.iter().enumerate().skip(1) {
            let p = job.current_priority();
            if p > best_prio {
                best_prio = p;
                best_idx = idx;
                if p == ThumbPriority::Main {
                    break;
                }
            }
        }
        let job = q.queued.remove(best_idx)?;
        if job.all_cancelled() {
            q.in_flight.remove(&job.key);
            job.finish(Err("Cancelled".to_string()));
            continue;
        }
        return Some(job);
    }
}

fn worker_loop(inner: Arc<SchedulerInner>) {
    let mut resizer = Resizer::new();
    loop {
        let job = {
            let mut q = inner.queue.lock().unwrap();
            loop {
                if q.shutdown {
                    return;
                }
                if let Some(job) = pop_highest_priority_job(&mut q) {
                    break job;
                }
                q = inner.queue_cv.wait(q).unwrap();
            }
        };

        let result = process_job(&inner, &mut resizer, &job);

        {
            let mut q = inner.queue.lock().unwrap();
            q.in_flight.remove(&job.key);
        }
        job.finish(result);
    }
}

fn process_job(
    inner: &SchedulerInner,
    resizer: &mut Resizer,
    job: &InFlightJob,
) -> Result<JobOutput, String> {
    if job.all_cancelled() {
        return Err("Cancelled".to_string());
    }

    let filename = job
        .cache_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| format!("{:016x}.jpg", job.key.hash));

    if !job.key.want_rgba && job.cache_path.exists() {
        let size_hint = fs::metadata(&job.cache_path).map(|m| m.len()).ok();
        inner.lru.lock().unwrap().touch(&filename, size_hint);
        return Ok(JobOutput::File(job.cache_path.clone()));
    }

    let bytes = fs::read(&job.src_path).map_err(|e| e.to_string())?;
    if job.all_cancelled() {
        return Err("Cancelled".to_string());
    }

    inner.decode_count.fetch_add(1, Ordering::Relaxed);
    let src_img = decode_for_thumbnail(&bytes, job.target_size)?;
    drop(bytes);

    if job.all_cancelled() {
        return Err("Cancelled".to_string());
    }

    let (src_w, src_h) = (src_img.width(), src_img.height());
    let (dst_w, dst_h) = fit_dimensions(src_w, src_h, job.target_size);

    if job.key.want_rgba {
        let rgba = resize_to_rgba(resizer, src_img, dst_w, dst_h)?;
        return Ok(JobOutput::Rgba(RgbaThumbnail {
            width: dst_w,
            height: dst_h,
            pixels: rgba,
            cache_path: None,
        }));
    }

    let rgb = resize_to_rgb(resizer, src_img, dst_w, dst_h)?;
    if job.all_cancelled() {
        return Err("Cancelled".to_string());
    }

    let cache_dir = job.cache_path.parent().unwrap_or(&inner.config.cache_dir);
    let _ = fs::create_dir_all(cache_dir);

    {
        inner.lru.lock().unwrap().pin(&filename);
    }

    let stem = format!("{:016x}", job.key.hash);
    let partial = unique_part_path(cache_dir, &stem);
    let write_res = (|| -> Result<u64, String> {
        let file = File::create(&partial).map_err(|e| e.to_string())?;
        let mut writer = BufWriter::new(file);
        let mut enc = JpegEncoder::new_with_quality(&mut writer, JPEG_QUALITY);
        enc.encode(&rgb, dst_w, dst_h, image::ExtendedColorType::Rgb8)
            .map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())?;
        drop(writer);
        let len = fs::metadata(&partial).map(|m| m.len()).unwrap_or(0);
        fs::rename(&partial, &job.cache_path).map_err(|e| e.to_string())?;
        Ok(len)
    })();

    let mut lru = inner.lru.lock().unwrap();
    lru.unpin(&filename);
    match write_res {
        Ok(len) => {
            lru.record_write(&filename, len);
            Ok(JobOutput::File(job.cache_path.clone()))
        }
        Err(e) => {
            drop(lru);
            let _ = fs::remove_file(&partial);
            Err(e)
        }
    }
}

/// Compute aspect-preserving thumbnail dimensions (never upscaling smaller images).
pub fn fit_dimensions(src_w: u32, src_h: u32, target_size: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 {
        return (1, 1);
    }
    if src_w <= target_size && src_h <= target_size {
        return (src_w, src_h);
    }
    let ratio = (target_size as f64 / src_w as f64).min(target_size as f64 / src_h as f64);
    let dst_w = ((src_w as f64 * ratio).round() as u32).max(1);
    let dst_h = ((src_h as f64 * ratio).round() as u32).max(1);
    (dst_w, dst_h)
}

/// Decode image bytes, using `jpeg-decoder` DCT 1/2, 1/4, 1/8 downscaling for large JPEGs.
fn decode_for_thumbnail(bytes: &[u8], target_size: u32) -> Result<DynamicImage, String> {
    crate::metadata::validate_image_container_bytes(bytes)?;
    if bytes.starts_with(&[0xFF, 0xD8]) {
        if let Some(img) = try_decode_jpeg_scaled(bytes, target_size) {
            return Ok(img);
        }
    }
    image::load_from_memory(bytes).map_err(|e| e.to_string())
}

fn try_decode_jpeg_scaled(bytes: &[u8], target_size: u32) -> Option<DynamicImage> {
    let mut dec = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    dec.read_info().ok()?;
    let info = dec.info()?;
    let src_w = u32::from(info.width);
    let src_h = u32::from(info.height);

    if src_w >= target_size.saturating_mul(2) && src_h >= target_size.saturating_mul(2) {
        let (fit_w, fit_h) = fit_dimensions(src_w, src_h, target_size);
        let req_w = fit_w.min(u32::from(u16::MAX)) as u16;
        let req_h = fit_h.min(u32::from(u16::MAX)) as u16;
        let _ = dec.scale(req_w, req_h).ok()?;
    }

    let pixels = dec.decode().ok()?;
    let decoded_info = dec.info()?;
    let w = u32::from(decoded_info.width);
    let h = u32::from(decoded_info.height);

    match decoded_info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => {
            RgbImage::from_raw(w, h, pixels).map(DynamicImage::ImageRgb8)
        }
        jpeg_decoder::PixelFormat::L8 => {
            image::GrayImage::from_raw(w, h, pixels).map(DynamicImage::ImageLuma8)
        }
        // CMYK32 / L16 fall back cleanly to `image::load_from_memory`.
        _ => None,
    }
}

fn resize_options() -> ResizeOptions {
    ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3))
}

fn resize_to_rgb(
    resizer: &mut Resizer,
    src: DynamicImage,
    dst_w: u32,
    dst_h: u32,
) -> Result<Vec<u8>, String> {
    let rgb_src = match src {
        DynamicImage::ImageRgb8(img) => {
            if img.width() == dst_w && img.height() == dst_h {
                return Ok(img.into_raw());
            }
            DynamicImage::ImageRgb8(img)
        }
        other => DynamicImage::ImageRgb8(other.to_rgb8()),
    };

    if rgb_src.width() == dst_w && rgb_src.height() == dst_h {
        return Ok(rgb_src.into_rgb8().into_raw());
    }

    let mut dst = FirImage::new(dst_w, dst_h, PixelType::U8x3);
    resizer
        .resize(&rgb_src, &mut dst, &resize_options())
        .map_err(|e| e.to_string())?;
    Ok(dst.into_vec())
}

fn resize_to_rgba(
    resizer: &mut Resizer,
    src: DynamicImage,
    dst_w: u32,
    dst_h: u32,
) -> Result<Vec<u8>, String> {
    match src {
        DynamicImage::ImageRgb8(img) => {
            let rgb = if img.width() == dst_w && img.height() == dst_h {
                img.into_raw()
            } else {
                let dyn_rgb = DynamicImage::ImageRgb8(img);
                let mut dst = FirImage::new(dst_w, dst_h, PixelType::U8x3);
                resizer
                    .resize(&dyn_rgb, &mut dst, &resize_options())
                    .map_err(|e| e.to_string())?;
                dst.into_vec()
            };
            let mut rgba = Vec::with_capacity((dst_w as usize) * (dst_h as usize) * 4);
            for px in rgb.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            Ok(rgba)
        }
        other => {
            let rgba_img: RgbaImage = other.to_rgba8();
            if rgba_img.width() == dst_w && rgba_img.height() == dst_h {
                return Ok(rgba_img.into_raw());
            }
            let dyn_rgba = DynamicImage::ImageRgba8(rgba_img);
            let mut dst = FirImage::new(dst_w, dst_h, PixelType::U8x4);
            resizer
                .resize(&dyn_rgba, &mut dst, &resize_options())
                .map_err(|e| e.to_string())?;
            Ok(dst.into_vec())
        }
    }
}

/// Shared process-wide thumbnail scheduler for Phase 1 Tauri, `mobile_server`, and `nas_assist`.
pub fn shared_scheduler() -> &'static Arc<ThumbScheduler> {
    static SCHED: OnceLock<Arc<ThumbScheduler>> = OnceLock::new();
    SCHED.get_or_init(|| Arc::new(ThumbScheduler::new(ThumbConfig::default())))
}

/// Cached JPEG thumbnail of `path` at `target_size`, generating it on a miss via the shared scheduler.
pub fn thumbnail_file(path: &str, target_size: u32) -> Result<PathBuf, String> {
    shared_scheduler().request_file(path, target_size, ThumbPriority::Visible, None)
}

/// Store remote thumbnail bytes into `cache_path` atomically under the shared bounded LRU.
pub fn store(cache_path: &Path, bytes: &[u8]) -> Result<(), String> {
    shared_scheduler().store_remote_bytes(cache_path, bytes)
}

/// Read pixel dimensions `[width, height]` (`[0, 0]` on error) for a batch of local paths in parallel.
pub fn get_image_dimensions_batch(paths: &[String]) -> Vec<[u32; 2]> {
    paths
        .par_iter()
        .map(|p| {
            image::image_dimensions(p)
                .map(|(w, h)| [w, h])
                .unwrap_or([0, 0])
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnails_are_made_once_and_cached() {
        let dir = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let sched = ThumbScheduler::new(ThumbConfig {
            cache_dir: cache.path().to_path_buf(),
            max_cache_bytes: 64 * 1024 * 1024,
            max_concurrent_decodes: 2,
        });

        let src = dir.path().join("a.png");
        RgbaImage::new(64, 32).save(&src).unwrap();
        let path_str = src.to_string_lossy().to_string();

        let a = sched
            .request_file(&path_str, 16, ThumbPriority::Main, None)
            .unwrap();
        let b = sched
            .request_file(&path_str, 16, ThumbPriority::Main, None)
            .unwrap();
        assert_eq!(a, b);
        assert_eq!(image::image_dimensions(&a).unwrap(), (16, 8));
        assert_eq!(sched.decoded_count(), 1);
    }

    #[test]
    fn concurrent_16_thread_miss_coalesces_to_single_decode_and_no_part_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let sched = Arc::new(ThumbScheduler::new(ThumbConfig {
            cache_dir: cache.path().to_path_buf(),
            max_cache_bytes: 64 * 1024 * 1024,
            max_concurrent_decodes: 4,
        }));

        let src = dir.path().join("big.png");
        let mut img = RgbaImage::new(256, 256);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgba([(x & 0xff) as u8, (y & 0xff) as u8, 128, 255]);
        }
        img.save(&src).unwrap();
        let path_str = src.to_string_lossy().to_string();

        let barrier = Arc::new(std::sync::Barrier::new(16));
        let threads: Vec<_> = (0..16)
            .map(|i| {
                let sched = Arc::clone(&sched);
                let path_str = path_str.clone();
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    let prio = if i % 2 == 0 {
                        ThumbPriority::Main
                    } else {
                        ThumbPriority::Prefetch
                    };
                    sched.request_file(&path_str, 64, prio, None).unwrap()
                })
            })
            .collect();

        let paths: Vec<PathBuf> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        for p in &paths {
            assert_eq!(p, &paths[0]);
            assert_eq!(image::image_dimensions(p).unwrap(), (64, 64));
        }
        assert_eq!(
            sched.decoded_count(),
            1,
            "16 concurrent misses must coalesce into 1 decode"
        );

        let leftovers: Vec<_> = fs::read_dir(cache.path())
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("part"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "leftover .part files: {:?}",
            leftovers
        );
    }

    #[test]
    fn normalized_paths_produce_identical_cache_keys() {
        let mtime = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let h1 = local_cache_hash(&normalize_path(r"C:\ComfyUI\out\img.png"), 1234, mtime, 512);
        let h2 = local_cache_hash(&normalize_path("C:/ComfyUI/out/img.png"), 1234, mtime, 512);
        assert_eq!(h1, h2);
    }

    #[test]
    fn bounded_lru_evicts_oldest_unpinned_entries_down_to_watermark() {
        let cache = tempfile::tempdir().unwrap();
        let sched = ThumbScheduler::new(ThumbConfig {
            cache_dir: cache.path().to_path_buf(),
            max_cache_bytes: 1000,
            max_concurrent_decodes: 2,
        });

        let p1 = cache.path().join("0001.jpg");
        let p2 = cache.path().join("0002.jpg");
        let p3 = cache.path().join("0003.jpg");

        // Write p1 and p2 (400B each = 800B total), pin p1, and let grace window pass via direct LRU insertion.
        sched.store_remote_bytes(&p1, &vec![1u8; 400]).unwrap();
        sched.store_remote_bytes(&p2, &vec![2u8; 400]).unwrap();
        sched.pin_cache_file(&p1);

        // Age recent_writes in test so p2 is eligible for eviction (p1 stays pinned!).
        {
            let mut lru = sched.inner.lru.lock().unwrap();
            let old = Instant::now() - Duration::from_secs(10);
            for ts in lru.recent_writes.values_mut() {
                *ts = old;
            }
        }

        // Writing p3 (400B) pushes total to 1200B > 1000B -> evicts down to <= 850B, skipping pinned p1.
        sched.store_remote_bytes(&p3, &vec![3u8; 400]).unwrap();

        assert!(p1.exists(), "pinned entry must not be evicted");
        assert!(!p2.exists(), "oldest unpinned entry should be evicted");
        assert!(p3.exists(), "newly written entry must remain");
        let (_, total) = sched.cache_stats();
        assert!(total <= 850, "total bytes {total} exceeded 85% watermark");
    }

    #[test]
    fn jpeg_dct_scaled_decode_and_rgba_output_work() {
        let dir = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let sched = ThumbScheduler::new(ThumbConfig {
            cache_dir: cache.path().to_path_buf(),
            max_cache_bytes: 64 * 1024 * 1024,
            max_concurrent_decodes: 2,
        });

        let src = dir.path().join("large.jpg");
        let mut img = RgbImage::new(2048, 1024);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgb([((x / 8) & 0xff) as u8, ((y / 8) & 0xff) as u8, 200]);
        }
        img.save(&src).unwrap();
        let path_str = src.to_string_lossy().to_string();

        let rgba = sched
            .request_rgba(&path_str, 256, ThumbPriority::Main, None)
            .unwrap();
        assert_eq!(rgba.width, 256);
        assert_eq!(rgba.height, 128);
        assert_eq!(rgba.pixels.len(), 256 * 128 * 4);

        let jpg_path = sched
            .request_file(&path_str, 256, ThumbPriority::Main, None)
            .unwrap();
        assert_eq!(image::image_dimensions(&jpg_path).unwrap(), (256, 128));
    }

    #[test]
    fn priority_ordering_and_cancelled_prefetch_do_not_decode() {
        let dir = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let sched = Arc::new(ThumbScheduler::new(ThumbConfig {
            cache_dir: cache.path().to_path_buf(),
            max_cache_bytes: 64 * 1024 * 1024,
            max_concurrent_decodes: 1,
        }));

        let img_a = dir.path().join("a.png");
        let img_b = dir.path().join("b.png");
        RgbaImage::new(128, 128).save(&img_a).unwrap();
        RgbaImage::new(128, 128).save(&img_b).unwrap();

        let cancel_prefetch = ThumbCancelToken::new();
        // Cancel token immediately before scheduling or while queued:
        cancel_prefetch.cancel();
        let res = sched.request_file(
            &img_a.to_string_lossy(),
            64,
            ThumbPriority::Prefetch,
            Some(&cancel_prefetch),
        );
        assert_eq!(res.unwrap_err(), "Cancelled");
        assert_eq!(sched.decoded_count(), 0);

        // Also verify queued Prefetch cancelled via cancel_below does not decode.
        let tok_pre = ThumbCancelToken::new();
        {
            let mut q = sched.inner.queue.lock().unwrap();
            let job = Arc::new(InFlightJob {
                key: JobKey {
                    hash: 999,
                    want_rgba: false,
                },
                src_path: img_b.clone(),
                cache_path: cache.path().join("999.jpg"),
                target_size: 64,
                priority: Mutex::new(ThumbPriority::Prefetch),
                tokens: Mutex::new(vec![tok_pre.clone()]),
                done: (Mutex::new(None), Arc::new(Condvar::new())),
            });
            q.in_flight.insert(job.key, Arc::clone(&job));
            q.queued.push_back(job);
        }
        sched.cancel_below(ThumbPriority::Visible);
        assert!(tok_pre.is_cancelled());
        assert_eq!(sched.decoded_count(), 0);
    }

    #[test]
    fn startup_sweeps_stale_part_files() {
        let cache = tempfile::tempdir().unwrap();
        let stale = cache.path().join("old.1.0.part");
        fs::write(&stale, b"partial").unwrap();
        let old_time = SystemTime::now() - Duration::from_secs(120);
        File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(old_time))
            .unwrap();

        let _sched = ThumbScheduler::new(ThumbConfig {
            cache_dir: cache.path().to_path_buf(),
            max_cache_bytes: 1024 * 1024,
            max_concurrent_decodes: 1,
        });
        assert!(!stale.exists());
    }

    #[test]
    fn lru_enforces_hard_cap_during_immediate_burst_while_preserving_pinned_file() {
        let cache = tempfile::tempdir().unwrap();
        let sched = ThumbScheduler::new(ThumbConfig {
            cache_dir: cache.path().to_path_buf(),
            max_cache_bytes: 350_000,
            max_concurrent_decodes: 2,
        });

        let pinned = cache.path().join("pinned.jpg");
        sched
            .store_remote_bytes(&pinned, &vec![7u8; 104_000])
            .unwrap();
        sched.pin_cache_file(&pinned);

        // Write 8 more ~104KB entries immediately (<2s) without aging recent_writes.
        for idx in 1..=8 {
            let p = cache.path().join(format!("burst_{idx:02}.jpg"));
            sched
                .store_remote_bytes(&p, &vec![idx as u8; 104_000])
                .unwrap();
        }

        assert!(pinned.exists(), "pinned file must survive burst eviction");
        let (count, total_bytes) = sched.cache_stats();
        assert!(
            total_bytes <= 350_000,
            "cache size {total_bytes} ({count} entries) exceeded 350_000 cap during <2s burst"
        );
    }

    fn build_minimal_cmyk_jpeg(width: u16, height: u16, app14_transform: u8) -> Vec<u8> {
        let mut out = Vec::new();
        // SOI
        out.extend_from_slice(&[0xFF, 0xD8]);
        // APP14 Adobe (CMYK transform=0, YCCK transform=2)
        out.extend_from_slice(&[0xFF, 0xEE, 0x00, 0x0E]);
        out.extend_from_slice(b"Adobe");
        out.extend_from_slice(&100u16.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.push(app14_transform);
        // DQT (table 0, all 1s)
        out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
        out.extend_from_slice(&[1u8; 64]);
        // SOF0 (4 components, 1x1 sampling)
        out.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x14, 0x08]);
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.push(4);
        for comp_id in 1..=4u8 {
            out.extend_from_slice(&[comp_id, 0x11, 0x00]);
        }
        // DHT DC table 0 (1-bit '0' -> category 0)
        out.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, 0x00]);
        out.push(1);
        out.extend_from_slice(&[0u8; 15]);
        out.push(0);
        // DHT AC table 0 (1-bit '0' -> EOB)
        out.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, 0x10]);
        out.push(1);
        out.extend_from_slice(&[0u8; 15]);
        out.push(0);
        // SOS (4 components)
        out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x0E, 0x04]);
        for comp_id in 1..=4u8 {
            out.extend_from_slice(&[comp_id, 0x00]);
        }
        out.extend_from_slice(&[0x00, 0x3F, 0x00]);
        // 1 byte (8 bits = 4 blocks * 2 zero bits) per 8x8 MCU
        let mcus = usize::from(width).div_ceil(8) * usize::from(height).div_ceil(8);
        out.extend(std::iter::repeat_n(0x00u8, mcus));
        // EOI
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    #[test]
    fn cmyk_and_ycck_jpegs_fall_back_cleanly_for_rgba_and_file_thumbnails() {
        let dir = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let sched = ThumbScheduler::new(ThumbConfig {
            cache_dir: cache.path().to_path_buf(),
            max_cache_bytes: 64 * 1024 * 1024,
            max_concurrent_decodes: 2,
        });

        for (name, transform) in [("cmyk.jpg", 0u8), ("ycck.jpg", 2u8)] {
            let src = dir.path().join(name);
            let bytes = build_minimal_cmyk_jpeg(1024, 512, transform);
            fs::write(&src, &bytes).unwrap();
            let path_str = src.to_string_lossy().to_string();

            let rgba = sched
                .request_rgba(&path_str, 256, ThumbPriority::Main, None)
                .unwrap();
            assert_eq!((rgba.width, rgba.height), (256, 128), "{name}");
            assert_eq!(rgba.pixels.len(), 256 * 128 * 4, "{name}");

            let jpg_path = sched
                .request_file(&path_str, 256, ThumbPriority::Main, None)
                .unwrap();
            assert_eq!(
                image::image_dimensions(&jpg_path).unwrap(),
                (256, 128),
                "{name}"
            );
        }
    }

    #[test]
    fn cancel_token_prunes_dropped_waiters_and_drains_on_cancel() {
        let token = ThumbCancelToken::new();
        {
            let ephemeral = Arc::new(Condvar::new());
            token.register_waiter(&ephemeral);
            assert_eq!(token.0.waiters.lock().unwrap().len(), 1);
        }
        let active = Arc::new(Condvar::new());
        token.register_waiter(&active);
        // Registering `active` must prune the dead `ephemeral` Weak.
        assert_eq!(token.0.waiters.lock().unwrap().len(), 1);

        token.cancel();
        assert!(token.is_cancelled());
        assert!(token.0.waiters.lock().unwrap().is_empty());

        // Late registration on an already-cancelled token must not retain waiters.
        let late = Arc::new(Condvar::new());
        token.register_waiter(&late);
        assert!(token.0.waiters.lock().unwrap().is_empty());
    }

    #[test]
    fn truncated_jpeg_missing_eoi_and_bad_riff_webp_are_rejected_without_part_files() {
        let dir = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let sched = ThumbScheduler::new(ThumbConfig {
            cache_dir: cache.path().to_path_buf(),
            max_cache_bytes: 64 * 1024 * 1024,
            max_concurrent_decodes: 2,
        });

        // 1. Valid JPEG vs truncated JPEG missing trailing EOI (0xFF 0xD9)
        let rgb = RgbImage::new(32, 32);
        let mut valid_jpg = Vec::new();
        rgb.write_to(&mut Cursor::new(&mut valid_jpg), image::ImageFormat::Jpeg)
            .unwrap();
        assert!(decode_for_thumbnail(&valid_jpg, 16).is_ok());

        let trunc_eoi_bytes = &valid_jpg[..valid_jpg.len() - 2];
        assert!(decode_for_thumbnail(trunc_eoi_bytes, 16).is_err());

        let trunc_eoi_path = dir.path().join("trunc_eoi.jpg");
        fs::write(&trunc_eoi_path, trunc_eoi_bytes).unwrap();
        let trunc_eoi_str = trunc_eoi_path.to_string_lossy().to_string();
        assert!(sched
            .request_file(&trunc_eoi_str, 16, ThumbPriority::Main, None)
            .is_err());
        assert!(sched
            .request_rgba(&trunc_eoi_str, 16, ThumbPriority::Main, None)
            .is_err());

        // 2. Valid WebP vs WebP with inflated RIFF size mismatch
        let valid_webp = webp::Encoder::from_rgb(rgb.as_raw(), 32, 32)
            .encode_simple(true, 75.0)
            .unwrap()
            .to_vec();
        assert!(decode_for_thumbnail(&valid_webp, 16).is_ok());

        let mut bad_riff_bytes = valid_webp;
        let inflated = (u32::from_le_bytes([
            bad_riff_bytes[4],
            bad_riff_bytes[5],
            bad_riff_bytes[6],
            bad_riff_bytes[7],
        ]) + 1024)
            .to_le_bytes();
        bad_riff_bytes[4..8].copy_from_slice(&inflated);
        assert!(decode_for_thumbnail(&bad_riff_bytes, 16).is_err());

        let bad_riff_path = dir.path().join("bad_riff.webp");
        fs::write(&bad_riff_path, &bad_riff_bytes).unwrap();
        let bad_riff_str = bad_riff_path.to_string_lossy().to_string();
        assert!(sched
            .request_file(&bad_riff_str, 16, ThumbPriority::Main, None)
            .is_err());
        assert!(sched
            .request_rgba(&bad_riff_str, 16, ThumbPriority::Main, None)
            .is_err());

        let leftovers: Vec<_> = fs::read_dir(cache.path())
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("part"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "leftover .part files: {:?}",
            leftovers
        );
    }
}
