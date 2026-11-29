use std::path::Path;
use tauri::Manager;

/// Copy an image file's pixels onto the OS clipboard so it can be pasted into other apps.
/// Decodes to RGBA via the `image` crate and hands the raw bytes to arboard.
#[tauri::command]
pub async fn copy_image_to_clipboard(
    app_handle: tauri::AppHandle,
    path: String,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let root =
            crate::scanner::open_root(&app_handle.state::<crate::scanner::WatcherState>())?;
        comfy_core::clipboard::copy_image_to_clipboard(Some(&root), Path::new(&path))
    })
    .await
    .map_err(|e| e.to_string())?
}
