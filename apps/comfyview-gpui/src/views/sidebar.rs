//! Resizable left sidebar view (`h_resizable` `180..=800` px persisting
//! `single_sidebar_width` / `batch_sidebar_width`, column stepper `1..=12`,
//! hosts `FilterPanel`, and renders `MasonryGrid` with `batchRange` & `checkedIndices` sync).

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::resizable::{h_resizable, resizable_panel, ResizableState};
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _};
use gpui_kit::{
    div, px, rgb, rgba, AnyElement, App, AppContext as _, Context, Entity, IntoElement,
    ParentElement, SharedString, Styled, Window,
};

use crate::elements::masonry_grid::{render_masonry_scrollbar, MasonryGrid, TileQuickAction};
use crate::masonry::{MasonryItem, MasonryState, TextureKey};
use crate::theme::{
    ACCENT_BLUE_TEXT, BORDER_DEFAULT, BORDER_SUBTLE, SOLID_BASE, SOLID_PANEL, TEXT_PRIMARY,
    TEXT_SECONDARY, TINT_INFO,
};
use crate::views::filter_panel::FilterPanelState;
use crate::views::{
    ActionSink, ContextMenuTarget, LibraryViewModel, SessionViewModel, ShellViewAction, ViewMode,
};

pub const SIDEBAR_MIN_WIDTH: f32 = 180.0;
pub const SIDEBAR_MAX_WIDTH: f32 = 800.0;
pub const SIDEBAR_DEFAULT_WIDTH: f32 = 288.0;

pub type TileMissCallback =
    Rc<dyn Fn(usize, &MasonryItem, TextureKey, &mut Window, &mut App) + 'static>;

#[inline]
pub fn clamp_sidebar_width(width: f32) -> f32 {
    if !width.is_finite() {
        SIDEBAR_DEFAULT_WIDTH
    } else {
        width.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH)
    }
}

#[inline]
pub fn clamp_column_count(cols: usize) -> usize {
    cols.clamp(1, 12)
}

/// Reusable `- N +` column stepper (`1..=12`) shared by Sidebar and Triage views.
pub fn render_column_stepper(
    id_prefix: &'static str,
    mode: ViewMode,
    columns: usize,
    on_action: ActionSink,
) -> gpui_kit::Div {
    let cols = clamp_column_count(columns);
    let on_minus = on_action.clone();
    let on_plus = on_action;
    let minus_id = format!("{id_prefix}-cols-minus");
    let plus_id = format!("{id_prefix}-cols-plus");

    div()
        .flex()
        .items_center()
        .gap_1()
        .px_1p5()
        .py_0p5()
        .rounded_md()
        .bg(rgb(SOLID_BASE))
        .border_1()
        .border_color(rgba(BORDER_DEFAULT))
        .child(
            Button::new(SharedString::from(minus_id))
                .xsmall()
                .ghost()
                .icon(Icon::new(IconName::Minus))
                .disabled(cols <= 1)
                .tooltip("Fewer columns")
                .on_click(move |_, window, cx| {
                    on_minus(
                        ShellViewAction::SetColumns(mode, cols.saturating_sub(1).max(1)),
                        window,
                        cx,
                    );
                }),
        )
        .child(
            div()
                .w(px(20.0))
                .text_xs()
                .font_weight(gpui_kit::FontWeight::BOLD)
                .text_color(rgb(TEXT_PRIMARY))
                .flex()
                .justify_center()
                .child(SharedString::from(cols.to_string())),
        )
        .child(
            Button::new(SharedString::from(plus_id))
                .xsmall()
                .ghost()
                .icon(Icon::new(IconName::Plus))
                .disabled(cols >= 12)
                .tooltip("More columns")
                .on_click(move |_, window, cx| {
                    on_plus(
                        ShellViewAction::SetColumns(mode, (cols + 1).min(12)),
                        window,
                        cx,
                    );
                }),
        )
}

/// Persistent entity state for the resizable left Sidebar + FilterPanel + Masonry strip.
pub struct SidebarPanel {
    pub filter_panel: Entity<FilterPanelState>,
    pub masonry_state: Rc<RefCell<MasonryState>>,
    pub resizable_state: Entity<ResizableState>,
    pub mode: ViewMode,
    pub single_width: f32,
    pub batch_width: f32,
    pub columns: usize,
    on_action: ActionSink,
    on_tile_miss: Option<TileMissCallback>,
}

impl SidebarPanel {
    pub fn new(
        on_action: ActionSink,
        masonry_state: Rc<RefCell<MasonryState>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter_action = on_action.clone();
        let filter_panel = cx.new(|cx| FilterPanelState::new(filter_action, window, cx));
        let resizable_state = cx.new(|_| ResizableState::default());

        Self {
            filter_panel,
            masonry_state,
            resizable_state,
            mode: ViewMode::Single,
            single_width: SIDEBAR_DEFAULT_WIDTH,
            batch_width: SIDEBAR_DEFAULT_WIDTH,
            columns: 2,
            on_action,
            on_tile_miss: None,
        }
    }

    pub fn set_on_tile_miss(&mut self, cb: TileMissCallback) {
        self.on_tile_miss = Some(cb);
    }

    pub fn width_for(&self, mode: ViewMode) -> f32 {
        match mode {
            ViewMode::Batch => clamp_sidebar_width(self.batch_width),
            _ => clamp_sidebar_width(self.single_width),
        }
    }

    pub fn set_width_for(&mut self, mode: ViewMode, width: f32) {
        let clamped = clamp_sidebar_width(width);
        match mode {
            ViewMode::Batch => self.batch_width = clamped,
            _ => self.single_width = clamped,
        }
    }

    /// Synchronize library items, `current_index`, `checked_indices`, `batch_range`, and column count
    /// into the sidebar's [`MasonryState`] and [`FilterPanelState`].
    pub fn sync_state(
        &mut self,
        lib: &LibraryViewModel,
        session: &SessionViewModel,
        folder_epoch: u64,
        is_searching: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mode = lib.view_mode;
        self.single_width = clamp_sidebar_width(session.single_sidebar_width);
        self.batch_width = clamp_sidebar_width(session.batch_sidebar_width);
        self.columns = clamp_column_count(session.columns_for(lib.view_mode));

        let items: Vec<MasonryItem> = lib
            .images
            .iter()
            .enumerate()
            .map(|(ix, dto)| {
                let mut item = dto.to_stable_masonry_item(0x3b82f6);
                item.checked = lib.checked_indices.contains(&ix);
                item
            })
            .collect();

        {
            let mut ms = self.masonry_state.borrow_mut();
            ms.set_triage_mode(false);
            ms.show_hover_actions = true;
            ms.set_cols(self.columns);
            ms.set_items(items, Some(folder_epoch));
            let current = if lib.images.is_empty() {
                None
            } else {
                Some(lib.current_index.min(lib.images.len() - 1))
            };
            ms.set_current_index(current);
            ms.set_batch_range(lib.batch_range);
            let checked: HashSet<usize> = lib.checked_indices.iter().copied().collect();
            ms.selected_indices = checked;
        }

        self.filter_panel.update(cx, |fp, cx| {
            fp.sync_from_state(
                session.folder_path.clone(),
                session.sort_method,
                session.recursive,
                lib.images.len(),
                is_searching,
                window,
                cx,
            );
        });
        cx.notify();
    }

    /// Render only the sidebar body (FilterPanel + Library View header + MasonryGrid strip).
    pub fn render_sidebar_pane(
        &mut self,
        lib: &LibraryViewModel,
        folder_path: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let mode = lib.view_mode;
        let checked_count = lib.checked_indices.len();
        let on_clear_checks = self.on_action.clone();
        let on_click = self.on_action.clone();
        let on_ctx = self.on_action.clone();
        let on_quick = self.on_action.clone();
        let on_cols = self.on_action.clone();

        let filter_el = self.filter_panel.update(cx, |fp, cx| {
            fp.render_panel(folder_path, lib.images.len(), window, cx)
        });

        let mut grid = MasonryGrid::new("sidebar-masonry-grid", Rc::clone(&self.masonry_state))
            .on_tile_click(move |idx, click_count, modifiers, window, cx| {
                if modifiers.shift {
                    on_click(ShellViewAction::SelectCheckRange(idx), window, cx);
                } else if modifiers.control {
                    on_click(ShellViewAction::ToggleCheck(idx), window, cx);
                } else if click_count >= 2 {
                    on_click(ShellViewAction::OpenSingleAt(idx), window, cx);
                } else {
                    on_click(ShellViewAction::SelectImage(idx), window, cx);
                }
            })
            .on_tile_context_menu(move |idx, item, pos, window, cx| {
                on_ctx(
                    ShellViewAction::OpenContextMenu {
                        target: ContextMenuTarget::GridTile {
                            index: idx,
                            path: item.path.clone(),
                        },
                        position: pos,
                    },
                    window,
                    cx,
                );
            })
            .on_quick_action(move |_, item, act, window, cx| {
                let paths = vec![item.path.clone()];
                match act {
                    TileQuickAction::Keep => {
                        on_quick(ShellViewAction::KeepTargets(paths), window, cx);
                    }
                    TileQuickAction::Trash => {
                        on_quick(ShellViewAction::TrashTargets(paths), window, cx);
                    }
                }
            });

        if let Some(miss_cb) = self.on_tile_miss.as_ref() {
            let cb = Rc::clone(miss_cb);
            grid = grid.on_tile_miss(move |idx, item, key, window, cx| {
                cb(idx, item, key, window, cx);
            });
        }

        let mut list_header = div()
            .w_full()
            .px_3()
            .py_2()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .bg(rgb(SOLID_PANEL))
            .border_b_1()
            .border_color(rgba(BORDER_SUBTLE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::BOLD)
                            .text_color(rgb(TEXT_SECONDARY))
                            .child("LIBRARY"),
                    )
                    .child(render_column_stepper(
                        "sidebar",
                        mode,
                        self.columns,
                        on_cols,
                    )),
            );

        if checked_count > 0 {
            list_header = list_header.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_0p5()
                    .rounded_full()
                    .bg(rgb(TINT_INFO))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::BOLD)
                            .text_color(rgb(ACCENT_BLUE_TEXT))
                            .child(SharedString::from(format!("{checked_count} selected"))),
                    )
                    .child(
                        Button::new("sidebar-clear-checks")
                            .xsmall()
                            .ghost()
                            .icon(Icon::new(IconName::Close))
                            .tooltip("Clear selection")
                            .on_click(move |_, window, cx| {
                                on_clear_checks(ShellViewAction::SetAllChecked(false), window, cx);
                            }),
                    ),
            );
        }

        let scroll_handle = self.masonry_state.borrow().scroll_handle.clone();

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(SOLID_PANEL))
            .border_r_1()
            .border_color(rgba(BORDER_DEFAULT))
            .overflow_hidden()
            .child(filter_el)
            .child(list_header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .bg(rgb(SOLID_BASE))
                    .child(grid)
                    .child(render_masonry_scrollbar(
                        "sidebar-masonry-scrollbar",
                        "sidebar-masonry-scrollbar",
                        &scroll_handle,
                    )),
            )
    }

    /// Wrap the sidebar pane alongside `main_content` inside `gpui_component::resizable::h_resizable`
    /// (`180..=800` px) and persist resize changes via `ShellViewAction::SidebarResized`.
    pub fn render_with_main_content(
        &mut self,
        group_id: &'static str,
        lib: &LibraryViewModel,
        folder_path: Option<&str>,
        main_content: AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mode = lib.view_mode;
        let width = self.width_for(mode);
        let sidebar_pane = self.render_sidebar_pane(lib, folder_path, window, cx);
        let on_resize_action = self.on_action.clone();
        let entity = cx.entity().clone();

        h_resizable(group_id)
            .with_state(&self.resizable_state)
            .on_resize(move |res_state, window, cx| {
                if let Some(&first_w) = res_state.read(cx).sizes().first() {
                    let next_w = clamp_sidebar_width(f32::from(first_w));
                    let changed = entity.update(cx, |this, _| {
                        let prev = this.width_for(mode);
                        if (prev - next_w).abs() >= 1.0 {
                            this.set_width_for(mode, next_w);
                            true
                        } else {
                            false
                        }
                    });
                    if changed {
                        on_resize_action(
                            ShellViewAction::SidebarResized {
                                mode,
                                width: next_w,
                            },
                            window,
                            cx,
                        );
                    }
                }
            })
            .child(
                resizable_panel()
                    .size(px(width))
                    .size_range(px(SIDEBAR_MIN_WIDTH)..px(SIDEBAR_MAX_WIDTH))
                    .fixed()
                    .child(sidebar_pane),
            )
            .child(resizable_panel().child(main_content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_sidebar_width_and_column_clamping() {
        assert_eq!(clamp_sidebar_width(50.0), SIDEBAR_MIN_WIDTH);
        assert_eq!(clamp_sidebar_width(900.0), SIDEBAR_MAX_WIDTH);
        assert_eq!(clamp_sidebar_width(f32::NAN), SIDEBAR_DEFAULT_WIDTH);
        assert_eq!(clamp_sidebar_width(320.0), 320.0);

        assert_eq!(clamp_column_count(0), 1);
        assert_eq!(clamp_column_count(15), 12);
        assert_eq!(clamp_column_count(4), 4);
    }
}
