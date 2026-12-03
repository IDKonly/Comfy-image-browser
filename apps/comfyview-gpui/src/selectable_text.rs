//! PoC Item 2: Reusable `SelectableText` element (hit-testing, drag highlight, OS clipboard).

use crate::PocItemStatus;
use gpui_kit::{
    actions, div, fill, point, px, rgba, size, App, AppContext, AsyncWindowContext, Bounds,
    ClipboardItem, Context, CursorStyle, DispatchPhase, Element, ElementId, FocusHandle, Focusable,
    Font, Global, GlobalElementId, Hitbox, Hsla, InspectorElementId, InteractiveElement,
    Interactivity, IntoElement, KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Render, SharedString, Size, StyleRefinement, Styled, TextAlign,
    TextRun, Window, WrappedLine,
};
use smallvec::SmallVec;
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

actions!(selectable_text, [Copy, SelectAll]);

pub const KEY_CONTEXT: &str = "SelectableText";
const NEWLINE_HIGHLIGHT_WIDTH: Pixels = px(6.0);
const CLIPBOARD_MAX_RETRIES: usize = 12;
const CLIPBOARD_RETRY_DELAYS_MS: [u64; CLIPBOARD_MAX_RETRIES] =
    [5, 10, 15, 20, 25, 35, 50, 60, 70, 80, 80, 80];

struct KeyBindingsInstalled;
impl Global for KeyBindingsInstalled {}

/// Registers default keybindings (`ctrl-c`, `ctrl-a`) for `SelectableText` once per `App`.
pub fn ensure_key_bindings(cx: &mut App) {
    if cx.has_global::<KeyBindingsInstalled>() {
        return;
    }
    cx.set_global(KeyBindingsInstalled);
    cx.bind_keys([
        KeyBinding::new("ctrl-c", Copy, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-a", SelectAll, Some(KEY_CONTEXT)),
    ]);
}

/// Visual styling options for [`SelectableTextElement`] and [`SelectableText`].
#[derive(Clone, Debug)]
pub struct SelectableTextStyle {
    pub font: Font,
    pub font_size: Pixels,
    pub line_height: Pixels,
    pub text_color: Hsla,
    pub selection_color: Hsla,
    pub soft_wrap: bool,
}

impl Default for SelectableTextStyle {
    fn default() -> Self {
        Self {
            font: Font::default(),
            font_size: px(14.0),
            line_height: px(20.0),
            text_color: rgba(0xe5e7ebff).into(),
            selection_color: rgba(0x3b82f666).into(),
            soft_wrap: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectionMode {
    Char,
    Word,
    Line,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SelectionEndpoints {
    anchor: usize,
    head: usize,
    /// Original word/line range when drag started from double/triple click.
    anchor_range_start: usize,
    anchor_range_end: usize,
}

impl SelectionEndpoints {
    fn collapsed(offset: usize) -> Self {
        Self {
            anchor: offset,
            head: offset,
            anchor_range_start: offset,
            anchor_range_end: offset,
        }
    }

    fn normalized(self) -> Range<usize> {
        if self.anchor <= self.head {
            self.anchor..self.head
        } else {
            self.head..self.anchor
        }
    }
}

struct ParagraphGeometry {
    line: WrappedLine,
    byte_start: usize,
    byte_end: usize,
    y_offset: Pixels,
    height: Pixels,
    row_ranges: SmallVec<[Range<usize>; 1]>,
}

struct ShapedTextLayout {
    text: SharedString,
    font: Font,
    font_size: Pixels,
    line_height: Pixels,
    text_color: Hsla,
    wrap_width: Option<Pixels>,
    bounds: Bounds<Pixels>,
    measured_size: Size<Pixels>,
    paragraphs: Vec<ParagraphGeometry>,
}

impl ShapedTextLayout {
    fn shape(
        text: SharedString,
        style: &SelectableTextStyle,
        wrap_width: Option<Pixels>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
    ) -> Self {
        let wrap_width = if style.soft_wrap { wrap_width } else { None };
        let run = TextRun {
            len: text.len(),
            font: style.font.clone(),
            color: style.text_color,
            ..Default::default()
        };
        let lines = window
            .text_system()
            .shape_text(text.clone(), style.font_size, &[run], wrap_width, None)
            .unwrap_or_default();

        let mut paragraphs = Vec::with_capacity(lines.len());
        let mut byte_cursor = 0usize;
        let mut y_cursor = px(0.0);
        let mut max_width = px(0.0);

        for line in lines {
            let line_len = line.len();
            let byte_start = byte_cursor;
            let byte_end = (byte_start + line_len).min(text.len());
            let line_size = line.size(style.line_height);
            max_width = max_width.max(line_size.width);

            let mut row_ranges: SmallVec<[Range<usize>; 1]> = SmallVec::new();
            let mut row_start = 0usize;
            for boundary in line.wrap_boundaries() {
                let wrap_byte = line
                    .unwrapped_layout
                    .runs
                    .get(boundary.run_ix)
                    .and_then(|run| run.glyphs.get(boundary.glyph_ix))
                    .map(|glyph| glyph.index.min(line_len))
                    .unwrap_or(row_start);
                let wrap_byte = wrap_byte.max(row_start);
                row_ranges.push(row_start..wrap_byte);
                row_start = wrap_byte;
            }
            row_ranges.push(row_start..line_len);

            paragraphs.push(ParagraphGeometry {
                line,
                byte_start,
                byte_end,
                y_offset: y_cursor,
                height: line_size.height,
                row_ranges,
            });

            y_cursor += line_size.height;
            let remaining = &text[byte_end..];
            let sep_len = if remaining.starts_with("\r\n") {
                2
            } else if remaining.starts_with('\n') || remaining.starts_with('\r') {
                1
            } else {
                0
            };
            byte_cursor = (byte_end + sep_len).min(text.len());
        }

        let measured_size = size(max_width.ceil(), y_cursor.max(style.line_height));

        Self {
            text,
            font: style.font.clone(),
            font_size: style.font_size,
            line_height: style.line_height,
            text_color: style.text_color,
            wrap_width,
            bounds,
            measured_size,
            paragraphs,
        }
    }

    fn matches_style(
        &self,
        text: &SharedString,
        style: &SelectableTextStyle,
        wrap_width: Option<Pixels>,
    ) -> bool {
        let effective_wrap = if style.soft_wrap { wrap_width } else { None };
        self.text == *text
            && self.font == style.font
            && self.font_size == style.font_size
            && self.line_height == style.line_height
            && self.text_color == style.text_color
            && self.wrap_width == effective_wrap
    }

    fn hit_test_point(&self, point_in_window: Point<Pixels>) -> usize {
        if self.paragraphs.is_empty() || self.text.is_empty() {
            return 0;
        }
        if point_in_window.y < self.bounds.top() {
            return 0;
        }

        let rel_point = point_in_window - self.bounds.origin;
        for para in &self.paragraphs {
            let para_bottom = para.y_offset + para.height;
            if rel_point.y < para_bottom {
                let max_y = (para.height - px(0.001)).max(px(0.0));
                let local_pos = point(
                    rel_point.x,
                    (rel_point.y - para.y_offset).clamp(px(0.0), max_y),
                );
                let local_ix = match para
                    .line
                    .closest_index_for_position(local_pos, self.line_height)
                {
                    Ok(ix) | Err(ix) => ix,
                }
                .min(para.line.len());
                let mut byte_idx = clamp_to_char_boundary(&self.text, para.byte_start + local_ix);
                if byte_idx > para.byte_start
                    && self.text.as_bytes().get(byte_idx - 1) == Some(&b'\r')
                    && self.text.as_bytes().get(byte_idx) == Some(&b'\n')
                {
                    byte_idx -= 1;
                }
                return byte_idx;
            }
        }

        self.text.len()
    }

    fn position_for_index(&self, byte_index: usize) -> Option<Point<Pixels>> {
        let idx = clamp_to_char_boundary(&self.text, byte_index);
        for para in &self.paragraphs {
            if idx <= para.byte_end {
                let local_ix = idx.saturating_sub(para.byte_start).min(para.line.len());
                let pos = para.line.position_for_index(local_ix, self.line_height)?;
                return Some(self.bounds.origin + point(pos.x, para.y_offset + pos.y));
            }
        }
        None
    }

    fn selection_rects(&self, range: Range<usize>) -> Vec<Bounds<Pixels>> {
        let sel_start = clamp_to_char_boundary(&self.text, range.start);
        let sel_end = clamp_to_char_boundary(&self.text, range.end);
        if sel_start >= sel_end || self.paragraphs.is_empty() {
            return Vec::new();
        }

        let mut rects = Vec::new();

        for para in &self.paragraphs {
            if sel_end <= para.byte_start && para.byte_start > 0 {
                // Only skip if selection ended strictly before this paragraph (or at previous newline)
                continue;
            }
            if sel_end == 0 {
                continue;
            }
            if sel_start > para.byte_end {
                continue;
            }
            if sel_end <= para.byte_start {
                continue;
            }

            let para_len = para.line.len();
            let local_start = sel_start.saturating_sub(para.byte_start).min(para_len);
            let local_end = sel_end.saturating_sub(para.byte_start).min(para_len);
            let includes_trailing_newline = sel_end > para.byte_end;
            let row_count = para.row_ranges.len();

            for (row_ix, row_range) in para.row_ranges.iter().enumerate() {
                let row_y =
                    self.bounds.origin.y + para.y_offset + (row_ix as f32) * self.line_height;
                let row_start_x = para.line.unwrapped_layout.x_for_index(row_range.start);
                let row_end_x = para.line.unwrapped_layout.x_for_index(row_range.end) - row_start_x;
                let is_last_row = row_ix + 1 == row_count;

                let overlaps_row = local_start < local_end
                    && local_start < row_range.end
                    && local_end > row_range.start;

                if overlaps_row {
                    let seg_start = local_start.max(row_range.start);
                    let seg_end = local_end.min(row_range.end);
                    let x1 = para.line.unwrapped_layout.x_for_index(seg_start) - row_start_x;
                    let mut x2 = para.line.unwrapped_layout.x_for_index(seg_end) - row_start_x;
                    if is_last_row && includes_trailing_newline && seg_end == row_range.end {
                        x2 += NEWLINE_HIGHLIGHT_WIDTH;
                    }
                    let width = (x2 - x1).max(px(0.0));
                    if width > px(0.0) {
                        rects.push(Bounds::new(
                            point(self.bounds.origin.x + x1, row_y),
                            size(width, self.line_height),
                        ));
                    }
                } else if is_last_row && includes_trailing_newline {
                    // Selection spans an empty line or starts right at the trailing '\n'
                    let x1 = if para_len == 0 { px(0.0) } else { row_end_x };
                    rects.push(Bounds::new(
                        point(self.bounds.origin.x + x1, row_y),
                        size(NEWLINE_HIGHLIGHT_WIDTH, self.line_height),
                    ));
                }
            }
        }

        rects
    }

    fn total_visual_rows(&self) -> usize {
        self.paragraphs.iter().map(|p| p.row_ranges.len()).sum()
    }
}

/// Persistent entity state for a [`SelectableTextElement`] / [`SelectableText`] widget.
pub struct SelectableTextState {
    text: SharedString,
    selection: Option<SelectionEndpoints>,
    selection_mode: SelectionMode,
    dragging: bool,
    focus_handle: FocusHandle,
    style: SelectableTextStyle,
    layout: Rc<RefCell<Option<ShapedTextLayout>>>,
}

impl SelectableTextState {
    pub fn new(text: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        ensure_key_bindings(cx);
        Self {
            text: text.into(),
            selection: None,
            selection_mode: SelectionMode::Char,
            dragging: false,
            focus_handle: cx.focus_handle(),
            style: SelectableTextStyle::default(),
            layout: Rc::new(RefCell::new(None)),
        }
    }

    pub fn with_style(mut self, style: SelectableTextStyle) -> Self {
        self.style = style;
        self
    }

    pub fn style(&self) -> &SelectableTextStyle {
        &self.style
    }

    pub fn set_style(&mut self, style: SelectableTextStyle, cx: &mut Context<Self>) {
        self.style = style;
        *self.layout.borrow_mut() = None;
        cx.notify();
    }

    pub fn text(&self) -> &SharedString {
        &self.text
    }

    pub fn set_text(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.text = text.into();
        self.selection = None;
        self.dragging = false;
        *self.layout.borrow_mut() = None;
        cx.notify();
    }

    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    pub fn has_selection(&self) -> bool {
        self.selection_range().is_some_and(|r| r.start < r.end)
    }

    /// Returns the normalized UTF-8 byte range (`start..end`, where `start <= end`), if any.
    pub fn selection_range(&self) -> Option<Range<usize>> {
        self.selection.map(SelectionEndpoints::normalized)
    }

    /// Returns `(anchor, head)` byte offsets preserving drag direction.
    pub fn raw_selection(&self) -> Option<(usize, usize)> {
        self.selection.map(|s| (s.anchor, s.head))
    }

    /// Returns the currently selected non-empty UTF-8 slice, or `None` if empty/unselected.
    pub fn selected_text(&self) -> Option<String> {
        let range = self.selection_range()?;
        if range.start >= range.end {
            return None;
        }
        let start = clamp_to_char_boundary(&self.text, range.start);
        let end = clamp_to_char_boundary(&self.text, range.end);
        if start < end {
            Some(self.text[start..end].to_string())
        } else {
            None
        }
    }

    /// Programmatically sets the selected UTF-8 byte range (clamped to valid char boundaries).
    pub fn select_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let start = clamp_to_char_boundary(&self.text, range.start);
        let end = clamp_to_char_boundary(&self.text, range.end);
        self.selection = Some(SelectionEndpoints {
            anchor: start,
            head: end,
            anchor_range_start: start,
            anchor_range_end: end,
        });
        self.selection_mode = SelectionMode::Char;
        self.dragging = false;
        cx.notify();
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        let len = self.text.len();
        self.selection = Some(SelectionEndpoints {
            anchor: 0,
            head: len,
            anchor_range_start: 0,
            anchor_range_end: len,
        });
        self.selection_mode = SelectionMode::Char;
        self.dragging = false;
        cx.notify();
    }

    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selection = None;
        self.dragging = false;
        cx.notify();
    }

    /// Hit-tests a window-space pixel coordinate to the closest UTF-8 byte offset.
    pub fn hit_test_point(&self, point_in_window: Point<Pixels>) -> Option<usize> {
        self.layout
            .borrow()
            .as_ref()
            .map(|layout| layout.hit_test_point(point_in_window))
    }

    /// Returns the window-space highlight rectangles for the active selection.
    pub fn selection_rects(&self) -> Vec<Bounds<Pixels>> {
        let Some(range) = self.selection_range() else {
            return Vec::new();
        };
        let layout = self.layout.borrow();
        let Some(layout) = layout.as_ref() else {
            return Vec::new();
        };
        layout.selection_rects(range)
    }

    /// Returns the window-space origin of the character at `byte_index`, if laid out.
    pub fn position_for_index(&self, byte_index: usize) -> Option<Point<Pixels>> {
        self.layout
            .borrow()
            .as_ref()
            .and_then(|layout| layout.position_for_index(byte_index))
    }

    pub fn line_count(&self) -> usize {
        self.layout
            .borrow()
            .as_ref()
            .map_or(0, |layout| layout.paragraphs.len())
    }

    pub fn visual_row_count(&self) -> usize {
        self.layout
            .borrow()
            .as_ref()
            .map_or(0, ShapedTextLayout::total_visual_rows)
    }

    /// Shapes the text into `bounds` using `window.text_system().shape_text(...)` and caches it.
    pub fn shape_for_bounds(
        &self,
        bounds: Bounds<Pixels>,
        wrap_width: Option<Pixels>,
        window: &mut Window,
    ) {
        let shaped =
            ShapedTextLayout::shape(self.text.clone(), &self.style, wrap_width, bounds, window);
        *self.layout.borrow_mut() = Some(shaped);
    }

    /// Copies the selected slice (if non-empty) from a `SelectableTextState` entity to the clipboard.
    ///
    /// On Windows, `OpenClipboard(None)` inside `gpui-pre-windows` can transiently fail when
    /// system clipboard listeners (`WM_CLIPBOARDUPDATE` / `cbdhsvc`) hold the lock. This verifies
    /// read-back and retries with a short bounded backoff before reporting failure.
    pub fn copy_to_clipboard(state: &gpui_kit::Entity<Self>, cx: &mut App) -> bool {
        let Some(selected) = state.read(cx).selected_text() else {
            return false;
        };
        write_clipboard_with_retry(&selected, cx)
    }

    pub fn begin_selection_at(
        &mut self,
        point_in_window: Point<Pixels>,
        click_count: usize,
        extend_shift: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(offset) = self.hit_test_point(point_in_window) else {
            return;
        };

        if extend_shift {
            let anchor = self.selection.map_or(0, |s| s.anchor);
            self.selection = Some(SelectionEndpoints {
                anchor,
                head: offset,
                anchor_range_start: anchor,
                anchor_range_end: anchor,
            });
            self.selection_mode = SelectionMode::Char;
            self.dragging = true;
            cx.notify();
            return;
        }

        match click_count {
            0 | 1 => {
                self.selection = Some(SelectionEndpoints::collapsed(offset));
                self.selection_mode = SelectionMode::Char;
                self.dragging = true;
            }
            2 => {
                let word = word_range_at(&self.text, offset);
                self.selection = Some(SelectionEndpoints {
                    anchor: word.start,
                    head: word.end,
                    anchor_range_start: word.start,
                    anchor_range_end: word.end,
                });
                self.selection_mode = SelectionMode::Word;
                self.dragging = true;
            }
            _ => {
                let line = line_range_at(&self.text, offset);
                self.selection = Some(SelectionEndpoints {
                    anchor: line.start,
                    head: line.end,
                    anchor_range_start: line.start,
                    anchor_range_end: line.end,
                });
                self.selection_mode = SelectionMode::Line;
                self.dragging = true;
            }
        }
        cx.notify();
    }

    pub fn update_selection_at(&mut self, point_in_window: Point<Pixels>, cx: &mut Context<Self>) {
        if !self.dragging {
            return;
        }
        let Some(offset) = self.hit_test_point(point_in_window) else {
            return;
        };
        let Some(mut sel) = self.selection else {
            self.selection = Some(SelectionEndpoints::collapsed(offset));
            cx.notify();
            return;
        };

        match self.selection_mode {
            SelectionMode::Char => {
                if sel.head != offset {
                    sel.head = offset;
                    self.selection = Some(sel);
                    cx.notify();
                }
            }
            SelectionMode::Word => {
                let word = word_range_at(&self.text, offset);
                if word.start < sel.anchor_range_start {
                    sel.anchor = sel.anchor_range_end;
                    sel.head = word.start;
                } else if word.end > sel.anchor_range_end {
                    sel.anchor = sel.anchor_range_start;
                    sel.head = word.end;
                } else {
                    sel.anchor = sel.anchor_range_start;
                    sel.head = sel.anchor_range_end;
                }
                self.selection = Some(sel);
                cx.notify();
            }
            SelectionMode::Line => {
                let line = line_range_at(&self.text, offset);
                if line.start < sel.anchor_range_start {
                    sel.anchor = sel.anchor_range_end;
                    sel.head = line.start;
                } else if line.end > sel.anchor_range_end {
                    sel.anchor = sel.anchor_range_start;
                    sel.head = line.end;
                } else {
                    sel.anchor = sel.anchor_range_start;
                    sel.head = sel.anchor_range_end;
                }
                self.selection = Some(sel);
                cx.notify();
            }
        }
    }

    pub fn end_selection(&mut self, cx: &mut Context<Self>) {
        if self.dragging {
            self.dragging = false;
            cx.notify();
        }
    }
}

impl Focusable for SelectableTextState {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Reusable GPUI [`Element`] rendering selectable, wrapped, multi-line UTF-8 text.
pub struct SelectableTextElement {
    state: gpui_kit::Entity<SelectableTextState>,
    interactivity: Interactivity,
    configured: bool,
}

impl SelectableTextElement {
    pub fn new(state: gpui_kit::Entity<SelectableTextState>) -> Self {
        let mut interactivity = Interactivity::new();
        interactivity.element_id = Some(ElementId::NamedInteger(
            "selectable-text".into(),
            state.entity_id().as_u64(),
        ));
        Self {
            state,
            interactivity,
            configured: false,
        }
    }
}

impl Styled for SelectableTextElement {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl InteractiveElement for SelectableTextElement {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl Element for SelectableTextElement {
    type RequestLayoutState = ();
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        self.interactivity.element_id.clone()
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        self.interactivity.source_location()
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        ensure_key_bindings(cx);
        let (text, text_style, focus_handle, layout_rc) = {
            let state = self.state.read(cx);
            (
                state.text.clone(),
                state.style.clone(),
                state.focus_handle.clone(),
                state.layout.clone(),
            )
        };

        if !self.configured {
            let mut wrapped = div();
            *wrapped.interactivity() = std::mem::take(&mut self.interactivity);
            wrapped = wrapped.track_focus(&focus_handle).key_context(KEY_CONTEXT);
            if wrapped.style().mouse_cursor.is_none() {
                wrapped = wrapped.cursor(CursorStyle::IBeam);
            }
            self.interactivity = std::mem::take(wrapped.interactivity());
            self.configured = true;
        }

        let layout_id = self.interactivity.request_layout(
            global_id,
            inspector_id,
            window,
            cx,
            move |style, window, _cx| {
                let text = text.clone();
                let text_style = text_style.clone();
                let layout_rc = layout_rc.clone();
                window.request_measured_layout(
                    style,
                    move |known_dimensions, available_space, window, _cx| {
                        let wrap_width = if text_style.soft_wrap {
                            known_dimensions.width.or(match available_space.width {
                                gpui_kit::AvailableSpace::Definite(w) => Some(w.max(px(1.0))),
                                _ => None,
                            })
                        } else {
                            None
                        };

                        if let Some(existing) = layout_rc.borrow().as_ref() {
                            if existing.matches_style(&text, &text_style, wrap_width) {
                                return existing.measured_size;
                            }
                        }

                        let shaped = ShapedTextLayout::shape(
                            text.clone(),
                            &text_style,
                            wrap_width,
                            Bounds::default(),
                            window,
                        );
                        let measured = shaped.measured_size;
                        *layout_rc.borrow_mut() = Some(shaped);
                        measured
                    },
                )
            },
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
        let (text, text_style, layout_rc) = {
            let state = self.state.read(cx);
            (
                state.text.clone(),
                state.style.clone(),
                state.layout.clone(),
            )
        };

        let content_size = layout_rc
            .borrow()
            .as_ref()
            .map_or(bounds.size, |l| l.measured_size);

        self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            content_size,
            window,
            cx,
            |style, _scroll_offset, hitbox, window, _cx| {
                let rem_size = window.rem_size();
                let padding = style
                    .padding
                    .to_pixels(bounds.size.into(), rem_size)
                    .map(|edge| window.pixel_snap(*edge));
                let content_bounds = Bounds::new(
                    point(
                        bounds.origin.x + padding.left,
                        bounds.origin.y + padding.top,
                    ),
                    size(
                        (bounds.size.width - padding.left - padding.right).max(px(1.0)),
                        (bounds.size.height - padding.top - padding.bottom).max(px(1.0)),
                    ),
                );

                let wrap_width = if text_style.soft_wrap {
                    Some(content_bounds.size.width)
                } else {
                    None
                };

                let mut layout_guard = layout_rc.borrow_mut();
                let needs_reshape = layout_guard
                    .as_ref()
                    .is_none_or(|l| !l.matches_style(&text, &text_style, wrap_width));
                if needs_reshape {
                    *layout_guard = Some(ShapedTextLayout::shape(
                        text,
                        &text_style,
                        wrap_width,
                        content_bounds,
                        window,
                    ));
                } else if let Some(l) = layout_guard.as_mut() {
                    l.bounds = content_bounds;
                }

                hitbox
            },
        )
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let state = self.state.clone();

        let (focus_handle, selection_color, selection_range, layout_rc) = {
            let s = state.read(cx);
            (
                s.focus_handle.clone(),
                s.style.selection_color,
                s.selection_range(),
                s.layout.clone(),
            )
        };

        // Wire mouse down on hitbox, plus Copy / SelectAll actions.
        {
            let state_down = state.clone();
            let focus_down = focus_handle.clone();
            self.interactivity.on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, window, cx| {
                    window.focus(&focus_down, cx);
                    state_down.update(cx, |s, cx| {
                        s.begin_selection_at(
                            event.position,
                            event.click_count,
                            event.modifiers.shift,
                            cx,
                        );
                    });
                    window.refresh();
                },
            );

            let state_copy = state.clone();
            self.interactivity.on_action::<Copy>(move |_, _window, cx| {
                SelectableTextState::copy_to_clipboard(&state_copy, cx);
            });

            let state_all = state.clone();
            self.interactivity
                .on_action::<SelectAll>(move |_, window, cx| {
                    state_all.update(cx, |s, cx| s.select_all(cx));
                    window.refresh();
                });
        }

        let hitbox_ref = hitbox.as_ref();
        self.interactivity.paint(
            global_id,
            inspector_id,
            bounds,
            hitbox_ref,
            window,
            cx,
            |_style, window, cx| {
                // Window-level mouse move & up listeners allow drag selection to continue
                // smoothly even if the pointer leaves element bounds, and end cleanly outside.
                let state_move = state.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture
                        && event.pressed_button != Some(MouseButton::Left)
                    {
                        if state_move.read(cx).is_dragging() {
                            state_move.update(cx, |s, cx| s.end_selection(cx));
                            window.refresh();
                        }
                    } else if phase == DispatchPhase::Bubble
                        && event.pressed_button == Some(MouseButton::Left)
                        && state_move.read(cx).is_dragging()
                    {
                        state_move.update(cx, |s, cx| s.update_selection_at(event.position, cx));
                        window.refresh();
                    }
                });

                let state_up = state.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture
                        && event.button == MouseButton::Left
                        && state_up.read(cx).is_dragging()
                    {
                        state_up.update(cx, |s, cx| s.end_selection(cx));
                        window.refresh();
                    }
                });

                let layout_guard = layout_rc.borrow();
                let Some(layout) = layout_guard.as_ref() else {
                    return;
                };

                // 1. Paint selection highlight quads behind shaped text.
                if let Some(range) = selection_range {
                    for rect in layout.selection_rects(range) {
                        window.paint_quad(fill(rect, selection_color));
                    }
                }

                // 2. Paint shaped WrappedLines on top.
                let line_height = layout.line_height;
                for para in &layout.paragraphs {
                    let origin = point(
                        layout.bounds.origin.x,
                        layout.bounds.origin.y + para.y_offset,
                    );
                    let _ = para.line.paint(
                        origin,
                        line_height,
                        TextAlign::Left,
                        Some(layout.bounds),
                        window,
                        cx,
                    );
                }
            },
        );
    }
}

/// Ready-to-mount [`Render`] wrapper view around a [`SelectableTextState`] entity.
pub struct SelectableText {
    state: gpui_kit::Entity<SelectableTextState>,
}

impl SelectableText {
    pub fn new(state: gpui_kit::Entity<SelectableTextState>) -> Self {
        Self { state }
    }

    pub fn from_text(text: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        let state = cx.new(|cx| SelectableTextState::new(text, cx));
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        Self { state }
    }

    pub fn state(&self) -> &gpui_kit::Entity<SelectableTextState> {
        &self.state
    }
}

impl Focusable for SelectableText {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.state.read(cx).focus_handle(cx)
    }
}

impl Render for SelectableText {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        SelectableTextElement::new(self.state.clone())
    }
}

fn clamp_to_char_boundary(text: &str, offset: usize) -> usize {
    let mut idx = offset.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharKind {
    Word,
    Whitespace,
    Newline,
    Other,
}

fn char_kind(ch: char) -> CharKind {
    if ch == '_' || ch.is_alphanumeric() {
        CharKind::Word
    } else if ch == '\n' || ch == '\r' {
        CharKind::Newline
    } else if ch.is_whitespace() {
        CharKind::Whitespace
    } else {
        CharKind::Other
    }
}

/// Returns the UTF-8 byte range of the word/token around `offset`.
pub fn word_range_at(text: &str, offset: usize) -> Range<usize> {
    if text.is_empty() {
        return 0..0;
    }

    let mut idx = clamp_to_char_boundary(text, offset);
    if idx > 0
        && text.as_bytes().get(idx) == Some(&b'\n')
        && text.as_bytes().get(idx - 1) == Some(&b'\r')
    {
        idx -= 1;
    }
    if idx == text.len() || text[idx..].starts_with('\n') || text[idx..].starts_with('\r') {
        if let Some((prev_idx, prev_ch)) = text[..idx].char_indices().next_back() {
            if prev_ch != '\n' && prev_ch != '\r' {
                idx = prev_idx;
            } else {
                return idx..idx;
            }
        }
    }

    let Some(ch) = text[idx..].chars().next() else {
        return idx..idx;
    };
    let kind = char_kind(ch);
    if kind == CharKind::Newline {
        return idx..idx;
    }

    let mut start = idx;
    for (pos, prev_ch) in text[..idx].char_indices().rev() {
        if char_kind(prev_ch) == kind {
            start = pos;
        } else {
            break;
        }
    }

    let mut end = idx + ch.len_utf8();
    for (rel_pos, next_ch) in text[end..].char_indices() {
        if char_kind(next_ch) == kind {
            end = idx + ch.len_utf8() + rel_pos + next_ch.len_utf8();
        } else {
            break;
        }
    }

    start..end
}

/// Returns the UTF-8 byte range of the line (`'\n'`-delimited, stripping trailing `'\r'`) containing `offset`.
pub fn line_range_at(text: &str, offset: usize) -> Range<usize> {
    let mut idx = clamp_to_char_boundary(text, offset);
    if idx > 0
        && text.as_bytes().get(idx) == Some(&b'\n')
        && text.as_bytes().get(idx - 1) == Some(&b'\r')
    {
        idx -= 1;
    }
    let start = text[..idx].rfind('\n').map_or(0, |pos| pos + 1);
    let mut end = text[idx..].find('\n').map_or(text.len(), |pos| idx + pos);
    if end > start && text.as_bytes().get(end - 1) == Some(&b'\r') {
        end -= 1;
    }
    start..end
}

pub(crate) fn clipboard_matches(written: &str, read_back: Option<&str>) -> bool {
    let Some(actual) = read_back else {
        return false;
    };
    if actual == written {
        return true;
    }
    // `gpui-pre-windows` normalizes NUL -> space and CRLF -> LF when reading CF_UNICODETEXT.
    let normalized = written.replace('\0', " ").replace("\r\n", "\n");
    actual == normalized
}

#[cfg(target_os = "windows")]
mod win32_clip_ffi {
    use std::ffi::c_void;

    pub(crate) const WTS_CURRENT_SESSION: u32 = u32::MAX;
    pub(crate) const WTS_SESSION_INFO_EX: i32 = 25;
    pub(crate) const WTS_SESSIONSTATE_LOCK: i32 = 0;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(crate) struct WtsInfoExLevel1W {
        pub session_id: u32,
        pub session_state: i32,
        pub session_flags: i32,
        pub win_station_name: [u16; 33],
        pub user_name: [u16; 21],
        pub domain_name: [u16; 18],
        pub logon_time: i64,
        pub connect_time: i64,
        pub disconnect_time: i64,
        pub last_input_time: i64,
        pub current_time: i64,
        pub incoming_bytes: u32,
        pub outgoing_bytes: u32,
        pub incoming_frames: u32,
        pub outgoing_frames: u32,
        pub incoming_compressed_bytes: u32,
        pub outgoing_compressed_bytes: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(crate) struct WtsInfoExW {
        pub level: u32,
        pub level1: WtsInfoExLevel1W,
    }

    #[link(name = "user32")]
    extern "system" {
        pub(crate) fn GetClipboardSequenceNumber() -> u32;
        pub(crate) fn GetOpenClipboardWindow() -> *mut c_void;
        pub(crate) fn OpenClipboard(hwnd_new_owner: *mut c_void) -> i32;
        pub(crate) fn CloseClipboard() -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub(crate) fn GetLastError() -> u32;
    }

    #[link(name = "wtsapi32")]
    extern "system" {
        pub(crate) fn WTSQuerySessionInformationW(
            h_server: *mut c_void,
            session_id: u32,
            wts_info_class: i32,
            pp_buffer: *mut *mut c_void,
            p_bytes_returned: *mut u32,
        ) -> i32;
        pub(crate) fn WTSFreeMemory(p_memory: *mut c_void);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WriteRetryAction {
    Matched,
    RetryReadOnly,
    RetryWriteAndRead,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Win32ClipboardDiagnostics {
    pub last_error: Option<u32>,
    pub open_clipboard_window: Option<String>,
    pub clipboard_seq_before: Option<u32>,
    pub clipboard_seq_after: Option<u32>,
    pub session_locked: Option<bool>,
}

pub(crate) fn current_clipboard_sequence_number() -> u32 {
    #[cfg(target_os = "windows")]
    {
        unsafe { win32_clip_ffi::GetClipboardSequenceNumber() }
    }
    #[cfg(not(target_os = "windows"))]
    {
        0
    }
}

pub(crate) fn clipboard_sequence_changed(seq_before: u32, seq_after: u32) -> bool {
    seq_after != 0 && seq_after != seq_before
}

pub(crate) fn decide_write_retry_action(
    expected: &str,
    read_back: Option<&str>,
    seq_before: u32,
    seq_after: u32,
    track_sequence: bool,
) -> WriteRetryAction {
    if clipboard_matches(expected, read_back) {
        return WriteRetryAction::Matched;
    }
    if track_sequence && read_back.is_none() && clipboard_sequence_changed(seq_before, seq_after) {
        WriteRetryAction::RetryReadOnly
    } else {
        WriteRetryAction::RetryWriteAndRead
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn probe_win32_session_locked() -> Option<bool> {
    let mut buf: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut bytes_returned: u32 = 0;
    let ok = unsafe {
        win32_clip_ffi::WTSQuerySessionInformationW(
            std::ptr::null_mut(),
            win32_clip_ffi::WTS_CURRENT_SESSION,
            win32_clip_ffi::WTS_SESSION_INFO_EX,
            &mut buf,
            &mut bytes_returned,
        )
    };
    if ok == 0 || buf.is_null() {
        return None;
    }
    let locked = if (bytes_returned as usize) >= std::mem::size_of::<win32_clip_ffi::WtsInfoExW>() {
        let info = unsafe { &*(buf as *const win32_clip_ffi::WtsInfoExW) };
        if info.level == 1 {
            Some(info.level1.session_flags == win32_clip_ffi::WTS_SESSIONSTATE_LOCK)
        } else {
            None
        }
    } else {
        None
    };
    unsafe { win32_clip_ffi::WTSFreeMemory(buf) };
    locked
}

pub(crate) fn probe_win32_clipboard_diagnostics(
    seq_before: u32,
    seq_after: u32,
) -> Win32ClipboardDiagnostics {
    #[cfg(target_os = "windows")]
    {
        let open_hwnd = unsafe { win32_clip_ffi::GetOpenClipboardWindow() } as usize;
        let open_clipboard_window = if open_hwnd == 0 {
            None
        } else {
            Some(format!("0x{open_hwnd:X}"))
        };
        let last_error = if unsafe { win32_clip_ffi::OpenClipboard(std::ptr::null_mut()) } != 0 {
            unsafe {
                let _ = win32_clip_ffi::CloseClipboard();
            }
            None
        } else {
            Some(unsafe { win32_clip_ffi::GetLastError() })
        };
        let session_locked = probe_win32_session_locked();
        Win32ClipboardDiagnostics {
            last_error,
            open_clipboard_window,
            clipboard_seq_before: Some(seq_before),
            clipboard_seq_after: Some(seq_after),
            session_locked,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (seq_before, seq_after);
        Win32ClipboardDiagnostics::default()
    }
}

pub(crate) fn format_clipboard_failure_summary(
    partial_roundtrip_ok: bool,
    full_roundtrip_ok: bool,
    diag: &Win32ClipboardDiagnostics,
) -> String {
    let last_error_str = match diag.last_error {
        Some(5) => "5(ERROR_ACCESS_DENIED)".to_string(),
        Some(code) => code.to_string(),
        None => "none".to_string(),
    };
    let owner_str = diag.open_clipboard_window.as_deref().unwrap_or("none");
    let seq_before_str = diag
        .clipboard_seq_before
        .map_or_else(|| "none".to_string(), |v| v.to_string());
    let seq_after_str = diag
        .clipboard_seq_after
        .map_or_else(|| "none".to_string(), |v| v.to_string());
    let locked_str = diag
        .session_locked
        .map_or_else(|| "unknown".to_string(), |v| v.to_string());
    let unlock_hint = if diag.session_locked == Some(true) {
        " — unlock Windows workstation before running --poc-verify"
    } else {
        ""
    };
    format!(
        "live selectable_text verification failed (partial_roundtrip_ok={partial_roundtrip_ok}, full_roundtrip_ok={full_roundtrip_ok}, last_error={last_error_str}, open_clipboard_window={owner_str}, clipboard_seq={seq_before_str}->{seq_after_str}, session_locked={locked_str}{unlock_hint})"
    )
}

#[cfg(test)]
pub(crate) fn write_clipboard_with_retry_ops<W, R, S, D>(
    text: &str,
    track_sequence: bool,
    delays_ms: &[u64],
    mut write_fn: W,
    mut read_fn: R,
    mut seq_fn: S,
    mut delay_fn: D,
) -> (bool, Option<String>)
where
    W: FnMut(&str),
    R: FnMut() -> Option<String>,
    S: FnMut() -> u32,
    D: FnMut(u64),
{
    let mut seq_before = seq_fn();
    write_fn(text);
    let mut last_read = read_fn();
    if clipboard_matches(text, last_read.as_deref()) {
        return (true, last_read);
    }

    for &delay_ms in delays_ms {
        delay_fn(delay_ms);

        last_read = read_fn();
        let seq_now = seq_fn();
        match decide_write_retry_action(
            text,
            last_read.as_deref(),
            seq_before,
            seq_now,
            track_sequence,
        ) {
            WriteRetryAction::Matched => return (true, last_read),
            WriteRetryAction::RetryReadOnly => continue,
            WriteRetryAction::RetryWriteAndRead => {
                seq_before = seq_now;
                write_fn(text);
                last_read = read_fn();
                if clipboard_matches(text, last_read.as_deref()) {
                    return (true, last_read);
                }
            }
        }
    }

    (false, last_read)
}

pub(crate) fn write_clipboard_with_retry_detailed(
    text: &str,
    cx: &mut App,
) -> (bool, Option<String>) {
    let mut seq_before = current_clipboard_sequence_number();
    cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
    let mut last_read = cx.read_from_clipboard().and_then(|item| item.text());
    if clipboard_matches(text, last_read.as_deref()) {
        return (true, last_read);
    }

    for &delay_ms in &CLIPBOARD_RETRY_DELAYS_MS {
        std::thread::sleep(Duration::from_millis(delay_ms));

        last_read = cx.read_from_clipboard().and_then(|item| item.text());
        let seq_now = current_clipboard_sequence_number();
        match decide_write_retry_action(
            text,
            last_read.as_deref(),
            seq_before,
            seq_now,
            cfg!(target_os = "windows"),
        ) {
            WriteRetryAction::Matched => return (true, last_read),
            WriteRetryAction::RetryReadOnly => continue,
            WriteRetryAction::RetryWriteAndRead => {
                seq_before = seq_now;
                cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
                last_read = cx.read_from_clipboard().and_then(|item| item.text());
                if clipboard_matches(text, last_read.as_deref()) {
                    return (true, last_read);
                }
            }
        }
    }

    (false, last_read)
}

pub(crate) fn write_clipboard_with_retry(text: &str, cx: &mut App) -> bool {
    write_clipboard_with_retry_detailed(text, cx).0
}

pub(crate) async fn write_clipboard_with_retry_async(
    text: &str,
    async_cx: &mut AsyncWindowContext,
) -> (bool, Option<String>) {
    let mut seq_before = current_clipboard_sequence_number();
    let Ok(mut last_read) = async_cx.update(|_window, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
        cx.read_from_clipboard().and_then(|item| item.text())
    }) else {
        return (false, None);
    };
    if clipboard_matches(text, last_read.as_deref()) {
        return (true, last_read);
    }

    for &delay_ms in &CLIPBOARD_RETRY_DELAYS_MS {
        async_cx
            .background_executor()
            .timer(Duration::from_millis(delay_ms))
            .await;

        let Ok(read_back) =
            async_cx.update(|_window, cx| cx.read_from_clipboard().and_then(|item| item.text()))
        else {
            return (false, last_read);
        };
        last_read = read_back;
        let seq_now = current_clipboard_sequence_number();
        match decide_write_retry_action(
            text,
            last_read.as_deref(),
            seq_before,
            seq_now,
            cfg!(target_os = "windows"),
        ) {
            WriteRetryAction::Matched => return (true, last_read),
            WriteRetryAction::RetryReadOnly => continue,
            WriteRetryAction::RetryWriteAndRead => {
                seq_before = seq_now;
                let Ok(retry_read) = async_cx.update(|_window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
                    cx.read_from_clipboard().and_then(|item| item.text())
                }) else {
                    return (false, last_read);
                };
                last_read = retry_read;
                if clipboard_matches(text, last_read.as_deref()) {
                    return (true, last_read);
                }
            }
        }
    }

    (false, last_read)
}

pub(crate) fn read_clipboard_text_with_retry(
    expected: Option<&str>,
    cx: &mut App,
) -> Option<String> {
    let mut last = cx.read_from_clipboard().and_then(|item| item.text());
    let satisfied = |val: &Option<String>| match (val.as_deref(), expected) {
        (Some(actual), Some(exp)) => clipboard_matches(exp, Some(actual)),
        (Some(_), None) => true,
        (None, _) => false,
    };
    if satisfied(&last) {
        return last;
    }

    for &delay_ms in &CLIPBOARD_RETRY_DELAYS_MS {
        std::thread::sleep(Duration::from_millis(delay_ms));
        last = cx.read_from_clipboard().and_then(|item| item.text());
        if satisfied(&last) {
            return last;
        }
    }

    last
}

/// Legacy scaffold stub retained so `main.rs` compiles unchanged until live PoC wiring.
pub fn verify_stub() -> PocItemStatus {
    PocItemStatus::fail(
        2,
        "selectable_text",
        "stub pending implementation",
        serde_json::json!({}),
    )
}

struct LiveSelectableSetup {
    state: gpui_kit::Entity<SelectableTextState>,
    sample_prompt: &'static str,
    line_count: usize,
    visual_rows: usize,
    forward_rects: usize,
    backward_rects: usize,
    backward_raw: Option<(usize, usize)>,
    forward_text: String,
}

#[allow(clippy::result_large_err)]
fn prepare_live_selectable_text_check(
    window: &mut Window,
    cx: &mut App,
) -> Result<LiveSelectableSetup, PocItemStatus> {
    let sample_prompt =
        "masterpiece, best quality, 1girl, blue_eyes\n한국어 프롬프트 테스트, 고해상도 일러스트레이션, soft lighting across wrapped line";

    let state = cx.new(|cx| SelectableTextState::new(sample_prompt, cx));
    let bounds = Bounds::new(point(px(16.0), px(16.0)), size(px(320.0), px(200.0)));

    state
        .read(cx)
        .shape_for_bounds(bounds, Some(bounds.size.width), window);

    let (line_count, visual_rows, pt_start, pt_end) = {
        let s = state.read(cx);
        let first_idx = sample_prompt.find("1girl").unwrap_or(0);
        let second_idx = sample_prompt.find("테스트").unwrap_or(sample_prompt.len());
        let second_end = second_idx + "테스트".len();

        let p1 = s
            .position_for_index(first_idx)
            .unwrap_or_else(|| point(bounds.origin.x + px(20.0), bounds.origin.y + px(8.0)));
        let p2 = s
            .position_for_index(second_end)
            .unwrap_or_else(|| point(bounds.origin.x + px(120.0), bounds.origin.y + px(28.0)));

        let pt_start = point(p1.x + px(1.0), p1.y + px(8.0));
        let pt_end = point(p2.x + px(1.0), p2.y + px(8.0));
        (s.line_count(), s.visual_row_count(), pt_start, pt_end)
    };

    // 1. Forward drag selection
    let (forward_slice, forward_rects) = state.update(cx, |s, cx| {
        s.begin_selection_at(pt_start, 1, false, cx);
        s.update_selection_at(pt_end, cx);
        s.end_selection(cx);
        (s.selected_text(), s.selection_rects().len())
    });

    // 2. Backward/upward drag selection between the exact same two pixel points
    let (backward_slice, backward_raw, backward_rects) = state.update(cx, |s, cx| {
        s.begin_selection_at(pt_end, 1, false, cx);
        s.update_selection_at(pt_start, cx);
        s.end_selection(cx);
        (
            s.selected_text(),
            s.raw_selection(),
            s.selection_rects().len(),
        )
    });

    let Some(forward_text) = forward_slice else {
        return Err(PocItemStatus::fail(
            2,
            "selectable_text",
            "forward hit-test selection produced empty slice",
            serde_json::json!({ "line_count": line_count, "visual_rows": visual_rows }),
        ));
    };

    if Some(forward_text.as_str()) != backward_slice.as_deref() {
        return Err(PocItemStatus::fail(
            2,
            "selectable_text",
            "forward and backward selections diverged",
            serde_json::json!({
                "forward": forward_text,
                "backward": backward_slice,
                "backward_raw": backward_raw,
            }),
        ));
    }

    Ok(LiveSelectableSetup {
        state,
        sample_prompt,
        line_count,
        visual_rows,
        forward_rects,
        backward_rects,
        backward_raw,
        forward_text,
    })
}

#[allow(clippy::too_many_arguments)]
fn finalize_live_selectable_text_check(
    setup: &LiveSelectableSetup,
    copied: bool,
    read_back: Option<String>,
    partial_roundtrip_ok: bool,
    full_copied: bool,
    full_read_back: Option<String>,
    full_roundtrip_ok: bool,
    seq_before: u32,
    seq_after: u32,
) -> PocItemStatus {
    if setup.line_count >= 2
        && setup.visual_rows >= 3
        && setup.forward_rects > 0
        && setup.backward_rects > 0
        && partial_roundtrip_ok
        && full_roundtrip_ok
    {
        PocItemStatus::pass(
            2,
            "selectable_text",
            "shaped multi-line UTF-8 text, verified forward/backward hit-test selection and OS clipboard roundtrip",
            serde_json::json!({
                "line_count": setup.line_count,
                "visual_rows": setup.visual_rows,
                "forward_rects": setup.forward_rects,
                "backward_rects": setup.backward_rects,
                "backward_is_reversed": setup.backward_raw.is_some_and(|(a, h)| a > h),
                "partial_slice": setup.forward_text,
                "partial_roundtrip_ok": partial_roundtrip_ok,
                "full_roundtrip_ok": full_roundtrip_ok,
            }),
        )
    } else if !(partial_roundtrip_ok && full_roundtrip_ok) {
        let diag = probe_win32_clipboard_diagnostics(seq_before, seq_after);
        let summary =
            format_clipboard_failure_summary(partial_roundtrip_ok, full_roundtrip_ok, &diag);
        PocItemStatus::fail(
            2,
            "selectable_text",
            summary,
            serde_json::json!({
                "line_count": setup.line_count,
                "visual_rows": setup.visual_rows,
                "forward_rects": setup.forward_rects,
                "backward_rects": setup.backward_rects,
                "partial_slice": setup.forward_text,
                "read_back": read_back,
                "full_read_back": full_read_back,
                "partial_copied": copied,
                "full_copied": full_copied,
                "partial_roundtrip_ok": partial_roundtrip_ok,
                "full_roundtrip_ok": full_roundtrip_ok,
                "last_error": diag.last_error,
                "open_clipboard_window": diag.open_clipboard_window,
                "clipboard_seq_before": diag.clipboard_seq_before,
                "clipboard_seq_after": diag.clipboard_seq_after,
                "session_locked": diag.session_locked,
            }),
        )
    } else {
        PocItemStatus::fail(
            2,
            "selectable_text",
            "live selectable_text verification failed",
            serde_json::json!({
                "line_count": setup.line_count,
                "visual_rows": setup.visual_rows,
                "forward_rects": setup.forward_rects,
                "backward_rects": setup.backward_rects,
                "partial_slice": setup.forward_text,
                "read_back": read_back,
                "full_read_back": full_read_back,
                "partial_copied": copied,
                "full_copied": full_copied,
                "partial_roundtrip_ok": partial_roundtrip_ok,
                "full_roundtrip_ok": full_roundtrip_ok,
            }),
        )
    }
}

/// Live Windows GPUI window verification for PoC Item 2 (`SelectableText`):
/// shapes a multi-line ASCII + Korean UTF-8 prompt, hit-tests forward and backward
/// selections, writes to the real OS clipboard, and verifies exact roundtrip equality.
pub fn run_live_selectable_text_check(window: &mut Window, cx: &mut App) -> PocItemStatus {
    let setup = match prepare_live_selectable_text_check(window, cx) {
        Ok(setup) => setup,
        Err(fail) => return fail,
    };

    let seq_before = current_clipboard_sequence_number();

    // 3. Real OS clipboard roundtrip for partial UTF-8 (ASCII + Korean) slice
    let (copied, read_back) = match setup.state.read(cx).selected_text() {
        Some(selected) => write_clipboard_with_retry_detailed(&selected, cx),
        None => (false, None),
    };
    let partial_roundtrip_ok =
        copied && clipboard_matches(setup.forward_text.as_str(), read_back.as_deref());

    // 4. Full select-all + OS clipboard roundtrip
    setup.state.update(cx, |s, cx| s.select_all(cx));
    let (full_copied, full_read_back) = match setup.state.read(cx).selected_text() {
        Some(selected) => write_clipboard_with_retry_detailed(&selected, cx),
        None => (false, None),
    };
    let full_roundtrip_ok =
        full_copied && clipboard_matches(setup.sample_prompt, full_read_back.as_deref());

    let seq_after = current_clipboard_sequence_number();

    finalize_live_selectable_text_check(
        &setup,
        copied,
        read_back,
        partial_roundtrip_ok,
        full_copied,
        full_read_back,
        full_roundtrip_ok,
        seq_before,
        seq_after,
    )
}

/// Async UI-yielding variant of [`run_live_selectable_text_check`] for `--poc-verify`.
/// Yields between clipboard retries using `background_executor().timer(...)` outside any
/// `AppCell` borrow so GPUI safely pumps Win32 messages without re-entrancy.
pub async fn run_live_selectable_text_check_async(
    async_cx: &mut AsyncWindowContext,
) -> PocItemStatus {
    let setup = match async_cx.update(prepare_live_selectable_text_check) {
        Ok(Ok(setup)) => setup,
        Ok(Err(fail)) => return fail,
        Err(err) => {
            return PocItemStatus::fail(
                2,
                "selectable_text",
                format!("live selectable_text setup failed: {err}"),
                serde_json::json!({}),
            );
        }
    };

    let seq_before = current_clipboard_sequence_number();

    // 3. Real OS clipboard roundtrip for partial UTF-8 (ASCII + Korean) slice
    let partial_selected = async_cx.read_entity(&setup.state, |s, _| s.selected_text());
    let (copied, read_back) = match partial_selected {
        Some(selected) => write_clipboard_with_retry_async(&selected, async_cx).await,
        None => (false, None),
    };
    let partial_roundtrip_ok =
        copied && clipboard_matches(setup.forward_text.as_str(), read_back.as_deref());

    // 4. Full select-all + OS clipboard roundtrip
    let full_selected = async_cx
        .update(|_window, cx| {
            setup.state.update(cx, |s, cx| s.select_all(cx));
            setup.state.read(cx).selected_text()
        })
        .ok()
        .flatten();
    let (full_copied, full_read_back) = match full_selected {
        Some(selected) => write_clipboard_with_retry_async(&selected, async_cx).await,
        None => (false, None),
    };
    let full_roundtrip_ok =
        full_copied && clipboard_matches(setup.sample_prompt, full_read_back.as_deref());

    let seq_after = current_clipboard_sequence_number();

    finalize_live_selectable_text_check(
        &setup,
        copied,
        read_back,
        partial_roundtrip_ok,
        full_copied,
        full_read_back,
        full_roundtrip_ok,
        seq_before,
        seq_after,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{Modifiers, TestAppContext, VisualContext, VisualTestContext};

    fn mount_selectable_text(
        text: &'static str,
        window_size: Size<Pixels>,
        cx: &mut TestAppContext,
    ) -> (
        VisualTestContext,
        gpui_kit::Entity<SelectableText>,
        gpui_kit::Entity<SelectableTextState>,
    ) {
        cx.update(gpui_kit::init);
        let handle = cx.open_window(window_size, |_, cx| SelectableText::from_text(text, cx));
        let view = handle.root(cx).expect("root SelectableText view");
        let state = view.read_with(cx, |v, _| v.state().clone());
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        vcx.run_until_parked();
        vcx.focus(&view);
        vcx.run_until_parked();
        (vcx, view, state)
    }

    fn point_for_substr_start(
        state: &gpui_kit::Entity<SelectableTextState>,
        cx: &TestAppContext,
        needle: &str,
    ) -> Point<Pixels> {
        let idx = state.read_with(cx, |s, _| {
            s.text()
                .find(needle)
                .expect("needle present in SelectableText")
        });
        let pos = state
            .read_with(cx, |s, _| s.position_for_index(idx))
            .expect("position_for_index");
        point(pos.x + px(1.0), pos.y + px(8.0))
    }

    fn point_for_substr_end(
        state: &gpui_kit::Entity<SelectableTextState>,
        cx: &TestAppContext,
        needle: &str,
    ) -> Point<Pixels> {
        let idx = state.read_with(cx, |s, _| {
            let start = s.text().find(needle).expect("needle present");
            start + needle.len()
        });
        let pos = state
            .read_with(cx, |s, _| s.position_for_index(idx))
            .expect("position_for_index");
        point(pos.x + px(1.0), pos.y + px(8.0))
    }

    #[gpui_kit::test]
    fn test_drag_selection_and_ctrl_c_ascii_and_korean_multiline(cx: &mut TestAppContext) {
        let prompt = "masterpiece, 1girl, blue_eyes\n한국어 프롬프트 테스트\nsoft_lighting, detailed background";
        let (mut vcx, _view, state) = mount_selectable_text(prompt, size(px(420.), px(240.)), cx);

        let p_start = point_for_substr_start(&state, &vcx, "1girl");
        let p_end = point_for_substr_end(&state, &vcx, "프롬프트");

        vcx.simulate_mouse_down(p_start, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(p_end, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(p_end, MouseButton::Left, Modifiers::none());

        let selected = state.read_with(&vcx, |s, _| s.selected_text());
        assert_eq!(
            selected.as_deref(),
            Some("1girl, blue_eyes\n한국어 프롬프트"),
            "drag across newline and Korean UTF-8 should extract exact slice"
        );
        let rects = state.read_with(&vcx, |s, _| s.selection_rects());
        assert!(
            rects.len() >= 2,
            "multi-line selection must produce highlight quads on each line, got {}",
            rects.len()
        );

        // Trigger Ctrl+C via keystroke simulation
        vcx.run_until_parked();
        vcx.simulate_keystrokes("ctrl-c");

        let clipboard = vcx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(
            clipboard.as_deref(),
            Some("1girl, blue_eyes\n한국어 프롬프트")
        );
    }

    #[gpui_kit::test]
    fn test_reverse_drag_and_drag_outside_bounds(cx: &mut TestAppContext) {
        let prompt = "alpha beta gamma\n한글 한자 日本語 테스트\nomega";
        let (mut vcx, _view, state) = mount_selectable_text(prompt, size(px(360.), px(200.)), cx);

        let p_top = point_for_substr_start(&state, &vcx, "beta");
        let p_bottom = point_for_substr_end(&state, &vcx, "한자");

        // Backward + upward drag (bottom-right -> top-left)
        vcx.simulate_mouse_down(p_bottom, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(p_top, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(p_top, MouseButton::Left, Modifiers::none());

        let raw = state.read_with(&vcx, |s, _| s.raw_selection());
        assert!(
            raw.is_some_and(|(anchor, head)| anchor > head),
            "reverse drag should record anchor > head, got {raw:?}"
        );
        let selected = state.read_with(&vcx, |s, _| s.selected_text());
        assert_eq!(selected.as_deref(), Some("beta gamma\n한글 한자"));

        // Dragging outside top-left bounds should extend to index 0 and release cleanly outside
        vcx.simulate_mouse_down(p_top, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(
            point(px(-20.), px(-20.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        assert!(state.read_with(&vcx, |s, _| s.is_dragging()));
        vcx.simulate_mouse_up(
            point(px(-20.), px(-20.)),
            MouseButton::Left,
            Modifiers::none(),
        );

        assert!(!state.read_with(&vcx, |s, _| s.is_dragging()));
        assert_eq!(
            state.read_with(&vcx, |s, _| s.selected_text()).as_deref(),
            Some("alpha ")
        );
    }

    #[gpui_kit::test]
    fn test_double_click_triple_click_and_ctrl_a(cx: &mut TestAppContext) {
        let prompt = "masterpiece, blue_eyes\n고해상도 프롬프트";
        let (mut vcx, _view, state) = mount_selectable_text(prompt, size(px(400.), px(180.)), cx);

        // Double-click on ASCII snake_case token
        let p_ascii = point_for_substr_start(&state, &vcx, "blue_eyes");
        let p_ascii = point(p_ascii.x + px(12.0), p_ascii.y);
        vcx.simulate_event(MouseDownEvent {
            position: p_ascii,
            modifiers: Modifiers::none(),
            button: MouseButton::Left,
            click_count: 2,
            first_mouse: false,
        });
        vcx.simulate_mouse_up(p_ascii, MouseButton::Left, Modifiers::none());
        assert_eq!(
            state.read_with(&vcx, |s, _| s.selected_text()).as_deref(),
            Some("blue_eyes")
        );

        // Double-click on Korean word
        let p_kor = point_for_substr_start(&state, &vcx, "프롬프트");
        let p_kor = point(p_kor.x + px(8.0), p_kor.y);
        vcx.simulate_event(MouseDownEvent {
            position: p_kor,
            modifiers: Modifiers::none(),
            button: MouseButton::Left,
            click_count: 2,
            first_mouse: false,
        });
        vcx.simulate_mouse_up(p_kor, MouseButton::Left, Modifiers::none());
        assert_eq!(
            state.read_with(&vcx, |s, _| s.selected_text()).as_deref(),
            Some("프롬프트")
        );

        // Triple-click selects whole line
        vcx.simulate_event(MouseDownEvent {
            position: p_kor,
            modifiers: Modifiers::none(),
            button: MouseButton::Left,
            click_count: 3,
            first_mouse: false,
        });
        vcx.simulate_mouse_up(p_kor, MouseButton::Left, Modifiers::none());
        assert_eq!(
            state.read_with(&vcx, |s, _| s.selected_text()).as_deref(),
            Some("고해상도 프롬프트")
        );

        // Ctrl+A selects all, Ctrl+C copies entire prompt
        vcx.run_until_parked();
        vcx.simulate_keystrokes("ctrl-a ctrl-c");
        assert_eq!(
            state.read_with(&vcx, |s, _| s.selected_text()).as_deref(),
            Some(prompt)
        );
        assert_eq!(
            vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some(prompt)
        );
    }

    #[gpui_kit::test]
    fn test_soft_wrap_and_empty_and_single_char_utf8_boundaries(cx: &mut TestAppContext) {
        // 1. Soft-wrapped line selection produces multiple visual row rects
        let long_prompt = "aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj kkkk";
        let (mut vcx, _view, state) =
            mount_selectable_text(long_prompt, size(px(140.), px(200.)), cx);
        let visual_rows = state.read_with(&vcx, |s, _| s.visual_row_count());
        assert!(
            visual_rows >= 2,
            "narrow width should soft-wrap into >= 2 rows, got {visual_rows}"
        );
        state.update(&mut vcx, |s, cx| s.select_all(cx));
        let wrap_rects = state.read_with(&vcx, |s, _| s.selection_rects());
        assert!(
            wrap_rects.len() >= 2,
            "selecting across soft-wrapped rows should yield >= 2 highlight rects, got {}",
            wrap_rects.len()
        );

        // 2. Empty text edge case: clicks, Ctrl+A, Ctrl+C, hit-test never panic
        let (mut vcx_empty, _view_empty, state_empty) =
            mount_selectable_text("", size(px(200.), px(100.)), cx);
        vcx_empty.simulate_click(point(px(10.), px(10.)), Modifiers::none());
        vcx_empty.simulate_keystrokes("ctrl-a ctrl-c");
        assert_eq!(
            state_empty.read_with(&vcx_empty, |s, _| s.selected_text()),
            None
        );
        assert!(state_empty
            .read_with(&vcx_empty, |s, _| s.selection_rects())
            .is_empty());

        // 3. Single multi-byte UTF-8 char ("한", 3 bytes) + mid-char byte clamping
        let (mut vcx_single, _view_single, state_single) =
            mount_selectable_text("한", size(px(200.), px(100.)), cx);
        state_single.update(&mut vcx_single, |s, cx| {
            // Byte indices 1 and 2 are inside the 3-byte UTF-8 sequence for '한'
            s.select_range(1..2, cx);
        });
        assert_eq!(
            state_single.read_with(&vcx_single, |s, _| s.selected_text()),
            None
        );
        state_single.update(&mut vcx_single, |s, cx| s.select_range(0..99, cx));
        assert_eq!(
            state_single
                .read_with(&vcx_single, |s, _| s.selected_text())
                .as_deref(),
            Some("한")
        );
        vcx_single.run_until_parked();
        vcx_single.simulate_keystrokes("ctrl-c");
        assert_eq!(
            vcx_single
                .read_from_clipboard()
                .and_then(|c| c.text())
                .as_deref(),
            Some("한")
        );
    }

    #[gpui_kit::test]
    fn test_copy_to_clipboard_and_crlf_byte_offset_alignment(cx: &mut TestAppContext) {
        let crlf_prompt = "alpha\r\n한글\r\nomega";
        let (mut vcx, _view, state) =
            mount_selectable_text(crlf_prompt, size(px(400.), px(200.)), cx);

        // No selection -> copy_to_clipboard returns false
        let copied_empty = cx.update(|app| SelectableTextState::copy_to_clipboard(&state, app));
        assert!(!copied_empty);

        // Verify CRLF paragraph offset alignment: find("omega") == hit_test_point == 15
        let omega_idx = crlf_prompt.find("omega").expect("omega present");
        assert_eq!(omega_idx, 15);
        let omega_pos = state
            .read_with(&vcx, |s, _| s.position_for_index(omega_idx))
            .expect("position_for_index(omega)");
        let hit_idx = state
            .read_with(&vcx, |s, _| {
                s.hit_test_point(point(omega_pos.x + px(1.0), omega_pos.y + px(8.0)))
            })
            .expect("hit_test_point");
        assert_eq!(hit_idx, omega_idx);

        // Select all & verify copy_to_clipboard succeeds and matches (both verbatim and LF-normalized)
        state.update(&mut vcx, |s, cx| s.select_all(cx));
        let copied_all = cx.update(|app| SelectableTextState::copy_to_clipboard(&state, app));
        assert!(copied_all);
        assert!(clipboard_matches(crlf_prompt, Some("alpha\n한글\nomega")));
        assert!(clipboard_matches(crlf_prompt, Some(crlf_prompt)));
        assert!(!clipboard_matches(crlf_prompt, None));
        assert!(!clipboard_matches(crlf_prompt, Some("other")));
    }

    #[gpui_kit::test]
    fn test_crlf_far_right_hit_test_word_and_line_selection(cx: &mut TestAppContext) {
        let crlf_prompt = "alpha\r\n한글 테스트\r\nomega";
        let (mut vcx, _view, state) =
            mount_selectable_text(crlf_prompt, size(px(400.), px(200.)), cx);

        // Pure helper assertions around \r (offset 5) and \n (offset 6)
        assert_eq!(word_range_at(crlf_prompt, 5), 0..5);
        assert_eq!(word_range_at(crlf_prompt, 6), 0..5);
        assert_eq!(line_range_at(crlf_prompt, 5), 0..5);
        assert_eq!(line_range_at(crlf_prompt, 6), 0..5);
        let line2_cr = crlf_prompt.find("\r\nomega").expect("line2 end");
        assert_eq!(
            &crlf_prompt[line_range_at(crlf_prompt, line2_cr)],
            "한글 테스트"
        );

        let p_line1 = point_for_substr_start(&state, &vcx, "alpha");
        let p_line2 = point_for_substr_start(&state, &vcx, "한글");
        let far_right_x = px(350.0);

        // hit_test_point far right (both inside and beyond element width) must clamp without exceeding byte_end
        for probe_x in [far_right_x, px(480.0)] {
            let hit_line1 = state
                .read_with(&vcx, |s, _| s.hit_test_point(point(probe_x, p_line1.y)))
                .expect("hit line 1");
            assert!(
                hit_line1 <= 5,
                "line 1 hit {hit_line1} exceeded line 1 byte_end 5"
            );

            let hit_line2 = state
                .read_with(&vcx, |s, _| s.hit_test_point(point(probe_x, p_line2.y)))
                .expect("hit line 2");
            assert!(
                hit_line2 <= line2_cr,
                "line 2 hit {hit_line2} exceeded line 2 byte_end {line2_cr}"
            );
        }

        // Double-click at far right of line 1 & line 2 selects the last word, never empty ""
        let far_right_1 = point(far_right_x, p_line1.y);
        vcx.simulate_event(MouseDownEvent {
            position: far_right_1,
            modifiers: Modifiers::none(),
            button: MouseButton::Left,
            click_count: 2,
            first_mouse: false,
        });
        vcx.simulate_mouse_up(far_right_1, MouseButton::Left, Modifiers::none());
        assert_eq!(
            state.read_with(&vcx, |s, _| s.selected_text()).as_deref(),
            Some("alpha")
        );

        let far_right_2 = point(far_right_x, p_line2.y);
        vcx.simulate_event(MouseDownEvent {
            position: far_right_2,
            modifiers: Modifiers::none(),
            button: MouseButton::Left,
            click_count: 2,
            first_mouse: false,
        });
        vcx.simulate_mouse_up(far_right_2, MouseButton::Left, Modifiers::none());
        assert_eq!(
            state.read_with(&vcx, |s, _| s.selected_text()).as_deref(),
            Some("테스트")
        );

        // Triple-click at far right of line 1 & line 2 selects the line WITHOUT trailing \r
        vcx.simulate_event(MouseDownEvent {
            position: far_right_1,
            modifiers: Modifiers::none(),
            button: MouseButton::Left,
            click_count: 3,
            first_mouse: false,
        });
        vcx.simulate_mouse_up(far_right_1, MouseButton::Left, Modifiers::none());
        assert_eq!(
            state.read_with(&vcx, |s, _| s.selected_text()).as_deref(),
            Some("alpha")
        );

        vcx.simulate_event(MouseDownEvent {
            position: far_right_2,
            modifiers: Modifiers::none(),
            button: MouseButton::Left,
            click_count: 3,
            first_mouse: false,
        });
        vcx.simulate_mouse_up(far_right_2, MouseButton::Left, Modifiers::none());
        assert_eq!(
            state.read_with(&vcx, |s, _| s.selected_text()).as_deref(),
            Some("한글 테스트")
        );

        // Drag from far right of line 1 to far right of line 2 yields valid char boundaries with no orphan \r
        vcx.simulate_mouse_down(far_right_1, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(far_right_2, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(far_right_2, MouseButton::Left, Modifiers::none());
        let dragged = state
            .read_with(&vcx, |s, _| s.selected_text())
            .expect("dragged selection");
        assert!(
            !dragged.ends_with('\r'),
            "dragged selection has orphan CR: {dragged:?}"
        );
        assert_eq!(dragged, "\r\n한글 테스트");
    }

    #[test]
    fn test_clipboard_retry_budget_and_sequence_number_decisions() {
        assert_eq!(CLIPBOARD_MAX_RETRIES, 12);
        assert_eq!(CLIPBOARD_RETRY_DELAYS_MS.len(), 12);
        let total_ms: u64 = CLIPBOARD_RETRY_DELAYS_MS.iter().sum();
        assert!(
            (490..=560).contains(&total_ms),
            "expected ~490-530ms retry budget, got {total_ms}ms"
        );

        assert!(!clipboard_sequence_changed(100, 100));
        assert!(!clipboard_sequence_changed(100, 0));
        assert!(!clipboard_sequence_changed(0, 0));
        assert!(clipboard_sequence_changed(100, 101));
        assert!(clipboard_sequence_changed(u32::MAX, 1));

        assert_eq!(
            decide_write_retry_action("abc", Some("abc"), 10, 10, true),
            WriteRetryAction::Matched
        );
        assert_eq!(
            decide_write_retry_action("abc", None, 10, 11, true),
            WriteRetryAction::RetryReadOnly
        );
        assert_eq!(
            decide_write_retry_action("abc", Some("stale"), 10, 10, true),
            WriteRetryAction::RetryWriteAndRead
        );
        assert_eq!(
            decide_write_retry_action("abc", None, 10, 11, false),
            WriteRetryAction::RetryWriteAndRead
        );

        // Case 1: OS sequence number advances on first write, read transiently contends 3 times.
        // Write MUST only be called once (never re-triggering WM_CLIPBOARDUPDATE).
        let seq = std::cell::Cell::new(40u32);
        let mut write_calls = 0usize;
        let mut read_calls = 0usize;
        let mut slept = Vec::new();
        let (ok, read_back) = write_clipboard_with_retry_ops(
            "한국어 clip",
            true,
            &CLIPBOARD_RETRY_DELAYS_MS,
            |_| {
                write_calls += 1;
                seq.set(seq.get() + 1);
            },
            || {
                read_calls += 1;
                if read_calls >= 4 {
                    Some("한국어 clip".to_string())
                } else {
                    None
                }
            },
            || seq.get(),
            |d| slept.push(d),
        );
        assert!(ok);
        assert_eq!(read_back.as_deref(), Some("한국어 clip"));
        assert_eq!(
            write_calls, 1,
            "write must not be re-called once sequence advanced"
        );
        assert_eq!(read_calls, 4);
        assert_eq!(slept, vec![5, 10, 15]);

        // Case 2: Initial write fails (seq stays unchanged), second write succeeds (seq advances),
        // then read contends once more before succeeding without a third write.
        let seq2 = std::cell::Cell::new(70u32);
        let mut write_calls2 = 0usize;
        let mut read_calls2 = 0usize;
        let (ok2, read_back2) = write_clipboard_with_retry_ops(
            "retry write",
            true,
            &CLIPBOARD_RETRY_DELAYS_MS,
            |_| {
                write_calls2 += 1;
                if write_calls2 >= 2 {
                    seq2.set(seq2.get() + 1);
                }
            },
            || {
                read_calls2 += 1;
                if read_calls2 >= 5 {
                    Some("retry write".to_string())
                } else {
                    None
                }
            },
            || seq2.get(),
            |_| {},
        );
        assert!(ok2);
        assert_eq!(read_back2.as_deref(), Some("retry write"));
        assert_eq!(write_calls2, 2);
        assert_eq!(read_calls2, 5);

        // Case 3: All 12 retries exhausted (seq never advances, read_back stays None) -> (false, None) after 13 writes.
        let mut write_calls3 = 0usize;
        let mut read_calls3 = 0usize;
        let mut slept3 = Vec::new();
        let (ok3, read_back3) = write_clipboard_with_retry_ops(
            "exhausted",
            true,
            &CLIPBOARD_RETRY_DELAYS_MS,
            |_| {
                write_calls3 += 1;
            },
            || {
                read_calls3 += 1;
                None
            },
            || 55u32,
            |d| slept3.push(d),
        );
        assert!(!ok3);
        assert_eq!(read_back3, None);
        assert_eq!(
            write_calls3, 13,
            "expected 1 initial + 12 retry writes = 13"
        );
        assert_eq!(
            read_calls3, 25,
            "expected 1 initial + 12*(pre-check + post-write) = 25 reads"
        );
        assert_eq!(slept3.len(), CLIPBOARD_MAX_RETRIES);

        // Case 4: Third-party clipboard overwrite (`seq` 1 -> 2 with `"other"`) must NOT trap loop in RetryReadOnly;
        // subsequent retry sees `Some("other")`, re-writes `"hello"`, and recovers cleanly.
        assert_eq!(
            decide_write_retry_action("hello", Some("other"), 1, 2, true),
            WriteRetryAction::RetryWriteAndRead
        );
        let seq4 = std::cell::Cell::new(1u32);
        let clip4 = std::cell::RefCell::new(Option::<String>::None);
        let mut write_calls4 = 0usize;
        let (ok4, read_back4) = write_clipboard_with_retry_ops(
            "hello",
            true,
            &CLIPBOARD_RETRY_DELAYS_MS,
            |text| {
                write_calls4 += 1;
                if write_calls4 == 1 {
                    // Simulate third-party process overwriting clipboard right after our first write (`seq` 1 -> 2).
                    seq4.set(2);
                    *clip4.borrow_mut() = Some("other".to_string());
                } else {
                    seq4.set(seq4.get() + 1);
                    *clip4.borrow_mut() = Some(text.to_string());
                }
            },
            || clip4.borrow().clone(),
            || seq4.get(),
            |_| {},
        );
        assert!(ok4);
        assert_eq!(read_back4.as_deref(), Some("hello"));
        assert_eq!(write_calls4, 2, "must re-write after third-party overwrite");
    }

    #[test]
    fn test_win32_clipboard_diagnostics_summary_and_details() {
        let locked_diag = Win32ClipboardDiagnostics {
            last_error: Some(5),
            open_clipboard_window: None,
            clipboard_seq_before: Some(12),
            clipboard_seq_after: Some(12),
            session_locked: Some(true),
        };
        let summary = format_clipboard_failure_summary(false, false, &locked_diag);
        assert!(summary.contains("last_error=5(ERROR_ACCESS_DENIED)"));
        assert!(summary.contains("open_clipboard_window=none"));
        assert!(summary.contains("clipboard_seq=12->12"));
        assert!(summary.contains("session_locked=true"));
        assert!(summary.contains("unlock Windows workstation"));

        let owner_diag = Win32ClipboardDiagnostics {
            last_error: Some(1418),
            open_clipboard_window: Some("0x1234".to_string()),
            clipboard_seq_before: Some(12),
            clipboard_seq_after: Some(13),
            session_locked: Some(false),
        };
        let owner_summary = format_clipboard_failure_summary(true, false, &owner_diag);
        assert!(owner_summary.contains("last_error=1418"));
        assert!(owner_summary.contains("open_clipboard_window=0x1234"));
        assert!(owner_summary.contains("clipboard_seq=12->13"));
        assert!(owner_summary.contains("session_locked=false"));
        assert!(!owner_summary.contains("unlock Windows workstation"));

        let locked_with_owner_diag = Win32ClipboardDiagnostics {
            last_error: Some(5),
            open_clipboard_window: Some("0x5678".to_string()),
            clipboard_seq_before: Some(21),
            clipboard_seq_after: Some(22),
            session_locked: Some(true),
        };
        let combined_summary =
            format_clipboard_failure_summary(false, false, &locked_with_owner_diag);
        assert!(combined_summary.contains("last_error=5(ERROR_ACCESS_DENIED)"));
        assert!(combined_summary.contains("open_clipboard_window=0x5678"));
        assert!(combined_summary.contains("clipboard_seq=21->22"));
        assert!(combined_summary.contains("session_locked=true"));
        assert!(combined_summary.contains("unlock Windows workstation before running --poc-verify"));

        // Verify probe returns deterministic struct without panicking on host.
        let probed = probe_win32_clipboard_diagnostics(1, 2);
        assert_eq!(probed.clipboard_seq_before, Some(1));
        assert_eq!(probed.clipboard_seq_after, Some(2));
    }

    #[gpui_kit::test]
    fn test_live_selectable_text_check_sync_and_async_in_test_app_context(cx: &mut TestAppContext) {
        let (mut vcx, _view, state) =
            mount_selectable_text("placeholder", size(px(420.), px(240.)), cx);

        // Verify failure finalizer includes all Win32 diagnostic keys when roundtrip is false.
        let setup = vcx
            .update(prepare_live_selectable_text_check)
            .expect("setup ok");
        let fail_status = finalize_live_selectable_text_check(
            &setup, false, None, false, false, None, false, 10, 10,
        );
        assert!(!fail_status.passed);
        assert!(fail_status.details.get("last_error").is_some());
        assert!(fail_status.details.get("open_clipboard_window").is_some());
        assert_eq!(fail_status.details["clipboard_seq_before"], 10);
        assert_eq!(fail_status.details["clipboard_seq_after"], 10);
        assert!(fail_status.details.get("session_locked").is_some());
        assert!(fail_status.summary.contains("session_locked="));

        // Verify sync and async live checks pass under TestAppContext mock clipboard
        // and omit failure-only diagnostic keys on pass.
        let sync_status = vcx.update(run_live_selectable_text_check);
        assert!(sync_status.passed, "sync status failed: {sync_status:?}");
        assert!(sync_status.details.get("last_error").is_none());

        let async_slot: Rc<RefCell<Option<PocItemStatus>>> = Rc::new(RefCell::new(None));
        let async_slot_writer = Rc::clone(&async_slot);
        vcx.update(|window, cx| {
            window
                .spawn(cx, async move |async_cx: &mut AsyncWindowContext| {
                    let status = run_live_selectable_text_check_async(async_cx).await;
                    *async_slot_writer.borrow_mut() = Some(status);
                })
                .detach();
        });
        vcx.run_until_parked();
        let async_status = async_slot
            .borrow_mut()
            .take()
            .expect("async selectable_text check completed");
        assert!(async_status.passed, "async status failed: {async_status:?}");
        assert_eq!(async_status.details["partial_roundtrip_ok"], true);
        assert_eq!(async_status.details["full_roundtrip_ok"], true);
        assert!(async_status.details.get("last_error").is_none());

        // Also exercise copy_to_clipboard + read_clipboard_text_with_retry on TestAppContext.
        state.update(&mut vcx, |s, cx| s.select_all(cx));
        let copied = cx.update(|app| SelectableTextState::copy_to_clipboard(&state, app));
        assert!(copied);
        let read_back = cx.update(|app| read_clipboard_text_with_retry(Some("placeholder"), app));
        assert_eq!(read_back.as_deref(), Some("placeholder"));
    }
}
