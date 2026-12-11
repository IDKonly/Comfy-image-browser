//! Framework-agnostic Workshop operations (replaces `src-tauri/src/wildcard/commands.rs`).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::UNIX_EPOCH;

use comfy_core::db::DbState;
use comfy_core::types::{ImageInfo, ImageMetadata};
use rayon::prelude::*;

use super::expansion::{expand_single_line_bounded, DEFAULT_MAX_EXPANSIONS};
use super::filter::{apply_filters, apply_filters_ordered, Abstractor, FilterContext};
use super::merger::merge_tag_groups;
use super::mix::mix_mode_transform;
use super::types::WildcardFilter;
use super::utils::split_prompt_tags;
use crate::nsfw::NsfwMatcher;
use crate::tagdict;
use crate::traits::{AtomicProgress, MetadataSource, ProgressSink};

pub fn classify_nsfw_lines(lines: &[String], tags: &[String]) -> Vec<bool> {
    NsfwMatcher::new(tags).classify_lines(lines)
}

fn sync_newly_parsed_metadata(
    db_state: Option<&DbState>,
    paths_and_meta: &[(String, Option<ImageMetadata>)],
) {
    let Some(db_state) = db_state else {
        return;
    };
    let to_sync: Vec<(String, ImageMetadata)> = paths_and_meta
        .iter()
        .filter_map(|(path, meta_opt)| meta_opt.as_ref().map(|m| (path.clone(), m.clone())))
        .collect();

    if to_sync.is_empty() {
        return;
    }

    let batch_data: Vec<(ImageInfo, ImageMetadata)> = to_sync
        .into_iter()
        .map(|(path, meta)| {
            let p = Path::new(&path);
            let file = p.metadata().ok();
            let mtime = file
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let size = file.as_ref().map(|m| m.len()).unwrap_or(0);
            let name = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();

            (
                ImageInfo {
                    path,
                    name,
                    mtime,
                    size,
                },
                meta,
            )
        })
        .collect();

    let _ = db_state.write(|db| {
        let refs: Vec<(&ImageInfo, ImageMetadata)> = batch_data
            .iter()
            .map(|(info, meta)| (info, meta.clone()))
            .collect();
        db.insert_images_batch(refs).map_err(|e| e.to_string())
    });
}

pub fn get_tag_counts(
    db_state: Option<&DbState>,
    metadata: &dyn MetadataSource,
    paths: &[String],
) -> Result<HashMap<String, u32>, String> {
    let mut db_prompts: HashMap<String, Option<String>> = HashMap::new();
    if let Some(db_state) = db_state {
        if let Ok(images) =
            db_state.read(|db| db.get_images_by_paths(paths).map_err(|e| e.to_string()))
        {
            for img in images {
                db_prompts.insert(
                    comfy_core::normalize_path(&img.path).to_lowercase(),
                    img.prompt,
                );
            }
        }
    }

    let results: Vec<(String, Option<String>, Option<ImageMetadata>)> = paths
        .par_iter()
        .map(|path| {
            let key = comfy_core::normalize_path(path).to_lowercase();
            if let Some(db_opt) = db_prompts.get(&key) {
                (path.clone(), db_opt.clone(), None)
            } else {
                let meta: Option<ImageMetadata> =
                    metadata.read_metadata(Path::new(path)).ok().map(Into::into);
                let p = meta.as_ref().and_then(|m| m.prompt.clone());
                (path.clone(), p, meta)
            }
        })
        .collect();

    let newly_parsed: Vec<(String, Option<ImageMetadata>)> = results
        .iter()
        .filter(|(path, _, _)| {
            !db_prompts.contains_key(&comfy_core::normalize_path(path).to_lowercase())
        })
        .map(|(path, _, meta)| (path.clone(), meta.clone()))
        .collect();
    sync_newly_parsed_metadata(db_state, &newly_parsed);

    let counts: HashMap<String, u32> = results
        .par_iter()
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

pub(crate) fn dedup_lines(lines: Vec<String>) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    lines
        .into_iter()
        .filter(|line| seen.insert(line.clone()))
        .collect()
}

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

fn expand_facet_slots(lines: Vec<String>, abstractor: Option<&Abstractor>) -> Vec<String> {
    match abstractor {
        Some(a) => lines.into_iter().map(|line| a.expand_line(&line)).collect(),
        None => lines,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn generate_wildcards(
    db_state: Option<&DbState>,
    metadata: &dyn MetadataSource,
    app_data_dir: Option<&Path>,
    paths: &[String],
    prompts: &[String],
    threshold: f32,
    filter: &WildcardFilter,
    progress: &dyn ProgressSink,
) -> Result<Vec<String>, String> {
    let total = paths.len() + prompts.len();
    if total == 0 {
        return Ok(Vec::new());
    }

    let tag_dict = app_data_dir.and_then(tagdict::load);
    let abstractor = Abstractor::prepare(filter);
    let ctx = FilterContext::new(tag_dict.as_deref(), abstractor.as_ref());
    let tracker = AtomicProgress::new(total, "workshop-progress", progress);
    let max_depth = if filter.max_depth == 0 {
        3
    } else {
        filter.max_depth
    };

    let mut db_prompts = HashMap::new();
    if !paths.is_empty() {
        if let Some(db_state) = db_state {
            let _ = db_state.read(|db| {
                if filter.use_enhanced {
                    if let Ok(map) = db.get_enhanced_prompts_by_paths(paths) {
                        for (k, v) in map {
                            db_prompts.insert(comfy_core::normalize_path(&k).to_lowercase(), v);
                        }
                    }
                } else if let Ok(images) = db.get_images_by_paths(paths) {
                    for img in images {
                        if let Some(p) = img.prompt {
                            db_prompts
                                .insert(comfy_core::normalize_path(&img.path).to_lowercase(), p);
                        }
                    }
                }
                Ok(())
            });
        }
    }

    let read_source = |path: &String| -> (Option<String>, Option<ImageMetadata>) {
        let key = comfy_core::normalize_path(path).to_lowercase();
        if let Some(p) = db_prompts.get(&key) {
            return (Some(p.clone()), None);
        }
        if filter.use_enhanced {
            return (None, None);
        }
        let meta: Option<ImageMetadata> =
            metadata.read_metadata(Path::new(path)).ok().map(Into::into);
        let p = meta.as_ref().and_then(|m| m.prompt.clone());
        (p, meta)
    };

    if filter.preserve_order {
        let mut ordered: Vec<String> = Vec::with_capacity(total);

        for path in paths {
            let (prompt_opt, _) = read_source(path);
            if let Some(prompt) = prompt_opt {
                let mut seen = HashSet::new();
                let tags: Vec<String> = split_prompt_tags(&prompt)
                    .into_iter()
                    .filter(|s| seen.insert(s.clone()))
                    .collect();
                let filtered = apply_filters_ordered(tags, filter, ctx);
                if (filter.min_tags == 0 || filtered.len() >= filter.min_tags as usize)
                    && !filtered.is_empty()
                {
                    ordered.push(filtered.join(", "));
                }
            }
            tracker.tick();
        }

        for prompt in prompts {
            let mut seen = HashSet::new();
            let tags: Vec<String> = split_prompt_tags(prompt)
                .into_iter()
                .filter(|s| seen.insert(s.clone()))
                .collect();
            let filtered = apply_filters_ordered(tags, filter, ctx);
            if (filter.min_tags == 0 || filtered.len() >= filter.min_tags as usize)
                && !filtered.is_empty()
            {
                ordered.push(filtered.join(", "));
            }
            tracker.tick();
        }

        tracker.finish();
        return Ok(expand_facet_slots(
            dedup_lines(ordered),
            abstractor.as_ref(),
        ));
    }

    let results: Vec<(String, Option<String>, Option<ImageMetadata>)> = paths
        .par_iter()
        .map(|path| {
            let (p, meta) = read_source(path);
            (path.clone(), p, meta)
        })
        .collect();

    let newly_parsed: Vec<(String, Option<ImageMetadata>)> = results
        .iter()
        .filter(|(path, _, meta)| {
            meta.is_some()
                && !db_prompts.contains_key(&comfy_core::normalize_path(path).to_lowercase())
        })
        .map(|(path, _, meta)| (path.clone(), meta.clone()))
        .collect();
    sync_newly_parsed_metadata(db_state, &newly_parsed);

    let mut tag_sets: Vec<HashSet<String>> = results
        .into_iter()
        .map(|(_, prompt_opt, _)| {
            let res = if let Some(prompt) = prompt_opt {
                let tags: HashSet<String> = split_prompt_tags(&prompt).into_iter().collect();
                let filtered = apply_filters(tags, filter, ctx);
                if filter.min_tags > 0 && filtered.len() < filter.min_tags as usize {
                    HashSet::new()
                } else {
                    filtered
                }
            } else {
                HashSet::new()
            };
            tracker.tick();
            res
        })
        .filter(|s| !s.is_empty())
        .collect();

    let text_tag_sets: Vec<HashSet<String>> = prompts
        .par_iter()
        .map(|prompt| {
            let tags: HashSet<String> = split_prompt_tags(prompt).into_iter().collect();
            let filtered = apply_filters(tags, filter, ctx);
            tracker.tick();
            if filter.min_tags > 0 && filtered.len() < filter.min_tags as usize {
                HashSet::new()
            } else {
                filtered
            }
        })
        .filter(|s| !s.is_empty())
        .collect();

    tag_sets.extend(text_tag_sets);
    tracker.finish();

    if filter.simple_mode {
        return Ok(expand_facet_slots(
            dedup_simple_lines(tag_sets),
            abstractor.as_ref(),
        ));
    }

    let mut results = merge_tag_groups(tag_sets, threshold, max_depth);
    if filter.mix_mode {
        results = results
            .into_iter()
            .map(|s| {
                mix_mode_transform(
                    &s,
                    filter.mix_depth,
                    filter.mix_tandem_min_branches,
                    filter.mix_tandem_ratio,
                )
            })
            .collect();
    }

    Ok(expand_facet_slots(results, abstractor.as_ref()))
}

#[allow(clippy::too_many_arguments)]
pub fn compare_tags(
    db_state: Option<&DbState>,
    metadata: &dyn MetadataSource,
    app_data_dir: Option<&Path>,
    target_paths: &[String],
    target_prompts: &[String],
    comparison_paths: &[String],
    comparison_prompts: &[String],
    threshold: f32,
    filter: &WildcardFilter,
    progress: &dyn ProgressSink,
) -> Result<Vec<String>, String> {
    let total = target_paths.len()
        + target_prompts.len()
        + comparison_paths.len()
        + comparison_prompts.len();
    if target_paths.is_empty() && target_prompts.is_empty() {
        return Ok(Vec::new());
    }

    let tag_dict = app_data_dir.and_then(tagdict::load);
    let abstractor = Abstractor::prepare(filter);
    let ctx = FilterContext::new(tag_dict.as_deref(), abstractor.as_ref());
    let tracker = AtomicProgress::new(total, "workshop-progress", progress);
    let max_depth = if filter.max_depth == 0 {
        3
    } else {
        filter.max_depth
    };

    let mut db_prompts = HashMap::new();
    let mut enhanced_targets = HashMap::new();
    if !target_paths.is_empty() || !comparison_paths.is_empty() {
        if let Some(db_state) = db_state {
            let _ = db_state.read(|db| {
                let all_paths: Vec<_> = target_paths
                    .iter()
                    .chain(comparison_paths.iter())
                    .cloned()
                    .collect();
                if let Ok(images) = db.get_images_by_paths(&all_paths) {
                    for img in images {
                        if let Some(p) = img.prompt {
                            db_prompts
                                .insert(comfy_core::normalize_path(&img.path).to_lowercase(), p);
                        }
                    }
                }
                if filter.use_enhanced {
                    if let Ok(map) = db.get_enhanced_prompts_by_paths(target_paths) {
                        for (k, v) in map {
                            enhanced_targets
                                .insert(comfy_core::normalize_path(&k).to_lowercase(), v);
                        }
                    }
                }
                Ok(())
            });
        }
    }

    let target_results: Vec<(String, Option<String>, Option<ImageMetadata>)> = target_paths
        .par_iter()
        .map(|path| {
            let key = comfy_core::normalize_path(path).to_lowercase();
            if filter.use_enhanced {
                return (path.clone(), enhanced_targets.get(&key).cloned(), None);
            }
            if let Some(p) = db_prompts.get(&key) {
                (path.clone(), Some(p.clone()), None)
            } else {
                let meta: Option<ImageMetadata> =
                    metadata.read_metadata(Path::new(path)).ok().map(Into::into);
                let p = meta.as_ref().and_then(|m| m.prompt.clone());
                (path.clone(), p, meta)
            }
        })
        .collect();

    let comparison_results: Vec<(String, Option<String>, Option<ImageMetadata>)> = comparison_paths
        .par_iter()
        .map(|path| {
            let key = comfy_core::normalize_path(path).to_lowercase();
            if let Some(p) = db_prompts.get(&key) {
                (path.clone(), Some(p.clone()), None)
            } else {
                let meta: Option<ImageMetadata> =
                    metadata.read_metadata(Path::new(path)).ok().map(Into::into);
                let p = meta.as_ref().and_then(|m| m.prompt.clone());
                (path.clone(), p, meta)
            }
        })
        .collect();

    let mut newly_parsed: Vec<(String, Option<ImageMetadata>)> = target_results
        .iter()
        .filter(|(path, _, _)| {
            !db_prompts.contains_key(&comfy_core::normalize_path(path).to_lowercase())
        })
        .map(|(path, _, meta)| (path.clone(), meta.clone()))
        .collect();
    newly_parsed.extend(
        comparison_results
            .iter()
            .filter(|(path, _, _)| {
                !db_prompts.contains_key(&comfy_core::normalize_path(path).to_lowercase())
            })
            .map(|(path, _, meta)| (path.clone(), meta.clone())),
    );
    sync_newly_parsed_metadata(db_state, &newly_parsed);

    // Build Comparison/Subtractive Tags (Images + Text)
    let mut comparison_tags: HashSet<String> = comparison_results
        .into_iter()
        .flat_map(|(_, prompt_opt, _)| {
            let res = if let Some(prompt) = prompt_opt {
                split_prompt_tags(&prompt)
            } else {
                Vec::new()
            };
            tracker.tick();
            res
        })
        .collect();

    let text_comparison_tags: HashSet<String> = comparison_prompts
        .par_iter()
        .flat_map(|prompt| {
            let res = split_prompt_tags(prompt);
            tracker.tick();
            res
        })
        .collect();
    comparison_tags.extend(text_comparison_tags);

    // PRESERVE ORDER PATH: maintain target prompt and tag order after subtracting comparison_tags.
    if filter.preserve_order {
        let mut ordered = Vec::with_capacity(target_results.len() + target_prompts.len());
        for (_, prompt_opt, _) in target_results {
            if let Some(prompt) = prompt_opt {
                let mut seen = HashSet::new();
                let diff: Vec<String> = split_prompt_tags(&prompt)
                    .into_iter()
                    .filter(|t| seen.insert(t.clone()) && !comparison_tags.contains(t))
                    .collect();
                let filtered = apply_filters_ordered(diff, filter, ctx);
                if (filter.min_tags == 0 || filtered.len() >= filter.min_tags as usize)
                    && !filtered.is_empty()
                {
                    ordered.push(filtered.join(", "));
                }
            }
            tracker.tick();
        }
        for prompt in target_prompts {
            let mut seen = HashSet::new();
            let diff: Vec<String> = split_prompt_tags(prompt)
                .into_iter()
                .filter(|t| seen.insert(t.clone()) && !comparison_tags.contains(t))
                .collect();
            let filtered = apply_filters_ordered(diff, filter, ctx);
            if (filter.min_tags == 0 || filtered.len() >= filter.min_tags as usize)
                && !filtered.is_empty()
            {
                ordered.push(filtered.join(", "));
            }
            tracker.tick();
        }
        tracker.finish();
        return Ok(expand_facet_slots(
            dedup_lines(ordered),
            abstractor.as_ref(),
        ));
    }

    let mut target_tags_sets: Vec<HashSet<String>> = target_results
        .into_iter()
        .map(|(_, prompt_opt, _)| {
            let tags = if let Some(prompt) = prompt_opt {
                split_prompt_tags(&prompt)
                    .into_iter()
                    .collect::<HashSet<_>>()
            } else {
                HashSet::new()
            };
            tracker.tick();
            tags
        })
        .collect();

    let text_target_sets: Vec<HashSet<String>> = target_prompts
        .par_iter()
        .map(|prompt| {
            let tags = split_prompt_tags(prompt)
                .into_iter()
                .collect::<HashSet<_>>();
            tracker.tick();
            tags
        })
        .collect();
    target_tags_sets.extend(text_target_sets);
    tracker.finish();

    let filtered_sets: Vec<HashSet<String>> = target_tags_sets
        .into_iter()
        .map(|s| {
            let diff: HashSet<_> = s.difference(&comparison_tags).cloned().collect();
            apply_filters(diff, filter, ctx)
        })
        .filter(|s| !s.is_empty() && (filter.min_tags == 0 || s.len() >= filter.min_tags as usize))
        .collect();

    if filter.simple_mode {
        return Ok(expand_facet_slots(
            dedup_simple_lines(filtered_sets),
            abstractor.as_ref(),
        ));
    }

    let mut results = merge_tag_groups(filtered_sets, threshold, max_depth);
    if filter.mix_mode {
        results = results
            .into_iter()
            .map(|s| {
                mix_mode_transform(
                    &s,
                    filter.mix_depth,
                    filter.mix_tandem_min_branches,
                    filter.mix_tandem_ratio,
                )
            })
            .collect();
    }

    Ok(expand_facet_slots(results, abstractor.as_ref()))
}

pub fn expand_wildcards(
    wildcards: &[String],
    max_variations: Option<usize>,
) -> Result<Vec<String>, String> {
    let cap = max_variations.unwrap_or(DEFAULT_MAX_EXPANSIONS);
    let mut all_expanded = HashSet::new();
    for wildcard in wildcards {
        let expanded = expand_single_line_bounded(wildcard, cap)?;
        for ex in expanded {
            all_expanded.insert(ex);
        }
    }
    let mut result: Vec<_> = all_expanded.into_iter().collect();
    result.sort();
    Ok(result)
}

const TEXT_EXTENSIONS: [&str; 6] = ["txt", "csv", "json", "yaml", "yml", "md"];

pub fn text_file_target(path: &Path) -> Result<&Path, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if !TEXT_EXTENSIONS.contains(&ext.as_str()) {
        return Err(format!(
            "Only text files can be written here ({}): {}",
            TEXT_EXTENSIONS.join(", "),
            path.display()
        ));
    }
    if path.exists() && !path.is_file() {
        return Err(format!("Not a file: {}", path.display()));
    }
    Ok(path)
}

pub fn save_to_file(path: &Path, content: &str) -> Result<(), String> {
    let target = text_file_target(path)?;
    atomic_write_text(target, content)
}

pub fn pipeline_save_file(path: &Path, content: &str) -> Result<(), String> {
    let target = text_file_target(path)?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    atomic_write_text(target, content)
}

pub(crate) fn atomic_write_text(target: &Path, content: &str) -> Result<(), String> {
    let file_name = target.file_name().and_then(|n| n.to_str()).unwrap_or("out");
    let temp = target.with_file_name(format!(".{file_name}.{}.part", std::process::id()));
    std::fs::write(&temp, content).map_err(|e| e.to_string())?;
    std::fs::rename(&temp, target).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        e.to_string()
    })
}

pub fn filter_file_name(name: &str) -> Result<&str, String> {
    use std::path::Component;
    let mut parts = Path::new(name).components();
    let plain = matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(_)), None)
    ) && !name.contains(['/', '\\', ':']);
    if !plain || !name.to_ascii_lowercase().ends_with(".txt") {
        return Err(format!("Not a filter list name: {name:?}"));
    }
    Ok(name)
}

pub fn load_filter_file(app_data_dir: &Path, name: &str) -> Result<String, String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    load_filter_file_with_exe(app_data_dir, exe_dir.as_deref(), name)
}

pub fn load_filter_file_with_exe(
    app_data_dir: &Path,
    exe_dir: Option<&Path>,
    name: &str,
) -> Result<String, String> {
    let name = filter_file_name(name)?;
    let path = app_data_dir.join(name);
    if path.exists() {
        return std::fs::read_to_string(path).map_err(|e| e.to_string());
    }
    if let Some(dir) = exe_dir {
        for cand in [
            dir.join(name),
            dir.join("resources").join(name),
            dir.join("reference").join(name),
        ] {
            if cand.exists() {
                return std::fs::read_to_string(cand).map_err(|e| e.to_string());
            }
        }
    }
    Ok(String::new())
}

pub fn save_filter_file(app_data_dir: &Path, name: &str, content: &str) -> Result<(), String> {
    let name = filter_file_name(name)?;
    std::fs::create_dir_all(app_data_dir).map_err(|e| e.to_string())?;
    let path = app_data_dir.join(name);
    atomic_write_text(&path, content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::{DefaultMetadataSource, FnProgress, NoopProgress};
    use std::sync::Mutex;

    #[test]
    fn exports_are_text_files_only() {
        assert!(text_file_target(Path::new("D:/wildcards/out.txt")).is_ok());
        assert!(text_file_target(Path::new("D:/wildcards/rules.YAML")).is_ok());
        for bad in [
            "C:/Users/me/AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup/x.bat",
            "D:/x.exe",
            "D:/x",
            "D:/x.txt.lnk",
        ] {
            assert!(text_file_target(Path::new(bad)).is_err(), "{bad}");
        }
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("looks.txt");
        std::fs::create_dir(&folder).unwrap();
        assert!(text_file_target(&folder).is_err());
    }

    #[test]
    fn filter_lists_stay_in_the_data_folder() {
        assert_eq!(
            filter_file_name("default_exact_exclusion.txt"),
            Ok("default_exact_exclusion.txt")
        );
        for bad in [
            "../x.txt",
            r"..\x.txt",
            "C:/x.txt",
            r"C:\Windows\x.txt",
            "sub/x.txt",
            "x.bat",
            "",
            "..",
        ] {
            assert!(filter_file_name(bad).is_err(), "{bad}");
        }
    }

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
            vec![
                "1girl, solo, outdoors".to_string(),
                "1girl, smile".to_string()
            ],
        );
    }

    #[test]
    fn dedup_lines_does_not_reorder_to_find_duplicates() {
        let lines = vec!["1girl, solo".to_string(), "solo, 1girl".to_string()];
        assert_eq!(dedup_lines(lines.clone()), lines);
    }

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
        assert_eq!(classify_nsfw_lines(&lines, &tags), vec![false, true, true]);
    }

    #[test]
    fn compare_tags_honours_preserve_order_and_emits_monotonic_progress() {
        let filter = WildcardFilter {
            preserve_order: true,
            drop_categories: Vec::new(),
            identity_groups: Vec::new(),
            ..WildcardFilter::default()
        };
        let events = Mutex::new(Vec::<f64>::new());
        let progress =
            FnProgress::new(|_: &str, pct: f64, _: &str| events.lock().unwrap().push(pct));
        let targets = vec![
            "zebra, 1girl, apple, solo".to_string(),
            "mango, 1girl, banana".to_string(),
        ];
        let comparison = vec!["1girl, solo".to_string()];

        let out = compare_tags(
            None,
            &DefaultMetadataSource::default(),
            None,
            &[],
            &targets,
            &[],
            &comparison,
            0.5,
            &filter,
            &progress,
        )
        .unwrap();

        assert_eq!(out, vec!["zebra, apple", "mango, banana"]);
        let pcts = events.into_inner().unwrap();
        assert_eq!(*pcts.last().unwrap(), 100.0);
        for w in pcts.windows(2) {
            assert!(w[1] >= w[0]);
        }
    }

    #[test]
    fn save_and_load_filter_file_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        save_filter_file(dir.path(), "custom.txt", "tag1\ntag2").unwrap();
        assert_eq!(
            load_filter_file(dir.path(), "custom.txt").unwrap(),
            "tag1\ntag2"
        );
        assert!(load_filter_file(dir.path(), "../escape.txt").is_err());
    }

    #[test]
    fn load_filter_file_anchors_to_app_data_and_exe_dir_not_cwd() {
        let app_dir = tempfile::tempdir().unwrap();
        let exe_dir = tempfile::tempdir().unwrap();
        let res_dir = exe_dir.path().join("resources");
        let ref_dir = exe_dir.path().join("reference");
        std::fs::create_dir_all(&res_dir).unwrap();
        std::fs::create_dir_all(&ref_dir).unwrap();

        std::fs::write(ref_dir.join("seed.txt"), "from_reference").unwrap();
        assert_eq!(
            load_filter_file_with_exe(app_dir.path(), Some(exe_dir.path()), "seed.txt").unwrap(),
            "from_reference"
        );

        std::fs::write(res_dir.join("seed.txt"), "from_resources").unwrap();
        assert_eq!(
            load_filter_file_with_exe(app_dir.path(), Some(exe_dir.path()), "seed.txt").unwrap(),
            "from_resources"
        );

        std::fs::write(exe_dir.path().join("seed.txt"), "from_exe").unwrap();
        assert_eq!(
            load_filter_file_with_exe(app_dir.path(), Some(exe_dir.path()), "seed.txt").unwrap(),
            "from_exe"
        );

        save_filter_file(app_dir.path(), "seed.txt", "from_appdata").unwrap();
        assert_eq!(
            load_filter_file_with_exe(app_dir.path(), Some(exe_dir.path()), "seed.txt").unwrap(),
            "from_appdata"
        );

        assert_eq!(
            load_filter_file_with_exe(app_dir.path(), None, "missing_only.txt").unwrap(),
            ""
        );
    }

    #[test]
    fn generate_wildcards_handles_simple_and_preserve_order() {
        let filter = WildcardFilter {
            preserve_order: true,
            drop_categories: Vec::new(),
            identity_groups: Vec::new(),
            ..WildcardFilter::default()
        };
        let prompts = vec![
            "zeta, alpha, <3, smile <lora:x:1.0>".to_string(),
            "zeta, alpha, <3, smile <lora:x:1.0>".to_string(),
        ];
        let out = generate_wildcards(
            None,
            &DefaultMetadataSource::default(),
            None,
            &[],
            &prompts,
            0.5,
            &filter,
            &NoopProgress,
        )
        .unwrap();
        assert_eq!(out, vec!["zeta, alpha, <3, smile, <lora:x:1.0>"]);
    }
}
