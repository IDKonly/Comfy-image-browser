"""Tier 3 E2E pairwise cross-feature tests: Prompt Studio, AI Composer, Mobile & GPUI pairs."""

from __future__ import annotations

import hashlib
import http.client
import json
import os
import re
import sqlite3
import subprocess
import sys
import time
import unittest
import urllib.parse
from pathlib import Path
from typing import Any

from tests.e2e.fixtures.generator import (
    itxt_chunk,
    make_a1111_png,
    make_comfy_png,
    make_png,
)
from tests.e2e.fixtures.sample_prompts import TAXONOMY_PRESETS, WORKSHOP_RULES
from tests.e2e.lib.oracles import (
    ImageOracle,
    MobileFeedClient,
    SettingsOracle,
    SqliteV3Oracle,
)
from tests.e2e.lib.targets import TargetRegistry
from tests.e2e.lib.workspace import TempWorkspace, alloc_port, e2e_test
from tests.e2e.tier1.test_fa5_workshop_batch import (
    SAMPLE_TAG_DICT_CSV,
    require_prompt_engine,
)
from tests.e2e.tier1.test_fa7_ai_composer_ml import (
    _seed_synthetic_suite,
    _start_mock_comfyui,
    _v3_data_dir,
)
from tests.e2e.tier1.test_fa8_mobile_nas_feed import _start_nas_feed
from tests.e2e.tier2.test_fa8_mobile_nas_feed_edge import _CdpClient


def _build_tier34_rust_probe_source() -> str:
    """Multi-op Rust probe linking `comfy-core` + `prompt-engine` for Tier 3 & Tier 4 tests."""
    return r'''
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use comfy_core::db::DbState;
use comfy_core::file_ops::{delete_to_trash, move_to_keep};
use comfy_core::metadata::extract_metadata;
use comfy_core::secrets::{MemoryKeyringBackend, SecretStore};
use comfy_core::settings::SettingsStore;
use comfy_core::types::{ImageInfo, ImageMetadata};
use prompt_engine::composer::{
    AiComposerService, ComfySendRequest, ComposerConfig, ProduceRequest,
};
use prompt_engine::ml_bridge::{MlWorkerClient, MlWorkerConfig};
use prompt_engine::pipeline::{run_workshop_batch, SeparationMode, WorkshopBatchRequest};
use prompt_engine::recombine::export::{ColourSource, Dialect, ExportOptions, Mode, OnUnexportable};
use prompt_engine::recombine::ops::{recombine_export_rules, recombine_run};
use prompt_engine::recombine::swap::RecombineOptions;
use prompt_engine::tagdict;
use prompt_engine::taxonomy::{classify_prompts, classify_registers, TaxonomyPreset, TaxonomyRegister};
use prompt_engine::traits::{DefaultMetadataSource, NoopProgress};
use prompt_engine::v3_store;
use prompt_engine::workshop::expansion::expand_single_line;
use prompt_engine::workshop::ops::{compare_tags, generate_wildcards};
use prompt_engine::workshop::WildcardFilter;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

fn seed_db_images_from_paths(db: &DbState, paths: &[String]) {
    let mut rows: Vec<(ImageInfo, ImageMetadata, u32, u32)> = Vec::new();
    for raw_path in paths {
        let p = Path::new(raw_path);
        if !p.is_file() {
            continue;
        }
        let extracted = extract_metadata(p).unwrap_or_default();
        let fs_meta = fs::metadata(p).ok();
        let mtime = fs_meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let size = fs_meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let info = ImageInfo {
            path: comfy_core::normalize_path(raw_path),
            name,
            mtime,
            size,
        };
        rows.push((info, extracted.metadata, extracted.width, extracted.height));
    }
    if !rows.is_empty() {
        db.write(|conn| {
            let refs: Vec<(&ImageInfo, ImageMetadata, u32, u32)> = rows
                .iter()
                .map(|(i, m, w, h)| (i, m.clone(), *w, *h))
                .collect();
            conn.insert_images_batch_with_dims(refs)
                .map_err(|e| e.to_string())
        })
        .expect("insert_images_batch_with_dims");
    }
}

fn write_tag_dict(app_data_dir: &Path, csv: Option<&str>) {
    tagdict::clear_cache();
    if let Some(content) = csv {
        let p = tagdict::dict_path(app_data_dir);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create tags dir");
        }
        fs::write(&p, content).expect("write danbooru.csv");
    }
}

fn main() {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input).expect("read stdin");
    let req: Value = serde_json::from_str(&input).expect("parse request JSON");
    let op = req["op"].as_str().unwrap_or("");
    let payload = &req["payload"];

    let result = match op {
        "t3_09_migration_to_batch" => {
            let app_data = Path::new(payload["app_data_dir"].as_str().unwrap());
            let out_dir = Path::new(payload["output_dir"].as_str().unwrap());
            let prompts: Vec<String> = serde_json::from_value(payload["prompts"].clone()).unwrap();

            let secrets = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
            let store = SettingsStore::load_or_init(app_data, &[], &secrets)
                .expect("SettingsStore::load_or_init");
            let settings = store.get();
            assert!(settings.migrated_sources.backend_legacy_v1);
            assert!(settings.classifier.presets.contains_key("studio_batch"));

            let batch_req = WorkshopBatchRequest {
                source_folder: String::new(),
                output_folder: out_dir.to_string_lossy().into_owned(),
                recursive: false,
                preset_name: "studio_batch".to_string(),
                preset: None,
                prompts: Some(prompts),
                workshop_threshold: settings.workshop.threshold,
                workshop_filter: settings.workshop.filter.clone(),
                remove_duplicates: true,
                separation_mode: SeparationMode::Split,
                nsfw_tags: vec!["nsfw".into(), "nude".into(), "explicit".into()],
                save_raw: true,
                date_prefix: false,
                date_stamp_override: None,
            };
            let res = run_workshop_batch(
                None,
                &DefaultMetadataSource::default(),
                Some(app_data),
                &batch_req,
                &NoopProgress,
            )
            .expect("run_workshop_batch");
            json!({
                "migrated": settings.migrated_sources.backend_legacy_v1,
                "exactMatch": settings.workshop.filter.exact_match,
                "exceptions": settings.workshop.filter.exceptions,
                "batch": res,
            })
        }
        "t3_10_v3_db_batch_and_compare" => {
            let app_data = Path::new(payload["app_data_dir"].as_str().unwrap());
            let src_dir = Path::new(payload["source_folder"].as_str().unwrap());
            let out_dir = Path::new(payload["output_dir"].as_str().unwrap());
            let paths: Vec<String> = serde_json::from_value(payload["paths"].clone()).unwrap();
            let preset: TaxonomyPreset = serde_json::from_value(payload["preset"].clone()).unwrap();

            let db = DbState::open(app_data).expect("DbState::open");
            seed_db_images_from_paths(&db, &paths);

            let mut filter = WildcardFilter::default();
            filter.preserve_order = true;
            filter.drop_categories.clear();
            filter.identity_groups.clear();

            let batch_req = WorkshopBatchRequest {
                source_folder: src_dir.to_string_lossy().into_owned(),
                output_folder: out_dir.to_string_lossy().into_owned(),
                recursive: false,
                preset_name: "inline".to_string(),
                preset: Some(preset),
                prompts: None,
                workshop_threshold: 0.5,
                workshop_filter: filter.clone(),
                remove_duplicates: true,
                separation_mode: SeparationMode::All,
                nsfw_tags: vec![],
                save_raw: true,
                date_prefix: false,
                date_stamp_override: None,
            };
            let batch_res = run_workshop_batch(
                Some(&db),
                &DefaultMetadataSource::default(),
                Some(app_data),
                &batch_req,
                &NoopProgress,
            )
            .expect("run_workshop_batch from DB");

            let mut enh_filter = filter.clone();
            enh_filter.use_enhanced = true;
            let cmp_lines = compare_tags(
                Some(&db),
                &DefaultMetadataSource::default(),
                Some(app_data),
                &paths,
                &[],
                &[],
                &["outdoors".to_string()],
                0.5,
                &enh_filter,
                &NoopProgress,
            )
            .expect("compare_tags");

            json!({
                "batch": batch_res,
                "compareLines": cmp_lines,
            })
        }
        "t3_11_workshop_taxonomy_recombine" => {
            let app_data = Path::new(payload["app_data_dir"].as_str().unwrap());
            write_tag_dict(app_data, payload["tag_dict_csv"].as_str());

            let filter: WildcardFilter = serde_json::from_value(payload["filter"].clone()).unwrap();
            let prompts: Vec<String> = serde_json::from_value(payload["prompts"].clone()).unwrap();
            let preset: TaxonomyPreset = serde_json::from_value(payload["preset"].clone()).unwrap();
            let rec_opts: RecombineOptions = serde_json::from_value(payload["recombine_options"].clone()).unwrap();

            let cleaned = generate_wildcards(
                None,
                &DefaultMetadataSource::default(),
                Some(app_data),
                &[],
                &prompts,
                0.5,
                &filter,
                &NoopProgress,
            )
            .expect("generate_wildcards");

            let expanded: Vec<String> = cleaned
                .iter()
                .flat_map(|line| expand_single_line(line))
                .collect();

            let classified = classify_prompts(&expanded, &preset.subsets, &preset.word_groups);
            let register_ids = classify_registers(&expanded, &preset.registers);
            let rec_res = recombine_run(app_data, expanded.clone(), rec_opts);
            let rec_prompts: Vec<String> = rec_res.prompts.into_iter().map(|p| p.text).collect();

            json!({
                "cleaned": cleaned,
                "expanded": expanded,
                "classified": classified,
                "registerIds": register_ids,
                "recombined": rec_prompts,
                "stats": rec_res.stats,
            })
        }
        "t3_12_composer_ssot_produce_and_screen" => {
            let app_data = PathBuf::from(payload["app_data_dir"].as_str().unwrap());
            let data_dir = PathBuf::from(payload["data_dir"].as_str().unwrap());
            let kb_dir = PathBuf::from(payload["kb_dir"].as_str().unwrap());
            let tools_dir = PathBuf::from(payload["tools_dir"].as_str().unwrap());
            let python = payload["python"].as_str().map(String::from);
            let filter: WildcardFilter = serde_json::from_value(payload["filter"].clone()).unwrap();
            let explicit_ban = payload["explicit_ban"].as_str().unwrap_or("").to_string();
            let screen_tags: Vec<String> = serde_json::from_value(payload["screen_tags"].clone()).unwrap();

            let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
            rt.block_on(async {
                let svc = AiComposerService::new(ComposerConfig {
                    app_data_dir: app_data,
                    data_dir: Some(data_dir),
                    kb_dir: Some(kb_dir),
                    tools_dir: Some(tools_dir),
                    python_override: python,
                    comfy_output_dir: None,
                    idle_unload_secs: Some(60.0),
                    default_template_dir: None,
                    unload_ml_vram_before_comfy: true,
                    query_gpu_in_monitor: false,
                    ml_request_timeout: Some(Duration::from_secs(60)),
                    ..Default::default()
                });

                let prod = svc
                    .produce(
                        ProduceRequest {
                            count: 6,
                            pair_share: 0.0,
                            explore: 0.0,
                            anti_near: true,
                            character: String::new(),
                            must: "smile".to_string(),
                            ban: explicit_ban,
                            boost: String::new(),
                            workshop_filter: Some(filter.clone()),
                            device: Some("cpu".to_string()),
                            seed: Some(42),
                            no_ledger: Some(true),
                        },
                        None,
                        CancellationToken::new(),
                    )
                    .await
                    .expect("AiComposerService::produce");

                let screened = svc.screen_prompt_tags(&screen_tags, Some(&filter));
                let _ = svc.shutdown_ml().await;

                json!({
                    "effectiveBans": prod.effective_bans,
                    "prompts": prod.prompts,
                    "bannedTags": screened.banned_tags,
                    "cleanTags": screened.clean_tags,
                })
            })
        }
        "t3_13_trailing_png_comfy_send_and_unload" => {
            let app_data = PathBuf::from(payload["app_data_dir"].as_str().unwrap());
            let data_dir = PathBuf::from(payload["data_dir"].as_str().unwrap());
            let kb_dir = PathBuf::from(payload["kb_dir"].as_str().unwrap());
            let tools_dir = PathBuf::from(payload["tools_dir"].as_str().unwrap());
            let python = payload["python"].as_str().map(String::from);
            let comfy_url = payload["comfy_url"].as_str().unwrap().to_string();
            let template_path = PathBuf::from(payload["template_path"].as_str().unwrap());
            let prompts: Vec<String> = serde_json::from_value(payload["prompts"].clone()).unwrap();

            let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
            rt.block_on(async {
                let svc = AiComposerService::new(ComposerConfig {
                    app_data_dir: app_data,
                    data_dir: Some(data_dir),
                    kb_dir: Some(kb_dir),
                    tools_dir: Some(tools_dir),
                    python_override: python,
                    comfy_output_dir: None,
                    idle_unload_secs: Some(60.0),
                    default_template_dir: None,
                    unload_ml_vram_before_comfy: true,
                    query_gpu_in_monitor: false,
                    ml_request_timeout: Some(Duration::from_secs(60)),
                    ..Default::default()
                });

                let prod = svc
                    .produce(
                        ProduceRequest {
                            count: 4,
                            pair_share: 0.0,
                            device: Some("cpu".to_string()),
                            seed: Some(123),
                            no_ledger: Some(true),
                            ..Default::default()
                        },
                        None,
                        CancellationToken::new(),
                    )
                    .await
                    .expect("produce before comfy_send");
                let status_before = svc.ml_status().await.expect("ml_status before");

                let send_res = svc
                    .comfy_send(
                        ComfySendRequest {
                            prompts,
                            url: Some(comfy_url),
                            template: Some(template_path),
                            subfolder: Some("auto screening/v3auto/test".to_string()),
                            width: Some(896),
                            height: Some(1152),
                            seed_base: Some(42),
                            unload_ml_vram: Some(true),
                            ..Default::default()
                        },
                        None,
                        CancellationToken::new(),
                    )
                    .await
                    .expect("comfy_send");
                let status_after = svc.ml_status().await.expect("ml_status after");
                let _ = svc.shutdown_ml().await;

                json!({
                    "producedCount": prod.count,
                    "statusBefore": status_before,
                    "statusAfter": status_after,
                    "sendResult": send_res,
                })
            })
        }
        "t3_14_recombine_screen_export_and_v3_store_loop" => {
            let app_data = PathBuf::from(payload["app_data_dir"].as_str().unwrap());
            let data_dir = PathBuf::from(payload["data_dir"].as_str().unwrap());
            let comfy_db_dir = PathBuf::from(payload["comfy_db_dir"].as_str().unwrap());
            let out_dir = PathBuf::from(payload["comfy_output_dir"].as_str().unwrap());
            let sorted_folder = payload["sorted_folder"].as_str().unwrap().to_string();
            let image_paths: Vec<String> = serde_json::from_value(payload["image_paths"].clone()).unwrap();
            let filter: WildcardFilter = serde_json::from_value(payload["filter"].clone()).unwrap();
            let screen_tags: Vec<String> = serde_json::from_value(payload["screen_tags"].clone()).unwrap();
            write_tag_dict(&app_data, payload["tag_dict_csv"].as_str());

            let exp_base = recombine_export_rules(
                &app_data,
                ExportOptions {
                    dialect: Dialect::Extended,
                    mode: Mode::Explicit,
                    colours: ColourSource::All,
                    on_unexportable: OnUnexportable::Degrade,
                    min_tag_count: 1,
                    include_disabled: false,
                    include_comments: true,
                    disabled_rules: vec![],
                    enabled_extra_rules: vec![],
                },
            );
            let exp_extra = recombine_export_rules(
                &app_data,
                ExportOptions {
                    dialect: Dialect::Extended,
                    mode: Mode::Explicit,
                    colours: ColourSource::All,
                    on_unexportable: OnUnexportable::Degrade,
                    min_tag_count: 1,
                    include_disabled: false,
                    include_comments: true,
                    disabled_rules: vec![],
                    enabled_extra_rules: vec!["framing.from-behind".to_string()],
                },
            );

            let db_state = DbState::open(&comfy_db_dir).expect("open comfy db");
            seed_db_images_from_paths(&db_state, &image_paths);
            let comfy_db_path = comfy_db_dir.join(comfy_core::db::DB_FILE_NAME);
            let read_prompts = v3_store::read_comfyview_prompts(Some(&comfy_db_path), None)
                .expect("read_comfyview_prompts");

            // Point python_override to a nonexistent path to guarantee 0 Python processes spawn
            let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
            let (screened, mark_res, retrain_st, mon) = rt.block_on(async {
                let svc = AiComposerService::new(ComposerConfig {
                    app_data_dir: app_data,
                    data_dir: Some(data_dir),
                    kb_dir: None,
                    tools_dir: None,
                    python_override: Some(r"Z:\nonexistent\python_forbidden.exe".to_string()),
                    comfy_output_dir: Some(out_dir),
                    idle_unload_secs: None,
                    default_template_dir: None,
                    unload_ml_vram_before_comfy: true,
                    query_gpu_in_monitor: false,
                    ml_request_timeout: None,
                    ..Default::default()
                });
                let screened = svc.screen_prompt_tags(&screen_tags, Some(&filter));
                let mark_res = svc
                    .mark_sorted_folder(&sorted_folder, true)
                    .await
                    .expect("mark_sorted_folder");
                let retrain_st = svc.retrain_status().await.expect("retrain_status");
                let mon = svc.monitor_snapshot().await.expect("monitor_snapshot");
                (screened, mark_res, retrain_st, mon)
            });

            json!({
                "baseRulesWritten": exp_base.rules_written,
                "extraRulesWritten": exp_extra.rules_written,
                "readPromptCount": read_prompts.len(),
                "screened": screened,
                "mark": mark_res,
                "retrainStatus": retrain_st,
                "monitor": mon,
            })
        }
        "t4_03_prompt_studio_authoring" => {
            let app_data = Path::new(payload["app_data_dir"].as_str().unwrap());
            let src_dir = Path::new(payload["source_folder"].as_str().unwrap());
            let out_dir = Path::new(payload["output_dir"].as_str().unwrap());
            let paths: Vec<String> = serde_json::from_value(payload["paths"].clone()).unwrap();
            let rec_opts: RecombineOptions = serde_json::from_value(payload["recombine_options"].clone()).unwrap();
            write_tag_dict(app_data, payload["tag_dict_csv"].as_str());

            let secrets = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
            let store = SettingsStore::load_or_init(app_data, &[], &secrets)
                .expect("load settings.json");
            let settings_patch = payload["settings_patch"].clone();
            let settings = store.patch(settings_patch).expect("patch settings");

            let db = DbState::open(app_data).expect("DbState::open");
            seed_db_images_from_paths(&db, &paths);

            let batch_req = WorkshopBatchRequest {
                source_folder: src_dir.to_string_lossy().into_owned(),
                output_folder: out_dir.to_string_lossy().into_owned(),
                recursive: false,
                preset_name: "studio".to_string(),
                preset: None,
                prompts: None,
                workshop_threshold: settings.workshop.threshold,
                workshop_filter: settings.workshop.filter.clone(),
                remove_duplicates: true,
                separation_mode: SeparationMode::Split,
                nsfw_tags: vec!["nsfw".into(), "nude".into(), "explicit".into()],
                save_raw: true,
                date_prefix: true,
                date_stamp_override: Some("261129".to_string()),
            };
            let batch_res = run_workshop_batch(
                Some(&db),
                &DefaultMetadataSource::default(),
                Some(app_data),
                &batch_req,
                &NoopProgress,
            )
            .expect("run_workshop_batch");

            let sfw_raw = fs::read_to_string(out_dir.join("261129_raw.txt")).expect("read raw.txt");
            let corpus_lines: Vec<String> = sfw_raw
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();

            let preset = TaxonomyPreset::from_classifier_settings(&settings.classifier, "studio")
                .expect("studio preset from settings");
            let classified = classify_prompts(&corpus_lines, &preset.subsets, &preset.word_groups);
            let registers: Vec<TaxonomyRegister> =
                serde_json::from_value(payload["registers"].clone()).unwrap_or_default();
            let register_ids = classify_registers(&corpus_lines, &registers);

            let rec_res = recombine_run(app_data, corpus_lines.clone(), rec_opts);
            let rec_prompts: Vec<String> = rec_res.prompts.into_iter().map(|p| p.text).collect();

            let exp_base = recombine_export_rules(
                app_data,
                ExportOptions {
                    dialect: Dialect::Extended,
                    mode: Mode::Explicit,
                    colours: ColourSource::All,
                    on_unexportable: OnUnexportable::Degrade,
                    min_tag_count: 1,
                    include_disabled: false,
                    include_comments: true,
                    disabled_rules: vec![],
                    enabled_extra_rules: vec![],
                },
            );
            let exp_extra = recombine_export_rules(
                app_data,
                ExportOptions {
                    dialect: Dialect::Extended,
                    mode: Mode::Explicit,
                    colours: ColourSource::All,
                    on_unexportable: OnUnexportable::Degrade,
                    min_tag_count: 1,
                    include_disabled: false,
                    include_comments: true,
                    disabled_rules: vec![],
                    enabled_extra_rules: vec!["framing.from-behind".to_string()],
                },
            );

            json!({
                "batch": batch_res,
                "classified": classified,
                "registerIds": register_ids,
                "recombined": rec_prompts,
                "baseRulesWritten": exp_base.rules_written,
                "extraRulesWritten": exp_extra.rules_written,
            })
        }
        "t4_04_resident_worker_lifecycle" => {
            let app_data = PathBuf::from(payload["app_data_dir"].as_str().unwrap());
            let data_dir = PathBuf::from(payload["data_dir"].as_str().unwrap());
            let kb_dir = PathBuf::from(payload["kb_dir"].as_str().unwrap());
            let tools_dir = PathBuf::from(payload["tools_dir"].as_str().unwrap());
            let python = payload["python"].as_str().map(String::from);
            let snapshot_name = payload["snapshot_name"].as_str().unwrap().to_string();
            let filter: WildcardFilter = serde_json::from_value(payload["filter"].clone()).unwrap();

            let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
            rt.block_on(async {
                let ml_client = Arc::new(MlWorkerClient::new(MlWorkerConfig {
                    python,
                    tools_dir: Some(tools_dir),
                    idle_unload: Some(Duration::from_secs(1)),
                    request_timeout: Duration::from_secs(90),
                    custom_args: None,
                    ..Default::default()
                }));
                let svc = Arc::new(AiComposerService::with_ml_client(
                    ComposerConfig {
                        app_data_dir: app_data,
                        data_dir: Some(data_dir),
                        kb_dir: Some(kb_dir),
                        tools_dir: None,
                        python_override: None,
                        comfy_output_dir: None,
                        idle_unload_secs: Some(1.0),
                        default_template_dir: None,
                        unload_ml_vram_before_comfy: true,
                        query_gpu_in_monitor: false,
                        ml_request_timeout: Some(Duration::from_secs(90)),
                        ..Default::default()
                    },
                    Arc::clone(&ml_client),
                ));

                // 1. Produce with Workshop filter minus exceptions
                let ping1 = ml_client.ping().await.expect("ping 1");
                let pid1 = ping1["pid"].as_u64().expect("pid 1");
                let prod1 = svc
                    .produce(
                        ProduceRequest {
                            count: 8,
                            pair_share: 0.0,
                            explore: 0.0,
                            anti_near: true,
                            must: "smile".into(),
                            ban: "classroom".into(),
                            workshop_filter: Some(filter.clone()),
                            device: Some("cpu".into()),
                            seed: Some(101),
                            no_ledger: Some(true),
                            ..Default::default()
                        },
                        None,
                        CancellationToken::new(),
                    )
                    .await
                    .expect("produce 1");
                let status_loaded = svc.ml_status().await.expect("status loaded");

                // 2. Wait for idle VRAM unload watchdog (1s timeout) and verify empty loaded list
                let mut status_idle = json!({});
                let mut unloaded_ok = false;
                for _ in 0..24 {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    status_idle = svc.ml_status().await.expect("status idle");
                    if status_idle
                        .get("loaded")
                        .and_then(|v| v.as_array())
                        .is_some_and(|a| a.is_empty())
                    {
                        unloaded_ok = true;
                        break;
                    }
                }
                assert!(unloaded_ok, "Idle VRAM unload did not trigger: {status_idle}");

                // 3. Reload transparently on the exact same resident PID
                let prod2 = svc
                    .produce(
                        ProduceRequest {
                            count: 4,
                            pair_share: 0.0,
                            device: Some("cpu".into()),
                            seed: Some(202),
                            no_ledger: Some(true),
                            ..Default::default()
                        },
                        None,
                        CancellationToken::new(),
                    )
                    .await
                    .expect("produce 2 reload");
                let ping2 = ml_client.ping().await.expect("ping 2");
                let pid2 = ping2["pid"].as_u64().expect("pid 2");
                assert_eq!(pid1, pid2, "Resident worker PID changed across idle unload/reload");

                // 4. Start slow produce(count=2000) and immediately trigger Win32 Job Object cancel
                let svc_bg = Arc::clone(&svc);
                let bg_handle = tokio::spawn(async move {
                    svc_bg
                        .produce(
                            ProduceRequest {
                                count: 2000,
                                pair_share: 0.5,
                                device: Some("cpu".into()),
                                seed: Some(303),
                                no_ledger: Some(true),
                                ..Default::default()
                            },
                            None,
                            CancellationToken::new(),
                        )
                        .await
                });
                tokio::time::sleep(Duration::from_millis(80)).await;
                svc.cancel_active_ml().await.expect("cancel_active_ml");
                let bg_res = tokio::time::timeout(Duration::from_secs(5), bg_handle)
                    .await
                    .expect("cancelled produce task timed out")
                    .expect("join cancelled task");
                assert!(bg_res.is_err(), "Cancelled produce must fail immediately");

                // 5. Execute atomic retrain_rollback and verify pure-Rust retrain_status sees the backup snapshot
                let rb = svc
                    .retrain_rollback(&snapshot_name)
                    .await
                    .expect("retrain_rollback");
                let retrain_st = svc.retrain_status().await.expect("retrain_status");

                json!({
                    "pid": pid1,
                    "effectiveBans": prod1.effective_bans,
                    "prompts1": prod1.prompts,
                    "prompts2": prod2.prompts,
                    "loadedAfterProduce1": status_loaded["loaded"],
                    "loadedAfterIdle": status_idle["loaded"],
                    "rollback": rb,
                    "retrainStatus": retrain_st,
                })
            })
        }
        "t3_17_fa3_fa5_fa7_triage_workshop_lora_reset_rollback" => {
            let app_data = PathBuf::from(payload["app_data_dir"].as_str().unwrap());
            let data_dir = PathBuf::from(payload["data_dir"].as_str().unwrap());
            let tools_dir = PathBuf::from(payload["tools_dir"].as_str().unwrap());
            let base_suite_dir = PathBuf::from(payload["base_suite_dir"].as_str().unwrap());
            let bundled_csv = PathBuf::from(payload["bundled_danbooru_csv"].as_str().unwrap());
            let curated_dir = PathBuf::from(payload["curated_dir"].as_str().unwrap());
            let python = payload["python"].as_str().map(String::from);
            let keep_paths: Vec<String> = serde_json::from_value(payload["keep_paths"].clone()).unwrap();
            let trash_paths: Vec<String> = serde_json::from_value(payload["trash_paths"].clone()).unwrap();
            let pass_paths: Vec<String> = serde_json::from_value(payload["pass_paths"].clone()).unwrap();
            let filter: WildcardFilter = serde_json::from_value(payload["filter"].clone()).unwrap();

            // Index all images into SQLite v3 DB before Triage Keep/Trash moves
            let db = DbState::open(&app_data).expect("DbState::open");
            let mut all_paths = Vec::new();
            all_paths.extend(keep_paths.iter().cloned());
            all_paths.extend(trash_paths.iter().cloned());
            all_paths.extend(pass_paths.iter().cloned());
            seed_db_images_from_paths(&db, &all_paths);

            // Real FA3 Triage curation via comfy_core::file_ops (Keep -> _Keep, Trash -> _Trash)
            let keep_res = move_to_keep(&db, &keep_paths).expect("move_to_keep");
            let trash_res = delete_to_trash(&db, &trash_paths).expect("delete_to_trash");
            assert_eq!(keep_res.moved.len(), keep_paths.len());
            assert_eq!(trash_res.moved.len(), trash_paths.len());
            assert!(keep_res.failed.is_empty());
            assert!(trash_res.failed.is_empty());

            let comfy_db_path = app_data.join(comfy_core::db::DB_FILE_NAME);
            let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
            rt.block_on(async {
                let svc = AiComposerService::new(ComposerConfig {
                    app_data_dir: app_data.clone(),
                    data_dir: Some(data_dir),
                    kb_dir: None,
                    tools_dir: Some(tools_dir),
                    python_override: python,
                    comfy_output_dir: None,
                    authorized_folders: vec![curated_dir.clone()],
                    comfyview_db_path: Some(comfy_db_path),
                    idle_unload_secs: Some(60.0),
                    unload_ml_vram_before_comfy: true,
                    query_gpu_in_monitor: false,
                    ml_request_timeout: Some(Duration::from_secs(180)),
                    base_suite_dir: Some(base_suite_dir),
                    bundled_danbooru_csv: Some(bundled_csv),
                    ..Default::default()
                });

                // 1. Starts in Taste-Free Base Mode + Authorized Folder discovers Keep/Trash/Pass counts
                let st_base = svc.retrain_status().await.expect("retrain_status base");

                // 2. Base Produce with Workshop SSOT filter (exact_match - exceptions)
                let base_prod = svc
                    .produce(
                        ProduceRequest {
                            count: 8,
                            pair_share: 0.0,
                            explore: 0.0,
                            anti_near: false,
                            must: "blue eyes".to_string(),
                            ban: "classroom".to_string(),
                            workshop_filter: Some(filter.clone()),
                            device: Some("auto".to_string()),
                            seed: Some(101),
                            no_ledger: Some(true),
                            ..Default::default()
                        },
                        None,
                        CancellationToken::new(),
                    )
                    .await
                    .expect("produce base");

                // 3. Mark curated folder done & run cold-start Retrain & Verify (`device="auto"`)
                let mark = svc
                    .mark_sorted_folder(&curated_dir.to_string_lossy(), true)
                    .await
                    .expect("mark_sorted_folder");
                let retrain = svc
                    .retrain_run("auto", None, CancellationToken::new())
                    .await
                    .expect("retrain_run");
                let st_pers = svc.retrain_status().await.expect("retrain_status pers");

                // 4. Personalized Multi-LoRA Produce with Workshop filter sync
                let pers_prod = svc
                    .produce(
                        ProduceRequest {
                            count: 8,
                            pair_share: 0.0,
                            explore: 0.0,
                            anti_near: false,
                            must: "blue eyes".to_string(),
                            ban: "classroom".to_string(),
                            workshop_filter: Some(filter.clone()),
                            device: Some("auto".to_string()),
                            seed: Some(101),
                            no_ledger: Some(true),
                            ..Default::default()
                        },
                        None,
                        CancellationToken::new(),
                    )
                    .await
                    .expect("produce personalized");

                // 5. Reset to Base -> VRAM unload + prev_before_reset_* snapshot
                let reset = svc.reset_to_base().await.expect("reset_to_base");
                let ml_after_reset = svc.ml_status().await.expect("ml_status after reset");
                let st_after_reset = svc.retrain_status().await.expect("retrain_status after reset");

                // 6. Rollback prev_before_reset_* -> restores Personalized Multi-LoRA
                let rollback = svc
                    .retrain_rollback(&reset.snapshot)
                    .await
                    .expect("retrain_rollback");
                let st_after_rb = svc.retrain_status().await.expect("retrain_status after rb");
                let _ = svc.shutdown_ml().await;

                json!({
                    "keepMoved": keep_res.moved.len(),
                    "trashMoved": trash_res.moved.len(),
                    "statusBase": st_base,
                    "baseEffectiveBans": base_prod.effective_bans,
                    "basePrompts": base_prod.prompts,
                    "mark": mark,
                    "retrain": retrain,
                    "statusPersonalized": st_pers,
                    "persEffectiveBans": pers_prod.effective_bans,
                    "persPrompts": pers_prod.prompts,
                    "reset": reset,
                    "mlAfterReset": ml_after_reset,
                    "statusAfterReset": st_after_reset,
                    "rollback": rollback,
                    "statusAfterRollback": st_after_rb,
                })
            })
        }
        other => panic!("Unknown tier34 probe op: {other}"),
    };

    println!("{}", serde_json::to_string(&result).expect("serialize result"));
}
'''


_COMPILED_TIER34_PROBE_EXE: dict[tuple[str, str], Path] = {}


def run_tier34_rust_probe(
    ws: TempWorkspace,
    reg: TargetRegistry,
    op: str,
    payload: dict[str, Any],
    *,
    timeout: float = 420.0,
) -> dict[str, Any]:
    """Compile once (cached) and execute the real Rust Tier 3/4 probe linking `comfy-core` & `prompt-engine`."""
    crate_dir = require_prompt_engine(reg)
    reg.require("comfy-core")
    cargo_info = reg.require("cargo")
    assert cargo_info.path is not None

    crate_posix = crate_dir.resolve().as_posix()
    comfy_core_posix = (reg.repo_root / "crates" / "comfy-core").resolve().as_posix()
    cargo_toml = (
        '[package]\n'
        'name = "comfyview-e2e-tier34-probe"\n'
        'version = "0.1.0"\n'
        'edition = "2021"\n\n'
        "[dependencies]\n"
        f'comfy-core = {{ path = "{comfy_core_posix}" }}\n'
        f'prompt-engine = {{ path = "{crate_posix}" }}\n'
        'serde = { version = "1", features = ["derive"] }\n'
        'serde_json = "1"\n'
        'tokio = { version = "1", features = ["full"] }\n'
        'tokio-util = "0.7"\n'
    )
    probe_source = _build_tier34_rust_probe_source()

    override_target = os.environ.get("COMFYVIEW_E2E_CARGO_TARGET_DIR", "").strip()
    e2e_target_dir = (
        Path(override_target).resolve()
        if override_target
        else (reg.repo_root / "target_test_e2e").resolve()
    )
    build_env = ws.cargo_env({"CARGO_TARGET_DIR": str(e2e_target_dir)})
    run_env = ws.env({"CARGO_TARGET_DIR": str(e2e_target_dir)})

    exe_name = (
        "comfyview-e2e-tier34-probe.exe"
        if os.name == "nt"
        else "comfyview-e2e-tier34-probe"
    )
    exe_path = e2e_target_dir / "debug" / exe_name
    cache_key = (
        str(e2e_target_dir),
        hashlib.sha256((cargo_toml + "\n" + probe_source).encode("utf-8")).hexdigest(),
    )

    if cache_key not in _COMPILED_TIER34_PROBE_EXE or not exe_path.is_file():
        probe_dir = ws.temp_dir / "t34_probe"
        src_dir = probe_dir / "src"
        src_dir.mkdir(parents=True, exist_ok=True)
        (probe_dir / "Cargo.toml").write_text(cargo_toml, encoding="utf-8")
        (src_dir / "main.rs").write_text(probe_source, encoding="utf-8")

        repo_lock = reg.repo_root / "Cargo.lock"
        probe_lock = probe_dir / "Cargo.lock"
        if repo_lock.is_file() and not probe_lock.exists():
            probe_lock.write_text(repo_lock.read_text(encoding="utf-8"), encoding="utf-8")

        build_timeout = max(timeout, 420.0)

        def _invoke_build(flags: list[str]) -> tuple[int, str, str]:
            for attempt in range(2):
                bp = ws.spawn(
                    [str(cargo_info.path), *flags],
                    cwd=probe_dir,
                    env=build_env,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                )
                out, err = bp.communicate(timeout=build_timeout)
                if bp.returncode == 0:
                    return 0, out, err
                combined = f"{out}\n{err}".lower()
                if attempt == 0 and ("os error 5" in combined or "access is denied" in combined):
                    time.sleep(1.5)
                    continue
                return bp.returncode, out, err
            return 1, "", ""

        b_rc, b_out, b_err = _invoke_build(["build", "--quiet", "--offline"])
        if b_rc != 0:
            b_rc, b_out, b_err = _invoke_build(["build", "--quiet"])
            if b_rc != 0:
                raise AssertionError(
                    f"Rust tier34 probe build failed for op={op!r} (rc={b_rc}):\n"
                    f"STDOUT:\n{b_out}\nSTDERR:\n{b_err}"
                )
        if not exe_path.is_file():
            raise AssertionError(f"Rust tier34 probe binary missing after build: {exe_path}")
        _COMPILED_TIER34_PROBE_EXE[cache_key] = exe_path

    req_json = json.dumps({"op": op, "payload": payload}, ensure_ascii=False)
    proc = ws.spawn(
        [str(_COMPILED_TIER34_PROBE_EXE[cache_key])],
        cwd=ws.temp_dir,
        env=run_env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    stdout, stderr = proc.communicate(input=req_json, timeout=timeout)
    if proc.returncode != 0:
        raise AssertionError(
            f"Rust tier34 probe failed for op={op!r} (rc={proc.returncode}):\n"
            f"STDOUT:\n{stdout}\nSTDERR:\n{stderr}"
        )

    last_line = next((ln for ln in reversed(stdout.splitlines()) if ln.strip()), "")
    if not last_line:
        raise AssertionError(f"Empty stdout from tier34 probe op={op!r}; stderr={stderr}")
    return json.loads(last_line)


class TestTier3PromptMobilePairs(unittest.TestCase):
    """Tier 3 pairwise cross-feature tests covering FA1-FA9 Prompt Studio & Mobile pairs."""

    @e2e_test(tier=3, area=("FA1", "FA5"))
    def test_t3_09_fa1_fa5_legacy_migration_to_workshop_filter_and_batch_preset(self) -> None:
        reg = TargetRegistry()
        reg.require("comfy-core")
        reg.require("prompt-engine")
        reg.require("cargo")

        with TempWorkspace(prefix="t3_09_") as ws:
            (ws.app_data_dir / ".settings.json").write_text(
                json.dumps(
                    {
                        "workshop_filter": {
                            "partial_match": ["watermark"],
                            "exact_match": [],
                            "exceptions": ["best quality"],
                            "preserve_order": True,
                            "drop_categories": [],
                            "identity_groups": [],
                        },
                        "workshop_threshold": 0.5,
                    }
                ),
                encoding="utf-8",
            )
            (ws.app_data_dir / "default_exact_exclusion.txt").write_text(
                "masterpiece\nbest quality\n",
                encoding="utf-8",
            )
            presets_dir = ws.app_data_dir / "classifier_presets"
            presets_dir.mkdir(parents=True, exist_ok=True)
            (presets_dir / "studio_batch.json").write_text(
                json.dumps(
                    {
                        "subsets": [
                            {"id": 1, "name": "Subject", "keywords": ["1girl"], "excludeKeywords": []},
                            {"id": 2, "name": "Quality", "keywords": ["best quality"], "excludeKeywords": []},
                        ],
                        "wordGroups": [],
                        "registers": [],
                    }
                ),
                encoding="utf-8",
            )

            out_dir = ws.output_dir / "batch_out"
            prompts = [
                "1girl, masterpiece, best quality, text watermark, starry sky",
                "1girl, nsfw, best quality, masterpiece, lantern",
            ]
            res = run_tier34_rust_probe(
                ws,
                reg,
                "t3_09_migration_to_batch",
                {
                    "app_data_dir": str(ws.app_data_dir),
                    "output_dir": str(out_dir),
                    "prompts": prompts,
                },
            )
            self.assertTrue(res["migrated"])
            self.assertIn("masterpiece", res["exactMatch"])
            self.assertIn("best quality", res["exceptions"])

            s_oracle = SettingsOracle(ws.app_data_dir)
            s_oracle.assert_no_temp_artifacts()
            s_oracle.assert_no_plaintext_secrets()
            self.assertIn("studio_batch", s_oracle.data.get("classifier", {}).get("presets", {}))

            saved = [Path(p) for p in res["batch"]["savedFiles"]]
            by_name = {p.name: p.read_text(encoding="utf-8") for p in saved}
            self.assertIn("raw.txt", by_name)
            self.assertIn("sfw_Subject.txt", by_name)
            self.assertIn("sfw_Quality.txt", by_name)
            self.assertIn("nsfw_Subject.txt", by_name)
            self.assertNotIn("masterpiece", by_name["raw.txt"])
            self.assertNotIn("text watermark", by_name["raw.txt"])
            self.assertIn("best quality", by_name["sfw_Quality.txt"])

    @e2e_test(tier=3, area=("FA2", "FA5"))
    def test_t3_10_fa2_fa5_v3_db_prompts_to_workshop_batch_and_compare_tags(self) -> None:
        reg = TargetRegistry()
        reg.require("comfy-core")
        reg.require("prompt-engine")
        reg.require("cargo")

        with TempWorkspace(prefix="t3_10_") as ws:
            p1 = ws.library_dir / "a1111_one.png"
            p2 = ws.library_dir / "comfy_two.png"
            p3 = ws.library_dir / "a1111_enh.png"
            p1.write_bytes(make_a1111_png(positive="1girl, starry sky, outdoors"))
            p2.write_bytes(make_comfy_png(positive="1girl, starry sky, outdoors"))
            p3.write_bytes(
                make_a1111_png(
                    positive="1girl, basic tag, outdoors",
                    enhanced_prompt="1girl, enhanced moonlight, lantern, outdoors",
                )
            )

            out_dir = ws.output_dir / "db_batch"
            res = run_tier34_rust_probe(
                ws,
                reg,
                "t3_10_v3_db_batch_and_compare",
                {
                    "app_data_dir": str(ws.app_data_dir),
                    "source_folder": str(ws.library_dir),
                    "output_dir": str(out_dir),
                    "paths": [str(p1), str(p2), str(p3)],
                    "preset": {
                        "subsets": [
                            {"id": 1, "name": "Subject", "keywords": ["1girl"], "excludeKeywords": []},
                        ],
                        "wordGroups": [],
                        "registers": [],
                    },
                },
            )

            with SqliteV3Oracle(ws.app_data_dir / ".image_manager_v3.db") as oracle:
                oracle.assert_v3_schema()
                oracle.assert_normalized_paths()
                oracle.assert_batch_keys()
                oracle.assert_no_orphans()

            batch = res["batch"]
            self.assertEqual(batch["totalLines"], 3)
            raw_txt = (out_dir / "raw.txt").read_text(encoding="utf-8").splitlines()
            # a1111_one and comfy_two share identical prompt -> deduplicated from 3 to 2
            self.assertEqual(len(raw_txt), 2)
            # compare_tags with use_enhanced=True & preserve_order=True extracts only p3's enhanced prompt
            self.assertEqual(res["compareLines"], ["1girl, enhanced moonlight, lantern"])

    @e2e_test(tier=3, area=("FA5", "FA6"))
    def test_t3_11_fa5_fa6_workshop_cleaning_to_taxonomy_registers_and_recombiner(self) -> None:
        reg = TargetRegistry()
        reg.require("prompt-engine")
        reg.require("cargo")

        with TempWorkspace(prefix="t3_11_") as ws:
            prompts = [
                "1girl, aris (blue archive), blonde hair, plaid dress, serene night, lantern, best quality",
                "1girl, aris (blue archive), black hair, blue skirt, starry sky, lantern, best quality",
                "1girl, nsfw, nude, red dress, serene night, best quality",
            ]
            res = run_tier34_rust_probe(
                ws,
                reg,
                "t3_11_workshop_taxonomy_recombine",
                {
                    "app_data_dir": str(ws.app_data_dir),
                    "tag_dict_csv": SAMPLE_TAG_DICT_CSV + "\nplaid dress,0,50000,\nblue skirt,0,50000,\nred dress,0,50000,\ndress,0,600000,\nskirt,0,500000,\n",
                    "prompts": prompts,
                    "filter": {
                        "partial_match": [],
                        "exact_match": ["best quality", "masterpiece"],
                        "exceptions": ["best quality"],
                        "max_words": 0,
                        "min_tags": 1,
                        "max_depth": 4,
                        "simple_mode": False,
                        "simple_exclusions": [],
                        "mix_mode": False,
                        "mix_depth": 0,
                        "mix_tandem_min_branches": 2,
                        "mix_tandem_ratio": 0.5,
                        "preserve_order": False,
                        "use_enhanced": False,
                        "drop_categories": ["character"],
                        "identity_groups": ["hair"],
                        "abstract_facets": ["color:hair"],
                        "min_post_count": 0,
                    },
                    "preset": {
                        "subsets": [
                            {"id": 1, "name": "Atmosphere", "keywords": ["{mood}"], "excludeKeywords": []},
                            {"id": 2, "name": "Quality", "keywords": ["best quality"], "excludeKeywords": []},
                        ],
                        "wordGroups": [
                            {"id": 10, "name": "mood", "words": list(TAXONOMY_PRESETS["variables"]["mood"])},
                        ],
                        "registers": [
                            {"id": 100, "name": "explicit", "keywords": ["nsfw", "nude"], "excludeKeywords": [], "isFallback": False},
                            {"id": 200, "name": "daily", "keywords": [], "excludeKeywords": [], "isFallback": True},
                        ],
                    },
                    "recombine_options": {
                        "vary": ["clothing", "concept"],
                        "seed": 42,
                        "count": 4,
                        "keepQuality": True,
                        "outfitPieces": False,
                        "minorTagCap": 0,
                        "pinnedCharacter": ["silver hair", "blue eyes"],
                        "pinPolicy": "pinWins",
                        "excludeTags": ["lantern"],
                        "excludeContains": [],
                        "excludeExceptions": [],
                        "disabledRules": [],
                        "decolour": {"enabled": True, "stripPatterns": True, "stripMaterials": False},
                        "recolour": {"enabled": True, "scheme": "monochrome", "minTagCount": 1},
                    },
                },
            )

            cleaned = res["cleaned"]
            self.assertTrue(len(cleaned) >= 2)
            joined_clean = "\n".join(cleaned)
            self.assertIn("best quality", joined_clean)
            self.assertNotIn("aris (blue archive)", joined_clean)
            for line in cleaned:
                self.assertNotIn("{,}", line)
                self.assertEqual(line.count("{"), line.count("}"))

            # Registers partition explicit vs daily
            self.assertIn(100, res["registerIds"])
            self.assertIn(200, res["registerIds"])
            # {mood} WordGroup matches "serene night"
            all_atm = [
                m
                for c in res["classified"]
                for s in c["data"]
                if s["id"] == 1
                for m in s["matches"]
            ]
            self.assertTrue(any("serene" in m for m in all_atm), f"Expected {{mood}} match in {res['classified']}")

            # Recombiner preserves pinnedCharacter & strips excluded/pattern tokens
            self.assertEqual(len(res["recombined"]), 4)
            for out in res["recombined"]:
                self.assertIn("silver hair", out)
                self.assertIn("blue eyes", out)
                self.assertNotIn("lantern", out)
                self.assertNotIn("plaid", out)
                self.assertNotIn("{,}", out)

    @e2e_test(tier=3, area=("FA5", "FA7"))
    def test_t3_12_fa5_fa7_workshop_exceptions_ssot_in_ai_composer_produce_and_screen(self) -> None:
        reg = TargetRegistry()
        reg.require("prompt-engine")
        worker_info = reg.require("ml-worker")
        py_info = reg.require("python")
        reg.require("cargo")
        assert worker_info.path is not None and py_info.path is not None

        with TempWorkspace(prefix="t3_12_") as ws:
            v3_dir = _v3_data_dir(ws)
            suite_dir = v3_dir / "lm_lora_suite"
            kb_dir = v3_dir / "kb"
            kb_dir.mkdir(parents=True, exist_ok=True)
            critic_path = kb_dir / "failure_ml.pt"
            _seed_synthetic_suite(ws, suite_dir, critic_path)

            composer_app_data = ws.app_data_dir / "com.kill9.comfyview"
            res = run_tier34_rust_probe(
                ws,
                reg,
                "t3_12_composer_ssot_produce_and_screen",
                {
                    "app_data_dir": str(composer_app_data),
                    "data_dir": str(v3_dir),
                    "kb_dir": str(kb_dir),
                    "tools_dir": str(reg.tools_dir),
                    "python": str(py_info.path),
                    "explicit_ban": "classroom",
                    "filter": {
                        "partial_match": [],
                        "exact_match": ["school uniform", "blue eyes"],
                        "exceptions": ["blue eyes"],
                        "max_words": 5,
                        "min_tags": 1,
                        "max_depth": 4,
                        "simple_mode": False,
                        "simple_exclusions": [],
                        "mix_mode": False,
                        "mix_depth": 0,
                        "mix_tandem_min_branches": 2,
                        "mix_tandem_ratio": 0.5,
                        "preserve_order": False,
                        "use_enhanced": False,
                        "drop_categories": [],
                        "identity_groups": [],
                        "abstract_facets": [],
                        "min_post_count": 0,
                    },
                    "screen_tags": ["1girl", "blue_eyes", "school_uniform", "smile"],
                },
            )

            self.assertEqual(res["effectiveBans"], ["classroom", "school uniform"])
            self.assertEqual(len(res["prompts"]), 6)
            for p in res["prompts"]:
                tags = [t.strip().lower() for t in p.split(",")]
                self.assertNotIn("classroom", tags)
                self.assertNotIn("school uniform", tags)

            self.assertEqual(res["bannedTags"], ["school uniform"])
            self.assertIn("blue eyes", res["cleanTags"])
            self.assertNotIn("school uniform", res["cleanTags"])

    @e2e_test(tier=3, area=("FA4", "FA7"))
    def test_t3_13_fa4_fa7_trailing_png_template_comfy_send_and_ml_vram_unload(self) -> None:
        reg = TargetRegistry()
        reg.require("prompt-engine")
        reg.require("ml-worker")
        py_info = reg.require("python")
        reg.require("cargo")
        assert py_info.path is not None

        port = alloc_port()
        server, recorded, _ = _start_mock_comfyui(port)
        base_url = f"http://127.0.0.1:{port}"
        try:
            with TempWorkspace(prefix="t3_13_") as ws:
                v3_dir = _v3_data_dir(ws)
                suite_dir = v3_dir / "lm_lora_suite"
                kb_dir = v3_dir / "kb"
                kb_dir.mkdir(parents=True, exist_ok=True)
                critic_path = kb_dir / "failure_ml.pt"
                _seed_synthetic_suite(ws, suite_dir, critic_path)

                prompt_graph = {
                    "94": {"class_type": "TextQueueLine", "inputs": {"text": "old\nqueue", "index": 1}},
                    "55": {"class_type": "RuleBasedPromptModifier", "inputs": {"original_prompt": ["6", 0]}},
                    "6": {"class_type": "CLIPTextEncode", "inputs": {"text": "placeholder", "clip": ["4", 1]}},
                    "7": {"class_type": "CLIPTextEncode", "inputs": {"text": "lowres", "clip": ["4", 1]}},
                    "5": {"class_type": "EmptyLatentImage", "inputs": {"width": 512, "height": 512, "batch_size": 1}},
                    "3": {
                        "class_type": "KSampler",
                        "inputs": {
                            "seed": 1,
                            "steps": 20,
                            "cfg": 7.0,
                            "positive": ["55", 0],
                            "negative": ["7", 0],
                            "latent_image": ["5", 0],
                        },
                    },
                    "9": {"class_type": "SaveImage", "inputs": {"filename_prefix": "ComfyUI", "images": ["3", 0]}},
                }
                wf_ui = {
                    "nodes": [
                        {"id": 94, "type": "TextQueueLine", "widgets_values": ["old\nqueue"]},
                        {"id": 55, "type": "RuleBasedPromptModifier"},
                        {"id": 6, "type": "CLIPTextEncode"},
                    ]
                }
                tpl_bytes = make_png(
                    64,
                    64,
                    post_idat_chunks=[
                        itxt_chunk("prompt", json.dumps(prompt_graph)),
                        itxt_chunk("workflow", json.dumps(wf_ui)),
                    ],
                )
                ImageOracle.parse_png(tpl_bytes).assert_trailing_chunks_present()
                tpl_png = ws.temp_dir / "trailing_template.png"
                tpl_png.write_bytes(tpl_bytes)

                composer_app_data = ws.app_data_dir / "com.kill9.comfyview"
                res = run_tier34_rust_probe(
                    ws,
                    reg,
                    "t3_13_trailing_png_comfy_send_and_unload",
                    {
                        "app_data_dir": str(composer_app_data),
                        "data_dir": str(v3_dir),
                        "kb_dir": str(kb_dir),
                        "tools_dir": str(reg.tools_dir),
                        "python": str(py_info.path),
                        "comfy_url": base_url,
                        "template_path": str(tpl_png),
                        "prompts": ["1girl, yuuka (blue archive), silver hair"],
                    },
                )

                self.assertEqual(res["producedCount"], 4)
                self.assertTrue(res["statusBefore"].get("loaded"))
                self.assertEqual(res["statusAfter"].get("loaded"), [])
                self.assertEqual(res["sendResult"]["queued"], 1)
                self.assertEqual(len(recorded), 1)
                g0 = recorded[0]["prompt"]
                self.assertNotIn("94", g0)
                self.assertNotIn("55", g0)
                self.assertEqual(g0["3"]["inputs"]["positive"], ["6", 0])
                self.assertEqual(g0["6"]["inputs"]["text"], r"1girl, yuuka \(blue archive\), silver hair")
                self.assertEqual(g0["5"]["inputs"]["width"], 896)
                self.assertEqual(g0["5"]["inputs"]["height"], 1152)
        finally:
            server.shutdown()
            server.server_close()

    @e2e_test(tier=3, area=("FA6", "FA7"))
    def test_t3_14_fa6_fa7_recombine_screen_export_and_v3_store_mark_loop(self) -> None:
        reg = TargetRegistry()
        reg.require("prompt-engine")
        reg.require("cargo")

        with TempWorkspace(prefix="t3_14_") as ws:
            v3_dir = _v3_data_dir(ws)
            v3_dir.mkdir(parents=True, exist_ok=True)
            comfy_db_dir = ws.temp_dir / "comfy_db"
            comfy_db_dir.mkdir(parents=True, exist_ok=True)
            out_dir = ws.output_dir / "comfy_out"
            sorted_folder = out_dir / "auto screening" / "v3auto" / "2026-11-29"
            (sorted_folder / "_Keep").mkdir(parents=True, exist_ok=True)
            (sorted_folder / "_Trash").mkdir(parents=True, exist_ok=True)
            img1 = sorted_folder / "a.png"
            img2 = sorted_folder / "_Keep" / "k.png"
            img3 = sorted_folder / "_Trash" / "t.png"
            img1.write_bytes(make_a1111_png(positive="1girl, solo, silver hair, starry sky, lantern"))
            img2.write_bytes(make_png(16, 16))
            img3.write_bytes(make_png(16, 16))

            # Seed a failed job in v3.sqlite before pure-Rust monitor_snapshot()
            con = sqlite3.connect(str(v3_dir / "v3.sqlite"))
            try:
                con.execute(
                    "CREATE TABLE IF NOT EXISTS job ("
                    "id TEXT PRIMARY KEY, kind TEXT NOT NULL, payload TEXT NOT NULL, "
                    "status TEXT NOT NULL DEFAULT 'pending', attempts INTEGER NOT NULL DEFAULT 0, "
                    "beat REAL, result TEXT, made REAL)"
                )
                con.execute(
                    "INSERT INTO job(id, kind, payload, status, attempts) "
                    "VALUES ('j_fail_1', 'render', '{}', 'failed', 3)"
                )
                con.commit()
            finally:
                con.close()

            composer_app_data = ws.app_data_dir / "com.kill9.comfyview"
            res = run_tier34_rust_probe(
                ws,
                reg,
                "t3_14_recombine_screen_export_and_v3_store_loop",
                {
                    "app_data_dir": str(composer_app_data),
                    "data_dir": str(v3_dir),
                    "comfy_db_dir": str(comfy_db_dir),
                    "comfy_output_dir": str(out_dir),
                    "sorted_folder": str(sorted_folder),
                    "image_paths": [str(img1)],
                    "tag_dict_csv": SAMPLE_TAG_DICT_CSV,
                    "filter": {
                        "partial_match": ["censor"],
                        "exact_match": ["futanari", "hair ribbon"],
                        "exceptions": ["hair ribbon"],
                        "max_words": 5,
                        "min_tags": 1,
                        "max_depth": 4,
                        "simple_mode": False,
                        "simple_exclusions": [],
                        "mix_mode": False,
                        "mix_depth": 0,
                        "mix_tandem_min_branches": 2,
                        "mix_tandem_ratio": 0.5,
                        "preserve_order": False,
                        "use_enhanced": False,
                        "drop_categories": [],
                        "identity_groups": [],
                        "abstract_facets": [],
                        "min_post_count": 0,
                    },
                    "screen_tags": [
                        "masterpiece",
                        "1girl",
                        "solo",
                        "1boy",
                        "hetero",
                        "covered_eyes",
                        "red_eyes",
                        "bikini",
                        "white_dress",
                        "hair_ribbon",
                        "futanari",
                        "mosaic_censoring",
                        "smile",
                    ],
                },
            )

            self.assertGreater(res["extraRulesWritten"], res["baseRulesWritten"])
            self.assertEqual(res["readPromptCount"], 1)

            scr = res["screened"]
            self.assertIn("masterpiece", scr["boilerplateTags"])
            self.assertTrue(scr["hasSoloConflict"])
            self.assertTrue(scr["hasMultipleOutfits"])
            self.assertIn("futanari", scr["bannedTags"])
            self.assertIn("mosaic censoring", scr["bannedTags"])
            self.assertIn("hair ribbon", scr["cleanTags"])
            self.assertNotIn("red eyes", scr["cleanTags"])

            self.assertTrue(res["mark"]["done"])
            self.assertEqual(res["mark"]["n_keep"], 1)
            self.assertEqual(res["mark"]["n_trash"], 1)
            self.assertEqual(res["mark"]["n_root"], 1)
            self.assertEqual(res["retrainStatus"]["folders"][0]["done"], True)
            self.assertEqual(res["monitor"]["jobs"]["failed"], 1)

    @e2e_test(tier=3, area=("FA3", "FA8"))
    def test_t3_15_fa3_fa8_nas_feed_upload_keep_trash_collision_undo_and_sse(self) -> None:
        reg = TargetRegistry()
        nas_info = reg.require("nas-feed")
        reg.require("comfy-core")
        reg.require("cargo")
        assert nas_info.path is not None

        with TempWorkspace(prefix="t3_15_") as ws:
            root = ws.nas_root_dir
            album = root / "album"
            album.mkdir(parents=True, exist_ok=True)
            port = alloc_port()
            _start_nas_feed(ws, nas_info.path, roots=[root], port=port)
            client = MobileFeedClient("127.0.0.1", port)
            auth_root = client.get_state().json()["authorizedFolders"][0]
            album_auth = str(Path(auth_root) / "album")

            png1 = make_a1111_png(positive="1girl, lantern, night", width=64, height=48)
            png2 = make_a1111_png(positive="1boy, castle, armor", width=48, height=64)
            mtime_ms = 1_700_000_000_000

            with (
                client.open_sse("/api/changes", query={"folder": album_auth, "recursive": "1"}, timeout=10.0) as ch_sse,
                client.open_sse("/api/feed", query={"folder": album_auth}, timeout=10.0) as feed_sse,
            ):
                time.sleep(0.2)
                up1 = client.post_upload(album_auth, "shot.png", png1, mtime_ms=mtime_ms)
                self.assertEqual(up1.status, 200, up1.text())
                j1 = up1.json()
                ImageOracle.assert_mtime_preserved(album / "shot.png", mtime_ms / 1000.0, tol_s=2.0)

                ch_ev = ch_sse.next_event(timeout=6.0)
                self.assertEqual(ch_ev.event, "change")

                new_ev = feed_sse.next_event(timeout=6.0)
                self.assertEqual(new_ev.event, "new-image")
                self.assertEqual(new_ev.json()["name"], "shot.png")

            # Verify /api/meta, /api/dims, /api/list, trash -> collision -> _1 Undo, and bucket boundaries
            self.assertIn("lantern", client.post_meta([j1["path"]]).json()[0]["prompt"])
            self.assertEqual(client.post_dims([j1["path"]]).json(), [[64, 48]])
            self.assertEqual([it["name"] for it in client.get_list(album_auth).json()], ["shot.png"])

            self.assertEqual(client.post_action("trash", path=j1["path"]).status, 200)
            self.assertTrue((album / "_Trash" / "shot.png").is_file())
            (album / "shot.png").write_bytes(png2)
            self.assertEqual(client.post_action("undo", path=j1["path"], prev_action="trash").status, 200)
            self.assertEqual((album / "shot.png").read_bytes(), png2)
            self.assertTrue((album / "shot_1.png").is_file())

            # Keep shot_1 -> _Keep/shot_1.png -> trash -> moves to album/_Trash (never _Keep/_Trash)
            shot1_api = next(
                it["path"] for it in client.get_images(album_auth).json()["images"] if it["name"] == "shot_1.png"
            )
            self.assertEqual(client.post_action("keep", path=shot1_api).status, 200)
            keep_item = client.get_images(str(Path(album_auth) / "_Keep")).json()["images"][0]["path"]
            self.assertEqual(client.post_action("trash", path=keep_item).status, 200)
            self.assertTrue((album / "_Trash" / "shot_1.png").is_file())
            self.assertFalse((album / "_Keep" / "_Trash").exists())
            self.assertEqual(client.get_list(str(ws.library_dir)).status, 403)

    @e2e_test(tier=3, area=("FA8", "FA9"))
    def test_t3_16_fa8_fa9_gpui_tokio_mobile_bridge_and_headless_browser_spa(self) -> None:
        reg = TargetRegistry()
        gpui = reg.require("gpui-app")
        browser_info = reg.require("browser")
        cargo = reg.require("cargo")
        assert gpui.path is not None and browser_info.path is not None and cargo.path is not None

        with TempWorkspace(prefix="t3_16_") as ws:
            port = alloc_port()
            norm_lib = str(ws.library_dir).replace("\\", "/")
            (ws.library_dir / "a_first.png").write_bytes(make_a1111_png(positive="1girl, first"))
            (ws.library_dir / "z_last.png").write_bytes(make_a1111_png(positive="1boy, last"))
            (ws.app_data_dir / "settings.json").write_text(
                json.dumps(
                    {
                        "session": {"recentFolders": [norm_lib]},
                        "mobileServer": {
                            "enabled": True,
                            "port": port,
                            "localOnly": True,
                            "authorizedFolders": [norm_lib],
                        },
                    }
                ),
                encoding="utf-8",
            )

            out_log = ws.temp_dir / "gpui_t3_16.out"
            err_log = ws.temp_dir / "gpui_t3_16.err"
            with out_log.open("wb") as out_f, err_log.open("wb") as err_f:
                gpui_proc = ws.spawn(
                    [str(gpui.path), str(ws.library_dir)],
                    cwd=ws.repo_root,
                    env=ws.env(),
                    stdout=out_f,
                    stderr=err_f,
                )

            client = MobileFeedClient("127.0.0.1", port, timeout=2.0)
            auth_root = ""
            deadline = time.monotonic() + 20.0
            while time.monotonic() < deadline:
                if gpui_proc.poll() is not None:
                    raise AssertionError(
                        f"gpui-app exited early: {err_log.read_text(encoding='utf-8', errors='replace')}"
                    )
                try:
                    st = client.get_state()
                    if st.status == 200:
                        auth_root = st.json()["authorizedFolders"][0]
                        break
                except OSError:
                    pass
                time.sleep(0.15)
            self.assertTrue(auth_root, "GPUI tokio mobile bridge did not answer /api/state")

            cdp_port = alloc_port()
            profile_dir = ws.temp_dir / "chrome_profile"
            profile_dir.mkdir(parents=True, exist_ok=True)
            chrome_proc = ws.spawn(
                [
                    str(browser_info.path),
                    "--headless=new",
                    "--disable-gpu",
                    "--no-sandbox",
                    "--disable-crash-reporter",
                    "--no-first-run",
                    "--no-default-browser-check",
                    f"--user-data-dir={profile_dir}",
                    f"--remote-debugging-port={cdp_port}",
                    "--remote-allow-origins=*",
                    f"http://127.0.0.1:{port}/",
                ],
                cwd=ws.repo_root,
                env=os.environ.copy(),
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )

            try:
                ws_url: str | None = None
                end_t = time.monotonic() + 15.0
                while time.monotonic() < end_t:
                    try:
                        conn = http.client.HTTPConnection("127.0.0.1", cdp_port, timeout=2.0)
                        conn.request("GET", "/json/list")
                        targets = json.loads(conn.getresponse().read().decode("utf-8"))
                        conn.close()
                        tgt = next((t for t in targets if t.get("type") == "page"), None)
                        if tgt and "webSocketDebuggerUrl" in tgt:
                            ws_url = str(tgt["webSocketDebuggerUrl"])
                            break
                    except OSError:
                        pass
                    time.sleep(0.1)
                self.assertIsNotNone(ws_url, "CDP endpoint did not start")
                assert ws_url is not None

                with _CdpClient(ws_url, timeout=15.0) as cdp:
                    try:
                        cdp.call("Runtime.enable")
                        cdp.call("Page.enable")
                        page_ready = False
                        end_p = time.monotonic() + 10.0
                        while time.monotonic() < end_p:
                            try:
                                st = cdp.eval_js(
                                    """(() => ({
                                        readyState: document.readyState,
                                        authCount: document.querySelectorAll('#authList button, #authList .folder-row, #authList > *').length
                                    }))()"""
                                )
                                if st and st.get("readyState") == "complete" and int(st.get("authCount") or 0) > 0:
                                    page_ready = True
                                    break
                            except RuntimeError:
                                pass
                            time.sleep(0.1)
                        self.assertTrue(page_ready, "Root folder list did not render in mobile SPA")

                        bg_card = cdp.eval_js(
                            "getComputedStyle(document.documentElement).getPropertyValue('--bg-card').trim()"
                        )
                        self.assertTrue(bool(bg_card), f"Undefined --bg-card token: {bg_card!r}")

                        cdp.eval_js(
                            f"""(() => {{
                                localStorage.setItem('cv_order', 'name');
                                localStorage.setItem('cv_live', '1');
                                history.replaceState(null, '', '#/grid?p=' + encodeURIComponent({json.dumps(auth_root)}));
                                return true;
                            }})()"""
                        )
                        cdp.call("Page.reload", {"ignoreCache": True})

                        ready = False
                        end_r = time.monotonic() + 10.0
                        while time.monotonic() < end_r:
                            try:
                                info = cdp.eval_js(
                                    """(() => ({
                                        readyState: document.readyState,
                                        hidden: document.getElementById('gridView')?.classList.contains('hidden') ?? true,
                                        sortVal: document.getElementById('gridSort')?.value || '',
                                        liveOn: document.getElementById('liveBtn')?.classList.contains('live-on') ?? false,
                                        tiles: document.querySelectorAll('#grid .tile').length
                                    }))()"""
                                )
                                if (
                                    info
                                    and info.get("readyState") == "complete"
                                    and not info["hidden"]
                                    and info["sortVal"] == "name"
                                    and info["liveOn"]
                                    and info["tiles"] >= 2
                                ):
                                    ready = True
                                    break
                            except RuntimeError:
                                pass
                            time.sleep(0.1)
                        self.assertTrue(ready, "Mobile grid view did not initialize with sort=name & live=1")

                        time.sleep(0.25)
                        (ws.library_dir / "m_middle.png").write_bytes(make_a1111_png(positive="1girl, middle"))

                        live_ok = False
                        end_l = time.monotonic() + 10.0
                        while time.monotonic() < end_l:
                            srcs = cdp.eval_js(
                                """(() => Array.from(document.querySelectorAll('#grid .tile')).map(tile => {
                                    const r = tile.getBoundingClientRect();
                                    const img = tile.querySelector('img');
                                    return {
                                        top: r.top,
                                        left: r.left,
                                        path: tile.dataset.path || '',
                                        src: img ? (img.getAttribute('src') || img.dataset.src || '') : ''
                                    };
                                }))()"""
                            )
                            if srcs and any("m_middle.png" in (s["path"] + s["src"]) for s in srcs):
                                live_ok = True
                                ordered = sorted(srcs, key=lambda x: (round(x["top"] / 10), x["left"]))
                                names_order = []
                                for item in ordered:
                                    raw_ref = item["path"] or urllib.parse.unquote(item["src"])
                                    m = re.search(r"([a-z_]+\.png)", raw_ref)
                                    if m:
                                        names_order.append(m.group(1))
                                self.assertEqual(names_order, ["a_first.png", "m_middle.png", "z_last.png"])
                                break
                            time.sleep(0.15)
                        self.assertTrue(live_ok, "Live SSE arrival m_middle.png did not appear in DOM")

                        exceptions = [e for e in cdp.events if e.get("method") == "Runtime.exceptionThrown"]
                        self.assertEqual(exceptions, [], f"Uncaught JS exceptions: {exceptions}")
                    finally:
                        try:
                            cdp.call("Browser.close")
                        except Exception:
                            pass
            finally:
                try:
                    chrome_proc.wait(timeout=5.0)
                except subprocess.TimeoutExpired:
                    ws.tracker.terminate(chrome_proc, timeout=5.0)
                ws.tracker.terminate(gpui_proc, timeout=5.0)

            # Verify GPUI tokio_bridge unit tests
            cargo_proc = subprocess.run(
                [
                    str(cargo.path),
                    "test",
                    "--lib",
                    "--manifest-path",
                    str(ws.repo_root / "apps" / "comfyview-gpui" / "Cargo.toml"),
                    "-p",
                    "comfyview-gpui",
                    "tokio_bridge",
                ],
                cwd=str(ws.repo_root),
                env=ws.cargo_env(),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=300,
                check=False,
            )
            self.assertEqual(cargo_proc.returncode, 0, cargo_proc.stderr)
            counts = [int(m) for m in re.findall(r"running (\d+) test", cargo_proc.stdout + "\n" + cargo_proc.stderr)]
            self.assertGreaterEqual(sum(counts), 1, "tokio_bridge filter matched 0 tests")

    @e2e_test(tier=3, area=("FA3", "FA5", "FA7"))
    def test_t3_17_fa3_fa5_fa7_triage_keep_trash_workshop_ssot_to_personalized_lora_and_reset_rollback(self) -> None:
        """Cross-feature FA3 (Triage Keep/Trash) + FA5 (Workshop filter/exception SSOT) +
        FA7 (AI Composer Base -> Personalized Multi-LoRA -> Reset to Base -> prev_before_reset_* rollback)."""
        import random

        reg = TargetRegistry()
        reg.require("comfy-core")
        reg.require("prompt-engine")
        py_info = reg.require("python")
        gpui_info = reg.require("gpui-app")
        reg.require("cargo")
        assert py_info.path is not None and gpui_info.path is not None

        with TempWorkspace(prefix="t3_17_") as ws:
            all_tags = [
                "1girl", "1boy", "solo", "hetero",
                "silver_hair", "blue_eyes", "long_hair", "short_hair", "blonde_hair", "red_eyes",
                "smile", "blush", "looking_at_viewer", "standing", "sitting", "outdoors", "indoors",
                "classroom", "school_uniform", "skirt", "shirt", "hat", "day", "night",
                "ribbon", "white_dress", "flower", "garden", "sunlight", "park",
                "rain", "dark", "umbrella", "crying", "alley", "shadow",
                "window", "library", "book", "chair", "table", "cafe", "tea", "clouds",
            ]
            bundled_csv = ws.temp_dir / "bundled_danbooru.csv"
            bundled_csv.write_text(
                "\n".join(f"{t},0,500000," for t in all_tags) + "\n",
                encoding="utf-8",
            )
            rng = random.Random(20261217)
            scene_pool = [t for t in all_tags if t not in ("1girl", "1boy", "solo", "hetero")]
            pool_lines = []
            for i in range(40):
                pool_lines.append(
                    json.dumps({
                        "id": 9000 + i,
                        "score": 100 - i,
                        "rating": "g",
                        "general": ["1girl", "solo"] + rng.sample(scene_pool, 10),
                    })
                )
                pool_lines.append(
                    json.dumps({
                        "id": 9500 + i,
                        "score": 90 - i,
                        "rating": "g",
                        "general": ["1girl", "1boy", "hetero"] + rng.sample(scene_pool, 10),
                    })
                )
            pool_file = ws.temp_dir / "t3_17_pool.jsonl"
            pool_file.write_text("\n".join(pool_lines) + "\n", encoding="utf-8")

            base_suite_dir = ws.temp_dir / "ro_base_suite"
            build_env = ws.env({
                "PYTHONPATH": os.pathsep.join([
                    str(reg.tools_dir),
                    str(ws.repo_root / "experiments" / "multicast"),
                    str(ws.repo_root / "experiments" / "autoloop"),
                    str(ws.repo_root / "experiments" / "py"),
                ]),
                "COMFYVIEW_LEXICON_BIN": str(gpui_info.path),
                "COMFYVIEW_APP_DATA_DIR": str(ws.temp_dir / "build_appdata"),
                "COMFYVIEW_V3_DATA": str(ws.temp_dir / "build_appdata" / "preference-lab" / "v3"),
                "COMFYVIEW_BUNDLED_DANBOORU_CSV": str(bundled_csv),
            })
            b_proc = subprocess.run(
                [
                    str(py_info.path), "-B", "-X", "utf8", "-m", "v3.base_suite", "build",
                    "--out", str(base_suite_dir),
                    "--pool", str(pool_file),
                    "--danbooru-csv", str(bundled_csv),
                    "--device", "auto",
                    "--epochs", "2",
                    "--dim", "24",
                    "--layers", "2",
                    "--heads", "2",
                    "--rank", "4",
                    "--min-tag", "1",
                    "--min-danbooru", "200",
                ],
                cwd=ws.repo_root / "tools",
                env=build_env,
                capture_output=True,
                text=True,
                timeout=120,
                check=False,
            )
            self.assertEqual(b_proc.returncode, 0, f"STDOUT={b_proc.stdout}\nSTDERR={b_proc.stderr}")

            # Seed uncurated root images so Rust `comfy_core::file_ops` performs real Triage Keep/Trash moves
            curated_dir = ws.library_dir / "TriageSession01"
            curated_dir.mkdir(parents=True, exist_ok=True)
            keep_paths: list[str] = []
            trash_paths: list[str] = []
            pass_paths: list[str] = []
            hairs = ["silver hair", "blonde hair", "long hair", "short hair"]
            for i in range(10):
                h = hairs[i % len(hairs)]
                kp = f"1girl, solo, {h}, blue eyes, ribbon, white dress, flower, garden, sunlight, smile"
                kf = curated_dir / f"keep_{i}.png"
                kf.write_bytes(make_a1111_png(positive=kp, width=16, height=16))
                keep_paths.append(str(kf))

                tr = f"1girl, solo, {h}, red eyes, rain, dark, umbrella, crying, alley, shadow"
                tf = curated_dir / f"trash_{i}.png"
                tf.write_bytes(make_comfy_png(positive=tr, width=16, height=16))
                trash_paths.append(str(tf))
            for i in range(12):
                h = hairs[i % len(hairs)]
                ps = f"1girl, solo, {h}, indoors, library, book, chair, table, window, cafe"
                pf = curated_dir / f"pass_{i}.png"
                pf.write_bytes(make_a1111_png(positive=ps, width=16, height=16))
                pass_paths.append(str(pf))

            composer_app_data = ws.app_data_dir / "com.kill9.comfyview"
            v3_dir = _v3_data_dir(ws)
            res = run_tier34_rust_probe(
                ws,
                reg,
                "t3_17_fa3_fa5_fa7_triage_workshop_lora_reset_rollback",
                {
                    "app_data_dir": str(composer_app_data),
                    "data_dir": str(v3_dir),
                    "tools_dir": str(reg.tools_dir),
                    "base_suite_dir": str(base_suite_dir),
                    "bundled_danbooru_csv": str(bundled_csv),
                    "curated_dir": str(curated_dir),
                    "python": str(py_info.path),
                    "keep_paths": keep_paths,
                    "trash_paths": trash_paths,
                    "pass_paths": pass_paths,
                    "filter": {
                        "partial_match": [],
                        "exact_match": ["school uniform", "blue eyes"],
                        "exceptions": ["blue eyes"],
                        "max_words": 5,
                        "min_tags": 1,
                        "max_depth": 4,
                        "simple_mode": False,
                        "simple_exclusions": [],
                        "mix_mode": False,
                        "mix_depth": 0,
                        "mix_tandem_min_branches": 2,
                        "mix_tandem_ratio": 0.5,
                        "preserve_order": False,
                        "use_enhanced": False,
                        "drop_categories": [],
                        "identity_groups": [],
                        "abstract_facets": [],
                        "min_post_count": 0,
                    },
                },
                timeout=420.0,
            )

            self.assertEqual(res["keepMoved"], 10)
            self.assertEqual(res["trashMoved"], 10)
            self.assertTrue((curated_dir / "_Keep" / "keep_0.png").is_file())
            self.assertTrue((curated_dir / "_Trash" / "trash_0.png").is_file())

            # Base Mode initial state + authorized folder discovery
            self.assertEqual(res["statusBase"]["active_model"]["mode"], "base")
            self.assertEqual(res["statusBase"]["active_model"]["label"], "Danbooru Base (Taste-Free)")
            self.assertEqual(len(res["statusBase"]["folders"]), 1)
            self.assertEqual(res["statusBase"]["folders"][0]["n_keep"], 10)
            self.assertEqual(res["statusBase"]["folders"][0]["n_trash"], 10)
            self.assertEqual(res["statusBase"]["folders"][0]["n_root"], 12)

            # Workshop filter/exception SSOT applied in Base & Personalized modes
            self.assertEqual(res["baseEffectiveBans"], ["classroom", "school uniform"])
            self.assertEqual(res["persEffectiveBans"], ["classroom", "school uniform"])
            for prompt in res["basePrompts"] + res["persPrompts"]:
                tags = [t.strip().lower() for t in prompt.split(",")]
                self.assertIn("blue eyes", tags)
                self.assertNotIn("school uniform", tags)
                self.assertNotIn("classroom", tags)

            # Cold-start promotion -> Personalized Multi-LoRA
            self.assertEqual(res["retrain"]["status"], "promoted")
            self.assertEqual(res["statusPersonalized"]["active_model"]["mode"], "personalized")

            # Reset to Base -> VRAM unload + prev_before_reset_* snapshot -> Rollback restores personalized
            snap_name = str(res["reset"]["snapshot"])
            self.assertTrue(snap_name.startswith("prev_before_reset_"))
            self.assertEqual(res["mlAfterReset"].get("loaded"), [])
            self.assertEqual(res["statusAfterReset"]["active_model"]["mode"], "base")
            self.assertEqual(res["rollback"]["status"], "rolled_back")
            self.assertEqual(res["rollback"]["restored"], snap_name)
            self.assertEqual(res["statusAfterRollback"]["active_model"]["mode"], "personalized")
