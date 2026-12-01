//! Reproducible Phase 2 GPUI Release Benchmark Runner.
//!
//! Mirrors `src-tauri/examples/phase1_bench.rs` bit-for-bit on the synthetic
//! `SEED = 20261129` 1,000- and 10,000-image SDXL datasets inside `$TEMP`, while
//! exercising the actual Phase 2 GPUI in-process / zero-copy pipelines:
//! 1. `CoreServices::init_in_dir` + `DirectScannerHost` + `hydrate_image_dtos`
//!    + `compute_batch_map_from_items` + `MasonryLayout::compute_for_items` (0-byte IPC)
//! 2. SQLite FTS5 search & `suggest_tags` + in-process `ImageItemDto` conversion
//! 3. Zero-copy `ThumbScheduler::request_rgba` -> `rgba_thumbnail_to_render_image`
//!    -> `TextureLruCache` (asserting 0 `.jpg`/`.part` disk writes) + `run_masonry_benchmarks`
//! 4. In-process `CompareCache` (`500 vs N` batch pairing + `1 vs N` Compare Follow)
//!    + `get_workflow_summary` + `CompareWorkflowSummary::from_core`
//! 5. Resident `tools/v3/ml_worker.py` via `SharedAiComposerService` + `AppTokioRuntime`
//!    (`no_ledger: Some(true)` read-only against `%APPDATA%` `lm_lora_suite`)
//!
//! Run with:
//! `cargo run --release -p comfyview-gpui --example phase2_bench`

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use comfy_core::compare::{get_workflow_summary, pair_images_by_prompt, CompareCache};
use comfy_core::db::DbState;
use comfy_core::metadata::extract_metadata;
use comfy_core::paths::normalize_folder_scope;
use comfy_core::scanner::{
    finalize_scan_directory, prepare_scan_directory, run_background_indexer, sort_images,
    suggest_tags, walk_complete_images, DirectScannerHost, ScanEvent, ScanEventSink,
};
use comfy_core::thumbnails::{
    get_image_dimensions_batch, max_decodes, ThumbConfig, ThumbPriority, ThumbScheduler,
};
use comfy_core::types::{ImageInfo, SortMethod};
use comfyview_gpui::app_state::ImageItemDto;
use comfyview_gpui::elements::compare_pane::{
    ComparePairingOrigin, ComparePairingState, CompareWorkflowSummary,
};
use comfyview_gpui::masonry::{
    self, rgba_thumbnail_to_render_image, MasonryItem, MasonryLayout, TextureKey, TextureLruCache,
    DEFAULT_MAX_CACHE_BYTES, DEFAULT_MAX_CACHE_ENTRIES, GAP,
};
use comfyview_gpui::prompt_studio::ai_composer::SharedAiComposerService;
use comfyview_gpui::startup::CoreServices;
use comfyview_gpui::tokio_bridge::AppTokioRuntime;
use comfyview_gpui::views::batch::compute_batch_map_from_items;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::codecs::webp::WebPEncoder;
use image::{ColorType, ImageEncoder, Rgb, RgbImage};
use prompt_engine::traits::FnProgress;
use prompt_engine::{
    AiComposerService, ComposerConfig, MlWorkerClient, MlWorkerConfig, ProduceRequest,
};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use serde_json::json;
use tokio_util::sync::CancellationToken;

const SEED: u64 = 20261129;

const RESOLUTIONS: [(u32, u32); 5] = [
    (832, 1216),
    (1152, 896),
    (1024, 1024),
    (768, 1344),
    (1216, 832),
];

const CHECKPOINTS: [&str; 5] = [
    "sd_xl_base_1.0.safetensors",
    "animagineXL_v31.safetensors",
    "ponyDiffusionV6XL.safetensors",
    "illustriousXL_v01.safetensors",
    "noobaiXL_v10.safetensors",
];

const SAMPLERS: [&str; 4] = ["euler", "euler_ancestral", "dpmpp_2m_sde", "uni_pc"];

const DANBOORU_TAGS: &[&str] = &[
    "solo",
    "long hair",
    "silver hair",
    "blonde hair",
    "black hair",
    "brown hair",
    "blue eyes",
    "red eyes",
    "green eyes",
    "amber eyes",
    "blonde eyes",
    "blondish",
    "school uniform",
    "serafuku",
    "white shirt",
    "pleated skirt",
    "ribbon",
    "hair ornament",
    "looking at viewer",
    "blush",
    "open mouth",
    "upper body",
    "cowboy shot",
    "standing",
    "sitting",
    "desk",
    "window",
    "sunlight",
    "warm lighting",
    "soft shadow",
    "depth of field",
    "bokeh",
    "masterpiece",
    "best quality",
    "highres",
    "absurdres",
    "detailed background",
    "indoors",
    "outdoors",
    "sky",
    "clouds",
    "cherry blossoms",
    "petals",
    "starry sky",
    "moonlight",
    "lantern",
    "reflection",
    "water",
    "rain",
    "umbrella",
    "cardigan",
    "sweater",
    "jacket",
    "collarbone",
    "bangs",
    "sidelocks",
    "twintails",
    "ponytail",
    "ahoge",
    "gloves",
    "socks",
    "shoes",
    "bag",
    "book",
    "glasses",
    "earrings",
    "necklace",
    "scarf",
    "hat",
    "beret",
    "flower",
    "rose",
    "butterfly",
    "bird",
    "cat ears",
    "tail",
    "wings",
    "halo",
    "sword",
    "staff",
    "magic",
    "sparks",
    "particles",
    "cinematic composition",
    "dynamic angle",
    "dramatic lighting",
    "rim light",
    "backlighting",
    "lens flare",
    "watercolor",
    "anime coloring",
    "clean lineart",
    "vibrant colors",
    "pastel colors",
    "gradient",
    "autumn leaves",
    "winter",
    "snow",
    "summer",
    "sunset",
    "golden hour",
    "twilight",
    "night",
    "cityscape",
    "neon",
    "cafe",
    "library",
    "courtyard",
    "shrine",
    "torii",
    "bridge",
    "forest",
    "mountain",
];

// ---------------------------------------------------------------------------
// Stats helpers
// ---------------------------------------------------------------------------

struct LatencyStats {
    mean: f64,
    p50: f64,
    p95: f64,
    p99: f64,
    max: f64,
}

fn summarize(samples: &[f64]) -> LatencyStats {
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = sorted.len();
    if n == 0 {
        return LatencyStats {
            mean: 0.0,
            p50: 0.0,
            p95: 0.0,
            p99: 0.0,
            max: 0.0,
        };
    }
    let sum: f64 = sorted.iter().sum();
    let pct = |p: f64| -> f64 {
        let idx = ((n as f64 - 1.0) * p).round() as usize;
        sorted[idx.min(n - 1)]
    };
    LatencyStats {
        mean: sum / n as f64,
        p50: pct(0.50),
        p95: pct(0.95),
        p99: pct(0.99),
        max: sorted[n - 1],
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

// ---------------------------------------------------------------------------
// Synthetic PNG / JPEG / WebP image & metadata encoders (exact match to phase1_bench)
// ---------------------------------------------------------------------------

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn png_chunk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    let mut crc_input = Vec::with_capacity(4 + payload.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(payload);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    out
}

fn png_text_chunk(keyword: &str, value: &str) -> Vec<u8> {
    let mut data = Vec::with_capacity(keyword.len() + 1 + value.len());
    data.extend_from_slice(keyword.as_bytes());
    data.push(0);
    data.extend_from_slice(value.as_bytes());
    png_chunk(b"tEXt", &data)
}

fn png_itxt_chunk(keyword: &str, value: &str) -> Vec<u8> {
    let mut data = Vec::with_capacity(keyword.len() + 5 + value.len());
    data.extend_from_slice(keyword.as_bytes());
    data.extend_from_slice(&[0, 0, 0, 0, 0]);
    data.extend_from_slice(value.as_bytes());
    png_chunk(b"iTXt", &data)
}

fn build_exif_tiff(workflow: &str, prompt: &str, parameters: &str) -> Vec<u8> {
    let mut wf_bytes = workflow.as_bytes().to_vec();
    wf_bytes.push(0);
    let mut pr_bytes = prompt.as_bytes().to_vec();
    pr_bytes.push(0);
    let sw_bytes = b"ComfyUI\0".to_vec();

    let mut uc_bytes = Vec::with_capacity(8 + parameters.len());
    uc_bytes.extend_from_slice(b"ASCII\0\0\0");
    uc_bytes.extend_from_slice(parameters.as_bytes());

    let wf_inline = wf_bytes.len() <= 4;
    let pr_inline = pr_bytes.len() <= 4;
    let sw_inline = sw_bytes.len() <= 4;

    let mut dptr: u32 = 62;
    let wf_off = if wf_inline {
        0
    } else {
        let o = dptr;
        dptr += wf_bytes.len() as u32;
        o
    };
    let pr_off = if pr_inline {
        0
    } else {
        let o = dptr;
        dptr += pr_bytes.len() as u32;
        o
    };
    let sw_off = if sw_inline {
        0
    } else {
        let o = dptr;
        dptr += sw_bytes.len() as u32;
        o
    };

    let exif_ifd_off = dptr;
    dptr += 2 + 12 + 4;
    let uc_inline = uc_bytes.len() <= 4;
    let uc_off = if uc_inline { 0 } else { dptr };

    fn push_ascii_entry(out: &mut Vec<u8>, tag: u16, data: &[u8], off: u32) {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        if data.len() <= 4 {
            let mut padded = [0u8; 4];
            padded[..data.len()].copy_from_slice(data);
            out.extend_from_slice(&padded);
        } else {
            out.extend_from_slice(&off.to_le_bytes());
        }
    }

    let mut out = Vec::with_capacity(dptr as usize + uc_bytes.len());
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42u16.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());

    out.extend_from_slice(&4u16.to_le_bytes());
    push_ascii_entry(&mut out, 0x010E, &wf_bytes, wf_off);
    push_ascii_entry(&mut out, 0x010F, &pr_bytes, pr_off);
    push_ascii_entry(&mut out, 0x0131, &sw_bytes, sw_off);
    out.extend_from_slice(&0x8769u16.to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&exif_ifd_off.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    if !wf_inline {
        out.extend_from_slice(&wf_bytes);
    }
    if !pr_inline {
        out.extend_from_slice(&pr_bytes);
    }
    if !sw_inline {
        out.extend_from_slice(&sw_bytes);
    }

    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&0x9286u16.to_le_bytes());
    out.extend_from_slice(&7u16.to_le_bytes());
    out.extend_from_slice(&(uc_bytes.len() as u32).to_le_bytes());
    if uc_inline {
        let mut padded = [0u8; 4];
        padded[..uc_bytes.len()].copy_from_slice(&uc_bytes);
        out.extend_from_slice(&padded);
    } else {
        out.extend_from_slice(&uc_off.to_le_bytes());
    }
    out.extend_from_slice(&0u32.to_le_bytes());
    if !uc_inline {
        out.extend_from_slice(&uc_bytes);
    }
    out
}

fn riff_chunk(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len() + (payload.len() & 1));
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        out.push(0);
    }
    out
}

struct TemplatePayloads {
    png: Vec<[Vec<u8>; 2]>,
    jpeg: Vec<[Vec<u8>; 2]>,
    webp_vp8l: Vec<[Vec<u8>; 2]>,
}

fn build_rgb_image(w: u32, h: u32, gradient: bool, variant: u32) -> RgbImage {
    let mut img = RgbImage::new(w, h);
    if gradient {
        for (x, y, p) in img.enumerate_pixels_mut() {
            let r = (((x * 255) / w.max(1)) ^ (variant * 37)) as u8;
            let g = (((y * 255) / h.max(1)) ^ (variant * 73)) as u8;
            let b = ((((x + y) * 127) / (w + h).max(1)) + (variant * 19)) as u8;
            *p = Rgb([r, g, b]);
        }
    } else {
        let pixel = Rgb([
            (48 + variant * 31) as u8,
            (96 + variant * 53) as u8,
            (160 + variant * 29) as u8,
        ]);
        for p in img.pixels_mut() {
            *p = pixel;
        }
    }
    img
}

fn build_templates() -> TemplatePayloads {
    let mut png = Vec::with_capacity(RESOLUTIONS.len());
    let mut jpeg = Vec::with_capacity(RESOLUTIONS.len());
    let mut webp_vp8l = Vec::with_capacity(RESOLUTIONS.len());

    for (idx, &(w, h)) in RESOLUTIONS.iter().enumerate() {
        let mut p_pair = [Vec::new(), Vec::new()];
        let mut j_pair = [Vec::new(), Vec::new()];
        let mut w_pair = [Vec::new(), Vec::new()];

        for grad_i in 0..2 {
            let img = build_rgb_image(w, h, grad_i == 1, idx as u32);
            let raw = img.as_raw();

            let mut png_buf = Vec::new();
            PngEncoder::new_with_quality(
                &mut png_buf,
                CompressionType::Fast,
                PngFilterType::NoFilter,
            )
            .write_image(raw, w, h, ColorType::Rgb8.into())
            .expect("encode template PNG");
            p_pair[grad_i] = png_buf;

            let mut jpg_buf = Vec::new();
            JpegEncoder::new_with_quality(&mut jpg_buf, 85)
                .write_image(raw, w, h, ColorType::Rgb8.into())
                .expect("encode template JPEG");
            j_pair[grad_i] = jpg_buf;

            let mut webp_buf = Vec::new();
            WebPEncoder::new_lossless(&mut webp_buf)
                .write_image(raw, w, h, ColorType::Rgb8.into())
                .expect("encode template WebP");
            assert!(webp_buf.len() > 20 && &webp_buf[12..16] == b"VP8L");
            w_pair[grad_i] = webp_buf[12..].to_vec();
        }

        png.push(p_pair);
        jpeg.push(j_pair);
        webp_vp8l.push(w_pair);
    }

    TemplatePayloads {
        png,
        jpeg,
        webp_vp8l,
    }
}

struct BatchSpec {
    prompt: String,
    negative: String,
    model: &'static str,
    sampler: &'static str,
    seed_val: u64,
}

fn build_batch_specs(num_batches: usize, rng: &mut StdRng) -> Vec<BatchSpec> {
    const NUM_THEMES: usize = 120;
    let mut theme_cores: Vec<Vec<&'static str>> = Vec::with_capacity(NUM_THEMES);
    for t in 0..NUM_THEMES {
        let mut trng = StdRng::seed_from_u64(SEED.wrapping_add(50_000 + t as u64));
        let mut used: HashSet<&'static str> = HashSet::new();
        let mut core = Vec::with_capacity(20);
        while core.len() < 20 {
            let pick = DANBOORU_TAGS[trng.gen_range(0..DANBOORU_TAGS.len())];
            if used.insert(pick) {
                core.push(pick);
            }
        }
        theme_cores.push(core);
    }

    let mut specs = Vec::with_capacity(num_batches);
    for b in 0..num_batches {
        let theme = &theme_cores[b % NUM_THEMES];
        let extra_count: usize = rng.gen_range(4..=10);
        let mut tags = Vec::with_capacity(28 + extra_count);
        let mut used: HashSet<&'static str> = HashSet::new();
        tags.push("1girl".to_string());
        if b % 10 < 6 {
            tags.push("smile".to_string());
        }
        if b % 4 == 0 {
            tags.push("classroom".to_string());
        }
        if b % 7 == 0 {
            tags.push("monochrome".to_string());
        }
        if b % 5 == 0 {
            tags.push("blonde hair".to_string());
        }
        if b % 9 == 0 {
            tags.push("blonde eyes".to_string());
        }
        if b % 11 == 0 {
            tags.push("blondish".to_string());
        }
        for &t in theme {
            if used.insert(t) {
                tags.push(t.to_string());
            }
        }
        tags.push(format!("batch_{b:04}"));

        let mut added = 0usize;
        while added < extra_count {
            let pick = DANBOORU_TAGS[rng.gen_range(0..DANBOORU_TAGS.len())];
            if used.insert(pick) {
                tags.push(pick.to_string());
                added += 1;
            }
        }

        specs.push(BatchSpec {
            prompt: tags.join(", "),
            negative: "lowres, bad anatomy, worst quality, low quality".to_string(),
            model: CHECKPOINTS[b % CHECKPOINTS.len()],
            sampler: SAMPLERS[b % SAMPLERS.len()],
            seed_val: 100_000 + b as u64,
        });
    }
    specs
}

struct GeneratedDataset {
    root: PathBuf,
    paths: Vec<String>,
    comfy_png_paths: Vec<String>,
    mixed_200_paths: Vec<String>,
    first_sub_folder: String,
    total_bytes: u64,
}

fn generate_dataset(
    root: &Path,
    count: usize,
    templates: &TemplatePayloads,
    seed_offset: u64,
) -> GeneratedDataset {
    fs::create_dir_all(root).expect("create dataset root");
    let subdirs = 10usize;
    let mut sub_paths = Vec::with_capacity(subdirs);
    for i in 0..subdirs {
        let name = if i < subdirs - 1 {
            format!("set_{i:02}")
        } else {
            "한글_세트".to_string()
        };
        let p = root.join(name);
        fs::create_dir_all(&p).expect("create subdir");
        sub_paths.push(p);
    }

    let mut rng = StdRng::seed_from_u64(SEED + seed_offset);
    let batch_size = 4usize;
    let num_batches = count.div_ceil(batch_size);
    let specs = build_batch_specs(num_batches, &mut rng);
    let past_mtime = SystemTime::now() - Duration::from_secs(120);

    let mut paths = Vec::with_capacity(count);
    let mut comfy_png_paths = Vec::new();
    let mut mixed_200_paths = Vec::new();
    let mut total_bytes = 0u64;

    for idx in 0..count {
        let spec = &specs[idx / batch_size];
        let res_idx = idx % RESOLUTIONS.len();
        let (w, h) = RESOLUTIONS[res_idx];
        let grad_i = usize::from(idx < 200);
        let sub_dir = &sub_paths[idx % subdirs];
        let slot = idx % 20;

        let (ext, bytes, is_comfy_png) = if slot <= 6 {
            let prompt_graph = json!({
                "4": {
                    "class_type": "CheckpointLoaderSimple",
                    "inputs": { "ckpt_name": spec.model },
                    "_meta": { "title": "Load Checkpoint" }
                },
                "6": {
                    "class_type": "CLIPTextEncode",
                    "inputs": { "text": spec.prompt, "clip": ["4", 1] },
                    "_meta": { "title": "CLIP Text Encode (Positive)" }
                },
                "7": {
                    "class_type": "CLIPTextEncode",
                    "inputs": { "text": spec.negative, "clip": ["4", 1] },
                    "_meta": { "title": "CLIP Text Encode (Negative)" }
                },
                "3": {
                    "class_type": "KSampler",
                    "inputs": {
                        "seed": spec.seed_val + idx as u64,
                        "steps": 24,
                        "cfg": 6.5,
                        "sampler_name": spec.sampler,
                        "scheduler": "normal",
                        "denoise": 1.0,
                        "model": ["4", 0],
                        "positive": ["6", 0],
                        "negative": ["7", 0],
                        "latent_image": ["5", 0]
                    },
                    "_meta": { "title": "KSampler" }
                }
            });
            let workflow_json = json!({
                "last_node_id": 9,
                "nodes": [
                    { "id": 4, "type": "CheckpointLoaderSimple", "widgets_values": [spec.model] },
                    { "id": 6, "type": "CLIPTextEncode", "title": "Positive", "widgets_values": [spec.prompt] },
                    { "id": 7, "type": "CLIPTextEncode", "title": "Negative", "widgets_values": [spec.negative] },
                    { "id": 3, "type": "KSampler", "widgets_values": [spec.seed_val + idx as u64, "fixed", 24, 6.5, spec.sampler, "normal", 1.0] }
                ]
            });
            let base = &templates.png[res_idx][grad_i];
            let c1 = png_text_chunk("prompt", &prompt_graph.to_string());
            let c2 = png_text_chunk("workflow", &workflow_json.to_string());
            let mut out = Vec::with_capacity(base.len() + c1.len() + c2.len());
            out.extend_from_slice(&base[..33]);
            out.extend_from_slice(&c1);
            out.extend_from_slice(&c2);
            out.extend_from_slice(&base[33..]);
            ("png", out, true)
        } else if slot <= 13 {
            let params = format!(
                "{}\nNegative prompt: {}\nSteps: 28, Sampler: {}, CFG scale: 7, Seed: {}, Size: {}x{}, Model: {}",
                spec.prompt,
                spec.negative,
                spec.sampler,
                spec.seed_val + idx as u64,
                w,
                h,
                spec.model
            );
            let base = &templates.png[res_idx][grad_i];
            let trailing = idx % 2 == 1;
            let chunk = if trailing {
                png_itxt_chunk("parameters", &params)
            } else {
                png_text_chunk("parameters", &params)
            };
            let mut out = Vec::with_capacity(base.len() + chunk.len());
            if trailing {
                let iend_pos = base.len() - 12;
                out.extend_from_slice(&base[..iend_pos]);
                out.extend_from_slice(&chunk);
                out.extend_from_slice(&base[iend_pos..]);
            } else {
                out.extend_from_slice(&base[..33]);
                out.extend_from_slice(&chunk);
                out.extend_from_slice(&base[33..]);
            }
            ("png", out, false)
        } else if slot <= 17 {
            let params = format!(
                "{}\nNegative prompt: {}\nSteps: 28, Sampler: {}, CFG scale: 7, Seed: {}, Size: {}x{}, Model: {}",
                spec.prompt,
                spec.negative,
                spec.sampler,
                spec.seed_val + idx as u64,
                w,
                h,
                spec.model
            );
            let tiff = build_exif_tiff("", "", &params);
            let mut app1 = Vec::with_capacity(2 + 2 + 6 + tiff.len());
            app1.extend_from_slice(&[0xFF, 0xE1]);
            app1.extend_from_slice(&((2 + 6 + tiff.len()) as u16).to_be_bytes());
            app1.extend_from_slice(b"Exif\0\0");
            app1.extend_from_slice(&tiff);
            let base = &templates.jpeg[res_idx][grad_i];
            let mut out = Vec::with_capacity(base.len() + app1.len());
            out.extend_from_slice(&base[..2]);
            out.extend_from_slice(&app1);
            out.extend_from_slice(&base[2..]);
            ("jpg", out, false)
        } else {
            let params = format!(
                "{}\nNegative prompt: {}\nSteps: 28, Sampler: {}, CFG scale: 7, Seed: {}, Size: {}x{}, Model: {}",
                spec.prompt,
                spec.negative,
                spec.sampler,
                spec.seed_val + idx as u64,
                w,
                h,
                spec.model
            );
            let tiff = build_exif_tiff("", "", &params);
            let mut vp8x_payload = Vec::with_capacity(10);
            vp8x_payload.extend_from_slice(&0x08u32.to_le_bytes());
            let wm1 = (w - 1).to_le_bytes();
            let hm1 = (h - 1).to_le_bytes();
            vp8x_payload.extend_from_slice(&wm1[..3]);
            vp8x_payload.extend_from_slice(&hm1[..3]);

            let vp8x_chunk = riff_chunk(b"VP8X", &vp8x_payload);
            let vp8l_chunk = &templates.webp_vp8l[res_idx][grad_i];
            let exif_chunk = riff_chunk(b"EXIF", &tiff);
            let riff_body_len = 4 + vp8x_chunk.len() + vp8l_chunk.len() + exif_chunk.len();

            let mut out = Vec::with_capacity(8 + riff_body_len);
            out.extend_from_slice(b"RIFF");
            out.extend_from_slice(&(riff_body_len as u32).to_le_bytes());
            out.extend_from_slice(b"WEBP");
            out.extend_from_slice(&vp8x_chunk);
            out.extend_from_slice(vp8l_chunk);
            out.extend_from_slice(&exif_chunk);
            ("webp", out, false)
        };

        let fp = sub_dir.join(format!("img_{idx:05}.{ext}"));
        let mut f = File::create(&fp).expect("create synthetic image");
        f.write_all(&bytes).expect("write synthetic image");
        let _ = f.set_modified(past_mtime);
        total_bytes += bytes.len() as u64;

        let norm = normalize_folder_scope(&fp.to_string_lossy());
        if is_comfy_png && comfy_png_paths.len() < 200 {
            comfy_png_paths.push(norm.clone());
        }
        if idx < 200 {
            mixed_200_paths.push(norm.clone());
        }
        paths.push(norm);
    }

    for path in paths.iter().take(20) {
        let ex = extract_metadata(path).expect("smoke extract_metadata");
        assert!(
            ex.metadata.prompt.as_ref().is_some_and(|p| !p.is_empty()),
            "missing prompt in {path}"
        );
        assert!(
            ex.width >= 768 && ex.height >= 768,
            "unexpected dims {}x{} in {path}",
            ex.width,
            ex.height
        );
    }

    GeneratedDataset {
        root: root.to_path_buf(),
        paths,
        comfy_png_paths,
        mixed_200_paths,
        first_sub_folder: normalize_folder_scope(&sub_paths[0].to_string_lossy()),
        total_bytes,
    }
}

// ---------------------------------------------------------------------------
// GPUI DTO / Layout Helpers (matching apps/comfyview-gpui/src/main.rs)
// ---------------------------------------------------------------------------

fn hydrate_image_dtos(db: &DbState, images: &[ImageInfo]) -> Vec<ImageItemDto> {
    if images.is_empty() {
        return Vec::new();
    }
    let paths: Vec<String> = images.iter().map(|i| i.path.clone()).collect();
    let batch_keys = db
        .read(|conn| conn.get_batch_keys(&paths).map_err(|e| e.to_string()))
        .unwrap_or_default();

    images
        .iter()
        .enumerate()
        .map(|(ix, info)| {
            let bkey = batch_keys.get(ix).copied().unwrap_or(0) as u64;
            ImageItemDto::from_image_info(info, 0, 0, bkey)
        })
        .collect()
}

fn build_masonry_layout(dtos: &[ImageItemDto]) -> MasonryLayout {
    let items: Vec<MasonryItem> = dtos
        .iter()
        .enumerate()
        .map(|(ix, d)| d.to_masonry_item(ix as u64 + 1, 0x3b82f6))
        .collect();
    MasonryLayout::compute_for_items(&items, 1280.0, 5, GAP)
}

// ---------------------------------------------------------------------------
// GPU / Process helpers
// ---------------------------------------------------------------------------

fn query_nvidia_smi_vram_mb() -> (Option<u64>, Vec<(u32, u64)>) {
    let total_used = Command::new("nvidia-smi")
        .args(["--query-gpu=memory.used", "--format=csv,noheader,nounits"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.lines().next()?.trim().parse::<u64>().ok());

    let procs = Command::new("nvidia-smi")
        .args([
            "--query-compute-apps=pid,used_memory",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| {
            s.lines()
                .filter_map(|line| {
                    let mut parts = line.split(',').map(str::trim);
                    let pid = parts.next()?.parse::<u32>().ok()?;
                    let mem = parts.next()?.parse::<u64>().ok()?;
                    Some((pid, mem))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    (total_used, procs)
}

fn count_ml_worker_python_processes() -> usize {
    let out = Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "(Get-CimInstance Win32_Process -Filter \"Name='python.exe'\" | Where-Object { $_.CommandLine -like '*v3.ml_worker*' }).Count",
        ])
        .output();
    out.ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Benchmark 1 & 2: CoreServices Init + DirectScannerHost Scan + Layout + Search
// ---------------------------------------------------------------------------

fn bench_scan_and_search(
    label: &str,
    dataset: &GeneratedDataset,
    app_data_root: &Path,
) -> (Arc<DbState>, serde_json::Value) {
    let core_dir = app_data_root.join(format!("core_{label}"));
    let t_init = Instant::now();
    let core = CoreServices::init_in_dir(core_dir, false).expect("CoreServices::init_in_dir");
    let core_init_ms = ms(t_init.elapsed());

    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let done_sink = Arc::clone(&done);
    let sink: ScanEventSink = Arc::new(move |event| {
        if let ScanEvent::IndexProgress(p) = event {
            if !p.is_indexing {
                *done_sink.0.lock().unwrap() = true;
                done_sink.1.notify_all();
            }
        }
    });
    let host: Arc<DirectScannerHost> = core.make_scanner_host(Some(sink));
    let root_str = normalize_folder_scope(&dataset.root.to_string_lossy());

    let wait_indexing_done = || {
        let (lock, cv) = &*done;
        let mut guard = lock.lock().unwrap();
        while !*guard {
            guard = cv.wait(guard).unwrap();
        }
    };

    // 1. Cold Scan + GPUI In-Process Hydration + Batch Map + Masonry Layout (0 JSON IPC bytes)
    *done.0.lock().unwrap() = false;
    let t0 = Instant::now();
    let (prep_root, target) = prepare_scan_directory(
        &core.watcher,
        Arc::clone(&host),
        &root_str,
        SortMethod::NameAsc,
        true,
    )
    .expect("prepare cold scan");
    let (disk_entries, _) = walk_complete_images(&prep_root, 99);
    let scan_res = finalize_scan_directory(
        Arc::clone(&host),
        prep_root,
        target,
        true,
        SortMethod::NameAsc,
        false,
        disk_entries,
    );
    let cold_listing_ms = ms(t0.elapsed());

    let t_hydrate = Instant::now();
    let dtos = hydrate_image_dtos(&core.db, &scan_res.images);
    let batch_map = compute_batch_map_from_items(&dtos);
    let layout = build_masonry_layout(&dtos);
    let cold_hydrate_layout_ms = ms(t_hydrate.elapsed());
    let cold_listing_to_layout_ms = ms(t0.elapsed());
    assert_eq!(dtos.len(), dataset.paths.len());
    assert_eq!(batch_map.len(), dataset.paths.len());
    assert_eq!(layout.len(), dataset.paths.len());

    wait_indexing_done();
    let cold_total_ms = ms(t0.elapsed());
    let cold_throughput = dataset.paths.len() as f64 / (cold_total_ms / 1000.0);

    // Measure equivalent JSON payload avoided by GPUI in-process move (outside timed path)
    let equivalent_cold_json_bytes = serde_json::to_vec(&scan_res)
        .expect("measure equivalent ScanResult JSON")
        .len();

    // Clear watcher handle before 0% incremental measurement and cleanup
    if let Ok(mut ws) = core.watcher.0.lock() {
        ws.watcher = None;
    }

    // 2. Incremental Re-Scan (0% changed)
    let t_inc0 = Instant::now();
    let (mut entries0, _) = walk_complete_images(&root_str, 99);
    sort_images(&mut entries0, SortMethod::NameAsc);
    let inc0_listing_ms = ms(t_inc0.elapsed());
    let t_inc0_hyd = Instant::now();
    let dtos0 = hydrate_image_dtos(&core.db, &entries0);
    let _bmap0 = compute_batch_map_from_items(&dtos0);
    let _lay0 = build_masonry_layout(&dtos0);
    let inc0_hydrate_layout_ms = ms(t_inc0_hyd.elapsed());
    let inc0_listing_to_layout_ms = ms(t_inc0.elapsed());

    let entries0_bg = entries0.clone();
    let equivalent_inc0_json_bytes = serde_json::to_vec(&entries0)
        .expect("measure equivalent entries0 JSON")
        .len();
    run_background_indexer(
        host.as_ref(),
        999_001,
        &root_str,
        true,
        false,
        0,
        entries0,
        entries0_bg,
    );
    let inc0_total_ms = ms(t_inc0.elapsed());

    // 3. Incremental Re-Scan (1% added)
    let mod_count = (dataset.paths.len() / 100).max(1);
    let mut mod_files = Vec::with_capacity(mod_count);
    for (i, p) in dataset.paths.iter().take(mod_count).enumerate() {
        let src = Path::new(p);
        let copy_path = src.with_file_name(format!("inc_added_{i:04}.png"));
        let raw = fs::read(src).expect("read for 1% add");
        fs::write(&copy_path, &raw).expect("write 1% add");
        if let Ok(f) = File::options().write(true).open(&copy_path) {
            let _ = f.set_modified(SystemTime::now() - Duration::from_secs(60));
        }
        mod_files.push(copy_path);
    }

    *done.0.lock().unwrap() = false;
    let t_inc1 = Instant::now();
    let (prep1, target1) = prepare_scan_directory(
        &core.watcher,
        Arc::clone(&host),
        &root_str,
        SortMethod::NameAsc,
        true,
    )
    .expect("prepare 1% scan");
    let (entries1, _) = walk_complete_images(&prep1, 99);
    let res1 = finalize_scan_directory(
        Arc::clone(&host),
        prep1,
        target1,
        true,
        SortMethod::NameAsc,
        false,
        entries1,
    );
    let inc1_listing_ms = ms(t_inc1.elapsed());
    let dtos1 = hydrate_image_dtos(&core.db, &res1.images);
    let _bmap1 = compute_batch_map_from_items(&dtos1);
    let _lay1 = build_masonry_layout(&dtos1);
    let inc1_listing_to_layout_ms = ms(t_inc1.elapsed());
    wait_indexing_done();
    let inc1_total_ms = ms(t_inc1.elapsed());

    // Remove added files & restore clean DB count
    if let Ok(mut ws) = core.watcher.0.lock() {
        ws.watcher = None;
    }
    let mut removed_norm = Vec::with_capacity(mod_files.len());
    for f in &mod_files {
        removed_norm.push(normalize_folder_scope(&f.to_string_lossy()));
        let _ = fs::remove_file(f);
    }
    let _ = core
        .db
        .write(|db| db.delete_images(&removed_norm).map_err(|e| e.to_string()));

    // 4. Prompt Search (FTS5 + Tag Filter + Autocomplete)
    let sub = &dataset.first_sub_folder;
    let t_suggest_cold = Instant::now();
    let cold_suggest_hits = suggest_tags(&core.db, &root_str, true, "blon")
        .expect("cold suggest_tags")
        .len();
    let cold_suggest_ms = ms(t_suggest_cold.elapsed());

    let mut search_results = Vec::new();
    let db_ref = &core.db;
    {
        let search_cases: [(&str, Box<dyn Fn() -> usize>); 6] = [
            (
                "DB::search(\"1girl, smile\") [single subdir]",
                Box::new(|| {
                    db_ref
                        .read(|db| db.search(sub, "1girl, smile").map_err(|e| e.to_string()))
                        .expect("search")
                        .len()
                }),
            ),
            (
                "DB::search(\"1girl, -monochrome\") [single subdir, literal FTS5]",
                Box::new(|| {
                    db_ref
                        .read(|db| {
                            db.search(sub, "1girl, -monochrome")
                                .map_err(|e| e.to_string())
                        })
                        .expect("neg search")
                        .len()
                }),
            ),
            (
                "DB::search(\"1girl, classroom\") [single subdir]",
                Box::new(|| {
                    db_ref
                        .read(|db| db.search(sub, "1girl, classroom").map_err(|e| e.to_string()))
                        .expect("classroom search")
                        .len()
                }),
            ),
            (
                "DB::search(\"ab\") [single subdir, <3 char LIKE fallback]",
                Box::new(|| {
                    db_ref
                        .read(|db| db.search(sub, "ab").map_err(|e| e.to_string()))
                        .expect("short LIKE search")
                        .len()
                }),
            ),
            (
                "DB::search_advanced(\"classroom\", model, sampler, recursive)",
                Box::new(|| {
                    db_ref
                        .read(|db| {
                            db.search_advanced(
                                &root_str,
                                "classroom",
                                "sd_xl_base_1.0.safetensors",
                                "euler",
                                SortMethod::NameAsc,
                                true,
                            )
                            .map_err(|e| e.to_string())
                        })
                        .expect("search_advanced")
                        .len()
                }),
            ),
            (
                "suggest_tags(\"blon\", recursive) [cached]",
                Box::new(|| {
                    suggest_tags(db_ref, &root_str, true, "blon")
                        .expect("suggest_tags")
                        .len()
                }),
            ),
        ];

        for (name, f) in &search_cases {
            let mut hits = 0usize;
            for _ in 0..20 {
                hits = f();
            }
            let mut samples = Vec::with_capacity(200);
            for _ in 0..200 {
                let t = Instant::now();
                hits = f();
                samples.push(ms(t.elapsed()));
            }
            let st = summarize(&samples);
            search_results.push(json!({
                "query": name,
                "hits": hits,
                "p50_ms": st.p50,
                "p95_ms": st.p95,
                "p99_ms": st.p99,
                "max_ms": st.max,
            }));
        }
    }

    // In-process `ImageInfo -> ImageItemDto` conversion cost vs JSON IPC serialization
    let sample_infos = core
        .db
        .read(|db| {
            db.search(sub, "1girl, smile")
                .map_err(|e| e.to_string())
        })
        .expect("sample hits for dto conversion");
    let sample_json_bytes = serde_json::to_vec(&sample_infos)
        .expect("serialize sample search hits")
        .len();
    for _ in 0..20 {
        let converted: Vec<ImageItemDto> = sample_infos
            .iter()
            .map(|info| ImageItemDto::from_image_info(info, 0, 0, 0))
            .collect();
        std::hint::black_box(&converted);
    }
    let mut dto_conv_samples = Vec::with_capacity(200);
    let mut json_ser_samples = Vec::with_capacity(200);
    for _ in 0..200 {
        let t_dto = Instant::now();
        let converted: Vec<ImageItemDto> = sample_infos
            .iter()
            .map(|info| ImageItemDto::from_image_info(info, 0, 0, 0))
            .collect();
        dto_conv_samples.push(ms(t_dto.elapsed()));
        std::hint::black_box(&converted);

        let t_json = Instant::now();
        let payload = serde_json::to_vec(&sample_infos).expect("json ser");
        json_ser_samples.push(ms(t_json.elapsed()));
        std::hint::black_box(&payload);
    }
    let dto_stats = summarize(&dto_conv_samples);
    let json_stats = summarize(&json_ser_samples);

    let summary = json!({
        "n": dataset.paths.len(),
        "dataset_mb": dataset.total_bytes as f64 / (1024.0 * 1024.0),
        "core_init_ms": core_init_ms,
        "cold_listing_ms": cold_listing_ms,
        "cold_hydrate_layout_ms": cold_hydrate_layout_ms,
        "cold_listing_to_layout_ms": cold_listing_to_layout_ms,
        "cold_ipc_json_bytes": 0,
        "cold_equivalent_json_bytes": equivalent_cold_json_bytes,
        "cold_total_ms": cold_total_ms,
        "cold_images_per_sec": cold_throughput,
        "inc0_listing_ms": inc0_listing_ms,
        "inc0_hydrate_layout_ms": inc0_hydrate_layout_ms,
        "inc0_listing_to_layout_ms": inc0_listing_to_layout_ms,
        "inc0_ipc_json_bytes": 0,
        "inc0_equivalent_json_bytes": equivalent_inc0_json_bytes,
        "inc0_total_ms": inc0_total_ms,
        "inc1_added": mod_count,
        "inc1_listing_ms": inc1_listing_ms,
        "inc1_listing_to_layout_ms": inc1_listing_to_layout_ms,
        "inc1_total_ms": inc1_total_ms,
        "suggest_cold_ms": cold_suggest_ms,
        "suggest_cold_hits": cold_suggest_hits,
        "search": search_results,
        "dto_conversion": {
            "hits_count": sample_infos.len(),
            "json_bytes_saved": sample_json_bytes,
            "in_process_dto_p50_ms": dto_stats.p50,
            "in_process_dto_p95_ms": dto_stats.p95,
            "json_serialize_p50_ms": json_stats.p50,
            "json_serialize_p95_ms": json_stats.p95,
        }
    });

    let db = Arc::clone(&core.db);
    drop(host);
    drop(core);
    (db, summary)
}

// ---------------------------------------------------------------------------
// Benchmark 3: Zero-Copy Thumbnail -> RenderImage + TextureLruCache + Masonry
// ---------------------------------------------------------------------------

fn count_dir_files(dir: &Path) -> usize {
    if !dir.exists() {
        return 0;
    }
    fs::read_dir(dir)
        .map(|rd| rd.filter_map(Result::ok).count())
        .unwrap_or(0)
}

fn bench_thumbnails_gpui(
    mixed_200: &[String],
    paths_1k: &[String],
    cache_root: &Path,
) -> serde_json::Value {
    let seq_cache = cache_root.join("seq");
    let sched_seq = ThumbScheduler::new(ThumbConfig {
        cache_dir: seq_cache.clone(),
        max_cache_bytes: 1024 * 1024 * 1024,
        max_concurrent_decodes: max_decodes(),
    });

    let mut lru = TextureLruCache::new(DEFAULT_MAX_CACHE_ENTRIES, DEFAULT_MAX_CACHE_BYTES);
    let mut keys = Vec::with_capacity(mixed_200.len());

    // 1. Cold Sequential (200): request_rgba -> rgba_thumbnail_to_render_image -> TextureLruCache
    let mut total_latencies = Vec::with_capacity(mixed_200.len());
    let mut decode_resize_latencies = Vec::with_capacity(mixed_200.len());
    let mut swizzle_latencies = Vec::with_capacity(mixed_200.len());
    let mut total_rgba_bytes = 0usize;

    let t_cold_seq = Instant::now();
    for (idx, p) in mixed_200.iter().enumerate() {
        let t_item = Instant::now();

        let t_dec = Instant::now();
        let thumb = sched_seq
            .request_rgba(p, 512, ThumbPriority::Visible, None)
            .expect("cold request_rgba");
        assert!(
            thumb.cache_path.is_none(),
            "cold request_rgba must not write disk cache_path"
        );
        let dec_ms = ms(t_dec.elapsed());

        let t_swiz = Instant::now();
        let (render_img, byte_len) =
            rgba_thumbnail_to_render_image(thumb).expect("rgba_thumbnail_to_render_image");
        let key = TextureKey {
            id: idx as u64 + 1,
            mtime: 1_700_000_000,
            target_size: 512,
        };
        let evicted = lru.insert(key, render_img, Some(byte_len));
        assert!(
            evicted.is_empty(),
            "200 items must fit inside 512-entry / 256MiB TextureLruCache"
        );
        let swiz_ms = ms(t_swiz.elapsed());

        let item_ms = ms(t_item.elapsed());
        decode_resize_latencies.push(dec_ms);
        swizzle_latencies.push(swiz_ms);
        total_latencies.push(item_ms);
        total_rgba_bytes += byte_len;
        keys.push(key);
    }
    let cold_seq_total_ms = ms(t_cold_seq.elapsed());
    let seq_disk_files = count_dir_files(&seq_cache);
    assert_eq!(
        seq_disk_files, 0,
        "Zero-copy RGBA pipeline wrote {seq_disk_files} unexpected files to seq_cache"
    );

    let total_stats = summarize(&total_latencies);
    let dec_stats = summarize(&decode_resize_latencies);
    let swiz_stats = summarize(&swizzle_latencies);

    // 2. Cold Concurrent Batch (8 caller threads / max_decodes() workers)
    let par_cache = cache_root.join("par");
    let sched_par = Arc::new(ThumbScheduler::new(ThumbConfig {
        cache_dir: par_cache.clone(),
        max_cache_bytes: 1024 * 1024 * 1024,
        max_concurrent_decodes: max_decodes(),
    }));
    let t_cold_par = Instant::now();
    std::thread::scope(|s| {
        let workers = 8usize;
        let chunk = mixed_200.len().div_ceil(workers);
        for slice in mixed_200.chunks(chunk) {
            let sched = Arc::clone(&sched_par);
            s.spawn(move || {
                for p in slice {
                    let thumb = sched
                        .request_rgba(p, 512, ThumbPriority::Visible, None)
                        .expect("par cold request_rgba");
                    let (render_img, byte_len) = rgba_thumbnail_to_render_image(thumb)
                        .expect("par rgba_thumbnail_to_render_image");
                    std::hint::black_box((render_img.id, byte_len));
                }
            });
        }
    });
    let cold_par_total_ms = ms(t_cold_par.elapsed());
    let cold_par_tput = mixed_200.len() as f64 / (cold_par_total_ms / 1000.0);
    let par_disk_files = count_dir_files(&par_cache);
    assert_eq!(
        par_disk_files, 0,
        "Zero-copy RGBA concurrent pipeline wrote {par_disk_files} unexpected files to par_cache"
    );

    // 3. Dimensions batch(1,000)
    let t_dims = Instant::now();
    let dims = get_image_dimensions_batch(paths_1k);
    let dims_ms = ms(t_dims.elapsed());
    assert_eq!(dims.len(), paths_1k.len());

    // 4. Warm GPU Texture LRU Hit (200 images x 200 loops = 40,000 lookups)
    // Warm up once before timing
    for k in &keys {
        let hit = lru.get(k).expect("warmup lru hit");
        std::hint::black_box(hit.id);
    }
    let loops = 200usize;
    let mut per_hit_us_samples = Vec::with_capacity(loops);
    let t_warm_all = Instant::now();
    for _ in 0..loops {
        let t_loop = Instant::now();
        for k in &keys {
            let hit = lru.get(k).expect("warm lru hit");
            std::hint::black_box(hit.id);
        }
        let loop_us = t_loop.elapsed().as_secs_f64() * 1_000_000.0;
        per_hit_us_samples.push(loop_us / keys.len() as f64);
    }
    let warm_total_ms = ms(t_warm_all.elapsed());
    let warm_us = summarize(&per_hit_us_samples);

    // 5. Masonry CPU Microbenchmark (10k/50k layout + 1,000 binary-search visible queries)
    let masonry_bench = masonry::run_masonry_benchmarks();

    json!({
        "count": mixed_200.len(),
        "max_concurrent_decodes": max_decodes(),
        "seq_disk_files_written": seq_disk_files,
        "par_disk_files_written": par_disk_files,
        "cold_seq_total_ms": cold_seq_total_ms,
        "cold_seq_mean_ms": total_stats.mean,
        "cold_seq_p50_ms": total_stats.p50,
        "cold_seq_p95_ms": total_stats.p95,
        "cold_seq_p99_ms": total_stats.p99,
        "cold_seq_decode_resize_mean_ms": dec_stats.mean,
        "cold_seq_decode_resize_p50_ms": dec_stats.p50,
        "cold_seq_decode_resize_p95_ms": dec_stats.p95,
        "cold_seq_swizzle_render_mean_ms": swiz_stats.mean,
        "cold_seq_swizzle_render_p50_ms": swiz_stats.p50,
        "cold_seq_swizzle_render_p95_ms": swiz_stats.p95,
        "cold_par_total_ms": cold_par_total_ms,
        "cold_par_thumbs_per_sec": cold_par_tput,
        "dims_batch_1000_ms": dims_ms,
        "avg_rgba_bytes": total_rgba_bytes / mixed_200.len().max(1),
        "lru_entries": lru.len(),
        "lru_bytes": lru.current_bytes(),
        "lru_hit_count": lru.hit_count(),
        "lru_miss_count": lru.miss_count(),
        "warm_lru_loops": loops,
        "warm_lru_total_lookups": loops * keys.len(),
        "warm_lru_total_ms": warm_total_ms,
        "warm_lru_mean_us": warm_us.mean,
        "warm_lru_p50_us": warm_us.p50,
        "warm_lru_p95_us": warm_us.p95,
        "warm_lru_p99_us": warm_us.p99,
        "warm_lru_p50_ns": warm_us.p50 * 1000.0,
        "warm_lru_p95_ns": warm_us.p95 * 1000.0,
        "warm_lru_p99_ns": warm_us.p99 * 1000.0,
        "masonry_bench": masonry_bench,
    })
}

// ---------------------------------------------------------------------------
// Benchmark 4: Compare Follow (1 vs N) + Auto-Pair (500 vs N) + Workflow Summary
// ---------------------------------------------------------------------------

fn bench_compare_gpui(
    db_1k: &DbState,
    db_10k: &DbState,
    ds_1k: &GeneratedDataset,
    ds_10k: &GeneratedDataset,
) -> serde_json::Value {
    let paths_a_from_10k: Vec<String> = ds_10k.paths.iter().take(500).cloned().collect();
    let paths_a_from_1k: Vec<String> = ds_1k.paths.iter().take(500).cloned().collect();
    let folder_1k = normalize_folder_scope(&ds_1k.root.to_string_lossy());
    let folder_10k = normalize_folder_scope(&ds_10k.root.to_string_lossy());

    let run_batch_pair = |db: &DbState, paths_a: &[String], paths_b: &[String], folder_b: &str| {
        let cache = Arc::new(CompareCache::new());
        let t_cold = Instant::now();
        let cold_res = pair_images_by_prompt(
            db,
            paths_a,
            paths_b,
            Some(folder_b),
            0.5,
            Some(&cache),
        )
        .expect("cold batch pair");
        let _state = ComparePairingState::from_core(
            ComparePairingOrigin::Folder {
                path: folder_b.to_string(),
            },
            "bench".to_string(),
            &cold_res,
        );
        let cold_ms = ms(t_cold.elapsed());

        let json_bytes_saved = serde_json::to_vec(&cold_res)
            .expect("measure saved PairingResult JSON bytes")
            .len();

        let mut warm_samples = Vec::with_capacity(50);
        for _ in 0..50 {
            let t = Instant::now();
            let res = pair_images_by_prompt(
                db,
                paths_a,
                paths_b,
                Some(folder_b),
                0.5,
                Some(&cache),
            )
            .expect("warm batch pair");
            let st = ComparePairingState::from_core(
                ComparePairingOrigin::Folder {
                    path: folder_b.to_string(),
                },
                "bench".to_string(),
                &res,
            );
            warm_samples.push(ms(t.elapsed()));
            std::hint::black_box(&st);
        }
        let warm = summarize(&warm_samples);
        json!({
            "a": paths_a.len(),
            "b": paths_b.len(),
            "matched": cold_res.matched,
            "ipc_json_bytes": 0,
            "json_bytes_saved": json_bytes_saved,
            "cold_ms": cold_ms,
            "warm_p50_ms": warm.p50,
            "warm_p95_ms": warm.p95,
            "warm_p99_ms": warm.p99,
            "warm_max_ms": warm.max,
        })
    };

    // Interactive Compare Follow (`1 vs N`) matching `CompareViewController::schedule_follow_debounced`
    let run_follow_1_vs_n =
        |db: &DbState, paths_a: &[String], candidates: &[String]| {
            let cache = Arc::new(CompareCache::new());
            let slot_a = [paths_a[0].clone()];
            let t_cold = Instant::now();
            let cold_res = pair_images_by_prompt(
                db,
                &slot_a,
                candidates,
                None,
                0.5,
                Some(&cache),
            )
            .expect("cold follow 1 vs N");
            let cold_ms = ms(t_cold.elapsed());
            let cold_matched = cold_res.matched;

            let json_bytes_saved = serde_json::to_vec(&cold_res)
                .expect("measure saved Follow PairingResult JSON bytes")
                .len();

            // 50 warm iterations on same slot_a (pure cache hit)
            let mut warm_repeat_samples = Vec::with_capacity(50);
            for _ in 0..50 {
                let t = Instant::now();
                let res = pair_images_by_prompt(
                    db,
                    &slot_a,
                    candidates,
                    None,
                    0.5,
                    Some(&cache),
                )
                .expect("warm repeat follow");
                warm_repeat_samples.push(ms(t.elapsed()));
                std::hint::black_box(res.matched);
            }
            let warm_repeat = summarize(&warm_repeat_samples);

            // 50 cursor steps across distinct slot_a images (warm candidate cache, new slot_a)
            let mut warm_step_samples = Vec::with_capacity(50);
            let mut step_matched_total = 0usize;
            for i in 0..50 {
                let step_slot = [paths_a[(i * 4) % paths_a.len()].clone()];
                let t = Instant::now();
                let res = pair_images_by_prompt(
                    db,
                    &step_slot,
                    candidates,
                    None,
                    0.5,
                    Some(&cache),
                )
                .expect("warm cursor-step follow");
                warm_step_samples.push(ms(t.elapsed()));
                step_matched_total += res.matched;
            }
            let warm_step = summarize(&warm_step_samples);

            json!({
                "a": 1,
                "b": candidates.len(),
                "cold_matched": cold_matched,
                "step_50_matched_total": step_matched_total,
                "ipc_json_bytes": 0,
                "json_bytes_saved": json_bytes_saved,
                "cold_ms": cold_ms,
                "warm_repeat_p50_ms": warm_repeat.p50,
                "warm_repeat_p95_ms": warm_repeat.p95,
                "warm_repeat_p99_ms": warm_repeat.p99,
                "warm_repeat_max_ms": warm_repeat.max,
                "warm_cursor_step_p50_ms": warm_step.p50,
                "warm_cursor_step_p95_ms": warm_step.p95,
                "warm_cursor_step_p99_ms": warm_step.p99,
                "warm_cursor_step_max_ms": warm_step.max,
            })
        };

    let pair_500_1k = run_batch_pair(db_1k, &paths_a_from_10k, &ds_1k.paths, &folder_1k);
    let pair_500_10k = run_batch_pair(db_10k, &paths_a_from_1k, &ds_10k.paths, &folder_10k);
    let follow_1_1k = run_follow_1_vs_n(db_1k, &paths_a_from_10k, &ds_1k.paths);
    let follow_1_10k = run_follow_1_vs_n(db_10k, &paths_a_from_1k, &ds_10k.paths);

    // get_workflow_summary + CompareWorkflowSummary::from_core across 200 ComfyUI PNGs
    let mut wf_samples = Vec::with_capacity(ds_1k.comfy_png_paths.len());
    let mut wf_nodes = 0usize;
    let mut wf_json_bytes_total = 0usize;
    for p in &ds_1k.comfy_png_paths {
        let t = Instant::now();
        let summary = get_workflow_summary(p).expect("get_workflow_summary");
        let dto = CompareWorkflowSummary::from_core(&summary);
        wf_samples.push(ms(t.elapsed()));
        assert!(dto.available);
        wf_nodes = dto.nodes.len();
        wf_json_bytes_total += serde_json::to_vec(&summary)
            .expect("measure workflow summary json")
            .len();
    }
    let wf_stats = summarize(&wf_samples);

    json!({
        "pair_500_vs_1k": pair_500_1k,
        "pair_500_vs_10k": pair_500_10k,
        "follow_1_vs_1k": follow_1_1k,
        "follow_1_vs_10k": follow_1_10k,
        "workflow_summary_200": {
            "count": wf_samples.len(),
            "nodes_per_image": wf_nodes,
            "ipc_json_bytes": 0,
            "avg_json_bytes_saved": wf_json_bytes_total / wf_samples.len().max(1),
            "p50_ms": wf_stats.p50,
            "p95_ms": wf_stats.p95,
            "p99_ms": wf_stats.p99,
            "mean_ms": wf_stats.mean,
        }
    })
}

// ---------------------------------------------------------------------------
// Benchmark 5: AI Composer (SharedAiComposerService + AppTokioRuntime + Job Object)
// ---------------------------------------------------------------------------

async fn bench_ai_composer_gpui(
    temp_app_data: &Path,
    lazy_init_verified: bool,
) -> serde_json::Value {
    let (baseline_gpu_mb, baseline_procs) = query_nvidia_smi_vram_mb();
    let baseline_py = count_ml_worker_python_processes();

    let ml_cfg = MlWorkerConfig {
        python: None,
        tools_dir: None,
        idle_unload: Some(Duration::from_secs_f64(5.0)),
        request_timeout: Duration::from_secs(600),
        custom_args: None,
    };
    let ml_client = Arc::new(MlWorkerClient::new(ml_cfg));

    let composer_cfg = ComposerConfig {
        app_data_dir: temp_app_data.to_path_buf(),
        data_dir: None, // read-only %APPDATA%\com.kill9.comfyview\preference-lab\v3\lm_lora_suite
        kb_dir: None,
        tools_dir: None,
        python_override: None,
        comfy_output_dir: None,
        idle_unload_secs: Some(5.0),
        default_template_dir: None,
        unload_ml_vram_before_comfy: true,
        query_gpu_in_monitor: true,
        ml_request_timeout: Some(Duration::from_secs(600)),
    };
    let service = Arc::new(AiComposerService::with_ml_client(
        composer_cfg.clone(),
        Arc::clone(&ml_client),
    ));
    let shared = SharedAiComposerService::with_service(composer_cfg, "", Arc::clone(&service));
    assert!(shared.current().is_some());

    // 1. Cold spawn + ping
    let t_ping = Instant::now();
    let ping_res = ml_client.ping().await.expect("ml ping");
    let ping_ms = ms(t_ping.elapsed());

    // 2. Cold status() (imports torch)
    let t_status = Instant::now();
    let cold_status = service.ml_status().await.expect("cold ml_status");
    let cold_status_ms = ms(t_status.elapsed());

    // 3. Cold lora_produce(count=20)
    let t_cold_prod = Instant::now();
    let cold_prod = service
        .produce(
            ProduceRequest {
                count: 20,
                seed: Some(SEED),
                no_ledger: Some(true),
                ..ProduceRequest::default()
            },
            None,
            CancellationToken::new(),
        )
        .await
        .expect("cold produce");
    let cold_produce_ms = ms(t_cold_prod.elapsed());
    let (post_cold_gpu_mb, post_cold_procs) = query_nvidia_smi_vram_mb();
    let post_cold_status = service.ml_status().await.expect("post-cold ml_status");

    // 4. Warm lora_produce(count=20) x 3
    let mut warm_runs_ms = Vec::with_capacity(3);
    for r in 0..3u64 {
        let t = Instant::now();
        let res = service
            .produce(
                ProduceRequest {
                    count: 20,
                    seed: Some(SEED + 10 + r),
                    no_ledger: Some(true),
                    ..ProduceRequest::default()
                },
                None,
                CancellationToken::new(),
            )
            .await
            .expect("warm produce");
        assert_eq!(res.count, 20);
        warm_runs_ms.push(ms(t.elapsed()));
    }
    let warm_stats = summarize(&warm_runs_ms);
    let (peak_gpu_mb, peak_procs) = query_nvidia_smi_vram_mb();
    let peak_status = service.ml_status().await.expect("peak ml_status");

    // 5. Explicit unload_vram()
    let t_unload = Instant::now();
    let unload_res = service.unload_vram().await.expect("unload_vram");
    let unload_ms = ms(t_unload.elapsed());
    let (post_unload_gpu_mb, _) = query_nvidia_smi_vram_mb();
    let post_unload_status = service.ml_status().await.expect("post-unload ml_status");

    // 6. Idle VRAM unload (reload -> sleep 7s > 5s -> check loaded == [])
    let _ = service
        .produce(
            ProduceRequest {
                count: 20,
                seed: Some(SEED + 99),
                no_ledger: Some(true),
                ..ProduceRequest::default()
            },
            None,
            CancellationToken::new(),
        )
        .await
        .expect("reload before idle test");
    let pre_idle_status = service.ml_status().await.expect("pre-idle ml_status");
    tokio::time::sleep(Duration::from_secs(7)).await;
    let post_idle_status = service.ml_status().await.expect("post-idle ml_status");
    let (post_idle_gpu_mb, _) = query_nvidia_smi_vram_mb();

    // 7. cancel_active_ml() during count=200 (Win32 Job Object immediate kill)
    let first_progress = Arc::new(AtomicBool::new(false));
    let fp_flag = Arc::clone(&first_progress);
    let svc_bg = Arc::clone(&service);
    let cancel_tok = CancellationToken::new();
    let cancel_bg = cancel_tok.clone();
    let handle = tokio::spawn(async move {
        let sink = FnProgress(|_: &str, _: f64, _: &str| {
            fp_flag.store(true, Ordering::Release);
        });
        svc_bg
            .produce(
                ProduceRequest {
                    count: 200,
                    seed: Some(SEED + 200),
                    no_ledger: Some(true),
                    ..ProduceRequest::default()
                },
                Some(&sink),
                cancel_bg,
            )
            .await
    });

    let wait_start = Instant::now();
    while !first_progress.load(Ordering::Acquire) && wait_start.elapsed() < Duration::from_secs(3) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;

    let t_cancel = Instant::now();
    cancel_tok.cancel();
    service
        .cancel_active_ml()
        .await
        .expect("cancel_active_ml");
    let join_res = handle.await.expect("join produce(200)");
    let cancel_ms = ms(t_cancel.elapsed());

    tokio::time::sleep(Duration::from_millis(200)).await;
    let lingering_py = count_ml_worker_python_processes();
    let (final_gpu_mb, final_procs) = query_nvidia_smi_vram_mb();

    shared.shutdown().await;

    json!({
        "lazy_init_zero_python_verified": lazy_init_verified,
        "baseline_gpu_mb": baseline_gpu_mb,
        "baseline_compute_procs": baseline_procs,
        "baseline_ml_worker_python": baseline_py,
        "ping_ms": ping_ms,
        "ping_res": ping_res,
        "cold_status_ms": cold_status_ms,
        "cold_status_cuda": cold_status.get("cuda"),
        "cold_produce_20_ms": cold_produce_ms,
        "cold_produce_device": cold_prod.device,
        "post_cold_gpu_mb": post_cold_gpu_mb,
        "post_cold_procs": post_cold_procs,
        "post_cold_loaded": post_cold_status.get("loaded"),
        "post_cold_cuda": post_cold_status.get("cuda"),
        "warm_produce_20_runs_ms": warm_runs_ms,
        "warm_produce_20_mean_ms": warm_stats.mean,
        "warm_produce_20_p50_ms": warm_stats.p50,
        "peak_gpu_mb": peak_gpu_mb,
        "peak_procs": peak_procs,
        "peak_cuda": peak_status.get("cuda"),
        "unload_vram_ms": unload_ms,
        "unload_res": unload_res,
        "post_unload_gpu_mb": post_unload_gpu_mb,
        "post_unload_loaded": post_unload_status.get("loaded"),
        "post_unload_cuda": post_unload_status.get("cuda"),
        "pre_idle_loaded": pre_idle_status.get("loaded"),
        "post_idle_loaded": post_idle_status.get("loaded"),
        "post_idle_cuda": post_idle_status.get("cuda"),
        "post_idle_gpu_mb": post_idle_gpu_mb,
        "cancel_200_ms": cancel_ms,
        "cancel_200_aborted": join_res.is_err(),
        "lingering_ml_worker_python": lingering_py,
        "final_gpu_mb": final_gpu_mb,
        "final_compute_procs": final_procs,
    })
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if self.0.exists() {
            if let Err(e) = fs::remove_dir_all(&self.0) {
                eprintln!(
                    "[phase2_bench] Warning: failed to remove temp dir {}: {e}",
                    self.0.display()
                );
            } else {
                eprintln!("[phase2_bench] Cleaned temp dir: {}", self.0.display());
            }
        }
    }
}

fn main() {
    let bench_root = std::env::temp_dir().join(format!(
        "comfyview_bench_phase2_{}",
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _bench_guard = TempDirGuard(bench_root.clone());
    let app_data_dir = bench_root.join("app_data");
    let thumb_cache_dir = app_data_dir.join("thumb_cache");
    let ds_1k_dir = bench_root.join("dataset_1k");
    let ds_10k_dir = bench_root.join("dataset_10k");
    fs::create_dir_all(&app_data_dir).expect("create temp app_data");

    // Verify lazy SharedAiComposerService leaves current().is_none() & 0 python.exe
    let shared_lazy = SharedAiComposerService::new(app_data_dir.clone());
    let lazy_init_verified =
        shared_lazy.current().is_none() && count_ml_worker_python_processes() == 0;
    assert!(
        lazy_init_verified,
        "SharedAiComposerService::new must be lazy with 0 python.exe"
    );

    let t_rt = Instant::now();
    let mut rt = AppTokioRuntime::new().expect("AppTokioRuntime::new");
    let tokio_rt_init_ms = ms(t_rt.elapsed());

    eprintln!("[phase2_bench] Temp workspace: {}", bench_root.display());
    let t_gen = Instant::now();
    let templates = build_templates();
    let ds_1k = generate_dataset(&ds_1k_dir, 1_000, &templates, 0);
    let ds_10k = generate_dataset(&ds_10k_dir, 10_000, &templates, 100_000);
    let gen_ms = ms(t_gen.elapsed());
    eprintln!(
        "[phase2_bench] Generated 1k ({:.1} MiB) + 10k ({:.1} MiB) in {:.1} ms",
        ds_1k.total_bytes as f64 / (1024.0 * 1024.0),
        ds_10k.total_bytes as f64 / (1024.0 * 1024.0),
        gen_ms
    );

    eprintln!("[phase2_bench] Running GPUI CoreServices + DirectScannerHost + Search (N=1,000)...");
    let (db_1k, scan_search_1k) = bench_scan_and_search("1k", &ds_1k, &app_data_dir);

    eprintln!("[phase2_bench] Running GPUI CoreServices + DirectScannerHost + Search (N=10,000)...");
    let (db_10k, scan_search_10k) = bench_scan_and_search("10k", &ds_10k, &app_data_dir);

    eprintln!(
        "[phase2_bench] Running Zero-Copy Thumbnail -> RenderImage + TextureLruCache + Masonry..."
    );
    let thumbnails =
        bench_thumbnails_gpui(&ds_1k.mixed_200_paths, &ds_1k.paths, &thumb_cache_dir);

    eprintln!("[phase2_bench] Running Compare Auto-Pair (500 vs N) + Compare Follow (1 vs N)...");
    let compare = bench_compare_gpui(&db_1k, &db_10k, &ds_1k, &ds_10k);

    db_1k.close();
    db_10k.close();
    drop(db_1k);
    drop(db_10k);

    eprintln!("[phase2_bench] Running AI Composer (SharedAiComposerService + AppTokioRuntime)...");
    let ai_composer = rt
        .runtime_handle()
        .expect("AppTokioRuntime handle")
        .block_on(bench_ai_composer_gpui(&app_data_dir, lazy_init_verified));

    // Shut down AppTokioRuntime cleanly BEFORE temp cleanup
    rt.shutdown(Duration::from_secs(3));

    let report = json!({
        "dataset_gen_ms": gen_ms,
        "tokio_rt_init_ms": tokio_rt_init_ms,
        "scan_search_1k": scan_search_1k,
        "scan_search_10k": scan_search_10k,
        "thumbnails": thumbnails,
        "compare": compare,
        "ai_composer": ai_composer,
    });

    println!(
        "{}",
        serde_json::to_string_pretty(&report).expect("serialize report")
    );

    drop(_bench_guard);
}
