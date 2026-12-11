//! `Triage` top-level view (ex-`Peaking`): wide virtualized `MasonryGrid`
//! (`peaking_columns` `1..=12`), right `Inspector` hidden, `Select All` / `Unselect All`,
//! `ColumnStepper`, `SortMethod` `Select`, checked counter, rapid `Keep` / `Trash` (or `Delete`
//! in `_Trash`) / `Undo` (`Ctrl+Z`), `Space` check toggle, click check+focus, double-click -> `Single`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_kit::component::{Disableable as _, Icon, IconName, IndexPath, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::{
    div, px, rgb, rgba, Context, Entity, ParentElement, SharedString, Styled, Subscription, Window,
};

use crate::elements::masonry_grid::{render_masonry_scrollbar, MasonryGrid, TileQuickAction};
use crate::masonry::{MasonryItem, MasonryState};
use crate::theme::{
    ACCENT_BLUE, ACCENT_BLUE_TEXT, ACCENT_GREEN_TEXT, ACCENT_RED_TEXT, BORDER_DEFAULT,
    BORDER_SUBTLE, SOLID_BASE, SOLID_CANVAS, SOLID_PANEL, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
    TINT_DANGER, TINT_INFO, TINT_SUCCESS,
};
use crate::views::filter_panel::SortSelectOption;
use crate::views::inspector::is_inspector_visible;
use crate::views::sidebar::{clamp_column_count, render_column_stepper, TileMissCallback};
use crate::views::{
    render_empty_stage_state, resolve_empty_state, ActionSink, ContextMenuTarget, LibraryViewModel,
    SearchFilterState, SessionViewModel, ShellViewAction, SortMethod, ViewMode,
};

/// Resolve file-action target paths for `Triage` (`checked_indices` else `[current_index]`).
pub fn resolve_triage_targets(lib: &LibraryViewModel) -> Vec<String> {
    lib.resolve_action_target_indices_for_mode(ViewMode::Triage)
        .into_iter()
        .filter_map(|ix| lib.images.get(ix).map(|it| it.path.clone()))
        .collect()
}

/// Button label matching `AppHeader.tsx:277` (`Delete` inside `_Trash`, else `Trash`).
#[inline]
pub fn trash_button_label(is_trash_folder: bool) -> &'static str {
    if is_trash_folder {
        "Delete"
    } else {
        "Trash"
    }
}

/// Verify Triage hides the right Inspector (`ViewMode::Triage` -> `false`).
#[inline]
pub fn triage_shows_inspector() -> bool {
    is_inspector_visible(ViewMode::Triage)
}

fn build_sort_options() -> Vec<SortSelectOption> {
    SortMethod::ALL
        .iter()
        .map(|&m| SortSelectOption {
            value: m,
            label: SharedString::from(m.label()),
        })
        .collect()
}

/// Persistent entity state for the wide virtualized `Triage` view.
pub struct TriagePanel {
    pub masonry_state: Rc<RefCell<MasonryState>>,
    pub sort_select: Entity<SelectState<SearchableVec<SortSelectOption>>>,
    pub columns: usize,
    pub sort_method: SortMethod,
    pub recursive: bool,
    folder_path: Option<String>,
    filter_snapshot: SearchFilterState,
    on_action: ActionSink,
    on_tile_miss: Option<TileMissCallback>,
    _sort_sub: Subscription,
}

impl TriagePanel {
    pub fn new(
        on_action: ActionSink,
        masonry_state: Rc<RefCell<MasonryState>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sort_opts = build_sort_options();
        let default_ix = sort_opts
            .iter()
            .position(|o| o.value == SortMethod::NameAsc)
            .unwrap_or(0);
        let sort_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(sort_opts),
                Some(IndexPath::default().row(default_ix)),
                window,
                cx,
            )
        });

        let _sort_sub = cx.subscribe_in(
            &sort_select,
            window,
            |this: &mut Self, _, ev: &SelectEvent<SearchableVec<SortSelectOption>>, window, cx| {
                let SelectEvent::Confirm(sort_opt) = ev;
                if let Some(sort) = sort_opt {
                    this.sort_method = *sort;
                    (this.on_action)(
                        ShellViewAction::ApplySearch {
                            query: this.filter_snapshot.query.clone(),
                            model: this.filter_snapshot.selected_model.clone(),
                            sampler: this.filter_snapshot.selected_sampler.clone(),
                            sort_method: *sort,
                            recursive: this.recursive,
                            search_library_folders: this.filter_snapshot.search_library_folders,
                        },
                        window,
                        cx,
                    );
                    cx.notify();
                }
            },
        );

        Self {
            masonry_state,
            sort_select,
            columns: 4,
            sort_method: SortMethod::NameAsc,
            recursive: false,
            folder_path: None,
            filter_snapshot: SearchFilterState::default(),
            on_action,
            on_tile_miss: None,
            _sort_sub,
        }
    }

    pub fn set_on_tile_miss(&mut self, cb: TileMissCallback) {
        self.on_tile_miss = Some(cb);
    }

    pub fn sync_state(
        &mut self,
        lib: &LibraryViewModel,
        session: &SessionViewModel,
        filter: &SearchFilterState,
        folder_epoch: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.columns = clamp_column_count(session.columns_for(ViewMode::Triage));
        self.recursive = session.recursive;
        self.folder_path = session.folder_path.clone();
        self.filter_snapshot = filter.clone();
        if self.sort_method != session.sort_method {
            self.sort_method = session.sort_method;
            let sort = session.sort_method;
            self.sort_select.update(cx, |s, cx| {
                s.set_selected_value(&sort, window, cx);
            });
        }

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
            ms.set_triage_mode(true);
            ms.show_hover_actions = true;
            ms.set_cols(self.columns);
            ms.set_items(items, Some(folder_epoch));
            let current = if lib.images.is_empty() {
                None
            } else {
                Some(lib.current_index.min(lib.images.len() - 1))
            };
            ms.set_current_index(current);
            ms.set_batch_range(None);
            let checked: HashSet<usize> = lib.checked_indices.iter().copied().collect();
            ms.selected_indices = checked;
        }
        cx.notify();
    }

    /// Render the full-width `Triage` view (right `Inspector` is intentionally never rendered here).
    pub fn render_triage(
        &mut self,
        lib: &LibraryViewModel,
        is_trash_folder: bool,
        can_undo: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let total = lib.images.len();
        let checked_count = lib.checked_indices.len();
        let all_checked = total > 0 && checked_count == total;
        let target_count = lib.action_target_count_for_mode(ViewMode::Triage);
        let has_targets = target_count > 0;
        let trash_word = trash_button_label(is_trash_folder);

        let on_select_all = self.on_action.clone();
        let on_keep = self.on_action.clone();
        let on_trash = self.on_action.clone();
        let on_undo = self.on_action.clone();

        let top_bar = div()
            .w_full()
            .px_4()
            .py_2p5()
            .bg(rgb(SOLID_PANEL))
            .border_b_1()
            .border_color(rgba(BORDER_DEFAULT))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::BOLD)
                            .text_color(rgb(TEXT_PRIMARY))
                            .child("TRIAGE"),
                    )
                    .child(
                        Button::new("triage-select-all")
                            .xsmall()
                            .secondary()
                            .when(all_checked, |b| {
                                b.bg(rgb(TINT_INFO))
                                    .border_1()
                                    .border_color(rgb(ACCENT_BLUE))
                                    .text_color(rgb(TEXT_PRIMARY))
                            })
                            .label(if all_checked {
                                "Unselect All"
                            } else {
                                "Select All"
                            })
                            .disabled(total == 0)
                            .on_click(move |_, window, cx| {
                                on_select_all(
                                    ShellViewAction::SetAllChecked(!all_checked),
                                    window,
                                    cx,
                                );
                            }),
                    )
                    .child(render_column_stepper(
                        "triage",
                        ViewMode::Triage,
                        self.columns,
                        self.on_action.clone(),
                    ))
                    .child(
                        div()
                            .w(px(150.0))
                            .child(Select::new(&self.sort_select).xsmall()),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .bg(if checked_count > 0 {
                                rgb(TINT_INFO)
                            } else {
                                rgb(SOLID_BASE)
                            })
                            .border_1()
                            .border_color(rgba(BORDER_SUBTLE))
                            .text_xs()
                            .text_color(if checked_count > 0 {
                                rgb(ACCENT_BLUE_TEXT)
                            } else {
                                rgb(TEXT_SECONDARY)
                            })
                            .child(SharedString::from(format!(
                                "{checked_count} / {total} Selected"
                            ))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child("Space: Check · Double-click: Single"),
                    )
                    .child(
                        Button::new("triage-undo")
                            .xsmall()
                            .ghost()
                            .icon(Icon::new(IconName::Undo2))
                            .label("Undo")
                            .disabled(!can_undo)
                            .tooltip("Undo last move (Ctrl+Z)")
                            .on_click(move |_, window, cx| {
                                on_undo(ShellViewAction::UndoLastMove, window, cx);
                            }),
                    )
                    .child(
                        Button::new("triage-keep")
                            .xsmall()
                            .ghost()
                            .icon(Icon::new(IconName::Check))
                            .label(format!("Keep ({target_count})"))
                            .disabled(!has_targets)
                            .tooltip("Move to _Keep (Ctrl+Z to undo)")
                            .bg(rgb(TINT_SUCCESS))
                            .text_color(rgb(ACCENT_GREEN_TEXT))
                            .on_click(move |_, window, cx| {
                                on_keep(
                                    ShellViewAction::KeepActiveTargets(Some(ViewMode::Triage)),
                                    window,
                                    cx,
                                );
                            }),
                    )
                    .child(
                        Button::new("triage-trash")
                            .xsmall()
                            .ghost()
                            .icon(Icon::new(IconName::Delete))
                            .label(format!("{trash_word} ({target_count})"))
                            .disabled(!has_targets)
                            .tooltip(if is_trash_folder {
                                "Delete permanently (confirmation required)"
                            } else {
                                "Move to _Trash (Ctrl+Z to undo)"
                            })
                            .bg(rgb(TINT_DANGER))
                            .text_color(rgb(ACCENT_RED_TEXT))
                            .on_click(move |_, window, cx| {
                                on_trash(
                                    ShellViewAction::TrashActiveTargets(Some(ViewMode::Triage)),
                                    window,
                                    cx,
                                );
                            }),
                    ),
            );

        let on_click = self.on_action.clone();
        let on_ctx = self.on_action.clone();
        let on_quick = self.on_action.clone();

        let mut grid = MasonryGrid::new("triage-masonry-grid", Rc::clone(&self.masonry_state))
            .on_tile_click(move |idx, click_count, modifiers, window, cx| {
                if modifiers.shift {
                    on_click(ShellViewAction::SelectCheckRange(idx), window, cx);
                } else if click_count >= 2 {
                    on_click(ShellViewAction::OpenSingleAt(idx), window, cx);
                } else {
                    on_click(ShellViewAction::SelectImage(idx), window, cx);
                    on_click(ShellViewAction::ToggleCheck(idx), window, cx);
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

        let body = if total == 0 {
            let spec = resolve_empty_state(
                self.folder_path.as_deref(),
                lib.has_active_filter,
                ViewMode::Triage,
            );
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .bg(rgb(SOLID_CANVAS))
                .child(render_empty_stage_state(
                    "triage",
                    spec,
                    self.on_action.clone(),
                ))
        } else {
            let scroll_handle = self.masonry_state.borrow().scroll_handle.clone();
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .bg(rgb(SOLID_CANVAS))
                .p_2()
                .child(grid)
                .child(render_masonry_scrollbar(
                    "triage-masonry-scrollbar",
                    "triage-masonry-scrollbar",
                    &scroll_handle,
                ))
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(SOLID_CANVAS))
            .overflow_hidden()
            .child(top_bar)
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::ImageItemDto;

    #[test]
    fn view_triage_target_resolution_and_inspector_hidden() {
        assert!(!triage_shows_inspector());
        assert_eq!(trash_button_label(false), "Trash");
        assert_eq!(trash_button_label(true), "Delete");

        let mut lib = LibraryViewModel {
            view_mode: ViewMode::Triage,
            images: (0..4)
                .map(|i| ImageItemDto {
                    path: format!("C:/triage/{i}.png"),
                    name: format!("{i}.png"),
                    mtime: i as u64,
                    size: 100,
                    width: 512,
                    height: 512,
                    batch_key: 1,
                })
                .collect(),
            current_index: 2,
            batch_range: Some((0, 3)),
            ..Default::default()
        };

        // Triage ignores batch_range and falls back to [current_index] when nothing is checked.
        assert_eq!(resolve_triage_targets(&lib), vec!["C:/triage/2.png"]);

        lib.checked_indices.insert(0);
        lib.checked_indices.insert(3);
        assert_eq!(
            resolve_triage_targets(&lib),
            vec!["C:/triage/0.png", "C:/triage/3.png"]
        );
    }
}
