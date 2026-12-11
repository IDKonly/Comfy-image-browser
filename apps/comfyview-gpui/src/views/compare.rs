//! Flattened top-level `Compare` view (`2-up`/`3-up`/`4-up` `ComparePaneElement`,
//! `Follow` + `Auto-pair` + `Pair with folder…` pairing sub-bar, and `CompareDiffPanel`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use comfy_core::compare::{pair_images_by_prompt, CompareCache, PairingResult};
use comfy_core::db::DbState;
use comfy_core::scanner::scan_paths_blocking;
use comfy_core::thumbnails::{ThumbPriority, ThumbScheduler};
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState};
use gpui_kit::component::{Disableable as _, IconName, IndexPath, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, rgba, App, AppContext as _, Context, Entity, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled, Subscription,
    Task, Window,
};

use crate::app_state::{ImageItemDto, ToastLevel};
use crate::elements::compare_pane::{
    load_compare_metadata_and_workflow, normalize_compare_path_key, render_compare_diff_panel,
    CompareFolderGroup, CompareImageMeta, ComparePairingOrigin, ComparePairingState,
    ComparePaneElement, CompareState, CompareWorkflowSummary, COMPARE_SLOT_LABELS, PAIR_THRESHOLDS,
};
use crate::elements::decode_full_res_render_image;
use crate::masonry::rgba_thumbnail_to_render_image;
use crate::selectable_text::SelectableTextState;
use crate::theme::ComfyTheme;
use crate::views::{ActionSink, ContextMenuTarget, ShellViewAction};
use crate::win32_shell;

const FOLLOW_DEBOUNCE_MS: u64 = 140;
const COMPARE_PREVIEW_SIZE: u32 = 1024;
const COMPARE_ENTRY_CACHE_CAP: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderSelectItem {
    pub value: String,
    pub label: SharedString,
}

impl SelectItem for FolderSelectItem {
    type Value = String;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

#[derive(Clone)]
struct CachedCompareEntry {
    meta: Option<CompareImageMeta>,
    workflow: Option<CompareWorkflowSummary>,
}

/// Group listed images by normalized parent folder, ordered largest-first.
pub fn compute_folder_groups(images: &[ImageItemDto]) -> Vec<CompareFolderGroup> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for img in images {
        let norm = comfy_core::paths::normalize_path(&img.path);
        let folder = norm
            .rsplit_once('/')
            .map(|(dir, _)| dir.to_string())
            .unwrap_or_else(|| norm.clone());
        *counts.entry(folder).or_insert(0) += 1;
    }

    let mut groups: Vec<CompareFolderGroup> = counts
        .into_iter()
        .map(|(folder, count)| {
            let base = folder
                .rsplit('/')
                .find(|s| !s.is_empty())
                .unwrap_or(folder.as_str());
            CompareFolderGroup {
                label: format!("{base} ({count})"),
                folder,
                count,
            }
        })
        .collect();
    groups.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.folder.cmp(&b.folder)));
    groups
}

/// Build the diagnostic summary notes shown in the active pairing bar.
pub fn build_pairing_stats_notes(pairing: &ComparePairingState) -> Vec<String> {
    let mut notes = Vec::new();
    if pairing.unmatched_b > 0 {
        notes.push(format!("{} unpaired on right", pairing.unmatched_b));
    }
    if pairing.without_prompt > 0 {
        notes.push(format!("{} without prompt", pairing.without_prompt));
    }
    if pairing.skipped_unindexed > 0 {
        notes.push(format!("{} not indexed", pairing.skipped_unindexed));
    }
    notes
}

fn folder_base_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or(path)
}

fn image_file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn paths_for_folder(images: &[ImageItemDto], folder: &str) -> Vec<String> {
    let target = normalize_compare_path_key(folder);
    images
        .iter()
        .filter(|img| {
            let norm = comfy_core::paths::normalize_path(&img.path);
            let dir = norm
                .rsplit_once('/')
                .map(|(d, _)| d)
                .unwrap_or(norm.as_str());
            normalize_compare_path_key(dir) == target
        })
        .map(|img| img.path.clone())
        .collect()
}

/// Controller entity for the flattened top-level `Compare` view.
pub type CompareToastCallback = std::rc::Rc<dyn Fn(String, ToastLevel, &mut App)>;

pub struct CompareViewController {
    pub compare_state: Entity<CompareState>,
    follow_scope_select: Entity<SelectState<SearchableVec<FolderSelectItem>>>,
    left_folder_select: Entity<SelectState<SearchableVec<FolderSelectItem>>>,
    right_folder_select: Entity<SelectState<SearchableVec<FolderSelectItem>>>,
    db: Option<Arc<DbState>>,
    compare_cache: Option<Arc<CompareCache>>,
    thumbs: Option<Arc<ThumbScheduler>>,
    tokio_rt: Option<Arc<crate::tokio_bridge::AppTokioRuntime>>,
    /// Callback for displaying transient toast notifications from [`CompareView`].
    action_sink: Option<ActionSink>,
    on_toast: Option<CompareToastCallback>,
    images: Vec<ImageItemDto>,
    mtime_by_path: HashMap<String, u64>,
    recursive: bool,
    meta_cache: HashMap<String, CachedCompareEntry>,
    meta_cache_order: Vec<String>,
    meta_in_flight: BTreeSet<String>,
    meta_gen: u64,
    follow_seq: u64,
    follow_task: Option<Task<()>>,
    pair_seq: u64,
    _subscriptions: Vec<Subscription>,
}

impl CompareViewController {
    pub fn new(
        compare_state: Entity<CompareState>,
        db: Option<Arc<DbState>>,
        compare_cache: Option<Arc<CompareCache>>,
        thumbs: Option<Arc<ThumbScheduler>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let follow_items = SearchableVec::new(vec![FolderSelectItem {
            value: String::new(),
            label: "Everything listed (0)".into(),
        }]);
        let follow_scope_select =
            cx.new(|cx| SelectState::new(follow_items, Some(IndexPath::new(0)), window, cx));
        let left_folder_select =
            cx.new(|cx| SelectState::new(SearchableVec::new(Vec::new()), None, window, cx));
        let right_folder_select =
            cx.new(|cx| SelectState::new(SearchableVec::new(Vec::new()), None, window, cx));

        let mut subs = Vec::new();
        subs.push(cx.subscribe(
            &follow_scope_select,
            |this: &mut Self, _, ev: &SelectEvent<SearchableVec<FolderSelectItem>>, cx| {
                let SelectEvent::Confirm(val) = ev;
                let scope = val.clone().filter(|s| !s.is_empty());
                this.set_follow_scope(scope, cx);
            },
        ));
        subs.push(cx.subscribe(
            &left_folder_select,
            |this: &mut Self, _, ev: &SelectEvent<SearchableVec<FolderSelectItem>>, cx| {
                let SelectEvent::Confirm(val) = ev;
                if let Some(folder) = val.clone() {
                    this.compare_state.update(cx, |s, cx| {
                        s.left_folder = Some(folder);
                        cx.notify();
                    });
                }
            },
        ));
        subs.push(cx.subscribe(
            &right_folder_select,
            |this: &mut Self, _, ev: &SelectEvent<SearchableVec<FolderSelectItem>>, cx| {
                let SelectEvent::Confirm(val) = ev;
                if let Some(folder) = val.clone() {
                    this.compare_state.update(cx, |s, cx| {
                        s.right_folder = Some(folder);
                        cx.notify();
                    });
                }
            },
        ));
        subs.push(cx.observe(&compare_state, |_, _, cx| cx.notify()));

        Self {
            compare_state,
            follow_scope_select,
            left_folder_select,
            right_folder_select,
            db,
            compare_cache,
            thumbs,
            tokio_rt: None,
            action_sink: None,
            on_toast: None,
            images: Vec::new(),
            mtime_by_path: HashMap::new(),
            recursive: false,
            meta_cache: HashMap::new(),
            meta_cache_order: Vec::new(),
            meta_in_flight: BTreeSet::new(),
            meta_gen: 0,
            follow_seq: 0,
            follow_task: None,
            pair_seq: 0,
            _subscriptions: subs,
        }
    }

    pub fn set_services(
        &mut self,
        db: Arc<DbState>,
        compare_cache: Arc<CompareCache>,
        thumbs: Arc<ThumbScheduler>,
    ) {
        self.db = Some(db);
        self.compare_cache = Some(compare_cache);
        self.thumbs = Some(thumbs);
    }

    pub fn set_tokio_rt(&mut self, tokio_rt: Arc<crate::tokio_bridge::AppTokioRuntime>) {
        self.tokio_rt = Some(tokio_rt);
    }

    pub fn set_action_sink(&mut self, sink: ActionSink) {
        self.action_sink = Some(sink);
    }

    pub fn set_on_toast(&mut self, cb: impl Fn(String, ToastLevel, &mut App) + 'static) {
        self.on_toast = Some(std::rc::Rc::new(cb));
    }

    /// Expose `CompareDiffPanel`'s `SelectableTextState` entities so Wave 3
    /// registers them in `ComfyShellApp::custom_input_focus_and_ime`.
    pub fn selectable_states(&self, cx: &App) -> [Entity<SelectableTextState>; 2] {
        let s = self.compare_state.read(cx);
        [s.diff_text_a.clone(), s.diff_text_b.clone()]
    }

    pub fn any_selectable_focused(&self, window: &Window, cx: &App) -> bool {
        self.compare_state
            .read(cx)
            .any_selectable_focused(window, cx)
    }

    /// Sync the listed library images and refresh `folder_groups` + `Select` dropdowns.
    pub fn sync_library(
        &mut self,
        images: &[ImageItemDto],
        recursive: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recursive = recursive;
        self.images = images.to_vec();
        self.mtime_by_path.clear();
        for img in images {
            self.mtime_by_path
                .insert(normalize_compare_path_key(&img.path), img.mtime);
        }
        self.meta_gen = self.meta_gen.wrapping_add(1);
        self.meta_cache.clear();
        self.meta_cache_order.clear();
        self.meta_in_flight.clear();

        let groups = compute_folder_groups(images);
        let (left_sel, right_sel, follow_sel) = self.compare_state.update(cx, |s, cx| {
            s.set_folder_groups(groups.clone(), cx);
            (
                s.left_folder.clone(),
                s.right_folder.clone(),
                s.follow_scope.clone(),
            )
        });

        let mut follow_items = Vec::with_capacity(groups.len() + 1);
        follow_items.push(FolderSelectItem {
            value: String::new(),
            label: format!("Everything listed ({})", images.len()).into(),
        });
        let mut folder_items = Vec::with_capacity(groups.len());
        for g in &groups {
            let item = FolderSelectItem {
                value: g.folder.clone(),
                label: g.label.clone().into(),
            };
            follow_items.push(item.clone());
            folder_items.push(item);
        }

        let follow_val = follow_sel.unwrap_or_default();
        self.follow_scope_select.update(cx, |sel, cx| {
            sel.set_items(SearchableVec::new(follow_items), window, cx);
            sel.set_selected_value(&follow_val, window, cx);
        });
        self.left_folder_select.update(cx, |sel, cx| {
            sel.set_items(SearchableVec::new(folder_items.clone()), window, cx);
            if let Some(ref v) = left_sel {
                sel.set_selected_value(v, window, cx);
            }
        });
        self.right_folder_select.update(cx, |sel, cx| {
            sel.set_items(SearchableVec::new(folder_items), window, cx);
            if let Some(ref v) = right_sel {
                sel.set_selected_value(v, window, cx);
            }
        });

        if self.compare_state.read(cx).follow_enabled {
            self.schedule_follow_debounced(cx);
        }
        cx.notify();
    }

    pub fn assign_slot(&mut self, slot: usize, path: String, mtime: u64, cx: &mut Context<Self>) {
        let resolved_mtime = if mtime > 0 {
            mtime
        } else {
            self.mtime_by_path
                .get(&normalize_compare_path_key(&path))
                .copied()
                .unwrap_or(0)
        };
        self.compare_state.update(cx, |s, cx| {
            s.set_slot_path(slot, Some(path.clone()), resolved_mtime, cx);
        });
        self.ensure_slot_assets_loaded(slot, &path, cx);
        if slot == 0 && self.compare_state.read(cx).follow_enabled {
            self.schedule_follow_debounced(cx);
        }
        cx.notify();
    }

    /// Pin an image into the next empty slot (or active slot) from grid/single/context menu.
    pub fn add_to_compare(
        &mut self,
        path: &str,
        mtime: u64,
        cx: &mut Context<Self>,
    ) -> (usize, bool) {
        let resolved_mtime = if mtime > 0 {
            mtime
        } else {
            self.mtime_by_path
                .get(&normalize_compare_path_key(path))
                .copied()
                .unwrap_or(0)
        };
        let (slot, newly_assigned) = self.compare_state.update(cx, |s, cx| {
            if s.follow_enabled {
                s.set_follow_enabled(false, cx);
            }
            s.pin_or_activate_path(path, resolved_mtime, cx)
        });
        if newly_assigned {
            self.ensure_slot_assets_loaded(slot, path, cx);
        }
        (slot, newly_assigned)
    }

    pub fn clear_slot(&mut self, slot: usize, cx: &mut Context<Self>) {
        if slot == 0 || slot == 1 {
            self.pair_seq = self.pair_seq.wrapping_add(1);
        }
        self.compare_state.update(cx, |s, cx| {
            s.clear_slot(slot, cx);
            if slot == 0 || slot == 1 {
                s.pairing_in_flight = false;
            }
        });
        if slot == 0 && self.compare_state.read(cx).follow_enabled {
            self.schedule_follow_debounced(cx);
        }
        cx.notify();
    }

    pub fn clear_all(&mut self, cx: &mut Context<Self>) {
        self.pair_seq = self.pair_seq.wrapping_add(1);
        self.follow_seq = self.follow_seq.wrapping_add(1);
        self.follow_task = None;
        self.compare_state.update(cx, |s, cx| {
            s.pairing_in_flight = false;
            s.follow_searching = false;
            s.clear_all(cx);
        });
        cx.notify();
    }

    pub fn set_follow_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.compare_state.update(cx, |s, cx| {
            s.set_follow_enabled(enabled, cx);
        });
        if enabled {
            self.schedule_follow_debounced(cx);
        } else {
            self.follow_seq = self.follow_seq.wrapping_add(1);
            self.follow_task = None;
        }
        cx.notify();
    }

    pub fn set_follow_scope(&mut self, scope: Option<String>, cx: &mut Context<Self>) {
        self.compare_state.update(cx, |s, cx| {
            s.set_follow_scope(scope, cx);
        });
        if self.compare_state.read(cx).follow_enabled {
            self.schedule_follow_debounced(cx);
        }
        cx.notify();
    }

    /// 140ms debounced `comfy_core::compare::pair_images_by_prompt` on slot A excluding slots C/D.
    pub fn schedule_follow_debounced(&mut self, cx: &mut Context<Self>) {
        self.follow_seq = self.follow_seq.wrapping_add(1);
        let seq = self.follow_seq;
        self.follow_task = None;

        let (enabled, slot_a, threshold, candidates) = {
            let s = self.compare_state.read(cx);
            let slot_a = s.slots[0].as_ref().map(|d| d.path.clone());
            let all_paths: Vec<String> = self.images.iter().map(|i| i.path.clone()).collect();
            let candidates = s.follow_candidates(&all_paths);
            (s.follow_enabled, slot_a, s.threshold, candidates)
        };

        let Some(slot_a) = slot_a.filter(|_| enabled) else {
            self.compare_state.update(cx, |s, cx| {
                s.follow_searching = false;
                s.follow_score = None;
                cx.notify();
            });
            return;
        };

        if candidates.is_empty() {
            self.compare_state.update(cx, |s, cx| {
                s.set_follow_result(None, 0, None, cx);
            });
            return;
        }

        let Some(db) = self.db.clone() else {
            return;
        };
        let cache = self.compare_cache.clone();

        self.compare_state.update(cx, |s, cx| {
            s.follow_searching = true;
            cx.notify();
        });

        let task = cx.spawn(async move |weak_self, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(FOLLOW_DEBOUNCE_MS))
                .await;

            let result = cx
                .background_executor()
                .spawn(async move {
                    pair_images_by_prompt(
                        &db,
                        &[slot_a],
                        &candidates,
                        None,
                        threshold,
                        cache.as_deref(),
                    )
                })
                .await;

            let _ = weak_self.update(cx, |this, cx| {
                if this.follow_seq != seq {
                    return;
                }
                match result {
                    Ok(res) => {
                        let first = res.pairs.into_iter().next();
                        let matched_b = first.as_ref().and_then(|p| p.b.clone());
                        let score = first.as_ref().filter(|p| p.b.is_some()).map(|p| p.score);
                        let mtime = matched_b
                            .as_deref()
                            .and_then(|p| {
                                this.mtime_by_path
                                    .get(&normalize_compare_path_key(p))
                                    .copied()
                            })
                            .unwrap_or(0);
                        this.compare_state.update(cx, |s, cx| {
                            s.set_follow_result(matched_b.clone(), mtime, score, cx);
                        });
                        if let Some(path_b) = matched_b {
                            this.ensure_slot_assets_loaded(1, &path_b, cx);
                        }
                    }
                    Err(_) => {
                        this.compare_state.update(cx, |s, cx| {
                            s.set_follow_result(None, 0, None, cx);
                        });
                    }
                }
            });
        });
        self.follow_task = Some(task);
    }

    pub fn start_auto_pair(
        &mut self,
        left: String,
        right: String,
        override_threshold: Option<f32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths_a = paths_for_folder(&self.images, &left);
        let paths_b = paths_for_folder(&self.images, &right);
        if paths_a.is_empty() || paths_b.is_empty() {
            self.emit_toast(
                "Those folders have no images in the current list.",
                ToastLevel::Info,
                window,
                cx,
            );
            return;
        }
        let Some(db) = self.db.clone() else {
            return;
        };
        let cache = self.compare_cache.clone();

        self.pair_seq = self.pair_seq.wrapping_add(1);
        let seq = self.pair_seq;
        let threshold = override_threshold.unwrap_or_else(|| self.compare_state.read(cx).threshold);
        let label = if normalize_compare_path_key(&left) == normalize_compare_path_key(&right) {
            format!("{} (self)", folder_base_name(&left))
        } else {
            format!("{} ↔ {}", folder_base_name(&left), folder_base_name(&right))
        };
        let origin = ComparePairingOrigin::Groups { left, right };

        self.compare_state.update(cx, |s, cx| {
            s.pairing_in_flight = true;
            cx.notify();
        });

        cx.spawn(async move |weak_self, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    pair_images_by_prompt(
                        &db,
                        &paths_a,
                        &paths_b,
                        None,
                        threshold,
                        cache.as_deref(),
                    )
                })
                .await;

            let _ = weak_self.update(cx, |this, cx| {
                if this.pair_seq != seq {
                    return;
                }
                this.finish_pairing_result(origin, label, res, cx);
            });
        })
        .detach();
    }

    pub fn pick_pair_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.images.is_empty() {
            self.emit_toast(
                "Open a folder to pair against first.",
                ToastLevel::Info,
                window,
                cx,
            );
            return;
        }
        let init_dir = self
            .images
            .first()
            .and_then(|i| Path::new(&i.path).parent())
            .map(Path::to_path_buf);
        let picker =
            win32_shell::open_folder_dialog_at(window, "Pair with folder", init_dir.as_deref());
        let threshold = self.compare_state.read(cx).threshold;
        cx.spawn(async move |weak_self, cx| {
            let Some(picked) = picker.await else {
                return;
            };
            let folder = comfy_core::paths::normalize_folder_scope(&picked.to_string_lossy());
            let _ = weak_self.update(cx, |this, cx| {
                this.run_folder_pairing(folder, Some(threshold), cx);
            });
        })
        .detach();
    }

    pub fn run_folder_pairing(
        &mut self,
        folder: String,
        override_threshold: Option<f32>,
        cx: &mut Context<Self>,
    ) {
        let Some(db) = self.db.clone() else {
            return;
        };
        let cache = self.compare_cache.clone();
        let paths_a: Vec<String> = self.images.iter().map(|i| i.path.clone()).collect();
        if paths_a.is_empty() {
            return;
        }
        let recursive = self.recursive;
        let threshold = override_threshold.unwrap_or_else(|| self.compare_state.read(cx).threshold);
        let label = folder_base_name(&folder).to_string();
        let origin = ComparePairingOrigin::Folder {
            path: folder.clone(),
        };

        self.pair_seq = self.pair_seq.wrapping_add(1);
        let seq = self.pair_seq;

        self.compare_state.update(cx, |s, cx| {
            s.pairing_in_flight = true;
            cx.notify();
        });

        cx.spawn(async move |weak_self, cx| {
            let res: Result<PairingResult, String> = cx
                .background_executor()
                .spawn(async move {
                    let right = scan_paths_blocking(&db, vec![folder.clone()], recursive);
                    if right.is_empty() {
                        return Err("No images found in that folder.".to_string());
                    }
                    let paths_b: Vec<String> = right.into_iter().map(|i| i.path).collect();
                    pair_images_by_prompt(
                        &db,
                        &paths_a,
                        &paths_b,
                        Some(&folder),
                        threshold,
                        cache.as_deref(),
                    )
                })
                .await;

            let _ = weak_self.update(cx, |this, cx| {
                if this.pair_seq != seq {
                    return;
                }
                this.finish_pairing_result(origin, label, res, cx);
            });
        })
        .detach();
    }

    fn finish_pairing_result(
        &mut self,
        origin: ComparePairingOrigin,
        label: String,
        result: Result<PairingResult, String>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(res) => {
                let matched = res.matched;
                let total = res.pairs.len();
                let skipped = res.skipped_unindexed;
                self.compare_state.update(cx, |s, cx| {
                    s.apply_pairing_result(origin, label, &res, cx);
                });
                let (slot_a, slot_b) = {
                    let s = self.compare_state.read(cx);
                    (
                        s.slots[0].as_ref().map(|d| d.path.clone()),
                        s.slots[1].as_ref().map(|d| d.path.clone()),
                    )
                };
                if let Some(pa) = slot_a {
                    self.ensure_slot_assets_loaded(0, &pa, cx);
                }
                if let Some(pb) = slot_b {
                    self.ensure_slot_assets_loaded(1, &pb, cx);
                }
                if skipped > 0 {
                    self.push_toast_only(
                        format!(
                            "{skipped} image(s) are still being indexed — re-pair to include them."
                        ),
                        ToastLevel::Info,
                        cx,
                    );
                }
                let (msg, lvl) = if matched > 0 {
                    (
                        format!("Paired {matched} of {total} images"),
                        ToastLevel::Success,
                    )
                } else {
                    (
                        "No prompts matched — try a lower threshold".to_string(),
                        ToastLevel::Info,
                    )
                };
                self.push_toast_only(msg, lvl, cx);
            }
            Err(err) => {
                self.compare_state.update(cx, |s, cx| {
                    s.pairing_in_flight = false;
                    cx.notify();
                });
                self.push_toast_only(format!("Pairing failed: {err}"), ToastLevel::Error, cx);
            }
        }
        cx.notify();
    }

    pub fn rerun_pairing(
        &mut self,
        override_threshold: Option<f32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let origin = self
            .compare_state
            .read(cx)
            .pairing
            .as_ref()
            .map(|p| p.origin.clone());
        let Some(origin) = origin else {
            return;
        };
        match origin {
            ComparePairingOrigin::Folder { path } => {
                self.run_folder_pairing(path, override_threshold, cx);
            }
            ComparePairingOrigin::Groups { left, right } => {
                self.start_auto_pair(left, right, override_threshold, window, cx);
            }
        }
    }

    pub fn step_pair(&mut self, delta: isize, cx: &mut Context<Self>) {
        let next_pair = self.compare_state.update(cx, |s, cx| {
            let idx = s.step_pair(delta, false, cx)?;
            let pair = s.pairing.as_ref()?.pairs.get(idx)?.clone();
            Some(pair)
        });
        if let Some(pair) = next_pair {
            let mtime_a = self
                .mtime_by_path
                .get(&normalize_compare_path_key(&pair.a))
                .copied()
                .unwrap_or(0);
            self.compare_state.update(cx, |s, cx| {
                s.set_slot_path(0, Some(pair.a.clone()), mtime_a, cx);
                match pair.b.as_ref() {
                    Some(pb) => {
                        let mtime_b = self
                            .mtime_by_path
                            .get(&normalize_compare_path_key(pb))
                            .copied()
                            .unwrap_or(0);
                        s.set_slot_path(1, Some(pb.clone()), mtime_b, cx);
                    }
                    None => s.set_slot_data(1, None, cx),
                }
            });
            self.ensure_slot_assets_loaded(0, &pair.a, cx);
            if let Some(pb) = pair.b.as_deref() {
                self.ensure_slot_assets_loaded(1, pb, cx);
            }
        }
        cx.notify();
    }

    pub fn drop_pairing(&mut self, cx: &mut Context<Self>) {
        self.pair_seq = self.pair_seq.wrapping_add(1);
        self.compare_state.update(cx, |s, cx| s.drop_pairing(cx));
        cx.notify();
    }

    pub fn set_threshold(&mut self, value: f32, window: &mut Window, cx: &mut Context<Self>) {
        let has_pairing = self.compare_state.update(cx, |s, cx| {
            s.set_threshold(value, cx);
            s.pairing.is_some()
        });
        if has_pairing {
            self.rerun_pairing(Some(value), window, cx);
        } else if self.compare_state.read(cx).follow_enabled {
            self.schedule_follow_debounced(cx);
        }
    }

    fn ensure_slot_assets_loaded(&mut self, slot: usize, path: &str, cx: &mut Context<Self>) {
        let key = normalize_compare_path_key(path);
        if let Some(cached) = self.meta_cache.get(&key).cloned() {
            self.compare_state.update(cx, |s, cx| {
                s.set_slot_metadata_and_workflow(slot, path, cached.meta, cached.workflow, cx);
            });
        } else if self.meta_in_flight.insert(key.clone()) {
            let path_owned = path.to_string();
            let gen = self.meta_gen;
            cx.spawn(async move |weak_self, cx| {
                let (meta, workflow) = cx
                    .background_executor()
                    .spawn({
                        let p = path_owned.clone();
                        async move { load_compare_metadata_and_workflow(&p) }
                    })
                    .await;

                let _ = weak_self.update(cx, |this, cx| {
                    this.meta_in_flight.remove(&key);
                    if this.meta_gen != gen {
                        return;
                    }
                    this.insert_meta_cache(
                        key,
                        CachedCompareEntry {
                            meta: meta.clone(),
                            workflow: workflow.clone(),
                        },
                    );
                    for idx in 0..4 {
                        let matches_slot = this.compare_state.read(cx).slots[idx]
                            .as_ref()
                            .is_some_and(|d| {
                                normalize_compare_path_key(&d.path)
                                    == normalize_compare_path_key(&path_owned)
                            });
                        if matches_slot {
                            this.compare_state.update(cx, |s, cx| {
                                s.set_slot_metadata_and_workflow(
                                    idx,
                                    &path_owned,
                                    meta.clone(),
                                    workflow.clone(),
                                    cx,
                                );
                            });
                        }
                    }
                });
            })
            .detach();
        }

        let needs_preview = self.compare_state.read(cx).slots[slot]
            .as_ref()
            .is_some_and(|d| d.preview_image.is_none());
        if needs_preview {
            if let Some(thumbs) = self.thumbs.clone() {
                let path_owned = path.to_string();
                cx.spawn(async move |weak_self, cx| {
                    let decoded = cx
                        .background_executor()
                        .spawn({
                            let p = path_owned.clone();
                            async move {
                                let thumb = thumbs
                                    .request_rgba(
                                        &p,
                                        COMPARE_PREVIEW_SIZE,
                                        ThumbPriority::Main,
                                        None,
                                    )
                                    .ok()?;
                                let w = thumb.width;
                                let h = thumb.height;
                                let (img, _) = rgba_thumbnail_to_render_image(thumb).ok()?;
                                Some((img, (w, h)))
                            }
                        })
                        .await;

                    if let Some((img, nat_size)) = decoded {
                        let _ = weak_self.update(cx, |this, cx| {
                            this.compare_state.update(cx, |s, cx| {
                                s.set_slot_preview(slot, &path_owned, img, Some(nat_size), cx);
                            });
                        });
                    }
                })
                .detach();
            }
        }
    }

    fn insert_meta_cache(&mut self, key: String, entry: CachedCompareEntry) {
        if !self.meta_cache.contains_key(&key) {
            self.meta_cache_order.push(key.clone());
        }
        self.meta_cache.insert(key, entry);
        while self.meta_cache.len() > COMPARE_ENTRY_CACHE_CAP {
            let Some(oldest) = self.meta_cache_order.first().cloned() else {
                break;
            };
            self.meta_cache_order.remove(0);
            self.meta_cache.remove(&oldest);
        }
    }

    fn request_slot_original(&self, slot: usize, path: &str, cx: &mut Context<Self>) {
        let path_owned = path.to_string();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |weak_self, cx| {
            let decoded = cx
                .background_executor()
                .spawn({
                    let p = path_owned.clone();
                    async move {
                        if let Some(rt) = tokio_rt {
                            let handle = rt.runtime_handle()?;
                            handle
                                .block_on(crate::views::single::load_full_res_image_async(p))
                                .ok()
                        } else {
                            let bytes = std::fs::read(&p).ok()?;
                            decode_full_res_render_image(&bytes).ok()
                        }
                    }
                })
                .await;

            let _ = weak_self.update(cx, |this, cx| {
                this.compare_state.update(cx, |s, cx| match decoded {
                    Some((img, w, h, _)) => s.set_pane_full_image(slot, &path_owned, img, w, h, cx),
                    None => {
                        if let Some(slot_data) = s.slots.get_mut(slot).and_then(|o| o.as_mut()) {
                            if slot_data.path == path_owned {
                                slot_data.original_error = true;
                                cx.notify();
                            }
                        }
                    }
                });
            });
        })
        .detach();
    }

    fn emit_toast(
        &self,
        message: impl Into<String>,
        level: ToastLevel,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(sink) = self.action_sink.as_ref() {
            sink(
                ShellViewAction::ShowToast {
                    message: message.into(),
                    level,
                },
                window,
                cx,
            );
        }
    }

    fn push_toast_only(&self, message: String, level: ToastLevel, cx: &mut App) {
        if let Some(cb) = self.on_toast.as_ref() {
            cb(message, level, cx);
        } else {
            log::info!("[Compare/{level:?}] {message}");
        }
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let (slot_count, sync_view, show_diff, active_slot) = {
            let s = self.compare_state.read(cx);
            (s.slot_count, s.sync_view, s.show_diff, s.active_slot)
        };
        let active_label = COMPARE_SLOT_LABELS.get(active_slot).copied().unwrap_or("A");

        let mut left = div().flex().items_center().gap_2().child(
            div()
                .text_xs()
                .font_semibold()
                .text_color(ComfyTheme::text_secondary())
                .child("COMPARE"),
        );

        let mut up_group = div()
            .flex()
            .items_center()
            .gap_0p5()
            .p_0p5()
            .rounded_md()
            .border_1()
            .border_color(ComfyTheme::border_default())
            .bg(ComfyTheme::solid_base());

        for count in [2usize, 3, 4] {
            up_group = up_group.child(
                Button::new(("cmp-view-up", count))
                    .xsmall()
                    .with_variant(if slot_count == count {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .label(format!("{count}-up"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.compare_state
                            .update(cx, |s, cx| s.set_slot_count(count, cx));
                    })),
            );
        }

        left = left
            .child(up_group)
            .child(
                Button::new("cmp-view-sync")
                    .xsmall()
                    .with_variant(if sync_view {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .label("Sync")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.compare_state.update(cx, |s, cx| {
                            s.sync_view = !s.sync_view;
                            cx.notify();
                        });
                    })),
            )
            .child(
                Button::new("cmp-view-fit")
                    .xsmall()
                    .ghost()
                    .icon(IconName::Maximize)
                    .label("Fit")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.compare_state
                            .update(cx, |s, cx| s.reset_all_transforms(cx));
                    })),
            )
            .child(
                Button::new("cmp-view-swap")
                    .xsmall()
                    .ghost()
                    .icon(IconName::Replace)
                    .label("Swap")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.compare_state.update(cx, |s, cx| s.rotate_slots(cx));
                    })),
            )
            .child(
                Button::new("cmp-view-clear")
                    .xsmall()
                    .ghost()
                    .icon(IconName::Delete)
                    .label("Clear")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.clear_all(cx);
                    })),
            )
            .child(
                div()
                    .ml_2()
                    .text_xs()
                    .text_color(ComfyTheme::text_muted())
                    .child(format!(
                        "Click a library thumbnail to fill slot {active_label}"
                    )),
            );

        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .h(px(44.))
            .px_4()
            .bg(ComfyTheme::solid_panel())
            .border_b_1()
            .border_color(ComfyTheme::border_subtle())
            .child(left)
            .child(
                Button::new("cmp-view-diff-toggle")
                    .xsmall()
                    .with_variant(if show_diff {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .icon(if show_diff {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronUp
                    })
                    .label("Differences")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.compare_state.update(cx, |s, cx| {
                            s.show_diff = !s.show_diff;
                            cx.notify();
                        });
                    })),
            )
    }

    fn render_pairing_bar(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let (
            pairing_opt,
            pairing_in_flight,
            follow_enabled,
            follow_score,
            follow_searching,
            folder_groups,
            left_folder,
            right_folder,
            threshold,
        ) = {
            let s = self.compare_state.read(cx);
            (
                s.pairing.clone(),
                s.pairing_in_flight,
                s.follow_enabled,
                s.follow_score,
                s.follow_searching,
                s.folder_groups.clone(),
                s.left_folder.clone(),
                s.right_folder.clone(),
                s.threshold,
            )
        };

        let mut left = div().flex().items_center().gap_2().min_w_0();

        if let Some(pairing) = pairing_opt {
            let total = pairing.pairs.len();
            let current_pair = pairing.pairs.get(pairing.pair_index).cloned();
            let counter_text = if total == 0 {
                "0 / 0".to_string()
            } else {
                format!("{} / {total}", pairing.pair_index + 1)
            };
            let stats = build_pairing_stats_notes(&pairing);

            left = left
                .child(IconName::FolderOpen)
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(ComfyTheme::text_primary())
                        .max_w(px(220.))
                        .truncate()
                        .child(pairing.label.clone()),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            Button::new("cmp-pair-prev")
                                .xsmall()
                                .ghost()
                                .icon(IconName::ChevronLeft)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.step_pair(-1, cx);
                                })),
                        )
                        .child(
                            div()
                                .min_w(px(64.))
                                .text_center()
                                .text_xs()
                                .text_color(ComfyTheme::text_secondary())
                                .child(counter_text),
                        )
                        .child(
                            Button::new("cmp-pair-next")
                                .xsmall()
                                .ghost()
                                .icon(IconName::ChevronRight)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.step_pair(1, cx);
                                })),
                        ),
                );

            if let Some(pair) = current_pair {
                let (pill_text, pill_bg, pill_border, pill_fg) = if pair.b.is_none() {
                    (
                        "no match".to_string(),
                        rgba(0xf59e0b1a),
                        rgba(0xf59e0b4d),
                        rgb(0xfbbf24),
                    )
                } else if pair.score >= 0.999 {
                    (
                        format!("{}% match", (pair.score * 100.0).round() as i32),
                        rgba(0x10b9811a),
                        rgba(0x10b9814d),
                        rgb(0x34d399),
                    )
                } else {
                    (
                        format!("{}% match", (pair.score * 100.0).round() as i32),
                        rgba(0x3b82f61a),
                        rgba(0x3b82f64d),
                        rgb(0x93c5fd),
                    )
                };
                left = left.child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded_full()
                        .border_1()
                        .border_color(pill_border)
                        .bg(pill_bg)
                        .text_xs()
                        .font_semibold()
                        .text_color(pill_fg)
                        .child(pill_text),
                );
            }

            if !stats.is_empty() {
                left = left.child(
                    div()
                        .text_xs()
                        .text_color(ComfyTheme::text_muted())
                        .child(stats.join(" · ")),
                );
            }

            left = left
                .child(
                    Button::new("cmp-pair-rerun")
                        .xsmall()
                        .ghost()
                        .disabled(pairing_in_flight)
                        .icon(IconName::RefreshCw)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.rerun_pairing(None, window, cx);
                        })),
                )
                .child(
                    Button::new("cmp-pair-drop")
                        .xsmall()
                        .ghost()
                        .icon(IconName::Close)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.drop_pairing(cx);
                        })),
                );
        } else if follow_enabled {
            let (pill_text, pill_bg, pill_border, pill_fg) = match follow_score {
                None => (
                    if follow_searching {
                        "matching…".to_string()
                    } else {
                        "no match".to_string()
                    },
                    rgba(0xf59e0b1a),
                    rgba(0xf59e0b4d),
                    rgb(0xfbbf24),
                ),
                Some(score) if score >= 0.999 => (
                    format!("{}% match", (score * 100.0).round() as i32),
                    rgba(0x10b9811a),
                    rgba(0x10b9814d),
                    rgb(0x34d399),
                ),
                Some(score) => (
                    format!("{}% match", (score * 100.0).round() as i32),
                    rgba(0x3b82f61a),
                    rgba(0x3b82f64d),
                    rgb(0x93c5fd),
                ),
            };

            left = left
                .child(
                    Button::new("cmp-follow-stop")
                        .xsmall()
                        .primary()
                        .icon(IconName::Search)
                        .label("Follow")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_follow_enabled(false, cx);
                        })),
                )
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(ComfyTheme::text_muted())
                        .child("Match in"),
                )
                .child(
                    div()
                        .w(px(190.))
                        .child(Select::new(&self.follow_scope_select).xsmall()),
                )
                .child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded_full()
                        .border_1()
                        .border_color(pill_border)
                        .bg(pill_bg)
                        .text_xs()
                        .font_semibold()
                        .text_color(pill_fg)
                        .child(pill_text),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(ComfyTheme::text_muted())
                        .child("Browse the library — B tracks the closest prompt"),
                );
        } else {
            left = left.child(
                Button::new("cmp-follow-start")
                    .xsmall()
                    .ghost()
                    .icon(IconName::Search)
                    .label("Follow")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_follow_enabled(true, cx);
                    })),
            );

            if !folder_groups.is_empty() {
                if let (Some(left_f), Some(right_f)) = (left_folder, right_folder) {
                    left = left
                        .child(div().w(px(1.)).h(px(16.)).bg(ComfyTheme::border_default()))
                        .child(
                            Button::new("cmp-auto-pair")
                                .xsmall()
                                .primary()
                                .disabled(pairing_in_flight)
                                .label(if pairing_in_flight {
                                    "Pairing…"
                                } else {
                                    "Auto-pair"
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.start_auto_pair(
                                        left_f.clone(),
                                        right_f.clone(),
                                        None,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            div()
                                .w(px(160.))
                                .child(Select::new(&self.left_folder_select).xsmall()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(ComfyTheme::text_muted())
                                .child("↔"),
                        )
                        .child(
                            div()
                                .w(px(160.))
                                .child(Select::new(&self.right_folder_select).xsmall()),
                        );

                    if folder_groups.len() == 1 {
                        left =
                            left.child(div().text_xs().text_color(ComfyTheme::text_muted()).child(
                                "One folder listed — pairs near-duplicate prompts inside it",
                            ));
                    }
                }
            }

            left = left
                .child(div().w(px(1.)).h(px(16.)).bg(ComfyTheme::border_default()))
                .child(
                    Button::new("cmp-pair-folder")
                        .xsmall()
                        .ghost()
                        .disabled(pairing_in_flight)
                        .icon(IconName::FolderOpen)
                        .label("Pair with folder…")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.pick_pair_folder(window, cx);
                        })),
                );
        }

        let mut threshold_group = div()
            .flex()
            .items_center()
            .gap_0p5()
            .p_0p5()
            .rounded_md()
            .border_1()
            .border_color(ComfyTheme::border_default())
            .bg(ComfyTheme::solid_base());

        for (ix, value) in PAIR_THRESHOLDS.iter().copied().enumerate() {
            let selected = (threshold - value).abs() < 0.01;
            threshold_group = threshold_group.child(
                Button::new(("cmp-threshold", ix))
                    .xsmall()
                    .with_variant(if selected {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .label(format!("{}%", (value * 100.0).round() as i32))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_threshold(value, window, cx);
                    })),
            );
        }

        let right = div()
            .flex()
            .items_center()
            .gap_1p5()
            .flex_shrink_0()
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .text_color(ComfyTheme::text_muted())
                    .child("Match"),
            )
            .child(threshold_group);

        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .h(px(40.))
            .px_4()
            .bg(ComfyTheme::solid_nested())
            .border_b_1()
            .border_color(ComfyTheme::border_subtle())
            .child(left)
            .child(right)
    }

    fn render_single_pane(&self, slot: usize, cx: &mut Context<Self>) -> gpui_kit::Div {
        let (path_opt, caption, is_active) = {
            let s = self.compare_state.read(cx);
            let data = s.slots.get(slot).and_then(|o| o.as_ref());
            (
                data.map(|d| d.path.clone()),
                data.and_then(|d| d.caption.clone()),
                s.active_slot == slot,
            )
        };
        let label = COMPARE_SLOT_LABELS.get(slot).copied().unwrap_or("?");
        let view_ent = cx.entity();

        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .h(px(34.))
            .px_2p5()
            .bg(ComfyTheme::solid_panel())
            .border_b_1()
            .border_color(ComfyTheme::border_subtle())
            .child(
                div()
                    .w(px(20.))
                    .h(px(20.))
                    .rounded_md()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .font_semibold()
                    .bg(if is_active {
                        ComfyTheme::accent_blue()
                    } else {
                        ComfyTheme::solid_element()
                    })
                    .text_color(if is_active {
                        rgb(0xffffff)
                    } else {
                        rgb(0xd4d4d8)
                    })
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .font_semibold()
                    .text_color(ComfyTheme::text_primary())
                    .child(
                        path_opt
                            .as_deref()
                            .map(image_file_name)
                            .unwrap_or("Empty")
                            .to_string(),
                    ),
            )
            .when_some(caption, |this, cap| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(ComfyTheme::text_muted())
                        .max_w(px(160.))
                        .truncate()
                        .child(cap),
                )
            })
            .when(path_opt.is_some(), |this| {
                this.child(
                    Button::new(("cmp-pane-clear-x", slot))
                        .xsmall()
                        .ghost()
                        .icon(IconName::Close)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.clear_slot(slot, cx);
                        })),
                )
            });

        let body = if path_opt.is_some() {
            let sink_ctx = self.action_sink.clone();
            let view_for_orig = view_ent.clone();
            let pane_el =
                ComparePaneElement::new(("cmp-pane-stage", slot), slot, self.compare_state.clone())
                    .on_request_original(move |slot_ix, img_path, _window, cx| {
                        let p = img_path.to_string();
                        view_for_orig.update(cx, |this, cx| {
                            this.request_slot_original(slot_ix, &p, cx);
                        });
                    })
                    .on_context_menu(move |slot_ix, img_path, pos, window, cx| {
                        if let Some(sink) = sink_ctx.as_ref() {
                            sink(
                                ShellViewAction::OpenContextMenu {
                                    target: ContextMenuTarget::ComparePane {
                                        slot: slot_ix,
                                        path: img_path.to_string(),
                                    },
                                    position: pos,
                                },
                                window,
                                cx,
                            );
                        }
                    });
            div().flex_1().min_h_0().child(pane_el).into_any_element()
        } else {
            div()
                .id(("cmp-empty-slot", slot))
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1p5()
                .cursor_pointer()
                .bg(if is_active {
                    rgba(0x3b82f60d)
                } else {
                    rgba(0x00000033)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.compare_state.update(cx, |s, cx| {
                        s.active_slot = slot;
                        cx.notify();
                    });
                }))
                .child(IconName::GalleryVerticalEnd)
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(ComfyTheme::text_secondary())
                        .child(if is_active {
                            "Pick from the library".to_string()
                        } else {
                            format!("Click to target slot {label}")
                        }),
                )
                .into_any_element()
        };

        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .rounded_xl()
            .overflow_hidden()
            .border_1()
            .border_color(if is_active {
                rgba(0x3b82f699).into()
            } else {
                ComfyTheme::border_subtle()
            })
            .bg(ComfyTheme::solid_canvas())
            .child(header)
            .child(body)
    }
}

impl Render for CompareViewController {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (slot_count, show_diff, filled_count) = {
            let s = self.compare_state.read(cx);
            let filled = (0..s.slot_count).filter(|&i| s.slots[i].is_some()).count();
            (s.slot_count, s.show_diff, filled)
        };

        let pane_grid = if slot_count >= 4 {
            div()
                .flex_1()
                .min_h_0()
                .p_3()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .gap_3()
                        .child(self.render_single_pane(0, cx))
                        .child(self.render_single_pane(1, cx)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .gap_3()
                        .child(self.render_single_pane(2, cx))
                        .child(self.render_single_pane(3, cx)),
                )
        } else {
            let mut row = div().flex_1().min_h_0().p_3().flex().gap_3();
            for slot in 0..slot_count {
                row = row.child(self.render_single_pane(slot, cx));
            }
            row
        };

        let diff_section = if show_diff {
            if filled_count < 2 {
                Some(
                    div()
                        .h(px(140.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .px_6()
                        .bg(ComfyTheme::solid_panel())
                        .border_t_1()
                        .border_color(ComfyTheme::border_subtle())
                        .text_xs()
                        .text_color(ComfyTheme::text_muted())
                        .child(
                            "Pin two images to compare — click thumbnails in the library, or right-click any image and choose “Add to Compare”.",
                        ),
                )
            } else {
                Some(render_compare_diff_panel(&self.compare_state, cx))
            }
        } else {
            None
        };

        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(ComfyTheme::solid_base())
            .child(self.render_top_bar(cx))
            .child(self.render_pairing_bar(cx))
            .child(pane_grid)
            .when_some(diff_section, |this, panel| this.child(panel))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::LibraryViewModel;
    use crate::elements::compare_pane::{
        diff_params, diff_prompts, diff_workflows, CompareSlotData, CompareWorkflowNode,
    };
    use crate::views::ViewMode;
    use comfy_core::compare::PromptPair;
    use comfy_core::db::DbState;
    use comfy_core::types::{ImageInfo, ImageMetadata};
    use gpui_kit::{size, TestAppContext, VisualTestContext};
    use tempfile::tempdir;

    #[test]
    fn compare_view_hides_inspector_and_groups_folders_largest_first() {
        let lib = LibraryViewModel {
            view_mode: ViewMode::Compare,
            ..Default::default()
        };
        assert!(!lib.show_inspector());

        let images = vec![
            ImageItemDto {
                path: "C:/runs/alpha/01.png".into(),
                name: "01.png".into(),
                mtime: 1,
                size: 10,
                width: 512,
                height: 512,
                batch_key: 0,
            },
            ImageItemDto {
                path: "C:/runs/beta/01.png".into(),
                name: "01.png".into(),
                mtime: 2,
                size: 10,
                width: 512,
                height: 512,
                batch_key: 0,
            },
            ImageItemDto {
                path: "C:/runs/beta/02.png".into(),
                name: "02.png".into(),
                mtime: 3,
                size: 10,
                width: 512,
                height: 512,
                batch_key: 0,
            },
        ];
        let groups = compute_folder_groups(&images);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].folder, "C:/runs/beta");
        assert_eq!(groups[0].count, 2);
        assert_eq!(groups[1].folder, "C:/runs/alpha");
        assert_eq!(groups[1].count, 1);
    }

    #[gpui_kit::test]
    fn compare_pairing_thresholds_slot_clear_swap_and_follow_exclusion(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let state = cx.update(|cx| cx.new(CompareState::new));

        let app_dir = tempdir().unwrap();
        let db = DbState::open(app_dir.path()).unwrap();
        let dir = tempdir().unwrap();
        let left_a =
            comfy_core::paths::normalize_path(&dir.path().join("left/a.png").to_string_lossy());
        let right_b =
            comfy_core::paths::normalize_path(&dir.path().join("right/b.png").to_string_lossy());
        let right_c =
            comfy_core::paths::normalize_path(&dir.path().join("right/c.png").to_string_lossy());

        {
            let mut g = db.0.lock().unwrap();
            let conn = g.as_mut().unwrap();
            conn.insert_image(
                &ImageInfo {
                    path: left_a.clone(),
                    name: "a.png".into(),
                    mtime: 100,
                    size: 100,
                },
                &ImageMetadata {
                    prompt: Some("1girl, blue_eyes, silver_hair, ribbon".into()),
                    ..Default::default()
                },
            )
            .unwrap();
            conn.insert_image(
                &ImageInfo {
                    path: right_b.clone(),
                    name: "b.png".into(),
                    mtime: 101,
                    size: 100,
                },
                &ImageMetadata {
                    prompt: Some("1girl, blue_eyes, silver_hair, halo".into()),
                    ..Default::default()
                },
            )
            .unwrap();
            conn.insert_image(
                &ImageInfo {
                    path: right_c.clone(),
                    name: "c.png".into(),
                    mtime: 102,
                    size: 100,
                },
                &ImageMetadata {
                    prompt: Some("1boy, red_eyes".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        }

        // 0.6 threshold pairs left_a <-> right_b (3/5 = 60% Jaccard)
        let res_60 = pair_images_by_prompt(
            &db,
            std::slice::from_ref(&left_a),
            &[right_b.clone(), right_c.clone()],
            None,
            PAIR_THRESHOLDS[1],
            None,
        )
        .unwrap();
        assert_eq!(res_60.matched, 1);
        assert_eq!(res_60.pairs[0].b.as_deref(), Some(right_b.as_str()));

        // 0.9 threshold rejects 60% Jaccard match
        let res_90 = pair_images_by_prompt(
            &db,
            std::slice::from_ref(&left_a),
            &[right_b.clone(), right_c.clone()],
            None,
            PAIR_THRESHOLDS[2],
            None,
        )
        .unwrap();
        assert_eq!(res_90.matched, 0);

        // Apply pairing, verify swap & slot A/B clear drops pairing, and Follow excludes C/D
        state.update(cx, |s, cx| {
            s.apply_pairing_result(
                ComparePairingOrigin::Groups {
                    left: "left".into(),
                    right: "right".into(),
                },
                "left ↔ right".into(),
                &PairingResult {
                    pairs: vec![PromptPair {
                        a: left_a.clone(),
                        b: Some(right_b.clone()),
                        score: 0.6,
                    }],
                    unmatched_b: vec![right_c.clone()],
                    matched: 1,
                    without_prompt: 0,
                    excluded_overlap: 0,
                    skipped_unindexed: 0,
                },
                cx,
            );
            assert!(s.pairing.is_some());
            assert_eq!(s.slots[0].as_ref().unwrap().path, left_a);
            assert_eq!(s.slots[1].as_ref().unwrap().path, right_b);

            s.rotate_slots(cx);
            assert_eq!(s.slots[0].as_ref().unwrap().path, right_b);
            assert_eq!(s.slots[1].as_ref().unwrap().path, left_a);

            // Clearing slot A drops active pairing
            s.clear_slot(0, cx);
            assert!(s.pairing.is_none());

            // Follow candidates exclude slots C and D
            s.set_slot_count(4, cx);
            s.set_slot_data(
                2,
                Some(CompareSlotData {
                    path: right_b.clone(),
                    ..Default::default()
                }),
                cx,
            );
            s.set_follow_enabled(true, cx);
            let candidates =
                s.follow_candidates(&[left_a.clone(), right_b.clone(), right_c.clone()]);
            assert_eq!(candidates, vec![left_a.clone(), right_c.clone()]);
        });

        // Verify selectable_states() exposes both SelectableText entities
        let entities = state.read_with(cx, |s, _| {
            let refs = s.selectable_states();
            [refs[0].entity_id(), refs[1].entity_id()]
        });
        assert_ne!(entities[0], entities[1]);
    }

    #[gpui_kit::test]
    fn compare_controller_renders_all_four_tabs_and_pairing_bar(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let state = cx.update(|cx| cx.new(CompareState::new));

        let wh = cx.open_window(size(px(1100.), px(780.)), {
            let state = state.clone();
            move |window, cx| {
                let mut ctrl =
                    CompareViewController::new(state.clone(), None, None, None, window, cx);
                ctrl.sync_library(
                    &[
                        ImageItemDto {
                            path: "C:/a/1.png".into(),
                            name: "1.png".into(),
                            mtime: 1,
                            size: 10,
                            width: 512,
                            height: 512,
                            batch_key: 0,
                        },
                        ImageItemDto {
                            path: "C:/b/2.png".into(),
                            name: "2.png".into(),
                            mtime: 2,
                            size: 10,
                            width: 512,
                            height: 512,
                            batch_key: 0,
                        },
                    ],
                    true,
                    window,
                    cx,
                );
                ctrl
            }
        });

        let mut vcx = VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();

        state.update(&mut vcx, |s, cx| {
            s.set_slot_data(
                0,
                Some(CompareSlotData {
                    path: "C:/a/1.png".into(),
                    meta: Some(CompareImageMeta {
                        prompt: Some("1girl, blue_eyes".into()),
                        enhanced_prompt: Some("1girl, blue_eyes, soft_light".into()),
                        steps: Some(28),
                        model: Some("xl".into()),
                        ..Default::default()
                    }),
                    workflow: Some(CompareWorkflowSummary {
                        available: true,
                        source: "prompt".into(),
                        nodes: vec![CompareWorkflowNode {
                            id: "1".into(),
                            class_type: "KSampler".into(),
                            title: "KSampler".into(),
                            values: BTreeMap::from([("steps".into(), "28".into())]),
                        }],
                    }),
                    ..Default::default()
                }),
                cx,
            );
            s.set_slot_data(
                1,
                Some(CompareSlotData {
                    path: "C:/b/2.png".into(),
                    meta: Some(CompareImageMeta {
                        prompt: Some("1girl, red_eyes".into()),
                        enhanced_prompt: Some("1girl, red_eyes, rim_light".into()),
                        steps: Some(32),
                        model: Some("xl".into()),
                        ..Default::default()
                    }),
                    workflow: Some(CompareWorkflowSummary {
                        available: true,
                        source: "prompt".into(),
                        nodes: vec![CompareWorkflowNode {
                            id: "1".into(),
                            class_type: "KSampler".into(),
                            title: "KSampler".into(),
                            values: BTreeMap::from([("steps".into(), "32".into())]),
                        }],
                    }),
                    ..Default::default()
                }),
                cx,
            );
        });
        vcx.run_until_parked();

        // Check Prompt, Params, Workflow diffs match expectations
        state.read_with(&vcx, |s, _| {
            let ma = s.slots[0].as_ref().unwrap().meta.as_ref();
            let mb = s.slots[1].as_ref().unwrap().meta.as_ref();
            let pd = diff_prompts(
                ma.and_then(|m| m.prompt.as_deref()),
                mb.and_then(|m| m.prompt.as_deref()),
            );
            assert_eq!(pd.only_a, vec!["blue_eyes"]);
            assert_eq!(pd.only_b, vec!["red_eyes"]);
            let pr = diff_params(ma, mb);
            assert!(pr.iter().any(|r| r.label == "Steps" && !r.same));
            let wf = diff_workflows(
                s.slots[0].as_ref().unwrap().workflow.as_ref(),
                s.slots[1].as_ref().unwrap().workflow.as_ref(),
            );
            assert_eq!(wf.changed.len(), 1);
            assert_eq!(wf.changed[0].field, "steps");
        });
    }

    #[gpui_kit::test]
    fn compare_request_slot_original_uses_tokio_nas_fallback_loader(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let img_path = dir.path().join("zoom_sample.png");
        image::RgbaImage::from_pixel(24, 16, image::Rgba([120, 40, 200, 255]))
            .save(&img_path)
            .unwrap();
        let path_str = comfy_core::paths::normalize_path(&img_path.to_string_lossy());
        let tokio_rt = Arc::new(crate::tokio_bridge::AppTokioRuntime::new().unwrap());

        let state = cx.update(|cx| cx.new(CompareState::new));
        let wh = cx.open_window(size(px(900.), px(640.)), {
            let state = state.clone();
            let tokio_rt = Arc::clone(&tokio_rt);
            move |window, cx| {
                let mut ctrl =
                    CompareViewController::new(state.clone(), None, None, None, window, cx);
                ctrl.set_tokio_rt(tokio_rt);
                ctrl
            }
        });
        let ctrl = wh.root(cx).unwrap();
        let mut vcx = VisualTestContext::from_window(wh.into(), cx);

        state.update(&mut vcx, |s, cx| {
            s.set_slot_data(
                0,
                Some(CompareSlotData {
                    path: path_str.clone(),
                    ..Default::default()
                }),
                cx,
            );
        });
        vcx.update(|_window, cx| {
            ctrl.update(cx, |c, cx| {
                c.request_slot_original(0, &path_str, cx);
            });
        });

        // Wait briefly for Tokio async file load + spawn_blocking decode to settle onto GPUI foreground.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            vcx.run_until_parked();
            let ready = state.read_with(&vcx, |s, _| {
                s.slots[0]
                    .as_ref()
                    .is_some_and(|d| d.full_image.is_some() && d.natural_size == Some((24, 16)))
            });
            if ready {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        state.read_with(&vcx, |s, _| {
            let slot0 = s.slots[0].as_ref().unwrap();
            assert!(slot0.full_image.is_some());
            assert_eq!(slot0.natural_size, Some((24, 16)));
            assert!(!slot0.original_error);
        });
    }
}
