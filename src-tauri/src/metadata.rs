#[allow(unused_imports)]
pub use comfy_core::metadata::{
    batch_key, extract_dimensions, extract_exif_chunks, extract_exif_meta, extract_metadata,
    extract_webp_exif_bytes, graph_fallback_enabled, is_complete_image, is_text_input,
    metadata_from_chunks, normalize_prompt_tags, parse_universal, png_text_chunks, read_metadata,
    read_text_chunks, sanitize_comfy_json, stream_png_text_chunks, ExtractedImageMeta,
    ImageMetadata,
};

#[cfg(feed_standalone)]
#[allow(unused_imports)]
pub use comfy_core::metadata::set_graph_metadata_fallback;

#[cfg(not(feed_standalone))]
#[tauri::command]
pub async fn set_graph_metadata_fallback(enabled: bool) {
    comfy_core::metadata::set_graph_metadata_fallback(enabled);
}

#[cfg(not(feed_standalone))]
#[tauri::command]
pub async fn get_metadata(
    app_handle: tauri::AppHandle,
    path: String,
) -> Result<ImageMetadata, String> {
    use tauri::Manager;
    tokio::task::spawn_blocking(move || {
        metadata_for(&app_handle.state::<crate::db::DbState>(), path)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(not(feed_standalone))]
fn metadata_for(db_state: &crate::db::DbState, path: String) -> Result<ImageMetadata, String> {
    if let Ok(Some(meta)) = db_state.read(|db| db.get_metadata(&path).map_err(|e| e.to_string())) {
        return Ok(meta);
    }

    let (meta, width, height) =
        match crate::nas_assist::metadata_blocking(std::slice::from_ref(&path)) {
            Some(Ok(mut metas)) => (metas.pop().flatten().unwrap_or_default(), 0u32, 0u32),
            _ => {
                let extracted = extract_metadata(&path)?;
                (extracted.metadata, extracted.width, extracted.height)
            }
        };

    let path_buf = std::path::PathBuf::from(&path);
    if let Ok(file_meta) = std::fs::metadata(&path_buf) {
        let info = crate::scanner::ImageInfo {
            path: comfy_core::normalize_path(&path),
            name: path_buf
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            mtime: file_meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0),
            size: file_meta.len(),
        };
        let _ = db_state.write(|db| {
            db.insert_images_batch_with_dims(vec![(&info, meta.clone(), width, height)])
                .map_err(|e| e.to_string())
        });
    }

    Ok(meta)
}
