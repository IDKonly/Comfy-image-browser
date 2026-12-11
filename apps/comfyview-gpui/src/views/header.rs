//! App header view (`Open Folder`, LTR Bidi-isolated breadcrumb, 4-view `TabBar`,
//! `Prompt Studio`, `Image Tools`, confirmation-guarded `Folder Actions` dropdown,
//! `Settings`, `Debug`, and scan/index progress).

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, rgba, Anchor, App, InteractiveElement, ParentElement, SharedString,
    StatefulInteractiveElement as _, Styled,
};

use comfy_core::scanner::IndexProgress;
use comfy_core::types::FolderNode;

use crate::theme::{
    ACCENT_BLUE, ACCENT_BLUE_TEXT, ACCENT_EMERALD_TEXT, ACCENT_GREEN_TEXT, ACCENT_PURPLE_TEXT,
    ACCENT_RED_TEXT, BORDER_DEFAULT, BORDER_SUBTLE, SOLID_BASE, SOLID_CARD, SOLID_ELEMENT,
    SOLID_PANEL, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, TINT_DANGER, TINT_INFO, TINT_SUCCESS,
};
use crate::views::{
    bidi_ltr_path, breadcrumb_segment_targets, parent_folder_scope, split_breadcrumb_segments,
    ActionSink, ActiveOverlay, FolderActionKind, FolderActionsMenuState, ImageToolTab,
    PromptStudioTab, ShellViewAction, ViewMode,
};

/// Maximum outer width of the `Recent Folders` popup menu and inner label width budget
/// (reserving room for menu padding and the left folder/check icon so labels truncate with `…`
/// strictly inside the popup border).
pub const RECENT_FOLDERS_MENU_MAX_W: f32 = 420.0;
pub const RECENT_FOLDER_LABEL_MAX_W: f32 = 356.0;

/// State snapshot consumed by [`render_app_header`].
#[derive(Debug, Clone)]
pub struct HeaderProps {
    pub folder_path: Option<String>,
    pub recent_folders: Vec<String>,
    pub current_subfolders: Vec<FolderNode>,
    pub sibling_folders: Vec<FolderNode>,
    pub view_mode: ViewMode,
    pub recursive: bool,
    pub image_count: usize,
    pub checked_count: usize,
    pub action_target_count: usize,
    pub is_trash_folder: bool,
    pub can_undo: bool,
    pub inspector_collapsed: bool,
    pub debug_panel_open: bool,
    pub folder_actions_state: FolderActionsMenuState,
    pub index_progress: Option<IndexProgress>,
    pub active_overlay: ActiveOverlay,
}

impl Default for HeaderProps {
    fn default() -> Self {
        Self {
            folder_path: None,
            recent_folders: Vec::new(),
            current_subfolders: Vec::new(),
            sibling_folders: Vec::new(),
            view_mode: ViewMode::Single,
            recursive: false,
            image_count: 0,
            checked_count: 0,
            action_target_count: 0,
            is_trash_folder: false,
            can_undo: false,
            inspector_collapsed: false,
            debug_panel_open: false,
            folder_actions_state: FolderActionsMenuState::default(),
            index_progress: None,
            active_overlay: ActiveOverlay::None,
        }
    }
}

/// Produce ordered, LRI/PDI-isolated breadcrumb segments for a folder path.
pub fn folder_breadcrumb_chips(folder_path: Option<&str>) -> Vec<String> {
    let Some(raw) = folder_path.filter(|s| !s.trim().is_empty()) else {
        return Vec::new();
    };
    split_breadcrumb_segments(raw)
        .into_iter()
        .map(|seg| bidi_ltr_path(&seg))
        .collect()
}

fn join_trailing_segments(segs: &[String], depth: usize) -> String {
    if segs.is_empty() || depth == 0 {
        return String::new();
    }
    let start = segs.len().saturating_sub(depth);
    let slice = &segs[start..];
    match slice {
        [] => String::new(),
        [only] => only.clone(),
        _ => {
            if slice[0] == "/" {
                format!("/{}", slice[1..].join(" / "))
            } else {
                let mut out = slice[0].trim_end_matches('/').to_string();
                for seg in &slice[1..] {
                    out.push_str(" / ");
                    out.push_str(seg);
                }
                out
            }
        }
    }
}

/// Format a folder path for the `Recent Folders` menu using at most its trailing two segments
/// (`parent / folder`, e.g. `v3auto / 2026-12-07` or `2026-12-07 / _Keep`), wrapped in LTR
/// Bidi isolation. Full paths remain available via item tooltips.
pub fn format_recent_folder_label(path: &str) -> String {
    if path.trim().is_empty() {
        return String::new();
    }
    let segs = split_breadcrumb_segments(path);
    if segs.is_empty() {
        return String::new();
    }
    let compact = join_trailing_segments(&segs, 2.min(segs.len()));
    bidi_ltr_path(&compact)
}

/// Format labels for a list of recent folders, starting at two trailing segments and expanding
/// colliding distinct paths by additional ancestor segments until they are disambiguated.
pub fn format_recent_folder_labels(paths: &[String]) -> Vec<String> {
    let segs_list: Vec<Vec<String>> = paths
        .iter()
        .map(|p| {
            if p.trim().is_empty() {
                Vec::new()
            } else {
                split_breadcrumb_segments(p)
            }
        })
        .collect();
    let norm_keys: Vec<String> = paths
        .iter()
        .map(|p| comfy_core::normalize_folder_scope(p).to_lowercase())
        .collect();
    let mut depths: Vec<usize> = segs_list.iter().map(|s| 2.min(s.len())).collect();

    loop {
        let mut by_label: std::collections::HashMap<String, Vec<usize>> =
            std::collections::HashMap::new();
        for (ix, segs) in segs_list.iter().enumerate() {
            if segs.is_empty() {
                continue;
            }
            let cand = join_trailing_segments(segs, depths[ix]).to_lowercase();
            by_label.entry(cand).or_default().push(ix);
        }

        let mut expanded_any = false;
        for group in by_label.values() {
            if group.len() < 2 {
                continue;
            }
            let first_norm = &norm_keys[group[0]];
            let has_distinct = group.iter().any(|&ix| &norm_keys[ix] != first_norm);
            if !has_distinct {
                continue;
            }
            for &ix in group {
                if depths[ix] < segs_list[ix].len() {
                    depths[ix] += 1;
                    expanded_any = true;
                }
            }
        }
        if !expanded_any {
            break;
        }
    }

    segs_list
        .iter()
        .enumerate()
        .map(|(ix, segs)| {
            if segs.is_empty() {
                String::new()
            } else {
                bidi_ltr_path(&join_trailing_segments(segs, depths[ix]))
            }
        })
        .collect()
}

/// Format an active [`IndexProgress`] status string for the header progress pill.
pub fn format_index_progress_label(progress: &IndexProgress) -> Option<String> {
    if !progress.is_indexing {
        return None;
    }
    if progress.total == 0 {
        Some("Indexing…".to_string())
    } else {
        let current = progress.current.min(progress.total);
        let pct = ((current as f64 / progress.total as f64) * 100.0).round() as u32;
        Some(format!("Indexing {current}/{} ({pct}%)", progress.total))
    }
}

fn view_mode_tab_index(mode: ViewMode) -> usize {
    ViewMode::ALL.iter().position(|&m| m == mode).unwrap_or(0)
}

fn scope_count_suffix(props: &HeaderProps) -> String {
    let n = props.action_target_count;
    if n > 1 || props.checked_count > 0 {
        format!(" · {n}")
    } else {
        String::new()
    }
}

/// Render the 2-row native GPUI application header matching ComfyView R6 parity.
pub fn render_app_header(props: &HeaderProps, on_action: ActionSink, _cx: &App) -> gpui_kit::Div {
    let segment_targets = props
        .folder_path
        .as_deref()
        .map(breadcrumb_segment_targets)
        .unwrap_or_default();
    let parent_folder = props.folder_path.as_deref().and_then(parent_folder_scope);
    let full_folder_tooltip = props
        .folder_path
        .as_deref()
        .map(|p| format!("{} — Open Folder (Ctrl+O)", bidi_ltr_path(p)))
        .unwrap_or_else(|| "Open Folder (Ctrl+O)".to_string());
    let progress_label = props
        .index_progress
        .as_ref()
        .and_then(format_index_progress_label);

    let on_open_folder = on_action.clone();
    let on_parent_folder = on_action.clone();
    let on_recent_root = on_action.clone();
    let on_crumb = on_action.clone();
    let recent_folders = props.recent_folders.clone();
    let active_folder = props.folder_path.clone();
    let recursive = props.recursive;

    let on_folder_actions_open = on_action.clone();
    let on_folder_actions_pick = on_action.clone();
    let folder_actions_state = props.folder_actions_state;

    let on_debug = on_action.clone();
    let on_settings = on_action.clone();
    let on_inspector_toggle = on_action.clone();
    let on_view_tab = on_action.clone();
    let on_prompt_studio = on_action.clone();
    let on_image_tools = on_action.clone();
    let on_random = on_action.clone();
    let on_keep = on_action.clone();
    let on_trash = on_action.clone();
    let on_undo = on_action.clone();

    let action_target_count = props.action_target_count;
    let count_suffix = scope_count_suffix(props);

    let prompt_studio_active = matches!(props.active_overlay, ActiveOverlay::PromptStudio(_));
    let image_tools_active = matches!(props.active_overlay, ActiveOverlay::ImageTools(_));
    let settings_active = matches!(props.active_overlay, ActiveOverlay::Settings);

    // -----------------------------------------------------------------------
    // Top Row: Identity, Open Folder + Recent, LTR Breadcrumb, Progress,
    //          Confirmation-Guarded Folder Actions, Debug, Settings
    // -----------------------------------------------------------------------
    let mut breadcrumb_row = div()
        .id("header-folder-breadcrumb")
        .flex()
        .items_center()
        .gap_1()
        .min_w_0()
        .flex_1()
        .overflow_hidden()
        .px_2()
        .py_1()
        .rounded_md()
        .bg(rgb(SOLID_BASE))
        .border_1()
        .border_color(rgba(BORDER_SUBTLE));

    if segment_targets.is_empty() {
        breadcrumb_row = breadcrumb_row.child(
            div()
                .text_xs()
                .text_color(rgb(TEXT_MUTED))
                .child(SharedString::from("No folder selected")),
        );
    } else {
        let total = segment_targets.len();
        let collapse_middle = total > 4;
        let visible_indices: Vec<usize> = if collapse_middle {
            vec![0, total - 3, total - 2, total - 1]
        } else {
            (0..total).collect()
        };

        for (pos, &ix) in visible_indices.iter().enumerate() {
            if pos > 0 {
                breadcrumb_row = breadcrumb_row.child(
                    div()
                        .text_xs()
                        .text_color(rgb(TEXT_MUTED))
                        .child(SharedString::from("/")),
                );
            }
            if collapse_middle && pos == 1 {
                let collapsed: Vec<(String, String)> = segment_targets[1..(total - 3)].to_vec();
                let sink_overflow = on_crumb.clone();
                breadcrumb_row = breadcrumb_row
                    .child(
                        Button::new("header-breadcrumb-overflow")
                            .xsmall()
                            .ghost()
                            .label("…")
                            .tooltip("Collapsed parent folders")
                            .dropdown_menu_with_anchor(
                                Anchor::TopLeft,
                                move |mut menu: PopupMenu, _, _| {
                                    menu = menu
                                        .max_w(px(RECENT_FOLDERS_MENU_MAX_W))
                                        .label("Parent Folders");
                                    for (seg_label, target_path) in &collapsed {
                                        let label = bidi_ltr_path(seg_label);
                                        let p_clone = target_path.clone();
                                        let sink = sink_overflow.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(label)
                                                .icon(Icon::new(IconName::Folder))
                                                .on_click(move |_, window, cx| {
                                                    sink(
                                                        ShellViewAction::OpenFolder {
                                                            path: p_clone.clone(),
                                                            recursive,
                                                        },
                                                        window,
                                                        cx,
                                                    );
                                                }),
                                        );
                                    }
                                    menu
                                },
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(SharedString::from("/")),
                    );
            }

            let (ref raw_seg, ref target_path) = segment_targets[ix];
            let display_seg = bidi_ltr_path(raw_seg);
            let is_last = ix + 1 == total;
            let is_parent = total >= 2 && ix + 2 == total;
            if is_last {
                breadcrumb_row = breadcrumb_row.child(
                    div()
                        .id(("header-breadcrumb-seg", ix))
                        .debug_selector(move || format!("header-breadcrumb-seg-{ix}"))
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(rgb(TEXT_PRIMARY))
                        .child(SharedString::from(display_seg)),
                );
                if !props.current_subfolders.is_empty() {
                    let sub_nodes = props.current_subfolders.clone();
                    let sink_sub = on_crumb.clone();
                    breadcrumb_row = breadcrumb_row.child(
                        div()
                            .id("header-breadcrumb-subfolders-wrap")
                            .debug_selector(|| "header-breadcrumb-subfolders-btn".to_string())
                            .flex_shrink_0()
                            .child(
                                Button::new("header-breadcrumb-subfolders")
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(IconName::ChevronDown))
                                    .tooltip("Open subfolder")
                                    .dropdown_menu_with_anchor(
                                        Anchor::TopLeft,
                                        move |mut menu: PopupMenu, _, _| {
                                            menu = menu
                                                .max_w(px(RECENT_FOLDERS_MENU_MAX_W))
                                                .label("Subfolders");
                                            let total_nodes = sub_nodes.len();
                                            for (sub_ix, node) in
                                                sub_nodes.iter().take(64).enumerate()
                                            {
                                                let name_label = bidi_ltr_path(&node.name);
                                                let img_count = node.images;
                                                let tip = bidi_ltr_path(&node.path);
                                                let p_clone = node.path.clone();
                                                let sink = sink_sub.clone();
                                                menu = menu.item(
                                                    PopupMenuItem::element(move |_window, _cx| {
                                                        let tip_c = tip.clone();
                                                        let lbl = name_label.clone();
                                                        div()
                                                            .id(("header-subfolder-item", sub_ix))
                                                            .max_w(px(RECENT_FOLDER_LABEL_MAX_W))
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .gap_2()
                                                            .tooltip(move |window, cx| {
                                                                Tooltip::new(tip_c.clone())
                                                                    .build(window, cx)
                                                            })
                                                            .child(
                                                                div()
                                                                    .min_w_0()
                                                                    .flex_1()
                                                                    .truncate()
                                                                    .child(SharedString::from(lbl)),
                                                            )
                                                            .when(img_count > 0, |el| {
                                                                el.child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .text_xs()
                                                                        .text_color(rgb(TEXT_MUTED))
                                                                        .child(SharedString::from(
                                                                            img_count.to_string(),
                                                                        )),
                                                                )
                                                            })
                                                    })
                                                    .icon(Icon::new(IconName::Folder))
                                                    .on_click(move |_, window, cx| {
                                                        sink(
                                                            ShellViewAction::OpenFolder {
                                                                path: p_clone.clone(),
                                                                recursive,
                                                            },
                                                            window,
                                                            cx,
                                                        );
                                                    }),
                                                );
                                            }
                                            if total_nodes > 64 {
                                                menu = menu.label(format!(
                                                    "+{} more — use Open Folder (Ctrl+O)",
                                                    total_nodes - 64
                                                ));
                                            }
                                            menu
                                        },
                                    ),
                            ),
                    );
                }
            } else {
                let tip = bidi_ltr_path(target_path);
                let p_open = target_path.clone();
                let sink = on_crumb.clone();
                breadcrumb_row = breadcrumb_row.child(
                    div()
                        .id(("header-breadcrumb-seg", ix))
                        .debug_selector(move || format!("header-breadcrumb-seg-{ix}"))
                        .px_1()
                        .py_0p5()
                        .rounded_sm()
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::NORMAL)
                        .text_color(rgb(TEXT_SECONDARY))
                        .whitespace_nowrap()
                        .hover(|s| s.bg(rgb(SOLID_ELEMENT)).text_color(rgb(TEXT_PRIMARY)))
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .on_click(move |_, window, cx| {
                            sink(
                                ShellViewAction::OpenFolder {
                                    path: p_open.clone(),
                                    recursive,
                                },
                                window,
                                cx,
                            );
                        })
                        .child(SharedString::from(display_seg)),
                );
                if is_parent && props.sibling_folders.len() > 1 {
                    let sib_nodes = props.sibling_folders.clone();
                    let sink_sib = on_crumb.clone();
                    let active_norm = active_folder
                        .as_deref()
                        .map(|p| comfy_core::normalize_folder_scope(p).to_lowercase());
                    breadcrumb_row = breadcrumb_row.child(
                        div()
                            .id("header-breadcrumb-siblings-wrap")
                            .debug_selector(|| "header-breadcrumb-siblings-btn".to_string())
                            .flex_shrink_0()
                            .child(
                                Button::new("header-breadcrumb-siblings")
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(IconName::ChevronDown))
                                    .tooltip("Switch to sibling folder")
                                    .dropdown_menu_with_anchor(
                                        Anchor::TopLeft,
                                        move |mut menu: PopupMenu, _, _| {
                                            menu = menu
                                                .max_w(px(RECENT_FOLDERS_MENU_MAX_W))
                                                .label("Sibling Folders");
                                            let total_nodes = sib_nodes.len();
                                            for (sib_ix, node) in
                                                sib_nodes.iter().take(64).enumerate()
                                            {
                                                let is_cur =
                                                    active_norm.as_deref().is_some_and(|cur| {
                                                        comfy_core::normalize_folder_scope(
                                                            &node.path,
                                                        )
                                                        .to_lowercase()
                                                            == cur
                                                    });
                                                let name_label = bidi_ltr_path(&node.name);
                                                let img_count = node.images;
                                                let tip = bidi_ltr_path(&node.path);
                                                let p_clone = node.path.clone();
                                                let sink = sink_sib.clone();
                                                menu = menu.item(
                                                    PopupMenuItem::element(move |_window, _cx| {
                                                        let tip_c = tip.clone();
                                                        let lbl = name_label.clone();
                                                        div()
                                                            .id(("header-sibling-item", sib_ix))
                                                            .max_w(px(RECENT_FOLDER_LABEL_MAX_W))
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .gap_2()
                                                            .tooltip(move |window, cx| {
                                                                Tooltip::new(tip_c.clone())
                                                                    .build(window, cx)
                                                            })
                                                            .child(
                                                                div()
                                                                    .min_w_0()
                                                                    .flex_1()
                                                                    .truncate()
                                                                    .child(SharedString::from(lbl)),
                                                            )
                                                            .when(img_count > 0, |el| {
                                                                el.child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .text_xs()
                                                                        .text_color(rgb(TEXT_MUTED))
                                                                        .child(SharedString::from(
                                                                            img_count.to_string(),
                                                                        )),
                                                                )
                                                            })
                                                    })
                                                    .icon(Icon::new(IconName::Folder))
                                                    .checked(is_cur)
                                                    .on_click(move |_, window, cx| {
                                                        sink(
                                                            ShellViewAction::OpenFolder {
                                                                path: p_clone.clone(),
                                                                recursive,
                                                            },
                                                            window,
                                                            cx,
                                                        );
                                                    }),
                                                );
                                            }
                                            if total_nodes > 64 {
                                                menu = menu.label(format!(
                                                    "+{} more — use Open Folder (Ctrl+O)",
                                                    total_nodes - 64
                                                ));
                                            }
                                            menu
                                        },
                                    ),
                            ),
                    );
                }
            }
        }
    }

    let mut top_left = div()
        .flex()
        .items_center()
        .gap_2()
        .min_w_0()
        .flex_1()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .flex_shrink_0()
                .child(
                    div()
                        .w(px(24.0))
                        .h(px(24.0))
                        .rounded_md()
                        .bg(rgb(ACCENT_BLUE))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::BOLD)
                        .text_color(rgb(0xffffff))
                        .child("CV"),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::BOLD)
                        .text_color(rgb(TEXT_PRIMARY))
                        .child("ComfyView"),
                ),
        )
        .child(div().w(px(1.0)).h(px(16.0)).bg(rgba(BORDER_DEFAULT)))
        .child(
            Button::new("header-open-folder")
                .small()
                .with_variant(if props.folder_path.is_none() {
                    gpui_kit::component::button::ButtonVariant::Primary
                } else {
                    gpui_kit::component::button::ButtonVariant::Secondary
                })
                .icon(Icon::new(IconName::FolderOpen))
                .label("Open Folder")
                .tooltip(full_folder_tooltip)
                .on_click(move |_, window, cx| {
                    on_open_folder(
                        ShellViewAction::OpenOverlay(ActiveOverlay::OpenFolder),
                        window,
                        cx,
                    );
                }),
        );

    if !recent_folders.is_empty() {
        top_left = top_left.child(
            div()
                .id("header-recent-folders-wrap")
                .debug_selector(|| "header-recent-folders-btn".to_string())
                .flex_shrink_0()
                .child(
                    Button::new("header-recent-folders")
                        .small()
                        .ghost()
                        .icon(Icon::new(IconName::ChevronDown))
                        .tooltip("Recent Folders")
                        .dropdown_menu_with_anchor(
                            Anchor::TopLeft,
                            move |mut menu: PopupMenu, _, _| {
                                menu = menu
                                    .max_w(px(RECENT_FOLDERS_MENU_MAX_W))
                                    .label("Recent Folders");
                                let short_labels = format_recent_folder_labels(&recent_folders);
                                for (ix, path) in recent_folders.iter().enumerate() {
                                    let is_current =
                                        active_folder.as_deref() == Some(path.as_str());
                                    let short_label = short_labels
                                        .get(ix)
                                        .cloned()
                                        .unwrap_or_else(|| format_recent_folder_label(path));
                                    let full_tooltip = bidi_ltr_path(path);
                                    let p_clone = path.clone();
                                    let sink = on_recent_root.clone();
                                    menu =
                                        menu.item(
                                            PopupMenuItem::element(move |_window, _cx| {
                                                let tip = full_tooltip.clone();
                                                div()
                                                    .id(("header-recent-folder-label", ix))
                                                    .debug_selector(move || {
                                                        format!("header-recent-folder-item-{ix}")
                                                    })
                                                    .max_w(px(RECENT_FOLDER_LABEL_MAX_W))
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .truncate()
                                                    .tooltip(move |window, cx| {
                                                        Tooltip::new(tip.clone()).build(window, cx)
                                                    })
                                                    .child(SharedString::from(short_label.clone()))
                                            })
                                            .icon(Icon::new(IconName::Folder))
                                            .checked(is_current)
                                            .on_click(move |_, window, cx| {
                                                sink(
                                                    ShellViewAction::OpenFolder {
                                                        path: p_clone.clone(),
                                                        recursive,
                                                    },
                                                    window,
                                                    cx,
                                                );
                                            }),
                                        );
                                }
                                menu
                            },
                        ),
                ),
        );
    }

    top_left = top_left
        .child(
            div()
                .id("header-parent-folder-wrap")
                .debug_selector(|| "header-parent-folder-btn".to_string())
                .flex_shrink_0()
                .child({
                    let parent_opt = parent_folder.clone();
                    let sink = on_parent_folder;
                    Button::new("header-parent-folder")
                        .small()
                        .ghost()
                        .icon(Icon::new(IconName::ChevronUp))
                        .disabled(parent_opt.is_none())
                        .tooltip("Open parent folder (Alt+Up)")
                        .on_click(move |_, window, cx| {
                            if let Some(ref parent) = parent_opt {
                                sink(
                                    ShellViewAction::OpenFolder {
                                        path: parent.clone(),
                                        recursive,
                                    },
                                    window,
                                    cx,
                                );
                            }
                        })
                }),
        )
        .child(breadcrumb_row);

    let mut top_right = div().flex().items_center().gap_2().flex_shrink_0();

    if let Some(prog_text) = progress_label {
        top_right = top_right.child(
            div()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(rgb(TINT_INFO))
                .border_1()
                .border_color(rgb(ACCENT_BLUE))
                .text_xs()
                .text_color(rgb(ACCENT_BLUE_TEXT))
                .child(SharedString::from(prog_text)),
        );
    }

    if props.image_count > 0 {
        top_right = top_right.child(
            div()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(rgb(SOLID_CARD))
                .text_xs()
                .text_color(rgb(TEXT_SECONDARY))
                .child(SharedString::from(format!("{} items", props.image_count))),
        );
    }

    // Confirmation-guarded Folder Actions menu (Auto-Classify…, Move NSFW…, Move to NAS…)
    // Strictly NO 1-click Sort or Move NSFW buttons anywhere in the header or sidebar.
    top_right = top_right
        .child(
            Button::new("header-folder-actions")
                .small()
                .secondary()
                .label("Folder Actions")
                .icon(Icon::new(IconName::ChevronDown))
                .tooltip("Confirmation-guarded folder actions")
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu: PopupMenu, _, _| {
                    let s_auto = on_folder_actions_pick.clone();
                    let s_nsfw = on_folder_actions_pick.clone();
                    let s_nas = on_folder_actions_pick.clone();
                    menu.label("Folder Actions (Confirmation Required)")
                        .item(
                            PopupMenuItem::new("Auto-Classify…")
                                .icon(Icon::new(IconName::FolderOpen))
                                .disabled(
                                    !folder_actions_state.can_run(FolderActionKind::AutoClassify),
                                )
                                .on_click(move |_, window, cx| {
                                    s_auto(
                                        ShellViewAction::TriggerFolderAction(
                                            FolderActionKind::AutoClassify,
                                        ),
                                        window,
                                        cx,
                                    );
                                }),
                        )
                        .item(
                            PopupMenuItem::new("Move NSFW…")
                                .icon(Icon::new(IconName::TriangleAlert))
                                .disabled(!folder_actions_state.can_run(FolderActionKind::MoveNsfw))
                                .on_click(move |_, window, cx| {
                                    s_nsfw(
                                        ShellViewAction::TriggerFolderAction(
                                            FolderActionKind::MoveNsfw,
                                        ),
                                        window,
                                        cx,
                                    );
                                }),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new("Move to NAS…")
                                .icon(Icon::new(IconName::Folder))
                                .disabled(
                                    !folder_actions_state.can_run(FolderActionKind::MoveToNas),
                                )
                                .on_click(move |_, window, cx| {
                                    s_nas(
                                        ShellViewAction::TriggerFolderAction(
                                            FolderActionKind::MoveToNas,
                                        ),
                                        window,
                                        cx,
                                    );
                                }),
                        )
                })
                .on_open_change(move |open, window, cx| {
                    on_folder_actions_open(ShellViewAction::SetFolderMenuOpen(*open), window, cx);
                }),
        )
        .child(
            Button::new("header-debug")
                .small()
                .ghost()
                .when(props.debug_panel_open, |b| {
                    b.bg(rgb(TINT_INFO))
                        .border_1()
                        .border_color(rgb(ACCENT_BLUE))
                        .text_color(rgb(TEXT_PRIMARY))
                })
                .icon(Icon::new(IconName::SquareTerminal))
                .label("Debug")
                .tooltip("Toggle Debug Panel (Ctrl+Alt+D)")
                .on_click(move |_, window, cx| {
                    on_debug(ShellViewAction::ToggleDebugPanel, window, cx);
                }),
        )
        .child(
            Button::new("header-settings")
                .small()
                .ghost()
                .when(settings_active, |b| {
                    b.bg(rgb(TINT_INFO))
                        .border_1()
                        .border_color(rgb(ACCENT_BLUE))
                        .text_color(rgb(TEXT_PRIMARY))
                })
                .icon(Icon::new(IconName::Settings))
                .tooltip("Settings")
                .on_click(move |_, window, cx| {
                    on_settings(
                        ShellViewAction::OpenOverlay(ActiveOverlay::Settings),
                        window,
                        cx,
                    );
                }),
        );

    let top_row = div()
        .w_full()
        .px_3()
        .py_2()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .border_b_1()
        .border_color(rgba(BORDER_SUBTLE))
        .child(top_left)
        .child(top_right);

    // -----------------------------------------------------------------------
    // Bottom Row: 4-Flattened View Switcher | Prompt Studio & Image Tools |
    //             Contextual Image Actions (Random / Keep / Trash / Undo)
    // -----------------------------------------------------------------------
    let view_tabs = TabBar::new("header-view-switcher")
        .segmented()
        .small()
        .selected_index(view_mode_tab_index(props.view_mode))
        .children(
            ViewMode::ALL
                .iter()
                .map(|mode| Tab::new().label(mode.label())),
        )
        .on_click(move |ix, window, cx| {
            if let Some(&mode) = ViewMode::ALL.get(*ix) {
                on_view_tab(ShellViewAction::SetViewMode(mode), window, cx);
            }
        });

    let shell_triggers = div()
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .py_1()
        .rounded_lg()
        .border_1()
        .border_color(rgba(BORDER_DEFAULT))
        .bg(rgb(SOLID_BASE))
        .child(
            Button::new("header-prompt-studio")
                .small()
                .ghost()
                .when(prompt_studio_active, |b| {
                    b.bg(rgb(TINT_INFO))
                        .border_1()
                        .border_color(rgb(ACCENT_BLUE))
                })
                .icon(Icon::new(IconName::Palette))
                .label("Prompt Studio")
                .tooltip("Workshop · Tag Taxonomy · Recombiner · AI Composer")
                .text_color(if prompt_studio_active {
                    rgb(TEXT_PRIMARY)
                } else {
                    rgb(ACCENT_PURPLE_TEXT)
                })
                .on_click(move |_, window, cx| {
                    on_prompt_studio(
                        ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                            PromptStudioTab::Workshop,
                        )),
                        window,
                        cx,
                    );
                }),
        )
        .child(
            Button::new("header-image-tools")
                .small()
                .ghost()
                .when(image_tools_active, |b| {
                    b.bg(rgb(TINT_INFO))
                        .border_1()
                        .border_color(rgb(ACCENT_BLUE))
                })
                .icon(Icon::new(IconName::Frame))
                .label("Image Tools")
                .tooltip("Batch Crop · Converter · Shrink")
                .text_color(if image_tools_active {
                    rgb(TEXT_PRIMARY)
                } else {
                    rgb(ACCENT_EMERALD_TEXT)
                })
                .on_click(move |_, window, cx| {
                    on_image_tools(
                        ShellViewAction::OpenOverlay(ActiveOverlay::ImageTools(
                            ImageToolTab::BatchCrop,
                        )),
                        window,
                        cx,
                    );
                }),
        );

    let mut action_row = div().flex().items_center().gap_2().flex_shrink_0();

    if props.can_undo {
        action_row = action_row.child(
            Button::new("header-undo")
                .small()
                .ghost()
                .icon(Icon::new(IconName::Undo2))
                .label("Undo")
                .tooltip("Undo last file move (Ctrl+Z)")
                .on_click(move |_, window, cx| {
                    on_undo(ShellViewAction::UndoLastMove, window, cx);
                }),
        );
    }

    action_row = action_row.child(
        Button::new("header-random")
            .small()
            .secondary()
            .icon(Icon::new(IconName::RefreshCw))
            .label("Random")
            .disabled(props.image_count == 0)
            .on_click(move |_, window, cx| {
                on_random(ShellViewAction::RandomImage, window, cx);
            }),
    );

    if action_target_count > 0 {
        let keep_label = format!("Keep{count_suffix}");
        let trash_label = if props.is_trash_folder {
            format!("Delete{count_suffix}")
        } else {
            format!("Trash{count_suffix}")
        };
        action_row = action_row
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .rounded_lg()
                    .bg(rgb(TINT_SUCCESS))
                    .border_1()
                    .border_color(rgba(BORDER_SUBTLE))
                    .child(
                        Button::new("header-keep")
                            .xsmall()
                            .ghost()
                            .label(keep_label)
                            .tooltip("Move to _Keep (Ctrl+Z to undo)")
                            .text_color(rgb(ACCENT_GREEN_TEXT))
                            .on_click(move |_, window, cx| {
                                on_keep(ShellViewAction::KeepActiveTargets(None), window, cx);
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .rounded_lg()
                    .bg(rgb(TINT_DANGER))
                    .border_1()
                    .border_color(rgba(BORDER_SUBTLE))
                    .child(
                        Button::new("header-trash")
                            .xsmall()
                            .ghost()
                            .label(trash_label)
                            .tooltip(if props.is_trash_folder {
                                "Delete permanently (confirmation required)"
                            } else {
                                "Move to _Trash (Ctrl+Z to undo)"
                            })
                            .text_color(rgb(ACCENT_RED_TEXT))
                            .on_click(move |_, window, cx| {
                                on_trash(ShellViewAction::TrashActiveTargets(None), window, cx);
                            }),
                    ),
            );
    }

    if crate::views::inspector::is_inspector_visible(props.view_mode) {
        let inspector_open = !props.inspector_collapsed;
        action_row = action_row.child(
            div()
                .id("header-inspector-toggle-wrap")
                .debug_selector(|| "header-inspector-toggle-btn".to_string())
                .child(
                    Button::new("header-inspector-toggle")
                        .small()
                        .ghost()
                        .when(inspector_open, |b| {
                            b.bg(rgb(TINT_INFO))
                                .border_1()
                                .border_color(rgb(ACCENT_BLUE))
                                .text_color(rgb(TEXT_PRIMARY))
                        })
                        .icon(Icon::new(if inspector_open {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronLeft
                        }))
                        .label("Inspector")
                        .tooltip(if inspector_open {
                            "Hide Inspector (Ctrl+I)"
                        } else {
                            "Show Inspector (Ctrl+I)"
                        })
                        .on_click(move |_, window, cx| {
                            on_inspector_toggle(ShellViewAction::ToggleInspector, window, cx);
                        }),
                ),
        );
    }

    let bottom_row = div()
        .w_full()
        .px_3()
        .py_1p5()
        .bg(rgb(SOLID_ELEMENT))
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(view_tabs)
                .child(shell_triggers),
        )
        .child(action_row);

    div()
        .w_full()
        .flex()
        .flex_col()
        .bg(rgb(SOLID_PANEL))
        .border_b_1()
        .border_color(rgba(BORDER_DEFAULT))
        .child(top_row)
        .child(bottom_row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_header_bidi_chips_and_progress_label() {
        let chips = folder_breadcrumb_chips(Some(r"C:\한글\2026_set\שלום\out"));
        assert_eq!(chips.len(), 5);
        assert!(chips[0].starts_with('\u{2066}') && chips[0].ends_with('\u{2069}'));
        assert!(chips[1].contains("한글"));
        assert!(chips[3].contains("שלום"));

        assert!(folder_breadcrumb_chips(None).is_empty());
        assert!(folder_breadcrumb_chips(Some("   ")).is_empty());

        let idle = IndexProgress {
            total: 100,
            current: 100,
            is_indexing: false,
        };
        assert_eq!(format_index_progress_label(&idle), None);

        let running = IndexProgress {
            total: 200,
            current: 50,
            is_indexing: true,
        };
        assert_eq!(
            format_index_progress_label(&running).as_deref(),
            Some("Indexing 50/200 (25%)")
        );
    }

    #[test]
    fn view_header_recent_folder_two_segment_label_formatting() {
        let deep =
            "E:/ComfyUI_windows_portable_nvidia/ComfyUI/output/auto screening/v3auto/2026-12-07";
        let deep_label = format_recent_folder_label(deep);
        assert_eq!(deep_label, bidi_ltr_path("v3auto / 2026-12-07"));
        assert!(!deep_label.contains("ComfyUI_windows_portable_nvidia"));

        let keep = "E:/ComfyUI_windows_portable_nvidia/ComfyUI/output/auto screening/v3auto/2026-12-07/_Keep";
        assert_eq!(
            format_recent_folder_label(keep),
            bidi_ltr_path("2026-12-07 / _Keep")
        );

        assert_eq!(
            format_recent_folder_label(r"E:\output"),
            bidi_ltr_path("E: / output")
        );
        assert_eq!(format_recent_folder_label("E:/"), bidi_ltr_path("E:/"));
        assert_eq!(
            format_recent_folder_label(r"\\nas-box\images"),
            bidi_ltr_path("//nas-box/images")
        );
        assert_eq!(
            format_recent_folder_label(r"\\nas-box\images\2026_set\keepers"),
            bidi_ltr_path("2026_set / keepers")
        );
        assert_eq!(format_recent_folder_label(""), "");
        assert_eq!(format_recent_folder_label("   "), "");
    }

    #[test]
    fn view_header_recent_folder_labels_disambiguate_colliding_tails() {
        let paths = vec![
            "E:/A/x/2026-12-07/_Keep".to_string(),
            "E:/B/y/2026-12-07/_Keep".to_string(),
            "E:/C/unique_parent/2026-12-08".to_string(),
        ];
        let labels = format_recent_folder_labels(&paths);
        assert_eq!(labels.len(), 3);
        assert_eq!(labels[0], bidi_ltr_path("x / 2026-12-07 / _Keep"));
        assert_eq!(labels[1], bidi_ltr_path("y / 2026-12-07 / _Keep"));
        assert_eq!(labels[2], bidi_ltr_path("unique_parent / 2026-12-08"));
    }
}
