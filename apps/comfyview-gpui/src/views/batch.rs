//! `Batch` top-level view: `compute_batch_map` / `batch_range_for_index` from `DB::get_batch_keys`,
//! Left `Sidebar` (w/ `batchRange` highlight) + Center `batch_key` grouped tile grid
//! (`grid_cols = ceil(sqrt(N))`, `contain` fit) + Right `Inspector`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::{
    canvas, div, point, px, rgb, rgba, App, Corners, Entity, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, ParentElement, SharedString, Styled, Window,
};

use comfy_core::db::DbState;

use crate::elements::contain_rect;
use crate::masonry::MasonryState;
use crate::theme::{
    ACCENT_BLUE, ACCENT_BLUE_LIGHT, ACCENT_BLUE_TEXT, ACCENT_GREEN_TEXT, ACCENT_RED_TEXT,
    BORDER_DEFAULT, BORDER_SUBTLE, SOLID_BASE, SOLID_CANVAS, SOLID_CARD, SOLID_PANEL, TEXT_PRIMARY,
    TEXT_SECONDARY, TINT_DANGER, TINT_INFO, TINT_SUCCESS,
};
use crate::views::inspector::{is_inspector_visible, InspectorPanel};
use crate::views::sidebar::{SidebarPanel, TileMissCallback};
use crate::views::{
    bidi_ltr_path, render_empty_stage_state, resolve_empty_state, ActionSink, ContextMenuTarget,
    FolderActionKind, ImageItemDto, LibraryViewModel, ShellViewAction, ViewMode,
};

/// Group contiguous images sharing a non-zero `batch_key` (`useBatchMap.ts:50-61`).
/// Items with `batch_key == 0` are treated as singletons `(i, i)`.
pub fn compute_batch_map(keys: &[u32]) -> HashMap<usize, (usize, usize)> {
    let mut map = HashMap::with_capacity(keys.len());
    let mut i = 0;
    while i < keys.len() {
        let start = i;
        let key = keys[i];
        let mut end = i;
        if key != 0 {
            while end + 1 < keys.len() && keys[end + 1] == key {
                end += 1;
            }
        }
        for k in start..=end {
            map.insert(k, (start, end));
        }
        i = end + 1;
    }
    map
}

/// Compute contiguous batch map directly from [`ImageItemDto`] items (`batch_key != 0`).
pub fn compute_batch_map_from_items(items: &[ImageItemDto]) -> HashMap<usize, (usize, usize)> {
    let keys: Vec<u32> = items.iter().map(|it| it.batch_key as u32).collect();
    compute_batch_map(&keys)
}

/// Query `comfy_core::db::DB::get_batch_keys` for `paths` and return the contiguous batch map.
pub fn compute_batch_map_from_db(
    db: &DbState,
    paths: &[String],
) -> Result<HashMap<usize, (usize, usize)>, String> {
    let keys = db.read(|conn| conn.get_batch_keys(paths).map_err(|e| e.to_string()))?;
    Ok(compute_batch_map(&keys))
}

/// Resolve `(start, end)` batch bounds for `index` within `0..total_len`.
pub fn batch_range_for_index(
    batch_map: &HashMap<usize, (usize, usize)>,
    index: usize,
    total_len: usize,
) -> Option<(usize, usize)> {
    if total_len == 0 || index >= total_len {
        return None;
    }
    if let Some(&(lo, hi)) = batch_map.get(&index) {
        let clamped_lo = lo.min(hi).min(total_len - 1);
        let clamped_hi = lo.max(hi).min(total_len - 1);
        Some((clamped_lo, clamped_hi))
    } else {
        Some((index, index))
    }
}

/// Resolve file-action target paths for `Batch` actions (`Keep` / `Trash` / `Move to NAS`):
/// `checked_indices` -> `batch_range` -> `[current_index]`.
pub fn resolve_batch_targets(lib: &LibraryViewModel) -> Vec<String> {
    let mut view_lib = lib.clone();
    view_lib.view_mode = ViewMode::Batch;
    if view_lib.batch_range.is_none() {
        view_lib.batch_range = batch_range_for_index(
            &view_lib.batch_map,
            view_lib.current_index,
            view_lib.images.len(),
        );
    }
    view_lib
        .resolve_action_targets()
        .into_iter()
        .filter_map(|ix| view_lib.images.get(ix).map(|it| it.path.clone()))
        .collect()
}

/// Compute `ceil(sqrt(N))` grid columns matching `ZoomPanViewer.tsx:288`.
#[inline]
pub fn batch_grid_cols(count: usize) -> usize {
    (count.max(1) as f64).sqrt().ceil() as usize
}

/// Render the center `batch_key` grouped tile grid stage (`ceil(sqrt(N))` columns).
#[allow(clippy::too_many_arguments)]
pub fn render_batch_stage(
    lib: &LibraryViewModel,
    folder_path: Option<&str>,
    masonry_state: &Rc<RefCell<MasonryState>>,
    is_trash_folder: bool,
    on_tile_miss: Option<&TileMissCallback>,
    on_action: ActionSink,
    _window: &mut Window,
    _cx: &mut App,
) -> gpui_kit::Div {
    let active_range = lib
        .batch_range
        .or_else(|| batch_range_for_index(&lib.batch_map, lib.current_index, lib.images.len()));

    let target_paths = resolve_batch_targets(lib);
    let has_targets = !target_paths.is_empty();

    let batch_indices: Vec<usize> = match active_range {
        Some((lo, hi)) if !lib.images.is_empty() => {
            let start = lo.min(hi).min(lib.images.len() - 1);
            let end = lo.max(hi).min(lib.images.len() - 1);
            (start..=end).collect()
        }
        _ => Vec::new(),
    };

    let cols = batch_grid_cols(batch_indices.len());
    let range_label = match active_range {
        Some((lo, hi)) if !batch_indices.is_empty() => {
            if lo == hi {
                format!("Single Item #{}", lo + 1)
            } else {
                format!(
                    "Batch #{}-#{} ({} images)",
                    lo + 1,
                    hi + 1,
                    batch_indices.len()
                )
            }
        }
        _ => "No Batch Selected".to_string(),
    };

    let on_keep = on_action.clone();
    let on_trash = on_action.clone();
    let on_nas = on_action.clone();
    let keep_paths = target_paths.clone();
    let trash_paths = target_paths.clone();

    let top_bar = div()
        .w_full()
        .px_4()
        .py_2p5()
        .bg(rgb(SOLID_PANEL))
        .border_b_1()
        .border_color(rgba(BORDER_SUBTLE))
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::BOLD)
                        .text_color(rgb(TEXT_PRIMARY))
                        .child(SharedString::from(range_label)),
                )
                .when(!lib.checked_indices.is_empty(), |el| {
                    el.child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .bg(rgb(TINT_INFO))
                            .text_xs()
                            .text_color(rgb(ACCENT_BLUE_TEXT))
                            .child(SharedString::from(format!(
                                "{} checked",
                                lib.checked_indices.len()
                            ))),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Button::new("batch-keep-btn")
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(IconName::Check))
                        .label(format!("Keep ({})", target_paths.len()))
                        .disabled(!has_targets)
                        .bg(rgb(TINT_SUCCESS))
                        .text_color(rgb(ACCENT_GREEN_TEXT))
                        .on_click(move |_, window, cx| {
                            on_keep(ShellViewAction::KeepTargets(keep_paths.clone()), window, cx);
                        }),
                )
                .child(
                    Button::new("batch-trash-btn")
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(IconName::Delete))
                        .label(if is_trash_folder {
                            format!("Delete ({})", target_paths.len())
                        } else {
                            format!("Trash ({})", target_paths.len())
                        })
                        .disabled(!has_targets)
                        .bg(rgb(TINT_DANGER))
                        .text_color(rgb(ACCENT_RED_TEXT))
                        .on_click(move |_, window, cx| {
                            on_trash(
                                ShellViewAction::TrashTargets(trash_paths.clone()),
                                window,
                                cx,
                            );
                        }),
                )
                .child(
                    Button::new("batch-nas-btn")
                        .xsmall()
                        .secondary()
                        .icon(Icon::new(IconName::Folder))
                        .label("Move to NAS…")
                        .disabled(!has_targets)
                        .on_click(move |_, window, cx| {
                            on_nas(
                                ShellViewAction::TriggerFolderAction(FolderActionKind::MoveToNas),
                                window,
                                cx,
                            );
                        }),
                ),
        );

    let mut stage = div()
        .flex_1()
        .h_full()
        .min_w_0()
        .flex()
        .flex_col()
        .bg(rgb(SOLID_CANVAS))
        .overflow_hidden()
        .child(top_bar);

    if batch_indices.is_empty() {
        let spec = resolve_empty_state(folder_path, lib.has_active_filter, ViewMode::Batch);
        return stage.child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(render_empty_stage_state("batch", spec, on_action)),
        );
    }

    let mut grid_rows = div()
        .id("batch-grid-scroll")
        .flex_1()
        .min_h_0()
        .p_4()
        .overflow_y_scrollbar()
        .flex()
        .flex_col()
        .gap_3();

    let rows_count = batch_indices.len().div_ceil(cols.max(1));
    let min_tile_h = if rows_count <= 1 {
        360.0
    } else if rows_count == 2 {
        260.0
    } else {
        190.0
    };

    for row_indices in batch_indices.chunks(cols.max(1)) {
        let mut row_el = div().w_full().flex().items_stretch().gap_3();
        for &idx in row_indices {
            let Some(item) = lib.images.get(idx) else {
                continue;
            };
            let is_current = idx == lib.current_index;
            let is_checked = lib.checked_indices.contains(&idx);
            let item_path = item.path.clone();
            let item_name = bidi_ltr_path(&item.name);

            let (cached_tex, m_item, tex_key) = {
                let mut ms = masonry_state.borrow_mut();
                let target_size = ms.target_size;
                let m_item = ms
                    .items
                    .get(idx)
                    .cloned()
                    .unwrap_or_else(|| item.to_masonry_item(idx as u64 + 1, 0x3b82f6));
                let key = m_item.texture_key(target_size);
                let cached = ms.texture_cache.get(&key);
                (cached, m_item, key)
            };

            let ms_for_canvas = Rc::clone(masonry_state);
            let miss_cb = on_tile_miss.cloned();
            let nat_w = item.width.max(1);
            let nat_h = item.height.max(1);

            let tile_canvas = canvas(
                move |_, _, _| {},
                move |bounds, _, window, cx| {
                    if let Some(ref img) = cached_tex {
                        let dest = contain_rect(bounds, nat_w, nat_h);
                        let _ = window.paint_image(
                            bounds,
                            dest,
                            Corners::all(px(8.0)),
                            img.clone(),
                            0,
                            false,
                        );
                    } else {
                        window.paint_quad(gpui_kit::fill(bounds, rgb(SOLID_BASE)));
                        if let Some(ref cb) = miss_cb {
                            cb(idx, &m_item, tex_key, window, cx);
                        } else {
                            let _ = &ms_for_canvas;
                        }
                    }
                },
            )
            .size_full();

            let on_tile_left = on_action.clone();
            let on_tile_right = on_action.clone();
            let right_path = item_path.clone();

            let tile = div()
                .id(("batch-tile", idx))
                .relative()
                .flex_1()
                .min_w_0()
                .min_h(px(min_tile_h))
                .rounded_xl()
                .overflow_hidden()
                .cursor_pointer()
                .bg(rgb(SOLID_CARD))
                .border_2()
                .border_color(if is_current {
                    rgb(ACCENT_BLUE_LIGHT)
                } else if is_checked {
                    rgb(ACCENT_BLUE)
                } else {
                    rgba(BORDER_DEFAULT)
                })
                .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
                    if ev.modifiers.control || ev.modifiers.shift {
                        on_tile_left(ShellViewAction::ToggleCheck(idx), window, cx);
                    } else if ev.click_count >= 2 {
                        on_tile_left(ShellViewAction::OpenSingleAt(idx), window, cx);
                    } else {
                        on_tile_left(ShellViewAction::SelectImage(idx), window, cx);
                    }
                    cx.stop_propagation();
                })
                .on_mouse_down(
                    MouseButton::Right,
                    move |ev: &MouseDownEvent, window, cx| {
                        on_tile_right(
                            ShellViewAction::OpenContextMenu {
                                target: ContextMenuTarget::GridTile {
                                    index: idx,
                                    path: right_path.clone(),
                                },
                                position: ev.position,
                            },
                            window,
                            cx,
                        );
                        cx.stop_propagation();
                    },
                )
                .child(tile_canvas)
                .child(
                    div()
                        .absolute()
                        .bottom(px(8.0))
                        .left(px(8.0))
                        .right(px(8.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .bg(rgba(0x0a0a0acc))
                                .text_xs()
                                .text_color(rgb(TEXT_SECONDARY))
                                .overflow_hidden()
                                .child(SharedString::from(item_name)),
                        )
                        .when(is_checked, |el| {
                            el.child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_full()
                                    .bg(rgb(ACCENT_BLUE))
                                    .text_xs()
                                    .font_weight(gpui_kit::FontWeight::BOLD)
                                    .text_color(rgb(0xffffff))
                                    .child("✓"),
                            )
                        }),
                );

            row_el = row_el.child(tile);
        }

        // Pad incomplete final row so tile widths stay uniform.
        let rem = cols.max(1).saturating_sub(row_indices.len());
        for _ in 0..rem {
            row_el = row_el.child(div().flex_1().min_w_0());
        }

        grid_rows = grid_rows.child(row_el);
    }

    stage = stage.child(grid_rows);
    let _ = point(px(0.0), px(0.0));
    stage
}

/// Render the full `Batch` view: Resizable Left `Sidebar` + Center Batch Tile Grid + Right `Inspector`.
#[allow(clippy::too_many_arguments)]
pub fn render_batch_view(
    lib: &LibraryViewModel,
    folder_path: Option<&str>,
    is_trash_folder: bool,
    sidebar: &Entity<SidebarPanel>,
    inspector: &Entity<InspectorPanel>,
    on_tile_miss: Option<&TileMissCallback>,
    on_action: ActionSink,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let masonry_state = Rc::clone(&sidebar.read(cx).masonry_state);
    let stage = render_batch_stage(
        lib,
        folder_path,
        &masonry_state,
        is_trash_folder,
        on_tile_miss,
        on_action,
        window,
        cx,
    );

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
            "batch-sidebar-split",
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
    fn view_batch_grouping_and_targets() {
        // 0 is singleton; 10,10 grouped; 20,20,20 grouped; 0 is singleton.
        let keys = [0, 10, 10, 20, 20, 20, 0];
        let map = compute_batch_map(&keys);
        assert_eq!(batch_range_for_index(&map, 0, keys.len()), Some((0, 0)));
        assert_eq!(batch_range_for_index(&map, 1, keys.len()), Some((1, 2)));
        assert_eq!(batch_range_for_index(&map, 2, keys.len()), Some((1, 2)));
        assert_eq!(batch_range_for_index(&map, 4, keys.len()), Some((3, 5)));
        assert_eq!(batch_range_for_index(&map, 6, keys.len()), Some((6, 6)));

        assert_eq!(batch_grid_cols(1), 1);
        assert_eq!(batch_grid_cols(4), 2);
        assert_eq!(batch_grid_cols(5), 3);

        let mut lib = LibraryViewModel {
            view_mode: ViewMode::Batch,
            images: (0..7)
                .map(|i| ImageItemDto {
                    path: format!("C:/img/{i}.png"),
                    name: format!("{i}.png"),
                    mtime: i as u64,
                    size: 100,
                    width: 512,
                    height: 512,
                    batch_key: keys[i] as u64,
                })
                .collect(),
            batch_map: map,
            current_index: 4,
            batch_range: Some((3, 5)),
            ..Default::default()
        };

        // Without checked indices, batch_range wins over current_index
        assert_eq!(
            resolve_batch_targets(&lib),
            vec!["C:/img/3.png", "C:/img/4.png", "C:/img/5.png"]
        );

        // Checked indices override batch_range
        lib.checked_indices.insert(1);
        lib.checked_indices.insert(6);
        assert_eq!(
            resolve_batch_targets(&lib),
            vec!["C:/img/1.png", "C:/img/6.png"]
        );
    }

    #[test]
    fn view_batch_map_from_db_groups_contiguous_prompts() {
        let temp = tempfile::tempdir().unwrap();
        let db = DbState::open(temp.path()).unwrap();
        let folder = temp.path().join("batch_dir");
        std::fs::create_dir_all(&folder).unwrap();
        let paths: Vec<String> = (0..4)
            .map(|i| {
                let p = folder.join(format!("img_{i}.png"));
                std::fs::write(&p, b"x").unwrap();
                comfy_core::normalize_path(&p.to_string_lossy())
            })
            .collect();

        let infos: Vec<comfy_core::ImageInfo> = paths
            .iter()
            .enumerate()
            .map(|(i, p)| comfy_core::ImageInfo {
                path: p.clone(),
                name: format!("img_{i}.png"),
                mtime: 100 + i as u64,
                size: 1,
            })
            .collect();
        let m_same = comfy_core::ImageMetadata {
            prompt: Some("1girl, batch_prompt".into()),
            ..Default::default()
        };
        let m_other = comfy_core::ImageMetadata {
            prompt: Some("1boy, solo".into()),
            ..Default::default()
        };
        db.write(|conn| {
            conn.insert_images_batch(vec![
                (&infos[0], m_same.clone()),
                (&infos[1], m_same.clone()),
                (&infos[2], m_other),
                (&infos[3], comfy_core::ImageMetadata::default()),
            ])
            .map_err(|e| e.to_string())
        })
        .unwrap();

        let map = compute_batch_map_from_db(&db, &paths).unwrap();
        assert_eq!(batch_range_for_index(&map, 0, paths.len()), Some((0, 1)));
        assert_eq!(batch_range_for_index(&map, 1, paths.len()), Some((0, 1)));
        assert_eq!(batch_range_for_index(&map, 2, paths.len()), Some((2, 2)));
        assert_eq!(batch_range_for_index(&map, 3, paths.len()), Some((3, 3)));
    }
}
