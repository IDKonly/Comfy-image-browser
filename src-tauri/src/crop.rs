pub use comfy_core::crop::CropRect;

#[tauri::command]
pub async fn process_batch_crop(
    app: tauri::AppHandle,
    image_path: String,
    rects: Vec<CropRect>,
    fill_color: Option<[u8; 3]>,
) -> Result<Vec<String>, String> {
    use tauri::Manager;
    tokio::task::spawn_blocking(move || {
        let root = crate::scanner::open_root(&app.state::<crate::scanner::WatcherState>())?;
        comfy_core::crop::batch_crop(Some(&root), &image_path, &rects, fill_color)
    })
    .await
    .map_err(|e| e.to_string())?
}
