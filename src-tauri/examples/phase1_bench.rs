//! Reproducible Phase 1 Tauri Baseline Benchmark Runner.
//!
//! Exercises the exact `comfy-core` and `prompt-engine` APIs used by `src-tauri`
//! against deterministic synthetic 1,000- and 10,000-image SDXL datasets stored
//! strictly inside a unique folder under `$TEMP` (cleaned up on completion),
//! plus the live resident `tools/v3/ml_worker.py` via `AiComposerService` with
//! `no_ledger: Some(true)`.
//!
//! Run with:
//! `cargo run --release -p comfy-view --example phase1_bench`

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use comfy_core::compare::{get_workflow_summary, pair_images_by_prompt, CompareCache};
use comfy_core::db::{DbState, DB};
use comfy_core::metadata::extract_metadata;
use comfy_core::paths::normalize_folder_scope;
use comfy_core::scanner::{
    finalize_scan_directory, prepare_scan_directory, run_background_indexer, sort_images,
    suggest_tags, walk_complete_images, ScanEvent, ScannerHost, WatcherState,
};
use comfy_core::thumbnails::{
    get_image_dimensions_batch, max_decodes, ThumbConfig, ThumbPriority, ThumbScheduler,
};
use comfy_core::types::SortMethod;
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
    mean_ms: f64,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    max_ms: f64,
}

fn summarize_ms(samples: &[f64]) -> LatencyStats {
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = sorted.len();
    if n == 0 {
        return LatencyStats {
            mean_ms: 0.0,
            p50_ms: 0.0,
            p95_ms: 0.0,
            p99_ms: 0.0,
            max_ms: 0.0,
        };
    }
    let sum: f64 = sorted.iter().sum();
    let pct = |p: f64| -> f64 {
        let idx = ((n as f64 - 1.0) * p).round() as usize;
        sorted[idx.min(n - 1)]
    };
    LatencyStats {
        mean_ms: sum / n as f64,
        p50_ms: pct(0.50),
        p95_ms: pct(0.95),
        p99_ms: pct(0.99),
        max_ms: sorted[n - 1],
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

// ---------------------------------------------------------------------------
// Synthetic PNG / JPEG / WebP image & metadata encoders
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
    // [res_idx][is_gradient] -> (png_bytes, jpeg_bytes, webp_vp8l_chunk)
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
            PngEncoder::new_with_quality(&mut png_buf, CompressionType::Fast, PngFilterType::NoFilter)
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
            // `WebPEncoder` writes `RIFF <len> WEBP VP8L <chunk_len> ...`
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
    // Pre-build 120 deterministic theme cores (20 tags each) so cross-corpus Compare Follow
    // (`pair_images_by_prompt`, threshold = 0.5) exercises real Pass 2 Jaccard >= 0.5 matches.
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
            // 35% ComfyUI PNG (tEXt prompt + workflow pre-IDAT)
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
            // Insert right after IHDR (8-byte sig + 25-byte IHDR = 33 bytes)
            out.extend_from_slice(&base[..33]);
            out.extend_from_slice(&c1);
            out.extend_from_slice(&c2);
            out.extend_from_slice(&base[33..]);
            ("png", out, true)
        } else if slot <= 13 {
            // 35% A1111 PNG (tEXt pre-IDAT or trailing iTXt post-IDAT)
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
            // 20% JPEG + EXIF UserComment APP1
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
            // 10% WebP + VP8X + VP8L + EXIF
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
            vp8x_payload.extend_from_slice(&0x08u32.to_le_bytes()); // EXIF flag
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

    // Smoke-verify first 20 files extract real metadata and SDXL dimensions.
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
// ScannerHost implementation
// ---------------------------------------------------------------------------

struct BenchScannerHost {
    watcher: WatcherState,
    db: Arc<DbState>,
    done: (Mutex<bool>, Condvar),
}

impl BenchScannerHost {
    fn new(db: Arc<DbState>) -> Self {
        Self {
            watcher: WatcherState::default(),
            db,
            done: (Mutex::new(false), Condvar::new()),
        }
    }

    fn reset(&self) {
        *self.done.0.lock().unwrap() = false;
    }

    fn wait_indexing_done(&self) {
        let (lock, cv) = &self.done;
        let mut guard = lock.lock().unwrap();
        while !*guard {
            guard = cv.wait(guard).unwrap();
        }
    }
}

impl ScannerHost for BenchScannerHost {
    fn watcher_snapshot(&self, folder_str: &str) -> Option<(bool, SortMethod)> {
        let ws = self.watcher.0.lock().ok()?;
        if ws.current_path.as_deref() != Some(folder_str) {
            return None;
        }
        Some((
            ws.current_recursive.unwrap_or(false),
            ws.current_sort.unwrap_or(SortMethod::NameAsc),
        ))
    }

    fn with_db(&self, f: &mut dyn FnMut(&DbState)) {
        f(&self.db);
    }

    fn emit(&self, event: ScanEvent) {
        if let ScanEvent::IndexProgress(p) = event {
            if !p.is_indexing {
                *self.done.0.lock().unwrap() = true;
                self.done.1.notify_all();
            }
        }
    }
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
// Benchmark groups
// ---------------------------------------------------------------------------

fn bench_scan_and_search(
    label: &str,
    dataset: &GeneratedDataset,
    db_dir: &Path,
) -> (Arc<DbState>, serde_json::Value) {
    let db_path = db_dir.join(format!("bench_{label}.db"));
    let db = DB::open(&db_path).expect("open bench DB");
    let db_state = Arc::new(DbState::with(db));
    let host = Arc::new(BenchScannerHost::new(Arc::clone(&db_state)));
    let root_str = normalize_folder_scope(&dataset.root.to_string_lossy());

    // 1. Cold Scan
    host.reset();
    let t0 = Instant::now();
    let (prep_root, target) = prepare_scan_directory(
        &host.watcher,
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
    let json_bytes = serde_json::to_vec(&scan_res).expect("serialize ScanResult");
    let cold_listing_ms = ms(t0.elapsed());
    host.wait_indexing_done();
    let cold_total_ms = ms(t0.elapsed());
    let cold_throughput = dataset.paths.len() as f64 / (cold_total_ms / 1000.0);

    // Clear watcher handle before incremental measurements to avoid OS watcher churn
    if let Ok(mut ws) = host.watcher.0.lock() {
        ws.watcher = None;
    }

    // 2. Incremental Re-Scan (0% changed)
    let t_inc0 = Instant::now();
    let (mut entries0, _) = walk_complete_images(&root_str, 99);
    sort_images(&mut entries0, SortMethod::NameAsc);
    let json0 = serde_json::to_vec(&entries0).expect("serialize entries0");
    let inc0_listing_ms = ms(t_inc0.elapsed());
    let entries0_bg = entries0.clone();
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

    // 3. Incremental Re-Scan (1% modified/added)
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

    host.reset();
    let t_inc1 = Instant::now();
    let (prep1, target1) = prepare_scan_directory(
        &host.watcher,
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
    let _json1 = serde_json::to_vec(&res1).expect("serialize res1");
    let inc1_listing_ms = ms(t_inc1.elapsed());
    host.wait_indexing_done();
    let inc1_total_ms = ms(t_inc1.elapsed());

    // Remove added files & restore clean DB count
    if let Ok(mut ws) = host.watcher.0.lock() {
        ws.watcher = None;
    }
    let mut removed_norm = Vec::with_capacity(mod_files.len());
    for f in &mod_files {
        removed_norm.push(normalize_folder_scope(&f.to_string_lossy()));
        let _ = fs::remove_file(f);
    }
    let _ = db_state.write(|db| db.delete_images(&removed_norm).map_err(|e| e.to_string()));

    // 4. Prompt Search (FTS5 + Tag Filter)
    let sub = &dataset.first_sub_folder;
    let t_suggest_cold = Instant::now();
    let cold_suggest_hits = suggest_tags(&db_state, &root_str, true, "blon")
        .expect("cold suggest_tags")
        .len();
    let cold_suggest_ms = ms(t_suggest_cold.elapsed());

    let mut search_results = Vec::new();
    {
        let search_cases: [(&str, Box<dyn Fn() -> usize>); 6] = [
            (
                "DB::search(\"1girl, smile\") [single subdir]",
                Box::new(|| {
                    db_state
                        .read(|db| db.search(sub, "1girl, smile").map_err(|e| e.to_string()))
                        .expect("search")
                        .len()
                }),
            ),
            (
                "DB::search(\"1girl, -monochrome\") [single subdir, literal FTS5]",
                Box::new(|| {
                    db_state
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
                    db_state
                        .read(|db| db.search(sub, "1girl, classroom").map_err(|e| e.to_string()))
                        .expect("classroom search")
                        .len()
                }),
            ),
            (
                "DB::search(\"ab\") [single subdir, <3 char LIKE fallback]",
                Box::new(|| {
                    db_state
                        .read(|db| db.search(sub, "ab").map_err(|e| e.to_string()))
                        .expect("short LIKE search")
                        .len()
                }),
            ),
            (
                "DB::search_advanced(\"classroom\", model, sampler, recursive)",
                Box::new(|| {
                    db_state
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
                    suggest_tags(&db_state, &root_str, true, "blon")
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
            let st = summarize_ms(&samples);
            search_results.push(json!({
                "query": name,
                "hits": hits,
                "p50_ms": st.p50_ms,
                "p95_ms": st.p95_ms,
                "p99_ms": st.p99_ms,
                "max_ms": st.max_ms,
            }));
        }
    }

    let summary = json!({
        "n": dataset.paths.len(),
        "dataset_mb": dataset.total_bytes as f64 / (1024.0 * 1024.0),
        "cold_listing_ms": cold_listing_ms,
        "cold_json_bytes": json_bytes.len(),
        "cold_total_ms": cold_total_ms,
        "cold_images_per_sec": cold_throughput,
        "inc0_listing_ms": inc0_listing_ms,
        "inc0_json_bytes": json0.len(),
        "inc0_total_ms": inc0_total_ms,
        "inc1_added": mod_count,
        "inc1_listing_ms": inc1_listing_ms,
        "inc1_total_ms": inc1_total_ms,
        "suggest_cold_ms": cold_suggest_ms,
        "suggest_cold_hits": cold_suggest_hits,
        "search": search_results,
    });

    (db_state, summary)
}

fn bench_thumbnails(
    mixed_200: &[String],
    paths_1k: &[String],
    cache_root: &Path,
) -> serde_json::Value {
    let seq_cache = cache_root.join("seq");
    let sched_seq = ThumbScheduler::new(ThumbConfig {
        cache_dir: seq_cache,
        max_cache_bytes: 1024 * 1024 * 1024,
        max_concurrent_decodes: max_decodes(),
    });

    // Sequential cold decode (per-image latency p50/p95/p99)
    let mut cold_latencies = Vec::with_capacity(mixed_200.len());
    let mut cached_files = Vec::with_capacity(mixed_200.len());
    let t_cold_seq = Instant::now();
    for p in mixed_200 {
        let t = Instant::now();
        let out = sched_seq
            .request_file(p, 512, ThumbPriority::Visible, None)
            .expect("cold request_file");
        cold_latencies.push(ms(t.elapsed()));
        cached_files.push(out);
    }
    let cold_seq_total_ms = ms(t_cold_seq.elapsed());
    let cold_seq_stats = summarize_ms(&cold_latencies);

    // Concurrent batch cold decode (realistic visible-grid parallelism)
    let par_cache = cache_root.join("par");
    let sched_par = Arc::new(ThumbScheduler::new(ThumbConfig {
        cache_dir: par_cache,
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
                    sched
                        .request_file(p, 512, ThumbPriority::Visible, None)
                        .expect("par cold request_file");
                }
            });
        }
    });
    let cold_par_total_ms = ms(t_cold_par.elapsed());
    let cold_par_tput = mixed_200.len() as f64 / (cold_par_total_ms / 1000.0);

    // Dimensions batch(1000)
    let t_dims = Instant::now();
    let dims = get_image_dimensions_batch(paths_1k);
    let dims_ms = ms(t_dims.elapsed());
    assert_eq!(dims.len(), paths_1k.len());

    // Warm cache hit + JPEG file readback (asset:// equivalent)
    let mut warm_latencies = Vec::with_capacity(mixed_200.len());
    let mut readback_latencies = Vec::with_capacity(mixed_200.len());
    let mut total_thumb_bytes = 0usize;
    for p in mixed_200 {
        let t = Instant::now();
        let out = sched_seq
            .request_file(p, 512, ThumbPriority::Visible, None)
            .expect("warm request_file");
        warm_latencies.push(ms(t.elapsed()));

        let tr = Instant::now();
        let bytes = fs::read(&out).expect("read cached JPEG");
        readback_latencies.push(ms(tr.elapsed()));
        total_thumb_bytes += bytes.len();
    }
    let warm_stats = summarize_ms(&warm_latencies);
    let readback_stats = summarize_ms(&readback_latencies);

    json!({
        "count": mixed_200.len(),
        "max_concurrent_decodes": max_decodes(),
        "cold_seq_total_ms": cold_seq_total_ms,
        "cold_seq_p50_ms": cold_seq_stats.p50_ms,
        "cold_seq_p95_ms": cold_seq_stats.p95_ms,
        "cold_seq_p99_ms": cold_seq_stats.p99_ms,
        "cold_seq_mean_ms": cold_seq_stats.mean_ms,
        "cold_par_total_ms": cold_par_total_ms,
        "cold_par_thumbs_per_sec": cold_par_tput,
        "dims_batch_1000_ms": dims_ms,
        "warm_p50_ms": warm_stats.p50_ms,
        "warm_p95_ms": warm_stats.p95_ms,
        "warm_p99_ms": warm_stats.p99_ms,
        "readback_p50_ms": readback_stats.p50_ms,
        "readback_p95_ms": readback_stats.p95_ms,
        "avg_thumb_bytes": total_thumb_bytes / mixed_200.len().max(1),
    })
}

fn bench_compare(
    db_1k: &DbState,
    db_10k: &DbState,
    ds_1k: &GeneratedDataset,
    ds_10k: &GeneratedDataset,
) -> serde_json::Value {
    let paths_a_from_10k: Vec<String> = ds_10k.paths.iter().take(500).cloned().collect();
    let paths_a_from_1k: Vec<String> = ds_1k.paths.iter().take(500).cloned().collect();
    let folder_1k = normalize_folder_scope(&ds_1k.root.to_string_lossy());
    let folder_10k = normalize_folder_scope(&ds_10k.root.to_string_lossy());

    let run_pair = |db: &DbState, paths_a: &[String], paths_b: &[String], folder_b: &str| {
        let cache = CompareCache::new();
        let t_cold = Instant::now();
        let cold_res = pair_images_by_prompt(
            db,
            paths_a,
            paths_b,
            Some(folder_b),
            0.5,
            Some(&cache),
        )
        .expect("cold pair");
        let cold_ms = ms(t_cold.elapsed());

        let mut warm_samples = Vec::with_capacity(50);
        for _ in 0..50 {
            let t = Instant::now();
            let _ = pair_images_by_prompt(
                db,
                paths_a,
                paths_b,
                Some(folder_b),
                0.5,
                Some(&cache),
            )
            .expect("warm pair");
            warm_samples.push(ms(t.elapsed()));
        }
        let warm = summarize_ms(&warm_samples);
        json!({
            "a": paths_a.len(),
            "b": paths_b.len(),
            "matched": cold_res.matched,
            "cold_ms": cold_ms,
            "warm_p50_ms": warm.p50_ms,
            "warm_p95_ms": warm.p95_ms,
            "warm_p99_ms": warm.p99_ms,
            "warm_max_ms": warm.max_ms,
        })
    };

    // Note: db_1k only holds ds_1k; db_10k only holds ds_10k. `paths_a` falls back to
    // fast parallel metadata reads (<= 500 <= MAX_UNINDEXED_READS=600), matching real cross-folder
    // Compare Follow where folder_a may be unindexed or partially indexed.
    let pair_500_1k = run_pair(db_1k, &paths_a_from_10k, &ds_1k.paths, &folder_1k);
    let pair_500_10k = run_pair(db_10k, &paths_a_from_1k, &ds_10k.paths, &folder_10k);

    // get_workflow_summary across 200 ComfyUI PNGs
    let mut wf_samples = Vec::with_capacity(ds_1k.comfy_png_paths.len());
    let mut wf_nodes = 0usize;
    for p in &ds_1k.comfy_png_paths {
        let t = Instant::now();
        let summary = get_workflow_summary(p).expect("get_workflow_summary");
        wf_samples.push(ms(t.elapsed()));
        assert!(summary.available);
        wf_nodes = summary.nodes.len();
    }
    let wf_stats = summarize_ms(&wf_samples);

    json!({
        "pair_500_vs_1k": pair_500_1k,
        "pair_500_vs_10k": pair_500_10k,
        "workflow_summary_200": {
            "count": wf_samples.len(),
            "nodes_per_image": wf_nodes,
            "p50_ms": wf_stats.p50_ms,
            "p95_ms": wf_stats.p95_ms,
            "p99_ms": wf_stats.p99_ms,
            "mean_ms": wf_stats.mean_ms,
        }
    })
}

async fn bench_ai_composer(temp_app_data: &Path) -> serde_json::Value {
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
        composer_cfg,
        Arc::clone(&ml_client),
    ));

    // 1. Cold spawn + ping
    let t_ping = Instant::now();
    let ping_res = ml_client.ping().await.expect("ml ping");
    let ping_ms = ms(t_ping.elapsed());

    // 2. Cold status() (imports torch, verifying 60s timeout)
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
    let warm_stats = summarize_ms(&warm_runs_ms);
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

    // 7. cancel_active_ml() during count=200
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

    // Wait up to 3s for active work to begin before issuing Win32 Job Object termination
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

    json!({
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
        "warm_produce_20_mean_ms": warm_stats.mean_ms,
        "warm_produce_20_p50_ms": warm_stats.p50_ms,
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

fn main() {
    let bench_root = std::env::temp_dir().join(format!(
        "comfyview_bench_phase1_{}",
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let app_data_dir = bench_root.join("app_data");
    let thumb_cache_dir = app_data_dir.join("thumb_cache");
    let ds_1k_dir = bench_root.join("dataset_1k");
    let ds_10k_dir = bench_root.join("dataset_10k");
    fs::create_dir_all(&app_data_dir).expect("create temp app_data");

    eprintln!("[phase1_bench] Temp workspace: {}", bench_root.display());
    let t_gen = Instant::now();
    let templates = build_templates();
    let ds_1k = generate_dataset(&ds_1k_dir, 1_000, &templates, 0);
    let ds_10k = generate_dataset(&ds_10k_dir, 10_000, &templates, 100_000);
    let gen_ms = ms(t_gen.elapsed());
    eprintln!(
        "[phase1_bench] Generated 1k ({:.1} MiB) + 10k ({:.1} MiB) in {:.1} ms",
        ds_1k.total_bytes as f64 / (1024.0 * 1024.0),
        ds_10k.total_bytes as f64 / (1024.0 * 1024.0),
        gen_ms
    );

    eprintln!("[phase1_bench] Running Scan + Search (N=1,000)...");
    let (db_1k, scan_search_1k) = bench_scan_and_search("1k", &ds_1k, &app_data_dir);

    eprintln!("[phase1_bench] Running Scan + Search (N=10,000)...");
    let (db_10k, scan_search_10k) = bench_scan_and_search("10k", &ds_10k, &app_data_dir);

    eprintln!("[phase1_bench] Running Thumbnail Decode / Serve (200 mixed SDXL + 1k dims)...");
    let thumbs = bench_thumbnails(&ds_1k.mixed_200_paths, &ds_1k.paths, &thumb_cache_dir);

    eprintln!("[phase1_bench] Running Compare Follow (500 vs 1k & 10k + 200 workflow summaries)...");
    let compare = bench_compare(&db_1k, &db_10k, &ds_1k, &ds_10k);

    // Ensure DB connections drop before cleanup later
    db_1k.close();
    db_10k.close();

    eprintln!("[phase1_bench] Running AI Composer (ml_worker.py via AiComposerService)...");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");
    let ai_composer = rt.block_on(bench_ai_composer(&app_data_dir));

    let report = json!({
        "dataset_gen_ms": gen_ms,
        "scan_search_1k": scan_search_1k,
        "scan_search_10k": scan_search_10k,
        "thumbnails": thumbs,
        "compare": compare,
        "ai_composer": ai_composer,
    });

    println!(
        "{}",
        serde_json::to_string_pretty(&report).expect("serialize report")
    );

    // Clean up temp benchmark folder strictly inside $TEMP
    if let Err(e) = fs::remove_dir_all(&bench_root) {
        eprintln!(
            "[phase1_bench] Warning: failed to remove temp dir {}: {e}",
            bench_root.display()
        );
    } else {
        eprintln!("[phase1_bench] Cleaned temp dir: {}", bench_root.display());
    }
}
