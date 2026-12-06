//! App header view (`Open Folder`, LTR Bidi-isolated breadcrumb, 4-view `TabBar`,
//! `Prompt Studio`, `Image Tools`, confirmation-guarded `Folder Actions` dropdown,
//! `Settings`, `Debug`, and scan/index progress).

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, rgba, Anchor, App, InteractiveElement, ParentElement, SharedString, Styled,
};

use comfy_core::scanner::IndexProgress;

use crate::theme::{
    ACCENT_BLUE, ACCENT_BLUE_TEXT, ACCENT_EMERALD_TEXT, ACCENT_GREEN_TEXT, ACCENT_PURPLE_TEXT,
    ACCENT_RED_TEXT, BORDER_DEFAULT, BORDER_SUBTLE, SOLID_BASE, SOLID_CARD, SOLID_ELEMENT,
    SOLID_PANEL, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, TINT_DANGER, TINT_INFO, TINT_SUCCESS,
};
use crate::views::{
    bidi_ltr_path, split_breadcrumb_segments, ActionSink, ActiveOverlay, FolderActionKind,
    FolderActionsMenuState, ImageToolTab, PromptStudioTab, ShellViewAction, ViewMode,
};

/// State snapshot consumed by [`render_app_header`].
#[derive(Debug, Clone)]
pub struct HeaderProps {
    pub folder_path: Option<String>,
    pub recent_folders: Vec<String>,
    pub view_mode: ViewMode,
    pub recursive: bool,
    pub image_count: usize,
    pub checked_count: usize,
    pub action_targets: Vec<String>,
    pub is_trash_folder: bool,
    pub can_undo: bool,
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
            view_mode: ViewMode::Single,
            recursive: false,
            image_count: 0,
            checked_count: 0,
            action_targets: Vec::new(),
            is_trash_folder: false,
            can_undo: false,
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
    let n = props.action_targets.len();
    if n > 1 || props.checked_count > 0 {
        format!(" · {n}")
    } else {
        String::new()
    }
}

/// Render the 2-row native GPUI application header matching ComfyView R6 parity.
pub fn render_app_header(props: &HeaderProps, on_action: ActionSink, _cx: &App) -> gpui_kit::Div {
    let segments = folder_breadcrumb_chips(props.folder_path.as_deref());
    let full_folder_tooltip = props
        .folder_path
        .as_deref()
        .map(bidi_ltr_path)
        .unwrap_or_else(|| "No folder open".to_string());
    let progress_label = props
        .index_progress
        .as_ref()
        .and_then(format_index_progress_label);

    let on_open_folder = on_action.clone();
    let on_recent_root = on_action.clone();
    let recent_folders = props.recent_folders.clone();
    let active_folder = props.folder_path.clone();
    let recursive = props.recursive;

    let on_folder_actions_open = on_action.clone();
    let on_folder_actions_pick = on_action.clone();
    let folder_actions_state = props.folder_actions_state;

    let on_debug = on_action.clone();
    let on_settings = on_action.clone();
    let on_view_tab = on_action.clone();
    let on_prompt_studio = on_action.clone();
    let on_image_tools = on_action.clone();
    let on_random = on_action.clone();
    let on_keep = on_action.clone();
    let on_trash = on_action.clone();
    let on_undo = on_action.clone();

    let keep_targets = props.action_targets.clone();
    let trash_targets = props.action_targets.clone();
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

    if segments.is_empty() {
        breadcrumb_row = breadcrumb_row.child(
            div()
                .text_xs()
                .text_color(rgb(TEXT_MUTED))
                .child(SharedString::from("No folder selected")),
        );
    } else {
        for (ix, seg) in segments.iter().enumerate() {
            if ix > 0 {
                breadcrumb_row = breadcrumb_row.child(
                    div()
                        .text_xs()
                        .text_color(rgb(TEXT_MUTED))
                        .child(SharedString::from("/")),
                );
            }
            let is_last = ix + 1 == segments.len();
            breadcrumb_row = breadcrumb_row.child(
                div()
                    .text_xs()
                    .font_weight(if is_last {
                        gpui_kit::FontWeight::SEMIBOLD
                    } else {
                        gpui_kit::FontWeight::NORMAL
                    })
                    .text_color(if is_last {
                        rgb(TEXT_PRIMARY)
                    } else {
                        rgb(TEXT_SECONDARY)
                    })
                    .whitespace_nowrap()
                    .child(SharedString::from(seg.clone())),
            );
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
            Button::new("header-recent-folders")
                .small()
                .ghost()
                .icon(Icon::new(IconName::ChevronDown))
                .tooltip("Recent Folders")
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu: PopupMenu, _, _| {
                    menu = menu.label("Recent Folders");
                    for path in &recent_folders {
                        let is_current = active_folder.as_deref() == Some(path.as_str());
                        let label = bidi_ltr_path(path);
                        let p_clone = path.clone();
                        let sink = on_recent_root.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label)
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
                }),
        );
    }

    top_left = top_left.child(breadcrumb_row);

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

    if !keep_targets.is_empty() {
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
                                on_keep(
                                    ShellViewAction::KeepTargets(keep_targets.clone()),
                                    window,
                                    cx,
                                );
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
                                on_trash(
                                    ShellViewAction::TrashTargets(trash_targets.clone()),
                                    window,
                                    cx,
                                );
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
}
