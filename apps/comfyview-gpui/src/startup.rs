//! Shared core service initialization, app-data path resolution, legacy migration helpers,
//! and positional folder launch / scanner wiring for `apps/comfyview-gpui`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use comfy_core::compare::CompareCache;
use comfy_core::db::DbState;
use comfy_core::logging;
use comfy_core::metadata;
use comfy_core::nas_client;
use comfy_core::paths::{normalize_folder_scope, normalize_path};
use comfy_core::scanner::{
    scan_directory_impl, DirectScannerHost, ScanEvent, ScanEventSink, ScanResult, WatcherState,
};
use comfy_core::secrets::SecretStore;
use comfy_core::settings::{AppSettings, SettingsStore};
use comfy_core::thumbnails::{shared_scheduler, ThumbScheduler};
use comfy_core::types::SortMethod;
use mobile_core::{Auth, FeedHost, MobileServerController};

use crate::mobile_host::{build_shared_mobile_state, GpuiFeedHost};
use crate::tokio_bridge::AppTokioRuntime;

pub const APP_IDENTIFIER: &str = "com.kill9.comfyview";

/// Resolve read-only bundled resource directories strictly relative to the executable directory
/// (`<exe_dir>`, `<exe_dir>/resources`), never `std::env::current_dir()`.
pub fn resource_dirs_for_exe(exe_dir: Option<&Path>) -> Vec<PathBuf> {
    match exe_dir {
        Some(parent) => vec![parent.to_path_buf(), parent.join("resources")],
        None => Vec::new(),
    }
}

/// Resolve the application data directory, honoring `COMFYVIEW_APP_DATA_DIR` first and
/// falling back to the OS data directory (`%APPDATA%\com.kill9.comfyview` on Windows).
pub fn resolve_app_data_dir() -> PathBuf {
    if let Some(raw) = std::env::var_os("COMFYVIEW_APP_DATA_DIR") {
        let trimmed = raw.to_string_lossy().trim().to_string();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    dirs::data_dir()
        .or_else(dirs::config_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join(APP_IDENTIFIER)
}

/// Parse stored viewer `sortMethod` string into [`comfy_core::types::SortMethod`].
pub fn parse_sort_method(raw: &str) -> SortMethod {
    match raw {
        "Newest" => SortMethod::Newest,
        "Oldest" => SortMethod::Oldest,
        "NameDesc" => SortMethod::NameDesc,
        _ => SortMethod::NameAsc,
    }
}

/// Result of resolving an optional positional folder/file launch argument against `SettingsStore`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PositionalLaunchOutcome {
    Ready {
        folder: String,
        selected_file: Option<String>,
        recursive: bool,
        graph_metadata_fallback: bool,
        sort_method: SortMethod,
    },
    Missing {
        raw: String,
        normalized: String,
    },
}

/// Shared Rust domain services owned by `apps/comfyview-gpui` (GUI and headless CLI).
pub struct CoreServices {
    pub app_data_dir: PathBuf,
    pub secrets: Arc<SecretStore>,
    pub settings: Arc<SettingsStore>,
    pub db: Arc<DbState>,
    pub watcher: Arc<WatcherState>,
    pub thumbs: Arc<ThumbScheduler>,
    pub compare_cache: Arc<CompareCache>,
    pub mobile_auth: Arc<Auth>,
    pub mobile_controller: Arc<MobileServerController>,
}

/// Alias matching design blueprints referencing `CoreRuntime`.
pub type CoreRuntime = CoreServices;

impl CoreServices {
    /// Initialize all backend services in the resolved [`resolve_app_data_dir`] directory.
    pub fn init(init_log: bool) -> Result<Self, String> {
        Self::init_in_dir(resolve_app_data_dir(), init_log)
    }

    /// Initialize all backend services in a caller-specified `app_data_dir` (ideal for tests).
    pub fn init_in_dir(app_data_dir: PathBuf, init_log: bool) -> Result<Self, String> {
        Self::init_in_dir_with_secrets(app_data_dir, init_log, SecretStore::os())
    }

    /// Initialize all backend services in `app_data_dir` using an explicit [`SecretStore`] backend.
    pub fn init_in_dir_with_secrets(
        app_data_dir: PathBuf,
        init_log: bool,
        secrets: SecretStore,
    ) -> Result<Self, String> {
        std::fs::create_dir_all(&app_data_dir).map_err(|e| e.to_string())?;

        if init_log {
            if let Err(e) = logging::init_logging(&app_data_dir) {
                eprintln!(
                    "Failed to initialize logging in {}: {e}",
                    app_data_dir.display()
                );
            }
        }

        let secrets = Arc::new(secrets);
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        let resource_dirs = resource_dirs_for_exe(exe_dir.as_deref());
        let res_refs: Vec<&Path> = resource_dirs.iter().map(|p| p.as_path()).collect();
        let settings = Arc::new(SettingsStore::load_or_init(
            &app_data_dir,
            &res_refs,
            &secrets,
        )?);
        nas_client::init_stores(Arc::clone(&settings), Arc::clone(&secrets));

        let snap = settings.get();
        metadata::set_graph_metadata_fallback(snap.viewer.graph_metadata_fallback);

        let db = Arc::new(DbState::open(&app_data_dir)?);
        let watcher = Arc::new(WatcherState::default());
        let thumbs = Arc::clone(shared_scheduler());
        let compare_cache = Arc::new(CompareCache::new());

        let mobile_auth = Arc::new(match Auth::from_secret_store(&secrets) {
            Ok(auth) => auth,
            Err(e) => {
                log::warn!("Mobile auth load failed ({e}); using ephemeral secret");
                Auth::new(secrets.get_mobile_password().ok().flatten())
            }
        });

        let host: Arc<dyn FeedHost> = Arc::new(GpuiFeedHost {
            db: Arc::clone(&db),
            thumbs: Arc::clone(&thumbs),
        });
        let shared = build_shared_mobile_state(&snap, host);
        let mobile_controller = Arc::new(MobileServerController::new(shared));

        Ok(Self {
            app_data_dir,
            secrets,
            settings,
            db,
            watcher,
            thumbs,
            compare_cache,
            mobile_auth,
            mobile_controller,
        })
    }

    /// Run 1-time idempotent migration of legacy frontend `localStorage` state into `settings.json`.
    pub fn migrate_frontend_state(
        &self,
        payload: serde_json::Value,
    ) -> Result<AppSettings, String> {
        self.settings.migrate_frontend_state(payload)
    }

    /// Build a [`DirectScannerHost`] bound to this runtime's [`WatcherState`] and [`DbState`].
    pub fn make_scanner_host(&self, sink: Option<ScanEventSink>) -> Arc<DirectScannerHost> {
        Arc::new(DirectScannerHost {
            watcher: Arc::clone(&self.watcher),
            db: Arc::clone(&self.db),
            sink,
        })
    }

    /// Resolve a positional CLI folder/file argument without panicking on missing paths.
    ///
    /// When the path exists, normalizes it to forward slashes, updates `session.folder_path`
    /// and `session.recent_folders` (deduplicated case-insensitively, capped at 5), applies
    /// `viewer.graph_metadata_fallback`, and returns [`PositionalLaunchOutcome::Ready`].
    pub fn prepare_positional_launch(&self, raw_path: &Path) -> PositionalLaunchOutcome {
        let raw_str = raw_path.to_string_lossy().to_string();
        let norm_raw = normalize_path(&raw_str);
        if !raw_path.exists() {
            return PositionalLaunchOutcome::Missing {
                raw: raw_str,
                normalized: norm_raw,
            };
        }

        let (folder_path, selected_file) = if raw_path.is_file() {
            let parent = raw_path
                .parent()
                .map(|p| normalize_folder_scope(&p.to_string_lossy()))
                .unwrap_or_else(|| normalize_folder_scope(&norm_raw));
            (parent, Some(norm_raw))
        } else {
            (normalize_folder_scope(&raw_str), None)
        };

        let mut next = self.settings.get();
        next.session.folder_path = Some(folder_path.clone());
        let key = folder_path.to_ascii_lowercase();
        next.session
            .recent_folders
            .retain(|existing| existing.to_ascii_lowercase() != key);
        next.session.recent_folders.insert(0, folder_path.clone());
        next.session
            .recent_folders
            .truncate(crate::app_state::MAX_RECENT_FOLDERS);

        if let Err(e) = self.settings.update(next.clone()) {
            log::warn!("Failed to persist positional folder to settings.json: {e}");
        }

        metadata::set_graph_metadata_fallback(next.viewer.graph_metadata_fallback);

        PositionalLaunchOutcome::Ready {
            folder: folder_path,
            selected_file,
            recursive: next.viewer.recursive,
            graph_metadata_fallback: next.viewer.graph_metadata_fallback,
            sort_method: parse_sort_method(&next.viewer.sort_method),
        }
    }

    /// Restore the last saved `session.folder_path` (if present on disk) without modifying `recent_folders`.
    pub fn restore_session_launch(&self) -> Option<PositionalLaunchOutcome> {
        let snap = self.settings.get();
        let folder = snap.session.folder_path.as_ref()?.clone();
        if folder.trim().is_empty() || !Path::new(&folder).exists() {
            return None;
        }
        metadata::set_graph_metadata_fallback(snap.viewer.graph_metadata_fallback);
        Some(PositionalLaunchOutcome::Ready {
            folder: normalize_folder_scope(&folder),
            selected_file: None,
            recursive: snap.viewer.recursive,
            graph_metadata_fallback: snap.viewer.graph_metadata_fallback,
            sort_method: parse_sort_method(&snap.viewer.sort_method),
        })
    }

    /// Run [`comfy_core::scanner::scan_directory_impl`] directly with a [`DirectScannerHost`].
    pub async fn scan_folder_with_host(
        &self,
        host: Arc<DirectScannerHost>,
        folder: String,
        sort_method: Option<SortMethod>,
        recursive: Option<bool>,
        force_reindex: Option<bool>,
    ) -> Result<ScanResult, String> {
        scan_directory_impl(
            Arc::clone(&self.watcher),
            host,
            folder,
            sort_method,
            recursive,
            force_reindex,
        )
        .await
    }

    /// Spawn a directory scan onto [`AppTokioRuntime`], streaming [`ScanEvent`] updates over `scan_tx`.
    pub fn spawn_initial_scan(
        &self,
        tokio_rt: &AppTokioRuntime,
        folder: String,
        scan_tx: async_channel::Sender<ScanEvent>,
    ) -> Result<tokio::task::JoinHandle<Result<ScanResult, String>>, String> {
        let snap = self.settings.get();
        metadata::set_graph_metadata_fallback(snap.viewer.graph_metadata_fallback);
        let sort_method = parse_sort_method(&snap.viewer.sort_method);
        let recursive = snap.viewer.recursive;

        let host = self.make_scanner_host(Some(Arc::new(move |ev| {
            let _ = scan_tx.try_send(ev);
        })));
        let watcher = Arc::clone(&self.watcher);
        tokio_rt
            .spawn_on_tokio(async move {
                scan_directory_impl(
                    watcher,
                    host,
                    folder,
                    Some(sort_method),
                    Some(recursive),
                    Some(false),
                )
                .await
            })
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tempfile::tempdir;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn startup_resolve_app_data_dir_honors_env_override() {
        let _guard = ENV_LOCK.lock().unwrap();
        let prev = std::env::var_os("COMFYVIEW_APP_DATA_DIR");
        let dir = tempdir().unwrap();
        let expected = dir.path().join("custom_appdata");
        std::env::set_var("COMFYVIEW_APP_DATA_DIR", &expected);
        let resolved = resolve_app_data_dir();
        assert_eq!(resolved, expected);

        match prev {
            Some(v) => std::env::set_var("COMFYVIEW_APP_DATA_DIR", v),
            None => std::env::remove_var("COMFYVIEW_APP_DATA_DIR"),
        }
    }

    #[test]
    fn startup_positional_launch_updates_recent_folders_and_handles_missing() {
        let app_dir = tempdir().unwrap();
        let svc = CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap();
        assert!(app_dir.path().join("settings.json").exists());
        assert!(app_dir.path().join(comfy_core::db::DB_FILE_NAME).exists());

        // Missing path must not panic and must not pollute settings.json
        let missing = app_dir.path().join("does_not_exist");
        assert!(matches!(
            svc.prepare_positional_launch(&missing),
            PositionalLaunchOutcome::Missing { .. }
        ));
        assert!(svc.settings.get().session.folder_path.is_none());

        // Create 12 folders with Unicode name and verify cap-10 deduplication + forward slashes
        let lib_root = tempdir().unwrap();
        let total_folders = crate::app_state::MAX_RECENT_FOLDERS + 2;
        for i in 0..total_folders {
            let sub = lib_root.path().join(format!("한글_set_{i}"));
            std::fs::create_dir_all(&sub).unwrap();
            let outcome = svc.prepare_positional_launch(&sub);
            assert!(matches!(outcome, PositionalLaunchOutcome::Ready { .. }));
        }
        let snap = svc.settings.get();
        assert_eq!(
            snap.session.recent_folders.len(),
            crate::app_state::MAX_RECENT_FOLDERS
        );
        assert!(
            snap.session.recent_folders[0].ends_with(&format!("한글_set_{}", total_folders - 1))
        );
        assert!(!snap.session.recent_folders[0].contains('\\'));
    }

    #[test]
    fn startup_positional_scan_populates_db_and_respects_recursive_setting() {
        let app_dir = tempdir().unwrap();
        let lib_dir = tempdir().unwrap();
        let nested = lib_dir.path().join("nested");
        std::fs::create_dir_all(&nested).unwrap();

        let top_img = lib_dir.path().join("top.png");
        let nested_img = nested.join("sub.png");
        image::RgbaImage::from_pixel(16, 16, image::Rgba([10, 20, 30, 255]))
            .save(&top_img)
            .unwrap();
        image::RgbaImage::from_pixel(16, 16, image::Rgba([40, 50, 60, 255]))
            .save(&nested_img)
            .unwrap();

        let svc = CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap();
        svc.settings
            .patch(serde_json::json!({ "viewer": { "recursive": true } }))
            .unwrap();

        let rt = AppTokioRuntime::new().unwrap();
        let (tx, _rx) = rt.bridge_stream::<ScanEvent>(32);
        let outcome = svc.prepare_positional_launch(lib_dir.path());
        let PositionalLaunchOutcome::Ready {
            folder, recursive, ..
        } = outcome
        else {
            panic!("expected Ready");
        };
        assert!(recursive);

        let join = svc.spawn_initial_scan(&rt, folder, tx).unwrap();
        let scan_res = rt
            .runtime_handle()
            .unwrap()
            .block_on(join)
            .unwrap()
            .unwrap();
        assert_eq!(scan_res.images.len(), 2);
    }

    #[test]
    fn startup_resource_dirs_anchor_strictly_to_exe_dir() {
        let exe_dir = tempdir().unwrap();
        let dirs = resource_dirs_for_exe(Some(exe_dir.path()));
        assert_eq!(
            dirs,
            vec![
                exe_dir.path().to_path_buf(),
                exe_dir.path().join("resources")
            ]
        );
        assert!(resource_dirs_for_exe(None).is_empty());
    }
}
