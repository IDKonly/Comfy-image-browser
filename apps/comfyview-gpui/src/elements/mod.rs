//! Custom GPUI `Element`s and shared media/geometry helpers (`apps/comfyview-gpui`).

pub mod batch_crop_canvas;
pub mod compare_pane;
pub mod masonry_grid;
pub mod tag_picker_grid;
pub mod zoom_pan;

use gpui_kit::{
    fill, point, px, quad, size, App, BorderStyle, Bounds, Corners, Edges, Font, Hsla, Pixels,
    Point, RenderImage, ScrollDelta, SharedString, TextAlign, TextRun, Window,
};
use image::{Frame, RgbaImage};
use smallvec::smallvec;
use std::sync::Arc;

pub const MIN_ZOOM_SCALE: f32 = 0.1;
pub const MAX_ZOOM_SCALE: f32 = 10.0;
pub const WHEEL_ZOOM_FACTOR: f32 = 1.15;

#[inline]
pub fn clamp_zoom_scale(scale: f32) -> f32 {
    if !scale.is_finite() {
        1.0
    } else {
        scale.clamp(MIN_ZOOM_SCALE, MAX_ZOOM_SCALE)
    }
}

/// Convert raw RGBA8 pixel buffer into Windows DX11 BGRA `Arc<RenderImage>` by swapping R and B
/// channels in-place.
pub fn rgba_buffer_to_render_image(
    width: u32,
    height: u32,
    mut rgba_bytes: Vec<u8>,
) -> anyhow::Result<(Arc<RenderImage>, usize)> {
    if width == 0 || height == 0 {
        anyhow::bail!("image dimensions must be non-zero: {width}x{height}");
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| anyhow::anyhow!("image dimensions overflow: {width}x{height}"))?;
    if rgba_bytes.len() != expected {
        anyhow::bail!(
            "RGBA buffer length mismatch for {width}x{height}: expected {expected}, got {}",
            rgba_bytes.len()
        );
    }
    for pixel in rgba_bytes.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let byte_len = rgba_bytes.len();
    let bgra_img = RgbaImage::from_raw(width, height, rgba_bytes)
        .ok_or_else(|| anyhow::anyhow!("invalid BGRA buffer {width}x{height}"))?;
    Ok((
        Arc::new(RenderImage::new(smallvec![Frame::new(bgra_img)])),
        byte_len,
    ))
}

/// Decode full-resolution encoded image bytes (PNG/JPEG/WebP) to BGRA `Arc<RenderImage>`.
pub fn decode_full_res_render_image(
    bytes: &[u8],
) -> anyhow::Result<(Arc<RenderImage>, u32, u32, usize)> {
    let rgba = image::load_from_memory(bytes)?.into_rgba8();
    let (w, h) = rgba.dimensions();
    let (img, byte_len) = rgba_buffer_to_render_image(w, h, rgba.into_raw())?;
    Ok((img, w, h, byte_len))
}

/// Compute `object-contain` rect centered inside `container` for an image of `(img_w, img_h)`.
pub fn contain_rect(container: Bounds<Pixels>, img_w: u32, img_h: u32) -> Bounds<Pixels> {
    let cw = f32::from(container.size.width).max(1.0);
    let ch = f32::from(container.size.height).max(1.0);
    let iw = img_w.max(1) as f32;
    let ih = img_h.max(1) as f32;
    let fit = (cw / iw).min(ch / ih);
    let w = (iw * fit).max(1.0);
    let h = (ih * fit).max(1.0);
    let ox = f32::from(container.origin.x) + (cw - w) * 0.5;
    let oy = f32::from(container.origin.y) + (ch - h) * 0.5;
    Bounds::new(point(px(ox), px(oy)), size(px(w), px(h)))
}

/// Compute screen-space image bounds after `translate(pan_x, pan_y) scale(scale)` about stage center.
pub fn transformed_image_bounds(
    container: Bounds<Pixels>,
    img_w: u32,
    img_h: u32,
    scale: f32,
    pan_x: f32,
    pan_y: f32,
) -> Bounds<Pixels> {
    let base = contain_rect(container, img_w, img_h);
    let cx = f32::from(container.origin.x) + f32::from(container.size.width) * 0.5;
    let cy = f32::from(container.origin.y) + f32::from(container.size.height) * 0.5;
    let w = f32::from(base.size.width) * scale;
    let h = f32::from(base.size.height) * scale;
    Bounds::new(
        point(px(cx + pan_x - w * 0.5), px(cy + pan_y - h * 0.5)),
        size(px(w), px(h)),
    )
}

/// Extract vertical scroll delta in logical pixels. Positive = wheel-up (zoom in).
///
/// Note: on Windows `Shift+Wheel` puts `wheel_distance` into `delta.x` instead of `delta.y`.
pub fn scroll_delta_y_px(delta: ScrollDelta, line_height_px: f32) -> f32 {
    match delta {
        ScrollDelta::Pixels(p) => {
            let py = f32::from(p.y);
            if py.abs() > f32::EPSILON {
                py
            } else {
                f32::from(p.x)
            }
        }
        ScrollDelta::Lines(l) => {
            if l.y.abs() > 0.0 {
                l.y * line_height_px
            } else {
                l.x * line_height_px
            }
        }
    }
}

/// Cursor-anchored zoom helper matching `ZoomPanViewer.tsx` & `ComparePane.tsx`.
pub fn zoom_around_point(
    stage: Bounds<Pixels>,
    cursor: Point<Pixels>,
    cur_scale: f32,
    cur_pan: Point<f32>,
    factor: f32,
) -> (f32, Point<f32>) {
    if !cur_scale.is_finite() || cur_scale <= 0.0 || !factor.is_finite() || factor <= 0.0 {
        let safe_scale = clamp_zoom_scale(cur_scale);
        let safe_pan = point(
            if cur_pan.x.is_finite() {
                cur_pan.x
            } else {
                0.0
            },
            if cur_pan.y.is_finite() {
                cur_pan.y
            } else {
                0.0
            },
        );
        return (safe_scale, safe_pan);
    }
    let next_scale = clamp_zoom_scale(cur_scale * factor);
    if (next_scale - cur_scale).abs() < f32::EPSILON {
        return (cur_scale, cur_pan);
    }
    let cx = f32::from(stage.origin.x) + f32::from(stage.size.width) * 0.5;
    let cy = f32::from(stage.origin.y) + f32::from(stage.size.height) * 0.5;
    let mx = f32::from(cursor.x) - cx;
    let my = f32::from(cursor.y) - cy;
    let k = next_scale / cur_scale;
    (
        next_scale,
        point(mx - (mx - cur_pan.x) * k, my - (my - cur_pan.y) * k),
    )
}

/// Paint a single-line rounded badge (`ShapedLine` + `quad`). Strips newlines defensively.
#[allow(clippy::too_many_arguments)]
pub fn paint_badge(
    origin: Point<Pixels>,
    label: &str,
    font_size: Pixels,
    padding_x: Pixels,
    height: Pixels,
    radius: Pixels,
    bg: Hsla,
    border: Option<Hsla>,
    text_color: Hsla,
    window: &mut Window,
    cx: &mut App,
) -> Bounds<Pixels> {
    let clean: SharedString = label.replace(['\r', '\n'], " ").into();
    let run = TextRun {
        len: clean.len(),
        font: Font::default(),
        color: text_color,
        ..Default::default()
    };
    let shaped = window
        .text_system()
        .shape_line(clean, font_size, &[run], None);
    let w = (shaped.width + padding_x * 2.0).max(height);
    let badge_bounds = Bounds::new(origin, size(w, height));
    if let Some(bc) = border {
        window.paint_quad(quad(
            badge_bounds,
            Corners::all(radius),
            bg,
            Edges::all(px(1.0)),
            bc,
            BorderStyle::Solid,
        ));
    } else {
        let mut q = fill(badge_bounds, bg);
        q.corner_radii = Corners::all(radius);
        window.paint_quad(q);
    }
    let text_origin = point(
        origin.x + (w - shaped.width) * 0.5,
        origin.y + (height - font_size * 1.25) * 0.5,
    );
    let _ = shaped.paint(
        text_origin,
        font_size * 1.25,
        TextAlign::Left,
        None,
        window,
        cx,
    );
    badge_bounds
}

fn remove_unbalanced_braces(s: &str) -> String {
    comfy_core::paths::remove_unbalanced_braces(s)
}

fn is_heart_emoticon_after_lt(rest: &str) -> bool {
    rest.strip_prefix('3').is_some_and(|after| {
        after.is_empty()
            || after.starts_with(|c: char| c == ',' || c.is_whitespace() || c.is_control())
    })
}

/// Pure pre-link mirror of `comfy_core::paths::split_prompt_tags`.
pub fn split_prompt_tags_pure(prompt: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut chars = prompt.char_indices().peekable();

    let push_buf = |buf: &mut String, out: &mut Vec<String>| {
        if !buf.is_empty() {
            let cleaned = remove_unbalanced_braces(buf);
            if !cleaned.is_empty() {
                out.push(cleaned);
            }
            buf.clear();
        }
    };

    while let Some((idx, c)) = chars.next() {
        if c == ',' || c.is_control() {
            push_buf(&mut buf, &mut out);
        } else if c == '<' {
            let rest = &prompt[idx + 1..];
            let closes_token = !is_heart_emoticon_after_lt(rest)
                && rest
                    .chars()
                    .find_map(|nc| match nc {
                        '>' => Some(true),
                        '<' | '\r' | '\n' => Some(false),
                        _ => None,
                    })
                    .unwrap_or(false);
            if closes_token {
                push_buf(&mut buf, &mut out);
                let mut token = String::from('<');
                for (_, nc) in chars.by_ref() {
                    token.push(nc);
                    if nc == '>' {
                        break;
                    }
                }
                let cleaned = remove_unbalanced_braces(&token);
                if !cleaned.is_empty() {
                    out.push(cleaned);
                }
            } else {
                buf.push('<');
            }
        } else {
            buf.push(c);
        }
    }
    push_buf(&mut buf, &mut out);
    out
}

/// Pure pre-link mirror of `comfy_core::paths::is_prompt_syntax_token`.
pub fn is_prompt_syntax_token_pure(tag: &str) -> bool {
    let t = tag.trim();
    t.len() > 2 && t.starts_with('<') && t.ends_with('>')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_around_point_guards_zero_nan_and_infinite_inputs() {
        let stage = Bounds::new(point(px(0.0), px(0.0)), size(px(800.0), px(600.0)));
        let cursor = point(px(500.0), px(350.0));

        for bad_scale in [0.0_f32, -2.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let (scale, pan) = zoom_around_point(stage, cursor, bad_scale, point(12.0, -8.0), 1.15);
            assert!(scale.is_finite() && (MIN_ZOOM_SCALE..=MAX_ZOOM_SCALE).contains(&scale));
            assert!(pan.x.is_finite() && pan.y.is_finite());
        }

        let (scale, pan) = zoom_around_point(stage, cursor, 1.0, point(0.0, 0.0), f32::NAN);
        assert_eq!(scale, 1.0);
        assert_eq!(pan, point(0.0, 0.0));
    }

    #[test]
    fn rgba_buffer_to_render_image_rejects_zero_dimensions() {
        assert!(rgba_buffer_to_render_image(0, 0, vec![]).is_err());
        assert!(rgba_buffer_to_render_image(0, 4, vec![]).is_err());
        assert!(rgba_buffer_to_render_image(4, 0, vec![]).is_err());
    }

    #[test]
    fn remove_unbalanced_braces_balances_spaced_outer_braces() {
        let balanced = remove_unbalanced_braces("{{tag}, tag}}, a { b } }");
        assert_eq!(balanced, "{{tag}, tag}}, a { b");
        assert_eq!(balanced.matches('{').count(), balanced.matches('}').count());
        assert_eq!(remove_unbalanced_braces("{ { a { b }"), "a { b }");
        assert_eq!(
            split_prompt_tags_pure("{ { a { b }, <3"),
            vec!["a { b }", "<3"]
        );
    }
}
