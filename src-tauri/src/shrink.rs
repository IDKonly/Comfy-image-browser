#[allow(unused_imports)]
pub use comfy_core::shrink::{positive_prompt, ShrinkReport, ShrinkSample, Skip};

#[tauri::command]
pub async fn shrink_metadata(
    window: tauri::Window,
    paths: Vec<String>,
    dry_run: bool,
) -> Result<ShrinkReport, String> {
    use tauri::Emitter;
    tokio::task::spawn_blocking(move || {
        comfy_core::shrink::shrink_metadata(&paths, dry_run, |pct| {
            let _ = window.emit("shrink-progress", pct);
        })
    })
    .await
    .map_err(|e| e.to_string())
}
