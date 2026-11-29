//! `Single` top-level view: Resizable Left `Sidebar` + Center `ZoomPanViewer`
//! (`render_zoom_toolbar` w/ `Batch Crop`, progressive preview -> full-res,
//! `Prev`/`Next` edge chevrons, `Refine Tags`, bottom filename + MB pill) + Right `Inspector`.

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::{
    div, px, rgb, rgba, App, AsyncApp, Entity, IntoElement, ParentElement, RenderImage,
    SharedString, Styled, Task, Window,
};

use comfy_core::nas_assist;

use crate::elements::decode_full_res_render_image;
use crate::elements::zoom_pan::{render_zoom_toolbar, ZoomPanState, ZoomPanViewer};
use crate::theme::{
    ACCENT_BLUE_TEXT, BORDER_DEFAULT, SOLID_CANVAS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
};
use crate::tokio_bridge::AppTokioRuntime;
use crate::views::inspector::{is_inspector_visible, InspectorPanel};
use crate::views::sidebar::SidebarPanel;
use crate::views::{
    bidi_ltr_path, ActionSink, ActiveOverlay, ContextMenuTarget, ImageToolTab, LibraryViewModel,
    ShellViewAction,
};

/// Format byte size as `X.XX MB` (or KB/B for small files) for the bottom viewer pill.
pub fn format_size_mb_pill(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    const KB: f64 = 1024.0;
    if (bytes as f64) >= MB {
        format!("{:.2} MB", bytes as f64 / MB)
    } else if (bytes as f64) >= KB {
        format!("{:.1} KB", bytes as f64 / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Staleness check guarding async full-res decode completions against rapid image navigation.
#[inline]
pub fn is_full_res_result_fresh(
    active_gen: u64,
    active_path: &str,
    result_gen: u64,
    result_path: &str,
) -> bool {
    active_gen == result_gen && active_path == result_path
}

/// Async full-resolution image loader (`nas_assist::original` -> `tokio::fs::read` ->
/// `decode_full_res_render_image` on `spawn_blocking`).
#[allow(dead_code)]
pub async fn load_full_res_image_async(
    path: String,
) -> Result<(Arc<RenderImage>, u32, u32, usize), String> {
    let bytes = match nas_assist::original(&path).await {
        Some(Ok(b)) => b,
        Some(Err(err)) => {
            log::warn!(
                "[single] NAS original fetch failed for {path} ({err}); falling back to disk"
            );
            tokio::fs::read(&path)
                .await
                .map_err(|e| format!("Failed to read image: {e}"))?
        }
        None => tokio::fs::read(&path)
            .await
            .map_err(|e| format!("Failed to read image: {e}"))?,
    };

    tokio::task::spawn_blocking(move || decode_full_res_render_image(&bytes))
        .await
        .map_err(|e| format!("Image decode task panicked: {e}"))?
        .map_err(|e| format!("Image decode failed: {e}"))
}

/// Spawn an async full-resolution load onto `tokio_rt` and commit to `zoom_state` only if
/// both `generation_counter` and `zoom_state.image_id()` still match `path`.
#[allow(dead_code)]
pub fn spawn_full_res_image_load(
    tokio_rt: &AppTokioRuntime,
    generation_counter: Arc<AtomicU64>,
    generation: u64,
    path: String,
    zoom_state: Entity<ZoomPanState>,
    cx: &mut App,
) -> Option<Task<()>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let path_bg = path.clone();
    if let Err(err) = tokio_rt.spawn_on_tokio(async move {
        let res = load_full_res_image_async(path_bg).await;
        let _ = tx.send(res);
    }) {
        zoom_state.update(cx, |s, cx| s.set_error(&path, err.to_string(), cx));
        return None;
    }

    Some(cx.spawn(async move |async_cx: &mut AsyncApp| {
        let Ok(res) = rx.await else {
            return;
        };
        let _ = async_cx.update(|cx| {
            let active_gen = generation_counter.load(Ordering::Acquire);
            let active_path = zoom_state.read(cx).image_id().to_string();
            if !is_full_res_result_fresh(active_gen, &active_path, generation, &path) {
                if let Ok((img, _, _, _)) = res {
                    drop(img);
                }
                return;
            }
            zoom_state.update(cx, |s, cx| match res {
                Ok((img, w, h, _bytes)) => s.set_full_image(&path, img, w, h, cx),
                Err(err) => s.set_error(&path, err, cx),
            });
        });
    }))
}

/// Render the center `ZoomPanViewer` stage with zoom toolbar, edge `Prev`/`Next` chevrons,
/// `Refine Tags` trigger, and bottom filename + MB pill.
#[allow(dead_code)]
pub fn render_single_stage(
    lib: &LibraryViewModel,
    zoom_state: &Entity<ZoomPanState>,
    on_action: ActionSink,
    cx: &App,
) -> gpui_kit::Div {
    let current_item = lib.images.get(lib.current_index);
    let total = lib.images.len();
    let can_prev = total > 0 && lib.current_index > 0;
    let can_next = total > 0 && lib.current_index + 1 < total;

    let on_ctx = on_action.clone();
    let on_batch_crop_sink = on_action.clone();
    let on_batch_crop: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |window, cx| {
        on_batch_crop_sink(
            ShellViewAction::OpenOverlay(ActiveOverlay::ImageTools(ImageToolTab::BatchCrop)),
            window,
            cx,
        );
    });
    let on_prev = on_action.clone();
    let on_next = on_action.clone();
    let on_refine = on_action;

    let toolbar = render_zoom_toolbar(zoom_state, Some(on_batch_crop), cx);

    let mut stage = div()
        .relative()
        .flex_1()
        .h_full()
        .min_w_0()
        .bg(rgb(SOLID_CANVAS))
        .overflow_hidden();

    if let Some(item) = current_item {
        let viewer = ZoomPanViewer::new("single-zoom-pan-viewer", zoom_state.clone())
            .on_context_menu(move |path, pos, window, cx| {
                on_ctx(
                    ShellViewAction::OpenContextMenu {
                        target: ContextMenuTarget::SingleImage {
                            path: path.to_string(),
                        },
                        position: pos,
                    },
                    window,
                    cx,
                );
            });

        let pill_name = bidi_ltr_path(&item.name);
        let pill_size = format_size_mb_pill(item.size);
        let pill_index = format!("{} / {}", lib.current_index + 1, total);

        stage = stage
            .child(viewer)
            // Floating Top-Center Zoom Toolbar
            .child(
                div()
                    .absolute()
                    .top(px(14.0))
                    .left(px(0.0))
                    .right(px(0.0))
                    .flex()
                    .justify_center()
                    .child(toolbar),
            )
            // Top-Right Refine Tags Trigger
            .child(
                div()
                    .absolute()
                    .top(px(14.0))
                    .right(px(16.0))
                    .child(
                        Button::new("single-refine-tags")
                            .xsmall()
                            .secondary()
                            .icon(Icon::new(IconName::Search))
                            .label("Refine Tags")
                            .tooltip("Open Tag Refiner for this image")
                            .on_click(move |_, window, cx| {
                                on_refine(
                                    ShellViewAction::OpenOverlay(ActiveOverlay::TagRefiner),
                                    window,
                                    cx,
                                );
                            }),
                    ),
            )
            // Left Edge Prev Chevron
            .child(
                div()
                    .absolute()
                    .left(px(12.0))
                    .top(px(0.0))
                    .bottom(px(0.0))
                    .flex()
                    .items_center()
                    .child(
                        Button::new("single-prev-btn")
                            .small()
                            .secondary()
                            .icon(Icon::new(IconName::ChevronLeft))
                            .disabled(!can_prev)
                            .tooltip("Previous image")
                            .on_click(move |_, window, cx| {
                                on_prev(ShellViewAction::PrevImage, window, cx);
                            }),
                    ),
            )
            // Right Edge Next Chevron
            .child(
                div()
                    .absolute()
                    .right(px(12.0))
                    .top(px(0.0))
                    .bottom(px(0.0))
                    .flex()
                    .items_center()
                    .child(
                        Button::new("single-next-btn")
                            .small()
                            .secondary()
                            .icon(Icon::new(IconName::ChevronRight))
                            .disabled(!can_next)
                            .tooltip("Next image")
                            .on_click(move |_, window, cx| {
                                on_next(ShellViewAction::NextImage, window, cx);
                            }),
                    ),
            )
            // Bottom Filename + Size + Index Pill
            .child(
                div()
                    .absolute()
                    .bottom(px(14.0))
                    .left(px(0.0))
                    .right(px(0.0))
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .px_3()
                            .py_1()
                            .rounded_full()
                            .bg(rgba(0x141414e6))
                            .border_1()
                            .border_color(rgba(BORDER_DEFAULT))
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT_PRIMARY))
                                    .child(SharedString::from(pill_name)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(ACCENT_BLUE_TEXT))
                                    .child(SharedString::from(pill_size)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(TEXT_SECONDARY))
                                    .child(SharedString::from(pill_index)),
                            ),
                    ),
            );
    } else {
        stage = stage.child(
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(rgb(TEXT_SECONDARY))
                        .child("No image selected"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(TEXT_MUTED))
                        .child("Open a folder or drop images here to begin."),
                ),
        );
    }

    stage
}

/// Render the full `Single` view: Resizable Left `Sidebar` + Center `ZoomPanViewer` + Right `Inspector`.
#[allow(dead_code, clippy::too_many_arguments)]
pub fn render_single_view(
    lib: &LibraryViewModel,
    folder_path: Option<&str>,
    sidebar: &Entity<SidebarPanel>,
    zoom_state: &Entity<ZoomPanState>,
    inspector: &Entity<InspectorPanel>,
    on_action: ActionSink,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let stage = render_single_stage(lib, zoom_state, on_action, cx);
    let current_item = lib.images.get(lib.current_index);
    let inspector_panel = if is_inspector_visible(lib.view_mode) {
        inspector.update(cx, |ins, cx| {
            ins.render_if_visible(
                lib.view_mode,
                current_item,
                lib.current_metadata.as_ref(),
                window,
                cx,
            )
        })
    } else {
        None
    };

    let main_area = div()
        .size_full()
        .flex()
        .items_stretch()
        .min_w_0()
        .overflow_hidden()
        .child(stage)
        .when_some(inspector_panel, |el, panel| el.child(panel))
        .into_any_element();

    sidebar.update(cx, |sb, cx| {
        sb.render_with_main_content("single-sidebar-split", lib, folder_path, main_area, window, cx)
            .into_any_element()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_single_staleness_guard_and_size_pill() {
        assert!(is_full_res_result_fresh(7, "C:/a.png", 7, "C:/a.png"));
        assert!(!is_full_res_result_fresh(8, "C:/a.png", 7, "C:/a.png"));
        assert!(!is_full_res_result_fresh(7, "C:/b.png", 7, "C:/a.png"));

        assert_eq!(format_size_mb_pill(512), "512 B");
        assert_eq!(format_size_mb_pill(2048), "2.0 KB");
        assert_eq!(format_size_mb_pill(3 * 1024 * 1024), "3.00 MB");
    }
}
