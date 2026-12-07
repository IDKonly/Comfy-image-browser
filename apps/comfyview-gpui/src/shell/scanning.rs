use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use comfy_core::file_ops;
use comfy_core::paths::{normalize_folder_scope, normalize_path};
use comfy_core::scanner::{self, FolderDelta, ScanEvent};
use comfyview_gpui::{app_state::ToastLevel, prompt_studio, views};
use gpui_kit::{AsyncApp, Context};
use mobile_core::MobileServerStatus;

use super::*;

impl ComfyShellApp {
    pub(super) fn make_scan_host(
        &self,
        scan_gen: u64,
        expected_folder: String,
    ) -> Arc<ShellScannerHost> {
        let tx = self.scan_tx.clone();
        let active_scan_gen = Arc::clone(&self.scan_gen);
        let inner = self.core.make_scanner_host(Some(Arc::new(move |ev| {
            if active_scan_gen.load(Ordering::Acquire) != scan_gen {
                return;
            }
            match &ev {
                ScanEvent::FolderUpdated(res)
                    if !normalize_folder_scope(&res.folder)
                        .eq_ignore_ascii_case(&expected_folder) =>
                {
                    return;
                }
                ScanEvent::FolderDelta(delta)
                    if !normalize_folder_scope(&delta.folder)
                        .eq_ignore_ascii_case(&expected_folder) =>
                {
                    return;
                }
                _ => {}
            }
            let _ = tx.try_send((scan_gen, ev));
        })));
        Arc::new(ShellScannerHost {
            inner,
            scan_gen,
            active_scan_gen: Arc::clone(&self.scan_gen),
        })
    }

    pub(super) fn start_folder_scan(
        &mut self,
        folder: String,
        recursive: bool,
        sort_method: app_state::SortMethod,
        force_reindex: bool,
        cx: &mut Context<Self>,
    ) {
        let scan_gen = self.scan_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let active_scan_gen = Arc::clone(&self.scan_gen);
        let active_scan_gen_bg = Arc::clone(&self.scan_gen);
        let norm_target = normalize_folder_scope(&folder);
        self.pending_auto_workshop_folder = Some(norm_target.clone());
        let host = self.make_scan_host(scan_gen, norm_target);
        let watcher = Arc::clone(&self.core.watcher);
        let tx_err = self.scan_tx.clone();
        let weak_err = cx.entity().downgrade();
        let core_sort = sort_method.to_core();

        let Ok(join) = self.tokio_rt.spawn_on_tokio(async move {
            if active_scan_gen_bg.load(Ordering::Acquire) != scan_gen {
                return Ok(None);
            }
            scanner::scan_directory_impl(
                watcher,
                host,
                folder,
                Some(core_sort),
                Some(recursive),
                Some(force_reindex),
            )
            .await
            .map(Some)
        }) else {
            self.push_toast(
                "Background Tokio runtime unavailable",
                ToastLevel::Error,
                cx,
            );
            return;
        };

        cx.spawn(async move |_, async_cx: &mut AsyncApp| match join.await {
            Ok(Ok(Some(scan_res))) => {
                if active_scan_gen.load(Ordering::Acquire) == scan_gen {
                    let _ = tx_err.try_send((scan_gen, ScanEvent::FolderUpdated(scan_res)));
                }
            }
            Ok(Ok(None)) => {}
            Ok(Err(err)) => {
                if active_scan_gen.load(Ordering::Acquire) == scan_gen {
                    let _ = weak_err.update(async_cx, |app, cx| {
                        app.push_toast(format!("Scan failed: {err}"), ToastLevel::Error, cx);
                    });
                }
            }
            Err(err) => {
                if active_scan_gen.load(Ordering::Acquire) == scan_gen {
                    let _ = weak_err.update(async_cx, |app, cx| {
                        app.push_toast(format!("Scan task failed: {err}"), ToastLevel::Error, cx);
                    });
                }
            }
        })
        .detach();
    }

    pub(super) fn handle_mobile_status(
        &mut self,
        status: MobileServerStatus,
        cx: &mut Context<Self>,
    ) {
        self.mobile_server_error = status.last_error.clone();
        self.debug_panel.mobile_status = status.clone();
        if let Some(err) = status.last_error {
            self.push_toast(format!("Mobile feed failed: {err}"), ToastLevel::Error, cx);
        }
        cx.notify();
    }

    pub(super) fn handle_scan_event(&mut self, event: ScanEvent, cx: &mut Context<Self>) {
        match event {
            ScanEvent::FolderUpdated(res) => {
                if self.is_searching {
                    return;
                }
                let norm_folder = normalize_folder_scope(&res.folder);
                if let Some(active_folder) = self.session.folder_path.as_deref() {
                    if !normalize_folder_scope(active_folder).eq_ignore_ascii_case(&norm_folder) {
                        return;
                    }
                }
                self.completed_folder_scans = self.completed_folder_scans.saturating_add(1);
                let folder_changed = !self.loaded_folder_path.as_deref().is_some_and(|prev| {
                    normalize_folder_scope(prev).eq_ignore_ascii_case(&norm_folder)
                });
                if folder_changed {
                    self.folder_epoch = self.folder_epoch.wrapping_add(1);
                    self.library.checked_indices.clear();
                    self.last_loaded_image_key = None;
                }
                self.loaded_folder_path = Some(norm_folder.clone());
                self.session.folder_path = Some(norm_folder.clone());
                self.session.push_recent_folder(norm_folder.clone());

                let dtos = hydrate_image_dtos(&self.core.db, &res.images);
                let total = dtos.len();
                let saved_pos = self
                    .session
                    .folder_positions
                    .get(&norm_folder.to_lowercase())
                    .cloned();
                let target_index = if total == 0 {
                    0
                } else if let Some(sel) = self.pending_selected_file.take() {
                    let sel_ci = normalize_path(&sel).to_lowercase();
                    dtos.iter()
                        .position(|d| normalize_path(&d.path).to_lowercase() == sel_ci)
                        .unwrap_or(0)
                } else if res.initial_index < total && res.initial_index > 0 {
                    res.initial_index
                } else if let Some(saved_pos) = saved_pos {
                    let saved_ci = normalize_path(&saved_pos.path).to_lowercase();
                    if !saved_ci.is_empty() {
                        dtos.iter()
                            .position(|d| normalize_path(&d.path).to_lowercase() == saved_ci)
                            .unwrap_or_else(|| saved_pos.index.min(total.saturating_sub(1)))
                    } else {
                        saved_pos.index.min(total.saturating_sub(1))
                    }
                } else if !folder_changed && self.library.current_index < total {
                    self.library.current_index
                } else {
                    0
                };

                self.library.images = dtos;
                self.library.current_index = target_index;
                self.library.clamp_current_index();
                if !self.library.images.is_empty() && self.library.current_index > 0 {
                    self.masonry_state
                        .borrow_mut()
                        .request_reveal(Some(self.library.current_index));
                }

                let paths: Vec<String> =
                    self.library.images.iter().map(|i| i.path.clone()).collect();
                self.library.batch_map =
                    views::batch::compute_batch_map_from_db(&self.core.db, &paths).unwrap_or_else(
                        |_| views::batch::compute_batch_map_from_items(&self.library.images),
                    );
                self.library.batch_range = views::batch::batch_range_for_index(
                    &self.library.batch_map,
                    self.library.current_index,
                    self.library.images.len(),
                );

                if let Ok(opts) = scanner::get_filter_options_impl(&self.core.db, &norm_folder) {
                    self.cached_models = opts.models;
                    self.cached_samplers = opts.samplers;
                    self.needs_filter_options_sync = true;
                }

                self.record_current_folder_position();
                self.sync_tool_viewer_context(cx);
                self.persist_session_settings();
                self.sync_mobile_server_from_settings();

                if self.debug_panel_open {
                    self.debug_panel.refresh_from_services(
                        &self.core.app_data_dir,
                        &self.core.db,
                        self.session.folder_path.as_deref(),
                        self.core.mobile_controller.status(),
                    );
                }

                if self.auto_classify_on_scan
                    && self.pending_auto_classify_folder.as_deref() == Some(&norm_folder)
                    && self.index_progress.is_none()
                {
                    self.maybe_run_auto_classify_on_scan(&norm_folder, cx);
                }

                if self.core.settings.get().pipeline.auto_run_on_scan
                    && self.pending_auto_workshop_folder.as_deref() == Some(&norm_folder)
                    && self.index_progress.is_none()
                {
                    self.maybe_run_auto_workshop_on_scan(&norm_folder, cx);
                }

                self.sync_tool_viewer_context(cx);
                self.needs_view_sync = true;
                self.needs_compare_sync = true;
                self.needs_single_load = true;
                cx.notify();
            }
            ScanEvent::FolderDelta(delta) => {
                self.apply_folder_delta(delta, cx);
            }
            ScanEvent::IndexProgress(progress) => {
                if progress.is_indexing {
                    self.index_progress = Some(progress);
                } else {
                    self.index_progress = None;
                    if let Some(folder) = self.session.folder_path.clone() {
                        if self.auto_classify_on_scan
                            && self.pending_auto_classify_folder.as_deref() == Some(&folder)
                        {
                            self.maybe_run_auto_classify_on_scan(&folder, cx);
                        }
                        if self.core.settings.get().pipeline.auto_run_on_scan
                            && self.pending_auto_workshop_folder.as_deref() == Some(&folder)
                        {
                            self.maybe_run_auto_workshop_on_scan(&folder, cx);
                        }
                    }
                }
                cx.notify();
            }
            ScanEvent::MetadataChunkUpdated => {
                if !self.library.images.is_empty() {
                    let paths: Vec<String> =
                        self.library.images.iter().map(|i| i.path.clone()).collect();
                    if let Ok(keys) = self
                        .core
                        .db
                        .read(|conn| conn.get_batch_keys(&paths).map_err(|e| e.to_string()))
                    {
                        for (dto, key) in self.library.images.iter_mut().zip(keys) {
                            dto.batch_key = key as u64;
                        }
                        self.library.batch_map =
                            views::batch::compute_batch_map_from_items(&self.library.images);
                        self.library.batch_range = views::batch::batch_range_for_index(
                            &self.library.batch_map,
                            self.library.current_index,
                            self.library.images.len(),
                        );
                    }
                    if let Some(folder) = self.session.folder_path.as_deref() {
                        if let Ok(opts) = scanner::get_filter_options_impl(&self.core.db, folder) {
                            self.cached_models = opts.models;
                            self.cached_samplers = opts.samplers;
                            self.needs_filter_options_sync = true;
                        }
                    }
                    self.needs_view_sync = true;
                    self.needs_single_load = true;
                    cx.notify();
                }
            }
        }
    }

    pub(super) fn apply_folder_delta(&mut self, delta: FolderDelta, cx: &mut Context<Self>) {
        if self.is_searching {
            return;
        }
        let delta_folder = normalize_folder_scope(&delta.folder);
        let Some(active_folder) = self.session.folder_path.as_deref() else {
            return;
        };
        if !normalize_folder_scope(active_folder).eq_ignore_ascii_case(&delta_folder) {
            return;
        }

        let current_path = self
            .library
            .images
            .get(self.library.current_index)
            .map(|i| normalize_path(&i.path).to_lowercase());
        let checked_paths: HashSet<String> = self
            .library
            .checked_indices
            .iter()
            .filter_map(|&ix| self.library.images.get(ix))
            .map(|i| normalize_path(&i.path).to_lowercase())
            .collect();

        let removed: HashSet<String> = delta
            .removed
            .iter()
            .map(|p| normalize_path(p).to_lowercase())
            .collect();
        let mut next: Vec<ImageItemDto> = self
            .library
            .images
            .iter()
            .filter(|it| !removed.contains(&normalize_path(&it.path).to_lowercase()))
            .cloned()
            .collect();

        let added_infos: Vec<ImageInfo> = delta.added.iter().map(|(_, i)| i.clone()).collect();
        let added_dtos = hydrate_image_dtos(&self.core.db, &added_infos);
        for ((idx, _), dto) in delta.added.into_iter().zip(added_dtos) {
            let at = idx.min(next.len());
            next.insert(at, dto);
        }

        let as_infos: Vec<ImageInfo> = next
            .iter()
            .map(|d| ImageInfo {
                path: d.path.clone(),
                name: d.name.clone(),
                mtime: d.mtime,
                size: d.size,
            })
            .collect();
        if next.len() != delta.total || scanner::listing_checksum(&as_infos) != delta.checksum {
            self.start_folder_scan(
                delta_folder,
                self.session.recursive,
                self.session.sort_method,
                false,
                cx,
            );
            return;
        }

        self.library.images = next;
        self.library.checked_indices.clear();
        for (ix, it) in self.library.images.iter().enumerate() {
            if checked_paths.contains(&normalize_path(&it.path).to_lowercase()) {
                self.library.checked_indices.insert(ix);
            }
        }
        if let Some(ref cp) = current_path {
            if let Some(pos) = self
                .library
                .images
                .iter()
                .position(|it| normalize_path(&it.path).to_lowercase() == *cp)
            {
                self.library.current_index = pos;
            }
        }
        self.library.clamp_current_index();
        if self.record_current_folder_position() {
            self.schedule_persist_session_settings(cx);
        }

        let paths: Vec<String> = self.library.images.iter().map(|i| i.path.clone()).collect();
        self.library.batch_map = views::batch::compute_batch_map_from_db(&self.core.db, &paths)
            .unwrap_or_else(|_| views::batch::compute_batch_map_from_items(&self.library.images));
        self.library.batch_range = views::batch::batch_range_for_index(
            &self.library.batch_map,
            self.library.current_index,
            self.library.images.len(),
        );

        self.sync_tool_viewer_context(cx);
        self.needs_view_sync = true;
        self.needs_compare_sync = true;
        self.needs_single_load = true;
        cx.notify();
    }

    pub(super) fn maybe_run_auto_workshop_on_scan(&mut self, folder: &str, cx: &mut Context<Self>) {
        self.pending_auto_workshop_folder = None;
        let weak_done = cx.entity().downgrade();
        prompt_studio::workshop::trigger_auto_run_workshop_batch(
            Arc::clone(&self.core),
            folder.to_string(),
            move |res, async_cx| {
                let _ = weak_done.update(async_cx, |app, cx| match res {
                    Ok(out) => {
                        let msg = if out.saved_files.is_empty() {
                            format!(
                                "Workshop batch auto-run complete ({} prompt(s))",
                                out.total_lines
                            )
                        } else {
                            format!(
                                "Workshop batch auto-run saved {} file(s) ({} prompt(s))",
                                out.saved_files.len(),
                                out.cleaned_lines
                            )
                        };
                        app.push_toast(msg, ToastLevel::Success, cx);
                    }
                    Err(err) => {
                        app.push_toast(
                            format!("Workshop batch auto-run failed: {err}"),
                            ToastLevel::Error,
                            cx,
                        );
                    }
                });
            },
            cx,
        );
    }

    pub(super) fn maybe_run_auto_classify_on_scan(&mut self, folder: &str, cx: &mut Context<Self>) {
        self.pending_auto_classify_folder = None;
        let db = Arc::clone(&self.core.db);
        let folder_owned = folder.to_string();
        let recursive = self.session.recursive;
        let weak_done = cx.entity().downgrade();

        let bg = cx.background_executor().spawn(async move {
            file_ops::auto_classify(&db, Path::new(&folder_owned), recursive)
        });
        cx.spawn(async move |_, async_cx: &mut AsyncApp| {
            let res = bg.await;
            let _ = weak_done.update(async_cx, |app, cx| match res {
                Ok(out) if out.total_moved > 0 => {
                    app.push_toast(
                        format!("Auto-classified {} image(s)", out.total_moved),
                        ToastLevel::Success,
                        cx,
                    );
                    if let Some(f) = app.session.folder_path.clone() {
                        app.start_folder_scan(
                            f,
                            app.session.recursive,
                            app.session.sort_method,
                            false,
                            cx,
                        );
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    app.push_toast(
                        format!("Auto-classify failed: {err}"),
                        ToastLevel::Error,
                        cx,
                    );
                }
            });
        })
        .detach();
    }
}
