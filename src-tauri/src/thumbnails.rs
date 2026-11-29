#[allow(unused_imports)]
pub use comfy_core::thumbnails::{
    get_image_dimensions_batch, remote_cache_path, shared_scheduler, store, thumbnail_file,
    RgbaThumbnail, ThumbCancelToken, ThumbConfig, ThumbPriority, ThumbScheduler,
};

#[cfg(not(feed_standalone))]
pub struct ThumbState(pub std::sync::Arc<ThumbScheduler>);

#[cfg(not(feed_standalone))]
#[tauri::command]
pub async fn get_thumbnail(
    app: tauri::AppHandle,
    path: String,
    size: Option<u32>,
) -> Result<String, String> {
    use tauri::Manager;
    let target_size = size.unwrap_or(512);
    match crate::nas_assist::thumbnail(&path, target_size).await {
        Some(Ok(cached)) => return Ok(cached.to_string_lossy().to_string()),
        Some(Err(e)) => log::warn!(
            "[nas] thumbnail of {} from the server failed ({}); making it here",
            path,
            e
        ),
        None => {}
    }
    let sched = std::sync::Arc::clone(&app.state::<ThumbState>().0);
    let cache_path = tokio::task::spawn_blocking(move || {
        sched.request_file(&path, target_size, ThumbPriority::Visible, None)
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(cache_path.to_string_lossy().to_string())
}

#[cfg(not(feed_standalone))]
#[tauri::command]
pub async fn get_image_dimensions(paths: Vec<String>) -> Result<Vec<[u32; 2]>, String> {
    match crate::nas_assist::dimensions(&paths).await {
        Some(Ok(dims)) => return Ok(dims),
        Some(Err(e)) => log::warn!(
            "[nas] image sizes from the server failed ({}); reading them here",
            e
        ),
        None => {}
    }
    tokio::task::spawn_blocking(move || get_image_dimensions_batch(&paths))
        .await
        .map_err(|e| e.to_string())
}
