//! Interactive `BatchCropCanvas` GPUI `Element`:
//! 8-handle resize, multi-select `Shift+Click`, `Shift+Drag` axis lock, snap + `Alt` bypass,
//! rule-of-thirds guides, `R x C` grid + 3 recents, ratio lock + 3 recents, `ColorPicker`,
//! `SelectionActionBar`, and `saving` guard.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::{
    div, fill, point, px, quad, relative, rgb, rgba, size, white, App, AppContext as _,
    BorderStyle, Bounds, ContentMask, Context, Corners, CursorStyle, Edges, Element, ElementId,
    Entity, FocusHandle, GlobalElementId, Hitbox, Hsla, InspectorElementId, InteractiveElement,
    Interactivity, LayoutId, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, Pixels, Point, RenderImage, Rgba, SharedString, StatefulInteractiveElement,
    StyleRefinement, Styled, Subscription, Window,
};

use crate::elements::{contain_rect, paint_badge};

pub const SNAP_THRESHOLD_SCREEN_PX: f32 = 15.0;
pub const HANDLE_SIZE_PX: f32 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CropRectF {
    pub id: u64,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl CropRectF {
    pub fn rounded(self) -> RoundedCropRect {
        RoundedCropRect {
            x: self.x.round() as i32,
            y: self.y.round() as i32,
            width: self.width.round() as i32,
            height: self.height.round() as i32,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoundedCropRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CropHandle {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Top,
    Bottom,
    Left,
    Right,
}

impl CropHandle {
    pub const ALL: [CropHandle; 8] = [
        CropHandle::TopLeft,
        CropHandle::TopRight,
        CropHandle::BottomLeft,
        CropHandle::BottomRight,
        CropHandle::Top,
        CropHandle::Bottom,
        CropHandle::Left,
        CropHandle::Right,
    ];

    pub fn cursor_style(self) -> CursorStyle {
        match self {
            CropHandle::TopLeft | CropHandle::BottomRight => CursorStyle::ResizeUpLeftDownRight,
            CropHandle::TopRight | CropHandle::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
            CropHandle::Top | CropHandle::Bottom => CursorStyle::ResizeUpDown,
            CropHandle::Left | CropHandle::Right => CursorStyle::ResizeLeftRight,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CropInteractionMode {
    #[default]
    None,
    Drawing,
    Dragging,
    Resizing(CropHandle),
}

/// Snap a coordinate to the nearest target within `sensitivity`, returning `(snapped, hit)`.
pub fn snap_value_hit(v: f32, targets: &[f32], sensitivity: f32) -> (f32, bool) {
    for &t in targets {
        if (v - t).abs() <= sensitivity {
            return (t, true);
        }
    }
    (v, false)
}

/// Snap a coordinate to the nearest target within `sensitivity`, else return `v`.
pub fn snap_value(v: f32, targets: &[f32], sensitivity: f32) -> f32 {
    snap_value_hit(v, targets, sensitivity).0
}

/// Prepend `(a, b)` to a recent pair list, deduplicating and capping at 3 entries.
pub fn prepend_recent_pair(list: &[(u32, u32)], a: u32, b: u32) -> Vec<(u32, u32)> {
    let mut out = Vec::with_capacity(3);
    out.push((a, b));
    for &(x, y) in list {
        if (x, y) != (a, b) {
            out.push((x, y));
            if out.len() == 3 {
                break;
            }
        }
    }
    out
}

pub fn hsla_to_rgb_u8(color: Hsla) -> [u8; 3] {
    let rgba: Rgba = color.into();
    [
        (rgba.r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgba.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgba.b.clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

pub struct BatchCropState {
    pub focus_handle: FocusHandle,
    pub natural_width: u32,
    pub natural_height: u32,
    pub image: Option<Arc<RenderImage>>,
    pub file_name: SharedString,
    pub rects: Vec<CropRectF>,
    pub selected_ids: Vec<u64>,
    next_rect_id: u64,
    pub mode: CropInteractionMode,
    pub active_rect_id: Option<u64>,
    start_natural_pos: Point<f32>,
    initial_rects: Vec<CropRectF>,
    drag_offsets: Vec<(u64, f32, f32)>,
    pub locked_ratio: Option<f32>,
    pub custom_ratio_w: u32,
    pub custom_ratio_h: u32,
    pub recent_ratios: Vec<(u32, u32)>,
    pub grid_rows: u32,
    pub grid_cols: u32,
    pub recent_grids: Vec<(u32, u32)>,
    pub snap_enabled: bool,
    pub fill_color: Hsla,
    pub color_picker: Entity<ColorPickerState>,
    pub clipboard_size: Option<(f32, f32)>,
    pub saving: bool,
    pub last_image_bounds: Bounds<Pixels>,
    pub last_scale: f32,
    pub hovered_handle: Option<(u64, CropHandle)>,
    pub hovered_rect: Option<u64>,
    pending_drops: Vec<Arc<RenderImage>>,
    _subs: Vec<Subscription>,
}

impl BatchCropState {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let default_fill = white();
        let color_picker =
            cx.new(|cx| ColorPickerState::new(window, cx).default_value(default_fill));
        let sub = cx.subscribe(&color_picker, |this, _, event: &ColorPickerEvent, cx| {
            if let ColorPickerEvent::Change(Some(color)) = event {
                this.fill_color = *color;
                cx.notify();
            }
        });
        Self {
            focus_handle: cx.focus_handle(),
            natural_width: 0,
            natural_height: 0,
            image: None,
            file_name: SharedString::default(),
            rects: Vec::new(),
            selected_ids: Vec::new(),
            next_rect_id: 1,
            mode: CropInteractionMode::None,
            active_rect_id: None,
            start_natural_pos: point(0.0, 0.0),
            initial_rects: Vec::new(),
            drag_offsets: Vec::new(),
            locked_ratio: None,
            custom_ratio_w: 1,
            custom_ratio_h: 1,
            recent_ratios: vec![(1, 1), (3, 2), (16, 9)],
            grid_rows: 2,
            grid_cols: 2,
            recent_grids: vec![(2, 2), (3, 3), (4, 4)],
            snap_enabled: true,
            fill_color: default_fill,
            color_picker,
            clipboard_size: None,
            saving: false,
            last_image_bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(800.0), px(600.0))),
            last_scale: 1.0,
            hovered_handle: None,
            hovered_rect: None,
            pending_drops: Vec::new(),
            _subs: vec![sub],
        }
    }

    pub fn set_image(
        &mut self,
        file_name: impl Into<SharedString>,
        image: Option<Arc<RenderImage>>,
        natural_width: u32,
        natural_height: u32,
        cx: &mut Context<Self>,
    ) {
        if let Some(old) = self.image.take() {
            self.pending_drops.push(old);
        }
        self.file_name = file_name.into();
        self.image = image;
        self.natural_width = natural_width;
        self.natural_height = natural_height;
        self.rects.clear();
        self.selected_ids.clear();
        self.mode = CropInteractionMode::None;
        self.active_rect_id = None;
        self.saving = false;
        cx.notify();
    }

    pub fn fill_color_rgb(&self) -> [u8; 3] {
        hsla_to_rgb_u8(self.fill_color)
    }

    pub fn add_grid(&mut self, rows: u32, cols: u32, cx: &mut Context<Self>) -> bool {
        if rows < 1 || cols < 1 || self.natural_width == 0 || self.natural_height == 0 {
            return false;
        }
        self.grid_rows = rows;
        self.grid_cols = cols;
        self.recent_grids = prepend_recent_pair(&self.recent_grids, rows, cols);

        let cell_w = self.natural_width as f32 / cols as f32;
        let cell_h = self.natural_height as f32 / rows as f32;
        let mut new_ids = Vec::with_capacity((rows * cols) as usize);
        for r in 0..rows {
            for c in 0..cols {
                let id = self.next_rect_id;
                self.next_rect_id += 1;
                self.rects.push(CropRectF {
                    id,
                    x: c as f32 * cell_w,
                    y: r as f32 * cell_h,
                    width: cell_w,
                    height: cell_h,
                });
                new_ids.push(id);
            }
        }
        self.selected_ids = new_ids;
        cx.notify();
        true
    }

    pub fn apply_ratio(&mut self, w: u32, h: u32, cx: &mut Context<Self>) -> bool {
        if w == 0 || h == 0 {
            return false;
        }
        self.custom_ratio_w = w;
        self.custom_ratio_h = h;
        self.locked_ratio = Some(w as f32 / h as f32);
        self.recent_ratios = prepend_recent_pair(&self.recent_ratios, w, h);
        cx.notify();
        true
    }

    pub fn clear_ratio(&mut self, cx: &mut Context<Self>) {
        self.locked_ratio = None;
        cx.notify();
    }

    pub fn copy_selected_size(&mut self) -> Option<(f32, f32)> {
        let last_id = self.selected_ids.last().copied()?;
        let r = self.rects.iter().find(|r| r.id == last_id)?;
        let sz = (r.width, r.height);
        self.clipboard_size = Some(sz);
        Some(sz)
    }

    pub fn paste_size(&mut self, cx: &mut Context<Self>) -> Option<u64> {
        let (w, h) = self.clipboard_size?;
        let id = self.next_rect_id;
        self.next_rect_id += 1;
        let offset = 50.0 * self.last_scale.max(0.1);
        self.rects.push(CropRectF {
            id,
            x: offset,
            y: offset,
            width: w,
            height: h,
        });
        self.selected_ids = vec![id];
        cx.notify();
        Some(id)
    }

    pub fn delete_selected(&mut self, cx: &mut Context<Self>) -> usize {
        if self.selected_ids.is_empty() {
            return 0;
        }
        let before = self.rects.len();
        let selected = &self.selected_ids;
        self.rects.retain(|r| !selected.contains(&r.id));
        self.selected_ids.clear();
        cx.notify();
        before - self.rects.len()
    }

    /// `Esc` clears selection first if non-empty (returns `true`); returns `false` when caller should close.
    pub fn handle_escape(&mut self, cx: &mut Context<Self>) -> bool {
        if self.selected_ids.is_empty() {
            false
        } else {
            self.selected_ids.clear();
            cx.notify();
            true
        }
    }

    pub fn begin_save(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(Vec<RoundedCropRect>, [u8; 3])> {
        if self.saving || self.rects.is_empty() {
            return None;
        }
        self.saving = true;
        let rounded: Vec<RoundedCropRect> =
            self.rects.iter().copied().map(CropRectF::rounded).collect();
        let fill_rgb = self.fill_color_rgb();
        cx.notify();
        Some((rounded, fill_rgb))
    }

    pub fn finish_save(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            self.saving = false;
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

    fn screen_to_natural(&self, pos: Point<Pixels>) -> Point<f32> {
        let b = self.last_image_bounds;
        let scale = self.last_scale.max(1e-4);
        point(
            (f32::from(pos.x) - f32::from(b.origin.x)) * scale,
            (f32::from(pos.y) - f32::from(b.origin.y)) * scale,
        )
    }

    pub fn natural_rect_to_screen(&self, rect: CropRectF) -> Bounds<Pixels> {
        let b = self.last_image_bounds;
        let inv = 1.0 / self.last_scale.max(1e-4);
        Bounds::new(
            point(
                px(f32::from(b.origin.x) + rect.x * inv),
                px(f32::from(b.origin.y) + rect.y * inv),
            ),
            size(px(rect.width * inv), px(rect.height * inv)),
        )
    }

    fn handle_screen_center(sr: Bounds<Pixels>, handle: CropHandle) -> Point<Pixels> {
        let cx = sr.origin.x + sr.size.width * 0.5;
        let cy = sr.origin.y + sr.size.height * 0.5;
        match handle {
            CropHandle::TopLeft => sr.origin,
            CropHandle::TopRight => point(sr.right(), sr.top()),
            CropHandle::BottomLeft => point(sr.left(), sr.bottom()),
            CropHandle::BottomRight => sr.bottom_right(),
            CropHandle::Top => point(cx, sr.top()),
            CropHandle::Bottom => point(cx, sr.bottom()),
            CropHandle::Left => point(sr.left(), cy),
            CropHandle::Right => point(sr.right(), cy),
        }
    }

    fn hit_test_handle(&self, pos: Point<Pixels>) -> Option<(u64, CropHandle)> {
        let half = px(HANDLE_SIZE_PX * 0.65);
        for &id in self.selected_ids.iter().rev() {
            let Some(rect) = self.rects.iter().find(|r| r.id == id) else {
                continue;
            };
            let sr = self.natural_rect_to_screen(*rect);
            for handle in CropHandle::ALL {
                let c = Self::handle_screen_center(sr, handle);
                let hb = Bounds::new(point(c.x - half, c.y - half), size(half * 2.0, half * 2.0));
                if hb.contains(&pos) {
                    return Some((id, handle));
                }
            }
        }
        None
    }

    fn hit_test_rect(&self, nat_pos: Point<f32>) -> Option<u64> {
        for rect in self.rects.iter().rev() {
            if nat_pos.x >= rect.x
                && nat_pos.x <= rect.x + rect.width
                && nat_pos.y >= rect.y
                && nat_pos.y <= rect.y + rect.height
            {
                return Some(rect.id);
            }
        }
        None
    }

    fn snap_targets(&self, exclude_ids: &[u64]) -> (Vec<f32>, Vec<f32>) {
        let mut xs = vec![0.0, self.natural_width as f32];
        let mut ys = vec![0.0, self.natural_height as f32];
        for r in &self.rects {
            if !exclude_ids.contains(&r.id) {
                xs.push(r.x);
                xs.push(r.x + r.width);
                ys.push(r.y);
                ys.push(r.y + r.height);
            }
        }
        (xs, ys)
    }

    pub fn on_pointer_down(
        &mut self,
        pos: Point<Pixels>,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        if self.natural_width == 0 || self.natural_height == 0 {
            return;
        }
        let nat = self.screen_to_natural(pos);

        if let Some((rect_id, handle)) = self.hit_test_handle(pos) {
            self.mode = CropInteractionMode::Resizing(handle);
            self.active_rect_id = Some(rect_id);
            self.start_natural_pos = nat;
            self.initial_rects = self.rects.clone();
            cx.notify();
            return;
        }

        if let Some(hit_id) = self.hit_test_rect(nat) {
            if modifiers.shift {
                if let Some(pos_idx) = self.selected_ids.iter().position(|&id| id == hit_id) {
                    self.selected_ids.remove(pos_idx);
                } else {
                    self.selected_ids.push(hit_id);
                }
            } else if !self.selected_ids.contains(&hit_id) {
                self.selected_ids = vec![hit_id];
            }

            if self.selected_ids.contains(&hit_id) {
                self.mode = CropInteractionMode::Dragging;
                self.active_rect_id = Some(hit_id);
                self.start_natural_pos = nat;
                self.initial_rects = self.rects.clone();
                self.drag_offsets = self
                    .rects
                    .iter()
                    .filter(|r| self.selected_ids.contains(&r.id))
                    .map(|r| (r.id, nat.x - r.x, nat.y - r.y))
                    .collect();
            }
            cx.notify();
            return;
        }

        // Empty canvas click: start drawing new CropRectF
        if !modifiers.shift {
            self.selected_ids.clear();
        }
        let id = self.next_rect_id;
        self.next_rect_id += 1;
        self.rects.push(CropRectF {
            id,
            x: nat.x,
            y: nat.y,
            width: 0.0,
            height: 0.0,
        });
        self.selected_ids.push(id);
        self.active_rect_id = Some(id);
        self.start_natural_pos = nat;
        self.mode = CropInteractionMode::Drawing;
        cx.notify();
    }

    pub fn on_pointer_move(
        &mut self,
        pos: Point<Pixels>,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        if self.mode == CropInteractionMode::None {
            let nat = self.screen_to_natural(pos);
            let next_h = self.hit_test_handle(pos);
            let next_r = if next_h.is_none() {
                self.hit_test_rect(nat)
            } else {
                None
            };
            if self.hovered_handle != next_h || self.hovered_rect != next_r {
                self.hovered_handle = next_h;
                self.hovered_rect = next_r;
                cx.notify();
            }
            return;
        }

        let nat = self.screen_to_natural(pos);
        let snap_active = self.snap_enabled && !modifiers.alt;
        let sens = SNAP_THRESHOLD_SCREEN_PX * self.last_scale.max(0.1);

        match self.mode {
            CropInteractionMode::Drawing => {
                let Some(active_id) = self.active_rect_id else {
                    return;
                };
                let (xs, ys) = self.snap_targets(&[active_id]);
                let mut cur_x = if snap_active {
                    snap_value(nat.x, &xs, sens)
                } else {
                    nat.x
                };
                let mut cur_y = if snap_active {
                    snap_value(nat.y, &ys, sens)
                } else {
                    nat.y
                };

                let sx = self.start_natural_pos.x;
                let sy = self.start_natural_pos.y;
                let mut dx = cur_x - sx;
                let mut dy = cur_y - sy;

                let ratio = if modifiers.shift {
                    Some(1.0)
                } else {
                    self.locked_ratio
                };
                if let Some(r) = ratio {
                    if dx.abs() >= dy.abs() * r {
                        dy = (dx.abs() / r) * if dy >= 0.0 { 1.0 } else { -1.0 };
                    } else {
                        dx = (dy.abs() * r) * if dx >= 0.0 { 1.0 } else { -1.0 };
                    }
                    cur_x = sx + dx;
                    cur_y = sy + dy;
                }

                if let Some(rect) = self.rects.iter_mut().find(|r| r.id == active_id) {
                    rect.x = sx.min(cur_x);
                    rect.y = sy.min(cur_y);
                    rect.width = (cur_x - sx).abs();
                    rect.height = (cur_y - sy).abs();
                }
                cx.notify();
            }
            CropInteractionMode::Dragging => {
                let Some(active_id) = self.active_rect_id else {
                    return;
                };
                let mut dx = nat.x - self.start_natural_pos.x;
                let mut dy = nat.y - self.start_natural_pos.y;
                let mut locked_x = false;
                let mut locked_y = false;
                if modifiers.shift {
                    if dx.abs() >= dy.abs() {
                        dy = 0.0;
                        locked_y = true;
                    } else {
                        dx = 0.0;
                        locked_x = true;
                    }
                }

                // Snap primary dragged box edges (never snap a Shift-locked axis)
                if snap_active {
                    if let Some(init_primary) =
                        self.initial_rects.iter().find(|r| r.id == active_id)
                    {
                        let (xs, ys) = self.snap_targets(&self.selected_ids);
                        if !locked_x {
                            let raw_x = init_primary.x + dx;
                            let (snapped_left, left_hit) = snap_value_hit(raw_x, &xs, sens);
                            if left_hit {
                                dx = snapped_left - init_primary.x;
                            } else {
                                let raw_right = raw_x + init_primary.width;
                                let (snapped_right, right_hit) =
                                    snap_value_hit(raw_right, &xs, sens);
                                if right_hit {
                                    dx = snapped_right - init_primary.width - init_primary.x;
                                }
                            }
                        }

                        if !locked_y {
                            let raw_y = init_primary.y + dy;
                            let (snapped_top, top_hit) = snap_value_hit(raw_y, &ys, sens);
                            if top_hit {
                                dy = snapped_top - init_primary.y;
                            } else {
                                let raw_bot = raw_y + init_primary.height;
                                let (snapped_bot, bot_hit) = snap_value_hit(raw_bot, &ys, sens);
                                if bot_hit {
                                    dy = snapped_bot - init_primary.height - init_primary.y;
                                }
                            }
                        }
                    }
                }

                for rect in &mut self.rects {
                    if let Some(init) = self.initial_rects.iter().find(|r| r.id == rect.id) {
                        if self.selected_ids.contains(&rect.id) {
                            rect.x = init.x + dx;
                            rect.y = init.y + dy;
                        }
                    }
                }
                cx.notify();
            }
            CropInteractionMode::Resizing(handle) => {
                let Some(active_id) = self.active_rect_id else {
                    return;
                };
                let Some(init_active) = self
                    .initial_rects
                    .iter()
                    .find(|r| r.id == active_id)
                    .copied()
                else {
                    return;
                };
                let (xs, ys) = self.snap_targets(&self.selected_ids);

                let mut dx = nat.x - self.start_natural_pos.x;
                let mut dy = nat.y - self.start_natural_pos.y;

                if snap_active {
                    if matches!(
                        handle,
                        CropHandle::Left | CropHandle::TopLeft | CropHandle::BottomLeft
                    ) {
                        let tx = init_active.x + dx;
                        dx = snap_value(tx, &xs, sens) - init_active.x;
                    } else if matches!(
                        handle,
                        CropHandle::Right | CropHandle::TopRight | CropHandle::BottomRight
                    ) {
                        let tx = init_active.x + init_active.width + dx;
                        dx = snap_value(tx, &xs, sens) - (init_active.x + init_active.width);
                    }
                    if matches!(
                        handle,
                        CropHandle::Top | CropHandle::TopLeft | CropHandle::TopRight
                    ) {
                        let ty = init_active.y + dy;
                        dy = snap_value(ty, &ys, sens) - init_active.y;
                    } else if matches!(
                        handle,
                        CropHandle::Bottom | CropHandle::BottomLeft | CropHandle::BottomRight
                    ) {
                        let ty = init_active.y + init_active.height + dy;
                        dy = snap_value(ty, &ys, sens) - (init_active.y + init_active.height);
                    }
                }

                // Compute new active rect geometry
                let mut next_x = init_active.x;
                let mut next_y = init_active.y;
                let mut next_w = init_active.width;
                let mut next_h = init_active.height;

                match handle {
                    CropHandle::Right => next_w = (init_active.width + dx).max(4.0),
                    CropHandle::Left => {
                        let right = init_active.x + init_active.width;
                        next_x = (init_active.x + dx).min(right - 4.0);
                        next_w = right - next_x;
                    }
                    CropHandle::Bottom => next_h = (init_active.height + dy).max(4.0),
                    CropHandle::Top => {
                        let bottom = init_active.y + init_active.height;
                        next_y = (init_active.y + dy).min(bottom - 4.0);
                        next_h = bottom - next_y;
                    }
                    CropHandle::BottomRight => {
                        next_w = (init_active.width + dx).max(4.0);
                        next_h = (init_active.height + dy).max(4.0);
                    }
                    CropHandle::BottomLeft => {
                        let right = init_active.x + init_active.width;
                        next_x = (init_active.x + dx).min(right - 4.0);
                        next_w = right - next_x;
                        next_h = (init_active.height + dy).max(4.0);
                    }
                    CropHandle::TopRight => {
                        let bottom = init_active.y + init_active.height;
                        next_w = (init_active.width + dx).max(4.0);
                        next_y = (init_active.y + dy).min(bottom - 4.0);
                        next_h = bottom - next_y;
                    }
                    CropHandle::TopLeft => {
                        let right = init_active.x + init_active.width;
                        let bottom = init_active.y + init_active.height;
                        next_x = (init_active.x + dx).min(right - 4.0);
                        next_w = right - next_x;
                        next_y = (init_active.y + dy).min(bottom - 4.0);
                        next_h = bottom - next_y;
                    }
                }

                if let Some(ratio) = if modifiers.shift {
                    Some(1.0)
                } else {
                    self.locked_ratio
                } {
                    if matches!(
                        handle,
                        CropHandle::TopLeft
                            | CropHandle::TopRight
                            | CropHandle::BottomLeft
                            | CropHandle::BottomRight
                    ) {
                        let h_from_w = (next_w / ratio).max(4.0);
                        if matches!(handle, CropHandle::TopLeft | CropHandle::TopRight) {
                            let bottom = init_active.y + init_active.height;
                            next_y = bottom - h_from_w;
                        }
                        next_h = h_from_w;
                    }
                }

                let scale_x = next_w / init_active.width.max(1.0);
                let scale_y = next_h / init_active.height.max(1.0);
                let shift_x = next_x - init_active.x;
                let shift_y = next_y - init_active.y;

                for rect in &mut self.rects {
                    if !self.selected_ids.contains(&rect.id) {
                        continue;
                    }
                    if rect.id == active_id {
                        rect.x = next_x;
                        rect.y = next_y;
                        rect.width = next_w;
                        rect.height = next_h;
                    } else if let Some(init) = self.initial_rects.iter().find(|r| r.id == rect.id) {
                        rect.x = init.x + shift_x;
                        rect.y = init.y + shift_y;
                        rect.width = (init.width * scale_x).max(4.0);
                        rect.height = (init.height * scale_y).max(4.0);
                    }
                }
                cx.notify();
            }
            CropInteractionMode::None => {}
        }
    }

    pub fn on_pointer_up(&mut self, cx: &mut Context<Self>) {
        if self.mode == CropInteractionMode::None {
            return;
        }
        if self.mode == CropInteractionMode::Drawing {
            self.rects.retain(|r| r.width > 2.0 && r.height > 2.0);
            let alive: Vec<u64> = self.rects.iter().map(|r| r.id).collect();
            self.selected_ids.retain(|id| alive.contains(id));
        }
        self.mode = CropInteractionMode::None;
        self.active_rect_id = None;
        self.initial_rects.clear();
        self.drag_offsets.clear();
        cx.notify();
    }
}

/// Interactive GPUI `Element` rendering the `BatchCrop` image, crop rectangles, handles, and guides.
pub struct BatchCropCanvasElement {
    state: Entity<BatchCropState>,
    interactivity: Interactivity,
}

pub struct BatchCropPrepaintState {
    hitbox: Option<Hitbox>,
    image_bounds: Bounds<Pixels>,
}

impl BatchCropCanvasElement {
    pub fn new(id: impl Into<ElementId>, state: Entity<BatchCropState>) -> Self {
        let mut base_style = StyleRefinement::default();
        base_style.size.width = Some(relative(1.0).into());
        base_style.size.height = Some(relative(1.0).into());

        let mut interactivity = Interactivity::new();
        interactivity.element_id = Some(id.into());
        interactivity.base_style = Box::new(base_style);

        Self {
            state,
            interactivity,
        }
    }
}

impl Styled for BatchCropCanvasElement {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl InteractiveElement for BatchCropCanvasElement {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl StatefulInteractiveElement for BatchCropCanvasElement {}

impl Element for BatchCropCanvasElement {
    type RequestLayoutState = ();
    type PrepaintState = BatchCropPrepaintState;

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
        let image_bounds = self.state.update(cx, |s, _| {
            let ib = if s.natural_width > 0 && s.natural_height > 0 {
                contain_rect(bounds, s.natural_width, s.natural_height)
            } else {
                bounds
            };
            s.last_image_bounds = ib;
            s.last_scale = if f32::from(ib.size.width) > 0.0 && s.natural_width > 0 {
                s.natural_width as f32 / f32::from(ib.size.width)
            } else {
                1.0
            };
            ib
        });

        {
            let state = self.state.clone();
            self.interactivity.on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, window, cx| {
                    let fh = state.read(cx).focus_handle.clone();
                    window.focus(&fh, cx);
                    state.update(cx, |s, cx| {
                        s.on_pointer_down(event.position, event.modifiers, cx);
                    });
                    cx.stop_propagation();
                },
            );
        }

        {
            let state = self.state.clone();
            self.interactivity
                .on_mouse_move(move |event: &MouseMoveEvent, _window, cx| {
                    if state.read(cx).mode == CropInteractionMode::None {
                        state.update(cx, |s, cx| {
                            s.on_pointer_move(event.position, event.modifiers, cx);
                        });
                    }
                });
        }

        let content_size = bounds.size;
        self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            content_size,
            window,
            cx,
            |_style, _scroll_offset, hitbox, _window, _cx| BatchCropPrepaintState {
                hitbox,
                image_bounds,
            },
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
        let image_bounds = prepaint.image_bounds;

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
                    let mode = state_move.read(cx).mode;
                    if mode == CropInteractionMode::None {
                        return;
                    }
                    if phase.capture() && event.pressed_button != Some(MouseButton::Left) {
                        state_move.update(cx, |s, cx| s.on_pointer_up(cx));
                    } else if phase.bubble() {
                        state_move.update(cx, |s, cx| {
                            s.on_pointer_move(event.position, event.modifiers, cx);
                        });
                    }
                });

                let state_up = state_paint.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                    if phase.capture()
                        && event.button == MouseButton::Left
                        && state_up.read(cx).mode != CropInteractionMode::None
                    {
                        state_up.update(cx, |s, cx| s.on_pointer_up(cx));
                    }
                });

                let (img_opt, rects, selected_ids, hovered_handle, hovered_rect, mode) = {
                    let s = state_paint.read(cx);
                    (
                        s.image.clone(),
                        s.rects.clone(),
                        s.selected_ids.clone(),
                        s.hovered_handle,
                        s.hovered_rect,
                        s.mode,
                    )
                };

                if let Some(hb) = hitbox.as_ref() {
                    let cursor = match mode {
                        CropInteractionMode::Resizing(h) => h.cursor_style(),
                        CropInteractionMode::Dragging => CursorStyle::ClosedHand,
                        CropInteractionMode::Drawing => CursorStyle::Crosshair,
                        CropInteractionMode::None => {
                            if let Some((_, h)) = hovered_handle {
                                h.cursor_style()
                            } else if hovered_rect.is_some() {
                                CursorStyle::OpenHand
                            } else {
                                CursorStyle::Crosshair
                            }
                        }
                    };
                    window.set_cursor_style(cursor, hb);
                }

                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    window.paint_quad(fill(bounds, rgb(0x050505)));

                    if let Some(img) = img_opt {
                        let _ = window.paint_image(
                            image_bounds,
                            image_bounds,
                            Corners::default(),
                            img,
                            0,
                            false,
                        );
                    } else {
                        window.paint_quad(fill(image_bounds, rgb(0x141414)));
                    }

                    let inv = 1.0 / state_paint.read(cx).last_scale.max(1e-4);
                    for r in &rects {
                        let sr = Bounds::new(
                            point(
                                px(f32::from(image_bounds.origin.x) + r.x * inv),
                                px(f32::from(image_bounds.origin.y) + r.y * inv),
                            ),
                            size(px(r.width * inv), px(r.height * inv)),
                        );
                        let is_selected = selected_ids.contains(&r.id);

                        // Translucent fill + outer black + inner white border
                        window.paint_quad(quad(
                            sr,
                            Corners::default(),
                            if is_selected {
                                rgba(0x3b82f629)
                            } else {
                                rgba(0xffffff14)
                            },
                            Edges::all(px(1.5)),
                            if is_selected {
                                Hsla::from(rgb(0x3b82f6))
                            } else {
                                Hsla::from(rgba(0x000000cc))
                            },
                            BorderStyle::Solid,
                        ));
                        let inner_sr = Bounds::new(
                            point(sr.origin.x + px(1.0), sr.origin.y + px(1.0)),
                            size(
                                (sr.size.width - px(2.0)).max(px(0.0)),
                                (sr.size.height - px(2.0)).max(px(0.0)),
                            ),
                        );
                        window.paint_quad(quad(
                            inner_sr,
                            Corners::default(),
                            rgba(0x00000000),
                            Edges::all(px(1.0)),
                            rgba(0xffffffaa),
                            BorderStyle::Solid,
                        ));

                        // Rule of thirds hairlines inside boxes >= 36px
                        if sr.size.width >= px(36.0) && sr.size.height >= px(36.0) {
                            let third_color = rgba(0xffffff38);
                            for frac in [1.0 / 3.0, 2.0 / 3.0] {
                                let vx = sr.origin.x + sr.size.width * frac;
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(vx, sr.origin.y),
                                        size(px(1.0), sr.size.height),
                                    ),
                                    third_color,
                                ));
                                let hy = sr.origin.y + sr.size.height * frac;
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(sr.origin.x, hy),
                                        size(sr.size.width, px(1.0)),
                                    ),
                                    third_color,
                                ));
                            }
                        }

                        if is_selected {
                            // 8 resize handles (12x12 white with 1px black border)
                            let hs = px(HANDLE_SIZE_PX);
                            for handle in CropHandle::ALL {
                                let c = BatchCropState::handle_screen_center(sr, handle);
                                let hb = Bounds::new(
                                    point(c.x - hs * 0.5, c.y - hs * 0.5),
                                    size(hs, hs),
                                );
                                window.paint_quad(quad(
                                    hb,
                                    Corners::all(px(2.0)),
                                    Hsla::from(rgb(0xffffff)),
                                    Edges::all(px(1.0)),
                                    Hsla::from(rgb(0x0a0a0a)),
                                    BorderStyle::Solid,
                                ));
                            }

                            // WxH badge
                            let rounded = r.rounded();
                            paint_badge(
                                sr.origin + point(px(6.0), px(6.0)),
                                &format!("{}×{}", rounded.width, rounded.height),
                                px(10.0),
                                px(6.0),
                                px(18.0),
                                px(4.0),
                                rgba(0x0a0a0ae0).into(),
                                Some(rgb(0x3b82f6).into()),
                                rgb(0xf4f4f5).into(),
                                window,
                                cx,
                            );
                        }
                    }
                });
            },
        );
    }
}

/// Callback invoked when the user triggers Batch Crop export from the toolbar.
pub type BatchCropSaveCallback = Rc<dyn Fn(Vec<RoundedCropRect>, [u8; 3], &mut Window, &mut App)>;

/// Top Batch Crop toolbar with `ColorPicker`, grid/ratio presets, `Snap`, and `Process Batch`.
pub fn render_crop_toolbar(
    state: &Entity<BatchCropState>,
    on_save: Option<BatchCropSaveCallback>,
    cx: &App,
) -> gpui_kit::Div {
    let (color_picker, recent_grids, recent_ratios, locked_ratio, snap_enabled, saving, rect_count) = {
        let s = state.read(cx);
        (
            s.color_picker.clone(),
            s.recent_grids.clone(),
            s.recent_ratios.clone(),
            s.locked_ratio,
            s.snap_enabled,
            s.saving,
            s.rects.len(),
        )
    };

    let mut bar = div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .py_1p5()
        .bg(rgb(0x181818))
        .border_b_1()
        .border_color(rgba(0xffffff0d));

    let mut left = div()
        .flex()
        .items_center()
        .gap_1p5()
        .child(ColorPicker::new(&color_picker).xsmall().label("Fill"));

    for &(r, c) in &recent_grids {
        let st = state.clone();
        left = left.child(
            Button::new(("crop-grid", r * 100 + c))
                .xsmall()
                .ghost()
                .label(format!("{r}×{c}"))
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| {
                        s.add_grid(r, c, cx);
                    });
                }),
        );
    }

    let st_free = state.clone();
    left = left.child(
        Button::new("crop-ratio-free")
            .xsmall()
            .with_variant(if locked_ratio.is_none() {
                gpui_kit::component::button::ButtonVariant::Primary
            } else {
                gpui_kit::component::button::ButtonVariant::Ghost
            })
            .label("Free")
            .on_click(move |_, _, cx| st_free.update(cx, |s, cx| s.clear_ratio(cx))),
    );

    for &(rw, rh) in &recent_ratios {
        let st = state.clone();
        let active = locked_ratio.is_some_and(|v| (v - (rw as f32 / rh as f32)).abs() < 1e-3);
        left = left.child(
            Button::new(("crop-ratio", rw * 100 + rh))
                .xsmall()
                .with_variant(if active {
                    gpui_kit::component::button::ButtonVariant::Primary
                } else {
                    gpui_kit::component::button::ButtonVariant::Ghost
                })
                .label(format!("{rw}:{rh}"))
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| {
                        s.apply_ratio(rw, rh, cx);
                    });
                }),
        );
    }

    let st_snap = state.clone();
    let st_save = state.clone();
    let right = div()
        .flex()
        .items_center()
        .gap_1p5()
        .child(
            Button::new("crop-snap")
                .xsmall()
                .with_variant(if snap_enabled {
                    gpui_kit::component::button::ButtonVariant::Primary
                } else {
                    gpui_kit::component::button::ButtonVariant::Ghost
                })
                .label("Snap")
                .on_click(move |_, _, cx| {
                    st_snap.update(cx, |s, cx| {
                        s.snap_enabled = !s.snap_enabled;
                        cx.notify();
                    });
                }),
        )
        .child(
            Button::new("crop-process")
                .xsmall()
                .primary()
                .disabled(saving || rect_count == 0)
                .label(if saving {
                    "Saving...".to_string()
                } else {
                    format!("Process Batch ({rect_count})")
                })
                .on_click(move |_, window, cx| {
                    if let Some((rects, fill_rgb)) = st_save.update(cx, |s, cx| s.begin_save(cx)) {
                        if let Some(cb) = on_save.as_ref() {
                            cb(rects, fill_rgb, window, cx);
                        }
                    }
                }),
        );

    bar = bar.child(left).child(right);
    bar
}

/// Floating bottom-center action bar when `selected_ids` is non-empty.
pub fn render_selection_action_bar(
    state: &Entity<BatchCropState>,
    cx: &App,
) -> Option<gpui_kit::Div> {
    let selected_count = state.read(cx).selected_ids.len();
    if selected_count == 0 {
        return None;
    }
    let st_copy = state.clone();
    let st_paste = state.clone();
    let st_del = state.clone();

    Some(
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1p5()
            .rounded_lg()
            .bg(rgba(0x181818ee))
            .border_1()
            .border_color(rgba(0xffffff1a))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0xd4d4d8))
                    .child(format!("{selected_count} Selected")),
            )
            .child(
                Button::new("crop-copy-sz")
                    .xsmall()
                    .ghost()
                    .label("Copy Size")
                    .on_click(move |_, _, cx| {
                        st_copy.update(cx, |s, _| {
                            s.copy_selected_size();
                        });
                    }),
            )
            .child(
                Button::new("crop-paste-sz")
                    .xsmall()
                    .ghost()
                    .label("Paste")
                    .on_click(move |_, _, cx| {
                        st_paste.update(cx, |s, cx| {
                            s.paste_size(cx);
                        });
                    }),
            )
            .child(
                Button::new("crop-del-sel")
                    .xsmall()
                    .danger()
                    .label("Delete")
                    .on_click(move |_, _, cx| {
                        st_del.update(cx, |s, cx| {
                            s.delete_selected(cx);
                        });
                    }),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::masonry::generate_solid_render_image;
    use gpui_kit::{IntoElement, Render, TestAppContext, VisualTestContext};

    #[test]
    fn pure_snap_and_recent_pair_helpers_match_parity() {
        assert_eq!(snap_value(104.0, &[100.0, 200.0], 10.0), 100.0);
        assert_eq!(snap_value(120.0, &[100.0, 200.0], 10.0), 120.0);

        let r1 = prepend_recent_pair(&[(2, 2), (3, 3), (4, 4)], 3, 3);
        assert_eq!(r1, vec![(3, 3), (2, 2), (4, 4)]);
        let r2 = prepend_recent_pair(&r1, 5, 5);
        assert_eq!(r2, vec![(5, 5), (3, 3), (2, 2)]);
    }

    #[gpui_kit::test]
    fn batch_crop_grid_ratio_guards_esc_saving_and_interactive_resize_drag(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let img = generate_solid_render_image(1000, 1000, [50, 100, 150, 255]);

        struct CropTestView {
            state: Option<Entity<BatchCropState>>,
        }
        impl Render for CropTestView {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let state = self
                    .state
                    .get_or_insert_with(|| {
                        let s = cx.new(|cx| BatchCropState::new(window, cx));
                        cx.observe(&s, |_, _, cx| cx.notify()).detach();
                        s
                    })
                    .clone();
                div()
                    .size_full()
                    .child(BatchCropCanvasElement::new("test-crop-canvas", state))
            }
        }

        let wh = cx.open_window(size(px(800.), px(600.)), |_, _| CropTestView {
            state: None,
        });
        let view = wh.root(cx).expect("root view");
        let mut vcx = VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();

        let state = view.read_with(&vcx, |v, _| v.state.clone().expect("BatchCropState"));

        state.update(&mut vcx, |s, cx| {
            s.set_image("sample.png", Some(img.clone()), 1000, 1000, cx);
            assert!(!s.add_grid(0, 2, cx));
            assert!(!s.apply_ratio(0, 16, cx));
            assert!(s.add_grid(2, 2, cx));
            assert_eq!(s.rects.len(), 4);
            assert_eq!(s.selected_ids.len(), 4);
            assert!(s.apply_ratio(16, 9, cx));
            assert_eq!(s.recent_ratios[0], (16, 9));

            // Esc clears selection first (returns true), second Esc returns false
            assert!(s.handle_escape(cx));
            assert!(!s.handle_escape(cx));

            // Saving guard prevents double submission
            assert!(s.begin_save(cx).is_some());
            assert!(s.begin_save(cx).is_none());
            s.finish_save(cx);
        });

        vcx.run_until_parked();
        vcx.update(|window, _| {
            assert!(window.has_image_atlas_entry(&img));
        });

        // Test Shift+Drag axis lock & proportional multi-select resize via handle
        let rect1_br = state.read_with(&vcx, |s, _| {
            let sr = s.natural_rect_to_screen(s.rects[1]);
            BatchCropState::handle_screen_center(sr, CropHandle::BottomRight)
        });
        state.update(&mut vcx, |s, cx| {
            s.selected_ids = vec![s.rects[0].id, s.rects[1].id];
            s.clear_ratio(cx);
        });
        vcx.run_until_parked();
        vcx.simulate_mouse_down(rect1_br, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(
            point(rect1_br.x + px(40.0), rect1_br.y + px(40.0)),
            MouseButton::Left,
            Modifiers {
                alt: true, // bypass snap
                ..Modifiers::none()
            },
        );
        vcx.simulate_mouse_up(
            point(rect1_br.x + px(40.0), rect1_br.y + px(40.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        state.read_with(&vcx, |s, _| {
            // Both selected rects grew proportionally!
            assert!(s.rects[0].width > 500.0);
            assert!(s.rects[1].width > 500.0);
        });

        // Shift+Drag axis lock on rect 0 center
        let rect0_center =
            state.read_with(&vcx, |s, _| s.natural_rect_to_screen(s.rects[0]).center());
        let init_y = state.read_with(&vcx, |s, _| s.rects[0].y);
        vcx.simulate_mouse_down(rect0_center, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(
            point(rect0_center.x + px(50.0), rect0_center.y + px(8.0)),
            MouseButton::Left,
            Modifiers {
                shift: true,
                alt: true,
                ..Modifiers::none()
            },
        );
        vcx.simulate_mouse_up(
            point(rect0_center.x + px(50.0), rect0_center.y + px(8.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        state.read_with(&vcx, |s, _| {
            assert!(
                (s.rects[0].y - init_y).abs() < 1e-3,
                "Shift+Drag should lock Y axis"
            );
        });
    }

    #[gpui_kit::test]
    fn batch_crop_shift_drag_preserves_axis_lock_with_snap_and_aligned_left_edge_is_not_pulled(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let img = generate_solid_render_image(1000, 1000, [30, 60, 90, 255]);

        struct SnapCropView {
            state: Option<Entity<BatchCropState>>,
        }
        impl Render for SnapCropView {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let state = self
                    .state
                    .get_or_insert_with(|| {
                        let s = cx.new(|cx| BatchCropState::new(window, cx));
                        cx.observe(&s, |_, _, cx| cx.notify()).detach();
                        s
                    })
                    .clone();
                div()
                    .size_full()
                    .child(BatchCropCanvasElement::new("snap-crop-canvas", state))
            }
        }

        let wh = cx.open_window(size(px(1000.), px(1000.)), |_, _| SnapCropView {
            state: None,
        });
        let view = wh.root(cx).expect("root view");
        let mut vcx = VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();

        let state = view.read_with(&vcx, |v, _| v.state.clone().expect("BatchCropState"));
        state.update(&mut vcx, |s, cx| {
            s.set_image("snap.png", Some(img), 1000, 1000, cx);
            s.snap_enabled = true;
            s.rects = vec![
                CropRectF {
                    id: 1,
                    x: 100.0,
                    y: 100.0,
                    width: 150.0,
                    height: 150.0,
                },
                CropRectF {
                    id: 2,
                    x: 400.0,
                    y: 104.0,
                    width: 150.0,
                    height: 150.0,
                },
            ];
            s.selected_ids = vec![2];
            cx.notify();
        });
        vcx.run_until_parked();

        // 1. Horizontal Shift+Drag with snap enabled near y=100 target: y must stay 104.0
        let r2_center = state.read_with(&vcx, |s, _| s.natural_rect_to_screen(s.rects[1]).center());
        vcx.simulate_mouse_down(r2_center, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(
            point(r2_center.x + px(40.0), r2_center.y + px(2.0)),
            MouseButton::Left,
            Modifiers::shift(),
        );
        vcx.simulate_mouse_up(
            point(r2_center.x + px(40.0), r2_center.y + px(2.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        state.read_with(&vcx, |s, _| {
            assert!(
                (s.rects[1].y - 104.0).abs() < 1e-3,
                "Shift+Drag with snap enabled must not snap locked Y axis; got y={}",
                s.rects[1].y
            );
            assert!(s.rects[1].x > 430.0);
        });

        // 2. Vertical Shift+Drag with snap enabled near x=100 target: x must stay 104.0
        state.update(&mut vcx, |s, cx| {
            s.rects[1].x = 104.0;
            s.rects[1].y = 400.0;
            cx.notify();
        });
        vcx.run_until_parked();
        let r2_center_v =
            state.read_with(&vcx, |s, _| s.natural_rect_to_screen(s.rects[1]).center());
        vcx.simulate_mouse_down(r2_center_v, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(
            point(r2_center_v.x + px(2.0), r2_center_v.y + px(40.0)),
            MouseButton::Left,
            Modifiers::shift(),
        );
        vcx.simulate_mouse_up(
            point(r2_center_v.x + px(2.0), r2_center_v.y + px(40.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        state.read_with(&vcx, |s, _| {
            assert!(
                (s.rects[1].x - 104.0).abs() < 1e-3,
                "Shift+Drag with snap enabled must not snap locked X axis; got x={}",
                s.rects[1].x
            );
            assert!(s.rects[1].y > 430.0);
        });

        // 3. Left edge already aligned to x=100.0 must NOT be pulled by right edge near x=305.0
        state.update(&mut vcx, |s, cx| {
            s.rects = vec![
                CropRectF {
                    id: 1,
                    x: 100.0,
                    y: 50.0,
                    width: 205.0, // right edge at 305.0 (within snap sensitivity of 300.0)
                    height: 80.0,
                },
                CropRectF {
                    id: 2,
                    x: 100.0, // left edge already aligned with rect 1's left edge!
                    y: 250.0,
                    width: 200.0, // right edge at 300.0 (within sens of 305.0!)
                    height: 80.0,
                },
            ];
            s.selected_ids = vec![2];
            cx.notify();
        });
        vcx.run_until_parked();

        let r2_aligned_center =
            state.read_with(&vcx, |s, _| s.natural_rect_to_screen(s.rects[1]).center());
        vcx.simulate_mouse_down(r2_aligned_center, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(
            point(r2_aligned_center.x, r2_aligned_center.y + px(40.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        vcx.simulate_mouse_up(
            point(r2_aligned_center.x, r2_aligned_center.y + px(40.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        state.read_with(&vcx, |s, _| {
            assert!(
                (s.rects[1].x - 100.0).abs() < 1e-3,
                "already-aligned left edge must not be pulled away by right edge target; got x={}",
                s.rects[1].x
            );
        });
    }
}
