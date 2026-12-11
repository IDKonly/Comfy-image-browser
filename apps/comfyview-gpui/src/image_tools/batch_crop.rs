//! `BatchCropPanel` for `Image Tools` and `Single` view launch paths (M2.2).
//!
//! Wraps [`BatchCropState`] + [`BatchCropCanvasElement`], adding async full-res image loading
//! (`nas_assist::original` -> `tokio::fs::read` -> `decode_full_res_render_image`), `R x C` and
//! `W:H` numeric inputs, `settings.batch_crop` persistence (`SettingsStore::patch`), `Browse Image…`
//! and `Use Current`, `SelectionActionBar`, `CropHints` footer, `Ctrl+C`/`Ctrl+V`/`Delete`/`Backspace`
//! shortcuts, and `comfy_core::crop::batch_crop` background execution.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use comfy_core::crop::{self, CropRect};
use comfy_core::nas_assist;
use comfy_core::paths::{normalize_path, validate_path};
use comfy_core::settings::BatchCropSettings;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerState};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, rgba, App, AppContext as _, AsyncApp, Context, Entity, FocusHandle, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, RenderImage,
    SharedString, Styled, Subscription, Task, Window,
};

use crate::app_state::{bidi_ltr_path, ToastLevel};
use crate::elements::batch_crop_canvas::{
    render_selection_action_bar, BatchCropCanvasElement, BatchCropState, CropInteractionMode,
    RoundedCropRect,
};
use crate::elements::decode_full_res_render_image;
use crate::startup::CoreServices;
use crate::theme;
use crate::tokio_bridge::AppTokioRuntime;
use crate::views::{ActionSink, ShellViewAction};
use crate::win32_shell;

const SUPPORTED_CROP_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp"];

pub fn parse_positive_u32(raw: &str) -> Option<u32> {
    raw.trim().parse::<u32>().ok().filter(|&n| n >= 1)
}

pub fn resolve_allowed_root(viewer_folder: Option<&str>, image_path: &str) -> Option<PathBuf> {
    let folder = viewer_folder.map(str::trim).filter(|s| !s.is_empty())?;
    let root = Path::new(folder);
    if validate_path(root, Path::new(image_path)).is_ok() {
        Some(root.to_path_buf())
    } else {
        None
    }
}

pub fn seed_crop_recents_from_settings(state: &mut BatchCropState, cfg: &BatchCropSettings) {
    let grids: Vec<(u32, u32)> = cfg
        .recent_grids
        .iter()
        .copied()
        .filter(|&[r, c]| r >= 1 && c >= 1)
        .map(|[r, c]| (r, c))
        .take(3)
        .collect();
    if !grids.is_empty() {
        state.recent_grids = grids;
    }

    let ratios: Vec<(u32, u32)> = cfg
        .recent_ratios
        .iter()
        .copied()
        .filter(|&[w, h]| w >= 1 && h >= 1)
        .map(|[w, h]| (w, h))
        .take(3)
        .collect();
    if !ratios.is_empty() {
        state.recent_ratios = ratios;
    }
}

pub fn rounded_to_core_rects(rects: &[RoundedCropRect]) -> Vec<CropRect> {
    rects
        .iter()
        .map(|r| CropRect {
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
        })
        .collect()
}

fn file_name_of(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.to_string())
}

async fn load_full_res_crop_image(
    path: String,
) -> Result<(Arc<RenderImage>, u32, u32, usize), String> {
    let bytes = match nas_assist::original(&path).await {
        Some(Ok(b)) => b,
        Some(Err(err)) => {
            log::warn!(
                "[batch_crop] NAS original fetch failed for {path} ({err}); falling back to disk"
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

pub struct BatchCropPanel {
    core: Arc<CoreServices>,
    tokio_rt: Arc<AppTokioRuntime>,
    sink: ActionSink,
    focus_handle: FocusHandle,
    pub crop_state: Entity<BatchCropState>,
    pub target_path: Option<String>,
    pub allowed_root: Option<PathBuf>,
    pub viewer_folder: Option<String>,
    pub viewer_current_image: Option<String>,
    pub opened_from_single: bool,
    pub loading: bool,
    pub load_error: Option<String>,
    load_gen: Arc<AtomicU64>,
    _load_task: Option<Task<()>>,
    grid_rows_input: Entity<InputState>,
    grid_cols_input: Entity<InputState>,
    ratio_w_input: Entity<InputState>,
    ratio_h_input: Entity<InputState>,
    _subs: Vec<Subscription>,
}

impl BatchCropPanel {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        core: Arc<CoreServices>,
        tokio_rt: Arc<AppTokioRuntime>,
        sink: ActionSink,
        viewer_folder: Option<String>,
        current_image: Option<String>,
        opened_from_single: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_bc = core.settings.get().batch_crop;
        let crop_state = cx.new(|cx| {
            let mut s = BatchCropState::new(window, cx);
            seed_crop_recents_from_settings(&mut s, &initial_bc);
            s
        });

        let (init_r, init_c, init_rw, init_rh) = {
            let s = crop_state.read(cx);
            (
                s.grid_rows.to_string(),
                s.grid_cols.to_string(),
                s.custom_ratio_w.to_string(),
                s.custom_ratio_h.to_string(),
            )
        };

        let grid_rows_input = cx.new(|cx| InputState::new(window, cx).default_value(init_r));
        let grid_cols_input = cx.new(|cx| InputState::new(window, cx).default_value(init_c));
        let ratio_w_input = cx.new(|cx| InputState::new(window, cx).default_value(init_rw));
        let ratio_h_input = cx.new(|cx| InputState::new(window, cx).default_value(init_rh));

        let mut subs = vec![cx.observe(&crop_state, |_, _, cx| cx.notify())];

        subs.push(cx.subscribe_in(
            &grid_rows_input,
            window,
            |this: &mut Self, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.apply_grid_from_inputs(window, cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &grid_cols_input,
            window,
            |this: &mut Self, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.apply_grid_from_inputs(window, cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &ratio_w_input,
            window,
            |this: &mut Self, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.apply_ratio_from_inputs(window, cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &ratio_h_input,
            window,
            |this: &mut Self, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.apply_ratio_from_inputs(window, cx);
                }
            },
        ));

        let mut panel = Self {
            core,
            tokio_rt,
            sink,
            focus_handle: cx.focus_handle(),
            crop_state,
            target_path: None,
            allowed_root: None,
            viewer_folder: viewer_folder.clone(),
            viewer_current_image: current_image.clone(),
            opened_from_single,
            loading: false,
            load_error: None,
            load_gen: Arc::new(AtomicU64::new(0)),
            _load_task: None,
            grid_rows_input,
            grid_cols_input,
            ratio_w_input,
            ratio_h_input,
            _subs: subs,
        };

        if let Some(img_path) = current_image {
            let root = resolve_allowed_root(viewer_folder.as_deref(), &img_path);
            panel.load_image(img_path, root, cx);
        }

        panel
    }

    pub fn set_viewer_context(
        &mut self,
        viewer_folder: Option<String>,
        current_image: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.viewer_folder = viewer_folder;
        self.viewer_current_image = current_image;
        cx.notify();
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    pub fn canvas_focus_handle(&self, cx: &App) -> FocusHandle {
        self.crop_state.read(cx).focus_handle.clone()
    }

    pub fn focus_canvas(&self, window: &mut Window, cx: &mut App) {
        let fh = self.crop_state.read(cx).focus_handle.clone();
        fh.focus(window, cx);
    }

    pub fn grid_rows_input(&self) -> &Entity<InputState> {
        &self.grid_rows_input
    }

    pub fn color_picker(&self, cx: &App) -> Entity<ColorPickerState> {
        self.crop_state.read(cx).color_picker.clone()
    }

    pub fn has_open_popover(&self, cx: &App) -> bool {
        self.crop_state.read(cx).color_picker.read(cx).is_open()
    }

    pub fn open_for_image(
        &mut self,
        image_path: Option<String>,
        allowed_root: Option<PathBuf>,
        opened_from_single: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.opened_from_single = opened_from_single;
        if let Some(img_path) = image_path {
            if opened_from_single || self.target_path.is_none() {
                let norm = normalize_path(&img_path);
                let resolved_root =
                    allowed_root.filter(|r| validate_path(r, Path::new(&norm)).is_ok());
                self.load_image(norm, resolved_root, cx);
            }
        }
        self.focus_canvas(window, cx);
        cx.notify();
    }

    pub fn load_image(
        &mut self,
        path: String,
        allowed_root: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let norm_path = normalize_path(&path);
        let file_name = file_name_of(&norm_path);
        let next_gen = self.load_gen.fetch_add(1, Ordering::AcqRel) + 1;
        self.target_path = Some(norm_path.clone());
        self.allowed_root = allowed_root;
        self.loading = true;
        self.load_error = None;
        self.crop_state.update(cx, |s, cx| {
            s.set_image(file_name.clone(), None, 0, 0, cx);
        });

        let (tx, rx) = tokio::sync::oneshot::channel();
        let path_bg = norm_path.clone();
        if let Err(err) = self.tokio_rt.spawn_on_tokio(async move {
            let res = load_full_res_crop_image(path_bg).await;
            let _ = tx.send(res);
        }) {
            self.loading = false;
            self.load_error = Some(err.to_string());
            cx.notify();
            return;
        }

        let gen_counter = Arc::clone(&self.load_gen);
        let weak = cx.entity().downgrade();
        self._load_task = Some(cx.spawn(async move |_, async_cx: &mut AsyncApp| {
            let Ok(res) = rx.await else {
                return;
            };
            let _ = weak.update(async_cx, |this, cx| {
                if gen_counter.load(Ordering::Acquire) != next_gen
                    || this.target_path.as_deref() != Some(norm_path.as_str())
                {
                    return;
                }
                this.loading = false;
                match res {
                    Ok((img, w, h, _)) => {
                        this.load_error = None;
                        this.crop_state.update(cx, |s, cx| {
                            s.set_image(file_name.clone(), Some(img), w, h, cx);
                        });
                    }
                    Err(err) => {
                        this.load_error = Some(err);
                        this.crop_state.update(cx, |s, cx| {
                            s.set_image(file_name.clone(), None, 0, 0, cx);
                        });
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn dialog_initial_dir(&self) -> Option<PathBuf> {
        self.target_path
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                self.viewer_current_image
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| {
                self.viewer_folder
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| {
                self.core
                    .settings
                    .get()
                    .session
                    .folder_path
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
            })
    }

    fn browse_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial_dir = self.dialog_initial_dir();
        let fut = win32_shell::open_file_dialog_with_filter_at(
            window,
            "Select Image for Batch Crop",
            "Images",
            SUPPORTED_CROP_EXTENSIONS,
            initial_dir.as_deref(),
        );
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, async_cx| {
            let Some(picked) = fut.await else {
                return;
            };
            let path = normalize_path(&picked.to_string_lossy());
            let _ = async_cx.update(|_, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.opened_from_single = false;
                    this.load_image(path, None, cx);
                });
            });
        })
        .detach();
    }

    fn use_current_image(&mut self, cx: &mut Context<Self>) {
        let Some(cur) = self.viewer_current_image.clone() else {
            return;
        };
        let root = resolve_allowed_root(self.viewer_folder.as_deref(), &cur);
        self.load_image(cur, root, cx);
    }

    fn persist_recents(&self, cx: &App) {
        let (grids, ratios) = {
            let s = self.crop_state.read(cx);
            let grids: Vec<[u32; 2]> = s.recent_grids.iter().map(|&(r, c)| [r, c]).collect();
            let ratios: Vec<[u32; 2]> = s.recent_ratios.iter().map(|&(w, h)| [w, h]).collect();
            (grids, ratios)
        };
        let _ = self.core.settings.patch(serde_json::json!({
            "batchCrop": {
                "recentGrids": grids,
                "recentRatios": ratios,
            }
        }));
    }

    fn apply_grid_from_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let r = parse_positive_u32(&self.grid_rows_input.read(cx).value());
        let c = parse_positive_u32(&self.grid_cols_input.read(cx).value());
        let (Some(rows), Some(cols)) = (r, c) else {
            (self.sink)(
                ShellViewAction::ShowToast {
                    message: "Grid rows and columns must be >= 1".to_string(),
                    level: ToastLevel::Error,
                },
                window,
                cx,
            );
            return;
        };
        self.trigger_add_grid(rows, cols, window, cx);
    }

    fn trigger_add_grid(
        &mut self,
        rows: u32,
        cols: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let added = self
            .crop_state
            .update(cx, |s, cx| s.add_grid(rows, cols, cx));
        if added {
            self.grid_rows_input
                .update(cx, |i, cx| i.set_value(rows.to_string(), window, cx));
            self.grid_cols_input
                .update(cx, |i, cx| i.set_value(cols.to_string(), window, cx));
            self.persist_recents(cx);
        } else {
            (self.sink)(
                ShellViewAction::ShowToast {
                    message: "Load an image before adding a crop grid".to_string(),
                    level: ToastLevel::Info,
                },
                window,
                cx,
            );
        }
        added
    }

    fn apply_ratio_from_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let w = parse_positive_u32(&self.ratio_w_input.read(cx).value());
        let h = parse_positive_u32(&self.ratio_h_input.read(cx).value());
        let (Some(rw), Some(rh)) = (w, h) else {
            (self.sink)(
                ShellViewAction::ShowToast {
                    message: "Aspect ratio W:H values must be >= 1".to_string(),
                    level: ToastLevel::Error,
                },
                window,
                cx,
            );
            return;
        };
        self.trigger_apply_ratio(rw, rh, window, cx);
    }

    fn trigger_apply_ratio(
        &mut self,
        w: u32,
        h: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let ok = self.crop_state.update(cx, |s, cx| s.apply_ratio(w, h, cx));
        if ok {
            self.ratio_w_input
                .update(cx, |i, cx| i.set_value(w.to_string(), window, cx));
            self.ratio_h_input
                .update(cx, |i, cx| i.set_value(h.to_string(), window, cx));
            self.persist_recents(cx);
        }
        ok
    }

    pub fn save_batch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target_path) = self.target_path.clone() else {
            return;
        };
        let Some((rounded, fill_rgb)) = self.crop_state.update(cx, |s, cx| s.begin_save(cx)) else {
            return;
        };
        let rects = rounded_to_core_rects(&rounded);
        let allowed_root = self.allowed_root.clone();
        let opened_from_single = self.opened_from_single;
        let sink = Rc::clone(&self.sink);
        let crop_state = self.crop_state.clone();

        let bg = cx.background_executor().spawn(async move {
            crop::batch_crop(
                allowed_root.as_deref(),
                &target_path,
                &rects,
                Some(fill_rgb),
            )
        });

        cx.spawn_in(window, async move |_, async_cx| {
            let result = bg.await;
            let _ = async_cx.update(|window, cx| {
                crop_state.update(cx, |s, cx| s.finish_save(cx));
                match result {
                    Ok(saved) => {
                        let count = saved.len();
                        sink(
                            ShellViewAction::ShowToast {
                                message: format!(
                                    "Saved {count} crop{} into cropped/",
                                    if count == 1 { "" } else { "s" }
                                ),
                                level: ToastLevel::Success,
                            },
                            window,
                            cx,
                        );
                        if opened_from_single {
                            sink(ShellViewAction::CloseOverlay, window, cx);
                        }
                    }
                    Err(err) => {
                        sink(
                            ShellViewAction::ShowToast {
                                message: format!("Batch crop failed: {err}"),
                                level: ToastLevel::Error,
                            },
                            window,
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    pub fn flush_pending_drops(&mut self, window: &mut Window, cx: &mut App) -> usize {
        self.crop_state
            .update(cx, |s, cx| s.flush_pending_drops(window, cx))
    }

    /// First `Esc` deselects boxes (or blurs focused numeric input) and returns `true`;
    /// second `Esc` emits `CloseOverlay` and returns `false`.
    pub fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.has_open_popover(cx) {
            return true;
        }
        if window.has_focused_input(cx) {
            self.focus_canvas(window, cx);
            return true;
        }
        let cleared = self.crop_state.update(cx, |s, cx| s.handle_escape(cx));
        if cleared {
            return true;
        }
        (self.sink)(ShellViewAction::CloseOverlay, window, cx);
        false
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_focused_input(cx) {
            return;
        }
        let m = &event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if m.control && !m.alt && !m.platform && key.eq_ignore_ascii_case("c") {
            let copied = self
                .crop_state
                .update(cx, |s, _| s.copy_selected_size().is_some());
            if copied {
                cx.stop_propagation();
            }
        } else if m.control && !m.alt && !m.platform && key.eq_ignore_ascii_case("v") {
            let pasted = self
                .crop_state
                .update(cx, |s, cx| s.paste_size(cx).is_some());
            if pasted {
                cx.stop_propagation();
            }
        } else if !m.control && !m.alt && !m.platform && matches!(key, "delete" | "backspace") {
            let deleted = self
                .crop_state
                .update(cx, |s, cx| s.delete_selected(cx) > 0);
            if deleted {
                cx.stop_propagation();
            }
        }
    }
}

impl Render for BatchCropPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (
            color_picker,
            recent_grids,
            recent_ratios,
            locked_ratio,
            snap_enabled,
            saving,
            rect_count,
            has_image,
            show_selection_bar,
            file_name,
        ) = {
            let s = self.crop_state.read(cx);
            (
                s.color_picker.clone(),
                s.recent_grids.clone(),
                s.recent_ratios.clone(),
                s.locked_ratio,
                s.snap_enabled,
                s.saving,
                s.rects.len(),
                s.image.is_some(),
                !s.selected_ids.is_empty() && s.mode == CropInteractionMode::None,
                s.file_name.to_string(),
            )
        };

        let has_current = self.viewer_current_image.is_some();
        let can_use_current = self.viewer_current_image.as_ref().is_some_and(|cur| {
            self.target_path
                .as_ref()
                .is_none_or(|t| !t.eq_ignore_ascii_case(cur))
        });

        let mut toolbar_left = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                Button::new("bc-browse-image")
                    .xsmall()
                    .secondary()
                    .icon(Icon::new(IconName::FolderOpen))
                    .label("Browse Image…")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.browse_image(window, cx);
                    })),
            )
            .when(has_current, |el| {
                el.child(
                    Button::new("bc-use-current")
                        .xsmall()
                        .ghost()
                        .disabled(!can_use_current)
                        .label("Use Current")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.use_current_image(cx);
                        })),
                )
            })
            .child(div().w(px(1.)).h(px(18.)).bg(rgba(theme::BORDER_DEFAULT)))
            // R x C Grid controls
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .bg(rgb(theme::SOLID_ACTIVE))
                    .border_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .child(
                        div()
                            .w(px(40.))
                            .child(Input::new(&self.grid_rows_input).xsmall()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("×"),
                    )
                    .child(
                        div()
                            .w(px(40.))
                            .child(Input::new(&self.grid_cols_input).xsmall()),
                    )
                    .child(
                        Button::new("bc-add-grid")
                            .xsmall()
                            .primary()
                            .disabled(!has_image)
                            .label("Add Grid")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.apply_grid_from_inputs(window, cx);
                            })),
                    ),
            );

        for (ix, &(r, c)) in recent_grids.iter().enumerate() {
            toolbar_left = toolbar_left.child(
                Button::new(("bc-recent-grid", ix))
                    .xsmall()
                    .ghost()
                    .disabled(!has_image)
                    .label(format!("{r}×{c}"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.trigger_add_grid(r, c, window, cx);
                    })),
            );
        }

        toolbar_left = toolbar_left
            .child(div().w(px(1.)).h(px(18.)).bg(rgba(theme::BORDER_DEFAULT)))
            // Free + W:H Ratio controls
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .bg(rgb(theme::SOLID_ACTIVE))
                    .border_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .child(
                        Button::new("bc-ratio-free")
                            .xsmall()
                            .with_variant(if locked_ratio.is_none() {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Ghost
                            })
                            .label("Free")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.crop_state.update(cx, |s, cx| s.clear_ratio(cx));
                            })),
                    )
                    .child(
                        div()
                            .w(px(36.))
                            .child(Input::new(&self.ratio_w_input).xsmall()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(":"),
                    )
                    .child(
                        div()
                            .w(px(36.))
                            .child(Input::new(&self.ratio_h_input).xsmall()),
                    )
                    .child(
                        Button::new("bc-ratio-set")
                            .xsmall()
                            .secondary()
                            .label("Set")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.apply_ratio_from_inputs(window, cx);
                            })),
                    ),
            );

        for (ix, &(rw, rh)) in recent_ratios.iter().enumerate() {
            let active = locked_ratio.is_some_and(|v| (v - (rw as f32 / rh as f32)).abs() < 1e-3);
            toolbar_left = toolbar_left.child(
                Button::new(("bc-recent-ratio", ix))
                    .xsmall()
                    .with_variant(if active {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .label(format!("{rw}:{rh}"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.trigger_apply_ratio(rw, rh, window, cx);
                    })),
            );
        }

        let toolbar_right = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_shrink_0()
            .child(
                Button::new("bc-snap")
                    .xsmall()
                    .with_variant(if snap_enabled {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .label("Snap")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.crop_state.update(cx, |s, cx| {
                            s.snap_enabled = !s.snap_enabled;
                            cx.notify();
                        });
                    })),
            )
            .child(ColorPicker::new(&color_picker).xsmall().label("Fill"))
            .child(
                Button::new("bc-process-batch")
                    .xsmall()
                    .primary()
                    .disabled(saving || rect_count == 0 || self.target_path.is_none())
                    .label(if saving {
                        "Processing…".to_string()
                    } else {
                        format!("Process Batch ({rect_count})")
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.save_batch(window, cx);
                    })),
            );

        let toolbar = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .py_1p5()
            .bg(rgb(theme::SOLID_PANEL))
            .border_b_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .child(toolbar_left)
            .child(toolbar_right);

        let selection_bar = if show_selection_bar {
            render_selection_action_bar(&self.crop_state, cx)
        } else {
            None
        };

        let crop_focus = self.crop_state.read(cx).focus_handle.clone();
        let mut stage = div()
            .id("batch-crop-stage")
            .track_focus(&crop_focus)
            .relative()
            .flex_1()
            .min_h_0()
            .bg(rgb(theme::SOLID_CANVAS))
            .child(BatchCropCanvasElement::new(
                "shell-batch-crop",
                self.crop_state.clone(),
            ));

        if !has_image {
            let status_msg = if self.loading {
                "Loading image…".to_string()
            } else if let Some(err) = &self.load_error {
                format!("Failed to load image: {err}")
            } else {
                "Select an image to begin batch cropping".to_string()
            };
            stage = stage.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .text_color(if self.load_error.is_some() {
                                rgb(theme::ACCENT_RED_TEXT)
                            } else {
                                rgb(theme::TEXT_SECONDARY)
                            })
                            .child(status_msg),
                    )
                    .when(!self.loading, |el| {
                        el.child(
                            Button::new("bc-empty-browse")
                                .small()
                                .primary()
                                .icon(Icon::new(IconName::FolderOpen))
                                .label("Browse Image…")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.browse_image(window, cx);
                                })),
                        )
                    }),
            );
        }

        if let Some(bar) = selection_bar {
            stage = stage.child(
                div()
                    .absolute()
                    .bottom(px(16.))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(bar),
            );
        }

        let display_name = if file_name.is_empty() {
            "No image loaded".to_string()
        } else {
            bidi_ltr_path(&file_name)
        };

        let hints_footer = div()
            .h_9()
            .px_4()
            .bg(rgb(theme::SOLID_BASE))
            .border_t_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .flex()
            .items_center()
            .justify_between()
            .text_xs()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("Drag to Draw")
                    .child(
                        div()
                            .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                            .child("Shift+Click: Multi-select"),
                    )
                    .child(
                        div()
                            .text_color(rgb(theme::ACCENT_AMBER_TEXT))
                            .child("Shift+Drag: Axis/Ratio Lock"),
                    )
                    .child(
                        div()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child("Alt: Ignore Snap · Ctrl+C/V · Del"),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(theme::TEXT_SECONDARY))
                    .child(SharedString::from(display_name)),
            );

        div()
            .id("batch-crop-panel")
            .track_focus(&self.focus_handle)
            .flex_1()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.handle_key_down(event, window, cx);
            }))
            .child(toolbar)
            .child(stage)
            .child(hints_footer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::masonry::generate_solid_render_image;
    use gpui_kit::{TestAppContext, VisualTestContext};
    use std::sync::Mutex;

    #[test]
    fn image_tools_batch_crop_settings_load_and_patch_persistence() {
        let app_dir = tempfile::tempdir().unwrap();
        let svc = Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());

        // Pre-seed settings.json with custom batchCrop recents + existing session field
        svc.settings
            .patch(serde_json::json!({
                "session": { "folderPath": "C:/test/library" },
                "batchCrop": {
                    "recentGrids": [[4, 2], [3, 3]],
                    "recentRatios": [[4, 5], [16, 9]]
                }
            }))
            .unwrap();

        let loaded = svc.settings.get();
        assert_eq!(loaded.batch_crop.recent_grids, vec![[4, 2], [3, 3]]);
        assert_eq!(loaded.batch_crop.recent_ratios, vec![[4, 5], [16, 9]]);

        // Patch only batchCrop and verify session.folderPath is preserved
        svc.settings
            .patch(serde_json::json!({
                "batchCrop": {
                    "recentGrids": [[5, 5], [4, 2], [3, 3]],
                    "recentRatios": [[2, 3], [4, 5], [16, 9]]
                }
            }))
            .unwrap();

        let reloaded = svc.settings.get();
        assert_eq!(
            reloaded.session.folder_path.as_deref(),
            Some("C:/test/library")
        );
        assert_eq!(
            reloaded.batch_crop.recent_grids,
            vec![[5, 5], [4, 2], [3, 3]]
        );
        assert_eq!(
            reloaded.batch_crop.recent_ratios,
            vec![[2, 3], [4, 5], [16, 9]]
        );
    }

    #[gpui_kit::test]
    fn image_tools_batch_crop_panel_shortcuts_recents_and_core_crop(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let app_dir = tempfile::tempdir().unwrap();
        let img_dir = tempfile::tempdir().unwrap();
        let img_path = img_dir.path().join("sample.png");
        image::RgbaImage::from_pixel(64, 64, image::Rgba([20, 40, 60, 255]))
            .save(&img_path)
            .unwrap();

        let core =
            Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
        let recorded: Arc<Mutex<Vec<ShellViewAction>>> = Arc::new(Mutex::new(Vec::new()));
        let rec_clone = Arc::clone(&recorded);
        let sink: ActionSink = Rc::new(move |act, _, _| {
            rec_clone.lock().unwrap().push(act);
        });

        let (wh, panel) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    gpui_kit::WindowOptions {
                        window_bounds: Some(gpui_kit::WindowBounds::Windowed(
                            gpui_kit::Bounds::new(
                                gpui_kit::point(px(0.), px(0.)),
                                gpui_kit::size(px(900.), px(640.)),
                            ),
                        )),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        cx.new(|cx| {
                            BatchCropPanel::new(
                                Arc::clone(&core),
                                Arc::clone(&tokio_rt),
                                sink.clone(),
                                Some(img_dir.path().to_string_lossy().to_string()),
                                None,
                                false,
                                window,
                                cx,
                            )
                        })
                    },
                )
            })
            .expect("open BatchCropPanel test window");
        let mut vcx = VisualTestContext::from_window(wh, cx);
        vcx.run_until_parked();

        // Populate test image directly and test grid/ratio persistence + copy/paste/delete + Esc
        let render_img = generate_solid_render_image(64, 64, [20, 40, 60, 255]);
        vcx.update(|window, cx| {
            panel.update(cx, |p, cx| {
                p.target_path = Some(normalize_path(&img_path.to_string_lossy()));
                p.allowed_root = Some(img_dir.path().to_path_buf());
                p.crop_state.update(cx, |s, cx| {
                    s.set_image("sample.png", Some(render_img), 64, 64, cx);
                });
                assert!(p.trigger_add_grid(2, 3, window, cx));
                assert!(p.trigger_apply_ratio(4, 5, window, cx));
            });
        });

        let saved_bc = core.settings.get().batch_crop;
        assert_eq!(saved_bc.recent_grids[0], [2, 3]);
        assert_eq!(saved_bc.recent_ratios[0], [4, 5]);

        // Copy size -> paste size -> delete selected -> Esc deselect -> Esc close
        vcx.update(|window, cx| {
            panel.update(cx, |p, cx| {
                p.crop_state.update(cx, |s, cx| {
                    assert_eq!(s.rects.len(), 6);
                    assert!(s.copy_selected_size().is_some());
                    assert!(s.paste_size(cx).is_some());
                    assert_eq!(s.rects.len(), 7);
                    assert_eq!(s.selected_ids.len(), 1);
                    assert_eq!(s.delete_selected(cx), 1);
                    assert_eq!(s.rects.len(), 6);

                    // Select one rect, verify 1st Esc clears selection without closing, 2nd Esc closes
                    s.selected_ids = vec![s.rects[0].id];
                });
                assert!(p.handle_escape(window, cx));
                assert!(!p.handle_escape(window, cx));
            });
        });
        assert!(recorded
            .lock()
            .unwrap()
            .iter()
            .any(|a| matches!(a, ShellViewAction::CloseOverlay)));

        // Verify saving guard & core batch_crop output
        let (rounded, fill) = panel.update(&mut vcx, |p, cx| {
            p.crop_state.update(cx, |s, cx| s.begin_save(cx).unwrap())
        });
        let rects = rounded_to_core_rects(&rounded);
        let produced = crop::batch_crop(
            Some(img_dir.path()),
            &img_path.to_string_lossy(),
            &rects,
            Some(fill),
        )
        .unwrap();
        assert_eq!(produced.len(), 6);
        panel.update(&mut vcx, |p, cx| {
            p.crop_state.update(cx, |s, cx| {
                s.finish_save(cx);
                assert!(!s.saving);
            });
        });
    }

    #[gpui_kit::test]
    fn image_tools_batch_crop_canvas_click_and_input_escape_shortcuts(cx: &mut TestAppContext) {
        use gpui_kit::{Focusable as _, Modifiers, MouseButton};

        cx.update(gpui_kit::init);
        let app_dir = tempfile::tempdir().unwrap();
        let img_dir = tempfile::tempdir().unwrap();
        let img_path = img_dir.path().join("sample.png");
        image::RgbaImage::from_pixel(400, 400, image::Rgba([20, 40, 60, 255]))
            .save(&img_path)
            .unwrap();

        let core =
            Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
        let sink: ActionSink = Rc::new(|_, _, _| {});

        let (wh, panel) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    gpui_kit::WindowOptions {
                        window_bounds: Some(gpui_kit::WindowBounds::Windowed(
                            gpui_kit::Bounds::new(
                                gpui_kit::point(px(0.), px(0.)),
                                gpui_kit::size(px(960.), px(720.)),
                            ),
                        )),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        cx.new(|cx| {
                            BatchCropPanel::new(
                                Arc::clone(&core),
                                Arc::clone(&tokio_rt),
                                sink.clone(),
                                Some(img_dir.path().to_string_lossy().to_string()),
                                None,
                                false,
                                window,
                                cx,
                            )
                        })
                    },
                )
            })
            .expect("open BatchCropPanel test window");
        let mut vcx = VisualTestContext::from_window(wh, cx);
        vcx.run_until_parked();

        let render_img = generate_solid_render_image(400, 400, [20, 40, 60, 255]);
        vcx.update(|window, cx| {
            panel.update(cx, |p, cx| {
                p.target_path = Some(normalize_path(&img_path.to_string_lossy()));
                p.allowed_root = Some(img_dir.path().to_path_buf());
                p.crop_state.update(cx, |s, cx| {
                    s.set_image("sample.png", Some(render_img), 400, 400, cx);
                });
                assert!(p.trigger_add_grid(2, 2, window, cx));
            });
        });
        vcx.run_until_parked();

        // 1. Click BatchCropCanvasElement -> focuses BatchCropState::focus_handle,
        //    which bubbles keystrokes to BatchCropPanel::handle_key_down.
        let rect0_center = panel.read_with(&vcx, |p, cx| {
            let s = p.crop_state.read(cx);
            assert_eq!(s.rects.len(), 4);
            s.natural_rect_to_screen(s.rects[0]).center()
        });
        vcx.simulate_mouse_down(rect0_center, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(rect0_center, MouseButton::Left, Modifiers::none());
        vcx.run_until_parked();

        vcx.update(|window, cx| {
            let crop_fh = panel.read(cx).crop_state.read(cx).focus_handle.clone();
            assert!(crop_fh.is_focused(window));
        });

        vcx.simulate_keystrokes("ctrl-c ctrl-v");
        vcx.run_until_parked();
        panel.read_with(&vcx, |p, cx| {
            assert_eq!(
                p.crop_state.read(cx).rects.len(),
                5,
                "ctrl-c + ctrl-v after clicking canvas must paste 5th rect"
            );
        });

        vcx.simulate_keystrokes("delete");
        vcx.run_until_parked();
        panel.read_with(&vcx, |p, cx| {
            assert_eq!(
                p.crop_state.read(cx).rects.len(),
                4,
                "delete after clicking canvas must remove pasted rect"
            );
        });

        // 2. Focus R x C InputState: ctrl-c/ctrl-v/delete must NOT mutate rects while input focused;
        //    after handle_escape blurs input to canvas focus_handle, ctrl-c/ctrl-v/delete MUST work.
        vcx.update(|window, cx| {
            let input_fh = panel.read(cx).grid_rows_input().read(cx).focus_handle(cx);
            input_fh.focus(window, cx);
            panel.update(cx, |p, cx| {
                p.crop_state.update(cx, |s, cx| {
                    s.selected_ids = vec![s.rects[0].id];
                    cx.notify();
                });
            });
        });
        vcx.run_until_parked();
        assert!(vcx.update(|window, cx| window.has_focused_input(cx)));

        vcx.simulate_keystrokes("ctrl-c ctrl-v delete");
        vcx.run_until_parked();
        panel.read_with(&vcx, |p, cx| {
            assert_eq!(
                p.crop_state.read(cx).rects.len(),
                4,
                "shortcuts must be ignored while R x C InputState is focused"
            );
        });

        vcx.update(|window, cx| {
            let handled = panel.update(cx, |p, cx| p.handle_escape(window, cx));
            assert!(handled);
            assert!(!window.has_focused_input(cx));
        });
        vcx.run_until_parked();

        vcx.simulate_keystrokes("ctrl-c ctrl-v");
        vcx.run_until_parked();
        panel.read_with(&vcx, |p, cx| {
            assert_eq!(
                p.crop_state.read(cx).rects.len(),
                5,
                "ctrl-c + ctrl-v after Esc-blurring input must paste 5th rect"
            );
        });

        vcx.simulate_keystrokes("delete");
        vcx.run_until_parked();
        panel.read_with(&vcx, |p, cx| {
            assert_eq!(
                p.crop_state.read(cx).rects.len(),
                4,
                "delete after Esc-blurring input must remove pasted rect"
            );
        });
    }
}
