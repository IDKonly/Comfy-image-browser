//! Row-packed virtualized `TagPickerGrid` GPUI `Element` for 20,000+ tags:
//! bigram-accelerated `compute_reach`, `Reach`/`Alpha` sorting, 3-state include/exclude/off,
//! upstream-claimed dimming, dashed soft-rule borders, and O(log R) row virtualization.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::Sizable as _;
use gpui_kit::{
    div, point, px, quad, relative, rgb, rgba, size, App, BorderStyle, Bounds, ContentMask,
    Context, Corners, CursorStyle, Edges, Element, ElementId, Entity, Font, GlobalElementId,
    Hitbox, Hsla, InspectorElementId, InteractiveElement, Interactivity, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, Overflow, ParentElement, Pixels, Point, ScrollHandle,
    SharedString, StatefulInteractiveElement, StyleRefinement, Styled, TextAlign, TextRun, Window,
};

pub const TAG_ROW_HEIGHT: f32 = 24.0;
pub const TAG_FONT_SIZE_DEFAULT: f32 = 11.0;
pub const TAG_FONT_SIZE_MIN: f32 = 8.0;
pub const TAG_FONT_SIZE_MAX: f32 = 18.0;
pub const TAG_GAP_X: f32 = 6.0;
pub const TAG_GAP_Y: f32 = 6.0;
pub const TAG_PAD: f32 = 8.0;

#[inline]
pub fn clamp_tag_font_size(px_size: f32) -> f32 {
    if px_size.is_finite() {
        px_size.clamp(TAG_FONT_SIZE_MIN, TAG_FONT_SIZE_MAX)
    } else {
        TAG_FONT_SIZE_DEFAULT
    }
}

#[inline]
pub fn row_height_for_font(font_size: f32) -> f32 {
    let clamped = clamp_tag_font_size(font_size);
    if (clamped - TAG_FONT_SIZE_DEFAULT).abs() < 0.01 {
        TAG_ROW_HEIGHT
    } else {
        (clamped * 1.35 + 9.15).round().max(18.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TagSortMode {
    #[default]
    Reach,
    Alpha,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TagTone {
    #[default]
    None,
    Include,
    Exclude,
    IncludeSoft,
    ExcludeSoft,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TagVisual {
    pub tone: TagTone,
    pub note: Option<SharedString>,
    pub hint: Option<SharedString>,
    pub dimmed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TagTriState {
    #[default]
    Off,
    Include,
    Exclude,
}

#[inline]
pub fn cycle_tri_state(cur: TagTriState) -> TagTriState {
    match cur {
        TagTriState::Off => TagTriState::Include,
        TagTriState::Include => TagTriState::Exclude,
        TagTriState::Exclude => TagTriState::Off,
    }
}

/// Bigram-accelerated substring reach computation matching `src/components/ui/tagReach.ts`.
pub fn compute_reach(unique_tags: &[String]) -> HashMap<String, usize> {
    let mut by_length: Vec<&str> = unique_tags.iter().map(String::as_str).collect();
    by_length.sort_unstable_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
    let total = by_length.len();
    let mut reach = HashMap::with_capacity(total);
    if total == 0 {
        return reach;
    }

    let mut buckets: HashMap<[u8; 2], Vec<usize>> = HashMap::new();
    let mut seen_bigrams: HashSet<[u8; 2]> = HashSet::new();

    for (i, &tag) in by_length.iter().enumerate() {
        let bytes = tag.as_bytes();
        if bytes.len() < 2 {
            continue;
        }
        seen_bigrams.clear();
        for w in bytes.windows(2) {
            let bg = [w[0], w[1]];
            if seen_bigrams.insert(bg) {
                buckets.entry(bg).or_default().push(i);
            }
        }
    }

    for (i, &candidate) in by_length.iter().enumerate() {
        if i > 0 && by_length[i - 1] == candidate {
            continue;
        }
        let bytes = candidate.as_bytes();
        if bytes.len() < 2 {
            let n = by_length[i..]
                .iter()
                .filter(|t| t.contains(candidate))
                .count();
            reach.insert(candidate.to_string(), n);
            continue;
        }

        let mut narrowest: Option<&Vec<usize>> = None;
        let mut missing = false;
        for w in bytes.windows(2) {
            let bg = [w[0], w[1]];
            match buckets.get(&bg) {
                None => {
                    missing = true;
                    break;
                }
                Some(bucket) => {
                    if narrowest.is_none_or(|cur| bucket.len() < cur.len()) {
                        narrowest = Some(bucket);
                    }
                }
            }
        }

        let n = if missing {
            0
        } else if let Some(bucket) = narrowest {
            let lo = bucket.partition_point(|&j| j < i);
            bucket[lo..]
                .iter()
                .filter(|&&j| by_length[j].contains(candidate))
                .count()
        } else {
            0
        };
        reach
            .entry(candidate.to_string())
            .and_modify(|v| *v = (*v).max(n))
            .or_insert(n);
    }

    reach
}

/// Filter `tags` (assumed pre-lowercased & sorted alphabetically) by `query`, returning sorted indices.
pub fn filter_and_sort_tags(
    tags: &[String],
    query: &str,
    sort_mode: TagSortMode,
    reach: &HashMap<String, usize>,
) -> Vec<usize> {
    let q = query.trim().to_ascii_lowercase();
    let mut indices: Vec<usize> = if q.is_empty() {
        (0..tags.len()).collect()
    } else {
        tags.iter()
            .enumerate()
            .filter_map(|(i, t)| t.contains(&q).then_some(i))
            .collect()
    };

    if sort_mode == TagSortMode::Reach {
        indices.sort_by(|&a, &b| {
            let ra = reach.get(&tags[a]).copied().unwrap_or(1);
            let rb = reach.get(&tags[b]).copied().unwrap_or(1);
            rb.cmp(&ra)
                .then_with(|| tags[a].len().cmp(&tags[b].len()))
                .then_with(|| tags[a].cmp(&tags[b]))
        });
    }
    indices
}

#[inline]
pub fn estimate_chip_width_with_font(tag: &str, reach: usize, font_size: f32) -> f32 {
    let scale = clamp_tag_font_size(font_size) / TAG_FONT_SIZE_DEFAULT;
    let char_count = tag.chars().count().max(1) as f32;
    let reach_chars = if reach > 1 {
        reach.to_string().len() as f32 + 2.0
    } else {
        0.0
    };
    ((char_count + reach_chars) * (7.2 * scale) + 20.0 * scale)
        .clamp(36.0 * scale, 420.0 * scale.max(1.0))
}

#[inline]
pub fn estimate_chip_width(tag: &str, reach: usize) -> f32 {
    estimate_chip_width_with_font(tag, reach, TAG_FONT_SIZE_DEFAULT)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TagChipPlacement {
    pub filtered_pos: usize,
    pub tag_index: usize,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TagRow {
    pub y: f32,
    pub start_item: usize,
    pub end_item: usize,
}

/// Row-packed virtualized layout for 20,000+ variable-width tag chips.
#[derive(Debug, Clone, Default)]
pub struct TagGridLayout {
    pub placements: Vec<TagChipPlacement>,
    pub rows: Vec<TagRow>,
    pub row_height: f32,
    pub total_height: f32,
    pub container_width: f32,
}

impl TagGridLayout {
    pub fn compute(
        widths: &[f32],
        tag_indices: &[usize],
        container_width: f32,
        row_height: f32,
        gap_x: f32,
        gap_y: f32,
        pad: f32,
    ) -> Self {
        let usable_w = (container_width - pad * 2.0).max(60.0);
        let mut placements = Vec::with_capacity(tag_indices.len());
        let mut rows = Vec::new();

        let mut x = pad;
        let mut y = pad;
        let mut row_start = 0usize;

        for (filtered_pos, (&w_raw, &tag_index)) in
            widths.iter().zip(tag_indices.iter()).enumerate()
        {
            let w = w_raw.min(usable_w).max(24.0);
            if filtered_pos > row_start && (x - pad + w) > usable_w {
                rows.push(TagRow {
                    y,
                    start_item: row_start,
                    end_item: filtered_pos,
                });
                row_start = filtered_pos;
                x = pad;
                y += row_height + gap_y;
            }
            placements.push(TagChipPlacement {
                filtered_pos,
                tag_index,
                x,
                y,
                width: w,
                height: row_height,
            });
            x += w + gap_x;
        }

        if row_start < placements.len() {
            rows.push(TagRow {
                y,
                start_item: row_start,
                end_item: placements.len(),
            });
            y += row_height;
        }

        let total_height = if placements.is_empty() {
            pad * 2.0
        } else {
            y + pad
        };

        Self {
            placements,
            rows,
            row_height,
            total_height,
            container_width,
        }
    }

    /// Binary search visible rows overlapping `[top, bottom]` (`O(log R)`).
    pub fn visible_row_range(&self, top: f32, bottom: f32) -> Range<usize> {
        if self.rows.is_empty() || bottom < top {
            return 0..0;
        }
        let lo = self.rows.partition_point(|r| r.y + self.row_height < top);
        let hi = self.rows.partition_point(|r| r.y <= bottom);
        lo..hi.max(lo)
    }

    pub fn visible_row_range_with_overscan(
        &self,
        scroll_top: f32,
        viewport_height: f32,
    ) -> Range<usize> {
        let overscan = (self.row_height + TAG_GAP_Y) * 2.0;
        self.visible_row_range(
            scroll_top - overscan,
            scroll_top + viewport_height + overscan,
        )
    }

    pub fn hit_test(&self, content_pos: Point<f32>) -> Option<&TagChipPlacement> {
        if self.rows.is_empty() {
            return None;
        }
        let row_idx = self
            .rows
            .partition_point(|r| r.y + self.row_height < content_pos.y);
        let row = self.rows.get(row_idx)?;
        if content_pos.y < row.y || content_pos.y > row.y + self.row_height {
            return None;
        }
        self.placements[row.start_item..row.end_item]
            .iter()
            .find(|p| content_pos.x >= p.x && content_pos.x <= p.x + p.width)
    }
}

pub struct TagPickerState {
    pub tags: Arc<Vec<String>>,
    pub reach: Arc<HashMap<String, usize>>,
    pub query: String,
    pub sort_mode: TagSortMode,
    pub filtered_indices: Vec<usize>,
    chip_widths: Vec<f32>,
    pub chip_font_size: f32,
    pub layout: TagGridLayout,
    layout_width: f32,
    layout_dirty: bool,
    pub scroll_handle: ScrollHandle,
    pub hovered_filtered_pos: Option<usize>,
    pub tri_states: HashMap<String, TagTriState>,
    pub upstream_claimed: HashSet<String>,
}

impl TagPickerState {
    pub fn new(tags: Vec<String>) -> Self {
        let reach = compute_reach(&tags);
        let filtered_indices = filter_and_sort_tags(&tags, "", TagSortMode::Reach, &reach);
        let chip_font_size = TAG_FONT_SIZE_DEFAULT;
        let chip_widths = Self::compute_widths(&tags, &filtered_indices, &reach, chip_font_size);
        Self {
            tags: Arc::new(tags),
            reach: Arc::new(reach),
            query: String::new(),
            sort_mode: TagSortMode::Reach,
            filtered_indices,
            chip_widths,
            chip_font_size,
            layout: TagGridLayout::default(),
            layout_width: -1.0,
            layout_dirty: true,
            scroll_handle: ScrollHandle::new(),
            hovered_filtered_pos: None,
            tri_states: HashMap::new(),
            upstream_claimed: HashSet::new(),
        }
    }

    fn compute_widths(
        tags: &[String],
        filtered_indices: &[usize],
        reach: &HashMap<String, usize>,
        font_size: f32,
    ) -> Vec<f32> {
        filtered_indices
            .iter()
            .map(|&idx| {
                let tag = &tags[idx];
                let r = reach.get(tag).copied().unwrap_or(1);
                estimate_chip_width_with_font(tag, r, font_size)
            })
            .collect()
    }

    pub fn set_font_size(&mut self, px_size: f32, cx: &mut Context<Self>) {
        let clamped = clamp_tag_font_size(px_size);
        if (self.chip_font_size - clamped).abs() > 0.01 {
            self.chip_font_size = clamped;
            self.chip_widths = Self::compute_widths(
                &self.tags,
                &self.filtered_indices,
                &self.reach,
                self.chip_font_size,
            );
            self.layout_dirty = true;
            cx.notify();
        }
    }

    pub fn set_tags(&mut self, tags: Vec<String>, cx: &mut Context<Self>) {
        let reach = compute_reach(&tags);
        self.tags = Arc::new(tags);
        self.reach = Arc::new(reach);
        self.recompute_filtered();
        cx.notify();
    }

    pub fn set_query(&mut self, query: impl Into<String>, cx: &mut Context<Self>) {
        let q = query.into();
        if self.query != q {
            self.query = q;
            self.recompute_filtered();
            self.scroll_handle.set_offset(point(px(0.0), px(0.0)));
            cx.notify();
        }
    }

    pub fn set_sort_mode(&mut self, mode: TagSortMode, cx: &mut Context<Self>) {
        if self.sort_mode != mode {
            self.sort_mode = mode;
            self.recompute_filtered();
            cx.notify();
        }
    }

    pub fn toggle_default_tri_state(&mut self, tag: &str, cx: &mut Context<Self>) -> TagTriState {
        let cur = self
            .tri_states
            .get(tag)
            .copied()
            .unwrap_or(TagTriState::Off);
        let next = cycle_tri_state(cur);
        if next == TagTriState::Off {
            self.tri_states.remove(tag);
        } else {
            self.tri_states.insert(tag.to_string(), next);
        }
        cx.notify();
        next
    }

    pub fn default_visual(&self, tag: &str) -> TagVisual {
        let state = self
            .tri_states
            .get(tag)
            .copied()
            .unwrap_or(TagTriState::Off);
        let dimmed = self.upstream_claimed.contains(tag) && state == TagTriState::Off;
        let tone = match state {
            TagTriState::Off => TagTone::None,
            TagTriState::Include => TagTone::Include,
            TagTriState::Exclude => TagTone::Exclude,
        };
        let hint = if dimmed {
            Some(SharedString::from("Claimed by upstream rule"))
        } else {
            None
        };
        TagVisual {
            tone,
            note: None,
            hint,
            dimmed,
        }
    }

    fn recompute_filtered(&mut self) {
        self.filtered_indices =
            filter_and_sort_tags(&self.tags, &self.query, self.sort_mode, &self.reach);
        self.chip_widths = Self::compute_widths(
            &self.tags,
            &self.filtered_indices,
            &self.reach,
            self.chip_font_size,
        );
        self.hovered_filtered_pos = None;
        self.layout_dirty = true;
    }

    pub fn ensure_layout(&mut self, width: f32) {
        let width = width.max(60.0);
        let row_h = row_height_for_font(self.chip_font_size);
        if self.layout_dirty
            || (self.layout_width - width).abs() > 0.5
            || (self.layout.row_height - row_h).abs() > 0.5
        {
            self.layout = TagGridLayout::compute(
                &self.chip_widths,
                &self.filtered_indices,
                width,
                row_h,
                TAG_GAP_X,
                TAG_GAP_Y,
                TAG_PAD,
            );
            self.layout_width = width;
            self.layout_dirty = false;
        }
    }
}

type VisualResolver = Rc<dyn Fn(&str, &TagPickerState) -> TagVisual>;
type TagToggleHandler = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// Row-packed virtualized tag cloud GPUI `Element`.
pub struct TagPickerGrid {
    state: Entity<TagPickerState>,
    interactivity: Interactivity,
    resolve: Option<VisualResolver>,
    on_toggle: Option<TagToggleHandler>,
}

pub struct TagPickerPrepaintState {
    hitbox: Option<Hitbox>,
    padded_bounds: Bounds<Pixels>,
    scroll_offset: Point<Pixels>,
    visible_rows: Range<usize>,
}

impl TagPickerGrid {
    pub fn new(id: impl Into<ElementId>, state: Entity<TagPickerState>, cx: &App) -> Self {
        let mut base_style = StyleRefinement::default();
        base_style.overflow.y = Some(Overflow::Scroll);
        base_style.size.width = Some(relative(1.0).into());
        base_style.size.height = Some(relative(1.0).into());

        let scroll_handle = state.read(cx).scroll_handle.clone();
        let mut interactivity = Interactivity::new();
        interactivity.element_id = Some(id.into());
        interactivity.base_style = Box::new(base_style);

        Self {
            state,
            interactivity,
            resolve: None,
            on_toggle: None,
        }
        .track_scroll(&scroll_handle)
    }

    pub fn resolve_visual(
        mut self,
        resolver: impl Fn(&str, &TagPickerState) -> TagVisual + 'static,
    ) -> Self {
        self.resolve = Some(Rc::new(resolver));
        self
    }

    pub fn on_toggle(mut self, handler: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.on_toggle = Some(Rc::new(handler));
        self
    }
}

impl Styled for TagPickerGrid {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl InteractiveElement for TagPickerGrid {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl StatefulInteractiveElement for TagPickerGrid {}

impl Element for TagPickerGrid {
    type RequestLayoutState = ();
    type PrepaintState = TagPickerPrepaintState;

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
        let width = f32::from(bounds.size.width).max(60.0);
        let viewport_h = f32::from(bounds.size.height).max(0.0);

        let total_h = self.state.update(cx, |s, _| {
            s.ensure_layout(width);
            s.layout.total_height
        });
        let content_size = size(bounds.size.width, px(total_h));

        {
            let state = self.state.clone();
            let on_toggle = self.on_toggle.clone();
            self.interactivity.on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, window, cx| {
                    if !bounds.contains(&event.position) {
                        return;
                    }
                    let scroll_offset = state.read(cx).scroll_handle.offset();
                    let rel = point(
                        f32::from(event.position.x - bounds.origin.x - scroll_offset.x),
                        f32::from(event.position.y - bounds.origin.y - scroll_offset.y),
                    );
                    let hit_tag = {
                        let s = state.read(cx);
                        s.layout
                            .hit_test(rel)
                            .and_then(|p| s.tags.get(p.tag_index).cloned())
                    };
                    if let Some(tag) = hit_tag {
                        if let Some(cb) = on_toggle.as_ref() {
                            cb(&tag, window, cx);
                        } else {
                            state.update(cx, |s, cx| {
                                s.toggle_default_tri_state(&tag, cx);
                            });
                        }
                        cx.stop_propagation();
                    }
                },
            );
        }

        {
            let state = self.state.clone();
            self.interactivity
                .on_mouse_move(move |event: &MouseMoveEvent, _window, cx| {
                    let next_hover = if bounds.contains(&event.position) {
                        let scroll_offset = state.read(cx).scroll_handle.offset();
                        let rel = point(
                            f32::from(event.position.x - bounds.origin.x - scroll_offset.x),
                            f32::from(event.position.y - bounds.origin.y - scroll_offset.y),
                        );
                        state.read(cx).layout.hit_test(rel).map(|p| p.filtered_pos)
                    } else {
                        None
                    };
                    if state.read(cx).hovered_filtered_pos != next_hover {
                        state.update(cx, |s, cx| {
                            s.hovered_filtered_pos = next_hover;
                            cx.notify();
                        });
                    }
                });
        }

        self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            content_size,
            window,
            cx,
            |_style, scroll_offset, hitbox, _window, cx| {
                let scroll_top = (-f32::from(scroll_offset.y)).max(0.0);
                let visible_rows = self
                    .state
                    .read(cx)
                    .layout
                    .visible_row_range_with_overscan(scroll_top, viewport_h);
                TagPickerPrepaintState {
                    hitbox,
                    padded_bounds: bounds,
                    scroll_offset,
                    visible_rows,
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
        let padded_bounds = prepaint.padded_bounds;
        let scroll_offset = prepaint.scroll_offset;
        let visible_rows = prepaint.visible_rows.clone();

        let state_paint = self.state.clone();
        let resolve = self.resolve.clone();
        let hitbox = prepaint.hitbox.clone();

        self.interactivity.paint(
            global_id,
            inspector_id,
            bounds,
            prepaint.hitbox.as_ref(),
            window,
            cx,
            |_style, window, cx| {
                let hovered_pos = state_paint.read(cx).hovered_filtered_pos;
                if let Some(hb) = hitbox.as_ref() {
                    if hovered_pos.is_some() {
                        window.set_cursor_style(CursorStyle::PointingHand, hb);
                    }
                }

                // Collect visible placements & visuals while borrowing state briefly.
                let (chip_font_size, chips): (
                    f32,
                    Vec<(TagChipPlacement, String, usize, TagVisual)>,
                ) = {
                    let s = state_paint.read(cx);
                    let mut out = Vec::new();
                    for r_idx in visible_rows {
                        let Some(row) = s.layout.rows.get(r_idx) else {
                            continue;
                        };
                        for p in &s.layout.placements[row.start_item..row.end_item] {
                            let tag = &s.tags[p.tag_index];
                            let reach = s.reach.get(tag).copied().unwrap_or(1);
                            let vis = if let Some(ref res) = resolve {
                                res(tag, s)
                            } else {
                                s.default_visual(tag)
                            };
                            out.push((*p, tag.clone(), reach, vis));
                        }
                    }
                    (s.chip_font_size, out)
                };

                let line_height = px((chip_font_size + 3.0).max(12.0));
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    for (p, tag, reach, vis) in chips {
                        let chip_bounds = Bounds::new(
                            point(
                                padded_bounds.origin.x + px(p.x) + scroll_offset.x,
                                padded_bounds.origin.y + px(p.y) + scroll_offset.y,
                            ),
                            size(px(p.width), px(p.height)),
                        );
                        let hovered = hovered_pos == Some(p.filtered_pos);
                        let alpha = if vis.dimmed { 0.40 } else { 1.0 };

                        let (mut bg, mut border, mut fg, border_style) = match vis.tone {
                            TagTone::None => (
                                Hsla::from(rgb(if hovered { 0x2a2a2a } else { 0x222222 })),
                                Hsla::from(rgba(0xffffff1a)),
                                Hsla::from(rgb(0xe5e5e5)),
                                BorderStyle::Solid,
                            ),
                            TagTone::Include => (
                                Hsla::from(rgb(0x142319)),
                                Hsla::from(rgb(0x4ade80)),
                                Hsla::from(rgb(0x86efac)),
                                BorderStyle::Solid,
                            ),
                            TagTone::Exclude => (
                                Hsla::from(rgb(0x2c1116)),
                                Hsla::from(rgb(0xf87171)),
                                Hsla::from(rgb(0xfca5a5)),
                                BorderStyle::Solid,
                            ),
                            TagTone::IncludeSoft => (
                                Hsla::from(rgb(0x142319)),
                                Hsla::from(rgb(0x4ade80)),
                                Hsla::from(rgb(0x86efac)),
                                BorderStyle::Dashed,
                            ),
                            TagTone::ExcludeSoft => (
                                Hsla::from(rgb(0x2c1116)),
                                Hsla::from(rgb(0xf87171)),
                                Hsla::from(rgb(0xfca5a5)),
                                BorderStyle::Dashed,
                            ),
                        };

                        bg.a *= alpha;
                        border.a *= alpha;
                        fg.a *= alpha;

                        window.paint_quad(quad(
                            chip_bounds,
                            Corners::all(px(5.0)),
                            bg,
                            Edges::all(px(1.0)),
                            border,
                            border_style,
                        ));

                        let label_raw = if reach > 1 {
                            format!("{tag} ({reach})")
                        } else {
                            tag
                        };
                        let clean: SharedString = label_raw.replace(['\r', '\n'], " ").into();
                        let run = TextRun {
                            len: clean.len(),
                            font: Font::default(),
                            color: fg,
                            ..Default::default()
                        };
                        let shaped = window.text_system().shape_line(
                            clean,
                            px(chip_font_size),
                            &[run],
                            None,
                        );
                        let text_origin = point(
                            chip_bounds.origin.x + px(8.0),
                            chip_bounds.origin.y + (chip_bounds.size.height - line_height) * 0.5,
                        );
                        let _ = shaped.paint(
                            text_origin,
                            line_height,
                            TextAlign::Left,
                            Some(chip_bounds.size.width - px(12.0)),
                            window,
                            cx,
                        );
                    }
                });
            },
        );
    }
}

/// Top toolbar for `TagPickerGrid` (`Reach` / `A–Z` toggle + `matched / total` readout).
pub fn render_tag_picker_toolbar(state: &Entity<TagPickerState>, cx: &App) -> gpui_kit::Div {
    let (sort_mode, matched, total) = {
        let s = state.read(cx);
        (s.sort_mode, s.filtered_indices.len(), s.tags.len())
    };
    let st_reach = state.clone();
    let st_alpha = state.clone();

    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .px_2()
        .py_1()
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    Button::new("tag-sort-reach")
                        .xsmall()
                        .with_variant(if sort_mode == TagSortMode::Reach {
                            gpui_kit::component::button::ButtonVariant::Primary
                        } else {
                            gpui_kit::component::button::ButtonVariant::Ghost
                        })
                        .label("Reach")
                        .on_click(move |_, _, cx| {
                            st_reach.update(cx, |s, cx| s.set_sort_mode(TagSortMode::Reach, cx));
                        }),
                )
                .child(
                    Button::new("tag-sort-alpha")
                        .xsmall()
                        .with_variant(if sort_mode == TagSortMode::Alpha {
                            gpui_kit::component::button::ButtonVariant::Primary
                        } else {
                            gpui_kit::component::button::ButtonVariant::Ghost
                        })
                        .label("A–Z")
                        .on_click(move |_, _, cx| {
                            st_alpha.update(cx, |s, cx| s.set_sort_mode(TagSortMode::Alpha, cx));
                        }),
                ),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(0xa3a3a3))
                .child(format!("{matched} / {total}")),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{
        AppContext as _, IntoElement, Modifiers, Render, TestAppContext, VisualTestContext,
    };

    fn naive_reach(tags: &[String]) -> HashMap<String, usize> {
        let mut out = HashMap::new();
        for cand in tags {
            let count = tags.iter().filter(|t| t.contains(cand.as_str())).count();
            out.insert(cand.clone(), count);
        }
        out
    }

    #[test]
    fn compute_reach_matches_naive_and_handles_20k_tags() {
        let mut sample = vec![
            "a".to_string(),
            "hair".to_string(),
            "long hair".to_string(),
            "blue hair".to_string(),
            "very long hair".to_string(),
            "blue_eyes".to_string(),
        ];
        sample.sort();
        let fast = compute_reach(&sample);
        let naive = naive_reach(&sample);
        assert_eq!(fast, naive);
        assert_eq!(fast.get("hair").copied(), Some(4));

        // 20,000+ synthetic unique tags layout & binary-search visible_row_range parity
        let mut tags_20k: Vec<String> = (0..20_500)
            .map(|i| format!("tag_{:05}_{}", i, if i % 5 == 0 { "hair" } else { "style" }))
            .collect();
        tags_20k.sort();

        let reach_20k = compute_reach(&tags_20k);
        assert_eq!(reach_20k.len(), 20_500);

        let filtered = filter_and_sort_tags(&tags_20k, "hair", TagSortMode::Reach, &reach_20k);
        assert_eq!(filtered.len(), 4_100);

        let widths: Vec<f32> = tags_20k
            .iter()
            .map(|t| estimate_chip_width(t, reach_20k[t]))
            .collect();
        let all_idx: Vec<usize> = (0..tags_20k.len()).collect();
        let layout = TagGridLayout::compute(
            &widths,
            &all_idx,
            900.0,
            TAG_ROW_HEIGHT,
            TAG_GAP_X,
            TAG_GAP_Y,
            TAG_PAD,
        );
        assert_eq!(layout.placements.len(), 20_500);

        // Compare binary-search visible_row_range with naive scan across multiple scroll windows
        for top in [0.0f32, 350.0, 4200.0, layout.total_height - 200.0] {
            let bottom = top + 500.0;
            let fast_rows = layout.visible_row_range(top, bottom);
            let naive_rows: Vec<usize> = layout
                .rows
                .iter()
                .enumerate()
                .filter_map(|(idx, r)| {
                    (r.y + layout.row_height >= top && r.y <= bottom).then_some(idx)
                })
                .collect();
            let fast_vec: Vec<usize> = fast_rows.collect();
            assert_eq!(fast_vec, naive_rows, "row range mismatch at top={top}");
        }
    }

    #[gpui_kit::test]
    fn tag_picker_grid_tri_state_cycle_dimming_and_click(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let mut tags = vec![
            "blue_eyes".to_string(),
            "hair".to_string(),
            "long_hair".to_string(),
        ];
        tags.sort();
        let state = cx.update(|cx| {
            cx.new(|_| {
                let mut s = TagPickerState::new(tags);
                s.upstream_claimed.insert("long_hair".to_string());
                s
            })
        });

        state.read_with(cx, |s, _| {
            assert!(s.default_visual("long_hair").dimmed);
            assert!(!s.default_visual("blue_eyes").dimmed);
        });

        struct TagTestView {
            state: Entity<TagPickerState>,
        }
        impl Render for TagTestView {
            fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .child(TagPickerGrid::new("test-tag-grid", self.state.clone(), cx))
            }
        }

        let wh = cx.open_window(size(px(600.), px(400.)), {
            let state = state.clone();
            move |_, _| TagTestView { state }
        });
        let mut vcx = VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();

        // Click first chip placement to cycle Off -> Include -> Exclude -> Off
        let (first_pos, first_tag) = state.read_with(&vcx, |s, _| {
            let p = s.layout.placements[0];
            (
                point(px(p.x + p.width * 0.5), px(p.y + p.height * 0.5)),
                s.tags[p.tag_index].clone(),
            )
        });

        vcx.simulate_mouse_down(first_pos, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(first_pos, MouseButton::Left, Modifiers::none());
        assert_eq!(
            state.read_with(&vcx, |s, _| s.tri_states.get(&first_tag).copied()),
            Some(TagTriState::Include)
        );

        vcx.simulate_mouse_down(first_pos, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(first_pos, MouseButton::Left, Modifiers::none());
        assert_eq!(
            state.read_with(&vcx, |s, _| s.tri_states.get(&first_tag).copied()),
            Some(TagTriState::Exclude)
        );

        vcx.simulate_mouse_down(first_pos, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(first_pos, MouseButton::Left, Modifiers::none());
        assert_eq!(
            state.read_with(&vcx, |s, _| s.tri_states.get(&first_tag).copied()),
            None
        );
    }

    #[test]
    fn compute_reach_preserves_max_count_with_duplicate_tags() {
        let dup_inputs = vec!["foo".to_string(), "foo".to_string(), "foobar".to_string()];
        let reach = compute_reach(&dup_inputs);
        assert_eq!(reach.get("foo").copied(), Some(3));
        assert_eq!(reach.get("foobar").copied(), Some(1));

        let short_dup_inputs = vec!["a".to_string(), "a".to_string(), "ab".to_string()];
        let short_reach = compute_reach(&short_dup_inputs);
        assert_eq!(short_reach.get("a").copied(), Some(3));
        assert_eq!(short_reach.get("ab").copied(), Some(1));
    }

    #[gpui_kit::test]
    fn gpui_test_tag_picker_font_size_resizes_layout(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let mut tags: Vec<String> = (0..40)
            .map(|i| format!("sample_tag_{i:02}_detail"))
            .collect();
        tags.sort();
        let state = cx.update(|cx| cx.new(|_| TagPickerState::new(tags)));

        struct FontTestView {
            state: Entity<TagPickerState>,
        }
        impl Render for FontTestView {
            fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(TagPickerGrid::new(
                    "test-tag-font-grid",
                    self.state.clone(),
                    cx,
                ))
            }
        }

        let wh = cx.open_window(size(px(420.), px(320.)), {
            let state = state.clone();
            move |_, _| FontTestView { state }
        });
        let mut vcx = VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();

        let (base_font, base_row_h, base_total_h, base_first_w) = state.read_with(&vcx, |s, _| {
            (
                s.chip_font_size,
                s.layout.row_height,
                s.layout.total_height,
                s.layout.placements[0].width,
            )
        });
        assert_eq!(base_font, 11.0);
        assert_eq!(base_row_h, TAG_ROW_HEIGHT);

        // Verify clamping at min (8.0) and max (18.0)
        state.update(&mut vcx, |s, cx| s.set_font_size(2.0, cx));
        assert_eq!(state.read_with(&vcx, |s, _| s.chip_font_size), 8.0);
        state.update(&mut vcx, |s, cx| s.set_font_size(32.0, cx));
        assert_eq!(state.read_with(&vcx, |s, _| s.chip_font_size), 18.0);

        // Set to 16.0 and re-render to verify layout expands & hit-testing works
        state.update(&mut vcx, |s, cx| s.set_font_size(16.0, cx));
        vcx.run_until_parked();

        let (new_font, new_row_h, new_total_h, new_first_w, hit_ok) =
            state.read_with(&vcx, |s, _| {
                let p = s.layout.placements[0];
                let hit = s
                    .layout
                    .hit_test(point(p.x + p.width * 0.5, p.y + p.height * 0.5))
                    .is_some_and(|h| h.tag_index == p.tag_index);
                (
                    s.chip_font_size,
                    s.layout.row_height,
                    s.layout.total_height,
                    p.width,
                    hit,
                )
            });
        assert_eq!(new_font, 16.0);
        assert!(
            new_row_h > base_row_h,
            "row height should grow: {new_row_h} vs {base_row_h}"
        );
        assert!(
            new_total_h > base_total_h,
            "total height should grow: {new_total_h} vs {base_total_h}"
        );
        assert!(
            new_first_w > base_first_w,
            "chip width should grow: {new_first_w} vs {base_first_w}"
        );
        assert!(hit_ok, "hit_test should still locate resized chip");
    }
}
