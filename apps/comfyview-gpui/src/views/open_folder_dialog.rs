//! `OpenFolderDialog`: left source rail (`NAS`, `This PC`, `Recent`, `Favorites` with parent
//! subtitle + unpin + reveal), lazy-loaded right folder tree (`nas_assist::tree` /
//! `folder_browser::local_subfolders`) with sequence-guarded async loads, keyboard navigation,
//! `bidi_ltr_path` footer, Star favorite toggle, `Include subfolders`, and `Browse…` HWND picker.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use comfy_core::folder_browser::{drives, local_subfolders};
use comfy_core::nas_assist;
use comfy_core::paths::normalize_folder_scope;
use comfy_core::types::FolderNode;
use gpui_kit::assets::IconName as AssetIconName;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    Disableable as _, Icon, IconName as UiIconName, Sizable as _, WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, point, px, rgb, rgba, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle,
    Focusable as _, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, ParentElement,
    ScrollHandle, StatefulInteractiveElement as _, Styled, Subscription, Window,
};

use crate::app_state::bidi_ltr_path;
use crate::startup::CoreServices;
use crate::theme;
use crate::tokio_bridge::AppTokioRuntime;
use crate::views::{
    breadcrumb_segment_targets, parent_folder_scope, ActionSink, ShellViewAction, ToastLevel,
};
use crate::win32_shell::{self, Win32WindowParent};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FolderSource {
    Current,
    Nas,
    #[default]
    Pc,
    Recent,
}

impl FolderSource {
    pub fn subtitle(self) -> &'static str {
        match self {
            FolderSource::Current => "Current Location",
            FolderSource::Nas => "NAS · read through the server",
            FolderSource::Pc => "This PC",
            FolderSource::Recent => "Recent",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildrenState {
    Loading,
    Loaded(Vec<FolderNode>),
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub node: FolderNode,
    pub depth: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyNavEffect {
    None,
    LoadChildren(String),
    NavigateDir(String),
    OpenPath(String),
}

/// Normalize a path into a case-insensitive key for tree maps/sets (mirroring `OpenFolderDialog.tsx::norm`).
pub fn norm_folder_key(path: &str) -> String {
    let norm = path.replace('\\', "/");
    let trimmed = norm.trim_end_matches('/');
    if trimmed.is_empty() && norm.starts_with('/') {
        "/".to_string()
    } else {
        trimmed.to_lowercase()
    }
}

pub fn join_folder_path(dir: &str, name: &str) -> String {
    let base = dir.replace('\\', "/");
    let clean = base.trim_end_matches('/');
    if clean.is_empty() && base.starts_with('/') {
        format!("/{name}")
    } else {
        format!("{clean}/{name}")
    }
}

pub fn base_name(path: &str) -> String {
    let norm = path.replace('\\', "/");
    let trimmed = norm.trim_end_matches('/');
    if trimmed.is_empty() && norm.starts_with('/') {
        return "/".to_string();
    }
    trimmed
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

/// Name of the parent directory for a pinned favorite (`""` for drive roots).
pub fn parent_name(path: &str) -> String {
    let norm = path.replace('\\', "/");
    let trimmed = norm.trim_end_matches('/');
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() > 1 {
        parts[parts.len() - 2].to_string()
    } else {
        String::new()
    }
}

/// True when `target` equals `root` or resides underneath `root`.
pub fn is_under_root(root: &str, target: &str) -> bool {
    let r = norm_folder_key(root);
    let t = norm_folder_key(target);
    if r.is_empty() {
        return false;
    }
    if r == "/" {
        t.starts_with('/')
    } else {
        t == r || t.starts_with(&format!("{r}/"))
    }
}

/// Return `[root/seg1, root/seg1/seg2, ..., target]` when `target` is under `root`.
pub fn folder_chain(root: &str, target: &str) -> Vec<String> {
    if !is_under_root(root, target) {
        return Vec::new();
    }
    let r = norm_folder_key(root);
    let t_clean = target.replace('\\', "/");
    let t_trimmed = t_clean.trim_end_matches('/');
    let slice = if t_trimmed.len() >= r.len() {
        &t_trimmed[r.len()..]
    } else {
        ""
    };
    let mut out = Vec::new();
    let mut at = root.replace('\\', "/");
    for part in slice.split('/').filter(|s| !s.is_empty()) {
        at = join_folder_path(&at, part);
        out.push(at.clone());
    }
    out
}

/// Pure, testable state model for [`OpenFolderDialog`].
#[derive(Debug, Clone)]
pub struct OpenFolderModel {
    pub nas_root: Option<String>,
    pub source: FolderSource,
    pub drives: Vec<FolderNode>,
    pub drives_loaded: bool,
    pub recent_folders: Vec<String>,
    pub favorite_folders: Vec<String>,
    pub children: HashMap<String, ChildrenState>,
    pub expanded: HashSet<String>,
    pub selected: Option<String>,
    pub recursive: bool,
    pub current_folder: Option<String>,
    pub browse_dir: Option<String>,
    pub browse_back_stack: Vec<String>,
    pub filter_query: String,
    pub nav_seq: u64,
}

impl OpenFolderModel {
    pub fn new(
        current_folder: Option<String>,
        recent_folders: Vec<String>,
        favorite_folders: Vec<String>,
        recursive: bool,
    ) -> Self {
        let norm_cur = current_folder
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_folder_scope);
        let source = if norm_cur.is_some() {
            FolderSource::Current
        } else {
            FolderSource::Pc
        };
        Self {
            nas_root: None,
            source,
            drives: Vec::new(),
            drives_loaded: false,
            recent_folders,
            favorite_folders,
            children: HashMap::new(),
            expanded: HashSet::new(),
            selected: norm_cur.clone(),
            recursive,
            current_folder: norm_cur.clone(),
            browse_dir: norm_cur,
            browse_back_stack: Vec::new(),
            filter_query: String::new(),
            nav_seq: 1,
        }
    }

    pub fn enter_browse_dir(&mut self, next_dir: &str, push_history: bool) -> String {
        let norm = normalize_folder_scope(next_dir);
        if push_history {
            if let Some(prev) = self.browse_dir.clone() {
                if norm_folder_key(&prev) != norm_folder_key(&norm) {
                    if self.browse_back_stack.len() >= 32 {
                        self.browse_back_stack.remove(0);
                    }
                    self.browse_back_stack.push(prev);
                }
            }
        }
        self.bump_seq();
        self.source = FolderSource::Current;
        self.browse_dir = Some(norm.clone());
        self.selected = Some(norm.clone());
        self.filter_query.clear();
        self.mark_loading(&norm);
        norm
    }

    pub fn go_up_browse_dir(&mut self) -> Option<String> {
        let cur = self.browse_dir.clone()?;
        let parent = parent_folder_scope(&cur)?;
        if self.browse_back_stack.len() >= 32 {
            self.browse_back_stack.remove(0);
        }
        self.browse_back_stack.push(cur.clone());
        self.bump_seq();
        self.source = FolderSource::Current;
        self.browse_dir = Some(parent.clone());
        // Pre-select the child folder we just came up from so sibling switching is 1 keystroke.
        self.selected = Some(cur);
        self.filter_query.clear();
        self.mark_loading(&parent);
        Some(parent)
    }

    pub fn go_back_browse_dir(&mut self) -> Option<String> {
        let prev = self.browse_back_stack.pop()?;
        self.bump_seq();
        self.source = FolderSource::Current;
        self.browse_dir = Some(prev.clone());
        self.selected = Some(prev.clone());
        self.filter_query.clear();
        self.mark_loading(&prev);
        Some(prev)
    }

    pub fn current_parent_dir(&self) -> Option<String> {
        self.browse_dir.as_deref().and_then(parent_folder_scope)
    }

    pub fn visible_current_subfolders(&self) -> Vec<FolderNode> {
        let Some(dir) = self.browse_dir.as_deref() else {
            return Vec::new();
        };
        let key = norm_folder_key(dir);
        let Some(ChildrenState::Loaded(list)) = self.children.get(&key) else {
            return Vec::new();
        };
        let q = self.filter_query.trim().to_lowercase();
        if q.is_empty() {
            list.clone()
        } else {
            list.iter()
                .filter(|n| n.name.to_lowercase().contains(&q))
                .cloned()
                .collect()
        }
    }

    pub fn effective_open_target(&self) -> Option<String> {
        if self.source == FolderSource::Current {
            self.selected.clone().or_else(|| self.browse_dir.clone())
        } else {
            self.selected.clone()
        }
    }

    pub fn bump_seq(&mut self) -> u64 {
        self.nav_seq = self.nav_seq.wrapping_add(1);
        self.nav_seq
    }

    pub fn is_seq_current(&self, seq: u64) -> bool {
        self.nav_seq == seq
    }

    pub fn switch_source(&mut self, source: FolderSource) {
        self.bump_seq();
        self.source = source;
        self.selected = None;
    }

    pub fn apply_initial_roots(
        &mut self,
        seq: u64,
        nas_root: Option<String>,
        drives: Vec<FolderNode>,
    ) -> bool {
        if seq != self.nav_seq {
            return false;
        }
        self.nas_root = nas_root;
        self.drives = drives;
        self.drives_loaded = true;
        true
    }

    pub fn mark_loading(&mut self, path: &str) {
        let key = norm_folder_key(path);
        if !matches!(self.children.get(&key), Some(ChildrenState::Loaded(_))) {
            self.children.insert(key, ChildrenState::Loading);
        }
    }

    pub fn apply_children(
        &mut self,
        seq: u64,
        path: &str,
        result: Result<Vec<FolderNode>, String>,
    ) -> bool {
        if seq != self.nav_seq {
            return false;
        }
        let key = norm_folder_key(path);
        match result {
            Ok(list) => {
                self.children.insert(key, ChildrenState::Loaded(list));
            }
            Err(err) => {
                self.children.insert(key, ChildrenState::Error(err));
            }
        }
        true
    }

    pub fn roots(&self) -> Vec<FolderNode> {
        match self.source {
            FolderSource::Current => self.visible_current_subfolders(),
            FolderSource::Nas => self
                .nas_root
                .as_ref()
                .map(|r| {
                    vec![FolderNode {
                        path: r.clone(),
                        name: base_name(r),
                        images: 0,
                        has_children: true,
                    }]
                })
                .unwrap_or_default(),
            FolderSource::Pc => self.drives.clone(),
            FolderSource::Recent => self
                .recent_folders
                .iter()
                .map(|p| FolderNode {
                    path: p.clone(),
                    name: base_name(p),
                    images: 0,
                    has_children: false,
                })
                .collect(),
        }
    }

    pub fn visible_rows(&self) -> Vec<TreeRow> {
        let mut out = Vec::new();
        fn walk(
            model: &OpenFolderModel,
            nodes: &[FolderNode],
            depth: usize,
            out: &mut Vec<TreeRow>,
        ) {
            for node in nodes {
                out.push(TreeRow {
                    node: node.clone(),
                    depth,
                });
                if model.source != FolderSource::Recent {
                    let key = norm_folder_key(&node.path);
                    if model.expanded.contains(&key) {
                        if let Some(ChildrenState::Loaded(children)) = model.children.get(&key) {
                            walk(model, children, depth + 1, out);
                        }
                    }
                }
            }
        }
        let roots = self.roots();
        walk(self, &roots, 0, &mut out);
        out
    }

    pub fn is_favorite(&self, path: &str) -> bool {
        let key = norm_folder_key(path);
        self.favorite_folders
            .iter()
            .any(|f| norm_folder_key(f) == key)
    }

    pub fn toggle_favorite(&mut self, path: &str) {
        let norm = normalize_folder_scope(path);
        let key = norm_folder_key(&norm);
        if let Some(pos) = self
            .favorite_folders
            .iter()
            .position(|f| norm_folder_key(f) == key)
        {
            self.favorite_folders.remove(pos);
        } else if !norm.is_empty() {
            self.favorite_folders.insert(0, norm);
        }
    }

    pub fn toggle_expand(&mut self, path: &str) -> Option<String> {
        if self.source == FolderSource::Recent {
            return None;
        }
        let key = norm_folder_key(path);
        if self.expanded.contains(&key) {
            self.expanded.remove(&key);
            None
        } else {
            self.expanded.insert(key.clone());
            if matches!(self.children.get(&key), Some(ChildrenState::Loaded(_))) {
                None
            } else {
                Some(path.to_string())
            }
        }
    }

    /// Compute the list of ancestor paths `[root, ...]` needed to reveal `target` under `root`,
    /// or `None` if `target` is not under `root`.
    pub fn plan_reveal(&self, root: &str, target: &str) -> Vec<String> {
        let chain = folder_chain(root, target);
        let mut to_open = vec![root.to_string()];
        if chain.len() > 1 {
            to_open.extend(chain[..chain.len() - 1].iter().cloned());
        }
        to_open
    }

    /// Apply keyboard navigation (`Up`, `Down`, `Home`, `End`, `Right`, `Left`, `Backspace`, `Enter`).
    pub fn handle_key(&mut self, raw_key: &str) -> KeyNavEffect {
        if self.source == FolderSource::Current {
            let mut nav_paths: Vec<(String, bool)> = Vec::new();
            let parent_opt = if self.filter_query.trim().is_empty() {
                self.current_parent_dir()
            } else {
                None
            };
            if let Some(ref p) = parent_opt {
                nav_paths.push((p.clone(), true));
            }
            for node in self.visible_current_subfolders() {
                nav_paths.push((node.path, false));
            }
            let current_idx = self.selected.as_ref().and_then(|sel| {
                let sk = norm_folder_key(sel);
                nav_paths.iter().position(|(p, _)| norm_folder_key(p) == sk)
            });
            let move_cur = |idx: isize, items: &[(String, bool)], selected: &mut Option<String>| {
                if items.is_empty() {
                    return;
                }
                let clamped = idx.clamp(0, items.len() as isize - 1) as usize;
                *selected = Some(items[clamped].0.clone());
            };
            return match raw_key.to_ascii_lowercase().as_str() {
                "arrowdown" | "down" => {
                    let next = current_idx.map(|i| i as isize + 1).unwrap_or(0);
                    move_cur(next, &nav_paths, &mut self.selected);
                    KeyNavEffect::None
                }
                "arrowup" | "up" => {
                    let prev = current_idx.map(|i| i as isize - 1).unwrap_or(0);
                    move_cur(prev, &nav_paths, &mut self.selected);
                    KeyNavEffect::None
                }
                "home" => {
                    move_cur(0, &nav_paths, &mut self.selected);
                    KeyNavEffect::None
                }
                "end" => {
                    move_cur(nav_paths.len() as isize - 1, &nav_paths, &mut self.selected);
                    KeyNavEffect::None
                }
                "arrowright" | "right" => {
                    if let Some(i) = current_idx {
                        let (ref p, is_parent) = nav_paths[i];
                        if !is_parent {
                            let dir = self.enter_browse_dir(p, true);
                            return KeyNavEffect::NavigateDir(dir);
                        }
                    }
                    KeyNavEffect::None
                }
                "arrowleft" | "left" | "backspace" => {
                    if let Some(parent) = self.go_up_browse_dir() {
                        KeyNavEffect::NavigateDir(parent)
                    } else {
                        KeyNavEffect::None
                    }
                }
                "enter" | "return" => {
                    if let Some(i) = current_idx {
                        if nav_paths[i].1 {
                            if let Some(parent) = self.go_up_browse_dir() {
                                return KeyNavEffect::NavigateDir(parent);
                            }
                            return KeyNavEffect::None;
                        }
                    }
                    if let Some(target) = self.effective_open_target() {
                        KeyNavEffect::OpenPath(target)
                    } else {
                        KeyNavEffect::None
                    }
                }
                _ => KeyNavEffect::None,
            };
        }

        let rows = self.visible_rows();
        let current_idx = self.selected.as_ref().and_then(|sel| {
            let sk = norm_folder_key(sel);
            rows.iter()
                .position(|r| norm_folder_key(&r.node.path) == sk)
        });

        let move_to = |idx: isize, rows: &[TreeRow], selected: &mut Option<String>| {
            if rows.is_empty() {
                return;
            }
            let clamped = idx.clamp(0, rows.len() as isize - 1) as usize;
            *selected = Some(rows[clamped].node.path.clone());
        };

        match raw_key.to_ascii_lowercase().as_str() {
            "arrowdown" | "down" => {
                let next = current_idx.map(|i| i as isize + 1).unwrap_or(0);
                move_to(next, &rows, &mut self.selected);
                KeyNavEffect::None
            }
            "arrowup" | "up" => {
                let prev = current_idx.map(|i| i as isize - 1).unwrap_or(0);
                move_to(prev, &rows, &mut self.selected);
                KeyNavEffect::None
            }
            "home" => {
                move_to(0, &rows, &mut self.selected);
                KeyNavEffect::None
            }
            "end" => {
                move_to(rows.len() as isize - 1, &rows, &mut self.selected);
                KeyNavEffect::None
            }
            "arrowright" | "right" => {
                if let Some(i) = current_idx {
                    let at = &rows[i];
                    let key = norm_folder_key(&at.node.path);
                    if self.source != FolderSource::Recent && !self.expanded.contains(&key) {
                        if let Some(load_path) = self.toggle_expand(&at.node.path) {
                            return KeyNavEffect::LoadChildren(load_path);
                        }
                        return KeyNavEffect::None;
                    }
                    move_to(i as isize + 1, &rows, &mut self.selected);
                } else {
                    move_to(0, &rows, &mut self.selected);
                }
                KeyNavEffect::None
            }
            "arrowleft" | "left" => {
                if let Some(i) = current_idx {
                    let at = &rows[i];
                    let key = norm_folder_key(&at.node.path);
                    if self.expanded.contains(&key) {
                        self.expanded.remove(&key);
                        return KeyNavEffect::None;
                    }
                    for j in (0..i).rev() {
                        if rows[j].depth < at.depth {
                            self.selected = Some(rows[j].node.path.clone());
                            break;
                        }
                    }
                }
                KeyNavEffect::None
            }
            "enter" | "return" => {
                if let Some(sel) = self.selected.clone() {
                    KeyNavEffect::OpenPath(sel)
                } else {
                    KeyNavEffect::None
                }
            }
            _ => KeyNavEffect::None,
        }
    }
}

async fn fetch_folder_children(path: String) -> Result<Vec<FolderNode>, String> {
    if let Some(Ok(nodes)) = nas_assist::tree(&path).await {
        return Ok(nodes);
    }
    tokio::task::spawn_blocking(move || local_subfolders(Path::new(&path)))
        .await
        .map_err(|e| e.to_string())
}

/// Validate a new local subfolder name created inside `OpenFolderDialog`.
/// Allows leading `_` (common for `_Keep`, `_Selected`, `_Refs`), while rejecting empty names,
/// `.` / `..` / trailing `.`, path separators, invalid Windows characters, and reserved device names.
pub fn validate_local_new_folder_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Folder name cannot be empty. Enter a subfolder name first.".to_string());
    }
    if trimmed == "." || trimmed == ".." || trimmed.ends_with('.') {
        return Err(
            "Folder name cannot be '.' or '..' or end with a period. Choose a valid folder name."
                .to_string(),
        );
    }
    if trimmed.chars().any(|c| {
        matches!(
            c,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'..='\x1f'
        )
    }) {
        return Err(
            "Folder name cannot contain / \\ : * ? \" < > |. Use letters, numbers, spaces, hyphens, or underscores."
                .to_string(),
        );
    }
    let stem = trimmed
        .split('.')
        .next()
        .unwrap_or(trimmed)
        .to_ascii_uppercase();
    let is_reserved = matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if is_reserved {
        return Err(format!(
            "\"{trimmed}\" is a reserved Windows device name. Choose a different folder name."
        ));
    }
    Ok(trimmed.to_string())
}

/// Validate `raw_name` and create `<parent_dir>/<name>` on the local filesystem, returning the
/// normalized folder path.
pub fn create_subfolder_under(parent_dir: &str, raw_name: &str) -> Result<String, String> {
    let clean_name = validate_local_new_folder_name(raw_name)?;
    let parent = Path::new(parent_dir);
    if !parent.is_dir() {
        return Err(
            "Current location does not exist on disk. Choose a valid local folder first."
                .to_string(),
        );
    }
    let target = parent.join(&clean_name);
    if target.exists() {
        return Err(format!(
            "Folder \"{clean_name}\" already exists here. Choose a different name."
        ));
    }
    std::fs::create_dir(&target).map_err(|e| {
        format!("Could not create folder \"{clean_name}\" ({e}). Check folder permissions.")
    })?;
    Ok(normalize_folder_scope(&target.to_string_lossy()))
}

pub struct OpenFolderDialogController {
    services: Arc<CoreServices>,
    sink: ActionSink,
    tokio_rt: Arc<AppTokioRuntime>,
    model: OpenFolderModel,
    tree_focus: FocusHandle,
    tree_scroll: ScrollHandle,
    filter_input: Entity<InputState>,
    new_folder_open: bool,
    new_folder_input: Entity<InputState>,
    _subs: Vec<Subscription>,
}

impl OpenFolderDialogController {
    #[allow(clippy::too_many_arguments)]
    fn new(
        services: Arc<CoreServices>,
        sink: ActionSink,
        tokio_rt: Arc<AppTokioRuntime>,
        current_folder_override: Option<String>,
        recursive_override: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let snap = services.settings.get();
        let effective_current = current_folder_override.or(snap.session.folder_path.clone());
        let effective_recursive = recursive_override.unwrap_or(snap.viewer.recursive);
        let model = OpenFolderModel::new(
            effective_current,
            snap.session.recent_folders.clone(),
            snap.session.favorite_folders.clone(),
            effective_recursive,
        );
        let tree_focus = cx.focus_handle();
        let tree_scroll = ScrollHandle::new();
        let filter_input = cx
            .new(|cx| InputState::new(window, cx).placeholder("Filter subfolders or paste path…"));
        let new_folder_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("New subfolder name…"));

        let sub_filter = cx.subscribe_in(
            &filter_input,
            window,
            |this: &mut Self, state, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    this.model.filter_query = state.read(cx).value().to_string();
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    let raw = state.read(cx).value().trim().to_string();
                    if raw.is_empty() {
                        if let Some(target) = this.model.effective_open_target() {
                            this.open_selected_path(target, window, cx);
                        }
                        return;
                    }
                    let looks_like_path = raw.contains(":/")
                        || raw.contains(":\\")
                        || raw.starts_with("//")
                        || raw.starts_with("\\\\")
                        || raw.starts_with('/');
                    if looks_like_path && Path::new(&raw).is_dir() {
                        this.navigate_browse_dir(raw, true, window, cx);
                        return;
                    }
                    if let Some(first) = this.model.visible_current_subfolders().first().cloned() {
                        this.open_selected_path(first.path, window, cx);
                    }
                }
                _ => {}
            },
        );
        let sub_new_folder = cx.subscribe_in(
            &new_folder_input,
            window,
            |this: &mut Self, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.create_new_subfolder(window, cx);
                }
            },
        );

        let mut ctrl = Self {
            services,
            sink,
            tokio_rt,
            model,
            tree_focus,
            tree_scroll,
            filter_input,
            new_folder_open: false,
            new_folder_input,
            _subs: vec![sub_filter, sub_new_folder],
        };
        ctrl.start_initial_load(window, cx);
        ctrl
    }

    fn clear_filter_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.filter_query.clear();
        self.filter_input.update(cx, |inp, cx| {
            if !inp.value().is_empty() {
                inp.set_value("", window, cx);
            }
        });
    }

    pub(crate) fn create_new_subfolder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(browse_dir) = self.model.browse_dir.clone() else {
            (self.sink)(
                ShellViewAction::ShowToast {
                    message: "No folder selected. Navigate to a local folder first.".to_string(),
                    level: ToastLevel::Error,
                },
                window,
                cx,
            );
            return;
        };
        let raw = self.new_folder_input.read(cx).value().to_string();
        match create_subfolder_under(&browse_dir, &raw) {
            Ok(created_norm) => {
                self.new_folder_open = false;
                self.new_folder_input.update(cx, |inp, cx| {
                    inp.set_value("", window, cx);
                });
                self.model.children.remove(&norm_folder_key(&browse_dir));
                self.model.selected = Some(created_norm.clone());
                let seq = self.model.bump_seq();
                self.load_children(seq, browse_dir, window, cx);
                (self.sink)(
                    ShellViewAction::ShowToast {
                        message: format!("Created folder \"{}\"", base_name(&created_norm)),
                        level: ToastLevel::Success,
                    },
                    window,
                    cx,
                );
                self.tree_focus.focus(window, cx);
                cx.notify();
            }
            Err(msg) => {
                (self.sink)(
                    ShellViewAction::ShowToast {
                        message: msg,
                        level: ToastLevel::Error,
                    },
                    window,
                    cx,
                );
            }
        }
    }

    fn scroll_tree_to_selected(&self) {
        let Some(sel) = self.model.selected.as_deref() else {
            return;
        };
        let sk = norm_folder_key(sel);
        if self.model.source == FolderSource::Current {
            let offset = if self.model.filter_query.trim().is_empty()
                && self.model.current_parent_dir().is_some()
            {
                if self
                    .model
                    .current_parent_dir()
                    .as_deref()
                    .is_some_and(|p| norm_folder_key(p) == sk)
                {
                    self.tree_scroll.scroll_to_item(0);
                    return;
                }
                1
            } else {
                0
            };
            if let Some(ix) = self
                .model
                .visible_current_subfolders()
                .iter()
                .position(|n| norm_folder_key(&n.path) == sk)
            {
                self.tree_scroll.scroll_to_item(ix + offset);
            }
        } else if let Some(ix) = self
            .model
            .visible_rows()
            .iter()
            .position(|r| norm_folder_key(&r.node.path) == sk)
        {
            self.tree_scroll.scroll_to_item(ix);
        }
    }

    fn navigate_browse_dir(
        &mut self,
        dir: String,
        push_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let norm = self.model.enter_browse_dir(&dir, push_history);
        self.clear_filter_input(window, cx);
        self.tree_scroll.set_offset(point(px(0.), px(0.)));
        let seq = self.model.nav_seq;
        self.load_children(seq, norm, window, cx);
        self.tree_focus.focus(window, cx);
        cx.notify();
    }

    fn navigate_up_browse_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(parent) = self.model.go_up_browse_dir() {
            self.clear_filter_input(window, cx);
            let seq = self.model.nav_seq;
            self.load_children(seq, parent, window, cx);
            self.scroll_tree_to_selected();
            self.tree_focus.focus(window, cx);
            cx.notify();
        }
    }

    fn navigate_back_browse_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prev) = self.model.go_back_browse_dir() {
            self.clear_filter_input(window, cx);
            self.tree_scroll.set_offset(point(px(0.), px(0.)));
            let seq = self.model.nav_seq;
            self.load_children(seq, prev, window, cx);
            self.tree_focus.focus(window, cx);
            cx.notify();
        }
    }

    fn start_initial_load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let seq = self.model.bump_seq();
        let snap = self.services.settings.get();
        let nas_root = (!snap.nas.local_root.trim().is_empty())
            .then(|| normalize_folder_scope(&snap.nas.local_root));
        let initial_browse = self.model.browse_dir.clone();
        let weak = cx.entity().downgrade();

        if let Some(ref dir) = initial_browse {
            self.model.mark_loading(dir);
            self.load_children(seq, dir.clone(), window, cx);
        }

        if let Ok(join) = self.tokio_rt.spawn_on_tokio(async move {
            let drv = tokio::task::spawn_blocking(drives)
                .await
                .unwrap_or_default();
            let nas_reachable = if let Some(root) = nas_root.as_ref() {
                let nas_ok = nas_assist::tree(root).await.is_some_and(|r| r.is_ok());
                let local_ok = Path::new(root).is_dir();
                if nas_ok || local_ok {
                    Some(root.clone())
                } else {
                    None
                }
            } else {
                None
            };
            (nas_reachable, drv)
        }) {
            cx.spawn_in(window, async move |_, cx| {
                let Ok((nas_opt, drv)) = join.await else {
                    return;
                };
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if !this
                            .model
                            .apply_initial_roots(seq, nas_opt.clone(), drv.clone())
                        {
                            return;
                        }
                        if this.model.source == FolderSource::Current {
                            this.tree_focus.focus(window, cx);
                            cx.notify();
                            return;
                        }
                        if let Some(ref root) = nas_opt {
                            this.model.source = FolderSource::Nas;
                            this.reveal_path(seq, root.clone(), root.clone(), window, cx);
                            this.tree_focus.focus(window, cx);
                            cx.notify();
                            return;
                        }
                        this.model.source = FolderSource::Pc;
                        this.tree_focus.focus(window, cx);
                        cx.notify();
                    });
                });
            })
            .detach();
        }
    }

    fn load_children(
        &mut self,
        seq: u64,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.model.mark_loading(&path);
        let weak = cx.entity().downgrade();
        let path_req = path.clone();
        if let Ok(join) = self
            .tokio_rt
            .spawn_on_tokio(async move { fetch_folder_children(path_req).await })
        {
            cx.spawn_in(window, async move |_, cx| {
                let res = match join.await {
                    Ok(r) => r,
                    Err(e) => Err(e.to_string()),
                };
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if this.model.apply_children(seq, &path, res) {
                            this.scroll_tree_to_selected();
                            cx.notify();
                        }
                    });
                });
            })
            .detach();
        }
    }

    fn reveal_path(
        &mut self,
        seq: u64,
        root: String,
        target: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut to_open = self.model.plan_reveal(&root, &target);
        if norm_folder_key(&target) != norm_folder_key(&root)
            && !to_open
                .iter()
                .any(|p| norm_folder_key(p) == norm_folder_key(&target))
        {
            to_open.push(target.clone());
        }
        for p in &to_open {
            self.model.expanded.insert(norm_folder_key(p));
            self.model.mark_loading(p);
        }
        let chain = folder_chain(&root, &target);
        self.model.selected = Some(chain.last().cloned().unwrap_or_else(|| root.clone()));

        let weak = cx.entity().downgrade();
        if let Ok(join) = self.tokio_rt.spawn_on_tokio(async move {
            let mut results = Vec::with_capacity(to_open.len());
            for p in to_open {
                let res = fetch_folder_children(p.clone()).await;
                results.push((p, res));
            }
            results
        }) {
            cx.spawn_in(window, async move |_, cx| {
                let Ok(items) = join.await else {
                    return;
                };
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        let mut updated = false;
                        for (p, r) in items {
                            if this.model.apply_children(seq, &p, r) {
                                updated = true;
                            }
                        }
                        if updated {
                            this.scroll_tree_to_selected();
                            cx.notify();
                        }
                    });
                });
            })
            .detach();
        }
    }

    fn jump_to_favorite(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate_browse_dir(path, true, window, cx);
    }

    fn open_selected_path(&self, path: String, window: &mut Window, cx: &mut App) {
        (self.sink)(
            ShellViewAction::OpenFolder {
                path,
                recursive: self.model.recursive,
            },
            window,
            cx,
        );
        window.close_dialog(cx);
    }

    fn browse_native(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(parent) = Win32WindowParent::from_window(window) else {
            return;
        };
        let initial_dir = self
            .model
            .effective_open_target()
            .or_else(|| self.model.current_folder.clone())
            .map(std::path::PathBuf::from);
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let picked = win32_shell::open_folder_dialog_with_parent_at(
                &parent,
                "Open Folder",
                initial_dir.as_deref(),
            )
            .await;
            let Some(path) = picked else {
                return;
            };
            let path_str = normalize_folder_scope(&path.to_string_lossy());
            let _ = cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.open_selected_path(path_str, window, cx);
                });
            });
        })
        .detach();
    }

    fn on_tree_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.source == FolderSource::Current
            && event.keystroke.modifiers.alt
            && !event.keystroke.modifiers.control
        {
            match event.keystroke.key.to_ascii_lowercase().as_str() {
                "up" | "arrowup" => {
                    cx.stop_propagation();
                    self.navigate_up_browse_dir(window, cx);
                    return;
                }
                "left" | "arrowleft" => {
                    cx.stop_propagation();
                    self.navigate_back_browse_dir(window, cx);
                    return;
                }
                _ => {}
            }
        }
        match self.model.handle_key(&event.keystroke.key) {
            KeyNavEffect::None => {
                self.scroll_tree_to_selected();
                cx.notify();
            }
            KeyNavEffect::LoadChildren(path) => {
                let seq = self.model.nav_seq;
                self.load_children(seq, path, window, cx);
                cx.notify();
            }
            KeyNavEffect::NavigateDir(dir) => {
                cx.stop_propagation();
                self.clear_filter_input(window, cx);
                let seq = self.model.nav_seq;
                self.load_children(seq, dir, window, cx);
                self.scroll_tree_to_selected();
                cx.notify();
            }
            KeyNavEffect::OpenPath(path) => {
                cx.stop_propagation();
                self.open_selected_path(path, window, cx);
            }
        }
    }

    fn render_body(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let source = self.model.source;
        let nas_root = self.model.nas_root.clone();
        let favorites = self.model.favorite_folders.clone();
        let rows = self.model.visible_rows();
        let selected = self.model.selected.clone();
        let drives_loaded = self.model.drives_loaded;

        let has_current_entry = self.model.current_folder.is_some()
            || self.model.browse_dir.is_some()
            || !self.model.recent_folders.is_empty();

        // Left source rail
        let mut rail = div()
            .w(px(196.))
            .flex_shrink_0()
            .border_r_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .pr_2()
            .flex()
            .flex_col()
            .gap_1();

        if has_current_entry {
            rail = rail.child(
                div()
                    .id("open-src-current-wrap")
                    .debug_selector(|| "open-src-current-btn".to_string())
                    .child(
                        Button::new("open-src-current")
                            .small()
                            .with_variant(if source == FolderSource::Current {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Ghost
                            })
                            .icon(Icon::new(UiIconName::FolderOpen))
                            .label("Current Folder")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let target = this
                                    .model
                                    .current_folder
                                    .clone()
                                    .or_else(|| this.model.browse_dir.clone())
                                    .or_else(|| this.model.recent_folders.first().cloned());
                                if let Some(dir) = target {
                                    this.navigate_browse_dir(dir, false, window, cx);
                                }
                            })),
                    ),
            );
        }

        if nas_root.is_some() {
            rail = rail.child(
                Button::new("open-src-nas")
                    .small()
                    .with_variant(if source == FolderSource::Nas {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .icon(Icon::new(AssetIconName::HardDrive))
                    .label("NAS")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.model.switch_source(FolderSource::Nas);
                        if let Some(root) = this.model.nas_root.clone() {
                            let seq = this.model.nav_seq;
                            let target = this
                                .model
                                .browse_dir
                                .clone()
                                .or_else(|| this.model.current_folder.clone())
                                .filter(|p| is_under_root(&root, p))
                                .unwrap_or_else(|| root.clone());
                            this.reveal_path(seq, root, target, window, cx);
                        }
                        this.tree_focus.focus(window, cx);
                        cx.notify();
                    })),
            );
        }

        rail = rail
            .child(
                Button::new("open-src-pc")
                    .small()
                    .with_variant(if source == FolderSource::Pc {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .icon(Icon::new(AssetIconName::Monitor))
                    .label("This PC")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.model.switch_source(FolderSource::Pc);
                        let target = this
                            .model
                            .browse_dir
                            .clone()
                            .or_else(|| this.model.current_folder.clone());
                        if let Some(cur) = target {
                            if let Some(drive) = this
                                .model
                                .drives
                                .iter()
                                .find(|d| is_under_root(&d.path, &cur))
                                .cloned()
                            {
                                let seq = this.model.nav_seq;
                                this.reveal_path(seq, drive.path, cur, window, cx);
                            } else {
                                this.model.selected = Some(cur);
                            }
                        }
                        this.tree_focus.focus(window, cx);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("open-src-recent")
                    .small()
                    .with_variant(if source == FolderSource::Recent {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .icon(Icon::new(AssetIconName::Clock))
                    .label("Recent")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.model.switch_source(FolderSource::Recent);
                        this.tree_focus.focus(window, cx);
                        cx.notify();
                    })),
            );

        if !favorites.is_empty() {
            rail = rail.child(
                div()
                    .mt_2()
                    .px_2()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("Favorites"),
            );
            let mut fav_col = div().flex().flex_col().gap_0p5();
            for (idx, fav) in favorites.into_iter().enumerate() {
                let fav_jump = fav.clone();
                let fav_unpin = fav.clone();
                let title = base_name(&fav);
                let parent = parent_name(&fav);
                fav_col = fav_col.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .rounded_md()
                        .hover(|s| s.bg(rgb(theme::SOLID_ELEMENT)))
                        .child(
                            div()
                                .id(("fav-jump", idx))
                                .flex_1()
                                .min_w_0()
                                .px_2()
                                .py_1()
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.jump_to_favorite(fav_jump.clone(), window, cx);
                                }))
                                .child(
                                    Icon::new(AssetIconName::Star)
                                        .xsmall()
                                        .text_color(rgb(theme::ACCENT_AMBER_TEXT)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(theme::TEXT_PRIMARY))
                                                .truncate()
                                                .child(title),
                                        )
                                        .when(!parent.is_empty(), |this| {
                                            this.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(theme::TEXT_MUTED))
                                                    .truncate()
                                                    .child(parent),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            Button::new(("fav-unpin", idx))
                                .xsmall()
                                .ghost()
                                .icon(Icon::new(AssetIconName::X))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.model.toggle_favorite(&fav_unpin);
                                    (this.sink)(
                                        ShellViewAction::ToggleFavoriteFolder(fav_unpin.clone()),
                                        window,
                                        cx,
                                    );
                                    cx.notify();
                                })),
                        ),
                );
            }
            rail = rail.child(
                div()
                    .id("open-fav-scroll")
                    .max_h(px(220.))
                    .overflow_y_scrollbar()
                    .child(fav_col),
            );
        }

        // Right pane: Current-Location Directory Explorer OR Drive/NAS/Recent Tree
        let right_pane = if source == FolderSource::Current {
            let browse_dir = self.model.browse_dir.clone().unwrap_or_default();
            let parent_dir = self.model.current_parent_dir();
            let can_back = !self.model.browse_back_stack.is_empty();
            let cur_workspace = self.model.current_folder.clone();
            let away_from_current = cur_workspace
                .as_deref()
                .is_some_and(|c| norm_folder_key(c) != norm_folder_key(&browse_dir));

            let seg_targets = breadcrumb_segment_targets(&browse_dir);
            let mut nav_crumbs = div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_1()
                .overflow_hidden()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(rgb(theme::SOLID_BASE))
                .border_1()
                .border_color(rgba(theme::BORDER_SUBTLE));

            let total_segs = seg_targets.len();
            let visible_segs: Vec<usize> = if total_segs > 4 {
                vec![0, total_segs - 3, total_segs - 2, total_segs - 1]
            } else {
                (0..total_segs).collect()
            };
            for (pos, &ix) in visible_segs.iter().enumerate() {
                if pos > 0 {
                    nav_crumbs = nav_crumbs.child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("/"),
                    );
                }
                if total_segs > 4 && pos == 1 {
                    nav_crumbs = nav_crumbs
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child("…"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child("/"),
                        );
                }
                let (ref seg_label, ref target_path) = seg_targets[ix];
                let is_last = ix + 1 == total_segs;
                let label = bidi_ltr_path(seg_label);
                if is_last {
                    nav_crumbs = nav_crumbs.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child(label),
                    );
                } else {
                    let jump_path = target_path.clone();
                    nav_crumbs = nav_crumbs.child(
                        div()
                            .id(("open-nav-crumb", ix))
                            .px_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .hover(|s| {
                                s.bg(rgb(theme::SOLID_ELEMENT))
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.navigate_browse_dir(jump_path.clone(), true, window, cx);
                            }))
                            .child(label),
                    );
                }
            }

            let mut nav_bar = div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(
                    Button::new("open-nav-back")
                        .xsmall()
                        .ghost()
                        .disabled(!can_back)
                        .icon(Icon::new(UiIconName::ChevronLeft))
                        .tooltip("Back (Alt+Left)")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.navigate_back_browse_dir(window, cx);
                        })),
                )
                .child(
                    div()
                        .id("open-nav-up-wrap")
                        .debug_selector(|| "open-nav-up-btn".to_string())
                        .child(
                            Button::new("open-nav-up")
                                .xsmall()
                                .secondary()
                                .disabled(parent_dir.is_none())
                                .icon(Icon::new(UiIconName::ChevronUp))
                                .label("Up")
                                .tooltip("Go to parent folder (Backspace / Alt+Up)")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.navigate_up_browse_dir(window, cx);
                                })),
                        ),
                )
                .child(nav_crumbs);

            if away_from_current {
                if let Some(cur_ws) = cur_workspace.clone() {
                    nav_bar = nav_bar.child(
                        Button::new("open-nav-home")
                            .xsmall()
                            .ghost()
                            .label("Current")
                            .tooltip("Return to currently open folder")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.navigate_browse_dir(cur_ws.clone(), true, window, cx);
                            })),
                    );
                }
            }

            let new_folder_open = self.new_folder_open;
            nav_bar = nav_bar.child(
                div()
                    .id("open-nav-new-folder-wrap")
                    .debug_selector(|| "open-nav-new-folder-btn".to_string())
                    .flex_shrink_0()
                    .child(
                        Button::new("open-nav-new-folder")
                            .xsmall()
                            .ghost()
                            .disabled(browse_dir.trim().is_empty())
                            .when(new_folder_open, |b| {
                                b.bg(rgb(theme::TINT_INFO))
                                    .border_1()
                                    .border_color(rgb(theme::ACCENT_BLUE))
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                            })
                            .icon(Icon::new(AssetIconName::FolderPlus))
                            .tooltip("New subfolder here")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.new_folder_open = !this.new_folder_open;
                                if this.new_folder_open {
                                    this.new_folder_input
                                        .read(cx)
                                        .focus_handle(cx)
                                        .focus(window, cx);
                                } else {
                                    this.tree_focus.focus(window, cx);
                                }
                                cx.notify();
                            })),
                    ),
            );

            let child_state = self
                .model
                .children
                .get(&norm_folder_key(&browse_dir))
                .cloned();
            let sub_rows = self.model.visible_current_subfolders();
            let filter_active = !self.model.filter_query.trim().is_empty();

            let mut list_inner = div()
                .id("open-folder-tree")
                .track_focus(&self.tree_focus)
                .on_key_down(cx.listener(Self::on_tree_key_down))
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&self.tree_scroll)
                .p_1()
                .pr_3()
                .flex()
                .flex_col()
                .gap_0p5();

            if !filter_active {
                if let Some(ref parent) = parent_dir {
                    let is_parent_sel = selected
                        .as_deref()
                        .is_some_and(|s| norm_folder_key(s) == norm_folder_key(parent));
                    let parent_sel = parent.clone();
                    list_inner = list_inner.child(
                        div()
                            .id("open-parent-row")
                            .debug_selector(|| "open-parent-row".to_string())
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .bg(if is_parent_sel {
                                rgb(theme::TINT_INFO)
                            } else {
                                rgb(theme::SOLID_BASE)
                            })
                            .hover(|s| {
                                if is_parent_sel {
                                    s.bg(rgb(theme::TINT_INFO_HOVER))
                                } else {
                                    s.bg(rgb(theme::SOLID_ELEMENT))
                                }
                            })
                            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                this.tree_focus.focus(window, cx);
                                if ev.click_count() >= 2 {
                                    this.navigate_up_browse_dir(window, cx);
                                } else {
                                    this.model.selected = Some(parent_sel.clone());
                                    cx.notify();
                                }
                            }))
                            .child(
                                Icon::new(UiIconName::ChevronUp)
                                    .xsmall()
                                    .text_color(rgb(theme::TEXT_MUTED)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                    .truncate()
                                    .child(format!("..  ({})", base_name(parent))),
                            ),
                    );
                }
            }

            match child_state {
                Some(ChildrenState::Loading) | None => {
                    list_inner = list_inner.child(
                        div()
                            .p_3()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("Loading…"),
                    );
                }
                Some(ChildrenState::Error(err)) => {
                    list_inner = list_inner.child(
                        div()
                            .p_3()
                            .text_xs()
                            .text_color(rgb(theme::ACCENT_RED_TEXT))
                            .child(err),
                    );
                }
                Some(ChildrenState::Loaded(_)) if sub_rows.is_empty() => {
                    let msg = if filter_active {
                        "No subfolders matching filter."
                    } else {
                        "No subfolders here — click Open (or press Enter) to open this folder."
                    };
                    list_inner = list_inner.child(
                        div()
                            .p_3()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(msg),
                    );
                }
                Some(ChildrenState::Loaded(_)) => {
                    for (idx, sub) in sub_rows.into_iter().enumerate() {
                        let key = norm_folder_key(&sub.path);
                        let is_sel = selected.as_ref().is_some_and(|s| norm_folder_key(s) == key);
                        let is_active_ws = cur_workspace
                            .as_deref()
                            .is_some_and(|c| norm_folder_key(c) == key);
                        let path_click = sub.path.clone();
                        let path_drill = sub.path.clone();
                        let row_el = div()
                            .id(("open-cur-row", idx))
                            .debug_selector(move || format!("open-cur-row-{idx}"))
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .bg(if is_sel {
                                rgb(theme::TINT_INFO)
                            } else {
                                rgb(theme::SOLID_BASE)
                            })
                            .hover(|s| {
                                if is_sel {
                                    s.bg(rgb(theme::TINT_INFO_HOVER))
                                } else {
                                    s.bg(rgb(theme::SOLID_ELEMENT))
                                }
                            })
                            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                this.tree_focus.focus(window, cx);
                                if ev.click_count() >= 2 {
                                    this.navigate_browse_dir(path_click.clone(), true, window, cx);
                                } else {
                                    this.model.selected = Some(path_click.clone());
                                    cx.notify();
                                }
                            }))
                            .child(Icon::new(AssetIconName::Folder).xsmall().text_color(
                                if sub.name.starts_with('_') {
                                    rgb(theme::TEXT_MUTED)
                                } else {
                                    rgb(theme::ACCENT_BLUE_TEXT)
                                },
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .font_weight(if is_active_ws || is_sel {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if is_sel {
                                        rgb(theme::TEXT_PRIMARY)
                                    } else {
                                        rgb(theme::TEXT_SECONDARY)
                                    })
                                    .truncate()
                                    .child(sub.name),
                            )
                            .when(is_active_ws, |this| {
                                this.child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(rgb(theme::TINT_INFO))
                                        .text_xs()
                                        .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                                        .child("current"),
                                )
                            })
                            .when(sub.images > 0, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_MUTED))
                                        .child(sub.images.to_string()),
                                )
                            })
                            .child(
                                Button::new(("open-cur-drill", idx))
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(AssetIconName::ChevronRight))
                                    .tooltip("Browse inside folder")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.navigate_browse_dir(
                                            path_drill.clone(),
                                            true,
                                            window,
                                            cx,
                                        );
                                    })),
                            );
                        list_inner = list_inner.child(row_el);
                    }
                }
            }

            let mut current_col = div()
                .flex_1()
                .min_w_0()
                .h(px(390.))
                .flex()
                .flex_col()
                .gap_2()
                .child(nav_bar);

            if self.new_folder_open {
                current_col = current_col.child(
                    div()
                        .id("open-new-folder-bar")
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.new_folder_input).xsmall().cleanable(true)),
                        )
                        .child(
                            div()
                                .id("open-new-folder-create-wrap")
                                .debug_selector(|| "open-new-folder-create-btn".to_string())
                                .child(
                                    Button::new("open-new-folder-create")
                                        .xsmall()
                                        .primary()
                                        .label("Create")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.create_new_subfolder(window, cx);
                                        })),
                                ),
                        )
                        .child(
                            Button::new("open-new-folder-cancel")
                                .xsmall()
                                .ghost()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.new_folder_open = false;
                                    this.new_folder_input
                                        .update(cx, |inp, cx| inp.set_value("", window, cx));
                                    this.tree_focus.focus(window, cx);
                                    cx.notify();
                                })),
                        ),
                );
            }

            current_col
                .child(Input::new(&self.filter_input).xsmall().cleanable(true))
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .rounded_md()
                        .border_1()
                        .border_color(rgba(theme::BORDER_SUBTLE))
                        .bg(rgb(theme::SOLID_BASE))
                        .child(list_inner)
                        .vertical_scrollbar(&self.tree_scroll),
                )
        } else {
            // Right folder tree (NAS / This PC / Recent) with programmatic ScrollHandle
            let mut tree_inner = div()
                .id("open-folder-tree")
                .track_focus(&self.tree_focus)
                .on_key_down(cx.listener(Self::on_tree_key_down))
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&self.tree_scroll)
                .p_1()
                .pr_3()
                .flex()
                .flex_col()
                .gap_0p5();

            if rows.is_empty() {
                let empty_msg = if source == FolderSource::Recent {
                    "No recent folders."
                } else if !drives_loaded {
                    "Loading…"
                } else {
                    "Nothing here."
                };
                tree_inner = tree_inner.child(
                    div()
                        .p_3()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(empty_msg),
                );
            } else {
                for (idx, row) in rows.into_iter().enumerate() {
                    let key = norm_folder_key(&row.node.path);
                    let is_sel = selected.as_ref().is_some_and(|s| norm_folder_key(s) == key);
                    let is_expanded = self.model.expanded.contains(&key);
                    let child_state = self.model.children.get(&key).cloned();
                    let expandable = source != FolderSource::Recent && row.node.has_children;
                    let path_click = row.node.path.clone();
                    let path_toggle = row.node.path.clone();
                    let indent = px(6.0 + row.depth as f32 * 16.0);

                    let display_label = if source == FolderSource::Recent {
                        bidi_ltr_path(&row.node.path)
                    } else {
                        row.node.name.clone()
                    };

                    let row_el = div()
                        .id(("open-tree-row", idx))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .pl(indent)
                        .pr_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(if is_sel {
                            rgb(theme::TINT_INFO)
                        } else {
                            rgb(theme::SOLID_BASE)
                        })
                        .hover(|s| {
                            if is_sel {
                                s.bg(rgb(theme::TINT_INFO_HOVER))
                            } else {
                                s.bg(rgb(theme::SOLID_ELEMENT))
                            }
                        })
                        .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                            this.tree_focus.focus(window, cx);
                            this.model.selected = Some(path_click.clone());
                            if ev.click_count() >= 2 {
                                this.open_selected_path(path_click.clone(), window, cx);
                            } else {
                                cx.notify();
                            }
                        }))
                        .child(if expandable {
                            Button::new(("tree-exp", idx))
                                .xsmall()
                                .ghost()
                                .icon(Icon::new(if is_expanded {
                                    AssetIconName::ChevronDown
                                } else {
                                    AssetIconName::ChevronRight
                                }))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    let seq = this.model.nav_seq;
                                    if let Some(load_path) = this.model.toggle_expand(&path_toggle)
                                    {
                                        this.load_children(seq, load_path, window, cx);
                                    }
                                    cx.notify();
                                }))
                                .into_any_element()
                        } else {
                            div().w(px(20.)).into_any_element()
                        })
                        .child(Icon::new(AssetIconName::Folder).xsmall().text_color(
                            if row.node.name.starts_with('_') {
                                rgb(theme::TEXT_MUTED)
                            } else {
                                rgb(theme::ACCENT_BLUE_TEXT)
                            },
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(if is_sel {
                                    rgb(theme::TEXT_PRIMARY)
                                } else {
                                    rgb(theme::TEXT_SECONDARY)
                                })
                                .truncate()
                                .child(display_label),
                        )
                        .when(row.node.images > 0, |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child(row.node.images.to_string()),
                            )
                        });

                    tree_inner = tree_inner.child(row_el);
                    if is_expanded {
                        match child_state {
                            Some(ChildrenState::Loading) => {
                                tree_inner = tree_inner.child(
                                    div()
                                        .pl(indent + px(24.))
                                        .py_0p5()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_MUTED))
                                        .child("Loading…"),
                                );
                            }
                            Some(ChildrenState::Error(err)) => {
                                tree_inner = tree_inner.child(
                                    div()
                                        .pl(indent + px(24.))
                                        .py_0p5()
                                        .text_xs()
                                        .text_color(rgb(theme::ACCENT_RED_TEXT))
                                        .child(err),
                                );
                            }
                            _ => {}
                        }
                    }
                }
            }

            div()
                .relative()
                .flex_1()
                .min_w_0()
                .h(px(390.))
                .child(tree_inner)
                .vertical_scrollbar(&self.tree_scroll)
        };

        div()
            .flex()
            .gap_3()
            .h(px(390.))
            .child(rail)
            .child(right_pane)
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> DialogFooter {
        let selected = self.model.effective_open_target();
        let is_fav = selected
            .as_deref()
            .is_some_and(|s| self.model.is_favorite(s));
        let recursive = self.model.recursive;
        let selected_label = selected
            .as_deref()
            .map(bidi_ltr_path)
            .unwrap_or_else(|| "Select a folder".to_string());

        let ctrl_fav = cx.entity().clone();
        let ctrl_reveal = cx.entity().clone();
        let ctrl_rec = cx.entity().clone();
        let ctrl_browse = cx.entity().clone();
        let ctrl_open = cx.entity().clone();

        DialogFooter::new()
            .w_full()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .truncate()
                            .child(selected_label),
                    )
                    .child(
                        Button::new("open-folder-fav-toggle")
                            .small()
                            .ghost()
                            .disabled(selected.is_none())
                            .icon(Icon::new(AssetIconName::Star).text_color(if is_fav {
                                rgb(theme::ACCENT_AMBER_TEXT)
                            } else {
                                rgb(theme::TEXT_MUTED)
                            }))
                            .on_click(move |_, window, cx| {
                                ctrl_fav.update(cx, |this, cx| {
                                    if let Some(sel) = this.model.effective_open_target() {
                                        this.model.toggle_favorite(&sel);
                                        (this.sink)(
                                            ShellViewAction::ToggleFavoriteFolder(sel),
                                            window,
                                            cx,
                                        );
                                        cx.notify();
                                    }
                                });
                            }),
                    )
                    .child(
                        div()
                            .id("open-folder-reveal-wrap")
                            .debug_selector(|| "open-folder-reveal-btn".to_string())
                            .child(
                                Button::new("open-folder-reveal")
                                    .small()
                                    .ghost()
                                    .disabled(selected.is_none())
                                    .icon(Icon::new(UiIconName::ExternalLink))
                                    .tooltip("Reveal in Explorer")
                                    .on_click(move |_, window, cx| {
                                        let target =
                                            ctrl_reveal.read(cx).model.effective_open_target();
                                        let sink = std::rc::Rc::clone(&ctrl_reveal.read(cx).sink);
                                        if let Some(sel) = target {
                                            sink(
                                                ShellViewAction::RevealInExplorer(sel),
                                                window,
                                                cx,
                                            );
                                        }
                                    }),
                            ),
                    )
                    .child(
                        Checkbox::new("open-folder-recursive")
                            .checked(recursive)
                            .label("Include subfolders")
                            .on_change(move |checked, _, cx| {
                                ctrl_rec.update(cx, |this, cx| {
                                    this.model.recursive = *checked;
                                    cx.notify();
                                });
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("open-folder-browse")
                            .small()
                            .ghost()
                            .label("Browse…")
                            .on_click(move |_, window, cx| {
                                ctrl_browse.update(cx, |this, cx| {
                                    this.browse_native(window, cx);
                                });
                            }),
                    )
                    .child(DialogClose::new().trigger(|b| b.small().label("Cancel")))
                    .child(
                        div()
                            .id("open-folder-submit-wrap")
                            .debug_selector(|| "open-folder-submit-btn".to_string())
                            .child(
                                Button::new("open-folder-submit")
                                    .small()
                                    .primary()
                                    .disabled(selected.is_none())
                                    .label("Open")
                                    .on_click(move |_, window, cx| {
                                        let picked = ctrl_open.update(cx, |this, _| {
                                            this.model.effective_open_target().map(|s| {
                                                (
                                                    s,
                                                    this.model.recursive,
                                                    std::rc::Rc::clone(&this.sink),
                                                )
                                            })
                                        });
                                        if let Some((path, recursive, sink)) = picked {
                                            sink(
                                                ShellViewAction::OpenFolder { path, recursive },
                                                window,
                                                cx,
                                            );
                                            window.close_dialog(cx);
                                        }
                                    }),
                            ),
                    ),
            )
    }
}

/// Open the GPUI `OpenFolderDialog` via `window.open_dialog`, optionally seeded with the live
/// workspace `current_folder` and `recursive` state so browsing starts at the current location.
pub fn open_folder_dialog_at(
    services: Arc<CoreServices>,
    sink: ActionSink,
    tokio_rt: Arc<AppTokioRuntime>,
    current_folder: Option<String>,
    recursive: Option<bool>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<OpenFolderDialogController> {
    let controller = cx.new(|cx| {
        OpenFolderDialogController::new(
            services,
            sink,
            tokio_rt,
            current_folder,
            recursive,
            window,
            cx,
        )
    });
    let initial_focus = Cell::new(true);

    let ctrl_for_dialog = controller.clone();
    window.open_dialog(cx, move |dialog, window, cx| {
        if initial_focus.replace(false) {
            let fh = ctrl_for_dialog.read(cx).tree_focus.clone();
            fh.focus(window, cx);
        }
        let subtitle = ctrl_for_dialog.read(cx).model.source.subtitle();
        let body = ctrl_for_dialog.update(cx, |this, cx| this.render_body(window, cx));
        let footer = ctrl_for_dialog.update(cx, |this, cx| this.render_footer(cx));

        dialog
            .title(format!("Open Folder — {subtitle}"))
            .w(px(740.))
            .centered()
            .close_button(true)
            .child(body)
            .footer(footer)
    });

    controller
}

/// Open the GPUI `OpenFolderDialog` via `window.open_dialog` using persisted session defaults.
pub fn open_folder_dialog(
    services: Arc<CoreServices>,
    sink: ActionSink,
    tokio_rt: Arc<AppTokioRuntime>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<OpenFolderDialogController> {
    open_folder_dialog_at(services, sink, tokio_rt, None, None, window, cx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_drives() -> Vec<FolderNode> {
        vec![
            FolderNode {
                path: "C:/".into(),
                name: "C:".into(),
                images: 0,
                has_children: true,
            },
            FolderNode {
                path: "D:/".into(),
                name: "D:".into(),
                images: 0,
                has_children: true,
            },
        ]
    }

    #[test]
    fn dialog_open_folder_navigation_and_favorites_and_seq_guard() {
        let mut model = OpenFolderModel::new(
            Some("C:/Art/2026".into()),
            vec!["D:/Recent".into()],
            vec!["C:/Art/2026/_Keep".into()],
            false,
        );

        let seq1 = model.nav_seq;
        assert!(model.apply_initial_roots(seq1, None, sample_drives()));

        // Parent name of pinned favorite shows distinguishing parent folder
        assert_eq!(base_name("C:/Art/2026/_Keep"), "_Keep");
        assert_eq!(parent_name("C:/Art/2026/_Keep"), "2026");
        assert_eq!(parent_name("C:/"), "");

        // Chain / reveal calculation
        let chain = folder_chain("C:/", "C:/Art/2026/_Keep");
        assert_eq!(chain, vec!["C:/Art", "C:/Art/2026", "C:/Art/2026/_Keep"]);
        assert_eq!(
            model.plan_reveal("C:/", "C:/Art/2026/_Keep"),
            vec!["C:/", "C:/Art", "C:/Art/2026"]
        );

        // Toggle favorite (unpin then re-pin deduplicated)
        assert!(model.is_favorite("c:\\art\\2026\\_keep\\"));
        model.toggle_favorite("C:/Art/2026/_Keep");
        assert!(!model.is_favorite("C:/Art/2026/_Keep"));
        model.toggle_favorite("C:/Art/2026/_Keep");
        assert!(model.is_favorite("C:/Art/2026/_Keep"));

        // Sequence guard rejects stale async responses after source switch
        model.switch_source(FolderSource::Recent);
        assert_ne!(model.nav_seq, seq1);
        assert!(!model.apply_children(
            seq1,
            "C:/",
            Ok(vec![FolderNode {
                path: "C:/Art".into(),
                name: "Art".into(),
                images: 3,
                has_children: true,
            }]),
        ));
        assert!(model.children.is_empty());
    }

    #[test]
    fn dialog_open_folder_keyboard_navigation_expand_collapse_and_open() {
        let mut model = OpenFolderModel::new(None, vec![], vec![], true);
        let seq = model.nav_seq;
        model.apply_initial_roots(seq, None, sample_drives());
        model.apply_children(
            seq,
            "C:/",
            Ok(vec![
                FolderNode {
                    path: "C:/Alpha".into(),
                    name: "Alpha".into(),
                    images: 12,
                    has_children: false,
                },
                FolderNode {
                    path: "C:/Beta".into(),
                    name: "Beta".into(),
                    images: 4,
                    has_children: true,
                },
            ]),
        );

        // Down selects first drive C:/
        assert_eq!(model.handle_key("ArrowDown"), KeyNavEffect::None);
        assert_eq!(model.selected.as_deref(), Some("C:/"));

        // Right expands C:/ (children already loaded -> None)
        assert_eq!(model.handle_key("ArrowRight"), KeyNavEffect::None);
        assert!(model.expanded.contains(&norm_folder_key("C:/")));

        // Down moves to C:/Alpha, End moves to D:/
        assert_eq!(model.handle_key("ArrowDown"), KeyNavEffect::None);
        assert_eq!(model.selected.as_deref(), Some("C:/Alpha"));

        // Left on unexpanded child moves selection back to parent C:/
        assert_eq!(model.handle_key("ArrowLeft"), KeyNavEffect::None);
        assert_eq!(model.selected.as_deref(), Some("C:/"));

        // Left on expanded C:/ collapses it
        assert_eq!(model.handle_key("ArrowLeft"), KeyNavEffect::None);
        assert!(!model.expanded.contains(&norm_folder_key("C:/")));

        // Enter emits OpenPath for selected item
        assert_eq!(
            model.handle_key("Enter"),
            KeyNavEffect::OpenPath("C:/".to_string())
        );

        // Right on uncached D:/ requests lazy load
        assert_eq!(model.handle_key("End"), KeyNavEffect::None);
        assert_eq!(model.selected.as_deref(), Some("D:/"));
        assert_eq!(
            model.handle_key("ArrowRight"),
            KeyNavEffect::LoadChildren("D:/".to_string())
        );
    }

    #[test]
    fn dialog_open_folder_current_mode_starts_at_current_goes_up_preselecting_child_and_filters() {
        let mut model =
            OpenFolderModel::new(Some(r"E:\v3auto\2026-12-07".into()), vec![], vec![], false);
        assert_eq!(model.source, FolderSource::Current);
        assert_eq!(model.browse_dir.as_deref(), Some("E:/v3auto/2026-12-07"));
        assert_eq!(model.selected.as_deref(), Some("E:/v3auto/2026-12-07"));

        let seq1 = model.nav_seq;
        assert!(model.apply_children(
            seq1,
            "E:/v3auto/2026-12-07",
            Ok(vec![
                FolderNode {
                    path: "E:/v3auto/2026-12-07/_Keep".into(),
                    name: "_Keep".into(),
                    images: 5,
                    has_children: false,
                },
                FolderNode {
                    path: "E:/v3auto/2026-12-07/miku".into(),
                    name: "miku".into(),
                    images: 12,
                    has_children: true,
                },
            ]),
        ));
        assert_eq!(model.visible_current_subfolders().len(), 2);

        // Filter query narrows subfolders case-insensitively
        model.filter_query = "MIK".into();
        let filtered = model.visible_current_subfolders();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].name, "miku");
        model.filter_query.clear();

        // Going up pre-selects the child folder we came from among siblings
        let parent = model.go_up_browse_dir().expect("parent exists");
        assert_eq!(parent, "E:/v3auto");
        assert_eq!(model.browse_dir.as_deref(), Some("E:/v3auto"));
        assert_eq!(model.selected.as_deref(), Some("E:/v3auto/2026-12-07"));
        let seq2 = model.nav_seq;
        assert!(model.apply_children(
            seq2,
            "E:/v3auto",
            Ok(vec![
                FolderNode {
                    path: "E:/v3auto/2026-12-07".into(),
                    name: "2026-12-07".into(),
                    images: 20,
                    has_children: true,
                },
                FolderNode {
                    path: "E:/v3auto/2026-12-08".into(),
                    name: "2026-12-08".into(),
                    images: 30,
                    has_children: false,
                },
            ]),
        ));

        // Down moves to sibling 2026-12-08; Enter emits OpenPath for 2026-12-08
        assert_eq!(model.handle_key("ArrowDown"), KeyNavEffect::None);
        assert_eq!(model.selected.as_deref(), Some("E:/v3auto/2026-12-08"));
        assert_eq!(
            model.handle_key("Enter"),
            KeyNavEffect::OpenPath("E:/v3auto/2026-12-08".to_string())
        );

        // Home selects ".." parent row; Enter on ".." navigates up to E:/ rather than opening
        assert_eq!(model.handle_key("Home"), KeyNavEffect::None);
        assert_eq!(model.selected.as_deref(), Some("E:/"));
        assert_eq!(
            model.handle_key("Enter"),
            KeyNavEffect::NavigateDir("E:/".to_string())
        );
        assert_eq!(model.browse_dir.as_deref(), Some("E:/"));

        // Back pops history back to E:/v3auto
        assert_eq!(model.go_back_browse_dir().as_deref(), Some("E:/v3auto"));
    }

    #[test]
    fn dialog_open_folder_validate_and_create_local_subfolder() {
        assert!(validate_local_new_folder_name("").is_err());
        assert!(validate_local_new_folder_name("   ").is_err());
        assert!(validate_local_new_folder_name(".").is_err());
        assert!(validate_local_new_folder_name("..").is_err());
        assert!(validate_local_new_folder_name("bad.").is_err());
        assert!(validate_local_new_folder_name("a/b").is_err());
        assert!(validate_local_new_folder_name("a\\b").is_err());
        assert!(validate_local_new_folder_name("bad:name").is_err());
        assert!(validate_local_new_folder_name("CON").is_err());
        assert!(validate_local_new_folder_name("nul.txt").is_err());
        assert_eq!(
            validate_local_new_folder_name("  _Selected  ").unwrap(),
            "_Selected"
        );

        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().to_string_lossy().to_string();
        let created = create_subfolder_under(&parent, "_Selected").expect("create subfolder");
        assert!(Path::new(&created).is_dir());
        assert!(
            create_subfolder_under(&parent, "_Selected").is_err(),
            "duplicate folder creation must fail with Cause + Remedy"
        );
    }
}
