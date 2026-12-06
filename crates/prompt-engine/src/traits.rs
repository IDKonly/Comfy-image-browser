//! Shared traits, error types, progress reporting, and standalone metadata reading.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use comfy_core::types::ImageMetadata;
use flate2::read::ZlibDecoder;
use img_parts::png::Png;
use img_parts::ImageEXIF;
use serde::{Deserialize, Serialize};

/// Unified error type for `prompt-engine` operations.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Database error: {0}")]
    Db(String),
    #[error("Metadata error: {0}")]
    Metadata(String),
    #[error("Expansion limit exceeded: {0}")]
    ExpansionLimit(String),
    #[error("Invalid input: {0}")]
    InvalidInput(String),
    #[error("HTTP error: {0}")]
    Http(String),
}

impl From<EngineError> for String {
    fn from(err: EngineError) -> Self {
        err.to_string()
    }
}

/// Framework-agnostic progress sink (replaces `tauri::Window::emit`).
pub trait ProgressSink: Send + Sync {
    fn emit_progress(&self, event: &str, pct: f64, stage: &str);
}

/// No-op progress sink for tests and headless batch callers.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopProgress;

impl ProgressSink for NoopProgress {
    fn emit_progress(&self, _event: &str, _pct: f64, _stage: &str) {}
}

/// Closure-backed [`ProgressSink`] convenience wrapper.
pub struct FnProgress<F>(pub F);

impl<F> FnProgress<F>
where
    F: Fn(&str, f64, &str) + Send + Sync,
{
    pub fn new(f: F) -> Self {
        Self(f)
    }
}

impl<F> ProgressSink for FnProgress<F>
where
    F: Fn(&str, f64, &str) + Send + Sync,
{
    fn emit_progress(&self, event: &str, pct: f64, stage: &str) {
        (self.0)(event, pct, stage);
    }
}

/// Thread-safe monotonic percentage emitter backed by `fetch_max`.
pub(crate) struct AtomicProgress<'a> {
    current: AtomicUsize,
    last_pct: AtomicUsize,
    total: usize,
    event: &'a str,
    sink: &'a dyn ProgressSink,
}

impl<'a> AtomicProgress<'a> {
    pub(crate) fn new(total: usize, event: &'a str, sink: &'a dyn ProgressSink) -> Self {
        Self {
            current: AtomicUsize::new(0),
            last_pct: AtomicUsize::new(0),
            total,
            event,
            sink,
        }
    }

    pub(crate) fn tick(&self) {
        if self.total == 0 {
            return;
        }
        let c = self.current.fetch_add(1, Ordering::AcqRel) + 1;
        let pct = ((c * 100) / self.total).min(100);
        let prev = self.last_pct.fetch_max(pct, Ordering::AcqRel);
        if pct > prev || c == self.total {
            self.sink.emit_progress(self.event, pct as f64, "");
        }
    }

    pub(crate) fn finish(&self) {
        let prev = self.last_pct.fetch_max(100, Ordering::AcqRel);
        if prev < 100 {
            self.sink.emit_progress(self.event, 100.0, "");
        }
    }
}

/// Extracted prompt and generation metadata, decoupled from `src-tauri`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedMetadata {
    pub prompt: String,
    pub negative_prompt: String,
    pub raw: String,
    pub seed: Option<String>,
    pub model: Option<String>,
    #[serde(default)]
    pub enhanced_prompt: Option<String>,
    #[serde(default)]
    pub steps: Option<u32>,
    #[serde(default)]
    pub sampler: Option<String>,
    #[serde(default)]
    pub cfg: Option<f32>,
}

impl ExtractedMetadata {
    pub fn prompt_opt(&self) -> Option<String> {
        if self.prompt.trim().is_empty() {
            None
        } else {
            Some(self.prompt.clone())
        }
    }
}

impl From<ImageMetadata> for ExtractedMetadata {
    fn from(m: ImageMetadata) -> Self {
        Self {
            prompt: m.prompt.unwrap_or_default(),
            negative_prompt: m.negative_prompt.unwrap_or_default(),
            raw: m.raw,
            seed: m.seed.map(|s| s.to_string()),
            model: m.model,
            enhanced_prompt: m.enhanced_prompt,
            steps: m.steps,
            sampler: m.sampler,
            cfg: m.cfg,
        }
    }
}

impl From<ExtractedMetadata> for ImageMetadata {
    fn from(m: ExtractedMetadata) -> Self {
        Self {
            prompt: if m.prompt.is_empty() {
                None
            } else {
                Some(m.prompt)
            },
            enhanced_prompt: m.enhanced_prompt,
            negative_prompt: if m.negative_prompt.is_empty() {
                None
            } else {
                Some(m.negative_prompt)
            },
            steps: m.steps,
            sampler: m.sampler,
            cfg: m.cfg,
            seed: m.seed.and_then(|s| s.parse::<u64>().ok()),
            model: m.model,
            raw: m.raw,
        }
    }
}

/// Host-overridable image metadata reader.
pub trait MetadataSource: Send + Sync {
    fn read_metadata(&self, path: &Path) -> Result<ExtractedMetadata, String>;
    fn read_text_chunks(&self, path: &Path) -> Result<Vec<(String, String)>, String>;
}

/// Pure-Rust standalone [`MetadataSource`] using `img-parts` and `flate2`.
///
/// Unlike `src-tauri`'s early `IDAT`-stopping walker, this scans all PNG chunks up to
/// `IEND` (seeking over `IDAT` pixel payloads) so trailing metadata chunks are never missed.
#[derive(Debug, Clone, Copy)]
pub struct DefaultMetadataSource {
    pub graph_fallback: bool,
}

impl Default for DefaultMetadataSource {
    fn default() -> Self {
        Self {
            graph_fallback: true,
        }
    }
}

impl MetadataSource for DefaultMetadataSource {
    fn read_metadata(&self, path: &Path) -> Result<ExtractedMetadata, String> {
        if let Some(chunks) = stream_png_text_chunks(path) {
            let meta = metadata_from_png_chunks(&chunks, self.graph_fallback, || {
                std::fs::read(path).unwrap_or_default()
            });
            return Ok(meta.into());
        }

        let buf = std::fs::read(path).map_err(|e| format!("Failed to read file: {e}"))?;
        if buf.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
            let chunks = png_text_chunks(&buf);
            return Ok(
                metadata_from_png_chunks(&chunks, self.graph_fallback, || buf.clone()).into(),
            );
        }

        let mut raw_data = String::new();
        if buf.starts_with(&[0xff, 0xd8]) {
            if let Ok(jpeg) = img_parts::jpeg::Jpeg::from_bytes(buf.clone().into()) {
                if let Some(exif) = jpeg.exif() {
                    raw_data = brute_force_search(&exif);
                }
            }
        } else if buf.starts_with(b"RIFF") && buf.len() > 12 && &buf[8..12] == b"WEBP" {
            if let Ok(webp) = img_parts::webp::WebP::from_bytes(buf.clone().into()) {
                if let Some(exif) = webp.exif() {
                    raw_data = brute_force_search(&exif);
                }
            }
        }

        if raw_data.is_empty() {
            raw_data = brute_force_search(&buf);
        }
        if raw_data.is_empty() {
            return Ok(ExtractedMetadata::default());
        }
        Ok(parse_universal(&raw_data).into())
    }

    fn read_text_chunks(&self, path: &Path) -> Result<Vec<(String, String)>, String> {
        if let Some(chunks) = stream_png_text_chunks(path) {
            return Ok(chunks);
        }
        let buf = std::fs::read(path).map_err(|e| format!("Failed to read file: {e}"))?;
        Ok(png_text_chunks(&buf))
    }
}

/// Walk all PNG chunks until `IEND`, seeking past `IDAT` and other binary chunks so trailing
/// `tEXt`/`zTXt`/`iTXt` chunks after `IDAT` are still captured without loading pixel data.
fn stream_png_text_chunks(path: &Path) -> Option<Vec<(String, String)>> {
    const MAX_CHUNK: u32 = 64 * 1024 * 1024;

    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);

    let mut signature = [0u8; 8];
    reader.read_exact(&mut signature).ok()?;
    if signature != [137, 80, 78, 71, 13, 10, 26, 10] {
        return None;
    }

    let mut out = Vec::new();
    let mut seen_keys = HashSet::new();
    loop {
        let mut header = [0u8; 8];
        if reader.read_exact(&mut header).is_err() {
            break;
        }
        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let kind = std::str::from_utf8(&header[4..8]).unwrap_or("");

        if kind == "IEND" {
            break;
        }

        if matches!(kind, "tEXt" | "iTXt" | "zTXt") {
            if length > MAX_CHUNK {
                return None;
            }
            let mut data = vec![0u8; length as usize];
            reader.read_exact(&mut data).ok()?;
            if let Some(key_bytes) = data.split(|&b| b == 0).next() {
                let key = String::from_utf8_lossy(key_bytes).to_string();
                if let Some(text) = parse_png_chunk(kind, &data) {
                    if seen_keys.insert(key.clone()) {
                        out.push((key, text));
                    }
                }
            }
            reader.seek(SeekFrom::Current(4)).ok()?; // CRC
        } else {
            if length > 512 * 1024 * 1024 {
                return None;
            }
            reader.seek(SeekFrom::Current(length as i64 + 4)).ok()?;
        }
    }
    Some(out)
}

fn png_text_chunks(buf: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    if !buf.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
        return out;
    }
    let Ok(png) = Png::from_bytes(buf.to_vec().into()) else {
        return out;
    };
    for chunk in png.chunks() {
        let chunk_kind = chunk.kind();
        let kind = std::str::from_utf8(&chunk_kind).unwrap_or("");
        if !matches!(kind, "tEXt" | "iTXt" | "zTXt") {
            continue;
        }
        let data = chunk.contents();
        let Some(key_bytes) = data.split(|&b| b == 0).next() else {
            continue;
        };
        let key = String::from_utf8_lossy(key_bytes).to_string();
        if let Some(text) = parse_png_chunk(kind, data) {
            if seen.insert(key.clone()) {
                out.push((key, text));
            }
        }
    }
    out
}

fn parse_png_chunk(kind: &str, data: &[u8]) -> Option<String> {
    let rest = &data[data.iter().position(|&b| b == 0)? + 1..];
    let text = match kind {
        "tEXt" => latin1_or_utf8(rest),
        "zTXt" => {
            let (&method, compressed) = rest.split_first()?;
            if method != 0 {
                return None;
            }
            latin1_or_utf8(&inflate(compressed)?)
        }
        "iTXt" => {
            let (&compressed, rest) = rest.split_first()?;
            let (&method, rest) = rest.split_first()?;
            let rest = &rest[rest.iter().position(|&b| b == 0)? + 1..]; // language tag
            let payload = &rest[rest.iter().position(|&b| b == 0)? + 1..]; // translated keyword
            match (compressed, method) {
                (0, _) => String::from_utf8_lossy(payload).into_owned(),
                (1, 0) => String::from_utf8_lossy(&inflate(payload)?).into_owned(),
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(text.trim_end_matches('\0').to_string())
}

fn latin1_or_utf8(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    }
}

fn inflate(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    ZlibDecoder::new(bytes).read_to_end(&mut out).ok()?;
    Some(out)
}

fn metadata_from_png_chunks(
    chunks: &[(String, String)],
    use_graph: bool,
    whole_file: impl FnOnce() -> Vec<u8>,
) -> ImageMetadata {
    let map: HashMap<&str, &str> = chunks
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    match metadata_from_chunk_map(&map, use_graph) {
        Some(meta) => meta,
        None if !map.contains_key("prompt") && !map.contains_key("workflow") => {
            let scavenged = brute_force_search(&whole_file());
            if scavenged.is_empty() {
                ImageMetadata::default()
            } else {
                parse_universal(&scavenged)
            }
        }
        None => ImageMetadata::default(),
    }
}

fn metadata_from_chunk_map(chunks: &HashMap<&str, &str>, use_graph: bool) -> Option<ImageMetadata> {
    let text_of = |key: &str| chunks.get(key).copied().filter(|s| !s.trim().is_empty());
    let sources: &[&str] = if use_graph {
        &["parameters", "prompt", "workflow"]
    } else {
        &["parameters"]
    };
    let primary_key = sources.iter().copied().find(|k| text_of(k).is_some())?;
    let mut meta = parse_universal(text_of(primary_key)?);
    if use_graph && meta.has_gaps() {
        for key in ["prompt", "workflow"] {
            if key == primary_key {
                continue;
            }
            let Some(graph) = text_of(key) else {
                continue;
            };
            meta.fill_gaps_from(parse_comfyui_extended(graph));
            if !meta.has_gaps() {
                break;
            }
        }
    }
    Some(meta)
}

pub fn sanitize_comfy_json(raw: &str) -> Cow<'_, str> {
    if !raw.contains("NaN") && !raw.contains("Infinity") {
        return Cow::Borrowed(raw);
    }

    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    let mut in_string = false;
    let mut escaped = false;

    while let Some(ch) = rest.chars().next() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            rest = &rest[ch.len_utf8()..];
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            rest = &rest[1..];
            continue;
        }
        if let Some(lit) = ["-Infinity", "Infinity", "NaN"]
            .iter()
            .find(|l| rest.starts_with(**l))
        {
            out.push_str("null");
            rest = &rest[lit.len()..];
            continue;
        }
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    Cow::Owned(out)
}

fn parse_universal(raw: &str) -> ImageMetadata {
    let raw = raw.trim();
    let clean_raw = if raw.to_lowercase().starts_with("parameters:") {
        raw[11..].trim()
    } else {
        raw
    };
    if clean_raw.starts_with('{') {
        parse_comfyui_extended(clean_raw)
    } else {
        parse_a1111_improved(clean_raw)
    }
}

type Nodes = serde_json::Map<String, serde_json::Value>;

fn link_target(v: &serde_json::Value) -> Option<&str> {
    v.as_array()?.first()?.as_str()
}

pub fn is_text_input(key: &str) -> bool {
    key.starts_with("text")
        || matches!(
            key,
            "string"
                | "prompt"
                | "nl_prompt"
                | "tags"
                | "populated_text"
                | "wildcard_text"
                | "original_prompt"
                | "trigger_prompt"
        )
}

const MAX_GRAPH_DEPTH: usize = 16;

fn resolve_text(
    nodes: &Nodes,
    node_id: &str,
    depth: usize,
    seen: &mut HashSet<String>,
) -> Vec<String> {
    if depth >= MAX_GRAPH_DEPTH || !seen.insert(node_id.to_string()) {
        return Vec::new();
    }
    let Some(inputs) = nodes
        .get(node_id)
        .and_then(|n| n.get("inputs"))
        .and_then(|i| i.as_object())
    else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for (key, value) in inputs {
        if !is_text_input(key) {
            continue;
        }
        if let Some(text) = value.as_str() {
            if !text.trim().is_empty() {
                out.push(text.trim().to_string());
            }
        } else if let Some(next) = link_target(value) {
            out.extend(resolve_text(nodes, next, depth + 1, seen));
        }
    }
    out
}

fn find_sampler(nodes: &Nodes) -> Option<(&String, &serde_json::Value)> {
    let mut candidates: Vec<(&String, &serde_json::Value)> = nodes
        .iter()
        .filter(|(_, node)| {
            node.get("inputs")
                .and_then(|i| i.as_object())
                .map(|i| {
                    i.get("positive").and_then(link_target).is_some()
                        && i.get("negative").and_then(link_target).is_some()
                })
                .unwrap_or(false)
        })
        .collect();
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by_key(|(id, node)| {
        let is_sampler = node
            .get("class_type")
            .and_then(|c| c.as_str())
            .map(|c| c.to_lowercase().contains("sampler"))
            .unwrap_or(false);
        (
            !is_sampler,
            id.parse::<u64>().unwrap_or(u64::MAX),
            (*id).clone(),
        )
    });
    candidates.into_iter().next()
}

fn parse_graph_roles(nodes: &Nodes, meta: &mut ImageMetadata) {
    let Some((_, sampler)) = find_sampler(nodes) else {
        return;
    };
    let Some(inputs) = sampler.get("inputs").and_then(|i| i.as_object()) else {
        return;
    };

    for (role, key) in [("positive", "positive"), ("negative", "negative")] {
        let Some(source) = inputs.get(key).and_then(link_target) else {
            continue;
        };
        let text = resolve_text(nodes, source, 0, &mut HashSet::new()).join(", ");
        if text.is_empty() {
            continue;
        }
        if role == "positive" {
            meta.prompt.get_or_insert(text);
        } else {
            meta.negative_prompt.get_or_insert(text);
        }
    }

    if meta.steps.is_none() {
        meta.steps = inputs
            .get("steps")
            .and_then(|s| s.as_u64())
            .map(|s| s as u32);
    }
    if meta.seed.is_none() {
        meta.seed = inputs
            .get("seed")
            .or_else(|| inputs.get("noise_seed"))
            .and_then(|s| s.as_u64());
    }
    if meta.cfg.is_none() {
        meta.cfg = inputs.get("cfg").and_then(|s| s.as_f64()).map(|s| s as f32);
    }
    if meta.sampler.is_none() {
        meta.sampler = inputs
            .get("sampler_name")
            .and_then(|s| s.as_str())
            .map(|s| s.to_string());
    }
}

fn parse_comfyui_extended(raw: &str) -> ImageMetadata {
    let mut meta = ImageMetadata {
        raw: raw.to_string(),
        ..Default::default()
    };
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&sanitize_comfy_json(raw)) {
        let mut prompts = Vec::new();
        let mut negatives = Vec::new();

        if let Some(nodes) = v.as_object() {
            parse_graph_roles(nodes, &mut meta);

            for (_, node) in nodes {
                let class_type = node
                    .get("class_type")
                    .and_then(|c| c.as_str())
                    .unwrap_or("");
                let inputs = node.get("inputs").and_then(|i| i.as_object());

                if matches!(
                    class_type,
                    "CLIPTextEncode" | "CLIPTextEncodeSDXL" | "CLIPTextEncodeSD3"
                ) {
                    if let Some(inputs) = inputs {
                        let text = inputs
                            .get("text")
                            .or_else(|| inputs.get("text_g"))
                            .or_else(|| inputs.get("text_l"))
                            .and_then(|t| t.as_str())
                            .unwrap_or("");
                        if !text.is_empty() {
                            let title = node
                                .get("_meta")
                                .and_then(|m| m.get("title"))
                                .and_then(|t| t.as_str())
                                .unwrap_or("")
                                .to_lowercase();
                            if title.contains("negative") {
                                negatives.push(text.to_string());
                            } else {
                                prompts.push(text.to_string());
                            }
                        }
                    }
                } else if matches!(class_type, "CheckpointLoaderSimple" | "CheckpointLoader") {
                    if let Some(i) = inputs {
                        if let Some(model_name) = i.get("ckpt_name").and_then(|t| t.as_str()) {
                            meta.model = Some(model_name.to_string());
                        }
                    }
                } else if matches!(class_type, "UNETLoader" | "DiffusionLoader" | "ModelLoader") {
                    if let Some(i) = inputs {
                        if let Some(model_name) = i
                            .get("unet_name")
                            .or_else(|| i.get("model_name"))
                            .or_else(|| i.get("ckpt_name"))
                            .and_then(|t| t.as_str())
                        {
                            meta.model = Some(model_name.to_string());
                        }
                    }
                }

                if let Some(inputs) = inputs {
                    if meta.steps.is_none() {
                        meta.steps = inputs
                            .get("steps")
                            .and_then(|s| s.as_u64())
                            .map(|s| s as u32);
                    }
                    if meta.seed.is_none() {
                        meta.seed = inputs
                            .get("seed")
                            .or_else(|| inputs.get("noise_seed"))
                            .and_then(|s| s.as_u64());
                    }
                    if meta.cfg.is_none() {
                        meta.cfg = inputs.get("cfg").and_then(|s| s.as_f64()).map(|s| s as f32);
                    }
                    if meta.sampler.is_none() {
                        meta.sampler = inputs
                            .get("sampler_name")
                            .and_then(|s| s.as_str())
                            .map(|s| s.to_string());
                    }
                }
            }
        }
        if meta.prompt.is_none() && !prompts.is_empty() {
            meta.prompt = Some(prompts.join(", "));
        }
        if meta.negative_prompt.is_none() && !negatives.is_empty() {
            meta.negative_prompt = Some(negatives.join(", "));
        }
    }
    meta
}

fn parse_a1111_improved(raw: &str) -> ImageMetadata {
    let mut meta = ImageMetadata {
        raw: raw.to_string(),
        ..Default::default()
    };
    let neg_pos = raw.find("Negative prompt: ");
    let steps_pos = raw.find("Steps: ");
    match (neg_pos, steps_pos) {
        (Some(n), Some(s)) if s > n => {
            meta.prompt = Some(raw[..n].trim().to_string());
            meta.negative_prompt = Some(raw[n + 17..s].trim().to_string());
            parse_params_into(&raw[s..], &mut meta);
        }
        (Some(n), None) => {
            meta.prompt = Some(raw[..n].trim().to_string());
            meta.negative_prompt = Some(raw[n + 17..].trim().to_string());
        }
        (None, Some(s)) => {
            meta.prompt = Some(raw[..s].trim().to_string());
            parse_params_into(&raw[s..], &mut meta);
        }
        _ => {
            let first = raw.lines().next().unwrap_or("");
            meta.prompt = Some(first.trim().to_string());
        }
    }
    meta
}

fn split_enhanced_prompt(params_line: &str) -> (Option<String>, String) {
    let none = || (None, params_line.to_string());
    let Some(size_at) = params_line.find("Size:") else {
        return none();
    };
    let Some(value_end) = params_line[size_at..].find(',') else {
        return none();
    };
    let start = size_at + value_end + 1;
    let Some(model_at) = params_line[start..].find(", Model:") else {
        return none();
    };
    let end = start + model_at;
    let text = params_line[start..end].trim().trim_end_matches(',').trim();
    if text.is_empty() {
        return none();
    }
    let mut without = params_line[..start].to_string();
    without.push_str(&params_line[end..]);
    (Some(text.to_string()), without)
}

fn parse_params_into(params_line: &str, meta: &mut ImageMetadata) {
    let (enhanced, params_line) = split_enhanced_prompt(params_line);
    if enhanced.is_some() {
        meta.enhanced_prompt = enhanced;
    }
    let mut map = HashMap::new();
    for part in params_line.split(',') {
        let kv: Vec<&str> = part.split(':').collect();
        if kv.len() == 2 {
            map.insert(kv[0].trim().to_string(), kv[1].trim().to_string());
        }
    }
    if let Some(v) = map.get("Steps").or_else(|| map.get("steps")) {
        meta.steps = v.parse().ok();
    }
    if let Some(v) = map.get("Sampler") {
        meta.sampler = Some(v.clone());
    }
    if let Some(v) = map.get("CFG scale") {
        meta.cfg = v.parse().ok();
    }
    if let Some(v) = map.get("Seed") {
        meta.seed = v.parse().ok();
    }
    if let Some(v) = map.get("Model") {
        meta.model = Some(v.clone());
    }
}

fn brute_force_search(buf: &[u8]) -> String {
    let keywords: &[&[u8]] = &[b"UNICODE", b"ASCII", b"parameters", b"prompt"];
    for &kw in keywords {
        if let Some(pos) = buf.windows(kw.len()).position(|w| w == kw) {
            let mut data_start = pos + kw.len();
            while data_start < buf.len() && matches!(buf[data_start], 0 | b' ' | b'(' | b':') {
                data_start += 1;
            }
            if data_start >= buf.len() {
                continue;
            }
            let data_len = 4096.min(buf.len() - data_start);
            let data = &buf[data_start..data_start + data_len];
            if is_likely_utf16(data) {
                return decode_utf16_le(data);
            }
            let text = String::from_utf8_lossy(data);
            if let Some(end) = text.find('\0') {
                return text[..end].trim().to_string();
            }
            return text.trim().to_string();
        }
    }
    String::new()
}

fn is_likely_utf16(data: &[u8]) -> bool {
    if data.len() < 10 {
        return false;
    }
    let nulls = (1..data.len().min(100))
        .step_by(2)
        .filter(|&i| data[i] == 0)
        .count();
    nulls > (data.len().min(100) / 4)
}

fn decode_utf16_le(bytes: &[u8]) -> String {
    let u16_data: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&chunk| u16::from_le_bytes(chunk))
        .collect();
    String::from_utf16_lossy(&u16_data)
        .chars()
        .filter(|&c| !c.is_control() && c != '\0')
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&[0, 0, 0, 0]);
        out
    }

    #[test]
    fn default_metadata_source_reads_trailing_chunks_after_idat() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trailing.png");
        let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
        png.extend(png_chunk(b"IHDR", &[0; 13]));
        png.extend(png_chunk(b"IDAT", &[7u8; 256]));
        let mut text_data = b"parameters\0".to_vec();
        text_data.extend_from_slice(
            b"1girl, halo\nNegative prompt: worst\nSteps: 28, Seed: 42, Model: anim",
        );
        png.extend(png_chunk(b"tEXt", &text_data));
        png.extend(png_chunk(b"IEND", &[]));
        std::fs::write(&path, &png).unwrap();

        let src = DefaultMetadataSource::default();
        let chunks = src.read_text_chunks(&path).unwrap();
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].0, "parameters");

        let meta = src.read_metadata(&path).unwrap();
        assert_eq!(meta.prompt, "1girl, halo");
        assert_eq!(meta.negative_prompt, "worst");
        assert_eq!(meta.seed.as_deref(), Some("42"));
        assert_eq!(meta.model.as_deref(), Some("anim"));
    }

    #[test]
    fn atomic_progress_is_monotonic_and_reaches_100() {
        use std::sync::Mutex;
        let seen = Mutex::new(Vec::<f64>::new());
        let sink = FnProgress::new(|_: &str, pct: f64, _: &str| seen.lock().unwrap().push(pct));
        let prog = AtomicProgress::new(10, "ev", &sink);
        for _ in 0..10 {
            prog.tick();
        }
        let values = seen.into_inner().unwrap();
        assert!(!values.is_empty());
        assert_eq!(*values.last().unwrap(), 100.0);
        for w in values.windows(2) {
            assert!(w[1] >= w[0]);
        }
    }
}
