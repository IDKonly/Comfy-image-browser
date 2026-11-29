mod scanner;
mod metadata;
mod file_ops;
mod folder_index;
mod db;
mod thumbnails;
mod wildcard;
mod twitter;
mod crop;
mod mobile_server;
mod mobile_auth;
mod preference_lab;
mod nas_client;
mod nas_assist;
mod folder_browser;
mod secrets;
mod nsfw;
mod clipboard;
mod convert;
mod shrink;
mod v3gen;
mod compare;
#[cfg(test)]
mod benchmarks;

use std::sync::{Arc, Mutex};
use tauri::Manager;

/// Past this size the log is set aside (as `app.log.1`) when the app starts, rather than growing
/// for good — it was never trimmed, and at debug level it reached tens of MB.
const LOG_ROTATE_BYTES: u64 = 10 * 1024 * 1024;

fn setup_logging() -> Result<(), fern::InitError> {
    let log = std::path::Path::new("app.log");
    if std::fs::metadata(log).map(|m| m.len() > LOG_ROTATE_BYTES).unwrap_or(false) {
        let _ = std::fs::rename(log, "app.log.1");
    }
    fern::Dispatch::new()
        .format(|out, message, record| {
            out.finish(format_args!(
                "{}[{}][{}] {}",
                chrono::Local::now().format("[%Y-%m-%d][%H:%M:%S]"),
                record.target(),
                record.level(),
                message
            ))
        })
        .level(log::LevelFilter::Debug)
        .chain(std::io::stdout())
        .chain(fern::log_file("app.log")?)
        .apply()?;
    Ok(())
}

#[tauri::command]
fn greet(name: &str) -> String {
    format!("Hello, {}! You've been greeted from Rust!", name)
}

#[tauri::command]
fn get_logs() -> Result<String, String> {
    let path = std::path::Path::new("app.log");
    if !path.exists() {
        return Ok("No log file found.".to_string());
    }
    // Only the end of the file: the debug panel asks every 2s, and reading the whole log each
    // time allocated its full size (tens of MB) just to keep the last 100 lines.
    use std::io::{Read, Seek, SeekFrom};
    const TAIL_BYTES: u64 = 64 * 1024;
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES))).map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(TAIL_BYTES.min(len) as usize);
    file.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    let content = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = content.lines().collect();
    if len > TAIL_BYTES && !lines.is_empty() {
        lines.remove(0); // the read began mid-line
    }
    let start = lines.len().saturating_sub(100);
    Ok(lines[start..].join("\n"))
}

/// The keep/drop study's local page. See the `preference-lab` binary.
pub fn run_preference_lab() {
    preference_lab::run()
}

/// The mobile server alone, over one folder — see `src/bin/mobile-bench.rs`.
pub fn run_mobile_bench(folder: String, port: u16, html: Option<std::path::PathBuf>) {
    mobile_server::run_bench(folder, port, html)
}

// The preference lab's subcommands (index, export, recombine, ...): see lab_cli.rs.
mod lab_cli;
pub use lab_cli::*;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = setup_logging();
    log::info!("Starting ComfyView application...");

    let mobile_shared_state: mobile_server::SharedState = Arc::new(Mutex::new(mobile_server::GlobalMobileState {
        settings: mobile_server::MobileServerSettings {
            enabled: false,
            port: 4882,
            local_only: true,
            authorized_folders: Vec::new(),
            nsfw_tags: nsfw::default_nsfw_tags(),
        },
        state: mobile_server::MobileState {
            recent_folders: Vec::new(),
            authorized_folders: Vec::new(),
        },
        handle: None,
        host: None,
        feed_tx: tokio::sync::broadcast::channel(256).0,
        feed_watchers: std::collections::HashMap::new(),
    }));

    tauri::Builder::default()
        .manage(scanner::WatcherState(Mutex::new(scanner::FolderWatcher {
            watcher: None,
            current_path: None,
            current_recursive: None,
            current_sort: None,
        })))
        .manage(db::DbState::new())
        .manage(mobile_shared_state)
        .setup(|app| {
            let app_handle = app.handle();
            let mut db_path = app_handle.path().app_data_dir().map_err(|e| e.to_string())?;
            if !db_path.exists() {
                std::fs::create_dir_all(&db_path).map_err(|e| e.to_string())?;
            }
            db_path.push(".image_manager_v2.db");
            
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
            wildcard::tagdict::tag_dict_status,
            wildcard::tagdict::tag_dict_download,
            wildcard::tagdict::tag_dict_classify,
            wildcard::tagdict::tag_rule_catalog,
            wildcard::save_to_file,
            wildcard::pipeline_save_file,
            wildcard::classify_prompts_command,
            wildcard::classify_nsfw_lines,
            wildcard::classify_registers_command,
            wildcard::generate_prompts,
            wildcard::bundles::generate_bundle_prompts,
            wildcard::recombine::commands::recombine_lexicon_catalog,
            wildcard::recombine::commands::recombine_decompose,
            wildcard::recombine::commands::recombine_conflict_rules,
            wildcard::recombine::commands::recombine_run,
            wildcard::recombine::commands::recombine_detect_injections,
            wildcard::recombine::commands::recombine_workflow_injections,
            wildcard::recombine::commands::recombine_export_rules,
            wildcard::recombine::commands::recombine_benchmark_build,
            twitter::twitter_upload,
            secrets::save_twitter_secrets,
            secrets::load_twitter_secrets,
            secrets::has_twitter_secrets,
            secrets::delete_twitter_secrets,
            crop::process_batch_crop,
            mobile_server::update_mobile_server,
            mobile_server::get_local_ip,
            mobile_auth::mobile_password_set,
            mobile_auth::set_mobile_password,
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
            v3gen::v3_comfy_send
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
