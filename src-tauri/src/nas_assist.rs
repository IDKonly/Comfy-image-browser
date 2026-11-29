//! Folders of the NAS feed server opened through a network drive (e.g. RaiDrive's `Z:`).
//!
//! Read through the drive, every image comes over whole to give up a few bytes: measured over the
//! user's WebDAV drive (~9 MB/s), 215 ms per image for its prompt, 246 ms for its pixel size and
//! 500 ms per grid thumbnail — minutes for a folder of a thousand before the grid can lay out —
//! and the drive shows new files about a minute late and raises no change events. The server
//! (`nas-feed/`, `assist.rs`) does the same reads on its own disk in about a millisecond each and
//! sends only answers, so for a folder below the configured mapping the listing, prompts, sizes,
//! thumbnails and change notifications come from it. Opening an image still reads the original
//! through the drive, one at a time.
//!
//! Everything here answers `None` for a path outside the mapping (or with none set), and callers
//! fall back to reading the drive when the server fails.

use crate::metadata::ImageMetadata;
use crate::nas_client::Server;
use crate::scanner::ImageInfo;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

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
        let norm = comfy_core::normalize_path(local);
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
    static SLOT: std::sync::OnceLock<RwLock<Option<Option<Arc<Mapping>>>>> = std::sync::OnceLock::new();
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
            let local = comfy_core::normalize_folder_scope(&cfg.local_root);
            Arc::new(Mapping {
                server,
                local,
                remote: comfy_core::normalize_folder_scope(&cfg.remote_root),
            })
        });
    *mapping_slot().write().unwrap() = Some(m.clone());
    m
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

/// Run `f` to completion from a plain thread (the scanner's workers, rayon) — not from inside an
/// async task, where blocking on a runtime panics.
fn block<F: std::future::Future>(f: F) -> F::Output {
    tauri::async_runtime::block_on(f)
}

/// Size and mtime of each file the server last listed, by lowercase local path: the thumbnail
/// cache key for files the drive may not show yet.
fn stamps() -> &'static Mutex<HashMap<String, (u64, u64)>> {
    static STAMPS: std::sync::OnceLock<Mutex<HashMap<String, (u64, u64)>>> = std::sync::OnceLock::new();
    STAMPS.get_or_init(|| Mutex::new(HashMap::new()))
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
    let (m, remote) = mapped(local_root)?;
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
        .query(&[("folder", remote), ("recursive", if recursive { "1" } else { "0" })])
        .timeout(std::time::Duration::from_secs(60));
    let listed: Vec<Listed> = m.server.send(req).await?.json().await.map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(listed.len());
    let mut stamps = stamps().lock().unwrap();
    for l in listed {
        let Some(path) = m.local_of(&l.path) else { continue };
        stamps.insert(path.to_lowercase(), (l.size, l.mtime));
        out.push(ImageInfo { path, name: l.name, mtime: l.mtime, size: l.size });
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

/// Requests carry at most this many paths.
const BATCH: usize = 500;

async fn post_batch<T: serde::de::DeserializeOwned>(m: &Mapping, route: &str, remote: &[String]) -> Result<Vec<T>, String> {
    let mut out = Vec::with_capacity(remote.len());
    for part in remote.chunks(BATCH) {
        let req = m
            .server
            .request(reqwest::Method::POST, route)
            .json(&serde_json::json!({ "paths": part }))
            .timeout(std::time::Duration::from_secs(120));
        let got: Vec<T> = m.server.send(req).await?.json().await.map_err(|e| e.to_string())?;
        if got.len() != part.len() {
            return Err(format!("{} answered {} of {} paths", route, got.len(), part.len()));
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
    let (m, remote) = all_mapped(paths)?;
    Some(post_batch(&m, "/api/dims", &remote).await)
}

/// The cached thumbnail of `local` at `size`, fetched from the server on a miss.
pub async fn thumbnail(local: &str, size: u32) -> Option<Result<std::path::PathBuf, String>> {
    let (m, remote) = mapped(local)?;
    let stamp = stamps()
        .lock()
        .unwrap()
        .get(&comfy_core::normalize_path(local).to_lowercase())
        .copied();
    let (file_size, mtime) = match stamp {
        Some(s) => s,
        None => match std::fs::metadata(local) {
            Ok(meta) => (
                meta.len(),
                meta.modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
            ),
            Err(e) => return Some(Err(e.to_string())),
        },
    };
    let cached = crate::thumbnails::remote_cache_path(local, size, file_size, mtime);
    if cached.exists() {
        return Some(Ok(cached));
    }
    let size_s = size.to_string();
    let req = m
        .server
        .request(reqwest::Method::GET, "/api/thumb")
        .query(&[("path", remote.as_str()), ("size", size_s.as_str())])
        .timeout(std::time::Duration::from_secs(60));
    let result = async {
        let bytes = m.server.send(req).await?.bytes().await.map_err(|e| e.to_string())?;
        crate::thumbnails::store(&cached, &bytes)?;
        Ok(cached)
    }
    .await;
    Some(result)
}

/// One subfolder for the folder picker, in local spelling.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct FolderNode {
    pub path: String,
    pub name: String,
    /// Images directly inside.
    pub images: usize,
    pub has_children: bool,
}

/// The subfolders of `local` with their image counts, read on the server.
pub async fn tree(local: &str) -> Option<Result<Vec<FolderNode>, String>> {
    let (m, remote) = mapped(local)?;
    let result = async {
        let req = m
            .server
            .request(reqwest::Method::GET, "/api/tree")
            .query(&[("path", remote.as_str())])
            .timeout(std::time::Duration::from_secs(30));
        let nodes: Vec<FolderNode> = m.server.send(req).await?.json().await.map_err(|e| e.to_string())?;
        Ok(nodes
            .into_iter()
            .filter_map(|n| Some(FolderNode { path: m.local_of(&n.path)?, ..n }))
            .collect())
    }
    .await;
    Some(result)
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        _ => "application/octet-stream",
    }
}

/// The original of `local` from the server — what the viewer shows instead of reading the file
/// through the drive.
pub async fn original(local: &str) -> Option<Result<Vec<u8>, String>> {
    let (m, remote) = mapped(local)?;
    let result = async {
        let req = m
            .server
            .request(reqwest::Method::GET, "/api/image")
            .query(&[("path", remote.as_str())])
            .timeout(std::time::Duration::from_secs(120));
        Ok(m.server.send(req).await?.bytes().await.map_err(|e| e.to_string())?.to_vec())
    }
    .await;
    Some(result)
}

/// The `nasimg:` protocol the page loads originals of NAS folders from: `uri_path` is the
/// percent-encoded local path (`convertFileSrc(path, "nasimg")`). Served from the server, and
/// from the drive when the server fails. Paths outside the mapping are not served here; the page
/// uses the asset protocol for those.
pub async fn serve_original(uri_path: &str) -> tauri::http::Response<Vec<u8>> {
    let local = percent_encoding::percent_decode_str(uri_path.trim_start_matches('/'))
        .decode_utf8_lossy()
        .replace('\\', "/");
    let respond = |status: u16, ctype: &str, body: Vec<u8>| {
        tauri::http::Response::builder()
            .status(status)
            .header("Content-Type", ctype)
            // The crop tool draws originals onto a canvas.
            .header("Access-Control-Allow-Origin", "*")
            .header("Cache-Control", "private, max-age=300")
            .body(body)
            .unwrap()
    };
    let bytes = match original(&local).await {
        None => return respond(404, "text/plain", b"Not a NAS folder".to_vec()),
        Some(Ok(b)) => b,
        Some(Err(e)) => {
            log::warn!("[nas] original of {} from the server failed ({}); reading the drive", local, e);
            match tokio::fs::read(&local).await {
                Ok(b) => b,
                Err(e) => return respond(404, "text/plain", e.to_string().into_bytes()),
            }
        }
    };
    respond(200, content_type(&local), bytes)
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
    let Some((m, remote)) = mapped(local_root) else { return };
    let label = local_root.to_string();
    std::thread::spawn(move || {
        block(async move {
            let mut backoff = std::time::Duration::from_secs(1);
            while running() {
                let req = m
                    .server
                    .request(reqwest::Method::GET, "/api/changes")
                    .query(&[("folder", remote.as_str()), ("recursive", if recursive { "1" } else { "0" })]);
                match m.server.send(req).await {
                    Ok(mut res) => {
                        log::info!("[nas] following changes in {}", label);
                        backoff = std::time::Duration::from_secs(1);
                        // A change may have happened while disconnected.
                        on_change();
                        loop {
                            // Woken at least every keep-alive (15s), and checked every 2s anyway,
                            // so a closed folder stops being followed promptly.
                            let next = tokio::time::timeout(std::time::Duration::from_secs(2), res.chunk()).await;
                            if !running() {
                                return;
                            }
                            match next {
                                Ok(Ok(Some(chunk))) => {
                                    if String::from_utf8_lossy(&chunk).contains("event: change") {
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
        assert_eq!(map.remote_of("Z:/home/Photos/comfy").as_deref(), Some("/images"));
        assert_eq!(map.remote_of("z:\\home\\photos\\comfy\\Day 1\\a.png").as_deref(), Some("/images/Day 1/a.png"));
        assert_eq!(map.remote_of("Z:/home/Photos/comfy2/a.png"), None);
        assert_eq!(map.remote_of("D:/out/a.png"), None);
        assert_eq!(map.local_of("/images/Day 1/a.png").as_deref(), Some("Z:/home/Photos/comfy/Day 1/a.png"));
        assert_eq!(map.local_of("/images2/a.png"), None);
    }

    #[test]
    fn unicode_case_expansion_in_prefix_does_not_panic() {
        // Turkish capital 'İ' (2 bytes) lowercases to "i\u{307}" (3 bytes); previously sliced &norm[local.len()..]
        let m1 = m("Z:/İmages", "/images");
        assert_eq!(m1.remote_of("Z:/İmages/sub/a.png").as_deref(), Some("/images/sub/a.png"));
        assert_eq!(m1.remote_of("Z:/images/sub/a.png").as_deref(), None);
        // Also ensure 'ß' or mixed non-ASCII path after prefix never panics
        let m2 = m("Z:/café", "/cafe");
        assert_eq!(m2.remote_of("Z:/CAFÉ/a.png").as_deref(), Some("/cafe/a.png"));
    }
}
