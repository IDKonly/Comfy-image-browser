//! `POST /api/upload`: the desktop app's "Move to NAS". The file is streamed to a hidden partial
//! file in the target folder and only then given its real name, so the live feed (which ignores
//! non-image extensions) announces it once, complete.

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
    pub roots: Vec<String>,
}

#[derive(Deserialize)]
pub struct UploadQuery {
    /// Absolute folder on the server, under one of its roots. Created if missing.
    pub folder: String,
    /// File name only.
    pub name: String,
    /// The original modification time in epoch millis, kept so `sort=mtime` still orders the
    /// moved images by when they were generated rather than when they were moved.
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

/// `name` if it is a plain image file name: no separators, not hidden, an image extension.
fn valid_name(name: &str) -> Option<&str> {
    let p = Path::new(name);
    let ok = p.file_name().and_then(|n| n.to_str()) == Some(name)
        && !name.starts_with('.')
        && !name.contains('\\')
        && p.extension()
            .map(|e| matches!(e.to_string_lossy().to_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp"))
            .unwrap_or(false);
    ok.then_some(name)
}

/// The target folder if it lies under a root. Checked on the words first (absolute, no `..`,
/// root prefix), because a folder that doesn't exist yet can't be canonicalized; checked again
/// after it is created, so a symlink can't lead outside.
fn target_folder(folder: &str, roots: &[String]) -> Result<PathBuf, String> {
    let p = PathBuf::from(folder);
    if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("Folder must be an absolute path without '..'".into());
    }
    if !roots.iter().any(|r| p.starts_with(r)) {
        return Err("Folder is outside the server's folders".into());
    }
    // Buckets and dot folders are the page's own; uploads go to real folders.
    let below_root = roots
        .iter()
        .filter_map(|r| p.strip_prefix(r).ok())
        .min_by_key(|rest| rest.components().count())
        .unwrap_or(Path::new(""));
    if below_root.components().any(|c| {
        let s = c.as_os_str().to_string_lossy();
        s.starts_with('_') || s.starts_with('.')
    }) {
        return Err("Uploads can't go into _ or . folders".into());
    }
    std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
    if !crate::mobile_server::is_under_roots(&p, roots.iter()) {
        return Err("Folder is outside the server's folders".into());
    }
    Ok(p)
}

/// Give the finished partial file `name` in `dir` without replacing anything: a hard link fails
/// rather than overwrite, so two uploads racing for one name both survive (`name_1.png`).
fn publish(part: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    for _ in 0..1000 {
        let dest = crate::host::unique_dest(dir, std::ffi::OsStr::new(name));
        match std::fs::hard_link(part, &dest) {
            Ok(()) => {
                let _ = std::fs::remove_file(part);
                return Ok(dest);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            // A filesystem without hard links: settle for check-then-rename.
            Err(_) => {
                if dest.exists() {
                    continue;
                }
                std::fs::rename(part, &dest)?;
                return Ok(dest);
            }
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::Other, "no free file name"))
}

pub async fn upload_handler(
    State(ctx): State<Arc<UploadCtx>>,
    Query(q): Query<UploadQuery>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(name) = valid_name(&q.name) else {
        return err(StatusCode::BAD_REQUEST, "Invalid file name");
    };
    let roots = ctx.roots.clone();
    let folder = q.folder.clone();
    let dir = match tokio::task::spawn_blocking(move || target_folder(&folder, &roots)).await {
        Ok(Ok(d)) => d,
        Ok(Err(e)) => return err(StatusCode::FORBIDDEN, e),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let expected: Option<u64> = headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    if expected.is_some_and(|n| n > MAX_UPLOAD) {
        return err(StatusCode::PAYLOAD_TOO_LARGE, "File too large");
    }

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let part = dir.join(format!(".upload-{}-{}.part", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let written = match write_part(&part, body, q.mtime).await {
        Ok(n) => n,
        Err(e) => {
            let _ = tokio::fs::remove_file(&part).await;
            return err(StatusCode::BAD_REQUEST, format!("Upload failed: {}", e));
        }
    };
    if expected.is_some_and(|n| n != written) {
        let _ = tokio::fs::remove_file(&part).await;
        return err(StatusCode::BAD_REQUEST, format!("Upload incomplete: {} of {} bytes", written, expected.unwrap()));
    }

    let name_owned = name.to_string();
    let part_c = part.clone();
    match tokio::task::spawn_blocking(move || publish(&part_c, &dir, &name_owned)).await {
        Ok(Ok(dest)) => {
            log::info!("Uploaded {} ({} bytes)", dest.display(), written);
            let name = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            Json(Uploaded { path: dest.to_string_lossy().to_string(), name, size: written }).into_response()
        }
        Ok(Err(e)) => {
            let _ = tokio::fs::remove_file(&part).await;
            err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
        }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Stream `body` into `part`, flushed to disk, with the original mtime. Answers the byte count.
async fn write_part(part: &Path, body: Body, mtime: Option<u64>) -> Result<u64, String> {
    let mut file = tokio::fs::File::create(part).await.map_err(|e| e.to_string())?;
    let mut stream = body.into_data_stream();
    let mut written: u64 = 0;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        written += chunk.len() as u64;
        if written > MAX_UPLOAD {
            return Err("File too large".into());
        }
        file.write_all(&chunk).await.map_err(|e| e.to_string())?;
    }
    file.flush().await.map_err(|e| e.to_string())?;
    let file = file.into_std().await;
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        if let Some(ms) = mtime {
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms);
            file.set_modified(t).map_err(|e| e.to_string())?;
        }
        file.sync_all().map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_must_be_plain_image_files() {
        assert!(valid_name("ComfyUI_00001_.png").is_some());
        assert!(valid_name("a.WEBP").is_some());
        assert!(valid_name("../a.png").is_none());
        assert!(valid_name("x/a.png").is_none());
        assert!(valid_name("x\\a.png").is_none());
        assert!(valid_name(".a.png").is_none());
        assert!(valid_name("a.txt").is_none());
    }

    #[test]
    fn folders_stay_under_the_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("photos");
        std::fs::create_dir_all(&root).unwrap();
        let roots = vec![root.to_string_lossy().to_string()];
        let sub = root.join("2026").join("oct");
        assert_eq!(target_folder(sub.to_str().unwrap(), &roots).unwrap(), sub);
        assert!(sub.is_dir(), "a missing folder is created");
        assert!(target_folder(root.join("../elsewhere").to_str().unwrap(), &roots).is_err());
        assert!(target_folder(tmp.path().join("other").to_str().unwrap(), &roots).is_err());
        assert!(target_folder(root.join("_Trash").to_str().unwrap(), &roots).is_err());
        assert!(target_folder("relative/path", &roots).is_err());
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
}
