//! Shrink ComfyUI PNG metadata by replacing a batch node's whole text queue with the one
//! prompt that actually made the image.
//!
//! A `TextQueueLine`-style batch node stores its entire queue — thousands of lines, megabytes
//! of it — inside every image it produces, twice: once in `workflow` and once in `prompt`.
//! Measured on this project's own output that is ~3MB of duplicated text wrapped around 900KB
//! of pixels. Swapping the queue for the single line the image used cuts ~75% off the file
//! while leaving the pixels untouched, and the workflow still loads.
//!
//! What this module refuses to do is guess. The source of truth is the `parameters` chunk,
//! which records the prompt this image was generated from. When it cannot be read the file is
//! skipped, because the alternative — reading the queue and picking a line by the `index`
//! recorded in the graph — is wrong: that index is written as 0 regardless of which line ran,
//! so it names the first line of the queue for every image in the batch. Writing that in
//! would replace a correct prompt with an unrelated one and destroy the queue it came from,
//! with nothing left to recover it from.
//!
//! Safety, in the order it matters:
//! - `IDAT` chunks are copied byte for byte. The pixels are never decoded or re-encoded.
//! - Input is validated before anything is written: chunk lengths must match what was read
//!   and every CRC must verify, so a file that is already damaged is reported rather than
//!   rewritten into a damaged file that *looks* intact.
//! - The rewrite goes to a temp file which is flushed and fsynced before `rename`, so a crash
//!   leaves either the old file or the new one.
//! - The original mtime is restored afterwards. The browser's index keys staleness off
//!   (mtime, size) and sorts by mtime, so letting every file's timestamp jump to "now" would
//!   reorder the library and force a full re-index.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use rayon::prelude::*;
use serde::Serialize;
use serde_json::Value;
use tauri::{Emitter, Window};

const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const TMP_SUFFIX: &str = ".shrink.tmp";
/// A chunk bigger than this is a corrupt length field, not metadata anyone wrote.
const MAX_CHUNK: u32 = 256 * 1024 * 1024;
/// Errors and warnings are for reading, not for scrolling — the counts carry the total.
const MAX_REPORTED: usize = 50;
/// Per-file rows the panel lists. Thousands of them would be a DOM problem, not information.
const MAX_SAMPLES: usize = 200;

// ─── Chunks ───────────────────────────────────────────────────────────────────

struct Chunk {
    kind: [u8; 4],
    data: Vec<u8>,
}

impl Chunk {
    fn is_text(&self) -> bool {
        matches!(&self.kind, b"tEXt" | b"zTXt" | b"iTXt")
    }

    /// The chunk's keyword, for matching against `workflow` / `prompt` / `parameters`.
    fn keyword(&self) -> Option<String> {
        let end = self.data.iter().position(|&b| b == 0)?;
        String::from_utf8(self.data[..end].to_vec()).ok()
    }
}

/// How a text chunk was stored, so a rewrite can put it back the same way.
#[derive(Clone)]
enum TextForm {
    /// `tEXt` — Latin-1, uncompressed.
    Plain,
    /// `zTXt` — Latin-1, zlib.
    Compressed,
    /// `iTXt` — UTF-8, with the language and translated-keyword fields carried through.
    International {
        compressed: bool,
        method: u8,
        language: Vec<u8>,
        translated: Vec<u8>,
    },
}

/// Read every chunk, refusing anything that does not add up.
///
/// The length and CRC checks are the point. Reading "as much as is there" and carrying on is
/// what turns a truncated file into a truncated file with freshly valid checksums, which no
/// later tool can recognise as damaged.
fn read_chunks(path: &Path) -> Result<Vec<Chunk>, String> {
    let buf = fs::read(path).map_err(|e| format!("read failed: {e}"))?;
    if buf.len() < 8 || buf[..8] != PNG_SIG {
        return Err("not a PNG".into());
    }

    let mut chunks = Vec::new();
    let mut at = 8usize;
    loop {
        if at == buf.len() {
            return Err("file ended without an IEND chunk (truncated PNG)".into());
        }
        if at + 8 > buf.len() {
            return Err("chunk header is truncated".into());
        }
        let length = u32::from_be_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]);
        let kind: [u8; 4] = [buf[at + 4], buf[at + 5], buf[at + 6], buf[at + 7]];
        let name = String::from_utf8_lossy(&kind).to_string();
        if length > MAX_CHUNK {
            return Err(format!("{name} chunk length is implausible ({length})"));
        }
        let start = at + 8;
        let end = start + length as usize;
        if end + 4 > buf.len() {
            let have = buf.len().saturating_sub(start).min(length as usize);
            return Err(format!("{name} chunk data is truncated ({have}/{length} bytes)"));
        }
        let data = buf[start..end].to_vec();
        let want = u32::from_be_bytes([buf[end], buf[end + 1], buf[end + 2], buf[end + 3]]);
        if crc32(&kind, &data) != want {
            return Err(format!("{name} chunk CRC mismatch — this file is already damaged"));
        }
        at = end + 4;
        let is_end = &kind == b"IEND";
        chunks.push(Chunk { kind, data });
        if is_end {
            return Ok(chunks);
        }
    }
}

fn crc32(kind: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(kind);
    crc.update(data);
    crc.sum()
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

/// `(keyword, value, form)` for a text chunk, or `None` when it cannot be decoded.
fn decode_text(chunk: &Chunk) -> Option<(String, String, TextForm)> {
    let sep = chunk.data.iter().position(|&b| b == 0)?;
    let keyword = String::from_utf8(chunk.data[..sep].to_vec()).ok()?;
    let rest = &chunk.data[sep + 1..];

    match &chunk.kind {
        b"tEXt" => Some((
            keyword,
            rest.iter().map(|&b| b as char).collect(), // Latin-1, per the PNG spec
            TextForm::Plain,
        )),
        b"zTXt" => {
            if rest.first() != Some(&0) {
                return None; // only compression method 0 is defined
            }
            let text = inflate(&rest[1..])?;
            Some((
                keyword,
                text.iter().map(|&b| b as char).collect(),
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
                TextForm::International { compressed, method, language, translated },
            ))
        }
        _ => None,
    }
}

/// Rebuild a text chunk in the form it arrived in.
///
/// `value` is always ASCII here — see [`to_ascii_json`] — so the Latin-1 forms are safe.
fn encode_text(keyword: &str, value: &str, form: &TextForm) -> Result<Chunk, String> {
    let mut data = keyword.as_bytes().to_vec();
    data.push(0);
    match form {
        TextForm::Plain => {
            data.extend(latin1(value)?);
            Ok(Chunk { kind: *b"tEXt", data })
        }
        TextForm::Compressed => {
            data.push(0);
            data.extend(deflate(&latin1(value)?)?);
            Ok(Chunk { kind: *b"zTXt", data })
        }
        TextForm::International { compressed, method, language, translated } => {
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
            Ok(Chunk { kind: *b"iTXt", data })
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

/// JSON with every non-ASCII character escaped, the way Python's `ensure_ascii=True` writes it.
///
/// Non-ASCII can only appear inside string literals — every structural character in JSON is
/// ASCII — so escaping blanket-wise is safe and still parses. The reason to bother: PNG says
/// `tEXt` is Latin-1 and ComfyUI writes pure ASCII there, so anything put back has to stay
/// ASCII or a reader will decode UTF-8 bytes as Latin-1 and hand the user mojibake.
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

/// Replace the queue in the `prompt` graph. Returns the new JSON and each node's old index.
fn rewrite_prompt(raw: &str, prompt: &str) -> Result<Option<(String, HashMap<String, i64>)>, String> {
    let mut graph: Value = serde_json::from_str(raw).map_err(|e| format!("prompt JSON: {e}"))?;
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
        indices.insert(id.clone(), inputs.get("index").and_then(Value::as_i64).unwrap_or(0));
        if inputs.contains_key("text") {
            inputs.insert("text".into(), Value::String(prompt.to_string()));
            changed = true;
        }
        if inputs.contains_key("index") {
            // The queue is one line now, so the only valid index is the first.
            inputs.insert("index".into(), Value::from(0));
        }
    }
    Ok(changed.then(|| (to_ascii_json(&graph), indices)))
}

/// Replace the queue in the `workflow` graph.
fn rewrite_workflow(
    raw: &str,
    prompt: &str,
    indices: &HashMap<String, i64>,
    warnings: &mut Vec<String>,
) -> Result<Option<String>, String> {
    let mut wf: Value = serde_json::from_str(raw).map_err(|e| format!("workflow JSON: {e}"))?;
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
        reset_index_widget(widgets, indices.get(&id).copied().unwrap_or(0), &id, warnings);
        changed = true;
    }
    Ok(changed.then(|| to_ascii_json(&wf)))
}

/// Zero the index widget, and only when its position is unambiguous.
///
/// `widgets_values` is a positional array with no names — which slot holds the index is a
/// property of the node definition, not of the data. Hard-coding a slot is a coin flip that
/// silently zeroes an unrelated setting when the node gains or reorders a widget, so instead
/// this matches on the index value the `prompt` graph reported for the same node, and leaves
/// everything alone when that value appears in more than one slot (or in none).
fn reset_index_widget(widgets: &mut [Value], current: i64, node_id: &str, warnings: &mut Vec<String>) {
    if current == 0 {
        return; // already points at the first line, which is the only line now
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

// ─── Writing ──────────────────────────────────────────────────────────────────

/// Write the chunks to a temp file, fsync, rename over the target, restore the timestamps.
fn write_atomic(target: &Path, chunks: &[Chunk], keep: &fs::Metadata) -> Result<(), String> {
    let tmp = target.with_extension(format!(
        "{}{TMP_SUFFIX}",
        target.extension().and_then(|e| e.to_str()).unwrap_or("png")
    ));

    let write = || -> Result<(), String> {
        let file = File::create(&tmp).map_err(|e| format!("temp file: {e}"))?;
        let mut out = BufWriter::new(file);
        out.write_all(&PNG_SIG).map_err(|e| e.to_string())?;
        for chunk in chunks {
            out.write_all(&(chunk.data.len() as u32).to_be_bytes()).map_err(|e| e.to_string())?;
            out.write_all(&chunk.kind).map_err(|e| e.to_string())?;
            out.write_all(&chunk.data).map_err(|e| e.to_string())?;
            out.write_all(&crc32(&chunk.kind, &chunk.data).to_be_bytes()).map_err(|e| e.to_string())?;
        }
        out.flush().map_err(|e| e.to_string())?;
        // Without this the rename can commit while the bytes are still only in the page
        // cache, and a power cut leaves a short file where a good one used to be.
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

    // The replacement inherits the temp file's timestamps. Restoring them keeps the library's
    // chronological order intact and stops the indexer seeing every image as changed.
    if let (Ok(accessed), Ok(modified)) = (keep.accessed(), keep.modified()) {
        if let Ok(file) = File::options().write(true).open(target) {
            let _ = file.set_times(fs::FileTimes::new().set_accessed(accessed).set_modified(modified));
        }
    }
    Ok(())
}

// ─── Per-file work ────────────────────────────────────────────────────────────

/// Why a file was left alone. These are outcomes, not failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// No batch-queue node in the metadata — nothing here is duplicated.
    NoQueueNode,
    /// `parameters` is missing or empty, so the prompt this image used is unknown. The
    /// alternative is guessing, and guessing here writes the wrong prompt permanently.
    NoParameters,
    /// The queue node is present but its graphs did not parse or held no text to replace.
    NothingToRewrite,
    /// The rewrite came out no smaller, so there is nothing to gain by touching the file.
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
    Shrunk { orig: u64, new: u64, warnings: Vec<String> },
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
    // Rewritten in place, from wherever the user picked it: never through a link or in a
    // system folder.
    crate::scanner::check_picked_file(&path.to_string_lossy())?;
    let meta = fs::metadata(path).map_err(|e| format!("stat failed: {e}"))?;
    let orig = meta.len();
    let chunks = read_chunks(path)?;

    let mut text: HashMap<String, (String, TextForm)> = HashMap::new();
    let mut has_queue = false;
    for chunk in chunks.iter().filter(|c| c.is_text()) {
        let Some((keyword, value, form)) = decode_text(chunk) else { continue };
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

    let mut rebuilt = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        let swap = chunk
            .is_text()
            .then(|| chunk.keyword())
            .flatten()
            .and_then(|kw| replacements.get(&kw).map(|v| (kw, v)));
        match swap {
            Some((keyword, value)) => {
                let form = &text[&keyword].1;
                rebuilt.push(encode_text(&keyword, value, form)?);
            }
            None => rebuilt.push(chunk),
        }
    }

    let new: u64 = 8 + rebuilt.iter().map(|c| c.data.len() as u64 + 12).sum::<u64>();
    if new >= orig {
        return Ok(Outcome::Skipped(Skip::NoSaving));
    }
    if dry_run {
        return Ok(Outcome::Shrunk { orig, new, warnings });
    }

    write_atomic(path, &rebuilt, &meta)?;
    let actual = fs::metadata(path).map(|m| m.len()).unwrap_or(new);
    Ok(Outcome::Shrunk { orig, new: actual, warnings })
}

// ─── Command ──────────────────────────────────────────────────────────────────

/// One rewritten file, for the panel's list.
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
    /// Skip reason id → count. `noParameters` is the one worth reading.
    pub skipped: HashMap<String, usize>,
    pub error_count: usize,
    /// Capped at [`MAX_REPORTED`]; `errorCount` carries the total.
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    /// Biggest savings first, capped at [`MAX_SAMPLES`].
    pub samples: Vec<ShrinkSample>,
}

/// Shrink the metadata of every PNG in `paths`.
///
/// The caller passes resolved file paths — the panel gets them from `scan_paths`, the same way
/// the converter does — so folder walking and the recursive toggle live in one place.
#[tauri::command(async)]
pub fn shrink_metadata(
    window: Window,
    paths: Vec<String>,
    dry_run: bool,
) -> Result<ShrinkReport, String> {
    let total = paths.len();
    if total == 0 {
        return Ok(ShrinkReport::default());
    }

    let done = Arc::new(AtomicUsize::new(0));
    let last = Arc::new(AtomicUsize::new(0));

    let outcomes: Vec<(&String, Outcome)> = paths
        .par_iter()
        .map(|p| {
            let outcome = shrink_one(Path::new(p), dry_run);
            let n = done.fetch_add(1, Ordering::SeqCst) + 1;
            let percent = n * 100 / total;
            if percent > last.load(Ordering::SeqCst) || n == total {
                last.store(percent, Ordering::SeqCst);
                let _ = window.emit("shrink-progress", percent as f32);
            }
            (p, outcome)
        })
        .collect();

    let mut report = ShrinkReport { scanned: total, ..Default::default() };
    for (path, outcome) in outcomes {
        match outcome {
            Outcome::Shrunk { orig, new, warnings } => {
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
    // Biggest wins first, then cut: a folder of thousands would otherwise send a row per file
    // for the panel to render, and the totals above already say what happened.
    report.samples.sort_by_key(|s| std::cmp::Reverse(s.orig_size - s.new_size));
    report.samples.truncate(MAX_SAMPLES);
    Ok(report)
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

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
                data.extend_from_slice(&[0, 0]); // uncompressed, method 0
                data.push(0); // empty language
                data.push(0); // empty translated keyword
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

    /// A PNG shaped like the real thing: a queue in both graphs, and pixels to preserve.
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
        for c in chunks.iter().filter(|c| c.is_text()) {
            let (kw, v, _) = decode_text(c).unwrap();
            if kw == "prompt" {
                prompt = serde_json::from_str(&v).unwrap();
            }
            if kw == "workflow" {
                workflow = serde_json::from_str(&v).unwrap();
            }
        }
        (prompt, workflow)
    }

    const PARAMS: &str = "1girl, goddess, flower hair ornament\nNegative prompt: bad hands\nSteps: 28";

    #[test]
    fn the_queue_is_replaced_by_the_prompt_the_image_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "a.png", &sample_png(b"tEXt", Some(PARAMS)));
        let before = fs::metadata(&path).unwrap().len();

        assert!(matches!(try_shrink(&path, false).unwrap(), Outcome::Shrunk { .. }));

        let (prompt, workflow) = graphs(&path);
        assert_eq!(prompt["94"]["inputs"]["text"], "1girl, goddess, flower hair ornament");
        assert_eq!(workflow["nodes"][0]["widgets_values"][0], "1girl, goddess, flower hair ornament");
        // Untouched nodes survive verbatim.
        assert_eq!(prompt["11"]["inputs"]["seed"], 1);
        assert!(fs::metadata(&path).unwrap().len() < before / 2);
    }

    /// The whole point of the tool is that the picture is not what changes.
    #[test]
    fn pixels_are_copied_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "a.png", &sample_png(b"tEXt", Some(PARAMS)));
        let before = idat(&path);
        try_shrink(&path, false).unwrap();
        assert_eq!(idat(&path), before);
        assert_eq!(before, b"pretend-these-are-pixels");
    }

    /// `parameters` lands in an `iTXt` chunk as soon as the prompt holds a character Latin-1
    /// cannot spell. Reading only `tEXt` misses it, and the file then looks like it has no
    /// recorded prompt at all — which is the path that used to end in a wrong one.
    #[test]
    fn parameters_are_found_in_an_itxt_chunk_too() {
        let dir = tempfile::tempdir().unwrap();
        let params = "1girl, 별빛, smile\nNegative prompt: bad hands";
        let path = write(&dir, "a.png", &sample_png(b"iTXt", Some(params)));

        assert!(matches!(try_shrink(&path, false).unwrap(), Outcome::Shrunk { .. }));
        let (prompt, _) = graphs(&path);
        assert_eq!(prompt["94"]["inputs"]["text"], "1girl, 별빛, smile");
    }

    #[test]
    fn parameters_are_found_in_a_ztxt_chunk_too() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "a.png", &sample_png(b"zTXt", Some(PARAMS)));
        assert!(matches!(try_shrink(&path, false).unwrap(), Outcome::Shrunk { .. }));
    }

    /// Non-ASCII has to leave as `\uXXXX`, or a `tEXt` reader decodes the UTF-8 as Latin-1.
    #[test]
    fn rewritten_graphs_stay_ascii_in_a_latin1_chunk() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "a.png", &sample_png(b"iTXt", Some("1girl, 별빛\nNegative prompt: x")));
        try_shrink(&path, false).unwrap();

        for chunk in read_chunks(&path).unwrap() {
            if &chunk.kind == b"tEXt" {
                assert!(chunk.data.iter().all(|b| b.is_ascii()), "tEXt chunk carries non-ASCII bytes");
            }
        }
        // …and it still reads back as the original text.
        let (prompt, _) = graphs(&path);
        assert_eq!(prompt["94"]["inputs"]["text"], "1girl, 별빛");
    }

    /// Guessing here is worse than doing nothing: the index in the graph is 0 for every image
    /// in a batch, so picking a queue line by it writes an unrelated prompt over a correct one
    /// and deletes the queue that could have proved it wrong.
    #[test]
    fn a_file_with_no_readable_parameters_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "a.png", &sample_png(b"tEXt", None));
        let before = fs::read(&path).unwrap();

        assert!(matches!(
            try_shrink(&path, false).unwrap(),
            Outcome::Skipped(Skip::NoParameters)
        ));
        assert_eq!(fs::read(&path).unwrap(), before, "the file was modified anyway");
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

    /// Rewriting a truncated file would give the damage a fresh, valid checksum — the one
    /// state from which nothing downstream can tell that anything is wrong.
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
        png[last] ^= 0xff; // corrupt IEND's CRC
        let path = write(&dir, "a.png", &png);
        let before = fs::read(&path).unwrap();

        let err = try_shrink(&path, false).unwrap_err();
        assert!(err.contains("CRC"), "{err}");
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    /// The library sorts by mtime and re-indexes on (mtime, size), so a timestamp that jumps
    /// to "now" reorders the folder and invalidates the index for every file touched.
    #[test]
    fn the_original_timestamp_survives() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "a.png", &sample_png(b"tEXt", Some(PARAMS)));
        let stamp = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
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

        // …and the estimate matches what an apply actually produces.
        try_shrink(&path, false).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), new);
    }

    /// Running twice must not keep rewriting a file that has nothing left to give.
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

        // Unambiguous: one slot holds the index.
        let mut widgets = vec![Value::from("text"), Value::from("random"), Value::from(7)];
        reset_index_widget(&mut widgets, 7, "94", &mut warnings);
        assert_eq!(widgets[2], Value::from(0));
        assert!(warnings.is_empty());

        // Ambiguous: two slots carry the same number, so neither is provably the index.
        let mut widgets = vec![Value::from("text"), Value::from(7), Value::from(7)];
        reset_index_widget(&mut widgets, 7, "94", &mut warnings);
        assert_eq!(widgets[1], Value::from(7));
        assert_eq!(widgets[2], Value::from(7));
        assert_eq!(warnings.len(), 1);
    }

    /// `true` is not the index, however much JSON and Rust both like to call it a number.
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
        assert_eq!(positive_prompt(PARAMS), "1girl, goddess, flower hair ornament");
        assert_eq!(positive_prompt("just a prompt"), "just a prompt");
        assert_eq!(positive_prompt("  padded  \n"), "padded");
    }
}
