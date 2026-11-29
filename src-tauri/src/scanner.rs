//! Thin async Tauri adapter for directory scanning, watching, and search (`crates/comfy-core/src/scanner.rs`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::{Emitter, Manager};

use crate::db::DbState;
use comfy_core::scanner::{ScanEvent, ScannerHost};

#[allow(unused_imports)]
pub use comfy_core::paths::{check_under_root, resolve_even_if_missing};
#[allow(unused_imports)]
pub use comfy_core::scanner::{
    listing_checksum, open_root, validate_path, FilterOptions, FolderDelta, FolderWatcher,
    IndexProgress, ScanResult, SimilarityResult, WatcherState,
};
#[allow(unused_imports)]
pub use comfy_core::types::{ImageInfo, SortMethod};

/// Adapter accepting `&str` for callers such as tests and legacy helpers.
#[allow(dead_code)]
pub fn check_picked_file(path_str: &str) -> Result<PathBuf, String> {
    comfy_core::paths::check_picked_file(Path::new(path_str))
}

struct TauriScannerHost(tauri::AppHandle);

impl ScannerHost for TauriScannerHost {
    fn watcher_snapshot(&self, folder_str: &str) -> Option<(bool, SortMethod)> {
        let ws_state = self.0.state::<WatcherState>();
        let ws = ws_state.0.lock().ok()?;
        if ws.current_path.as_deref() != Some(folder_str) {
            return None;
        }
        Some((
            ws.current_recursive.unwrap_or(false),
            ws.current_sort.unwrap_or(SortMethod::NameAsc),
        ))
    }

    fn with_db(&self, f: &mut dyn FnMut(&DbState)) {
        let db_state = self.0.state::<DbState>();
        f(&db_state);
    }

    fn emit(&self, event: ScanEvent) {
        match event {
            ScanEvent::FolderUpdated(res) => {
                let _ = self.0.emit("folder-updated", res);
            }
            ScanEvent::FolderDelta(delta) => {
                let _ = self.0.emit("folder-delta", delta);
            }
            ScanEvent::IndexProgress(progress) => {
                let _ = self.0.emit("index-progress", progress);
            }
            ScanEvent::MetadataChunkUpdated => {
                let _ = self.0.emit("metadata-chunk-updated", ());
            }
        }
    }
}

#[tauri::command]
pub fn update_scan_focus(index: usize) {
    comfy_core::scanner::update_scan_focus(index);
}

#[tauri::command]
pub async fn scan_directory(
    app_handle: tauri::AppHandle,
    path: String,
    sort_method: Option<SortMethod>,
    recursive: Option<bool>,
    force_reindex: Option<bool>,
) -> Result<ScanResult, String> {
    let is_recursive = recursive.unwrap_or(false);
    let method = sort_method.unwrap_or(SortMethod::NameAsc);
    let is_forced = force_reindex.unwrap_or(false);
    let host = Arc::new(TauriScannerHost(app_handle.clone()));

    let prep_app = app_handle.clone();
    let prep_host = Arc::clone(&host);
    let (root_str, target_str) = tokio::task::spawn_blocking(move || {
        comfy_core::scanner::prepare_scan_directory(
            &prep_app.state::<WatcherState>(),
            prep_host,
            &path,
            method,
            is_recursive,
        )
    })
    .await
    .map_err(|e| e.to_string())??;

    let from_nas = match crate::nas_assist::list(&root_str, is_recursive).await {
        Some(Ok(listed)) => Some(listed),
        Some(Err(e)) => {
            log::warn!(
                "[nas] listing {} from the server failed ({}); walking the drive",
                root_str,
                e
            );
            None
        }
        None => None,
    };

    let depth = if is_recursive { 99 } else { 1 };
    let disk_entries = match from_nas {
        Some(listed) => listed,
        None => {
            let walk_root = root_str.clone();
            tokio::task::spawn_blocking(move || {
                comfy_core::scanner::walk_complete_images(&walk_root, depth).0
            })
            .await
            .map_err(|e| e.to_string())?
        }
    };

    tokio::task::spawn_blocking(move || {
        comfy_core::scanner::finalize_scan_directory(
            host,
            root_str,
            target_str,
            is_recursive,
            method,
            is_forced,
            disk_entries,
        )
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn scan_paths(
    app_handle: tauri::AppHandle,
    paths: Vec<String>,
    recursive: bool,
) -> Result<Vec<ImageInfo>, String> {
    tokio::task::spawn_blocking(move || {
        comfy_core::scanner::scan_paths_blocking(&app_handle.state::<DbState>(), paths, recursive)
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn get_filter_options(
    app_handle: tauri::AppHandle,
    folder: String,
) -> Result<FilterOptions, String> {
    tokio::task::spawn_blocking(move || {
        comfy_core::scanner::get_filter_options_impl(&app_handle.state::<DbState>(), &folder)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn search_advanced_images(
    app_handle: tauri::AppHandle,
    folder: String,
    query: String,
    model: String,
    sampler: String,
    sort_method: SortMethod,
    recursive: bool,
    auth_folders: Option<Vec<String>>,
) -> Result<Vec<ImageInfo>, String> {
    tokio::task::spawn_blocking(move || {
        comfy_core::scanner::search_advanced_images_impl(
            &app_handle.state::<DbState>(),
            &folder,
            &query,
            &model,
            &sampler,
            sort_method,
            recursive,
            auth_folders,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn search_similar_images(
    app_handle: tauri::AppHandle,
    auth_folders: Vec<String>,
    current_image_path: String,
    num_tags: usize,
    filter: prompt_engine::WildcardFilter,
    active_folder: Option<String>,
    exclude_syntax_tokens: Option<bool>,
) -> Result<SimilarityResult, String> {
    tokio::task::spawn_blocking(move || {
        comfy_core::scanner::search_similar_impl(
            &app_handle.state::<DbState>(),
            &auth_folders,
            &current_image_path,
            num_tags,
            active_folder.as_deref(),
            exclude_syntax_tokens.unwrap_or(false),
            |tags| {
                prompt_engine::workshop::filter::apply_filters(
                    tags,
                    &filter,
                    prompt_engine::workshop::filter::FilterContext::default(),
                )
            },
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_tag_suggestions(
    app_handle: tauri::AppHandle,
    folder: String,
    current_input: String,
    recursive: bool,
) -> Result<Vec<(String, usize)>, String> {
    let prefix = current_input.trim().to_lowercase();
    if prefix.is_empty() {
        return Ok(Vec::new());
    }
    tokio::task::spawn_blocking(move || {
        comfy_core::scanner::suggest_tags(
            &app_handle.state::<DbState>(),
            &folder,
            recursive,
            &prefix,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn search_images(
    app_handle: tauri::AppHandle,
    folder: String,
    query: String,
) -> Result<Vec<ImageInfo>, String> {
    tokio::task::spawn_blocking(move || {
        comfy_core::scanner::search_images_impl(&app_handle.state::<DbState>(), &folder, &query)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_batch_range(
    app_handle: tauri::AppHandle,
    paths: Vec<String>,
    current_index: usize,
) -> Result<(usize, usize), String> {
    tokio::task::spawn_blocking(move || {
        comfy_core::scanner::get_batch_range_impl(
            &app_handle.state::<DbState>(),
            &paths,
            current_index,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}
