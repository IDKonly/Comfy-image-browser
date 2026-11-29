use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::sse::{Event, KeepAlive, Sse},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, oneshot};
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;
use std::net::SocketAddr;
use notify::{EventKind, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};

#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct MobileServerSettings {
    pub enabled: bool,
    pub port: u16,
    pub local_only: bool,
    pub authorized_folders: Vec<String>,
    /// NSFW keywords used to hide images from the feed when SFW mode is on. `serde(default)`
    /// keeps older front-ends (that don't send this field) deserializing cleanly.
    #[serde(default)]
    pub nsfw_tags: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct MobileState {
    pub recent_folders: Vec<String>,
    pub authorized_folders: Vec<String>,
}

pub struct ServerHandle {
    pub shutdown_tx: oneshot::Sender<()>,
}

/// A new image observed by the live-feed watcher. `folder` is the normalized (forward-slash)
/// active folder the event belongs to, so each SSE subscriber can ignore events for folders
/// other than the one it is watching.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedEvent {
    pub folder: String,
    pub path: String,
    pub name: String,
    /// Epoch millis, so the client can order live arrivals the same way `sort=mtime` does.
    pub mtime: u64,
    /// Pixel size, so a live arrival takes its real shape in the grid straight away.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub w: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h: Option<u32>,
    /// SFW verdict decided once, here, at discovery time — a subscriber in SFW mode then costs
    /// a flag test instead of a metadata read per connection. Not sent to the client.
    #[serde(skip)]
    pub nsfw: bool,
}

/// A folder watcher plus the number of `/api/feed` streams currently relying on it. Watchers are
/// per folder rather than one global one: two phones (or a phone mid-reconnect) can be watching
/// different folders, and re-targeting a single watcher silently killed the other one's feed.
pub struct FeedWatch {
    /// Held only to keep the watcher alive; dropping this entry stops watching the folder.
    #[allow(dead_code)]
    pub watcher: notify::RecommendedWatcher,
    pub subscribers: usize,
}

pub struct GlobalMobileState {
    pub settings: MobileServerSettings,
    pub state: MobileState,
    pub handle: Option<ServerHandle>,
    /// Who the server runs inside: the desktop app or the standalone NAS server. `None` until the
    /// app first configures the server; actions then answer that the host isn't available.
    pub host: Option<Arc<dyn FeedHost>>,
    /// Broadcast channel fanning live-feed events out to every connected `/api/feed` stream.
    pub feed_tx: broadcast::Sender<FeedEvent>,
    /// Active watchers, keyed by normalized (forward-slash) folder.
    pub feed_watchers: std::collections::HashMap<String, FeedWatch>,
}

pub type SharedState = Arc<Mutex<GlobalMobileState>>;

/// What the server needs from whoever runs it. The desktop app answers from its image index and
/// moves files through the viewer's own file operations, so the index follows every move; the
/// standalone NAS server (`nas-feed/`) keeps its own prompt cache and moves plain files.
pub trait FeedHost: Send + Sync {
    /// Prompts already known for the images directly in `folder`, keyed by path. Images missing
    /// from the map are judged by reading the file, within the SFW parse budget.
    fn folder_prompts(&self, folder: &str) -> std::collections::HashMap<String, Option<String>>;
    /// Move `path` into the `_Keep` folder beside it.
    fn keep(&self, path: &str) -> Result<(), String>;
    /// Move `path` into the `_Trash` folder beside it (or delete it if it is already there).
    fn trash(&self, path: &str) -> Result<(), String>;
    /// Move a kept/trashed file at `current` back to `original`, answering where it landed
    /// (beside `original` under a free name when another file has taken it since).
    fn undo(&self, original: &str, current: &str) -> Result<String, String>;
}

/// Query flags arrive as strings; treat the usual truthy spellings as set.
fn truthy(v: &Option<String>) -> bool {
    matches!(v.as_deref(), Some("1") | Some("true"))
}

#[derive(Deserialize)]
pub struct SubfoldersQuery {
    pub path: String,
}

#[derive(Deserialize)]
pub struct ImagesQuery {
    pub folder: String,
    /// "1"/"true" enables SFW mode: images whose prompt/filename match an NSFW keyword
    /// are excluded from the feed.
    #[serde(default)]
    pub sfw: Option<String>,
    /// "mtime" (oldest first), "mtime_desc" (newest first), "name" (the default) or "name_desc".
    /// A freshly generated image lands at the end of an ascending order and at the start of a
    /// descending one; the page watches for new images at whichever end that is.
    #[serde(default)]
    pub sort: Option<String>,
    #[serde(default)]
    pub offset: Option<usize>,
    #[serde(default)]
    pub limit: Option<usize>,
    /// "1"/"true" serves the LAST `limit` entries instead of the page at `offset`. This is what
    /// pull-to-refresh at the end of the feed asks for.
    #[serde(default)]
    pub tail: Option<String>,
    /// A path to find in the current ordering. The page returned contains it and `locateIndex`
    /// reports where it landed — how Resume survives images moving in and out of the folder.
    #[serde(default)]
    pub locate: Option<String>,
    /// Page anchors: serve the entries directly after / before this path in the ordering.
    ///
    /// Paging by number breaks under the feed's own actions — every image sent to `_Keep` or
    /// `_Trash` leaves the folder and pulls every later index down one, so "give me offset 120"
    /// silently skips as many images as the user just classified. Anchoring to a path the client
    /// actually holds keeps the sequence continuous no matter how much moved underneath it.
    #[serde(default)]
    pub after: Option<String>,
    #[serde(default)]
    pub before: Option<String>,
    /// Optional comma-separated search query matched against filename and prompt (prefix `-` excludes).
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
    /// "1"/"true" serves the image as a download (Content-Disposition: attachment) so mobile
    /// browsers save it to the device instead of displaying it inline.
    #[serde(default)]
    pub dl: Option<String>,
}

#[derive(Deserialize)]
pub struct ThumbQuery {
    pub path: String,
    /// Edge in pixels; the phone grid's size when absent. The desktop app asks for its own sizes
    /// (512 for the grid, more for previews) when it reads NAS folders through the server.
    #[serde(default)]
    pub size: Option<u32>,
}

#[derive(Deserialize)]
pub struct FeedQuery {
    pub folder: String,
    /// "1"/"true": drop images judged NSFW instead of streaming them. Without this the SFW
    /// toggle only filtered the browse listing, and a live arrival walked straight past it.
    #[serde(default)]
    pub sfw: Option<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ImageEntry {
    pub path: String,
    pub name: String,
    /// Modification time in epoch millis; 0 when the filesystem wouldn't say.
    pub mtime: u64,
    /// Pixel size, so the grid can reserve each tile's box before its thumbnail arrives. Read
    /// (from the file header) only for the entries of the page being served, never for the whole
    /// listing; absent when the header can't be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub w: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h: Option<u32>,
}

/// One page of a folder's images. `total` counts the whole (SFW-filtered) ordering, so the client
/// can show real progress and know where the end is without holding every entry.
#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ImagesPage {
    pub total: usize,
    pub offset: usize,
    pub images: Vec<ImageEntry>,
    pub locate_index: Option<usize>,
    /// Whether the ordering continues past this page. The client asks this rather than comparing
    /// counts, because its own numbering drifts from the server's as images are classified away.
    pub has_more: bool,
    /// Whether an `after`/`before` anchor was found. False means the anchor itself left the folder
    /// and the page fell back to `offset`, so the client can expect a seam.
    pub anchor_found: bool,
    /// SFW mode only: how many images a keyword match hid...
    pub hidden_nsfw: usize,
    /// ...and how many were hidden because their prompt could not be read at all.
    pub hidden_unknown: usize,
}

const DEFAULT_PAGE: usize = 60;
const MAX_PAGE: usize = 500;

/// SFW mode judges an image from its indexed prompt. For images the index hasn't seen — the
/// just-generated ones the live feed exists for — the prompt is read off the file instead. That
/// read is bounded: at most `SFW_PARSE_BUDGET` files per request, and skipped altogether when a
/// folder is so far from indexed that parsing a way through it would stall the request.
const SFW_PARSE_BUDGET: usize = 150;
const SFW_PARSE_GIVE_UP: usize = 600;

fn is_image_ext(p: &Path) -> bool {
    p.extension()
        .map(|e| {
            let e = e.to_string_lossy().to_lowercase();
            e == "png" || e == "jpg" || e == "jpeg" || e == "webp"
        })
        .unwrap_or(false)
}

/// `p` with `root` and the separator after it removed, or the whole path when `p` is not under
/// `root`. Case-insensitive on Windows, where the same folder reaches us in either case.
fn strip_root<'a>(p_norm: &'a str, root_norm: &str) -> &'a str {
    let scope = comfy_core::normalize_folder_scope(root_norm);
    if scope.is_empty() {
        return p_norm;
    }
    if scope == "/" {
        return p_norm.strip_prefix('/').unwrap_or(p_norm);
    }
    let root = scope.strip_suffix('/').unwrap_or(&scope);
    let cut = root.len();
    if p_norm.len() > cut && p_norm.as_bytes()[cut] == b'/' && p_norm[..cut].eq_ignore_ascii_case(root)
    {
        &p_norm[cut + 1..]
    } else {
        p_norm
    }
}

/// Is `p` a real image we want to surface in the live feed?
///
/// Hidden/system buckets (`_Trash`, `_Keep`, dotfolders) are skipped so re-shelving an image
/// doesn't re-announce it — but only for the path *below* `root_norm`. The watched folder's own
/// path may legitimately contain such a segment (`D:/AI/_comfy/output`, `C:/Users/me/.comfy`),
/// and testing the absolute path there silenced the live feed for the whole folder.
fn is_feed_image(p: &Path, root_norm: &str) -> bool {
    if !is_image_ext(p) {
        return false;
    }
    let p_norm = p.to_string_lossy().replace('\\', "/");
    !strip_root(&p_norm, root_norm)
        .split('/')
        .any(|s| s.starts_with('_') || s.starts_with('.'))
}

fn mtime_millis(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// What SFW mode concluded about one image.
enum Verdict {
    Sfw,
    Nsfw,
    /// Nothing could be read about it. Hidden, because a feed the user put in SFW mode must not
    /// surface an image it was unable to judge.
    Unknown,
}

/// The inputs an SFW pass needs: the keyword matcher, and the prompts the index already knows
/// (keyed by lowercase basename — filenames are unique within a folder, which sidesteps
/// separator and normalization differences between disk paths and DB-stored ones).
struct SfwCtx {
    matcher: crate::nsfw::NsfwMatcher,
    indexed: std::collections::HashMap<String, Option<String>>,
}

impl SfwCtx {
    /// `budget` is the shared allowance of on-demand metadata reads, decremented as they happen.
    fn judge(&self, path: &Path, lower_name: &str, budget: &mut usize) -> Verdict {
        if self.matcher.is_nsfw(None, Some(lower_name)) {
            return Verdict::Nsfw;
        }
        // A row in the index is authoritative, including one that recorded no prompt.
        if let Some(prompt) = self.indexed.get(lower_name) {
            return if self.matcher.is_nsfw(prompt.as_deref(), None) {
                Verdict::Nsfw
            } else {
                Verdict::Sfw
            };
        }
        if *budget == 0 {
            return Verdict::Unknown;
        }
        *budget -= 1;
        match crate::metadata::read_metadata(path) {
            Ok(meta) => {
                if self.matcher.is_nsfw(meta.prompt.as_deref(), None) {
                    Verdict::Nsfw
                } else {
                    Verdict::Sfw
                }
            }
            Err(_) => Verdict::Unknown,
        }
    }
}

/// The order a folder is served in, from the `sort` query value. Anything unrecognised is by name,
/// which is what `sort` meant before it had a direction.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Order {
    NameAsc,
    NameDesc,
    MtimeAsc,
    MtimeDesc,
}

impl Order {
    fn parse(sort: Option<&str>) -> Order {
        match sort {
            Some("mtime") => Order::MtimeAsc,
            Some("mtime_desc") => Order::MtimeDesc,
            Some("name_desc") => Order::NameDesc,
            _ => Order::NameAsc,
        }
    }
}

struct Listing {
    entries: Vec<ImageEntry>,
    hidden_nsfw: usize,
    hidden_unknown: usize,
}

/// A folder's listing, kept between requests, with a path -> position index for the anchors.
///
/// Every page request used to list the whole folder again — read it, stat and sort every entry,
/// and in SFW mode load every prompt the index has for it and judge each one — and then find its
/// anchor by walking the result comparing normalised copies of every path. Paging through a
/// folder of tens of thousands that way costs the whole folder per page. The listing only changes
/// when files arrive, leave or are renamed, and each of those updates the directory's own
/// modification time, which is what the cache is checked against.
struct CachedListing {
    folder: String,
    order: Order,
    sfw_key: Option<u64>,
    dir_mtime: Option<std::time::SystemTime>,
    /// When it was listed. Trusted only if that was well after the directory's last change — a
    /// change in the same clock tick as the listing would otherwise go unseen.
    listed_at: std::time::SystemTime,
    at: std::time::Instant,
    listing: Arc<Listing>,
    index: Arc<std::collections::HashMap<String, usize>>,
}

/// How long a listing is trusted even when the directory claims not to have changed (filesystems
/// that don't keep directory times), and — shorter — when SFW mode hid images it could not judge
/// yet, which the index may be able to judge a moment later.
const LISTING_TTL: std::time::Duration = std::time::Duration::from_secs(30);
const LISTING_TTL_UNJUDGED: std::time::Duration = std::time::Duration::from_secs(3);
const LISTING_CACHE_SLOTS: usize = 4;
/// A directory changed this recently isn't cached at all. Its time is only as fine as the system
/// clock's tick (~15ms on Windows), so two changes inside one tick leave the same time behind —
/// and a listing taken between them would look current after the second.
const LISTING_SETTLE: std::time::Duration = std::time::Duration::from_secs(2);

fn listing_cache() -> &'static Mutex<Vec<CachedListing>> {
    static CACHE: std::sync::OnceLock<Mutex<Vec<CachedListing>>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

/// Paths as the anchors compare them: separators and case don't matter.
fn path_key(p: &str) -> String {
    p.replace('\\', "/").to_lowercase()
}

/// The folder's listing (and its path index), from the cache while the directory is unchanged.
/// `sfw` is only called on a miss: building it reads every prompt the index has for the folder.
fn cached_listing(
    folder: &str,
    order: Order,
    sfw_key: Option<u64>,
    sfw: impl FnOnce() -> Option<SfwCtx>,
) -> (Arc<Listing>, Arc<std::collections::HashMap<String, usize>>) {
    let dir_mtime = std::fs::metadata(folder).and_then(|m| m.modified()).ok();
    let settled = dir_mtime
        .and_then(|t| std::time::SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age >= LISTING_SETTLE);
    if settled {
        let cache = listing_cache().lock().unwrap();
        if let Some(c) = cache.iter().find(|c| c.folder == folder && c.order == order && c.sfw_key == sfw_key) {
            let ttl = if c.listing.hidden_unknown > 0 { LISTING_TTL_UNJUDGED } else { LISTING_TTL };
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
    let listing = Arc::new(list_folder_images(folder, order, ctx.as_ref()));
    let index: Arc<std::collections::HashMap<String, usize>> =
        Arc::new(listing.entries.iter().enumerate().map(|(i, e)| (path_key(&e.path), i)).collect());
    let mut cache = listing_cache().lock().unwrap();
    cache.retain(|c| !(c.folder == folder && c.order == order && c.sfw_key == sfw_key));
    cache.push(CachedListing {
        folder: folder.to_string(),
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

/// Every image in `folder` (non-recursive) in feed order, with SFW mode already applied.
///
/// Filtering happens over the whole ordering rather than per page: a hidden image shifts every
/// index behind it, and the client addresses images by index (`offset`, Resume, jump-to-number).
fn list_folder_images(folder: &str, order: Order, sfw: Option<&SfwCtx>) -> Listing {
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
                ImageEntry { path: p.to_string_lossy().to_string(), name, mtime, w: None, h: None },
                lower,
            ));
        }
    }

    // A descending order is exactly the ascending one read backwards, ties included.
    match order {
        Order::MtimeAsc => candidates.sort_by(|a, b| a.0.mtime.cmp(&b.0.mtime).then_with(|| a.1.cmp(&b.1))),
        Order::MtimeDesc => candidates.sort_by(|a, b| b.0.mtime.cmp(&a.0.mtime).then_with(|| b.1.cmp(&a.1))),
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

    // A folder this far from indexed can't be parsed out of within a request; hide what the
    // index doesn't cover and let the client say so, rather than blocking on thousands of reads.
    let unindexed = candidates.iter().filter(|(_, l)| !ctx.indexed.contains_key(l)).count();
    let mut budget = if unindexed > SFW_PARSE_GIVE_UP { 0 } else { SFW_PARSE_BUDGET };
    if budget == 0 && unindexed > 0 {
        log::warn!(
            "SFW mode: {} of {} images in {} are not indexed; hiding them unjudged",
            unindexed,
            candidates.len(),
            folder
        );
    }

    let mut out = Listing { entries: Vec::new(), hidden_nsfw: 0, hidden_unknown: 0 };
    for (entry, lower) in candidates {
        match ctx.judge(Path::new(&entry.path), &lower, &mut budget) {
            Verdict::Sfw => out.entries.push(entry),
            Verdict::Nsfw => out.hidden_nsfw += 1,
            Verdict::Unknown => out.hidden_unknown += 1,
        }
    }
    out
}

/// SFW verdict for a file the index cannot be expected to know: a live-feed arrival is seconds
/// old, so its prompt is read straight off the file. An unreadable file counts as NSFW.
fn judge_live_file(nsfw_tags: &[String], path: &Path, name: &str) -> bool {
    let matcher = crate::nsfw::NsfwMatcher::new(nsfw_tags);
    if matcher.is_empty() {
        return false;
    }
    if matcher.is_nsfw(None, Some(&name.to_lowercase())) {
        return true;
    }
    match crate::metadata::read_metadata(path) {
        Ok(meta) => matcher.is_nsfw(meta.prompt.as_deref(), None),
        Err(e) => {
            log::debug!("Live feed: can't read metadata of {:?} ({}); treating as NSFW", path, e);
            true
        }
    }
}

/// Asynchronously waits until `path` is completely written by an external generator (e.g. ComfyUI).
/// Validates file size stability and format-specific end markers (PNG IEND, JPEG EOI, WEBP header).
async fn wait_for_file_complete(path: PathBuf) -> bool {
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

                // If file size has been stable for at least 2 consecutive polling intervals (~150ms)
                if stable_count >= 2 {
                    if is_image_complete(&path).await {
                        return true;
                    }
                }
            }
        }

        tokio::time::sleep(tokio::time::Duration::from_millis(75)).await;
    }
}

async fn is_image_complete(path: &Path) -> bool {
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
        // PNG IEND chunk is 12 bytes at the very end of the file
        if file.seek(std::io::SeekFrom::End(-12)).await.is_err() {
            return false;
        }
        let mut buf = [0u8; 12];
        if file.read_exact(&mut buf).await.is_err() {
            return false;
        }
        // Offset 4..8 of IEND chunk must be b"IEND"
        return &buf[4..8] == b"IEND";
    } else if ext == "jpg" || ext == "jpeg" {
        // JPEG ends with 0xFF 0xD9 (EOI marker)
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

/// One `/api/feed` stream's claim on a folder watcher. Held by the stream, so the watcher is
/// released exactly when the last subscriber for that folder disconnects.
pub struct FeedSubscription {
    state: SharedState,
    folder: String,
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

/// Watch `folder_norm` (recursive) for the caller's stream, sharing an existing watcher when one
/// is already up for that folder. New image files are broadcast to feed_tx, each carrying the SFW
/// verdict so subscribers don't each have to read the file.
fn acquire_feed_watcher(state: &SharedState, folder_norm: &str) -> Option<FeedSubscription> {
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
    // Weak, so a live watcher's callback doesn't keep the state it lives in alive through itself.
    let weak_state = Arc::downgrade(state);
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
                let tx = tx.clone();
                let root = root.clone();
                let weak_state = weak_state.clone();
                let path_buf = p.clone();
                handle.spawn(async move {
                    if !wait_for_file_complete(path_buf.clone()).await {
                        return;
                    }
                    let name = path_buf
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let nsfw_tags = match weak_state.upgrade() {
                        Some(s) => s.lock().unwrap().settings.nsfw_tags.clone(),
                        None => return,
                    };
                    let judged = {
                        let path_buf = path_buf.clone();
                        let name = name.clone();
                        tokio::task::spawn_blocking(move || {
                            judge_live_file(&nsfw_tags, &path_buf, &name)
                        })
                        .await
                        .unwrap_or(true)
                    };
                    let mtime = tokio::fs::metadata(&path_buf)
                        .await
                        .map(|m| mtime_millis(&m))
                        .unwrap_or(0);
                    // The file is complete by now (waited for above), so its header is readable.
                    let (w, h) = image::image_dimensions(&path_buf)
                        .map(|(w, h)| (Some(w), Some(h)))
                        .unwrap_or((None, None));
                    let path = path_buf.to_string_lossy().replace('\\', "/");
                    log::debug!(
                        "Live feed event ready: {} (nsfw={}, {} subscribers)",
                        path,
                        judged,
                        tx.receiver_count()
                    );
                    let _ = tx.send(FeedEvent { folder: root, path, name, mtime, w, h, nsfw: judged });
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

    // notify (ReadDirectoryChangesW on Windows) needs a native-separator path. The folder the
    // phone sends may use `/` (root/recent folders are stored normalized) or `\` (subfolders
    // from read_dir), so convert to the platform separator before watching.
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
        // Another connection for this folder won the race; ours drops with this branch.
        std::collections::hash_map::Entry::Occupied(mut e) => e.get_mut().subscribers += 1,
        std::collections::hash_map::Entry::Vacant(e) => {
            e.insert(FeedWatch { watcher, subscribers: 1 });
        }
    }
    Some(claim())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionRequest {
    /// One image. Answered in plain text, as it always was.
    #[serde(default)]
    pub path: Option<String>,
    /// A batch (the grid's multi-select and cull). Answered with a JSON [`BatchResult`], because a
    /// batch can half-succeed and the client has to know which tiles to put back.
    #[serde(default)]
    pub paths: Option<Vec<String>>,
    pub action: String,
    /// For the `undo` action: which bucket the file was moved into ("keep" | "trash").
    #[serde(default)]
    pub prev_action: Option<String>,
}

/// Helper to check if a path is within approved roots
fn is_path_authorized(path: &Path, gs: &GlobalMobileState) -> bool {
    is_under_roots(path, gs.settings.authorized_folders.iter().chain(gs.state.recent_folders.iter()))
}

pub fn is_under_roots<'a>(path: &Path, roots: impl Iterator<Item = &'a String>) -> bool {
    let roots: Vec<PathBuf> = roots.map(PathBuf::from).collect();

    // Normalize target path: handle Windows prefix and case
    let target = match path.canonicalize() {
        Ok(p) => p,
        Err(_) => return false,
    };

    for root in roots {
        if let Ok(abs_root) = root.canonicalize() {
            // Check if target is equal to or a subpath of root
            if target.starts_with(&abs_root) {
                return true;
            }
        }
    }
    false
}

/// Domain endings of names that only exist on a local network (or a tailnet), which a public web
/// page can't make a browser resolve to this PC.
const LOCAL_NAME_SUFFIXES: [&str; 7] = [".local", ".lan", ".home", ".home.arpa", ".internal", ".localdomain", ".ts.net"];

/// Whether a request's `Host` names this server the way a phone or this PC would: an address,
/// `localhost`, or a name on the local network — and only loopback ones while the server is
/// restricted to this PC.
///
/// Anything else is DNS rebinding: a web page on a public domain the attacker points at this
/// PC's address reads the API as its own origin, past both CORS and the loopback bind. A request
/// without a `Host` isn't from a browser and passes.
pub fn host_allowed(host: Option<&str>, local_only: bool) -> bool {
    let Some(host) = host else { return true };
    let host = host.trim().to_ascii_lowercase();
    let name = if let Some(rest) = host.strip_prefix('[') {
        match rest.split_once(']') {
            Some((addr, _)) => addr.to_string(),
            None => return false,
        }
    } else {
        match host.rsplit_once(':') {
            Some((name, port)) if port.chars().all(|c| c.is_ascii_digit()) => name.to_string(),
            Some(_) => return false,
            None => host.clone(),
        }
    };
    let name = name.trim_end_matches('.');
    if let Ok(ip) = name.parse::<std::net::IpAddr>() {
        return !local_only || ip.is_loopback();
    }
    if name == "localhost" || name.ends_with(".localhost") || name.ends_with(".ts.net") {
        return true;
    }
    !local_only && !name.is_empty() && (!name.contains('.') || LOCAL_NAME_SUFFIXES.iter().any(|s| name.ends_with(s)))
}

async fn host_guard(local_only: bool, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let host = req.headers().get(axum::http::header::HOST).and_then(|v| v.to_str().ok()).map(str::to_string);
    if !host_allowed(host.as_deref(), local_only) {
        log::warn!("Mobile server: refused a request for host {:?}", host);
        return (StatusCode::FORBIDDEN, "Unknown host").into_response();
    }
    next.run(req).await
}

/// `app` with the host check outermost, so a request for some other host is turned away before
/// anything else reads it.
fn behind_host_guard(app: Router, local_only: bool) -> Router {
    app.layer(axum::middleware::from_fn(move |req: axum::extract::Request, next: axum::middleware::Next| {
        host_guard(local_only, req, next)
    }))
}

#[cfg(not(feed_standalone))]
fn behind_login(app: Router, auth: Arc<crate::mobile_auth::Auth>) -> Router {
    app.layer(axum::middleware::from_fn_with_state(auth, crate::mobile_auth::require_login))
}

/// Start the app's mobile server, behind the mobile password when one is set (see mobile_auth).
pub async fn start_server(shared_state: SharedState) {
    serve(shared_state, true).await
}

/// No CORS layer: the page is served from this server, so everything it fetches is same-origin
/// already. `CorsLayer::permissive()` was what let any web page open in a browser on this PC —
/// or the network, with the server open to it — read the API and send Keep/Trash requests.
async fn serve(shared_state: SharedState, with_login: bool) {
    let (settings, shutdown_tx) = {
        let mut gs = shared_state.lock().unwrap();
        if gs.handle.is_some() {
            return;
        }
        let (tx, rx) = oneshot::channel();
        gs.handle = Some(ServerHandle { shutdown_tx: tx });
        (gs.settings.clone(), rx)
    };

    if !settings.enabled {
        return;
    }

    let addr = if settings.local_only {
        SocketAddr::from(([127, 0, 0, 1], settings.port))
    } else {
        SocketAddr::from(([0, 0, 0, 0], settings.port))
    };

    #[allow(unused_mut)]
    let mut app = router(shared_state.clone());
    #[cfg(not(feed_standalone))]
    {
        if with_login {
            app = behind_login(app, crate::mobile_auth::global());
        }
    }
    #[cfg(feed_standalone)]
    let _ = with_login;
    let app = behind_host_guard(app, settings.local_only);

    log::info!("Mobile server starting on {}", addr);

    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(e) => {
            log::error!("Failed to bind to {}: {}", addr, e);
            return;
        }
    };

    let server = axum::serve(listener, app)
        .with_graceful_shutdown(async {
            shutdown_tx.await.ok();
            log::info!("Mobile server shutting down");
        });

    if let Err(e) = server.await {
        log::error!("Server error: {}", e);
    }
}

/// The page and its API. The NAS server adds its own routes and a login layer around this.
pub fn router(shared_state: SharedState) -> Router {
    Router::new()
        .route("/", get(root_handler))
        .route("/api/state", get(get_state_handler))
        .route("/api/subfolders", get(get_subfolders_handler))
        .route("/api/images", get(get_images_handler))
        .route("/api/image", get(get_image_handler))
        .route("/api/info", get(get_info_handler))
        .route("/api/thumb", get(get_thumb_handler))
        .route("/api/feed", get(get_feed_handler))
        .route("/api/action", post(post_action_handler))
        .with_state(shared_state)
}

/// Dev harness (`--bin mobile-bench`): the real mobile server over one folder, without the Tauri
/// app around it — so the page, listing and thumbnails can be measured against real files.
/// Keep/Trash need a host and answer "Server host not available" here.
pub fn run_bench(folder: String, port: u16, html: Option<PathBuf>) {
    if let Some(h) = html {
        let _ = BENCH_HTML.set(h);
    }
    let state: SharedState = Arc::new(Mutex::new(GlobalMobileState {
        settings: MobileServerSettings {
            enabled: true,
            port,
            local_only: true,
            authorized_folders: vec![folder.clone()],
            nsfw_tags: Vec::new(),
        },
        state: MobileState { recent_folders: Vec::new(), authorized_folders: vec![folder] },
        handle: None,
        host: None,
        feed_tx: broadcast::channel(256).0,
        feed_watchers: std::collections::HashMap::new(),
    }));
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(serve(state, false));
}

/// Set by the bench harness only: serve the page from disk, so edits show on reload without a
/// rebuild. The app never sets it and always serves the copy compiled in.
static BENCH_HTML: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

async fn root_handler() -> Html<std::borrow::Cow<'static, str>> {
    if let Some(page) = BENCH_HTML.get().and_then(|p| std::fs::read_to_string(p).ok()) {
        return Html(page.into());
    }
    Html(include_str!("mobile_index.html").into())
}

async fn get_state_handler(State(state): State<SharedState>) -> Json<MobileState> {
    let gs = state.lock().unwrap();
    Json(gs.state.clone())
}

async fn get_subfolders_handler(
    State(state): State<SharedState>,
    Query(query): Query<SubfoldersQuery>,
) -> impl IntoResponse {
    let path = Path::new(&query.path);
    {
        let gs = state.lock().unwrap();
        if !is_path_authorized(path, &gs) {
            log::warn!("Access denied for subfolders: {:?}", path);
            return (StatusCode::FORBIDDEN, "Access denied").into_response();
        }
    }

    let mut folders = Vec::new();
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                // The _Keep/_Trash buckets are listed too (after the rest), so they can be reviewed.
                if !name.starts_with('.') {
                    folders.push(serde_json::json!({
                        "path": p.to_string_lossy(),
                        "name": name
                    }));
                }
            }
        }
    }
    let is_bucket = |v: &serde_json::Value| bucket_kind(v["name"].as_str().unwrap_or("")).is_some();
    folders.sort_by(|a, b| {
        is_bucket(a).cmp(&is_bucket(b)).then_with(|| a["name"].as_str().unwrap().cmp(b["name"].as_str().unwrap()))
    });
    Json(folders).into_response()
}

fn filter_entries_by_query(
    entries: &[ImageEntry],
    raw_q: &str,
    folder: &str,
    host: Option<&dyn FeedHost>,
) -> Vec<ImageEntry> {
    let mut pos_terms = Vec::new();
    let mut neg_terms = Vec::new();
    for part in raw_q.split(',') {
        let t = part.trim().to_lowercase();
        if t.is_empty() {
            continue;
        }
        if let Some(neg) = t.strip_prefix('-') {
            let neg = neg.trim();
            if !neg.is_empty() {
                neg_terms.push(neg.to_string());
            }
        } else {
            pos_terms.push(t);
        }
    }
    if pos_terms.is_empty() && neg_terms.is_empty() {
        return entries.to_vec();
    }

    let mut indexed = std::collections::HashMap::new();
    if let Some(h) = host {
        for (p, prompt) in h.folder_prompts(folder) {
            let base = Path::new(&p)
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if !base.is_empty() {
                indexed.insert(base, prompt.map(|s| s.to_lowercase()));
            }
        }
    }

    let mut budget = SFW_PARSE_BUDGET;
    let mut out = Vec::new();
    for entry in entries {
        let lower_name = entry.name.to_lowercase();
        let prompt_lower = if let Some(p) = indexed.get(&lower_name) {
            p.clone()
        } else if budget > 0 {
            budget -= 1;
            crate::metadata::read_metadata(Path::new(&entry.path))
                .ok()
                .and_then(|m| m.prompt)
                .map(|s| s.to_lowercase())
        } else {
            None
        };
        let p_str = prompt_lower.as_deref().unwrap_or("");
        let matches_pos = pos_terms.iter().all(|t| lower_name.contains(t) || p_str.contains(t));
        let matches_neg = neg_terms.iter().any(|t| lower_name.contains(t) || p_str.contains(t));
        if matches_pos && !matches_neg {
            out.push(entry.clone());
        }
    }
    out
}

async fn get_images_handler(
    State(state): State<SharedState>,
    Query(query): Query<ImagesQuery>,
) -> impl IntoResponse {
    let folder = query.folder.clone();

    // Pull what we need from shared state (auth, NSFW keywords, host) under one lock.
    let (nsfw_tags, host) = {
        let gs = state.lock().unwrap();
        if !is_path_authorized(Path::new(&folder), &gs) {
            log::warn!("Access denied for images: {:?}", folder);
            return (StatusCode::FORBIDDEN, "Access denied").into_response();
        }
        (gs.settings.nsfw_tags.clone(), gs.host.clone())
    };

    let sfw_mode = truthy(&query.sfw);
    let order = Order::parse(query.sort.as_deref());
    let tail = truthy(&query.tail);
    let limit = query.limit.unwrap_or(DEFAULT_PAGE).min(MAX_PAGE);
    let offset_req = query.offset.unwrap_or(0);
    let locate = query.locate.clone();
    let after = query.after.clone();
    let before = query.before.clone();
    let search_q = query.q.clone().unwrap_or_default();

    // Listing a folder, querying the index and reading prompts off disk are all blocking work.
    // Left on the async worker, one big folder listing stalled every other request behind it —
    // including the SSE live feed.
    // Which SFW judgement a cached listing was made under: the keyword list, or none at all.
    let sfw_key = sfw_mode.then(|| {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        nsfw_tags.hash(&mut h);
        h.finish()
    });

    // Listing a folder, querying the index and reading prompts off disk are all blocking work.
    // Left on the async worker, one big folder listing stalled every other request behind it —
    // including the SSE live feed.
    let page = tokio::task::spawn_blocking(move || {
        let host_for_sfw = host.clone();
        let (listing, base_index) = cached_listing(&folder, order, sfw_key, || {
            if !sfw_mode {
                return None;
            }
            let matcher = crate::nsfw::NsfwMatcher::new(&nsfw_tags);
            if matcher.is_empty() {
                return None; // no keywords configured: nothing is NSFW, so nothing to filter
            }
            let mut indexed = std::collections::HashMap::new();
            if let Some(host) = &host_for_sfw {
                for (p, prompt) in host.folder_prompts(&folder) {
                    let base = Path::new(&p)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    if !base.is_empty() {
                        indexed.insert(base, prompt);
                    }
                }
            }
            Some(SfwCtx { matcher, indexed })
        });

        let filtered_entries: std::borrow::Cow<'_, [ImageEntry]> = if search_q.trim().is_empty() {
            std::borrow::Cow::Borrowed(&listing.entries)
        } else {
            std::borrow::Cow::Owned(filter_entries_by_query(
                &listing.entries,
                &search_q,
                &folder,
                host.as_deref(),
            ))
        };
        let filtered_index: std::borrow::Cow<'_, std::collections::HashMap<String, usize>> =
            if search_q.trim().is_empty() {
                std::borrow::Cow::Borrowed(&base_index)
            } else {
                std::borrow::Cow::Owned(
                    filtered_entries
                        .iter()
                        .enumerate()
                        .map(|(i, e)| (path_key(&e.path), i))
                        .collect(),
                )
            };

        let total = filtered_entries.len();

        // Resume and paging both ask by path rather than by index, so that classifying images out
        // of the folder — which shifts every index behind them — doesn't land the user somewhere
        // else, and doesn't make the next page skip whatever was classified.
        let find = |want: &str| filtered_index.get(&path_key(want)).copied();
        let locate_index = locate.as_deref().and_then(&find);
        let after_index = after.as_deref().and_then(&find);
        let before_index = before.as_deref().and_then(&find);

        let (offset, end) = if tail {
            (total.saturating_sub(limit), total)
        } else if let Some(i) = locate_index {
            let o = i.saturating_sub(2); // a couple of posts of run-up above the resumed image
            (o, o.saturating_add(limit).min(total))
        } else if let Some(i) = after_index {
            let o = (i + 1).min(total);
            (o, o.saturating_add(limit).min(total))
        } else if let Some(i) = before_index {
            let e = i.min(total);
            (e.saturating_sub(limit), e)
        } else {
            let o = offset_req.min(total);
            (o, o.saturating_add(limit).min(total))
        };

        let asked_for_anchor = after.is_some() || before.is_some();
        ImagesPage {
            total,
            offset,
            images: with_dimensions(&filtered_entries[offset..end]),
            locate_index,
            has_more: end < total,
            anchor_found: !asked_for_anchor || after_index.is_some() || before_index.is_some(),
            hidden_nsfw: listing.hidden_nsfw,
            hidden_unknown: listing.hidden_unknown,
        }
    })
    .await;

    match page {
        Ok(page) => Json(page).into_response(),
        Err(e) => {
            log::error!("Failed to list images: {}", e);
            (StatusCode::INTERNAL_SERVER_ERROR, "Failed to list folder").into_response()
        }
    }
}

async fn get_info_handler(
    State(state): State<SharedState>,
    Query(query): Query<InfoQuery>,
) -> Response {
    let path_buf = PathBuf::from(&query.path);
    let host = {
        let gs = state.lock().unwrap();
        if !is_path_authorized(&path_buf, &gs) {
            return (StatusCode::FORBIDDEN, "Access denied").into_response();
        }
        gs.host.clone()
    };

    let res = tokio::task::spawn_blocking(move || {
        let mut meta = crate::metadata::read_metadata(&path_buf).unwrap_or_default();
        if meta.prompt.is_none() {
            if let (Some(h), Some(parent), Some(fname)) = (
                host.as_ref(),
                path_buf.parent().map(|p| p.to_string_lossy().to_string()),
                path_buf.file_name().map(|n| n.to_string_lossy().to_lowercase()),
            ) {
                for (p, indexed_prompt) in h.folder_prompts(&parent) {
                    let base = Path::new(&p)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    if base == fname && indexed_prompt.is_some() {
                        meta.prompt = indexed_prompt;
                        break;
                    }
                }
            }
        }
        let (w, h) = image::image_dimensions(&path_buf)
            .map(|(w, h)| (Some(w), Some(h)))
            .unwrap_or((None, None));
        ImageInfoResponse {
            prompt: meta.prompt,
            enhanced_prompt: meta.enhanced_prompt,
            negative_prompt: meta.negative_prompt,
            steps: meta.steps,
            sampler: meta.sampler,
            cfg: meta.cfg,
            seed: meta.seed,
            model: meta.model,
            w,
            h,
        }
    })
    .await;

    match res {
        Ok(info) => Json(info).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn get_image_handler(State(state): State<SharedState>, Query(query): Query<ImageQuery>) -> Response {
    let path = Path::new(&query.path);
    {
        let gs = state.lock().unwrap();
        if !is_path_authorized(path, &gs) {
            return (StatusCode::FORBIDDEN, "Access denied").into_response();
        }
    }

    match std::fs::read(path) {
        Ok(data) => {
            let mime = if query.path.to_lowercase().ends_with(".png") { "image/png" }
                       else if query.path.to_lowercase().ends_with(".webp") { "image/webp" }
                       else { "image/jpeg" };
            let mut builder = Response::builder().header(axum::http::header::CONTENT_TYPE, mime);
            if truthy(&query.dl) {
                // Force a download with the original filename. RFC 5987 filename* covers
                // non-ASCII names (e.g. Korean) for browsers that support it.
                let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "image".into());
                let encoded: String = percent_encoding::utf8_percent_encode(&name, percent_encoding::NON_ALPHANUMERIC).to_string();
                let ascii: String = name.chars().map(|c| if c.is_ascii() && c != '"' { c } else { '_' }).collect();
                builder = builder.header(
                    axum::http::header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{}\"; filename*=UTF-8''{}", ascii, encoded),
                );
            }
            builder.body(axum::body::Body::from(data)).unwrap()
        }
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "Failed to read image").into_response(),
    }
}

/// Edge of the grid's thumbnails. A 3-column phone grid tile is ~130 CSS px, so 384 still covers a
/// 2-column layout on a 3x screen without shipping the multi-megabyte original.
const THUMB_SIZE: u32 = 384;

/// Thumbnails generated at once. A freshly opened grid asks for a screenful together; decoding
/// that many full-size PNGs in parallel starved the desktop app itself.
fn thumb_permits() -> &'static tokio::sync::Semaphore {
    static PERMITS: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    PERMITS.get_or_init(|| tokio::sync::Semaphore::new(4))
}

/// The grid's tile image: a cached JPEG thumbnail (shared with the desktop app's cache). The client
/// appends `v=<mtime>` to the URL, so an edited file gets a new URL and caching it forever is safe.
async fn get_thumb_handler(State(state): State<SharedState>, Query(query): Query<ThumbQuery>) -> Response {
    {
        let gs = state.lock().unwrap();
        if !is_path_authorized(Path::new(&query.path), &gs) {
            return (StatusCode::FORBIDDEN, "Access denied").into_response();
        }
    }

    let Ok(_permit) = thumb_permits().acquire().await else {
        return (StatusCode::SERVICE_UNAVAILABLE, "Shutting down").into_response();
    };
    let path = query.path.clone();
    let size = query.size.unwrap_or(THUMB_SIZE).clamp(64, 2048);
    let data = tokio::task::spawn_blocking(move || {
        crate::thumbnails::thumbnail_file(&path, size).and_then(|p| std::fs::read(p).map_err(|e| e.to_string()))
    })
    .await;

    match data {
        Ok(Ok(bytes)) => Response::builder()
            .header(axum::http::header::CONTENT_TYPE, "image/jpeg")
            .header(axum::http::header::CACHE_CONTROL, "private, max-age=31536000, immutable")
            .body(axum::body::Body::from(bytes))
            .unwrap(),
        Ok(Err(e)) => {
            log::warn!("Thumbnail failed for {:?}: {}", query.path, e);
            (StatusCode::INTERNAL_SERVER_ERROR, "Failed to make thumbnail").into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// `entries` with their pixel size filled in from the file headers. Cheap enough per page (a header
/// read each) and pointless for the whole listing, which is why it is applied only to the slice.
fn with_dimensions(entries: &[ImageEntry]) -> Vec<ImageEntry> {
    entries
        .iter()
        .map(|e| {
            let (w, h) = match image::image_dimensions(&e.path) {
                Ok((w, h)) => (Some(w), Some(h)),
                Err(_) => (None, None),
            };
            ImageEntry { w, h, ..e.clone() }
        })
        .collect()
}

/// `path_norm` (forward slashes, under `root_norm`) as a listing of `folder` spells it: `folder` as
/// the client sent it, joined with the native separator, which is what `read_dir` returns. Live
/// events carry normalized paths, and the page keys images by path.
fn as_listed(folder: &str, path_norm: &str, root_norm: &str) -> String {
    let rel = strip_root(path_norm, root_norm);
    if rel.len() == path_norm.len() {
        return path_norm.to_string(); // not under the root: nothing to respell
    }
    let rel = if std::path::MAIN_SEPARATOR == '\\' { rel.replace('/', "\\") } else { rel.to_string() };
    Path::new(folder).join(rel).to_string_lossy().to_string()
}

/// Server-Sent Events stream of new images appearing in `folder` (recursive). The phone opens
/// this for whatever folder it is currently browsing, and each folder gets its own watcher for as
/// long as someone is streaming it — so two phones on two folders both keep their live feed.
async fn get_feed_handler(
    State(state): State<SharedState>,
    Query(query): Query<FeedQuery>,
) -> impl IntoResponse {
    let folder = query.folder.clone();
    {
        let gs = state.lock().unwrap();
        if !is_path_authorized(Path::new(&folder), &gs) {
            return (StatusCode::FORBIDDEN, "Access denied").into_response();
        }
    }

    let normalized = folder.replace('\\', "/");
    let Some(subscription) = acquire_feed_watcher(&state, &normalized) else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to watch folder").into_response();
    };
    let sfw_mode = truthy(&query.sfw);
    let rx = { state.lock().unwrap().feed_tx.subscribe() };

    // `subscription` is moved into the closure and so lives exactly as long as the stream: the
    // watcher is released when the client disconnects.
    let stream = BroadcastStream::new(rx).filter_map(move |res| match res {
        Ok(ev) if ev.folder == subscription.folder => {
            if sfw_mode && ev.nsfw {
                return None;
            }
            // Spelled the way this client's own listing spells it, so the page sees one file, not
            // a live arrival plus a listed image that happen to be the same picture.
            let path = as_listed(&folder, &ev.path, &ev.folder);
            let ev = FeedEvent { path, ..ev };
            match Event::default().event("new-image").json_data(&ev) {
                Ok(e) => Some(Ok::<Event, Infallible>(e)),
                Err(_) => None,
            }
        }
        Err(tokio_stream::wrappers::errors::BroadcastStreamRecvError::Lagged(n)) => {
            // The client will pick these up from its next end-of-feed refresh.
            log::warn!("Live feed subscriber lagged, {} event(s) dropped", n);
            None
        }
        // Events for other folders.
        _ => None,
    });

    Sse::new(stream).keep_alive(KeepAlive::default()).into_response()
}

/// "keep" / "trash" when `folder_name` is a `_Keep` / `_Trash` bucket (in any case).
fn bucket_kind(folder_name: &str) -> Option<&'static str> {
    match folder_name.to_ascii_lowercase().as_str() {
        "_keep" => Some("keep"),
        "_trash" => Some("trash"),
        _ => None,
    }
}

/// The bucket `p` sits in, and the folder that bucket belongs to.
fn in_bucket(p: &Path) -> Option<(&'static str, PathBuf)> {
    let bucket = p.parent()?;
    let kind = bucket_kind(&bucket.file_name()?.to_string_lossy())?;
    Some((kind, bucket.parent()?.to_path_buf()))
}

/// Where an image is after `action` moved it, which is where Undo finds it.
///
/// Outside the buckets, Keep and Trash move it into `_Keep` / `_Trash` beside it. Reviewing a
/// bucket, the same two gestures mean what they would there: in `_Trash`, Keep restores the image
/// to the folder the bucket belongs to (and Trash deletes it for good, which nothing undoes); in
/// `_Keep`, Trash sends it to that folder's `_Trash` rather than a `_Keep/_Trash` of its own (and
/// Keep leaves it where it is).
fn moved_to(original: &Path, action: Option<&str>) -> Result<PathBuf, String> {
    let name = original.file_name().ok_or("Invalid path for undo")?;
    let parent = original.parent().ok_or("Invalid path for undo")?;
    match (in_bucket(original), action) {
        (None, Some("keep")) => Ok(parent.join("_Keep").join(name)),
        (None, Some("trash")) => Ok(parent.join("_Trash").join(name)),
        (Some(("trash", home)), Some("keep")) => Ok(home.join(name)),
        (Some(("keep", home)), Some("trash")) => Ok(home.join("_Trash").join(name)),
        (Some(("trash", _)), Some("trash")) => Err("Deleted permanently; there is nothing to undo".to_string()),
        (Some(_), Some("keep")) => Err("It was not moved; there is nothing to undo".to_string()),
        _ => Err("Missing or invalid prevAction for undo".to_string()),
    }
}

/// Outcome of a batch action: which paths moved and which did not, so the client can put back
/// exactly the tiles whose file is still where it was.
#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BatchResult {
    pub done: Vec<String>,
    pub failed: Vec<BatchFailure>,
}

#[derive(Serialize)]
pub struct BatchFailure {
    pub path: String,
    pub error: String,
}

/// Apply one action to one image. Errors carry the status the single-path API answers with.
fn apply_action(
    authorized: &dyn Fn(&Path) -> bool,
    host: &dyn FeedHost,
    path_str: &str,
    action: &str,
    prev_action: Option<&str>,
) -> Result<(), (StatusCode, String)> {
    let original = PathBuf::from(path_str);

    // For `undo`, the file currently lives in the _Keep/_Trash bucket, so that is the
    // path that exists on disk and must be authorized (the original does not exist yet).
    let undo_current = if action == "undo" {
        Some(moved_to(&original, prev_action).map_err(|e| (StatusCode::BAD_REQUEST, e))?)
    } else {
        None
    };
    let auth_path: &Path = undo_current.as_deref().unwrap_or(&original);
    if !authorized(auth_path) {
        log::warn!("Access denied for action: {:?} with path: {:?}", action, auth_path);
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }

    log::info!("Executing mobile action: {} on {:?}", action, original);
    let home_of = |home: &Path| original.file_name().map(|n| home.join(n).to_string_lossy().to_string());
    let result = match (action, in_bucket(&original)) {
        // Reviewing _Trash: Keep restores (and Trash, below, deletes for good).
        ("keep", Some(("trash", home))) => match home_of(&home) {
            Some(back) => host.undo(&back, path_str).map(|_| ()),
            None => Err("Invalid filename".to_string()),
        },
        ("keep", Some(_)) => Ok(()), // already in _Keep
        // Reviewing _Keep: to the folder's own _Trash, by way of the folder.
        ("trash", Some(("keep", home))) => match home_of(&home) {
            Some(back) => host.undo(&back, path_str).and_then(|landed| host.trash(&landed)),
            None => Err("Invalid filename".to_string()),
        },
        ("keep", None) => host.keep(path_str),
        ("trash", _) => host.trash(path_str),
        ("skip", _) => Ok(()),
        ("undo", bucket) => {
            let current = undo_current.expect("undo_current set for undo action");
            match bucket {
                // A restore from _Trash: back into the bucket it came from.
                Some(("trash", _)) => host.trash(&current.to_string_lossy()),
                _ => host.undo(path_str, &current.to_string_lossy()).map(|_| ()),
            }
        }
        _ => return Err((StatusCode::BAD_REQUEST, "Invalid action".to_string())),
    };
    result.map_err(|e| {
        log::error!("Action failed: {}", e);
        (StatusCode::INTERNAL_SERVER_ERROR, e)
    })
}

/// Apply one action to each of `paths`, independently: one file that won't move doesn't strand the
/// rest, and the answer says which did.
fn apply_batch(
    authorized: &dyn Fn(&Path) -> bool,
    host: &dyn FeedHost,
    paths: Vec<String>,
    action: &str,
    prev_action: Option<&str>,
) -> BatchResult {
    let mut out = BatchResult::default();
    for p in paths {
        match apply_action(authorized, host, &p, action, prev_action) {
            Ok(()) => out.done.push(p),
            Err((_, error)) => out.failed.push(BatchFailure { path: p, error }),
        }
    }
    out
}

async fn post_action_handler(
    State(state): State<SharedState>,
    Json(payload): Json<ActionRequest>,
) -> impl IntoResponse {
    let host = { state.lock().unwrap().host.clone() };
    let Some(host) = host else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Server host not available").into_response();
    };
    let prev = payload.prev_action.as_deref();
    let authorized = |p: &Path| is_path_authorized(p, &state.lock().unwrap());

    if let Some(paths) = payload.paths {
        return Json(apply_batch(&authorized, host.as_ref(), paths, &payload.action, prev)).into_response();
    }

    let Some(path) = payload.path else {
        return (StatusCode::BAD_REQUEST, "Missing path").into_response();
    };
    match apply_action(&authorized, host.as_ref(), &path, &payload.action, prev) {
        Ok(()) => (StatusCode::OK, "Action processed").into_response(),
        Err((code, e)) => (code, e).into_response(),
    }
}

/// The desktop app's index as a host. Implemented on `DbState` itself so tests can use one
/// without a running app (constructing an `AppHandle` links the Tauri runtime into the test exe).
#[cfg(not(feed_standalone))]
impl FeedHost for crate::db::DbState {
    fn folder_prompts(&self, folder: &str) -> std::collections::HashMap<String, Option<String>> {
        self.read(|db| db.get_folder_prompts(folder).map_err(|e| e.to_string())).unwrap_or_default()
    }
    fn keep(&self, path: &str) -> Result<(), String> {
        crate::file_ops::move_to_keep_impl(self, vec![path.to_string()])
    }
    fn trash(&self, path: &str) -> Result<(), String> {
        crate::file_ops::delete_to_trash_impl(self, vec![path.to_string()])
    }
    fn undo(&self, original: &str, current: &str) -> Result<String, String> {
        crate::file_ops::restore_moved(self, original, current)
    }
}

/// The running app as a host: its managed `DbState`, looked up per call.
#[cfg(not(feed_standalone))]
struct AppHost(tauri::AppHandle);

#[cfg(not(feed_standalone))]
impl AppHost {
    fn db(&self) -> tauri::State<'_, crate::db::DbState> {
        use tauri::Manager;
        self.0.state::<crate::db::DbState>()
    }
}

#[cfg(not(feed_standalone))]
impl FeedHost for AppHost {
    fn folder_prompts(&self, folder: &str) -> std::collections::HashMap<String, Option<String>> {
        self.db().folder_prompts(folder)
    }
    fn keep(&self, path: &str) -> Result<(), String> {
        self.db().keep(path)
    }
    fn trash(&self, path: &str) -> Result<(), String> {
        self.db().trash(path)
    }
    fn undo(&self, original: &str, current: &str) -> Result<String, String> {
        self.db().undo(original, current)
    }
}

#[cfg(not(feed_standalone))]
#[tauri::command]
pub async fn update_mobile_server(
    settings: MobileServerSettings,
    recent_folders: Vec<String>,
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedState>,
) -> Result<(), String> {
    log::info!("update_mobile_server called: enabled={}, port={}, localOnly={}, authorized_folders={:?}", settings.enabled, settings.port, settings.local_only, settings.authorized_folders);
    let mut gs = state.lock().unwrap();
    
    if gs.host.is_none() {
        gs.host = Some(Arc::new(AppHost(app)));
    }

    let restart_needed = gs.settings.port != settings.port || 
                         gs.settings.local_only != settings.local_only ||
                         (gs.settings.enabled != settings.enabled && settings.enabled);
    
    let stop_needed = gs.settings.enabled && !settings.enabled;

    gs.settings = settings.clone();
    gs.state.recent_folders = recent_folders;
    gs.state.authorized_folders = settings.authorized_folders;

    if stop_needed || restart_needed {
        if let Some(handle) = gs.handle.take() {
            let _ = handle.shutdown_tx.send(());
        }
    }

    if (restart_needed || gs.handle.is_none()) && gs.settings.enabled {
        let state_clone = Arc::clone(&state.inner());
        tauri::async_runtime::spawn(async move {
            start_server(state_clone).await;
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_image_ignores_the_watch_roots_own_path() {
        // The bucket check must only look below the root: these roots would otherwise silence
        // the live feed for every image in them.
        assert!(is_feed_image(Path::new("D:/AI/_comfy/output/a.png"), "D:/AI/_comfy/output"));
        assert!(is_feed_image(Path::new("C:/Users/me/.comfy/out/a.png"), "C:/Users/me/.comfy/out"));
        // Windows hands the callback back whatever case it likes.
        assert!(is_feed_image(Path::new(r"d:\AI\_comfy\output\a.png"), "D:/AI/_comfy/output"));
    }

    #[test]
    fn feed_image_still_skips_buckets_below_the_root() {
        assert!(!is_feed_image(Path::new("D:/out/_Trash/a.png"), "D:/out"));
        assert!(!is_feed_image(Path::new("D:/out/_Keep/a.png"), "D:/out"));
        assert!(!is_feed_image(Path::new("D:/out/.cache/a.png"), "D:/out"));
        assert!(is_feed_image(Path::new("D:/out/batch1/a.png"), "D:/out"));
    }

    #[test]
    fn feed_image_requires_an_image_extension() {
        assert!(!is_feed_image(Path::new("D:/out/a.txt"), "D:/out"));
        assert!(!is_feed_image(Path::new("D:/out/a.png.tmp"), "D:/out"));
        assert!(is_feed_image(Path::new("D:/out/a.WEBP"), "D:/out"));
    }

    #[test]
    fn action_request_takes_one_path_or_a_batch() {
        let one: ActionRequest = serde_json::from_str(r#"{"path":"D:/o/a.png","action":"keep"}"#).unwrap();
        assert_eq!(one.path.as_deref(), Some("D:/o/a.png"));
        assert!(one.paths.is_none());

        let batch: ActionRequest = serde_json::from_str(
            r#"{"paths":["D:/o/a.png","D:/o/b.png"],"action":"undo","prevAction":"trash"}"#,
        )
        .unwrap();
        assert!(batch.path.is_none());
        assert_eq!(batch.paths.unwrap().len(), 2);
        assert_eq!(batch.prev_action.as_deref(), Some("trash"));
    }

    #[test]
    fn undo_looks_in_the_bucket_the_action_used() {
        let o = Path::new("D:/o/a.png");
        assert_eq!(moved_to(o, Some("keep")).unwrap(), Path::new("D:/o/_Keep/a.png"));
        assert_eq!(moved_to(o, Some("trash")).unwrap(), Path::new("D:/o/_Trash/a.png"));
        assert!(moved_to(o, None).is_err());
        assert!(moved_to(o, Some("skip")).is_err());
        // Reviewing the buckets.
        assert_eq!(moved_to(Path::new("D:/o/_Trash/a.png"), Some("keep")).unwrap(), Path::new("D:/o/a.png"), "restored");
        assert_eq!(moved_to(Path::new("D:/o/_keep/a.png"), Some("trash")).unwrap(), Path::new("D:/o/_Trash/a.png"));
        assert!(moved_to(Path::new("D:/o/_Trash/a.png"), Some("trash")).is_err(), "deleted for good");
    }

    #[test]
    fn dimensions_are_read_for_the_served_slice() {
        let dir = std::env::temp_dir().join(format!("cv_dims_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.png");
        image::RgbImage::new(8, 12).save(&a).unwrap();
        let entry = |p: &Path| ImageEntry {
            path: p.to_string_lossy().to_string(),
            name: "x".into(),
            mtime: 0,
            w: None,
            h: None,
        };
        let out = with_dimensions(&[entry(&a), entry(&dir.join("missing.png"))]);
        assert_eq!((out[0].w, out[0].h), (Some(8), Some(12)));
        // Unreadable: left out of the JSON rather than failing the page.
        assert_eq!((out[1].w, out[1].h), (None, None));
        assert!(!serde_json::to_string(&out[1]).unwrap().contains("\"w\""));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The batch path end to end on real files: keep and trash move what they can and report
    /// what they couldn't, and undo brings the moved files back.
    #[cfg(not(feed_standalone))]
    #[test]
    fn batch_actions_move_files_and_undo_restores_them() {
        batch_actions_body();
    }

    /// Reviewing the buckets on real files: in _Trash, Keep restores and Undo puts it back, Trash
    /// deletes and can't be undone; in _Keep, Trash goes to the folder's own _Trash and back.
    #[cfg(not(feed_standalone))]
    #[test]
    fn bucket_review_restores_deletes_and_undoes() {
        let root = std::env::temp_dir().join(format!("cv_bucket_{}", std::process::id()));
        let dir = root.join("out");
        for b in ["_Trash", "_Keep"] {
            std::fs::create_dir_all(dir.join(b)).unwrap();
        }
        let file = |rel: &str| {
            let p = dir.join(rel);
            image::RgbImage::new(4, 4).save(&p).unwrap();
            p.to_string_lossy().to_string()
        };
        let (t1, t2, k1) = (file("_Trash/t1.png"), file("_Trash/t2.png"), file("_Keep/k1.png"));
        let roots = vec![dir.to_string_lossy().to_string()];
        let authorized = |p: &Path| is_under_roots(p, roots.iter());
        let db = crate::db::DbState::with(crate::db::DB::open(&root.join("t.db")).unwrap());

        // _Trash, Keep: restored to the folder; Undo returns it to _Trash.
        assert_eq!(apply_batch(&authorized, &db, vec![t1.clone()], "keep", None).done.len(), 1);
        assert!(dir.join("t1.png").exists() && !dir.join("_Trash/t1.png").exists());
        assert_eq!(apply_batch(&authorized, &db, vec![t1.clone()], "undo", Some("keep")).done.len(), 1);
        assert!(dir.join("_Trash/t1.png").exists() && !dir.join("t1.png").exists());

        // _Trash, Trash: gone for good, and Undo says so instead of pretending.
        assert_eq!(apply_batch(&authorized, &db, vec![t2.clone()], "trash", None).done.len(), 1);
        assert!(!dir.join("_Trash/t2.png").exists());
        let r = apply_batch(&authorized, &db, vec![t2.clone()], "undo", Some("trash"));
        assert!(r.done.is_empty() && r.failed[0].error.contains("permanently"));

        // _Keep, Trash: into the folder's _Trash, not _Keep/_Trash; Undo brings it back to _Keep.
        assert_eq!(apply_batch(&authorized, &db, vec![k1.clone()], "trash", None).done.len(), 1);
        assert!(dir.join("_Trash/k1.png").exists() && !dir.join("_Keep/_Trash").exists() && !dir.join("k1.png").exists());
        assert_eq!(apply_batch(&authorized, &db, vec![k1.clone()], "undo", Some("trash")).done.len(), 1);
        assert!(dir.join("_Keep/k1.png").exists() && !dir.join("_Trash/k1.png").exists());

        // _Keep, Keep: stays put.
        assert_eq!(apply_batch(&authorized, &db, vec![k1.clone()], "keep", None).done.len(), 1);
        assert!(dir.join("_Keep/k1.png").exists() && !dir.join("_Keep/_Keep").exists());

        drop(db);
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(not(feed_standalone))]
    fn batch_actions_body() {
        let root = std::env::temp_dir().join(format!("cv_batch_{}", std::process::id()));
        let dir = root.join("out");
        std::fs::create_dir_all(&dir).unwrap();
        let file = |n: &str| {
            let p = dir.join(n);
            image::RgbImage::new(4, 4).save(&p).unwrap();
            p.to_string_lossy().to_string()
        };
        let (a, b, c) = (file("a.png"), file("b.png"), file("c.png"));
        let outside = std::env::temp_dir().join(format!("cv_batch_out_{}.png", std::process::id()));
        image::RgbImage::new(4, 4).save(&outside).unwrap();

        // The server's own root check, over just this folder.
        let roots = vec![dir.to_string_lossy().to_string()];
        let authorized = |p: &Path| is_under_roots(p, roots.iter());
        let db = crate::db::DbState::with(crate::db::DB::open(&root.join("t.db")).unwrap());

        // Trash two, one of which is outside the authorized folder.
        let r = apply_batch(&authorized, &db, vec![a.clone(), outside.to_string_lossy().to_string()], "trash", None);
        assert_eq!(r.done, vec![a.clone()]);
        assert_eq!(r.failed.len(), 1);
        assert!(dir.join("_Trash/a.png").exists() && !dir.join("a.png").exists());
        assert!(outside.exists(), "an unauthorized file is never touched");

        // Keep two at once.
        let r = apply_batch(&authorized, &db, vec![b.clone(), c.clone()], "keep", None);
        assert_eq!(r.done.len(), 2);
        assert!(r.failed.is_empty());
        assert!(dir.join("_Keep/b.png").exists() && dir.join("_Keep/c.png").exists());

        // Undo each group; an undo for a file that never moved fails on its own.
        let r = apply_batch(&authorized, &db, vec![b.clone(), c.clone()], "undo", Some("keep"));
        assert_eq!(r.done.len(), 2);
        let r = apply_batch(&authorized, &db, vec![a.clone(), b.clone()], "undo", Some("trash"));
        assert_eq!(r.done, vec![a.clone()]);
        assert_eq!(r.failed.len(), 1);
        for p in [&a, &b, &c] {
            assert!(Path::new(p).exists(), "{} back in place", p);
        }

        drop(db);
        std::fs::remove_file(&outside).ok();
        std::fs::remove_dir_all(&root).ok();
    }

    /// The cached listing follows the folder: an added, renamed or removed file shows up on the
    /// next request, without waiting out the TTL.
    #[test]
    fn listing_cache_sees_files_come_and_go() {
        let dir = std::env::temp_dir().join(format!("cv_cache_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let folder = dir.to_string_lossy().to_string();
        let names = || {
            let (l, index) = cached_listing(&folder, Order::NameAsc, None, || None);
            assert_eq!(index.len(), l.entries.len());
            l.entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>()
        };
        image::RgbImage::new(2, 2).save(dir.join("a.png")).unwrap();
        assert_eq!(names(), vec!["a.png"]);
        assert_eq!(names(), vec!["a.png"]); // served from the cache
        image::RgbImage::new(2, 2).save(dir.join("b.png")).unwrap();
        assert_eq!(names(), vec!["a.png", "b.png"]);
        std::fs::rename(dir.join("b.png"), dir.join("c.png")).unwrap();
        assert_eq!(names(), vec!["a.png", "c.png"]);
        std::fs::remove_file(dir.join("a.png")).unwrap();
        assert_eq!(names(), vec!["c.png"]);
        let (_, index) = cached_listing(&folder, Order::NameAsc, None, || None);
        assert_eq!(index.get(&path_key(&dir.join("C.PNG").to_string_lossy())), Some(&0), "anchors ignore case and separators");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Every order the page offers, ties included: a descending order is the ascending one read
    /// backwards, so the two directions never disagree about where an image sits.
    #[test]
    fn listings_come_in_the_order_asked_for() {
        let dir = std::env::temp_dir().join(format!("cv_order_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
        // b is the oldest; a and c were written in the same second, so the name breaks the tie.
        for (name, secs) in [("a.png", 10), ("b.png", 0), ("c.png", 10)] {
            let p = dir.join(name);
            image::RgbImage::new(2, 2).save(&p).unwrap();
            let f = std::fs::File::options().write(true).open(&p).unwrap();
            f.set_modified(base + std::time::Duration::from_secs(secs)).unwrap();
        }
        let folder = dir.to_string_lossy().to_string();
        let names = |sort: &str| {
            list_folder_images(&folder, Order::parse(Some(sort)), None)
                .entries
                .into_iter()
                .map(|e| e.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("mtime"), ["b.png", "a.png", "c.png"]);
        assert_eq!(names("mtime_desc"), ["c.png", "a.png", "b.png"]);
        assert_eq!(names("name"), ["a.png", "b.png", "c.png"]);
        assert_eq!(names("name_desc"), ["c.png", "b.png", "a.png"]);
        assert_eq!(Order::parse(None), Order::NameAsc);
        assert_eq!(Order::parse(Some("size")), Order::NameAsc);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A live arrival's path, respelled for a client, is character for character what that client's
    /// listing holds for the same file — whichever separators the client used for the folder.
    #[test]
    fn live_paths_are_spelled_like_the_listing() {
        let dir = std::env::temp_dir().join(format!("cv_listed_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        image::RgbImage::new(2, 2).save(dir.join("a.png")).unwrap();
        let native = dir.to_string_lossy().to_string();
        let root_norm = native.replace('\\', "/");
        for folder in [native.clone(), root_norm.clone()] {
            let listed = list_folder_images(&folder, Order::NameAsc, None).entries[0].path.clone();
            let live = format!("{}/a.png", root_norm);
            assert_eq!(as_listed(&folder, &live, &root_norm), listed, "folder sent as {}", folder);
        }
        // Below the folder (the watcher is recursive): still under the folder as sent.
        let sub = as_listed(&native, &format!("{}/sub/b.png", root_norm), &root_norm);
        assert_eq!(Path::new(&sub), dir.join("sub").join("b.png"));
        // Not under the root at all: left alone.
        assert_eq!(as_listed(&native, "Z:/elsewhere/c.png", &root_norm), "Z:/elsewhere/c.png");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn strip_root_falls_back_to_the_whole_path() {
        // Not under the root: judge the whole path rather than silently accepting it.
        assert_eq!(strip_root("D:/other/_Trash/a.png", "D:/out"), "D:/other/_Trash/a.png");
        // A root that is a string prefix but not a path prefix.
        assert_eq!(strip_root("D:/outtakes/a.png", "D:/out"), "D:/outtakes/a.png");
        assert_eq!(strip_root("D:/out/a.png", "D:/out/"), "a.png");
    }

    #[test]
    fn hosts_a_phone_or_this_pc_would_use_are_allowed() {
        for h in ["localhost:4882", "127.0.0.1:4882", "[::1]:4882", "localhost", "LOCALHOST:4882"] {
            assert!(host_allowed(Some(h), true), "{h}");
            assert!(host_allowed(Some(h), false), "{h}");
        }
        for h in ["192.168.50.10:4882", "100.121.189.6:4882", "desktop-abc:4882", "pc.local:4882", "pc.tail1234.ts.net"] {
            assert!(host_allowed(Some(h), false), "{h}");
        }
        assert!(host_allowed(Some("pc.tail1234.ts.net"), true), "tailscale serve forwards its own name");
        assert!(host_allowed(None, true), "not a browser");
    }

    /// DNS rebinding: a public name the attacker resolves to this PC.
    #[test]
    fn a_public_name_pointed_at_this_pc_is_refused() {
        for h in ["evil.example.com:4882", "attacker.com", "127.0.0.1.nip.io:4882", "localhost.evil.com", "a:b:c"] {
            assert!(!host_allowed(Some(h), false), "{h}");
            assert!(!host_allowed(Some(h), true), "{h}");
        }
        // Restricted to this PC, only loopback names it.
        assert!(!host_allowed(Some("192.168.50.10:4882"), true));
        assert!(!host_allowed(Some("desktop-abc"), true));
    }

    fn test_server_state(folder: &Path) -> SharedState {
        let folder = folder.to_string_lossy().replace('\\', "/");
        Arc::new(Mutex::new(GlobalMobileState {
            settings: MobileServerSettings {
                enabled: true,
                port: 0,
                local_only: false,
                authorized_folders: vec![folder.clone()],
                nsfw_tags: Vec::new(),
            },
            state: MobileState { recent_folders: Vec::new(), authorized_folders: vec![folder] },
            handle: None,
            host: None,
            feed_tx: broadcast::channel(16).0,
            feed_watchers: std::collections::HashMap::new(),
        }))
    }

    /// The whole gate as served: the host check, the password, and no CORS for other origins.
    #[tokio::test]
    async fn the_server_checks_the_host_and_the_password_and_shares_nothing_cross_origin() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Arc::new(crate::mobile_auth::Auth::new(Some("pw".to_string())));
        let app = behind_host_guard(behind_login(router(test_server_state(dir.path())), auth), false);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();

        let rebound = client.get(format!("{base}/api/state")).header(reqwest::header::HOST, "evil.example.com").send().await.unwrap();
        assert_eq!(rebound.status(), 403);

        assert_eq!(client.get(format!("{base}/api/state")).send().await.unwrap().status(), 401);
        let page = client.get(format!("{base}/")).send().await.unwrap();
        assert_eq!(page.status(), 401);
        assert!(page.text().await.unwrap().contains(r#"action="/login""#), "the root answers with the sign-in form");

        let wrong = client.post(format!("{base}/login")).header("content-type", "application/x-www-form-urlencoded")
            .body("password=nope").send().await.unwrap();
        assert_eq!(wrong.status(), 401);
        let signed_in = client.post(format!("{base}/login")).header("content-type", "application/x-www-form-urlencoded")
            .body("password=pw").send().await.unwrap();
        assert_eq!(signed_in.status(), 303);
        let cookie = signed_in.headers().get(reqwest::header::SET_COOKIE).unwrap().to_str().unwrap().split(';').next().unwrap().to_string();
        assert!(!cookie.contains("pw"), "the cookie holds a derived key, not the password");

        let state = client.get(format!("{base}/api/state")).header(reqwest::header::COOKIE, &cookie)
            .header(reqwest::header::ORIGIN, "http://evil.example.com").send().await.unwrap();
        assert_eq!(state.status(), 200);
        assert!(state.headers().get(reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none(), "no CORS for other origins");

        let preflight = client.request(reqwest::Method::OPTIONS, format!("{base}/api/action"))
            .header(reqwest::header::ORIGIN, "http://evil.example.com")
            .header(reqwest::header::ACCESS_CONTROL_REQUEST_METHOD, "POST").send().await.unwrap();
        assert!(preflight.headers().get(reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
    }

    struct StubPromptHost(std::collections::HashMap<String, Option<String>>);
    impl FeedHost for StubPromptHost {
        fn folder_prompts(&self, _folder: &str) -> std::collections::HashMap<String, Option<String>> {
            self.0.clone()
        }
        fn keep(&self, _path: &str) -> Result<(), String> { Ok(()) }
        fn trash(&self, _path: &str) -> Result<(), String> { Ok(()) }
        fn undo(&self, _original: &str, _current: &str) -> Result<String, String> { Ok(String::new()) }
    }

    #[test]
    fn query_filter_matches_prompts_and_exclusions() {
        let entries = vec![
            ImageEntry { path: "D:/out/a.png".into(), name: "a.png".into(), mtime: 1, w: None, h: None },
            ImageEntry { path: "D:/out/b.png".into(), name: "b.png".into(), mtime: 2, w: None, h: None },
            ImageEntry { path: "D:/out/c_sunset.png".into(), name: "c_sunset.png".into(), mtime: 3, w: None, h: None },
        ];
        let mut map = std::collections::HashMap::new();
        map.insert("D:/out/a.png".into(), Some("1girl, blue eyes, smile".into()));
        map.insert("D:/out/b.png".into(), Some("1girl, red eyes, monochrome".into()));
        map.insert("D:/out/c_sunset.png".into(), Some("scenery, outdoors".into()));
        let host = StubPromptHost(map);

        let res = filter_entries_by_query(&entries, "1girl, -monochrome", "D:/out", Some(&host));
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].name, "a.png");

        let by_name = filter_entries_by_query(&entries, "sunset", "D:/out", Some(&host));
        assert_eq!(by_name.len(), 1);
        assert_eq!(by_name[0].name, "c_sunset.png");
    }

    #[tokio::test]
    async fn info_endpoint_returns_dimensions_and_prompt_and_guards_access() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let img_path = dir.path().join("sample.png");
        let out_path = outside.path().join("secret.png");
        image::RgbImage::new(16, 24).save(&img_path).unwrap();
        image::RgbImage::new(8, 8).save(&out_path).unwrap();

        let state = test_server_state(dir.path());
        {
            let mut map = std::collections::HashMap::new();
            map.insert(img_path.to_string_lossy().to_string(), Some("masterpiece, 1girl, silver hair".into()));
            state.lock().unwrap().host = Some(Arc::new(StubPromptHost(map)));
        }

        let app = router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::new();

        let forbidden = client
            .get(format!("{base}/api/info"))
            .query(&[("path", out_path.to_string_lossy().as_ref())])
            .send()
            .await
            .unwrap();
        assert_eq!(forbidden.status(), 403);

        let ok = client
            .get(format!("{base}/api/info"))
            .query(&[("path", img_path.to_string_lossy().as_ref())])
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), 200);
        let info: ImageInfoResponse = ok.json().await.unwrap();
        assert_eq!(info.w, Some(16));
        assert_eq!(info.h, Some(24));
        assert_eq!(info.prompt.as_deref(), Some("masterpiece, 1girl, silver hair"));
    }
}

#[cfg(not(feed_standalone))]
#[tauri::command]
pub fn get_local_ip() -> Option<String> {
    use std::net::UdpSocket;
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    socket.local_addr().ok().map(|addr| addr.ip().to_string())
}
