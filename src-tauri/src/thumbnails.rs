use std::path::{Path, PathBuf};
use std::fs;
use std::hash::{Hash, Hasher};
use std::time::SystemTime;
use image::ImageFormat;

#[tauri::command]
pub async fn get_thumbnail(path: String, size: Option<u32>) -> Result<String, String> {
    let target_size = size.unwrap_or(512); // Default to 512 for batch mode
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
#[tauri::command]
pub async fn get_image_dimensions(paths: Vec<String>) -> Result<Vec<[u32; 2]>, String> {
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

    let cache_dir = std::env::temp_dir().join("comfyview_v4_cache");
    if !cache_dir.exists() { fs::create_dir_all(&cache_dir).ok(); }

    let cache_path = cache_dir.join(format!("{}.jpg", hash));
    if cache_path.exists() { return Ok(cache_path); }

    let img = image::open(p).map_err(|e| e.to_string())?;
    // Use Fast resizing: 512 for grid, 1024/2048 for preview
    let thumbnail = img.thumbnail(target_size, target_size);
    // JPEG has no alpha channel; the encoder rejects RGBA outright.
    let thumbnail = image::DynamicImage::ImageRgb8(thumbnail.to_rgb8());
    thumbnail.save_with_format(&cache_path, ImageFormat::Jpeg).map_err(|e| e.to_string())?;
    Ok(cache_path)
}
