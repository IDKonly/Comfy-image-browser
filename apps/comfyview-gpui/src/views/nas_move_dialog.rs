//! `NasMoveDialog`: pre-seeded target paths (`checked_indices` -> `batch_range` -> `[current_index]`),
//! root selector (`nas_roots`), `at_root`-guarded `Up` + breadcrumb, `nas_subfolders` browser,
//! `New folder here` with `validate_folder_name`, `delete_local` toggle + nested confirmation
//! `AlertDialog`, `nas_move` progress bar, partial-failure summary, and `settings.nas` persistence.

use std::cell::Cell;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;

use comfy_core::nas_client::{self, NasFolder, NasMoveProgress, NasMoveResult};
use gpui_kit::assets::IconName as AssetIconName;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, rgba, AnyElement, App, AppContext as _, Context, Entity, FocusHandle,
    InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement as _, Styled,
    Subscription, Window,
};

use crate::app_state::{bidi_ltr_path, LibraryViewModel, ToastLevel};
use crate::startup::CoreServices;
use crate::theme;
use crate::tokio_bridge::AppTokioRuntime;
use crate::views::{split_breadcrumb_segments, ActionSink, ShellViewAction};

/// Resolve target image paths from [`LibraryViewModel`] using `checked_indices` -> `batch_range`
/// (in Batch view) -> `[current_index]`.
pub fn resolve_nas_move_paths(library: &LibraryViewModel) -> Vec<String> {
    library
        .resolve_action_targets()
        .into_iter()
        .filter_map(|ix| library.images.get(ix).map(|img| img.path.clone()))
        .collect()
}

/// Validate a new subfolder name on the NAS (`NasMoveDialog.tsx::validateFolderName`):
/// blocks empty, `.`, `..`, leading `.` or `_`, and invalid Windows filename / control chars.
pub fn validate_folder_name(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Folder name cannot be empty".to_string());
    }
    if trimmed == "." || trimmed == ".." || trimmed.starts_with('.') || trimmed.starts_with('_') {
        return Err("Folder names can't be . or .. or start with . or _".to_string());
    }
    if trimmed.chars().any(|c| {
        matches!(
            c,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'..='\x1f'
        )
    }) {
        return Err(
            "Folder names can't contain < > : \" / \\ | ? * or control characters".to_string(),
        );
    }
    Ok(())
}

/// Join `name` onto `parent`, preserving the server path separator (`/` or `\`).
pub fn join_server_path(parent: &str, name: &str) -> String {
    let sep = if parent.contains('\\') && !parent.includes_slash() {
        '\\'
    } else {
        '/'
    };
    let clean = parent.trim_end_matches(['/', '\\']);
    if clean.is_empty() && parent.starts_with('/') {
        format!("/{name}")
    } else {
        format!("{clean}{sep}{name}")
    }
}

trait IncludesSlash {
    fn includes_slash(&self) -> bool;
}
impl IncludesSlash for str {
    fn includes_slash(&self) -> bool {
        self.contains('/')
    }
}

pub fn norm_server_folder(path: &str) -> String {
    let slash = path.replace('\\', "/");
    let stripped = slash.trim_end_matches('/').to_lowercase();
    if stripped.is_empty() && slash.starts_with('/') {
        "/".to_string()
    } else {
        stripped
    }
}

pub fn is_under_server_root(path: &str, root: &str) -> bool {
    let p_norm = norm_server_folder(path);
    let r_norm = norm_server_folder(root);
    if r_norm.is_empty() {
        return false;
    }
    if r_norm == "/" {
        p_norm.starts_with('/')
    } else {
        p_norm == r_norm || p_norm.starts_with(&format!("{r_norm}/"))
    }
}

pub fn parent_server_path(path: &str) -> String {
    let clean = path.trim_end_matches(['/', '\\']);
    let Some(idx) = clean.rfind(['/', '\\']) else {
        return String::new();
    };
    let parent = &clean[..idx];
    if parent.len() == 2
        && parent.as_bytes()[0].is_ascii_alphabetic()
        && parent.as_bytes()[1] == b':'
    {
        format!("{parent}/")
    } else if parent.is_empty() && path.starts_with('/') {
        "/".to_string()
    } else {
        parent.to_string()
    }
}

pub fn base_server_name(path: &str) -> String {
    let clean = path.trim_end_matches(['/', '\\']);
    if clean.is_empty() && path.starts_with('/') {
        return "/".to_string();
    }
    clean
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

pub fn format_nas_move_summary(
    delete_local: bool,
    target_folder: &str,
    total_requested: usize,
    res: &NasMoveResult,
) -> (String, ToastLevel) {
    let verb = if delete_local { "Moved" } else { "Copied" };
    let where_name = base_server_name(target_folder);
    if res.failed.is_empty() {
        (
            format!("{verb} {} image(s) to NAS/{where_name}", res.moved.len()),
            ToastLevel::Success,
        )
    } else {
        let not_tried = total_requested.saturating_sub(res.moved.len() + res.failed.len());
        let more = if res.failed.len() > 1 {
            format!(" (+{} more)", res.failed.len() - 1)
        } else {
            String::new()
        };
        let tail = if not_tried > 0 {
            format!("; {not_tried} not tried")
        } else {
            String::new()
        };
        (
            format!(
                "{verb} {} of {total_requested} to NAS/{where_name} — {}{more}{tail}",
                res.moved.len(),
                res.failed[0].error
            ),
            ToastLevel::Error,
        )
    }
}

/// Pure, testable state machine for [`NasMoveDialog`].
#[derive(Debug, Clone)]
pub struct NasMoveModel {
    pub source_paths: Vec<String>,
    pub open_root: Option<PathBuf>,
    pub roots: Option<Vec<String>>,
    pub error: Option<String>,
    pub folder: Option<String>,
    pub subfolders: Vec<NasFolder>,
    pub loading_folders: bool,
    pub delete_local: bool,
    pub progress: Option<NasMoveProgress>,
    pub last_result_summary: Option<(String, ToastLevel)>,
}

impl NasMoveModel {
    pub fn new(
        source_paths: Vec<String>,
        open_root: Option<PathBuf>,
        saved_last_folder: &str,
        saved_delete_local: bool,
    ) -> Self {
        let initial_delete = if !saved_last_folder.is_empty() || saved_delete_local {
            saved_delete_local
        } else {
            true
        };
        Self {
            source_paths,
            open_root,
            roots: None,
            error: None,
            folder: None,
            subfolders: Vec::new(),
            loading_folders: false,
            delete_local: initial_delete,
            progress: None,
            last_result_summary: None,
        }
    }

    pub fn apply_roots(&mut self, roots: Result<Vec<String>, String>, last_folder: &str) {
        match roots {
            Ok(r) => {
                let under = !last_folder.is_empty()
                    && r.iter().any(|root| is_under_server_root(last_folder, root));
                self.folder = if under {
                    Some(last_folder.to_string())
                } else {
                    r.first().cloned()
                };
                self.roots = Some(r);
                self.error = None;
            }
            Err(e) => {
                self.error = Some(e);
            }
        }
    }

    pub fn active_root(&self) -> Option<&str> {
        let folder = self.folder.as_deref()?;
        let roots = self.roots.as_ref()?;
        roots
            .iter()
            .find(|r| is_under_server_root(folder, r))
            .map(String::as_str)
    }

    /// True when `folder` equals its server root (blocks navigating above root).
    pub fn at_root(&self) -> bool {
        let Some(root) = self.active_root() else {
            return true;
        };
        let Some(folder) = self.folder.as_deref() else {
            return true;
        };
        norm_server_folder(folder) == norm_server_folder(root)
    }

    /// Navigate one folder up, strictly guarded by [`Self::at_root`].
    pub fn go_up(&mut self) -> bool {
        if self.at_root() {
            return false;
        }
        let Some(cur) = self.folder.as_deref() else {
            return false;
        };
        let parent = parent_server_path(cur);
        if parent.is_empty() {
            return false;
        }
        if let Some(root) = self.active_root() {
            if !is_under_server_root(&parent, root) {
                return false;
            }
        }
        self.folder = Some(parent);
        true
    }

    /// Validate `raw_name` and enter `<current_folder>/<name>`.
    pub fn enter_new_folder(&mut self, raw_name: &str) -> Result<String, String> {
        let trimmed = raw_name.trim();
        validate_folder_name(trimmed)?;
        let cur = self
            .folder
            .as_deref()
            .ok_or_else(|| "No destination folder selected".to_string())?;
        let next = join_server_path(cur, trimmed);
        self.folder = Some(next.clone());
        self.subfolders.clear();
        Ok(next)
    }

    /// Resolve the effective destination folder, auto-applying a non-empty `pending_name`
    /// after validating it via [`validate_folder_name`].
    pub fn resolve_move_target(&mut self, pending_name: &str) -> Result<String, String> {
        let trimmed = pending_name.trim();
        if !trimmed.is_empty() {
            return self.enter_new_folder(trimmed);
        }
        self.folder
            .clone()
            .ok_or_else(|| "No destination folder selected".to_string())
    }

    pub fn requires_delete_local_confirmation(&self) -> bool {
        self.delete_local
    }

    pub fn is_busy(&self) -> bool {
        self.progress.is_some()
    }

    /// Clear `progress` and record an error summary if background task dispatch fails.
    pub fn fail_start(&mut self, err: impl std::fmt::Display) -> String {
        let msg = format!("Move to NAS failed: {err}");
        self.progress = None;
        self.last_result_summary = Some((msg.clone(), ToastLevel::Error));
        msg
    }
}

trait NasBrowserClient: Send + Sync {
    fn roots(&self) -> Pin<Box<dyn Future<Output = Result<Vec<String>, String>> + Send>>;
    fn subfolders(
        &self,
        path: String,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<NasFolder>, String>> + Send>>;
}

struct LiveNasBrowserClient;

impl NasBrowserClient for LiveNasBrowserClient {
    fn roots(&self) -> Pin<Box<dyn Future<Output = Result<Vec<String>, String>> + Send>> {
        Box::pin(nas_client::nas_roots())
    }

    fn subfolders(
        &self,
        path: String,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<NasFolder>, String>> + Send>> {
        Box::pin(async move { nas_client::nas_subfolders(&path).await })
    }
}

pub struct NasMoveDialogController {
    services: Arc<CoreServices>,
    sink: ActionSink,
    tokio_rt: Arc<AppTokioRuntime>,
    nas_client: Arc<dyn NasBrowserClient>,
    model: NasMoveModel,
    focus_handle: FocusHandle,
    new_folder_input: Entity<InputState>,
    root_select: Entity<SelectState<SearchableVec<String>>>,
    _subs: Vec<Subscription>,
}

impl NasMoveDialogController {
    fn new(
        services: Arc<CoreServices>,
        sink: ActionSink,
        tokio_rt: Arc<AppTokioRuntime>,
        source_paths: Vec<String>,
        open_root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_client(
            services,
            sink,
            tokio_rt,
            Arc::new(LiveNasBrowserClient),
            source_paths,
            open_root,
            window,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_with_client(
        services: Arc<CoreServices>,
        sink: ActionSink,
        tokio_rt: Arc<AppTokioRuntime>,
        nas_client: Arc<dyn NasBrowserClient>,
        source_paths: Vec<String>,
        open_root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let snap = services.settings.get();
        let model = NasMoveModel::new(
            source_paths,
            open_root,
            &snap.nas.last_folder,
            snap.nas.delete_local,
        );
        let new_folder_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("New folder here"));
        let root_select =
            cx.new(|cx| SelectState::new(SearchableVec::new(Vec::new()), None, window, cx));

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(
            &root_select,
            window,
            |this: &mut Self, _, ev: &SelectEvent<SearchableVec<String>>, window, cx| {
                if let SelectEvent::Confirm(Some(root)) = ev {
                    this.model.folder = Some(root.clone());
                    this.model.subfolders.clear();
                    this.load_subfolders(root.clone(), window, cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &new_folder_input,
            window,
            |this: &mut Self, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.enter_new_folder(window, cx);
                }
            },
        ));

        let mut ctrl = Self {
            services,
            sink,
            tokio_rt,
            nas_client,
            model,
            focus_handle: cx.focus_handle(),
            new_folder_input,
            root_select,
            _subs: subs,
        };
        ctrl.connect_and_load_roots(window, cx);
        ctrl
    }

    fn emit_toast(
        &self,
        message: impl Into<String>,
        level: ToastLevel,
        window: &mut Window,
        cx: &mut App,
    ) {
        (self.sink)(
            ShellViewAction::ShowToast {
                message: message.into(),
                level,
            },
            window,
            cx,
        );
    }

    fn connect_and_load_roots(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let last_folder = self.services.settings.get().nas.last_folder;
        let weak = cx.entity().downgrade();
        let client = Arc::clone(&self.nas_client);
        if let Ok(join) = self
            .tokio_rt
            .spawn_on_tokio(async move { client.roots().await })
        {
            cx.spawn_in(window, async move |_, cx| {
                let res = match join.await {
                    Ok(r) => r,
                    Err(e) => Err(e.to_string()),
                };
                let _ = cx.update(|window, cx| {
                    let target_opt = weak
                        .update(cx, |this, cx| {
                            this.model.apply_roots(res, &last_folder);
                            if let Some(roots) = this.model.roots.clone() {
                                let active = this.model.active_root().map(str::to_string);
                                this.root_select.update(cx, |sel, cx| {
                                    sel.set_items(SearchableVec::new(roots), window, cx);
                                    if let Some(r) = active {
                                        sel.set_selected_value(&r, window, cx);
                                    }
                                });
                            }
                            cx.notify();
                            this.model.folder.clone()
                        })
                        .ok()
                        .flatten();

                    if let Some(folder) = target_opt {
                        let _ = weak.update(cx, |this, cx| {
                            this.load_subfolders(folder, window, cx);
                        });
                    }
                });
            })
            .detach();
        }
    }

    fn load_subfolders(&mut self, folder: String, window: &mut Window, cx: &mut Context<Self>) {
        self.model.loading_folders = true;
        let weak = cx.entity().downgrade();
        let req_folder = folder.clone();
        let client = Arc::clone(&self.nas_client);
        if let Ok(join) = self
            .tokio_rt
            .spawn_on_tokio(async move { client.subfolders(req_folder).await })
        {
            cx.spawn_in(window, async move |_, cx| {
                let res = join.await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if this.model.folder.as_deref() == Some(folder.as_str()) {
                            this.model.loading_folders = false;
                            this.model.subfolders = match res {
                                Ok(Ok(list)) => list,
                                _ => Vec::new(),
                            };
                            cx.notify();
                        }
                    });
                });
            })
            .detach();
        }
    }

    fn select_folder(&mut self, folder: String, window: &mut Window, cx: &mut Context<Self>) {
        self.model.folder = Some(folder.clone());
        self.load_subfolders(folder, window, cx);
        cx.notify();
    }

    fn enter_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pending = self.new_folder_input.read(cx).value().to_string();
        if pending.trim().is_empty() {
            return;
        }
        match self.model.enter_new_folder(&pending) {
            Ok(next_folder) => {
                self.new_folder_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.load_subfolders(next_folder, window, cx);
                cx.notify();
            }
            Err(err) => {
                self.emit_toast(err, ToastLevel::Error, window, cx);
            }
        }
    }

    fn on_move_clicked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.is_busy() || self.model.folder.is_none() || self.model.error.is_some() {
            return;
        }
        let pending = self.new_folder_input.read(cx).value().to_string();
        let target_folder = match self.model.resolve_move_target(&pending) {
            Ok(f) => {
                if !pending.trim().is_empty() {
                    self.new_folder_input
                        .update(cx, |s, cx| s.set_value("", window, cx));
                    self.load_subfolders(f.clone(), window, cx);
                }
                f
            }
            Err(err) => {
                self.emit_toast(err, ToastLevel::Error, window, cx);
                return;
            }
        };

        if self.model.requires_delete_local_confirmation() {
            let count = self.model.source_paths.len();
            let noun = if count == 1 { "file" } else { "files" };
            let target_display = bidi_ltr_path(&target_folder);
            let ctrl = cx.entity().clone();
            window.open_alert_dialog(cx, move |alert, _, _| {
                let ctrl_ok = ctrl.clone();
                let target_ok = target_folder.clone();
                alert
                    .confirm()
                    .centered()
                    .width(px(460.))
                    .title("Confirm Delete Local Files After NAS Upload")
                    .description(format!(
                        "Upload {count} {noun} to {target_display} and permanently delete the local copies from this PC after verified upload?"
                    ))
                    .ok_text(format!("Upload & Delete {count} Local"))
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("Cancel")
                    .on_ok(move |_, window, cx| {
                        ctrl_ok.update(cx, |this, cx| {
                            this.execute_move(target_ok.clone(), window, cx);
                        });
                        true
                    })
            });
        } else {
            self.execute_move(target_folder, window, cx);
        }
    }

    fn execute_move(&mut self, target_folder: String, window: &mut Window, cx: &mut Context<Self>) {
        let delete_local = self.model.delete_local;
        let _ = self.services.settings.patch(serde_json::json!({
            "nas": {
                "lastFolder": target_folder,
                "deleteLocal": delete_local,
            }
        }));

        let paths = self.model.source_paths.clone();
        let total = paths.len();
        self.model.progress = Some(NasMoveProgress {
            done: 0,
            total,
            path: String::new(),
        });
        self.model.last_result_summary = None;
        cx.notify();

        let (prog_tx, prog_rx) = async_channel::bounded::<NasMoveProgress>(64);
        let weak_prog = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            while let Ok(p) = prog_rx.recv().await {
                let ok = cx
                    .update(|_, cx| {
                        weak_prog
                            .update(cx, |this, cx| {
                                this.model.progress = Some(p);
                                cx.notify();
                            })
                            .is_ok()
                    })
                    .unwrap_or(false);
                if !ok {
                    break;
                }
            }
        })
        .detach();

        let db = Arc::clone(&self.services.db);
        let open_root = self.model.open_root.clone();
        let target_for_task = target_folder.clone();
        let weak_done = cx.entity().downgrade();
        let sink = Rc::clone(&self.sink);

        match self.tokio_rt.spawn_on_tokio(async move {
            nas_client::nas_move(
                db,
                open_root,
                paths,
                target_for_task,
                delete_local,
                move |p| {
                    let _ = prog_tx.try_send(p);
                },
            )
            .await
        }) {
            Ok(join) => {
                cx.spawn_in(window, async move |_, cx| {
                    let res = join.await;
                    let _ = cx.update(|window, cx| {
                        let close_now = match res {
                            Ok(Ok(move_res)) => {
                                let (summary, level) = format_nas_move_summary(
                                    delete_local,
                                    &target_folder,
                                    total,
                                    &move_res,
                                );
                                let moved_any = !move_res.moved.is_empty();
                                let had_failures = !move_res.failed.is_empty();
                                let _ = weak_done.update(cx, |this, cx| {
                                    this.model.progress = None;
                                    this.model.last_result_summary = Some((summary.clone(), level));
                                    cx.notify();
                                });
                                sink(
                                    ShellViewAction::ShowToast {
                                        message: summary,
                                        level,
                                    },
                                    window,
                                    cx,
                                );
                                if delete_local && moved_any {
                                    sink(ShellViewAction::ReloadFolder, window, cx);
                                }
                                !had_failures
                            }
                            Ok(Err(err)) => {
                                let msg = format!("Move to NAS failed: {err}");
                                let _ = weak_done.update(cx, |this, cx| {
                                    this.model.progress = None;
                                    this.model.last_result_summary =
                                        Some((msg.clone(), ToastLevel::Error));
                                    cx.notify();
                                });
                                sink(
                                    ShellViewAction::ShowToast {
                                        message: msg,
                                        level: ToastLevel::Error,
                                    },
                                    window,
                                    cx,
                                );
                                false
                            }
                            Err(err) => {
                                let msg = format!("Move to NAS failed: {err}");
                                let _ = weak_done.update(cx, |this, cx| {
                                    this.model.progress = None;
                                    this.model.last_result_summary =
                                        Some((msg.clone(), ToastLevel::Error));
                                    cx.notify();
                                });
                                sink(
                                    ShellViewAction::ShowToast {
                                        message: msg,
                                        level: ToastLevel::Error,
                                    },
                                    window,
                                    cx,
                                );
                                false
                            }
                        };
                        if close_now {
                            window.close_dialog(cx);
                        }
                    });
                })
                .detach();
            }
            Err(err) => {
                let msg = self.model.fail_start(err);
                cx.notify();
                sink(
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

    fn render_body(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.model.is_busy();
        let error = self.model.error.clone();
        let roots = self.model.roots.clone();
        let folder = self.model.folder.clone();
        let at_root = self.model.at_root();
        let subfolders = self.model.subfolders.clone();
        let loading = self.model.loading_folders;
        let progress = self.model.progress.clone();
        let summary = self.model.last_result_summary.clone();

        if let Some(err) = error {
            return div()
                .flex()
                .flex_col()
                .gap_2()
                .py_4()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::ACCENT_RED_TEXT))
                        .child(err),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("Set the server address and password in Settings → NAS Server."),
                )
                .into_any_element();
        }

        let (Some(roots_vec), Some(cur_folder)) = (roots, folder) else {
            return div()
                .py_6()
                .text_xs()
                .text_color(rgb(theme::TEXT_SECONDARY))
                .child("Connecting to the NAS…")
                .into_any_element();
        };

        let segments = split_breadcrumb_segments(&cur_folder);
        let mut breadcrumb_row = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1()
            .overflow_hidden();
        for (ix, seg) in segments.iter().enumerate() {
            if ix > 0 {
                breadcrumb_row = breadcrumb_row.child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("/"),
                );
            }
            breadcrumb_row = breadcrumb_row.child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_PRIMARY))
                    .child(seg.clone()),
            );
        }

        let mut list_box = div()
            .id("nas-move-subfolders")
            .h(px(210.))
            .overflow_y_scrollbar()
            .rounded_lg()
            .border_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .bg(rgb(theme::SOLID_BASE))
            .p_1()
            .flex()
            .flex_col()
            .gap_0p5();

        if loading {
            list_box = list_box.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("Loading…"),
            );
        } else if subfolders.is_empty() {
            list_box = list_box.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("No subfolders — images go into this folder."),
            );
        } else {
            for (ix, sub) in subfolders.into_iter().enumerate() {
                let target = sub.path.clone();
                list_box = list_box.child(
                    div()
                        .id(("nas-sub-row", ix))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(theme::TINT_INFO)))
                        .when(!busy, |this| {
                            this.on_click(cx.listener(move |this, _, window, cx| {
                                this.select_folder(target.clone(), window, cx);
                            }))
                        })
                        .child(
                            Icon::new(AssetIconName::Folder)
                                .xsmall()
                                .text_color(rgb(theme::ACCENT_BLUE_TEXT)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_PRIMARY))
                                .child(sub.name),
                        ),
                );
            }
        }

        let has_new_name = !self.new_folder_input.read(cx).value().trim().is_empty();

        let mut body = div()
            .id("nas-move-root")
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .gap_3()
            // Breadcrumb + Up + Root selector
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("nas-move-up")
                            .xsmall()
                            .secondary()
                            .disabled(at_root || busy)
                            .icon(Icon::new(AssetIconName::ChevronLeft))
                            .label("Up")
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.model.go_up() {
                                    if let Some(f) = this.model.folder.clone() {
                                        this.load_subfolders(f, window, cx);
                                    }
                                    cx.notify();
                                }
                            })),
                    )
                    .child(breadcrumb_row)
                    .when(roots_vec.len() > 1, |this| {
                        this.child(
                            div()
                                .w(px(160.))
                                .child(Select::new(&self.root_select).disabled(busy)),
                        )
                    }),
            )
            .child(list_box)
            // New folder here
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(AssetIconName::FolderPlus)
                            .small()
                            .text_color(rgb(theme::TEXT_MUTED)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.new_folder_input).disabled(busy)),
                    )
                    .child(
                        Button::new("nas-move-open-new")
                            .small()
                            .secondary()
                            .disabled(busy || !has_new_name)
                            .label("Open")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.enter_new_folder(window, cx);
                            })),
                    ),
            );

        if let Some(p) = progress {
            let pct = if p.total == 0 {
                0.0
            } else {
                (p.done as f32 / p.total as f32) * 100.0
            };
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(Progress::new("nas-move-progress").value(pct))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(format!("{} / {}", p.done, p.total)),
                    ),
            );
        }

        if let Some((msg, level)) = summary {
            body = body.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(if level == ToastLevel::Error {
                        rgb(theme::TINT_DANGER)
                    } else {
                        rgb(theme::TINT_SUCCESS)
                    })
                    .text_xs()
                    .text_color(if level == ToastLevel::Error {
                        rgb(theme::ACCENT_RED_TEXT)
                    } else {
                        rgb(theme::ACCENT_GREEN_TEXT)
                    })
                    .child(msg),
            );
        }

        body.into_any_element()
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> DialogFooter {
        let busy = self.model.is_busy();
        let delete_local = self.model.delete_local;
        let can_submit = !busy
            && self.model.folder.is_some()
            && self.model.error.is_none()
            && !self.model.source_paths.is_empty();
        let count = self.model.source_paths.len();
        let verb = if delete_local { "Move" } else { "Copy" };

        let ctrl_del = cx.entity().clone();
        let ctrl_submit = cx.entity().clone();

        DialogFooter::new()
            .w_full()
            .justify_between()
            .child(
                Checkbox::new("nas-move-delete-local")
                    .checked(delete_local)
                    .disabled(busy)
                    .label("Remove from this PC after upload")
                    .on_change(move |checked, _, cx| {
                        ctrl_del.update(cx, |this, cx| {
                            this.model.delete_local = *checked;
                            cx.notify();
                        });
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        DialogClose::new()
                            .trigger(move |b| b.small().disabled(busy).label("Cancel")),
                    )
                    .child(
                        Button::new("nas-move-submit")
                            .small()
                            .primary()
                            .disabled(!can_submit)
                            .label(format!("{verb} {count} here"))
                            .on_click(move |_, window, cx| {
                                ctrl_submit.update(cx, |this, cx| {
                                    this.on_move_clicked(window, cx);
                                });
                            }),
                    ),
            )
    }
}

/// Open the GPUI `NasMoveDialog` via `window.open_dialog`.
///
/// Pre-seeds target paths (e.g. via [`resolve_nas_move_paths`]) and constructs all persistent
/// `InputState` / `SelectState` entities ONCE outside `window.open_dialog`.
pub fn open_nas_move_dialog(
    services: Arc<CoreServices>,
    sink: ActionSink,
    tokio_rt: Arc<AppTokioRuntime>,
    source_paths: Vec<String>,
    open_root: Option<PathBuf>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<NasMoveDialogController> {
    let count = source_paths.len();
    let controller = cx.new(|cx| {
        NasMoveDialogController::new(
            services,
            sink,
            tokio_rt,
            source_paths,
            open_root,
            window,
            cx,
        )
    });
    let initial_focus = Cell::new(true);

    let ctrl_for_dialog = controller.clone();
    window.open_dialog(cx, move |dialog, window, cx| {
        if initial_focus.replace(false) {
            let fh = ctrl_for_dialog.read(cx).focus_handle.clone();
            fh.focus(window, cx);
        }
        let busy = ctrl_for_dialog.read(cx).model.is_busy();
        let body = ctrl_for_dialog.update(cx, |this, cx| this.render_body(window, cx));
        let footer = ctrl_for_dialog.update(cx, |this, cx| this.render_footer(cx));

        let noun = if count == 1 { "image" } else { "images" };
        dialog
            .title(format!("Move to NAS — {count} {noun}"))
            .w(px(580.))
            .centered()
            .close_button(!busy)
            .overlay_closable(!busy)
            .keyboard(!busy)
            .child(body)
            .footer(footer)
    });

    controller
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::{ImageItemDto, ViewMode};
    use comfy_core::nas_client::{NasFailed, NasMoved};

    #[test]
    fn dialog_nas_move_validate_folder_name_blocks_dots_leading_underscore_and_invalid_chars() {
        assert!(validate_folder_name("portraits").is_ok());
        assert!(validate_folder_name("2026-11-30 set").is_ok());

        for bad in [
            "",
            "   ",
            ".",
            "..",
            ".hidden",
            "_Trash",
            "_Keep",
            "foo/bar",
            r"foo\bar",
            "a:b",
            "a*b",
            "a?b",
            "a\"b",
            "a<b",
            "a>b",
            "a|b",
            "bad\nname",
        ] {
            assert!(validate_folder_name(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn dialog_nas_move_at_root_guard_blocks_going_above_root() {
        let mut model = NasMoveModel::new(vec!["C:/a.png".into()], None, "", false);
        model.apply_roots(
            Ok(vec!["/images".into(), "/archive".into()]),
            "/images/day1",
        );
        assert_eq!(model.folder.as_deref(), Some("/images/day1"));
        assert!(!model.at_root());

        assert!(model.go_up());
        assert_eq!(model.folder.as_deref(), Some("/images"));
        assert!(model.at_root());

        // Must refuse going above root (`/`)
        assert!(!model.go_up());
        assert_eq!(model.folder.as_deref(), Some("/images"));

        // New folder validates and auto-applies on resolve_move_target
        assert!(model.resolve_move_target("../escape").is_err());
        assert_eq!(
            model.resolve_move_target("keepers").unwrap(),
            "/images/keepers"
        );
        assert!(!model.at_root());
    }

    #[test]
    fn dialog_nas_move_delete_local_guard_and_path_seeding() {
        let mut lib = LibraryViewModel {
            images: vec![
                ImageItemDto {
                    path: "C:/out/1.png".into(),
                    name: "1.png".into(),
                    mtime: 1,
                    size: 10,
                    width: 64,
                    height: 64,
                    batch_key: 1,
                },
                ImageItemDto {
                    path: "C:/out/2.png".into(),
                    name: "2.png".into(),
                    mtime: 2,
                    size: 10,
                    width: 64,
                    height: 64,
                    batch_key: 1,
                },
                ImageItemDto {
                    path: "C:/out/3.png".into(),
                    name: "3.png".into(),
                    mtime: 3,
                    size: 10,
                    width: 64,
                    height: 64,
                    batch_key: 2,
                },
            ],
            current_index: 2,
            batch_range: Some((0, 1)),
            view_mode: ViewMode::Batch,
            ..Default::default()
        };
        assert_eq!(
            resolve_nas_move_paths(&lib),
            vec!["C:/out/1.png", "C:/out/2.png"]
        );

        lib.checked_indices.insert(2);
        assert_eq!(resolve_nas_move_paths(&lib), vec!["C:/out/3.png"]);

        let mut model = NasMoveModel::new(resolve_nas_move_paths(&lib), None, "/images", true);
        assert!(model.requires_delete_local_confirmation());
        model.delete_local = false;
        assert!(!model.requires_delete_local_confirmation());
    }

    #[test]
    fn dialog_nas_move_partial_failure_summary_formatting() {
        let ok_res = NasMoveResult {
            moved: vec![NasMoved {
                from: "C:/a.png".into(),
                to: "/images/a.png".into(),
            }],
            failed: vec![],
        };
        let (msg, lvl) = format_nas_move_summary(true, "/images", 1, &ok_res);
        assert_eq!(lvl, ToastLevel::Success);
        assert!(msg.contains("Moved 1 image(s) to NAS/images"));

        let partial = NasMoveResult {
            moved: vec![NasMoved {
                from: "C:/a.png".into(),
                to: "/images/a.png".into(),
            }],
            failed: vec![NasFailed {
                path: "C:/b.png".into(),
                error: "timeout".into(),
            }],
        };
        let (msg, lvl) = format_nas_move_summary(false, "/images/day1", 3, &partial);
        assert_eq!(lvl, ToastLevel::Error);
        assert!(msg.contains("Copied 1 of 3 to NAS/day1"));
        assert!(msg.contains("timeout"));
        assert!(msg.contains("1 not tried"));
    }

    #[gpui_kit::test]
    fn nas_move_dialog_root_select_confirm_reloads_subfolders_in_visual_test_context(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use std::sync::Mutex;
        use std::time::Duration;

        struct MockNasClient {
            calls: Mutex<Vec<String>>,
        }
        impl NasBrowserClient for MockNasClient {
            fn roots(&self) -> Pin<Box<dyn Future<Output = Result<Vec<String>, String>> + Send>> {
                Box::pin(async move { Ok(vec!["/images".to_string(), "/archive".to_string()]) })
            }

            fn subfolders(
                &self,
                path: String,
            ) -> Pin<Box<dyn Future<Output = Result<Vec<NasFolder>, String>> + Send>> {
                self.calls.lock().unwrap().push(path.clone());
                Box::pin(async move {
                    let list = match path.as_str() {
                        "/images" => vec![NasFolder {
                            path: "/images/day1".to_string(),
                            name: "day1".to_string(),
                        }],
                        "/archive" => vec![
                            NasFolder {
                                path: "/archive/2026".to_string(),
                                name: "2026".to_string(),
                            },
                            NasFolder {
                                path: "/archive/keep".to_string(),
                                name: "keep".to_string(),
                            },
                        ],
                        _ => Vec::new(),
                    };
                    Ok(list)
                })
            }
        }

        struct Harness {
            ctrl: Entity<NasMoveDialogController>,
        }
        impl gpui_kit::Render for Harness {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let body = self.ctrl.update(cx, |c, cx| c.render_body(window, cx));
                div().size_full().child(body)
            }
        }

        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        cx.update(theme::init_theme);

        let app_dir = tempfile::tempdir().unwrap();
        let core = Arc::new(
            CoreServices::init_in_dir_with_secrets(
                app_dir.path().to_path_buf(),
                false,
                comfy_core::secrets::SecretStore::with_backend(Arc::new(
                    comfy_core::secrets::MemoryKeyringBackend::new(),
                )),
            )
            .unwrap(),
        );
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
        let mock = Arc::new(MockNasClient {
            calls: Mutex::new(Vec::new()),
        });
        let sink: ActionSink = Rc::new(|_, _, _| {});

        let wh = cx.open_window(gpui_kit::size(px(640.), px(520.)), {
            let core = Arc::clone(&core);
            let tokio_rt = Arc::clone(&tokio_rt);
            let mock_dyn: Arc<dyn NasBrowserClient> =
                Arc::clone(&mock) as Arc<dyn NasBrowserClient>;
            move |window, cx| {
                let ctrl = cx.new(|cx| {
                    NasMoveDialogController::new_with_client(
                        core,
                        sink,
                        tokio_rt,
                        mock_dyn,
                        vec!["C:/out/1.png".to_string()],
                        None,
                        window,
                        cx,
                    )
                });
                Harness { ctrl }
            }
        });
        let ctrl = wh.root(cx).unwrap().read_with(cx, |h, _| h.ctrl.clone());
        let mut vcx = gpui_kit::VisualTestContext::from_window(wh.into(), cx);

        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            vcx.run_until_parked();
            let ready = ctrl.read_with(&vcx, |c, _| {
                c.model.roots.is_some()
                    && !c.model.loading_folders
                    && !c.model.subfolders.is_empty()
            });
            if ready {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        ctrl.read_with(&vcx, |c, _| {
            assert_eq!(c.model.folder.as_deref(), Some("/images"));
            assert_eq!(
                c.model
                    .subfolders
                    .iter()
                    .map(|f| f.name.as_str())
                    .collect::<Vec<_>>(),
                vec!["day1"]
            );
        });

        // Switch NAS root via SelectEvent::Confirm on `root_select`
        vcx.update(|_window, cx| {
            let sel = ctrl.read(cx).root_select.clone();
            sel.update(cx, |_, cx| {
                cx.emit(SelectEvent::Confirm(Some("/archive".to_string())));
            });
        });

        let deadline2 = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline2 {
            vcx.run_until_parked();
            let ready = ctrl.read_with(&vcx, |c, _| {
                c.model.folder.as_deref() == Some("/archive")
                    && !c.model.loading_folders
                    && c.model.subfolders.len() == 2
            });
            if ready {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        ctrl.read_with(&vcx, |c, _| {
            assert_eq!(c.model.folder.as_deref(), Some("/archive"));
            assert!(!c.model.loading_folders);
            assert_eq!(
                c.model
                    .subfolders
                    .iter()
                    .map(|f| f.name.as_str())
                    .collect::<Vec<_>>(),
                vec!["2026", "keep"]
            );
        });
        let recorded = mock.calls.lock().unwrap().clone();
        assert_eq!(
            recorded,
            vec!["/images".to_string(), "/archive".to_string()]
        );
    }

    #[test]
    fn nas_move_model_fail_start_clears_busy_progress_and_records_error() {
        let mut model = NasMoveModel::new(vec!["C:/a.png".to_string()], None, "", true);
        model.progress = Some(NasMoveProgress {
            done: 0,
            total: 1,
            path: String::new(),
        });
        assert!(model.is_busy());

        let msg = model.fail_start("runtime shut down");
        assert!(!model.is_busy());
        assert_eq!(msg, "Move to NAS failed: runtime shut down");
        assert_eq!(model.last_result_summary, Some((msg, ToastLevel::Error)));
    }
}
