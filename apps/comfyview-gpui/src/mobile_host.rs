//! Mobile feed `FeedHost` implementation and `MobileServerController` lifecycle helpers
//! bridged onto [`crate::tokio_bridge::AppTokioRuntime`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use comfy_core::db::DbState;
use comfy_core::file_ops;
use comfy_core::metadata;
use comfy_core::nas_assist;
use comfy_core::settings::{AppSettings, MobileServerSettings as CoreMobileServerSettings};
use comfy_core::thumbnails::{ThumbPriority, ThumbScheduler};
use comfy_core::types::ImageMetadata;
use mobile_core::{
    Auth, FeedHost, GlobalMobileState, MobileServerController, MobileServerSettings,
    MobileServerStatus, MobileState, SharedState,
};

use crate::tokio_bridge::AppTokioRuntime;

/// Desktop GPUI implementation of [`mobile_core::FeedHost`].
pub struct GpuiFeedHost {
    pub db: Arc<DbState>,
    pub thumbs: Arc<ThumbScheduler>,
}

impl FeedHost for GpuiFeedHost {
    fn folder_prompts(&self, folder: &str) -> HashMap<String, Option<String>> {
        self.db
            .read(|db| db.get_folder_prompts(folder).map_err(|e| e.to_string()))
            .unwrap_or_default()
    }

    fn keep(&self, path: &str) -> Result<Option<String>, String> {
        let res = file_ops::move_to_keep(&self.db, &[path.to_string()])?;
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
        let res = file_ops::delete_to_trash(&self.db, &[path.to_string()])?;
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

    fn undo(&self, original: &str, current: &str) -> Result<String, String> {
        file_ops::restore_moved(&self.db, original, current)
    }

    fn read_metadata(&self, path: &Path) -> Result<ImageMetadata, String> {
        let path_str = path.to_string_lossy().to_string();
        if let Ok(Some(meta)) = self
            .db
            .read(|db| db.get_metadata(&path_str).map_err(|e| e.to_string()))
        {
            return Ok(meta);
        }
        metadata::read_metadata_verified(path)
    }

    fn thumbnail_file(&self, path: &str, size: u32) -> Result<PathBuf, String> {
        // `mobile_core` invokes `thumbnail_file` inside `tokio::task::spawn_blocking`.
        // Running `handle.block_on` on a scoped OS thread avoids Tokio's nested-runtime panic.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let path_owned = path.to_string();
            let nas_res = std::thread::scope(|s| {
                s.spawn(move || handle.block_on(nas_assist::thumbnail(&path_owned, size)))
                    .join()
                    .ok()
                    .flatten()
            });
            if let Some(Ok(cached)) = nas_res {
                return Ok(cached);
            }
        }
        self.thumbs
            .request_file(path, size, ThumbPriority::Visible, None)
    }
}

/// Convert `comfy_core::settings::MobileServerSettings` (which includes `share_recent_folders`)
/// into `mobile_core::MobileServerSettings`.
pub fn to_mobile_core_settings(s: &CoreMobileServerSettings) -> MobileServerSettings {
    MobileServerSettings {
        enabled: s.enabled,
        port: s.port,
        local_only: s.local_only,
        authorized_folders: s.authorized_folders.clone(),
        nsfw_tags: s.nsfw_tags.clone(),
    }
}

/// Resolve recent folders exposed to the mobile feed when `share_recent_folders` is enabled.
pub fn effective_mobile_recents(snap: &AppSettings) -> Vec<String> {
    if snap.mobile_server.share_recent_folders.unwrap_or(true) {
        snap.session.recent_folders.clone()
    } else {
        Vec::new()
    }
}

/// Construct initial [`mobile_core::SharedState`] from current settings and [`FeedHost`].
pub fn build_shared_mobile_state(snap: &AppSettings, host: Arc<dyn FeedHost>) -> SharedState {
    let mob_settings = to_mobile_core_settings(&snap.mobile_server);
    let recent_folders = effective_mobile_recents(snap);
    Arc::new(Mutex::new(GlobalMobileState::new(
        mob_settings,
        MobileState {
            recent_folders,
            authorized_folders: snap.mobile_server.authorized_folders.clone(),
        },
        Some(host),
    )))
}

/// Register a LIFO shutdown hook on [`AppTokioRuntime`] so `MobileServerController::stop()` runs
/// cleanly before Tokio tears down.
pub fn register_mobile_shutdown_hook(
    tokio_rt: &AppTokioRuntime,
    controller: Arc<MobileServerController>,
) {
    tokio_rt.register_shutdown_hook(
        "mobile-server-controller",
        Box::new(move || {
            Box::pin(async move {
                let _ = controller.stop().await;
            })
        }),
    );
}

/// Apply mobile server settings asynchronously on [`AppTokioRuntime`], optionally pushing the
/// resulting [`MobileServerStatus`] to a GPUI foreground channel.
pub fn start_or_update_mobile_server(
    tokio_rt: &AppTokioRuntime,
    controller: Arc<MobileServerController>,
    settings: CoreMobileServerSettings,
    recent_folders: Vec<String>,
    auth: Arc<Auth>,
    status_tx: Option<async_channel::Sender<MobileServerStatus>>,
) -> anyhow::Result<tokio::task::JoinHandle<Result<MobileServerStatus, String>>> {
    let mob_settings = to_mobile_core_settings(&settings);
    let recents = if settings.share_recent_folders.unwrap_or(true) {
        recent_folders
    } else {
        Vec::new()
    };
    tokio_rt.spawn_on_tokio(async move {
        let res = controller
            .apply_settings(mob_settings, recents, Some(auth))
            .await;
        let status = match &res {
            Ok(st) => st.clone(),
            Err(_) => controller.status(),
        };
        if let Some(tx) = status_tx {
            let _ = tx.try_send(status);
        }
        res
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use comfy_core::db::DB;
    use comfy_core::thumbnails::{ThumbConfig, ThumbScheduler};
    use std::time::Duration;
    use tempfile::tempdir;

    #[test]
    fn mobile_host_settings_conversion_and_share_recent_toggle() {
        let mut app_settings = AppSettings::default();
        app_settings.session.recent_folders = vec!["C:/art/set1".to_string()];
        app_settings.mobile_server.enabled = true;
        app_settings.mobile_server.port = 5123;
        app_settings.mobile_server.local_only = false;
        app_settings.mobile_server.authorized_folders = vec!["C:/art".to_string()];
        app_settings.mobile_server.share_recent_folders = None;

        let mob = to_mobile_core_settings(&app_settings.mobile_server);
        assert!(mob.enabled);
        assert_eq!(mob.port, 5123);
        assert!(!mob.local_only);
        assert_eq!(mob.authorized_folders, vec!["C:/art".to_string()]);
        assert_eq!(
            effective_mobile_recents(&app_settings),
            vec!["C:/art/set1".to_string()]
        );

        app_settings.mobile_server.share_recent_folders = Some(false);
        assert!(effective_mobile_recents(&app_settings).is_empty());
    }

    #[test]
    fn mobile_host_keep_trash_undo_and_folder_prompts_roundtrip() {
        let dir = tempdir().unwrap();
        let folder = dir.path().join("gallery");
        std::fs::create_dir_all(&folder).unwrap();
        let img_path = folder.join("sample.png");
        let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([20, 40, 60, 255]));
        img.save(&img_path).unwrap();

        let db = Arc::new(DbState::with(
            DB::open(&dir.path().join("test.db")).unwrap(),
        ));
        let norm_img = comfy_core::normalize_path(&img_path.to_string_lossy());
        let norm_folder = comfy_core::normalize_folder_scope(&folder.to_string_lossy());

        let info = comfy_core::ImageInfo {
            path: norm_img.clone(),
            name: "sample.png".to_string(),
            mtime: 100,
            size: 64,
        };
        let meta = ImageMetadata {
            prompt: Some("1girl, blue_eyes".to_string()),
            ..Default::default()
        };
        db.write(|conn| {
            conn.insert_images_batch(vec![(&info, meta)])
                .map_err(|e| e.to_string())
        })
        .unwrap();

        let thumbs = Arc::new(ThumbScheduler::new(ThumbConfig {
            cache_dir: dir.path().join("thumb_cache"),
            max_cache_bytes: 8 * 1024 * 1024,
            max_concurrent_decodes: 2,
        }));
        let host = GpuiFeedHost {
            db: Arc::clone(&db),
            thumbs,
        };

        let prompts = host.folder_prompts(&norm_folder);
        assert_eq!(
            prompts.get(&norm_img).and_then(|v| v.as_deref()),
            Some("1girl, blue_eyes")
        );

        let kept = host.keep(&norm_img).unwrap().expect("kept path");
        assert!(Path::new(&kept).exists());
        assert!(!img_path.exists());

        let restored = host.undo(&norm_img, &kept).unwrap();
        assert!(Path::new(&restored).exists());

        let trashed = host.trash(&restored).unwrap().expect("trashed path");
        assert!(Path::new(&trashed).exists());
        // Calling trash inside `_Trash` deletes permanently and returns `None`.
        let deleted = host.trash(&trashed).unwrap();
        assert_eq!(deleted, None);
        assert!(!Path::new(&trashed).exists());
    }

    #[test]
    fn tokio_bridge_mobile_feed_controller_lifecycle() {
        let dir = tempdir().unwrap();
        let db = Arc::new(DbState::open(dir.path()).unwrap());
        let thumbs = Arc::new(ThumbScheduler::new(ThumbConfig {
            cache_dir: dir.path().join("thumbs"),
            max_cache_bytes: 8 * 1024 * 1024,
            max_concurrent_decodes: 2,
        }));
        let host: Arc<dyn FeedHost> = Arc::new(GpuiFeedHost { db, thumbs });

        let mut snap = AppSettings::default();
        snap.mobile_server.enabled = true;
        snap.mobile_server.port = 0; // Ephemeral port for isolated test
        snap.mobile_server.local_only = true;
        snap.mobile_server.authorized_folders = vec![comfy_core::normalize_folder_scope(
            &dir.path().to_string_lossy(),
        )];

        let shared = build_shared_mobile_state(&snap, host);
        let controller = Arc::new(MobileServerController::new(shared));
        let auth = Arc::new(Auth::new(None));

        let mut rt = AppTokioRuntime::new().expect("tokio runtime");
        register_mobile_shutdown_hook(&rt, Arc::clone(&controller));

        let (tx, rx) = rt.bridge_stream::<MobileServerStatus>(4);
        let join = start_or_update_mobile_server(
            &rt,
            Arc::clone(&controller),
            snap.mobile_server.clone(),
            vec![],
            auth,
            Some(tx),
        )
        .expect("spawn mobile server");

        let status = rt
            .runtime_handle()
            .unwrap()
            .block_on(join)
            .expect("join")
            .expect("apply_settings");
        assert!(status.running);
        assert!(status.bound_port.is_some());
        assert!(status.url.is_some());
        assert!(rx.try_recv().is_ok());

        rt.shutdown(Duration::from_secs(2));
        assert!(!controller.status().running);
    }
}
