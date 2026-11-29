//! Unified Workshop batch pipeline (absorbs `src/api/wildcardPipeline.ts`).

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use chrono::Local;
use comfy_core::db::DbState;
use comfy_core::settings::{AppSettings, SETTINGS_FILE_NAME};
use serde::{Deserialize, Serialize};

use crate::nsfw::NsfwMatcher;
use crate::taxonomy::{
    classify_prompts, classify_registers, TaxonomyPreset, TaxonomySubset,
};
use crate::traits::{MetadataSource, ProgressSink};
use crate::workshop::ops::{atomic_write_text, dedup_lines, generate_wildcards, text_file_target};
use crate::workshop::types::WildcardFilter;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SeparationMode {
    #[default]
    All,
    Split,
    SfwOnly,
    NsfwOnly,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaneCounts {
    pub sfw: usize,
    pub nsfw: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkshopBatchRequest {
    pub source_folder: String,
    pub output_folder: String,
    #[serde(default)]
    pub recursive: bool,
    #[serde(default)]
    pub preset_name: String,
    /// Optional explicit preset; when `None`, resolved from `app_data_dir/settings.json`
    /// or `app_data_dir/classifier_presets/<preset_name>.json`.
    #[serde(default)]
    pub preset: Option<TaxonomyPreset>,
    /// Optional pre-loaded prompt list (skips DB extraction when supplied).
    #[serde(default)]
    pub prompts: Option<Vec<String>>,
    #[serde(default = "default_threshold")]
    pub workshop_threshold: f32,
    #[serde(default)]
    pub workshop_filter: WildcardFilter,
    #[serde(default)]
    pub remove_duplicates: bool,
    #[serde(default)]
    pub separation_mode: SeparationMode,
    #[serde(default)]
    pub nsfw_tags: Vec<String>,
    #[serde(default)]
    pub save_raw: bool,
    #[serde(default)]
    pub date_prefix: bool,
    /// Optional override for `"YYMMDD"` date prefix (primarily for deterministic tests).
    #[serde(default)]
    pub date_stamp_override: Option<String>,
}

fn default_threshold() -> f32 {
    0.5
}

pub type WorkshopBatchConfig = WorkshopBatchRequest;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkshopBatchResult {
    pub total_lines: usize,
    pub cleaned_lines: usize,
    pub saved_files: Vec<String>,
    pub lane_counts: Option<LaneCounts>,
    pub register_counts: Option<BTreeMap<String, usize>>,
}

struct Partition {
    category: String,
    indices: Vec<usize>,
}

fn sanitize_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "unnamed".to_string()
    } else {
        trimmed.to_string()
    }
}

fn resolve_preset(
    app_data_dir: Option<&Path>,
    preset_name: &str,
    explicit: Option<&TaxonomyPreset>,
) -> Result<TaxonomyPreset, String> {
    if let Some(p) = explicit {
        return Ok(p.clone());
    }
    if let Some(dir) = app_data_dir {
        let settings_path = dir.join(SETTINGS_FILE_NAME);
        if settings_path.exists() {
            if let Ok(bytes) = std::fs::read(&settings_path) {
                if let Ok(settings) = serde_json::from_slice::<AppSettings>(&bytes) {
                    if let Some(preset) =
                        TaxonomyPreset::from_classifier_settings(&settings.classifier, preset_name)
                    {
                        return Ok(preset);
                    }
                }
            }
        }
        if !preset_name.is_empty()
            && !preset_name.contains(['/', '\\', ':', '.'])
        {
            let legacy_path = dir
                .join("classifier_presets")
                .join(format!("{preset_name}.json"));
            if legacy_path.exists() {
                let bytes = std::fs::read(&legacy_path).map_err(|e| e.to_string())?;
                let preset = serde_json::from_slice::<TaxonomyPreset>(&bytes)
                    .map_err(|e| format!("Failed to parse preset '{preset_name}': {e}"))?;
                return Ok(preset);
            }
        }
    }
    Ok(TaxonomyPreset::default())
}

fn save_partition_subsets(
    results: &[&crate::taxonomy::TaxonomyResult],
    subsets: &[TaxonomySubset],
    output_folder: &Path,
    file_prefix: &str,
    remove_duplicates: bool,
) -> Result<Vec<String>, String> {
    let mut saved_files = Vec::new();
    let mut all_ids = Vec::new();
    let mut seen_ids = HashSet::new();
    for r in results {
        for d in &r.data {
            if seen_ids.insert(d.id) {
                all_ids.push(d.id);
            }
        }
    }

    for id in all_ids {
        let subset_name = if id == 0 {
            "unclassified".to_string()
        } else {
            subsets
                .iter()
                .find(|s| s.id == id)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| format!("group_{id}"))
        };

        let mut out_lines: Vec<String> = results
            .iter()
            .filter_map(|r| {
                r.data
                    .iter()
                    .find(|d| d.id == id)
                    .map(|d| d.matches.join(", "))
            })
            .filter(|l| !l.trim().is_empty())
            .collect();

        if remove_duplicates {
            out_lines = dedup_lines(out_lines);
        }
        if out_lines.is_empty() {
            continue;
        }

        let file_name = format!("{file_prefix}{}.txt", sanitize_name(&subset_name));
        let target = output_folder.join(file_name);
        let validated = text_file_target(&target)?;
        atomic_write_text(validated, &out_lines.join("\n"))?;
        saved_files.push(comfy_core::normalize_path(&validated.to_string_lossy()));
    }

    Ok(saved_files)
}

pub fn run_workshop_batch(
    db: Option<&DbState>,
    metadata: &dyn MetadataSource,
    app_data_dir: Option<&Path>,
    request: &WorkshopBatchRequest,
    progress: &dyn ProgressSink,
) -> Result<WorkshopBatchResult, String> {
    // Step 1: Extract prompts from DB (or supplied list)
    progress.emit_progress("pipeline-progress", 5.0, "Step 1/4: Extracting prompts...");
    let raw_lines = if let Some(prompts) = &request.prompts {
        prompts.clone()
    } else {
        let db = db.ok_or_else(|| "Database is required when prompts are not provided".to_string())?;
        db.read(|conn| {
            conn.get_all_prompts(&request.source_folder, request.recursive)
                .map_err(|e| e.to_string())
        })?
    };

    if raw_lines.is_empty() {
        return Err("No prompts found. Run a scan on the source folder first.".to_string());
    }

    // Step 2: Workshop filter/merge
    progress.emit_progress(
        "pipeline-progress",
        25.0,
        &format!("Step 2/4: Workshop filter ({} prompts)...", raw_lines.len()),
    );
    let cleaned_lines = generate_wildcards(
        db,
        metadata,
        app_data_dir,
        &[],
        &raw_lines,
        request.workshop_threshold,
        &request.workshop_filter,
        progress,
    )?;

    if cleaned_lines.is_empty() {
        return Err(
            "Workshop filter removed all prompts. Adjust threshold or filter settings.".to_string(),
        );
    }

    // Step 3: Load Tag Taxonomy preset
    progress.emit_progress(
        "pipeline-progress",
        55.0,
        &format!("Step 3/4: Loading preset '{}'...", request.preset_name),
    );
    let preset = resolve_preset(app_data_dir, &request.preset_name, request.preset.as_ref())?;

    // Step 4: Classify prompts through subset waterfall
    progress.emit_progress(
        "pipeline-progress",
        70.0,
        &format!("Step 4/4: Classifying {} prompts...", cleaned_lines.len()),
    );
    let results = classify_prompts(&cleaned_lines, &preset.subsets, &preset.word_groups);

    let out_dir = Path::new(&request.output_folder);
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;

    let date_part = if request.date_prefix {
        let stamp = request
            .date_stamp_override
            .clone()
            .unwrap_or_else(|| Local::now().format("%y%m%d").to_string());
        format!("{stamp}_")
    } else {
        String::new()
    };
    let prefix_for = |category: &str| format!("{date_part}{}_", sanitize_name(category));

    // Step 4a: Partition by registers (if present) or NSFW separation mode
    let mut partitions: Vec<Partition>;
    let mut lane_counts: Option<LaneCounts> = None;
    let mut register_counts: Option<BTreeMap<String, usize>> = None;

    if !preset.registers.is_empty() {
        let ids = classify_registers(&cleaned_lines, &preset.registers);
        partitions = Vec::with_capacity(preset.registers.len());
        let mut reg_map = BTreeMap::new();
        for reg in &preset.registers {
            let indices: Vec<usize> = (0..cleaned_lines.len())
                .filter(|&i| ids[i] == reg.id)
                .collect();
            reg_map.insert(reg.name.clone(), indices.len());
            partitions.push(Partition {
                category: reg.name.clone(),
                indices,
            });
        }
        register_counts = Some(reg_map);
    } else {
        let all_indices: Vec<usize> = (0..cleaned_lines.len()).collect();
        match request.separation_mode {
            SeparationMode::All => {
                partitions = vec![Partition {
                    category: "all".to_string(),
                    indices: all_indices,
                }];
            }
            mode => {
                let flags = NsfwMatcher::new(&request.nsfw_tags).classify_lines(&cleaned_lines);
                let sfw: Vec<usize> = all_indices.iter().copied().filter(|&i| !flags[i]).collect();
                let nsfw: Vec<usize> = all_indices.iter().copied().filter(|&i| flags[i]).collect();
                lane_counts = Some(LaneCounts {
                    sfw: sfw.len(),
                    nsfw: nsfw.len(),
                });
                partitions = match mode {
                    SeparationMode::SfwOnly => vec![Partition {
                        category: "sfw".to_string(),
                        indices: sfw,
                    }],
                    SeparationMode::NsfwOnly => vec![Partition {
                        category: "nsfw".to_string(),
                        indices: nsfw,
                    }],
                    SeparationMode::Split => vec![
                        Partition {
                            category: "sfw".to_string(),
                            indices: sfw,
                        },
                        Partition {
                            category: "nsfw".to_string(),
                            indices: nsfw,
                        },
                    ],
                    SeparationMode::All => unreachable!(),
                };
            }
        }
    }

    let mut saved_files = Vec::new();

    if request.save_raw {
        let raw_out = if request.remove_duplicates {
            dedup_lines(cleaned_lines.clone())
        } else {
            cleaned_lines.clone()
        };
        let raw_target = out_dir.join(format!("{date_part}raw.txt"));
        let validated = text_file_target(&raw_target)?;
        atomic_write_text(validated, &raw_out.join("\n"))?;
        saved_files.push(comfy_core::normalize_path(&validated.to_string_lossy()));
    }

    for part in &partitions {
        if part.indices.is_empty() {
            continue;
        }
        let part_results: Vec<&crate::taxonomy::TaxonomyResult> =
            part.indices.iter().map(|&i| &results[i]).collect();
        let written = save_partition_subsets(
            &part_results,
            &preset.subsets,
            out_dir,
            &prefix_for(&part.category),
            request.remove_duplicates,
        )?;
        saved_files.extend(written);
    }

    if saved_files.is_empty() {
        return Err(
            "Nothing to save — no prompts landed in any partition. Check the mode, registers, or NSFW keywords."
                .to_string(),
        );
    }

    progress.emit_progress("pipeline-progress", 100.0, "Complete");

    Ok(WorkshopBatchResult {
        total_lines: raw_lines.len(),
        cleaned_lines: cleaned_lines.len(),
        saved_files,
        lane_counts,
        register_counts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::taxonomy::{TaxonomyRegister, TaxonomyWordGroup};
    use crate::traits::{DefaultMetadataSource, NoopProgress};

    #[test]
    fn batch_pipeline_splits_sfw_nsfw_dedups_and_writes_raw() {
        let out_dir = tempfile::tempdir().unwrap();
        let filter = WildcardFilter {
            preserve_order: true,
            drop_categories: Vec::new(),
            identity_groups: Vec::new(),
            ..WildcardFilter::default()
        };
        let preset = TaxonomyPreset {
            subsets: vec![TaxonomySubset {
                id: 1,
                name: "Subject/Pose".to_string(),
                keywords: vec!["1girl".to_string(), "smile".to_string()],
                exclude_keywords: vec![],
            }],
            word_groups: vec![TaxonomyWordGroup::default()],
            registers: vec![],
        };
        let req = WorkshopBatchRequest {
            source_folder: String::new(),
            output_folder: out_dir.path().to_string_lossy().to_string(),
            recursive: false,
            preset_name: "default".to_string(),
            preset: Some(preset),
            prompts: Some(vec![
                "1girl, smile, blue dress".to_string(),
                "1girl, sex, nude".to_string(),
            ]),
            workshop_threshold: 0.5,
            workshop_filter: filter,
            remove_duplicates: true,
            separation_mode: SeparationMode::Split,
            nsfw_tags: vec!["sex".to_string(), "nude".to_string()],
            save_raw: true,
            date_prefix: true,
            date_stamp_override: Some("261129".to_string()),
        };

        let res = run_workshop_batch(
            None,
            &DefaultMetadataSource::default(),
            None,
            &req,
            &NoopProgress,
        )
        .unwrap();

        assert_eq!(res.total_lines, 2);
        assert_eq!(res.cleaned_lines, 2);
        assert_eq!(res.lane_counts, Some(LaneCounts { sfw: 1, nsfw: 1 }));
        assert!(out_dir.path().join("261129_raw.txt").exists());
        assert!(out_dir.path().join("261129_sfw_Subject_Pose.txt").exists());
        assert!(out_dir.path().join("261129_sfw_unclassified.txt").exists());
        assert!(out_dir.path().join("261129_nsfw_Subject_Pose.txt").exists());
        assert!(out_dir.path().join("261129_nsfw_unclassified.txt").exists());
    }

    #[test]
    fn batch_pipeline_partitions_by_registers_when_present() {
        let out_dir = tempfile::tempdir().unwrap();
        let filter = WildcardFilter {
            preserve_order: true,
            drop_categories: Vec::new(),
            identity_groups: Vec::new(),
            ..WildcardFilter::default()
        };
        let preset = TaxonomyPreset {
            subsets: vec![TaxonomySubset {
                id: 1,
                name: "Clothing".to_string(),
                keywords: vec!["dress".to_string()],
                exclude_keywords: vec![],
            }],
            word_groups: vec![],
            registers: vec![
                TaxonomyRegister {
                    id: 10,
                    name: "explicit".to_string(),
                    keywords: vec!["sex".to_string()],
                    exclude_keywords: vec![],
                    is_fallback: false,
                },
                TaxonomyRegister {
                    id: 20,
                    name: "daily".to_string(),
                    keywords: vec![],
                    exclude_keywords: vec![],
                    is_fallback: true,
                },
            ],
        };
        let req = WorkshopBatchRequest {
            source_folder: String::new(),
            output_folder: out_dir.path().to_string_lossy().to_string(),
            recursive: false,
            preset_name: "default".to_string(),
            preset: Some(preset),
            prompts: Some(vec![
                "1girl, dress, outdoors".to_string(),
                "1girl, sex, dress".to_string(),
            ]),
            workshop_threshold: 0.5,
            workshop_filter: filter,
            remove_duplicates: false,
            separation_mode: SeparationMode::Split,
            nsfw_tags: vec!["sex".to_string()],
            save_raw: false,
            date_prefix: false,
            date_stamp_override: None,
        };

        let res = run_workshop_batch(
            None,
            &DefaultMetadataSource::default(),
            None,
            &req,
            &NoopProgress,
        )
        .unwrap();

        assert!(res.lane_counts.is_none());
        let reg_counts = res.register_counts.unwrap();
        assert!(reg_counts.get("explicit") == Some(&1));
        assert_eq!(reg_counts.get("daily"), Some(&1));
        assert!(out_dir.path().join("explicit_Clothing.txt").exists());
        assert!(out_dir.path().join("daily_Clothing.txt").exists());
    }

    #[test]
    fn batch_pipeline_reads_from_db_state_wal_read_pool() {
        let app_dir = tempfile::tempdir().unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        let out_dir = tempfile::tempdir().unwrap();
        let db = DbState::open(app_dir.path()).unwrap();

        let img_path = src_dir.path().join("sample.png");
        let info = comfy_core::types::ImageInfo {
            path: comfy_core::normalize_path(&img_path.to_string_lossy()),
            name: "sample.png".to_string(),
            mtime: 100,
            size: 1024,
        };
        let meta = comfy_core::types::ImageMetadata {
            prompt: Some("1girl, smile, blue dress".to_string()),
            ..Default::default()
        };
        db.write(|conn| {
            conn.insert_images_batch(vec![(&info, meta)])
                .map_err(|e| e.to_string())
        })
        .unwrap();

        let filter = WildcardFilter {
            preserve_order: true,
            drop_categories: Vec::new(),
            identity_groups: Vec::new(),
            ..WildcardFilter::default()
        };
        let preset = TaxonomyPreset {
            subsets: vec![TaxonomySubset {
                id: 1,
                name: "Clothing".to_string(),
                keywords: vec!["dress".to_string()],
                exclude_keywords: vec![],
            }],
            word_groups: vec![],
            registers: vec![],
        };
        let req = WorkshopBatchRequest {
            source_folder: src_dir.path().to_string_lossy().to_string(),
            output_folder: out_dir.path().to_string_lossy().to_string(),
            recursive: true,
            preset_name: "default".to_string(),
            preset: Some(preset),
            prompts: None,
            workshop_threshold: 0.5,
            workshop_filter: filter,
            remove_duplicates: true,
            separation_mode: SeparationMode::SfwOnly,
            nsfw_tags: vec!["sex".to_string()],
            save_raw: false,
            date_prefix: false,
            date_stamp_override: None,
        };

        let res = run_workshop_batch(
            Some(&db),
            &DefaultMetadataSource::default(),
            Some(app_dir.path()),
            &req,
            &NoopProgress,
        )
        .unwrap();
        assert_eq!(res.total_lines, 1);
        assert_eq!(res.lane_counts, Some(LaneCounts { sfw: 1, nsfw: 0 }));
        assert!(out_dir.path().join("sfw_Clothing.txt").exists());
    }
}
