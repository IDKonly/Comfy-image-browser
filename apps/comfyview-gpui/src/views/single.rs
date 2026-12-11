//! `Single` top-level view: Resizable Left `Sidebar` + Center `ZoomPanViewer`
//! (`render_zoom_toolbar` w/ `Batch Crop`, progressive preview -> full-res,
//! `Prev`/`Next` edge chevrons, `Refine Tags`, bottom filename + MB pill) + Right `Inspector`.

use std::collections::{HashSet, VecDeque};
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
use comfy_core::paths::normalize_path;

use crate::elements::decode_full_res_render_image;
use crate::elements::zoom_pan::{render_zoom_toolbar, ZoomPanState, ZoomPanViewer};
use crate::theme::{
    ACCENT_BLUE, ACCENT_BLUE_TEXT, BORDER_DEFAULT, SOLID_CANVAS, TEXT_PRIMARY, TEXT_SECONDARY,
    TINT_INFO,
};
use crate::tokio_bridge::AppTokioRuntime;
use crate::views::inspector::{is_inspector_visible, InspectorPanel};
use crate::views::sidebar::SidebarPanel;
use crate::views::{
    bidi_ltr_path, render_empty_stage_state, resolve_empty_state, ActionSink, ActiveOverlay,
    ContextMenuTarget, LibraryViewModel, ShellViewAction, ViewMode,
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

/// Bounded neighbor full-resolution image cache for instant ±1 navigation in `Single` view.
#[derive(Default)]
pub struct FullResPrefetchCache {
    entries: VecDeque<PrefetchedFullRes>,
    in_flight: HashSet<(String, u64)>,
    max_entries: usize,
}

struct PrefetchedFullRes {
    norm_key: String,
    mtime: u64,
    image: Arc<RenderImage>,
    width: u32,
    height: u32,
}

impl FullResPrefetchCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            in_flight: HashSet::new(),
            max_entries: max_entries.max(1),
        }
    }

    fn key(path: &str) -> String {
        normalize_path(path).to_lowercase()
    }

    pub fn contains(&self, path: &str, mtime: u64) -> bool {
        let k = Self::key(path);
        self.entries
            .iter()
            .any(|e| e.norm_key == k && e.mtime == mtime)
    }

    pub fn mark_in_flight(&mut self, path: &str, mtime: u64) -> bool {
        let k = Self::key(path);
        if self
            .entries
            .iter()
            .any(|e| e.norm_key == k && e.mtime == mtime)
        {
            return false;
        }
        self.in_flight.insert((k, mtime))
    }

    pub fn finish_in_flight(&mut self, path: &str, mtime: u64) {
        self.in_flight.remove(&(Self::key(path), mtime));
    }

    pub fn take_if_match(
        &mut self,
        path: &str,
        mtime: u64,
    ) -> Option<(Arc<RenderImage>, u32, u32)> {
        let k = Self::key(path);
        let pos = self
            .entries
            .iter()
            .position(|e| e.norm_key == k && e.mtime == mtime)?;
        let entry = self.entries.remove(pos)?;
        Some((entry.image, entry.width, entry.height))
    }

    pub fn insert(
        &mut self,
        path: String,
        mtime: u64,
        image: Arc<RenderImage>,
        width: u32,
        height: u32,
    ) -> Vec<Arc<RenderImage>> {
        let k = Self::key(&path);
        self.in_flight.remove(&(k.clone(), mtime));
        let mut evicted = Vec::new();
        if let Some(pos) = self.entries.iter().position(|e| e.norm_key == k) {
            if let Some(old) = self.entries.remove(pos) {
                if !Arc::ptr_eq(&old.image, &image) {
                    evicted.push(old.image);
                }
            }
        }
        self.entries.push_back(PrefetchedFullRes {
            norm_key: k,
            mtime,
            image,
            width,
            height,
        });
        let cap = self.max_entries.max(1);
        while self.entries.len() > cap {
            if let Some(old) = self.entries.pop_front() {
                evicted.push(old.image);
            }
        }
        evicted
    }

    pub fn clear(&mut self) -> Vec<Arc<RenderImage>> {
        self.in_flight.clear();
        self.entries.drain(..).map(|e| e.image).collect()
    }
}

/// Cancellable async full-resolution image loader checking `generation_counter` before disk/NAS
/// read, after read before `spawn_blocking`, and inside `spawn_blocking` immediately before decode.
pub async fn load_full_res_image_cancellable_async(
    path: String,
    generation_counter: Arc<AtomicU64>,
    expected_gen: u64,
) -> Option<Result<(Arc<RenderImage>, u32, u32, usize), String>> {
    if generation_counter.load(Ordering::Acquire) != expected_gen {
        return None;
    }
    let bytes = match nas_assist::original(&path).await {
        Some(Ok(b)) => b,
        Some(Err(err)) => {
            log::warn!(
                "[single] NAS original fetch failed for {path} ({err}); falling back to disk"
            );
            match tokio::fs::read(&path).await {
                Ok(b) => b,
                Err(e) => return Some(Err(format!("Failed to read image: {e}"))),
            }
        }
        None => match tokio::fs::read(&path).await {
            Ok(b) => b,
            Err(e) => return Some(Err(format!("Failed to read image: {e}"))),
        },
    };

    if generation_counter.load(Ordering::Acquire) != expected_gen {
        return None;
    }

    let gen_bg = Arc::clone(&generation_counter);
    match tokio::task::spawn_blocking(move || {
        if gen_bg.load(Ordering::Acquire) != expected_gen {
            return None;
        }
        Some(decode_full_res_render_image(&bytes).map_err(|e| format!("Image decode failed: {e}")))
    })
    .await
    {
        Ok(res) => res,
        Err(e) => Some(Err(format!("Image decode task panicked: {e}"))),
    }
}

/// Async full-resolution image loader (`nas_assist::original` -> `tokio::fs::read` ->
/// `decode_full_res_render_image` on `spawn_blocking`).
pub async fn load_full_res_image_async(
    path: String,
) -> Result<(Arc<RenderImage>, u32, u32, usize), String> {
    let dummy = Arc::new(AtomicU64::new(1));
    load_full_res_image_cancellable_async(path, dummy, 1)
        .await
        .unwrap_or_else(|| Err("Image decode cancelled".to_string()))
}

/// Spawn an async full-resolution load onto `tokio_rt` and commit to `zoom_state` only if
/// both `generation_counter` and `zoom_state.image_id()` still match `path`.
pub fn spawn_full_res_image_load(
    tokio_rt: &AppTokioRuntime,
    generation_counter: Arc<AtomicU64>,
    generation: u64,
    path: String,
    zoom_state: Entity<ZoomPanState>,
    cx: &mut App,
) -> Option<Task<()>> {
    spawn_full_res_image_load_with_hook(
        tokio_rt,
        generation_counter,
        generation,
        path,
        zoom_state,
        None,
        cx,
    )
}

/// Callback invoked on the UI thread after a fresh full-resolution image commits.
pub type FullResCommitCallback = Box<dyn FnOnce(&mut App) + 'static>;

/// Same as [`spawn_full_res_image_load`], invoking `on_committed` on the UI thread after a fresh
/// full-resolution image commits (e.g. to kick off ±1 neighbor prefetch).
pub fn spawn_full_res_image_load_with_hook(
    tokio_rt: &AppTokioRuntime,
    generation_counter: Arc<AtomicU64>,
    generation: u64,
    path: String,
    zoom_state: Entity<ZoomPanState>,
    on_committed: Option<FullResCommitCallback>,
    cx: &mut App,
) -> Option<Task<()>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let path_bg = path.clone();
    let gen_bg = Arc::clone(&generation_counter);
    if let Err(err) = tokio_rt.spawn_on_tokio(async move {
        let res = load_full_res_image_cancellable_async(path_bg, gen_bg, generation).await;
        if let Some(outcome) = res {
            let _ = tx.send(outcome);
        }
    }) {
        zoom_state.update(cx, |s, cx| s.set_error(&path, err.to_string(), cx));
        return None;
    }

    Some(cx.spawn(async move |async_cx: &mut AsyncApp| {
        let Ok(res) = rx.await else {
            return;
        };
        async_cx.update(|cx| {
            let active_gen = generation_counter.load(Ordering::Acquire);
            let active_path = zoom_state.read(cx).image_id().to_string();
            if !is_full_res_result_fresh(active_gen, &active_path, generation, &path) {
                if let Ok((img, _, _, _)) = res {
                    drop(img);
                }
                return;
            }
            let committed_ok = res.is_ok();
            zoom_state.update(cx, |s, cx| match res {
                Ok((img, w, h, _bytes)) => s.set_full_image(&path, img, w, h, cx),
                Err(err) => s.set_error(&path, err, cx),
            });
            if committed_ok {
                if let Some(cb) = on_committed {
                    cb(cx);
                }
            }
        });
    }))
}

/// Render the center `ZoomPanViewer` stage with zoom toolbar, edge `Prev`/`Next` chevrons,
/// `Refine Tags` trigger, and bottom filename + MB pill.
pub fn render_single_stage(
    lib: &LibraryViewModel,
    folder_path: Option<&str>,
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
    let on_batch_crop: crate::elements::zoom_pan::BatchCropTrigger = Rc::new(move |window, cx| {
        on_batch_crop_sink(ShellViewAction::OpenBatchCropFromSingle, window, cx);
    });
    let on_prev = on_action.clone();
    let on_next = on_action.clone();
    let on_empty = on_action.clone();
    let on_clear_checked = on_action.clone();
    let on_refine = on_action;
    let checked_count = lib.checked_indices.len();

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
                div().absolute().top(px(14.0)).right(px(16.0)).child(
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
            // Bottom Filename + Size + Index Pill (+ Checked selection warning pill when applicable)
            .child(
                div()
                    .absolute()
                    .bottom(px(14.0))
                    .left(px(0.0))
                    .right(px(0.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .when(checked_count > 0, |el| {
                        el.child(
                            div()
                                .id("single-checked-warning-pill")
                                .px_2p5()
                                .py_1()
                                .rounded_full()
                                .bg(rgb(TINT_INFO))
                                .border_1()
                                .border_color(rgb(ACCENT_BLUE))
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui_kit::FontWeight::BOLD)
                                        .text_color(rgb(ACCENT_BLUE_TEXT))
                                        .child(SharedString::from(format!(
                                            "{checked_count} checked (Keep/Trash target)"
                                        ))),
                                )
                                .child(
                                    Button::new("single-clear-checked")
                                        .xsmall()
                                        .ghost()
                                        .label("Clear")
                                        .tooltip("Clear checked selection")
                                        .on_click(move |_, window, cx| {
                                            on_clear_checked(
                                                ShellViewAction::SetAllChecked(false),
                                                window,
                                                cx,
                                            );
                                        }),
                                ),
                        )
                    })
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
        let spec = resolve_empty_state(folder_path, lib.has_active_filter, ViewMode::Single);
        stage = stage.child(render_empty_stage_state("single", spec, on_empty));
    }

    stage
}

/// Render the full `Single` view: Resizable Left `Sidebar` + Center `ZoomPanViewer` + Right `Inspector`.
#[allow(clippy::too_many_arguments)]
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
    let stage = render_single_stage(lib, folder_path, zoom_state, on_action, cx);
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
        sb.render_with_main_content(
            "single-sidebar-split",
            lib,
            folder_path,
            main_area,
            window,
            cx,
        )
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
