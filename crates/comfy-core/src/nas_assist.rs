//! Folders of the NAS feed server opened through a network drive (e.g. RaiDrive's `Z:`).
//!
//! Read through the drive, every image comes over whole to give up a few bytes; the server
//! (`nas-feed/`, `assist.rs`) reads on its own disk and sends only answers, so for a folder
//! below the configured mapping the listing, prompts, sizes, thumbnails and change notifications
//! come from it.
//!
//! Everything here answers `None` for a path outside the mapping (or with none set), and callers
//! fall back to reading the drive when the server fails.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use crate::metadata::ImageMetadata;
use crate::nas_client::Server;
use crate::paths::{normalize_folder_scope, normalize_path};
use crate::types::ImageInfo;

pub use crate::types::FolderNode;

const MAX_STAMPS: usize = 50_000;
const MAX_SSE_LINE_BYTES: usize = 64 * 1024;

/// The configured mapping between a folder as this PC sees it and the same folder on the server.
pub struct Mapping {
    server: Server,
    /// Forward slashes, no trailing slash, as given (e.g. `Z:/home/Photos/comfy`).
    local: String,
    /// The server's spelling (e.g. `/images`).
    remote: String,
}

/// Case-insensitive prefix strip returning an exact slice of `s` without byte-index mismatch
/// when Unicode lowercasing changes UTF-8 byte length.
fn strip_prefix_case_insensitive<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let mut s_chars = s.char_indices();
    for pc in prefix.chars() {
        let (_, sc) = s_chars.next()?;
        if sc.to_lowercase().ne(pc.to_lowercase()) {
            return None;
        }
    }
    let next_byte = s_chars.next().map(|(i, _)| i).unwrap_or(s.len());
    Some(&s[next_byte..])
}

impl Mapping {
    /// The server's path for `local`, if `local` is the mapped folder or below it.
    fn remote_of(&self, local: &str) -> Option<String> {
        let norm = normalize_path(local);
        let rest = strip_prefix_case_insensitive(&norm, &self.local)?;
        if !(rest.is_empty() || rest.starts_with('/') || self.local.ends_with('/')) {
            return None; // `Z:/comfy2` is not under `Z:/comfy`
        }
        let remote_base = self.remote.strip_suffix('/').unwrap_or(&self.remote);
        if rest.is_empty() {
            Some(self.remote.clone())
        } else if rest.starts_with('/') {
            Some(format!("{}{}", remote_base, rest))
        } else {
            Some(format!("{}/{}", remote_base, rest))
        }
    }

    /// The local spelling of a server path below the mapped folder.
    fn local_of(&self, remote: &str) -> Option<String> {
        let rest = remote.strip_prefix(&self.remote)?;
        if !(rest.is_empty() || rest.starts_with('/') || self.remote.ends_with('/')) {
            return None;
        }
        let local_base = self.local.strip_suffix('/').unwrap_or(&self.local);
        if rest.is_empty() {
            Some(self.local.clone())
        } else if rest.starts_with('/') {
            Some(format!("{}{}", local_base, rest))
        } else {
            Some(format!("{}/{}", local_base, rest))
        }
    }
}

fn mapping_slot() -> &'static RwLock<Option<Option<Arc<Mapping>>>> {
    static SLOT: OnceLock<RwLock<Option<Option<Arc<Mapping>>>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

/// The mapping, read from the keychain once and kept until the settings change.
fn mapping() -> Option<Arc<Mapping>> {
    if let Some(m) = mapping_slot().read().unwrap().as_ref() {
        return m.clone();
    }
    let cfg = crate::nas_client::load_config();
    let m = (!cfg.local_root.is_empty() && !cfg.remote_root.is_empty())
        .then(|| Server::configured().ok())
        .flatten()
        .map(|server| {
            let local = normalize_folder_scope(&cfg.local_root);
            Arc::new(Mapping {
                server,
                local,
                remote: normalize_folder_scope(&cfg.remote_root),
            })
        });
    *mapping_slot().write().unwrap() = Some(m.clone());
    m
}

/// Async-safe counterpart to [`mapping`]: returns the cached mapping immediately on hit and
/// offloads cold `load_config` / OS Keychain initialization to `tokio::task::spawn_blocking`.
async fn mapping_async() -> Option<Arc<Mapping>> {
    if let Some(m) = mapping_slot().read().unwrap().as_ref() {
        return m.clone();
    }
    tokio::task::spawn_blocking(mapping).await.ok().flatten()
}

/// Drop the cached mapping; the next use reads the saved settings again.
pub fn forget_mapping() {
    *mapping_slot().write().unwrap() = None;
}

/// The mapping and the server path for `local`, when `local` is a folder or file of the server's.
fn mapped(local: &str) -> Option<(Arc<Mapping>, String)> {
    let m = mapping()?;
    let remote = m.remote_of(local)?;
    Some((m, remote))
}

async fn mapped_async(local: &str) -> Option<(Arc<Mapping>, String)> {
    let m = mapping_async().await?;
    let remote = m.remote_of(local)?;
    Some((m, remote))
}

fn nas_runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .thread_name("comfy-nas-assist")
            .build()
            .expect("create tokio runtime for nas_assist")
    })
}

/// Run `f` to completion from any thread (including inside an existing runtime without panicking).
fn block<F>(f: F) -> F::Output
where
    F: std::future::Future + Send,
    F::Output: Send,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|s| s.spawn(|| nas_runtime().block_on(f)).join().unwrap())
    } else {
        nas_runtime().block_on(f)
    }
}

/// Bounded FIFO map of `(size, mtime)` keyed by lowercase local path.
struct BoundedStamps {
    map: HashMap<String, (u64, u64)>,
    order: VecDeque<String>,
    cap: usize,
}

impl BoundedStamps {
    fn with_capacity(cap: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            cap: cap.max(1),
        }
    }

    fn insert(&mut self, key: String, val: (u64, u64)) {
        if let Some(existing) = self.map.get_mut(&key) {
            *existing = val;
            return;
        }
        while self.map.len() >= self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            } else {
                break;
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, val);
    }

    fn get(&self, key: &str) -> Option<(u64, u64)> {
        self.map.get(key).copied()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }
}

/// Size and mtime of each file the server last listed, by lowercase local path: the thumbnail
/// cache key for files the drive may not show yet.
fn stamps() -> &'static Mutex<BoundedStamps> {
    static STAMPS: OnceLock<Mutex<BoundedStamps>> = OnceLock::new();
    STAMPS.get_or_init(|| Mutex::new(BoundedStamps::with_capacity(MAX_STAMPS)))
}

/// Line-buffered SSE decoder over raw TCP chunks so events and multi-byte UTF-8 sequences split
/// across chunk boundaries are reassembled intact before parsing.
#[derive(Default)]
pub struct SseLineBuffer {
    buf: Vec<u8>,
    discarding: bool,
}

impl SseLineBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.buf.clear();
        self.discarding = false;
    }

    /// Accumulate a raw byte chunk and extract all newline-terminated lines (trimming trailing `\r`).
    pub fn push_chunk(&mut self, chunk: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        let mut start = 0;
        for (i, &b) in chunk.iter().enumerate() {
            if b == b'\n' {
                if self.discarding {
                    self.discarding = false;
                    self.buf.clear();
                    start = i + 1;
                    continue;
                }
                let slice = &chunk[start..i];
                if self.buf.is_empty() {
                    if slice.len() <= MAX_SSE_LINE_BYTES {
                        let trimmed = slice.strip_suffix(b"\r").unwrap_or(slice);
                        lines.push(String::from_utf8_lossy(trimmed).into_owned());
                    }
                } else {
                    if self.buf.len() + slice.len() <= MAX_SSE_LINE_BYTES {
                        self.buf.extend_from_slice(slice);
                        if self.buf.last() == Some(&b'\r') {
                            self.buf.pop();
                        }
                        lines.push(String::from_utf8_lossy(&self.buf).into_owned());
                    }
                    self.buf.clear();
                }
                start = i + 1;
            }
        }
        if start < chunk.len() && !self.discarding {
            let rem = &chunk[start..];
            if self.buf.len() + rem.len() <= MAX_SSE_LINE_BYTES {
                self.buf.extend_from_slice(rem);
            } else {
                self.buf.clear();
                self.discarding = true;
            }
        }
        lines
    }

    /// Feed `chunk` and return `true` if any completed SSE line specifies `event: change`.
    pub fn push_and_detect_change(&mut self, chunk: &[u8]) -> bool {
        let mut hit = false;
        for line in self.push_chunk(chunk) {
            if let Some(rest) = line.strip_prefix("event:") {
                if rest.trim() == "change" {
                    hit = true;
                }
            }
        }
        hit
    }
}

#[derive(serde::Deserialize)]
struct Listed {
    path: String,
    name: String,
    mtime: u64,
    size: u64,
}

/// The images in `local_root` (and below it when `recursive`) as the server lists them, spelled
/// as local paths — the same entries the scanner's own walk produces, minus the drive's lag.
pub async fn list(local_root: &str, recursive: bool) -> Option<Result<Vec<ImageInfo>, String>> {
    let (m, remote) = mapped_async(local_root).await?;
    Some(list_from(&m, &remote, recursive).await)
}

pub fn list_blocking(local_root: &str, recursive: bool) -> Option<Result<Vec<ImageInfo>, String>> {
    let (m, remote) = mapped(local_root)?;
    Some(block(list_from(&m, &remote, recursive)))
}

async fn list_from(m: &Mapping, remote: &str, recursive: bool) -> Result<Vec<ImageInfo>, String> {
    let req = m
        .server
        .request(reqwest::Method::GET, "/api/list")
        .query(&[
            ("folder", remote),
            ("recursive", if recursive { "1" } else { "0" }),
        ])
        .timeout(std::time::Duration::from_secs(60));
    let listed: Vec<Listed> = m
        .server
        .send(req)
        .await?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(listed.len());
    let mut stamps = stamps().lock().unwrap();
    for l in listed {
        let Some(path) = m.local_of(&l.path) else {
            continue;
        };
        stamps.insert(path.to_lowercase(), (l.size, l.mtime));
        out.push(ImageInfo {
            path,
            name: l.name,
            mtime: l.mtime,
            size: l.size,
        });
    }
    Ok(out)
}

/// Remote spellings of `paths`, if every one of them is mapped (an indexing chunk comes from one
/// folder, so it is all or nothing).
fn all_mapped(paths: &[String]) -> Option<(Arc<Mapping>, Vec<String>)> {
    let m = mapping()?;
    let remote: Option<Vec<String>> = paths.iter().map(|p| m.remote_of(p)).collect();
    Some((m, remote?))
}

async fn all_mapped_async(paths: &[String]) -> Option<(Arc<Mapping>, Vec<String>)> {
    let m = mapping_async().await?;
    let remote: Option<Vec<String>> = paths.iter().map(|p| m.remote_of(p)).collect();
    Some((m, remote?))
}

/// Requests carry at most this many paths.
const BATCH: usize = 500;

async fn post_batch<T: serde::de::DeserializeOwned>(
    m: &Mapping,
    route: &str,
    remote: &[String],
) -> Result<Vec<T>, String> {
    let mut out = Vec::with_capacity(remote.len());
    for part in remote.chunks(BATCH) {
        let req = m
            .server
            .request(reqwest::Method::POST, route)
            .json(&serde_json::json!({ "paths": part }))
            .timeout(std::time::Duration::from_secs(120));
        let got: Vec<T> = m
            .server
            .send(req)
            .await?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        if got.len() != part.len() {
            return Err(format!(
                "{} answered {} of {} paths",
                route,
                got.len(),
                part.len()
            ));
        }
        out.extend(got);
    }
    Ok(out)
}

/// The metadata of each of `paths` (in order), read on the server. `None` per file it couldn't
/// read; the outer `None` when the paths aren't the server's.
pub fn metadata_blocking(paths: &[String]) -> Option<Result<Vec<Option<ImageMetadata>>, String>> {
    let (m, remote) = all_mapped(paths)?;
    Some(block(post_batch(&m, "/api/meta", &remote)))
}

/// Pixel sizes, as `get_image_dimensions` answers them.
pub async fn dimensions(paths: &[String]) -> Option<Result<Vec<[u32; 2]>, String>> {
    let (m, remote) = all_mapped_async(paths).await?;
    Some(post_batch(&m, "/api/dims", &remote).await)
}

/// The cached thumbnail of `local` at `size`, fetched from the server on a miss.
pub async fn thumbnail(local: &str, size: u32) -> Option<Result<std::path::PathBuf, String>> {
    let (m, remote) = mapped_async(local).await?;
    let stamp = stamps()
        .lock()
        .unwrap()
        .get(&normalize_path(local).to_lowercase());
    let local_owned = local.to_string();
    let cache_lookup =
        tokio::task::spawn_blocking(move || -> Result<(std::path::PathBuf, bool), String> {
            let (file_size, mtime) = match stamp {
                Some(s) => s,
                None => {
                    let meta = std::fs::metadata(&local_owned).map_err(|e| e.to_string())?;
                    (
                        meta.len(),
                        meta.modified()
                            .ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_secs())
                            .unwrap_or(0),
                    )
                }
            };
            let cached = crate::thumbnails::remote_cache_path(&local_owned, size, file_size, mtime);
            let exists = cached.exists();
            Ok((cached, exists))
        })
        .await
        .map_err(|e| e.to_string());
    let (cached, exists) = match cache_lookup {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return Some(Err(e)),
        Err(e) => return Some(Err(e)),
    };
    if exists {
        return Some(Ok(cached));
    }
    let size_s = size.to_string();
    let req = m
        .server
        .request(reqwest::Method::GET, "/api/thumb")
        .query(&[("path", remote.as_str()), ("size", size_s.as_str())])
        .timeout(std::time::Duration::from_secs(60));
    let result = async {
        let bytes = m
            .server
            .send(req)
            .await?
            .bytes()
            .await
            .map_err(|e| e.to_string())?;
        let cached_for_store = cached.clone();
        tokio::task::spawn_blocking(move || crate::thumbnails::store(&cached_for_store, &bytes))
            .await
            .map_err(|e| e.to_string())??;
        Ok(cached)
    }
    .await;
    Some(result)
}

/// The subfolders of `local` with their image counts, read on the server.
pub async fn tree(local: &str) -> Option<Result<Vec<FolderNode>, String>> {
    let (m, remote) = mapped_async(local).await?;
    let result = async {
        let req = m
            .server
            .request(reqwest::Method::GET, "/api/tree")
            .query(&[("path", remote.as_str())])
            .timeout(std::time::Duration::from_secs(30));
        let nodes: Vec<FolderNode> = m
            .server
            .send(req)
            .await?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        Ok(nodes
            .into_iter()
            .filter_map(|n| {
                Some(FolderNode {
                    path: m.local_of(&n.path)?,
                    ..n
                })
            })
            .collect())
    }
    .await;
    Some(result)
}

fn content_type(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        _ => "application/octet-stream",
    }
}

/// The original of `local` from the server — what the viewer shows instead of reading the file
/// through the drive.
pub async fn original(local: &str) -> Option<Result<Vec<u8>, String>> {
    let (m, remote) = mapped_async(local).await?;
    let result = async {
        let req = m
            .server
            .request(reqwest::Method::GET, "/api/image")
            .query(&[("path", remote.as_str())])
            .timeout(std::time::Duration::from_secs(120));
        Ok(m.server
            .send(req)
            .await?
            .bytes()
            .await
            .map_err(|e| e.to_string())?
            .to_vec())
    }
    .await;
    Some(result)
}

/// Framework-independent HTTP response payload for `nasimg:` requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginalImageResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

/// Decode a `nasimg:` URI path and fetch the original image bytes from the NAS server (falling back
/// to reading the mapped drive on server error). Returns 404 for paths outside the NAS mapping.
pub async fn fetch_original_for_uri(uri_path: &str) -> OriginalImageResponse {
    let decoded = percent_encoding::percent_decode_str(uri_path.trim_start_matches('/'))
        .decode_utf8_lossy()
        .into_owned();
    let local = normalize_path(&decoded);
    let bytes = match original(&local).await {
        None => {
            return OriginalImageResponse {
                status: 404,
                content_type: "text/plain",
                body: b"Not a NAS folder".to_vec(),
            };
        }
        Some(Ok(b)) => b,
        Some(Err(e)) => {
            log::warn!(
                "[nas] original of {} from the server failed ({}); reading the drive",
                local,
                e
            );
            match tokio::fs::read(&local).await {
                Ok(b) => b,
                Err(e) => {
                    return OriginalImageResponse {
                        status: 404,
                        content_type: "text/plain",
                        body: e.to_string().into_bytes(),
                    };
                }
            }
        }
    };
    OriginalImageResponse {
        status: 200,
        content_type: content_type(&local),
        body: bytes,
    }
}

/// While `running()` holds, follow the server's change stream for `local_root` and call
/// `on_change` for each change — the scanner's own rescan, which lists through the server.
/// Reconnects after a dropped connection. Returns at once when the folder isn't the server's.
pub fn follow_changes(
    local_root: &str,
    recursive: bool,
    on_change: impl Fn() + Send + 'static,
    running: impl Fn() -> bool + Send + 'static,
) {
    let Some((m, remote)) = mapped(local_root) else {
        return;
    };
    let label = local_root.to_string();
    std::thread::spawn(move || {
        block(async move {
            let mut backoff = std::time::Duration::from_secs(1);
            while running() {
                let req = m
                    .server
                    .request(reqwest::Method::GET, "/api/changes")
                    .query(&[
                        ("folder", remote.as_str()),
                        ("recursive", if recursive { "1" } else { "0" }),
                    ]);
                match m.server.send(req).await {
                    Ok(mut res) => {
                        log::info!("[nas] following changes in {}", label);
                        backoff = std::time::Duration::from_secs(1);
                        let mut sse = SseLineBuffer::new();
                        // A change may have happened while disconnected.
                        on_change();
                        loop {
                            let next = tokio::time::timeout(
                                std::time::Duration::from_secs(2),
                                res.chunk(),
                            )
                            .await;
                            if !running() {
                                return;
                            }
                            match next {
                                Ok(Ok(Some(chunk))) => {
                                    if sse.push_and_detect_change(&chunk) {
                                        on_change();
                                    }
                                }
                                Ok(_) => break, // closed or failed: reconnect
                                Err(_) => {}    // nothing within 2s
                            }
                        }
                    }
                    Err(e) => log::warn!("[nas] change stream for {}: {}", label, e),
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(std::time::Duration::from_secs(30));
            }
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(local: &str, remote: &str) -> Mapping {
        Mapping {
            server: Server::for_test(),
            local: local.to_string(),
            remote: remote.to_string(),
        }
    }

    #[test]
    fn paths_map_both_ways_only_below_the_folder() {
        let map = m("Z:/home/Photos/comfy", "/images");
        assert_eq!(
            map.remote_of("Z:/home/Photos/comfy").as_deref(),
            Some("/images")
        );
        assert_eq!(
            map.remote_of("z:\\home\\photos\\comfy\\Day 1\\a.png")
                .as_deref(),
            Some("/images/Day 1/a.png")
        );
        assert_eq!(map.remote_of("Z:/home/Photos/comfy2/a.png"), None);
        assert_eq!(map.remote_of("D:/out/a.png"), None);
        assert_eq!(
            map.local_of("/images/Day 1/a.png").as_deref(),
            Some("Z:/home/Photos/comfy/Day 1/a.png")
        );
        assert_eq!(map.local_of("/images2/a.png"), None);
    }

    #[test]
    fn unicode_case_expansion_in_prefix_does_not_panic() {
        // Turkish capital 'İ' (2 bytes) lowercases to "i\u{307}" (3 bytes); previously sliced &norm[local.len()..]
        let m1 = m("Z:/İmages", "/images");
        assert_eq!(
            m1.remote_of("Z:/İmages/sub/a.png").as_deref(),
            Some("/images/sub/a.png")
        );
        assert_eq!(m1.remote_of("Z:/images/sub/a.png").as_deref(), None);
        // Also ensure 'ß' or mixed non-ASCII path after prefix never panics
        let m2 = m("Z:/café", "/cafe");
        assert_eq!(
            m2.remote_of("Z:/CAFÉ/a.png").as_deref(),
            Some("/cafe/a.png")
        );
    }

    #[test]
    fn sse_line_buffer_reassembles_split_events_crlf_and_multibyte_utf8() {
        let mut sse = SseLineBuffer::new();
        // Split `"event: change"` across two TCP chunks and `\r\n` across chunks
        assert!(!sse.push_and_detect_change(b"event: cha"));
        assert!(!sse.push_and_detect_change(b"nge\r"));
        assert!(sse.push_and_detect_change(b"\n\n"));

        // Split multi-byte UTF-8 sequence ("한글" = [0xED, 0x95, 0x9C, 0xEA, 0xB8, 0x80])
        let full = "data: /사진/한글.png\n".as_bytes();
        let split_at = full.len() - 6; // splits inside multi-byte sequence
        assert!(sse.push_chunk(&full[..split_at]).is_empty());
        let lines = sse.push_chunk(&full[split_at..]);
        assert_eq!(lines, vec!["data: /사진/한글.png"]);

        // Reconnect clears any leftover partial line
        assert!(!sse.push_and_detect_change(b"event: cha"));
        sse.clear();
        assert!(!sse.push_and_detect_change(b"nge\n"));
    }

    #[test]
    fn sse_line_buffer_drops_oversized_single_chunk_and_discards_multichunk_tail() {
        let mut sse = SseLineBuffer::new();

        // (a) Single-chunk 70,000-byte line + `\n` must be dropped.
        let mut big_single = vec![b'x'; 70_000];
        big_single.push(b'\n');
        assert!(sse.push_chunk(&big_single).is_empty());
        // Fresh line right after works normally.
        assert!(sse.push_and_detect_change(b"event: change\n"));

        // (b) Chunk 1 >64KiB without `\n`, followed by Chunk 2 `event: change\n`:
        // Chunk 2 terminates the discarded oversized line and must NOT emit `event: change`.
        sse.clear();
        let big_no_nl = vec![b'z'; 70_000];
        assert!(sse.push_chunk(&big_no_nl).is_empty());
        assert!(!sse.push_and_detect_change(b"event: change\n"));
        // Even an intermediate chunk without `\n` keeps discarding until `\n` arrives.
        assert!(sse.push_chunk(b"still-no-newline").is_empty());
        assert!(!sse.push_and_detect_change(b"event: change\n"));
        // Subsequent fresh line after `\n` recovers cleanly.
        assert!(sse.push_and_detect_change(b"event: change\n"));

        // clear() resets discarding state as well.
        assert!(sse.push_chunk(&big_no_nl).is_empty());
        sse.clear();
        assert!(sse.push_and_detect_change(b"event: change\n"));
    }

    #[test]
    fn mapping_async_runs_cleanly_on_tokio_worker() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            // Exercises mapping_async() cold path + spawn_blocking without panicking or blocking.
            forget_mapping();
            let _ = mapping_async().await;
            let _ = mapping_async().await;
        });
    }

    #[test]
    fn bounded_stamps_evicts_oldest_entries_at_capacity() {
        let mut stamps = BoundedStamps::with_capacity(3);
        stamps.insert("a".into(), (1, 10));
        stamps.insert("b".into(), (2, 20));
        stamps.insert("c".into(), (3, 30));
        assert_eq!(stamps.len(), 3);

        // Updating an existing key does not evict others
        stamps.insert("b".into(), (22, 200));
        assert_eq!(stamps.len(), 3);
        assert_eq!(stamps.get("a"), Some((1, 10)));

        // Inserting a 4th key evicts oldest ("a")
        stamps.insert("d".into(), (4, 40));
        assert_eq!(stamps.len(), 3);
        assert_eq!(stamps.get("a"), None);
        assert_eq!(stamps.get("b"), Some((22, 200)));
        assert_eq!(stamps.get("c"), Some((3, 30)));
        assert_eq!(stamps.get("d"), Some((4, 40)));
    }
}
