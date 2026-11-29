use std::borrow::Cow;
use arboard::{Clipboard, ImageData};
use tauri::Manager;

/// Copy an image file's pixels onto the OS clipboard so it can be pasted into other apps.
/// Decodes to RGBA via the `image` crate and hands the raw bytes to arboard.
#[tauri::command]
pub async fn copy_image_to_clipboard(app_handle: tauri::AppHandle, path: String) -> Result<(), String> {
    let resolved = {
        let watcher_state = app_handle.state::<crate::scanner::WatcherState>();
        crate::scanner::validate_path(&path, &watcher_state)?
    };
    tokio::task::spawn_blocking(move || {
        let checked = comfy_core::check_picked_file(&resolved)?;
        let img = image::open(&checked).map_err(|e| format!("Failed to open image: {}", e))?;
        let rgba = img.to_rgba8();
        let (width, height) = rgba.dimensions();
        let image_data = ImageData {
            width: width as usize,
            height: height as usize,
            bytes: Cow::from(rgba.as_raw()),
        };
        let mut clipboard = Clipboard::new().map_err(|e| e.to_string())?;
        clipboard.set_image(image_data).map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}
