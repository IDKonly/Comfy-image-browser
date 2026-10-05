use std::path::{Path, PathBuf};
use std::fs;
use std::hash::{Hash, Hasher};
use std::time::SystemTime;
use image::ImageFormat;

#[cfg(not(feed_standalone))]
#[tauri::command]
pub async fn get_thumbnail(path: String, size: Option<u32>) -> Result<String, String> {
    let target_size = size.unwrap_or(512); // Default to 512 for batch mode
    // A folder of the NAS's, opened through its network drive: the server makes it, and only the
    // thumbnail crosses the network instead of the whole original.
    match crate::nas_assist::thumbnail(&path, target_size).await {
        Some(Ok(cached)) => return Ok(cached.to_string_lossy().to_string()),
        Some(Err(e)) => log::warn!("[nas] thumbnail of {} from the server failed ({}); making it here", path, e),
        None => {}
    }
    let cache_path = tauri::async_runtime::spawn_blocking(move || thumbnail_file(&path, target_size))
        .await
        .map_err(|e| e.to_string())??;
    Ok(cache_path.to_string_lossy().to_string())
}

/// Pixel size of each image, in the order given; `[0, 0]` for one whose header can't be read.
///
/// The library lays thumbnails out at their real proportions, which needs every image's size
/// before its thumbnail exists. Only the header is read (a few dozen bytes), in parallel: about
/// 0.3s for 30k images on an SSD.
#[cfg(not(feed_standalone))]
#[tauri::command]
pub async fn get_image_dimensions(paths: Vec<String>) -> Result<Vec<[u32; 2]>, String> {
    match crate::nas_assist::dimensions(&paths).await {
        Some(Ok(dims)) => return Ok(dims),
        Some(Err(e)) => log::warn!("[nas] image sizes from the server failed ({}); reading them here", e),
        None => {}
    }
    tauri::async_runtime::spawn_blocking(move || {
        use rayon::prelude::*;
        paths
            .par_iter()
            .map(|p| image::image_dimensions(p).map(|(w, h)| [w, h]).unwrap_or([0, 0]))
            .collect()
    })
    .await
    .map_err(|e| e.to_string())
}

/// The cached JPEG thumbnail of `path` at `target_size`, generating it on a miss. Blocking: call
/// it from a blocking thread. The cache key covers path, size and mtime, so an edited file gets a
/// fresh thumbnail rather than a stale one.
pub fn thumbnail_file(path: &str, target_size: u32) -> Result<PathBuf, String> {
    let p = Path::new(path);
    if !p.exists() { return Err("File not found".to_string()); }

    let meta = fs::metadata(p).map_err(|e| e.to_string())?;
    let f_size = meta.len();
    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    f_size.hash(&mut hasher);
    mtime.hash(&mut hasher);
    target_size.hash(&mut hasher);
    let hash = hasher.finish();

    let cache_dir = cache_dir();

    let cache_path = cache_dir.join(format!("{}.jpg", hash));
    if cache_path.exists() { return Ok(cache_path); }

    let _permit = DecodePermit::acquire();
    // Waiting for a turn is when another request for the same image usually finishes it.
    if cache_path.exists() { return Ok(cache_path); }

    let img = image::open(p).map_err(|e| e.to_string())?;
    // Use Fast resizing: 512 for grid, 1024/2048 for preview
    let thumbnail = img.thumbnail(target_size, target_size);
    drop(img);
    // JPEG has no alpha channel; the encoder rejects RGBA outright.
    let thumbnail = image::DynamicImage::ImageRgb8(thumbnail.to_rgb8());
    // Written aside and renamed into place, so a reader never gets half a file and a failed
    // write leaves nothing behind to be served as the thumbnail forever.
    let partial = cache_dir.join(format!("{}.{}.part", hash, std::process::id()));
    let written = thumbnail
        .save_with_format(&partial, ImageFormat::Jpeg)
        .map_err(|e| e.to_string())
        .and_then(|_| fs::rename(&partial, &cache_path).map_err(|e| e.to_string()));
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written.map(|_| cache_path)
}

fn cache_dir() -> PathBuf {
    let dir = std::env::temp_dir().join("comfyview_v4_cache");
    if !dir.exists() { fs::create_dir_all(&dir).ok(); }
    dir
}

/// Where the thumbnail of `path` made elsewhere (by the NAS server) is cached here: keyed by the
/// size and mtime the server listed, since a network drive can't be asked about a file it hasn't
/// caught up with yet.
#[cfg(not(feed_standalone))]
pub fn remote_cache_path(path: &str, target_size: u32, file_size: u64, mtime_secs: u64) -> PathBuf {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    "nas".hash(&mut hasher);
    path.hash(&mut hasher);
    file_size.hash(&mut hasher);
    mtime_secs.hash(&mut hasher);
    target_size.hash(&mut hasher);
    cache_dir().join(format!("{}.jpg", hasher.finish()))
}

/// Put `bytes` at `cache_path`, written aside and renamed into place like a local thumbnail.
#[cfg(not(feed_standalone))]
pub fn store(cache_path: &Path, bytes: &[u8]) -> Result<(), String> {
    let partial = cache_path.with_extension(format!("{}.part", std::process::id()));
    let written = fs::write(&partial, bytes).and_then(|_| fs::rename(&partial, cache_path)).map_err(|e| e.to_string());
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written
}

/// Full decodes allowed at once, shared by the app's thumbnails and the mobile server's.
///
/// Every thumbnail starts by decoding the whole original — ~4MB for an SDXL render, 50-150MB for
/// a 4K upscale — and the library alone asks for up to 12 at a time (more with the phone's grid
/// open). Unbounded, a screenful of large images was a gigabyte-plus spike, and the heap does not
/// always give that back. More decodes at once than cores only queue for the CPU anyway.
fn max_decodes() -> usize {
    std::thread::available_parallelism().map(|n| n.get() / 2).unwrap_or(2).clamp(2, 4)
}

struct DecodePermit;

fn decode_slots() -> &'static (std::sync::Mutex<usize>, std::sync::Condvar) {
    static SLOTS: std::sync::OnceLock<(std::sync::Mutex<usize>, std::sync::Condvar)> = std::sync::OnceLock::new();
    SLOTS.get_or_init(|| (std::sync::Mutex::new(0), std::sync::Condvar::new()))
}

impl DecodePermit {
    fn acquire() -> DecodePermit {
        let (busy, freed) = decode_slots();
        let mut n = busy.lock().unwrap();
        while *n >= max_decodes() {
            n = freed.wait(n).unwrap();
        }
        *n += 1;
        DecodePermit
    }
}

impl Drop for DecodePermit {
    fn drop(&mut self) {
        let (busy, freed) = decode_slots();
        *busy.lock().unwrap() -= 1;
        freed.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// However many ask at once, no more than `max_decodes` decode at the same time.
    #[test]
    fn decodes_are_bounded() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NOW: AtomicUsize = AtomicUsize::new(0);
        static PEAK: AtomicUsize = AtomicUsize::new(0);
        let threads: Vec<_> = (0..16).map(|_| std::thread::spawn(|| {
            let _p = DecodePermit::acquire();
            let n = NOW.fetch_add(1, Ordering::SeqCst) + 1;
            PEAK.fetch_max(n, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(20));
            NOW.fetch_sub(1, Ordering::SeqCst);
        })).collect();
        for t in threads { t.join().unwrap(); }
        assert!(PEAK.load(Ordering::SeqCst) <= max_decodes());
        assert!(PEAK.load(Ordering::SeqCst) >= 2, "still concurrent");
    }

    #[test]
    fn thumbnails_are_made_once_and_cached() {
        let dir = std::env::temp_dir().join(format!("cv_thumb_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("a.png");
        image::RgbaImage::new(64, 32).save(&src).unwrap();
        let a = thumbnail_file(&src.to_string_lossy(), 16).unwrap();
        let b = thumbnail_file(&src.to_string_lossy(), 16).unwrap();
        assert_eq!(a, b);
        assert_eq!(image::image_dimensions(&a).unwrap(), (16, 8));
        let _ = std::fs::remove_file(&a);
        std::fs::remove_dir_all(&dir).ok();
    }
}
