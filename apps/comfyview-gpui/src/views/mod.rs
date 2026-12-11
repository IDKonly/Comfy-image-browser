//! GPUI views, overlays, context menus, and modal dialogs for `apps/comfyview-gpui` (M2.1b+).
//!
//! Shared contracts (`ShellViewAction`, `UiAction`, `ActionSink`, `ContextMenuTarget`,
//! `CompareSlotTarget`, `bidi_ltr_path`, `split_breadcrumb_segments`) live here so each
//! submodule can be developed independently in parallel.

use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Icon, IconName, Sizable as _};
use gpui_kit::{div, rgb, App, FontWeight, ParentElement, Pixels, Point, Styled, Window};

pub use crate::app_state::{
    bidi_ltr_path, resolve_empty_state, ActiveOverlay, AutoClassifyPreview, EmptyStateAction,
    EmptyStateSpec, FolderActionConfirm, FolderActionKind, FolderActionsMenuState, ImageItemDto,
    ImageMetadataDto, ImageToolTab, LibraryViewModel, MoveNsfwPreview, MoveToNasPlan,
    PromptStudioTab, SearchFilterState, SessionViewModel, ShortcutsConfig, SortMethod, ToastLevel,
    ToastMessage, ToastQueue, ViewMode,
};
use crate::elements::compare_pane::CompareDiffTab;
use crate::theme::{TEXT_MUTED, TEXT_SECONDARY};

pub mod batch;
pub mod compare;
pub mod context_menu;
pub mod debug_panel;
pub mod dialogs;
pub mod filter_panel;
pub mod header;
pub mod inspector;
pub mod nas_move_dialog;
pub mod open_folder_dialog;
pub mod settings_modal;
pub mod sidebar;
pub mod single;
pub mod toast;
pub mod triage;

/// Compare slot identifier (`A`..`D`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareSlotTarget {
    A,
    B,
    C,
    D,
}

impl CompareSlotTarget {
    pub const ALL: [CompareSlotTarget; 4] = [
        CompareSlotTarget::A,
        CompareSlotTarget::B,
        CompareSlotTarget::C,
        CompareSlotTarget::D,
    ];

    pub fn index(self) -> usize {
        match self {
            CompareSlotTarget::A => 0,
            CompareSlotTarget::B => 1,
            CompareSlotTarget::C => 2,
            CompareSlotTarget::D => 3,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            CompareSlotTarget::A => "A",
            CompareSlotTarget::B => "B",
            CompareSlotTarget::C => "C",
            CompareSlotTarget::D => "D",
        }
    }
}

/// Source surface for right-click [`ImageContextMenu`](context_menu).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextMenuTarget {
    GridTile { index: usize, path: String },
    SingleImage { path: String },
    ComparePane { slot: usize, path: String },
}

impl ContextMenuTarget {
    pub fn path(&self) -> &str {
        match self {
            ContextMenuTarget::GridTile { path, .. }
            | ContextMenuTarget::SingleImage { path }
            | ContextMenuTarget::ComparePane { path, .. } => path,
        }
    }
}

/// Callback sink emitted by views and dialogs into the shell controller.
pub type ActionSink = Rc<dyn Fn(ShellViewAction, &mut Window, &mut App) + 'static>;

/// Callback notified when a boolean toggle in a modal/dialog updates host shell state.
pub type BoolWindowCallback = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// Unified UI action contract dispatched by all views, bars, menus, and modals.
#[derive(Debug, Clone, PartialEq)]
pub enum ShellViewAction {
    // View / selection navigation
    SetViewMode(ViewMode),
    SelectImage(usize),
    OpenSingleAt(usize),
    NextImage,
    PrevImage,
    RandomImage,
    ReloadFolder,
    ToggleCheck(usize),
    SelectCheckRange(usize),
    SetAllChecked(bool),
    SelectBatchRange(Option<(usize, usize)>),
    SetColumns(ViewMode, usize),
    SidebarResized {
        mode: ViewMode,
        width: f32,
    },

    // File operations & clipboard
    KeepTargets(Vec<String>),
    TrashTargets(Vec<String>),
    KeepActiveTargets(Option<ViewMode>),
    TrashActiveTargets(Option<ViewMode>),
    UndoLastMove,
    RedoLastMove,
    CopyImageToClipboard(String),
    RevealInExplorer(String),
    CopyText(String),

    // Filter & search
    ApplySearch {
        query: String,
        model: String,
        sampler: String,
        sort_method: SortMethod,
        recursive: bool,
        search_library_folders: bool,
    },
    ResetFilterModelSampler,
    ClearSearchFilters,
    ToggleSearchTag {
        tag: String,
        exclude: bool,
    },
    RequestTagSuggestions(String),
    ConfirmSaveSearchResults {
        dest_folder_name: String,
    },
    SimilaritySearch {
        path: String,
        num_tags: usize,
    },

    // Compare view & pairing
    AssignCompareSlot {
        slot: usize,
        path: String,
    },
    ClearCompareSlot(usize),
    ClearAllCompareSlots,
    SwapCompareSlots(usize, usize),
    SetCompareSlotCount(usize),
    ToggleCompareSync,
    FitCompareAll,
    ToggleCompareDiff,
    SetCompareFollow {
        enabled: bool,
        scope: Option<String>,
    },
    StartAutoPair {
        left_folder: String,
        right_folder: String,
        threshold: f32,
    },
    PickPairFolder {
        threshold: f32,
    },
    StepComparePair(isize),
    SetCompareThreshold(f32),
    RepairCompare,
    ExitComparePairing,
    SetCompareDiffTab(CompareDiffTab),
    ToggleCompareSharedTags,

    // Folder opening, Folder Actions & dialogs
    OpenFolder {
        path: String,
        recursive: bool,
    },
    ToggleFavoriteFolder(String),
    OpenOverlay(ActiveOverlay),
    OpenBatchCropFromSingle,
    CloseOverlay,
    TriggerFolderAction(FolderActionKind),
    ConfirmAutoClassify {
        folder: String,
        recursive: bool,
        enable_on_scan: bool,
    },
    ConfirmMoveNsfw {
        folder: String,
        recursive: bool,
    },
    StartNasMove(MoveToNasPlan),
    SaveSettings {
        settings: Box<comfy_core::settings::AppSettings>,
        mobile_password: Option<String>,
        nas_token: Option<String>,
    },
    ForgetNasMapping,

    // Overlays, context menu, debug & toasts
    SetFolderMenuOpen(bool),
    ToggleInspector,
    ToggleDebugPanel,
    RefreshDebugLogs,
    ConfirmInitializeDatabase,
    DismissToast(u64),
    OpenContextMenu {
        target: ContextMenuTarget,
        position: Point<Pixels>,
    },
    CloseContextMenu,
    OpenExternalUrl(String),
    ShowToast {
        message: String,
        level: ToastLevel,
    },
    DropPaths(Vec<PathBuf>),
}

/// Alias matching design documents referencing `UiAction` / `ShellCommand`.
pub type UiAction = ShellViewAction;
pub type ShellCommand = ShellViewAction;

/// Split a filesystem path into ordered LTR breadcrumb segments (forward slashes normalized),
/// preserving Windows drive roots (`C:/`) or UNC share prefixes (`//host/share`).
pub fn split_breadcrumb_segments(path: &str) -> Vec<String> {
    let norm = comfy_core::normalize_folder_scope(path);
    if norm.is_empty() {
        return Vec::new();
    }
    let mut segments = Vec::new();
    if let Some(rest) = norm.strip_prefix("//") {
        let mut parts = rest.split('/').filter(|s| !s.is_empty());
        match (parts.next(), parts.next()) {
            (Some(host), Some(share)) => segments.push(format!("//{host}/{share}")),
            (Some(host), None) => segments.push(format!("//{host}")),
            _ => {}
        }
        for part in parts {
            segments.push(part.to_string());
        }
        return segments;
    }

    let bytes = norm.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = format!("{}/", &norm[..2]);
        segments.push(drive);
        let tail = norm[2..].trim_start_matches('/');
        for part in tail.split('/').filter(|s| !s.is_empty()) {
            segments.push(part.to_string());
        }
        return segments;
    }

    if norm == "/" {
        segments.push("/".to_string());
        return segments;
    }
    if norm.starts_with('/') {
        segments.push("/".to_string());
    }
    for part in norm
        .trim_start_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
    {
        segments.push(part.to_string());
    }
    segments
}

/// Build `(raw_segment_label, cumulative_normalized_path)` pairs for every breadcrumb segment,
/// preserving Windows drive roots (`C:/`), UNC share roots (`//host/share`), and POSIX `/`.
pub fn breadcrumb_segment_targets(path: &str) -> Vec<(String, String)> {
    let segs = split_breadcrumb_segments(path);
    if segs.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(segs.len());
    let mut acc = String::new();
    for (ix, seg) in segs.into_iter().enumerate() {
        if ix == 0 {
            acc = seg.clone();
        } else if acc == "/" || acc.ends_with('/') {
            acc = format!("{acc}{seg}");
        } else {
            acc = format!("{acc}/{seg}");
        }
        out.push((seg, acc.clone()));
    }
    out
}

/// Resolve the normalized parent folder scope of `path`, returning `None` at drive (`C:/`),
/// UNC share (`//host/share`), or POSIX (`/`) roots.
pub fn parent_folder_scope(path: &str) -> Option<String> {
    let targets = breadcrumb_segment_targets(path);
    if targets.len() < 2 {
        None
    } else {
        Some(targets[targets.len() - 2].1.clone())
    }
}

/// Sanitize a search query into a valid single folder name under the active directory.
pub fn sanitize_search_folder_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_sep = false;
    for ch in raw.chars() {
        if matches!(
            ch,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'..='\x1f'
        ) {
            continue;
        }
        if ch.is_whitespace() || ch == '_' {
            if !prev_sep {
                out.push('_');
                prev_sep = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_sep = false;
        }
    }
    let trimmed = out.trim_matches(|c: char| c == '.' || c.is_whitespace() || c == '_');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "filtered_results".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Render a centered, contextual empty stage with a single Primary CTA (`Open Folder` or
/// `Clear Filters`) per `docs/ux_guidelines.md` §3 & §5.
pub fn render_empty_stage_state(
    id_prefix: &'static str,
    spec: EmptyStateSpec,
    on_action: ActionSink,
) -> gpui_kit::Div {
    let icon = match spec.action {
        EmptyStateAction::OpenFolder => IconName::FolderOpen,
        EmptyStateAction::ClearFilters => IconName::Close,
    };
    let action_kind = spec.action;

    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_3()
        .px_6()
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(TEXT_SECONDARY))
                        .child(spec.title),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(TEXT_MUTED))
                        .child(spec.detail),
                ),
        )
        .child(
            Button::new(gpui_kit::SharedString::from(format!(
                "{id_prefix}-empty-cta"
            )))
            .small()
            .primary()
            .icon(Icon::new(icon))
            .label(spec.action_label)
            .on_click(move |_, window, cx| {
                let act = match action_kind {
                    EmptyStateAction::OpenFolder => {
                        ShellViewAction::OpenOverlay(ActiveOverlay::OpenFolder)
                    }
                    EmptyStateAction::ClearFilters => ShellViewAction::ClearSearchFilters,
                };
                on_action(act, window, cx);
            }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_view_mode_inspector_visibility_and_switching() {
        let mut lib = LibraryViewModel {
            view_mode: ViewMode::Single,
            ..Default::default()
        };
        assert!(lib.show_inspector());
        lib.view_mode = ViewMode::Batch;
        assert!(lib.show_inspector());
        lib.view_mode = ViewMode::Triage;
        assert!(!lib.show_inspector());
        lib.view_mode = ViewMode::Compare;
        assert!(!lib.show_inspector());
    }

    #[test]
    fn test_view_header_bidi_path_isolation() {
        let mixed = r"C:\한글\2026_set\שלום\output";
        let isolated = bidi_ltr_path(mixed);
        assert!(isolated.starts_with('\u{2066}'));
        assert!(isolated.ends_with('\u{2069}'));
        assert!(isolated.contains("한글"));
        assert!(isolated.contains("2026_set"));

        let segs = split_breadcrumb_segments(mixed);
        assert_eq!(segs, vec!["C:/", "한글", "2026_set", "שלום", "output"]);

        let unc = split_breadcrumb_segments(r"\\nas-box\images\2026_set");
        assert_eq!(unc, vec!["//nas-box/images", "2026_set"]);

        // Cumulative breadcrumb targets & safe parent resolution
        assert_eq!(
            breadcrumb_segment_targets(r"E:\ComfyUI\output\2026-12-09"),
            vec![
                ("E:/".to_string(), "E:/".to_string()),
                ("ComfyUI".to_string(), "E:/ComfyUI".to_string()),
                ("output".to_string(), "E:/ComfyUI/output".to_string()),
                (
                    "2026-12-09".to_string(),
                    "E:/ComfyUI/output/2026-12-09".to_string()
                ),
            ]
        );
        assert_eq!(
            parent_folder_scope(r"E:\ComfyUI\output\2026-12-09").as_deref(),
            Some("E:/ComfyUI/output")
        );
        assert_eq!(parent_folder_scope("E:/"), None);
        assert_eq!(
            parent_folder_scope(r"\\nas-box\images\2026_set").as_deref(),
            Some("//nas-box/images")
        );
        assert_eq!(parent_folder_scope(r"\\nas-box\images"), None);
        assert_eq!(parent_folder_scope("/home/art").as_deref(), Some("/home"));
        assert_eq!(parent_folder_scope("/home").as_deref(), Some("/"));
        assert_eq!(parent_folder_scope("/"), None);
    }
}
