//! Pure application state, view models, shortcut guard/dispatch, undo/toast queues,
//! folder-action confirmations, and DTO contracts for custom GPUI elements (M2.1a).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::component::input::AnyInputState;
use gpui_kit::component::WindowExt as _;
use gpui_kit::{
    actions, App, EntityInputHandler as _, KeyBinding, Keystroke, KeystrokeEvent, Subscription,
    Window,
};
use serde::{Deserialize, Serialize};

use crate::ime::is_win32_imm_composing;
use crate::masonry::MasonryItem;

actions!(
    comfy_viewer,
    [
        NextImage,
        PrevImage,
        TrashOrDelete,
        KeepImage,
        ToggleBatchView,
        ToggleTriageView,
        ToggleCompareView,
        ToggleCheck,
        FocusSearch,
        RandomImage,
        UndoLastMove,
        RedoLastMove,
        SelectAllImages,
        ClearCheckedImages,
        PrevRow,
        NextRow,
        FirstImage,
        LastImage,
        PageUpImages,
        PageDownImages,
        NavigateBack,
        OpenFolderDialog,
        OpenParentFolder,
        ToggleInspector,
        ReloadFolder,
        ToggleDebugPanel,
        EscapeTopLayer,
    ]
);

/// Register fixed global/workspace GPUI key bindings (`Ctrl+Z`, `Ctrl+Shift+Z`, `Ctrl+Y`,
/// `Ctrl+A`, `Ctrl+Shift+A`, `Ctrl+O`, `Alt+Up`, `Ctrl+Alt+D`, `Escape`).
///
/// The 10 user-customizable single-key shortcuts and fallback `R` reload are evaluated
/// dynamically by [`ShortcutsConfig::resolve_keystroke`] inside the `ViewerWorkspace`
/// key handler so rebinding never requires clearing framework keymaps.
pub fn bind_viewer_fixed_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-z", UndoLastMove, Some("ViewerWorkspace")),
        KeyBinding::new("ctrl-shift-z", RedoLastMove, Some("ViewerWorkspace")),
        KeyBinding::new("ctrl-y", RedoLastMove, Some("ViewerWorkspace")),
        KeyBinding::new("ctrl-a", SelectAllImages, Some("ViewerWorkspace")),
        KeyBinding::new("ctrl-shift-a", ClearCheckedImages, Some("ViewerWorkspace")),
        KeyBinding::new("ctrl-o", OpenFolderDialog, Some("ViewerWorkspace")),
        KeyBinding::new("ctrl-i", ToggleInspector, Some("ViewerWorkspace")),
        KeyBinding::new("alt-up", OpenParentFolder, Some("ViewerWorkspace")),
        KeyBinding::new("ctrl-alt-d", ToggleDebugPanel, Some("ViewerWorkspace")),
        KeyBinding::new("escape", EscapeTopLayer, Some("ViewerWorkspace")),
    ]);
}

/// Flattened R6 top-level viewer modes (`Peaking` -> `Triage`, `Batch -> Compare` -> `Compare`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ViewMode {
    #[default]
    Single,
    Batch,
    Triage,
    Compare,
}

impl ViewMode {
    pub const ALL: [ViewMode; 4] = [
        ViewMode::Single,
        ViewMode::Batch,
        ViewMode::Triage,
        ViewMode::Compare,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ViewMode::Single => "Single",
            ViewMode::Batch => "Batch",
            ViewMode::Triage => "Triage",
            ViewMode::Compare => "Compare",
        }
    }

    pub fn key_context(self) -> &'static str {
        match self {
            ViewMode::Single => "SingleView",
            ViewMode::Batch => "BatchView",
            ViewMode::Triage => "TriageView",
            ViewMode::Compare => "CompareView",
        }
    }

    /// Map legacy `settings.json` (`viewMode`, `batchSubMode`) pairs onto flattened R6 `ViewMode`.
    pub fn from_legacy_viewer(view_mode: &str, batch_sub_mode: &str) -> Self {
        if view_mode.eq_ignore_ascii_case("Peaking") || view_mode.eq_ignore_ascii_case("Triage") {
            ViewMode::Triage
        } else if view_mode.eq_ignore_ascii_case("Compare")
            || (view_mode.eq_ignore_ascii_case("Batch")
                && batch_sub_mode.eq_ignore_ascii_case("compare"))
        {
            ViewMode::Compare
        } else if view_mode.eq_ignore_ascii_case("Batch") {
            ViewMode::Batch
        } else {
            ViewMode::Single
        }
    }

    /// Serialize back into legacy `settings.json` v1 (`viewMode`, `batchSubMode`) fields.
    pub fn to_legacy_viewer(self) -> (&'static str, &'static str) {
        match self {
            ViewMode::Single => ("Single", "grid"),
            ViewMode::Batch => ("Batch", "grid"),
            ViewMode::Triage => ("Peaking", "grid"),
            ViewMode::Compare => ("Batch", "compare"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PromptStudioTab {
    #[default]
    Workshop,
    TagTaxonomy,
    Recombiner,
    AiComposer,
}

impl PromptStudioTab {
    pub const ALL: [PromptStudioTab; 4] = [
        PromptStudioTab::Workshop,
        PromptStudioTab::TagTaxonomy,
        PromptStudioTab::Recombiner,
        PromptStudioTab::AiComposer,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PromptStudioTab::Workshop => "Workshop",
            PromptStudioTab::TagTaxonomy => "Tag Taxonomy",
            PromptStudioTab::Recombiner => "Recombiner",
            PromptStudioTab::AiComposer => "AI Composer",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ImageToolTab {
    #[default]
    BatchCrop,
    Converter,
    Shrink,
}

impl ImageToolTab {
    pub const ALL: [ImageToolTab; 3] = [
        ImageToolTab::BatchCrop,
        ImageToolTab::Converter,
        ImageToolTab::Shrink,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ImageToolTab::BatchCrop => "Batch Crop",
            ImageToolTab::Converter => "Converter",
            ImageToolTab::Shrink => "Shrink",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SortMethod {
    Newest,
    Oldest,
    #[default]
    NameAsc,
    NameDesc,
}

impl SortMethod {
    pub const ALL: [SortMethod; 4] = [
        SortMethod::NameAsc,
        SortMethod::NameDesc,
        SortMethod::Newest,
        SortMethod::Oldest,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SortMethod::NameAsc => "Name (A-Z)",
            SortMethod::NameDesc => "Name (Z-A)",
            SortMethod::Newest => "Newest",
            SortMethod::Oldest => "Oldest",
        }
    }

    pub fn as_setting_str(self) -> &'static str {
        match self {
            SortMethod::Newest => "Newest",
            SortMethod::Oldest => "Oldest",
            SortMethod::NameAsc => "NameAsc",
            SortMethod::NameDesc => "NameDesc",
        }
    }

    pub fn from_setting_str(raw: &str) -> Self {
        match raw {
            "Newest" => SortMethod::Newest,
            "Oldest" => SortMethod::Oldest,
            "NameDesc" => SortMethod::NameDesc,
            _ => SortMethod::NameAsc,
        }
    }

    pub fn to_core(self) -> comfy_core::types::SortMethod {
        match self {
            SortMethod::Newest => comfy_core::types::SortMethod::Newest,
            SortMethod::Oldest => comfy_core::types::SortMethod::Oldest,
            SortMethod::NameAsc => comfy_core::types::SortMethod::NameAsc,
            SortMethod::NameDesc => comfy_core::types::SortMethod::NameDesc,
        }
    }

    pub fn from_core(m: comfy_core::types::SortMethod) -> Self {
        match m {
            comfy_core::types::SortMethod::Newest => SortMethod::Newest,
            comfy_core::types::SortMethod::Oldest => SortMethod::Oldest,
            comfy_core::types::SortMethod::NameAsc => SortMethod::NameAsc,
            comfy_core::types::SortMethod::NameDesc => SortMethod::NameDesc,
        }
    }
}

/// Isolate a file or folder path with Unicode LRI (`U+2066`) / PDI (`U+2069`)
/// so Windows Bidi layout never visually reverses mixed RTL/CJK/ASCII segments or separators.
pub fn bidi_ltr_path(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let trimmed = path
        .strip_prefix('\u{2066}')
        .and_then(|s| s.strip_suffix('\u{2069}'))
        .unwrap_or(path);
    format!("\u{2066}{trimmed}\u{2069}")
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchFilterState {
    pub query: String,
    pub selected_model: String,
    pub selected_sampler: String,
    pub search_library_folders: bool,
    pub available_models: Vec<String>,
    pub available_samplers: Vec<String>,
    pub suggestions: Vec<String>,
    pub suggestion_index: usize,
    pub suggestions_open: bool,
}

impl SearchFilterState {
    pub fn has_criteria(&self) -> bool {
        !self.query.trim().is_empty()
            || !self.selected_model.trim().is_empty()
            || !self.selected_sampler.trim().is_empty()
            || self.search_library_folders
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyStateAction {
    OpenFolder,
    ClearFilters,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmptyStateSpec {
    pub title: &'static str,
    pub detail: &'static str,
    pub action_label: &'static str,
    pub action: EmptyStateAction,
}

/// Resolve contextual empty-stage copy and primary CTA (`Open Folder` vs `Clear Filters`).
pub fn resolve_empty_state(
    folder_path: Option<&str>,
    has_active_filter: bool,
    view_mode: ViewMode,
) -> EmptyStateSpec {
    if folder_path.filter(|s| !s.trim().is_empty()).is_none() {
        let detail = match view_mode {
            ViewMode::Single => "Open a folder or drop images here to begin.",
            ViewMode::Batch => "Open a folder to inspect prompt batches.",
            ViewMode::Triage => "Open a folder to start rapid triage.",
            ViewMode::Compare => "Open a folder to compare images.",
        };
        return EmptyStateSpec {
            title: "No folder open",
            detail,
            action_label: "Open Folder",
            action: EmptyStateAction::OpenFolder,
        };
    }

    if has_active_filter {
        return EmptyStateSpec {
            title: "No matching images",
            detail: "No images in this scope match the active search or filter.",
            action_label: "Clear Filters",
            action: EmptyStateAction::ClearFilters,
        };
    }

    EmptyStateSpec {
        title: "No images in this folder",
        detail: "Choose another folder or drop images here.",
        action_label: "Open Folder",
        action: EmptyStateAction::OpenFolder,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveOverlay {
    None,
    Settings,
    OpenFolder,
    NasMove,
    PromptStudio(PromptStudioTab),
    ImageTools(ImageToolTab),
    TagRefiner,
    Confirm(FolderActionConfirm),
}

// ---------------------------------------------------------------------------
// Image / Session / Library View-Models (mirrors `comfy-core::types` & `settings`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageItemDto {
    pub path: String,
    pub name: String,
    pub mtime: u64,
    pub size: u64,
    pub width: u32,
    pub height: u32,
    pub batch_key: u64,
}

impl ImageItemDto {
    pub fn from_image_info(
        info: &comfy_core::types::ImageInfo,
        width: u32,
        height: u32,
        batch_key: u64,
    ) -> Self {
        Self {
            path: info.path.clone(),
            name: info.name.clone(),
            mtime: info.mtime,
            size: info.size,
            width,
            height,
            batch_key,
        }
    }

    pub fn to_masonry_item(&self, id: u64, color_hint: u32) -> MasonryItem {
        let mut item = MasonryItem::new(
            id,
            self.path.clone(),
            self.name.clone(),
            self.mtime,
            self.width,
            self.height,
        );
        item.size = self.size;
        item.batch_key = self.batch_key;
        item.color_hint = color_hint;
        item
    }

    pub fn to_stable_masonry_item(&self, color_hint: u32) -> MasonryItem {
        self.to_masonry_item(crate::masonry::stable_image_id(&self.path), color_hint)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ImageMetadataDto {
    pub prompt: Option<String>,
    pub enhanced_prompt: Option<String>,
    pub negative_prompt: Option<String>,
    pub steps: Option<u32>,
    pub sampler: Option<String>,
    pub cfg: Option<f32>,
    pub seed: Option<u64>,
    pub model: Option<String>,
    pub raw: String,
}

impl ImageMetadataDto {
    pub fn from_core(meta: &comfy_core::types::ImageMetadata) -> Self {
        Self {
            prompt: meta.prompt.clone(),
            enhanced_prompt: meta.enhanced_prompt.clone(),
            negative_prompt: meta.negative_prompt.clone(),
            steps: meta.steps,
            sampler: meta.sampler.clone(),
            cfg: meta.cfg,
            seed: meta.seed,
            model: meta.model.clone(),
            raw: meta.raw.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderPositionDto {
    pub path: String,
    pub index: usize,
}

pub const MAX_RECENT_FOLDERS: usize = 10;
pub const MAX_FOLDER_POSITIONS: usize = 300;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionViewModel {
    pub folder_path: Option<String>,
    pub recent_folders: Vec<String>,
    pub favorite_folders: Vec<String>,
    pub folder_positions: HashMap<String, FolderPositionDto>,
    pub recursive: bool,
    pub sort_method: SortMethod,
    pub single_sidebar_width: f32,
    pub single_columns: usize,
    pub batch_sidebar_width: f32,
    pub batch_columns: usize,
    pub triage_columns: usize,
    pub inspector_collapsed: bool,
}

impl Default for SessionViewModel {
    fn default() -> Self {
        Self {
            folder_path: None,
            recent_folders: Vec::new(),
            favorite_folders: Vec::new(),
            folder_positions: HashMap::new(),
            recursive: false,
            sort_method: SortMethod::NameAsc,
            single_sidebar_width: 288.0,
            single_columns: 2,
            batch_sidebar_width: 288.0,
            batch_columns: 2,
            triage_columns: 4,
            inspector_collapsed: false,
        }
    }
}

impl SessionViewModel {
    pub fn push_recent_folder(&mut self, folder: impl Into<String>) {
        let folder = folder.into();
        let key = folder.to_ascii_lowercase();
        self.recent_folders
            .retain(|existing| existing.to_ascii_lowercase() != key);
        self.recent_folders.insert(0, folder);
        self.recent_folders.truncate(MAX_RECENT_FOLDERS);
    }

    pub fn set_columns_clamped(&mut self, mode: ViewMode, cols: usize) {
        let clamped = cols.clamp(1, 12);
        match mode {
            ViewMode::Single => self.single_columns = clamped,
            ViewMode::Batch => self.batch_columns = clamped,
            ViewMode::Triage => self.triage_columns = clamped,
            ViewMode::Compare => {}
        }
    }

    pub fn columns_for(&self, mode: ViewMode) -> usize {
        match mode {
            ViewMode::Single => self.single_columns.clamp(1, 12),
            ViewMode::Batch => self.batch_columns.clamp(1, 12),
            ViewMode::Triage => self.triage_columns.clamp(1, 12),
            ViewMode::Compare => 2,
        }
    }

    pub fn sync_from_settings(&mut self, settings: &comfy_core::settings::AppSettings) {
        self.folder_path = settings.session.folder_path.clone();
        self.recent_folders = settings.session.recent_folders.clone();
        self.favorite_folders = settings.session.favorite_folders.clone();
        self.folder_positions = settings
            .session
            .folder_positions
            .iter()
            .filter(|(k, _)| !k.trim().is_empty())
            .map(|(k, v)| {
                let norm_key = comfy_core::paths::normalize_folder_scope(k).to_lowercase();
                let norm_path = if v.path.trim().is_empty() {
                    String::new()
                } else {
                    comfy_core::paths::normalize_path(&v.path)
                };
                (
                    norm_key,
                    FolderPositionDto {
                        path: norm_path,
                        index: v.index,
                    },
                )
            })
            .collect();
        if let Some(ref fp) = settings.session.folder_path {
            if !fp.trim().is_empty() && settings.session.current_index > 0 {
                let active_key = comfy_core::paths::normalize_folder_scope(fp).to_lowercase();
                self.folder_positions
                    .entry(active_key)
                    .or_insert_with(|| FolderPositionDto {
                        path: String::new(),
                        index: settings.session.current_index,
                    });
            }
        }
        self.recursive = settings.viewer.recursive;
        self.sort_method = SortMethod::from_setting_str(&settings.viewer.sort_method);
        self.single_sidebar_width =
            (settings.viewer.single_sidebar_width as f32).clamp(180.0, 800.0);
        self.single_columns = (settings.viewer.single_columns as usize).clamp(1, 12);
        self.batch_sidebar_width = (settings.viewer.batch_sidebar_width as f32).clamp(180.0, 800.0);
        self.batch_columns = (settings.viewer.batch_columns as usize).clamp(1, 12);
        self.triage_columns = (settings.viewer.peaking_columns as usize).clamp(1, 12);
        self.inspector_collapsed = settings.viewer.inspector_collapsed;
    }
}

#[derive(Debug, Clone, Default)]
pub struct LibraryViewModel {
    pub images: Vec<ImageItemDto>,
    pub current_index: usize,
    pub selection_anchor: Option<usize>,
    pub current_metadata: Option<ImageMetadataDto>,
    pub checked_indices: BTreeSet<usize>,
    pub batch_map: HashMap<usize, (usize, usize)>,
    pub batch_range: Option<(usize, usize)>,
    pub view_mode: ViewMode,
    pub has_active_filter: bool,
}

impl LibraryViewModel {
    /// Inspector is automatically hidden in `Triage` and `Compare` views (R6).
    #[inline]
    pub fn show_inspector(&self) -> bool {
        matches!(self.view_mode, ViewMode::Single | ViewMode::Batch)
    }

    pub fn clamp_current_index(&mut self) {
        if self.images.is_empty() {
            self.current_index = 0;
            self.selection_anchor = None;
        } else {
            if self.current_index >= self.images.len() {
                self.current_index = self.images.len() - 1;
            }
            if let Some(anchor) = self.selection_anchor {
                if anchor >= self.images.len() {
                    self.selection_anchor = Some(self.images.len() - 1);
                }
            }
        }
    }

    fn effective_batch_range(&self) -> Option<(usize, usize)> {
        let len = self.images.len();
        if len == 0 || self.current_index >= len {
            return None;
        }
        let (start, end) = self.batch_range.unwrap_or_else(|| {
            self.batch_map
                .get(&self.current_index)
                .copied()
                .unwrap_or((self.current_index, self.current_index))
        });
        let lo = start.min(end).min(len - 1);
        let hi = start.max(end).min(len - 1);
        Some((lo, hi))
    }

    /// Resolve file-action target indices under `mode` without cloning `LibraryViewModel`:
    /// `checked_indices` -> `batch_range` (in `Batch`) -> `[current_index]`.
    pub fn resolve_action_target_indices_for_mode(&self, mode: ViewMode) -> Vec<usize> {
        if self.images.is_empty() {
            return Vec::new();
        }
        if !self.checked_indices.is_empty() {
            return self
                .checked_indices
                .range(..self.images.len())
                .copied()
                .collect();
        }
        if mode == ViewMode::Batch {
            if let Some((lo, hi)) = self.effective_batch_range() {
                return (lo..=hi).collect();
            }
        }
        if self.current_index < self.images.len() {
            vec![self.current_index]
        } else {
            Vec::new()
        }
    }

    /// Zero-allocation count of active file-action targets under `mode`.
    pub fn action_target_count_for_mode(&self, mode: ViewMode) -> usize {
        if self.images.is_empty() {
            return 0;
        }
        if !self.checked_indices.is_empty() {
            return self.checked_indices.range(..self.images.len()).count();
        }
        if mode == ViewMode::Batch {
            if let Some((lo, hi)) = self.effective_batch_range() {
                return hi - lo + 1;
            }
        }
        usize::from(self.current_index < self.images.len())
    }

    /// Zero-allocation count of active file-action targets in the current view mode.
    #[inline]
    pub fn action_target_count(&self) -> usize {
        self.action_target_count_for_mode(self.view_mode)
    }

    /// Resolve file-action targets matching `App.tsx:354-371`:
    /// `checked_indices` -> `batch_range` (in `Batch`) -> `[current_index]`.
    pub fn resolve_action_targets(&self) -> Vec<usize> {
        self.resolve_action_target_indices_for_mode(self.view_mode)
    }
}

// ---------------------------------------------------------------------------
// Undo Stack (cap 50)
// ---------------------------------------------------------------------------

pub const MAX_UNDO: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UndoActionKind {
    Keep,
    Trash,
    Move,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoImageEntry {
    pub info: ImageItemDto,
    pub index: usize,
    pub moved_to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoAction {
    pub kind: UndoActionKind,
    pub items: Vec<UndoImageEntry>,
    pub target_folder: String,
}

#[derive(Debug, Clone)]
pub struct UndoStack {
    entries: VecDeque<UndoAction>,
    max_len: usize,
}

impl Default for UndoStack {
    fn default() -> Self {
        Self::new(MAX_UNDO)
    }
}

impl UndoStack {
    pub fn new(max_len: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            max_len: max_len.max(1),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn push(&mut self, action: UndoAction) {
        if self.entries.len() == self.max_len {
            self.entries.pop_front();
        }
        self.entries.push_back(action);
    }

    pub fn pop(&mut self) -> Option<UndoAction> {
        self.entries.pop_back()
    }

    /// Re-push remaining unrestored items if an undo operation partially failed.
    pub fn repush_failed(&mut self, action: UndoAction) {
        if !action.items.is_empty() {
            self.push(action);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedoAction {
    pub kind: UndoActionKind,
    pub paths: Vec<String>,
    pub target_folder: String,
}

#[derive(Debug, Clone)]
pub struct RedoStack {
    entries: VecDeque<RedoAction>,
    max_len: usize,
}

impl Default for RedoStack {
    fn default() -> Self {
        Self::new(MAX_UNDO)
    }
}

impl RedoStack {
    pub fn new(max_len: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            max_len: max_len.max(1),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn push(&mut self, action: RedoAction) {
        if action.paths.is_empty() {
            return;
        }
        if self.entries.len() == self.max_len {
            self.entries.pop_front();
        }
        self.entries.push_back(action);
    }

    pub fn pop(&mut self) -> Option<RedoAction> {
        self.entries.pop_back()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

// ---------------------------------------------------------------------------
// Toast Queue (cap 5, 3s Info/Success, 7s Error)
// ---------------------------------------------------------------------------

pub const MAX_TOASTS: usize = 5;
pub const TOAST_UNDO_DURATION_MS: u64 = 5000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastLevel {
    Info,
    Success,
    Error,
}

impl ToastLevel {
    pub fn duration(self) -> Duration {
        match self {
            ToastLevel::Info | ToastLevel::Success => Duration::from_millis(3000),
            ToastLevel::Error => Duration::from_millis(7000),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastAction {
    UndoLastMove,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastMessage {
    pub id: u64,
    pub message: String,
    pub level: ToastLevel,
    pub action: Option<ToastAction>,
    pub created_at: Instant,
    pub expires_at: Instant,
}

#[derive(Debug, Clone)]
pub struct ToastQueue {
    items: VecDeque<ToastMessage>,
    next_id: u64,
    max_items: usize,
}

impl Default for ToastQueue {
    fn default() -> Self {
        Self::new(MAX_TOASTS)
    }
}

impl ToastQueue {
    pub fn new(max_items: usize) -> Self {
        Self {
            items: VecDeque::new(),
            next_id: 1,
            max_items: max_items.max(1),
        }
    }

    fn push_with_action_at(
        &mut self,
        message: impl Into<String>,
        level: ToastLevel,
        action: Option<ToastAction>,
        now: Instant,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        if self.items.len() == self.max_items {
            self.items.pop_front();
        }
        let duration = if action.is_some() {
            level
                .duration()
                .max(Duration::from_millis(TOAST_UNDO_DURATION_MS))
        } else {
            level.duration()
        };
        self.items.push_back(ToastMessage {
            id,
            message: message.into(),
            level,
            action,
            created_at: now,
            expires_at: now + duration,
        });
        id
    }

    pub fn push_at(&mut self, message: impl Into<String>, level: ToastLevel, now: Instant) -> u64 {
        self.push_with_action_at(message, level, None, now)
    }

    pub fn push(&mut self, message: impl Into<String>, level: ToastLevel) -> u64 {
        self.push_at(message, level, Instant::now())
    }

    pub fn push_undoable_at(
        &mut self,
        message: impl Into<String>,
        level: ToastLevel,
        now: Instant,
    ) -> u64 {
        self.push_with_action_at(message, level, Some(ToastAction::UndoLastMove), now)
    }

    pub fn push_undoable(&mut self, message: impl Into<String>, level: ToastLevel) -> u64 {
        self.push_undoable_at(message, level, Instant::now())
    }

    pub fn dismiss(&mut self, id: u64) -> bool {
        let before = self.items.len();
        self.items.retain(|t| t.id != id);
        self.items.len() != before
    }

    pub fn prune_expired(&mut self, now: Instant) -> usize {
        let before = self.items.len();
        self.items.retain(|t| t.expires_at > now);
        before - self.items.len()
    }

    pub fn items(&self) -> &VecDeque<ToastMessage> {
        &self.items
    }
}

// ---------------------------------------------------------------------------
// Shortcuts, Conflict/Shadow Check & Multi-Layer IME + Modal Guard
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ShortcutSlot {
    Next,
    Prev,
    Delete,
    Keep,
    Batch,
    Peaking,
    Compare,
    Check,
    Search,
    Random,
}

impl ShortcutSlot {
    pub fn label(self) -> &'static str {
        match self {
            ShortcutSlot::Next => "Next Image",
            ShortcutSlot::Prev => "Previous Image",
            ShortcutSlot::Delete => "Delete / Trash",
            ShortcutSlot::Keep => "Keep",
            ShortcutSlot::Batch => "Batch View",
            ShortcutSlot::Peaking => "Triage View",
            ShortcutSlot::Compare => "Compare View",
            ShortcutSlot::Check => "Toggle Check",
            ShortcutSlot::Search => "Focus Search",
            ShortcutSlot::Random => "Random Image",
        }
    }
}

/// Priority order matching `App.tsx:613-660` & `SettingsModal.tsx:169-179`.
pub const SHORTCUT_PRIORITY: [ShortcutSlot; 10] = [
    ShortcutSlot::Next,
    ShortcutSlot::Prev,
    ShortcutSlot::Delete,
    ShortcutSlot::Keep,
    ShortcutSlot::Batch,
    ShortcutSlot::Peaking,
    ShortcutSlot::Compare,
    ShortcutSlot::Check,
    ShortcutSlot::Random,
    ShortcutSlot::Search,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerCommand {
    NextImage,
    PrevImage,
    TrashOrDelete,
    KeepImage,
    ToggleBatchView,
    ToggleTriageView,
    ToggleCompareView,
    ToggleCheck,
    FocusSearch,
    RandomImage,
    UndoLastMove,
    RedoLastMove,
    SelectAllImages,
    ClearCheckedImages,
    PrevRow,
    NextRow,
    FirstImage,
    LastImage,
    PageUpImages,
    PageDownImages,
    NavigateBack,
    OpenFolderDialog,
    OpenParentFolder,
    ToggleInspector,
    ReloadFolder,
    ToggleDebugPanel,
    EscapeTopLayer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ShortcutsConfig {
    pub next: String,
    pub prev: String,
    pub delete: String,
    pub keep: String,
    pub batch: String,
    pub peaking: String,
    pub compare: String,
    pub check: String,
    pub search: String,
    pub random: String,
}

impl Default for ShortcutsConfig {
    fn default() -> Self {
        Self {
            next: "ArrowRight".to_string(),
            prev: "ArrowLeft".to_string(),
            delete: "Delete".to_string(),
            keep: "k".to_string(),
            batch: "b".to_string(),
            peaking: "p".to_string(),
            compare: "c".to_string(),
            check: " ".to_string(),
            search: "/".to_string(),
            random: "q".to_string(),
        }
    }
}

/// Normalize JS/settings shortcut names into GPUI key names, rejecting unassignable keys.
pub fn normalize_key_to_gpui(raw: &str) -> Option<String> {
    if raw == " " {
        return Some("space".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "tab" | "escape" | "esc" | "enter" | "return" | "backspace" | "shift" | "control"
        | "ctrl" | "alt" | "meta" | "super" | "capslock" | "contextmenu" | "unidentified" => None,
        "arrowright" | "right" => Some("right".to_string()),
        "arrowleft" | "left" => Some("left".to_string()),
        "arrowup" | "up" => Some("up".to_string()),
        "arrowdown" | "down" => Some("down".to_string()),
        "delete" | "del" => Some("delete".to_string()),
        "space" | "spacebar" => Some("space".to_string()),
        _ if lower.chars().count() == 1 => Some(lower),
        _ => Some(lower),
    }
}

impl ShortcutsConfig {
    pub fn from_core(s: &comfy_core::settings::Shortcuts) -> Self {
        Self {
            next: s.next.clone(),
            prev: s.prev.clone(),
            delete: s.delete.clone(),
            keep: s.keep.clone(),
            batch: s.batch.clone(),
            peaking: s.peaking.clone(),
            compare: s.compare.clone(),
            check: s.check.clone(),
            search: s.search.clone(),
            random: s.random.clone(),
        }
    }

    pub fn to_core(&self) -> comfy_core::settings::Shortcuts {
        comfy_core::settings::Shortcuts {
            next: self.next.clone(),
            prev: self.prev.clone(),
            delete: self.delete.clone(),
            keep: self.keep.clone(),
            batch: self.batch.clone(),
            peaking: self.peaking.clone(),
            compare: self.compare.clone(),
            check: self.check.clone(),
            search: self.search.clone(),
            random: self.random.clone(),
        }
    }

    pub fn get(&self, slot: ShortcutSlot) -> &str {
        match slot {
            ShortcutSlot::Next => &self.next,
            ShortcutSlot::Prev => &self.prev,
            ShortcutSlot::Delete => &self.delete,
            ShortcutSlot::Keep => &self.keep,
            ShortcutSlot::Batch => &self.batch,
            ShortcutSlot::Peaking => &self.peaking,
            ShortcutSlot::Compare => &self.compare,
            ShortcutSlot::Check => &self.check,
            ShortcutSlot::Search => &self.search,
            ShortcutSlot::Random => &self.random,
        }
    }

    pub fn set(&mut self, slot: ShortcutSlot, key: impl Into<String>) {
        let val = key.into();
        match slot {
            ShortcutSlot::Next => self.next = val,
            ShortcutSlot::Prev => self.prev = val,
            ShortcutSlot::Delete => self.delete = val,
            ShortcutSlot::Keep => self.keep = val,
            ShortcutSlot::Batch => self.batch = val,
            ShortcutSlot::Peaking => self.peaking = val,
            ShortcutSlot::Compare => self.compare = val,
            ShortcutSlot::Check => self.check = val,
            ShortcutSlot::Search => self.search = val,
            ShortcutSlot::Random => self.random = val,
        }
    }

    /// Detect duplicate shortcut assignments and `'r'` reload shadowing (`SettingsModal.tsx:169-179`).
    pub fn analyze_conflicts(&self) -> HashMap<ShortcutSlot, String> {
        let mut notes = HashMap::new();
        let mut claimed: HashMap<String, ShortcutSlot> = HashMap::new();
        for slot in SHORTCUT_PRIORITY {
            let Some(norm) = normalize_key_to_gpui(self.get(slot)) else {
                continue;
            };
            if let Some(&first_slot) = claimed.get(&norm) {
                notes.insert(
                    slot,
                    format!("Same key as \"{}\", which takes it", first_slot.label()),
                );
            } else {
                claimed.insert(norm.clone(), slot);
                if norm == "r" {
                    notes.insert(slot, "R no longer reloads while this is set".to_string());
                }
            }
        }
        notes
    }

    /// Resolve an incoming GPUI [`Keystroke`] against fixed chords (`Ctrl+Z`, `Ctrl+Shift+Z`,
    /// `Ctrl+Y`, `Ctrl+A`, `Ctrl+Shift+A`, `Alt+Left`, `Ctrl+Alt+D`, `Esc`),
    /// the 10 priority-ordered customizable shortcuts, fallback `'r'` reload, and built-in
    /// grid navigation (`Up`/`Down`/`Home`/`End`/`PageUp`/`PageDown`/`Backspace`).
    pub fn resolve_keystroke(
        &self,
        keystroke: &Keystroke,
        has_images: bool,
    ) -> Option<ViewerCommand> {
        let key = keystroke.key.as_str();
        let m = &keystroke.modifiers;

        if m.control && m.alt && !m.shift && !m.platform && key.eq_ignore_ascii_case("d") {
            return Some(ViewerCommand::ToggleDebugPanel);
        }
        if m.control && !m.alt && !m.shift && !m.platform && key.eq_ignore_ascii_case("z") {
            return Some(ViewerCommand::UndoLastMove);
        }
        if m.control && !m.alt && m.shift && !m.platform && key.eq_ignore_ascii_case("z") {
            return Some(ViewerCommand::RedoLastMove);
        }
        if m.control && !m.alt && !m.shift && !m.platform && key.eq_ignore_ascii_case("y") {
            return Some(ViewerCommand::RedoLastMove);
        }
        if m.control && !m.alt && !m.shift && !m.platform && key.eq_ignore_ascii_case("a") {
            return has_images.then_some(ViewerCommand::SelectAllImages);
        }
        if m.control && !m.alt && m.shift && !m.platform && key.eq_ignore_ascii_case("a") {
            return has_images.then_some(ViewerCommand::ClearCheckedImages);
        }
        if m.control && !m.alt && !m.shift && !m.platform && key.eq_ignore_ascii_case("o") {
            return Some(ViewerCommand::OpenFolderDialog);
        }
        if m.control && !m.alt && !m.shift && !m.platform && key.eq_ignore_ascii_case("i") {
            return Some(ViewerCommand::ToggleInspector);
        }
        if !m.control
            && m.alt
            && !m.shift
            && !m.platform
            && (key.eq_ignore_ascii_case("up") || key.eq_ignore_ascii_case("arrowup"))
        {
            return Some(ViewerCommand::OpenParentFolder);
        }
        if !m.control
            && m.alt
            && !m.shift
            && !m.platform
            && (key.eq_ignore_ascii_case("left") || key.eq_ignore_ascii_case("arrowleft"))
        {
            return has_images.then_some(ViewerCommand::NavigateBack);
        }
        if !m.control && !m.alt && !m.shift && !m.platform && key == "escape" {
            return Some(ViewerCommand::EscapeTopLayer);
        }

        // Customizable single-key shortcuts ignore Ctrl/Alt/Platform chords.
        if m.control || m.alt || m.platform {
            return None;
        }

        if !m.shift && key.eq_ignore_ascii_case("backspace") {
            return has_images.then_some(ViewerCommand::NavigateBack);
        }

        let norm_event = normalize_key_to_gpui(key)?;
        // Block Shift+Delete, Shift+Space, Shift+Arrow*, Shift+<letter>, etc. from firing
        // unmodified single-key shortcuts, while still allowing shifted punctuation symbols (e.g. `?`).
        let is_non_shifted_key =
            norm_event.len() > 1 || norm_event.chars().all(|c| c.is_ascii_alphanumeric());
        if m.shift && is_non_shifted_key {
            return None;
        }

        for slot in SHORTCUT_PRIORITY {
            if normalize_key_to_gpui(self.get(slot)).as_deref() == Some(norm_event.as_str()) {
                let cmd = match slot {
                    ShortcutSlot::Next => ViewerCommand::NextImage,
                    ShortcutSlot::Prev => ViewerCommand::PrevImage,
                    ShortcutSlot::Delete => ViewerCommand::TrashOrDelete,
                    ShortcutSlot::Keep => ViewerCommand::KeepImage,
                    ShortcutSlot::Batch => ViewerCommand::ToggleBatchView,
                    ShortcutSlot::Peaking => ViewerCommand::ToggleTriageView,
                    ShortcutSlot::Compare => ViewerCommand::ToggleCompareView,
                    ShortcutSlot::Check => ViewerCommand::ToggleCheck,
                    ShortcutSlot::Search => ViewerCommand::FocusSearch,
                    ShortcutSlot::Random => ViewerCommand::RandomImage,
                };
                let needs_image = !matches!(
                    cmd,
                    ViewerCommand::FocusSearch
                        | ViewerCommand::ToggleBatchView
                        | ViewerCommand::ToggleTriageView
                        | ViewerCommand::ToggleCompareView
                );
                if needs_image && !has_images {
                    return None;
                }
                return Some(cmd);
            }
        }

        if norm_event == "r" && has_images {
            return Some(ViewerCommand::ReloadFolder);
        }

        if has_images && !m.shift {
            match norm_event.as_str() {
                "up" => return Some(ViewerCommand::PrevRow),
                "down" => return Some(ViewerCommand::NextRow),
                "home" => return Some(ViewerCommand::FirstImage),
                "end" => return Some(ViewerCommand::LastImage),
                "pageup" | "page_up" => return Some(ViewerCommand::PageUpImages),
                "pagedown" | "page_down" => return Some(ViewerCommand::PageDownImages),
                _ => {}
            }
        }

        None
    }
}

/// Pure guard inputs evaluated before dispatching any global/viewer shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShortcutGuardInput {
    pub ime_active_flag: bool,
    pub win32_imm_composing: bool,
    pub component_input_marked: bool,
    pub custom_ime_input_composing: bool,
    pub has_focused_text_input: bool,
    pub has_active_dialog: bool,
    pub has_active_sheet: bool,
    pub context_menu_open: bool,
    pub dropdown_open: bool,
    pub overlay_open: bool,
    pub debug_panel_open: bool,
}

impl ShortcutGuardInput {
    pub fn is_ime_composing(&self) -> bool {
        self.ime_active_flag
            || self.win32_imm_composing
            || self.component_input_marked
            || self.custom_ime_input_composing
    }
}

/// Returns `true` when `command` is allowed to dispatch under the active IME/typing/modal state.
pub fn should_dispatch_viewer_shortcut(command: ViewerCommand, guard: &ShortcutGuardInput) -> bool {
    if guard.is_ime_composing() {
        return false;
    }
    if command == ViewerCommand::EscapeTopLayer {
        return !(guard.has_active_dialog
            || guard.has_active_sheet
            || guard.context_menu_open
            || guard.dropdown_open);
    }
    if guard.has_focused_text_input {
        return false;
    }
    if guard.has_active_dialog
        || guard.has_active_sheet
        || guard.context_menu_open
        || guard.dropdown_open
        || guard.overlay_open
    {
        return false;
    }
    true
}

/// Inspect GPUI `gpui-component` focused input (`Input`/`Textarea`/`Editor`) for active IME marked text,
/// compensating for `gpui-base 0.11.0` not guarding `Enter`/`Escape` on `ime_marked_range`.
pub fn focused_component_input_has_marked_text(window: &mut Window, cx: &mut App) -> bool {
    let Some(focused) = window.focused_input(cx) else {
        return false;
    };
    match focused {
        AnyInputState::Input(state) => {
            state.update(cx, |s, cx| s.marked_text_range(window, cx).is_some())
        }
        AnyInputState::Textarea(state) => {
            state.update(cx, |s, cx| s.marked_text_range(window, cx).is_some())
        }
        AnyInputState::Editor(state) => {
            state.update(cx, |s, cx| s.marked_text_range(window, cx).is_some())
        }
        AnyInputState::Otp(_) => false,
    }
}

/// Unmark/commit any active IME composition on the currently focused `gpui-component` input.
/// Returns `true` if a focused component input had active marked text that was unmarked.
pub fn unmark_focused_component_input(window: &mut Window, cx: &mut App) -> bool {
    let Some(focused) = window.focused_input(cx) else {
        return false;
    };
    match focused {
        AnyInputState::Input(state) => state.update(cx, |s, cx| {
            if s.marked_text_range(window, cx).is_some() {
                s.unmark_text(window, cx);
                true
            } else {
                false
            }
        }),
        AnyInputState::Textarea(state) => state.update(cx, |s, cx| {
            if s.marked_text_range(window, cx).is_some() {
                s.unmark_text(window, cx);
                true
            } else {
                false
            }
        }),
        AnyInputState::Editor(state) => state.update(cx, |s, cx| {
            if s.marked_text_range(window, cx).is_some() {
                s.unmark_text(window, cx);
                true
            } else {
                false
            }
        }),
        AnyInputState::Otp(_) => false,
    }
}

/// Returns `true` when `Enter`/`Return`/`Escape` must be intercepted during active IME composition
/// so `gpui-base` `InputBaseState::enter`/`escape` and parent modals do not consume the key.
pub fn should_intercept_ime_enter_escape(
    keystroke: &Keystroke,
    component_input_marked: bool,
    custom_ime_input_composing: bool,
) -> bool {
    (component_input_marked || custom_ime_input_composing)
        && matches!(keystroke.key.as_str(), "enter" | "return" | "escape")
}

/// Intercepts `Enter`/`Return`/`Escape` while a focused `gpui-component` input has active
/// `marked_text_range` (or `custom_ime_input_composing` is true), unmarking component input
/// cleanly and calling `cx.stop_propagation()`. Returns `true` if intercepted.
pub fn intercept_component_input_ime_keystroke(
    event: &KeystrokeEvent,
    custom_ime_input_composing: bool,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let component_marked = focused_component_input_has_marked_text(window, cx);
    if should_intercept_ime_enter_escape(
        &event.keystroke,
        component_marked,
        custom_ime_input_composing,
    ) {
        if component_marked {
            let _ = unmark_focused_component_input(window, cx);
        }
        cx.stop_propagation();
        true
    } else {
        false
    }
}

/// Standalone `cx.intercept_keystrokes` guard for `gpui-component` inputs during IME composition.
pub fn install_component_input_ime_guard(cx: &mut App) -> Subscription {
    cx.intercept_keystrokes(
        |event: &KeystrokeEvent, window: &mut Window, cx: &mut App| {
            let _ = intercept_component_input_ime_keystroke(event, false, window, cx);
        },
    )
}

/// Collect live [`ShortcutGuardInput`] from the GPUI window, Win32 `HWND`, and shell flags.
#[allow(clippy::too_many_arguments)]
pub fn collect_shortcut_guard(
    hwnd: Option<isize>,
    ime_active_flag: &AtomicBool,
    custom_ime_input_composing: bool,
    custom_text_input_focused: bool,
    context_menu_open: bool,
    dropdown_open: bool,
    overlay_open: bool,
    debug_panel_open: bool,
    window: &mut Window,
    cx: &mut App,
) -> ShortcutGuardInput {
    let component_input_marked = focused_component_input_has_marked_text(window, cx);
    let has_focused_text_input = custom_text_input_focused || window.has_focused_input(cx);
    let has_active_dialog = window.has_active_dialog(cx);
    let has_active_sheet = window.has_active_sheet(cx);

    ShortcutGuardInput {
        ime_active_flag: ime_active_flag.load(Ordering::Acquire),
        win32_imm_composing: hwnd.is_some_and(is_win32_imm_composing),
        component_input_marked,
        custom_ime_input_composing,
        has_focused_text_input,
        has_active_dialog,
        has_active_sheet,
        context_menu_open,
        dropdown_open,
        overlay_open,
        debug_panel_open,
    }
}

// ---------------------------------------------------------------------------
// Escape Layer Stack (LIFO coordination with modals, menus, tools)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscapeLayerEntry {
    pub id: String,
    pub priority: u8,
}

#[derive(Debug, Clone, Default)]
pub struct EscapeLayerStack {
    layers: Vec<EscapeLayerEntry>,
}

impl EscapeLayerStack {
    pub fn push(&mut self, id: impl Into<String>, priority: u8) {
        let id = id.into();
        self.layers.retain(|e| e.id != id);
        self.layers.push(EscapeLayerEntry { id, priority });
        self.layers.sort_by_key(|e| e.priority);
    }

    pub fn pop(&mut self, id: &str) -> bool {
        let before = self.layers.len();
        self.layers.retain(|e| e.id != id);
        self.layers.len() != before
    }

    pub fn top(&self) -> Option<&EscapeLayerEntry> {
        self.layers.last()
    }

    pub fn pop_top(&mut self) -> Option<EscapeLayerEntry> {
        self.layers.pop()
    }

    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Folder Actions Confirmation Models (replaces 1-click Sort / Move NSFW)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderActionKind {
    AutoClassify,
    MoveNsfw,
    MoveToNas,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoClassifyPreview {
    pub folder: String,
    pub recursive: bool,
    pub total_moved: usize,
    pub folder_summary: Vec<(String, usize)>,
    pub non_undoable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveNsfwPreview {
    pub folder: String,
    pub recursive: bool,
    pub target_subdir: String,
    pub tag_count: usize,
    pub planned_moves: Option<usize>,
    pub scanned: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveToNasPlan {
    pub source_paths: Vec<String>,
    pub remote_folder: String,
    pub delete_local: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderActionConfirm {
    AutoClassify(AutoClassifyPreview),
    MoveNsfw(MoveNsfwPreview),
    MoveToNas(MoveToNasPlan),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FolderActionsMenuState {
    pub has_folder: bool,
    pub has_selection_or_current: bool,
    pub nsfw_tags_configured: bool,
}

impl FolderActionsMenuState {
    pub fn can_run(self, kind: FolderActionKind) -> bool {
        match kind {
            FolderActionKind::AutoClassify => self.has_folder,
            FolderActionKind::MoveNsfw => self.has_folder && self.nsfw_tags_configured,
            FolderActionKind::MoveToNas => self.has_folder && self.has_selection_or_current,
        }
    }
}

// ---------------------------------------------------------------------------
// Pure DTO Contracts for Custom GPUI Elements
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MasonryTileMeta {
    pub item: MasonryItem,
    pub path: String,
    pub name: String,
    pub is_checked: bool,
    pub is_current: bool,
    pub compare_badge: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoomPanImageRef {
    pub path: String,
    pub mtime: u64,
    pub size_bytes: u64,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZoomPanViewState {
    pub zoom: f32,
    pub pan: (f32, f32),
    pub fit_to_view: bool,
}

impl Default for ZoomPanViewState {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: (0.0, 0.0),
            fit_to_view: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowNodeDto {
    pub id: String,
    pub class_type: String,
    pub title: String,
    pub values: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowSummaryDto {
    pub available: bool,
    pub source: String,
    pub nodes: Vec<WorkflowNodeDto>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompareSlotState {
    pub label: &'static str,
    pub path: Option<String>,
    pub metadata: Option<ImageMetadataDto>,
    pub workflow: Option<WorkflowSummaryDto>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CropRectDto {
    pub id: u64,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchCropStateDto {
    pub rects: Vec<CropRectDto>,
    pub selected_ids: BTreeSet<u64>,
    pub locked_ratio: Option<(u32, u32)>,
    pub snap_enabled: bool,
    pub fill_color_rgb: [u8; 3],
    pub grid_rows: u32,
    pub grid_cols: u32,
    pub recent_grids: Vec<[u32; 2]>,
    pub recent_ratios: Vec<[u32; 2]>,
    pub clipboard_size: Option<(i32, i32)>,
}

impl Default for BatchCropStateDto {
    fn default() -> Self {
        Self {
            rects: Vec::new(),
            selected_ids: BTreeSet::new(),
            locked_ratio: None,
            snap_enabled: true,
            fill_color_rgb: [255, 255, 255],
            grid_rows: 2,
            grid_cols: 2,
            recent_grids: vec![[2, 2], [3, 3], [4, 4]],
            recent_ratios: vec![[1, 1], [3, 2], [16, 9]],
            clipboard_size: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagPickerItemDto {
    pub tag: String,
    pub reach: usize,
    pub tone: crate::elements::tag_picker_grid::TagTone,
    pub dimmed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{Modifiers, TestAppContext};

    #[test]
    fn view_mode_legacy_roundtrip_flattens_peaking_and_compare() {
        assert_eq!(
            ViewMode::from_legacy_viewer("Peaking", "grid"),
            ViewMode::Triage
        );
        assert_eq!(
            ViewMode::from_legacy_viewer("Batch", "compare"),
            ViewMode::Compare
        );
        assert_eq!(
            ViewMode::from_legacy_viewer("Batch", "grid"),
            ViewMode::Batch
        );
        assert_eq!(
            ViewMode::from_legacy_viewer("Single", "grid"),
            ViewMode::Single
        );
        assert_eq!(ViewMode::Triage.to_legacy_viewer(), ("Peaking", "grid"));
        assert_eq!(ViewMode::Compare.to_legacy_viewer(), ("Batch", "compare"));
    }

    #[test]
    fn library_show_inspector_and_target_resolution_match_r6() {
        let mut lib = LibraryViewModel {
            images: vec![
                ImageItemDto {
                    path: "C:/a.png".into(),
                    name: "a.png".into(),
                    mtime: 1,
                    size: 10,
                    width: 512,
                    height: 512,
                    batch_key: 1,
                },
                ImageItemDto {
                    path: "C:/b.png".into(),
                    name: "b.png".into(),
                    mtime: 2,
                    size: 10,
                    width: 512,
                    height: 512,
                    batch_key: 1,
                },
                ImageItemDto {
                    path: "C:/c.png".into(),
                    name: "c.png".into(),
                    mtime: 3,
                    size: 10,
                    width: 512,
                    height: 512,
                    batch_key: 2,
                },
            ],
            ..Default::default()
        };
        lib.current_index = 2;
        lib.batch_range = Some((0, 1));

        lib.view_mode = ViewMode::Single;
        assert!(lib.show_inspector());
        assert_eq!(lib.resolve_action_targets(), vec![2]);

        lib.view_mode = ViewMode::Batch;
        assert!(lib.show_inspector());
        assert_eq!(lib.resolve_action_targets(), vec![0, 1]);

        lib.view_mode = ViewMode::Triage;
        assert!(!lib.show_inspector());
        lib.checked_indices.insert(0);
        lib.checked_indices.insert(2);
        assert_eq!(lib.resolve_action_targets(), vec![0, 2]);

        lib.view_mode = ViewMode::Compare;
        assert!(!lib.show_inspector());
    }

    #[test]
    fn undo_stack_caps_at_50_and_toast_queue_caps_at_5_with_expiry() {
        let mut undo = UndoStack::default();
        for i in 0..60usize {
            undo.push(UndoAction {
                kind: UndoActionKind::Trash,
                items: vec![],
                target_folder: format!("folder_{i}"),
            });
        }
        assert_eq!(undo.len(), MAX_UNDO);
        assert_eq!(undo.pop().unwrap().target_folder, "folder_59");

        let t0 = Instant::now();
        let mut toasts = ToastQueue::default();
        for i in 0..7 {
            toasts.push_at(format!("msg {i}"), ToastLevel::Info, t0);
        }
        assert_eq!(toasts.items().len(), MAX_TOASTS);
        assert_eq!(toasts.items().front().unwrap().message, "msg 2");

        let err_id = toasts.push_at("boom", ToastLevel::Error, t0);
        assert_eq!(toasts.prune_expired(t0 + Duration::from_millis(3500)), 4);
        assert_eq!(toasts.items().len(), 1);
        assert_eq!(toasts.items().front().unwrap().id, err_id);
        assert_eq!(toasts.prune_expired(t0 + Duration::from_millis(7500)), 1);
        assert!(toasts.items().is_empty());
    }

    #[test]
    fn shortcuts_priority_r_shadow_and_ime_modal_guards() {
        let cfg = ShortcutsConfig {
            keep: "r".to_string(),
            random: "k".to_string(),
            search: "k".to_string(),
            ..Default::default()
        };
        let notes = cfg.analyze_conflicts();
        assert_eq!(
            notes.get(&ShortcutSlot::Keep).map(String::as_str),
            Some("R no longer reloads while this is set")
        );
        assert_eq!(
            notes.get(&ShortcutSlot::Search).map(String::as_str),
            Some("Same key as \"Random Image\", which takes it")
        );

        let ks_r = Keystroke::parse("r").unwrap();
        assert_eq!(
            cfg.resolve_keystroke(&ks_r, true),
            Some(ViewerCommand::KeepImage)
        );

        let default_cfg = ShortcutsConfig::default();
        assert_eq!(
            default_cfg.resolve_keystroke(&ks_r, true),
            Some(ViewerCommand::ReloadFolder)
        );
        assert_eq!(
            default_cfg.resolve_keystroke(&Keystroke::parse("space").unwrap(), true),
            Some(ViewerCommand::ToggleCheck)
        );
        assert_eq!(
            default_cfg.resolve_keystroke(&Keystroke::parse("ctrl-alt-d").unwrap(), false),
            Some(ViewerCommand::ToggleDebugPanel)
        );
        assert_eq!(
            default_cfg.resolve_keystroke(&Keystroke::parse("ctrl-o").unwrap(), false),
            Some(ViewerCommand::OpenFolderDialog)
        );
        assert_eq!(
            default_cfg.resolve_keystroke(&Keystroke::parse("alt-up").unwrap(), false),
            Some(ViewerCommand::OpenParentFolder)
        );
        assert_eq!(normalize_key_to_gpui("Tab"), None);
        assert_eq!(
            normalize_key_to_gpui("ArrowRight"),
            Some("right".to_string())
        );

        // Guard verification: IME blocks everything; floating DebugPanel does NOT block viewer navigation
        let mut guard = ShortcutGuardInput::default();
        assert!(should_dispatch_viewer_shortcut(
            ViewerCommand::KeepImage,
            &guard
        ));

        guard.component_input_marked = true;
        assert!(!should_dispatch_viewer_shortcut(
            ViewerCommand::EscapeTopLayer,
            &guard
        ));
        assert!(!should_dispatch_viewer_shortcut(
            ViewerCommand::KeepImage,
            &guard
        ));
        guard.component_input_marked = false;

        guard.debug_panel_open = true;
        assert!(should_dispatch_viewer_shortcut(
            ViewerCommand::KeepImage,
            &guard
        ));
        assert!(should_dispatch_viewer_shortcut(
            ViewerCommand::NextImage,
            &guard
        ));
        assert!(should_dispatch_viewer_shortcut(
            ViewerCommand::ToggleDebugPanel,
            &guard
        ));
        assert!(should_dispatch_viewer_shortcut(
            ViewerCommand::EscapeTopLayer,
            &guard
        ));

        guard.has_active_dialog = true;
        assert!(!should_dispatch_viewer_shortcut(
            ViewerCommand::ToggleDebugPanel,
            &guard
        ));

        // Verify modified single keys (including Shift+Delete and Shift+letter) don't trigger single-key shortcuts
        let ctrl_k = Keystroke {
            key: "k".to_string(),
            modifiers: Modifiers::control(),
            ..Default::default()
        };
        assert_eq!(default_cfg.resolve_keystroke(&ctrl_k, true), None);

        let shift_del = Keystroke {
            key: "delete".to_string(),
            modifiers: Modifiers::shift(),
            ..Default::default()
        };
        assert_eq!(default_cfg.resolve_keystroke(&shift_del, true), None);

        let shift_k = Keystroke {
            key: "k".to_string(),
            modifiers: Modifiers::shift(),
            ..Default::default()
        };
        assert_eq!(default_cfg.resolve_keystroke(&shift_k, true), None);

        // Verify expanded navigation & Redo / SelectAll chords
        assert_eq!(
            default_cfg.resolve_keystroke(&Keystroke::parse("ctrl-shift-z").unwrap(), true),
            Some(ViewerCommand::RedoLastMove)
        );
        assert_eq!(
            default_cfg.resolve_keystroke(&Keystroke::parse("ctrl-y").unwrap(), true),
            Some(ViewerCommand::RedoLastMove)
        );
        assert_eq!(
            default_cfg.resolve_keystroke(&Keystroke::parse("ctrl-a").unwrap(), true),
            Some(ViewerCommand::SelectAllImages)
        );
        assert_eq!(
            default_cfg.resolve_keystroke(&Keystroke::parse("ctrl-shift-a").unwrap(), true),
            Some(ViewerCommand::ClearCheckedImages)
        );
        assert_eq!(
            default_cfg.resolve_keystroke(&Keystroke::parse("up").unwrap(), true),
            Some(ViewerCommand::PrevRow)
        );
        assert_eq!(
            default_cfg.resolve_keystroke(&Keystroke::parse("down").unwrap(), true),
            Some(ViewerCommand::NextRow)
        );
        assert_eq!(
            default_cfg.resolve_keystroke(&Keystroke::parse("home").unwrap(), true),
            Some(ViewerCommand::FirstImage)
        );
        assert_eq!(
            default_cfg.resolve_keystroke(&Keystroke::parse("end").unwrap(), true),
            Some(ViewerCommand::LastImage)
        );
        assert_eq!(
            default_cfg.resolve_keystroke(&Keystroke::parse("pageup").unwrap(), true),
            Some(ViewerCommand::PageUpImages)
        );
        assert_eq!(
            default_cfg.resolve_keystroke(&Keystroke::parse("pagedown").unwrap(), true),
            Some(ViewerCommand::PageDownImages)
        );
        assert_eq!(
            default_cfg.resolve_keystroke(&Keystroke::parse("alt-left").unwrap(), true),
            Some(ViewerCommand::NavigateBack)
        );
        assert_eq!(
            default_cfg.resolve_keystroke(&Keystroke::parse("backspace").unwrap(), true),
            Some(ViewerCommand::NavigateBack)
        );
    }

    #[test]
    fn folder_actions_and_escape_stack_enforce_guards() {
        let menu = FolderActionsMenuState {
            has_folder: true,
            has_selection_or_current: false,
            nsfw_tags_configured: false,
        };
        assert!(menu.can_run(FolderActionKind::AutoClassify));
        assert!(!menu.can_run(FolderActionKind::MoveNsfw));
        assert!(!menu.can_run(FolderActionKind::MoveToNas));

        let mut stack = EscapeLayerStack::default();
        stack.push("prompt-studio", 10);
        stack.push("context-menu", 30);
        assert_eq!(
            stack.pop_top().map(|e| e.id),
            Some("context-menu".to_string())
        );
        assert_eq!(stack.top().map(|e| e.id.as_str()), Some("prompt-studio"));
    }

    #[gpui_kit::test]
    fn component_input_ime_guard_blocks_escape_and_enter_during_marked_text(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::component::input::{Input, InputEvent, InputState};
        use gpui_kit::{
            div, px, size, AppContext as _, Context, Entity, Focusable as _, InteractiveElement,
            IntoElement, KeyDownEvent, ParentElement, Render, Styled as _, VisualTestContext,
            WindowOptions,
        };

        cx.update(gpui_kit::init);
        let _ime_guard_sub = cx.update(install_component_input_ime_guard);

        struct ModalInputHarness {
            input: Entity<InputState>,
            parent_escape: usize,
            parent_enter: usize,
            input_press_enter: usize,
            _sub: Subscription,
        }

        impl Render for ModalInputHarness {
            fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, _cx| {
                        match event.keystroke.key.as_str() {
                            "escape" => this.parent_escape += 1,
                            "enter" | "return" => this.parent_enter += 1,
                            _ => {}
                        }
                    }))
                    .child(Input::new(&self.input))
            }
        }

        let (wh, harness) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(gpui_kit::WindowBounds::Windowed(
                            gpui_kit::Bounds::new(
                                gpui_kit::point(px(0.), px(0.)),
                                size(px(640.), px(240.)),
                            ),
                        )),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let input = cx.new(|cx| InputState::new(window, cx));
                        input.read(cx).focus_handle(cx).focus(window, cx);
                        cx.new(|cx| {
                            let sub = cx.subscribe(
                                &input,
                                |this: &mut ModalInputHarness, _, ev: &InputEvent, _| {
                                    if matches!(ev, InputEvent::PressEnter { .. }) {
                                        this.input_press_enter += 1;
                                    }
                                },
                            );
                            ModalInputHarness {
                                input,
                                parent_escape: 0,
                                parent_enter: 0,
                                input_press_enter: 0,
                                _sub: sub,
                            }
                        })
                    },
                )
            })
            .expect("open Root window");

        let input_entity = harness.read_with(cx, |h, _| h.input.clone());
        let mut vcx = VisualTestContext::from_window(wh, cx);
        vcx.run_until_parked();

        // 1. Mark text ("ㅎ") and press Escape: must NOT leak to parent or InputBaseState
        vcx.update(|window, cx| {
            input_entity.update(cx, |s, cx| {
                s.focus_handle(cx).focus(window, cx);
                s.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
                assert_eq!(s.marked_text_range(window, cx), Some(0..1));
            });
        });
        vcx.run_until_parked();

        vcx.simulate_keystrokes("escape");
        vcx.update(|window, cx| {
            let h = harness.read(cx);
            assert_eq!(
                h.parent_escape, 0,
                "Escape during marked_text_range leaked to parent"
            );
            assert_eq!(h.parent_enter, 0);
            assert_eq!(h.input_press_enter, 0);
            assert!(
                input_entity.update(cx, |s, cx| s.marked_text_range(window, cx).is_none()),
                "marked_text_range should be unmarked cleanly on Escape"
            );
        });

        // 2. Mark text ("하") and press Enter: must NOT emit PressEnter or leak to parent
        vcx.update(|window, cx| {
            input_entity.update(cx, |s, cx| {
                s.replace_and_mark_text_in_range(None, "하", None, window, cx);
                assert!(s.marked_text_range(window, cx).is_some());
            });
        });
        vcx.run_until_parked();

        vcx.simulate_keystrokes("enter");
        vcx.update(|window, cx| {
            let h = harness.read(cx);
            assert_eq!(
                h.parent_enter, 0,
                "Enter during marked_text_range leaked to parent"
            );
            assert_eq!(h.parent_escape, 0);
            assert_eq!(
                h.input_press_enter, 0,
                "Enter during marked_text_range leaked to InputState"
            );
            assert!(
                input_entity.update(cx, |s, cx| s.marked_text_range(window, cx).is_none()),
                "marked_text_range should be unmarked cleanly on Enter"
            );
        });

        // 3. After composition ends, normal Enter and Escape propagate normally
        vcx.simulate_keystrokes("enter");
        vcx.simulate_keystrokes("escape");
        harness.read_with(&vcx, |h, _| {
            assert_eq!(h.input_press_enter, 1);
            assert_eq!(h.parent_escape, 1);
        });
    }

    #[test]
    fn test_shortcut_escape_yields_to_active_dialog_and_context_menu() {
        let mut guard = ShortcutGuardInput::default();
        assert!(should_dispatch_viewer_shortcut(
            ViewerCommand::EscapeTopLayer,
            &guard
        ));

        guard.overlay_open = true;
        assert!(should_dispatch_viewer_shortcut(
            ViewerCommand::EscapeTopLayer,
            &guard
        ));
        guard.overlay_open = false;

        guard.debug_panel_open = true;
        assert!(should_dispatch_viewer_shortcut(
            ViewerCommand::EscapeTopLayer,
            &guard
        ));
        guard.debug_panel_open = false;

        // Native gpui-component Dialog / Sheet / PopupMenu / Dropdown must receive Escape natively.
        guard.has_active_dialog = true;
        assert!(!should_dispatch_viewer_shortcut(
            ViewerCommand::EscapeTopLayer,
            &guard
        ));
        guard.has_active_dialog = false;

        guard.has_active_sheet = true;
        assert!(!should_dispatch_viewer_shortcut(
            ViewerCommand::EscapeTopLayer,
            &guard
        ));
        guard.has_active_sheet = false;

        guard.context_menu_open = true;
        assert!(!should_dispatch_viewer_shortcut(
            ViewerCommand::EscapeTopLayer,
            &guard
        ));
        guard.context_menu_open = false;

        guard.dropdown_open = true;
        assert!(!should_dispatch_viewer_shortcut(
            ViewerCommand::EscapeTopLayer,
            &guard
        ));
    }

    #[test]
    fn test_view_models_and_bidi_path_helpers() {
        let bidi = bidi_ltr_path("C:/한글/2026_set/test.png");
        assert!(bidi.starts_with('\u{2066}'));
        assert!(bidi.ends_with('\u{2069}'));
        assert_eq!(bidi_ltr_path(&bidi), bidi);
        assert_eq!(bidi_ltr_path(""), "");

        assert_eq!(SortMethod::from_setting_str("Newest"), SortMethod::Newest);
        assert_eq!(
            SortMethod::from_core(comfy_core::types::SortMethod::NameDesc),
            SortMethod::NameDesc
        );
        assert_eq!(
            SortMethod::Oldest.to_core(),
            comfy_core::types::SortMethod::Oldest
        );
    }

    #[test]
    fn test_resolve_empty_state_contexts_and_filter_criteria() {
        let mut filter = SearchFilterState::default();
        assert!(!filter.has_criteria());
        filter.query = "  ".to_string();
        assert!(!filter.has_criteria());
        filter.search_library_folders = true;
        assert!(filter.has_criteria());
        filter.search_library_folders = false;
        filter.selected_model = "sdxl".to_string();
        assert!(filter.has_criteria());

        // 1. Unopened workspace -> Open Folder CTA
        let unopened_single = resolve_empty_state(None, false, ViewMode::Single);
        assert_eq!(unopened_single.title, "No folder open");
        assert_eq!(unopened_single.action_label, "Open Folder");
        assert_eq!(unopened_single.action, EmptyStateAction::OpenFolder);

        let unopened_triage = resolve_empty_state(Some("   "), true, ViewMode::Triage);
        assert_eq!(unopened_triage.action, EmptyStateAction::OpenFolder);
        assert!(unopened_triage.detail.contains("triage"));

        // 2. Active filter with 0 matches -> Clear Filters CTA
        let filtered = resolve_empty_state(Some("C:/images"), true, ViewMode::Batch);
        assert_eq!(filtered.title, "No matching images");
        assert_eq!(filtered.action_label, "Clear Filters");
        assert_eq!(filtered.action, EmptyStateAction::ClearFilters);

        // 3. Empty folder without filter -> Open Folder CTA
        let empty_folder = resolve_empty_state(Some("C:/empty"), false, ViewMode::Single);
        assert_eq!(empty_folder.title, "No images in this folder");
        assert_eq!(empty_folder.action, EmptyStateAction::OpenFolder);
    }

    #[test]
    fn session_sync_from_settings_normalizes_folder_position_keys_and_seeds_current_index() {
        let mut settings_a = comfy_core::settings::AppSettings::default();
        settings_a.session.folder_positions.insert(
            r"D:\Art\SetA\".to_string(),
            comfy_core::settings::FolderPosition {
                path: r"D:\Art\SetA\03.png".to_string(),
                index: 2,
            },
        );
        let mut vm_a = SessionViewModel::default();
        vm_a.sync_from_settings(&settings_a);
        assert_eq!(
            vm_a.folder_positions.get("d:/art/seta"),
            Some(&FolderPositionDto {
                path: "D:/Art/SetA/03.png".to_string(),
                index: 2,
            })
        );

        let mut settings_b = comfy_core::settings::AppSettings::default();
        settings_b.session.folder_path = Some(r"D:\Art\SetB".to_string());
        settings_b.session.current_index = 4;
        let mut vm_b = SessionViewModel::default();
        vm_b.sync_from_settings(&settings_b);
        assert_eq!(
            vm_b.folder_positions.get("d:/art/setb"),
            Some(&FolderPositionDto {
                path: String::new(),
                index: 4,
            })
        );
    }

    #[test]
    fn ctrl_i_resolves_toggle_inspector_and_syncs_setting() {
        let cfg = ShortcutsConfig::default();
        let ks = Keystroke::parse("ctrl-i").unwrap();
        assert_eq!(
            cfg.resolve_keystroke(&ks, false),
            Some(ViewerCommand::ToggleInspector)
        );
        assert_eq!(
            cfg.resolve_keystroke(&ks, true),
            Some(ViewerCommand::ToggleInspector)
        );

        let mut settings = comfy_core::settings::AppSettings::default();
        assert!(!settings.viewer.inspector_collapsed);
        settings.viewer.inspector_collapsed = true;
        let mut vm = SessionViewModel::default();
        assert!(!vm.inspector_collapsed);
        vm.sync_from_settings(&settings);
        assert!(vm.inspector_collapsed);
    }
}
