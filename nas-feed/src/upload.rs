//! `POST /api/upload`: the desktop app's "Move to NAS". The file is validated completely before
//! creating any folder or `.part` file, then streamed to a hidden partial file and atomically
//! published.

use axum::{
    body::Body,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio_stream::StreamExt;

/// Generated images are a few MB; anything this size is not one.
const MAX_UPLOAD: u64 = 512 * 1024 * 1024;

pub struct UploadCtx {
    resolved_roots: Vec<PathBuf>,
}

impl UploadCtx {
    pub fn new(roots: Vec<String>) -> Self {
        let resolved_roots = mobile_core::resolve_roots(roots.iter());
        Self { resolved_roots }
    }
}

#[derive(Deserialize)]
pub struct UploadQuery {
    /// Absolute folder on the server, under one of its roots. Created if missing.
    pub folder: String,
    /// File name only.
    pub name: String,
    #[serde(default)]
    pub mtime: Option<u64>,
}

#[derive(Serialize)]
pub struct Uploaded {
    pub path: String,
    pub name: String,
    pub size: u64,
}

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, msg.into()).into_response()
}

/// `name` if it is a plain image file name: no separators, not hidden, no control chars, image extension.
fn valid_name(name: &str) -> Option<&str> {
    let p = Path::new(name);
    let ok = !name.is_empty()
        && !name.chars().any(|c| c.is_control())
        && p.file_name().and_then(|n| n.to_str()) == Some(name)
        && !name.starts_with('.')
        && !name.contains('\\')
        && !name.contains('/')
        && p.extension()
            .map(|e| {
                matches!(
                    e.to_string_lossy().to_lowercase().as_str(),
                    "png" | "jpg" | "jpeg" | "webp"
                )
            })
            .unwrap_or(false);
    ok.then_some(name)
}

fn has_matching_magic(name: &str, head: &[u8]) -> bool {
    let ext = Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => head.len() >= 8 && &head[..8] == b"\x89PNG\r\n\x1a\n",
        "jpg" | "jpeg" => {
            head.len() >= 4
                && head[0] == 0xFF
                && head[1] == 0xD8
                && head[2] == 0xFF
                && head[3] >= 0xC0
        }
        "webp" => head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP",
        _ => false,
    }
}

/// Validate `folder` against `resolved_roots` BEFORE creating any directory on disk.
/// Uses `comfy_core::paths::resolve_even_if_missing` to catch symlinks pointing outside roots
/// and verifies no relative path segment starts with `_` or `.`.
fn validate_target_folder_precheck(
    folder: &str,
    resolved_roots: &[PathBuf],
) -> Result<PathBuf, String> {
    let p = PathBuf::from(folder);
    if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("Folder must be an absolute path without '..'".into());
    }
    let resolved = comfy_core::paths::resolve_even_if_missing(&p)?;
    let matched_root = resolved_roots
        .iter()
        .filter(|r| resolved.starts_with(r))
        .max_by_key(|r| r.components().count())
        .ok_or_else(|| "Folder is outside the server's folders".to_string())?;

    let below_root = resolved.strip_prefix(matched_root).unwrap_or(Path::new(""));
    if below_root.components().any(|c| {
        let s = c.as_os_str().to_string_lossy();
        s.starts_with('_') || s.starts_with('.')
    }) {
        return Err("Uploads can't go into _ or . folders".into());
    }
    Ok(resolved)
}

/// Give the finished partial file `name` in `dir` without replacing anything.
fn publish(part: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    for _ in 0..1000 {
        let dest = crate::host::unique_dest(dir, std::ffi::OsStr::new(name));
        match std::fs::hard_link(part, &dest) {
            Ok(()) => {
                let _ = std::fs::remove_file(part);
                return Ok(dest);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                if dest.exists() {
                    continue;
                }
                std::fs::rename(part, &dest)?;
                return Ok(dest);
            }
        }
    }
    Err(std::io::Error::other("no free file name"))
}

pub async fn upload_handler(
    State(ctx): State<Arc<UploadCtx>>,
    Query(q): Query<UploadQuery>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    // 1. Validate filename first.
    let Some(name) = valid_name(&q.name).map(str::to_string) else {
        return err(StatusCode::BAD_REQUEST, "Invalid file name");
    };

    // 2. Validate Content-Length before touching the filesystem.
    let expected: Option<u64> = match headers.get(axum::http::header::CONTENT_LENGTH) {
        Some(v) => {
            let Ok(s) = v.to_str() else {
                return err(StatusCode::BAD_REQUEST, "Invalid Content-Length");
            };
            let Ok(len) = s.parse::<u64>() else {
                return err(StatusCode::BAD_REQUEST, "Invalid Content-Length");
            };
            if len == 0 {
                return err(StatusCode::BAD_REQUEST, "Empty upload body");
            }
            if len > MAX_UPLOAD {
                return err(StatusCode::PAYLOAD_TOO_LARGE, "File too large");
            }
            Some(len)
        }
        None => None,
    };

    // 3. Validate target folder (including symlink traversal) BEFORE create_dir_all.
    let resolved_roots = ctx.resolved_roots.clone();
    let folder = q.folder.clone();
    let prechecked_dir = match tokio::task::spawn_blocking(move || {
        validate_target_folder_precheck(&folder, &resolved_roots)
    })
    .await
    {
        Ok(Ok(d)) => d,
        Ok(Err(e)) => return err(StatusCode::FORBIDDEN, e),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };

    // 4. Peek first bytes (up to 12 bytes, enforcing MAX_UPLOAD) to verify non-empty body and
    //    valid image magic bytes matching extension BEFORE create_dir_all or `.part` creation.
    let mut stream = body.into_data_stream();
    let mut head: Vec<u8> = Vec::with_capacity(64);
    let mut stream_ended = false;
    while head.len() < 12 {
        match stream.next().await {
            Some(Ok(chunk)) => {
                if (head.len() as u64).saturating_add(chunk.len() as u64) > MAX_UPLOAD {
                    return err(StatusCode::PAYLOAD_TOO_LARGE, "File too large");
                }
                head.extend_from_slice(&chunk);
            }
            Some(Err(e)) => {
                return err(StatusCode::BAD_REQUEST, format!("Upload failed: {}", e));
            }
            None => {
                stream_ended = true;
                break;
            }
        }
    }
    if head.is_empty() {
        return err(StatusCode::BAD_REQUEST, "Empty upload body");
    }
    if !has_matching_magic(&name, &head) {
        return err(StatusCode::BAD_REQUEST, "Invalid image content");
    }
    if stream_ended && expected.is_some_and(|n| n != head.len() as u64) {
        return err(
            StatusCode::BAD_REQUEST,
            format!(
                "Upload incomplete: {} of {} bytes",
                head.len(),
                expected.unwrap()
            ),
        );
    }

    // 5. Create target directory and re-verify canonicalized root containment (defense in depth).
    let resolved_roots_after = ctx.resolved_roots.clone();
    let dir_for_create = prechecked_dir.clone();
    let dir = match tokio::task::spawn_blocking(move || -> Result<PathBuf, String> {
        std::fs::create_dir_all(&dir_for_create).map_err(|e| e.to_string())?;
        if !mobile_core::is_under_resolved_roots(&dir_for_create, &resolved_roots_after) {
            return Err("Folder is outside the server's folders".into());
        }
        Ok(dir_for_create)
    })
    .await
    {
        Ok(Ok(d)) => d,
        Ok(Err(e)) => return err(StatusCode::FORBIDDEN, e),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let part = dir.join(format!(
        ".upload-{}-{}.part",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let written = match write_part(&part, &head, stream, stream_ended, q.mtime).await {
        Ok(n) => n,
        Err((code, msg)) => {
            let _ = tokio::fs::remove_file(&part).await;
            return err(code, msg);
        }
    };
    if expected.is_some_and(|n| n != written) {
        let _ = tokio::fs::remove_file(&part).await;
        return err(
            StatusCode::BAD_REQUEST,
            format!(
                "Upload incomplete: {} of {} bytes",
                written,
                expected.unwrap()
            ),
        );
    }

    let part_c = part.clone();
    match tokio::task::spawn_blocking(move || publish(&part_c, &dir, &name)).await {
        Ok(Ok(dest)) => {
            log::info!("Uploaded {} ({} bytes)", dest.display(), written);
            let name = dest
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            Json(Uploaded {
                path: comfy_core::normalize_path(&dest.to_string_lossy()),
                name,
                size: written,
            })
            .into_response()
        }
        Ok(Err(e)) => {
            let _ = tokio::fs::remove_file(&part).await;
            err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
        }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn write_part<S>(
    part: &Path,
    head: &[u8],
    mut stream: S,
    stream_ended: bool,
    mtime: Option<u64>,
) -> Result<u64, (StatusCode, String)>
where
    S: futures_util::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Unpin,
{
    let mut file = tokio::fs::File::create(part)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut written: u64 = head.len() as u64;
    file.write_all(head)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if !stream_ended {
        while let Some(chunk) = stream.next().await {
            let chunk =
                chunk.map_err(|e| (StatusCode::BAD_REQUEST, format!("Upload failed: {}", e)))?;
            written = written.saturating_add(chunk.len() as u64);
            if written > MAX_UPLOAD {
                return Err((StatusCode::PAYLOAD_TOO_LARGE, "File too large".into()));
            }
            file.write_all(&chunk)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
    }
    file.flush()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let file = file.into_std().await;
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        if let Some(ms) = mtime {
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms);
            file.set_modified(t).map_err(|e| e.to_string())?;
        }
        file.sync_all().map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Router};
    use tower::ServiceExt;

    fn valid_png_bytes() -> Vec<u8> {
        let mut buf = Vec::new();
        let img = image::RgbImage::new(2, 2);
        img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        buf
    }

    #[test]
    fn names_must_be_plain_image_files() {
        assert!(valid_name("ComfyUI_00001_.png").is_some());
        assert!(valid_name("a.WEBP").is_some());
        assert!(valid_name("../a.png").is_none());
        assert!(valid_name("x/a.png").is_none());
        assert!(valid_name("x\\a.png").is_none());
        assert!(valid_name(".a.png").is_none());
        assert!(valid_name("a.txt").is_none());
        assert!(valid_name("a\x00.png").is_none());
        assert!(valid_name("a\n.png").is_none());
    }

    #[test]
    fn folders_stay_under_the_roots_without_creating_dirs_on_precheck() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("photos");
        std::fs::create_dir_all(&root).unwrap();
        let roots = [root.to_string_lossy().to_string()];
        let resolved_roots = mobile_core::resolve_roots(roots.iter());

        let sub = root.join("2026").join("oct");
        let resolved_sub =
            validate_target_folder_precheck(sub.to_str().unwrap(), &resolved_roots).unwrap();
        assert_eq!(
            resolved_sub,
            root.canonicalize().unwrap().join("2026").join("oct")
        );
        assert!(
            !sub.exists(),
            "precheck must not create directories on disk"
        );

        assert!(validate_target_folder_precheck(
            root.join("../elsewhere").to_str().unwrap(),
            &resolved_roots
        )
        .is_err());
        assert!(validate_target_folder_precheck(
            tmp.path().join("other").to_str().unwrap(),
            &resolved_roots
        )
        .is_err());
        assert!(validate_target_folder_precheck(
            root.join("_Trash").to_str().unwrap(),
            &resolved_roots
        )
        .is_err());
        assert!(validate_target_folder_precheck("relative/path", &resolved_roots).is_err());
    }

    #[test]
    fn publishing_never_replaces_a_file() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(dir.join("a.png"), b"old").unwrap();
        let part = dir.join(".upload-1.part");
        std::fs::write(&part, b"new").unwrap();
        let dest = publish(&part, dir, "a.png").unwrap();
        assert_eq!(dest, dir.join("a_1.png"));
        assert_eq!(std::fs::read(dir.join("a.png")).unwrap(), b"old");
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        assert!(!part.exists());
    }

    #[tokio::test]
    async fn upload_rejects_oversize_empty_and_non_image_before_creating_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("photos");
        std::fs::create_dir_all(&root).unwrap();
        let ctx = Arc::new(UploadCtx::new(vec![root.to_string_lossy().to_string()]));
        let app = Router::new()
            .route("/api/upload", post(upload_handler))
            .with_state(ctx);

        let target_dir = root.join("never_created");
        let q_dir = percent_encoding::utf8_percent_encode(
            &target_dir.to_string_lossy(),
            percent_encoding::NON_ALPHANUMERIC,
        )
        .to_string();

        // 1. Oversized Content-Length -> 413, dir not created
        let req_big = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/api/upload?folder={q_dir}&name=big.png"))
            .header(
                axum::http::header::CONTENT_LENGTH,
                (MAX_UPLOAD + 1).to_string(),
            )
            .body(Body::empty())
            .unwrap();
        let res_big = app.clone().oneshot(req_big).await.unwrap();
        assert_eq!(res_big.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert!(!target_dir.exists());

        // 2. Empty body -> 400, dir not created
        let req_empty = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/api/upload?folder={q_dir}&name=empty.png"))
            .body(Body::empty())
            .unwrap();
        let res_empty = app.clone().oneshot(req_empty).await.unwrap();
        assert_eq!(res_empty.status(), StatusCode::BAD_REQUEST);
        assert!(!target_dir.exists());

        // 3. Non-image magic bytes -> 400, dir not created
        let req_bad_magic = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/api/upload?folder={q_dir}&name=evil.png"))
            .body(Body::from("<html><script>alert(1)</script></html>"))
            .unwrap();
        let res_bad_magic = app.clone().oneshot(req_bad_magic).await.unwrap();
        assert_eq!(res_bad_magic.status(), StatusCode::BAD_REQUEST);
        assert!(!target_dir.exists());

        // 3b. Truncated 3-byte JPEG header -> 400, dir not created
        let req_trunc_jpg = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/api/upload?folder={q_dir}&name=trunc.jpg"))
            .body(Body::from(vec![0xFFu8, 0xD8, 0xFF]))
            .unwrap();
        let res_trunc_jpg = app.clone().oneshot(req_trunc_jpg).await.unwrap();
        assert_eq!(res_trunc_jpg.status(), StatusCode::BAD_REQUEST);
        assert!(!target_dir.exists());

        // 4. Valid PNG upload -> 200, dir and file created
        let png_bytes = valid_png_bytes();
        let req_ok = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/api/upload?folder={q_dir}&name=ok.png"))
            .header(
                axum::http::header::CONTENT_LENGTH,
                png_bytes.len().to_string(),
            )
            .body(Body::from(png_bytes.clone()))
            .unwrap();
        let res_ok = app.oneshot(req_ok).await.unwrap();
        assert_eq!(res_ok.status(), StatusCode::OK);
        assert_eq!(std::fs::read(target_dir.join("ok.png")).unwrap(), png_bytes);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn upload_blocks_symlink_escape_before_creating_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("photos");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("sym")).unwrap();

        let ctx = Arc::new(UploadCtx::new(vec![root.to_string_lossy().to_string()]));
        let app = Router::new()
            .route("/api/upload", post(upload_handler))
            .with_state(ctx);

        let escaped = root.join("sym").join("pwned");
        let q_dir = percent_encoding::utf8_percent_encode(
            &escaped.to_string_lossy(),
            percent_encoding::NON_ALPHANUMERIC,
        )
        .to_string();
        let req = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/api/upload?folder={q_dir}&name=a.png"))
            .body(Body::from(valid_png_bytes()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        assert!(!outside.join("pwned").exists());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn upload_blocks_symlink_or_junction_escape_before_creating_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("photos");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let sym = root.join("sym");
        // Attempt directory symlink (requires developer mode/admin on Windows); fall back to an
        // unprivileged NTFS junction via `cmd /C mklink /J` on PermissionDenied / ERROR_PRIVILEGE_NOT_HELD (1314).
        if let Err(err) = std::os::windows::fs::symlink_dir(&outside, &sym) {
            if err.kind() != std::io::ErrorKind::PermissionDenied
                && err.raw_os_error() != Some(1314)
            {
                panic!("unexpected symlink_dir failure: {err}");
            }
            let status = std::process::Command::new("cmd")
                .args([
                    "/C",
                    "mklink",
                    "/J",
                    &sym.to_string_lossy(),
                    &outside.to_string_lossy(),
                ])
                .status()
                .expect("spawn cmd mklink /J");
            assert!(status.success(), "cmd /C mklink /J failed: {status}");
        }

        let ctx = Arc::new(UploadCtx::new(vec![root.to_string_lossy().to_string()]));
        let app = Router::new()
            .route("/api/upload", post(upload_handler))
            .with_state(ctx);

        let escaped = sym.join("pwned");
        let q_dir = percent_encoding::utf8_percent_encode(
            &escaped.to_string_lossy(),
            percent_encoding::NON_ALPHANUMERIC,
        )
        .to_string();
        let req = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/api/upload?folder={q_dir}&name=a.png"))
            .body(Body::from(valid_png_bytes()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        assert!(!outside.join("pwned").exists());
    }
}
