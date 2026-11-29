pub use comfy_core::db::{
    prompt_key, write_generation, DbState, DbStatus, ImageInfoWithTags, DB,
};
use std::collections::HashMap;
use tauri::Manager;

#[tauri::command]
pub async fn get_db_status(app: tauri::AppHandle, folder: String) -> Result<DbStatus, String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<DbState>().status(&folder))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn clear_database(app: tauri::AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<DbState>().clear())
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_all_prompts(
    app: tauri::AppHandle,
    folder: String,
    recursive: bool,
) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<DbState>()
            .read(|db| db.get_all_prompts(&folder, recursive).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_prompts_by_paths(
    app: tauri::AppHandle,
    paths: Vec<String>,
) -> Result<Vec<String>, String> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<DbState>()
            .read(|db| db.get_prompts_by_paths(&paths).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_batch_keys(
    app: tauri::AppHandle,
    paths: Vec<String>,
) -> Result<Vec<u32>, String> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<DbState>()
            .read(|db| db.get_batch_keys(&paths).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_prompts_map_by_paths(
    app: tauri::AppHandle,
    paths: Vec<String>,
) -> Result<HashMap<String, Option<String>>, String> {
    if paths.is_empty() {
        return Ok(HashMap::new());
    }
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<DbState>()
            .read(|db| db.get_prompts_map_exact(&paths).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_folder_prompts_map(
    app: tauri::AppHandle,
    folder: String,
) -> Result<HashMap<String, Option<String>>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<DbState>()
            .read(|db| db.get_folder_prompts(&folder).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}
