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
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, rgba, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle,
    FontWeight, InteractiveElement, IntoElement, KeyDownEvent, ParentElement,
    StatefulInteractiveElement as _, Styled, Window,
};

use crate::app_state::bidi_ltr_path;
use crate::startup::CoreServices;
use crate::theme;
use crate::tokio_bridge::AppTokioRuntime;
use crate::views::{ActionSink, ShellViewAction};
use crate::win32_shell::{self, Win32WindowParent};

pub fn render_open_folder_dialog_placeholder() -> impl IntoElement {
    div().child("OpenFolderDialog")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FolderSource {
    Nas,
    #[default]
    Pc,
    Recent,
}

impl FolderSource {
    pub fn subtitle(self) -> &'static str {
        match self {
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
    pub nav_seq: u64,
}

impl OpenFolderModel {
    pub fn new(
        current_folder: Option<String>,
        recent_folders: Vec<String>,
        favorite_folders: Vec<String>,
        recursive: bool,
    ) -> Self {
        Self {
            nas_root: None,
            source: FolderSource::Pc,
            drives: Vec::new(),
            drives_loaded: false,
            recent_folders,
            favorite_folders,
            children: HashMap::new(),
            expanded: HashSet::new(),
            selected: None,
            recursive,
            current_folder,
            nav_seq: 1,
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

    /// Apply keyboard navigation (`Up`, `Down`, `Home`, `End`, `Right`, `Left`, `Enter`).
    pub fn handle_key(&mut self, raw_key: &str) -> KeyNavEffect {
        let rows = self.visible_rows();
        let current_idx = self
            .selected
            .as_ref()
            .and_then(|sel| {
                let sk = norm_folder_key(sel);
                rows.iter().position(|r| norm_folder_key(&r.node.path) == sk)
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
    if let Some(res) = nas_assist::tree(&path).await {
        if let Ok(nodes) = res {
            return Ok(nodes);
        }
    }
    tokio::task::spawn_blocking(move || local_subfolders(Path::new(&path)))
        .await
        .map_err(|e| e.to_string())
}

pub struct OpenFolderDialogController {
    services: Arc<CoreServices>,
    sink: ActionSink,
    tokio_rt: Arc<AppTokioRuntime>,
    model: OpenFolderModel,
    tree_focus: FocusHandle,
}

impl OpenFolderDialogController {
    fn new(
        services: Arc<CoreServices>,
        sink: ActionSink,
        tokio_rt: Arc<AppTokioRuntime>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let snap = services.settings.get();
        let model = OpenFolderModel::new(
            snap.session.folder_path.clone(),
            snap.session.recent_folders.clone(),
            snap.session.favorite_folders.clone(),
            snap.viewer.recursive,
        );
        let tree_focus = cx.focus_handle();
        let mut ctrl = Self {
            services,
            sink,
            tokio_rt,
            model,
            tree_focus,
        };
        ctrl.start_initial_load(window, cx);
        ctrl
    }

    fn start_initial_load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let seq = self.model.bump_seq();
        let snap = self.services.settings.get();
        let nas_root = (!snap.nas.local_root.trim().is_empty())
            .then(|| normalize_folder_scope(&snap.nas.local_root));
        let current = snap.session.folder_path.clone();
        let weak = cx.entity().downgrade();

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
                        if !this.model.apply_initial_roots(seq, nas_opt.clone(), drv.clone()) {
                            return;
                        }
                        if let Some(ref root) = nas_opt {
                            let use_nas = match current.as_deref() {
                                None => true,
                                Some(cur) => is_under_root(root, cur),
                            };
                            if use_nas {
                                this.model.source = FolderSource::Nas;
                                let target = current.clone().unwrap_or_else(|| root.clone());
                                this.reveal_path(seq, root.clone(), target, window, cx);
                                this.tree_focus.focus(window, cx);
                                cx.notify();
                                return;
                            }
                        }
                        this.model.source = FolderSource::Pc;
                        if let Some(cur) = current.as_deref() {
                            if let Some(drive) = drv.iter().find(|d| is_under_root(&d.path, cur)) {
                                this.reveal_path(seq, drive.path.clone(), cur.to_string(), window, cx);
                            } else {
                                this.model.selected = Some(cur.to_string());
                            }
                        }
                        this.tree_focus.focus(window, cx);
                        cx.notify();
                    });
                });
            })
            .detach();
        }
    }

    fn load_children(&mut self, seq: u64, path: String, window: &mut Window, cx: &mut Context<Self>) {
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
        let to_open = self.model.plan_reveal(&root, &target);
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
                            cx.notify();
                        }
                    });
                });
            })
            .detach();
        }
    }

    fn jump_to_favorite(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let seq = self.model.bump_seq();
        if let Some(ref nas) = self.model.nas_root.clone() {
            if is_under_root(nas, &path) {
                self.model.source = FolderSource::Nas;
                self.reveal_path(seq, nas.clone(), path, window, cx);
                self.tree_focus.focus(window, cx);
                cx.notify();
                return;
            }
        }
        self.model.source = FolderSource::Pc;
        if let Some(drive) = self
            .model
            .drives
            .iter()
            .find(|d| is_under_root(&d.path, &path))
            .cloned()
        {
            self.reveal_path(seq, drive.path, path, window, cx);
        } else {
            self.model.selected = Some(path);
        }
        self.tree_focus.focus(window, cx);
        cx.notify();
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
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let picked =
                win32_shell::open_folder_dialog_with_parent(&parent, "Open Folder").await;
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

    fn on_tree_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match self.model.handle_key(&event.keystroke.key) {
            KeyNavEffect::None => {
                cx.notify();
            }
            KeyNavEffect::LoadChildren(path) => {
                let seq = self.model.nav_seq;
                self.load_children(seq, path, window, cx);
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
                            this.model.expanded.insert(norm_folder_key(&root));
                            this.load_children(seq, root, window, cx);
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

        // Right folder tree
        let mut tree = div()
            .id("open-folder-tree")
            .track_focus(&self.tree_focus)
            .on_key_down(cx.listener(Self::on_tree_key_down))
            .flex_1()
            .min_w_0()
            .h(px(380.))
            .overflow_y_scrollbar()
            .p_1()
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
            tree = tree.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(empty_msg),
            );
        } else {
            for (idx, row) in rows.into_iter().enumerate() {
                let key = norm_folder_key(&row.node.path);
                let is_sel = selected
                    .as_ref()
                    .is_some_and(|s| norm_folder_key(s) == key);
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
                                if let Some(load_path) = this.model.toggle_expand(&path_toggle) {
                                    this.load_children(seq, load_path, window, cx);
                                }
                                cx.notify();
                            }))
                            .into_any_element()
                    } else {
                        div().w(px(20.)).into_any_element()
                    })
                    .child(
                        Icon::new(AssetIconName::Folder)
                            .xsmall()
                            .text_color(if row.node.name.starts_with('_') {
                                rgb(theme::TEXT_MUTED)
                            } else {
                                rgb(theme::ACCENT_BLUE_TEXT)
                            }),
                    )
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

                tree = tree.child(row_el);
                if is_expanded {
                    match child_state {
                        Some(ChildrenState::Loading) => {
                            tree = tree.child(
                                div()
                                    .pl(indent + px(24.))
                                    .py_0p5()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child("Loading…"),
                            );
                        }
                        Some(ChildrenState::Error(err)) => {
                            tree = tree.child(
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
            .flex()
            .gap_3()
            .h(px(390.))
            .child(rail)
            .child(tree)
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> DialogFooter {
        let selected = self.model.selected.clone();
        let is_fav = selected.as_deref().is_some_and(|s| self.model.is_favorite(s));
        let recursive = self.model.recursive;
        let selected_label = selected
            .as_deref()
            .map(bidi_ltr_path)
            .unwrap_or_else(|| "Select a folder".to_string());

        let ctrl_fav = cx.entity().clone();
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
                            .icon(
                                Icon::new(AssetIconName::Star).text_color(if is_fav {
                                    rgb(theme::ACCENT_AMBER_TEXT)
                                } else {
                                    rgb(theme::TEXT_MUTED)
                                }),
                            )
                            .on_click(move |_, window, cx| {
                                ctrl_fav.update(cx, |this, cx| {
                                    if let Some(sel) = this.model.selected.clone() {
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
                        Button::new("open-folder-submit")
                            .small()
                            .primary()
                            .disabled(selected.is_none())
                            .label("Open")
                            .on_click(move |_, window, cx| {
                                let picked = ctrl_open.update(cx, |this, _| {
                                    this.model
                                        .selected
                                        .clone()
                                        .map(|s| (s, this.model.recursive, std::rc::Rc::clone(&this.sink)))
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
            )
    }
}

/// Open the GPUI `OpenFolderDialog` via `window.open_dialog`.
pub fn open_folder_dialog(
    services: Arc<CoreServices>,
    sink: ActionSink,
    tokio_rt: Arc<AppTokioRuntime>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<OpenFolderDialogController> {
    let controller =
        cx.new(|cx| OpenFolderDialogController::new(services, sink, tokio_rt, window, cx));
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
}
