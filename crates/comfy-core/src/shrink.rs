//! Streaming ComfyUI PNG metadata shrinker (`TextQueueLine` queue collapse).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use rayon::prelude::*;
use serde::Serialize;
use serde_json::Value;

use crate::metadata::{latin1_or_utf8, sanitize_comfy_json};
use crate::paths::check_picked_file;

const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const MAX_CHUNK: u32 = 256 * 1024 * 1024;
const STREAM_BUF_SIZE: usize = 64 * 1024;
const MAX_REPORTED: usize = 50;
const MAX_SAMPLES: usize = 200;
const SHRINK_THREADS: usize = 4;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn shrink_pool() -> Option<&'static rayon::ThreadPool> {
    static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(SHRINK_THREADS)
            .thread_name(|i| format!("comfy-shrink-{i}"))
            .build()
            .ok()
    })
    .as_ref()
}

// ─── Streaming chunk scanner ──────────────────────────────────────────────────

enum ScannedChunk {
    Text {
        kind: [u8; 4],
        data: Vec<u8>,
    },
    Binary {
        kind: [u8; 4],
        data_offset: u64,
        length: u32,
        crc: u32,
    },
}

impl ScannedChunk {
    fn byte_len(&self) -> u64 {
        match self {
            ScannedChunk::Text { data, .. } => data.len() as u64 + 12,
            ScannedChunk::Binary { length, .. } => u64::from(*length) + 12,
        }
    }
}

fn text_keyword(data: &[u8]) -> Option<String> {
    let end = data.iter().position(|&b| b == 0)?;
    String::from_utf8(data[..end].to_vec()).ok()
}

#[derive(Clone)]
enum TextForm {
    Plain,
    Compressed,
    International {
        compressed: bool,
        method: u8,
        language: Vec<u8>,
        translated: Vec<u8>,
    },
}

fn crc32(kind: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(kind);
    crc.update(data);
    crc.sum()
}

/// Stream-scan a PNG file, buffering only text chunks and validating CRC32 of every chunk
/// (including large `IDAT` payloads via a 64 KB rolling buffer and trailing chunks after `IDAT`).
fn scan_chunks(path: &Path) -> Result<Vec<ScannedChunk>, String> {
    let file = File::open(path).map_err(|e| format!("read failed: {e}"))?;
    let mut reader = BufReader::with_capacity(STREAM_BUF_SIZE, file);

    let mut sig = [0u8; 8];
    if reader.read_exact(&mut sig).is_err() || sig != PNG_SIG {
        return Err("not a PNG".into());
    }

    let mut chunks = Vec::new();
    let mut scratch = vec![0u8; STREAM_BUF_SIZE];

    loop {
        let mut header = [0u8; 8];
        let mut read = 0usize;
        while read < 8 {
            let n = reader
                .read(&mut header[read..])
                .map_err(|e| format!("read failed: {e}"))?;
            if n == 0 {
                if read == 0 {
                    return Err("file ended without an IEND chunk (truncated PNG)".into());
                }
                return Err("chunk header is truncated".into());
            }
            read += n;
        }

        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let kind: [u8; 4] = [header[4], header[5], header[6], header[7]];
        let name = String::from_utf8_lossy(&kind).to_string();
        if length > MAX_CHUNK {
            return Err(format!("{name} chunk length is implausible ({length})"));
        }

        let data_offset = reader
            .stream_position()
            .map_err(|e| format!("seek failed: {e}"))?;

        if matches!(&kind, b"tEXt" | b"zTXt" | b"iTXt") {
            let mut data = vec![0u8; length as usize];
            let mut got = 0usize;
            while got < length as usize {
                let n = reader
                    .read(&mut data[got..])
                    .map_err(|e| format!("read failed: {e}"))?;
                if n == 0 {
                    return Err(format!(
                        "{name} chunk data is truncated ({got}/{length} bytes)"
                    ));
                }
                got += n;
            }
            let mut crc_bytes = [0u8; 4];
            if reader.read_exact(&mut crc_bytes).is_err() {
                return Err(format!("{name} chunk CRC is truncated"));
            }
            let want = u32::from_be_bytes(crc_bytes);
            if crc32(&kind, &data) != want {
                return Err(format!(
                    "{name} chunk CRC mismatch — this file is already damaged"
                ));
            }
            chunks.push(ScannedChunk::Text { kind, data });
        } else {
            let mut crc = flate2::Crc::new();
            crc.update(&kind);
            let mut remaining = length as usize;
            let mut got = 0usize;
            while remaining > 0 {
                let take = remaining.min(scratch.len());
                let n = reader
                    .read(&mut scratch[..take])
                    .map_err(|e| format!("read failed: {e}"))?;
                if n == 0 {
                    return Err(format!(
                        "{name} chunk data is truncated ({got}/{length} bytes)"
                    ));
                }
                crc.update(&scratch[..n]);
                got += n;
                remaining -= n;
            }
            let mut crc_bytes = [0u8; 4];
            if reader.read_exact(&mut crc_bytes).is_err() {
                return Err(format!("{name} chunk CRC is truncated"));
            }
            let want = u32::from_be_bytes(crc_bytes);
            if crc.sum() != want {
                return Err(format!(
                    "{name} chunk CRC mismatch — this file is already damaged"
                ));
            }
            let is_end = &kind == b"IEND";
            chunks.push(ScannedChunk::Binary {
                kind,
                data_offset,
                length,
                crc: want,
            });
            if is_end {
                return Ok(chunks);
            }
        }
    }
}

fn inflate(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    ZlibDecoder::new(bytes).read_to_end(&mut out).ok()?;
    Some(out)
}

fn deflate(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
    enc.write_all(bytes).map_err(|e| e.to_string())?;
    enc.finish().map_err(|e| e.to_string())
}

fn decode_text(kind: &[u8; 4], data: &[u8]) -> Option<(String, String, TextForm)> {
    let sep = data.iter().position(|&b| b == 0)?;
    let keyword = String::from_utf8(data[..sep].to_vec()).ok()?;
    let rest = &data[sep + 1..];

    match kind {
        b"tEXt" => Some((
            keyword,
            latin1_or_utf8(rest).trim_end_matches('\0').to_string(),
            TextForm::Plain,
        )),
        b"zTXt" => {
            if rest.first() != Some(&0) {
                return None;
            }
            let text = inflate(&rest[1..])?;
            Some((
                keyword,
                latin1_or_utf8(&text).trim_end_matches('\0').to_string(),
                TextForm::Compressed,
            ))
        }
        b"iTXt" => {
            if rest.len() < 2 {
                return None;
            }
            let (compressed, method) = (rest[0] == 1, rest[1]);
            let tail = &rest[2..];
            let lang_end = tail.iter().position(|&b| b == 0)?;
            let language = tail[..lang_end].to_vec();
            let after_lang = &tail[lang_end + 1..];
            let trans_end = after_lang.iter().position(|&b| b == 0)?;
            let translated = after_lang[..trans_end].to_vec();
            let payload = &after_lang[trans_end + 1..];
            let bytes = if compressed {
                if method != 0 {
                    return None;
                }
                inflate(payload)?
            } else {
                payload.to_vec()
            };
            Some((
                keyword,
                String::from_utf8(bytes).ok()?,
                TextForm::International {
                    compressed,
                    method,
                    language,
                    translated,
                },
            ))
        }
        _ => None,
    }
}

fn encode_text(keyword: &str, value: &str, form: &TextForm) -> Result<([u8; 4], Vec<u8>), String> {
    let mut data = keyword.as_bytes().to_vec();
    data.push(0);
    match form {
        TextForm::Plain => {
            data.extend(latin1(value)?);
            Ok((*b"tEXt", data))
        }
        TextForm::Compressed => {
            data.push(0);
            data.extend(deflate(&latin1(value)?)?);
            Ok((*b"zTXt", data))
        }
        TextForm::International {
            compressed,
            method,
            language,
            translated,
        } => {
            data.push(if *compressed { 1 } else { 0 });
            data.push(*method);
            data.extend_from_slice(language);
            data.push(0);
            data.extend_from_slice(translated);
            data.push(0);
            let payload = value.as_bytes();
            if *compressed {
                data.extend(deflate(payload)?);
            } else {
                data.extend_from_slice(payload);
            }
            Ok((*b"iTXt", data))
        }
    }
}

fn latin1(value: &str) -> Result<Vec<u8>, String> {
    value
        .chars()
        .map(|c| u8::try_from(c as u32).map_err(|_| format!("{c:?} does not fit a Latin-1 chunk")))
        .collect()
}

// ─── Graph rewriting ──────────────────────────────────────────────────────────

fn to_ascii_json(value: &Value) -> String {
    let raw = value.to_string();
    if raw.is_ascii() {
        return raw;
    }
    let mut out = String::with_capacity(raw.len() + 16);
    for ch in raw.chars() {
        if ch.is_ascii() {
            out.push(ch);
            continue;
        }
        let mut buf = [0u16; 2];
        for unit in ch.encode_utf16(&mut buf) {
            out.push_str(&format!("\\u{unit:04x}"));
        }
    }
    out
}

/// The positive half of an A1111-style `parameters` block.
pub fn positive_prompt(parameters: &str) -> String {
    match parameters.find("\nNegative prompt:") {
        Some(cut) => parameters[..cut].trim().to_string(),
        None => parameters.trim().to_string(),
    }
}

type RewrittenPrompt = (String, HashMap<String, i64>);

fn rewrite_prompt(raw: &str, prompt: &str) -> Result<Option<RewrittenPrompt>, String> {
    let sanitized = sanitize_comfy_json(raw);
    let mut graph: Value =
        serde_json::from_str(&sanitized).map_err(|e| format!("prompt JSON: {e}"))?;
    let Some(nodes) = graph.as_object_mut() else {
        return Ok(None);
    };

    let mut indices = HashMap::new();
    let mut changed = false;
    for (id, node) in nodes.iter_mut() {
        if node.get("class_type").and_then(Value::as_str) != Some("TextQueueLine") {
            continue;
        }
        let Some(inputs) = node.get_mut("inputs").and_then(Value::as_object_mut) else {
            continue;
        };
        indices.insert(
            id.clone(),
            inputs.get("index").and_then(Value::as_i64).unwrap_or(0),
        );
        if inputs.contains_key("text") {
            inputs.insert("text".into(), Value::String(prompt.to_string()));
            changed = true;
        }
        if inputs.contains_key("index") {
            inputs.insert("index".into(), Value::from(0));
        }
    }
    Ok(changed.then(|| (to_ascii_json(&graph), indices)))
}

fn rewrite_workflow(
    raw: &str,
    prompt: &str,
    indices: &HashMap<String, i64>,
    warnings: &mut Vec<String>,
) -> Result<Option<String>, String> {
    let sanitized = sanitize_comfy_json(raw);
    let mut wf: Value =
        serde_json::from_str(&sanitized).map_err(|e| format!("workflow JSON: {e}"))?;
    let Some(nodes) = wf.get_mut("nodes").and_then(Value::as_array_mut) else {
        return Ok(None);
    };

    let mut changed = false;
    for node in nodes.iter_mut() {
        if node.get("type").and_then(Value::as_str) != Some("TextQueueLine") {
            continue;
        }
        let id = node
            .get("id")
            .map(|v| v.to_string().trim_matches('"').to_string())
            .unwrap_or_default();
        let Some(widgets) = node.get_mut("widgets_values").and_then(Value::as_array_mut) else {
            continue;
        };
        if !widgets.first().is_some_and(Value::is_string) {
            continue;
        }
        widgets[0] = Value::String(prompt.to_string());
        reset_index_widget(
            widgets,
            indices.get(&id).copied().unwrap_or(0),
            &id,
            warnings,
        );
        changed = true;
    }
    Ok(changed.then(|| to_ascii_json(&wf)))
}

fn reset_index_widget(
    widgets: &mut [Value],
    current: i64,
    node_id: &str,
    warnings: &mut Vec<String>,
) {
    if current == 0 {
        return;
    }
    let hits: Vec<usize> = widgets
        .iter()
        .enumerate()
        .filter(|(_, v)| v.as_i64() == Some(current) && !v.is_boolean())
        .map(|(i, _)| i)
        .collect();
    match hits.as_slice() {
        [only] => widgets[*only] = Value::from(0),
        _ => warnings.push(format!(
            "node {node_id}: could not place the index widget ({current}), left as is"
        )),
    }
}

// ─── Streaming atomic writer ──────────────────────────────────────────────────

enum OutputChunk {
    Inline {
        kind: [u8; 4],
        data: Vec<u8>,
    },
    CopyBinary {
        kind: [u8; 4],
        data_offset: u64,
        length: u32,
        crc: u32,
    },
}

fn write_atomic_streaming(
    target: &Path,
    plan: &[OutputChunk],
    keep: &fs::Metadata,
) -> Result<(), String> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let ext = target.extension().and_then(|e| e.to_str()).unwrap_or("png");
    let tmp = target.with_extension(format!("{ext}.shrink.{}.{}.tmp", std::process::id(), seq));

    let write = || -> Result<(), String> {
        let mut src = File::open(target).map_err(|e| format!("read failed: {e}"))?;
        let file = File::create(&tmp).map_err(|e| format!("temp file: {e}"))?;
        let mut out = BufWriter::with_capacity(STREAM_BUF_SIZE, file);
        let mut scratch = vec![0u8; STREAM_BUF_SIZE];

        out.write_all(&PNG_SIG).map_err(|e| e.to_string())?;
        for chunk in plan {
            match chunk {
                OutputChunk::Inline { kind, data } => {
                    out.write_all(&(data.len() as u32).to_be_bytes())
                        .map_err(|e| e.to_string())?;
                    out.write_all(kind).map_err(|e| e.to_string())?;
                    out.write_all(data).map_err(|e| e.to_string())?;
                    out.write_all(&crc32(kind, data).to_be_bytes())
                        .map_err(|e| e.to_string())?;
                }
                OutputChunk::CopyBinary {
                    kind,
                    data_offset,
                    length,
                    crc,
                } => {
                    out.write_all(&length.to_be_bytes())
                        .map_err(|e| e.to_string())?;
                    out.write_all(kind).map_err(|e| e.to_string())?;
                    src.seek(SeekFrom::Start(*data_offset))
                        .map_err(|e| e.to_string())?;
                    let mut remaining = *length as usize;
                    while remaining > 0 {
                        let take = remaining.min(scratch.len());
                        src.read_exact(&mut scratch[..take])
                            .map_err(|e| e.to_string())?;
                        out.write_all(&scratch[..take]).map_err(|e| e.to_string())?;
                        remaining -= take;
                    }
                    out.write_all(&crc.to_be_bytes())
                        .map_err(|e| e.to_string())?;
                }
            }
        }
        out.flush().map_err(|e| e.to_string())?;
        out.into_inner()
            .map_err(|e| e.to_string())?
            .sync_all()
            .map_err(|e| format!("fsync: {e}"))
    };

    if let Err(e) = write() {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, target) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("replace failed: {e}"));
    }

    if let (Ok(accessed), Ok(modified)) = (keep.accessed(), keep.modified()) {
        if let Ok(file) = File::options().write(true).open(target) {
            let _ = file.set_times(
                fs::FileTimes::new()
                    .set_accessed(accessed)
                    .set_modified(modified),
            );
        }
    }
    Ok(())
}

// ─── Per-file work ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    NoQueueNode,
    NoParameters,
    NothingToRewrite,
    NoSaving,
}

impl Skip {
    pub fn id(self) -> &'static str {
        match self {
            Skip::NoQueueNode => "noQueueNode",
            Skip::NoParameters => "noParameters",
            Skip::NothingToRewrite => "nothingToRewrite",
            Skip::NoSaving => "noSaving",
        }
    }
}

#[derive(Debug)]
enum Outcome {
    Shrunk {
        orig: u64,
        new: u64,
        warnings: Vec<String>,
    },
    Skipped(Skip),
    Failed(String),
}

fn shrink_one(path: &Path, dry_run: bool) -> Outcome {
    match try_shrink(path, dry_run) {
        Ok(outcome) => outcome,
        Err(e) => Outcome::Failed(format!("{}: {e}", path.display())),
    }
}

fn try_shrink(path: &Path, dry_run: bool) -> Result<Outcome, String> {
    check_picked_file(path)?;
    let meta = fs::metadata(path).map_err(|e| format!("stat failed: {e}"))?;
    let orig = meta.len();
    let chunks = scan_chunks(path)?;

    let mut text: HashMap<String, (String, TextForm)> = HashMap::new();
    let mut has_queue = false;
    for chunk in &chunks {
        let ScannedChunk::Text { kind, data } = chunk else {
            continue;
        };
        let Some((keyword, value, form)) = decode_text(kind, data) else {
            continue;
        };
        if value.contains("TextQueueLine") {
            has_queue = true;
        }
        text.insert(keyword, (value, form));
    }
    if !has_queue {
        return Ok(Outcome::Skipped(Skip::NoQueueNode));
    }

    let prompt = text
        .get("parameters")
        .map(|(v, _)| positive_prompt(v))
        .unwrap_or_default();
    if prompt.is_empty() {
        return Ok(Outcome::Skipped(Skip::NoParameters));
    }

    let mut warnings = Vec::new();
    let mut replacements: HashMap<String, String> = HashMap::new();
    let mut indices = HashMap::new();

    if let Some((raw, _)) = text.get("prompt") {
        match rewrite_prompt(raw, &prompt) {
            Ok(Some((json, idx))) => {
                indices = idx;
                replacements.insert("prompt".into(), json);
            }
            Ok(None) => {}
            Err(e) => warnings.push(e),
        }
    }
    if let Some((raw, _)) = text.get("workflow") {
        match rewrite_workflow(raw, &prompt, &indices, &mut warnings) {
            Ok(Some(json)) => {
                replacements.insert("workflow".into(), json);
            }
            Ok(None) => {}
            Err(e) => warnings.push(e),
        }
    }
    if replacements.is_empty() {
        return Ok(Outcome::Skipped(Skip::NothingToRewrite));
    }

    let mut new = 8u64;
    let mut plan = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        match chunk {
            ScannedChunk::Text { kind, data } => {
                let swap =
                    text_keyword(&data).and_then(|kw| replacements.get(&kw).map(|v| (kw, v)));
                if let Some((keyword, value)) = swap {
                    let form = &text[&keyword].1;
                    let (new_kind, new_data) = encode_text(&keyword, value, form)?;
                    new += new_data.len() as u64 + 12;
                    if !dry_run {
                        plan.push(OutputChunk::Inline {
                            kind: new_kind,
                            data: new_data,
                        });
                    }
                } else {
                    new += data.len() as u64 + 12;
                    if !dry_run {
                        plan.push(OutputChunk::Inline { kind, data });
                    }
                }
            }
            ScannedChunk::Binary {
                kind,
                data_offset,
                length,
                crc,
            } => {
                new += ScannedChunk::Binary {
                    kind,
                    data_offset,
                    length,
                    crc,
                }
                .byte_len();
                if !dry_run {
                    plan.push(OutputChunk::CopyBinary {
                        kind,
                        data_offset,
                        length,
                        crc,
                    });
                }
            }
        }
    }

    if new >= orig {
        return Ok(Outcome::Skipped(Skip::NoSaving));
    }
    if dry_run {
        return Ok(Outcome::Shrunk {
            orig,
            new,
            warnings,
        });
    }

    write_atomic_streaming(path, &plan, &meta)?;
    let actual = fs::metadata(path).map(|m| m.len()).unwrap_or(new);
    Ok(Outcome::Shrunk {
        orig,
        new: actual,
        warnings,
    })
}

// ─── Public API ───────────────────────────────────────────────────────────────

#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ShrinkSample {
    pub path: String,
    pub orig_size: u64,
    pub new_size: u64,
}

#[derive(Serialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct ShrinkReport {
    pub scanned: usize,
    pub shrunk: usize,
    pub orig_bytes: u64,
    pub new_bytes: u64,
    pub skipped: HashMap<String, usize>,
    pub error_count: usize,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub samples: Vec<ShrinkSample>,
}

pub fn shrink_metadata<F>(paths: &[String], dry_run: bool, on_progress: F) -> ShrinkReport
where
    F: Fn(f32) + Send + Sync,
{
    let total = paths.len();
    if total == 0 {
        return ShrinkReport::default();
    }

    let done = Arc::new(AtomicUsize::new(0));
    let last = Arc::new(AtomicUsize::new(0));

    let work = |p: &String| -> Outcome {
        let outcome = shrink_one(Path::new(p), dry_run);
        let n = done.fetch_add(1, Ordering::AcqRel) + 1;
        let percent = n * 100 / total;
        let prev = last.fetch_max(percent, Ordering::AcqRel);
        if percent > prev || n == total {
            on_progress(percent as f32);
        }
        outcome
    };

    let outcomes: Vec<(&String, Outcome)> = match shrink_pool() {
        Some(pool) => pool.install(|| paths.par_iter().map(|p| (p, work(p))).collect()),
        None => paths.iter().map(|p| (p, work(p))).collect(),
    };

    let mut report = ShrinkReport {
        scanned: total,
        ..Default::default()
    };
    for (path, outcome) in outcomes {
        match outcome {
            Outcome::Shrunk {
                orig,
                new,
                warnings,
            } => {
                report.shrunk += 1;
                report.orig_bytes += orig;
                report.new_bytes += new;
                report.samples.push(ShrinkSample {
                    path: path.clone(),
                    orig_size: orig,
                    new_size: new,
                });
                for w in warnings {
                    if report.warnings.len() < MAX_REPORTED {
                        report.warnings.push(w);
                    }
                }
            }
            Outcome::Skipped(reason) => {
                *report.skipped.entry(reason.id().to_string()).or_insert(0) += 1;
            }
            Outcome::Failed(e) => {
                report.error_count += 1;
                if report.errors.len() < MAX_REPORTED {
                    report.errors.push(e);
                }
            }
        }
    }
    report
        .samples
        .sort_by_key(|s| std::cmp::Reverse(s.orig_size.saturating_sub(s.new_size)));
    report.samples.truncate(MAX_SAMPLES);
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FullChunk {
        kind: [u8; 4],
        data: Vec<u8>,
    }

    fn read_chunks(path: &Path) -> Result<Vec<FullChunk>, String> {
        let scanned = scan_chunks(path)?;
        let mut file = File::open(path).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for c in scanned {
            match c {
                ScannedChunk::Text { kind, data } => out.push(FullChunk { kind, data }),
                ScannedChunk::Binary {
                    kind,
                    data_offset,
                    length,
                    ..
                } => {
                    let mut data = vec![0u8; length as usize];
                    file.seek(SeekFrom::Start(data_offset)).unwrap();
                    file.read_exact(&mut data).unwrap();
                    out.push(FullChunk { kind, data });
                }
            }
        }
        Ok(out)
    }

    fn chunk_bytes(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc32(kind, data).to_be_bytes());
        out
    }

    fn text_chunk(kind: &[u8; 4], keyword: &str, value: &str) -> Vec<u8> {
        let mut data = keyword.as_bytes().to_vec();
        data.push(0);
        match kind {
            b"tEXt" => data.extend_from_slice(value.as_bytes()),
            b"iTXt" => {
                data.extend_from_slice(&[0, 0]);
                data.push(0);
                data.push(0);
                data.extend_from_slice(value.as_bytes());
            }
            b"zTXt" => {
                data.push(0);
                data.extend(deflate(value.as_bytes()).unwrap());
            }
            _ => unreachable!(),
        }
        chunk_bytes(kind, &data)
    }

    fn sample_png(params_kind: &[u8; 4], parameters: Option<&str>) -> Vec<u8> {
        let queue = (0..500)
            .map(|i| format!("queue line {i}, filler tag, more filler"))
            .collect::<Vec<_>>()
            .join("\n");
        let prompt_graph = serde_json::json!({
            "94": { "class_type": "TextQueueLine", "inputs": { "text": queue, "index": 0 } },
            "11": { "class_type": "KSampler", "inputs": { "seed": 1 } },
        });
        let workflow = serde_json::json!({
            "nodes": [
                { "id": 94, "type": "TextQueueLine",
                  "widgets_values": [queue, "random", 0, true, true, "default"] },
                { "id": 11, "type": "KSampler", "widgets_values": [1] },
            ]
        });

        let mut png = PNG_SIG.to_vec();
        png.extend(chunk_bytes(b"IHDR", &[0u8; 13]));
        if let Some(p) = parameters {
            png.extend(text_chunk(params_kind, "parameters", p));
        }
        png.extend(text_chunk(b"tEXt", "workflow", &workflow.to_string()));
        png.extend(text_chunk(b"tEXt", "prompt", &prompt_graph.to_string()));
        png.extend(chunk_bytes(b"IDAT", b"pretend-these-are-pixels"));
        png.extend(chunk_bytes(b"IEND", b""));
        png
    }

    fn write(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let p = dir.path().join(name);
        fs::write(&p, bytes).unwrap();
        p
    }

    fn idat(path: &Path) -> Vec<u8> {
        read_chunks(path)
            .unwrap()
            .into_iter()
            .filter(|c| &c.kind == b"IDAT")
            .flat_map(|c| c.data)
            .collect()
    }

    fn graphs(path: &Path) -> (Value, Value) {
        let chunks = read_chunks(path).unwrap();
        let mut prompt = Value::Null;
        let mut workflow = Value::Null;
        for c in chunks
            .iter()
            .filter(|c| matches!(&c.kind, b"tEXt" | b"zTXt" | b"iTXt"))
        {
            let (kw, v, _) = decode_text(&c.kind, &c.data).unwrap();
            if kw == "prompt" {
                prompt = serde_json::from_str(&v).unwrap();
            }
            if kw == "workflow" {
                workflow = serde_json::from_str(&v).unwrap();
            }
        }
        (prompt, workflow)
    }

    const PARAMS: &str =
        "1girl, goddess, flower hair ornament\nNegative prompt: bad hands\nSteps: 28";

    #[test]
    fn the_queue_is_replaced_by_the_prompt_the_image_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "a.png", &sample_png(b"tEXt", Some(PARAMS)));
        let before = fs::metadata(&path).unwrap().len();

        assert!(matches!(
            try_shrink(&path, false).unwrap(),
            Outcome::Shrunk { .. }
        ));

        let (prompt, workflow) = graphs(&path);
        assert_eq!(
            prompt["94"]["inputs"]["text"],
            "1girl, goddess, flower hair ornament"
        );
        assert_eq!(
            workflow["nodes"][0]["widgets_values"][0],
            "1girl, goddess, flower hair ornament"
        );
        assert_eq!(prompt["11"]["inputs"]["seed"], 1);
        assert!(fs::metadata(&path).unwrap().len() < before / 2);
    }

    #[test]
    fn pixels_are_copied_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "a.png", &sample_png(b"tEXt", Some(PARAMS)));
        let before = idat(&path);
        try_shrink(&path, false).unwrap();
        assert_eq!(idat(&path), before);
        assert_eq!(before, b"pretend-these-are-pixels");
    }

    #[test]
    fn parameters_are_found_in_an_itxt_chunk_too() {
        let dir = tempfile::tempdir().unwrap();
        let params = "1girl, 별빛, smile\nNegative prompt: bad hands";
        let path = write(&dir, "a.png", &sample_png(b"iTXt", Some(params)));

        assert!(matches!(
            try_shrink(&path, false).unwrap(),
            Outcome::Shrunk { .. }
        ));
        let (prompt, _) = graphs(&path);
        assert_eq!(prompt["94"]["inputs"]["text"], "1girl, 별빛, smile");
    }

    #[test]
    fn parameters_are_found_in_a_ztxt_chunk_too() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "a.png", &sample_png(b"zTXt", Some(PARAMS)));
        assert!(matches!(
            try_shrink(&path, false).unwrap(),
            Outcome::Shrunk { .. }
        ));
    }

    #[test]
    fn rewritten_graphs_stay_ascii_in_a_latin1_chunk() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            &dir,
            "a.png",
            &sample_png(b"iTXt", Some("1girl, 별빛\nNegative prompt: x")),
        );
        try_shrink(&path, false).unwrap();

        for chunk in read_chunks(&path).unwrap() {
            if &chunk.kind == b"tEXt" {
                assert!(chunk.data.iter().all(|b| b.is_ascii()));
            }
        }
        let (prompt, _) = graphs(&path);
        assert_eq!(prompt["94"]["inputs"]["text"], "1girl, 별빛");
    }

    #[test]
    fn a_file_with_no_readable_parameters_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "a.png", &sample_png(b"tEXt", None));
        let before = fs::read(&path).unwrap();

        assert!(matches!(
            try_shrink(&path, false).unwrap(),
            Outcome::Skipped(Skip::NoParameters)
        ));
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn a_png_without_a_queue_node_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut png = PNG_SIG.to_vec();
        png.extend(chunk_bytes(b"IHDR", &[0u8; 13]));
        png.extend(text_chunk(b"tEXt", "parameters", PARAMS));
        png.extend(chunk_bytes(b"IDAT", b"pixels"));
        png.extend(chunk_bytes(b"IEND", b""));
        let path = write(&dir, "a.png", &png);

        assert!(matches!(
            try_shrink(&path, false).unwrap(),
            Outcome::Skipped(Skip::NoQueueNode)
        ));
    }

    #[test]
    fn a_truncated_file_is_refused_and_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let full = sample_png(b"tEXt", Some(PARAMS));
        let path = write(&dir, "a.png", &full[..full.len() / 2]);
        let before = fs::read(&path).unwrap();

        let err = try_shrink(&path, false).unwrap_err();
        assert!(err.contains("truncated"), "{err}");
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn a_bad_crc_is_refused_and_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let mut png = sample_png(b"tEXt", Some(PARAMS));
        let last = png.len() - 1;
        png[last] ^= 0xff;
        let path = write(&dir, "a.png", &png);
        let before = fs::read(&path).unwrap();

        let err = try_shrink(&path, false).unwrap_err();
        assert!(err.contains("CRC"), "{err}");
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn the_original_timestamp_survives() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "a.png", &sample_png(b"tEXt", Some(PARAMS)));
        let stamp =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_accessed(stamp).set_modified(stamp))
            .unwrap();

        try_shrink(&path, false).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), stamp);
    }

    #[test]
    fn a_dry_run_reports_the_saving_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "a.png", &sample_png(b"tEXt", Some(PARAMS)));
        let before = fs::read(&path).unwrap();

        let Outcome::Shrunk { orig, new, .. } = try_shrink(&path, true).unwrap() else {
            panic!("expected a saving");
        };
        assert!(new < orig);
        assert_eq!(fs::read(&path).unwrap(), before);

        try_shrink(&path, false).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), new);
    }

    #[test]
    fn a_second_pass_finds_nothing_to_do() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "a.png", &sample_png(b"tEXt", Some(PARAMS)));
        try_shrink(&path, false).unwrap();
        let after_first = fs::read(&path).unwrap();

        assert!(matches!(
            try_shrink(&path, false).unwrap(),
            Outcome::Skipped(Skip::NoSaving)
        ));
        assert_eq!(fs::read(&path).unwrap(), after_first);
    }

    #[test]
    fn the_index_widget_is_only_touched_when_its_slot_is_certain() {
        let mut warnings = Vec::new();
        let mut widgets = vec![Value::from("text"), Value::from("random"), Value::from(7)];
        reset_index_widget(&mut widgets, 7, "94", &mut warnings);
        assert_eq!(widgets[2], Value::from(0));
        assert!(warnings.is_empty());

        let mut widgets = vec![Value::from("text"), Value::from(7), Value::from(7)];
        reset_index_widget(&mut widgets, 7, "94", &mut warnings);
        assert_eq!(widgets[1], Value::from(7));
        assert_eq!(widgets[2], Value::from(7));
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn a_boolean_widget_is_never_mistaken_for_the_index() {
        let mut warnings = Vec::new();
        let mut widgets = vec![Value::from("text"), Value::from(true), Value::from(1)];
        reset_index_widget(&mut widgets, 1, "94", &mut warnings);
        assert_eq!(widgets[1], Value::from(true));
        assert_eq!(widgets[2], Value::from(0));
    }

    #[test]
    fn positive_prompt_stops_at_the_negative_block() {
        assert_eq!(
            positive_prompt(PARAMS),
            "1girl, goddess, flower hair ornament"
        );
        assert_eq!(positive_prompt("just a prompt"), "just a prompt");
        assert_eq!(positive_prompt("  padded  \n"), "padded");
    }

    /// Regression: `rewrite_prompt` & `rewrite_workflow` tolerate bare `NaN` / `Infinity`
    /// literals, preserve trailing chunks after `IDAT`, and stream multi-MB `IDAT` identically.
    #[test]
    fn shrinks_nan_comfy_json_trailing_chunks_and_large_streaming_idat() {
        let dir = tempfile::tempdir().unwrap();
        let queue = (0..400)
            .map(|i| format!("line {i}, filler, filler"))
            .collect::<Vec<_>>()
            .join("\n");
        let prompt_raw = format!(
            r#"{{"94":{{"class_type":"TextQueueLine","inputs":{{"text":{},"index":3}}}},"50":{{"class_type":"Seed","is_changed":NaN,"inf":Infinity}}}}"#,
            serde_json::to_string(&queue).unwrap()
        );
        let wf_raw = format!(
            r#"{{"nodes":[{{"id":94,"type":"TextQueueLine","widgets_values":[{},3]}},{{"id":50,"type":"Seed","extra":-Infinity}}]}}"#,
            serde_json::to_string(&queue).unwrap()
        );
        let big_pixels = vec![0x5Au8; 2 * 1024 * 1024];

        let mut png = PNG_SIG.to_vec();
        png.extend(chunk_bytes(b"IHDR", &[0u8; 13]));
        png.extend(text_chunk(b"tEXt", "parameters", PARAMS));
        png.extend(chunk_bytes(b"IDAT", &big_pixels));
        // Trailing text chunks AFTER IDAT must be rewritten and preserved!
        png.extend(text_chunk(b"tEXt", "prompt", &prompt_raw));
        png.extend(text_chunk(b"tEXt", "workflow", &wf_raw));
        png.extend(chunk_bytes(b"IEND", b""));

        let path = write(&dir, "nan_trailing_big.png", &png);
        let Outcome::Shrunk { new, .. } = try_shrink(&path, true).unwrap() else {
            panic!("dry-run must succeed on NaN JSON + trailing chunks");
        };
        let Outcome::Shrunk { new: actual, .. } = try_shrink(&path, false).unwrap() else {
            panic!("apply must succeed");
        };
        assert_eq!(actual, new);
        assert_eq!(idat(&path), big_pixels);
        let (prompt, workflow) = graphs(&path);
        assert_eq!(
            prompt["94"]["inputs"]["text"],
            "1girl, goddess, flower hair ornament"
        );
        assert_eq!(prompt["94"]["inputs"]["index"], 0);
        assert_eq!(
            workflow["nodes"][0]["widgets_values"][0],
            "1girl, goddess, flower hair ornament"
        );
        assert_eq!(workflow["nodes"][0]["widgets_values"][1], 0);
    }

    #[test]
    fn utf8_parameters_in_text_and_ztxt_preserve_korean_without_mojibake() {
        let dir = tempfile::tempdir().unwrap();
        let params = "1girl, 별빛\nNegative prompt: bad";

        for (name, kind) in [("utf8_text.png", b"tEXt"), ("utf8_ztxt.png", b"zTXt")] {
            let path = write(&dir, name, &sample_png(kind, Some(params)));
            assert!(
                matches!(try_shrink(&path, false).unwrap(), Outcome::Shrunk { .. }),
                "{name} should shrink"
            );
            let (prompt, workflow) = graphs(&path);
            assert_eq!(prompt["94"]["inputs"]["text"], "1girl, 별빛", "{name}");
            assert_eq!(
                workflow["nodes"][0]["widgets_values"][0], "1girl, 별빛",
                "{name}"
            );
        }

        // Latin-1 fallback still works for non-UTF-8 bytes in tEXt and zTXt.
        let mut raw_text = b"parameters\0".to_vec();
        raw_text.extend_from_slice(b"caf\xe9\0");
        assert_eq!(
            decode_text(b"tEXt", &raw_text).map(|(_, v, _)| v),
            Some("café".to_string())
        );

        let mut raw_ztxt = b"parameters\0\0".to_vec();
        raw_ztxt.extend(deflate(b"caf\xe9\0").unwrap());
        assert_eq!(
            decode_text(b"zTXt", &raw_ztxt).map(|(_, v, _)| v),
            Some("café".to_string())
        );
    }
}
