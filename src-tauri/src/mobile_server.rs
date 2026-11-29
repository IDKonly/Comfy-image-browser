//! Thin async Tauri adapter over `crates/mobile-core`.
//!
//! Hosts `AppFeedHost` (`FeedHost` backed by SQLite, `comfy_core::file_ops`, and
//! `ThumbScheduler`), manages `MobileServerController` + `Auth`, and delegates
//! `mobile-bench` to `mobile_core::server::run_bench`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use comfy_core::secrets::SecretStore;
pub use mobile_core::server::run_bench;
pub use mobile_core::{
    Auth, FeedHost, GlobalMobileState, MobileServerController, MobileServerSettings,
    MobileServerStatus, MobileState, SharedState,
};
use tauri::Manager;

struct AppFeedHost(tauri::AppHandle);

impl AppFeedHost {
    fn db(&self) -> tauri::State<'_, crate::db::DbState> {
        self.0.state::<crate::db::DbState>()
    }
}

impl FeedHost for AppFeedHost {
    fn folder_prompts(&self, folder: &str) -> HashMap<String, Option<String>> {
        self.db()
            .read(|db| db.get_folder_prompts(folder).map_err(|e| e.to_string()))
            .unwrap_or_default()
    }

    fn keep(&self, path: &str) -> Result<Option<String>, String> {
        let res = comfy_core::file_ops::move_to_keep(&self.db(), &[path.to_string()])?;
        if let Some(err) = res.failed.into_iter().next() {
            return Err(err.error);
        }
        Ok(res
            .moved
            .into_iter()
            .next()
            .map(|m| m.to)
            .filter(|t| !t.is_empty()))
    }

    fn trash(&self, path: &str) -> Result<Option<String>, String> {
        let res = comfy_core::file_ops::delete_to_trash(&self.db(), &[path.to_string()])?;
        if let Some(err) = res.failed.into_iter().next() {
            return Err(err.error);
        }
        // `delete_to_trash` leaves `to` empty when deleting permanently inside `_Trash`;
        // convert empty `to` to `None` so `UndoRecords` does not record a bogus undo target.
        Ok(res
            .moved
            .into_iter()
            .next()
            .map(|m| m.to)
            .filter(|t| !t.is_empty()))
    }

    fn undo(&self, original: &str, current: &str) -> Result<String, String> {
        comfy_core::file_ops::restore_moved(&self.db(), original, current)
    }

    fn read_metadata(&self, path: &Path) -> Result<comfy_core::types::ImageMetadata, String> {
        let path_str = path.to_string_lossy().to_string();
        if let Ok(Some(meta)) = self
            .db()
            .read(|db| db.get_metadata(&path_str).map_err(|e| e.to_string()))
        {
            return Ok(meta);
        }
        Ok(comfy_core::metadata::extract_metadata(&path_str)?.metadata)
    }

    fn thumbnail_file(&self, path: &str, size: u32) -> Result<PathBuf, String> {
        let sched = &self.0.state::<crate::thumbnails::ThumbState>().0;
        sched.request_file(
            path,
            size,
            comfy_core::thumbnails::ThumbPriority::Visible,
            None,
        )
    }
}

#[tauri::command]
pub async fn update_mobile_server(
    app: tauri::AppHandle,
    controller: tauri::State<'_, Arc<MobileServerController>>,
    auth: tauri::State<'_, Arc<Auth>>,
    settings: MobileServerSettings,
    recent_folders: Vec<String>,
) -> Result<MobileServerStatus, String> {
    log::info!(
        "update_mobile_server called: enabled={}, port={}, localOnly={}, authorized_folders={:?}",
        settings.enabled,
        settings.port,
        settings.local_only,
        settings.authorized_folders
    );
    {
        let mut gs = controller.state().lock().map_err(|e| e.to_string())?;
        if gs.host.is_none() {
            gs.host = Some(Arc::new(AppFeedHost(app)));
        }
    }
    controller
        .apply_settings(settings, recent_folders, Some(Arc::clone(auth.inner())))
        .await
}

#[tauri::command]
pub async fn get_mobile_server_status(
    controller: tauri::State<'_, Arc<MobileServerController>>,
) -> Result<MobileServerStatus, String> {
    let controller = Arc::clone(controller.inner());
    tokio::task::spawn_blocking(move || controller.status())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn get_local_ip() -> Option<String> {
    tokio::task::spawn_blocking(mobile_core::get_local_ip)
        .await
        .ok()
        .flatten()
}

/// Whether the mobile server asks for a password.
#[tauri::command]
pub async fn mobile_password_set(auth: tauri::State<'_, Arc<Auth>>) -> Result<bool, String> {
    let auth = Arc::clone(auth.inner());
    tokio::task::spawn_blocking(move || auth.is_set())
        .await
        .map_err(|e| e.to_string())
}

/// Set the mobile server's password; an empty one removes it. Applies to the running server at
/// once, and signs phones out when it changes.
#[tauri::command]
pub async fn set_mobile_password(
    app: tauri::AppHandle,
    auth: tauri::State<'_, Arc<Auth>>,
    password: String,
) -> Result<(), String> {
    let auth = Arc::clone(auth.inner());
    tokio::task::spawn_blocking(move || {
        let secrets = app.state::<Arc<SecretStore>>();
        auth.set_in_store(secrets.inner(), &password)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[tokio::test]
    async fn mobile_controller_propagates_bind_error_and_reports_clean_status() {
        let state: SharedState = Arc::new(Mutex::new(GlobalMobileState::new(
            MobileServerSettings {
                enabled: false,
                port: 0,
                local_only: true,
                authorized_folders: Vec::new(),
                nsfw_tags: Vec::new(),
            },
            MobileState {
                recent_folders: Vec::new(),
                authorized_folders: Vec::new(),
            },
            None,
        )));
        let controller = MobileServerController::new(state);

        // Occupy a localhost port so apply_settings fails deterministically.
        let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let busy_port = occupied.local_addr().unwrap().port();

        let err = controller
            .apply_settings(
                MobileServerSettings {
                    enabled: true,
                    port: busy_port,
                    local_only: true,
                    authorized_folders: Vec::new(),
                    nsfw_tags: Vec::new(),
                },
                Vec::new(),
                None,
            )
            .await
            .unwrap_err();
        assert!(!err.is_empty());

        let status = controller.status();
        assert!(!status.running);
        assert!(status.url.is_none());
        assert_eq!(status.last_error.as_deref(), Some(err.as_str()));
    }
}
