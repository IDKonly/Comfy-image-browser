//! Work the desktop app hands over when it opens one of the NAS's folders through a network
//! drive. Over the drive every image is fetched whole to read a few bytes of it (measured over
//! the user's WebDAV drive at ~9 MB/s: 215 ms per image for its prompt, 246 ms for its size,
//! 500 ms per thumbnail); here the same reads hit the local disk, and only answers cross the
//! network. The listing comes from here too, since the drive shows new files a minute late.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::sse::{Event, KeepAlive, Sse},
    response::{IntoResponse, Response},
    Json,
};
use notify::{RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct AssistCtx {
    pub roots: Vec<String>,
}

fn authorized(ctx: &AssistCtx, p: &Path) -> bool {
    crate::mobile_server::is_under_roots(p, ctx.roots.iter())
}

fn is_image(p: &Path) -> bool {
    p.extension()
        .map(|e| matches!(e.to_string_lossy().to_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp"))
        .unwrap_or(false)
}

#[derive(Deserialize)]
pub struct ListQuery {
    pub folder: String,
    #[serde(default)]
    pub recursive: Option<String>,
}

/// One image, as the desktop scanner lists it (`mtime` in seconds).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Listed {
    pub path: String,
    pub name: String,
    pub mtime: u64,
    pub size: u64,
}

/// The images in `folder` (or below it), finished being written — the desktop's own folder walk:
/// same extensions, same depth, the same completeness check, nothing else skipped.
pub fn list_images(folder: &Path, recursive: bool) -> Vec<Listed> {
    let mut out = Vec::new();
    let mut dirs = vec![folder.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            let p = entry.path();
            if ft.is_dir() {
                if recursive {
                    dirs.push(p);
                }
                continue;
            }
            if !ft.is_file() || !is_image(&p) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let Ok(modified) = meta.modified() else { continue };
            if !crate::metadata::is_complete_image(&p, meta.len(), Some(modified)) {
                continue;
            }
            let Ok(age) = modified.duration_since(std::time::UNIX_EPOCH) else { continue };
            out.push(Listed {
                path: p.to_string_lossy().to_string(),
                name: entry.file_name().to_string_lossy().to_string(),
                mtime: age.as_secs(),
                size: meta.len(),
            });
        }
    }
    out
}

pub async fn list_handler(State(ctx): State<Arc<AssistCtx>>, Query(q): Query<ListQuery>) -> Response {
    let folder = PathBuf::from(&q.folder);
    if !authorized(&ctx, &folder) {
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }
    let recursive = matches!(q.recursive.as_deref(), Some("1") | Some("true"));
    match tokio::task::spawn_blocking(move || list_images(&folder, recursive)).await {
        Ok(list) => Json(list).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
pub struct PathsBody {
    pub paths: Vec<String>,
}

/// At most this many paths per batch request: a desktop chunk is a few dozen.
const MAX_BATCH: usize = 2000;

/// `f` over `paths` on a few threads (the NAS has four cores and one disk), in order. Paths
/// outside the roots get `None`.
async fn per_path<T: Send + 'static>(
    ctx: Arc<AssistCtx>,
    paths: Vec<String>,
    f: fn(&Path) -> Option<T>,
) -> Result<Vec<Option<T>>, String> {
    tokio::task::spawn_blocking(move || {
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).min(4);
        let chunk = paths.len().div_ceil(threads).max(1);
        std::thread::scope(|s| {
            let handles: Vec<_> = paths
                .chunks(chunk)
                .map(|part| {
                    let ctx = &ctx;
                    s.spawn(move || {
                        part.iter()
                            .map(|p| {
                                let p = Path::new(p);
                                if authorized(ctx, p) { f(p) } else { None }
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
        })
    })
    .await
    .map_err(|e| e.to_string())
}

/// Metadata of each path, in order; `null` for one that can't be read or isn't served here.
pub async fn meta_handler(State(ctx): State<Arc<AssistCtx>>, Json(body): Json<PathsBody>) -> Response {
    if body.paths.len() > MAX_BATCH {
        return (StatusCode::PAYLOAD_TOO_LARGE, "Too many paths").into_response();
    }
    match per_path(ctx, body.paths, |p| crate::metadata::read_metadata(p).ok()).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

/// Pixel size of each path, in order; `[0, 0]` where the header can't be read — what the
/// desktop's own dimension command answers.
pub async fn dims_handler(State(ctx): State<Arc<AssistCtx>>, Json(body): Json<PathsBody>) -> Response {
    if body.paths.len() > MAX_BATCH {
        return (StatusCode::PAYLOAD_TOO_LARGE, "Too many paths").into_response();
    }
    match per_path(ctx, body.paths, |p| image::image_dimensions(p).ok().map(|(w, h)| [w, h])).await {
        Ok(v) => Json(v.into_iter().map(|d| d.unwrap_or([0, 0])).collect::<Vec<_>>()).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

#[derive(Deserialize)]
pub struct TreeQuery {
    pub path: String,
}

/// One subfolder, for the desktop's folder picker.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FolderNode {
    pub path: String,
    pub name: String,
    /// Images directly inside (what opening it without subfolders shows).
    pub images: usize,
    pub has_children: bool,
}

/// The subfolders of `dir` (dot folders left out), each with its image count — one directory
/// read per subfolder, on the server's own disk.
pub fn subfolders(dir: &Path) -> Vec<FolderNode> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<FolderNode> = entries
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| {
            let (mut images, mut has_children) = (0, false);
            if let Ok(inner) = std::fs::read_dir(e.path()) {
                for f in inner.flatten() {
                    match f.file_type() {
                        Ok(t) if t.is_dir() => has_children |= !f.file_name().to_string_lossy().starts_with('.'),
                        Ok(t) if t.is_file() && is_image(&f.path()) => images += 1,
                        _ => {}
                    }
                }
            }
            FolderNode { path: e.path().to_string_lossy().to_string(), name: e.file_name().to_string_lossy().to_string(), images, has_children }
        })
        .collect();
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

pub async fn tree_handler(State(ctx): State<Arc<AssistCtx>>, Query(q): Query<TreeQuery>) -> Response {
    let dir = PathBuf::from(&q.path);
    if !authorized(&ctx, &dir) {
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }
    match tokio::task::spawn_blocking(move || subfolders(&dir)).await {
        Ok(list) => Json(list).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// Coalescing window for change events: writing one file raises several.
const CHANGE_SETTLE: std::time::Duration = std::time::Duration::from_millis(250);

/// Server-Sent Events: `change` whenever an image under `folder` appears, changes, moves or goes
/// (coalesced), so the desktop rescans then — the network drive doesn't tell it. The desktop
/// rescans with `/api/list` and works out what changed itself, as it does for a local folder.
pub async fn changes_handler(State(ctx): State<Arc<AssistCtx>>, Query(q): Query<ListQuery>) -> Response {
    let folder = PathBuf::from(&q.folder);
    if !authorized(&ctx, &folder) {
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }
    let recursive = matches!(q.recursive.as_deref(), Some("1") | Some("true"));
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let mut watcher = match notify::RecommendedWatcher::new(
        move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else { return };
            let relevant = matches!(
                event.kind,
                notify::EventKind::Create(_) | notify::EventKind::Modify(_) | notify::EventKind::Remove(_)
            ) && event.paths.iter().any(|p| is_image(p) || p.extension().is_none());
            if relevant {
                let _ = tx.send(());
            }
        },
        notify::Config::default(),
    ) {
        Ok(w) => w,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let mode = if recursive { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
    if let Err(e) = watcher.watch(&folder, mode) {
        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }
    log::info!("Change stream for {} ({})", folder.display(), if recursive { "recursive" } else { "flat" });

    // The watcher lives in the stream's state, so it stops when the desktop disconnects.
    let stream = futures_util::stream::unfold((rx, watcher), |(mut rx, watcher)| async move {
        rx.recv().await?;
        tokio::time::sleep(CHANGE_SETTLE).await;
        while rx.try_recv().is_ok() {}
        Some((Ok::<Event, Infallible>(Event::default().event("change").data("1")), (rx, watcher)))
    });
    Sse::new(stream).keep_alive(KeepAlive::default()).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(p: &Path) {
        image::RgbImage::new(3, 2).save(p).unwrap();
    }

    #[test]
    fn listing_matches_the_desktop_walk() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("sub/_Keep")).unwrap();
        png(&root.join("a.png"));
        png(&root.join("sub/b.png"));
        png(&root.join("sub/_Keep/c.png"));
        std::fs::write(root.join("notes.txt"), b"x").unwrap();

        let flat = list_images(root, false);
        assert_eq!(flat.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["a.png"]);
        let mut deep: Vec<_> = list_images(root, true).into_iter().map(|l| l.name).collect();
        deep.sort();
        // Like the desktop's walk, buckets are listed when recursive.
        assert_eq!(deep, ["a.png", "b.png", "c.png"]);
        let a = &flat[0];
        assert_eq!(a.size, std::fs::metadata(root.join("a.png")).unwrap().len());
        assert!(a.mtime > 0);
    }

    #[test]
    fn subfolders_carry_their_image_counts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("b/deeper")).unwrap();
        std::fs::create_dir_all(root.join("A")).unwrap();
        std::fs::create_dir_all(root.join(".cache")).unwrap();
        png(&root.join("b/1.png"));
        png(&root.join("b/2.png"));
        png(&root.join("b/deeper/3.png"));
        std::fs::write(root.join("b/notes.txt"), b"x").unwrap();
        let nodes = subfolders(root);
        let summary: Vec<_> = nodes.iter().map(|n| (n.name.as_str(), n.images, n.has_children)).collect();
        assert_eq!(summary, [("A", 0, false), ("b", 2, true)], "sorted by name, dot folders left out");
    }

    #[tokio::test]
    async fn batches_answer_in_order_and_refuse_outside_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("r");
        std::fs::create_dir_all(&root).unwrap();
        let paths: Vec<String> = (0..9)
            .map(|i| {
                let p = root.join(format!("{}.png", i));
                image::RgbImage::new(i + 1, 2).save(&p).unwrap();
                p.to_string_lossy().to_string()
            })
            .collect();
        let outside = tmp.path().join("o.png");
        png(&outside);
        let ctx = Arc::new(AssistCtx { roots: vec![root.to_string_lossy().to_string()] });
        let mut ask = paths.clone();
        ask.push(outside.to_string_lossy().to_string());
        let dims = per_path(ctx.clone(), ask, |p| image::image_dimensions(p).ok()).await.unwrap();
        for (i, d) in dims.iter().take(9).enumerate() {
            assert_eq!(*d, Some((i as u32 + 1, 2)), "in order");
        }
        assert_eq!(dims[9], None, "outside the roots is not read");
        let meta = per_path(ctx, paths, |p| crate::metadata::read_metadata(p).ok()).await.unwrap();
        assert!(meta.iter().all(|m| m.is_some()));
    }
}
