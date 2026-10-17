use std::fs;
use std::path::Path;
use serde::{Serialize, Deserialize};
use image::ImageFormat;
use img_parts::{Bytes, ImageEXIF};
use img_parts::png::{Png, PngChunk};
use img_parts::webp::WebP;
use exif::{Reader as ExifReader, Tag, Value, In};
use rayon::prelude::*;
use tauri::Manager;

/// Files converted at once. Each holds a whole decoded original (tens of MB for an upscale), the
/// same reason the thumbnailer caps its decodes.
const CONVERT_THREADS: usize = 4;

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct ConvertResult {
    pub converted: Vec<String>,
    pub skipped: Vec<String>,
    pub errors: Vec<String>,
}

// ─── EXIF construction ────────────────────────────────────────────────────────

fn write_ifd_entry(out: &mut Vec<u8>, tag: u16, typ: u16, count: u32, val: u32) {
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&typ.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&val.to_le_bytes());
}

/// Write an ASCII-type IFD entry. Values ≤ 4 bytes are stored inline (TIFF rule);
/// larger values are stored at `off` in the data area.
fn write_ascii_entry(out: &mut Vec<u8>, tag: u16, data: &[u8], off: u32) {
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // ASCII type
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    if data.len() <= 4 {
        let mut v = [0u8; 4];
        v[..data.len()].copy_from_slice(data);
        out.extend_from_slice(&v);
    } else {
        out.extend_from_slice(&off.to_le_bytes());
    }
}

/// Build a minimal TIFF/EXIF byte blob that matches piexif output format.
///
/// TIFF rule: if value size (count × bytes_per_type) ≤ 4, the value is stored
/// inline in the value/offset field (left-justified, null-padded). Otherwise
/// the field holds an absolute file offset to the data. This function handles
/// both cases so that empty or short workflow/prompt strings are stored correctly.
///
/// IFD0 tags (ascending order): ImageDescription(0x010E) Make(0x010F)
///   Software(0x0131) ExifIFDPointer(0x8769)
/// ExifIFD tag: UserComment(0x9286) = "ASCII\0\0\0" + parameters
pub fn build_exif_bytes(workflow: &str, prompt: &str, parameters: &str) -> Vec<u8> {
    let wf: Vec<u8> = { let mut v = workflow.as_bytes().to_vec(); v.push(0); v };
    let pr: Vec<u8> = { let mut v = prompt.as_bytes().to_vec(); v.push(0); v };
    let sw: &[u8] = b"ComfyUI\0"; // 8 bytes — always in data area
    let uc: Vec<u8> = { let mut v = b"ASCII\0\0\0".to_vec(); v.extend_from_slice(parameters.as_bytes()); v };

    // ASCII values ≤ 4 bytes go inline; larger go in the data area
    let wf_inline = wf.len() <= 4;
    let pr_inline = pr.len() <= 4;

    // IFD0 block: header(8) + count(2) + 4×entry(12) + next_ifd(4) = 62 bytes total
    let ifd0_end: u32 = 8 + 2 + 4 * 12 + 4; // = 62

    // Compute offsets for data-area items only
    let mut dptr = ifd0_end;
    let wf_off = if wf_inline { 0 } else { let o = dptr; dptr += wf.len() as u32; o };
    let pr_off = if pr_inline { 0 } else { let o = dptr; dptr += pr.len() as u32; o };
    let sw_off = { let o = dptr; dptr += sw.len() as u32; o };
    let ex_off = dptr; // ExifIFD starts here
    dptr += 2 + 12 + 4; // ExifIFD: count(2) + 1×entry(12) + next_ifd(4)
    let uc_off = dptr;

    let mut out: Vec<u8> = Vec::new();
    // TIFF header (little-endian "II")
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42u16.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes()); // IFD0 at offset 8

    out.extend_from_slice(&4u16.to_le_bytes()); // IFD0 entry count

    write_ascii_entry(&mut out, 0x010E, &wf, wf_off); // ImageDescription
    write_ascii_entry(&mut out, 0x010F, &pr, pr_off); // Make
    write_ascii_entry(&mut out, 0x0131, sw,  sw_off); // Software (always offset)
    write_ifd_entry(&mut out, 0x8769, 4, 1, ex_off); // ExifIFDPointer
    out.extend_from_slice(&0u32.to_le_bytes()); // next IFD = 0

    // Data area for IFD0
    if !wf_inline { out.extend_from_slice(&wf); }
    if !pr_inline { out.extend_from_slice(&pr); }
    out.extend_from_slice(sw);

    // ExifIFD: 1 entry
    out.extend_from_slice(&1u16.to_le_bytes());
    write_ifd_entry(&mut out, 0x9286, 7, uc.len() as u32, uc_off); // UserComment
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&uc);

    out
}

// ─── Metadata extraction ──────────────────────────────────────────────────────

/// Extract (workflow, prompt, parameters) from a PNG's text chunks.
///
/// All three chunk types, through the same reader the library indexes with. Reading `tEXt` alone
/// lost the metadata of every image whose prompt holds a character Latin-1 cannot spell — those
/// are written as `iTXt` — and the WebP came out with none.
pub fn extract_png_meta(buf: &[u8]) -> (String, String, String) {
    let chunks = crate::metadata::png_text_chunks(buf);
    let get = |key: &str| chunks.get(key).cloned().unwrap_or_default();
    (get("workflow"), get("prompt"), get("parameters"))
}

/// Extract (workflow, prompt, parameters) from raw EXIF bytes built by build_exif_bytes.
pub fn extract_exif_meta(data: &[u8]) -> (String, String, String) {
    let slice = if data.starts_with(b"Exif\0\0") { &data[6..] } else { data };
    let Ok(reader) = ExifReader::new().read_raw(slice.to_vec()) else {
        return Default::default();
    };

    let ascii = |tag: Tag| -> String {
        reader.get_field(tag, In::PRIMARY).map(|f| match &f.value {
            Value::Ascii(v) => {
                let raw: Vec<u8> = v.iter().flat_map(|s| s.iter().copied()).collect();
                String::from_utf8_lossy(&raw).trim_end_matches('\0').to_string()
            },
            Value::Byte(b) => String::from_utf8_lossy(b).trim_end_matches('\0').to_string(),
            _ => String::new(),
        }).unwrap_or_default()
    };

    let workflow   = ascii(Tag::ImageDescription);
    let prompt     = ascii(Tag::Make);
    let parameters = reader.get_field(Tag::UserComment, In::PRIMARY)
        .and_then(|f| match &f.value {
            Value::Undefined(b, _) => {
                let content = if b.len() >= 8 && b[..8].starts_with(b"ASCII\0\0\0") {
                    &b[8..]
                } else { b.as_slice() };
                Some(String::from_utf8_lossy(content).trim_end_matches('\0').to_string())
            },
            _ => None,
        }).unwrap_or_default();

    (workflow, prompt, parameters)
}

// ─── PNG chunk builder ────────────────────────────────────────────────────────

/// A text chunk for `value`: `tEXt` when it is plain ASCII (what ComfyUI and A1111 write),
/// otherwise `iTXt`, the chunk PNG has for UTF-8 — `tEXt` is Latin-1, and UTF-8 bytes put there
/// come back as mojibake in every reader that follows the spec.
fn png_text_chunk(key: &str, value: &str) -> PngChunk {
    let mut data = Vec::with_capacity(key.len() + 5 + value.len());
    data.extend_from_slice(key.as_bytes());
    data.push(0);
    if value.is_ascii() {
        data.extend_from_slice(value.as_bytes());
        return PngChunk::new(*b"tEXt", Bytes::from(data));
    }
    data.extend_from_slice(&[0, 0]); // uncompressed, method 0
    data.push(0); // no language tag
    data.push(0); // no translated keyword
    data.extend_from_slice(value.as_bytes());
    PngChunk::new(*b"iTXt", Bytes::from(data))
}

// ─── Core conversion logic ────────────────────────────────────────────────────

/// `img` as WebP: lossless, or lossy at `quality` (1–100). The `image` crate only writes lossless
/// WebP, which is why the quality setting used to change nothing — every file came out lossless,
/// several times the size the slider promised.
fn encode_webp(img: &image::DynamicImage, quality: u8, lossless: bool) -> Result<Vec<u8>, String> {
    let (w, h) = (img.width(), img.height());
    // Lossless ignores the quality for the image itself; 75 is libwebp's default effort.
    let quality = if lossless { 75.0 } else { quality.clamp(1, 100) as f32 };
    let encoded = if img.color().has_alpha() {
        let rgba = img.to_rgba8();
        webp::Encoder::from_rgba(rgba.as_raw(), w, h).encode_simple(lossless, quality)
    } else {
        let rgb = img.to_rgb8();
        webp::Encoder::from_rgb(rgb.as_raw(), w, h).encode_simple(lossless, quality)
    };
    encoded.map(|m| m.to_vec()).map_err(|e| format!("WebP encoding failed: {e:?}"))
}

/// Write `bytes` beside `dst` and move them into place, with `src`'s timestamps. The converted copy
/// keeps the original's place in a library sorted by date — the way Shrink keeps it — instead of
/// jumping to the top as the newest image; and a failed write leaves nothing behind.
fn write_beside(dst: &Path, tmp_ext: &str, bytes: &[u8], src_meta: &fs::Metadata) -> Result<(), String> {
    let tmp = dst.with_extension(tmp_ext);
    let written = fs::write(&tmp, bytes).map_err(|e| e.to_string()).and_then(|_| {
        if let (Ok(accessed), Ok(modified)) = (src_meta.accessed(), src_meta.modified()) {
            if let Ok(file) = fs::File::options().write(true).open(&tmp) {
                let _ = file.set_times(fs::FileTimes::new().set_accessed(accessed).set_modified(modified));
            }
        }
        fs::rename(&tmp, dst).map_err(|e| e.to_string())
    });
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

pub fn do_convert_to_webp(src: &Path, dst: &Path, quality: u8, lossless: bool) -> Result<(), String> {
    let src_meta = fs::metadata(src).map_err(|e| e.to_string())?;
    let buf = fs::read(src).map_err(|e| e.to_string())?;
    let (workflow, prompt, parameters) = extract_png_meta(&buf);

    let img = image::load_from_memory(&buf).map_err(|e| e.to_string())?;
    drop(buf);
    let webp_buf = encode_webp(&img, quality, lossless)?;
    drop(img);

    let mut webp = WebP::from_bytes(webp_buf.into()).map_err(|e| e.to_string())?;
    webp.set_exif(Some(Bytes::from(build_exif_bytes(&workflow, &prompt, &parameters))));

    write_beside(dst, "webp_tmp", webp.encoder().bytes().as_ref(), &src_meta)
}

pub fn do_convert_to_png(src: &Path, dst: &Path) -> Result<(), String> {
    let src_meta = fs::metadata(src).map_err(|e| e.to_string())?;
    let buf = fs::read(src).map_err(|e| e.to_string())?;
    let webp = WebP::from_bytes(buf.clone().into()).map_err(|e| e.to_string())?;
    let (workflow, prompt, parameters) = webp.exif()
        .map(|e| extract_exif_meta(e.as_ref()))
        .unwrap_or_default();

    let img = image::load_from_memory(&buf).map_err(|e| e.to_string())?;
    let mut png_buf = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png_buf), ImageFormat::Png)
        .map_err(|e| e.to_string())?;

    // Inject text chunks in ComfyUI-expected order: parameters → prompt → workflow
    let mut png = Png::from_bytes(png_buf.into()).map_err(|e| e.to_string())?;
    let mut idx = 1usize; // insert after IHDR (index 0)
    if !parameters.is_empty() { png.chunks_mut().insert(idx, png_text_chunk("parameters", &parameters)); idx += 1; }
    if !prompt.is_empty()     { png.chunks_mut().insert(idx, png_text_chunk("prompt",     &prompt));     idx += 1; }
    if !workflow.is_empty()   { png.chunks_mut().insert(idx, png_text_chunk("workflow",   &workflow));   let _ = idx + 1; }

    write_beside(dst, "png_tmp", png.encoder().bytes().as_ref(), &src_meta)
}

/// What became of one file.
enum Converted {
    /// Written to `dst`. `deleted`: the original is gone too. `note`: it was to be deleted and
    /// could not be.
    Done { dst: String, deleted: bool, note: Option<String> },
    Skipped(String),
    Failed(String),
}

/// Convert every file of `paths` whose extension is `from`, a few at a time.
///
/// Only that extension is touched: these commands can delete what they read, and nothing but an
/// image of the right kind should ever be within their reach.
fn convert_all(
    paths: &[String],
    from: &str,
    to: &str,
    delete_original: bool,
    convert: impl Fn(&Path, &Path) -> Result<(), String> + Sync,
) -> (ConvertResult, Vec<String>) {
    let one = |p: &String| -> Converted {
        let src = Path::new(p);
        let ext_ok = src.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case(from));
        if !ext_ok { return Converted::Failed(format!("Not a .{from} file: {p}")); }
        // Picked anywhere by the user, so not held to the open folder — but never a link or a
        // file in a system folder, since the original may be deleted.
        if let Err(e) = crate::scanner::check_picked_file(p) { return Converted::Failed(e); }
        let dst = src.with_extension(to);
        if dst.exists() { return Converted::Skipped(dst.to_string_lossy().to_string()); }
        match convert(src, &dst) {
            Ok(()) => {
                let removed = if delete_original { Some(fs::remove_file(src)) } else { None };
                Converted::Done {
                    dst: dst.to_string_lossy().to_string(),
                    deleted: matches!(removed, Some(Ok(()))),
                    note: match removed {
                        Some(Err(e)) => Some(format!("{p}: converted, but the original could not be deleted ({e})")),
                        _ => None,
                    },
                }
            }
            Err(e) => Converted::Failed(format!("{p}: {e}")),
        }
    };
    let outcomes: Vec<Converted> = match rayon::ThreadPoolBuilder::new().num_threads(CONVERT_THREADS).build() {
        Ok(pool) => pool.install(|| paths.par_iter().map(one).collect()),
        Err(_) => paths.iter().map(one).collect(),
    };

    let mut res = ConvertResult::default();
    let mut deleted = Vec::new();
    for (p, outcome) in paths.iter().zip(outcomes) {
        match outcome {
            Converted::Done { dst, deleted: gone, note } => {
                if gone { deleted.push(p.clone()); }
                if let Some(note) = note { res.errors.push(note); }
                res.converted.push(dst);
            }
            Converted::Skipped(dst) => res.skipped.push(dst),
            Converted::Failed(e) => res.errors.push(e),
        }
    }
    (res, deleted)
}

/// The originals a conversion deleted leave the library index with them, instead of lingering
/// as rows for files that are gone until some later scan of their folder notices.
fn forget_deleted(app: &tauri::AppHandle, deleted: &[String]) {
    if deleted.is_empty() { return; }
    let state = app.state::<crate::db::DbState>();
    let guard = state.0.lock().unwrap();
    if let Some(db) = guard.as_ref() {
        if let Err(e) = db.delete_images(deleted) {
            log::warn!("Converted originals stayed in the index: {}", e);
        }
    }
}

// ─── Tauri commands ───────────────────────────────────────────────────────────

/// Async and on a blocking thread: a sync command runs on the main thread, and encoding a folder
/// of images there froze the whole window until the last one was done.
#[tauri::command]
pub async fn convert_to_webp(
    app_handle: tauri::AppHandle,
    paths: Vec<String>,
    quality: u8,
    lossless: bool,
    delete_original: bool,
) -> Result<ConvertResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (res, deleted) = convert_all(&paths, "png", "webp", delete_original, |src, dst| do_convert_to_webp(src, dst, quality, lossless));
        forget_deleted(&app_handle, &deleted);
        res
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn convert_to_png(
    app_handle: tauri::AppHandle,
    paths: Vec<String>,
    delete_original: bool,
) -> Result<ConvertResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (res, deleted) = convert_all(&paths, "webp", "png", delete_original, do_convert_to_png);
        forget_deleted(&app_handle, &deleted);
        res
    })
    .await
    .map_err(|e| e.to_string())
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn test_file(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent().unwrap()
            .join("test")
            .join(name)
    }

    #[test]
    fn test_exif_build_and_parse_roundtrip() {
        let wf = r#"{"1":{"class_type":"CLIPTextEncode","inputs":{"text":"a beautiful landscape, mountains"}}}"#;
        let pr = r#"{"1":{"inputs":{"text":"a beautiful landscape, mountains"}}}"#;
        let pa = "a beautiful landscape, mountains\nNegative prompt: blurry, low quality\nSteps: 20, Sampler: euler_a, CFG scale: 7, Seed: 12345";

        let exif = build_exif_bytes(wf, pr, pa);
        let (wf2, pr2, pa2) = extract_exif_meta(&exif);
        assert_eq!(wf, wf2, "workflow roundtrip via EXIF");
        assert_eq!(pr, pr2, "prompt roundtrip via EXIF");
        assert_eq!(pa, pa2, "parameters roundtrip via EXIF");
    }

    #[test]
    fn test_exif_empty_fields() {
        let exif = build_exif_bytes("", "", "");
        let (wf, pr, pa) = extract_exif_meta(&exif);
        assert_eq!("", wf);
        assert_eq!("", pr);
        assert_eq!("", pa);
    }

    fn roundtrip(png_name: &str) {
        let png_path = test_file(png_name);
        if !png_path.exists() {
            eprintln!("SKIP (not found): {:?}", png_path);
            return;
        }
        let stem = png_path.file_stem().unwrap().to_string_lossy().to_string();
        let dir  = png_path.parent().unwrap();
        let webp_path     = dir.join(format!("{stem}_cvtest.webp"));
        let png_restored  = dir.join(format!("{stem}_cvtest.png"));

        let orig_buf = fs::read(&png_path).unwrap();
        let (orig_wf, orig_pr, orig_pa) = extract_png_meta(&orig_buf);
        println!("[{png_name}] wf={} pr={} pa={} bytes",
            orig_wf.len(), orig_pr.len(), orig_pa.len());
        // At least one metadata field must be present for a real ComfyUI image
        assert!(
            orig_wf.len() + orig_pr.len() + orig_pa.len() > 0,
            "{png_name}: no ComfyUI metadata found in source PNG"
        );

        // PNG → WebP
        do_convert_to_webp(&png_path, &webp_path, 85, false)
            .unwrap_or_else(|e| panic!("PNG→WebP failed for {png_name}: {e}"));
        assert!(webp_path.exists());

        // Check EXIF preserved in WebP
        let webp_buf = fs::read(&webp_path).unwrap();
        let webp = WebP::from_bytes(webp_buf.into()).unwrap();
        let exif = webp.exif().expect("no EXIF in converted WebP");
        let (wf2, pr2, pa2) = extract_exif_meta(exif.as_ref());
        assert_eq!(orig_wf, wf2, "workflow in WebP EXIF [{png_name}]");
        assert_eq!(orig_pr, pr2, "prompt in WebP EXIF [{png_name}]");
        assert_eq!(orig_pa, pa2, "parameters in WebP EXIF [{png_name}]");

        // WebP → PNG
        do_convert_to_png(&webp_path, &png_restored)
            .unwrap_or_else(|e| panic!("WebP→PNG failed for {png_name}: {e}"));
        assert!(png_restored.exists());

        // Check metadata restored in PNG tEXt chunks
        let restored_buf = fs::read(&png_restored).unwrap();
        let (wf3, pr3, pa3) = extract_png_meta(&restored_buf);
        assert_eq!(orig_wf, wf3, "workflow in restored PNG [{png_name}]");
        assert_eq!(orig_pr, pr3, "prompt in restored PNG [{png_name}]");
        assert_eq!(orig_pa, pa3, "parameters in restored PNG [{png_name}]");

        let _ = fs::remove_file(&webp_path);
        let _ = fs::remove_file(&png_restored);
        println!("[{png_name}] PASS");
    }

    /// A PNG of noise (so lossy and lossless differ in size) carrying `parameters` and a graph.
    fn noisy_png(dir: &Path, name: &str, parameters: &str) -> PathBuf {
        let mut img = image::RgbImage::new(256, 256);
        let mut seed = 1u32;
        for p in img.pixels_mut() {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *p = image::Rgb([(seed >> 24) as u8, (seed >> 16) as u8, (seed >> 8) as u8]);
        }
        let mut buf = Vec::new();
        image::DynamicImage::ImageRgb8(img).write_to(&mut std::io::Cursor::new(&mut buf), ImageFormat::Png).unwrap();
        let mut png = Png::from_bytes(buf.into()).unwrap();
        png.chunks_mut().insert(1, png_text_chunk("parameters", parameters));
        png.chunks_mut().insert(2, png_text_chunk("prompt", r#"{"1":{"inputs":{"text":"1girl"}}}"#));
        let path = dir.join(name);
        fs::write(&path, png.encoder().bytes().as_ref()).unwrap();
        path
    }

    fn webp_params(path: &Path) -> String {
        let webp = WebP::from_bytes(fs::read(path).unwrap().into()).unwrap();
        extract_exif_meta(webp.exif().expect("no EXIF").as_ref()).2
    }

    const PARAMS: &str = "1girl, 별빛, smile\nNegative prompt: bad hands\nSteps: 28";

    /// The slider used to be ignored: every file came out lossless.
    #[test]
    fn lossy_quality_is_applied_and_the_metadata_survives() {
        let dir = tempfile::tempdir().unwrap();
        let src = noisy_png(dir.path(), "a.png", PARAMS);
        let lossy = dir.path().join("lossy.webp");
        let lossless = dir.path().join("lossless.webp");
        do_convert_to_webp(&src, &lossy, 50, false).unwrap();
        do_convert_to_webp(&src, &lossless, 50, true).unwrap();

        let (lossy_bytes, lossless_bytes) = (fs::read(&lossy).unwrap(), fs::read(&lossless).unwrap());
        assert!(lossy_bytes.windows(4).any(|w| w == b"VP8 "), "lossy output is a VP8 stream");
        assert!(lossless_bytes.windows(4).any(|w| w == b"VP8L"), "lossless output is a VP8L stream");
        assert!(lossy_bytes.len() * 2 < lossless_bytes.len(), "{} vs {}", lossy_bytes.len(), lossless_bytes.len());
        // Both still decode, at full size.
        assert_eq!(image::load_from_memory(&lossy_bytes).unwrap().width(), 256);
        assert_eq!(webp_params(&lossy), PARAMS);
        assert_eq!(webp_params(&lossless), PARAMS);
    }

    /// `parameters` holding Korean lands in `iTXt`; reading `tEXt` alone used to drop it, and
    /// writing it back as `tEXt` turned it into mojibake for any spec-following reader.
    #[test]
    fn non_ascii_parameters_survive_the_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let src = noisy_png(dir.path(), "a.png", PARAMS);
        assert_eq!(extract_png_meta(&fs::read(&src).unwrap()).2, PARAMS);

        let webp = dir.path().join("a.webp");
        let back = dir.path().join("back.png");
        do_convert_to_webp(&src, &webp, 90, false).unwrap();
        do_convert_to_png(&webp, &back).unwrap();

        let restored = fs::read(&back).unwrap();
        let (_, prompt, parameters) = extract_png_meta(&restored);
        assert_eq!(parameters, PARAMS);
        assert_eq!(prompt, r#"{"1":{"inputs":{"text":"1girl"}}}"#);
        let png = Png::from_bytes(restored.into()).unwrap();
        let kind_of = |key: &str| png.chunks().iter()
            .find(|c| c.contents().starts_with(format!("{key}\0").as_bytes()))
            .map(|c| c.kind());
        assert_eq!(kind_of("parameters"), Some(*b"iTXt"));
        assert_eq!(kind_of("prompt"), Some(*b"tEXt"), "ASCII stays in tEXt, as ComfyUI writes it");
    }

    #[test]
    fn the_converted_copy_keeps_the_originals_timestamp() {
        let dir = tempfile::tempdir().unwrap();
        let src = noisy_png(dir.path(), "a.png", PARAMS);
        let stamp = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        fs::File::options().write(true).open(&src).unwrap()
            .set_times(fs::FileTimes::new().set_accessed(stamp).set_modified(stamp)).unwrap();
        let dst = dir.path().join("a.webp");
        do_convert_to_webp(&src, &dst, 80, false).unwrap();
        assert_eq!(fs::metadata(&dst).unwrap().modified().unwrap(), stamp);
        assert!(!dir.path().join("a.webp_tmp").exists());
    }

    /// These commands delete what they read, so nothing but the source type is within reach.
    #[test]
    fn only_the_source_type_is_converted_or_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let png = noisy_png(dir.path(), "a.png", PARAMS);
        let notes = dir.path().join("notes.txt");
        fs::write(&notes, "keep me").unwrap();
        let paths = vec![png.to_string_lossy().to_string(), notes.to_string_lossy().to_string()];

        let (res, deleted) = convert_all(&paths, "png", "webp", true, |s, d| do_convert_to_webp(s, d, 80, false));
        assert_eq!(res.converted.len(), 1);
        assert_eq!(deleted, vec![paths[0].clone()]);
        assert!(!png.exists() && dir.path().join("a.webp").exists());
        assert_eq!(fs::read_to_string(&notes).unwrap(), "keep me");
        assert!(res.errors.iter().any(|e| e.contains("Not a .png file")), "{:?}", res.errors);

        // Again: the source is gone now; and an existing output is skipped, never overwritten.
        let again = noisy_png(dir.path(), "b.png", PARAMS);
        fs::write(dir.path().join("b.webp"), b"already here").unwrap();
        let (res, deleted) = convert_all(
            &[paths[0].clone(), again.to_string_lossy().to_string()], "png", "webp", true,
            |s, d| do_convert_to_webp(s, d, 80, false),
        );
        assert!(deleted.is_empty());
        assert_eq!(res.skipped.len(), 1);
        assert!(again.exists(), "a skipped file is not deleted");
        assert_eq!(fs::read(dir.path().join("b.webp")).unwrap(), b"already here");
    }

    #[test]
    fn test_roundtrip_timestamp_png() {
        roundtrip("2026-02-06_165524_00003.png");
    }

    #[test]
    fn test_roundtrip_hash_png() {
        roundtrip("30628fdff2b4b4767f6b27927de6c9f0a52789468fd1fc5bcd07ab0fd7c09b28.png");
    }

    #[test]
    fn test_roundtrip_zit_png() {
        roundtrip("zit__00095_.png");
    }
}
