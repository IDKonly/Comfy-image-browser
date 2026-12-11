//! GPU-accelerated `ZoomPanViewer` GPUI `Element` for `Single` view:
//! cursor-anchored wheel zoom (`1.15x`, `0.1..10.0`), window-level drag pan,
//! `Fit`/`200%`/`±0.25` toolbar, progressive preview -> full-res `Arc<RenderImage>`, and `onError`.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::Sizable as _;
use gpui_kit::{
    div, fill, point, px, relative, rgb, rgba, size, App, Bounds, ContentMask, Context, Corners,
    CursorStyle, Element, ElementId, Entity, FocusHandle, Focusable, GlobalElementId, Hitbox,
    InspectorElementId, InteractiveElement, Interactivity, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, RenderImage, ScrollEvent,
    SharedString, StatefulInteractiveElement, StyleRefinement, Styled, Window,
};

use crate::elements::{
    clamp_zoom_scale, paint_badge, scroll_delta_y_px, transformed_image_bounds, zoom_around_point,
    WHEEL_ZOOM_FACTOR,
};

#[derive(Debug, Clone, PartialEq)]
pub struct ZoomPanViewSnapshot {
    pub image_id: SharedString,
    pub scale: f32,
    pub pan: Point<f32>,
    pub lock_transform: bool,
    pub has_full_image: bool,
    pub has_preview: bool,
    pub load_error: Option<SharedString>,
}

pub struct ZoomPanState {
    focus_handle: FocusHandle,
    image_id: SharedString,
    preview_image: Option<Arc<RenderImage>>,
    full_image: Option<Arc<RenderImage>>,
    natural_size: Option<(u32, u32)>,
    load_error: Option<SharedString>,
    scale: f32,
    pan: Point<f32>,
    lock_transform: bool,
    is_dragging: bool,
    drag_start_cursor: Point<f32>,
    drag_start_pan: Point<f32>,
    last_stage_bounds: Bounds<Pixels>,
    pending_drops: Vec<Arc<RenderImage>>,
}

impl ZoomPanState {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            image_id: SharedString::default(),
            preview_image: None,
            full_image: None,
            natural_size: None,
            load_error: None,
            scale: 1.0,
            pan: point(0.0, 0.0),
            lock_transform: false,
            is_dragging: false,
            drag_start_cursor: point(0.0, 0.0),
            drag_start_pan: point(0.0, 0.0),
            last_stage_bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(800.0), px(600.0))),
            pending_drops: Vec::new(),
        }
    }

    pub fn snapshot(&self) -> ZoomPanViewSnapshot {
        ZoomPanViewSnapshot {
            image_id: self.image_id.clone(),
            scale: self.scale,
            pan: self.pan,
            lock_transform: self.lock_transform,
            has_full_image: self.full_image.is_some(),
            has_preview: self.preview_image.is_some(),
            load_error: self.load_error.clone(),
        }
    }

    pub fn lock_transform(&self) -> bool {
        self.lock_transform
    }

    pub fn set_lock_transform(&mut self, locked: bool, cx: &mut Context<Self>) {
        if self.lock_transform != locked {
            self.lock_transform = locked;
            cx.notify();
        }
    }

    pub fn toggle_lock_transform(&mut self, cx: &mut Context<Self>) {
        self.lock_transform = !self.lock_transform;
        cx.notify();
    }

    pub fn queue_drop_if_not_active(&mut self, img: Arc<RenderImage>) {
        if self
            .full_image
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, &img))
        {
            return;
        }
        self.pending_drops.push(img);
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    pub fn pan(&self) -> Point<f32> {
        self.pan
    }

    pub fn image_id(&self) -> &str {
        self.image_id.as_ref()
    }

    pub fn is_dragging(&self) -> bool {
        self.is_dragging
    }

    pub fn set_source(
        &mut self,
        image_id: impl Into<SharedString>,
        preview: Option<Arc<RenderImage>>,
        natural_size: Option<(u32, u32)>,
        reset_transform: bool,
        cx: &mut Context<Self>,
    ) {
        let next_id: SharedString = image_id.into();
        let is_empty = next_id.is_empty();
        let path_changed = next_id != self.image_id;
        self.image_id = next_id;
        if let Some(old_full) = self.full_image.take() {
            self.pending_drops.push(old_full);
        }
        // `preview_image` is borrowed from `MasonryState::texture_cache`, which owns its GPU atlas
        // eviction lifecycle; never push it into `pending_drops` or we evict live grid tiles.
        self.preview_image = preview;
        self.natural_size = natural_size;
        self.load_error = None;
        self.is_dragging = false;
        if is_empty || ((reset_transform || path_changed) && !self.lock_transform) {
            self.scale = 1.0;
            self.pan = point(0.0, 0.0);
        }
        cx.notify();
    }

    pub fn set_preview(
        &mut self,
        image_id: &str,
        preview: Arc<RenderImage>,
        cx: &mut Context<Self>,
    ) {
        if self.image_id.as_ref() != image_id {
            return;
        }
        self.preview_image = Some(preview);
        cx.notify();
    }

    pub fn set_full_image(
        &mut self,
        image_id: &str,
        full: Arc<RenderImage>,
        natural_w: u32,
        natural_h: u32,
        cx: &mut Context<Self>,
    ) {
        if self.image_id.as_ref() != image_id {
            self.pending_drops.push(full);
            return;
        }
        if let Some(old) = self.full_image.replace(full) {
            self.pending_drops.push(old);
        }
        self.natural_size = Some((natural_w.max(1), natural_h.max(1)));
        self.load_error = None;
        cx.notify();
    }

    pub fn set_error(
        &mut self,
        image_id: &str,
        error: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        if self.image_id.as_ref() != image_id {
            return;
        }
        self.load_error = Some(error.into());
        cx.notify();
    }

    pub fn zoom_at_cursor(
        &mut self,
        cursor: Point<Pixels>,
        wheel_delta_y: f32,
        cx: &mut Context<Self>,
    ) {
        if wheel_delta_y.abs() <= f32::EPSILON {
            return;
        }
        let factor = if wheel_delta_y > 0.0 {
            WHEEL_ZOOM_FACTOR
        } else {
            1.0 / WHEEL_ZOOM_FACTOR
        };
        let (next_scale, next_pan) =
            zoom_around_point(self.last_stage_bounds, cursor, self.scale, self.pan, factor);
        if (next_scale - self.scale).abs() > f32::EPSILON {
            self.scale = next_scale;
            self.pan = next_pan;
            cx.notify();
        }
    }

    pub fn zoom_step(&mut self, delta: f32, cx: &mut Context<Self>) {
        let old = self.scale.max(0.01);
        let next = clamp_zoom_scale(self.scale + delta);
        if (next - self.scale).abs() > f32::EPSILON {
            let ratio = next / old;
            self.scale = next;
            self.pan = point(self.pan.x * ratio, self.pan.y * ratio);
            cx.notify();
        }
    }

    pub fn reset_fit(&mut self, cx: &mut Context<Self>) {
        self.scale = 1.0;
        self.pan = point(0.0, 0.0);
        cx.notify();
    }

    pub fn toggle_200_percent(&mut self, cx: &mut Context<Self>) {
        if (self.scale - 1.0).abs() < 1e-4 {
            self.scale = 2.0;
            self.pan = point(self.pan.x * 2.0, self.pan.y * 2.0);
            cx.notify();
        } else {
            self.reset_fit(cx);
        }
    }

    pub fn begin_drag(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        self.is_dragging = true;
        self.drag_start_cursor = point(f32::from(pos.x), f32::from(pos.y));
        self.drag_start_pan = self.pan;
        cx.notify();
    }

    pub fn update_drag(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        if !self.is_dragging {
            return;
        }
        let dx = f32::from(pos.x) - self.drag_start_cursor.x;
        let dy = f32::from(pos.y) - self.drag_start_cursor.y;
        self.pan = point(self.drag_start_pan.x + dx, self.drag_start_pan.y + dy);
        cx.notify();
    }

    pub fn end_drag(&mut self, cx: &mut Context<Self>) {
        if self.is_dragging {
            self.is_dragging = false;
            cx.notify();
        }
    }

    pub fn flush_pending_drops(&mut self, window: &mut Window, cx: &mut App) -> usize {
        let count = self.pending_drops.len();
        for img in self.pending_drops.drain(..) {
            cx.drop_image(img, Some(window));
        }
        count
    }

    fn active_render_image(&self) -> Option<(Arc<RenderImage>, u32, u32)> {
        let img = self.full_image.as_ref().or(self.preview_image.as_ref())?;
        let (w, h) = self.natural_size.unwrap_or_else(|| {
            let sz = img.size(0);
            (sz.width.0.max(1) as u32, sz.height.0.max(1) as u32)
        });
        Some((Arc::clone(img), w, h))
    }
}

impl Focusable for ZoomPanState {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

type ContextMenuHandler = Rc<dyn Fn(&str, Point<Pixels>, &mut Window, &mut App)>;

/// Custom GPUI `Element` rendering a zoomable/pannable image stage.
pub struct ZoomPanViewer {
    state: Entity<ZoomPanState>,
    interactivity: Interactivity,
    on_context_menu: Option<ContextMenuHandler>,
}

pub struct ZoomPanPrepaintState {
    hitbox: Option<Hitbox>,
}

impl ZoomPanViewer {
    pub fn new(id: impl Into<ElementId>, state: Entity<ZoomPanState>) -> Self {
        let mut base_style = StyleRefinement::default();
        base_style.size.width = Some(relative(1.0).into());
        base_style.size.height = Some(relative(1.0).into());

        let mut interactivity = Interactivity::new();
        interactivity.element_id = Some(id.into());
        interactivity.base_style = Box::new(base_style);

        Self {
            state,
            interactivity,
            on_context_menu: None,
        }
    }

    pub fn on_context_menu(
        mut self,
        handler: impl Fn(&str, Point<Pixels>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_context_menu = Some(Rc::new(handler));
        self
    }
}

impl Styled for ZoomPanViewer {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl InteractiveElement for ZoomPanViewer {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl StatefulInteractiveElement for ZoomPanViewer {}

impl Element for ZoomPanViewer {
    type RequestLayoutState = ();
    type PrepaintState = ZoomPanPrepaintState;

    fn id(&self) -> Option<ElementId> {
        self.interactivity.element_id.clone()
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let layout_id = self.interactivity.request_layout(
            global_id,
            inspector_id,
            window,
            cx,
            |style, window, cx| window.request_layout(style, std::iter::empty(), cx),
        );
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.state.update(cx, |s, _| {
            s.last_stage_bounds = bounds;
        });

        {
            let state = self.state.clone();
            self.interactivity
                .on_scroll(move |event: &ScrollEvent, _window, cx| {
                    let dy = scroll_delta_y_px(event.delta, 32.0);
                    state.update(cx, |s, cx| s.zoom_at_cursor(event.position, dy, cx));
                    cx.stop_propagation();
                });
        }

        {
            let state = self.state.clone();
            self.interactivity.on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, window, cx| {
                    if event.click_count >= 2 {
                        state.update(cx, |s, cx| s.reset_fit(cx));
                    } else {
                        let fh = state.read(cx).focus_handle.clone();
                        window.focus(&fh, cx);
                        state.update(cx, |s, cx| s.begin_drag(event.position, cx));
                    }
                    cx.stop_propagation();
                },
            );
        }

        if let Some(on_ctx) = self.on_context_menu.clone() {
            let state = self.state.clone();
            self.interactivity.on_mouse_down(
                MouseButton::Right,
                move |event: &MouseDownEvent, window, cx| {
                    let id = state.read(cx).image_id.clone();
                    on_ctx(id.as_ref(), event.position, window, cx);
                    cx.stop_propagation();
                },
            );
        }

        let content_size = bounds.size;
        self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            content_size,
            window,
            cx,
            |_style, _scroll_offset, hitbox, _window, _cx| ZoomPanPrepaintState { hitbox },
        )
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.state.update(cx, |s, cx| {
            s.flush_pending_drops(window, cx);
        });

        let state_paint = self.state.clone();
        let hitbox = prepaint.hitbox.clone();

        self.interactivity.paint(
            global_id,
            inspector_id,
            bounds,
            prepaint.hitbox.as_ref(),
            window,
            cx,
            |_style, window, cx| {
                let state_move = state_paint.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _window, cx| {
                    let dragging = state_move.read(cx).is_dragging;
                    if !dragging {
                        return;
                    }
                    if phase.capture() && event.pressed_button != Some(MouseButton::Left) {
                        state_move.update(cx, |s, cx| s.end_drag(cx));
                    } else if phase.bubble() {
                        state_move.update(cx, |s, cx| s.update_drag(event.position, cx));
                    }
                });

                let state_up = state_paint.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                    if phase.capture()
                        && event.button == MouseButton::Left
                        && state_up.read(cx).is_dragging
                    {
                        state_up.update(cx, |s, cx| s.end_drag(cx));
                    }
                });

                let (active_img, scale, pan, is_dragging, load_error) = {
                    let s = state_paint.read(cx);
                    (
                        s.active_render_image(),
                        s.scale,
                        s.pan,
                        s.is_dragging,
                        s.load_error.clone(),
                    )
                };

                if let Some(hb) = hitbox.as_ref() {
                    window.set_cursor_style(
                        if is_dragging {
                            CursorStyle::ClosedHand
                        } else {
                            CursorStyle::OpenHand
                        },
                        hb,
                    );
                }

                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    window.paint_quad(fill(bounds, rgb(0x050505)));

                    if let Some((img, nat_w, nat_h)) = active_img {
                        let img_bounds =
                            transformed_image_bounds(bounds, nat_w, nat_h, scale, pan.x, pan.y);
                        let _ = window.paint_image(
                            bounds,
                            img_bounds,
                            Corners::default(),
                            img,
                            0,
                            false,
                        );
                    } else if let Some(err) = load_error {
                        let center = bounds.center();
                        paint_badge(
                            point(center.x - px(90.0), center.y - px(14.0)),
                            &format!("Load failed: {err}"),
                            px(12.0),
                            px(10.0),
                            px(28.0),
                            px(6.0),
                            rgb(0x2c1116).into(),
                            Some(rgb(0xef4444).into()),
                            rgb(0xf87171).into(),
                            window,
                            cx,
                        );
                    }
                });
            },
        );
    }
}

/// Callback invoked when the user clicks `Batch Crop` in the zoom toolbar.
pub type BatchCropTrigger = Rc<dyn Fn(&mut Window, &mut App)>;

/// Floating bottom-center zoom controls (`-0.25`, `%`, `+0.25`, `Fit`, `200%`, `Batch Crop`).
pub fn render_zoom_toolbar(
    state: &Entity<ZoomPanState>,
    on_batch_crop: Option<BatchCropTrigger>,
    cx: &App,
) -> gpui_kit::Div {
    let snap = state.read(cx).snapshot();
    let pct = format!("{}%", (snap.scale * 100.0).round() as i32);
    let is_200 = (snap.scale - 2.0).abs() < 0.05;

    let s_minus = state.clone();
    let s_plus = state.clone();
    let s_fit = state.clone();
    let s_200 = state.clone();
    let s_lock = state.clone();

    let mut lock_btn = Button::new("zoom-lock")
        .xsmall()
        .ghost()
        .label("Lock Zoom")
        .tooltip("Keep zoom and pan when switching images")
        .on_click(move |_, _, cx| s_lock.update(cx, |s, cx| s.toggle_lock_transform(cx)));
    if snap.lock_transform {
        lock_btn = lock_btn
            .bg(rgb(crate::theme::TINT_INFO))
            .border_1()
            .border_color(rgb(crate::theme::ACCENT_BLUE))
            .text_color(rgb(crate::theme::TEXT_PRIMARY));
    }

    let mut row = div()
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .py_1()
        .rounded_lg()
        .bg(rgba(0x181818e6))
        .border_1()
        .border_color(rgba(0xffffff1a))
        .child(
            Button::new("zoom-minus")
                .xsmall()
                .ghost()
                .label("-25%")
                .on_click(move |_, _, cx| s_minus.update(cx, |s, cx| s.zoom_step(-0.25, cx))),
        )
        .child(div().px_2().text_xs().text_color(rgb(0xd4d4d8)).child(pct))
        .child(
            Button::new("zoom-plus")
                .xsmall()
                .ghost()
                .label("+25%")
                .on_click(move |_, _, cx| s_plus.update(cx, |s, cx| s.zoom_step(0.25, cx))),
        )
        .child(
            Button::new("zoom-fit")
                .xsmall()
                .ghost()
                .label("Fit")
                .on_click(move |_, _, cx| s_fit.update(cx, |s, cx| s.reset_fit(cx))),
        )
        .child(
            Button::new("zoom-200")
                .xsmall()
                .with_variant(if is_200 {
                    gpui_kit::component::button::ButtonVariant::Primary
                } else {
                    gpui_kit::component::button::ButtonVariant::Ghost
                })
                .label("200%")
                .on_click(move |_, _, cx| s_200.update(cx, |s, cx| s.toggle_200_percent(cx))),
        )
        .child(lock_btn);

    if let Some(cb) = on_batch_crop {
        row = row.child(
            Button::new("zoom-batch-crop")
                .xsmall()
                .secondary()
                .label("Batch Crop")
                .on_click(move |_, window, cx| cb(window, cx)),
        );
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::masonry::generate_solid_render_image;
    use gpui_kit::{
        AppContext as _, IntoElement, Modifiers, Render, ScrollDelta, TestAppContext,
        VisualTestContext,
    };

    struct ZoomTestView {
        state: Entity<ZoomPanState>,
    }

    impl Render for ZoomTestView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(ZoomPanViewer::new("test-zoom-pan", self.state.clone()))
        }
    }

    #[gpui_kit::test]
    fn zoom_pan_wheel_drag_double_click_toolbar_progressive_and_error(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let state = cx.update(|cx| cx.new(ZoomPanState::new));
        let prev_img = generate_solid_render_image(64, 64, [10, 20, 30, 255]);
        let full_img = generate_solid_render_image(512, 512, [40, 80, 120, 255]);

        state.update(cx, |s, cx| {
            s.set_source(
                "C:/img/a.png",
                Some(prev_img.clone()),
                Some((512, 512)),
                true,
                cx,
            );
        });

        let window_handle = cx.open_window(size(px(800.), px(600.)), {
            let state = state.clone();
            move |_w, _cx| ZoomTestView { state }
        });
        let mut vcx = VisualTestContext::from_window(window_handle.into(), cx);
        vcx.run_until_parked();

        // Cursor-anchored wheel zoom up (delta.y > 0 => * 1.15)
        vcx.simulate_event(ScrollEvent {
            position: point(px(600.), px(450.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(120.))),
            ..Default::default()
        });
        vcx.run_until_parked();
        let snap1 = state.read_with(&vcx, |s, _| s.snapshot());
        assert!((snap1.scale - WHEEL_ZOOM_FACTOR).abs() < 1e-4);
        assert!(snap1.pan.x < 0.0 && snap1.pan.y < 0.0);

        // Toolbar step & clamp check
        state.update(&mut vcx, |s, cx| {
            for _ in 0..100 {
                s.zoom_step(0.25, cx);
            }
        });
        assert_eq!(state.read_with(&vcx, |s, _| s.scale()), 10.0);

        state.update(&mut vcx, |s, cx| {
            s.reset_fit(cx);
            s.toggle_200_percent(cx);
        });
        assert_eq!(state.read_with(&vcx, |s, _| s.scale()), 2.0);
        state.update(&mut vcx, |s, cx| s.toggle_200_percent(cx));
        assert_eq!(state.read_with(&vcx, |s, _| s.scale()), 1.0);

        // Drag pan + double click reset
        vcx.simulate_mouse_down(
            point(px(300.), px(300.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        vcx.simulate_mouse_move(
            point(px(345.), px(280.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        vcx.simulate_mouse_up(
            point(px(345.), px(280.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        let after_drag = state.read_with(&vcx, |s, _| s.pan());
        assert!((after_drag.x - 45.0).abs() < 1e-3);
        assert!((after_drag.y + 20.0).abs() < 1e-3);

        vcx.simulate_event(MouseDownEvent {
            position: point(px(345.), px(280.)),
            modifiers: Modifiers::none(),
            button: MouseButton::Left,
            click_count: 2,
            first_mouse: false,
        });
        vcx.simulate_mouse_up(
            point(px(345.), px(280.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        assert_eq!(state.read_with(&vcx, |s, _| s.pan()), point(0.0, 0.0));
        assert_eq!(state.read_with(&vcx, |s, _| s.scale()), 1.0);

        // Progressive full-res upgrade + stale error guard + valid error fallback
        state.update(&mut vcx, |s, cx| {
            s.set_error("C:/img/other.png", "stale ignored", cx);
            assert!(s.snapshot().load_error.is_none());
            s.set_full_image("C:/img/a.png", full_img.clone(), 512, 512, cx);
        });
        vcx.run_until_parked();
        vcx.update(|window, _| {
            assert!(window.has_image_atlas_entry(&full_img));
        });

        state.update(&mut vcx, |s, cx| {
            s.set_source("C:/img/broken.png", None, None, true, cx);
            s.set_error("C:/img/broken.png", "corrupt PNG", cx);
        });
        vcx.run_until_parked();
        assert_eq!(
            state
                .read_with(&vcx, |s, _| s.snapshot().load_error)
                .as_deref(),
            Some("corrupt PNG")
        );

        // Shared preview texture must NOT be dropped from GPU atlas on set_source, and
        // lock_transform must preserve scale & pan across image switches.
        state.update(&mut vcx, |s, cx| {
            s.set_source(
                "C:/img/lock_a.png",
                Some(prev_img.clone()),
                Some((512, 512)),
                true,
                cx,
            );
            s.toggle_200_percent(cx);
            s.toggle_lock_transform(cx);
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
            assert!(window.has_image_atlas_entry(&prev_img));
        });
        state.update(&mut vcx, |s, cx| {
            s.set_source("C:/img/lock_b.png", None, Some((512, 512)), true, cx);
        });
        vcx.update(|window, cx| {
            state.update(cx, |s, cx| {
                s.flush_pending_drops(window, cx);
            });
            assert!(
                window.has_image_atlas_entry(&prev_img),
                "ZoomPanState must not drop shared MasonryState preview texture from GPU atlas"
            );
        });
        let locked_snap = state.read_with(&vcx, |s, _| s.snapshot());
        assert!(locked_snap.lock_transform);
        assert_eq!(locked_snap.scale, 2.0);
    }
}
