//! Thin async Tauri command wrappers over `crates/prompt-engine`.
//!
//! All disk/DB/CPU work is offloaded via `tokio::task::spawn_blocking` (or `.await` for
//! `tag_dict_download`), keeping Tauri's main thread and Tokio async workers non-blocking.

use std::collections::HashMap;
use std::path::Path;

use prompt_engine::pipeline::{self, WorkshopBatchRequest, WorkshopBatchResult};
use prompt_engine::recombine::benchmark::BuildOptions;
use prompt_engine::recombine::export::{ExportOptions, ExportResult};
use prompt_engine::recombine::ops::{
    BenchmarkBuild, ConflictRuleInfo, DecomposeResult, InjectionCandidate, InjectionNode,
    LexiconCatalog,
};
use prompt_engine::recombine::swap::{RecombineOptions, RecombineRunResult};
use prompt_engine::tagdict::{self, RuleCatalog, TagDictStatus, TagFacts};
use prompt_engine::taxonomy::{
    self, TaxonomyRegister, TaxonomyResult, TaxonomySubset, TaxonomyWordGroup,
};
use prompt_engine::traits::{DefaultMetadataSource, ProgressSink};
use prompt_engine::workshop;
use prompt_engine::WildcardFilter;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Window};

use crate::db::DbState;
use crate::settings_cmd::AppDataDir;

#[derive(Clone, Serialize)]
struct PipelineProgressPayload {
    pct: f64,
    stage: String,
}

struct TauriProgressSink(Window);

impl ProgressSink for TauriProgressSink {
    fn emit_progress(&self, event: &str, pct: f64, stage: &str) {
        if event == "workshop-progress" {
            let _ = self.0.emit(event, pct as f32);
        } else {
            let _ = self.0.emit(
                event,
                PipelineProgressPayload {
                    pct,
                    stage: stage.to_string(),
                },
            );
        }
    }
}

fn metadata_source() -> DefaultMetadataSource {
    DefaultMetadataSource {
        graph_fallback: comfy_core::metadata::graph_fallback_enabled(),
    }
}

#[tauri::command]
pub async fn classify_prompts_command(
    lines: Vec<String>,
    subsets: Vec<TaxonomySubset>,
    word_groups: Vec<TaxonomyWordGroup>,
) -> Result<Vec<TaxonomyResult>, String> {
    tokio::task::spawn_blocking(move || taxonomy::classify_prompts(&lines, &subsets, &word_groups))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn classify_registers_command(
    lines: Vec<String>,
    registers: Vec<TaxonomyRegister>,
) -> Result<Vec<u64>, String> {
    tokio::task::spawn_blocking(move || taxonomy::classify_registers(&lines, &registers))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn classify_nsfw_lines(
    lines: Vec<String>,
    tags: Vec<String>,
) -> Result<Vec<bool>, String> {
    tokio::task::spawn_blocking(move || workshop::ops::classify_nsfw_lines(&lines, &tags))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn get_tag_counts(
    app: AppHandle,
    paths: Vec<String>,
) -> Result<HashMap<String, u32>, String> {
    tokio::task::spawn_blocking(move || {
        let meta = metadata_source();
        workshop::ops::get_tag_counts(Some(&*app.state::<DbState>()), &meta, &paths)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn generate_wildcards(
    app: AppHandle,
    window: Window,
    paths: Vec<String>,
    prompts: Vec<String>,
    threshold: f32,
    filter: WildcardFilter,
) -> Result<Vec<String>, String> {
    let dir = app.state::<AppDataDir>().0.clone();
    tokio::task::spawn_blocking(move || {
        let meta = metadata_source();
        let sink = TauriProgressSink(window);
        workshop::ops::generate_wildcards(
            Some(&*app.state::<DbState>()),
            &meta,
            Some(&dir),
            &paths,
            &prompts,
            threshold,
            &filter,
            &sink,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn compare_tags(
    app: AppHandle,
    window: Window,
    target_paths: Vec<String>,
    target_prompts: Vec<String>,
    comparison_paths: Vec<String>,
    comparison_prompts: Vec<String>,
    threshold: f32,
    filter: WildcardFilter,
) -> Result<Vec<String>, String> {
    let dir = app.state::<AppDataDir>().0.clone();
    tokio::task::spawn_blocking(move || {
        let meta = metadata_source();
        let sink = TauriProgressSink(window);
        workshop::ops::compare_tags(
            Some(&*app.state::<DbState>()),
            &meta,
            Some(&dir),
            &target_paths,
            &target_prompts,
            &comparison_paths,
            &comparison_prompts,
            threshold,
            &filter,
            &sink,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn expand_wildcards(wildcards: Vec<String>) -> Result<Vec<String>, String> {
    tokio::task::spawn_blocking(move || workshop::ops::expand_wildcards(&wildcards, None))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn save_to_file(path: String, content: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || workshop::ops::save_to_file(Path::new(&path), &content))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn pipeline_save_file(path: String, content: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        workshop::ops::pipeline_save_file(Path::new(&path), &content)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn read_filter_file(app: AppHandle, name: String) -> Result<String, String> {
    let dir = app.state::<AppDataDir>().0.clone();
    tokio::task::spawn_blocking(move || workshop::ops::load_filter_file(&dir, &name))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn write_filter_file(
    app: AppHandle,
    name: String,
    content: String,
) -> Result<(), String> {
    let dir = app.state::<AppDataDir>().0.clone();
    tokio::task::spawn_blocking(move || workshop::ops::save_filter_file(&dir, &name, &content))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn tag_dict_status(app: AppHandle) -> Result<TagDictStatus, String> {
    let dir = app.state::<AppDataDir>().0.clone();
    tokio::task::spawn_blocking(move || tagdict::tag_dict_status(&dir))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn tag_dict_download(app: AppHandle) -> Result<TagDictStatus, String> {
    let dir = app.state::<AppDataDir>().0.clone();
    tagdict::tag_dict_download(&dir).await
}

#[tauri::command]
pub async fn tag_dict_classify(
    app: AppHandle,
    tags: Vec<String>,
) -> Result<Vec<TagFacts>, String> {
    let dir = app.state::<AppDataDir>().0.clone();
    tokio::task::spawn_blocking(move || tagdict::tag_dict_classify(&dir, tags))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn tag_rule_catalog() -> Result<RuleCatalog, String> {
    tokio::task::spawn_blocking(tagdict::tag_rule_catalog)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn recombine_lexicon_catalog(app: AppHandle) -> Result<LexiconCatalog, String> {
    let dir = app.state::<AppDataDir>().0.clone();
    tokio::task::spawn_blocking(move || prompt_engine::recombine::ops::recombine_lexicon_catalog(&dir))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn recombine_decompose(
    app: AppHandle,
    prompts: Vec<String>,
) -> Result<Vec<DecomposeResult>, String> {
    let dir = app.state::<AppDataDir>().0.clone();
    tokio::task::spawn_blocking(move || {
        prompt_engine::recombine::ops::recombine_decompose(&dir, prompts)
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn recombine_conflict_rules() -> Result<Vec<ConflictRuleInfo>, String> {
    tokio::task::spawn_blocking(prompt_engine::recombine::ops::recombine_conflict_rules)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn recombine_run(
    app: AppHandle,
    corpus_lines: Vec<String>,
    options: RecombineOptions,
) -> Result<RecombineRunResult, String> {
    let dir = app.state::<AppDataDir>().0.clone();
    tokio::task::spawn_blocking(move || {
        prompt_engine::recombine::ops::recombine_run(&dir, corpus_lines, options)
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn recombine_detect_injections(
    app: AppHandle,
    corpus_lines: Vec<String>,
    min_share: f32,
) -> Result<Vec<InjectionCandidate>, String> {
    let dir = app.state::<AppDataDir>().0.clone();
    tokio::task::spawn_blocking(move || {
        prompt_engine::recombine::ops::recombine_detect_injections(&dir, corpus_lines, min_share)
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn recombine_workflow_injections(
    folder: String,
    recursive: bool,
    sample: usize,
) -> Result<Vec<InjectionNode>, String> {
    tokio::task::spawn_blocking(move || {
        let meta = metadata_source();
        prompt_engine::recombine::ops::recombine_workflow_injections_with_source(
            &folder, recursive, sample, &meta,
        )
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn recombine_export_rules(
    app: AppHandle,
    options: ExportOptions,
) -> Result<ExportResult, String> {
    let dir = app.state::<AppDataDir>().0.clone();
    tokio::task::spawn_blocking(move || {
        prompt_engine::recombine::ops::recombine_export_rules(&dir, options)
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn recombine_benchmark_build(
    app: AppHandle,
    options: BuildOptions,
) -> Result<BenchmarkBuild, String> {
    let dir = app.state::<AppDataDir>().0.clone();
    tokio::task::spawn_blocking(move || {
        let meta = metadata_source();
        prompt_engine::recombine::ops::recombine_benchmark_build_with_source(&dir, options, &meta)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_workshop_batch(
    app: AppHandle,
    window: Window,
    request: WorkshopBatchRequest,
) -> Result<WorkshopBatchResult, String> {
    let dir = app.state::<AppDataDir>().0.clone();
    tokio::task::spawn_blocking(move || {
        let meta = metadata_source();
        let sink = TauriProgressSink(window);
        pipeline::run_workshop_batch(
            Some(&*app.state::<DbState>()),
            &meta,
            Some(&dir),
            &request,
            &sink,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn compute_reach(unique_tags: Vec<String>) -> Result<HashMap<String, usize>, String> {
    tokio::task::spawn_blocking(move || workshop::compute_reach(&unique_tags))
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn compute_reach_command_runs_off_worker_and_matches_core() {
        let out = compute_reach(vec![
            "hair".to_string(),
            "long hair".to_string(),
            "blue hair".to_string(),
        ])
        .await
        .unwrap();
        assert_eq!(out.get("hair").copied(), Some(3));
        assert_eq!(out.get("long hair").copied(), Some(1));
    }

    #[tokio::test]
    async fn classify_nsfw_and_taxonomy_commands_work_async() {
        let flags = classify_nsfw_lines(
            vec!["1girl, smile".to_string(), "1girl, nude".to_string()],
            vec!["nude".to_string()],
        )
        .await
        .unwrap();
        assert_eq!(flags, vec![false, true]);

        let catalog = tag_rule_catalog().await.unwrap();
        assert!(!catalog.categories.is_empty());
    }
}
