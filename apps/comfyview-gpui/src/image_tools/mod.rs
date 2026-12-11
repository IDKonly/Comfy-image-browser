//! `Image Tools` overlay shell (`Batch Crop`, `Converter`, `Shrink`) for `apps/comfyview-gpui` (M2.2).

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Sizable as _, WindowExt as _};
use gpui_kit::{
    div, rgb, rgba, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement,
    IntoElement, ParentElement, Render, Styled, Subscription, Window,
};

use crate::app_state::ImageToolTab;
use crate::startup::CoreServices;
use crate::theme;
use crate::tokio_bridge::AppTokioRuntime;
use crate::views::{ActionSink, ActiveOverlay, ShellViewAction};

pub mod batch_crop;
pub mod converter;
pub mod shrink;

pub use batch_crop::BatchCropPanel;
pub use converter::{ConvertDirection, ConverterPanel};
pub use shrink::{ShrinkMode, ShrinkPanel};

fn tab_index(tab: ImageToolTab) -> usize {
    ImageToolTab::ALL
        .iter()
        .position(|&t| t == tab)
        .unwrap_or(0)
}

/// Persistent `Image Tools` panel controller hosting `Batch Crop`, `Converter`, and `Shrink`.
pub struct ImageToolsPanel {
    pub active_tab: ImageToolTab,
    pub batch_crop: Entity<BatchCropPanel>,
    pub converter: Entity<ConverterPanel>,
    pub shrink: Entity<ShrinkPanel>,
    sink: ActionSink,
    focus_handle: FocusHandle,
    _subs: Vec<Subscription>,
}

impl ImageToolsPanel {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        core: Arc<CoreServices>,
        tokio_rt: Arc<AppTokioRuntime>,
        sink: ActionSink,
        initial_tab: ImageToolTab,
        viewer_folder: Option<String>,
        current_image: Option<String>,
        opened_from_single: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let batch_crop = cx.new(|cx| {
            BatchCropPanel::new(
                Arc::clone(&core),
                Arc::clone(&tokio_rt),
                Rc::clone(&sink),
                viewer_folder.clone(),
                current_image.clone(),
                opened_from_single,
                window,
                cx,
            )
        });
        let converter = cx.new(|cx| {
            let mut panel = ConverterPanel::new(
                Arc::clone(&core),
                Arc::clone(&tokio_rt),
                Rc::clone(&sink),
                window,
                cx,
            );
            panel.set_viewer_folder(viewer_folder.clone());
            panel
        });
        let shrink = cx.new(|cx| {
            let mut panel = ShrinkPanel::new(
                Arc::clone(&core),
                Arc::clone(&tokio_rt),
                Rc::clone(&sink),
                window,
                cx,
            );
            panel.set_viewer_folder(viewer_folder.clone());
            panel
        });

        let subs = vec![
            cx.observe(&batch_crop, |_, _, cx| cx.notify()),
            cx.observe(&converter, |_, _, cx| cx.notify()),
            cx.observe(&shrink, |_, _, cx| cx.notify()),
        ];

        if initial_tab == ImageToolTab::BatchCrop {
            let canvas_fh = batch_crop.read(cx).canvas_focus_handle(cx);
            canvas_fh.focus(window, cx);
        }

        Self {
            active_tab: initial_tab,
            batch_crop,
            converter,
            shrink,
            sink,
            focus_handle: cx.focus_handle(),
            _subs: subs,
        }
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    pub fn focus_handle_for_active_tab(&self, cx: &App) -> FocusHandle {
        if self.active_tab == ImageToolTab::BatchCrop {
            self.batch_crop
                .read(cx)
                .crop_state
                .read(cx)
                .focus_handle
                .clone()
        } else {
            self.focus_handle.clone()
        }
    }

    pub fn set_active_tab(&mut self, tab: ImageToolTab, cx: &mut Context<Self>) {
        if self.active_tab != tab {
            self.active_tab = tab;
            cx.notify();
        }
    }

    /// Top-down tab activation invoked by `ComfyShellApp::ensure_image_tools` so `active_tab`
    /// and `BatchCrop` canvas focus stay synchronized with `ActiveOverlay::ImageTools(tab)`.
    pub fn activate_tab(&mut self, tab: ImageToolTab, window: &mut Window, cx: &mut Context<Self>) {
        self.set_active_tab(tab, cx);
        if tab == ImageToolTab::BatchCrop {
            let canvas_fh = self.batch_crop.read(cx).canvas_focus_handle(cx);
            canvas_fh.focus(window, cx);
        }
    }

    pub fn open_batch_crop_for_image(
        &mut self,
        image_path: Option<String>,
        allowed_root: Option<PathBuf>,
        opened_from_single: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_tab = ImageToolTab::BatchCrop;
        self.batch_crop.update(cx, |panel, cx| {
            panel.open_for_image(image_path, allowed_root, opened_from_single, window, cx);
        });
        cx.notify();
    }

    pub fn set_viewer_context(
        &mut self,
        viewer_folder: Option<String>,
        current_image: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let folder_conv = viewer_folder.clone();
        let folder_shrink = viewer_folder.clone();
        self.batch_crop.update(cx, |panel, cx| {
            panel.set_viewer_context(viewer_folder, current_image, cx);
        });
        self.converter.update(cx, |panel, _| {
            panel.set_viewer_folder(folder_conv);
        });
        self.shrink.update(cx, |panel, _| {
            panel.set_viewer_folder(folder_shrink);
        });
    }

    pub fn flush_pending_drops(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.batch_crop.update(cx, |panel, cx| {
            let _ = panel.flush_pending_drops(window, cx);
        });
    }

    /// Handle `Escape` inside `Image Tools`.
    ///
    /// Returns `true` when consumed internally (blurring a focused input or clearing selected
    /// crop boxes), and `false` when the overlay closes (emitting `ShellViewAction::CloseOverlay`).
    pub fn has_open_popover(&self, cx: &App) -> bool {
        self.active_tab == ImageToolTab::BatchCrop && self.batch_crop.read(cx).has_open_popover(cx)
    }

    pub fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.has_open_popover(cx) {
            return true;
        }
        if window.has_focused_input(cx) {
            self.focus_handle_for_active_tab(cx).focus(window, cx);
            return true;
        }
        if self.active_tab == ImageToolTab::BatchCrop {
            return self
                .batch_crop
                .update(cx, |panel, cx| panel.handle_escape(window, cx));
        }
        (self.sink)(ShellViewAction::CloseOverlay, window, cx);
        false
    }

    /// Returns `(custom_ime_composing, custom_text_input_focused)` for any non-component
    /// custom inputs owned by `ImageToolsPanel` (`gpui-component` `InputState`s are checked
    /// automatically via `window.focused_input(cx)` / `window.has_focused_input(cx)`).
    pub fn has_focused_custom_input(&self, _window: &Window, _cx: &App) -> (bool, bool) {
        (false, false)
    }
}

impl Render for ImageToolsPanel {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let active_tab = self.active_tab;
        let sink_tabs = Rc::clone(&self.sink);
        let sink_close = Rc::clone(&self.sink);

        let tabs = TabBar::new("image-tools-tabs")
            .segmented()
            .xsmall()
            .selected_index(tab_index(active_tab))
            .children(ImageToolTab::ALL.iter().map(|t| {
                let selector = match t {
                    ImageToolTab::BatchCrop => "image-tools-tab-batch-crop",
                    ImageToolTab::Converter => "image-tools-tab-converter",
                    ImageToolTab::Shrink => "image-tools-tab-shrink",
                };
                Tab::new()
                    .label(t.label())
                    .debug_selector(move || selector.to_string())
            }))
            .on_click(move |ix: &usize, window, cx| {
                if let Some(&tab) = ImageToolTab::ALL.get(*ix) {
                    sink_tabs(
                        ShellViewAction::OpenOverlay(ActiveOverlay::ImageTools(tab)),
                        window,
                        cx,
                    );
                }
            });

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .py_2()
            .bg(rgb(theme::SOLID_PANEL))
            .border_b_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child(format!("Image Tools — {}", active_tab.label())),
                    )
                    .child(tabs),
            )
            .child(
                Button::new("close-image-tools")
                    .xsmall()
                    .with_variant(ButtonVariant::Ghost)
                    .label("Close (Esc)")
                    .debug_selector(|| "close-image-tools".to_string())
                    .on_click(move |_, window, cx| {
                        sink_close(ShellViewAction::CloseOverlay, window, cx);
                    }),
            );

        let body = match active_tab {
            ImageToolTab::BatchCrop => self.batch_crop.clone().into_any_element(),
            ImageToolTab::Converter => self.converter.clone().into_any_element(),
            ImageToolTab::Shrink => self.shrink.clone().into_any_element(),
        };

        div()
            .id("image-tools-panel")
            .track_focus(&self.focus_handle)
            .flex_1()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(theme::SOLID_CANVAS))
            .child(header)
            .child(div().flex_1().min_h_0().flex().flex_col().child(body))
    }
}
