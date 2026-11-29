//! Thin Tauri adapter for the Open Folder dialog tree.

use std::path::Path;

pub use comfy_core::folder_browser::FolderNode;

/// `path`'s subfolders, or the drives when `path` is absent.
#[tauri::command]
pub async fn folder_tree(path: Option<String>) -> Result<Vec<FolderNode>, String> {
    let Some(path) = path else {
        return tokio::task::spawn_blocking(comfy_core::folder_browser::drives)
            .await
            .map_err(|e| e.to_string());
    };
    match crate::nas_assist::tree(&path).await {
        Some(Ok(nodes)) => return Ok(nodes),
        Some(Err(e)) => log::warn!(
            "[nas] folder tree of {} from the server failed ({}); reading the drive",
            path,
            e
        ),
        None => {}
    }
    tokio::task::spawn_blocking(move || {
        comfy_core::folder_browser::local_subfolders(Path::new(&path))
    })
    .await
    .map_err(|e| e.to_string())
}
