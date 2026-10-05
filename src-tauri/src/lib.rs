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
mod preference_lab;
mod nas_client;
mod nas_assist;
mod folder_browser;
mod secrets;
mod nsfw;
mod clipboard;
mod convert;
mod shrink;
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

/// Every picture's prompt as the preference lab reads it — the workflow's block and artist tags
/// set aside, the character block marked — one JSON line per picture, for the conflict screen's
/// stage 0 (`library_conflicts.py`), which reads what the pictures show against this.
pub fn export_library_requests(db_path: &std::path::Path, dict_path: &std::path::Path, out: &std::path::Path) -> Result<usize, String> {
    use std::io::Write;
    use wildcard::recombine::preference;
    let dict = std::fs::read_to_string(dict_path).ok().map(|csv| wildcard::tagdict::TagDict::parse(&csv));
    let (read, _) = preference::read_history(&db_path.to_string_lossy(), &["ComfyUI/output".to_string()], &[], dict.as_ref())?;
    let mut f = std::io::BufWriter::new(std::fs::File::create(out).map_err(|e| e.to_string())?);
    for o in &read {
        let line = serde_json::json!({
            "file": o.file, "tags": o.tags, "written": o.written, "character": o.character, "style": o.style,
            "loras": o.loras, "model": o.model, "day": o.day,
        });
        writeln!(f, "{line}").map_err(|e| e.to_string())?;
    }
    Ok(read.len())
}

/// The conflict rules applied to prompts outside the app, for a screen that has to render what
/// the rules would have made of a prompt. Reads JSON lines `{"id", "text"}` and writes
/// `{"id", "dropped", "rules"}` per line: the tags the rules took out, as written, and which rules
/// did it. `only` restricts the run to those rule ids; otherwise every rule that ships on runs.
pub fn resolve_lines(input: &std::path::Path, out: &std::path::Path, only: Option<&[String]>) -> Result<usize, String> {
    use std::collections::HashSet;
    use std::io::{BufRead, Write};
    use wildcard::recombine::{conflicts, decompose};
    let disabled: HashSet<String> = match only {
        Some(keep) => conflicts::catalog().iter().map(|r| r.id.to_string()).filter(|id| !keep.contains(id)).collect(),
        None => HashSet::new(),
    };
    let empty = HashSet::new();
    let options = conflicts::ResolveOptions { disabled: &disabled, enabled_extra: &empty, pinned: &empty, ..Default::default() };
    let reader = std::io::BufReader::new(std::fs::File::open(input).map_err(|e| e.to_string())?);
    let mut f = std::io::BufWriter::new(std::fs::File::create(out).map_err(|e| e.to_string())?);
    let mut n = 0;
    for line in reader.lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
        let text = v["text"].as_str().unwrap_or_default();
        let d = decompose::decompose_line(text, None);
        let tags: Vec<_> = d.placed().cloned().collect();
        let (_, edits) = conflicts::resolve(tags, &options);
        let row = serde_json::json!({
            "id": v["id"],
            "dropped": edits.iter().filter(|e| e.op == "drop").map(|e| e.tag.clone()).collect::<Vec<_>>(),
            "rules": edits.iter().map(|e| e.rule_id).collect::<Vec<_>>(),
        });
        writeln!(f, "{row}").map_err(|e| e.to_string())?;
        n += 1;
    }
    Ok(n)
}

/// The lexicon's reading of tags outside the app, for a screen that needs to know which tags set
/// the frame and which body part each of the others is about. Reads one tag per line and writes
/// `{"tag", "component", "region", "role", "source"}` per line.
pub fn classify_tags(input: &std::path::Path, dict_path: &std::path::Path, out: &std::path::Path) -> Result<usize, String> {
    use std::io::{BufRead, Write};
    use wildcard::recombine::lexicon;
    let dict = std::fs::read_to_string(dict_path).ok().map(|csv| wildcard::tagdict::TagDict::parse(&csv));
    let reader = std::io::BufReader::new(std::fs::File::open(input).map_err(|e| e.to_string())?);
    let mut f = std::io::BufWriter::new(std::fs::File::create(out).map_err(|e| e.to_string())?);
    let mut n = 0;
    for line in reader.lines() {
        let line = line.map_err(|e| e.to_string())?;
        let tag = wildcard::tagdict::normalize_tag(line.trim());
        if tag.is_empty() {
            continue;
        }
        let a = lexicon::assign(&tag, dict.as_ref());
        let row = serde_json::json!({
            "tag": tag, "component": a.component.id(), "region": a.region.id(),
            "role": serde_json::to_value(a.role).unwrap_or_default(), "source": serde_json::to_value(a.source).unwrap_or_default(),
        });
        writeln!(f, "{row}").map_err(|e| e.to_string())?;
        n += 1;
    }
    Ok(n)
}

/// The recombiner outside the app, for a screen that needs prompts made the way the generator
/// makes them. `corpus` holds one prompt per line; `options` is a JSON `RecombineOptions`, as
/// the app sends it. Writes `{"text", "contradictions"}` per line and returns how many.
pub fn recombine_file(corpus: &std::path::Path, options: &std::path::Path, dict_path: &std::path::Path, out: &std::path::Path) -> Result<usize, String> {
    use std::io::Write;
    use wildcard::recombine::swap;
    let dict = std::fs::read_to_string(dict_path).ok().map(|csv| wildcard::tagdict::TagDict::parse(&csv));
    let lines: Vec<String> = std::fs::read_to_string(corpus).map_err(|e| e.to_string())?
        .lines().map(str::to_string).filter(|l| !l.trim().is_empty()).collect();
    let mut opts: swap::RecombineOptions =
        serde_json::from_str(&std::fs::read_to_string(options).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    opts.bindings = wildcard::recombine::bindings::Bindings::beside(dict_path).map(std::sync::Arc::new);
    let result = swap::recombine(lines, opts, dict.as_ref());
    let mut f = std::io::BufWriter::new(std::fs::File::create(out).map_err(|e| e.to_string())?);
    for p in &result.prompts {
        writeln!(f, "{}", serde_json::json!({"text": p.text, "contradictions": p.contradictions})).map_err(|e| e.to_string())?;
    }
    Ok(result.prompts.len())
}

/// The conflict rules written out for the ComfyUI rule node, in the extended dialect, as the
/// app's export does it. `compact` writes `{color}` instead of one line per colour.
pub fn export_rules_file(dict_path: &std::path::Path, compact: bool, out: &std::path::Path) -> Result<usize, String> {
    use wildcard::recombine::{conflicts, export};
    let dict = std::fs::read_to_string(dict_path).ok().map(|csv| wildcard::tagdict::TagDict::parse(&csv));
    let options: export::ExportOptions = serde_json::from_value(serde_json::json!({
        "dialect": "extended", "mode": if compact { "compact" } else { "explicit" }, "colours": "all",
        "onUnexportable": "degrade",
    })).map_err(|e| e.to_string())?;
    let result = export::export(conflicts::catalog(), &options, dict.as_ref());
    std::fs::write(out, &result.text).map_err(|e| e.to_string())?;
    for s in &result.skipped {
        eprintln!("skipped {}: {}", s.id, s.reason);
    }
    Ok(result.rules_written)
}

/// Bring the library database up to date with what is on disk under `roots`, without the app
/// window: the same walk, the same metadata reader and the same insert the app's scan uses, so
/// a picture indexed here reads exactly as one the app indexed. Only adds and refreshes; a row
/// whose file is gone is left for the app's own scan to remove. Returns (on disk, indexed now).
pub fn index_library(db_path: &std::path::Path, roots: &[String]) -> Result<(usize, usize), String> {
    use rayon::prelude::*;
    use std::time::UNIX_EPOCH;
    let extensions = ["png", "jpg", "jpeg", "webp"];
    let mut db = db::DB::open(db_path).map_err(|e| e.to_string())?;
    let mut on_disk = 0;
    let mut todo: Vec<scanner::ImageInfo> = Vec::new();
    for root in roots {
        let known = db.get_folder_stats(&root.replace('\\', "/"), true).unwrap_or_default();
        for entry in walkdir::WalkDir::new(root).into_iter().filter_map(|e| e.ok()) {
            if !entry.file_type().is_file() {
                continue;
            }
            let Some(ext) = entry.path().extension().and_then(|s| s.to_str()) else { continue };
            if !extensions.contains(&ext.to_lowercase().as_str()) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let Ok(modified) = meta.modified() else { continue };
            if !metadata::is_complete_image(entry.path(), meta.len(), Some(modified)) {
                continue;
            }
            on_disk += 1;
            let path = entry.path().to_string_lossy().replace('\\', "/");
            let mtime = modified.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            if known.get(&path) == Some(&(mtime, meta.len())) {
                continue;
            }
            todo.push(scanner::ImageInfo {
                name: entry.file_name().to_string_lossy().to_string(),
                path,
                mtime,
                size: meta.len(),
            });
        }
    }
    let total = todo.len();
    for (i, chunk) in todo.chunks(256).enumerate() {
        let read: Vec<_> = chunk
            .par_iter()
            .map(|img| (img, metadata::read_metadata(&img.path).unwrap_or_default()))
            .collect();
        db.insert_images_batch(read).map_err(|e| e.to_string())?;
        eprintln!("{}/{total}", ((i + 1) * 256).min(total));
    }
    Ok((on_disk, total))
}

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
        .manage(db::DbState(Mutex::new(None)))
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
            *db_state.0.lock().unwrap() = Some(database);
            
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
            nas_client::nas_load_config,
            nas_client::nas_save_config,
            nas_client::nas_roots,
            nas_client::nas_subfolders,
            nas_client::nas_move,
            folder_browser::folder_tree,
            convert::convert_to_webp,
            convert::convert_to_png,
            shrink::shrink_metadata
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
