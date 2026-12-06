//! Image metadata parsing (PNG chunks, WebP/JPEG EXIF, ComfyUI JSON graphs, A1111 text).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use exif::{In, Reader as ExifReader, Tag, Value};
use flate2::read::ZlibDecoder;
use img_parts::jpeg::Jpeg;
use img_parts::ImageEXIF;

pub use crate::types::ImageMetadata;

/// Full extracted metadata record including pixel dimensions, batch key, and normalized tags.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExtractedImageMeta {
    pub metadata: ImageMetadata,
    pub width: u32,
    pub height: u32,
    pub batch_key: u32,
    pub tags: Vec<String>,
}

/// Whether the embedded ComfyUI graph may be read as a metadata source at all.
static GRAPH_FALLBACK: AtomicBool = AtomicBool::new(true);

pub fn set_graph_metadata_fallback(enabled: bool) {
    GRAPH_FALLBACK.store(enabled, Ordering::Relaxed);
}

pub fn graph_fallback_enabled() -> bool {
    GRAPH_FALLBACK.load(Ordering::Relaxed)
}

/// Compute the deterministic prompt batch key (`0` when absent/empty), aligned with
/// [`crate::db::prompt_key`].
pub fn batch_key(prompt: Option<&str>) -> u32 {
    prompt.map_or(0, crate::db::prompt_key)
}

/// Normalize prompt tags into deduplicated lowercase tokens, aligned with
/// `crate::db::DB`'s `image_tags` normalization.
pub fn normalize_prompt_tags(prompt: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in crate::paths::split_prompt_tags(prompt) {
        let tag = raw.trim().to_lowercase();
        if !tag.is_empty() && seen.insert(tag.clone()) {
            out.push(tag);
        }
    }
    out
}

/// Fast header-only image dimensions (`(0, 0)` on failure).
pub fn extract_dimensions<P: AsRef<Path>>(path: P) -> (u32, u32) {
    image::image_dimensions(path).unwrap_or((0, 0))
}

/// A file still being written should not be shown or indexed.
pub fn is_complete_image(path: &Path, size: u64, modified: Option<std::time::SystemTime>) -> bool {
    if size == 0 {
        return false;
    }

    const SETTLED_AFTER: std::time::Duration = std::time::Duration::from_secs(3);
    let recent = modified
        .and_then(|m| m.elapsed().ok())
        .map(|age| age < SETTLED_AFTER)
        .unwrap_or(false);
    if !recent {
        return true;
    }

    has_complete_trailer(path, size).unwrap_or(false)
}

/// Whether the file ends with its format's end-of-image marker.
fn has_complete_trailer(path: &Path, size: u64) -> Option<bool> {
    let ext = path.extension()?.to_str()?.to_lowercase();
    let tail_len: u64 = match ext.as_str() {
        "png" => 12, // length + "IEND" + CRC
        "jpg" | "jpeg" => 2,
        "webp" => 0, // size is recorded in the RIFF header instead
        _ => return Some(true),
    };

    let mut file = File::open(path).ok()?;
    if ext == "webp" {
        let mut header = [0u8; 12];
        file.read_exact(&mut header).ok()?;
        if &header[0..4] != b"RIFF" {
            return Some(true);
        }
        let declared = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as u64;
        return Some(size >= declared + 8);
    }

    if size < tail_len {
        return Some(false);
    }
    file.seek(SeekFrom::End(-(tail_len as i64))).ok()?;
    let mut tail = vec![0u8; tail_len as usize];
    file.read_exact(&mut tail).ok()?;

    Some(match ext.as_str() {
        "png" => &tail[4..8] == b"IEND",
        _ => tail == [0xff, 0xd9],
    })
}

pub fn read_metadata<P: AsRef<Path>>(path: P) -> Result<ImageMetadata, String> {
    extract_metadata_inner(path.as_ref(), false).map(|e| e.metadata)
}

/// Strictly verify container integrity (PNG chunk CRCs & `IEND`, JPEG framing & `EOI`,
/// WebP RIFF bounds & chunks) before returning extracted metadata. Never falls back to
/// `brute_force_search` and returns `Err` for empty, truncated, corrupt, or unsupported files.
pub fn read_metadata_verified(path: &Path) -> Result<ImageMetadata, String> {
    let mut file = File::open(path).map_err(|e| format!("Failed to open file: {}", e))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("Failed to stat file: {}", e))?
        .len();
    if file_len == 0 {
        return Err("Empty image file".to_string());
    }

    let mut head = [0u8; 12];
    let head_read = {
        let mut total = 0usize;
        while total < head.len() {
            match file.read(&mut head[total..]) {
                Ok(0) => break,
                Ok(n) => total += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("Failed to read file header: {}", e)),
            }
        }
        total
    };

    if head_read >= 8 && head[..8] == [137, 80, 78, 71, 13, 10, 26, 10] {
        file.seek(SeekFrom::Start(8))
            .map_err(|e| format!("Failed to seek PNG: {}", e))?;
        return read_png_verified(file, file_len);
    }

    if head_read >= 2 && head[0] == 0xff && head[1] == 0xd8 {
        file.seek(SeekFrom::Start(0))
            .map_err(|e| format!("Failed to rewind JPEG: {}", e))?;
        let mut buf = Vec::with_capacity(file_len as usize);
        file.read_to_end(&mut buf)
            .map_err(|e| format!("Failed to read JPEG: {}", e))?;
        return read_jpeg_verified(&buf);
    }

    if head_read >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        file.seek(SeekFrom::Start(0))
            .map_err(|e| format!("Failed to rewind WebP: {}", e))?;
        let mut buf = Vec::with_capacity(file_len as usize);
        file.read_to_end(&mut buf)
            .map_err(|e| format!("Failed to read WebP: {}", e))?;
        return read_webp_verified(&buf);
    }

    Err("Unsupported or unrecognized image format".to_string())
}

fn read_png_verified(file: File, file_len: u64) -> Result<ImageMetadata, String> {
    const MAX_TEXT_CHUNK: u32 = 64 * 1024 * 1024;
    let mut reader = BufReader::new(file);
    let mut pos: u64 = 8;
    let mut chunks: HashMap<String, String> = HashMap::new();
    let mut saw_ihdr = false;
    let mut saw_iend = false;
    let mut scratch = [0u8; 64 * 1024];

    while pos < file_len {
        let mut header = [0u8; 8];
        reader
            .read_exact(&mut header)
            .map_err(|e| format!("Truncated PNG chunk header: {}", e))?;
        pos += 8;

        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let kind = [header[4], header[5], header[6], header[7]];
        if !kind.iter().all(|b| b.is_ascii_alphabetic()) {
            return Err("Invalid PNG chunk type".to_string());
        }

        let needed = u64::from(length) + 4;
        let Some(next_pos) = pos.checked_add(needed) else {
            return Err("PNG chunk length overflow".to_string());
        };
        if next_pos > file_len {
            return Err(format!(
                "Truncated or implausible PNG {} chunk (length {})",
                String::from_utf8_lossy(&kind),
                length
            ));
        }

        if &kind == b"IHDR" {
            if length != 13 {
                return Err(format!("Invalid PNG IHDR length: {}", length));
            }
            saw_ihdr = true;
        } else if !saw_ihdr {
            return Err("PNG missing leading IHDR chunk".to_string());
        }

        if &kind == b"IEND" && length != 0 {
            return Err(format!("Invalid PNG IEND length: {}", length));
        }

        let mut crc = flate2::Crc::new();
        crc.update(&kind);

        if matches!(&kind, b"tEXt" | b"iTXt" | b"zTXt") {
            if length > MAX_TEXT_CHUNK {
                return Err("PNG text chunk exceeds size limit".to_string());
            }
            let mut data = vec![0u8; length as usize];
            reader
                .read_exact(&mut data)
                .map_err(|e| format!("Truncated PNG text chunk: {}", e))?;
            crc.update(&data);
            if let Some(key) = data.split(|&b| b == 0).next() {
                let key = String::from_utf8_lossy(key).to_string();
                let kind_str = std::str::from_utf8(&kind).unwrap_or("");
                if let Some(text) = parse_png_chunk(kind_str, &data) {
                    chunks.entry(key).or_insert(text);
                }
            }
        } else {
            let mut remaining = length as usize;
            while remaining > 0 {
                let to_read = remaining.min(scratch.len());
                reader
                    .read_exact(&mut scratch[..to_read])
                    .map_err(|e| format!("Truncated PNG chunk payload: {}", e))?;
                crc.update(&scratch[..to_read]);
                remaining -= to_read;
            }
        }

        let mut crc_bytes = [0u8; 4];
        reader
            .read_exact(&mut crc_bytes)
            .map_err(|e| format!("Truncated PNG chunk CRC: {}", e))?;
        let expected_crc = u32::from_be_bytes(crc_bytes);
        let actual_crc = crc.sum();
        if actual_crc != expected_crc {
            return Err(format!(
                "Corrupt PNG chunk CRC in {}: expected {:#010x}, got {:#010x}",
                String::from_utf8_lossy(&kind),
                expected_crc,
                actual_crc
            ));
        }

        pos = next_pos;
        if &kind == b"IEND" {
            saw_iend = true;
            break;
        }
    }

    if !saw_ihdr {
        return Err("Corrupt PNG: missing IHDR chunk".to_string());
    }
    if !saw_iend {
        return Err("Truncated PNG: missing IEND chunk".to_string());
    }

    Ok(metadata_from_chunks(&chunks, graph_fallback_enabled()).unwrap_or_default())
}

pub(crate) fn verify_jpeg_container(buf: &[u8]) -> Result<(), String> {
    if buf.len() < 4 || buf[0] != 0xff || buf[1] != 0xd8 {
        return Err("Invalid JPEG signature".to_string());
    }

    let mut i = 2usize;
    let mut saw_sos = false;
    let mut saw_eoi = false;

    while i < buf.len() {
        if buf[i] != 0xff {
            return Err("Corrupt JPEG marker framing".to_string());
        }
        while i < buf.len() && buf[i] == 0xff {
            i += 1;
        }
        if i >= buf.len() {
            return Err("Truncated JPEG marker".to_string());
        }
        let marker = buf[i];
        i += 1;

        if marker == 0x00 {
            return Err("Invalid stuffed 0xFF00 outside JPEG scan data".to_string());
        }
        if marker == 0xd9 {
            saw_eoi = true;
            break;
        }
        if marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            continue;
        }

        if i + 2 > buf.len() {
            return Err("Truncated JPEG segment length".to_string());
        }
        let seg_len = u16::from_be_bytes([buf[i], buf[i + 1]]) as usize;
        if seg_len < 2 {
            return Err("Invalid JPEG segment length".to_string());
        }
        let Some(seg_end) = i.checked_add(seg_len) else {
            return Err("JPEG segment length overflow".to_string());
        };
        if seg_end > buf.len() {
            return Err("Truncated JPEG segment".to_string());
        }
        i = seg_end;

        if marker == 0xda {
            saw_sos = true;
            // Scan entropy-coded data until a real marker (not 0x00 stuffing or RST0..RST7).
            loop {
                let Some(rel_ff) = buf[i..].iter().position(|&b| b == 0xff) else {
                    return Err("Truncated JPEG scan data (missing EOI)".to_string());
                };
                i += rel_ff;
                while i < buf.len() && buf[i] == 0xff {
                    i += 1;
                }
                if i >= buf.len() {
                    return Err("Truncated JPEG at trailing 0xFF (missing EOI)".to_string());
                }
                let next_marker = buf[i];
                if next_marker == 0x00 || (0xd0..=0xd7).contains(&next_marker) {
                    i += 1;
                    continue;
                }
                // Rewind one byte onto the preceding 0xFF for the outer marker loop.
                i -= 1;
                break;
            }
        }
    }

    if !saw_sos || !saw_eoi {
        return Err("Incomplete JPEG container (missing SOS or EOI)".to_string());
    }

    Ok(())
}

fn read_jpeg_verified(buf: &[u8]) -> Result<ImageMetadata, String> {
    verify_jpeg_container(buf)?;
    let chunks = extract_jpeg_chunks(buf);
    Ok(metadata_from_chunks(&chunks, graph_fallback_enabled()).unwrap_or_default())
}

pub(crate) fn verify_webp_container(buf: &[u8]) -> Result<usize, String> {
    if buf.len() < 12 || &buf[0..4] != b"RIFF" || &buf[8..12] != b"WEBP" {
        return Err("Invalid WebP RIFF header".to_string());
    }
    let riff_size = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
    if riff_size < 4 {
        return Err("Invalid WebP RIFF size".to_string());
    }
    let Some(riff_end) = riff_size.checked_add(8) else {
        return Err("WebP RIFF size overflow".to_string());
    };
    if riff_end > buf.len() {
        return Err("Truncated WebP RIFF container".to_string());
    }

    let mut at = 12usize;
    let mut saw_image_chunk = false;
    while at < riff_end {
        if at + 8 > riff_end {
            return Err("Truncated WebP chunk header".to_string());
        }
        let fourcc = &buf[at..at + 4];
        let chunk_size =
            u32::from_le_bytes([buf[at + 4], buf[at + 5], buf[at + 6], buf[at + 7]]) as usize;
        let data_start = at + 8;
        let Some(data_end) = data_start.checked_add(chunk_size) else {
            return Err("WebP chunk size overflow".to_string());
        };
        if data_end > riff_end {
            return Err("Truncated WebP chunk payload".to_string());
        }

        if !matches!(
            fourcc,
            b"VP8 " | b"VP8L" | b"VP8X" | b"EXIF" | b"XMP " | b"ICCP" | b"ALPH" | b"ANIM" | b"ANMF"
        ) {
            return Err(format!(
                "Unsupported or corrupt WebP chunk FourCC: {:?}",
                String::from_utf8_lossy(fourcc)
            ));
        }

        match fourcc {
            b"VP8X" => {
                if chunk_size != 10 {
                    return Err("Invalid WebP VP8X chunk size".to_string());
                }
                saw_image_chunk = true;
            }
            b"VP8L" => {
                if chunk_size < 5 || buf[data_start] != 0x2f {
                    return Err("Invalid WebP VP8L bitstream header".to_string());
                }
                saw_image_chunk = true;
            }
            b"VP8 " => {
                if chunk_size < 3 {
                    return Err("Invalid WebP VP8 bitstream header".to_string());
                }
                saw_image_chunk = true;
            }
            _ => {}
        }

        let padded_end = data_end.saturating_add(chunk_size & 1);
        at = if padded_end <= riff_end {
            padded_end
        } else {
            data_end
        };
    }

    if !saw_image_chunk {
        return Err("Corrupt WebP: no VP8/VP8L/VP8X chunk".to_string());
    }

    Ok(riff_end)
}

pub(crate) fn validate_image_container_bytes(bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("Empty image file".to_string());
    }
    if bytes.starts_with(&[0xff, 0xd8]) {
        return verify_jpeg_container(bytes);
    }
    if bytes.starts_with(b"RIFF") {
        return verify_webp_container(bytes).map(|_| ());
    }
    Ok(())
}

fn read_webp_verified(buf: &[u8]) -> Result<ImageMetadata, String> {
    let riff_end = verify_webp_container(buf)?;
    let chunks = extract_webp_chunks(&buf[..riff_end]);
    Ok(metadata_from_chunks(&chunks, graph_fallback_enabled()).unwrap_or_default())
}

pub fn extract_metadata<P: AsRef<Path>>(path: P) -> Result<ExtractedImageMeta, String> {
    extract_metadata_inner(path.as_ref(), true)
}

fn build_extracted(meta: ImageMetadata, width: u32, height: u32) -> ExtractedImageMeta {
    let b_key = batch_key(meta.prompt.as_deref());
    let tags = meta
        .prompt
        .as_deref()
        .map(normalize_prompt_tags)
        .unwrap_or_default();
    ExtractedImageMeta {
        metadata: meta,
        width,
        height,
        batch_key: b_key,
        tags,
    }
}

fn extract_metadata_inner(path: &Path, want_dims: bool) -> Result<ExtractedImageMeta, String> {
    if let Some((chunks, (w, h))) = stream_png_text_and_dims(path) {
        let meta = metadata_from_png_chunks(&chunks, || std::fs::read(path).unwrap_or_default());
        return Ok(build_extracted(meta, w, h));
    }

    let mut file = File::open(path).map_err(|e| format!("Failed to open file: {}", e))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)
        .map_err(|e| format!("Failed to read file: {}", e))?;

    let (w, h) = if want_dims {
        image::ImageReader::new(Cursor::new(&buf))
            .with_guessed_format()
            .ok()
            .and_then(|r| r.into_dimensions().ok())
            .unwrap_or_else(|| extract_dimensions(path))
    } else {
        (0, 0)
    };

    if buf.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
        let meta = read_png_metadata(&buf);
        let (pw, ph) = if want_dims && (w == 0 || h == 0) {
            png_ihdr_dimensions(&buf)
        } else {
            (w, h)
        };
        return Ok(build_extracted(meta, pw, ph));
    }

    if buf.starts_with(&[0xff, 0xd8]) {
        let chunks = extract_jpeg_chunks(&buf);
        let meta = metadata_from_chunks_or_scavenge(&chunks, &buf);
        return Ok(build_extracted(meta, w, h));
    }

    if buf.starts_with(b"RIFF") && buf.len() > 12 && &buf[8..12] == b"WEBP" {
        let chunks = extract_webp_chunks(&buf);
        let meta = metadata_from_chunks_or_scavenge(&chunks, &buf);
        return Ok(build_extracted(meta, w, h));
    }

    let scavenged = brute_force_search(&buf);
    let meta = if scavenged.is_empty() {
        ImageMetadata::default()
    } else {
        parse_universal(&scavenged)
    };
    Ok(build_extracted(meta, w, h))
}

fn metadata_from_chunks_or_scavenge(chunks: &HashMap<String, String>, buf: &[u8]) -> ImageMetadata {
    if !chunks.is_empty() {
        return metadata_from_png_chunks(chunks, || buf.to_vec());
    }
    let scavenged = brute_force_search(buf);
    if scavenged.is_empty() {
        ImageMetadata::default()
    } else {
        parse_universal(&scavenged)
    }
}

fn png_ihdr_dimensions(buf: &[u8]) -> (u32, u32) {
    if buf.len() >= 24 && &buf[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([buf[16], buf[17], buf[18], buf[19]]);
        let h = u32::from_be_bytes([buf[20], buf[21], buf[22], buf[23]]);
        (w, h)
    } else {
        (0, 0)
    }
}

fn read_png_metadata(buf: &[u8]) -> ImageMetadata {
    metadata_from_png_chunks(&png_text_chunks(buf), || buf.to_vec())
}

fn metadata_from_png_chunks(
    chunks: &HashMap<String, String>,
    whole_file: impl FnOnce() -> Vec<u8>,
) -> ImageMetadata {
    match metadata_from_chunks(chunks, graph_fallback_enabled()) {
        Some(meta) => meta,
        None if !chunks.contains_key("prompt") && !chunks.contains_key("workflow") => {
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

/// Reduce a file's text/EXIF chunks to one metadata record. `None` when no chunk is usable.
pub fn metadata_from_chunks(
    chunks: &HashMap<String, String>,
    use_graph: bool,
) -> Option<ImageMetadata> {
    let text_of = |key: &str| {
        chunks
            .get(key)
            .map(|s| s.as_str())
            .filter(|s| !s.trim().is_empty())
    };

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

/// Every text/EXIF metadata chunk of a file (`tEXt`/`zTXt`/`iTXt` for PNG, EXIF tags for WebP/JPEG).
pub fn read_text_chunks<P: AsRef<Path>>(path: P) -> Result<HashMap<String, String>, String> {
    let path = path.as_ref();
    if let Some(chunks) = stream_png_text_chunks(path) {
        return Ok(chunks);
    }

    let mut file = File::open(path).map_err(|e| format!("Failed to open file: {}", e))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)
        .map_err(|e| format!("Failed to read file: {}", e))?;

    if buf.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
        return Ok(png_text_chunks(&buf));
    }
    if buf.starts_with(b"RIFF") && buf.len() > 12 && &buf[8..12] == b"WEBP" {
        return Ok(extract_webp_chunks(&buf));
    }
    if buf.starts_with(&[0xff, 0xd8]) {
        return Ok(extract_jpeg_chunks(&buf));
    }
    Ok(HashMap::new())
}

/// Stream PNG text chunks across the entire chunk chain (including trailing text chunks placed
/// after `IDAT` up to `IEND`), seeking past pixel payloads without reading them.
pub fn stream_png_text_chunks(path: &Path) -> Option<HashMap<String, String>> {
    stream_png_text_and_dims(path).map(|(chunks, _)| chunks)
}

fn stream_png_text_and_dims(path: &Path) -> Option<(HashMap<String, String>, (u32, u32))> {
    const MAX_CHUNK: u32 = 64 * 1024 * 1024;

    let file = File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let mut reader = BufReader::new(file);

    let mut signature = [0u8; 8];
    reader.read_exact(&mut signature).ok()?;
    if signature != [137, 80, 78, 71, 13, 10, 26, 10] {
        return None;
    }

    let mut out = HashMap::new();
    let mut dims = (0u32, 0u32);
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

        if kind == "IHDR" && (8..=MAX_CHUNK).contains(&length) {
            let mut ihdr = vec![0u8; length as usize];
            reader.read_exact(&mut ihdr).ok()?;
            dims.0 = u32::from_be_bytes([ihdr[0], ihdr[1], ihdr[2], ihdr[3]]);
            dims.1 = u32::from_be_bytes([ihdr[4], ihdr[5], ihdr[6], ihdr[7]]);
            reader.seek(SeekFrom::Current(4)).ok()?;
        } else if matches!(kind, "tEXt" | "iTXt" | "zTXt") {
            if length > MAX_CHUNK {
                return None;
            }
            let mut data = vec![0u8; length as usize];
            reader.read_exact(&mut data).ok()?;
            if let Some(key) = data.split(|&b| b == 0).next() {
                let key = String::from_utf8_lossy(key).to_string();
                if let Some(text) = parse_png_chunk(kind, &data) {
                    out.entry(key).or_insert(text);
                }
            }
            let mut crc = [0u8; 4];
            reader.read_exact(&mut crc).ok()?;
        } else {
            let pos = reader.stream_position().ok()?;
            let skip = u64::from(length) + 4;
            if pos.checked_add(skip)? > file_len {
                return None;
            }
            reader.seek(SeekFrom::Current(skip as i64)).ok()?;
        }
    }
    Some((out, dims))
}

/// Zero-copy `&[u8]` walk of PNG text chunks. First chunk of each keyword wins.
pub fn png_text_chunks(buf: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if !buf.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
        return out;
    }

    let mut at = 8usize;
    while at + 8 <= buf.len() {
        let length = u32::from_be_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]) as usize;
        let kind_bytes = &buf[at + 4..at + 8];
        let data_start = at + 8;
        let Some(data_end) = data_start.checked_add(length) else {
            break;
        };
        let Some(next_at) = data_end.checked_add(4) else {
            break;
        };
        if next_at > buf.len() {
            break;
        }
        if matches!(kind_bytes, b"tEXt" | b"iTXt" | b"zTXt") {
            let kind = std::str::from_utf8(kind_bytes).unwrap_or("");
            let data = &buf[data_start..data_end];
            if let Some(key) = data.split(|&b| b == 0).next() {
                let key = String::from_utf8_lossy(key).to_string();
                if let Some(text) = parse_png_chunk(kind, data) {
                    out.entry(key).or_insert(text);
                }
            }
        }
        at = next_at;
        if kind_bytes == b"IEND" {
            break;
        }
    }
    out
}

/// Extract raw EXIF chunk bytes from a WebP RIFF buffer without copying the buffer.
pub fn extract_webp_exif_bytes(buf: &[u8]) -> Option<&[u8]> {
    if buf.len() < 12 || &buf[0..4] != b"RIFF" || &buf[8..12] != b"WEBP" {
        return None;
    }
    let mut at = 12usize;
    while at + 8 <= buf.len() {
        let fourcc = &buf[at..at + 4];
        let size =
            u32::from_le_bytes([buf[at + 4], buf[at + 5], buf[at + 6], buf[at + 7]]) as usize;
        let data_start = at + 8;
        let Some(data_end) = data_start.checked_add(size) else {
            break;
        };
        if data_end > buf.len() {
            break;
        }
        if fourcc == b"EXIF" {
            return Some(&buf[data_start..data_end]);
        }
        at = data_end + (size & 1);
    }
    None
}

fn extract_jpeg_chunks(buf: &[u8]) -> HashMap<String, String> {
    let Ok(jpeg) = Jpeg::from_bytes(buf.to_vec().into()) else {
        return HashMap::new();
    };
    jpeg.exif()
        .map(|exif| extract_exif_chunks(exif.as_ref()))
        .unwrap_or_default()
}

fn extract_webp_chunks(buf: &[u8]) -> HashMap<String, String> {
    extract_webp_exif_bytes(buf)
        .map(extract_exif_chunks)
        .unwrap_or_default()
}

/// The text of a PNG text chunk (`tEXt`, `zTXt` or `iTXt`), or None for a malformed one.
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

pub(crate) fn latin1_or_utf8(bytes: &[u8]) -> String {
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

fn decode_utf16_with_endian(bytes: &[u8], big_endian: bool) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&chunk| {
            if big_endian {
                u16::from_be_bytes(chunk)
            } else {
                u16::from_le_bytes(chunk)
            }
        })
        .collect();
    let s = String::from_utf16_lossy(&units);
    s.chars()
        .filter(|&c| c != '\0' && (!c.is_control() || matches!(c, '\n' | '\r' | '\t')))
        .collect::<String>()
        .trim()
        .to_string()
}

fn decode_strict_utf16_bmp(bytes: &[u8], big_endian: bool) -> Option<String> {
    if bytes.len() < 2 || !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&chunk| {
            if big_endian {
                u16::from_be_bytes(chunk)
            } else {
                u16::from_le_bytes(chunk)
            }
        })
        .collect();
    let s = String::from_utf16(&units).ok()?;
    let trimmed = s.trim_end_matches('\0').trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().any(|c| {
        (c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
            || ('\u{E000}'..='\u{F8FF}').contains(&c)
    }) {
        return None;
    }
    Some(trimmed.to_string())
}

fn decode_raw_user_comment(bytes: &[u8], tiff_big_endian: bool) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16_with_endian(&bytes[2..], true);
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16_with_endian(&bytes[2..], false);
    }
    if let Some(big_endian) = detect_utf16_endian(bytes, Some(tiff_big_endian)) {
        return decode_utf16_with_endian(bytes, big_endian);
    }
    let mut trimmed = bytes;
    while let Some(rest) = trimmed.strip_suffix(b"\0") {
        trimmed = rest;
    }
    if let Ok(s) = std::str::from_utf8(trimmed) {
        return s.trim().to_string();
    }
    if bytes.len() >= 2 && bytes.len().is_multiple_of(2) {
        let ascii_count = trimmed
            .iter()
            .filter(|&&b| b.is_ascii_graphic() || matches!(b, b' ' | b'\n' | b'\r' | b'\t'))
            .count();
        if ascii_count * 2 < trimmed.len() {
            if let Some(decoded) = decode_strict_utf16_bmp(bytes, tiff_big_endian) {
                return decoded;
            }
        }
    }
    String::from_utf8_lossy(trimmed).trim().to_string()
}

fn decode_user_comment(field_value: &Value, tiff_big_endian: bool) -> String {
    match field_value {
        Value::Undefined(bytes, _) => {
            if bytes.len() >= 8 {
                let header = &bytes[..8];
                let content = &bytes[8..];
                if header == b"UNICODE\0" {
                    if content.starts_with(&[0xFE, 0xFF]) {
                        return decode_utf16_with_endian(&content[2..], true);
                    }
                    if content.starts_with(&[0xFF, 0xFE]) {
                        return decode_utf16_with_endian(&content[2..], false);
                    }
                    return decode_utf16_with_endian(content, tiff_big_endian);
                }
                if header == b"ASCII\0\0\0" || header == b"JIS\0\0\0\0\0" {
                    return String::from_utf8_lossy(content)
                        .trim_end_matches('\0')
                        .trim()
                        .to_string();
                }
                if header == [0u8; 8] {
                    return decode_raw_user_comment(content, tiff_big_endian);
                }
            }
            // Raw UserComment without an 8-byte EXIF charset prefix.
            decode_raw_user_comment(bytes, tiff_big_endian)
        }
        Value::Ascii(strings) => {
            let combined: Vec<String> = strings
                .iter()
                .map(|s| {
                    String::from_utf8_lossy(s)
                        .trim_end_matches('\0')
                        .to_string()
                })
                .filter(|s| !s.is_empty())
                .collect();
            combined.join(" ").trim().to_string()
        }
        Value::Byte(b) => String::from_utf8_lossy(b)
            .trim_end_matches('\0')
            .trim()
            .to_string(),
        _ => String::new(),
    }
}

fn decode_exif_ascii_or_byte(field_value: &Value) -> String {
    match field_value {
        Value::Ascii(v) => {
            let raw: Vec<u8> = v.iter().flat_map(|s| s.iter().copied()).collect();
            String::from_utf8_lossy(&raw)
                .trim_end_matches('\0')
                .to_string()
        }
        Value::Byte(b) => String::from_utf8_lossy(b)
            .trim_end_matches('\0')
            .to_string(),
        _ => String::new(),
    }
}

fn strip_ci_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    s.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| s[prefix.len()..].trim())
}

/// Extract `(workflow, prompt, parameters)` from raw EXIF bytes (`ImageDescription`, `Make`, `UserComment`).
pub fn extract_exif_meta(data: &[u8]) -> (String, String, String) {
    if data.is_empty() {
        return Default::default();
    }
    let slice = if data.starts_with(b"Exif\0\0") {
        &data[6..]
    } else {
        data
    };
    let Ok(reader) = ExifReader::new().read_raw(slice.to_vec()) else {
        return Default::default();
    };
    let tiff_big_endian = !reader.little_endian();

    let workflow = reader
        .get_field(Tag::ImageDescription, In::PRIMARY)
        .map(|f| decode_exif_ascii_or_byte(&f.value))
        .unwrap_or_default();
    let prompt = reader
        .get_field(Tag::Make, In::PRIMARY)
        .map(|f| decode_exif_ascii_or_byte(&f.value))
        .unwrap_or_default();
    let parameters = reader
        .get_field(Tag::UserComment, In::PRIMARY)
        .map(|f| decode_user_comment(&f.value, tiff_big_endian))
        .unwrap_or_default();

    (workflow, prompt, parameters)
}

/// Extract EXIF fields into chunk keys (`"parameters"`, `"prompt"`, `"workflow"`) for
/// `metadata_from_chunks` and `read_text_chunks`.
pub fn extract_exif_chunks(data: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let (workflow, prompt, parameters) = extract_exif_meta(data);

    let wf_trim = workflow.trim();
    if !wf_trim.is_empty() {
        if let Some(rest) = strip_ci_prefix(wf_trim, "parameters:") {
            if !rest.is_empty() {
                out.insert("parameters".to_string(), rest.to_string());
            }
        } else {
            let val = strip_ci_prefix(wf_trim, "workflow:").unwrap_or(wf_trim);
            if !val.is_empty() {
                out.insert("workflow".to_string(), val.to_string());
            }
        }
    }

    let pr_trim = prompt.trim();
    if !pr_trim.is_empty() {
        let val = strip_ci_prefix(pr_trim, "prompt:").unwrap_or(pr_trim);
        if !val.is_empty() {
            out.insert("prompt".to_string(), val.to_string());
        }
    }

    let pa_trim = parameters.trim();
    if !pa_trim.is_empty() {
        if let Some(rest) = strip_ci_prefix(pa_trim, "workflow:") {
            if !rest.is_empty() {
                out.entry("workflow".to_string())
                    .or_insert_with(|| rest.to_string());
            }
        } else if let Some(rest) = strip_ci_prefix(pa_trim, "prompt:") {
            if !rest.is_empty() {
                out.entry("prompt".to_string())
                    .or_insert_with(|| rest.to_string());
            }
        } else if let Some(rest) = strip_ci_prefix(pa_trim, "parameters:") {
            if !rest.is_empty() {
                out.insert("parameters".to_string(), rest.to_string());
            }
        } else if pa_trim.starts_with('{') && !out.contains_key("prompt") {
            if pa_trim.contains("\"nodes\"") {
                out.entry("workflow".to_string())
                    .or_insert_with(|| pa_trim.to_string());
            } else {
                out.insert("prompt".to_string(), pa_trim.to_string());
            }
        } else {
            out.insert("parameters".to_string(), parameters);
        }
    }

    out
}

fn brute_force_search(buf: &[u8]) -> String {
    let keywords: &[&[u8]] = &[b"UNICODE", b"ASCII", b"parameters", b"prompt"];
    for &kw in keywords {
        if let Some(pos) = find_subsequence(buf, kw) {
            let start = pos + kw.len();
            let mut data_start = start;
            while data_start < buf.len()
                && (buf[data_start] == 0
                    || buf[data_start] == b' '
                    || buf[data_start] == b'('
                    || buf[data_start] == b':')
            {
                data_start += 1;
            }
            if data_start >= buf.len() {
                continue;
            }
            let data_len = 4096.min(buf.len() - data_start);
            let data = &buf[data_start..data_start + data_len];
            if let Some(big_endian) = detect_utf16_endian(data, None) {
                let payload = if data.starts_with(&[0xFE, 0xFF]) || data.starts_with(&[0xFF, 0xFE])
                {
                    &data[2..]
                } else {
                    data
                };
                return decode_utf16_with_endian(payload, big_endian);
            } else {
                let text = String::from_utf8_lossy(data);
                if let Some(end) = text.find('\0') {
                    return text[..end].trim().to_string();
                }
                return text.trim().to_string();
            }
        }
    }
    String::new()
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn detect_utf16_endian(data: &[u8], default_big_endian: Option<bool>) -> Option<bool> {
    if data.starts_with(&[0xFE, 0xFF]) {
        return Some(true);
    }
    if data.starts_with(&[0xFF, 0xFE]) {
        return Some(false);
    }

    let mut trimmed = data;
    while trimmed.len() >= 2 && trimmed[trimmed.len() - 2..] == [0, 0] {
        trimmed = &trimmed[..trimmed.len() - 2];
    }

    let sample = &trimmed[..trimmed.len().min(200)];
    if sample.len() < 4 {
        return None;
    }

    let pairs = sample.len() / 2;
    let mut even_nulls = 0usize;
    let mut odd_nulls = 0usize;
    for chunk in sample.as_chunks::<2>().0 {
        if chunk[0] == 0 {
            even_nulls += 1;
        }
        if chunk[1] == 0 {
            odd_nulls += 1;
        }
    }

    let min_nulls = (pairs / 5).max(2);
    let be_hit = even_nulls >= min_nulls && even_nulls > odd_nulls;
    let le_hit = odd_nulls >= min_nulls && odd_nulls > even_nulls;
    if be_hit || le_hit {
        Some(default_big_endian.unwrap_or(be_hit))
    } else {
        None
    }
}

/// Repair the non-JSON literals ComfyUI writes into embedded graphs (`NaN`, `Infinity`, `-Infinity`).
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

pub fn parse_universal(raw: &str) -> ImageMetadata {
    let raw = raw.trim();
    let clean_raw = if raw
        .get(..11)
        .is_some_and(|head| head.eq_ignore_ascii_case("parameters:"))
    {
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
    let inputs = match nodes
        .get(node_id)
        .and_then(|n| n.get("inputs"))
        .and_then(|i| i.as_object())
    {
        Some(i) => i,
        None => return Vec::new(),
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
    let (_, sampler) = match find_sampler(nodes) {
        Some(found) => found,
        None => return,
    };
    let inputs = match sampler.get("inputs").and_then(|i| i.as_object()) {
        Some(i) => i,
        None => return,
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

                if class_type == "CLIPTextEncode"
                    || class_type == "CLIPTextEncodeSDXL"
                    || class_type == "CLIPTextEncodeSD3"
                {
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
                } else if class_type == "CheckpointLoaderSimple" || class_type == "CheckpointLoader"
                {
                    if let Some(i) = inputs {
                        if let Some(model_name) = i.get("ckpt_name").and_then(|t| t.as_str()) {
                            meta.model = Some(model_name.to_string());
                        }
                    }
                } else if class_type == "UNETLoader"
                    || class_type == "DiffusionLoader"
                    || class_type == "ModelLoader"
                {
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

fn non_empty_trimmed(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

fn find_negative_marker(raw: &str) -> Option<usize> {
    if raw.starts_with("Negative prompt:") {
        return Some(0);
    }
    raw.find("\nNegative prompt:")
        .map(|p| p + 1)
        .or_else(|| raw.find("Negative prompt:"))
}

fn find_steps_marker(raw: &str) -> Option<usize> {
    if raw.starts_with("Steps: ") {
        return Some(0);
    }
    raw.find("\nSteps: ")
        .map(|p| p + 1)
        .or_else(|| raw.find("Steps: "))
}

fn parse_a1111_improved(raw: &str) -> ImageMetadata {
    let mut meta = ImageMetadata {
        raw: raw.to_string(),
        ..Default::default()
    };
    const NEG_MARKER_LEN: usize = "Negative prompt:".len();
    if let Some(n) = find_negative_marker(raw) {
        meta.prompt = non_empty_trimmed(&raw[..n]);
        let after_neg = &raw[n + NEG_MARKER_LEN..];
        if let Some(rel_s) = find_steps_marker(after_neg) {
            meta.negative_prompt = non_empty_trimmed(&after_neg[..rel_s]);
            parse_params_into(&after_neg[rel_s..], &mut meta);
        } else {
            meta.negative_prompt = non_empty_trimmed(after_neg);
        }
    } else if let Some(s) = find_steps_marker(raw) {
        meta.prompt = non_empty_trimmed(&raw[..s]);
        parse_params_into(&raw[s..], &mut meta);
    } else {
        meta.prompt = non_empty_trimmed(raw);
    }
    meta
}

const KNOWN_PARAM_KEYS: &[&str] = &[
    "Model:",
    "Model hash:",
    "VAE:",
    "VAE hash:",
    "Sampler:",
    "Schedule type:",
    "Seed:",
    "CFG scale:",
    "Steps:",
    "Clip skip:",
    "Denoising strength:",
    "Hires upscale:",
    "Hires steps:",
    "Hires upscaler:",
    "Hashes:",
    "Lora hashes:",
    "TI hashes:",
    "Version:",
    "Template:",
    "Negative Template:",
    "RNG:",
    "ENSD:",
    "Eta:",
    "Mask blur:",
    "Batch size:",
    "Batch pos:",
];

fn starts_with_known_param_key(s: &str) -> bool {
    let trimmed = s.trim_start();
    KNOWN_PARAM_KEYS.iter().any(|k| {
        trimmed
            .get(..k.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(k))
    })
}

fn find_size_marker(s: &str) -> Option<usize> {
    let trimmed = s.trim_start();
    if trimmed
        .get(..5)
        .is_some_and(|head| head.eq_ignore_ascii_case("size:"))
    {
        return Some(s.len() - trimmed.len());
    }
    for (idx, &b) in s.as_bytes().iter().enumerate() {
        if matches!(b, b',' | b'\n' | b'\r') {
            let trimmed = s[idx + 1..].trim_start();
            if trimmed
                .get(..5)
                .is_some_and(|head| head.eq_ignore_ascii_case("size:"))
            {
                return Some(s.len() - trimmed.len());
            }
        }
    }
    None
}

fn split_enhanced_prompt(params_line: &str) -> (Option<String>, String) {
    let none = || (None, params_line.to_string());

    let Some(size_at) = find_size_marker(params_line) else {
        return none();
    };
    let Some(value_end) = params_line[size_at..].find([',', '\n', '\r']) else {
        return none();
    };
    let start = size_at + value_end + 1;

    // If a standard A1111 parameter immediately follows `Size: ... ,`, no enhancer prose was injected.
    if starts_with_known_param_key(&params_line[start..]) {
        return none();
    }

    // Require `, Model:` (or `\nModel:`, case-insensitive) anchor so arbitrary prose without the
    // anchor isn't misclassified, while stopping at the earliest known parameter key.
    let rest = &params_line[start..];
    let mut earliest_known: Option<usize> = None;
    let mut model_anchored = false;
    let mut end = params_line.len();
    for (rel, &byte) in rest.as_bytes().iter().enumerate() {
        if !matches!(byte, b',' | b'\n' | b'\r') {
            continue;
        }
        let after = rest[rel + 1..].trim_start();
        if earliest_known.is_none() && starts_with_known_param_key(after) {
            earliest_known = Some(rel);
        }
        if after
            .get(..6)
            .is_some_and(|head| head.eq_ignore_ascii_case("model:"))
        {
            model_anchored = true;
            end = start + earliest_known.unwrap_or(rel);
            break;
        }
    }
    if !model_anchored {
        return none();
    }

    let text = params_line[start..end].trim().trim_end_matches(',').trim();
    if text.is_empty() {
        return none();
    }

    let mut without = params_line[..start].to_string();
    without.push_str(&params_line[end..]);
    (Some(text.to_string()), without)
}

/// Split A1111 parameter string on top-level `,` or `\n`/`\r`, ignoring separators inside
/// `{...}`, `[...]`, or `"..."`.
fn split_top_level_params(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut brace_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;

    for (idx, ch) in s.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
            continue;
        }
        match ch {
            '"' => in_quotes = true,
            '{' => brace_depth += 1,
            '}' => brace_depth = brace_depth.saturating_sub(1),
            '[' => bracket_depth += 1,
            ']' => bracket_depth = bracket_depth.saturating_sub(1),
            ',' | '\n' | '\r' if brace_depth == 0 && bracket_depth == 0 => {
                let seg = s[start..idx].trim();
                if !seg.is_empty() {
                    out.push(seg);
                }
                start = idx + ch.len_utf8();
            }
            _ => {}
        }
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn parse_params_into(params_line: &str, meta: &mut ImageMetadata) {
    let (enhanced, params_line) = split_enhanced_prompt(params_line);
    if enhanced.is_some() {
        meta.enhanced_prompt = enhanced;
    }

    let mut map: HashMap<String, String> = HashMap::new();
    for part in split_top_level_params(&params_line) {
        if let Some((k, v)) = part.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() && !val.is_empty() {
                map.entry(key.to_ascii_lowercase())
                    .or_insert_with(|| val.to_string());
            }
        }
    }

    if let Some(v) = map.get("steps") {
        meta.steps = v.parse().ok();
    }
    if let Some(v) = map.get("sampler") {
        meta.sampler = Some(v.clone());
    }
    if let Some(v) = map.get("cfg scale") {
        meta.cfg = v.parse().ok();
    }
    if let Some(v) = map.get("seed") {
        meta.seed = v.parse().ok();
    }
    if let Some(v) = map.get("model") {
        meta.model = Some(v.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use img_parts::webp::WebP;
    use img_parts::Bytes;

    fn deflate(bytes: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(bytes).unwrap();
        enc.finish().unwrap()
    }

    fn itxt(
        keyword: &str,
        text: &str,
        compressed: bool,
        language: &str,
        translated: &str,
    ) -> Vec<u8> {
        let mut data = keyword.as_bytes().to_vec();
        data.extend_from_slice(&[0, compressed as u8, 0]);
        data.extend_from_slice(language.as_bytes());
        data.push(0);
        data.extend_from_slice(translated.as_bytes());
        data.push(0);
        if compressed {
            data.extend(deflate(text.as_bytes()));
        } else {
            data.extend_from_slice(text.as_bytes());
        }
        data
    }

    #[test]
    fn every_itxt_form_is_read() {
        let text = "1girl, 별빛, smile\nNegative prompt: bad hands";
        for (compressed, language, translated) in [
            (false, "", ""),
            (true, "", ""),
            (true, "ko", "매개변수"),
            (false, "en", ""),
        ] {
            let chunk = itxt("parameters", text, compressed, language, translated);
            assert_eq!(
                parse_png_chunk("iTXt", &chunk).as_deref(),
                Some(text),
                "compressed={compressed} lang={language:?}"
            );
        }
    }

    #[test]
    fn ztxt_and_text_are_read_as_latin1_unless_they_hold_utf8() {
        let mut z = b"parameters\0\0".to_vec();
        z.extend(deflate(b"caf\xe9"));
        assert_eq!(parse_png_chunk("zTXt", &z).as_deref(), Some("café"));
        assert_eq!(
            parse_png_chunk("tEXt", "prompt\0{\"a\": \"별\"}".as_bytes()).as_deref(),
            Some("{\"a\": \"별\"}")
        );
        assert_eq!(
            parse_png_chunk("tEXt", b"prompt\0caf\xe9").as_deref(),
            Some("café")
        );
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
        assert_eq!(
            sanitize_comfy_json(raw),
            r#"{"a": null, "b": null, "c": null, "d": 1}"#
        );
    }

    #[test]
    fn sanitizer_leaves_the_literals_alone_inside_strings() {
        let raw = r#"{"text": "a NaN and an Infinity, escaped quote \" then -Infinity", "x": NaN}"#;
        let out = sanitize_comfy_json(raw);
        assert!(out.contains(r#""a NaN and an Infinity, escaped quote \" then -Infinity""#));
        assert!(out.ends_with(r#""x": null}"#));
    }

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
        assert!(meta.raw.contains("NaN"));
    }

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
        assert_eq!(
            meta.negative_prompt.as_deref(),
            Some("worst quality, lowres")
        );
        assert_eq!(meta.steps, Some(30));
        assert_eq!(meta.sampler.as_deref(), Some("er_sde"));
    }

    #[test]
    fn follows_a_prompt_through_an_enhancer_chain() {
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
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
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
        let meta = metadata_from_chunks(&chunks(&[("parameters", saver), ("prompt", GRAPH)]), true)
            .unwrap();

        assert_eq!(meta.prompt.as_deref(), Some("saver positive"));
        assert_eq!(meta.negative_prompt.as_deref(), Some("saver negative"));
        assert_eq!(meta.model.as_deref(), Some("saver-model"));
        assert_eq!(meta.seed, Some(7));
        assert!(meta.raw.starts_with("saver positive"));
    }

    #[test]
    fn the_graph_fills_only_what_the_image_saver_block_left_empty() {
        let partial = "saver positive\nSteps: 30, Seed: 7";
        let meta =
            metadata_from_chunks(&chunks(&[("parameters", partial), ("prompt", GRAPH)]), true)
                .unwrap();

        assert_eq!(meta.prompt.as_deref(), Some("saver positive"));
        assert_eq!(meta.steps, Some(30));
        assert_eq!(meta.seed, Some(7));
        assert_eq!(meta.model.as_deref(), Some("graph-model.safetensors"));
        assert_eq!(meta.negative_prompt.as_deref(), Some("graph negative"));
        assert_eq!(meta.cfg, Some(7.0));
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

        let meta = metadata_from_chunks(
            &chunks(&[("parameters", partial), ("prompt", GRAPH)]),
            false,
        )
        .unwrap();
        assert_eq!(meta.prompt.as_deref(), Some("saver positive"));
        assert_eq!(meta.model, None);
        assert_eq!(meta.negative_prompt, None);

        assert!(metadata_from_chunks(&chunks(&[("prompt", GRAPH)]), false).is_none());
    }

    #[test]
    fn captures_an_enhancer_output_injected_after_the_size() {
        let raw = "han juri, 1girl, lollipop\n\
                   Negative prompt: negative\n\
                   Steps: 30, Sampler: er_sde, CFG scale: 4.5, Seed: 29, Size: 896x1152, \
                   1girl, \nhan juri, \n\nblue nails, bra, looking at viewer,\n\n\
                   The character is a stylized anime figure with long, dark hair., \
                   Model: anima, Hashes: {\"LORA:x\":\"AB\"}, Version: ComfyUI";

        let meta = parse_universal(raw);
        assert_eq!(meta.prompt.as_deref(), Some("han juri, 1girl, lollipop"));
        let enhanced = meta.enhanced_prompt.expect("enhancer output");
        assert!(enhanced.starts_with("1girl,"), "{enhanced}");
        assert!(enhanced.ends_with("dark hair."), "{enhanced}");
        assert!(enhanced.contains("blue nails"));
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
        let no_model = "1girl\nSteps: 30, Size: 896x1152, 1girl, blue nails, looking at viewer";
        assert_eq!(parse_universal(no_model).enhanced_prompt, None);

        let no_size = "1girl\nSteps: 30, 1girl, blue nails, Model: anima";
        assert_eq!(parse_universal(no_size).enhanced_prompt, None);
    }

    #[test]
    fn prose_containing_a_capitalised_word_is_not_mistaken_for_a_parameter() {
        let raw = "1girl\nSteps: 30, Size: 896x1152, 1girl, \n\nShe wears a purple hood. Her expression is confident., Model: anima";
        let meta = parse_universal(raw);
        let enhanced = meta.enhanced_prompt.expect("enhancer output");
        assert!(enhanced.contains("She wears a purple hood."), "{enhanced}");
        assert!(
            enhanced.contains("Her expression is confident."),
            "{enhanced}"
        );
        assert_eq!(meta.model.as_deref(), Some("anima"));
    }

    /// Regression: parameters between `Size:` and `, Model:` (e.g. `Model hash:`, `Sampler:`, `Seed:`)
    /// must not evaporate into `enhanced_prompt`.
    #[test]
    fn standard_parameters_between_size_and_model_are_preserved() {
        let raw = "1girl, halo\nNegative prompt: lowres\nSteps: 28, Size: 896x1152, Model hash: 7460a6fa, Sampler: euler, Seed: 123, CFG scale: 5.5, Model: anima";
        let meta = parse_universal(raw);
        assert_eq!(meta.enhanced_prompt, None);
        assert_eq!(meta.steps, Some(28));
        assert_eq!(meta.sampler.as_deref(), Some("euler"));
        assert_eq!(meta.seed, Some(123));
        assert_eq!(meta.cfg, Some(5.5));
        assert_eq!(meta.model.as_deref(), Some("anima"));
    }

    /// Regression: empty negative prompt (with or without trailing space) produces `None`
    /// and colon-containing values / JSON `Hashes` do not drop `Model` or later parameters.
    #[test]
    fn empty_negative_prompt_and_colon_values_parse_cleanly() {
        let raw = "1girl, star\nNegative prompt:\nSteps: 25, Sampler: euler, Hashes: {\"LORA:x\": \"AB\", \"model\": \"123\"}, Model: subdir:v2/model:latest, CFG scale: 6.0, Seed: 42";
        let meta = parse_universal(raw);
        assert_eq!(meta.prompt.as_deref(), Some("1girl, star"));
        assert_eq!(meta.negative_prompt, None);
        assert!(meta.has_gaps());
        assert_eq!(meta.steps, Some(25));
        assert_eq!(meta.sampler.as_deref(), Some("euler"));
        assert_eq!(meta.model.as_deref(), Some("subdir:v2/model:latest"));
        assert_eq!(meta.cfg, Some(6.0));
        assert_eq!(meta.seed, Some(42));

        let raw_space = "1girl\nNegative prompt:   \nSteps: 10";
        assert_eq!(parse_universal(raw_space).negative_prompt, None);
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&[0, 0, 0, 0]);
        out
    }

    fn png_with_text(chunks: &[(&str, &str)]) -> Vec<u8> {
        let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&512u32.to_be_bytes());
        ihdr[4..8].copy_from_slice(&768u32.to_be_bytes());
        png.extend(png_chunk(b"IHDR", &ihdr));
        for (key, text) in chunks {
            let mut data = key.as_bytes().to_vec();
            data.push(0);
            data.extend_from_slice(text.as_bytes());
            png.extend(png_chunk(b"tEXt", &data));
        }
        png.extend(png_chunk(b"IDAT", &vec![7u8; 2 * 1024 * 1024]));
        png.extend(png_chunk(b"IEND", &[]));
        png
    }

    #[test]
    fn streams_text_chunks_without_reading_the_pixels() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("streamed.png");
        std::fs::write(
            &path,
            png_with_text(&[
                (
                    "parameters",
                    "1girl, halo\nNegative prompt: worst\nSteps: 30, Model: anima",
                ),
                (
                    "prompt",
                    r#"{"1":{"class_type":"KSampler","inputs":{"steps":12}}}"#,
                ),
            ]),
        )
        .unwrap();

        let (chunks, dims) = stream_png_text_and_dims(&path).expect("walkable PNG");
        assert_eq!(dims, (512, 768));
        assert_eq!(chunks.len(), 2);
        assert!(chunks["parameters"].starts_with("1girl, halo"));

        let extracted = extract_metadata(&path).unwrap();
        assert_eq!(extracted.width, 512);
        assert_eq!(extracted.height, 768);
        assert_eq!(extracted.metadata.prompt.as_deref(), Some("1girl, halo"));
        assert_eq!(extracted.metadata.model.as_deref(), Some("anima"));
        assert_eq!(extracted.batch_key, crate::db::prompt_key("1girl, halo"));
        assert_eq!(
            extracted.tags,
            vec!["1girl".to_string(), "halo".to_string()]
        );
    }

    /// Regression: trailing text chunks placed AFTER `IDAT` must be discovered by `stream_png_text_chunks`.
    #[test]
    fn streams_trailing_text_chunks_after_idat() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trailing.png");
        let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&640u32.to_be_bytes());
        ihdr[4..8].copy_from_slice(&480u32.to_be_bytes());
        png.extend(png_chunk(b"IHDR", &ihdr));
        png.extend(png_chunk(b"IDAT", &vec![3u8; 512 * 1024]));
        let mut data = b"parameters\0".to_vec();
        data.extend_from_slice(b"1girl, sunset\nNegative prompt: blur\nSteps: 20, Model: trail");
        png.extend(png_chunk(b"tEXt", &data));
        png.extend(png_chunk(
            b"iTXt",
            &itxt(
                "prompt",
                r#"{"1":{"class_type":"KSampler","inputs":{"seed":99}}}"#,
                true,
                "",
                "",
            ),
        ));
        png.extend(png_chunk(b"IEND", &[]));
        std::fs::write(&path, png).unwrap();

        let chunks = stream_png_text_chunks(&path).expect("trailing chunks");
        assert!(chunks.contains_key("parameters"));
        assert!(chunks.contains_key("prompt"));

        let extracted = extract_metadata(&path).unwrap();
        assert_eq!(extracted.width, 640);
        assert_eq!(extracted.height, 480);
        assert_eq!(extracted.metadata.prompt.as_deref(), Some("1girl, sunset"));
        assert_eq!(extracted.metadata.seed, Some(99));
    }

    #[test]
    fn a_truncated_png_falls_back_instead_of_guessing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("truncated.png");
        let full = png_with_text(&[("parameters", "1girl\nSteps: 30")]);
        std::fs::write(&path, &full[..50]).unwrap();

        assert!(stream_png_text_chunks(&path).is_none());
        let _ = read_metadata(&path).unwrap();
    }

    #[test]
    fn a_non_png_is_not_claimed_by_the_streaming_reader() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("not.png");
        std::fs::write(&path, b"\xff\xd8not a png at all").unwrap();
        assert!(stream_png_text_chunks(&path).is_none());
    }

    #[test]
    fn a_half_written_file_is_not_treated_as_an_image() {
        let dir = tempfile::tempdir().unwrap();
        let full = png_with_text(&[("parameters", "1girl\nSteps: 30")]);

        let empty = dir.path().join("empty.png");
        std::fs::write(&empty, b"").unwrap();
        assert!(!is_complete_image(
            &empty,
            0,
            Some(std::time::SystemTime::now())
        ));

        let partial = dir.path().join("partial.png");
        std::fs::write(&partial, &full[..full.len() / 2]).unwrap();
        let len = std::fs::metadata(&partial).unwrap().len();
        assert!(!is_complete_image(
            &partial,
            len,
            Some(std::time::SystemTime::now())
        ));

        std::fs::write(&partial, &full).unwrap();
        let len = std::fs::metadata(&partial).unwrap().len();
        assert!(is_complete_image(
            &partial,
            len,
            Some(std::time::SystemTime::now())
        ));
    }

    #[test]
    fn an_older_file_is_taken_on_trust_without_a_read() {
        let missing = Path::new("C:/nonexistent/never-created.png");
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        assert!(is_complete_image(missing, 1024, Some(long_ago)));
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

    fn build_big_endian_unicode_user_comment_tiff(text: &str, with_bom: bool) -> Vec<u8> {
        let mut uc = b"UNICODE\0".to_vec();
        if with_bom {
            uc.extend_from_slice(&[0xFE, 0xFF]);
        }
        for u in text.encode_utf16() {
            uc.extend_from_slice(&u.to_be_bytes());
        }
        // Minimal TIFF ("MM") with IFD0 -> ExifIFDPointer(0x8769) -> UserComment(0x9286)
        let ifd0_end = 8u32 + 2 + 12 + 4; // 26
        let exif_ifd_off = ifd0_end;
        let uc_off = exif_ifd_off + 2 + 12 + 4; // 44
        let mut out = Vec::new();
        out.extend_from_slice(b"MM");
        out.extend_from_slice(&42u16.to_be_bytes());
        out.extend_from_slice(&8u32.to_be_bytes());
        // IFD0: 1 entry
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&0x8769u16.to_be_bytes());
        out.extend_from_slice(&4u16.to_be_bytes());
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(&exif_ifd_off.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        // ExifIFD: 1 entry
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&0x9286u16.to_be_bytes());
        out.extend_from_slice(&7u16.to_be_bytes());
        out.extend_from_slice(&(uc.len() as u32).to_be_bytes());
        out.extend_from_slice(&uc_off.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&uc);
        out
    }

    fn build_raw_user_comment_tiff(text: &str) -> Vec<u8> {
        let uc = text.as_bytes();
        let exif_ifd_off = 26u32;
        let uc_off = 44u32;
        let mut out = Vec::new();
        out.extend_from_slice(b"II");
        out.extend_from_slice(&42u16.to_le_bytes());
        out.extend_from_slice(&8u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&0x8769u16.to_le_bytes());
        out.extend_from_slice(&4u16.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&exif_ifd_off.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&0x9286u16.to_le_bytes());
        out.extend_from_slice(&7u16.to_le_bytes());
        out.extend_from_slice(&(uc.len() as u32).to_le_bytes());
        out.extend_from_slice(&uc_off.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(uc);
        out
    }

    #[test]
    fn exif_unicode_utf16_preserves_newlines_endianness_and_raw_comments() {
        let text = "1girl, 별빛\nNegative prompt: bad hands\nSteps: 28, Model: anima";
        let tiff_be = build_big_endian_unicode_user_comment_tiff(text, false);
        assert_eq!(extract_exif_meta(&tiff_be).2, text);

        let tiff_bom = build_big_endian_unicode_user_comment_tiff(text, true);
        assert_eq!(extract_exif_meta(&tiff_bom).2, text);

        let raw_text = "1girl, raw comment\nSteps: 15";
        let tiff_raw = build_raw_user_comment_tiff(raw_text);
        assert_eq!(extract_exif_meta(&tiff_raw).2, raw_text);
    }

    #[test]
    fn webp_with_comfy_graph_only_and_unicode_exif_roundtrips_via_read_metadata_and_read_text_chunks(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let webp_path = dir.path().join("comfy_only.webp");

        let img = image::RgbImage::new(32, 32);
        let raw_webp = webp::Encoder::from_rgb(img.as_raw(), 32, 32)
            .encode_simple(true, 75.0)
            .unwrap()
            .to_vec();
        let mut wp = WebP::from_bytes(raw_webp.into()).unwrap();
        let exif = crate::convert::build_exif_bytes(
            r#"{"nodes":[{"id":1,"type":"KSampler","widgets_values":[42]}]}"#,
            GRAPH,
            "",
        );
        wp.set_exif(Some(Bytes::from(exif)));
        std::fs::write(&webp_path, wp.encoder().bytes().as_ref()).unwrap();

        let chunks = read_text_chunks(&webp_path).unwrap();
        assert!(
            chunks.contains_key("prompt"),
            "Make chunk exposed via read_text_chunks"
        );
        assert!(
            chunks.contains_key("workflow"),
            "ImageDescription chunk exposed via read_text_chunks"
        );

        let meta = read_metadata(&webp_path).unwrap();
        assert_eq!(meta.prompt.as_deref(), Some("graph positive"));
        assert_eq!(meta.model.as_deref(), Some("graph-model.safetensors"));

        // Non-ASCII parameters in WebP EXIF (`UNICODE\0` UTF-16LE with `\n` preserved).
        let webp_uni = dir.path().join("unicode_params.webp");
        let mut wp2 = WebP::from_bytes(
            webp::Encoder::from_rgb(img.as_raw(), 32, 32)
                .encode_simple(true, 75.0)
                .unwrap()
                .to_vec()
                .into(),
        )
        .unwrap();
        let uni_params = "1girl, 별빛\nNegative prompt: blur\nSteps: 22, Model: uni_model";
        let exif2 = crate::convert::build_exif_bytes("", "", uni_params);
        wp2.set_exif(Some(Bytes::from(exif2)));
        std::fs::write(&webp_uni, wp2.encoder().bytes().as_ref()).unwrap();

        let meta2 = read_metadata(&webp_uni).unwrap();
        assert_eq!(meta2.prompt.as_deref(), Some("1girl, 별빛"));
        assert_eq!(meta2.negative_prompt.as_deref(), Some("blur"));
        assert_eq!(meta2.steps, Some(22));
        assert_eq!(meta2.model.as_deref(), Some("uni_model"));
    }

    fn build_user_comment_tiff(big_endian: bool, uc: &[u8]) -> Vec<u8> {
        let exif_ifd_off = 26u32;
        let uc_off = 44u32;
        let u16_b = |v: u16| {
            if big_endian {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        };
        let u32_b = |v: u32| {
            if big_endian {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        };
        let mut out = Vec::new();
        out.extend_from_slice(if big_endian { b"MM" } else { b"II" });
        out.extend_from_slice(&u16_b(42));
        out.extend_from_slice(&u32_b(8));
        out.extend_from_slice(&u16_b(1));
        out.extend_from_slice(&u16_b(0x8769));
        out.extend_from_slice(&u16_b(4));
        out.extend_from_slice(&u32_b(1));
        out.extend_from_slice(&u32_b(exif_ifd_off));
        out.extend_from_slice(&u32_b(0));
        out.extend_from_slice(&u16_b(1));
        out.extend_from_slice(&u16_b(0x9286));
        out.extend_from_slice(&u16_b(7));
        out.extend_from_slice(&u32_b(uc.len() as u32));
        out.extend_from_slice(&u32_b(uc_off));
        out.extend_from_slice(&u32_b(0));
        out.extend_from_slice(uc);
        out
    }

    fn encode_utf16_bytes(text: &str, big_endian: bool) -> Vec<u8> {
        text.encode_utf16()
            .flat_map(|u| {
                if big_endian {
                    u.to_be_bytes()
                } else {
                    u.to_le_bytes()
                }
            })
            .collect()
    }

    #[test]
    fn raw_and_bomed_utf16_user_comments_decode_in_both_endiannesses_and_cjk_cases() {
        // Raw headerless UTF-16BE in "MM" TIFF
        let raw_be_text = "1girl, raw_be\nSteps: 14";
        let tiff_raw_be = build_user_comment_tiff(true, &encode_utf16_bytes(raw_be_text, true));
        assert_eq!(extract_exif_meta(&tiff_raw_be).2, raw_be_text);

        // Raw headerless UTF-16LE in "II" TIFF
        let raw_le_text = "1girl, raw_le\nSteps: 16";
        let tiff_raw_le = build_user_comment_tiff(false, &encode_utf16_bytes(raw_le_text, false));
        assert_eq!(extract_exif_meta(&tiff_raw_le).2, raw_le_text);

        // BOMed headerless UTF-16BE & UTF-16LE (even with mismatched container endianness)
        let mut bom_be = vec![0xFE, 0xFF];
        bom_be.extend(encode_utf16_bytes("1girl, bom_be\nSteps: 10", true));
        assert_eq!(
            extract_exif_meta(&build_user_comment_tiff(false, &bom_be)).2,
            "1girl, bom_be\nSteps: 10"
        );

        let mut bom_le = vec![0xFF, 0xFE];
        bom_le.extend(encode_utf16_bytes("1girl, bom_le\nSteps: 11", false));
        assert_eq!(
            extract_exif_meta(&build_user_comment_tiff(true, &bom_le)).2,
            "1girl, bom_le\nSteps: 11"
        );

        // CJK-majority mixed prompt (<=50% ASCII, fixed trailing [0, 0] padding)
        let cjk_mix = "밤하늘 별빛 은하수 아래\nSteps: 20";
        let mut padded_le = encode_utf16_bytes(cjk_mix, false);
        padded_le.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(
            extract_exif_meta(&build_user_comment_tiff(false, &padded_le)).2,
            cjk_mix
        );

        // Pure-Hangul 0-NUL raw UTF-16 (both LE and BE)
        let pure_ko = "별빛소녀";
        assert_eq!(
            extract_exif_meta(&build_user_comment_tiff(
                false,
                &encode_utf16_bytes(pure_ko, false)
            ))
            .2,
            pure_ko
        );
        assert_eq!(
            extract_exif_meta(&build_user_comment_tiff(
                true,
                &encode_utf16_bytes(pure_ko, true)
            ))
            .2,
            pure_ko
        );

        // Hangul U+AC00 ('가') in LE has even-index 0x00 bytes — container endianness must win.
        let ga_text = "가가가가가\nSteps: 5";
        assert_eq!(
            extract_exif_meta(&build_user_comment_tiff(
                false,
                &encode_utf16_bytes(ga_text, false)
            ))
            .2,
            ga_text
        );
    }

    #[test]
    fn split_enhanced_prompt_handles_case_insensitive_keys_and_multiline_separators() {
        let lowercase_prose = "1girl\nSteps: 20, size: 896x1152, enhanced prose here, model hash: abcd, sampler: euler, model: anima";
        let m1 = parse_universal(lowercase_prose);
        assert_eq!(m1.enhanced_prompt.as_deref(), Some("enhanced prose here"));
        assert_eq!(m1.sampler.as_deref(), Some("euler"));
        assert_eq!(m1.model.as_deref(), Some("anima"));

        let lowercase_no_prose =
            "1girl\nSteps: 20, size: 896x1152, model hash: abcd, sampler: euler, model: anima";
        let m2 = parse_universal(lowercase_no_prose);
        assert_eq!(m2.enhanced_prompt, None);
        assert_eq!(m2.sampler.as_deref(), Some("euler"));
        assert_eq!(m2.model.as_deref(), Some("anima"));

        let multiline =
            "1girl\nSteps: 20, size: 896x1152,\n별빛 소녀가 웃는다,\nsampler: euler,\nmodel: anima";
        let m3 = parse_universal(multiline);
        assert_eq!(m3.enhanced_prompt.as_deref(), Some("별빛 소녀가 웃는다"));
        assert_eq!(m3.sampler.as_deref(), Some("euler"));
        assert_eq!(m3.model.as_deref(), Some("anima"));
    }

    #[test]
    fn steps_inside_positive_prompt_does_not_drop_negative_prompt() {
        let raw1 = "1girl, Steps: 5\nNegative prompt: bad";
        let m1 = parse_universal(raw1);
        assert_eq!(m1.prompt.as_deref(), Some("1girl, Steps: 5"));
        assert_eq!(m1.negative_prompt.as_deref(), Some("bad"));
        assert_eq!(m1.steps, None);

        let raw2 = "1girl\nSteps: 5\nNegative prompt: bad hands\nSteps: 20, Model: anima";
        let m2 = parse_universal(raw2);
        assert_eq!(m2.prompt.as_deref(), Some("1girl\nSteps: 5"));
        assert_eq!(m2.negative_prompt.as_deref(), Some("bad hands"));
        assert_eq!(m2.steps, Some(20));
        assert_eq!(m2.model.as_deref(), Some("anima"));
    }

    #[test]
    fn extract_metadata_reads_webp_and_jpeg_dimensions_and_raw_utf16be_exif() {
        let dir = tempfile::tempdir().unwrap();

        // WebP with raw UTF-16BE UserComment and non-square dims
        let webp_path = dir.path().join("dims_be.webp");
        let wimg = image::RgbImage::new(64, 48);
        let raw_webp = webp::Encoder::from_rgb(wimg.as_raw(), 64, 48)
            .encode_simple(true, 75.0)
            .unwrap()
            .to_vec();
        let mut wp = WebP::from_bytes(raw_webp.into()).unwrap();
        let be_exif =
            build_user_comment_tiff(true, &encode_utf16_bytes("1girl, raw_be\nSteps: 14", true));
        wp.set_exif(Some(Bytes::from(be_exif)));
        std::fs::write(&webp_path, wp.encoder().bytes().as_ref()).unwrap();

        let wmeta = extract_metadata(&webp_path).unwrap();
        assert_eq!((wmeta.width, wmeta.height), (64, 48));
        assert_eq!(wmeta.metadata.prompt.as_deref(), Some("1girl, raw_be"));
        assert_eq!(wmeta.metadata.steps, Some(14));

        // JPEG with EXIF and non-square dims
        let jpg_path = dir.path().join("dims.jpg");
        let jimg = image::RgbImage::new(80, 40);
        let mut jpg_bytes = Vec::new();
        jimg.write_to(
            &mut std::io::Cursor::new(&mut jpg_bytes),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
        let mut jp = Jpeg::from_bytes(jpg_bytes.into()).unwrap();
        jp.set_exif(Some(Bytes::from(crate::convert::build_exif_bytes(
            "",
            "",
            "1girl, jpeg_ok\nSteps: 18",
        ))));
        std::fs::write(&jpg_path, jp.encoder().bytes().as_ref()).unwrap();

        let jmeta = extract_metadata(&jpg_path).unwrap();
        assert_eq!((jmeta.width, jmeta.height), (80, 40));
        assert_eq!(jmeta.metadata.prompt.as_deref(), Some("1girl, jpeg_ok"));
        assert_eq!(jmeta.metadata.steps, Some(18));
    }

    fn verified_png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(data);
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc.sum().to_be_bytes());
        out
    }

    fn valid_crc_png(chunks: &[(&str, &str)]) -> Vec<u8> {
        let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&16u32.to_be_bytes());
        ihdr[4..8].copy_from_slice(&16u32.to_be_bytes());
        ihdr[8] = 8; // bit depth
        ihdr[9] = 6; // RGBA
        png.extend(verified_png_chunk(b"IHDR", &ihdr));
        for (key, text) in chunks {
            let mut data = key.as_bytes().to_vec();
            data.push(0);
            data.extend_from_slice(text.as_bytes());
            png.extend(verified_png_chunk(b"tEXt", &data));
        }
        png.extend(verified_png_chunk(
            b"IDAT",
            &[0x78, 0x9c, 0x63, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01],
        ));
        png.extend(verified_png_chunk(b"IEND", &[]));
        png
    }

    #[test]
    fn read_metadata_verified_accepts_valid_png_jpeg_and_webp() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Valid PNG with metadata (and trailing iTXt after IDAT)
        let png_path = dir.path().join("valid.png");
        let mut png_bytes = vec![137, 80, 78, 71, 13, 10, 26, 10];
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&32u32.to_be_bytes());
        ihdr[4..8].copy_from_slice(&32u32.to_be_bytes());
        ihdr[8] = 8;
        ihdr[9] = 2;
        png_bytes.extend(verified_png_chunk(b"IHDR", &ihdr));
        png_bytes.extend(verified_png_chunk(b"IDAT", &[1, 2, 3, 4]));
        png_bytes.extend(verified_png_chunk(
            b"iTXt",
            &itxt("parameters", "1girl, verified\nSteps: 20", false, "", ""),
        ));
        png_bytes.extend(verified_png_chunk(b"IEND", &[]));
        std::fs::write(&png_path, png_bytes).unwrap();
        let pmeta = read_metadata_verified(&png_path).unwrap();
        assert_eq!(pmeta.prompt.as_deref(), Some("1girl, verified"));
        assert_eq!(pmeta.steps, Some(20));

        // Plain PNG with no text chunks is valid and returns empty metadata
        let plain_png = dir.path().join("plain.png");
        std::fs::write(&plain_png, valid_crc_png(&[])).unwrap();
        assert_eq!(read_metadata_verified(&plain_png).unwrap().prompt, None);

        // 2. Valid JPEG with EXIF
        let jpg_path = dir.path().join("valid.jpg");
        let jimg = image::RgbImage::new(16, 16);
        let mut jpg_bytes = Vec::new();
        jimg.write_to(
            &mut std::io::Cursor::new(&mut jpg_bytes),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
        let mut jp = Jpeg::from_bytes(jpg_bytes.into()).unwrap();
        jp.set_exif(Some(Bytes::from(crate::convert::build_exif_bytes(
            "",
            "",
            "1girl, jpeg_verified\nSteps: 12",
        ))));
        std::fs::write(&jpg_path, jp.encoder().bytes().as_ref()).unwrap();
        let jmeta = read_metadata_verified(&jpg_path).unwrap();
        assert_eq!(jmeta.prompt.as_deref(), Some("1girl, jpeg_verified"));
        assert_eq!(jmeta.steps, Some(12));

        // 3. Valid WebP with EXIF
        let webp_path = dir.path().join("valid.webp");
        let wimg = image::RgbImage::new(16, 16);
        let raw_webp = webp::Encoder::from_rgb(wimg.as_raw(), 16, 16)
            .encode_simple(true, 75.0)
            .unwrap()
            .to_vec();
        let mut wp = WebP::from_bytes(raw_webp.into()).unwrap();
        wp.set_exif(Some(Bytes::from(crate::convert::build_exif_bytes(
            "",
            "",
            "1girl, webp_verified\nSteps: 15",
        ))));
        std::fs::write(&webp_path, wp.encoder().bytes().as_ref()).unwrap();
        let wmeta = read_metadata_verified(&webp_path).unwrap();
        assert_eq!(wmeta.prompt.as_deref(), Some("1girl, webp_verified"));
        assert_eq!(wmeta.steps, Some(15));
    }

    #[test]
    fn read_metadata_verified_rejects_bad_crc_truncated_and_corrupt_files() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Bad CRC-32 on tEXt chunk (even though structure and IEND are intact)
        let bad_crc_path = dir.path().join("bad_crc.png");
        let mut bad_crc = vec![137, 80, 78, 71, 13, 10, 26, 10];
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&16u32.to_be_bytes());
        ihdr[4..8].copy_from_slice(&16u32.to_be_bytes());
        bad_crc.extend(verified_png_chunk(b"IHDR", &ihdr));
        let mut bad_text = verified_png_chunk(b"tEXt", b"parameters\0corrupt crc prompt");
        let last = bad_text.len() - 1;
        bad_text[last] ^= 0xFF;
        bad_crc.extend(bad_text);
        bad_crc.extend(verified_png_chunk(b"IDAT", &[1, 2, 3, 4]));
        bad_crc.extend(verified_png_chunk(b"IEND", &[]));
        std::fs::write(&bad_crc_path, &bad_crc).unwrap();
        let err = read_metadata_verified(&bad_crc_path).unwrap_err();
        assert!(err.contains("CRC"), "expected CRC error, got: {err}");

        // 2. Truncated PNG (mid-chunk) & PNG missing IEND & implausible chunk length
        let valid = valid_crc_png(&[("parameters", "1girl, test")]);
        let trunc_mid = dir.path().join("trunc_mid.png");
        std::fs::write(&trunc_mid, &valid[..40]).unwrap();
        assert!(read_metadata_verified(&trunc_mid).is_err());

        let no_iend = dir.path().join("no_iend.png");
        std::fs::write(&no_iend, &valid[..valid.len() - 12]).unwrap();
        assert!(read_metadata_verified(&no_iend).is_err());

        let bogus_len = dir.path().join("bogus_len.png");
        let mut bogus = vec![137, 80, 78, 71, 13, 10, 26, 10];
        bogus.extend(verified_png_chunk(b"IHDR", &ihdr));
        bogus.extend_from_slice(&0x7FFF_FFFFu32.to_be_bytes());
        bogus.extend_from_slice(b"tEXtparameters\0oops");
        std::fs::write(&bogus_len, bogus).unwrap();
        assert!(read_metadata_verified(&bogus_len).is_err());

        // 3. Truncated JPEG (missing EOI)
        let jimg = image::RgbImage::new(16, 16);
        let mut jpg_bytes = Vec::new();
        jimg.write_to(
            &mut std::io::Cursor::new(&mut jpg_bytes),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
        let trunc_jpg = dir.path().join("trunc.jpg");
        std::fs::write(&trunc_jpg, &jpg_bytes[..jpg_bytes.len() - 2]).unwrap();
        assert!(read_metadata_verified(&trunc_jpg).is_err());

        // 4. Truncated WebP (RIFF size exceeds file length)
        let wimg = image::RgbImage::new(16, 16);
        let mut raw_webp = webp::Encoder::from_rgb(wimg.as_raw(), 16, 16)
            .encode_simple(true, 75.0)
            .unwrap()
            .to_vec();
        let inflated = (u32::from_le_bytes([raw_webp[4], raw_webp[5], raw_webp[6], raw_webp[7]])
            + 512)
            .to_le_bytes();
        raw_webp[4..8].copy_from_slice(&inflated);
        let trunc_webp = dir.path().join("trunc.webp");
        std::fs::write(&trunc_webp, &raw_webp).unwrap();
        assert!(read_metadata_verified(&trunc_webp).is_err());

        // 5. Empty file and corrupt non-image bytes (even containing "parameters" text)
        let empty = dir.path().join("empty.png");
        std::fs::write(&empty, b"").unwrap();
        assert!(read_metadata_verified(&empty).is_err());

        let garbage = dir.path().join("garbage.png");
        std::fs::write(&garbage, b"NOT_AN_IMAGE parameters\0 1girl, secret").unwrap();
        assert!(read_metadata_verified(&garbage).is_err());
    }
}
