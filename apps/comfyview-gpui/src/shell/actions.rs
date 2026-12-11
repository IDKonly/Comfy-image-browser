use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use comfy_core::file_ops;
use comfy_core::paths::{normalize_folder_scope, normalize_path};
use comfyview_gpui::{
    app_state::{
        ActiveOverlay, FolderActionConfirm, FolderActionKind, ImageToolTab, PromptStudioTab,
        RedoAction, ToastLevel, UndoAction, UndoActionKind, UndoImageEntry, ViewMode,
        ViewerCommand,
    },
    views::{self, ShellViewAction},
    win32_shell,
};
use gpui_kit::component::WindowExt as _;
use gpui_kit::{AsyncApp, ClipboardItem, Context, Window};

use super::*;

impl ComfyShellApp {
    pub(super) fn accept_dropped_paths(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workshop_modal_open = matches!(
            self.active_overlay,
            ActiveOverlay::PromptStudio(PromptStudioTab::Workshop)
        ) && self
            .prompt_studio
            .as_ref()
            .is_some_and(|ps| ps.read(cx).is_workshop_modal_open(cx));

        if !views::dialogs::should_accept_drop_for_overlay(
            window.has_active_dialog(cx),
            &self.active_overlay,
        ) || workshop_modal_open
        {
            self.push_toast(
                "Close the open window to load a dropped folder into the library",
                ToastLevel::Info,
                cx,
            );
            return;
        }

        if matches!(
            self.active_overlay,
            ActiveOverlay::PromptStudio(PromptStudioTab::Workshop)
        ) {
            let ps = self.ensure_prompt_studio(PromptStudioTab::Workshop, window, cx);
            ps.update(cx, |ctrl, cx| {
                ctrl.accept_dropped_paths(paths, false, window, cx);
            });
            return;
        }

        let normalized = win32_shell::normalize_dropped_paths(&paths);
        if normalized.is_empty() {
            return;
        }
        self.last_dropped_paths = normalized.clone();

        let first = &normalized[0];
        if !first.exists() {
            self.push_toast(
                format!("Dropped path not found: {}", first.display()),
                ToastLevel::Error,
                cx,
            );
            return;
        }

        match self.core.prepare_positional_launch(first) {
            PositionalLaunchOutcome::Ready {
                folder,
                selected_file,
                recursive,
                sort_method,
                ..
            } => {
                self.session.sync_from_settings(&self.core.settings.get());
                self.session.folder_path = Some(folder.clone());
                self.session.recursive = recursive;
                self.session.sort_method = app_state::SortMethod::from_core(sort_method);
                self.pending_selected_file = selected_file;
                self.is_searching = false;
                self.search_gen = self.search_gen.wrapping_add(1);
                self.active_similarity_query = None;
                self.pending_auto_classify_folder = Some(folder.clone());
                self.refresh_header_folder_neighbors(Some(&folder), cx);
                self.start_folder_scan(folder, recursive, self.session.sort_method, false, cx);
                self.push_toast(
                    format!("Loading dropped folder ({} item(s))", normalized.len()),
                    ToastLevel::Success,
                    cx,
                );
            }
            PositionalLaunchOutcome::Missing { raw, .. } => {
                self.push_toast(
                    format!("Dropped path missing: {raw}"),
                    ToastLevel::Error,
                    cx,
                );
            }
        }
    }

    pub(super) fn execute_file_move_action(
        &mut self,
        kind: UndoActionKind,
        paths: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.execute_file_move_action_inner(kind, paths, true, cx);
    }

    fn execute_file_move_action_inner(
        &mut self,
        kind: UndoActionKind,
        paths: Vec<String>,
        clear_redo: bool,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() || self.file_op_in_flight {
            return;
        }
        self.file_op_in_flight = true;
        if clear_redo {
            self.redo_stack.clear();
        }
        let target_folder = self.session.folder_path.clone().unwrap_or_default();
        let by_norm_path: HashMap<String, (usize, &ImageItemDto)> = self
            .library
            .images
            .iter()
            .enumerate()
            .map(|(ix, it)| (normalize_path(&it.path).to_lowercase(), (ix, it)))
            .collect();
        let mut snapshot_map: HashMap<String, (usize, ImageItemDto)> =
            HashMap::with_capacity(paths.len());
        for p in &paths {
            let norm = normalize_path(p).to_lowercase();
            if let Some(&(ix, it)) = by_norm_path.get(&norm) {
                snapshot_map.insert(norm, (ix, it.clone()));
            }
        }

        let db = Arc::clone(&self.core.db);
        let paths_bg = paths.clone();
        let bg = cx.background_executor().spawn(async move {
            match kind {
                UndoActionKind::Keep => file_ops::move_to_keep(&db, &paths_bg),
                UndoActionKind::Trash => file_ops::delete_to_trash(&db, &paths_bg),
                UndoActionKind::Move => Err("Unsupported move kind".to_string()),
            }
        });

        let weak_done = cx.entity().downgrade();
        cx.spawn(async move |_, async_cx: &mut AsyncApp| {
            let res = bg.await;
            let _ = weak_done.update(async_cx, |app, cx| {
                app.file_op_in_flight = false;
                match res {
                    Ok(batch) => {
                        let moved_from: HashSet<String> = batch
                            .moved
                            .iter()
                            .map(|m| normalize_path(&m.from).to_lowercase())
                            .collect();

                        let mut undo_items = Vec::new();
                        for m in &batch.moved {
                            if !m.to.is_empty() {
                                let from_ci = normalize_path(&m.from).to_lowercase();
                                if let Some((ix, dto)) = snapshot_map.get(&from_ci) {
                                    undo_items.push(UndoImageEntry {
                                        info: dto.clone(),
                                        index: *ix,
                                        moved_to: m.to.clone(),
                                    });
                                }
                            }
                        }
                        let pushed_undo = !undo_items.is_empty();
                        if pushed_undo {
                            app.undo_stack.push(UndoAction {
                                kind,
                                items: undo_items,
                                target_folder,
                            });
                        }

                        if !moved_from.is_empty() {
                            let prev_index = app.library.current_index;
                            let prev_current_norm = app
                                .library
                                .images
                                .get(prev_index)
                                .map(|i| normalize_path(&i.path).to_lowercase());
                            let removed_before_current = app
                                .library
                                .images
                                .iter()
                                .take(prev_index)
                                .filter(|it| {
                                    moved_from.contains(&normalize_path(&it.path).to_lowercase())
                                })
                                .count();

                            app.library.images.retain(|it| {
                                !moved_from.contains(&normalize_path(&it.path).to_lowercase())
                            });
                            app.library.checked_indices.clear();
                            app.library.selection_anchor = None;

                            if let Some(cp) = prev_current_norm.filter(|p| !moved_from.contains(p))
                            {
                                if let Some(pos) =
                                    app.library.images.iter().position(|it| {
                                        normalize_path(&it.path).to_lowercase() == cp
                                    })
                                {
                                    app.library.current_index = pos;
                                } else {
                                    app.library.current_index =
                                        prev_index.saturating_sub(removed_before_current);
                                }
                            } else {
                                app.library.current_index =
                                    prev_index.saturating_sub(removed_before_current);
                            }
                            app.library.clamp_current_index();
                            if app.record_current_folder_position() {
                                app.schedule_persist_session_settings(cx);
                            }
                            app.library.batch_map =
                                views::batch::compute_batch_map_from_items(&app.library.images);
                            app.library.batch_range = views::batch::batch_range_for_index(
                                &app.library.batch_map,
                                app.library.current_index,
                                app.library.images.len(),
                            );
                            app.needs_view_sync = true;
                            app.needs_compare_sync = true;
                            app.needs_single_load = true;
                            if let Some(f) = app.session.folder_path.clone() {
                                app.refresh_header_folder_neighbors(Some(&f), cx);
                            }
                            app.sync_tool_viewer_context(cx);
                        }

                        if batch.failed.is_empty() {
                            let verb = match kind {
                                UndoActionKind::Keep => "Kept",
                                UndoActionKind::Trash => "Moved to Trash",
                                UndoActionKind::Move => "Moved",
                            };
                            let msg = format!("{verb} {} image(s)", batch.moved.len());
                            if pushed_undo {
                                app.push_undoable_toast(msg, ToastLevel::Success, cx);
                            } else {
                                app.push_toast(msg, ToastLevel::Success, cx);
                            }
                        } else {
                            let msg = format!(
                                "Moved {}, {} failed ({})",
                                batch.moved.len(),
                                batch.failed.len(),
                                batch.failed[0].error
                            );
                            if pushed_undo {
                                app.push_undoable_toast(msg, ToastLevel::Error, cx);
                            } else {
                                app.push_toast(msg, ToastLevel::Error, cx);
                            }
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        app.push_toast(
                            format!("File operation failed: {err}"),
                            ToastLevel::Error,
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn execute_undo_last_move(&mut self, cx: &mut Context<Self>) {
        if self.file_op_in_flight {
            return;
        }
        let Some(action) = self.undo_stack.pop() else {
            return;
        };
        self.file_op_in_flight = true;
        let db = Arc::clone(&self.core.db);
        let action_clone = action.clone();
        let bg = cx.background_executor().spawn(async move {
            let mut restored = Vec::new();
            let mut failed = Vec::new();
            let mut renamed_notes = Vec::new();
            for item in action_clone.items {
                match file_ops::restore_moved(&db, &item.info.path, &item.moved_to) {
                    Ok(actual_path) => {
                        if normalize_path(&actual_path).to_lowercase()
                            != normalize_path(&item.info.path).to_lowercase()
                        {
                            let fname = Path::new(&actual_path)
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_else(|| actual_path.clone());
                            renamed_notes.push(fname);
                        }
                        restored.push((item, actual_path));
                    }
                    Err(err) => failed.push((item, err)),
                }
            }
            (restored, failed, renamed_notes)
        });

        let weak_done = cx.entity().downgrade();
        cx.spawn(async move |_, async_cx: &mut AsyncApp| {
            let (restored, failed, renamed_notes) = bg.await;
            let _ = weak_done.update(async_cx, |app, cx| {
                app.file_op_in_flight = false;
                let restored_count = restored.len();
                let failed_count = failed.len();
                if !failed.is_empty() {
                    let first_err = failed[0].1.clone();
                    let failed_items: Vec<UndoImageEntry> =
                        failed.into_iter().map(|(item, _)| item).collect();
                    app.undo_stack.repush_failed(UndoAction {
                        kind: action.kind,
                        items: failed_items,
                        target_folder: action.target_folder.clone(),
                    });
                    app.push_toast(
                        format!("Undo partially failed ({failed_count} failed: {first_err})"),
                        ToastLevel::Error,
                        cx,
                    );
                }
                if !renamed_notes.is_empty() {
                    app.push_toast(
                        format!(
                            "Restored with collision rename: {}",
                            renamed_notes.join(", ")
                        ),
                        ToastLevel::Info,
                        cx,
                    );
                } else if restored_count > 0 && failed_count == 0 {
                    app.push_toast(
                        format!("Restored {restored_count} image(s)"),
                        ToastLevel::Success,
                        cx,
                    );
                }

                if restored_count > 0 {
                    let restored_paths: Vec<String> =
                        restored.iter().map(|(_, p)| p.clone()).collect();
                    app.redo_stack.push(RedoAction {
                        kind: action.kind,
                        paths: restored_paths.clone(),
                        target_folder: action.target_folder.clone(),
                    });
                    if let Some(first_restored) = restored_paths.first().cloned() {
                        app.pending_selected_file = Some(first_restored);
                    }
                    if app.is_searching {
                        if let Some((sim_path, num_tags)) = app.active_similarity_query.clone() {
                            app.execute_similarity_search(sim_path, num_tags, cx);
                        } else {
                            app.execute_search(
                                app.search_filter.query.clone(),
                                app.search_filter.selected_model.clone(),
                                app.search_filter.selected_sampler.clone(),
                                app.session.sort_method,
                                app.session.recursive,
                                app.search_filter.search_library_folders,
                                cx,
                            );
                        }
                    } else if let Some(folder) = app.session.folder_path.clone() {
                        app.start_folder_scan(
                            folder,
                            app.session.recursive,
                            app.session.sort_method,
                            false,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn execute_redo_last_move(&mut self, cx: &mut Context<Self>) {
        if self.file_op_in_flight {
            return;
        }
        let Some(redo) = self.redo_stack.pop() else {
            return;
        };
        self.execute_file_move_action_inner(redo.kind, redo.paths, false, cx);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn execute_search(
        &mut self,
        query: String,
        model: String,
        sampler: String,
        sort_method: app_state::SortMethod,
        recursive: bool,
        search_library_folders: bool,
        cx: &mut Context<Self>,
    ) {
        self.search_gen = self.search_gen.wrapping_add(1);
        let req_gen = self.search_gen;
        self.active_similarity_query = None;

        let layout_changed =
            self.session.recursive != recursive || self.session.sort_method != sort_method;
        self.session.recursive = recursive;
        self.session.sort_method = sort_method;
        self.search_filter.query = query.clone();
        self.inspector.update(cx, |ins, cx| {
            ins.set_active_search_query(query.clone(), cx);
        });
        self.search_filter.selected_model = model.clone();
        self.search_filter.selected_sampler = sampler.clone();
        self.search_filter.search_library_folders = search_library_folders;
        if layout_changed {
            self.schedule_persist_session_settings(cx);
        }

        let has_criteria = !query.trim().is_empty()
            || !model.is_empty()
            || !sampler.is_empty()
            || search_library_folders;

        if !has_criteria {
            self.is_searching = false;
            self.needs_inspector_clear_sim = true;
            if let Some(folder) = self.session.folder_path.clone() {
                self.start_folder_scan(folder, recursive, sort_method, false, cx);
            } else {
                self.library.images.clear();
                self.library.batch_map.clear();
                self.library.batch_range = None;
                self.needs_view_sync = true;
                self.needs_single_load = true;
                cx.notify();
            }
            return;
        }

        let auth_folders = if search_library_folders {
            let folders = self.core.settings.get().mobile_server.authorized_folders;
            if folders.is_empty() {
                self.is_searching = false;
                self.push_toast(
                    "Add folders in Settings → Library Folders first.",
                    ToastLevel::Info,
                    cx,
                );
                return;
            }
            Some(folders)
        } else {
            None
        };

        let active_folder = self.session.folder_path.clone().unwrap_or_default();
        if active_folder.is_empty() && auth_folders.is_none() {
            return;
        }

        self.is_searching = true;
        let db = Arc::clone(&self.core.db);
        let core_sort = sort_method.to_core();
        let bg = cx.background_executor().spawn(async move {
            let infos = scanner::search_advanced_images_impl(
                &db,
                &active_folder,
                &query,
                &model,
                &sampler,
                core_sort,
                recursive,
                auth_folders,
            )?;
            let dtos = hydrate_image_dtos(&db, &infos);
            let batch_map = views::batch::compute_batch_map_from_items(&dtos);
            Ok::<_, String>((dtos, batch_map))
        });

        let weak_done = cx.entity().downgrade();
        cx.spawn(async move |_, async_cx: &mut AsyncApp| {
            let res = bg.await;
            let _ = weak_done.update(async_cx, |app, cx| {
                if app.search_gen != req_gen {
                    return;
                }
                match res {
                    Ok((dtos, batch_map)) => {
                        let target_index = if let Some(sel) = app.pending_selected_file.take() {
                            let sel_ci = normalize_path(&sel).to_lowercase();
                            dtos.iter()
                                .position(|d| normalize_path(&d.path).to_lowercase() == sel_ci)
                                .unwrap_or(0)
                        } else {
                            0
                        };
                        app.folder_epoch = app.folder_epoch.wrapping_add(1);
                        app.nav_history.clear();
                        app.clear_full_res_prefetch(cx);
                        app.library.images = dtos;
                        app.library.current_index = target_index;
                        app.library.selection_anchor = None;
                        app.library.checked_indices.clear();
                        app.library.batch_map = batch_map;
                        app.library.batch_range = views::batch::batch_range_for_index(
                            &app.library.batch_map,
                            app.library.current_index,
                            app.library.images.len(),
                        );
                        app.needs_view_sync = true;
                        app.needs_compare_sync = true;
                        app.needs_single_load = true;
                        app.sync_tool_viewer_context(cx);
                        cx.notify();
                    }
                    Err(err) => {
                        app.push_toast(format!("Search failed: {err}"), ToastLevel::Error, cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn execute_similarity_search(
        &mut self,
        path: String,
        num_tags: usize,
        cx: &mut Context<Self>,
    ) {
        let auth_folders = self.core.settings.get().mobile_server.authorized_folders;
        if auth_folders.is_empty() {
            self.push_toast(
                "Add folders in Settings → Library Folders first.",
                ToastLevel::Info,
                cx,
            );
            return;
        }
        let was_searching = self.is_searching;
        self.search_gen = self.search_gen.wrapping_add(1);
        let req_gen = self.search_gen;
        self.is_searching = true;
        let query_path = path.clone();

        let db = Arc::clone(&self.core.db);
        let active_folder = self.session.folder_path.clone();
        let bg = cx.background_executor().spawn(async move {
            let sim = scanner::search_similar_impl(
                &db,
                &auth_folders,
                &path,
                num_tags,
                active_folder.as_deref(),
                true,
                |tags| tags,
            )?;
            let dtos = hydrate_image_dtos(&db, &sim.images);
            let batch_map = views::batch::compute_batch_map_from_items(&dtos);
            Ok::<_, String>((dtos, batch_map, sim.matched_tags))
        });

        let weak_done = cx.entity().downgrade();
        cx.spawn(async move |_, async_cx: &mut AsyncApp| {
            let res = bg.await;
            let _ = weak_done.update(async_cx, |app, cx| {
                if app.search_gen != req_gen {
                    return;
                }
                match res {
                    Ok((dtos, batch_map, matched_tags)) => {
                        if dtos.is_empty() {
                            app.is_searching = was_searching;
                            app.inspector.update(cx, |ins, cx| {
                                ins.set_similarity_state(false, num_tags, Vec::new(), cx);
                            });
                            app.push_toast("No similar images found.", ToastLevel::Info, cx);
                            return;
                        }
                        let target_index = if let Some(sel) = app.pending_selected_file.take() {
                            let sel_ci = normalize_path(&sel).to_lowercase();
                            dtos.iter()
                                .position(|d| normalize_path(&d.path).to_lowercase() == sel_ci)
                                .unwrap_or(0)
                        } else {
                            0
                        };
                        app.is_searching = true;
                        app.active_similarity_query = Some((query_path, num_tags));
                        app.folder_epoch = app.folder_epoch.wrapping_add(1);
                        app.nav_history.clear();
                        app.clear_full_res_prefetch(cx);
                        app.library.images = dtos;
                        app.library.current_index = target_index;
                        app.library.selection_anchor = None;
                        app.library.checked_indices.clear();
                        app.library.batch_map = batch_map;
                        app.library.batch_range = views::batch::batch_range_for_index(
                            &app.library.batch_map,
                            app.library.current_index,
                            app.library.images.len(),
                        );
                        app.inspector.update(cx, |ins, cx| {
                            ins.set_similarity_state(true, num_tags, matched_tags, cx);
                        });
                        app.needs_view_sync = true;
                        app.needs_compare_sync = true;
                        app.needs_single_load = true;
                        app.sync_tool_viewer_context(cx);
                        cx.notify();
                    }
                    Err(err) => {
                        app.is_searching = was_searching;
                        app.push_toast(
                            format!("Similarity search failed: {err}"),
                            ToastLevel::Error,
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    fn push_boundary_toast_if_discrete(&mut self, msg: String, cx: &mut Context<Self>) {
        if self.last_keystroke_was_repeat {
            return;
        }
        if self.toasts.items().back().is_some_and(|t| t.message == msg) {
            return;
        }
        self.push_toast(msg, ToastLevel::Info, cx);
    }

    fn navigate_to_index(
        &mut self,
        next_idx: usize,
        push_history: bool,
        reveal: bool,
        cx: &mut Context<Self>,
    ) {
        if next_idx >= self.library.images.len() {
            return;
        }
        if push_history && self.library.current_index != next_idx {
            if self.nav_history.len() >= 50 {
                self.nav_history.remove(0);
            }
            self.nav_history.push(self.library.current_index);
        }
        self.library.current_index = next_idx;
        self.library.selection_anchor = Some(next_idx);
        if reveal {
            self.masonry_state
                .borrow_mut()
                .request_reveal(Some(self.library.current_index));
        }
        self.on_current_image_changed(cx);
        self.notify_grid_views(cx);
    }

    pub(super) fn handle_action(
        &mut self,
        action: ShellViewAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ShellViewAction::SetViewMode(mode) => {
                self.set_view_mode(mode, cx);
            }
            ShellViewAction::SelectImage(idx) => {
                if idx < self.library.images.len() {
                    if self.library.view_mode == ViewMode::Compare {
                        let item = self.library.images[idx].clone();
                        let follow = self.compare_state.read(cx).follow_enabled;
                        self.compare_view.update(cx, |cv, cx| {
                            if follow {
                                cv.assign_slot(0, item.path, item.mtime, cx);
                            } else {
                                let _ = cv.add_to_compare(&item.path, item.mtime, cx);
                            }
                        });
                    }
                    self.navigate_to_index(idx, false, false, cx);
                }
            }
            ShellViewAction::OpenSingleAt(idx) => {
                if idx < self.library.images.len() {
                    self.library.current_index = idx;
                    self.library.selection_anchor = Some(idx);
                }
                self.set_view_mode(ViewMode::Single, cx);
                if !self.library.images.is_empty() {
                    self.masonry_state
                        .borrow_mut()
                        .request_reveal(Some(self.library.current_index));
                }
                self.on_current_image_changed(cx);
            }
            ShellViewAction::NextImage => {
                let len = self.library.images.len();
                if len > 0 {
                    if self.library.current_index + 1 < len {
                        self.navigate_to_index(self.library.current_index + 1, false, true, cx);
                    } else {
                        self.push_boundary_toast_if_discrete(
                            format!("End of list ({len} / {len})"),
                            cx,
                        );
                    }
                }
            }
            ShellViewAction::PrevImage => {
                let len = self.library.images.len();
                if len > 0 {
                    if self.library.current_index > 0 {
                        self.navigate_to_index(self.library.current_index - 1, false, true, cx);
                    } else {
                        self.push_boundary_toast_if_discrete(
                            format!("Start of list (1 / {len})"),
                            cx,
                        );
                    }
                }
            }
            ShellViewAction::RandomImage => {
                let len = self.library.images.len();
                if len > 1 {
                    let next_idx = pseudo_random_index(len, self.library.current_index);
                    self.navigate_to_index(next_idx, true, true, cx);
                }
            }
            ShellViewAction::ReloadFolder => {
                if let Some(folder) = self.session.folder_path.clone() {
                    self.is_searching = false;
                    self.search_gen = self.search_gen.wrapping_add(1);
                    self.active_similarity_query = None;
                    self.needs_inspector_clear_sim = true;
                    self.start_folder_scan(
                        folder,
                        self.session.recursive,
                        self.session.sort_method,
                        false,
                        cx,
                    );
                }
            }
            ShellViewAction::ToggleCheck(idx) => {
                if idx < self.library.images.len() {
                    if !self.library.checked_indices.remove(&idx) {
                        self.library.checked_indices.insert(idx);
                    }
                    self.library.selection_anchor = Some(idx);
                    self.masonry_state.borrow_mut().toggle_checked(idx);
                    self.notify_grid_views(cx);
                }
            }
            ShellViewAction::SelectCheckRange(idx) => {
                let len = self.library.images.len();
                if idx < len {
                    let anchor = self
                        .library
                        .selection_anchor
                        .unwrap_or(self.library.current_index)
                        .min(len - 1);
                    let lo = anchor.min(idx);
                    let hi = anchor.max(idx);
                    {
                        let mut ms = self.masonry_state.borrow_mut();
                        for i in lo..=hi {
                            self.library.checked_indices.insert(i);
                            ms.set_checked(i, true);
                        }
                    }
                    self.library.current_index = idx;
                    if self.library.selection_anchor.is_none() {
                        self.library.selection_anchor = Some(anchor);
                    }
                    self.on_current_image_changed(cx);
                    self.notify_grid_views(cx);
                }
            }
            ShellViewAction::SetAllChecked(checked) => {
                self.library.checked_indices.clear();
                if checked {
                    for ix in 0..self.library.images.len() {
                        self.library.checked_indices.insert(ix);
                    }
                }
                self.masonry_state.borrow_mut().set_all_checked(checked);
                self.notify_grid_views(cx);
            }
            ShellViewAction::SelectBatchRange(range) => {
                self.library.batch_range = range;
                self.masonry_state.borrow_mut().set_batch_range(range);
                cx.notify();
            }
            ShellViewAction::SetColumns(mode, cols) => {
                self.session.set_columns_clamped(mode, cols);
                if self.library.view_mode == mode {
                    self.masonry_state
                        .borrow_mut()
                        .set_cols(self.session.columns_for(mode));
                }
                self.schedule_persist_session_settings(cx);
                self.needs_view_sync = true;
                cx.notify();
            }
            ShellViewAction::SidebarResized { mode, width } => {
                let clamped = views::sidebar::clamp_sidebar_width(width);
                match mode {
                    ViewMode::Batch => self.session.batch_sidebar_width = clamped,
                    _ => self.session.single_sidebar_width = clamped,
                }
                self.schedule_persist_session_settings(cx);
            }
            ShellViewAction::KeepTargets(paths) => {
                self.execute_file_move_action(UndoActionKind::Keep, paths, cx);
            }
            ShellViewAction::TrashTargets(paths) => {
                let permanent = self.is_trash_folder()
                    || paths
                        .iter()
                        .any(|p| file_ops::has_trash_ancestor(Path::new(p)));
                if permanent {
                    let sink = self.action_sink(cx);
                    views::dialogs::confirm_permanent_delete(
                        Arc::clone(&self.core),
                        paths,
                        sink,
                        window,
                        cx,
                    );
                } else {
                    self.execute_file_move_action(UndoActionKind::Trash, paths, cx);
                }
            }
            ShellViewAction::KeepActiveTargets(mode_override) => {
                let mode = mode_override.unwrap_or(self.library.view_mode);
                let paths: Vec<String> = self
                    .library
                    .resolve_action_target_indices_for_mode(mode)
                    .into_iter()
                    .filter_map(|ix| self.library.images.get(ix).map(|it| it.path.clone()))
                    .collect();
                self.handle_action(ShellViewAction::KeepTargets(paths), window, cx);
            }
            ShellViewAction::TrashActiveTargets(mode_override) => {
                let mode = mode_override.unwrap_or(self.library.view_mode);
                let paths: Vec<String> = self
                    .library
                    .resolve_action_target_indices_for_mode(mode)
                    .into_iter()
                    .filter_map(|ix| self.library.images.get(ix).map(|it| it.path.clone()))
                    .collect();
                self.handle_action(ShellViewAction::TrashTargets(paths), window, cx);
            }
            ShellViewAction::UndoLastMove => {
                self.execute_undo_last_move(cx);
            }
            ShellViewAction::RedoLastMove => {
                self.execute_redo_last_move(cx);
            }
            ShellViewAction::CopyImageToClipboard(path) => {
                let weak_done = cx.entity().downgrade();
                let bg = cx.background_executor().spawn(async move {
                    views::context_menu::copy_image_file_to_clipboard(None, Path::new(&path))
                });
                cx.spawn(async move |_, async_cx: &mut AsyncApp| {
                    let res = bg.await;
                    let _ = weak_done.update(async_cx, |app, cx| match res {
                        Ok(()) => {
                            app.push_toast("Copied image to clipboard", ToastLevel::Success, cx);
                        }
                        Err(err) => {
                            app.push_toast(
                                format!("Failed to copy image: {err}"),
                                ToastLevel::Error,
                                cx,
                            );
                        }
                    });
                })
                .detach();
            }
            ShellViewAction::RevealInExplorer(path) => {
                if let Err(err) = reveal_path_in_explorer(&path) {
                    self.push_toast(err, ToastLevel::Error, cx);
                }
            }
            ShellViewAction::CopyText(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.push_toast("Copied to clipboard", ToastLevel::Success, cx);
            }
            ShellViewAction::ApplySearch {
                query,
                model,
                sampler,
                sort_method,
                recursive,
                search_library_folders,
            } => {
                self.execute_search(
                    query,
                    model,
                    sampler,
                    sort_method,
                    recursive,
                    search_library_folders,
                    cx,
                );
            }
            ShellViewAction::ResetFilterModelSampler => {
                self.search_filter.selected_model.clear();
                self.search_filter.selected_sampler.clear();
            }
            ShellViewAction::ClearSearchFilters => {
                self.search_gen = self.search_gen.wrapping_add(1);
                self.active_similarity_query = None;
                self.search_filter.query.clear();
                self.search_filter.selected_model.clear();
                self.search_filter.selected_sampler.clear();
                self.search_filter.search_library_folders = false;
                self.is_searching = false;
                self.library.has_active_filter = false;
                self.needs_inspector_clear_sim = true;
                self.inspector.update(cx, |ins, cx| {
                    ins.set_active_search_query(String::new(), cx);
                });
                self.sidebar.update(cx, |sb, cx| {
                    sb.filter_panel.update(cx, |fp, cx| {
                        fp.reset_ui_inputs(window, cx);
                    });
                });
                if let Some(folder) = self.session.folder_path.clone() {
                    self.start_folder_scan(
                        folder,
                        self.session.recursive,
                        self.session.sort_method,
                        false,
                        cx,
                    );
                }
                cx.notify();
            }
            ShellViewAction::ToggleSearchTag { tag, exclude } => {
                let next_query =
                    views::filter_panel::toggle_query_tag(&self.search_filter.query, &tag, exclude);
                self.search_filter.query = next_query.clone();
                self.inspector.update(cx, |ins, cx| {
                    ins.set_active_search_query(next_query.clone(), cx);
                });
                self.sidebar.update(cx, |sb, cx| {
                    sb.filter_panel.update(cx, |fp, cx| {
                        fp.set_query_external(next_query.clone(), window, cx);
                    });
                });
                if next_query.trim().is_empty() && !self.search_filter.has_criteria() {
                    self.handle_action(ShellViewAction::ClearSearchFilters, window, cx);
                } else {
                    self.execute_search(
                        next_query,
                        self.search_filter.selected_model.clone(),
                        self.search_filter.selected_sampler.clone(),
                        self.session.sort_method,
                        self.session.recursive,
                        self.search_filter.search_library_folders,
                        cx,
                    );
                }
            }
            ShellViewAction::RequestTagSuggestions(prefix) => {
                if let Some(folder) = self.session.folder_path.clone() {
                    let db = Arc::clone(&self.core.db);
                    let rec = self.session.recursive;
                    let sidebar = self.sidebar.clone();
                    let bg = cx.background_executor().spawn(async move {
                        views::filter_panel::fetch_tag_suggestions_sync(&db, &folder, rec, &prefix)
                            .unwrap_or_default()
                    });
                    cx.spawn(async move |_, async_cx: &mut AsyncApp| {
                        let hits = bg.await;
                        async_cx.update(|cx| {
                            sidebar.update(cx, |sb, cx| {
                                sb.filter_panel.update(cx, |fp, cx| {
                                    fp.set_suggestions(hits, cx);
                                });
                            });
                        });
                    })
                    .detach();
                }
            }
            ShellViewAction::ConfirmSaveSearchResults { dest_folder_name } => {
                if let Some(folder) = self.session.folder_path.clone() {
                    let paths: Vec<String> =
                        self.library.images.iter().map(|i| i.path.clone()).collect();
                    let sink = self.action_sink(cx);
                    views::dialogs::confirm_save_search_results(
                        Arc::clone(&self.core),
                        PathBuf::from(&folder),
                        paths,
                        dest_folder_name,
                        sink,
                        window,
                        cx,
                    );
                }
            }
            ShellViewAction::SimilaritySearch { path, num_tags } => {
                self.execute_similarity_search(path, num_tags, cx);
            }
            ShellViewAction::AssignCompareSlot { slot, path } => {
                let mtime = self
                    .library
                    .images
                    .iter()
                    .find(|i| normalize_path(&i.path).eq_ignore_ascii_case(&normalize_path(&path)))
                    .map(|i| i.mtime)
                    .unwrap_or(0);
                self.compare_view.update(cx, |cv, cx| {
                    cv.assign_slot(slot, path, mtime, cx);
                });
                self.sync_compare_labels_in_masonry(cx);
                if self.library.view_mode != ViewMode::Compare {
                    let lbl = ["A", "B", "C", "D"].get(slot).copied().unwrap_or("A");
                    self.push_toast(format!("Added to Compare slot {lbl}"), ToastLevel::Info, cx);
                }
                cx.notify();
            }
            ShellViewAction::ClearCompareSlot(slot) => {
                self.compare_view
                    .update(cx, |cv, cx| cv.clear_slot(slot, cx));
                self.sync_compare_labels_in_masonry(cx);
                cx.notify();
            }
            ShellViewAction::ClearAllCompareSlots => {
                self.compare_view.update(cx, |cv, cx| cv.clear_all(cx));
                self.sync_compare_labels_in_masonry(cx);
                cx.notify();
            }
            ShellViewAction::SwapCompareSlots(_, _) => {
                self.compare_state.update(cx, |cs, cx| cs.rotate_slots(cx));
                self.sync_compare_labels_in_masonry(cx);
                cx.notify();
            }
            ShellViewAction::SetCompareSlotCount(count) => {
                self.compare_state
                    .update(cx, |cs, cx| cs.set_slot_count(count, cx));
                self.sync_compare_labels_in_masonry(cx);
                cx.notify();
            }
            ShellViewAction::ToggleCompareSync => {
                self.compare_state.update(cx, |cs, cx| {
                    cs.sync_view = !cs.sync_view;
                    cx.notify();
                });
            }
            ShellViewAction::FitCompareAll => {
                self.compare_state
                    .update(cx, |cs, cx| cs.reset_all_transforms(cx));
            }
            ShellViewAction::ToggleCompareDiff => {
                self.compare_state.update(cx, |cs, cx| {
                    cs.show_diff = !cs.show_diff;
                    cx.notify();
                });
            }
            ShellViewAction::SetCompareFollow { enabled, scope } => {
                self.compare_view.update(cx, |cv, cx| {
                    if let Some(sc) = scope {
                        cv.set_follow_scope(Some(sc), cx);
                    }
                    cv.set_follow_enabled(enabled, cx);
                });
            }
            ShellViewAction::StartAutoPair {
                left_folder,
                right_folder,
                threshold,
            } => {
                self.compare_view.update(cx, |cv, cx| {
                    cv.start_auto_pair(left_folder, right_folder, Some(threshold), window, cx);
                });
            }
            ShellViewAction::PickPairFolder { .. } => {
                self.compare_view.update(cx, |cv, cx| {
                    cv.pick_pair_folder(window, cx);
                });
            }
            ShellViewAction::StepComparePair(delta) => {
                self.compare_view
                    .update(cx, |cv, cx| cv.step_pair(delta, cx));
                self.sync_compare_labels_in_masonry(cx);
            }
            ShellViewAction::SetCompareThreshold(threshold) => {
                self.compare_view
                    .update(cx, |cv, cx| cv.set_threshold(threshold, window, cx));
            }
            ShellViewAction::RepairCompare => {
                self.compare_view
                    .update(cx, |cv, cx| cv.rerun_pairing(None, window, cx));
            }
            ShellViewAction::ExitComparePairing => {
                self.compare_view.update(cx, |cv, cx| cv.drop_pairing(cx));
            }
            ShellViewAction::SetCompareDiffTab(tab) => {
                self.compare_state
                    .update(cx, |cs, cx| cs.set_diff_tab(tab, cx));
            }
            ShellViewAction::ToggleCompareSharedTags => {
                self.compare_state
                    .update(cx, |cs, cx| cs.toggle_shared_tags(cx));
            }
            ShellViewAction::OpenFolder { path, recursive } => {
                let norm = normalize_folder_scope(&path);
                if !Path::new(&norm).exists() {
                    self.push_toast(format!("Folder not found: {norm}"), ToastLevel::Error, cx);
                    return;
                }
                self.session.folder_path = Some(norm.clone());
                self.session.push_recent_folder(norm.clone());
                self.session.recursive = recursive;
                self.is_searching = false;
                self.search_gen = self.search_gen.wrapping_add(1);
                self.active_similarity_query = None;
                self.needs_inspector_clear_sim = true;
                self.pending_auto_classify_folder = Some(norm.clone());
                self.schedule_persist_session_settings(cx);
                self.sync_mobile_server_from_settings();
                self.refresh_header_folder_neighbors(Some(&norm), cx);
                self.start_folder_scan(norm, recursive, self.session.sort_method, false, cx);
            }
            ShellViewAction::ToggleFavoriteFolder(path) => {
                let norm = normalize_folder_scope(&path);
                let key = norm.to_lowercase();
                if let Some(pos) = self
                    .session
                    .favorite_folders
                    .iter()
                    .position(|f| normalize_folder_scope(f).to_lowercase() == key)
                {
                    self.session.favorite_folders.remove(pos);
                } else if !norm.is_empty() {
                    self.session.favorite_folders.insert(0, norm);
                }
                self.schedule_persist_session_settings(cx);
                cx.notify();
            }
            ShellViewAction::OpenOverlay(overlay) => match overlay {
                ActiveOverlay::Settings => {
                    self.open_settings_dialog(window, cx);
                }
                ActiveOverlay::OpenFolder => {
                    self.open_folder_picker_dialog(window, cx);
                }
                ActiveOverlay::NasMove => {
                    let paths = views::nas_move_dialog::resolve_nas_move_paths(&self.library);
                    self.open_nas_move_modal(paths, window, cx);
                }
                ActiveOverlay::Confirm(FolderActionConfirm::MoveToNas(plan)) => {
                    let paths = if plan.source_paths.is_empty() {
                        views::nas_move_dialog::resolve_nas_move_paths(&self.library)
                    } else {
                        plan.source_paths
                    };
                    self.open_nas_move_modal(paths, window, cx);
                }
                ActiveOverlay::Confirm(FolderActionConfirm::AutoClassify(_)) => {
                    self.handle_action(
                        ShellViewAction::TriggerFolderAction(FolderActionKind::AutoClassify),
                        window,
                        cx,
                    );
                }
                ActiveOverlay::Confirm(FolderActionConfirm::MoveNsfw(_)) => {
                    self.handle_action(
                        ShellViewAction::TriggerFolderAction(FolderActionKind::MoveNsfw),
                        window,
                        cx,
                    );
                }
                ActiveOverlay::PromptStudio(tab) => {
                    let _ = self.ensure_prompt_studio(tab, window, cx);
                    self.open_overlay(ActiveOverlay::PromptStudio(tab), cx);
                }
                ActiveOverlay::TagRefiner => {
                    let image_path = self
                        .library
                        .images
                        .get(self.library.current_index)
                        .map(|it| it.path.clone());
                    let prompt = self
                        .library
                        .current_metadata
                        .as_ref()
                        .and_then(|m| m.prompt.clone())
                        .or_else(|| {
                            image_path.as_deref().and_then(|p| {
                                let norm = normalize_path(p);
                                self.core
                                    .db
                                    .read(|db| db.get_metadata(&norm).map_err(|e| e.to_string()))
                                    .ok()
                                    .flatten()
                                    .and_then(|m| m.prompt)
                                    .or_else(|| {
                                        metadata::extract_metadata(&norm)
                                            .ok()
                                            .and_then(|ex| ex.metadata.prompt)
                                    })
                            })
                        })
                        .unwrap_or_default();
                    let _ = self.ensure_tag_refiner(image_path, prompt, window, cx);
                    self.open_overlay(ActiveOverlay::TagRefiner, cx);
                }
                ActiveOverlay::ImageTools(tab) => {
                    let _ = self.ensure_image_tools(tab, false, window, cx);
                    self.open_overlay(ActiveOverlay::ImageTools(tab), cx);
                }
                other => {
                    self.open_overlay(other, cx);
                }
            },
            ShellViewAction::OpenBatchCropFromSingle => {
                let _ = self.ensure_image_tools(ImageToolTab::BatchCrop, true, window, cx);
                self.open_overlay(ActiveOverlay::ImageTools(ImageToolTab::BatchCrop), cx);
            }
            ShellViewAction::CloseOverlay => {
                self.close_overlay(cx);
            }
            ShellViewAction::TriggerFolderAction(kind) => {
                self.set_folder_menu_open(false, cx);
                let Some(folder) = self.session.folder_path.clone() else {
                    self.push_toast("Open a folder first.", ToastLevel::Info, cx);
                    return;
                };
                let sink = self.action_sink(cx);
                match kind {
                    FolderActionKind::AutoClassify => {
                        let weak_flag = cx.entity().downgrade();
                        let on_enable: views::BoolWindowCallback =
                            Rc::new(move |enabled, _window, cx| {
                                let _ = weak_flag.update(cx, |app, _| {
                                    app.auto_classify_on_scan = enabled;
                                });
                            });
                        views::dialogs::confirm_auto_classify(
                            Arc::clone(&self.core),
                            folder,
                            self.session.recursive,
                            self.auto_classify_on_scan,
                            sink,
                            Some(on_enable),
                            window,
                            cx,
                        );
                    }
                    FolderActionKind::MoveNsfw => {
                        let nsfw_tags = self.core.settings.get().mobile_server.nsfw_tags;
                        views::dialogs::confirm_move_nsfw(
                            Arc::clone(&self.core),
                            folder,
                            self.session.recursive,
                            nsfw_tags,
                            sink,
                            window,
                            cx,
                        );
                    }
                    FolderActionKind::MoveToNas => {
                        let paths = views::nas_move_dialog::resolve_nas_move_paths(&self.library);
                        self.open_nas_move_modal(paths, window, cx);
                    }
                }
            }
            ShellViewAction::ConfirmAutoClassify { .. }
            | ShellViewAction::ConfirmMoveNsfw { .. }
            | ShellViewAction::StartNasMove(_) => {}
            ShellViewAction::SaveSettings { settings, .. } => {
                self.shortcuts = ShortcutsConfig::from_core(&settings.viewer.shortcuts);
                self.session.sync_from_settings(&settings);
                self.nsfw_tags_configured = !settings.mobile_server.nsfw_tags.is_empty();
                let auth_folders = settings.mobile_server.authorized_folders.clone();
                let search_lib = self.search_filter.search_library_folders;
                let cur_item = self.library.images.get(self.library.current_index).cloned();
                let cur_meta = self.library.current_metadata.clone();
                let collapsed = self.session.inspector_collapsed;
                self.inspector.update(cx, |ins, cx| {
                    ins.collapsed = collapsed;
                    ins.sync_metadata(
                        cur_item.as_ref(),
                        cur_meta.as_ref(),
                        auth_folders,
                        search_lib,
                        cx,
                    );
                });
                if let Some(ps) = self.prompt_studio.clone() {
                    ps.update(cx, |p, cx| p.sync_workshop_filter(window, cx));
                }
                self.needs_view_sync = true;
                cx.notify();
            }
            ShellViewAction::ForgetNasMapping => {
                let _ = self.core.settings.update_nas_mapping(
                    self.core.settings.get().nas.url,
                    String::new(),
                    String::new(),
                );
                cx.notify();
            }
            ShellViewAction::SetFolderMenuOpen(open) => {
                self.set_folder_menu_open(open, cx);
            }
            ShellViewAction::ToggleInspector => {
                self.session.inspector_collapsed = !self.session.inspector_collapsed;
                let collapsed = self.session.inspector_collapsed;
                self.inspector.update(cx, |ins, cx| {
                    ins.collapsed = collapsed;
                    cx.notify();
                });
                self.schedule_persist_session_settings(cx);
                cx.notify();
            }
            ShellViewAction::ToggleDebugPanel => {
                self.set_debug_panel_open(!self.debug_panel_open, cx);
            }
            ShellViewAction::RefreshDebugLogs => {
                self.debug_panel.refresh_from_services(
                    &self.core.app_data_dir,
                    &self.core.db,
                    self.session.folder_path.as_deref(),
                    self.core.mobile_controller.status(),
                );
                cx.notify();
            }
            ShellViewAction::ConfirmInitializeDatabase => {
                self.search_gen = self.search_gen.wrapping_add(1);
                self.active_similarity_query = None;
                self.library.batch_map.clear();
                self.library.batch_range = None;
                self.library.current_metadata = None;
                self.debug_panel.refresh_from_services(
                    &self.core.app_data_dir,
                    &self.core.db,
                    self.session.folder_path.as_deref(),
                    self.core.mobile_controller.status(),
                );
                if let Some(folder) = self.session.folder_path.clone() {
                    self.start_folder_scan(
                        folder,
                        self.session.recursive,
                        self.session.sort_method,
                        true,
                        cx,
                    );
                }
                cx.notify();
            }
            ShellViewAction::DismissToast(id) => {
                self.toasts.dismiss(id);
                cx.notify();
            }
            ShellViewAction::OpenContextMenu { target, position } => {
                let is_trash_folder = self.is_trash_folder()
                    || file_ops::has_trash_ancestor(Path::new(target.path()));
                let (compare_target_slot, nas_move_paths) = {
                    let cs = self.compare_state.read(cx);
                    let slot_paths: Vec<Option<String>> = cs
                        .slots
                        .iter()
                        .map(|o| o.as_ref().map(|d| d.path.clone()))
                        .collect();
                    let slot = views::context_menu::resolve_compare_target_slot(
                        &slot_paths,
                        cs.slot_count,
                        cs.active_slot,
                    );
                    let nas = views::context_menu::resolve_nas_move_paths(
                        target.path(),
                        &self.library.images,
                        &self.library.checked_indices,
                    );
                    (slot, nas)
                };
                let sink = self.action_sink(cx);
                self.context_menu.open(
                    views::context_menu::ContextMenuOpenParams {
                        target,
                        position,
                        compare_target_slot,
                        nas_move_paths,
                        is_trash_folder,
                    },
                    sink,
                    window,
                    cx,
                    |app, cx| app.context_menu.close(cx),
                );
            }
            ShellViewAction::CloseContextMenu => {
                self.context_menu.close(cx);
            }
            ShellViewAction::OpenExternalUrl(url) => {
                if let Err(err) = views::inspector::open_external_url(&url) {
                    self.push_toast(err, ToastLevel::Error, cx);
                }
            }
            ShellViewAction::ShowToast { message, level } => {
                self.push_toast(message, level, cx);
            }
            ShellViewAction::DropPaths(paths) => {
                self.accept_dropped_paths(paths, window, cx);
            }
        }
    }

    pub(super) fn open_settings_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sink = self.action_sink(cx);
        let weak_flag = cx.entity().downgrade();
        let on_auto: views::BoolWindowCallback = Rc::new(move |enabled, _, cx| {
            let _ = weak_flag.update(cx, |app, _| {
                app.auto_classify_on_scan = enabled;
            });
        });
        views::settings_modal::open_settings_modal(
            Arc::clone(&self.core),
            sink,
            views::settings_modal::SettingsModalOptions {
                tokio_rt: Some(Arc::clone(&self.tokio_rt)),
                mobile_status_tx: Some(self.mobile_status_tx.clone()),
                mobile_server_error: self.mobile_server_error.clone(),
                auto_classify_on_scan: self.auto_classify_on_scan,
                on_auto_classify_on_scan_change: Some(on_auto),
                ime_active_flag: Some(Arc::clone(&self.ime_active_flag)),
                hwnd: self.hwnd,
            },
            window,
            cx,
        );
    }

    pub(super) fn open_nas_move_modal(
        &mut self,
        source_paths: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if source_paths.is_empty() {
            self.push_toast("Select images to move to NAS first.", ToastLevel::Info, cx);
            return;
        }
        let sink = self.action_sink(cx);
        let open_root = self.session.folder_path.as_deref().map(PathBuf::from);
        views::nas_move_dialog::open_nas_move_dialog(
            Arc::clone(&self.core),
            sink,
            Arc::clone(&self.tokio_rt),
            source_paths,
            open_root,
            window,
            cx,
        );
    }

    fn open_folder_picker_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sink = self.action_sink(cx);
        views::open_folder_dialog::open_folder_dialog_at(
            Arc::clone(&self.core),
            sink,
            Arc::clone(&self.tokio_rt),
            self.session.folder_path.clone(),
            Some(self.session.recursive),
            window,
            cx,
        );
    }

    pub(super) fn dispatch_command(
        &mut self,
        cmd: ViewerCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match cmd {
            ViewerCommand::ToggleDebugPanel => {
                self.set_debug_panel_open(!self.debug_panel_open, cx);
                true
            }
            ViewerCommand::EscapeTopLayer => {
                if window.has_focused_input(cx) {
                    self.focus_handle.focus(window, cx);
                    return true;
                }
                match &self.active_overlay {
                    ActiveOverlay::TagRefiner => {
                        let handled = self
                            .tag_refiner
                            .as_ref()
                            .is_some_and(|tr| tr.update(cx, |t, cx| t.handle_escape(window, cx)));
                        if handled {
                            return true;
                        }
                    }
                    ActiveOverlay::PromptStudio(_) => {
                        let handled = self
                            .prompt_studio
                            .as_ref()
                            .is_some_and(|ps| ps.update(cx, |p, cx| p.handle_escape(window, cx)));
                        if handled {
                            return true;
                        }
                    }
                    ActiveOverlay::ImageTools(_) => {
                        let handled = self
                            .image_tools
                            .as_ref()
                            .is_some_and(|it| it.update(cx, |p, cx| p.handle_escape(window, cx)));
                        if handled {
                            return true;
                        }
                    }
                    _ => {}
                }
                if self.folder_menu_open {
                    self.set_folder_menu_open(false, cx);
                    true
                } else if self.active_overlay != ActiveOverlay::None {
                    self.close_overlay(cx);
                    true
                } else if self.debug_panel_open {
                    self.set_debug_panel_open(false, cx);
                    true
                } else {
                    false
                }
            }
            ViewerCommand::ToggleBatchView => {
                let next = if self.library.view_mode == ViewMode::Batch {
                    ViewMode::Single
                } else {
                    ViewMode::Batch
                };
                self.set_view_mode(next, cx);
                true
            }
            ViewerCommand::ToggleTriageView => {
                let next = if self.library.view_mode == ViewMode::Triage {
                    ViewMode::Single
                } else {
                    ViewMode::Triage
                };
                self.set_view_mode(next, cx);
                true
            }
            ViewerCommand::ToggleCompareView => {
                let next = if self.library.view_mode == ViewMode::Compare {
                    ViewMode::Single
                } else {
                    ViewMode::Compare
                };
                self.set_view_mode(next, cx);
                true
            }
            ViewerCommand::FocusSearch => {
                if matches!(self.library.view_mode, ViewMode::Triage | ViewMode::Compare) {
                    self.set_view_mode(ViewMode::Single, cx);
                }
                let fp = self.sidebar.read(cx).filter_panel.clone();
                fp.update(cx, |fp, cx| fp.focus_search(window, cx));
                true
            }
            ViewerCommand::UndoLastMove => {
                self.handle_action(ShellViewAction::UndoLastMove, window, cx);
                true
            }
            ViewerCommand::RedoLastMove => {
                self.handle_action(ShellViewAction::RedoLastMove, window, cx);
                true
            }
            ViewerCommand::SelectAllImages => {
                self.handle_action(ShellViewAction::SetAllChecked(true), window, cx);
                true
            }
            ViewerCommand::ClearCheckedImages => {
                self.handle_action(ShellViewAction::SetAllChecked(false), window, cx);
                true
            }
            ViewerCommand::PrevRow => {
                let cols = self.session.columns_for(self.library.view_mode).max(1);
                if !self.library.images.is_empty() {
                    let next = self.library.current_index.saturating_sub(cols);
                    self.navigate_to_index(next, false, true, cx);
                }
                true
            }
            ViewerCommand::NextRow => {
                let cols = self.session.columns_for(self.library.view_mode).max(1);
                let len = self.library.images.len();
                if len > 0 {
                    let next = (self.library.current_index + cols).min(len - 1);
                    self.navigate_to_index(next, false, true, cx);
                }
                true
            }
            ViewerCommand::FirstImage => {
                if !self.library.images.is_empty() {
                    self.navigate_to_index(0, false, true, cx);
                }
                true
            }
            ViewerCommand::LastImage => {
                let len = self.library.images.len();
                if len > 0 {
                    self.navigate_to_index(len - 1, false, true, cx);
                }
                true
            }
            ViewerCommand::PageUpImages => {
                let step = self.session.columns_for(self.library.view_mode).max(1) * 4;
                if !self.library.images.is_empty() {
                    let next = self.library.current_index.saturating_sub(step);
                    self.navigate_to_index(next, false, true, cx);
                }
                true
            }
            ViewerCommand::PageDownImages => {
                let step = self.session.columns_for(self.library.view_mode).max(1) * 4;
                let len = self.library.images.len();
                if len > 0 {
                    let next = (self.library.current_index + step).min(len - 1);
                    self.navigate_to_index(next, false, true, cx);
                }
                true
            }
            ViewerCommand::NavigateBack => {
                while let Some(prev_idx) = self.nav_history.pop() {
                    if prev_idx < self.library.images.len()
                        && prev_idx != self.library.current_index
                    {
                        self.navigate_to_index(prev_idx, false, true, cx);
                        break;
                    }
                }
                true
            }
            ViewerCommand::OpenFolderDialog => {
                self.open_folder_picker_dialog(window, cx);
                true
            }
            ViewerCommand::ToggleInspector => {
                self.handle_action(ShellViewAction::ToggleInspector, window, cx);
                true
            }
            ViewerCommand::OpenParentFolder => {
                if let Some(parent) = self
                    .session
                    .folder_path
                    .as_deref()
                    .and_then(views::parent_folder_scope)
                {
                    self.handle_action(
                        ShellViewAction::OpenFolder {
                            path: parent,
                            recursive: self.session.recursive,
                        },
                        window,
                        cx,
                    );
                }
                true
            }
            ViewerCommand::NextImage => {
                self.handle_action(ShellViewAction::NextImage, window, cx);
                true
            }
            ViewerCommand::PrevImage => {
                self.handle_action(ShellViewAction::PrevImage, window, cx);
                true
            }
            ViewerCommand::KeepImage => {
                let targets = self.resolve_current_action_targets();
                self.handle_action(ShellViewAction::KeepTargets(targets), window, cx);
                true
            }
            ViewerCommand::TrashOrDelete => {
                let targets = self.resolve_current_action_targets();
                self.handle_action(ShellViewAction::TrashTargets(targets), window, cx);
                true
            }
            ViewerCommand::ToggleCheck => {
                if self.library.current_index < self.library.images.len() {
                    self.handle_action(
                        ShellViewAction::ToggleCheck(self.library.current_index),
                        window,
                        cx,
                    );
                }
                true
            }
            ViewerCommand::RandomImage => {
                self.handle_action(ShellViewAction::RandomImage, window, cx);
                true
            }
            ViewerCommand::ReloadFolder => {
                self.handle_action(ShellViewAction::ReloadFolder, window, cx);
                true
            }
        }
    }
}
