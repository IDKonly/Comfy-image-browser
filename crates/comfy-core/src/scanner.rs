//! Directory scanning, incremental file watching, background metadata indexing,
//! similarity/advanced/FTS search, batch grouping, and tag autocomplete.

use std::cmp::Ordering as CmpOrdering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use notify::{Config, RecommendedWatcher, RecursiveMode, Watcher};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::db::{write_generation, DbState, ImageInfoWithTags};
use crate::folder_index::is_excluded_subdir;
use crate::metadata::{extract_metadata, is_complete_image, ImageMetadata};
use crate::paths::{
    check_under_root, normalize_folder_scope, normalize_path, parent_folder_scope, scope_bounds,
    split_prompt_tags,
};
use crate::types::{ImageInfo, SortMethod};

static CURRENT_SCAN_ID: AtomicU64 = AtomicU64::new(0);
static CURRENT_FOCUS_INDEX: AtomicU64 = AtomicU64::new(0);
static LAST_LISTING: Mutex<Vec<(String, Vec<ImageInfo>)>> = Mutex::new(Vec::new());
static SUGGESTION_TAGS: Mutex<Vec<FolderTags>> = Mutex::new(Vec::new());

struct WatcherHostEntry {
    gen_id: u64,
    slot: Arc<Mutex<Arc<dyn ScannerHost>>>,
}

static NEXT_WATCHER_GEN: AtomicU64 = AtomicU64::new(1);
static WATCHER_HOSTS: OnceLock<Mutex<HashMap<usize, WatcherHostEntry>>> = OnceLock::new();

fn watcher_hosts() -> &'static Mutex<HashMap<usize, WatcherHostEntry>> {
    WATCHER_HOSTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Derives the `WATCHER_HOSTS` map key from `watcher_state`'s pointer address.
///
/// **Address-stability invariant:** Callers MUST keep `WatcherState` at a stable memory
/// address (e.g., heap-pinned inside `Arc<WatcherState>`, `Arc<Host>`, or Tauri managed `State`)
/// for its entire watched lifetime. Moving a stack-allocated `WatcherState` after
/// [`update_watcher_for_scan`] would orphan its `WATCHER_HOSTS` entry and prevent future
/// `same_scope` rescans from updating the active [`ScannerHost`] slot.
fn watcher_registry_key(watcher_state: &WatcherState) -> usize {
    watcher_state as *const WatcherState as usize
}

const IMAGE_EXTENSIONS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];
const MAX_DELTA: usize = 2000;
const RESCAN_SETTLE: Duration = Duration::from_millis(300);
const RESCAN_INDEX_CHUNK: usize = 64;
const SUGGESTION_FOLDERS: usize = 4;
const SUGGESTION_FRESH_FOR: Duration = Duration::from_secs(5);

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct FolderDelta {
    pub folder: String,
    pub removed: Vec<String>,
    pub added: Vec<(usize, ImageInfo)>,
    pub total: usize,
    pub checksum: u32,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct IndexProgress {
    pub total: usize,
    pub current: usize,
    pub is_indexing: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ScanResult {
    pub images: Vec<ImageInfo>,
    pub initial_index: usize,
    pub folder: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct SimilarityResult {
    pub images: Vec<ImageInfo>,
    pub matched_tags: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct FilterOptions {
    pub models: Vec<String>,
    pub samplers: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum ScanEvent {
    FolderUpdated(ScanResult),
    FolderDelta(FolderDelta),
    IndexProgress(IndexProgress),
    MetadataChunkUpdated,
}

pub type ScanEventSink = Arc<dyn Fn(ScanEvent) + Send + Sync>;

/// Host abstraction decoupling `scanner` from Tauri (`AppHandle` / `State`) and GPUI.
pub trait ScannerHost: Send + Sync + 'static {
    fn watcher_snapshot(&self, folder_str: &str) -> Option<(bool, SortMethod)>;
    fn with_db(&self, f: &mut dyn FnMut(&DbState));
    fn emit(&self, event: ScanEvent);
    fn is_current(&self) -> bool {
        true
    }
}

/// Direct in-process [`ScannerHost`] for GPUI and tests.
pub struct DirectScannerHost {
    pub watcher: Arc<WatcherState>,
    pub db: Arc<DbState>,
    pub sink: Option<ScanEventSink>,
}

impl ScannerHost for DirectScannerHost {
    fn watcher_snapshot(&self, folder_str: &str) -> Option<(bool, SortMethod)> {
        let ws = self.watcher.0.lock().ok()?;
        if ws.current_path.as_deref() != Some(folder_str) {
            return None;
        }
        Some((
            ws.current_recursive.unwrap_or(false),
            ws.current_sort.unwrap_or(SortMethod::NameAsc),
        ))
    }

    fn with_db(&self, f: &mut dyn FnMut(&DbState)) {
        f(&self.db);
    }

    fn emit(&self, event: ScanEvent) {
        if let Some(sink) = &self.sink {
            sink(event);
        }
    }
}

#[derive(Default)]
pub struct FolderWatcher {
    pub watcher: Option<RecommendedWatcher>,
    pub current_path: Option<String>,
    pub current_recursive: Option<bool>,
    pub current_sort: Option<SortMethod>,
}

/// Synchronized active folder watcher state.
///
/// **Address-stability invariant:** When passed to [`update_watcher_for_scan`] or
/// [`prepare_scan_directory`], `WatcherState` MUST remain heap-pinned at a fixed memory address
/// (e.g., inside `Arc<WatcherState>`, an `Arc`-wrapped host struct, or Tauri managed `State`) for
/// its watched lifetime, because the internal `WATCHER_HOSTS` registry keys active
/// [`ScannerHost`] slots by `watcher_state as *const WatcherState as usize`.
#[derive(Default)]
pub struct WatcherState(pub Mutex<FolderWatcher>);

/// The open folder, canonicalized: the root every path a file command touches must lie under.
/// Drops the `WatcherState` lock before calling `canonicalize()`.
pub fn open_root(watcher_state: &WatcherState) -> Result<PathBuf, String> {
    let current_root = {
        let ws = watcher_state
            .0
            .lock()
            .map_err(|_| "Watcher lock poisoned".to_string())?;
        ws.current_path
            .clone()
            .ok_or_else(|| "No directory is currently open".to_string())?
    };
    PathBuf::from(current_root)
        .canonicalize()
        .map_err(|e| format!("Invalid root path: {}", e))
}

/// Security helper to ensure paths are within the currently open directory.
pub fn validate_path(path_str: &str, watcher_state: &WatcherState) -> Result<PathBuf, String> {
    check_under_root(path_str, &open_root(watcher_state)?)
}

pub fn update_scan_focus(index: usize) {
    CURRENT_FOCUS_INDEX.store(index as u64, Ordering::SeqCst);
}

fn listing_key(folder: &str, recursive: bool, sort: SortMethod) -> String {
    format!("{}|{}|{:?}", folder, recursive, sort)
}

/// Order-independent digest of a listing's paths (FNV-1a over UTF-16 code units, XOR-combined) —
/// the frontend computes the same over its own list after applying a delta.
pub fn listing_checksum(images: &[ImageInfo]) -> u32 {
    images.iter().fold(0u32, |acc, img| {
        let mut h: u32 = 0x811c9dc5;
        for u in img.path.encode_utf16() {
            h ^= u as u32;
            h = h.wrapping_mul(0x01000193);
        }
        acc ^ h
    })
}

/// What changed from `prev` to `next` (both in listing order), or `None` when nothing did.
pub fn listing_delta(folder: &str, prev: &[ImageInfo], next: &[ImageInfo]) -> Option<FolderDelta> {
    let before: HashMap<&str, (u64, u64)> = prev
        .iter()
        .map(|i| (i.path.as_str(), (i.mtime, i.size)))
        .collect();
    let now: HashSet<&str> = next.iter().map(|i| i.path.as_str()).collect();
    let mut removed: Vec<String> = prev
        .iter()
        .filter(|i| !now.contains(i.path.as_str()))
        .map(|i| i.path.clone())
        .collect();
    let mut added = Vec::new();
    for (idx, img) in next.iter().enumerate() {
        match before.get(img.path.as_str()) {
            Some(&(m, s)) if m == img.mtime && s == img.size => {}
            Some(_) => {
                removed.push(img.path.clone());
                added.push((idx, img.clone()));
            }
            None => added.push((idx, img.clone())),
        }
    }
    if removed.is_empty() && added.is_empty() {
        if prev.iter().zip(next).all(|(a, b)| a.path == b.path) {
            return None;
        }
        removed = prev.iter().map(|i| i.path.clone()).collect();
        added = next.iter().cloned().enumerate().collect();
    }
    Some(FolderDelta {
        folder: folder.to_string(),
        removed,
        added,
        total: next.len(),
        checksum: listing_checksum(next),
    })
}

fn remember_listing(key: String, images: &[ImageInfo]) {
    let mut last = LAST_LISTING.lock().unwrap_or_else(|e| e.into_inner());
    last.retain(|(k, _)| k != &key);
    last.insert(0, (key, images.to_vec()));
    last.truncate(8);
}

fn cmp_images(a: &ImageInfo, b: &ImageInfo, method: SortMethod) -> CmpOrdering {
    let ord = match method {
        SortMethod::Newest => b.mtime.cmp(&a.mtime),
        SortMethod::Oldest => a.mtime.cmp(&b.mtime),
        SortMethod::NameAsc => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
        SortMethod::NameDesc => b.name.to_lowercase().cmp(&a.name.to_lowercase()),
    };
    ord.then_with(|| a.path.cmp(&b.path))
}

pub fn sort_images(images: &mut [ImageInfo], method: SortMethod) {
    images.sort_by(|a, b| cmp_images(a, b, method));
}

fn has_image_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| IMAGE_EXTENSIONS.contains(&ext.to_lowercase().as_str()))
}

/// Every image in `root` that is finished being written (excluding `_Trash`/`_Keep` subdirs at
/// `depth > 0`), plus how many were skipped because they were still incomplete.
pub fn walk_complete_images(root: &str, depth: usize) -> (Vec<ImageInfo>, usize) {
    let mut skipped = 0usize;
    let mut out = Vec::new();

    for entry in WalkDir::new(root)
        .max_depth(depth)
        .into_iter()
        .filter_entry(|e| !is_excluded_subdir(e))
        .filter_map(|e| e.ok())
    {
        if !entry.file_type().is_file() {
            continue;
        }
        if !has_image_extension(entry.path()) {
            continue;
        }

        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        if !is_complete_image(entry.path(), metadata.len(), Some(modified)) {
            skipped += 1;
            continue;
        }
        let Ok(age) = modified.duration_since(UNIX_EPOCH) else {
            continue;
        };
        out.push(ImageInfo {
            path: normalize_path(&entry.path().to_string_lossy()),
            name: entry.file_name().to_string_lossy().to_string(),
            mtime: age.as_secs(),
            size: metadata.len(),
        });
    }
    (out, skipped)
}

/// Read metadata and pixel dimensions for each image in `batch` (NAS server when mapped, else
/// parallel local extraction). Blocking.
fn read_metadata_chunk(batch: &[ImageInfo]) -> Vec<(&ImageInfo, ImageMetadata, u32, u32)> {
    let paths: Vec<String> = batch.iter().map(|i| i.path.clone()).collect();
    match crate::nas_assist::metadata_blocking(&paths) {
        Some(Ok(metas)) => {
            return batch
                .iter()
                .zip(metas)
                .map(|(i, m)| (i, m.unwrap_or_default(), 0, 0))
                .collect();
        }
        Some(Err(e)) => log::warn!(
            "[nas] metadata from the server failed ({}); reading the files here",
            e
        ),
        None => {}
    }
    batch
        .par_iter()
        .map(|img| match extract_metadata(&img.path) {
            Ok(ex) => (img, ex.metadata, ex.width, ex.height),
            Err(_) => (img, ImageMetadata::default(), 0, 0),
        })
        .collect()
}

fn is_excluded_event_path(root_norm: &str, event_path: &Path) -> bool {
    let ep_norm = normalize_path(&event_path.to_string_lossy());
    let root_segs: Vec<&str> = root_norm.trim_end_matches('/').split('/').collect();
    let ep_segs: Vec<&str> = ep_norm.trim_end_matches('/').split('/').collect();
    if ep_segs.len() <= root_segs.len() {
        return false;
    }
    let same_prefix = ep_segs[..root_segs.len()]
        .iter()
        .zip(root_segs.iter())
        .all(|(a, b)| a.eq_ignore_ascii_case(b));
    if !same_prefix {
        return false;
    }
    ep_segs[root_segs.len()..]
        .iter()
        .any(|seg| seg.eq_ignore_ascii_case("_trash") || seg.eq_ignore_ascii_case("_keep"))
}

fn is_in_folder_scope(norm_path: &str, folder_str: &str, is_recursive: bool) -> bool {
    let parent = parent_folder_scope(norm_path);
    if !is_recursive {
        return parent.eq_ignore_ascii_case(folder_str);
    }
    let (exact, lo, hi) = scope_bounds(folder_str);
    let parent_ci = parent.to_lowercase();
    let exact_ci = exact.to_lowercase();
    let lo_ci = lo.to_lowercase();
    let hi_ci = hi.to_lowercase();
    parent_ci == exact_ci || (parent_ci > lo_ci && parent_ci < hi_ci)
}

#[derive(Default)]
struct DirtyBatch {
    dirty: bool,
    full_rescan: bool,
    paths: Vec<PathBuf>,
}

/// Coalesces bursts of filesystem events into single rescans with incremental path tracking.
struct RescanQueue {
    state: Mutex<DirtyBatch>,
    wake: Condvar,
    stopped: AtomicBool,
}

impl RescanQueue {
    fn new() -> Arc<RescanQueue> {
        Arc::new(RescanQueue {
            state: Mutex::new(DirtyBatch::default()),
            wake: Condvar::new(),
            stopped: AtomicBool::new(false),
        })
    }

    fn mark_dirty(&self) {
        let mut g = self.state.lock().unwrap();
        g.dirty = true;
        g.full_rescan = true;
        g.paths.clear();
        self.wake.notify_one();
    }

    fn mark_paths(&self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let mut g = self.state.lock().unwrap();
        g.dirty = true;
        if !g.full_rescan {
            g.paths.extend(paths);
            if g.paths.len() > MAX_DELTA {
                g.full_rescan = true;
                g.paths.clear();
            }
        }
        self.wake.notify_one();
    }
}

fn spawn_rescan_worker_batch(
    queue: Arc<RescanQueue>,
    settle: Duration,
    rescan: impl Fn(bool, Vec<PathBuf>) + Send + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || loop {
        {
            let mut g = queue.state.lock().unwrap();
            while !g.dirty && !queue.stopped.load(Ordering::SeqCst) {
                g = queue.wake.wait(g).unwrap();
            }
        }
        if queue.stopped.load(Ordering::SeqCst) {
            return;
        }
        std::thread::sleep(settle);
        let (full, paths) = {
            let mut g = queue.state.lock().unwrap();
            g.dirty = false;
            let full = g.full_rescan;
            g.full_rescan = false;
            let paths = std::mem::take(&mut g.paths);
            (full, paths)
        };
        if queue.stopped.load(Ordering::SeqCst) {
            return;
        }
        rescan(full, paths);
    })
}

#[cfg(test)]
fn spawn_rescan_worker(
    queue: Arc<RescanQueue>,
    settle: Duration,
    rescan: impl Fn() + Send + 'static,
) -> std::thread::JoinHandle<()> {
    spawn_rescan_worker_batch(queue, settle, move |_, _| rescan())
}

struct StopOnDrop {
    queue: Arc<RescanQueue>,
    registry_cleanup: Option<(usize, u64)>,
}

impl StopOnDrop {
    fn new(queue: Arc<RescanQueue>, registry_cleanup: Option<(usize, u64)>) -> Self {
        Self {
            queue,
            registry_cleanup,
        }
    }
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.queue.stopped.store(true, Ordering::SeqCst);
        self.queue.wake.notify_all();
        if let Some((key, gen_id)) = self.registry_cleanup {
            if let Ok(mut map) = watcher_hosts().lock() {
                if map.get(&key).is_some_and(|e| e.gen_id == gen_id) {
                    map.remove(&key);
                }
            }
        }
    }
}

fn setup_watcher_with_slot(
    slot: Arc<Mutex<Arc<dyn ScannerHost>>>,
    path: &Path,
    is_recursive: bool,
    registry_cleanup: Option<(usize, u64)>,
) -> notify::Result<RecommendedWatcher> {
    let queue = RescanQueue::new();
    let p = path.to_string_lossy().to_string();
    let folder_str = normalize_folder_scope(&p);

    {
        let (dirty, alive) = (queue.clone(), queue.clone());
        crate::nas_assist::follow_changes(
            &p,
            is_recursive,
            move || dirty.mark_dirty(),
            move || !alive.stopped.load(Ordering::SeqCst),
        );
    }

    {
        let slot = Arc::clone(&slot);
        let p_clone = p.clone();
        let folder_clone = folder_str.clone();
        spawn_rescan_worker_batch(queue.clone(), RESCAN_SETTLE, move |full, paths| {
            let active_host = { slot.lock().unwrap_or_else(|e| e.into_inner()).clone() };
            if !active_host.is_current() {
                return;
            }
            rescan_watched_folder_with_batch(
                active_host.as_ref(),
                &p_clone,
                &folder_clone,
                full,
                paths,
            );
        });
    }

    let stop = StopOnDrop::new(queue.clone(), registry_cleanup);
    let root_for_cb = folder_str;
    let mut watcher = RecommendedWatcher::new(
        move |res: notify::Result<notify::Event>| {
            let _stop = &stop;
            match res {
                Ok(event) => {
                    if !(event.kind.is_modify() || event.kind.is_create() || event.kind.is_remove())
                    {
                        return;
                    }
                    if event.need_rescan() || event.paths.is_empty() {
                        queue.mark_dirty();
                        return;
                    }

                    let mut image_paths = Vec::new();
                    let mut saw_dir_or_non_image = false;
                    for ep in event.paths {
                        if is_excluded_event_path(&root_for_cb, &ep) {
                            continue;
                        }
                        if ep.is_dir() || !has_image_extension(&ep) {
                            saw_dir_or_non_image = true;
                            break;
                        }
                        image_paths.push(ep);
                    }

                    if saw_dir_or_non_image {
                        queue.mark_dirty();
                    } else if !image_paths.is_empty() {
                        queue.mark_paths(image_paths);
                    }
                }
                Err(e) => log::error!("Watcher error: {:?}", e),
            }
        },
        Config::default(),
    )?;

    let mode = if is_recursive {
        RecursiveMode::Recursive
    } else {
        RecursiveMode::NonRecursive
    };
    watcher.watch(path, mode)?;
    Ok(watcher)
}

fn is_strict_descendant_ci(candidate: &str, dir: &str) -> bool {
    let dir_scope = normalize_folder_scope(dir);
    if dir_scope.is_empty() {
        return false;
    }
    let prefix = if dir_scope.ends_with('/') {
        dir_scope.to_lowercase()
    } else {
        format!("{}/", dir_scope.to_lowercase())
    };
    let cand_lower = normalize_path(candidate).to_lowercase();
    cand_lower.len() > prefix.len() && cand_lower.starts_with(&prefix)
}

/// Apply a filesystem watcher batch (incremental when `full_rescan == false` and `LAST_LISTING`
/// matches, falling back to full rescan otherwise).
pub fn rescan_watched_folder_with_batch(
    host: &dyn ScannerHost,
    p: &str,
    folder_str: &str,
    mut full_rescan: bool,
    dirty_paths: Vec<PathBuf>,
) {
    if !host.is_current() {
        return;
    }
    let Some((is_recursive, sort_method)) = host.watcher_snapshot(folder_str) else {
        return;
    };

    let key = listing_key(folder_str, is_recursive, sort_method);
    let prev_listing = {
        let last = LAST_LISTING.lock().unwrap_or_else(|e| e.into_inner());
        last.iter()
            .find(|(k, _)| k == &key)
            .map(|(_, prev)| prev.clone())
    };
    if prev_listing.is_none() || dirty_paths.len() > MAX_DELTA {
        full_rescan = true;
    }

    if !full_rescan {
        if let Some(prev) = prev_listing {
            // Check for directory/non-image or excluded paths defensively
            let mut unique: HashMap<String, (String, PathBuf)> = HashMap::new();
            for dp in dirty_paths {
                if is_excluded_event_path(folder_str, &dp) {
                    continue;
                }
                if dp.is_dir() || !has_image_extension(&dp) {
                    full_rescan = true;
                    break;
                }
                let norm = normalize_path(&dp.to_string_lossy());
                if !dp.exists()
                    && prev
                        .iter()
                        .any(|img| is_strict_descendant_ci(&img.path, &norm))
                {
                    full_rescan = true;
                    break;
                }
                if !is_in_folder_scope(&norm, folder_str, is_recursive) {
                    continue;
                }
                unique.entry(norm.to_lowercase()).or_insert((norm, dp));
            }

            if !full_rescan {
                if unique.is_empty() {
                    return;
                }

                let mut removal_keys: HashSet<String> = HashSet::new();
                let mut removal_paths: Vec<String> = Vec::new();
                let mut upserts: Vec<ImageInfo> = Vec::new();
                let mut upsert_keys: HashSet<String> = HashSet::new();

                for (norm_lower, (norm_path, dp)) in unique {
                    if !dp.exists() {
                        removal_keys.insert(norm_lower);
                        removal_paths.push(norm_path);
                        continue;
                    }
                    let mut settled = None;
                    for attempt in 0..=4 {
                        let Ok(meta) = dp.metadata() else {
                            break;
                        };
                        let Ok(modified) = meta.modified() else {
                            break;
                        };
                        if is_complete_image(&dp, meta.len(), Some(modified)) {
                            if let Ok(age) = modified.duration_since(UNIX_EPOCH) {
                                settled = Some(ImageInfo {
                                    path: norm_path.clone(),
                                    name: dp
                                        .file_name()
                                        .map(|n| n.to_string_lossy().to_string())
                                        .unwrap_or_default(),
                                    mtime: age.as_secs(),
                                    size: meta.len(),
                                });
                            }
                            break;
                        }
                        if attempt < 4 {
                            std::thread::sleep(Duration::from_millis(300));
                        }
                    }
                    if let Some(info) = settled {
                        upsert_keys.insert(norm_lower);
                        upserts.push(info);
                    }
                }

                if removal_keys.is_empty() && upserts.is_empty() {
                    return;
                }

                let mut next: Vec<ImageInfo> = prev
                    .iter()
                    .filter(|img| {
                        let k = img.path.to_lowercase();
                        !removal_keys.contains(&k) && !upsert_keys.contains(&k)
                    })
                    .cloned()
                    .collect();

                for u in &upserts {
                    let pos = next
                        .binary_search_by(|probe| cmp_images(probe, u, sort_method))
                        .unwrap_or_else(|idx| idx);
                    next.insert(pos, u.clone());
                }

                if !host.is_current() {
                    return;
                }
                let delta = listing_delta(folder_str, &prev, &next);
                match delta {
                    None => {}
                    Some(d) if d.added.len() + d.removed.len() <= MAX_DELTA => {
                        host.emit(ScanEvent::FolderDelta(d));
                    }
                    Some(_) => {
                        host.emit(ScanEvent::FolderUpdated(ScanResult {
                            images: next.clone(),
                            initial_index: 0,
                            folder: folder_str.to_string(),
                        }));
                    }
                }
                remember_listing(key, &next);

                if !removal_paths.is_empty() || !upserts.is_empty() {
                    host.with_db(&mut |db_state| {
                        if !removal_paths.is_empty() {
                            let _ = db_state.write(|db| {
                                db.delete_images(&removal_paths).map_err(|e| e.to_string())
                            });
                        }
                        for chunk in upserts.chunks(RESCAN_INDEX_CHUNK) {
                            let results = read_metadata_chunk(chunk);
                            let _ = db_state.write(|db| {
                                db.insert_images_batch_with_dims(results)
                                    .map_err(|e| e.to_string())
                            });
                            host.emit(ScanEvent::MetadataChunkUpdated);
                        }
                    });
                }
                return;
            }
        }
    }

    // Full rescan path
    let depth = if is_recursive { 99 } else { 1 };
    let mut disk_entries;
    let mut attempt = 0;
    loop {
        let (entries, skipped) = match crate::nas_assist::list_blocking(p, is_recursive) {
            Some(Ok(listed)) => (listed, 0),
            Some(Err(e)) => {
                log::warn!(
                    "[nas] listing {} from the server failed ({}); walking the drive",
                    p,
                    e
                );
                walk_complete_images(p, depth)
            }
            None => walk_complete_images(p, depth),
        };
        disk_entries = entries;
        if skipped == 0 || attempt >= 4 {
            break;
        }
        attempt += 1;
        std::thread::sleep(Duration::from_millis(300));
    }

    if !host.is_current() {
        return;
    }
    let mut images = disk_entries.clone();
    sort_images(&mut images, sort_method);

    let delta = {
        let last = LAST_LISTING.lock().unwrap_or_else(|e| e.into_inner());
        last.iter()
            .find(|(k, _)| k == &key)
            .map(|(_, prev)| listing_delta(folder_str, prev, &images))
    };
    let changed: Option<HashSet<String>> = match &delta {
        Some(Some(d)) => Some(d.added.iter().map(|(_, i)| i.path.to_lowercase()).collect()),
        Some(None) => Some(HashSet::new()),
        None => None,
    };
    match delta {
        Some(None) => {}
        Some(Some(d)) if d.added.len() + d.removed.len() <= MAX_DELTA => {
            host.emit(ScanEvent::FolderDelta(d));
        }
        _ => {
            host.emit(ScanEvent::FolderUpdated(ScanResult {
                images: images.clone(),
                initial_index: 0,
                folder: folder_str.to_string(),
            }));
        }
    }
    remember_listing(key, &images);
    drop(images);

    let mut disk_slot = Some(disk_entries);
    host.with_db(&mut |db_state| {
        let Some(disk_entries) = disk_slot.take() else {
            return;
        };
        let indexed_stats: HashMap<String, (u64, u64)> = db_state
            .read(|db| {
                Ok(db
                    .get_folder_stats(folder_str, is_recursive)
                    .unwrap_or_default())
            })
            .unwrap_or_default()
            .into_iter()
            .map(|(k, v)| (normalize_path(&k).to_lowercase(), v))
            .collect();

        let disk_paths: HashSet<String> = disk_entries
            .iter()
            .map(|img| img.path.to_lowercase())
            .collect();
        let stale_paths: Vec<String> = indexed_stats
            .keys()
            .filter(|path| !disk_paths.contains(*path))
            .cloned()
            .collect();
        if !stale_paths.is_empty() {
            let _ = db_state.write(|db| db.delete_images(&stale_paths).map_err(|e| e.to_string()));
        }

        let needs_indexing: Vec<ImageInfo> = disk_entries
            .into_iter()
            .filter(|img| {
                let lower = img.path.to_lowercase();
                if let Some(changed) = &changed {
                    if !changed.contains(&lower) {
                        return false;
                    }
                }
                match indexed_stats.get(&lower) {
                    Some(&(m, s)) => m != img.mtime || s != img.size,
                    None => true,
                }
            })
            .collect();

        for chunk in needs_indexing.chunks(RESCAN_INDEX_CHUNK) {
            let results = read_metadata_chunk(chunk);
            let _ = db_state.write(|db| {
                db.insert_images_batch_with_dims(results)
                    .map_err(|e| e.to_string())
            });
            host.emit(ScanEvent::MetadataChunkUpdated);
        }
    });
}

/// Safely replace or update the active watcher for `(root, is_recursive, method)`.
///
/// Never clears `ws.watcher` or mutates `ws.current_path` before `setup_watcher_with_slot` succeeds,
/// and skips watcher recreation when `(root_str, is_recursive)` is unchanged while still swapping
/// the active [`ScannerHost`] slot and updating `current_sort` (provided `host.is_current()` holds
/// under the `WatcherState` lock).
///
/// **Address-stability invariant:** `watcher_state` MUST remain heap-pinned at a stable memory
/// address for its watched lifetime (e.g., `Arc<WatcherState>` or Tauri managed `State`), because
/// the internal `WATCHER_HOSTS` registry keys each watcher's [`ScannerHost`] slot by
/// `watcher_state as *const WatcherState as usize`.
pub fn update_watcher_for_scan<H: ScannerHost>(
    watcher_state: &WatcherState,
    host: Arc<H>,
    root: &Path,
    root_str: &str,
    is_recursive: bool,
    method: SortMethod,
) {
    if !host.is_current() {
        return;
    }
    let key = watcher_registry_key(watcher_state);
    let host_dyn: Arc<dyn ScannerHost> = host;

    {
        let mut ws = watcher_state.0.lock().unwrap();
        if !host_dyn.is_current() {
            return;
        }
        let same_scope = ws.current_path.as_deref() == Some(root_str)
            && ws.current_recursive == Some(is_recursive)
            && ws.watcher.is_some();
        if same_scope {
            ws.current_sort = Some(method);
            let existing_slot = watcher_hosts()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&key)
                .map(|e| Arc::clone(&e.slot));
            if let Some(slot) = existing_slot {
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = host_dyn;
            }
            return;
        }
    }

    let gen_id = NEXT_WATCHER_GEN.fetch_add(1, Ordering::Relaxed);
    let slot = Arc::new(Mutex::new(Arc::clone(&host_dyn)));
    match setup_watcher_with_slot(Arc::clone(&slot), root, is_recursive, Some((key, gen_id))) {
        Ok(w) => {
            if !host_dyn.is_current() {
                drop(w);
                return;
            }
            let old_watcher = {
                let mut ws = watcher_state.0.lock().unwrap();
                if !host_dyn.is_current() {
                    drop(w);
                    return;
                }
                watcher_hosts()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(key, WatcherHostEntry { gen_id, slot });
                ws.current_path = Some(root_str.to_string());
                ws.current_recursive = Some(is_recursive);
                ws.current_sort = Some(method);
                ws.watcher.replace(w)
            };
            drop(old_watcher);
        }
        Err(e) => {
            log::error!("Failed to start watcher: {}", e);
        }
    }
}

/// Resolve `path`, normalize the folder scope, and safely update the watcher. Blocking.
pub fn prepare_scan_directory<H: ScannerHost>(
    watcher_state: &WatcherState,
    host: Arc<H>,
    path: &str,
    sort_method: SortMethod,
    is_recursive: bool,
) -> Result<(String, Option<String>), String> {
    let input_path = PathBuf::from(path);
    let (root, target_file) = if input_path.is_file() {
        (
            input_path
                .parent()
                .ok_or("No parent directory")?
                .to_path_buf(),
            Some(input_path),
        )
    } else if input_path.is_dir() {
        (input_path, None)
    } else {
        return Err("Path does not exist".to_string());
    };

    let root_str = normalize_folder_scope(&root.to_string_lossy());
    update_watcher_for_scan(
        watcher_state,
        host,
        &root,
        &root_str,
        is_recursive,
        sort_method,
    );
    let target_str = target_file.map(|t| normalize_path(&t.to_string_lossy()));
    Ok((root_str, target_str))
}

/// Sort `disk_entries`, cache `LAST_LISTING`, spawn the background metadata indexer using
/// windowed `select_nth_unstable_by_key`, and return the initial [`ScanResult`].
pub fn finalize_scan_directory<H: ScannerHost>(
    host: Arc<H>,
    root_str: String,
    target_str: Option<String>,
    is_recursive: bool,
    method: SortMethod,
    is_forced: bool,
    disk_entries: Vec<ImageInfo>,
) -> ScanResult {
    let mut images = disk_entries.clone();
    sort_images(&mut images, method);
    remember_listing(listing_key(&root_str, is_recursive, method), &images);

    let mut initial_index = 0;
    if let Some(ref target) = target_str {
        let target_ci = target.to_lowercase();
        if let Some(pos) = images
            .iter()
            .position(|img| img.path.to_lowercase() == target_ci)
        {
            initial_index = pos;
        }
    }

    let scan_id = CURRENT_SCAN_ID.fetch_add(1, Ordering::SeqCst) + 1;
    let root_str_clone = root_str.clone();
    let images_for_bg = images.clone();

    std::thread::spawn(move || {
        run_background_indexer(
            host.as_ref(),
            scan_id,
            &root_str_clone,
            is_recursive,
            is_forced,
            initial_index,
            disk_entries,
            images_for_bg,
        );
    });

    ScanResult {
        images,
        initial_index,
        folder: root_str,
    }
}

/// Background indexer body (also directly callable in unit tests).
#[allow(clippy::too_many_arguments)]
pub fn run_background_indexer(
    host: &dyn ScannerHost,
    scan_id: u64,
    root_str: &str,
    is_recursive: bool,
    is_forced: bool,
    initial_index: usize,
    disk_entries: Vec<ImageInfo>,
    images_for_bg: Vec<ImageInfo>,
) {
    let mut disk_slot = Some(disk_entries);
    let mut bg_slot = Some(images_for_bg);
    host.with_db(&mut |db_state| {
        let (Some(disk_entries), Some(images_for_bg)) = (disk_slot.take(), bg_slot.take()) else {
            return;
        };
        if CURRENT_SCAN_ID.load(Ordering::SeqCst) != scan_id {
            return;
        }

        let indexed_stats: HashMap<String, (u64, u64)> = db_state
            .read(|db| {
                Ok(db
                    .get_folder_stats(root_str, is_recursive)
                    .unwrap_or_default())
            })
            .unwrap_or_default()
            .into_iter()
            .map(|(k, v)| (normalize_path(&k).to_lowercase(), v))
            .collect();

        let disk_paths: HashSet<String> = disk_entries
            .iter()
            .map(|img| img.path.to_lowercase())
            .collect();
        let stale_paths: Vec<String> = indexed_stats
            .keys()
            .filter(|p| !disk_paths.contains(*p))
            .cloned()
            .collect();
        if !stale_paths.is_empty() {
            let _ = db_state.write(|db| db.delete_images(&stale_paths).map_err(|e| e.to_string()));
        }

        let mut remaining_needs: Vec<ImageInfo> = disk_entries
            .into_iter()
            .filter(|img| {
                if is_forced {
                    return true;
                }
                match indexed_stats.get(&img.path.to_lowercase()) {
                    Some(&(m, s)) => m != img.mtime || s != img.size,
                    None => true,
                }
            })
            .collect();

        if remaining_needs.is_empty() {
            return;
        }

        let path_to_index: HashMap<String, usize> = images_for_bg
            .iter()
            .enumerate()
            .map(|(i, img)| (img.path.to_lowercase(), i))
            .collect();
        CURRENT_FOCUS_INDEX.store(initial_index as u64, Ordering::SeqCst);

        let total = remaining_needs.len();
        host.emit(ScanEvent::IndexProgress(IndexProgress {
            total,
            current: 0,
            is_indexing: true,
        }));

        let mut processed_count = 0usize;
        let mut last_sort_focus: isize = -1000;
        let mut window_remaining: usize = 0;

        const CHUNK_SIZE: usize = 24;
        const WINDOW_SIZE: usize = CHUNK_SIZE * 8;
        const CHUNK_PAUSE: Duration = Duration::from_millis(4);
        const EVENT_INTERVAL: Duration = Duration::from_millis(120);
        let mut last_event = Instant::now() - EVENT_INTERVAL;

        while !remaining_needs.is_empty() {
            if CURRENT_SCAN_ID.load(Ordering::SeqCst) != scan_id {
                host.emit(ScanEvent::IndexProgress(IndexProgress {
                    total,
                    current: processed_count,
                    is_indexing: false,
                }));
                return;
            }

            let current_focus = CURRENT_FOCUS_INDEX.load(Ordering::SeqCst) as isize;
            if current_focus != last_sort_focus || window_remaining == 0 {
                let len = remaining_needs.len();
                if len > WINDOW_SIZE {
                    let split = len - WINDOW_SIZE;
                    remaining_needs.select_nth_unstable_by_key(split, |img| {
                        let pos = path_to_index
                            .get(&img.path.to_lowercase())
                            .copied()
                            .unwrap_or(0);
                        std::cmp::Reverse((pos as isize - current_focus).abs())
                    });
                    remaining_needs[split..].sort_unstable_by_key(|img| {
                        let pos = path_to_index
                            .get(&img.path.to_lowercase())
                            .copied()
                            .unwrap_or(0);
                        std::cmp::Reverse((pos as isize - current_focus).abs())
                    });
                    window_remaining = WINDOW_SIZE;
                } else {
                    remaining_needs.sort_unstable_by_key(|img| {
                        let pos = path_to_index
                            .get(&img.path.to_lowercase())
                            .copied()
                            .unwrap_or(0);
                        std::cmp::Reverse((pos as isize - current_focus).abs())
                    });
                    window_remaining = len;
                }
                last_sort_focus = current_focus;
            }

            let mut batch = Vec::with_capacity(CHUNK_SIZE);
            for _ in 0..CHUNK_SIZE {
                if let Some(img) = remaining_needs.pop() {
                    batch.push(img);
                    window_remaining = window_remaining.saturating_sub(1);
                } else {
                    break;
                }
            }
            if batch.is_empty() {
                break;
            }

            let results = read_metadata_chunk(&batch);
            let _ = db_state.write(|db| {
                db.insert_images_batch_with_dims(results)
                    .map_err(|e| e.to_string())
            });

            processed_count += batch.len();
            if last_event.elapsed() >= EVENT_INTERVAL {
                host.emit(ScanEvent::IndexProgress(IndexProgress {
                    total,
                    current: processed_count,
                    is_indexing: true,
                }));
                host.emit(ScanEvent::MetadataChunkUpdated);
                last_event = Instant::now();
            }
            std::thread::sleep(CHUNK_PAUSE);
        }

        host.emit(ScanEvent::MetadataChunkUpdated);
        host.emit(ScanEvent::IndexProgress(IndexProgress {
            total,
            current: total,
            is_indexing: false,
        }));
    });
}

/// Convenience async scan entry point for direct Rust callers (e.g. Phase 2 GPUI).
pub async fn scan_directory_impl<H: ScannerHost>(
    watcher_state: Arc<WatcherState>,
    host: Arc<H>,
    path: String,
    sort_method: Option<SortMethod>,
    recursive: Option<bool>,
    force_reindex: Option<bool>,
) -> Result<ScanResult, String> {
    let is_recursive = recursive.unwrap_or(false);
    let method = sort_method.unwrap_or(SortMethod::NameAsc);
    let is_forced = force_reindex.unwrap_or(false);

    let host_prep = Arc::clone(&host);
    let (root_str, target_str) = tokio::task::spawn_blocking(move || {
        prepare_scan_directory(&watcher_state, host_prep, &path, method, is_recursive)
    })
    .await
    .map_err(|e| e.to_string())??;

    let from_nas = match crate::nas_assist::list(&root_str, is_recursive).await {
        Some(Ok(listed)) => Some(listed),
        Some(Err(e)) => {
            log::warn!(
                "[nas] listing {} from the server failed ({}); walking the drive",
                root_str,
                e
            );
            None
        }
        None => None,
    };

    let depth = if is_recursive { 99 } else { 1 };
    let disk_entries = match from_nas {
        Some(listed) => listed,
        None => {
            let walk_root = root_str.clone();
            tokio::task::spawn_blocking(move || walk_complete_images(&walk_root, depth).0)
                .await
                .map_err(|e| e.to_string())?
        }
    };

    tokio::task::spawn_blocking(move || {
        if !host.is_current() {
            return Err("Scan superseded".to_string());
        }
        Ok(finalize_scan_directory(
            host,
            root_str,
            target_str,
            is_recursive,
            method,
            is_forced,
            disk_entries,
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The images in `paths` (files, and folders walked excluding `_Trash`/`_Keep`), indexing the
/// ones the library lacks with full `v3` metadata + dimensions.
pub fn scan_paths_blocking(
    db_state: &DbState,
    paths: Vec<String>,
    recursive: bool,
) -> Vec<ImageInfo> {
    let raw_paths: Vec<String> = paths
        .par_iter()
        .flat_map(|path| {
            let input_path = Path::new(path);
            if !input_path.exists() {
                return Vec::new();
            }
            if input_path.is_file() {
                if has_image_extension(input_path) {
                    return vec![normalize_path(&input_path.to_string_lossy())];
                }
                return Vec::new();
            }
            let depth = if recursive { 99 } else { 1 };
            WalkDir::new(input_path)
                .max_depth(depth)
                .into_iter()
                .filter_entry(|e| !is_excluded_subdir(e))
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_file() && has_image_extension(e.path()))
                .map(|entry| normalize_path(&entry.path().to_string_lossy()))
                .collect::<Vec<_>>()
        })
        .collect();

    let mut seen_paths: HashSet<String> = HashSet::new();
    let discovered_paths: Vec<String> = raw_paths
        .into_iter()
        .filter(|path| seen_paths.insert(normalize_path(path).to_lowercase()))
        .collect();

    if discovered_paths.is_empty() {
        return Vec::new();
    }

    let mut all_images = Vec::with_capacity(discovered_paths.len());
    let mut paths_to_stat = Vec::new();

    match db_state.read(|db| {
        Ok(db
            .get_images_by_paths(&discovered_paths)
            .unwrap_or_default())
    }) {
        Ok(indexed_data) => {
            let indexed_map: HashMap<String, ImageInfoWithTags> = indexed_data
                .into_iter()
                .map(|img| (normalize_path(&img.path).to_lowercase(), img))
                .collect();
            for path in discovered_paths {
                if let Some(indexed) = indexed_map.get(&path.to_lowercase()) {
                    all_images.push(ImageInfo {
                        path: indexed.path.clone(),
                        name: indexed.name.clone(),
                        mtime: indexed.mtime,
                        size: indexed.size,
                    });
                } else {
                    paths_to_stat.push(path);
                }
            }
        }
        Err(_) => paths_to_stat = discovered_paths,
    }

    if !paths_to_stat.is_empty() {
        let new_images: Vec<ImageInfo> = paths_to_stat
            .par_iter()
            .filter_map(|path| {
                let p = Path::new(path);
                let meta = p.metadata().ok()?;
                let mtime = meta
                    .modified()
                    .ok()?
                    .duration_since(UNIX_EPOCH)
                    .ok()?
                    .as_secs();
                Some(ImageInfo {
                    path: path.clone(),
                    name: p.file_name()?.to_string_lossy().to_string(),
                    mtime,
                    size: meta.len(),
                })
            })
            .collect();
        all_images.extend(new_images);
    }

    let path_strings: Vec<String> = all_images.iter().map(|img| img.path.clone()).collect();
    let needs_parsing: Vec<ImageInfo> = match db_state.read(|db| {
        Ok(db
            .get_indexed_stats_batch(&path_strings)
            .unwrap_or_default())
    }) {
        Ok(indexed_stats) => {
            let indexed_ci: HashMap<String, (u64, u64)> = indexed_stats
                .into_iter()
                .map(|(k, v)| (normalize_path(&k).to_lowercase(), v))
                .collect();
            all_images
                .iter()
                .filter(|img| match indexed_ci.get(&img.path.to_lowercase()) {
                    Some(&(m, s)) => m != img.mtime || s != img.size,
                    None => true,
                })
                .cloned()
                .collect()
        }
        Err(_) => Vec::new(),
    };

    for chunk in needs_parsing.chunks(RESCAN_INDEX_CHUNK) {
        let results: Vec<(&ImageInfo, ImageMetadata, u32, u32)> = chunk
            .par_iter()
            .map(|img| match extract_metadata(&img.path) {
                Ok(ex) => (img, ex.metadata, ex.width, ex.height),
                Err(_) => (img, ImageMetadata::default(), 0, 0),
            })
            .collect();
        let _ = db_state.write(|db| {
            db.insert_images_batch_with_dims(results)
                .map_err(|e| e.to_string())
        });
    }
    all_images
}

/// Filter `rows` to those still present on disk (checking in parallel outside DB locks) and
/// prune stale entries from SQLite.
pub fn keep_existing(db_state: &DbState, rows: Vec<ImageInfo>) -> Vec<ImageInfo> {
    let present: Vec<bool> = rows
        .par_iter()
        .map(|img| Path::new(&img.path).exists())
        .collect();
    let mut kept = Vec::with_capacity(rows.len());
    let mut stale = Vec::new();
    for (img, here) in rows.into_iter().zip(present) {
        if here {
            kept.push(img);
        } else {
            stale.push(img.path);
        }
    }
    if !stale.is_empty() {
        log::info!(
            "Search: forgetting {} image(s) no longer on disk.",
            stale.len()
        );
        let _ = db_state.write(|db| db.delete_images(&stale).map_err(|e| e.to_string()));
    }
    kept
}

pub fn get_filter_options_impl(db_state: &DbState, folder: &str) -> Result<FilterOptions, String> {
    db_state.read(|db| {
        let models = db.get_distinct_models(folder).map_err(|e| e.to_string())?;
        let samplers = db
            .get_distinct_samplers(folder)
            .map_err(|e| e.to_string())?;
        Ok(FilterOptions { models, samplers })
    })
}

pub fn search_images_impl(
    db_state: &DbState,
    folder: &str,
    query: &str,
) -> Result<Vec<ImageInfo>, String> {
    let rows = db_state.read(|db| db.search(folder, query).map_err(|e| e.to_string()))?;
    Ok(keep_existing(db_state, rows))
}

#[allow(clippy::too_many_arguments)]
pub fn search_advanced_images_impl(
    db_state: &DbState,
    folder: &str,
    query: &str,
    model: &str,
    sampler: &str,
    sort_method: SortMethod,
    recursive: bool,
    auth_folders: Option<Vec<String>>,
) -> Result<Vec<ImageInfo>, String> {
    let rows = db_state.read(|db| {
        match auth_folders.filter(|f| !f.is_empty()) {
            Some(folders) => db.search_advanced_multi(&folders, query, model, sampler, sort_method),
            None => db.search_advanced(folder, query, model, sampler, sort_method, recursive),
        }
        .map_err(|e| e.to_string())
    })?;
    Ok(keep_existing(db_state, rows))
}

pub fn search_similar_impl<F>(
    db_state: &DbState,
    auth_folders: &[String],
    current_image_path: &str,
    num_tags: usize,
    active_folder: Option<&str>,
    exclude_syntax_tokens: bool,
    filter_tags: F,
) -> Result<SimilarityResult, String>
where
    F: FnOnce(HashSet<String>) -> HashSet<String>,
{
    log::info!(
        "[Similarity Search] START: active_folder={:?}, current_image='{}', num_tags={}, auth_folders={:?}",
        active_folder,
        current_image_path,
        num_tags,
        auth_folders
    );

    if auth_folders.is_empty() {
        log::warn!("[Similarity Search] END: auth_folders is empty!");
        return Ok(SimilarityResult {
            images: Vec::new(),
            matched_tags: Vec::new(),
        });
    }

    let current_meta = db_state
        .read(|db| {
            db.get_metadata(current_image_path)
                .map_err(|e| e.to_string())
        })?
        .ok_or_else(|| "Current image metadata not found in database".to_string())?;

    let prompt = current_meta
        .prompt
        .ok_or_else(|| "Current image has no prompt/tags".to_string())?;
    if prompt.trim().is_empty() {
        log::warn!("[Similarity Search] END: Current image prompt/tags is empty!");
        return Err("Current image has empty prompt/tags".to_string());
    }

    let current_tags: HashSet<String> = split_prompt_tags(&prompt).into_iter().collect();
    log::info!(
        "[Similarity Search] Parsed tags ({} total): {:?}",
        current_tags.len(),
        current_tags
    );

    let mut filtered_tags = filter_tags(current_tags);
    if exclude_syntax_tokens {
        let before = filtered_tags.len();
        filtered_tags.retain(|t| !crate::paths::is_prompt_syntax_token(t));
        log::info!(
            "[Similarity Search] Dropped {} LoRA/embedding token(s) from consideration.",
            before - filtered_tags.len()
        );
    }
    log::info!(
        "[Similarity Search] Filtered tags ({} remaining): {:?}",
        filtered_tags.len(),
        filtered_tags
    );
    if filtered_tags.is_empty() {
        log::warn!("[Similarity Search] END: No tags remaining after applying filters!");
        return Ok(SimilarityResult {
            images: Vec::new(),
            matched_tags: Vec::new(),
        });
    }

    let keys: Vec<String> = filtered_tags
        .iter()
        .map(|t| t.trim().to_lowercase())
        .collect();
    let global_counts: HashMap<String, u32> =
        db_state.read(|db| db.get_tag_counts_for(&keys).map_err(|e| e.to_string()))?;

    let mut tag_freqs: Vec<(String, u32)> = filtered_tags
        .into_iter()
        .map(|tag| {
            let key = tag.trim().to_lowercase();
            let count = global_counts.get(&key).copied().unwrap_or(1);
            (tag, count)
        })
        .collect();

    let selected_tags: Vec<String> = if num_tags == 0 || tag_freqs.is_empty() {
        Vec::new()
    } else if num_tags < tag_freqs.len() {
        tag_freqs.select_nth_unstable_by_key(num_tags - 1, |&(_, count)| count);
        let top = &mut tag_freqs[..num_tags];
        top.sort_unstable_by_key(|&(_, count)| count);
        top.iter().map(|(tag, _)| tag.clone()).collect()
    } else {
        tag_freqs.sort_unstable_by_key(|&(_, count)| count);
        tag_freqs.into_iter().map(|(tag, _)| tag).collect()
    };
    log::info!(
        "[Similarity Search] Selected rarest tags: {:?}",
        selected_tags
    );

    if selected_tags.is_empty() {
        return Ok(SimilarityResult {
            images: Vec::new(),
            matched_tags: Vec::new(),
        });
    }

    let matched_images = db_state.read(|db| {
        db.search_similar_candidates(auth_folders, &selected_tags)
            .map_err(|e| e.to_string())
    })?;
    let candidates_count = matched_images.len();
    let matched_images = keep_existing(db_state, matched_images);

    log::info!(
        "[Similarity Search] END: matched {} similar images from {} candidates.",
        matched_images.len(),
        candidates_count
    );

    Ok(SimilarityResult {
        images: matched_images,
        matched_tags: selected_tags,
    })
}

pub fn get_batch_range_impl(
    db_state: &DbState,
    paths: &[String],
    current_index: usize,
) -> Result<(usize, usize), String> {
    if paths.is_empty() || current_index >= paths.len() {
        return Ok((current_index, current_index));
    }
    let current_path = Path::new(&paths[current_index]);
    let folder = current_path
        .parent()
        .map(|p| normalize_folder_scope(&p.to_string_lossy()));
    let cached_prompts =
        db_state.read(|db| Ok(folder.and_then(|f| db.get_folder_prompts(&f).ok())))?;
    let cached_prompts_ci: Option<HashMap<String, Option<String>>> = cached_prompts.map(|m| {
        m.into_iter()
            .map(|(k, v)| (normalize_path(&k).to_lowercase(), v))
            .collect()
    });

    let get_prompt = |index: usize| -> Option<String> {
        let norm = normalize_path(&paths[index]);
        if let Some(cache) = &cached_prompts_ci {
            if let Some(cached_val) = cache.get(&norm.to_lowercase()) {
                return cached_val.clone();
            }
        }
        crate::metadata::read_metadata(&norm)
            .ok()
            .and_then(|m| m.prompt)
    };

    let target_prompt = match get_prompt(current_index) {
        Some(p) => p,
        None => return Ok((current_index, current_index)),
    };
    let mut start = current_index;
    let mut end = current_index;
    while start > 0 {
        if let Some(p) = get_prompt(start - 1) {
            if p == target_prompt {
                start -= 1;
                continue;
            }
        }
        break;
    }
    while end < paths.len() - 1 {
        if let Some(p) = get_prompt(end + 1) {
            if p == target_prompt {
                end += 1;
                continue;
            }
        }
        break;
    }
    Ok((start, end))
}

struct FolderTags {
    key: String,
    generation: u64,
    built: Instant,
    tags: Vec<(String, String, usize)>,
}

fn folder_tags(prompts: &[String]) -> Vec<(String, String, usize)> {
    let mut counts: HashMap<String, (String, usize)> = HashMap::new();
    for prompt in prompts {
        let mut seen = HashSet::new();
        for tag in split_prompt_tags(prompt) {
            let shown = tag.trim().to_string();
            let lower = shown.to_lowercase();
            if lower.is_empty() || !seen.insert(lower.clone()) {
                continue;
            }
            counts.entry(lower).or_insert_with(|| (shown, 0)).1 += 1;
        }
    }
    let mut tags: Vec<_> = counts
        .into_iter()
        .map(|(lower, (shown, n))| (lower, shown, n))
        .collect();
    tags.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    tags
}

/// The five commonest tags starting with `prefix` (lowercased), the prefix itself left out.
fn tags_with_prefix(tags: &[(String, String, usize)], prefix: &str) -> Vec<(String, usize)> {
    let start = tags.partition_point(|(lower, _, _)| lower.as_str() < prefix);
    let mut hits: Vec<(String, usize)> = tags[start..]
        .iter()
        .take_while(|(lower, _, _)| lower.starts_with(prefix))
        .filter(|(lower, _, _)| lower != prefix)
        .map(|(_, shown, n)| (shown.clone(), *n))
        .collect();
    let cmp = |a: &(String, usize), b: &(String, usize)| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0));
    if hits.len() > 5 {
        hits.select_nth_unstable_by(4, cmp);
        hits.truncate(5);
    }
    hits.sort_unstable_by(cmp);
    hits
}

pub fn suggest_tags(
    db_state: &DbState,
    folder: &str,
    recursive: bool,
    prefix: &str,
) -> Result<Vec<(String, usize)>, String> {
    let key = format!(
        "{}|{}",
        normalize_folder_scope(folder).to_lowercase(),
        recursive
    );
    let generation = write_generation();
    {
        let cache = SUGGESTION_TAGS.lock().unwrap();
        if let Some(f) = cache.iter().find(|f| {
            f.key == key && (f.generation == generation || f.built.elapsed() < SUGGESTION_FRESH_FOR)
        }) {
            return Ok(tags_with_prefix(&f.tags, prefix));
        }
    }
    let prompts =
        db_state.read(|db| Ok(db.get_all_prompts(folder, recursive).unwrap_or_default()))?;
    let tags = folder_tags(&prompts);
    let hits = tags_with_prefix(&tags, prefix);
    let mut cache = SUGGESTION_TAGS.lock().unwrap();
    cache.retain(|f| f.key != key);
    cache.insert(
        0,
        FolderTags {
            key,
            generation,
            built: Instant::now(),
            tags,
        },
    );
    cache.truncate(SUGGESTION_FOLDERS);
    Ok(hits)
}

#[cfg(test)]
mod delta_tests {
    use super::*;

    fn img(p: &str, m: u64) -> ImageInfo {
        ImageInfo {
            path: p.to_string(),
            name: p.rsplit('/').next().unwrap().to_string(),
            mtime: m,
            size: 10,
        }
    }

    fn apply(list: &[ImageInfo], d: &FolderDelta) -> Vec<ImageInfo> {
        let gone: HashSet<&str> = d.removed.iter().map(|s| s.as_str()).collect();
        let mut out: Vec<ImageInfo> = list
            .iter()
            .filter(|i| !gone.contains(i.path.as_str()))
            .cloned()
            .collect();
        for (idx, i) in &d.added {
            let at = (*idx).min(out.len());
            out.insert(at, i.clone());
        }
        out
    }

    fn paths(l: &[ImageInfo]) -> Vec<&str> {
        l.iter().map(|i| i.path.as_str()).collect()
    }

    #[test]
    fn a_new_image_is_sent_alone_and_lands_in_place() {
        let prev = vec![img("F/a.png", 1), img("F/c.png", 3)];
        let next = vec![img("F/a.png", 1), img("F/b.png", 2), img("F/c.png", 3)];
        let d = listing_delta("F", &prev, &next).unwrap();
        assert!(d.removed.is_empty());
        assert_eq!(d.added.len(), 1);
        let got = apply(&prev, &d);
        assert_eq!(paths(&got), vec!["F/a.png", "F/b.png", "F/c.png"]);
        assert_eq!((got.len(), listing_checksum(&got)), (d.total, d.checksum));
    }

    #[test]
    fn removals_and_changed_files_apply_to_the_same_listing() {
        let prev = vec![img("F/c.png", 3), img("F/b.png", 2), img("F/a.png", 1)];
        let next = vec![img("F/b.png", 9), img("F/d.png", 4), img("F/a.png", 1)];
        let d = listing_delta("F", &prev, &next).unwrap();
        let got = apply(&prev, &d);
        assert_eq!(
            got.iter()
                .map(|i| (i.path.as_str(), i.mtime))
                .collect::<Vec<_>>(),
            vec![("F/b.png", 9), ("F/d.png", 4), ("F/a.png", 1)]
        );
        assert_eq!(listing_checksum(&got), d.checksum);
    }

    #[test]
    fn no_change_sends_nothing_and_a_stale_list_is_detectable() {
        let prev = vec![img("F/a.png", 1), img("F/b.png", 2)];
        assert!(listing_delta("F", &prev, &prev).is_none());
        let reordered = vec![img("F/b.png", 2), img("F/a.png", 1)];
        assert_eq!(
            paths(&apply(
                &prev,
                &listing_delta("F", &prev, &reordered).unwrap()
            )),
            vec!["F/b.png", "F/a.png"]
        );
        let next = vec![img("F/a.png", 1), img("F/b.png", 2), img("F/c.png", 3)];
        let d = listing_delta("F", &prev, &next).unwrap();
        let stale = apply(&[img("F/a.png", 1)], &d);
        assert!(stale.len() != d.total || listing_checksum(&stale) != d.checksum);
    }

    #[test]
    fn checksum_of_a_known_path() {
        assert_eq!(listing_checksum(&[img("E:/출력/a.png", 1)]), 0xa7ea_5459);
    }
}

#[cfg(test)]
mod rescan_worker_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn events_coalesce_and_the_worker_stops_with_the_watcher() {
        let queue = RescanQueue::new();
        let runs = Arc::new(AtomicUsize::new(0));
        let r = runs.clone();
        let worker = spawn_rescan_worker(queue.clone(), Duration::from_millis(30), move || {
            r.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(60));
        });
        let stop = StopOnDrop::new(queue.clone(), None);

        let start = Instant::now();
        let mut marks = 0usize;
        while start.elapsed() < Duration::from_millis(200) || marks < 200 {
            queue.mark_dirty();
            marks += 1;
            std::hint::spin_loop();
        }
        let burst = start.elapsed();
        std::thread::sleep(Duration::from_millis(400));
        let after_burst = runs.load(Ordering::SeqCst);
        let ceiling = burst.as_millis() as usize / 90 + 2;
        assert!(
            (1..=ceiling).contains(&after_burst),
            "{after_burst} rescans for a {burst:?} burst (ceiling {ceiling})"
        );
        assert!(
            after_burst * 10 < marks,
            "{after_burst} rescans for {marks} events"
        );

        let wait_for = |n: usize| {
            let start = Instant::now();
            while runs.load(Ordering::SeqCst) < n && start.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(2));
            }
            runs.load(Ordering::SeqCst)
        };
        queue.mark_dirty();
        assert!(wait_for(after_burst + 1) > after_burst);
        queue.mark_dirty();
        let total = wait_for(after_burst + 2);
        assert!(total >= after_burst + 2);

        drop(stop);
        worker.join().unwrap();
    }
}

#[cfg(test)]
mod suggestion_tests {
    use super::*;

    #[test]
    fn commonest_tags_with_the_prefix_come_first() {
        let prompts = vec![
            "smile, blue sky".to_string(),
            "Smile, blush, smile".to_string(),
            "smiling, blue eyes, blue sky".to_string(),
        ];
        let tags = folder_tags(&prompts);
        assert_eq!(
            tags_with_prefix(&tags, "smi"),
            vec![("smile".to_string(), 2), ("smiling".to_string(), 1)]
        );
        assert_eq!(
            tags_with_prefix(&tags, "blue"),
            vec![("blue sky".to_string(), 2), ("blue eyes".to_string(), 1)]
        );
        assert_eq!(
            tags_with_prefix(&tags, "smile"),
            Vec::<(String, usize)>::new()
        );
        assert!(tags_with_prefix(&tags, "zzz").is_empty());
    }

    #[test]
    fn at_most_five_are_suggested() {
        let prompts: Vec<String> = (0..9).map(|i| format!("tag{i}")).collect();
        assert_eq!(tags_with_prefix(&folder_tags(&prompts), "tag").len(), 5);
    }
}

#[cfg(test)]
mod scanner_regression_tests {
    use super::*;
    use crate::db::DB;
    use img_parts::png::{Png, PngChunk};
    use std::fs;
    use tempfile::tempdir;

    static LISTING_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn write_test_png(path: &Path, w: u32, h: u32, prompt: &str) {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        let mut raw = Vec::new();
        image::RgbImage::new(w, h)
            .write_to(&mut std::io::Cursor::new(&mut raw), image::ImageFormat::Png)
            .unwrap();
        let mut png = Png::from_bytes(raw.into()).unwrap();
        let mut payload = Vec::from(b"parameters\0".as_slice());
        payload.extend_from_slice(prompt.as_bytes());
        png.chunks_mut()
            .insert(1, PngChunk::new(*b"tEXt", payload.into()));
        let mut out = Vec::new();
        png.encoder().write_to(&mut out).unwrap();
        fs::write(path, out).unwrap();
        // Set mtime > 3s ago so `is_complete_image` immediately accepts it
        let old = std::time::SystemTime::now() - Duration::from_secs(10);
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(old))
            .unwrap();
    }

    #[test]
    fn watcher_state_preserved_on_failure_and_skipped_on_sort_only_change() {
        let dir = tempdir().unwrap();
        let good = dir.path().join("good");
        let missing = dir.path().join("does_not_exist");
        fs::create_dir_all(&good).unwrap();
        let good_scope = normalize_folder_scope(&good.to_string_lossy());

        let watcher = Arc::new(WatcherState::default());
        let db = Arc::new(DbState::with(DB::open(&dir.path().join("t.db")).unwrap()));
        let host = Arc::new(DirectScannerHost {
            watcher: Arc::clone(&watcher),
            db,
            sink: None,
        });

        update_watcher_for_scan(
            &watcher,
            Arc::clone(&host),
            &good,
            &good_scope,
            false,
            SortMethod::NameAsc,
        );
        assert!(watcher.0.lock().unwrap().watcher.is_some());
        assert_eq!(
            watcher.0.lock().unwrap().current_path.as_deref(),
            Some(good_scope.as_str())
        );

        // Sort-only change preserves the existing watcher without error and updates current_sort.
        update_watcher_for_scan(
            &watcher,
            Arc::clone(&host),
            &good,
            &good_scope,
            false,
            SortMethod::Newest,
        );
        assert_eq!(
            watcher.0.lock().unwrap().current_sort,
            Some(SortMethod::Newest)
        );
        assert!(watcher.0.lock().unwrap().watcher.is_some());

        // Watcher failure on a missing directory must NOT clear ws.watcher or ws.current_path!
        let missing_scope = normalize_folder_scope(&missing.to_string_lossy());
        update_watcher_for_scan(
            &watcher,
            host,
            &missing,
            &missing_scope,
            false,
            SortMethod::NameAsc,
        );
        let ws = watcher.0.lock().unwrap();
        assert!(ws.watcher.is_some(), "existing watcher must survive error");
        assert_eq!(ws.current_path.as_deref(), Some(good_scope.as_str()));
    }

    #[test]
    fn recursive_walk_and_scan_paths_exclude_trash_and_keep_subdirs() {
        let dir = tempdir().unwrap();
        let lib = dir.path().join("lib");
        write_test_png(&lib.join("a.png"), 10, 10, "1girl");
        write_test_png(&lib.join("sub/b.png"), 12, 12, "1girl, smile");
        write_test_png(&lib.join("_Trash/x.png"), 10, 10, "trash");
        write_test_png(&lib.join("_Keep/y.png"), 10, 10, "keep");

        let (listed, _) = walk_complete_images(&lib.to_string_lossy(), 99);
        assert_eq!(listed.len(), 2);
        assert!(listed
            .iter()
            .all(|i| !i.path.contains("_Trash") && !i.path.contains("_Keep")));

        // Opening _Trash directly (`depth == 0`) still works!
        let (trash_listed, _) = walk_complete_images(&lib.join("_Trash").to_string_lossy(), 99);
        assert_eq!(trash_listed.len(), 1);

        // scan_paths_blocking also excludes _Trash/_Keep and populates v3 dimensions + tags
        let db = DbState::with(DB::open(&dir.path().join("sp.db")).unwrap());
        let scanned = scan_paths_blocking(&db, vec![lib.to_string_lossy().to_string()], true);
        assert_eq!(scanned.len(), 2);
        db.read(|conn| {
            let (w, h): (i64, i64) = conn
                .conn
                .query_row(
                    "SELECT width, height FROM images WHERE name = 'b.png'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(|e| e.to_string())?;
            assert_eq!((w, h), (12, 12));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn incremental_watcher_rescan_updates_listing_delta_and_sqlite_without_full_walk() {
        let _listing_guard = LISTING_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempdir().unwrap();
        let lib = dir.path().join("watch");
        let a = lib.join("a.png");
        let b = lib.join("b.png");
        write_test_png(&a, 16, 16, "1girl, cat");
        write_test_png(&b, 16, 16, "1girl, dog");

        let db = Arc::new(DbState::with(DB::open(&dir.path().join("inc.db")).unwrap()));
        let watcher = Arc::new(WatcherState::default());
        let events: Arc<Mutex<Vec<ScanEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let ev_clone = Arc::clone(&events);
        let host = Arc::new(DirectScannerHost {
            watcher: Arc::clone(&watcher),
            db: Arc::clone(&db),
            sink: Some(Arc::new(move |ev| {
                ev_clone.lock().unwrap().push(ev);
            })),
        });

        // Simulate trailing slash in folder_str vs normalized watcher current_path
        let folder_str = normalize_folder_scope(&format!("{}/", lib.to_string_lossy()));
        {
            let mut ws = watcher.0.lock().unwrap();
            ws.current_path = Some(folder_str.clone());
            ws.current_recursive = Some(true);
            ws.current_sort = Some(SortMethod::NameAsc);
        }

        let (initial_imgs, _) = walk_complete_images(&folder_str, 99);
        let mut sorted = initial_imgs.clone();
        sort_images(&mut sorted, SortMethod::NameAsc);
        let key = listing_key(&folder_str, true, SortMethod::NameAsc);
        remember_listing(key.clone(), &sorted);
        // Seed DB with a and b
        scan_paths_blocking(&db, vec![folder_str.clone()], true);

        // Add c.png and delete a.png, then deliver incremental event_paths
        let c = lib.join("sub/c.png");
        write_test_png(&c, 24, 20, "1girl, <lora:foo,bar:1.0>, fox");
        fs::remove_file(&a).unwrap();

        rescan_watched_folder_with_batch(
            host.as_ref(),
            &folder_str,
            &folder_str,
            false,
            vec![a.clone(), c.clone(), lib.join("_Trash/ignored.png")],
        );

        let recorded = events.lock().unwrap().clone();
        let delta = recorded
            .iter()
            .find_map(|e| match e {
                ScanEvent::FolderDelta(d) => Some(d.clone()),
                _ => None,
            })
            .expect("expected incremental FolderDelta event");

        assert_eq!(delta.removed, vec![normalize_path(&a.to_string_lossy())]);
        assert_eq!(delta.added.len(), 1);
        assert_eq!(delta.added[0].1.name, "c.png");
        assert_eq!(delta.total, 2);

        // Verify checksum matches applying delta to initial `sorted`
        let gone: HashSet<&str> = delta.removed.iter().map(|s| s.as_str()).collect();
        let mut applied: Vec<ImageInfo> = sorted
            .into_iter()
            .filter(|i| !gone.contains(i.path.as_str()))
            .collect();
        for (idx, info) in &delta.added {
            let at = (*idx).min(applied.len());
            applied.insert(at, info.clone());
        }
        assert_eq!(listing_checksum(&applied), delta.checksum);

        // Verify SQLite updated for removal + upsert (including width/height/tags)
        db.read(|conn| {
            let stats = conn.get_folder_stats(&folder_str, true).unwrap();
            assert_eq!(stats.len(), 2);
            let c_norm = normalize_path(&c.to_string_lossy());
            let (w, h, bkey): (i64, i64, i64) = conn
                .conn
                .query_row(
                    "SELECT width, height, batch_key FROM images WHERE path = ?1 COLLATE NOCASE",
                    rusqlite::params![c_norm],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(|e| e.to_string())?;
            assert_eq!((w, h), (24, 20));
            assert_ne!(bkey, 0);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn background_indexer_and_similarity_search_populate_v3_and_use_selection() {
        let _listing_guard = LISTING_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempdir().unwrap();
        let lib = dir.path().join("idx");
        for i in 0..5 {
            write_test_png(
                &lib.join(format!("img_{i}.png")),
                20 + i,
                10 + i,
                &format!("1girl, <lora:foo,bar:1.0>, common_tag, rare_{i}"),
            );
        }
        let folder_str = normalize_folder_scope(&lib.to_string_lossy());
        let (entries, _) = walk_complete_images(&folder_str, 1);
        let mut sorted = entries.clone();
        sort_images(&mut sorted, SortMethod::NameAsc);

        let db = Arc::new(DbState::with(DB::open(&dir.path().join("bg.db")).unwrap()));
        let watcher = Arc::new(WatcherState::default());
        let host = DirectScannerHost {
            watcher,
            db: Arc::clone(&db),
            sink: None,
        };

        let scan_id = CURRENT_SCAN_ID.fetch_add(1, Ordering::SeqCst) + 1;
        run_background_indexer(
            &host,
            scan_id,
            &folder_str,
            false,
            false,
            2,
            entries,
            sorted.clone(),
        );

        db.read(|conn| {
            let count: i64 = conn
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM images WHERE width > 0 AND height > 0 AND batch_key > 0",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?;
            assert_eq!(count, 5);
            Ok(())
        })
        .unwrap();

        let sim = search_similar_impl(
            &db,
            std::slice::from_ref(&folder_str),
            &sorted[0].path,
            2,
            Some(&folder_str),
            false,
            |tags| tags,
        )
        .unwrap();
        assert_eq!(sim.matched_tags.len(), 2);
        assert!(!sim.images.is_empty());
    }

    #[test]
    fn rescan_falls_back_to_full_when_deleted_dir_ends_with_image_extension() {
        let _listing_guard = LISTING_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempdir().unwrap();
        let lib = dir.path().join("watch_weird");
        let weird_dir = lib.join("subdir.png");
        let nested = weird_dir.join("nested.png");
        let keeper = lib.join("keep.png");
        write_test_png(&keeper, 16, 16, "1girl, keep");
        write_test_png(&nested, 16, 16, "1girl, nested");

        let db = Arc::new(DbState::with(
            DB::open(&dir.path().join("weird.db")).unwrap(),
        ));
        let watcher = Arc::new(WatcherState::default());
        let events: Arc<Mutex<Vec<ScanEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let ev_clone = Arc::clone(&events);
        let host = Arc::new(DirectScannerHost {
            watcher: Arc::clone(&watcher),
            db: Arc::clone(&db),
            sink: Some(Arc::new(move |ev| {
                ev_clone.lock().unwrap().push(ev);
            })),
        });

        let folder_str = normalize_folder_scope(&lib.to_string_lossy());
        {
            let mut ws = watcher.0.lock().unwrap();
            ws.current_path = Some(folder_str.clone());
            ws.current_recursive = Some(true);
            ws.current_sort = Some(SortMethod::NameAsc);
        }

        let (initial_imgs, _) = walk_complete_images(&folder_str, 99);
        assert_eq!(initial_imgs.len(), 2);
        let mut sorted = initial_imgs;
        sort_images(&mut sorted, SortMethod::NameAsc);
        let key = listing_key(&folder_str, true, SortMethod::NameAsc);
        remember_listing(key, &sorted);
        scan_paths_blocking(&db, vec![folder_str.clone()], true);

        // Delete the directory whose name ends in `.png`.
        fs::remove_dir_all(&weird_dir).unwrap();

        rescan_watched_folder_with_batch(
            host.as_ref(),
            &folder_str,
            &folder_str,
            false,
            vec![weird_dir],
        );

        let nested_norm = normalize_path(&nested.to_string_lossy());
        let delta = events
            .lock()
            .unwrap()
            .iter()
            .find_map(|e| match e {
                ScanEvent::FolderDelta(d) => Some(d.clone()),
                _ => None,
            })
            .expect("expected FolderDelta removing nested image");
        assert_eq!(delta.removed, vec![nested_norm]);
        assert_eq!(delta.total, 1);

        db.read(|conn| {
            let stats = conn.get_folder_stats(&folder_str, true).unwrap();
            assert_eq!(stats.len(), 1);
            assert!(stats.contains_key(&normalize_path(&keeper.to_string_lossy())));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn scan_paths_blocking_deduplicates_mixed_case_and_slash_inputs() {
        let dir = tempdir().unwrap();
        let lib = dir.path().join("dedup");
        let a = lib.join("alpha.png");
        let b = lib.join("sub/Beta.PNG");
        write_test_png(&a, 10, 10, "1girl");
        write_test_png(&b, 12, 12, "smile");

        let db = DbState::with(DB::open(&dir.path().join("dedup.db")).unwrap());
        let a_win = a.to_string_lossy().replace('/', "\\");
        let a_fwd_lower = normalize_path(&a_win).to_lowercase();
        let lib_fwd = normalize_path(&lib.to_string_lossy());
        let b_fwd = normalize_path(&b.to_string_lossy());

        let imgs = scan_paths_blocking(&db, vec![a_win, a_fwd_lower, lib_fwd, b_fwd], true);
        assert_eq!(imgs.len(), 2);
        db.read(|conn| {
            let paths = conn
                .get_all_paths_in_folder(&normalize_folder_scope(&lib.to_string_lossy()), true)
                .map_err(|e| e.to_string())?;
            assert_eq!(paths.len(), 2);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn consecutive_same_scope_scans_deliver_live_watcher_delta_to_latest_host() {
        use std::sync::atomic::AtomicUsize;

        let _listing_guard = LISTING_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempdir().unwrap();
        let lib = dir.path().join("same_scope_watch");
        let first = lib.join("01_alpha.png");
        write_test_png(&first, 16, 16, "1girl, alpha");
        let folder_str = normalize_folder_scope(&lib.to_string_lossy());

        let db = Arc::new(DbState::with(
            DB::open(&dir.path().join("watch.db")).unwrap(),
        ));
        let watcher = Arc::new(WatcherState::default());
        let active_gen = Arc::new(AtomicU64::new(1));
        let dropped_stale = Arc::new(AtomicUsize::new(0));
        let gen1_index_done = Arc::new(AtomicBool::new(false));
        let gen2_deltas = Arc::new(Mutex::new(Vec::<FolderDelta>::new()));
        let gen3_deltas = Arc::new(Mutex::new(Vec::<FolderDelta>::new()));
        let gen3_meta_chunks = Arc::new(AtomicUsize::new(0));

        let make_gen_host = |host_gen: u64,
                             deltas_out: Arc<Mutex<Vec<FolderDelta>>>,
                             meta_out: Arc<AtomicUsize>,
                             index_done_out: Option<Arc<AtomicBool>>| {
            let active_gen = Arc::clone(&active_gen);
            let dropped_stale = Arc::clone(&dropped_stale);
            Arc::new(DirectScannerHost {
                watcher: Arc::clone(&watcher),
                db: Arc::clone(&db),
                sink: Some(Arc::new(move |ev| {
                    if active_gen.load(Ordering::Acquire) != host_gen {
                        if matches!(ev, ScanEvent::FolderDelta(_) | ScanEvent::FolderUpdated(_)) {
                            dropped_stale.fetch_add(1, Ordering::SeqCst);
                        }
                        return;
                    }
                    match ev {
                        ScanEvent::FolderDelta(d) => deltas_out.lock().unwrap().push(d),
                        ScanEvent::MetadataChunkUpdated => {
                            meta_out.fetch_add(1, Ordering::SeqCst);
                        }
                        ScanEvent::IndexProgress(p) if !p.is_indexing => {
                            if let Some(flag) = &index_done_out {
                                flag.store(true, Ordering::Release);
                            }
                        }
                        _ => {}
                    }
                })),
            })
        };

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        // Scan 1: NameAsc with host1 (gen 1)
        let host1 = make_gen_host(
            1,
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(AtomicUsize::new(0)),
            Some(Arc::clone(&gen1_index_done)),
        );
        let r1 = rt
            .block_on(scan_directory_impl(
                Arc::clone(&watcher),
                host1,
                folder_str.clone(),
                Some(SortMethod::NameAsc),
                Some(false),
                Some(false),
            ))
            .unwrap();
        assert_eq!(r1.images.len(), 1);

        // Wait deterministically for Scan 1's detached background indexer to finish so it cannot
        // race subsequent scans and `01_alpha.png` is committed to `watch.db` (making Scan 2/3
        // background indexing a no-op).
        let idx_deadline = Instant::now() + Duration::from_secs(6);
        while !gen1_index_done.load(Ordering::Acquire) && Instant::now() < idx_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            gen1_index_done.load(Ordering::Acquire),
            "Scan 1 background indexer must finish before Scan 2 starts"
        );

        // Scan 2: same folder & recursive=false, SortMethod changed to Newest (gen 2)
        active_gen.store(2, Ordering::Release);
        let host2 = make_gen_host(
            2,
            Arc::clone(&gen2_deltas),
            Arc::new(AtomicUsize::new(0)),
            None,
        );
        let r2 = rt
            .block_on(scan_directory_impl(
                Arc::clone(&watcher),
                host2,
                folder_str.clone(),
                Some(SortMethod::Newest),
                Some(false),
                Some(false),
            ))
            .unwrap();
        assert_eq!(r2.images.len(), 1);

        // Scan 3: same folder, same recursive=false, same SortMethod::Newest (ReloadFolder equivalent, gen 3)
        active_gen.store(3, Ordering::Release);
        let host3 = make_gen_host(
            3,
            Arc::clone(&gen3_deltas),
            Arc::clone(&gen3_meta_chunks),
            None,
        );
        let r3 = rt
            .block_on(scan_directory_impl(
                Arc::clone(&watcher),
                host3,
                folder_str.clone(),
                Some(SortMethod::Newest),
                Some(false),
                Some(false),
            ))
            .unwrap();
        assert_eq!(r3.images.len(), 1);

        // Wait past RESCAN_SETTLE (300ms) so any initial OS watcher burst settles before resetting
        // stale counters and triggering the live file addition.
        std::thread::sleep(RESCAN_SETTLE + Duration::from_millis(100));
        dropped_stale.store(0, Ordering::SeqCst);
        let second = lib.join("02_beta.png");
        write_test_png(&second, 20, 20, "1girl, beta");

        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            let got_add = gen3_deltas
                .lock()
                .unwrap()
                .iter()
                .any(|d| d.added.iter().any(|(_, i)| i.name == "02_beta.png") && d.total == 2);
            if got_add && gen3_meta_chunks.load(Ordering::SeqCst) >= 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        assert!(
            gen3_deltas
                .lock()
                .unwrap()
                .iter()
                .any(|d| d.added.iter().any(|(_, i)| i.name == "02_beta.png") && d.total == 2),
            "expected latest host3 (gen=3) to receive live FolderDelta for 02_beta.png; gen2_deltas={:?}, dropped_stale={}",
            gen2_deltas.lock().unwrap(),
            dropped_stale.load(Ordering::SeqCst)
        );
        assert!(
            gen3_meta_chunks.load(Ordering::SeqCst) >= 1,
            "expected MetadataChunkUpdated on host3 after live file add"
        );
        assert_eq!(
            dropped_stale.load(Ordering::SeqCst),
            0,
            "superseded host1/host2 sinks must not receive live watcher callbacks after host3 took over"
        );

        // Delete 01_alpha.png and confirm removal delta also arrives on host3.
        fs::remove_file(&first).unwrap();
        let deadline_del = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline_del {
            let got_rem = gen3_deltas
                .lock()
                .unwrap()
                .iter()
                .any(|d| !d.removed.is_empty() && d.total == 1);
            if got_rem {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            gen3_deltas.lock().unwrap().iter().any(|d| d
                .removed
                .iter()
                .any(|p| p.ends_with("01_alpha.png"))
                && d.total == 1),
            "expected FolderDelta removing 01_alpha.png on host3"
        );
    }

    #[test]
    fn scope_change_drops_superseded_watcher_events_and_switches_to_new_scope() {
        let _listing_guard = LISTING_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempdir().unwrap();
        let folder_a = dir.path().join("folder_a");
        let folder_b = dir.path().join("folder_b");
        write_test_png(&folder_a.join("a1.png"), 16, 16, "1girl, a1");
        write_test_png(&folder_b.join("b1.png"), 16, 16, "1girl, b1");

        let norm_a = normalize_folder_scope(&folder_a.to_string_lossy());
        let norm_b = normalize_folder_scope(&folder_b.to_string_lossy());

        let db = Arc::new(DbState::with(
            DB::open(&dir.path().join("scope.db")).unwrap(),
        ));
        let watcher = Arc::new(WatcherState::default());
        let events_a = Arc::new(Mutex::new(Vec::<ScanEvent>::new()));
        let events_b = Arc::new(Mutex::new(Vec::<ScanEvent>::new()));

        let host_a = Arc::new(DirectScannerHost {
            watcher: Arc::clone(&watcher),
            db: Arc::clone(&db),
            sink: Some(Arc::new({
                let events_a = Arc::clone(&events_a);
                move |ev| events_a.lock().unwrap().push(ev)
            })),
        });
        let host_b = Arc::new(DirectScannerHost {
            watcher: Arc::clone(&watcher),
            db: Arc::clone(&db),
            sink: Some(Arc::new({
                let events_b = Arc::clone(&events_b);
                move |ev| events_b.lock().unwrap().push(ev)
            })),
        });

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(scan_directory_impl(
            Arc::clone(&watcher),
            host_a,
            norm_a.clone(),
            Some(SortMethod::NameAsc),
            Some(false),
            Some(false),
        ))
        .unwrap();

        rt.block_on(scan_directory_impl(
            Arc::clone(&watcher),
            host_b,
            norm_b.clone(),
            Some(SortMethod::NameAsc),
            Some(false),
            Some(false),
        ))
        .unwrap();

        events_a.lock().unwrap().clear();
        events_b.lock().unwrap().clear();
        std::thread::sleep(Duration::from_millis(80));

        // Mutate stale folder_a and active folder_b; only folder_b delta should be delivered.
        write_test_png(&folder_a.join("a2_stale.png"), 16, 16, "1girl, stale");
        write_test_png(&folder_b.join("b2_live.png"), 16, 16, "1girl, live");

        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            let got_b = events_b.lock().unwrap().iter().any(|ev| {
                matches!(ev, ScanEvent::FolderDelta(d) if d.added.iter().any(|(_, i)| i.name == "b2_live.png"))
            });
            if got_b {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        assert!(
            events_b.lock().unwrap().iter().any(|ev| {
                matches!(ev, ScanEvent::FolderDelta(d) if d.added.iter().any(|(_, i)| i.name == "b2_live.png"))
            }),
            "active folder_b watcher must deliver FolderDelta for b2_live.png"
        );
        assert!(
            !events_a.lock().unwrap().iter().any(|ev| {
                matches!(ev, ScanEvent::FolderDelta(_) | ScanEvent::FolderUpdated(_))
            }),
            "stale folder_a watcher must NOT deliver FolderDelta/FolderUpdated after switching to folder_b"
        );
    }

    #[test]
    fn same_scope_superseded_host_does_not_clobber_active_slot_or_sort() {
        use std::sync::atomic::AtomicUsize;

        struct TestGenHost {
            inner: DirectScannerHost,
            gen_id: u64,
            active_gen: Arc<AtomicU64>,
            pause_first_check:
                Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
        }

        impl ScannerHost for TestGenHost {
            fn watcher_snapshot(&self, folder_str: &str) -> Option<(bool, SortMethod)> {
                self.inner.watcher_snapshot(folder_str)
            }

            fn with_db(&self, f: &mut dyn FnMut(&DbState)) {
                self.inner.with_db(f);
            }

            fn emit(&self, event: ScanEvent) {
                self.inner.emit(event);
            }

            fn is_current(&self) -> bool {
                if let Some((tx, rx)) = self.pause_first_check.lock().unwrap().take() {
                    let _ = tx.send(());
                    let _ = rx.recv();
                    return true;
                }
                self.active_gen.load(Ordering::Acquire) == self.gen_id
            }
        }

        let _listing_guard = LISTING_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempdir().unwrap();
        let lib = dir.path().join("toctou_same_scope");
        let first = lib.join("01_alpha.png");
        write_test_png(&first, 16, 16, "1girl, alpha");
        let folder_str = normalize_folder_scope(&lib.to_string_lossy());

        let db = Arc::new(DbState::with(
            DB::open(&dir.path().join("toctou.db")).unwrap(),
        ));
        let watcher = Arc::new(WatcherState::default());
        let active_gen = Arc::new(AtomicU64::new(1));

        let host1 = Arc::new(TestGenHost {
            inner: DirectScannerHost {
                watcher: Arc::clone(&watcher),
                db: Arc::clone(&db),
                sink: None,
            },
            gen_id: 1,
            active_gen: Arc::clone(&active_gen),
            pause_first_check: Mutex::new(None),
        });

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        // Install initial live watcher for `folder_str` (`same_scope` baseline).
        rt.block_on(scan_directory_impl(
            Arc::clone(&watcher),
            host1,
            folder_str.clone(),
            Some(SortMethod::NameAsc),
            Some(false),
            Some(false),
        ))
        .unwrap();

        // Prepare superseded host2 (gen 2, SortMethod::Newest) that passes the unlocked pre-check
        // while active_gen == 2, then blocks before acquiring `watcher.0.lock()`.
        active_gen.store(2, Ordering::Release);
        let host2_events = Arc::new(Mutex::new(Vec::<ScanEvent>::new()));
        let (precheck_tx, precheck_rx) = std::sync::mpsc::channel::<()>();
        let (proceed_tx, proceed_rx) = std::sync::mpsc::channel::<()>();
        let host2 = Arc::new(TestGenHost {
            inner: DirectScannerHost {
                watcher: Arc::clone(&watcher),
                db: Arc::clone(&db),
                sink: Some(Arc::new({
                    let host2_events = Arc::clone(&host2_events);
                    move |ev| host2_events.lock().unwrap().push(ev)
                })),
            },
            gen_id: 2,
            active_gen: Arc::clone(&active_gen),
            pause_first_check: Mutex::new(Some((precheck_tx, proceed_rx))),
        });

        let stale_thread = {
            let watcher = Arc::clone(&watcher);
            let host2 = Arc::clone(&host2);
            let lib = lib.clone();
            let folder_str = folder_str.clone();
            std::thread::spawn(move || {
                update_watcher_for_scan(
                    &watcher,
                    host2,
                    &lib,
                    &folder_str,
                    false,
                    SortMethod::Newest,
                );
            })
        };

        // Wait until host2 has passed `if !host.is_current()` before `watcher.0.lock()`.
        precheck_rx.recv().unwrap();

        // Meanwhile, newer active host3 (gen 3, SortMethod::Oldest) wins and installs itself.
        active_gen.store(3, Ordering::Release);
        let host3_deltas = Arc::new(Mutex::new(Vec::<FolderDelta>::new()));
        let host3_meta = Arc::new(AtomicUsize::new(0));
        let host3 = Arc::new(TestGenHost {
            inner: DirectScannerHost {
                watcher: Arc::clone(&watcher),
                db: Arc::clone(&db),
                sink: Some(Arc::new({
                    let host3_deltas = Arc::clone(&host3_deltas);
                    let host3_meta = Arc::clone(&host3_meta);
                    move |ev| match ev {
                        ScanEvent::FolderDelta(d) => host3_deltas.lock().unwrap().push(d),
                        ScanEvent::MetadataChunkUpdated => {
                            host3_meta.fetch_add(1, Ordering::SeqCst);
                        }
                        _ => {}
                    }
                })),
            },
            gen_id: 3,
            active_gen: Arc::clone(&active_gen),
            pause_first_check: Mutex::new(None),
        });
        rt.block_on(scan_directory_impl(
            Arc::clone(&watcher),
            Arc::clone(&host3),
            folder_str.clone(),
            Some(SortMethod::Oldest),
            Some(false),
            Some(false),
        ))
        .unwrap();

        // Release preempted host2 so it acquires `watcher.0.lock()` on `same_scope` while superseded.
        let _ = proceed_tx.send(());
        stale_thread.join().unwrap();

        // Also exercise calling `update_watcher_for_scan` directly with an already-superseded host.
        update_watcher_for_scan(
            &watcher,
            host2,
            &lib,
            &folder_str,
            false,
            SortMethod::NameDesc,
        );

        // Verify `ws.current_sort` and `WATCHER_HOSTS`'s `slot` remain bound to `host3`.
        assert_eq!(
            watcher.0.lock().unwrap().current_sort,
            Some(SortMethod::Oldest),
            "superseded host2 must not overwrite ws.current_sort"
        );
        let host3_dyn: Arc<dyn ScannerHost> = Arc::clone(&host3) as Arc<dyn ScannerHost>;
        let slot_host = {
            let key = watcher_registry_key(&watcher);
            let map = watcher_hosts().lock().unwrap();
            let slot = map.get(&key).expect("WATCHER_HOSTS entry must exist");
            let current = slot.slot.lock().unwrap().clone();
            current
        };
        assert!(
            slot_host.is_current(),
            "WATCHER_HOSTS slot must still hold active host3"
        );
        assert!(
            Arc::ptr_eq(&slot_host, &host3_dyn),
            "WATCHER_HOSTS slot must still point to host3, not superseded host2"
        );

        // Verify live watcher events still route to host3 rather than being silenced.
        std::thread::sleep(Duration::from_millis(120));
        let second = lib.join("02_beta.png");
        write_test_png(&second, 20, 20, "1girl, beta");

        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            let got_add = host3_deltas
                .lock()
                .unwrap()
                .iter()
                .any(|d| d.added.iter().any(|(_, i)| i.name == "02_beta.png") && d.total == 2);
            if got_add && host3_meta.load(Ordering::SeqCst) >= 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        assert!(
            host3_deltas.lock().unwrap().iter().any(|d| d
                .added
                .iter()
                .any(|(_, i)| i.name == "02_beta.png")
                && d.total == 2),
            "active host3 must receive live FolderDelta after superseded same_scope call"
        );
        assert!(
            host3_meta.load(Ordering::SeqCst) >= 1,
            "active host3 must receive MetadataChunkUpdated after live file add"
        );
        assert!(
            host2_events.lock().unwrap().is_empty(),
            "superseded host2 must receive zero watcher events"
        );
    }
}
