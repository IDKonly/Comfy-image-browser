use std::collections::{HashSet, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tauri::{Window, Emitter, Manager};
use rayon::prelude::*;

use crate::db::DbState;
use crate::metadata::read_metadata;
use super::types::WildcardFilter;
use super::filter::{apply_filters, apply_filters_ordered, Abstractor, FilterContext};
use super::merger::merge_tag_groups;
use std::path::Path;
use std::time::UNIX_EPOCH;
use crate::metadata::ImageMetadata;
use crate::scanner::ImageInfo;
use super::utils::split_prompt_tags;
use super::expansion::expand_single_line;
use super::classifier::{classify_prompts, classify_registers, ClassifierSubset, WordGroup, ClassificationResult, RegisterDef};

// The corpus-scale classify commands are `(async)` so they run off the main
// thread: the UI stays responsive, and the frontend can genuinely overlap the
// independent subset/register/NSFW passes with Promise.all.
#[tauri::command(async)]
pub fn classify_prompts_command(
    lines: Vec<String>,
    subsets: Vec<ClassifierSubset>,
    word_groups: Vec<WordGroup>,
) -> Result<Vec<ClassificationResult>, String> {
    Ok(classify_prompts(lines, subsets, word_groups))
}

/// Assign each cleaned line to one scene register (priority waterfall). Returns
/// one register id per line; 0 when no registers are defined. Used by the
/// pipeline to partition output into per-register files and by the
/// TagClassifier preview to badge each line.
#[tauri::command(async)]
pub fn classify_registers_command(lines: Vec<String>, registers: Vec<RegisterDef>) -> Vec<u64> {
    classify_registers(lines, registers)
}

/// Judge each line NSFW/SFW with the shared `NsfwMatcher`, so the pipeline's
/// lane split uses the exact same semantics as the mobile SFW feed and the
/// `classify_nsfw` file-move action: whole-word + plural matching over the
/// positive-prompt text only. Returns one bool per input line (true = NSFW).
/// An empty `tags` list yields all-false (nothing is NSFW without keywords).
#[tauri::command(async)]
pub fn classify_nsfw_lines(lines: Vec<String>, tags: Vec<String>) -> Vec<bool> {
    let matcher = crate::nsfw::NsfwMatcher::new(&tags);
    if matcher.is_empty() {
        return vec![false; lines.len()];
    }
    lines
        .par_iter()
        .map(|l| matcher.is_nsfw(Some(l), None))
        .collect()
}

fn sync_newly_parsed_metadata(db_state: &tauri::State<'_, DbState>, paths_and_meta: &[(String, Option<ImageMetadata>)]) {
    let to_sync: Vec<(String, ImageMetadata)> = paths_and_meta.iter()
        .filter_map(|(path, meta_opt)| {
            meta_opt.as_ref().map(|m| (path.clone(), m.clone()))
        })
        .collect();

    if !to_sync.is_empty() {
        // Each file is looked at (once) before the database is taken: on a network drive a stat
        // is a round trip, and these used to happen, twice per file, with every query waiting.
        let batch_data: Vec<(ImageInfo, ImageMetadata)> = to_sync.into_iter().map(|(path, meta)| {
            let p = Path::new(&path);
            let file = p.metadata().ok();
            let mtime = file.as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs()).unwrap_or(0);
            let size = file.as_ref().map(|m| m.len()).unwrap_or(0);

            (ImageInfo {
                path: path.clone(),
                name: p.file_name().unwrap_or_default().to_string_lossy().to_string(),
                mtime,
                size,
            }, meta)
        }).collect();

        let mut state = db_state.0.lock().unwrap();
        if let Some(db) = state.as_mut() {
            let refs: Vec<(&ImageInfo, ImageMetadata)> = batch_data.iter().map(|(info, meta)| (info, meta.clone())).collect();
            let _ = db.insert_images_batch(refs);
        }
    }
}

#[tauri::command(async)]
pub fn get_tag_counts(
    db_state: tauri::State<'_, DbState>, 
    paths: Vec<String>
) -> Result<HashMap<String, u32>, String> {
    let mut db_prompts: HashMap<String, Option<String>> = HashMap::new();
    {
        let state = db_state.0.lock().unwrap();
        if let Some(db) = state.as_ref() {
            if let Ok(images) = db.get_images_by_paths(&paths) {
                for img in images {
                    db_prompts.insert(img.path, img.prompt);
                }
            }
        }
    }

    let results: Vec<(String, Option<String>, Option<ImageMetadata>)> = paths.par_iter()
        .map(|path| {
            if let Some(db_opt) = db_prompts.get(path) {
                (path.clone(), db_opt.clone(), None)
            } else {
                let meta = read_metadata(path).ok();
                let p = meta.as_ref().and_then(|m| m.prompt.clone());
                (path.clone(), p, meta)
            }
        })
        .collect();

    // Sync newly parsed ones to DB
    let newly_parsed: Vec<(String, Option<ImageMetadata>)> = results.iter()
        .filter(|(path, _, _)| !db_prompts.contains_key(path))
        .map(|(path, _, meta)| (path.clone(), meta.clone()))
        .collect();
    sync_newly_parsed_metadata(&db_state, &newly_parsed);

    let counts: HashMap<String, u32> = results.par_iter()
        .map(|(_, prompt_opt, _)| {
            if let Some(prompt) = prompt_opt {
                split_prompt_tags(prompt)
            } else {
                Vec::new()
            }
        })
        .flatten()
        .fold(HashMap::new, |mut acc, tag| {
            *acc.entry(tag).or_insert(0) += 1;
            acc
        })
        .reduce(HashMap::new, |mut acc1, acc2| {
            for (tag, count) in acc2 {
                *acc1.entry(tag).or_insert(0) += count;
            }
            acc1
        });
        
    Ok(counts)
}

/// Drop repeated lines, keeping the first occurrence so the list stays in source order;
/// the Workshop applies the presentation order over the finished list.
///
/// Every way out of `generate_wildcards` collapses duplicates, because a wildcard file has
/// no use for the same line twice: the similarity path gets it from `merge_tag_groups`,
/// which folds identical tag sets before it merges anything, and the simple and
/// preserve-order paths both come through here. Deduplication runs *before*
/// `expand_facet_slots`, so two lines that differ only by an abstracted facet have already
/// become the same slot line and collapse into one — which is the point of abstraction.
fn dedup_lines(lines: Vec<String>) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    lines.into_iter().filter(|line| seen.insert(line.clone())).collect()
}

/// Simple mode emits one line per distinct tag set with no merging.
fn dedup_simple_lines(tag_sets: Vec<HashSet<String>>) -> Vec<String> {
    dedup_lines(
        tag_sets
            .into_iter()
            .map(|s| {
                let mut sorted: Vec<_> = s.into_iter().collect();
                sorted.sort();
                sorted.join(", ")
            })
            .collect(),
    )
}

/// Put each abstracted facet's observed members back into the finished lines.
///
/// Runs last, after merging and Mix, so a slot that survived into several branches
/// expands the same way in all of them.
fn expand_facet_slots(lines: Vec<String>, abstractor: Option<&Abstractor>) -> Vec<String> {
    match abstractor {
        Some(a) => lines.into_iter().map(|line| a.expand_line(&line)).collect(),
        None => lines,
    }
}

#[tauri::command(async)]
pub fn generate_wildcards(
    db_state: tauri::State<'_, DbState>, 
    window: Window, 
    paths: Vec<String>, 
    prompts: Vec<String>, 
    threshold: f32, 
    filter: WildcardFilter
) -> Result<Vec<String>, String> {
    let total = paths.len() + prompts.len();
    if total == 0 { return Ok(Vec::new()); }

    // Loaded once per run and shared read-only across the rayon workers. `None` when no
    // dictionary is installed, which makes every dictionary rule a no-op.
    let tag_dict = super::tagdict::load(window.app_handle());
    // Collects each enabled facet's members while the tags stream past, so the slots can
    // be expanded back into `{a|b|c}` once the lines are final.
    let abstractor = Abstractor::prepare(&filter);
    let ctx = FilterContext::new(tag_dict.as_deref(), abstractor.as_ref());
    
    let current = Arc::new(AtomicUsize::new(0));
    let last_emitted_percent = Arc::new(AtomicUsize::new(0));
    let max_depth = if filter.max_depth == 0 { 3 } else { filter.max_depth };
    
    // 1. Fetch prompts from DB/Metadata.
    //
    // In enhanced mode the source is the enhancer's recorded output rather than the
    // prompt the user typed, and an image with no recorded output is skipped outright:
    // the mode exists to collect exactly the prompts that went through an enhancer, so
    // silently substituting the plain prompt would defeat it.
    let mut db_prompts = HashMap::new();
    if !paths.is_empty() {
        let state = db_state.0.lock().unwrap();
        if let Some(db) = state.as_ref() {
            if filter.use_enhanced {
                if let Ok(map) = db.get_enhanced_prompts_by_paths(&paths) {
                    db_prompts = map;
                }
            } else if let Ok(images) = db.get_images_by_paths(&paths) {
                for img in images {
                    if let Some(p) = img.prompt {
                        db_prompts.insert(img.path, p);
                    }
                }
            }
        }
    }

    // Enhancer output is only ever read from the index; parsing it back out of every
    // file would mean a full metadata read per image for a mode whose whole point is
    // to select a subset. An unindexed image is simply not part of that subset.
    let read_source = |path: &String| -> (Option<String>, Option<ImageMetadata>) {
        if let Some(p) = db_prompts.get(path) {
            return (Some(p.clone()), None);
        }
        if filter.use_enhanced {
            return (None, None);
        }
        let meta = read_metadata(path).ok();
        let p = meta.as_ref().and_then(|m| m.prompt.clone());
        (p, meta)
    };

    // PRESERVE ORDER PATH: maintain input order, skip HashSet/merging
    if filter.preserve_order {
        let mut ordered: Vec<String> = Vec::with_capacity(total);

        for path in &paths {
            let (prompt_opt, _) = read_source(path);
            if let Some(prompt) = prompt_opt {
                let mut seen = HashSet::new();
                let tags: Vec<String> = split_prompt_tags(&prompt)
                    .into_iter()
                    .filter(|s| seen.insert(s.clone()))
                    .collect();
                let filtered = apply_filters_ordered(tags, &filter, ctx);
                if (filter.min_tags == 0 || filtered.len() >= filter.min_tags as usize) && !filtered.is_empty() {
                    ordered.push(filtered.join(", "));
                }
            }
        }

        for prompt in &prompts {
            let mut seen = HashSet::new();
            let tags: Vec<String> = split_prompt_tags(prompt)
                .into_iter()
                .filter(|s| seen.insert(s.clone()))
                .collect();
            let filtered = apply_filters_ordered(tags, &filter, ctx);
            if (filter.min_tags == 0 || filtered.len() >= filter.min_tags as usize) && !filtered.is_empty() {
                ordered.push(filtered.join(", "));
            }
        }

        let _ = window.emit("workshop-progress", 100.0f32);
        // This branch also serves Simple mode — `apply_filters_ordered` honours
        // `simple_mode` itself — so without this it was the one way to ask the Workshop for
        // a result list and get every repeated prompt back verbatim.
        return Ok(expand_facet_slots(dedup_lines(ordered), abstractor.as_ref()));
    }

    // 2. Process Image Paths (with Sync logic)
    let results: Vec<(String, Option<String>, Option<ImageMetadata>)> = paths.par_iter()
        .map(|path| {
            let (p, meta) = read_source(path);
            (path.clone(), p, meta)
        })
        .collect();

    // Sync newly parsed ones to DB
    let newly_parsed: Vec<(String, Option<ImageMetadata>)> = results.iter()
        .filter(|(path, _, meta)| meta.is_some() && !db_prompts.contains_key(path))
        .map(|(path, _, meta)| (path.clone(), meta.clone()))
        .collect();
    sync_newly_parsed_metadata(&db_state, &newly_parsed);

    let mut tag_sets: Vec<HashSet<String>> = results.into_iter()
        .map(|(_, prompt_opt, _)| {
            let res = if let Some(prompt) = prompt_opt {
                let tags: HashSet<String> = split_prompt_tags(&prompt).into_iter().collect();

                let filtered = apply_filters(tags, &filter, ctx);
                if filter.min_tags > 0 && filtered.len() < filter.min_tags as usize {
                    HashSet::new()
                } else {
                    filtered
                }
            } else {
                HashSet::new()
            };
            
            let c = current.fetch_add(1, Ordering::SeqCst) + 1;
            let percent = (c * 100 / total) as usize;
            let last = last_emitted_percent.load(Ordering::SeqCst);
            if percent > last || c == total {
                last_emitted_percent.store(percent, Ordering::SeqCst);
                let _ = window.emit("workshop-progress", percent as f32);
            }
            res
        })
        .filter(|s| !s.is_empty())
        .collect();

    // 3. Process Direct Text Prompts
    let text_tag_sets: Vec<HashSet<String>> = prompts.par_iter()
        .map(|prompt| {
            let tags: HashSet<String> = split_prompt_tags(prompt).into_iter().collect();

            let filtered = apply_filters(tags, &filter, ctx);
            
            let c = current.fetch_add(1, Ordering::SeqCst) + 1;
            let percent = (c * 100 / total) as usize;
            let last = last_emitted_percent.load(Ordering::SeqCst);
            if percent > last || c == total {
                last_emitted_percent.store(percent, Ordering::SeqCst);
                let _ = window.emit("workshop-progress", percent as f32);
            }

            if filter.min_tags > 0 && filtered.len() < filter.min_tags as usize {
                HashSet::new()
            } else {
                filtered
            }
        })
        .filter(|s| !s.is_empty())
        .collect();

    tag_sets.extend(text_tag_sets);

    if filter.simple_mode {
        return Ok(expand_facet_slots(dedup_simple_lines(tag_sets), abstractor.as_ref()));
    }

    let mut results = merge_tag_groups(tag_sets, threshold, max_depth);
    
    if filter.mix_mode {
        results = results.into_iter().map(|s| super::mix::mix_mode_transform(&s, filter.mix_depth, filter.mix_tandem_min_branches, filter.mix_tandem_ratio)).collect();
    }
    
    Ok(expand_facet_slots(results, abstractor.as_ref()))
}

#[tauri::command(async)]
pub fn compare_tags(
    db_state: tauri::State<'_, DbState>, 
    window: Window, 
    target_paths: Vec<String>, 
    target_prompts: Vec<String>, 
    comparison_paths: Vec<String>, 
    comparison_prompts: Vec<String>, 
    threshold: f32, 
    filter: WildcardFilter
) -> Result<Vec<String>, String> {
    let total = target_paths.len() + target_prompts.len() + comparison_paths.len() + comparison_prompts.len();
    if target_paths.is_empty() && target_prompts.is_empty() { return Ok(Vec::new()); }

    let tag_dict = super::tagdict::load(window.app_handle());
    let abstractor = Abstractor::prepare(&filter);
    let ctx = FilterContext::new(tag_dict.as_deref(), abstractor.as_ref());
    
    let current = Arc::new(AtomicUsize::new(0));
    let last_emitted_percent = Arc::new(AtomicUsize::new(0));
    let max_depth = if filter.max_depth == 0 { 3 } else { filter.max_depth };

    // 1. Fetch prompts for all paths.
    //
    // Enhanced mode swaps the source for the *target* side only. The comparison side is
    // a subtractive tag pool — a blacklist — and narrowing it to enhanced-only images
    // would quietly shrink what gets subtracted, which is not what the switch is for.
    let mut db_prompts = HashMap::new();
    let mut enhanced_targets = HashMap::new();
    if !target_paths.is_empty() || !comparison_paths.is_empty() {
        let state = db_state.0.lock().unwrap();
        if let Some(db) = state.as_ref() {
            let all_paths: Vec<_> = target_paths.iter().chain(comparison_paths.iter()).cloned().collect();
            if let Ok(images) = db.get_images_by_paths(&all_paths) {
                for img in images {
                    if let Some(p) = img.prompt {
                        db_prompts.insert(img.path, p);
                    }
                }
            }
            if filter.use_enhanced {
                if let Ok(map) = db.get_enhanced_prompts_by_paths(&target_paths) {
                    enhanced_targets = map;
                }
            }
        }
    }

    // 2. Build Target Tag Sets (Images + Text)
    let target_results: Vec<(String, Option<String>, Option<ImageMetadata>)> = target_paths.par_iter()
        .map(|path| {
            if filter.use_enhanced {
                // No recorded enhancer output means this image is not part of the subset.
                return (path.clone(), enhanced_targets.get(path).cloned(), None);
            }
            if let Some(p) = db_prompts.get(path) {
                (path.clone(), Some(p.clone()), None)
            } else {
                let meta = read_metadata(path).ok();
                let p = meta.as_ref().and_then(|m| m.prompt.clone());
                (path.clone(), p, meta)
            }
        })
        .collect();

    // Build Comparison/Subtractive Results
    let comparison_results: Vec<(String, Option<String>, Option<ImageMetadata>)> = comparison_paths.par_iter()
        .map(|path| {
            if let Some(p) = db_prompts.get(path) {
                (path.clone(), Some(p.clone()), None)
            } else {
                let meta = read_metadata(path).ok();
                let p = meta.as_ref().and_then(|m| m.prompt.clone());
                (path.clone(), p, meta)
            }
        })
        .collect();

    // Sync newly parsed ones to DB (Target + Comparison)
    let mut newly_parsed: Vec<(String, Option<ImageMetadata>)> = target_results.iter()
        .filter(|(path, _, _)| !db_prompts.contains_key(path))
        .map(|(path, _, meta)| (path.clone(), meta.clone()))
        .collect();
    
    let comparison_newly_parsed: Vec<(String, Option<ImageMetadata>)> = comparison_results.iter()
        .filter(|(path, _, _)| !db_prompts.contains_key(path))
        .map(|(path, _, meta)| (path.clone(), meta.clone()))
        .collect();
    
    newly_parsed.extend(comparison_newly_parsed);
    sync_newly_parsed_metadata(&db_state, &newly_parsed);

    let mut target_tags_sets: Vec<HashSet<String>> = target_results.into_iter()
        .map(|(_, prompt_opt, _)| {
            let tags = if let Some(prompt) = prompt_opt {
                split_prompt_tags(&prompt).into_iter().collect::<HashSet<_>>()
            } else { HashSet::new() };
            
            let c = current.fetch_add(1, Ordering::SeqCst) + 1;
            let percent = (c * 100 / total) as usize;
            let last = last_emitted_percent.load(Ordering::SeqCst);
            if percent > last {
                last_emitted_percent.store(percent, Ordering::SeqCst);
                let _ = window.emit("workshop-progress", percent as f32);
            }
            tags
        })
        .collect();

    let text_target_sets: Vec<HashSet<String>> = target_prompts.par_iter()
        .map(|prompt| {
            let tags = split_prompt_tags(prompt).into_iter().collect::<HashSet<_>>();
            let c = current.fetch_add(1, Ordering::SeqCst) + 1;
            let percent = (c * 100 / total) as usize;
            let last = last_emitted_percent.load(Ordering::SeqCst);
            if percent > last {
                last_emitted_percent.store(percent, Ordering::SeqCst);
                let _ = window.emit("workshop-progress", percent as f32);
            }
            tags
        })
        .collect();
    
    target_tags_sets.extend(text_target_sets);

    // 3. Build Comparison/Subtractive Tags (Images + Text)
    let mut comparison_tags: HashSet<String> = comparison_results.into_iter()
        .flat_map(|(_, prompt_opt, _)| {
            let res = if let Some(prompt) = prompt_opt {
                split_prompt_tags(&prompt).into_iter().collect::<Vec<_>>()
            } else { Vec::new() };
            
            let c = current.fetch_add(1, Ordering::SeqCst) + 1;
            let percent = (c * 100 / total) as usize;
            let last = last_emitted_percent.load(Ordering::SeqCst);
            if percent > last {
                last_emitted_percent.store(percent, Ordering::SeqCst);
                let _ = window.emit("workshop-progress", percent as f32);
            }
            res
        })
        .collect();

    let text_comparison_tags: HashSet<String> = comparison_prompts.par_iter()
        .flat_map(|prompt| {
            let res = split_prompt_tags(prompt).into_iter().collect::<Vec<_>>();
            let c = current.fetch_add(1, Ordering::SeqCst) + 1;
            let percent = (c * 100 / total) as usize;
            let last = last_emitted_percent.load(Ordering::SeqCst);
            if percent > last || c == total {
                last_emitted_percent.store(percent, Ordering::SeqCst);
                let _ = window.emit("workshop-progress", percent as f32);
            }
            res
        })
        .collect();

    comparison_tags.extend(text_comparison_tags);

    // 4. Filter and Merge
    let filtered_sets: Vec<HashSet<String>> = target_tags_sets.into_iter()
        .map(|s| {
            let diff: HashSet<_> = s.difference(&comparison_tags).cloned().collect();
            apply_filters(diff, &filter, ctx)
        })
        .filter(|s| !s.is_empty())
        .collect();
    
    if filter.simple_mode {
        return Ok(expand_facet_slots(dedup_simple_lines(filtered_sets), abstractor.as_ref()));
    }
    
    let mut results = merge_tag_groups(filtered_sets, threshold, max_depth);

    if filter.mix_mode {
        results = results.into_iter().map(|s| super::mix::mix_mode_transform(&s, filter.mix_depth, filter.mix_tandem_min_branches, filter.mix_tandem_ratio)).collect();
    }
    
    Ok(expand_facet_slots(results, abstractor.as_ref()))
}

#[tauri::command(async)]
pub fn expand_wildcards(wildcards: Vec<String>) -> Result<Vec<String>, String> {
    let mut all_expanded = HashSet::new();
    for wildcard in wildcards {
        let expanded = expand_single_line(&wildcard);
        for ex in expanded { all_expanded.insert(ex); }
    }
    let mut result: Vec<_> = all_expanded.into_iter().collect();
    result.sort();
    Ok(result)
}

/// What the export commands may write: text, never something the system would run or load.
const TEXT_EXTENSIONS: [&str; 6] = ["txt", "csv", "json", "yaml", "yml", "md"];

/// `path` if it names a text file (by extension) that is not something else already.
///
/// The export commands write wherever the user's save or folder dialog pointed — anywhere on
/// disk, so the open folder is no boundary for them. What bounds them is the kind of file: a
/// webview that ran someone else's script could otherwise drop a `.bat` into the Startup folder.
fn text_file_target(path: &str) -> Result<&Path, String> {
    let p = Path::new(path);
    let ext = p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).unwrap_or_default();
    if !TEXT_EXTENSIONS.contains(&ext.as_str()) {
        return Err(format!("Only text files can be written here ({}): {}", TEXT_EXTENSIONS.join(", "), path));
    }
    if p.exists() && !p.is_file() {
        return Err(format!("Not a file: {}", path));
    }
    Ok(p)
}

/// Export a result to the file the user picked in a save dialog.
///
/// It used to be held to the open folder — except that a path that didn't exist yet skipped the
/// check, so new files could go anywhere while re-exporting over the same file outside the folder
/// was refused. It now goes wherever the dialog said, as a text file only.
#[tauri::command]
pub fn save_to_file(path: String, content: String) -> Result<(), String> {
    std::fs::write(text_file_target(&path)?, content).map_err(|e| e.to_string())
}

/// Pipeline output save — no watcher-path restriction because the output folder
/// was explicitly selected by the user via a folder picker dialog. Text files only, as above.
#[tauri::command]
pub fn pipeline_save_file(path: String, content: String) -> Result<(), String> {
    let p = text_file_target(&path)?;
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(p, content).map_err(|e| e.to_string())
}

/// `name` if it is a bare `.txt` file name: the filter lists live in the app's data folder, and a
/// name with a path in it (`..\x`, or an absolute one, which `push` takes whole) reached past it.
fn filter_file_name(name: &str) -> Result<&str, String> {
    use std::path::Component;
    let mut parts = Path::new(name).components();
    let plain = matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None))
        && !name.contains(['/', '\\', ':']);
    if !plain || !name.to_ascii_lowercase().ends_with(".txt") {
        return Err(format!("Not a filter list name: {name:?}"));
    }
    Ok(name)
}

#[tauri::command]
pub fn read_filter_file(app_handle: tauri::AppHandle, name: String) -> Result<String, String> {
    let name = filter_file_name(&name)?;
    let mut path = app_handle.path().app_data_dir().map_err(|e| e.to_string())?;
    path.push(name);
    
    if !path.exists() {
        let mut curr_path = std::env::current_dir().map_err(|e| e.to_string())?;
        curr_path.push(&name);
        if curr_path.exists() {
            return std::fs::read_to_string(curr_path).map_err(|e| e.to_string());
        }
        
        let mut ref_path = std::env::current_dir().map_err(|e| e.to_string())?;
        ref_path.push("reference");
        ref_path.push(&name);
        if ref_path.exists() {
            return std::fs::read_to_string(ref_path).map_err(|e| e.to_string());
        }
        
        return Ok(String::new());
    }
    
    std::fs::read_to_string(path).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn write_filter_file(app_handle: tauri::AppHandle, name: String, content: String) -> Result<(), String> {
    let name = filter_file_name(&name)?;
    let mut path = app_handle.path().app_data_dir().map_err(|e| e.to_string())?;
    if !path.exists() {
        std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
    }
    path.push(name);
    std::fs::write(path, content).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_are_text_files_only() {
        assert!(text_file_target("D:/wildcards/out.txt").is_ok());
        assert!(text_file_target("D:/wildcards/rules.YAML").is_ok());
        for bad in ["C:/Users/me/AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup/x.bat", "D:/x.exe", "D:/x", "D:/x.txt.lnk"] {
            assert!(text_file_target(bad).is_err(), "{bad}");
        }
        // A folder named like a text file is not overwritten either.
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("looks.txt");
        std::fs::create_dir(&folder).unwrap();
        assert!(text_file_target(&folder.to_string_lossy()).is_err());
    }

    #[test]
    fn filter_lists_stay_in_the_data_folder() {
        assert_eq!(filter_file_name("default_exact_exclusion.txt"), Ok("default_exact_exclusion.txt"));
        for bad in ["../x.txt", r"..\x.txt", "C:/x.txt", r"C:\Windows\x.txt", "sub/x.txt", "x.bat", "", ".."] {
            assert!(filter_file_name(bad).is_err(), "{bad}");
        }
    }

    /// Tag order is the one mode that keeps each prompt's own tag order, which is exactly
    /// why it cannot lean on the set-based collapsing the other two paths get for free.
    #[test]
    fn dedup_lines_keeps_the_first_of_each_repeat() {
        let lines = vec![
            "1girl, solo, outdoors".to_string(),
            "1girl, smile".to_string(),
            "1girl, solo, outdoors".to_string(),
            "1girl, smile".to_string(),
        ];
        assert_eq!(
            dedup_lines(lines),
            vec!["1girl, solo, outdoors".to_string(), "1girl, smile".to_string()],
        );
    }

    /// Order is part of the line here: two prompts with the same tags in a different order
    /// are two different wildcard lines, and Tag order exists to keep them apart.
    #[test]
    fn dedup_lines_does_not_reorder_to_find_duplicates() {
        let lines = vec!["1girl, solo".to_string(), "solo, 1girl".to_string()];
        assert_eq!(dedup_lines(lines.clone()), lines);
    }

    /// Simple mode goes the other way: the tag set is the identity, so the same tags in any
    /// order are one line.
    #[test]
    fn dedup_simple_lines_folds_sets_that_differ_only_in_order() {
        let sets = vec![
            HashSet::from(["1girl".to_string(), "solo".to_string()]),
            HashSet::from(["solo".to_string(), "1girl".to_string()]),
            HashSet::from(["1girl".to_string(), "smile".to_string()]),
        ];
        assert_eq!(
            dedup_simple_lines(sets),
            vec!["1girl, solo".to_string(), "1girl, smile".to_string()],
        );
    }

    #[test]
    fn classify_nsfw_lines_flags_per_line() {
        let lines = vec![
            "1girl, solo, blue dress, outdoors".to_string(),
            "1girl, sex, indoors".to_string(),
            "exposed nipples, blush".to_string(),
        ];
        let tags = vec!["sex".to_string(), "nipple".to_string()];
        let flags = classify_nsfw_lines(lines, tags);
        assert_eq!(flags, vec![false, true, true]);
    }

    #[test]
    fn classify_nsfw_lines_empty_tags_all_false() {
        let lines = vec!["sex".to_string(), "nude".to_string()];
        let flags = classify_nsfw_lines(lines, vec![]);
        assert_eq!(flags, vec![false, false]);
    }
}
