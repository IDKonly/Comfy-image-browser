use std::borrow::Cow;
use std::fs::File;
use std::io::{Read, Cursor};
use std::path::Path;
use serde::{Serialize, Deserialize};
use std::collections::HashMap;
use img_parts::ImageEXIF;
use img_parts::png::Png;
use img_parts::jpeg::Jpeg;
use img_parts::webp::WebP;
use exif::{Reader as ExifReader, Tag, Value};
use flate2::read::ZlibDecoder;

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct ImageMetadata {
    pub prompt: Option<String>,
    pub negative_prompt: Option<String>,
    pub steps: Option<u32>,
    pub sampler: Option<String>,
    pub cfg: Option<f32>,
    pub seed: Option<u64>,
    pub model: Option<String>,
    pub raw: String,
}

pub fn read_metadata<P: AsRef<Path>>(path: P) -> Result<ImageMetadata, String> {
    let path = path.as_ref();
    let mut file = File::open(path).map_err(|e| format!("Failed to open file: {}", e))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).map_err(|e| format!("Failed to read file: {}", e))?;

    let mut raw_data = String::new();
    if buf.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
        if let Ok(data) = extract_png(&buf) { raw_data = data; }
    } else if buf.starts_with(&[0xff, 0xd8]) {
        if let Ok(data) = extract_jpeg(&buf) { raw_data = data; }
    } else if buf.starts_with(b"RIFF") && buf.len() > 12 && &buf[8..12] == b"WEBP" {
        if let Ok(data) = extract_webp(&buf) { raw_data = data; }
    }
    if raw_data.is_empty() { raw_data = brute_force_search(&buf); }
    if raw_data.is_empty() { return Ok(ImageMetadata::default()); }

    Ok(parse_universal(&raw_data))
}

fn extract_png(buf: &[u8]) -> Result<String, String> {
    let png = Png::from_bytes(buf.to_vec().into()).map_err(|e| e.to_string())?;
    let mut best_text = String::new();
    for chunk in png.chunks() {
        let chunk_kind = chunk.kind();
        let kind = std::str::from_utf8(&chunk_kind).unwrap_or("");
        if ["tEXt", "iTXt", "zTXt"].contains(&kind) {
            let data = chunk.contents();
            let parts: Vec<&[u8]> = data.split(|&b| b == 0).collect();
            if !parts.is_empty() {
                let key = String::from_utf8_lossy(parts[0]).to_string();
                if let Some(text) = parse_png_chunk(kind, data) {
                    if key == "prompt" { return Ok(text); }
                    if key == "parameters" { return Ok(text); }
                    if key == "workflow" && best_text.is_empty() { best_text = text; }
                }
            }
        }
    }
    Ok(best_text)
}

/// Every PNG text chunk (tEXt/zTXt/iTXt) of a file, keyed by its keyword.
///
/// `read_metadata` deliberately collapses these into a single best-effort blob (the first
/// `prompt`/`parameters` chunk it finds). The compare view needs the other chunks too — the
/// `prompt`/`workflow` graphs are the only record of what the pipeline actually did, which is
/// exactly what differs between two runs of "the same" prompt. Non-PNG files yield an empty map.
pub fn read_text_chunks<P: AsRef<Path>>(path: P) -> Result<HashMap<String, String>, String> {
    let mut file = File::open(path.as_ref()).map_err(|e| format!("Failed to open file: {}", e))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).map_err(|e| format!("Failed to read file: {}", e))?;

    let mut out = HashMap::new();
    if !buf.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) { return Ok(out); }

    let png = Png::from_bytes(buf.into()).map_err(|e| e.to_string())?;
    for chunk in png.chunks() {
        let chunk_kind = chunk.kind();
        let kind = std::str::from_utf8(&chunk_kind).unwrap_or("");
        if !["tEXt", "iTXt", "zTXt"].contains(&kind) { continue; }
        let data = chunk.contents();
        let key = match data.split(|&b| b == 0).next() {
            Some(k) => String::from_utf8_lossy(k).to_string(),
            None => continue,
        };
        if let Some(text) = parse_png_chunk(kind, data) {
            out.entry(key).or_insert(text);
        }
    }
    Ok(out)
}

fn extract_jpeg(buf: &[u8]) -> Result<String, String> {
    let jpeg = Jpeg::from_bytes(buf.to_vec().into()).map_err(|e| e.to_string())?;
    Ok(jpeg.exif().map(|exif| extract_from_exif(exif.to_vec())).unwrap_or_default())
}

fn extract_webp(buf: &[u8]) -> Result<String, String> {
    let webp = WebP::from_bytes(buf.to_vec().into()).map_err(|e| e.to_string())?;
    Ok(webp.exif().map(|exif| extract_from_exif(exif.to_vec())).unwrap_or_default())
}

fn parse_png_chunk(kind: &str, data: &[u8]) -> Option<String> {
    match kind {
        "tEXt" => {
            let parts: Vec<&[u8]> = data.split(|&b| b == 0).collect();
            if parts.len() >= 2 { return Some(String::from_utf8_lossy(parts[1]).to_string()); }
        },
        "zTXt" => {
            let parts: Vec<&[u8]> = data.split(|&b| b == 0).collect();
            if parts.len() >= 3 {
                let mut decoder = ZlibDecoder::new(&data[parts[0].len() + 2..]);
                let mut s = String::new();
                if decoder.read_to_string(&mut s).is_ok() { return Some(s); }
            }
        },
        "iTXt" => {
            let parts: Vec<&[u8]> = data.split(|&b| b == 0).collect();
            if parts.len() >= 5 {
                let compression_flag = data[parts[0].len() + 1];
                let text_start = parts[0].len() + parts[1].len() + parts[2].len() + parts[3].len() + parts[4].len() + 5;
                if compression_flag == 1 {
                    let mut decoder = ZlibDecoder::new(&data[text_start..]);
                    let mut s = String::new();
                    if decoder.read_to_string(&mut s).is_ok() { return Some(s); }
                } else {
                    return Some(String::from_utf8_lossy(&data[text_start..]).to_string());
                }
            }
        },
        _ => {}
    }
    None
}

fn extract_from_exif(data: Vec<u8>) -> String {
    if data.is_empty() { return String::new(); }
    let exif_slice = if data.starts_with(b"Exif\0\0") { &data[6..] } else { &data };
    let cursor = Cursor::new(exif_slice);
    if let Ok(reader) = ExifReader::new().read_raw(cursor.into_inner().to_vec()) {
        if let Some(field) = reader.get_field(Tag::UserComment, exif::In::PRIMARY) {
            match &field.value {
                Value::Undefined(bytes, _) => {
                    if bytes.len() >= 8 {
                        let header = &bytes[0..8];
                        let content = &bytes[8..];
                        if header.starts_with(b"UNICODE\0") { return decode_utf16_le(content); }
                        else if header.starts_with(b"ASCII\0\0\0") { return String::from_utf8_lossy(content).trim().to_string(); }
                        return String::from_utf8_lossy(content).trim().to_string();
                    }
                    return String::from_utf8_lossy(bytes).trim().to_string();
                },
                Value::Ascii(strings) => {
                    let combined: Vec<String> = strings.iter().map(|s| String::from_utf8_lossy(s).to_string()).collect();
                    return combined.join(" ");
                },
                _ => {}
            }
        }
    }
    String::new()
}

fn brute_force_search(buf: &[u8]) -> String {
    let keywords: &[&[u8]] = &[b"UNICODE", b"ASCII", b"parameters", b"prompt"];
    for &kw in keywords {
        if let Some(pos) = find_subsequence(buf, kw) {
            let start = pos + kw.len();
            let mut data_start = start;
            while data_start < buf.len() && (buf[data_start] == 0 || buf[data_start] == b' ' || buf[data_start] == b'(' || buf[data_start] == b':') {
                data_start += 1;
            }
            if data_start >= buf.len() { continue; }
            let data_len = 4096.min(buf.len() - data_start);
            let data = &buf[data_start..data_start + data_len];
            if is_likely_utf16(data) { return decode_utf16_le(data); }
            else {
                let text = String::from_utf8_lossy(data);
                if let Some(end) = text.find('\0') { return text[..end].trim().to_string(); }
                return text.trim().to_string();
            }
        }
    }
    String::new()
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> { haystack.windows(needle.len()).position(|window| window == needle) }
fn is_likely_utf16(data: &[u8]) -> bool {
    if data.len() < 10 { return false; }
    let mut nulls = 0;
    for i in (1..data.len().min(100)).step_by(2) { if data[i] == 0 { nulls += 1; } }
    nulls > (data.len().min(100) / 4)
}
fn decode_utf16_le(bytes: &[u8]) -> String {
    let u16_data: Vec<u16> = bytes.chunks_exact(2).map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]])).collect();
    let s = String::from_utf16_lossy(&u16_data);
    s.chars().filter(|&c| !c.is_control() && c != '\0').collect::<String>().trim().to_string()
}

/// Repair the non-JSON literals ComfyUI writes into embedded graphs.
///
/// ComfyUI serializes with Python's `json.dumps`, which happily emits the bare literals
/// `NaN` / `Infinity` / `-Infinity` — `"is_changed": NaN` on an rgthree Seed node that has
/// never run, for instance. Those are not JSON, and serde rejects the *whole* document over
/// a single one of them, which in practice means most real graphs. Replacing them with
/// `null` costs nothing for the fields anyone reads. Occurrences inside string values are
/// left alone, so a prompt that mentions "NaN" survives untouched.
///
/// Borrows unchanged input, so the common case allocates nothing.
pub fn sanitize_comfy_json(raw: &str) -> Cow<'_, str> {
    if !raw.contains("NaN") && !raw.contains("Infinity") { return Cow::Borrowed(raw); }

    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    let mut in_string = false;
    let mut escaped = false;

    while let Some(ch) = rest.chars().next() {
        if in_string {
            out.push(ch);
            if escaped { escaped = false; }
            else if ch == '\\' { escaped = true; }
            else if ch == '"' { in_string = false; }
            rest = &rest[ch.len_utf8()..];
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            rest = &rest[1..];
            continue;
        }
        // Longest literal first, so `-Infinity` is not read as `-` followed by `Infinity`.
        if let Some(lit) = ["-Infinity", "Infinity", "NaN"].iter().find(|l| rest.starts_with(**l)) {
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
    let clean_raw = if raw.to_lowercase().starts_with("parameters:") { raw[11..].trim() } else { raw };
    if clean_raw.starts_with('{') { parse_comfyui_extended(clean_raw) }
    else { parse_a1111_improved(clean_raw) }
}

fn parse_comfyui_extended(raw: &str) -> ImageMetadata {
    // `raw` keeps the original text — it is what the Inspector's "Raw" button copies, and
    // the user should get back exactly what the file holds, not our repaired version.
    let mut meta = ImageMetadata { raw: raw.to_string(), ..Default::default() };
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&sanitize_comfy_json(raw)) {
        let mut prompts = Vec::new();
        let mut negatives = Vec::new();

        if let Some(nodes) = v.as_object() {
            for (_, node) in nodes {
                let class_type = node.get("class_type").and_then(|c| c.as_str()).unwrap_or("");
                let inputs = node.get("inputs").and_then(|i| i.as_object());

                if class_type == "CLIPTextEncode" || class_type == "CLIPTextEncodeSDXL" || class_type == "CLIPTextEncodeSD3" {
                    if let Some(inputs) = inputs {
                        let text = inputs.get("text")
                            .or_else(|| inputs.get("text_g"))
                            .or_else(|| inputs.get("text_l"))
                            .and_then(|t| t.as_str())
                            .unwrap_or("");
                        
                        if !text.is_empty() {
                            let title = node.get("_meta").and_then(|m| m.get("title")).and_then(|t| t.as_str()).unwrap_or("").to_lowercase();
                            if title.contains("negative") { negatives.push(text.to_string()); }
                            else { prompts.push(text.to_string()); }
                        }
                    }
                } else if class_type == "CheckpointLoaderSimple" || class_type == "CheckpointLoader" {
                    if let Some(i) = inputs {
                        if let Some(model_name) = i.get("ckpt_name").and_then(|t| t.as_str()) {
                            meta.model = Some(model_name.to_string());
                        }
                    }
                } else if class_type == "UNETLoader" || class_type == "DiffusionLoader" || class_type == "ModelLoader" {
                    if let Some(i) = inputs {
                        if let Some(model_name) = i.get("unet_name")
                            .or_else(|| i.get("model_name"))
                            .or_else(|| i.get("ckpt_name"))
                            .and_then(|t| t.as_str()) {
                            meta.model = Some(model_name.to_string());
                        }
                    }
                }

                if let Some(inputs) = inputs {
                    if meta.steps.is_none() { meta.steps = inputs.get("steps").and_then(|s| s.as_u64()).map(|s| s as u32); }
                    if meta.seed.is_none() { meta.seed = inputs.get("seed").or_else(|| inputs.get("noise_seed")).and_then(|s| s.as_u64()); }
                    if meta.cfg.is_none() { meta.cfg = inputs.get("cfg").and_then(|s| s.as_f64()).map(|s| s as f32); }
                    if meta.sampler.is_none() { meta.sampler = inputs.get("sampler_name").and_then(|s| s.as_str()).map(|s| s.to_string()); }
                }
            }
        }
        if !prompts.is_empty() { meta.prompt = Some(prompts.join(", ")); }
        if !negatives.is_empty() { meta.negative_prompt = Some(negatives.join(", ")); }
    }
    meta
}

fn parse_a1111_improved(raw: &str) -> ImageMetadata {
    let mut meta = ImageMetadata { raw: raw.to_string(), ..Default::default() };
    let neg_pos = raw.find("Negative prompt: ");
    let steps_pos = raw.find("Steps: ");
    match (neg_pos, steps_pos) {
        (Some(n), Some(s)) if s > n => {
            meta.prompt = Some(raw[..n].trim().to_string());
            meta.negative_prompt = Some(raw[n + 17..s].trim().to_string());
            parse_params_into(&raw[s..], &mut meta);
        },
        (Some(n), None) => {
            meta.prompt = Some(raw[..n].trim().to_string());
            meta.negative_prompt = Some(raw[n + 17..].trim().to_string());
        },
        (None, Some(s)) => {
            meta.prompt = Some(raw[..s].trim().to_string());
            parse_params_into(&raw[s..], &mut meta);
        },
        _ => { let lines: Vec<&str> = raw.split('\n').collect(); meta.prompt = Some(lines[0].trim().to_string()); }
    }
    meta
}

fn parse_params_into(params_line: &str, meta: &mut ImageMetadata) {
    let mut map = HashMap::new();
    for part in params_line.split(',') {
        let kv: Vec<&str> = part.split(':').collect();
        if kv.len() == 2 { map.insert(kv[0].trim().to_string(), kv[1].trim().to_string()); }
    }
    if let Some(v) = map.get("Steps").or_else(|| map.get("steps")) { meta.steps = v.parse().ok(); }
    if let Some(v) = map.get("Sampler") { meta.sampler = Some(v.clone()); }
    if let Some(v) = map.get("CFG scale") { meta.cfg = v.parse().ok(); }
    if let Some(v) = map.get("Seed") { meta.seed = v.parse().ok(); }
    if let Some(v) = map.get("Model") { meta.model = Some(v.clone()); }
}

use crate::db::DbState;

#[tauri::command]
pub fn get_metadata(db_state: tauri::State<'_, DbState>, path: String) -> Result<ImageMetadata, String> {
    // 1. DB 캐시 확인 (최우선)
    {
        let state = db_state.0.lock().unwrap();
        if let Some(db) = state.as_ref() {
            if let Ok(Some(meta)) = db.get_metadata(&path) {
                return Ok(meta);
            }
        }
    }
    
    // 2. 캐시 없으면 디스크에서 직접 읽기
    let meta = read_metadata(&path)?;
    
    // 3. 읽은 데이터를 DB에 즉시 캐싱
    let path_buf = std::path::PathBuf::from(&path);
    if let Ok(file_meta) = std::fs::metadata(&path_buf) {
        let mut state = db_state.0.lock().unwrap();
        if let Some(db) = state.as_mut() {
            let info = crate::scanner::ImageInfo {
                path: path.clone(),
                name: path_buf.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                mtime: file_meta.modified().ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs()).unwrap_or(0),
                size: file_meta.len(),
            };
            let _ = db.insert_images_batch(vec![(&info, meta.clone())]);
        }
    }

    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizer_borrows_input_that_needs_no_repair() {
        let clean = r#"{"1":{"class_type":"KSampler","inputs":{"steps":30}}}"#;
        assert!(matches!(sanitize_comfy_json(clean), Cow::Borrowed(_)));
    }

    #[test]
    fn sanitizer_replaces_bare_python_literals() {
        let raw = r#"{"a": NaN, "b": Infinity, "c": -Infinity, "d": 1}"#;
        assert_eq!(sanitize_comfy_json(raw), r#"{"a": null, "b": null, "c": null, "d": 1}"#);
    }

    #[test]
    fn sanitizer_leaves_the_literals_alone_inside_strings() {
        let raw = r#"{"text": "a NaN and an Infinity, escaped quote \" then -Infinity", "x": NaN}"#;
        let out = sanitize_comfy_json(raw);
        assert!(out.contains(r#""a NaN and an Infinity, escaped quote \" then -Infinity""#));
        assert!(out.ends_with(r#""x": null}"#));
    }

    /// Regression: a ComfyUI image with only a `prompt` chunk used to yield completely empty
    /// metadata, because one `NaN` deep in the graph made serde reject the whole document.
    #[test]
    fn parses_a_comfy_graph_that_contains_nan() {
        let raw = r#"{
            "1": {"class_type": "CheckpointLoaderSimple", "inputs": {"ckpt_name": "anima.safetensors"}},
            "6": {"class_type": "CLIPTextEncode", "inputs": {"text": "1girl, halo, blue eyes"}, "_meta": {"title": "positive"}},
            "7": {"class_type": "CLIPTextEncode", "inputs": {"text": "worst quality"}, "_meta": {"title": "negative prompt"}},
            "11": {"class_type": "KSampler", "inputs": {"steps": 30, "cfg": 4.5, "seed": 885282434558318, "sampler_name": "er_sde"}},
            "50": {"class_type": "Seed (rgthree)", "inputs": {"seed": 885282434558318}, "is_changed": NaN}
        }"#;

        let meta = parse_universal(raw);
        assert_eq!(meta.prompt.as_deref(), Some("1girl, halo, blue eyes"));
        assert_eq!(meta.negative_prompt.as_deref(), Some("worst quality"));
        assert_eq!(meta.model.as_deref(), Some("anima.safetensors"));
        assert_eq!(meta.steps, Some(30));
        assert_eq!(meta.cfg, Some(4.5));
        assert_eq!(meta.seed, Some(885282434558318));
        assert_eq!(meta.sampler.as_deref(), Some("er_sde"));
        // `raw` stays byte-for-byte what the file held, repairs and all.
        assert!(meta.raw.contains("NaN"), "the Raw view must show the file's own text");
    }

    #[test]
    fn a1111_parameters_text_is_unaffected() {
        let raw = "1girl, halo\nNegative prompt: worst quality\nSteps: 30, Sampler: er_sde, CFG scale: 4.5, Seed: 7, Model: anima";
        let meta = parse_universal(raw);
        assert_eq!(meta.prompt.as_deref(), Some("1girl, halo"));
        assert_eq!(meta.model.as_deref(), Some("anima"));
        assert_eq!(meta.seed, Some(7));
    }
}
