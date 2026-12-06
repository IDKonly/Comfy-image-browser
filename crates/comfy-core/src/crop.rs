//! Batch image cropping with pre-validated dimensions and Rayon row-slice copy.

use std::fs;
use std::path::Path;

use image::RgbaImage;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::paths::{check_picked_file, normalize_path, validate_path};

pub const MAX_CROP_DIM: i32 = 32_768;
pub const MAX_CROP_PIXELS: u64 = 256_000_000;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
pub struct CropRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

fn validate_rects(rects: &[CropRect]) -> Result<(), String> {
    for (i, rect) in rects.iter().enumerate() {
        if rect.width <= 0 || rect.height <= 0 {
            return Err(format!(
                "Crop rect {} has non-positive dimensions ({}x{})",
                i + 1,
                rect.width,
                rect.height
            ));
        }
        if rect.width > MAX_CROP_DIM || rect.height > MAX_CROP_DIM {
            return Err(format!(
                "Crop rect {} exceeds maximum dimension {} ({}x{})",
                i + 1,
                MAX_CROP_DIM,
                rect.width,
                rect.height
            ));
        }
        let pixels = (rect.width as u64) * (rect.height as u64);
        if pixels > MAX_CROP_PIXELS {
            return Err(format!(
                "Crop rect {} exceeds maximum pixel count ({})",
                i + 1,
                MAX_CROP_PIXELS
            ));
        }
    }
    Ok(())
}

fn crop_single_rgba(src: &RgbaImage, rect: CropRect, fill: [u8; 4]) -> Result<RgbaImage, String> {
    let dst_w = u32::try_from(rect.width).map_err(|_| "Invalid crop width".to_string())?;
    let dst_h = u32::try_from(rect.height).map_err(|_| "Invalid crop height".to_string())?;
    let (img_w, img_h) = src.dimensions();

    let total_bytes = (dst_w as usize)
        .checked_mul(dst_h as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| "Crop allocation overflow".to_string())?;
    let mut raw = vec![0u8; total_bytes];
    if fill != [0, 0, 0, 0] {
        for px in raw.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&fill);
        }
    }

    let rx0 = i64::from(rect.x);
    let ry0 = i64::from(rect.y);
    let rx1 = rx0 + i64::from(rect.width);
    let ry1 = ry0 + i64::from(rect.height);

    let ix0 = rx0.max(0);
    let iy0 = ry0.max(0);
    let ix1 = rx1.min(i64::from(img_w));
    let iy1 = ry1.min(i64::from(img_h));

    if ix0 < ix1 && iy0 < iy1 {
        let copy_w = (ix1 - ix0) as usize;
        let row_bytes = copy_w * 4;
        let src_raw = src.as_raw();
        let src_stride = (img_w as usize) * 4;
        let dst_stride = (dst_w as usize) * 4;
        let src_x_off = (ix0 as usize) * 4;
        let dst_x_off = ((ix0 - rx0) as usize) * 4;

        for y in iy0..iy1 {
            let src_start = (y as usize) * src_stride + src_x_off;
            let dst_start = ((y - ry0) as usize) * dst_stride + dst_x_off;
            raw[dst_start..dst_start + row_bytes]
                .copy_from_slice(&src_raw[src_start..src_start + row_bytes]);
        }
    }

    RgbaImage::from_raw(dst_w, dst_h, raw)
        .ok_or_else(|| "Failed to construct cropped buffer".to_string())
}

/// Crop `rects` out of `image_path` into `<parent>/cropped/` and return normalized output paths.
///
/// Validates dimensions before decoding/allocating, verifies `image_path` against `allowed_root`
/// (if provided) and `check_picked_file`, copies intersecting rows via slice `memcpy`, and
/// encodes PNGs in parallel with Rayon.
pub fn batch_crop(
    allowed_root: Option<&Path>,
    image_path: &str,
    rects: &[CropRect],
    fill_color: Option<[u8; 3]>,
) -> Result<Vec<String>, String> {
    validate_rects(rects)?;

    let raw_target = Path::new(image_path);
    let checked = match allowed_root {
        Some(root) => {
            let under_root = validate_path(root, raw_target)?;
            check_picked_file(&under_root)?
        }
        None => check_picked_file(raw_target)?,
    };

    if rects.is_empty() {
        return Ok(Vec::new());
    }

    let img = image::open(&checked)
        .map_err(|e| format!("Failed to open image: {}", e))?
        .to_rgba8();

    let parent_dir = checked.parent().ok_or("Failed to get parent directory")?;
    let stem = checked
        .file_stem()
        .ok_or("Failed to get file stem")?
        .to_string_lossy();
    let crop_dir = parent_dir.join("cropped");

    if !crop_dir.exists() {
        fs::create_dir_all(&crop_dir)
            .map_err(|e| format!("Failed to create crops directory: {}", e))?;
    }

    // Pre-assign unique output paths sequentially so parallel PNG saves never collide.
    let mut out_paths = Vec::with_capacity(rects.len());
    for (i, _) in rects.iter().enumerate() {
        let base_name = format!("{}_crop_{}", stem, i + 1);
        let mut final_path = crop_dir.join(format!("{}.png", base_name));
        let mut counter = 1usize;
        while final_path.exists() || out_paths.contains(&final_path) {
            final_path = crop_dir.join(format!("{} ({}).png", base_name, counter));
            counter += 1;
        }
        out_paths.push(final_path);
    }

    let fill_rgb = fill_color.unwrap_or([255, 255, 255]);
    let fill = [fill_rgb[0], fill_rgb[1], fill_rgb[2], 255];

    let results: Vec<Result<String, String>> = rects
        .par_iter()
        .zip(out_paths.par_iter())
        .map(|(&rect, out_path)| {
            let cropped = crop_single_rgba(&img, rect, fill)?;
            cropped
                .save(out_path)
                .map_err(|e| format!("Failed to save crop: {}", e))?;
            Ok(normalize_path(&out_path.to_string_lossy()))
        })
        .collect();

    results.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GenericImageView, Rgba};

    fn make_pattern_image(w: u32, h: u32) -> RgbaImage {
        let mut img = RgbaImage::new(w, h);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = Rgba([
                ((x * 7 + y * 3) & 0xff) as u8,
                ((x * 11 + y * 5) & 0xff) as u8,
                ((x * 13 + y * 17) & 0xff) as u8,
                255,
            ]);
        }
        img
    }

    #[test]
    fn rejects_negative_zero_and_oversized_dimensions() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.png");
        make_pattern_image(16, 16).save(&src).unwrap();
        let path_str = src.to_string_lossy().to_string();

        for bad in [
            CropRect {
                x: 0,
                y: 0,
                width: -1,
                height: 10,
            },
            CropRect {
                x: 0,
                y: 0,
                width: 10,
                height: -5,
            },
            CropRect {
                x: 0,
                y: 0,
                width: 0,
                height: 10,
            },
            CropRect {
                x: 0,
                y: 0,
                width: 10,
                height: 0,
            },
            CropRect {
                x: 0,
                y: 0,
                width: 100_000,
                height: 10,
            },
            CropRect {
                x: 0,
                y: 0,
                width: 20_000,
                height: 20_000,
            },
        ] {
            let err = batch_crop(Some(dir.path()), &path_str, &[bad], None).unwrap_err();
            assert!(!err.is_empty());
        }
        assert!(!dir.path().join("cropped").exists());
    }

    #[test]
    fn row_slice_matches_pixel_reference_for_in_bounds_and_out_of_bounds_multi_rect() {
        let dir = tempfile::tempdir().unwrap();
        let src_img = make_pattern_image(32, 24);
        let src = dir.path().join("pattern.png");
        src_img.save(&src).unwrap();
        let path_str = src.to_string_lossy().to_string();

        let rects = vec![
            // Fully in-bounds
            CropRect {
                x: 4,
                y: 3,
                width: 12,
                height: 10,
            },
            // Partially out-of-bounds on top-left and bottom-right
            CropRect {
                x: -4,
                y: -2,
                width: 40,
                height: 30,
            },
            // Completely outside image bounds
            CropRect {
                x: 50,
                y: 50,
                width: 8,
                height: 6,
            },
        ];
        let fill_rgb = [12, 34, 56];

        let saved = batch_crop(Some(dir.path()), &path_str, &rects, Some(fill_rgb)).unwrap();
        assert_eq!(saved.len(), rects.len());

        let dyn_src = image::DynamicImage::ImageRgba8(src_img);
        for (rect, out_path) in rects.iter().zip(saved.iter()) {
            let actual = image::open(out_path).unwrap().to_rgba8();
            assert_eq!(actual.dimensions(), (rect.width as u32, rect.height as u32));
            for dy in 0..rect.height {
                for dx in 0..rect.width {
                    let px = rect.x + dx;
                    let py = rect.y + dy;
                    let expected = if px >= 0
                        && px < dyn_src.width() as i32
                        && py >= 0
                        && py < dyn_src.height() as i32
                    {
                        dyn_src.get_pixel(px as u32, py as u32)
                    } else {
                        Rgba([fill_rgb[0], fill_rgb[1], fill_rgb[2], 255])
                    };
                    assert_eq!(*actual.get_pixel(dx as u32, dy as u32), expected);
                }
            }
        }
    }

    #[test]
    fn rejects_path_outside_allowed_root() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let src = outside.path().join("outside.png");
        make_pattern_image(8, 8).save(&src).unwrap();

        let err = batch_crop(
            Some(root.path()),
            &src.to_string_lossy(),
            &[CropRect {
                x: 0,
                y: 0,
                width: 4,
                height: 4,
            }],
            None,
        )
        .unwrap_err();
        assert!(err.contains("Access denied") || err.contains("outside"));
    }
}
