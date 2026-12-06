//! Lossless/lossy PNG <-> WebP conversion with symmetric EXIF & PNG chunk preservation.

use std::fs;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use image::ImageFormat;
use img_parts::webp::WebP;
use img_parts::{Bytes, ImageEXIF};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::db::DbState;
use crate::metadata::{extract_webp_exif_bytes, png_text_chunks};
use crate::paths::{check_picked_file, normalize_path};

pub use crate::metadata::extract_exif_meta;

const CONVERT_THREADS: usize = 4;
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn convert_pool() -> Option<&'static rayon::ThreadPool> {
    static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(CONVERT_THREADS)
            .thread_name(|i| format!("comfy-convert-{i}"))
            .build()
            .ok()
    })
    .as_ref()
}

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

/// Build a minimal little-endian TIFF/EXIF byte blob carrying `ImageDescription` (`workflow`),
/// `Make` (`prompt`), `Software`, and `UserComment` (`parameters`).
///
/// Uses `"ASCII\0\0\0"` when `parameters` is pure ASCII, and `"UNICODE\0"` + UTF-16LE when it
/// contains non-ASCII characters so external EXIF readers and [`extract_exif_meta`] match.
pub fn build_exif_bytes(workflow: &str, prompt: &str, parameters: &str) -> Vec<u8> {
    let wf: Vec<u8> = {
        let mut v = workflow.as_bytes().to_vec();
        v.push(0);
        v
    };
    let pr: Vec<u8> = {
        let mut v = prompt.as_bytes().to_vec();
        v.push(0);
        v
    };
    let sw: &[u8] = b"ComfyUI\0";
    let uc: Vec<u8> = if parameters.is_ascii() {
        let mut v = b"ASCII\0\0\0".to_vec();
        v.extend_from_slice(parameters.as_bytes());
        v
    } else {
        let mut v = b"UNICODE\0".to_vec();
        for unit in parameters.encode_utf16() {
            v.extend_from_slice(&unit.to_le_bytes());
        }
        v
    };

    let wf_inline = wf.len() <= 4;
    let pr_inline = pr.len() <= 4;
    let ifd0_end: u32 = 8 + 2 + 4 * 12 + 4;

    let mut dptr = ifd0_end;
    let wf_off = if wf_inline {
        0
    } else {
        let o = dptr;
        dptr += wf.len() as u32;
        o
    };
    let pr_off = if pr_inline {
        0
    } else {
        let o = dptr;
        dptr += pr.len() as u32;
        o
    };
    let sw_off = {
        let o = dptr;
        dptr += sw.len() as u32;
        o
    };
    let ex_off = dptr;
    dptr += 2 + 12 + 4;
    let uc_off = dptr;

    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42u16.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());

    out.extend_from_slice(&4u16.to_le_bytes());
    write_ascii_entry(&mut out, 0x010E, &wf, wf_off);
    write_ascii_entry(&mut out, 0x010F, &pr, pr_off);
    write_ascii_entry(&mut out, 0x0131, sw, sw_off);
    write_ifd_entry(&mut out, 0x8769, 4, 1, ex_off);
    out.extend_from_slice(&0u32.to_le_bytes());

    if !wf_inline {
        out.extend_from_slice(&wf);
    }
    if !pr_inline {
        out.extend_from_slice(&pr);
    }
    out.extend_from_slice(sw);

    out.extend_from_slice(&1u16.to_le_bytes());
    write_ifd_entry(&mut out, 0x9286, 7, uc.len() as u32, uc_off);
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&uc);

    out
}

// ─── Metadata extraction & PNG chunk emission ─────────────────────────────────

/// Extract `(workflow, prompt, parameters)` from a PNG's text chunks (zero-copy walk).
pub fn extract_png_meta(buf: &[u8]) -> (String, String, String) {
    let chunks = png_text_chunks(buf);
    let get = |key: &str| chunks.get(key).cloned().unwrap_or_default();
    (get("workflow"), get("prompt"), get("parameters"))
}

fn write_png_chunk_raw(out: &mut impl Write, kind: &[u8; 4], data: &[u8]) -> std::io::Result<()> {
    let mut crc = flate2::Crc::new();
    crc.update(kind);
    crc.update(data);
    out.write_all(&(data.len() as u32).to_be_bytes())?;
    out.write_all(kind)?;
    out.write_all(data)?;
    out.write_all(&crc.sum().to_be_bytes())
}

fn write_png_text_chunk(out: &mut impl Write, key: &str, value: &str) -> std::io::Result<()> {
    let mut data = Vec::with_capacity(key.len() + 5 + value.len());
    data.extend_from_slice(key.as_bytes());
    data.push(0);
    if value.is_ascii() {
        data.extend_from_slice(value.as_bytes());
        return write_png_chunk_raw(out, b"tEXt", &data);
    }
    data.extend_from_slice(&[0, 0]);
    data.push(0);
    data.push(0);
    data.extend_from_slice(value.as_bytes());
    write_png_chunk_raw(out, b"iTXt", &data)
}

// ─── Core conversion logic ────────────────────────────────────────────────────

fn encode_webp(img: &image::DynamicImage, quality: u8, lossless: bool) -> Result<Vec<u8>, String> {
    let (w, h) = (img.width(), img.height());
    let quality = if lossless {
        75.0
    } else {
        quality.clamp(1, 100) as f32
    };
    let encoded = if img.color().has_alpha() {
        let rgba = img.to_rgba8();
        webp::Encoder::from_rgba(rgba.as_raw(), w, h).encode_simple(lossless, quality)
    } else {
        let rgb = img.to_rgb8();
        webp::Encoder::from_rgb(rgb.as_raw(), w, h).encode_simple(lossless, quality)
    };
    encoded
        .map(|m| m.to_vec())
        .map_err(|e| format!("WebP encoding failed: {e:?}"))
}

fn unique_tmp_path(dst: &Path, label: &str) -> std::path::PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    dst.with_extension(format!("{label}.{}.{}.tmp", std::process::id(), seq))
}

fn apply_timestamps_and_rename(
    tmp: &Path,
    dst: &Path,
    src_meta: &fs::Metadata,
) -> Result<(), String> {
    if let (Ok(accessed), Ok(modified)) = (src_meta.accessed(), src_meta.modified()) {
        if let Ok(file) = fs::File::options().write(true).open(tmp) {
            let _ = file.set_times(
                fs::FileTimes::new()
                    .set_accessed(accessed)
                    .set_modified(modified),
            );
        }
    }
    fs::rename(tmp, dst).map_err(|e| e.to_string())
}

fn write_beside(
    dst: &Path,
    label: &str,
    bytes: &[u8],
    src_meta: &fs::Metadata,
) -> Result<(), String> {
    let tmp = unique_tmp_path(dst, label);
    let written = (|| -> Result<(), String> {
        let mut file = fs::File::create(&tmp).map_err(|e| e.to_string())?;
        file.write_all(bytes).map_err(|e| e.to_string())?;
        file.flush().map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        drop(file);
        apply_timestamps_and_rename(&tmp, dst, src_meta)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

pub fn do_convert_to_webp(
    src: &Path,
    dst: &Path,
    quality: u8,
    lossless: bool,
) -> Result<(), String> {
    let src_meta = fs::metadata(src).map_err(|e| e.to_string())?;
    let buf = fs::read(src).map_err(|e| e.to_string())?;
    let (workflow, prompt, parameters) = extract_png_meta(&buf);

    let img = image::load_from_memory(&buf).map_err(|e| e.to_string())?;
    drop(buf);
    let webp_buf = encode_webp(&img, quality, lossless)?;
    drop(img);

    let mut webp = WebP::from_bytes(webp_buf.into()).map_err(|e| e.to_string())?;
    webp.set_exif(Some(Bytes::from(build_exif_bytes(
        &workflow,
        &prompt,
        &parameters,
    ))));

    write_beside(dst, "webp_tmp", webp.encoder().bytes().as_ref(), &src_meta)
}

pub fn do_convert_to_png(src: &Path, dst: &Path) -> Result<(), String> {
    let src_meta = fs::metadata(src).map_err(|e| e.to_string())?;
    let buf = fs::read(src).map_err(|e| e.to_string())?;
    let (workflow, prompt, parameters) = extract_webp_exif_bytes(&buf)
        .map(extract_exif_meta)
        .unwrap_or_default();

    let img = image::load_from_memory(&buf).map_err(|e| e.to_string())?;
    drop(buf);

    let mut png_buf = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png_buf), ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    drop(img);

    // Find end of IHDR chunk (signature 8 + len 4 + kind 4 + ihdr_len + crc 4) and stream
    // directly to disk with text chunks injected right after IHDR — zero PNG re-parse/copy.
    let after_ihdr = if png_buf.len() >= 24 && &png_buf[12..16] == b"IHDR" {
        let ihdr_len =
            u32::from_be_bytes([png_buf[8], png_buf[9], png_buf[10], png_buf[11]]) as usize;
        let end = 16 + ihdr_len + 4;
        if end <= png_buf.len() {
            end
        } else {
            return Err("Encoded PNG header is malformed".to_string());
        }
    } else {
        return Err("Encoded PNG missing IHDR".to_string());
    };

    let tmp = unique_tmp_path(dst, "png_tmp");
    let written = (|| -> Result<(), String> {
        let file = fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut out = BufWriter::new(file);
        out.write_all(&png_buf[..after_ihdr])
            .map_err(|e| e.to_string())?;
        if !parameters.is_empty() {
            write_png_text_chunk(&mut out, "parameters", &parameters).map_err(|e| e.to_string())?;
        }
        if !prompt.is_empty() {
            write_png_text_chunk(&mut out, "prompt", &prompt).map_err(|e| e.to_string())?;
        }
        if !workflow.is_empty() {
            write_png_text_chunk(&mut out, "workflow", &workflow).map_err(|e| e.to_string())?;
        }
        out.write_all(&png_buf[after_ihdr..])
            .map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        out.into_inner()
            .map_err(|e| e.to_string())?
            .sync_all()
            .map_err(|e| e.to_string())?;
        apply_timestamps_and_rename(&tmp, dst, &src_meta)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

enum Converted {
    Done {
        dst: String,
        deleted: bool,
        note: Option<String>,
    },
    Skipped(String),
    Failed(String),
}

pub fn convert_all(
    paths: &[String],
    from: &str,
    to: &str,
    delete_original: bool,
    convert: impl Fn(&Path, &Path) -> Result<(), String> + Sync,
) -> (ConvertResult, Vec<String>) {
    let one = |p: &String| -> Converted {
        let src = Path::new(p);
        let ext_ok = src
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case(from));
        if !ext_ok {
            return Converted::Failed(format!("Not a .{from} file: {p}"));
        }
        if let Err(e) = check_picked_file(src) {
            return Converted::Failed(e);
        }
        let dst = src.with_extension(to);
        let dst_norm = normalize_path(&dst.to_string_lossy());
        if dst.exists() {
            return Converted::Skipped(dst_norm);
        }
        match convert(src, &dst) {
            Ok(()) => {
                let removed = if delete_original {
                    Some(fs::remove_file(src))
                } else {
                    None
                };
                Converted::Done {
                    dst: dst_norm,
                    deleted: matches!(removed, Some(Ok(()))),
                    note: match removed {
                        Some(Err(e)) => Some(format!(
                            "{p}: converted, but the original could not be deleted ({e})"
                        )),
                        _ => None,
                    },
                }
            }
            Err(e) => Converted::Failed(format!("{p}: {e}")),
        }
    };

    let outcomes: Vec<Converted> = match convert_pool() {
        Some(pool) => pool.install(|| paths.par_iter().map(one).collect()),
        None => paths.iter().map(one).collect(),
    };

    let mut res = ConvertResult::default();
    let mut deleted = Vec::new();
    for (p, outcome) in paths.iter().zip(outcomes) {
        match outcome {
            Converted::Done {
                dst,
                deleted: gone,
                note,
            } => {
                if gone {
                    deleted.push(p.clone());
                }
                if let Some(note) = note {
                    res.errors.push(note);
                }
                res.converted.push(dst);
            }
            Converted::Skipped(dst) => res.skipped.push(dst),
            Converted::Failed(e) => res.errors.push(e),
        }
    }
    (res, deleted)
}

fn forget_deleted(db: Option<&DbState>, deleted: &[String]) {
    if deleted.is_empty() {
        return;
    }
    let Some(db) = db else {
        return;
    };
    if let Err(e) = db.write(|conn| conn.delete_images(deleted).map_err(|e| e.to_string())) {
        log::warn!("Converted originals stayed in the index: {}", e);
    }
}

pub fn convert_to_webp_batch(
    db: Option<&DbState>,
    paths: &[String],
    quality: u8,
    lossless: bool,
    delete_original: bool,
) -> ConvertResult {
    let (res, deleted) = convert_all(paths, "png", "webp", delete_original, |src, dst| {
        do_convert_to_webp(src, dst, quality, lossless)
    });
    forget_deleted(db, &deleted);
    res
}

pub fn convert_to_png_batch(
    db: Option<&DbState>,
    paths: &[String],
    delete_original: bool,
) -> ConvertResult {
    let (res, deleted) = convert_all(paths, "webp", "png", delete_original, do_convert_to_png);
    forget_deleted(db, &deleted);
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use img_parts::png::{Png, PngChunk};
    use std::path::PathBuf;

    fn test_file(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("test")
            .join(name)
    }

    fn png_text_chunk(key: &str, value: &str) -> PngChunk {
        let mut data = Vec::with_capacity(key.len() + 5 + value.len());
        data.extend_from_slice(key.as_bytes());
        data.push(0);
        if value.is_ascii() {
            data.extend_from_slice(value.as_bytes());
            return PngChunk::new(*b"tEXt", Bytes::from(data));
        }
        data.extend_from_slice(&[0, 0]);
        data.push(0);
        data.push(0);
        data.extend_from_slice(value.as_bytes());
        PngChunk::new(*b"iTXt", Bytes::from(data))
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
    fn test_exif_unicode_roundtrip() {
        let pa = "1girl, 별빛\nNegative prompt: 나쁜 손\nSteps: 28";
        let exif = build_exif_bytes("{}", "{}", pa);
        assert!(exif.windows(8).any(|w| w == b"UNICODE\0"));
        let (_, _, pa2) = extract_exif_meta(&exif);
        assert_eq!(pa, pa2);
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
        let dir = png_path.parent().unwrap();
        let webp_path = dir.join(format!("{stem}_cvtest.webp"));
        let png_restored = dir.join(format!("{stem}_cvtest.png"));

        let orig_buf = fs::read(&png_path).unwrap();
        let (orig_wf, orig_pr, orig_pa) = extract_png_meta(&orig_buf);
        assert!(
            orig_wf.len() + orig_pr.len() + orig_pa.len() > 0,
            "{png_name}: no ComfyUI metadata found in source PNG"
        );

        do_convert_to_webp(&png_path, &webp_path, 85, false)
            .unwrap_or_else(|e| panic!("PNG→WebP failed for {png_name}: {e}"));
        assert!(webp_path.exists());

        let webp_buf = fs::read(&webp_path).unwrap();
        let webp = WebP::from_bytes(webp_buf.into()).unwrap();
        let exif = webp.exif().expect("no EXIF in converted WebP");
        let (wf2, pr2, pa2) = extract_exif_meta(exif.as_ref());
        assert_eq!(orig_wf, wf2, "workflow in WebP EXIF [{png_name}]");
        assert_eq!(orig_pr, pr2, "prompt in WebP EXIF [{png_name}]");
        assert_eq!(orig_pa, pa2, "parameters in WebP EXIF [{png_name}]");

        do_convert_to_png(&webp_path, &png_restored)
            .unwrap_or_else(|e| panic!("WebP→PNG failed for {png_name}: {e}"));
        assert!(png_restored.exists());

        let restored_buf = fs::read(&png_restored).unwrap();
        let (wf3, pr3, pa3) = extract_png_meta(&restored_buf);
        assert_eq!(orig_wf, wf3, "workflow in restored PNG [{png_name}]");
        assert_eq!(orig_pr, pr3, "prompt in restored PNG [{png_name}]");
        assert_eq!(orig_pa, pa3, "parameters in restored PNG [{png_name}]");

        let _ = fs::remove_file(&webp_path);
        let _ = fs::remove_file(&png_restored);
    }

    fn noisy_png(dir: &Path, name: &str, parameters: &str) -> PathBuf {
        let mut img = image::RgbImage::new(256, 256);
        let mut seed = 1u32;
        for p in img.pixels_mut() {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *p = image::Rgb([(seed >> 24) as u8, (seed >> 16) as u8, (seed >> 8) as u8]);
        }
        let mut buf = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut buf), ImageFormat::Png)
            .unwrap();
        let mut png = Png::from_bytes(buf.into()).unwrap();
        png.chunks_mut()
            .insert(1, png_text_chunk("parameters", parameters));
        png.chunks_mut().insert(
            2,
            png_text_chunk("prompt", r#"{"1":{"inputs":{"text":"1girl"}}}"#),
        );
        let path = dir.join(name);
        fs::write(&path, png.encoder().bytes().as_ref()).unwrap();
        path
    }

    fn webp_params(path: &Path) -> String {
        let webp = WebP::from_bytes(fs::read(path).unwrap().into()).unwrap();
        extract_exif_meta(webp.exif().expect("no EXIF").as_ref()).2
    }

    const PARAMS: &str = "1girl, 별빛, smile\nNegative prompt: bad hands\nSteps: 28";

    #[test]
    fn lossy_quality_is_applied_and_the_metadata_survives() {
        let dir = tempfile::tempdir().unwrap();
        let src = noisy_png(dir.path(), "a.png", PARAMS);
        let lossy = dir.path().join("lossy.webp");
        let lossless = dir.path().join("lossless.webp");
        do_convert_to_webp(&src, &lossy, 50, false).unwrap();
        do_convert_to_webp(&src, &lossless, 50, true).unwrap();

        let (lossy_bytes, lossless_bytes) =
            (fs::read(&lossy).unwrap(), fs::read(&lossless).unwrap());
        assert!(lossy_bytes.windows(4).any(|w| w == b"VP8 "));
        assert!(lossless_bytes.windows(4).any(|w| w == b"VP8L"));
        assert!(lossy_bytes.len() * 2 < lossless_bytes.len());
        assert_eq!(image::load_from_memory(&lossy_bytes).unwrap().width(), 256);
        assert_eq!(webp_params(&lossy), PARAMS);
        assert_eq!(webp_params(&lossless), PARAMS);
    }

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
        let kind_of = |key: &str| {
            png.chunks()
                .iter()
                .find(|c| c.contents().starts_with(format!("{key}\0").as_bytes()))
                .map(|c| c.kind())
        };
        assert_eq!(kind_of("parameters"), Some(*b"iTXt"));
        assert_eq!(kind_of("prompt"), Some(*b"tEXt"));
    }

    #[test]
    fn the_converted_copy_keeps_the_originals_timestamp() {
        let dir = tempfile::tempdir().unwrap();
        let src = noisy_png(dir.path(), "a.png", PARAMS);
        let stamp =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        fs::File::options()
            .write(true)
            .open(&src)
            .unwrap()
            .set_times(fs::FileTimes::new().set_accessed(stamp).set_modified(stamp))
            .unwrap();
        let dst = dir.path().join("a.webp");
        do_convert_to_webp(&src, &dst, 80, false).unwrap();
        assert_eq!(fs::metadata(&dst).unwrap().modified().unwrap(), stamp);
    }

    #[test]
    fn only_the_source_type_is_converted_or_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let png = noisy_png(dir.path(), "a.png", PARAMS);
        let notes = dir.path().join("notes.txt");
        fs::write(&notes, "keep me").unwrap();
        let paths = vec![
            png.to_string_lossy().to_string(),
            notes.to_string_lossy().to_string(),
        ];

        let (res, deleted) = convert_all(&paths, "png", "webp", true, |s, d| {
            do_convert_to_webp(s, d, 80, false)
        });
        assert_eq!(res.converted.len(), 1);
        assert_eq!(deleted, vec![paths[0].clone()]);
        assert!(!png.exists() && dir.path().join("a.webp").exists());
        assert_eq!(fs::read_to_string(&notes).unwrap(), "keep me");
        assert!(res.errors.iter().any(|e| e.contains("Not a .png file")));

        let again = noisy_png(dir.path(), "b.png", PARAMS);
        fs::write(dir.path().join("b.webp"), b"already here").unwrap();
        let (res, deleted) = convert_all(
            &[paths[0].clone(), again.to_string_lossy().to_string()],
            "png",
            "webp",
            true,
            |s, d| do_convert_to_webp(s, d, 80, false),
        );
        assert!(deleted.is_empty());
        assert_eq!(res.skipped.len(), 1);
        assert!(again.exists());
        assert_eq!(
            fs::read(dir.path().join("b.webp")).unwrap(),
            b"already here"
        );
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
