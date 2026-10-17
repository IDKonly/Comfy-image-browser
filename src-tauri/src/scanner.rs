use std::path::{Path, PathBuf};
use std::collections::HashMap;
use walkdir::WalkDir;
use serde::{Serialize, Deserialize};
use std::time::UNIX_EPOCH;
use rayon::prelude::*;
use crate::db::DbState;
use crate::metadata::read_metadata;
use tauri::{Manager, Emitter};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use lazy_static::lazy_static;
use notify::{Watcher, RecursiveMode, Config};

lazy_static! {
    static ref CURRENT_SCAN_ID: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    static ref CURRENT_FOCUS_INDEX: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    /// The folder listing the front-end was last given (by a scan or a watcher event), keyed by
    /// folder, depth and order, so a watcher event can send what changed instead of all of it.
    static ref LAST_LISTING: Mutex<Option<(String, Vec<ImageInfo>)>> = Mutex::new(None);
}

/// A change to the open folder, relative to the listing last sent.
///
/// The watcher used to resend the whole folder on every change. A Tauri event reaches the page as
/// a script with the payload inlined, so in a folder of 30k images each generated image cost the
/// UI thread ~170ms just to receive a 3.6MB listing (~0.5s at 100k), before comparing any of it.
/// `removed` are paths to drop, `added` the entries to insert at their index in the new listing
/// (a changed file is removed and re-added, since under a date sort it can also move). `total` and
/// `checksum` describe the whole new listing, so the page can tell it applied the change to the
/// same list and fall back to a full scan when it didn't.
#[derive(Serialize, Clone, Debug)]
pub struct FolderDelta {
    pub folder: String,
    pub removed: Vec<String>,
    pub added: Vec<(usize, ImageInfo)>,
    pub total: usize,
    pub checksum: u32,
}

/// Above this many changed entries the full listing is sent instead: it is no bigger by then, and
/// the page's apply step is linear per entry.
const MAX_DELTA: usize = 2000;

fn listing_key(folder: &str, recursive: bool, sort: SortMethod) -> String {
    format!("{}|{}|{:?}", folder, recursive, sort)
}

/// Order-independent digest of a listing's paths (FNV-1a over UTF-16 code units, XOR-combined) —
/// the page computes the same over its own list after applying a delta.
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

/// What changed from `prev` to `next` (both in listing order), or None when nothing did.
fn listing_delta(folder: &str, prev: &[ImageInfo], next: &[ImageInfo]) -> Option<FolderDelta> {
    let before: HashMap<&str, (u64, u64)> = prev.iter().map(|i| (i.path.as_str(), (i.mtime, i.size))).collect();
    let now: std::collections::HashSet<&str> = next.iter().map(|i| i.path.as_str()).collect();
    let mut removed: Vec<String> = prev.iter().filter(|i| !now.contains(i.path.as_str())).map(|i| i.path.clone()).collect();
    let mut added = Vec::new();
    for (idx, img) in next.iter().enumerate() {
        match before.get(img.path.as_str()) {
            Some(&(m, s)) if m == img.mtime && s == img.size => {}
            Some(_) => { removed.push(img.path.clone()); added.push((idx, img.clone())); }
            None => added.push((idx, img.clone())),
        }
    }
    if removed.is_empty() && added.is_empty() {
        if prev.iter().zip(next).all(|(a, b)| a.path == b.path) {
            return None;
        }
        // Same entries in a different order: say so the long way.
        removed = prev.iter().map(|i| i.path.clone()).collect();
        added = next.iter().cloned().enumerate().collect();
    }
    Some(FolderDelta { folder: folder.to_string(), removed, added, total: next.len(), checksum: listing_checksum(next) })
}

fn remember_listing(key: String, images: &[ImageInfo]) {
    *LAST_LISTING.lock().unwrap() = Some((key, images.to_vec()));
}

#[tauri::command]
pub fn update_scan_focus(index: usize) {
    CURRENT_FOCUS_INDEX.store(index as u64, Ordering::SeqCst);
}

pub struct FolderWatcher {
    pub watcher: Option<notify::RecommendedWatcher>,
    pub current_path: Option<String>,
    // The recursive/sort settings the active watcher was created with. The watcher captures
    // these (scan depth + emit order), so it must be re-created when either changes — not just
    // when the path changes — otherwise e.g. turning recursive off keeps emitting subfolder files.
    pub current_recursive: Option<bool>,
    pub current_sort: Option<SortMethod>,
}

pub struct WatcherState(pub Mutex<FolderWatcher>);

/// Where `path` is, for a path that may not exist yet: its nearest existing ancestor, resolved by
/// the file system, with the rest appended as written.
///
/// The missing part can't contain `..` (`file_name` refuses it), so it can't climb back out of
/// the ancestor it is checked against.
pub fn resolve_even_if_missing(path: &Path) -> Result<PathBuf, String> {
    let mut missing = Vec::new();
    let mut at = path.to_path_buf();
    loop {
        if at.exists() {
            let mut resolved = at.canonicalize().map_err(|e| format!("Invalid path {}: {}", path.display(), e))?;
            resolved.extend(missing.iter().rev());
            return Ok(resolved);
        }
        let name = at.file_name().ok_or_else(|| format!("Invalid path {}", path.display()))?.to_os_string();
        missing.push(name);
        if !at.pop() {
            return Err(format!("Invalid path {}", path.display()));
        }
    }
}

/// The open folder, resolved: the root every path a file command touches must lie under.
pub fn open_root(watcher_state: &tauri::State<'_, WatcherState>) -> Result<PathBuf, String> {
    let ws = watcher_state.0.lock().unwrap();
    let current_root = ws.current_path.as_ref()
        .ok_or("No directory is currently open")?;
    PathBuf::from(current_root).canonicalize()
        .map_err(|e| format!("Invalid root path: {}", e))
}

/// `path` resolved, if it lies under `root` (itself resolved) — whether or not it exists yet.
pub fn check_under_root(path_str: &str, root: &Path) -> Result<PathBuf, String> {
    let resolved = resolve_even_if_missing(Path::new(path_str))?;
    if !resolved.starts_with(root) {
        return Err(format!("Access denied: Path {} is outside of the open directory", path_str));
    }
    Ok(resolved)
}

/// Security helper to ensure paths are within the currently open directory.
///
/// A path that does not exist yet is checked too, through its nearest existing parent. It used to
/// pass unchecked, which let anything that writes a new file — or moves one back on Undo — put it
/// anywhere on disk.
pub fn validate_path(path_str: &str, watcher_state: &tauri::State<'_, WatcherState>) -> Result<PathBuf, String> {
    check_under_root(path_str, &open_root(watcher_state)?)
}

/// Folders of the operating system and of installed programs, resolved. Nothing a picture tool
/// has any business rewriting or deleting in.
fn system_dirs() -> Vec<PathBuf> {
    #[cfg(windows)]
    let candidates: Vec<PathBuf> = ["SystemRoot", "windir", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData"]
        .iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .collect();
    #[cfg(not(windows))]
    let candidates: Vec<PathBuf> = ["/bin", "/sbin", "/boot", "/dev", "/etc", "/lib", "/lib64", "/proc", "/sys", "/usr", "/System", "/Library", "/Applications"]
        .iter()
        .map(PathBuf::from)
        .collect();
    candidates.into_iter().filter_map(|d| d.canonicalize().ok()).collect()
}

/// A file the user picked themselves (Toolkit's Converter and Shrink take files and folders from
/// anywhere, not only the open folder), checked before it is rewritten or deleted: it must exist,
/// be a regular file and not a link (writing through a link changes the file it points at), and
/// not lie in a system folder. Answers the resolved path.
pub fn check_picked_file(path_str: &str) -> Result<PathBuf, String> {
    let path = Path::new(path_str);
    let meta = std::fs::symlink_metadata(path).map_err(|_| format!("Not found: {path_str}"))?;
    if meta.file_type().is_symlink() {
        return Err(format!("Refused: {path_str} is a link"));
    }
    if !meta.is_file() {
        return Err(format!("Not a file: {path_str}"));
    }
    let resolved = path.canonicalize().map_err(|e| format!("Invalid path {path_str}: {e}"))?;
    if system_dirs().iter().any(|d| resolved.starts_with(d)) {
        return Err(format!("Refused: {path_str} is in a system folder"));
    }
    Ok(resolved)
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ImageInfo {
    pub path: String,
    pub name: String,
    pub mtime: u64,
    pub size: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub enum SortMethod {
    Newest,
    Oldest,
    NameAsc,
    NameDesc,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct IndexProgress {
    pub total: usize,
    pub current: usize,
    pub is_indexing: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ScanResult {
    pub images: Vec<ImageInfo>,
    pub initial_index: usize,
    pub folder: String,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct SimilarityResult {
    pub images: Vec<ImageInfo>,
    pub matched_tags: Vec<String>,
}

fn sort_images(images: &mut Vec<ImageInfo>, method: SortMethod) {
    match method {
        SortMethod::Newest => images.sort_by(|a, b| b.mtime.cmp(&a.mtime)),
        SortMethod::Oldest => images.sort_by(|a, b| a.mtime.cmp(&b.mtime)),
        SortMethod::NameAsc => images.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
        SortMethod::NameDesc => images.sort_by(|a, b| b.name.to_lowercase().cmp(&a.name.to_lowercase())),
    }
}

/// Every image in `root` that is finished being written, plus how many were skipped because
/// they were not. Callers use the count to decide whether to look again in a moment.
fn walk_complete_images(root: &str, depth: usize) -> (Vec<ImageInfo>, usize) {
    let extensions = ["png", "jpg", "jpeg", "webp"];
    let mut skipped = 0usize;
    let mut out = Vec::new();

    for entry in WalkDir::new(root).max_depth(depth).into_iter().filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() { continue; }
        let is_image = entry.path().extension().and_then(|s| s.to_str())
            .map(|ext| extensions.contains(&ext.to_lowercase().as_str()))
            .unwrap_or(false);
        if !is_image { continue; }

        let Ok(metadata) = entry.metadata() else { continue };
        let Ok(modified) = metadata.modified() else { continue };
        if !crate::metadata::is_complete_image(entry.path(), metadata.len(), Some(modified)) {
            skipped += 1;
            continue;
        }
        let Ok(age) = modified.duration_since(UNIX_EPOCH) else { continue };
        out.push(ImageInfo {
            path: entry.path().to_string_lossy().to_string().replace("\\", "/"),
            name: entry.file_name().to_string_lossy().to_string(),
            mtime: age.as_secs(),
            size: metadata.len(),
        });
    }
    (out, skipped)
}

/// The metadata of each image in `batch`: from the NAS server when the folder is one of its,
/// else read here, in parallel. Blocking.
fn read_metadata_chunk<'a>(batch: &'a [ImageInfo]) -> Vec<(&'a ImageInfo, crate::metadata::ImageMetadata)> {
    let paths: Vec<String> = batch.iter().map(|i| i.path.clone()).collect();
    match crate::nas_assist::metadata_blocking(&paths) {
        Some(Ok(metas)) => return batch.iter().zip(metas).map(|(i, m)| (i, m.unwrap_or_default())).collect(),
        Some(Err(e)) => log::warn!("[nas] metadata from the server failed ({}); reading the files here", e),
        None => {}
    }
    batch.par_iter().map(|img| (img, read_metadata(&img.path).unwrap_or_default())).collect()
}

/// Rescans of one watched folder, run one at a time on a thread of the watcher's own.
///
/// Every file-system event used to start a thread, rate-limited to one per 500ms and never
/// merged. Each held the whole listing several times over and queued on the database lock the
/// others held, so while a generator kept writing into a big folder rescans could start faster
/// than they finished and pile up. Now an event only marks the folder dirty: the worker rescans,
/// and if more events arrived meanwhile it rescans once more — which also means the last event
/// of a burst (the one saying a file is finished) is never the one dropped.
struct RescanQueue {
    dirty: Mutex<bool>,
    wake: std::sync::Condvar,
    stopped: std::sync::atomic::AtomicBool,
}

impl RescanQueue {
    fn new() -> Arc<RescanQueue> {
        Arc::new(RescanQueue {
            dirty: Mutex::new(false),
            wake: std::sync::Condvar::new(),
            stopped: std::sync::atomic::AtomicBool::new(false),
        })
    }

    fn mark_dirty(&self) {
        *self.dirty.lock().unwrap() = true;
        self.wake.notify_one();
    }
}

/// The worker: wait until marked dirty, let the burst settle, run `rescan`, repeat — until stopped.
fn spawn_rescan_worker(queue: Arc<RescanQueue>, settle: std::time::Duration, rescan: impl Fn() + Send + 'static) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || loop {
        {
            let mut dirty = queue.dirty.lock().unwrap();
            while !*dirty && !queue.stopped.load(Ordering::SeqCst) {
                dirty = queue.wake.wait(dirty).unwrap();
            }
        }
        if queue.stopped.load(Ordering::SeqCst) { return; }
        std::thread::sleep(settle);
        *queue.dirty.lock().unwrap() = false;
        if queue.stopped.load(Ordering::SeqCst) { return; }
        rescan();
    })
}

/// Held by the watcher's event handler: when the watcher is dropped (folder closed or replaced),
/// the worker is told to stop.
struct StopOnDrop(Arc<RescanQueue>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.stopped.store(true, Ordering::SeqCst);
        self.0.wake.notify_all();
    }
}

/// Events inside this window are one rescan: a file being written raises several.
const RESCAN_SETTLE: std::time::Duration = std::time::Duration::from_millis(300);

/// Metadata is read this many files at a time, outside the database lock.
const RESCAN_INDEX_CHUNK: usize = 64;

fn setup_watcher(app_handle: tauri::AppHandle, path: &Path, is_recursive: bool) -> notify::Result<notify::RecommendedWatcher> {
    let queue = RescanQueue::new();
    let p = path.to_string_lossy().to_string();
    let folder_str = p.replace("\\", "/");

    // A NAS folder through a network drive: the drive raises no change events, the server does.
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
        let app = app_handle.clone();
        spawn_rescan_worker(queue.clone(), RESCAN_SETTLE, move || rescan_watched_folder(&app, &p, &folder_str));
    }

    let stop = StopOnDrop(queue.clone());
    let mut watcher = notify::RecommendedWatcher::new(move |res: notify::Result<notify::Event>| {
        let _stop = &stop;
        match res {
            Ok(event) => {
                if event.kind.is_modify() || event.kind.is_create() || event.kind.is_remove() {
                    queue.mark_dirty();
                }
            },
            Err(e) => log::error!("Watcher error: {:?}", e),
        }
    }, Config::default())?;

    let mode = if is_recursive { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
    watcher.watch(path, mode)?;
    Ok(watcher)
}

/// One rescan of the watched folder `p`: tell the page what changed, then index what is new.
fn rescan_watched_folder(app: &tauri::AppHandle, p: &str, folder_str: &str) {
    // Use the CURRENT recursive/sort (not the values captured when this watcher was
    // created). An event still in flight after the user toggled recursive / changed
    // sort then re-scans with the right depth+order, and an event from a watcher that
    // has since been replaced (path changed) is dropped. This prevents subfolder files
    // reappearing after recursive is turned off, and the resulting list oscillation
    // that makes the whole thumbnail grid appear to refresh.
    let (is_recursive, sort_method) = {
        let ws_state = app.state::<WatcherState>();
        let ws = match ws_state.0.lock() { Ok(g) => g, Err(_) => return };
        if ws.current_path.as_deref() != Some(folder_str) { return; }
        (ws.current_recursive.unwrap_or(false), ws.current_sort.unwrap_or(SortMethod::NameAsc))
    };

    let depth = if is_recursive { 99 } else { 1 };

    // The event that woke us is usually the file being *created*, so the walk below
    // skips it as half-written. Wait for anything skipped to settle rather than rely
    // on the event announcing it finished.
    let mut disk_entries;
    let mut attempt = 0;
    loop {
        // The server leaves out half-written files itself, and sees new ones the drive doesn't yet.
        let (entries, skipped) = match crate::nas_assist::list_blocking(p, is_recursive) {
            Some(Ok(listed)) => (listed, 0),
            Some(Err(e)) => {
                log::warn!("[nas] listing {} from the server failed ({}); walking the drive", p, e);
                walk_complete_images(p, depth)
            }
            None => walk_complete_images(p, depth),
        };
        disk_entries = entries;
        if skipped == 0 || attempt >= 4 { break; }
        attempt += 1;
        std::thread::sleep(std::time::Duration::from_millis(300));
    }

    let mut images = disk_entries.clone();
    sort_images(&mut images, sort_method);

    // Send only what changed since the listing the page already has; the
    // whole folder only when there is no such listing or most of it changed.
    let key = listing_key(folder_str, is_recursive, sort_method);
    let delta = {
        let last = LAST_LISTING.lock().unwrap();
        match last.as_ref() {
            Some((k, prev)) if *k == key => Some(listing_delta(folder_str, prev, &images)),
            _ => None,
        }
    };
    // What this rescan found new or rewritten: the files for it to index. Anything older that
    // isn't indexed yet is the background indexer's, which walks the whole folder per scan.
    let changed: Option<std::collections::HashSet<String>> = match &delta {
        Some(Some(d)) => Some(d.added.iter().map(|(_, i)| i.path.clone()).collect()),
        Some(None) => Some(std::collections::HashSet::new()),
        None => None,
    };
    match delta {
        Some(None) => {}   // nothing the page shows has changed
        Some(Some(d)) if d.added.len() + d.removed.len() <= MAX_DELTA => {
            let _ = app.emit("folder-delta", d);
        }
        _ => {
            let _ = app.emit("folder-updated", ScanResult {
                images: images.clone(),
                initial_index: 0,
                folder: folder_str.to_string(),
            });
        }
    }
    remember_listing(key, &images);
    drop(images);

    let db_state = app.state::<DbState>();
    let needs_indexing: Vec<ImageInfo> = {
        let mut state = db_state.0.lock().unwrap();
        let Some(db) = state.as_mut() else { return };
        let indexed_stats = db.get_folder_stats(folder_str, is_recursive).unwrap_or_default();
        let disk_paths: std::collections::HashSet<_> = disk_entries.iter().map(|img| img.path.clone()).collect();
        let stale_paths: Vec<_> = indexed_stats.keys().filter(|path| !disk_paths.contains(*path)).cloned().collect();
        if !stale_paths.is_empty() { let _ = db.delete_images(&stale_paths); }

        disk_entries.into_iter().filter(|img| {
            if let Some(changed) = &changed {
                if !changed.contains(&img.path) { return false; }
            }
            match indexed_stats.get(&img.path) {
                Some(&(m, s)) => m != img.mtime || s != img.size,
                None => true,
            }
        }).collect()
    };

    // Read outside the lock and written a chunk at a time. Collecting everything before writing
    // any of it held every file's metadata at once (a few KB each, so ~100MB for a big unindexed
    // folder) and kept the database locked for the whole read, stalling every other query.
    for chunk in needs_indexing.chunks(RESCAN_INDEX_CHUNK) {
        let results = read_metadata_chunk(chunk);
        {
            let mut state = db_state.0.lock().unwrap();
            let Some(db) = state.as_mut() else { return };
            let _ = db.insert_images_batch(results);
        }
        let _ = app.emit("metadata-chunk-updated", ());
    }
}

#[tauri::command]
pub async fn scan_directory(
    app_handle: tauri::AppHandle, 
    watcher_state: tauri::State<'_, WatcherState>,
    _db_state: tauri::State<'_, DbState>,
    path: String, 
    sort_method: Option<SortMethod>, 
    recursive: Option<bool>, 
    force_reindex: Option<bool>
) -> Result<ScanResult, String> {
    let input_path = PathBuf::from(&path);
    let (root, target_file) = if input_path.is_file() {
        (input_path.parent().ok_or("No parent directory")?.to_path_buf(), Some(input_path))
    } else if input_path.is_dir() {
        (input_path, None)
    } else {
        return Err("Path does not exist".to_string());
    };

    let root_str = root.to_string_lossy().to_string().replace("\\", "/");
    let is_recursive = recursive.unwrap_or(false);
    let method = sort_method.unwrap_or(SortMethod::NameAsc);

    {
        let mut ws = watcher_state.0.lock().unwrap();
        if ws.current_path.as_ref() != Some(&root_str)
            || ws.current_recursive != Some(is_recursive)
            || ws.current_sort != Some(method)
        {
            ws.watcher = None;
            match setup_watcher(app_handle.clone(), &root, is_recursive) {
                Ok(w) => {
                    ws.watcher = Some(w);
                    ws.current_path = Some(root_str.clone());
                    ws.current_recursive = Some(is_recursive);
                    ws.current_sort = Some(method);
                },
                Err(e) => log::error!("Failed to start watcher: {}", e),
            }
        }
    }

    let is_forced = force_reindex.unwrap_or(false);
    let depth = if is_recursive { 99 } else { 1 };

    let from_nas = match crate::nas_assist::list(&root_str, is_recursive).await {
        Some(Ok(listed)) => Some(listed),
        Some(Err(e)) => {
            log::warn!("[nas] listing {} from the server failed ({}); walking the drive", root_str, e);
            None
        }
        None => None,
    };
    // The walk is blocking work (a network drive's is slow): on a blocking thread, not one of the
    // async workers every other command runs on. Files still being written are left out — they
    // would be listed at their partial length, and anything reading them gets a truncated image.
    let disk_entries: Vec<ImageInfo> = match from_nas {
        Some(listed) => listed,
        None => {
            let walk_root = root_str.clone();
            tauri::async_runtime::spawn_blocking(move || walk_complete_images(&walk_root, depth).0)
                .await
                .map_err(|e| e.to_string())?
        }
    };

    let mut images = disk_entries.clone();
    sort_images(&mut images, method);
    remember_listing(listing_key(&root_str, is_recursive, method), &images);

    let target_str = target_file.map(|t| t.to_string_lossy().to_string().replace("\\", "/"));
    let mut initial_index = 0;
    if let Some(ref target) = target_str {
        if let Some(pos) = images.iter().position(|img| &img.path == target) {
            initial_index = pos;
        }
    }

    let scan_id = CURRENT_SCAN_ID.fetch_add(1, Ordering::SeqCst) + 1;
    let app_handle_clone = app_handle.clone();
    let root_str_clone = root_str.clone();
    let images_for_bg = images.clone();

    std::thread::spawn(move || {
        let app_handle = app_handle_clone;
        let db_state = app_handle.state::<DbState>();
        if CURRENT_SCAN_ID.load(Ordering::SeqCst) != scan_id { return; }

        let indexed_stats = db_state
            .read(|db| Ok(db.get_folder_stats(&root_str_clone, is_recursive).unwrap_or_default()))
            .unwrap_or_default();

        let disk_paths: std::collections::HashSet<_> = disk_entries.iter().map(|img| img.path.clone()).collect();
        let stale_paths: Vec<_> = indexed_stats.keys().filter(|p| !disk_paths.contains(*p)).cloned().collect();
        if !stale_paths.is_empty() {
            let state = db_state.0.lock().unwrap();
            let _ = state.as_ref().unwrap().delete_images(&stale_paths);
        }

        let mut remaining_needs: Vec<_> = disk_entries.into_iter().filter(|img| {
            if is_forced { return true; }
            match indexed_stats.get(&img.path) {
                Some(&(m, s)) => m != img.mtime || s != img.size,
                None => true,
            }
        }).collect();

        if remaining_needs.is_empty() { return; }

        let path_to_index: HashMap<String, usize> = images_for_bg.iter().enumerate().map(|(i, img)| (img.path.clone(), i)).collect();
        CURRENT_FOCUS_INDEX.store(initial_index as u64, Ordering::SeqCst);

        let total = remaining_needs.len();
        let _ = app_handle.emit("index-progress", IndexProgress { total, current: 0, is_indexing: true });

        let mut processed_count = 0;
        let mut last_sort_focus: isize = -1000;

        // Parsing a chunk costs ~1.6ms; the pause between chunks is what keeps this thread
        // from monopolising the DB mutex and the event channel. It was 5 images per 50ms —
        // 97 images/sec, 97% of it spent sleeping, which put a 63k-image library at eleven
        // minutes. Bigger chunks with a short pause do the same job an order of magnitude
        // faster, and the events below are throttled by wall clock so the frontend sees
        // fewer of them than before, not more.
        const CHUNK_SIZE: usize = 24;
        const CHUNK_PAUSE: std::time::Duration = std::time::Duration::from_millis(4);
        const EVENT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(120);
        let mut last_event = std::time::Instant::now() - EVENT_INTERVAL;

        while !remaining_needs.is_empty() {
            if CURRENT_SCAN_ID.load(Ordering::SeqCst) != scan_id {
                let _ = app_handle.emit("index-progress", IndexProgress { total, current: processed_count, is_indexing: false });
                return;
            }

            let current_focus = CURRENT_FOCUS_INDEX.load(Ordering::SeqCst) as isize;
            if current_focus != last_sort_focus {
                remaining_needs.sort_unstable_by_key(|img| {
                    let pos = path_to_index.get(&img.path).copied().unwrap_or(0);
                    std::cmp::Reverse((pos as isize - current_focus).abs())
                });
                last_sort_focus = current_focus;
            }

            let mut batch = Vec::with_capacity(CHUNK_SIZE);
            for _ in 0..CHUNK_SIZE {
                if let Some(img) = remaining_needs.pop() { batch.push(img); } else { break; }
            }
            if batch.is_empty() { break; }

            // Reading is independent per file and the files are big; the DB lock is taken
            // once for the whole chunk afterwards.
            let results = read_metadata_chunk(&batch);

            {
                let mut state = db_state.0.lock().unwrap();
                if let Some(db_mut) = state.as_mut() {
                    let _ = db_mut.insert_images_batch(results);
                }
            }

            processed_count += batch.len();
            if last_event.elapsed() >= EVENT_INTERVAL {
                let _ = app_handle.emit("index-progress", IndexProgress { total, current: processed_count, is_indexing: true });
                let _ = app_handle.emit("metadata-chunk-updated", ());
                last_event = std::time::Instant::now();
            }
            std::thread::sleep(CHUNK_PAUSE);
        }
        // The throttle above may have swallowed the last chunk's update.
        let _ = app_handle.emit("metadata-chunk-updated", ());
        let _ = app_handle.emit("index-progress", IndexProgress { total, current: total, is_indexing: false });
    });

    Ok(ScanResult { images, initial_index, folder: root_str })
}

/// The images in `paths` (files, and folders walked), indexing the ones the library lacks.
///
/// Walking, stat-ing and reading metadata are all blocking, so they run on a blocking thread:
/// on an async worker they held up every other command scheduled there.
#[tauri::command]
pub async fn scan_paths(app_handle: tauri::AppHandle, paths: Vec<String>, recursive: bool) -> Result<Vec<ImageInfo>, String> {
    tauri::async_runtime::spawn_blocking(move || scan_paths_blocking(&app_handle.state::<DbState>(), paths, recursive))
        .await
        .map_err(|e| e.to_string())
}

fn scan_paths_blocking(db_state: &DbState, paths: Vec<String>, recursive: bool) -> Vec<ImageInfo> {
    let extensions = ["png", "jpg", "jpeg", "webp"];
    let discovered_paths: Vec<String> = paths.par_iter().flat_map(|path| {
        let input_path = Path::new(path);
        if !input_path.exists() { return Vec::new(); }
        if input_path.is_file() {
            if let Some(ext) = input_path.extension().and_then(|s| s.to_str()) {
                if extensions.contains(&ext.to_lowercase().as_str()) { return vec![input_path.to_string_lossy().to_string()]; }
            }
            return Vec::new();
        }
        let depth = if recursive { 99 } else { 1 };
        WalkDir::new(input_path).max_depth(depth).into_iter().filter_map(|e| e.ok()).filter(|e| e.file_type().is_file()).filter_map(|entry| {
            if let Some(ext) = entry.path().extension().and_then(|s| s.to_str()) {
                if extensions.contains(&ext.to_lowercase().as_str()) { return Some(entry.path().to_string_lossy().to_string()); }
            }
            None
        }).collect::<Vec<_>>()
    }).collect();

    if discovered_paths.is_empty() { return Vec::new(); }

    let mut all_images = Vec::with_capacity(discovered_paths.len());
    let mut paths_to_stat = Vec::new();

    match db_state.read(|db| Ok(db.get_images_by_paths(&discovered_paths).unwrap_or_default())) {
        Ok(indexed_data) => {
            let indexed_map: HashMap<String, crate::db::ImageInfoWithTags> = indexed_data.into_iter().map(|img| (img.path.clone(), img)).collect();
            for path in discovered_paths {
                if let Some(indexed) = indexed_map.get(&path) {
                    all_images.push(ImageInfo { path: indexed.path.clone(), name: indexed.name.clone(), mtime: indexed.mtime, size: indexed.size });
                } else { paths_to_stat.push(path); }
            }
        }
        Err(_) => paths_to_stat = discovered_paths,
    }

    if !paths_to_stat.is_empty() {
        let new_images: Vec<ImageInfo> = paths_to_stat.par_iter().filter_map(|path| {
            let p = Path::new(path);
            let meta = p.metadata().ok()?;
            let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
            Some(ImageInfo { path: path.clone(), name: p.file_name()?.to_string_lossy().to_string(), mtime, size: meta.len() })
        }).collect();
        all_images.extend(new_images);
    }

    let path_strings: Vec<String> = all_images.iter().map(|img| img.path.clone()).collect();
    let needs_parsing: Vec<ImageInfo> = match db_state.read(|db| Ok(db.get_indexed_stats_batch(&path_strings).unwrap_or_default())) {
        Ok(indexed_stats) => all_images.iter().filter(|img| {
            match indexed_stats.get(&img.path) { Some(&(m, s)) => m != img.mtime || s != img.size, None => true }
        }).cloned().collect(),
        Err(_) => Vec::new(),
    };
    // A chunk at a time, read outside the lock: the same reason as in rescan_watched_folder.
    for chunk in needs_parsing.chunks(RESCAN_INDEX_CHUNK) {
        let results: Vec<_> = chunk.par_iter().map(|img| (img, read_metadata(&img.path).unwrap_or_default())).collect();
        let mut state = db_state.0.lock().unwrap();
        if let Some(db) = state.as_mut() {
            let _ = db.insert_images_batch(results);
        }
    }
    all_images
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct FilterOptions { models: Vec<String>, samplers: Vec<String> }

/// The images of `rows` still on disk, in order; the index forgets the others.
///
/// Checked with the database let go — on a network drive each check is a round trip, and the
/// lock held through hundreds of them stalled every other query, the viewer's metadata for the
/// image on screen included — and in parallel, which is what round trips want.
fn keep_existing(db_state: &DbState, rows: Vec<ImageInfo>) -> Vec<ImageInfo> {
    let present: Vec<bool> = rows.par_iter().map(|img| Path::new(&img.path).exists()).collect();
    let mut kept = Vec::with_capacity(rows.len());
    let mut stale = Vec::new();
    for (img, here) in rows.into_iter().zip(present) {
        if here { kept.push(img) } else { stale.push(img.path) }
    }
    if !stale.is_empty() {
        log::info!("Search: forgetting {} image(s) no longer on disk.", stale.len());
        if let Some(db) = db_state.0.lock().unwrap().as_ref() {
            let _ = db.delete_images(&stale);
        }
    }
    kept
}

// The commands below are `async`: a plain command runs on the main thread, where waiting on the
// database (busy with the indexer) or the disk froze the whole window.

#[tauri::command(async)]
pub fn get_filter_options(db_state: tauri::State<'_, DbState>, folder: String) -> Result<FilterOptions, String> {
    db_state.read(|db| {
        let models = db.get_distinct_models(&folder).map_err(|e| e.to_string())?;
        let samplers = db.get_distinct_samplers(&folder).map_err(|e| e.to_string())?;
        Ok(FilterOptions { models, samplers })
    })
}

#[tauri::command(async)]
pub fn search_advanced_images(
    db_state: tauri::State<'_, DbState>,
    folder: String,
    query: String,
    model: String,
    sampler: String,
    sort_method: SortMethod,
    recursive: bool,
    auth_folders: Option<Vec<String>>
) -> Result<Vec<ImageInfo>, String> {
    let rows = db_state.read(|db| {
        match auth_folders.filter(|f| !f.is_empty()) {
            Some(folders) => db.search_advanced_multi(&folders, &query, &model, &sampler, sort_method),
            None => db.search_advanced(&folder, &query, &model, &sampler, sort_method, recursive),
        }
        .map_err(|e| e.to_string())
    })?;
    Ok(keep_existing(&db_state, rows))
}

/// The database is taken three times, briefly, for what only it knows — the image's prompt, its
/// tags' counts, the candidates — and never across the per-candidate work, the disk checks least
/// of all.
#[tauri::command(async)]
pub fn search_similar_images(
    db_state: tauri::State<'_, DbState>,
    auth_folders: Vec<String>,
    current_image_path: String,
    num_tags: usize,
    filter: crate::wildcard::types::WildcardFilter,
    active_folder: Option<String>,
    // Danbooru search passes this: LoRA/embedding tokens are unique per image, so they always
    // win the "rarest tag" ranking below and would be all a booru query ever gets. Similarity
    // search leaves it unset — there, matching on a shared LoRA is a legitimate signal.
    exclude_syntax_tokens: Option<bool>,
) -> Result<SimilarityResult, String> {
    log::info!(
        "[Similarity Search] START: active_folder={:?}, current_image='{}', num_tags={}, auth_folders={:?}",
        active_folder, current_image_path, num_tags, auth_folders
    );

    if auth_folders.is_empty() {
        log::warn!("[Similarity Search] END: auth_folders is empty!");
        return Ok(SimilarityResult { images: Vec::new(), matched_tags: Vec::new() });
    }

    // 1. Get current image metadata/prompt
    let current_meta = db_state.read(|db| db.get_metadata(&current_image_path).map_err(|e| e.to_string()))?
    .ok_or_else(|| "Current image metadata not found in database".to_string())?;

    let prompt = current_meta.prompt.ok_or_else(|| "Current image has no prompt/tags".to_string())?;
    if prompt.trim().is_empty() {
        log::warn!("[Similarity Search] END: Current image prompt/tags is empty!");
        return Err("Current image has empty prompt/tags".to_string());
    }

    // 2. Parse current image tags. split_prompt_tags (not a bare comma split) keeps a trailing
    //    `tag<lora:...>` from fusing into a single token, so step 3 can drop the LoRA alone.
    let current_tags: std::collections::HashSet<String> =
        crate::wildcard::utils::split_prompt_tags(&prompt).into_iter().collect();
    log::info!("[Similarity Search] Parsed tags ({} total): {:?}", current_tags.len(), current_tags);

    // 3. Filter current tags using WildcardFilter.
    //
    // Deliberately without the tag dictionary: those rules exist to keep identity out of
    // *wildcard output*, but this search ranks by rarest shared tag, and a character or
    // copyright name is the strongest similarity signal there is. Dropping them would
    // make "find more of this character" stop finding the character.
    let mut filtered_tags = crate::wildcard::filter::apply_filters(
        current_tags,
        &filter,
        crate::wildcard::filter::FilterContext::default(),
    );
    if exclude_syntax_tokens.unwrap_or(false) {
        let before = filtered_tags.len();
        filtered_tags.retain(|t| !crate::wildcard::utils::is_prompt_syntax_token(t));
        log::info!("[Similarity Search] Dropped {} LoRA/embedding token(s) from consideration.", before - filtered_tags.len());
    }
    log::info!("[Similarity Search] Filtered tags (after wildcard filters, {} remaining): {:?}", filtered_tags.len(), filtered_tags);
    if filtered_tags.is_empty() {
        log::warn!("[Similarity Search] END: No tags remaining after applying wildcard filters!");
        return Ok(SimilarityResult { images: Vec::new(), matched_tags: Vec::new() });
    }

    // 4. Read pre-computed tag frequencies from the tag_counts table — for this image's tags
    //    only (an index lookup each), not the whole table.
    let keys: Vec<String> = filtered_tags.iter().map(|t| t.trim().to_lowercase()).collect();
    let global_counts: HashMap<String, u32> =
        db_state.read(|db| db.get_tag_counts_for(&keys).map_err(|e: rusqlite::Error| e.to_string()))?;

    // 5. Select the rarest tags
    let mut tag_freqs: Vec<(String, u32)> = filtered_tags.into_iter()
        .map(|tag| {
            let key = tag.trim().to_lowercase();
            let count = global_counts.get(&key).copied().unwrap_or(1);
            (tag, count)
        })
        .collect();

    // Sort by frequency ascending (rarest first)
    tag_freqs.sort_by_key(|&(_, count)| count);
    log::info!("[Similarity Search] Filtered tag frequencies (global db counts): {:?}", tag_freqs);

    // Take the top `num_tags` rarest tags
    let selected_tags: Vec<String> = tag_freqs.into_iter()
        .take(num_tags)
        .map(|(tag, _)| tag)
        .collect();
    log::info!("[Similarity Search] Selected rarest tags: {:?}", selected_tags);

    if selected_tags.is_empty() {
        log::warn!("[Similarity Search] END: selected_tags is empty!");
        return Ok(SimilarityResult { images: Vec::new(), matched_tags: Vec::new() });
    }

    // 6. Search for images under auth_folders containing all selected tags
    let mut sql = "SELECT path, name, mtime, size, prompt FROM images WHERE (".to_string();
    let mut params: Vec<String> = Vec::new();

    // Folder condition, in the range form the path index can serve (see `db::path_scope`).
    for (i, folder) in auth_folders.iter().enumerate() {
        if i > 0 {
            sql.push_str(" OR ");
        }
        let normalized = folder.replace("\\", "/").trim_end_matches('/').to_string();
        let param_idx = params.len() + 1;
        sql.push_str(&crate::db::path_scope(param_idx));
        params.push(normalized);
    }
    sql.push_str(")");

    // Tag condition using LIKE for initial SQLite filtering
    for tag in &selected_tags {
        let param_idx = params.len() + 1;
        sql.push_str(&format!(" AND (prompt LIKE ?{} COLLATE NOCASE)", param_idx));
        params.push(format!("%{}%", tag));
    }

    sql.push_str(" ORDER BY mtime DESC");

    let candidates: Vec<(String, String, u64, u64, Option<String>)> = db_state.read(|db| {
        let mut stmt = db.conn.prepare(&sql).map_err(|e: rusqlite::Error| e.to_string())?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row: &rusqlite::Row| {
             Ok((
                 row.get::<_, String>(0)?,
                 row.get::<_, String>(1)?,
                 row.get::<_, i64>(2)? as u64,
                 row.get::<_, i64>(3)? as u64,
                 row.get::<_, Option<String>>(4)?,
             ))
        }).map_err(|e: rusqlite::Error| e.to_string())?;
        Ok(rows.into_iter().filter_map(|r| r.ok()).collect())
    })?;
    let candidates_count = candidates.len();
    log::info!("[Similarity Search] SQLite candidates found: {}", candidates_count);

    // 7. Verify candidates in Rust (exact match for all selected tags). Only the matches are then
    //    looked for on disk — after the database is let go, see `keep_existing`.
    let mut matched_images = Vec::new();
    let lower_selected: Vec<String> = selected_tags.iter().map(|t: &String| t.trim().to_lowercase()).collect();

    for (path, name, mtime, size, prompt_opt) in candidates {
        if let Some(p) = prompt_opt {
            // Parse this candidate's tags
            let candidate_tags: std::collections::HashSet<String> =
                crate::wildcard::utils::split_prompt_tags(&p)
                    .into_iter()
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s: &String| !s.is_empty())
                    .collect();

            // Check if candidate contains all selected rarest tags
            let contains_all = lower_selected.iter().all(|t| candidate_tags.contains(t));
            if contains_all {
                matched_images.push(ImageInfo { path, name, mtime, size });
            }
        }
    }

    let matched_images = keep_existing(&db_state, matched_images);

    log::info!(
        "[Similarity Search] END: matched {} similar images from {} candidates.",
        matched_images.len(), candidates_count
    );

    Ok(SimilarityResult {
        images: matched_images,
        matched_tags: selected_tags,
    })
}

/// One folder's tags, for the search box: (lowercased, as first written, images with it), sorted
/// by the lowercased form so a prefix is a contiguous run.
struct FolderTags {
    key: String,
    generation: u64,
    built: std::time::Instant,
    tags: Vec<(String, String, usize)>,
}

lazy_static! {
    static ref SUGGESTION_TAGS: Mutex<Vec<FolderTags>> = Mutex::new(Vec::new());
}

/// Folders whose tags are kept between keystrokes.
const SUGGESTION_FOLDERS: usize = 4;
/// While the indexer writes, the index changes every few milliseconds. Tags this young are recent
/// enough to suggest from; rebuilding on every keystroke would read every prompt each time again.
const SUGGESTION_FRESH_FOR: std::time::Duration = std::time::Duration::from_secs(5);

fn folder_tags(prompts: &[String]) -> Vec<(String, String, usize)> {
    let mut counts: HashMap<String, (String, usize)> = HashMap::new();
    for prompt in prompts {
        let mut seen = std::collections::HashSet::new();
        for tag in crate::wildcard::utils::split_prompt_tags(prompt) {
            let shown = tag.trim().to_string();
            let lower = shown.to_lowercase();
            if lower.is_empty() || !seen.insert(lower.clone()) { continue; }
            counts.entry(lower).or_insert_with(|| (shown, 0)).1 += 1;
        }
    }
    let mut tags: Vec<_> = counts.into_iter().map(|(lower, (shown, n))| (lower, shown, n)).collect();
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
    hits.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    hits.truncate(5);
    hits
}

fn suggest_tags(db_state: &DbState, folder: &str, recursive: bool, prefix: &str) -> Result<Vec<(String, usize)>, String> {
    let key = format!("{}|{}", folder.replace('\\', "/").trim_end_matches('/').to_lowercase(), recursive);
    let generation = crate::db::write_generation();
    {
        let cache = SUGGESTION_TAGS.lock().unwrap();
        if let Some(f) = cache.iter().find(|f| f.key == key && (f.generation == generation || f.built.elapsed() < SUGGESTION_FRESH_FOR)) {
            return Ok(tags_with_prefix(&f.tags, prefix));
        }
    }
    // Only the read holds the database; the splitting and counting run after it is released.
    let prompts = db_state.read(|db| Ok(db.get_all_prompts(folder, recursive).unwrap_or_default()))?;
    let tags = folder_tags(&prompts);
    let hits = tags_with_prefix(&tags, prefix);
    let mut cache = SUGGESTION_TAGS.lock().unwrap();
    cache.retain(|f| f.key != key);
    cache.insert(0, FolderTags { key, generation, built: std::time::Instant::now(), tags });
    cache.truncate(SUGGESTION_FOLDERS);
    Ok(hits)
}

/// Tags of the open folder starting with what is being typed, commonest first.
///
/// It used to read and split every prompt of the folder on each keystroke, on the main thread and
/// holding the database: at 30k images that is megabytes of text per letter typed. The folder's
/// tag list is now built once and reused until the index changes.
#[tauri::command]
pub async fn get_tag_suggestions(app_handle: tauri::AppHandle, folder: String, current_input: String, recursive: bool) -> Result<Vec<(String, usize)>, String> {
    let prefix = current_input.trim().to_lowercase();
    if prefix.is_empty() { return Ok(Vec::new()); }
    tauri::async_runtime::spawn_blocking(move || suggest_tags(&app_handle.state::<DbState>(), &folder, recursive, &prefix))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command(async)]
pub fn search_images(db_state: tauri::State<'_, DbState>, folder: String, query: String) -> Result<Vec<ImageInfo>, String> {
    let rows = db_state.read(|db| db.search(&folder, &query).map_err(|e| e.to_string()))?;
    Ok(keep_existing(&db_state, rows))
}

#[tauri::command(async)]
pub fn get_batch_range(db_state: tauri::State<'_, DbState>, paths: Vec<String>, current_index: usize) -> Result<(usize, usize), String> {
    if paths.is_empty() || current_index >= paths.len() { return Ok((current_index, current_index)); }
    let current_path = Path::new(&paths[current_index]);
    let folder = current_path.parent().map(|p| p.to_string_lossy().to_string());
    // The folder's prompts in one query, then the lock is let go: a miss below reads the file.
    let cached_prompts = db_state.read(|db| Ok(folder.and_then(|f| db.get_folder_prompts(&f).ok())))?;
    let get_prompt = |index: usize| -> Option<String> {
        let path = &paths[index];
        if let Some(cache) = &cached_prompts { if let Some(cached_val) = cache.get(path) { return cached_val.clone(); } }
        read_metadata(path).ok().and_then(|m| m.prompt)
    };
    let target_prompt = match get_prompt(current_index) { Some(p) => p, None => return Ok((current_index, current_index)) };
    let mut start = current_index;
    let mut end = current_index;
    while start > 0 { if let Some(p) = get_prompt(start - 1) { if p == target_prompt { start -= 1; continue; } } break; }
    while end < paths.len() - 1 { if let Some(p) = get_prompt(end + 1) { if p == target_prompt { end += 1; continue; } } break; }
    Ok((start, end))
}

#[cfg(test)]
mod delta_tests {
    use super::*;

    fn img(p: &str, m: u64) -> ImageInfo {
        ImageInfo { path: p.to_string(), name: p.rsplit('/').next().unwrap().to_string(), mtime: m, size: 10 }
    }

    /// The page's side of a delta: drop `removed`, then insert `added` in index order (past the
    /// end appends, as `splice` does).
    fn apply(list: &[ImageInfo], d: &FolderDelta) -> Vec<ImageInfo> {
        let gone: std::collections::HashSet<&str> = d.removed.iter().map(|s| s.as_str()).collect();
        let mut out: Vec<ImageInfo> = list.iter().filter(|i| !gone.contains(i.path.as_str())).cloned().collect();
        for (idx, i) in &d.added { let at = (*idx).min(out.len()); out.insert(at, i.clone()); }
        out
    }

    fn paths(l: &[ImageInfo]) -> Vec<&str> { l.iter().map(|i| i.path.as_str()).collect() }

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
        // Newest first: b was rewritten (newer mtime) and moves to the front; c is gone; d is new.
        let prev = vec![img("F/c.png", 3), img("F/b.png", 2), img("F/a.png", 1)];
        let next = vec![img("F/b.png", 9), img("F/d.png", 4), img("F/a.png", 1)];
        let d = listing_delta("F", &prev, &next).unwrap();
        let got = apply(&prev, &d);
        assert_eq!(got.iter().map(|i| (i.path.as_str(), i.mtime)).collect::<Vec<_>>(), vec![("F/b.png", 9), ("F/d.png", 4), ("F/a.png", 1)]);
        assert_eq!(listing_checksum(&got), d.checksum);
    }

    #[test]
    fn no_change_sends_nothing_and_a_stale_list_is_detectable() {
        let prev = vec![img("F/a.png", 1), img("F/b.png", 2)];
        assert!(listing_delta("F", &prev, &prev).is_none());
        let reordered = vec![img("F/b.png", 2), img("F/a.png", 1)];
        assert_eq!(paths(&apply(&prev, &listing_delta("F", &prev, &reordered).unwrap())), vec!["F/b.png", "F/a.png"]);
        let next = vec![img("F/a.png", 1), img("F/b.png", 2), img("F/c.png", 3)];
        let d = listing_delta("F", &prev, &next).unwrap();
        // A page whose list had already lost b (say, trashed from the app) comes out short: the
        // total and checksum no longer match, which is its cue to rescan.
        let stale = apply(&[img("F/a.png", 1)], &d);
        assert!(stale.len() != d.total || listing_checksum(&stale) != d.checksum);
    }

    /// The page's checksum (App.tsx) hashes UTF-16 code units; a non-ASCII path must agree.
    #[test]
    fn checksum_of_a_known_path() {
        assert_eq!(listing_checksum(&[img("E:/출력/a.png", 1)]), 0xa7ea_5459);
    }
}

#[cfg(test)]
mod rescan_worker_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    /// A burst of events is a few rescans, not one each; an event during a rescan still gets one
    /// after it; and dropping the watcher's handle ends the thread.
    #[test]
    fn events_coalesce_and_the_worker_stops_with_the_watcher() {
        let queue = RescanQueue::new();
        let runs = Arc::new(AtomicUsize::new(0));
        let r = runs.clone();
        let worker = spawn_rescan_worker(queue.clone(), Duration::from_millis(30), move || {
            r.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(60));
        });
        let stop = StopOnDrop(queue.clone());

        // The burst is timed, not counted: a 1 ms sleep can take 15 ms on Windows, and under a
        // loaded test run 200 of them stretched the burst long enough for 8 honest rescans.
        let start = std::time::Instant::now();
        let mut marks = 0usize;
        while start.elapsed() < Duration::from_millis(200) {
            queue.mark_dirty();
            marks += 1;
            std::thread::yield_now();
        }
        let burst = start.elapsed();
        std::thread::sleep(Duration::from_millis(400));
        let after_burst = runs.load(Ordering::SeqCst);
        // A rescan starts at most once per settle + rescan (90 ms) while the burst lasts, and
        // once more after it: never once per event.
        let ceiling = burst.as_millis() as usize / 90 + 2;
        assert!((1..=ceiling).contains(&after_burst), "{after_burst} rescans for a {burst:?} burst (ceiling {ceiling})");
        assert!(after_burst * 10 < marks, "{after_burst} rescans for {marks} events");

        // Marked while a rescan is running: one more follows it. Waited for, not slept on — a
        // fixed sleep under load could land both marks before the worker cleared the flag, and it
        // would rightly merge them into one rescan.
        let wait_for = |n: usize| {
            let start = std::time::Instant::now();
            while runs.load(Ordering::SeqCst) < n && start.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(2));
            }
            runs.load(Ordering::SeqCst)
        };
        queue.mark_dirty();
        // The count goes up as a rescan starts, and the rescan then takes 60 ms.
        assert!(wait_for(after_burst + 1) > after_burst, "no rescan after a mark");
        queue.mark_dirty();
        let total = wait_for(after_burst + 2);
        assert!(total >= after_burst + 2, "a mark during a rescan was lost ({total} after {after_burst})");

        drop(stop);
        worker.join().unwrap();
    }
}

#[cfg(test)]
mod path_check_tests {
    use super::*;

    /// A path that doesn't exist yet used to pass unchecked — whatever folder it named.
    #[test]
    fn a_path_that_does_not_exist_yet_is_checked_through_its_parent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(dir.path().join("other")).unwrap();
        let root_c = root.canonicalize().unwrap();
        let check = |p: PathBuf| check_under_root(&p.to_string_lossy(), &root_c);

        assert!(check(root.join("sub").join("new.png")).is_ok());
        assert!(check(root.join("sub").join("new_dir").join("deeper").join("x.png")).is_ok());
        assert!(check(root.join("sub")).is_ok());
        assert!(check(dir.path().join("other").join("x.png")).is_err());
        assert!(check(dir.path().join("elsewhere").join("x.png")).is_err());
        assert!(check(root.join("..").join("other").join("x.png")).is_err());
        assert!(check(root.join("missing").join("..").join("..").join("other").join("x.png")).is_err());
        // An existing path is resolved by the file system: this one is the root itself.
        assert_eq!(check(root.join("sub").join("..")).unwrap(), root_c);
    }

    #[test]
    fn a_picked_file_must_be_a_plain_file_outside_system_folders() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.png");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(check_picked_file(&file.to_string_lossy()).unwrap(), file.canonicalize().unwrap());
        assert!(check_picked_file(&dir.path().join("missing.png").to_string_lossy()).is_err());
        assert!(check_picked_file(&dir.path().to_string_lossy()).is_err(), "a folder is not a file");

        #[cfg(windows)]
        let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("notepad.exe");
        #[cfg(not(windows))]
        let system = std::path::PathBuf::from("/etc/hosts");
        if system.exists() {
            assert!(check_picked_file(&system.to_string_lossy()).unwrap_err().contains("system folder"));
        }

        // Making a link needs a privilege Windows does not give by default; test it where it can.
        #[cfg(unix)]
        {
            let link = dir.path().join("link.png");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert!(check_picked_file(&link.to_string_lossy()).unwrap_err().contains("link"));
        }
        #[cfg(windows)]
        {
            let link = dir.path().join("link.png");
            if std::os::windows::fs::symlink_file(&file, &link).is_ok() {
                assert!(check_picked_file(&link.to_string_lossy()).unwrap_err().contains("link"));
            }
        }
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
        assert_eq!(tags_with_prefix(&tags, "smi"), vec![("smile".to_string(), 2), ("smiling".to_string(), 1)]);
        assert_eq!(tags_with_prefix(&tags, "blue"), vec![("blue sky".to_string(), 2), ("blue eyes".to_string(), 1)]);
        // What is already typed in full is not suggested back.
        assert_eq!(tags_with_prefix(&tags, "smile"), Vec::<(String, usize)>::new());
        assert!(tags_with_prefix(&tags, "zzz").is_empty());
    }

    #[test]
    fn at_most_five_are_suggested() {
        let prompts: Vec<String> = (0..9).map(|i| format!("tag{i}")).collect();
        assert_eq!(tags_with_prefix(&folder_tags(&prompts), "tag").len(), 5);
    }
}
