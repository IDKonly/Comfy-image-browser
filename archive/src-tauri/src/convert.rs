#[allow(unused_imports)]
pub use comfy_core::convert::{
    build_exif_bytes, convert_all, convert_to_png_batch, convert_to_webp_batch, do_convert_to_png,
    do_convert_to_webp, extract_exif_meta, extract_png_meta, ConvertResult,
};

#[tauri::command]
pub async fn convert_to_webp(
    app_handle: tauri::AppHandle,
    paths: Vec<String>,
    quality: u8,
    lossless: bool,
    delete_original: bool,
) -> Result<ConvertResult, String> {
    use tauri::Manager;
    tokio::task::spawn_blocking(move || {
        convert_to_webp_batch(
            Some(&*app_handle.state::<crate::db::DbState>()),
            &paths,
            quality,
            lossless,
            delete_original,
        )
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn convert_to_png(
    app_handle: tauri::AppHandle,
    paths: Vec<String>,
    delete_original: bool,
) -> Result<ConvertResult, String> {
    use tauri::Manager;
    tokio::task::spawn_blocking(move || {
        convert_to_png_batch(
            Some(&*app_handle.state::<crate::db::DbState>()),
            &paths,
            delete_original,
        )
    })
    .await
    .map_err(|e| e.to_string())
}
