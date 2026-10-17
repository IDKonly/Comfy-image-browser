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
    /// What the sampler was actually conditioned on, when a prompt enhancer rewrote the
    /// prompt on the way there. `prompt` stays the user's own input, so the pair is what
    /// makes "show me what TIPO added" answerable.
    pub enhanced_prompt: Option<String>,
    pub negative_prompt: Option<String>,
    pub steps: Option<u32>,
    pub sampler: Option<String>,
    pub cfg: Option<f32>,
    pub seed: Option<u64>,
    pub model: Option<String>,
    pub raw: String,
}

/// Whether the embedded ComfyUI graph may be read as a metadata source at all.
///
/// The A1111-style `parameters` chunk an Image Saver node writes is authoritative: it records
/// the values the sampler was actually handed, already resolved. Not every workflow has such
/// a node — a plain `SaveImage` writes only the graph — so the graph is the general fallback,
/// used both when there is no `parameters` block and to fill fields it left empty.
///
/// It is a setting because the graph describes wiring, not the run: a queue-driven text node
/// holds whatever line it held at save time, and a prompt-enhancer records nothing of its
/// output. Turning this off restricts reading to the Image Saver block, at the cost of images
/// saved without one showing no metadata at all.
static GRAPH_FALLBACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

#[cfg_attr(not(feed_standalone), tauri::command)]
pub fn set_graph_metadata_fallback(enabled: bool) {
    GRAPH_FALLBACK.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

fn graph_fallback_enabled() -> bool {
    GRAPH_FALLBACK.load(std::sync::atomic::Ordering::Relaxed)
}

impl ImageMetadata {
    /// Any field the graph could still supply.
    fn has_gaps(&self) -> bool {
        self.prompt.is_none()
            || self.negative_prompt.is_none()
            || self.model.is_none()
            || self.steps.is_none()
            || self.cfg.is_none()
            || self.seed.is_none()
            || self.sampler.is_none()
    }

    /// Fill empty fields from `other`, never overwriting what the primary source reported.
    fn fill_gaps_from(&mut self, other: ImageMetadata) {
        if self.prompt.is_none() { self.prompt = other.prompt; }
        if self.enhanced_prompt.is_none() { self.enhanced_prompt = other.enhanced_prompt; }
        if self.negative_prompt.is_none() { self.negative_prompt = other.negative_prompt; }
        if self.model.is_none() { self.model = other.model; }
        if self.steps.is_none() { self.steps = other.steps; }
        if self.cfg.is_none() { self.cfg = other.cfg; }
        if self.seed.is_none() { self.seed = other.seed; }
        if self.sampler.is_none() { self.sampler = other.sampler; }
    }
}

/// A file still being written should not be shown or indexed.
///
/// The generator creates the file and then streams it, so a directory walk that lands in that
/// window records a zero or partial length — and whatever reads it gets a truncated image,
/// which decodes to a stripe of the top of the picture. The stale length then sticks, because
/// mtime has second resolution and a file written within one second looks unchanged.
///
/// Length zero is decided without touching the file. Otherwise, only files touched in the last
/// few seconds are inspected — the rest are old enough that nothing can still be writing them,
/// and checking every entry would mean a seek per file on every folder event.
pub fn is_complete_image(path: &Path, size: u64, modified: Option<std::time::SystemTime>) -> bool {
    if size == 0 { return false; }

    const SETTLED_AFTER: std::time::Duration = std::time::Duration::from_secs(3);
    let recent = modified
        .and_then(|m| m.elapsed().ok())
        .map(|age| age < SETTLED_AFTER)
        .unwrap_or(false);
    if !recent { return true; }

    has_complete_trailer(path, size).unwrap_or(false)
}

/// Whether the file ends with its format's end-of-image marker.
fn has_complete_trailer(path: &Path, size: u64) -> Option<bool> {
    use std::io::{Seek, SeekFrom};

    let ext = path.extension()?.to_str()?.to_lowercase();
    let tail_len: u64 = match ext.as_str() {
        "png" => 12,  // length + "IEND" + CRC
        "jpg" | "jpeg" => 2,
        "webp" => 0,  // size is recorded in the RIFF header instead
        _ => return Some(true),
    };

    let mut file = File::open(path).ok()?;
    if ext == "webp" {
        // RIFF: "RIFF" + u32 payload length + "WEBP"; the file is complete at length + 8.
        let mut header = [0u8; 12];
        file.read_exact(&mut header).ok()?;
        if &header[0..4] != b"RIFF" { return Some(true); }
        let declared = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as u64;
        return Some(size >= declared + 8);
    }

    if size < tail_len { return Some(false); }
    file.seek(SeekFrom::End(-(tail_len as i64))).ok()?;
    let mut tail = vec![0u8; tail_len as usize];
    file.read_exact(&mut tail).ok()?;

    Some(match ext.as_str() {
        "png" => &tail[4..8] == b"IEND",
        _ => tail == [0xff, 0xd9],
    })
}

pub fn read_metadata<P: AsRef<Path>>(path: P) -> Result<ImageMetadata, String> {
    let path = path.as_ref();

    // The overwhelmingly common case: a PNG whose text sits in the first few chunks. Reading
    // just those avoids pulling megabytes of pixel data through for every indexed image.
    // A truncated or otherwise unwalkable file yields None and takes the whole-file path.
    if let Some(chunks) = stream_png_text_chunks(path) {
        return Ok(metadata_from_png_chunks(&chunks, || std::fs::read(path).unwrap_or_default()));
    }

    let mut file = File::open(path).map_err(|e| format!("Failed to open file: {}", e))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).map_err(|e| format!("Failed to read file: {}", e))?;

    if buf.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
        return Ok(read_png_metadata(&buf));
    }

    let mut raw_data = String::new();
    if buf.starts_with(&[0xff, 0xd8]) {
        if let Ok(data) = extract_jpeg(&buf) { raw_data = data; }
    } else if buf.starts_with(b"RIFF") && buf.len() > 12 && &buf[8..12] == b"WEBP" {
        if let Ok(data) = extract_webp(&buf) { raw_data = data; }
    }
    if raw_data.is_empty() { raw_data = brute_force_search(&buf); }
    if raw_data.is_empty() { return Ok(ImageMetadata::default()); }

    Ok(parse_universal(&raw_data))
}

/// Read a PNG's metadata, preferring the Image Saver text and falling back to the graph.
///
/// `parameters` is the A1111-style block an Image Saver node writes, and it is authoritative:
/// it records the values the sampler was actually handed, already resolved. The embedded
/// ComfyUI graph is the general path — every workflow has one, including the plain
/// `SaveImage` outputs that carry nothing else — but it can only report what was wired up,
/// so it is used to fill gaps rather than to override.
fn read_png_metadata(buf: &[u8]) -> ImageMetadata {
    metadata_from_png_chunks(&png_text_chunks(buf), || buf.to_vec())
}

/// Shared tail of both readers: interpret the chunks, and scavenge the raw bytes only when
/// there was nothing recognisable *and* the file has no graph — so a graph the setting told
/// us to ignore cannot sneak back in through the byte scan. `whole_file` is called only on
/// that last path, so the streaming reader never pays for it.
fn metadata_from_png_chunks(
    chunks: &HashMap<String, String>,
    whole_file: impl FnOnce() -> Vec<u8>,
) -> ImageMetadata {
    match metadata_from_chunks(chunks, graph_fallback_enabled()) {
        Some(meta) => meta,
        None if !chunks.contains_key("prompt") && !chunks.contains_key("workflow") => {
            let scavenged = brute_force_search(&whole_file());
            if scavenged.is_empty() { ImageMetadata::default() } else { parse_universal(&scavenged) }
        }
        None => ImageMetadata::default(),
    }
}

/// Reduce a PNG's text chunks to one metadata record. `None` when no chunk is usable.
fn metadata_from_chunks(chunks: &HashMap<String, String>, use_graph: bool) -> Option<ImageMetadata> {
    let text_of = |key: &str| chunks.get(key).map(|s| s.as_str()).filter(|s| !s.trim().is_empty());

    let sources: &[&str] = if use_graph { &["parameters", "prompt", "workflow"] } else { &["parameters"] };
    let primary_key = sources.iter().copied().find(|k| text_of(k).is_some())?;
    let mut meta = parse_universal(text_of(primary_key)?);

    if use_graph && meta.has_gaps() {
        for key in ["prompt", "workflow"] {
            if key == primary_key { continue; }
            let Some(graph) = text_of(key) else { continue };
            // `raw` is not copied over: the Raw view keeps showing the primary source.
            meta.fill_gaps_from(parse_comfyui_extended(graph));
            if !meta.has_gaps() { break; }
        }
    }
    Some(meta)
}

/// Every PNG text chunk (tEXt/zTXt/iTXt) of a file, keyed by its keyword.
///
/// `read_metadata` reduces these to one `ImageMetadata`. The compare view needs the chunks
/// themselves — the `prompt`/`workflow` graphs are the only record of what the pipeline
/// actually did, which is exactly what differs between two runs of "the same" prompt.
/// Non-PNG files yield an empty map.
pub fn read_text_chunks<P: AsRef<Path>>(path: P) -> Result<HashMap<String, String>, String> {
    if let Some(chunks) = stream_png_text_chunks(path.as_ref()) { return Ok(chunks); }

    let mut file = File::open(path.as_ref()).map_err(|e| format!("Failed to open file: {}", e))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).map_err(|e| format!("Failed to read file: {}", e))?;
    Ok(png_text_chunks(&buf))
}

/// Text chunks read straight off the file, without pulling the pixels in behind them.
///
/// PNG stores its text before `IDAT`, so the interesting few hundred KB sit at the front of a
/// file that is often several MB — these sources average 5.6MB. Walking the chunk headers and
/// seeking past everything else turns "read 5.6MB and copy it" into "read what we need".
/// `None` means the file is not a PNG or its structure did not survive the walk, in which case
/// the caller falls back to the whole-file path.
fn stream_png_text_chunks(path: &Path) -> Option<HashMap<String, String>> {
    use std::io::{BufReader, Seek, SeekFrom};

    /// A single text chunk larger than this is not metadata anyone wrote on purpose.
    const MAX_CHUNK: u32 = 64 * 1024 * 1024;

    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);

    let mut signature = [0u8; 8];
    reader.read_exact(&mut signature).ok()?;
    if signature != [137, 80, 78, 71, 13, 10, 26, 10] { return None; }

    let mut out = HashMap::new();
    loop {
        let mut header = [0u8; 8];
        if reader.read_exact(&mut header).is_err() { break; }
        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let kind = std::str::from_utf8(&header[4..8]).unwrap_or("");

        // Pixels start here; nothing past this point is text.
        if kind == "IDAT" || kind == "IEND" { break; }

        if ["tEXt", "iTXt", "zTXt"].contains(&kind) {
            if length > MAX_CHUNK { return None; }
            let mut data = vec![0u8; length as usize];
            reader.read_exact(&mut data).ok()?;
            if let Some(key) = data.split(|&b| b == 0).next() {
                let key = String::from_utf8_lossy(key).to_string();
                if let Some(text) = parse_png_chunk(kind, &data) {
                    out.entry(key).or_insert(text);
                }
            }
            reader.seek(SeekFrom::Current(4)).ok()?; // CRC
        } else {
            reader.seek(SeekFrom::Current(length as i64 + 4)).ok()?;
        }
    }
    Some(out)
}

/// Same, for a buffer already in hand. The first chunk of each keyword wins.
pub fn png_text_chunks(buf: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if !buf.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) { return out; }

    let png = match Png::from_bytes(buf.to_vec().into()) {
        Ok(png) => png,
        Err(_) => return out,
    };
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
    out
}

fn extract_jpeg(buf: &[u8]) -> Result<String, String> {
    let jpeg = Jpeg::from_bytes(buf.to_vec().into()).map_err(|e| e.to_string())?;
    Ok(jpeg.exif().map(|exif| extract_from_exif(exif.to_vec())).unwrap_or_default())
}

fn extract_webp(buf: &[u8]) -> Result<String, String> {
    let webp = WebP::from_bytes(buf.to_vec().into()).map_err(|e| e.to_string())?;
    Ok(webp.exif().map(|exif| extract_from_exif(exif.to_vec())).unwrap_or_default())
}

/// The text of a PNG text chunk (`tEXt`, `zTXt` or `iTXt`), or None for a malformed one.
///
/// Walked field by field. Splitting the whole chunk on NUL bytes, as this used to, misplaces the
/// text of a compressed `iTXt`: its flag byte (1) is not a separator, so every field after it
/// came out one position off and the decoder was handed the wrong bytes.
fn parse_png_chunk(kind: &str, data: &[u8]) -> Option<String> {
    let rest = &data[data.iter().position(|&b| b == 0)? + 1..];
    let text = match kind {
        "tEXt" => latin1_or_utf8(rest),
        "zTXt" => {
            let (&method, compressed) = rest.split_first()?;
            if method != 0 { return None; }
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

/// `tEXt`/`zTXt` text: Latin-1 by the PNG spec, but some writers put UTF-8 there. Valid UTF-8 is
/// read as such, anything else as the Latin-1 it then has to be.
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

type Nodes = serde_json::Map<String, serde_json::Value>;

/// A linked input is `["83", 0]` — the id of the node feeding it. Literal values are not links.
fn link_target(v: &serde_json::Value) -> Option<&str> {
    v.as_array()?.first()?.as_str()
}

/// Inputs whose value is prose the user wrote, as opposed to a filename, an enum or a number.
/// `text*` covers `text`, `text_g`/`text_l` (SDXL) and the `text1..text5` of concat nodes.
pub fn is_text_input(key: &str) -> bool {
    key.starts_with("text")
        || matches!(
            key,
            "string" | "prompt" | "nl_prompt" | "tags" | "populated_text"
                | "wildcard_text" | "original_prompt" | "trigger_prompt"
        )
}

/// Longest chain of prompt-mangling nodes worth following before giving up.
const MAX_GRAPH_DEPTH: usize = 16;

/// The prose reaching a conditioning input, following links back through whatever sits in
/// between — a CLIPTextEncode, then maybe a concat node, a rule-based modifier, a TIPO
/// enhancer. Enhancers do not record their output in the graph, so what comes back is the
/// text that went *into* the pipeline, which is the best the file has to offer.
fn resolve_text(nodes: &Nodes, node_id: &str, depth: usize, seen: &mut std::collections::HashSet<String>) -> Vec<String> {
    if depth >= MAX_GRAPH_DEPTH || !seen.insert(node_id.to_string()) { return Vec::new(); }
    let inputs = match nodes.get(node_id).and_then(|n| n.get("inputs")).and_then(|i| i.as_object()) {
        Some(i) => i,
        None => return Vec::new(),
    };

    let mut out = Vec::new();
    for (key, value) in inputs {
        if !is_text_input(key) { continue; }
        if let Some(text) = value.as_str() {
            if !text.trim().is_empty() { out.push(text.trim().to_string()); }
        } else if let Some(next) = link_target(value) {
            out.extend(resolve_text(nodes, next, depth + 1, seen));
        }
    }
    out
}

/// The node that actually sampled the image: it takes both a `positive` and a `negative`
/// conditioning link. Matching on that shape rather than on a class-name list means custom
/// samplers work too.
fn find_sampler<'a>(nodes: &'a Nodes) -> Option<(&'a String, &'a serde_json::Value)> {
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
    if candidates.is_empty() { return None; }
    // A graph can have several (hires-fix passes, refiners); prefer something named like a
    // sampler, then the lowest node id, so the choice is at least deterministic.
    candidates.sort_by_key(|(id, node)| {
        let is_sampler = node
            .get("class_type")
            .and_then(|c| c.as_str())
            .map(|c| c.to_lowercase().contains("sampler"))
            .unwrap_or(false);
        (!is_sampler, id.parse::<u64>().unwrap_or(u64::MAX), (*id).clone())
    });
    candidates.into_iter().next()
}

/// Read the prompts and sampler settings off the executed graph.
///
/// Roles come from the graph itself — which text node feeds the sampler's `positive` input
/// and which feeds its `negative` — rather than from node titles. Titles are unreliable:
/// they are localized (`CLIP 텍스트 인코딩 (프롬프트)` on a Korean install), often left at
/// the default for both encoders, and say nothing when the prompt arrives through a link.
fn parse_graph_roles(nodes: &Nodes, meta: &mut ImageMetadata) {
    let (_, sampler) = match find_sampler(nodes) {
        Some(found) => found,
        None => return,
    };
    let inputs = match sampler.get("inputs").and_then(|i| i.as_object()) {
        Some(i) => i,
        None => return,
    };

    for (role, key) in [("positive", "positive"), ("negative", "negative")] {
        let Some(source) = inputs.get(key).and_then(link_target) else { continue };
        let text = resolve_text(nodes, source, 0, &mut std::collections::HashSet::new()).join(", ");
        if text.is_empty() { continue; }
        if role == "positive" { meta.prompt.get_or_insert(text); } else { meta.negative_prompt.get_or_insert(text); }
    }

    // Sampler settings from the sampler itself, so a stray `steps` on some unrelated node
    // cannot win. Linked values fall through to the whole-graph sweep below.
    if meta.steps.is_none() { meta.steps = inputs.get("steps").and_then(|s| s.as_u64()).map(|s| s as u32); }
    if meta.seed.is_none() { meta.seed = inputs.get("seed").or_else(|| inputs.get("noise_seed")).and_then(|s| s.as_u64()); }
    if meta.cfg.is_none() { meta.cfg = inputs.get("cfg").and_then(|s| s.as_f64()).map(|s| s as f32); }
    if meta.sampler.is_none() { meta.sampler = inputs.get("sampler_name").and_then(|s| s.as_str()).map(|s| s.to_string()); }
}

fn parse_comfyui_extended(raw: &str) -> ImageMetadata {
    // `raw` keeps the original text — it is what the Inspector's "Raw" button copies, and
    // the user should get back exactly what the file holds, not our repaired version.
    let mut meta = ImageMetadata { raw: raw.to_string(), ..Default::default() };
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&sanitize_comfy_json(raw)) {
        let mut prompts = Vec::new();
        let mut negatives = Vec::new();

        if let Some(nodes) = v.as_object() {
            // Graph-derived roles win; the title-based sweep below only fills what is left.
            parse_graph_roles(nodes, &mut meta);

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
        // Only used when the graph walk found nothing — e.g. a sampler wired in a way we
        // cannot follow, or a graph with no sampler at all.
        if meta.prompt.is_none() && !prompts.is_empty() { meta.prompt = Some(prompts.join(", ")); }
        if meta.negative_prompt.is_none() && !negatives.is_empty() { meta.negative_prompt = Some(negatives.join(", ")); }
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

/// Pull the enhancer's output back out of the A1111 parameter line.
///
/// The line is otherwise a comma-separated run of `Key: value` pairs. A workflow that wants
/// to record the prompt its enhancer produced has nowhere structured to put it, so it goes in
/// as a bare run between two pairs — specifically between `Size:` and `Model:`, which is where
/// the saver node places it. Both anchors are required: without them there is no way to tell
/// injected prose from a parameter value, and guessing would corrupt either one.
///
/// Returns the run and the parameter line with it removed, so the key/value parse below is
/// not confused by prose that happens to contain a colon.
fn split_enhanced_prompt(params_line: &str) -> (Option<String>, String) {
    let none = || (None, params_line.to_string());

    let Some(size_at) = params_line.find("Size:") else { return none() };
    let Some(value_end) = params_line[size_at..].find(',') else { return none() };
    let start = size_at + value_end + 1;

    // Nothing was injected when `Model:` follows the size directly — there is no second comma.
    let Some(model_at) = params_line[start..].find(", Model:") else { return none() };
    let end = start + model_at;

    let text = params_line[start..end].trim().trim_end_matches(',').trim();
    if text.is_empty() { return none(); }

    let mut without = params_line[..start].to_string();
    without.push_str(&params_line[end..]);
    (Some(text.to_string()), without)
}

fn parse_params_into(params_line: &str, meta: &mut ImageMetadata) {
    let (enhanced, params_line) = split_enhanced_prompt(params_line);
    if enhanced.is_some() { meta.enhanced_prompt = enhanced; }
    let params_line = params_line.as_str();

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

#[cfg(not(feed_standalone))]
use crate::db::DbState;

/// The metadata of the image on screen, asked for on every step through a folder.
///
/// On a blocking thread rather than the main one: it waits on the database, which the indexer
/// keeps busy, and a miss reads the file — through the network for a NAS folder, whose helper
/// blocks on a runtime of its own and so cannot run inside an async task either.
#[cfg(not(feed_standalone))]
#[tauri::command]
pub async fn get_metadata(app_handle: tauri::AppHandle, path: String) -> Result<ImageMetadata, String> {
    use tauri::Manager;
    tauri::async_runtime::spawn_blocking(move || metadata_for(&app_handle.state::<DbState>(), path))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(not(feed_standalone))]
fn metadata_for(db_state: &DbState, path: String) -> Result<ImageMetadata, String> {
    // 1. DB 캐시 확인 (최우선)
    {
        let state = db_state.0.lock().unwrap();
        if let Some(db) = state.as_ref() {
            if let Ok(Some(meta)) = db.get_metadata(&path) {
                return Ok(meta);
            }
        }
    }
    
    // 2. 캐시 없으면 디스크에서 직접 읽기 (NAS 폴더면 서버가 읽어 줌)
    let meta = match crate::nas_assist::metadata_blocking(std::slice::from_ref(&path)) {
        Some(Ok(mut metas)) => metas.pop().flatten().unwrap_or_default(),
        _ => read_metadata(&path)?,
    };
    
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

    fn deflate(bytes: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(bytes).unwrap();
        enc.finish().unwrap()
    }

    fn itxt(keyword: &str, text: &str, compressed: bool, language: &str, translated: &str) -> Vec<u8> {
        let mut data = keyword.as_bytes().to_vec();
        data.extend_from_slice(&[0, compressed as u8, 0]);
        data.extend_from_slice(language.as_bytes());
        data.push(0);
        data.extend_from_slice(translated.as_bytes());
        data.push(0);
        if compressed { data.extend(deflate(text.as_bytes())); } else { data.extend_from_slice(text.as_bytes()); }
        data
    }

    /// Compressed iTXt used to be decoded from the wrong offset and came back as nothing.
    #[test]
    fn every_itxt_form_is_read() {
        let text = "1girl, 별빛, smile\nNegative prompt: bad hands";
        for (compressed, language, translated) in [(false, "", ""), (true, "", ""), (true, "ko", "매개변수"), (false, "en", "")] {
            let chunk = itxt("parameters", text, compressed, language, translated);
            assert_eq!(parse_png_chunk("iTXt", &chunk).as_deref(), Some(text), "compressed={compressed} lang={language:?}");
        }
    }

    #[test]
    fn ztxt_and_text_are_read_as_latin1_unless_they_hold_utf8() {
        let mut z = b"parameters\0\0".to_vec();
        z.extend(deflate(b"caf\xe9"));
        assert_eq!(parse_png_chunk("zTXt", &z).as_deref(), Some("café"));
        assert_eq!(parse_png_chunk("tEXt", "prompt\0{\"a\": \"별\"}".as_bytes()).as_deref(), Some("{\"a\": \"별\"}"));
        assert_eq!(parse_png_chunk("tEXt", b"prompt\0caf\xe9").as_deref(), Some("café"));
        assert_eq!(parse_png_chunk("tEXt", b"no separator"), None);
    }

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

    /// The shape that broke the title heuristic: a localized install where both encoders
    /// carry the same default title, and the positive text arrives through a link.
    #[test]
    fn roles_come_from_the_sampler_wiring_not_node_titles() {
        let raw = r#"{
            "4": {"class_type": "CheckpointLoaderSimple", "inputs": {"ckpt_name": "anima.safetensors"}},
            "6": {"class_type": "CLIPTextEncode", "inputs": {"text": ["83", 0], "clip": ["4", 1]},
                  "_meta": {"title": "CLIP 텍스트 인코딩 (프롬프트)"}},
            "7": {"class_type": "CLIPTextEncode", "inputs": {"text": "worst quality, lowres", "clip": ["4", 1]},
                  "_meta": {"title": "CLIP 텍스트 인코딩 (프롬프트)"}},
            "83": {"class_type": "Text Concatenate", "inputs": {"text1": "1girl, halo", "text2": "blue eyes"}},
            "11": {"class_type": "KSampler", "inputs": {
                "positive": ["6", 0], "negative": ["7", 0],
                "steps": 30, "cfg": 4.5, "seed": 12345, "sampler_name": "er_sde"}}
        }"#;

        let meta = parse_universal(raw);
        assert_eq!(meta.prompt.as_deref(), Some("1girl, halo, blue eyes"));
        assert_eq!(meta.negative_prompt.as_deref(), Some("worst quality, lowres"));
        assert_eq!(meta.steps, Some(30));
        assert_eq!(meta.sampler.as_deref(), Some("er_sde"));
    }

    #[test]
    fn follows_a_prompt_through_an_enhancer_chain() {
        // TIPO rewrites the prompt at run time and stores nothing, so the tags feeding it
        // are the most faithful record the file keeps.
        let raw = r#"{
            "89": {"class_type": "TIPO", "inputs": {"tags": ["81", 0], "nl_prompt": "", "ban_tags": "censored"}},
            "81": {"class_type": "Text Prompt", "inputs": {"text": "1girl, halo, beach"}},
            "6": {"class_type": "CLIPTextEncode", "inputs": {"text": ["89", 0]}},
            "7": {"class_type": "CLIPTextEncode", "inputs": {"text": "lowres"}},
            "11": {"class_type": "SpectrumKSampler", "inputs": {"positive": ["6", 0], "negative": ["7", 0], "steps": 20}}
        }"#;

        let meta = parse_universal(raw);
        assert_eq!(meta.prompt.as_deref(), Some("1girl, halo, beach"));
        assert_eq!(meta.negative_prompt.as_deref(), Some("lowres"));
    }

    #[test]
    fn survives_a_cycle_in_the_graph() {
        let raw = r#"{
            "1": {"class_type": "A", "inputs": {"text": ["2", 0]}},
            "2": {"class_type": "B", "inputs": {"text": ["1", 0], "text2": "1girl"}},
            "3": {"class_type": "CLIPTextEncode", "inputs": {"text": "lowres"}},
            "9": {"class_type": "KSampler", "inputs": {"positive": ["1", 0], "negative": ["3", 0]}}
        }"#;
        let meta = parse_universal(raw);
        assert_eq!(meta.prompt.as_deref(), Some("1girl"));
    }

    #[test]
    fn falls_back_to_titles_when_there_is_no_sampler() {
        let raw = r#"{
            "6": {"class_type": "CLIPTextEncode", "inputs": {"text": "1girl, halo"}, "_meta": {"title": "positive"}},
            "7": {"class_type": "CLIPTextEncode", "inputs": {"text": "lowres"}, "_meta": {"title": "negative prompt"}}
        }"#;
        let meta = parse_universal(raw);
        assert_eq!(meta.prompt.as_deref(), Some("1girl, halo"));
        assert_eq!(meta.negative_prompt.as_deref(), Some("lowres"));
    }

    fn chunks(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    const GRAPH: &str = r#"{
        "4": {"class_type": "CheckpointLoaderSimple", "inputs": {"ckpt_name": "graph-model.safetensors"}},
        "6": {"class_type": "CLIPTextEncode", "inputs": {"text": "graph positive"}},
        "7": {"class_type": "CLIPTextEncode", "inputs": {"text": "graph negative"}},
        "11": {"class_type": "KSampler", "inputs": {
            "positive": ["6", 0], "negative": ["7", 0], "steps": 12, "cfg": 7.0, "seed": 99, "sampler_name": "euler"}}
    }"#;

    #[test]
    fn the_image_saver_block_wins_over_the_graph() {
        let saver = "saver positive\nNegative prompt: saver negative\nSteps: 30, Sampler: er_sde, CFG scale: 4.5, Seed: 7, Model: saver-model";
        let meta = metadata_from_chunks(&chunks(&[("parameters", saver), ("prompt", GRAPH)]), true).unwrap();

        assert_eq!(meta.prompt.as_deref(), Some("saver positive"));
        assert_eq!(meta.negative_prompt.as_deref(), Some("saver negative"));
        assert_eq!(meta.model.as_deref(), Some("saver-model"));
        assert_eq!(meta.seed, Some(7));
        assert!(meta.raw.starts_with("saver positive"), "Raw shows the primary source");
    }

    #[test]
    fn the_graph_fills_only_what_the_image_saver_block_left_empty() {
        // An Image Saver block wired without a model or a negative prompt.
        let partial = "saver positive\nSteps: 30, Seed: 7";
        let meta = metadata_from_chunks(&chunks(&[("parameters", partial), ("prompt", GRAPH)]), true).unwrap();

        assert_eq!(meta.prompt.as_deref(), Some("saver positive"), "kept");
        assert_eq!(meta.steps, Some(30), "kept");
        assert_eq!(meta.seed, Some(7), "kept");
        assert_eq!(meta.model.as_deref(), Some("graph-model.safetensors"), "filled from the graph");
        assert_eq!(meta.negative_prompt.as_deref(), Some("graph negative"), "filled from the graph");
        assert_eq!(meta.cfg, Some(7.0), "filled from the graph");
    }

    #[test]
    fn the_graph_carries_a_plain_save_image_on_its_own() {
        let meta = metadata_from_chunks(&chunks(&[("prompt", GRAPH)]), true).unwrap();
        assert_eq!(meta.prompt.as_deref(), Some("graph positive"));
        assert_eq!(meta.model.as_deref(), Some("graph-model.safetensors"));
    }

    #[test]
    fn disabling_the_fallback_restricts_reading_to_the_image_saver_block() {
        let partial = "saver positive\nSteps: 30, Seed: 7";

        let meta = metadata_from_chunks(&chunks(&[("parameters", partial), ("prompt", GRAPH)]), false).unwrap();
        assert_eq!(meta.prompt.as_deref(), Some("saver positive"));
        assert_eq!(meta.model, None, "the graph is not consulted");
        assert_eq!(meta.negative_prompt, None);

        // With no Image Saver block there is nothing left to read.
        assert!(metadata_from_chunks(&chunks(&[("prompt", GRAPH)]), false).is_none());
    }

    #[test]
    fn captures_an_enhancer_output_injected_after_the_size() {
        // The shape a workflow produces when it records what its enhancer handed the sampler:
        // a bare run wedged between `Size:` and the next parameter.
        let raw = "han juri, 1girl, lollipop\n\
                   Negative prompt: negative\n\
                   Steps: 30, Sampler: er_sde, CFG scale: 4.5, Seed: 29, Size: 896x1152, \
                   1girl, \nhan juri, \n\nblue nails, bra, looking at viewer,\n\n\
                   The character is a stylized anime figure with long, dark hair., \
                   Model: anima, Hashes: {\"LORA:x\":\"AB\"}, Version: ComfyUI";

        let meta = parse_universal(raw);
        // The user's own input is left exactly as it was.
        assert_eq!(meta.prompt.as_deref(), Some("han juri, 1girl, lollipop"));
        let enhanced = meta.enhanced_prompt.expect("enhancer output");
        assert!(enhanced.starts_with("1girl,"), "{enhanced}");
        assert!(enhanced.ends_with("dark hair."), "trailing comma trimmed: {enhanced}");
        assert!(enhanced.contains("blue nails"));
        // Removing the run must not disturb the parameters around it.
        assert_eq!(meta.model.as_deref(), Some("anima"));
        assert_eq!(meta.steps, Some(30));
        assert_eq!(meta.cfg, Some(4.5));
        assert_eq!(meta.seed, Some(29));
        assert_eq!(meta.sampler.as_deref(), Some("er_sde"));
    }

    #[test]
    fn an_ordinary_parameter_line_has_no_enhancer_output() {
        let raw = "1girl, halo\nNegative prompt: worst\nSteps: 30, Size: 896x1152, Model: anima, Version: ComfyUI";
        let meta = parse_universal(raw);
        assert_eq!(meta.enhanced_prompt, None);
        assert_eq!(meta.model.as_deref(), Some("anima"));
    }

    #[test]
    fn both_anchors_are_required() {
        // Without `Model:` closing the run there is nothing to separate injected prose from a
        // parameter value, so nothing is claimed rather than guessed at.
        let no_model = "1girl\nSteps: 30, Size: 896x1152, 1girl, blue nails, looking at viewer";
        assert_eq!(parse_universal(no_model).enhanced_prompt, None);

        let no_size = "1girl\nSteps: 30, 1girl, blue nails, Model: anima";
        assert_eq!(parse_universal(no_size).enhanced_prompt, None);
    }

    #[test]
    fn prose_containing_a_capitalised_word_is_not_mistaken_for_a_parameter() {
        // "She wears" must not read as a key, and the run must survive to `Model:`.
        let raw = "1girl\nSteps: 30, Size: 896x1152, 1girl, \n\nShe wears a purple hood. Her expression is confident., Model: anima";
        let meta = parse_universal(raw);
        let enhanced = meta.enhanced_prompt.expect("enhancer output");
        assert!(enhanced.contains("She wears a purple hood."), "{enhanced}");
        assert!(enhanced.contains("Her expression is confident."), "{enhanced}");
        assert_eq!(meta.model.as_deref(), Some("anima"));
    }

    /// Build a minimal PNG carrying `chunks` before a dummy IDAT, so the streaming walk can be
    /// exercised without a fixture file.
    fn png_with_text(chunks: &[(&str, &str)]) -> Vec<u8> {
        fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
            let mut out = (data.len() as u32).to_be_bytes().to_vec();
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            out.extend_from_slice(&[0, 0, 0, 0]); // CRC, never verified on read
            out
        }
        let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
        png.extend(chunk(b"IHDR", &[0; 13]));
        for (key, text) in chunks {
            let mut data = key.as_bytes().to_vec();
            data.push(0);
            data.extend_from_slice(text.as_bytes());
            png.extend(chunk(b"tEXt", &data));
        }
        // Pixel data the reader must never pull in: big enough that reading it would show.
        png.extend(chunk(b"IDAT", &vec![7u8; 2 * 1024 * 1024]));
        png.extend(chunk(b"IEND", &[]));
        png
    }

    #[test]
    fn streams_text_chunks_without_reading_the_pixels() {
        let dir = std::env::temp_dir().join("comfyview_metadata_tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("streamed.png");
        std::fs::write(&path, png_with_text(&[
            ("parameters", "1girl, halo\nNegative prompt: worst\nSteps: 30, Model: anima"),
            ("prompt", r#"{"1":{"class_type":"KSampler","inputs":{"steps":12}}}"#),
        ])).unwrap();

        let chunks = stream_png_text_chunks(&path).expect("walkable PNG");
        assert_eq!(chunks.len(), 2, "both text chunks, and nothing from IDAT");
        assert!(chunks["parameters"].starts_with("1girl, halo"));

        let meta = read_metadata(&path).unwrap();
        assert_eq!(meta.prompt.as_deref(), Some("1girl, halo"));
        assert_eq!(meta.model.as_deref(), Some("anima"));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_truncated_png_falls_back_instead_of_guessing() {
        let dir = std::env::temp_dir().join("comfyview_metadata_tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("truncated.png");
        let full = png_with_text(&[("parameters", "1girl\nSteps: 30")]);
        // Cut inside the tEXt chunk's data: signature 8 + IHDR 25 + chunk header 8 = 41.
        std::fs::write(&path, &full[..50]).unwrap();

        assert!(stream_png_text_chunks(&path).is_none(), "an unwalkable file yields nothing");
        // read_metadata still answers, via the whole-file path.
        let _ = read_metadata(&path).unwrap();
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_non_png_is_not_claimed_by_the_streaming_reader() {
        let dir = std::env::temp_dir().join("comfyview_metadata_tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("not.png");
        std::fs::write(&path, b"\xff\xd8not a png at all").unwrap();
        assert!(stream_png_text_chunks(&path).is_none());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_half_written_file_is_not_treated_as_an_image() {
        let dir = std::env::temp_dir().join("comfyview_metadata_tests");
        std::fs::create_dir_all(&dir).unwrap();
        let full = png_with_text(&[("parameters", "1girl
Steps: 30")]);

        // Freshly created and still empty — the state a directory walk catches most often.
        let empty = dir.join("empty.png");
        std::fs::write(&empty, b"").unwrap();
        assert!(!is_complete_image(&empty, 0, Some(std::time::SystemTime::now())));

        // Written up to the middle of the pixel data: header present, no IEND yet.
        let partial = dir.join("partial.png");
        std::fs::write(&partial, &full[..full.len() / 2]).unwrap();
        let len = std::fs::metadata(&partial).unwrap().len();
        assert!(!is_complete_image(&partial, len, Some(std::time::SystemTime::now())));

        // The same file once the writer finishes.
        std::fs::write(&partial, &full).unwrap();
        let len = std::fs::metadata(&partial).unwrap().len();
        assert!(is_complete_image(&partial, len, Some(std::time::SystemTime::now())));

        std::fs::remove_file(&empty).ok();
        std::fs::remove_file(&partial).ok();
    }

    #[test]
    fn an_older_file_is_taken_on_trust_without_a_read() {
        // Anything past the settling window cannot still be being written, so the trailer is
        // not inspected — this is what keeps a folder event from seeking once per file.
        let missing = std::path::Path::new("C:/nonexistent/never-created.png");
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        assert!(is_complete_image(missing, 1024, Some(long_ago)));
        // …but a zero-length one is rejected on the length alone, whatever its age.
        assert!(!is_complete_image(missing, 0, Some(long_ago)));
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
