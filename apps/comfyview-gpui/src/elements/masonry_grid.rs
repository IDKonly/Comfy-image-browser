//! Interactive virtualized `MasonryGrid` GPUI `Element` with selection/check overlays,
//! compare slot badges, error cards, right-click callback, and hover Keep/Trash quick actions.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::{
    div, fill, point, px, quad, relative, rgb, rgba, size, App, BorderStyle, Bounds, Corners,
    CursorStyle, Edges, Element, ElementId, GlobalElementId, Hitbox, InspectorElementId,
    InteractiveElement, Interactivity, LayoutId, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, Overflow, ParentElement, Pixels, Point, Rgba, ScrollHandle,
    StatefulInteractiveElement, StyleRefinement, Styled, Window,
};

use crate::elements::paint_badge;
use crate::masonry::{MasonryItem, MasonryState, TextureKey};
use crate::theme::{SCROLLBAR_THUMB, SCROLLBAR_THUMB_HOVER, TEXT_SECONDARY};

/// Always-visible vertical scrollbar overlay bound to `MasonryState::scroll_handle`.
/// Automatically hides thumb and hitboxes when content fits within the viewport.
pub fn render_masonry_scrollbar(
    id: &'static str,
    debug_selector: &'static str,
    scroll_handle: &ScrollHandle,
) -> gpui_kit::Div {
    div()
        .absolute()
        .inset_0()
        .debug_selector(move || debug_selector.to_string())
        .child(
            Scrollbar::vertical(scroll_handle)
                .id(id)
                .mode(ScrollbarMode::Always)
                .viewport_from_layout()
                .styles(|styles| {
                    styles
                        .track(|style| style.bg(rgba(0x00000000).into()))
                        .thumb(|style| {
                            style
                                .bg(rgba((SCROLLBAR_THUMB << 8) | 0xe6))
                                .radius(px(3.0))
                        })
                        .thumb_hover(|style| style.bg(rgb(SCROLLBAR_THUMB_HOVER)).radius(px(4.0)))
                        .thumb_active(|style| style.bg(rgb(TEXT_SECONDARY)).radius(px(4.0)))
                }),
        )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileQuickAction {
    Keep,
    Trash,
}

type TileMissHandler = Rc<dyn Fn(usize, &MasonryItem, TextureKey, &mut Window, &mut App)>;
type TileClickHandler = Rc<dyn Fn(usize, usize, Modifiers, &mut Window, &mut App)>;
type TileContextMenuHandler = Rc<dyn Fn(usize, &MasonryItem, Point<Pixels>, &mut Window, &mut App)>;
type TileQuickActionHandler =
    Rc<dyn Fn(usize, &MasonryItem, TileQuickAction, &mut Window, &mut App)>;

/// Custom virtualized masonry GPUI `Element` using `Interactivity` + `ScrollHandle`.
pub struct MasonryGrid {
    state: Rc<RefCell<MasonryState>>,
    interactivity: Interactivity,
    on_tile_miss: Option<TileMissHandler>,
    on_tile_click: Option<TileClickHandler>,
    on_tile_context_menu: Option<TileContextMenuHandler>,
    on_quick_action: Option<TileQuickActionHandler>,
}

/// Frame prepaint output passed from `MasonryGrid::prepaint` to `MasonryGrid::paint`.
pub struct MasonryPrepaintState {
    hitbox: Option<Hitbox>,
    padded_bounds: Bounds<Pixels>,
    scroll_offset: Point<Pixels>,
    visible: Vec<usize>,
}

/// Compute screen bounds of tile `idx` given grid `padded_bounds` and `scroll_offset`.
pub fn tile_screen_bounds(
    state: &MasonryState,
    idx: usize,
    padded_bounds: Bounds<Pixels>,
    scroll_offset: Point<Pixels>,
) -> Option<Bounds<Pixels>> {
    if idx >= state.layout.len() {
        return None;
    }
    Some(Bounds::new(
        point(
            padded_bounds.origin.x + px(state.layout.x[idx]) + scroll_offset.x,
            padded_bounds.origin.y + px(state.layout.y[idx]) + scroll_offset.y,
        ),
        size(px(state.layout.col_width), px(state.layout.h[idx])),
    ))
}

/// Hit-test `pos` against the currently visible subset of tiles.
pub fn hit_test_tile(
    state: &MasonryState,
    padded_bounds: Bounds<Pixels>,
    scroll_offset: Point<Pixels>,
    pos: Point<Pixels>,
) -> Option<(usize, Bounds<Pixels>)> {
    if !padded_bounds.contains(&pos) {
        return None;
    }
    for &idx in &state.last_visible_indices {
        if let Some(tb) = tile_screen_bounds(state, idx, padded_bounds, scroll_offset) {
            if tb.contains(&pos) {
                return Some((idx, tb));
            }
        }
    }
    None
}

/// Compute `(keep_rect, trash_rect)` hover pill rects at the bottom-right of `tile_bounds`.
/// Returns `None` when the tile is too small (`< 72x48`) to fit unobtrusive action pills.
pub fn quick_action_rects(tile_bounds: Bounds<Pixels>) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
    if tile_bounds.size.width < px(72.0) || tile_bounds.size.height < px(48.0) {
        return None;
    }
    let pill_w = px(26.0);
    let pill_h = px(20.0);
    let pad = px(6.0);
    let gap = px(4.0);
    let y = tile_bounds.bottom() - pill_h - pad;
    let trash_x = tile_bounds.right() - pill_w - pad;
    let keep_x = trash_x - pill_w - gap;
    Some((
        Bounds::new(point(keep_x, y), size(pill_w, pill_h)),
        Bounds::new(point(trash_x, y), size(pill_w, pill_h)),
    ))
}

impl MasonryGrid {
    pub fn new(id: impl Into<ElementId>, state: Rc<RefCell<MasonryState>>) -> Self {
        let id = id.into();
        let mut base_style = StyleRefinement::default();
        base_style.overflow.y = Some(Overflow::Scroll);
        base_style.size.width = Some(relative(1.0).into());
        base_style.size.height = Some(relative(1.0).into());

        let scroll_handle = state.borrow().scroll_handle.clone();
        let mut interactivity = Interactivity::new();
        interactivity.element_id = Some(id);
        interactivity.base_style = Box::new(base_style);

        Self {
            state,
            interactivity,
            on_tile_miss: None,
            on_tile_click: None,
            on_tile_context_menu: None,
            on_quick_action: None,
        }
        .track_scroll(&scroll_handle)
    }

    /// Optional callback invoked on texture cache miss during `paint` to trigger async decode.
    pub fn on_tile_miss(
        mut self,
        handler: impl Fn(usize, &MasonryItem, TextureKey, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_tile_miss = Some(Rc::new(handler));
        self
    }

    /// Optional callback invoked when a tile is left-clicked `(index, click_count, modifiers, ...)`.
    pub fn on_tile_click(
        mut self,
        handler: impl Fn(usize, usize, Modifiers, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_tile_click = Some(Rc::new(handler));
        self
    }

    /// Optional callback invoked when a tile is right-clicked `(index, item, position, ...)`.
    pub fn on_tile_context_menu(
        mut self,
        handler: impl Fn(usize, &MasonryItem, Point<Pixels>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_tile_context_menu = Some(Rc::new(handler));
        self
    }

    /// Optional callback invoked when a hover quick-action pill (`Keep` or `Trash`) is clicked.
    pub fn on_quick_action(
        mut self,
        handler: impl Fn(usize, &MasonryItem, TileQuickAction, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_quick_action = Some(Rc::new(handler));
        self
    }
}

impl Styled for MasonryGrid {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl InteractiveElement for MasonryGrid {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl StatefulInteractiveElement for MasonryGrid {}

impl Element for MasonryGrid {
    type RequestLayoutState = ();
    type PrepaintState = MasonryPrepaintState;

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
        let style = self
            .interactivity
            .compute_style(global_id, None, window, cx);
        let border = style.border_widths.to_pixels(window.rem_size());
        let padding = style
            .padding
            .to_pixels(bounds.size.into(), window.rem_size());

        let padded_bounds = Bounds::from_corners(
            bounds.origin + point(border.left + padding.left, border.top + padding.top),
            bounds.bottom_right()
                - point(border.right + padding.right, border.bottom + padding.bottom),
        );

        let viewport_w = padded_bounds.size.width.to_f64().max(1.0) as f32;
        let viewport_h = padded_bounds.size.height.to_f64().max(0.0) as f32;

        let content_height = {
            let mut state = self.state.borrow_mut();
            state.ensure_layout(viewport_w, viewport_h);
            state.last_viewport_height = viewport_h;
            state.layout.total_height
        };

        let content_size = size(padded_bounds.size.width, px(content_height));

        self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            content_size,
            window,
            cx,
            |_style, scroll_offset, hitbox, _window, _cx| {
                let scroll_top = (-scroll_offset.y.to_f64()).max(0.0) as f32;
                let mut state = self.state.borrow_mut();
                let visible = state
                    .layout
                    .visible_indices_with_overscan(scroll_top, viewport_h);

                let target_size = state.target_size;
                let keep_keys: HashSet<TextureKey> = visible
                    .iter()
                    .filter_map(|&idx| state.items.get(idx).map(|it| it.texture_key(target_size)))
                    .collect();
                state.decode_coordinator.cancel_outside(&keep_keys);
                state.last_visible_indices = visible.clone();

                MasonryPrepaintState {
                    hitbox,
                    padded_bounds,
                    scroll_offset,
                    visible,
                }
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
        self.state.borrow_mut().flush_pending_drops(window, cx);

        let visible = std::mem::take(&mut prepaint.visible);
        let padded_bounds = prepaint.padded_bounds;
        let scroll_offset = prepaint.scroll_offset;

        // Wire interactive mouse handlers on `interactivity` before `interactivity.paint`.
        {
            let state_left = Rc::clone(&self.state);
            let on_click = self.on_tile_click.clone();
            let on_quick = self.on_quick_action.clone();
            self.interactivity.on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, window, cx| {
                    let hit = {
                        let s = state_left.borrow();
                        hit_test_tile(&s, padded_bounds, scroll_offset, event.position)
                    };
                    let Some((idx, tile_bounds)) = hit else {
                        return;
                    };

                    let show_actions = state_left.borrow().show_hover_actions;
                    if show_actions {
                        if let Some((keep_rect, trash_rect)) = quick_action_rects(tile_bounds) {
                            let action = if keep_rect.contains(&event.position) {
                                Some(TileQuickAction::Keep)
                            } else if trash_rect.contains(&event.position) {
                                Some(TileQuickAction::Trash)
                            } else {
                                None
                            };
                            if let Some(act) = action {
                                if let Some(cb) = on_quick.as_ref() {
                                    let item = state_left.borrow().items.get(idx).cloned();
                                    if let Some(item) = item {
                                        cb(idx, &item, act, window, cx);
                                    }
                                }
                                cx.stop_propagation();
                                return;
                            }
                        }
                    }

                    {
                        let mut s = state_left.borrow_mut();
                        if s.items.get(idx).is_some_and(|it| it.error) {
                            s.reset_item_retry(idx);
                            window.refresh();
                        }
                    }

                    if let Some(cb) = on_click.as_ref() {
                        cb(idx, event.click_count, event.modifiers, window, cx);
                    } else {
                        let mut s = state_left.borrow_mut();
                        s.set_current_index(Some(idx));
                        if s.is_triage_mode {
                            s.toggle_checked(idx);
                        }
                        window.refresh();
                    }
                },
            );
        }

        if let Some(on_ctx) = self.on_tile_context_menu.clone() {
            let state_right = Rc::clone(&self.state);
            self.interactivity.on_mouse_down(
                MouseButton::Right,
                move |event: &MouseDownEvent, window, cx| {
                    let hit = {
                        let s = state_right.borrow();
                        hit_test_tile(&s, padded_bounds, scroll_offset, event.position)
                    };
                    if let Some((idx, _)) = hit {
                        let item = state_right.borrow().items.get(idx).cloned();
                        if let Some(item) = item {
                            on_ctx(idx, &item, event.position, window, cx);
                            cx.stop_propagation();
                        }
                    }
                },
            );
        }

        {
            let state_hover = Rc::clone(&self.state);
            self.interactivity
                .on_mouse_move(move |event: &MouseMoveEvent, window, _cx| {
                    let mut s = state_hover.borrow_mut();
                    let next_hit = hit_test_tile(&s, padded_bounds, scroll_offset, event.position);
                    let next_idx = next_hit.map(|(i, _)| i);
                    let next_action = if s.show_hover_actions {
                        next_hit.and_then(|(_, tb)| {
                            quick_action_rects(tb).and_then(|(kr, tr)| {
                                if kr.contains(&event.position) {
                                    Some(TileQuickAction::Keep)
                                } else if tr.contains(&event.position) {
                                    Some(TileQuickAction::Trash)
                                } else {
                                    None
                                }
                            })
                        })
                    } else {
                        None
                    };
                    if s.hovered_index != next_idx || s.hovered_action != next_action {
                        s.hovered_index = next_idx;
                        s.hovered_action = next_action;
                        window.refresh();
                    }
                });
        }

        let state_rc = Rc::clone(&self.state);
        let on_tile_miss = self.on_tile_miss.clone();
        let hitbox_for_cursor = prepaint.hitbox.clone();

        self.interactivity.paint(
            global_id,
            inspector_id,
            bounds,
            prepaint.hitbox.as_ref(),
            window,
            cx,
            |_style, window, cx| {
                let mut painted_count = 0usize;
                let (hovered_index, hovered_action, show_hover_actions, batch_range) = {
                    let s = state_rc.borrow();
                    (
                        s.hovered_index,
                        s.hovered_action,
                        s.show_hover_actions,
                        s.batch_range,
                    )
                };

                if let Some(hb) = hitbox_for_cursor.as_ref() {
                    if hovered_action.is_some() {
                        window.set_cursor_style(CursorStyle::PointingHand, hb);
                    }
                }

                for &idx in &visible {
                    let (
                        tile_bounds,
                        item_error,
                        item_color_hint,
                        miss_item,
                        key,
                        cached_img,
                        is_current,
                        is_selected,
                        compare_label,
                        workspace_focused,
                    ) = {
                        let mut state = state_rc.borrow_mut();
                        let Some((item_w, item_h, item_error, item_color_hint, item_checked, key)) =
                            state.items.get(idx).map(|it| {
                                (
                                    it.width,
                                    it.height,
                                    it.error,
                                    it.color_hint,
                                    it.checked,
                                    it.texture_key(state.target_size),
                                )
                            })
                        else {
                            continue;
                        };
                        let tile_bounds = Bounds::new(
                            point(
                                padded_bounds.origin.x + px(state.layout.x[idx]) + scroll_offset.x,
                                padded_bounds.origin.y + px(state.layout.y[idx]) + scroll_offset.y,
                            ),
                            size(px(state.layout.col_width), px(state.layout.h[idx])),
                        );
                        let cached = state.texture_cache.get(&key);
                        if let Some(ref img) = cached {
                            state.paint_cache_hits += 1;
                            if item_w == 0 || item_h == 0 {
                                let sz = img.size(0);
                                let rw = sz.width.0.max(1) as u32;
                                let rh = sz.height.0.max(1) as u32;
                                state.set_item_dims(idx, rw, rh);
                            }
                        } else {
                            state.paint_cache_misses += 1;
                        }
                        let miss_item = if !item_error && cached.is_none() {
                            state.items.get(idx).cloned()
                        } else {
                            None
                        };
                        let is_current = state.current_index == Some(idx);
                        let is_selected = item_checked || state.selected_indices.contains(&idx);
                        let compare_label = state.compare_labels.get(&idx).cloned();
                        let workspace_focused = state.workspace_focused;
                        (
                            tile_bounds,
                            item_error,
                            item_color_hint,
                            miss_item,
                            key,
                            cached,
                            is_current,
                            is_selected,
                            compare_label,
                            workspace_focused,
                        )
                    };

                    let is_hovered = hovered_index == Some(idx);

                    if item_error {
                        let mut q = fill(tile_bounds, rgb(0x2c1116));
                        q.corner_radii = Corners::all(px(6.0));
                        window.paint_quad(q);
                        let err_label = if is_hovered { "ERR · Retry" } else { "ERR" };
                        paint_badge(
                            tile_bounds.origin + point(px(6.0), px(6.0)),
                            err_label,
                            px(10.0),
                            px(6.0),
                            px(18.0),
                            px(4.0),
                            rgb(0xef4444).into(),
                            None,
                            rgb(0xffffff).into(),
                            window,
                            cx,
                        );
                    } else if let Some(render_img) = cached_img {
                        let _ = window.paint_image(
                            tile_bounds,
                            tile_bounds,
                            Corners::all(px(6.0)),
                            render_img,
                            0,
                            false,
                        );
                    } else {
                        let placeholder = placeholder_color(item_color_hint);
                        let mut quad = fill(tile_bounds, placeholder);
                        quad.corner_radii = Corners::all(px(6.0));
                        window.paint_quad(quad);
                        if let (Some(handler), Some(item)) =
                            (on_tile_miss.as_ref(), miss_item.as_ref())
                        {
                            handler(idx, item, key, window, cx);
                        }
                    }

                    // Checked tint + checkmark circle (drawn in ALL views).
                    if is_selected {
                        let mut tint = fill(tile_bounds, rgba(0x3b82f633));
                        tint.corner_radii = Corners::all(px(6.0));
                        window.paint_quad(tint);

                        let check_x = if compare_label.is_some() {
                            tile_bounds.right() - px(26.0)
                        } else {
                            tile_bounds.left() + px(6.0)
                        };
                        paint_badge(
                            point(check_x, tile_bounds.top() + px(6.0)),
                            "✓",
                            px(11.0),
                            px(4.0),
                            px(20.0),
                            px(10.0),
                            rgb(0x2563eb).into(),
                            Some(rgb(0x93c5fd).into()),
                            rgb(0xffffff).into(),
                            window,
                            cx,
                        );
                    }

                    // Compare slot badge (`A`..`D`) top-left.
                    if let Some(label) = compare_label.as_ref() {
                        paint_badge(
                            tile_bounds.origin + point(px(6.0), px(6.0)),
                            label.as_ref(),
                            px(11.0),
                            px(6.0),
                            px(20.0),
                            px(5.0),
                            rgb(0x172235).into(),
                            Some(rgb(0x60a5fa).into()),
                            rgb(0x93c5fd).into(),
                            window,
                            cx,
                        );
                    }

                    let in_batch = batch_range.is_some_and(|(lo, hi)| idx >= lo && idx <= hi);

                    if compare_label.is_some()
                        || is_current
                        || in_batch
                        || is_selected
                        || is_hovered
                    {
                        let border_color: Rgba = if compare_label.is_some() {
                            rgb(0x60a5fa)
                        } else if is_current || is_selected {
                            rgb(0x3b82f6)
                        } else if in_batch {
                            rgba(0x3b82f666)
                        } else {
                            rgba(0xffffff33)
                        };
                        let border_w = if is_current || compare_label.is_some() || is_selected {
                            px(2.0)
                        } else {
                            px(1.0)
                        };
                        window.paint_quad(quad(
                            tile_bounds,
                            Corners::all(px(6.0)),
                            rgba(0x00000000),
                            Edges::all(border_w),
                            border_color,
                            BorderStyle::Solid,
                        ));
                        if is_current && workspace_focused {
                            let focus_inset = px(2.0);
                            let inner_w = (tile_bounds.size.width - focus_inset * 2.0).max(px(1.0));
                            let inner_h =
                                (tile_bounds.size.height - focus_inset * 2.0).max(px(1.0));
                            let focus_bounds = Bounds::new(
                                tile_bounds.origin + point(focus_inset, focus_inset),
                                size(inner_w, inner_h),
                            );
                            window.paint_quad(quad(
                                focus_bounds,
                                Corners::all(px(4.5)),
                                rgba(0x00000000),
                                Edges::all(px(1.5)),
                                rgb(0x93c5fd),
                                BorderStyle::Solid,
                            ));
                        }
                    }

                    if show_hover_actions && is_hovered {
                        if let Some((keep_rect, trash_rect)) = quick_action_rects(tile_bounds) {
                            let keep_bg = if hovered_action == Some(TileQuickAction::Keep) {
                                rgb(0x16a34a)
                            } else {
                                rgba(0x142319e6)
                            };
                            paint_badge(
                                keep_rect.origin,
                                "K",
                                px(10.0),
                                px(8.0),
                                keep_rect.size.height,
                                px(5.0),
                                keep_bg.into(),
                                Some(rgb(0x4ade80).into()),
                                rgb(0xffffff).into(),
                                window,
                                cx,
                            );
                            let trash_bg = if hovered_action == Some(TileQuickAction::Trash) {
                                rgb(0xdc2626)
                            } else {
                                rgba(0x2c1116e6)
                            };
                            paint_badge(
                                trash_rect.origin,
                                "T",
                                px(10.0),
                                px(8.0),
                                trash_rect.size.height,
                                px(5.0),
                                trash_bg.into(),
                                Some(rgb(0xf87171).into()),
                                rgb(0xffffff).into(),
                                window,
                                cx,
                            );
                        }
                    }

                    painted_count += 1;
                }

                let mut state = state_rc.borrow_mut();
                state.last_painted_count = painted_count;
                state.flush_pending_drops(window, cx);
            },
        );
    }
}

#[inline]
fn placeholder_color(color_hint: u32) -> Rgba {
    let r = (((color_hint >> 16) & 0xff) as f32 / 255.0) * 0.25 + 0.12;
    let g = (((color_hint >> 8) & 0xff) as f32 / 255.0) * 0.25 + 0.12;
    let b = ((color_hint & 0xff) as f32 / 255.0) * 0.25 + 0.14;
    Rgba { r, g, b, a: 1.0 }
}
