//! The library's helpers for the offline experiments — the preference lab's subcommands and the
//! screening scripts they feed — kept out of the app's entry point. Each reads and writes files
//! with the same code the app uses, so what they produce matches what the app would.

use tauri_app_lib::{db, metadata, scanner, wildcard};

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
