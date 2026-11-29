//! Thin Tauri adapter for "Move to NAS" configuration and uploads.

use std::sync::Arc;

use comfy_core::secrets::SecretStore;
use comfy_core::settings::SettingsStore;
use tauri::{Emitter, Manager};

use crate::db::DbState;
use crate::scanner::WatcherState;

#[allow(unused_imports)]
pub use comfy_core::nas_client::{
    init_stores, load_config, NasConfig, NasFailed, NasFolder, NasMoveProgress, NasMoveResult,
    NasMoved, Server,
};

#[tauri::command]
pub async fn nas_load_config() -> Result<NasConfig, String> {
    tokio::task::spawn_blocking(|| Ok(load_config()))
        .await
        .map_err(|e| e.to_string())?
}

/// Save non-secret NAS fields (`url`, `local_root`, `remote_root`) to `settings.json` and
/// store only `token` in OS Keychain.
#[tauri::command]
pub async fn nas_save_config(app: tauri::AppHandle, config: NasConfig) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        comfy_core::nas_client::save_config(
            &app.state::<Arc<SettingsStore>>(),
            &app.state::<Arc<SecretStore>>(),
            config,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The server's top folders. Doubles as the connection test.
#[tauri::command]
pub async fn nas_roots() -> Result<Vec<String>, String> {
    comfy_core::nas_client::nas_roots().await
}

#[tauri::command]
pub async fn nas_subfolders(path: String) -> Result<Vec<NasFolder>, String> {
    comfy_core::nas_client::nas_subfolders(&path).await
}

/// Upload each of `paths` into `folder` (an absolute folder on the server, created if missing),
/// removing local files asynchronously via `tokio::fs::remove_file` and updating SQLite in
/// `spawn_blocking` when `delete_local` is true.
#[tauri::command]
pub async fn nas_move(
    app: tauri::AppHandle,
    paths: Vec<String>,
    folder: String,
    delete_local: bool,
) -> Result<NasMoveResult, String> {
    let app_val = app.clone();
    let paths_val = paths.clone();
    let server = tokio::task::spawn_blocking(move || {
        crate::file_ops::validate_paths(&paths_val, &app_val.state::<WatcherState>())?;
        Server::configured()
    })
    .await
    .map_err(|e| e.to_string())??;

    let app_progress = app.clone();
    let out = comfy_core::nas_client::nas_move_with_server(
        &server,
        paths,
        &folder,
        delete_local,
        |progress| {
            let _ = app_progress.emit("nas-move-progress", progress);
        },
        |deleted_path| {
            let app_db = app.clone();
            async move {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = app_db
                        .state::<DbState>()
                        .write(|db| db.delete_image(&deleted_path).map_err(|e| e.to_string()));
                })
                .await;
            }
        },
    )
    .await;

    Ok(out)
}
