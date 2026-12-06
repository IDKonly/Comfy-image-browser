use super::{FeedEvent, FeedHost, FeedWatch, SharedState};
use crate::nsfw::NsfwMatcher;
use notify::{EventKind, RecursiveMode, Watcher};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Query flags arrive as strings; treat the usual truthy spellings as set.
pub(super) fn truthy(v: &Option<String>) -> bool {
    matches!(v.as_deref(), Some("1") | Some("true"))
}

#[derive(Deserialize)]
pub struct SubfoldersQuery {
    pub path: String,
}

#[derive(Deserialize)]
pub struct ImagesQuery {
    pub folder: String,
    #[serde(default)]
    pub sfw: Option<String>,
    #[serde(default)]
    pub sort: Option<String>,
    #[serde(default)]
    pub offset: Option<usize>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub tail: Option<String>,
    #[serde(default)]
    pub locate: Option<String>,
    #[serde(default)]
    pub after: Option<String>,
    #[serde(default)]
    pub before: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
}

#[derive(Deserialize)]
pub struct InfoQuery {
    pub path: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct ImageInfoResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enhanced_prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub negative_prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sampler: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cfg: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub w: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h: Option<u32>,
}

#[derive(Deserialize)]
pub struct ImageQuery {
    pub path: String,
    #[serde(default)]
    pub dl: Option<String>,
}

#[derive(Deserialize)]
pub struct ThumbQuery {
    pub path: String,
    #[serde(default)]
    pub size: Option<u32>,
}

#[derive(Deserialize)]
pub struct FeedQuery {
    pub folder: String,
    #[serde(default)]
    pub sfw: Option<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ImageEntry {
    pub path: String,
    pub name: String,
    pub mtime: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub w: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h: Option<u32>,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ImagesPage {
    pub total: usize,
    pub offset: usize,
    pub images: Vec<ImageEntry>,
    pub locate_index: Option<usize>,
    pub has_more: bool,
    pub anchor_found: bool,
    pub hidden_nsfw: usize,
    pub hidden_unknown: usize,
}

pub(super) const DEFAULT_PAGE: usize = 60;
pub(super) const MAX_PAGE: usize = 500;
pub(super) const SFW_PARSE_BUDGET: usize = 150;
pub(super) const SFW_PARSE_GIVE_UP: usize = 600;

/// Normalize a folder key consistently across caches, SSE watchers, and host lookups.
pub fn normalize_folder_key(folder: &str) -> String {
    let scope = comfy_core::normalize_folder_scope(folder);
    if cfg!(windows) {
        scope.to_lowercase()
    } else {
        scope
    }
}

pub(super) fn is_image_ext(p: &Path) -> bool {
    p.extension()
        .map(|e| {
            let e = e.to_string_lossy().to_lowercase();
            e == "png" || e == "jpg" || e == "jpeg" || e == "webp"
        })
        .unwrap_or(false)
}

pub(super) fn strip_root<'a>(p_norm: &'a str, root_norm: &str) -> &'a str {
    let scope = comfy_core::normalize_folder_scope(root_norm);
    if scope.is_empty() {
        return p_norm;
    }
    if scope == "/" {
        return p_norm.strip_prefix('/').unwrap_or(p_norm);
    }
    let root = scope.strip_suffix('/').unwrap_or(&scope);
    let cut = root.len();
    if p_norm.len() > cut
        && p_norm.as_bytes()[cut] == b'/'
        && p_norm[..cut].eq_ignore_ascii_case(root)
    {
        &p_norm[cut + 1..]
    } else {
        p_norm
    }
}

pub(super) fn is_feed_image(p: &Path, root_norm: &str) -> bool {
    if !is_image_ext(p) {
        return false;
    }
    let p_norm = p.to_string_lossy().replace('\\', "/");
    !strip_root(&p_norm, root_norm)
        .split('/')
        .any(|s| s.starts_with('_') || s.starts_with('.'))
}

pub(super) fn mtime_millis(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(super) enum Verdict {
    Sfw,
    Nsfw,
    Unknown,
}

pub(super) struct SfwCtx {
    pub(super) matcher: NsfwMatcher,
    pub(super) indexed: HashMap<String, Option<String>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Order {
    NameAsc,
    NameDesc,
    MtimeAsc,
    MtimeDesc,
}

impl Order {
    pub(super) fn parse(sort: Option<&str>) -> Order {
        match sort {
            Some("mtime") => Order::MtimeAsc,
            Some("mtime_desc") => Order::MtimeDesc,
            Some("name_desc") => Order::NameDesc,
            _ => Order::NameAsc,
        }
    }
}

pub(super) struct Listing {
    pub(super) entries: Vec<ImageEntry>,
    pub(super) hidden_nsfw: usize,
    pub(super) hidden_unknown: usize,
}

pub(super) struct CachedListing {
    folder_key: String,
    order: Order,
    sfw_key: Option<u64>,
    dir_mtime: Option<std::time::SystemTime>,
    listed_at: std::time::SystemTime,
    at: std::time::Instant,
    listing: Arc<Listing>,
    index: Arc<HashMap<String, usize>>,
}

pub(super) const LISTING_TTL: std::time::Duration = std::time::Duration::from_secs(30);
pub(super) const LISTING_TTL_UNJUDGED: std::time::Duration = std::time::Duration::from_secs(3);
pub(super) const LISTING_CACHE_SLOTS: usize = 4;
pub(super) const LISTING_SETTLE: std::time::Duration = std::time::Duration::from_secs(2);

pub(super) fn listing_cache() -> &'static Mutex<Vec<CachedListing>> {
    static CACHE: std::sync::OnceLock<Mutex<Vec<CachedListing>>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

pub(super) fn path_key(p: &str) -> String {
    p.replace('\\', "/").to_lowercase()
}

pub(super) fn cached_listing(
    folder: &str,
    order: Order,
    sfw_key: Option<u64>,
    host: Option<&dyn FeedHost>,
    sfw: impl FnOnce() -> Option<SfwCtx>,
) -> (Arc<Listing>, Arc<HashMap<String, usize>>) {
    let folder_key = normalize_folder_key(folder);
    let fs_folder = comfy_core::normalize_folder_scope(folder);
    let dir_mtime = std::fs::metadata(&fs_folder)
        .and_then(|m| m.modified())
        .ok();
    let settled = dir_mtime
        .and_then(|t| std::time::SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age >= LISTING_SETTLE);
    if settled {
        let cache = listing_cache().lock().unwrap();
        if let Some(c) = cache
            .iter()
            .find(|c| c.folder_key == folder_key && c.order == order && c.sfw_key == sfw_key)
        {
            let ttl = if c.listing.hidden_unknown > 0 {
                LISTING_TTL_UNJUDGED
            } else {
                LISTING_TTL
            };
            let listed_after_change = dir_mtime
                .and_then(|t| c.listed_at.duration_since(t).ok())
                .is_some_and(|gap| gap >= std::time::Duration::from_secs(1));
            if c.dir_mtime == dir_mtime && listed_after_change && c.at.elapsed() < ttl {
                return (c.listing.clone(), c.index.clone());
            }
        }
    }
    let ctx = sfw();
    let listed_at = std::time::SystemTime::now();
    let listing = Arc::new(list_folder_images(folder, order, ctx.as_ref(), host));
    let index: Arc<HashMap<String, usize>> = Arc::new(
        listing
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| (path_key(&e.path), i))
            .collect(),
    );
    let mut cache = listing_cache().lock().unwrap();
    cache.retain(|c| !(c.folder_key == folder_key && c.order == order && c.sfw_key == sfw_key));
    cache.push(CachedListing {
        folder_key,
        order,
        sfw_key,
        dir_mtime,
        listed_at,
        at: std::time::Instant::now(),
        listing: listing.clone(),
        index: index.clone(),
    });
    if cache.len() > LISTING_CACHE_SLOTS {
        cache.remove(0);
    }
    (listing, index)
}

pub(super) fn list_folder_images(
    folder: &str,
    order: Order,
    sfw: Option<&SfwCtx>,
    host: Option<&dyn FeedHost>,
) -> Listing {
    let mut candidates: Vec<(ImageEntry, String)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(folder) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !is_image_ext(&p) {
                continue;
            }
            let name = match p.file_name() {
                Some(n) => n.to_string_lossy().to_string(),
                None => continue,
            };
            let mtime = entry.metadata().as_ref().map(mtime_millis).unwrap_or(0);
            let lower = name.to_lowercase();
            candidates.push((
                ImageEntry {
                    path: p.to_string_lossy().to_string(),
                    name,
                    mtime,
                    w: None,
                    h: None,
                },
                lower,
            ));
        }
    }

    match order {
        Order::MtimeAsc => {
            candidates.sort_by(|a, b| a.0.mtime.cmp(&b.0.mtime).then_with(|| a.1.cmp(&b.1)))
        }
        Order::MtimeDesc => {
            candidates.sort_by(|a, b| b.0.mtime.cmp(&a.0.mtime).then_with(|| b.1.cmp(&a.1)))
        }
        Order::NameAsc => candidates.sort_by(|a, b| a.0.name.cmp(&b.0.name)),
        Order::NameDesc => candidates.sort_by(|a, b| b.0.name.cmp(&a.0.name)),
    }

    let Some(ctx) = sfw else {
        return Listing {
            entries: candidates.into_iter().map(|(e, _)| e).collect(),
            hidden_nsfw: 0,
            hidden_unknown: 0,
        };
    };

    let unindexed = candidates
        .iter()
        .filter(|(_, l)| !ctx.indexed.contains_key(l))
        .count();
    let budget = if unindexed > SFW_PARSE_GIVE_UP {
        0
    } else {
        SFW_PARSE_BUDGET
    };
    if budget == 0 && unindexed > 0 {
        log::warn!(
            "SFW mode: {} of {} images in {} are not indexed; hiding them unjudged",
            unindexed,
            candidates.len(),
            folder
        );
    }

    // Identify candidates that need an on-demand metadata read (within `budget`) and read them in
    // parallel using Rayon instead of sequential disk reads.
    let mut disk_targets: Vec<(usize, &str)> = Vec::new();
    let mut initial_verdicts: Vec<Option<Verdict>> = Vec::with_capacity(candidates.len());
    for (idx, (entry, lower)) in candidates.iter().enumerate() {
        if ctx.matcher.is_nsfw(None, Some(lower)) {
            initial_verdicts.push(Some(Verdict::Nsfw));
        } else if let Some(prompt) = ctx.indexed.get(lower) {
            initial_verdicts.push(Some(if ctx.matcher.is_nsfw(prompt.as_deref(), None) {
                Verdict::Nsfw
            } else {
                Verdict::Sfw
            }));
        } else if disk_targets.len() < budget && host.is_some() {
            disk_targets.push((idx, entry.path.as_str()));
            initial_verdicts.push(None);
        } else {
            initial_verdicts.push(Some(Verdict::Unknown));
        }
    }

    if let Some(h) = host {
        let disk_verdicts: Vec<(usize, Verdict)> = disk_targets
            .par_iter()
            .map(|&(idx, path)| {
                let v = match h.read_metadata(Path::new(path)) {
                    Ok(meta) => {
                        if ctx.matcher.is_nsfw(meta.prompt.as_deref(), None) {
                            Verdict::Nsfw
                        } else {
                            Verdict::Sfw
                        }
                    }
                    Err(_) => Verdict::Unknown,
                };
                (idx, v)
            })
            .collect();
        for (idx, v) in disk_verdicts {
            initial_verdicts[idx] = Some(v);
        }
    }

    let mut out = Listing {
        entries: Vec::new(),
        hidden_nsfw: 0,
        hidden_unknown: 0,
    };
    for ((entry, _), verdict) in candidates.into_iter().zip(initial_verdicts) {
        match verdict.unwrap_or(Verdict::Unknown) {
            Verdict::Sfw => out.entries.push(entry),
            Verdict::Nsfw => out.hidden_nsfw += 1,
            Verdict::Unknown => out.hidden_unknown += 1,
        }
    }
    out
}

pub(super) fn judge_live_file(
    nsfw_tags: &[String],
    host: Option<&dyn FeedHost>,
    path: &Path,
    name: &str,
) -> bool {
    let matcher = NsfwMatcher::new(nsfw_tags);
    if matcher.is_empty() {
        return false;
    }
    if matcher.is_nsfw(None, Some(&name.to_lowercase())) {
        return true;
    }
    let Some(h) = host else {
        return true;
    };
    match h.read_metadata(path) {
        Ok(meta) => matcher.is_nsfw(meta.prompt.as_deref(), None),
        Err(e) => {
            log::debug!(
                "Live feed: can't read metadata of {:?} ({}); treating as NSFW",
                path,
                e
            );
            true
        }
    }
}

pub(super) async fn wait_for_file_complete(path: PathBuf) -> bool {
    let start_time = tokio::time::Instant::now();
    let max_duration = tokio::time::Duration::from_secs(10);
    let mut last_size: u64 = 0;
    let mut stable_count = 0;

    loop {
        if start_time.elapsed() > max_duration {
            log::warn!("Timeout waiting for file to complete: {:?}", path);
            return false;
        }

        if let Ok(metadata) = tokio::fs::metadata(&path).await {
            let size = metadata.len();
            if size > 0 {
                if size == last_size {
                    stable_count += 1;
                } else {
                    last_size = size;
                    stable_count = 0;
                }

                if stable_count >= 2 && is_image_complete(&path).await {
                    return true;
                }
            }
        }

        tokio::time::sleep(tokio::time::Duration::from_millis(75)).await;
    }
}

pub(super) async fn is_image_complete(path: &Path) -> bool {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return false;
    };
    let Ok(metadata) = file.metadata().await else {
        return false;
    };
    let len = metadata.len();
    if len < 12 {
        return false;
    }

    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    if ext == "png" {
        if file.seek(std::io::SeekFrom::End(-12)).await.is_err() {
            return false;
        }
        let mut buf = [0u8; 12];
        if file.read_exact(&mut buf).await.is_err() {
            return false;
        }
        return &buf[4..8] == b"IEND";
    } else if ext == "jpg" || ext == "jpeg" {
        if file.seek(std::io::SeekFrom::End(-2)).await.is_err() {
            return false;
        }
        let mut buf = [0u8; 2];
        if file.read_exact(&mut buf).await.is_err() {
            return false;
        }
        return buf == [0xFF, 0xD9];
    } else if ext == "webp" {
        let mut buf = [0u8; 12];
        if file.read_exact(&mut buf).await.is_err() {
            return false;
        }
        if &buf[0..4] == b"RIFF" && &buf[8..12] == b"WEBP" {
            let riff_size = u32::from_le_bytes(buf[4..8].try_into().unwrap()) as u64;
            return len >= riff_size + 8;
        }
    }

    true
}

pub struct FeedSubscription {
    state: SharedState,
    pub(super) folder: String,
}

impl Drop for FeedSubscription {
    fn drop(&mut self) {
        let mut gs = self.state.lock().unwrap();
        if let Some(w) = gs.feed_watchers.get_mut(&self.folder) {
            w.subscribers = w.subscribers.saturating_sub(1);
            if w.subscribers == 0 {
                gs.feed_watchers.remove(&self.folder);
                log::info!("Live feed stopped watching {}", self.folder);
            }
        }
    }
}

pub(super) const RECENT_DEDUP_CAP: usize = 1024;

#[derive(Default)]
pub(super) struct WatcherDeduper {
    inflight: HashSet<String>,
    recent: HashMap<String, (u64, u64)>,
    order: VecDeque<String>,
}

impl WatcherDeduper {
    pub(super) fn begin(&mut self, key: &str) -> bool {
        self.inflight.insert(key.to_string())
    }

    pub(super) fn finish_inflight(&mut self, key: &str) {
        self.inflight.remove(key);
    }

    pub(super) fn should_emit(&mut self, key: &str, mtime: u64, size: u64) -> bool {
        if self.recent.get(key) == Some(&(mtime, size)) {
            return false;
        }
        if !self.recent.contains_key(key) {
            if self.order.len() >= RECENT_DEDUP_CAP {
                if let Some(oldest) = self.order.pop_front() {
                    self.recent.remove(&oldest);
                }
            }
            self.order.push_back(key.to_string());
        }
        self.recent.insert(key.to_string(), (mtime, size));
        true
    }
}

pub(super) struct InflightGuard {
    deduper: Arc<Mutex<WatcherDeduper>>,
    key: String,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        if let Ok(mut d) = self.deduper.lock() {
            d.finish_inflight(&self.key);
        }
    }
}

pub(super) fn acquire_feed_watcher(
    state: &SharedState,
    folder_norm: &str,
) -> Option<FeedSubscription> {
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(h) => h,
        Err(e) => {
            log::error!("Failed to get tokio runtime handle for feed watcher: {}", e);
            return None;
        }
    };

    let claim = || FeedSubscription {
        state: Arc::clone(state),
        folder: folder_norm.to_string(),
    };

    let tx = {
        let mut gs = state.lock().unwrap();
        if let Some(w) = gs.feed_watchers.get_mut(folder_norm) {
            w.subscribers += 1;
            return Some(claim());
        }
        gs.feed_tx.clone()
    };

    let root = folder_norm.to_string();
    let weak_state = Arc::downgrade(state);
    let deduper = Arc::new(Mutex::new(WatcherDeduper::default()));
    let mut watcher = match notify::RecommendedWatcher::new(
        move |res: notify::Result<notify::Event>| {
            let event = match res {
                Ok(e) => e,
                Err(_) => return,
            };
            if !matches!(event.kind, EventKind::Create(_) | EventKind::Modify(_)) {
                return;
            }
            for p in event.paths {
                if !is_feed_image(&p, &root) {
                    continue;
                }
                let key = path_key(&p.to_string_lossy());
                if !deduper.lock().unwrap().begin(&key) {
                    continue;
                }
                let tx = tx.clone();
                let root = root.clone();
                let weak_state = weak_state.clone();
                let path_buf = p.clone();
                let deduper_task = Arc::clone(&deduper);
                handle.spawn(async move {
                    let _inflight = InflightGuard {
                        deduper: Arc::clone(&deduper_task),
                        key: key.clone(),
                    };
                    if !wait_for_file_complete(path_buf.clone()).await {
                        return;
                    }
                    let meta = match tokio::fs::metadata(&path_buf).await {
                        Ok(m) => m,
                        Err(_) => return,
                    };
                    let mtime = mtime_millis(&meta);
                    let size = meta.len();

                    let name = path_buf
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let (nsfw_tags, host) = match weak_state.upgrade() {
                        Some(s) => {
                            let gs = s.lock().unwrap();
                            (gs.settings.nsfw_tags.clone(), gs.host.clone())
                        }
                        None => return,
                    };
                    let (judged, (w, h)) = {
                        let path_buf = path_buf.clone();
                        let name = name.clone();
                        tokio::task::spawn_blocking(move || {
                            let j = judge_live_file(&nsfw_tags, host.as_deref(), &path_buf, &name);
                            let dims = image::image_dimensions(&path_buf)
                                .map(|(w, h)| (Some(w), Some(h)))
                                .unwrap_or((None, None));
                            (j, dims)
                        })
                        .await
                        .unwrap_or((true, (None, None)))
                    };

                    if !deduper_task.lock().unwrap().should_emit(&key, mtime, size) {
                        return;
                    }

                    let path = path_buf.to_string_lossy().replace('\\', "/");
                    log::debug!(
                        "Live feed event ready: {} (nsfw={}, {} subscribers)",
                        path,
                        judged,
                        tx.receiver_count()
                    );
                    let _ = tx.send(FeedEvent {
                        folder: root,
                        path,
                        name,
                        mtime,
                        w,
                        h,
                        nsfw: judged,
                    });
                });
            }
        },
        notify::Config::default(),
    ) {
        Ok(w) => w,
        Err(e) => {
            log::warn!("Failed to create feed watcher: {}", e);
            return None;
        }
    };

    let watch_target: String = if std::path::MAIN_SEPARATOR == '\\' {
        folder_norm.replace('/', "\\")
    } else {
        folder_norm.to_string()
    };
    if let Err(e) = watcher.watch(Path::new(&watch_target), RecursiveMode::Recursive) {
        log::warn!("Failed to watch feed folder {}: {}", watch_target, e);
        return None;
    }
    log::info!("Live feed watching {} (recursive)", watch_target);

    let mut gs = state.lock().unwrap();
    match gs.feed_watchers.entry(folder_norm.to_string()) {
        std::collections::hash_map::Entry::Occupied(mut e) => e.get_mut().subscribers += 1,
        std::collections::hash_map::Entry::Vacant(e) => {
            e.insert(FeedWatch {
                watcher,
                subscribers: 1,
            });
        }
    }
    Some(claim())
}

pub(super) fn with_dimensions(entries: &[ImageEntry]) -> Vec<ImageEntry> {
    entries
        .par_iter()
        .map(|e| {
            let (w, h) = match image::image_dimensions(&e.path) {
                Ok((w, h)) => (Some(w), Some(h)),
                Err(_) => (None, None),
            };
            ImageEntry { w, h, ..e.clone() }
        })
        .collect()
}

pub(super) fn as_listed(folder: &str, path_norm: &str, root_norm: &str) -> String {
    let rel = strip_root(path_norm, root_norm);
    if rel.len() == path_norm.len() {
        return path_norm.to_string();
    }
    let rel = if std::path::MAIN_SEPARATOR == '\\' {
        rel.replace('/', "\\")
    } else {
        rel.to_string()
    };
    Path::new(folder).join(rel).to_string_lossy().to_string()
}
