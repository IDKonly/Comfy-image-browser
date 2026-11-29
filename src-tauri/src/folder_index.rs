//! Thin Tauri adapter for background folder indexing without opening the folder.

use std::path::Path;
use tauri::Manager;

use crate::db::DbState;

#[allow(unused_imports)]
pub use comfy_core::folder_index::index_folder_impl;

#[tauri::command]
pub async fn index_folder(
    app: tauri::AppHandle,
    path: String,
    recursive: Option<bool>,
) -> Result<usize, String> {
    tokio::task::spawn_blocking(move || {
        index_folder_impl(
            &app.state::<DbState>(),
            Path::new(&path),
            recursive.unwrap_or(true),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}
