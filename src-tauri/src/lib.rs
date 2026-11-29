pub mod scanner;
pub mod metadata;
mod file_ops;
mod folder_index;
pub mod db;
mod thumbnails;
pub mod wildcard;
mod crop;
mod mobile_server;
mod nas_client;
mod nas_assist;
mod folder_browser;
mod nsfw;
mod clipboard;
mod convert;
mod shrink;
mod v3gen;
mod compare;
mod settings_cmd;
#[cfg(test)]
mod benchmarks;

use std::sync::{Arc, Mutex};
use tauri::Manager;

#[tauri::command]
async fn greet(name: String) -> String {
    format!("Hello, {}! You've been greeted from Rust!", name)
}

#[tauri::command]
async fn get_logs(app: tauri::AppHandle) -> Result<String, String> {
    let dir = app.state::<settings_cmd::AppDataDir>().0.clone();
    tokio::task::spawn_blocking(move || comfy_core::logging::read_logs(&dir, 100))
        .await
        .map_err(|e| e.to_string())?
}

/// The mobile server alone, over one folder — see `src/bin/mobile-bench.rs`.
pub fn run_mobile_bench(folder: String, port: u16, html: Option<std::path::PathBuf>) {
    mobile_server::run_bench(folder, port, html)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mobile_shared_state: mobile_server::SharedState =
        Arc::new(Mutex::new(mobile_server::GlobalMobileState::new(
            mobile_server::MobileServerSettings {
                enabled: false,
                port: 4882,
                local_only: true,
                authorized_folders: Vec::new(),
                nsfw_tags: nsfw::default_nsfw_tags(),
            },
            mobile_server::MobileState {
                recent_folders: Vec::new(),
                authorized_folders: Vec::new(),
            },
            None,
        )));
    let mobile_controller = Arc::new(mobile_server::MobileServerController::new(
        mobile_shared_state,
    ));

    tauri::Builder::default()
        .manage(scanner::WatcherState(Mutex::new(scanner::FolderWatcher {
            watcher: None,
            current_path: None,
            current_recursive: None,
            current_sort: None,
        })))
        .manage(db::DbState::new())
        .manage(mobile_controller)
        .manage(thumbnails::ThumbState(Arc::clone(
            comfy_core::thumbnails::shared_scheduler(),
        )))
        .manage(compare::CompareCacheState(Arc::new(
            comfy_core::compare::CompareCache::new(),
        )))
        .setup(|app| {
            let app_handle = app.handle();
            let app_data_dir = app_handle.path().app_data_dir().map_err(|e| e.to_string())?;
            if !app_data_dir.exists() {
                std::fs::create_dir_all(&app_data_dir).map_err(|e| e.to_string())?;
            }

            if let Err(e) = comfy_core::logging::init_logging(&app_data_dir) {
                eprintln!("Failed to initialize logging: {}", e);
            }
            log::info!("Starting ComfyView application...");

            app.manage(settings_cmd::AppDataDir(app_data_dir.clone()));

            let secrets = Arc::new(comfy_core::secrets::SecretStore::os());
            let mut resource_dirs = Vec::new();
            if let Ok(cwd) = std::env::current_dir() {
                resource_dirs.push(cwd);
            }
            if let Ok(res_dir) = app_handle.path().resource_dir() {
                resource_dirs.push(res_dir);
            }
            if let Ok(exe) = std::env::current_exe() {
                if let Some(parent) = exe.parent() {
                    resource_dirs.push(parent.to_path_buf());
                }
            }
            let res_refs: Vec<&std::path::Path> =
                resource_dirs.iter().map(|p| p.as_path()).collect();
            let settings_store = Arc::new(
                comfy_core::settings::SettingsStore::load_or_init(
                    &app_data_dir,
                    &res_refs,
                    &secrets,
                )
                .map_err(|e| e.to_string())?,
            );
            nas_client::init_stores(settings_store.clone(), secrets.clone());

            let mobile_auth = Arc::new(match mobile_server::Auth::from_secret_store(&secrets) {
                Ok(auth) => auth,
                Err(e) => {
                    log::warn!(
                        "Failed to load mobile auth from keychain ({}); using ephemeral session secret",
                        e
                    );
                    mobile_server::Auth::new(secrets.get_mobile_password().ok().flatten())
                }
            });

            app.manage(mobile_auth);
            app.manage(secrets);
            app.manage(settings_store);
            app.manage(v3gen::AiComposerState::new(app_data_dir.clone()));

            let db_path = app_data_dir.join(comfy_core::db::DB_FILE_NAME);
            let database = db::DB::open(&db_path).map_err(|e| e.to_string())?;
            let db_state = app.state::<db::DbState>();
            db_state.install(database);

            Ok(())
        })
        // Originals of NAS folders, fetched from the server rather than through the network drive.
        .register_asynchronous_uri_scheme_protocol("nasimg", |_ctx, request, responder| {
            let path = request.uri().path().to_string();
            tauri::async_runtime::spawn(async move {
                responder.respond(nas_assist::serve_original(&path).await);
            });
        })
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_store::Builder::default().build())
        .invoke_handler(tauri::generate_handler![
            greet,
            get_logs,
            scanner::scan_directory,
            scanner::scan_paths,
            scanner::update_scan_focus,
            scanner::get_batch_range,
            scanner::search_images,
            scanner::search_advanced_images,
            scanner::search_similar_images,
            scanner::get_tag_suggestions,
            scanner::get_filter_options,
            db::get_db_status,
            db::clear_database,
            db::get_all_prompts,
            db::get_prompts_by_paths,
            db::get_folder_prompts_map,
            db::get_prompts_map_by_paths,
            db::get_batch_keys,
            metadata::get_metadata,
            metadata::set_graph_metadata_fallback,
            compare::get_workflow_summary,
            compare::pair_images_by_prompt,
            file_ops::delete_to_trash,
            file_ops::move_to_keep,
            file_ops::move_files_to_folder,
            folder_index::index_folder,
            file_ops::undo_move,
            file_ops::auto_classify,
            file_ops::preview_auto_classify,
            file_ops::classify_nsfw,
            clipboard::copy_image_to_clipboard,
            thumbnails::get_thumbnail,
            thumbnails::get_image_dimensions,
            wildcard::generate_wildcards,
            wildcard::expand_wildcards,
            wildcard::compare_tags,
            wildcard::get_tag_counts,
            wildcard::read_filter_file,
            wildcard::write_filter_file,
            wildcard::tag_dict_status,
            wildcard::tag_dict_download,
            wildcard::tag_dict_classify,
            wildcard::tag_rule_catalog,
            wildcard::save_to_file,
            wildcard::pipeline_save_file,
            wildcard::classify_prompts_command,
            wildcard::classify_nsfw_lines,
            wildcard::classify_registers_command,
            wildcard::recombine_lexicon_catalog,
            wildcard::recombine_decompose,
            wildcard::recombine_conflict_rules,
            wildcard::recombine_run,
            wildcard::recombine_detect_injections,
            wildcard::recombine_workflow_injections,
            wildcard::recombine_export_rules,
            wildcard::recombine_benchmark_build,
            wildcard::run_workshop_batch,
            wildcard::compute_reach,
            crop::process_batch_crop,
            mobile_server::update_mobile_server,
            mobile_server::get_mobile_server_status,
            mobile_server::get_local_ip,
            mobile_server::mobile_password_set,
            mobile_server::set_mobile_password,
            nas_client::nas_load_config,
            nas_client::nas_save_config,
            nas_client::nas_roots,
            nas_client::nas_subfolders,
            nas_client::nas_move,
            folder_browser::folder_tree,
            convert::convert_to_webp,
            convert::convert_to_png,
            shrink::shrink_metadata,
            v3gen::v3_produce,
            v3gen::v3_retrain_status,
            v3gen::v3_mark_sorted_folder,
            v3gen::v3_retrain_run,
            v3gen::v3_retrain_rollback,
            v3gen::v3_comfy_status,
            v3gen::v3_comfy_send,
            v3gen::v3_cancel,
            v3gen::v3_unload_vram,
            v3gen::v3_ml_status,
            v3gen::v3_monitor_snapshot,
            settings_cmd::get_settings,
            settings_cmd::update_settings,
            settings_cmd::patch_settings,
            settings_cmd::migrate_frontend_settings
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
