use comfy_core::settings::{AppSettings, SettingsStore};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::Manager;

/// Managed application data directory resolved at startup.
pub struct AppDataDir(pub PathBuf);

#[tauri::command]
pub async fn get_settings(app: tauri::AppHandle) -> Result<AppSettings, String> {
    tokio::task::spawn_blocking(move || Ok(app.state::<Arc<SettingsStore>>().get()))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn update_settings(
    app: tauri::AppHandle,
    settings: AppSettings,
) -> Result<AppSettings, String> {
    tokio::task::spawn_blocking(move || {
        let updated = app.state::<Arc<SettingsStore>>().update(settings)?;
        crate::nas_assist::forget_mapping();
        Ok(updated)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn patch_settings(
    app: tauri::AppHandle,
    patch: serde_json::Value,
) -> Result<AppSettings, String> {
    tokio::task::spawn_blocking(move || {
        let updated = app.state::<Arc<SettingsStore>>().patch(patch)?;
        crate::nas_assist::forget_mapping();
        Ok(updated)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn migrate_frontend_settings(
    app: tauri::AppHandle,
    payload: serde_json::Value,
) -> Result<AppSettings, String> {
    tokio::task::spawn_blocking(move || {
        let updated = app
            .state::<Arc<SettingsStore>>()
            .migrate_frontend_state(payload)?;
        crate::nas_assist::forget_mapping();
        Ok(updated)
    })
    .await
    .map_err(|e| e.to_string())?
}
