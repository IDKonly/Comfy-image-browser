//! Thin async Tauri adapter for file operations (`crates/comfy-core/src/file_ops.rs`).

use std::path::{Path, PathBuf};
use tauri::Manager;

use crate::db::DbState;
use crate::scanner::WatcherState;

#[allow(unused_imports)]
pub use comfy_core::file_ops::{
    restore_moved, AutoClassifyResult, MoveBatchResult, NsfwClassifyResult,
};

pub(crate) fn validate_paths(
    paths: &[String],
    watcher_state: &WatcherState,
) -> Result<PathBuf, String> {
    let root_path = crate::scanner::open_root(watcher_state)?;
    for path_str in paths {
        crate::scanner::check_under_root(path_str, &root_path)?;
    }
    Ok(root_path)
}

fn batch_result_to_ipc(res: MoveBatchResult) -> Result<(), String> {
    if res.failed.is_empty() {
        Ok(())
    } else {
        let msgs: Vec<String> = res
            .failed
            .into_iter()
            .map(|f| format!("{}: {}", f.path, f.error))
            .collect();
        Err(msgs.join("; "))
    }
}

/// Helper preserved for `mobile_server::FeedHost`.
pub fn delete_to_trash_impl(db_state: &DbState, paths: Vec<String>) -> Result<(), String> {
    let res = comfy_core::file_ops::delete_to_trash(db_state, &paths)?;
    batch_result_to_ipc(res)
}

/// Helper preserved for `mobile_server::FeedHost`.
pub fn move_to_keep_impl(db_state: &DbState, paths: Vec<String>) -> Result<(), String> {
    let res = comfy_core::file_ops::move_to_keep(db_state, &paths)?;
    batch_result_to_ipc(res)
}

#[tauri::command]
pub async fn delete_to_trash(app: tauri::AppHandle, paths: Vec<String>) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        validate_paths(&paths, &app.state::<WatcherState>())?;
        delete_to_trash_impl(&app.state::<DbState>(), paths)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn move_to_keep(app: tauri::AppHandle, paths: Vec<String>) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        validate_paths(&paths, &app.state::<WatcherState>())?;
        move_to_keep_impl(&app.state::<DbState>(), paths)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn move_files_to_folder(
    app: tauri::AppHandle,
    paths: Vec<String>,
    folder_name: String,
) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    tokio::task::spawn_blocking(move || {
        let dest_root = validate_paths(&paths, &app.state::<WatcherState>())?;
        let res = comfy_core::file_ops::move_files_to_folder(
            &app.state::<DbState>(),
            &dest_root,
            &paths,
            &folder_name,
        )?;
        batch_result_to_ipc(res)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Undo a Keep/Trash. Answers the path the file was restored to, which differs from
/// `original_path` when another file has taken that name since.
#[tauri::command]
pub async fn undo_move(
    app: tauri::AppHandle,
    original_path: String,
    current_path: String,
) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        validate_paths(
            &[original_path.clone(), current_path.clone()],
            &app.state::<WatcherState>(),
        )?;
        restore_moved(&app.state::<DbState>(), &original_path, &current_path)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn auto_classify(
    app: tauri::AppHandle,
    root: String,
    recursive: bool,
) -> Result<AutoClassifyResult, String> {
    tokio::task::spawn_blocking(move || {
        validate_paths(std::slice::from_ref(&root), &app.state::<WatcherState>())?;
        comfy_core::file_ops::auto_classify(&app.state::<DbState>(), Path::new(&root), recursive)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn preview_auto_classify(
    app: tauri::AppHandle,
    root: String,
    recursive: bool,
) -> Result<AutoClassifyResult, String> {
    tokio::task::spawn_blocking(move || {
        validate_paths(std::slice::from_ref(&root), &app.state::<WatcherState>())?;
        comfy_core::file_ops::preview_auto_classify(
            &app.state::<DbState>(),
            Path::new(&root),
            recursive,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn classify_nsfw(
    app: tauri::AppHandle,
    root: String,
    recursive: bool,
    tags: Vec<String>,
) -> Result<NsfwClassifyResult, String> {
    tokio::task::spawn_blocking(move || {
        validate_paths(std::slice::from_ref(&root), &app.state::<WatcherState>())?;
        comfy_core::file_ops::classify_nsfw(
            &app.state::<DbState>(),
            Path::new(&root),
            recursive,
            &tags,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use comfy_core::file_ops::{FailedItem, MovedItem};

    #[test]
    fn batch_result_to_ipc_errors_when_any_item_failed() {
        let ok = MoveBatchResult {
            moved: vec![MovedItem {
                from: "a.png".into(),
                to: "_Keep/a.png".into(),
            }],
            failed: Vec::new(),
        };
        assert!(batch_result_to_ipc(ok).is_ok());

        let partial = MoveBatchResult {
            moved: vec![MovedItem {
                from: "a.png".into(),
                to: "_Keep/a.png".into(),
            }],
            failed: vec![FailedItem {
                path: "missing.png".into(),
                error: "File does not exist".into(),
            }],
        };
        let err = batch_result_to_ipc(partial).unwrap_err();
        assert!(err.contains("missing.png"));
    }
}
