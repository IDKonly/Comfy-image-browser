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
                let req_scan_gen = self.scan_gen.load(Ordering::Acquire);
                let db = Arc::clone(&self.core.db);
                let images_raw = res.images;
                let initial_index = res.initial_index;
                let folder_bg = norm_folder.clone();

                let bg = cx.background_executor().spawn(async move {
                    let dtos = hydrate_image_dtos(&db, &images_raw);
                    let batch_map = views::batch::compute_batch_map_from_items(&dtos);
                    let filter_opts = scanner::get_filter_options_impl(&db, &folder_bg).ok();
                    (dtos, batch_map, filter_opts)
                });

                let weak_done = cx.entity().downgrade();
                cx.spawn(async move |_, async_cx: &mut AsyncApp| {
                    let (dtos, batch_map, filter_opts) = bg.await;
                    let _ = weak_done.update(async_cx, |app, cx| {
                        if app.scan_gen.load(Ordering::Acquire) != req_scan_gen || app.is_searching
                        {
                            return;
                        }
                        if let Some(active_folder) = app.session.folder_path.as_deref() {
                            if !normalize_folder_scope(active_folder)
                                .eq_ignore_ascii_case(&norm_folder)
                            {
                                return;
                            }
                        }

                        let folder_changed =
                            !app.loaded_folder_path.as_deref().is_some_and(|prev| {
                                normalize_folder_scope(prev).eq_ignore_ascii_case(&norm_folder)
                            });
                        if folder_changed {
                            app.folder_epoch = app.folder_epoch.wrapping_add(1);
                            app.library.checked_indices.clear();
                            app.library.selection_anchor = None;
                            app.nav_history.clear();
                            app.clear_full_res_prefetch(cx);
                            app.last_loaded_image_key = None;
                        }
                        app.loaded_folder_path = Some(norm_folder.clone());
                        app.session.folder_path = Some(norm_folder.clone());
                        app.session.push_recent_folder(norm_folder.clone());

                        let total = dtos.len();
                        let saved_pos = app
                            .session
                            .folder_positions
                            .get(&norm_folder.to_lowercase())
                            .cloned();
                        let target_index = if total == 0 {
                            0
                        } else if let Some(sel) = app.pending_selected_file.take() {
                            let sel_ci = normalize_path(&sel).to_lowercase();
                            dtos.iter()
                                .position(|d| normalize_path(&d.path).to_lowercase() == sel_ci)
                                .unwrap_or(0)
                        } else if initial_index < total && initial_index > 0 {
                            initial_index
                        } else if let Some(saved_pos) = saved_pos {
                            let saved_ci = normalize_path(&saved_pos.path).to_lowercase();
                            if !saved_ci.is_empty() {
                                dtos.iter()
                                    .position(|d| {
                                        normalize_path(&d.path).to_lowercase() == saved_ci
                                    })
                                    .unwrap_or_else(|| saved_pos.index.min(total.saturating_sub(1)))
                            } else {
                                saved_pos.index.min(total.saturating_sub(1))
                            }
                        } else if !folder_changed && app.library.current_index < total {
                            app.library.current_index
                        } else {
                            0
                        };

                        app.library.images = dtos;
                        app.library.current_index = target_index;
                        app.library.clamp_current_index();
                        if !app.library.images.is_empty() && app.library.current_index > 0 {
                            app.masonry_state
                                .borrow_mut()
                                .request_reveal(Some(app.library.current_index));
                        }

                        app.library.batch_map = batch_map;
                        app.library.batch_range = views::batch::batch_range_for_index(
                            &app.library.batch_map,
                            app.library.current_index,
                            app.library.images.len(),
                        );

                        if let Some(opts) = filter_opts {
                            app.cached_models = opts.models;
                            app.cached_samplers = opts.samplers;
                            app.needs_filter_options_sync = true;
                        }

                        app.record_current_folder_position();
                        app.schedule_persist_session_settings(cx);
                        app.sync_mobile_server_from_settings();

                        if app.debug_panel_open {
                            app.debug_panel.refresh_from_services(
                                &app.core.app_data_dir,
                                &app.core.db,
                                app.session.folder_path.as_deref(),
                                app.core.mobile_controller.status(),
                            );
                        }

                        if app.auto_classify_on_scan
                            && app.pending_auto_classify_folder.as_deref() == Some(&norm_folder)
                            && app.index_progress.is_none()
                        {
                            app.maybe_run_auto_classify_on_scan(&norm_folder, cx);
                        }

                        if app.core.settings.get().pipeline.auto_run_on_scan
                            && app.pending_auto_workshop_folder.as_deref() == Some(&norm_folder)
                            && app.index_progress.is_none()
                        {
                            app.maybe_run_auto_workshop_on_scan(&norm_folder, cx);
                        }

                        if folder_changed
                            || (app.header_subfolders.is_empty()
                                && app.header_sibling_folders.is_empty())
                        {
                            app.refresh_header_folder_neighbors(Some(&norm_folder), cx);
                        }
                        app.sync_tool_viewer_context(cx);
                        app.needs_view_sync = true;
                        app.needs_compare_sync = true;
                        app.needs_single_load = true;
                        app.completed_folder_scans = app.completed_folder_scans.saturating_add(1);
                        cx.notify();
                    });
                })
                .detach();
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
                self.spawn_coalesced_metadata_chunk_refresh(cx);
            }
        }
    }

    fn spawn_coalesced_metadata_chunk_refresh(&mut self, cx: &mut Context<Self>) {
        if self.library.images.is_empty() {
            return;
        }
        if self.metadata_chunk_in_flight {
            self.metadata_chunk_pending = true;
            return;
        }
        self.metadata_chunk_in_flight = true;
        self.metadata_chunk_pending = false;
        let req_scan_gen = self.scan_gen.load(Ordering::Acquire);
        let paths: Vec<String> = self.library.images.iter().map(|i| i.path.clone()).collect();
        let folder_opt = self.session.folder_path.clone();
        let db = Arc::clone(&self.core.db);

        let bg = cx.background_executor().spawn(async move {
            let meta = db
                .read(|conn| {
                    conn.get_image_layout_meta(&paths)
                        .map_err(|e| e.to_string())
                })
                .ok();
            let opts = folder_opt
                .as_deref()
                .and_then(|f| scanner::get_filter_options_impl(&db, f).ok());
            (paths, meta, opts)
        });

        let weak_done = cx.entity().downgrade();
        cx.spawn(async move |_, async_cx: &mut AsyncApp| {
            let (queried_paths, meta_opt, opts_opt) = bg.await;
            let _ = weak_done.update(async_cx, |app, cx| {
                app.metadata_chunk_in_flight = false;
                if app.scan_gen.load(Ordering::Acquire) == req_scan_gen {
                    if let Some(meta_rows) = meta_opt {
                        let mut ms = app.masonry_state.borrow_mut();
                        for (ix, (path, (bkey, w, h))) in
                            queried_paths.iter().zip(meta_rows).enumerate()
                        {
                            if let Some(dto) = app.library.images.get_mut(ix) {
                                if &dto.path == path {
                                    dto.batch_key = bkey as u64;
                                    if dto.width == 0 && w > 0 {
                                        dto.width = w;
                                    }
                                    if dto.height == 0 && h > 0 {
                                        dto.height = h;
                                    }
                                }
                            }
                            if let Some(m_item) = ms.items.get_mut(ix) {
                                if &m_item.path == path {
                                    m_item.batch_key = bkey as u64;
                                    if (m_item.width == 0 || m_item.height == 0) && w > 0 && h > 0 {
                                        ms.set_item_dims(ix, w, h);
                                    }
                                }
                            }
                        }
                        app.library.batch_map =
                            views::batch::compute_batch_map_from_items(&app.library.images);
                        app.library.batch_range = views::batch::batch_range_for_index(
                            &app.library.batch_map,
                            app.library.current_index,
                            app.library.images.len(),
                        );
                        ms.set_batch_range(app.library.batch_range);
                    }
                    if let Some(opts) = opts_opt {
                        app.cached_models = opts.models;
                        app.cached_samplers = opts.samplers;
                        app.needs_filter_options_sync = true;
                    }
                    if app.library.current_metadata.is_none() {
                        app.needs_single_load = true;
                    }
                    app.notify_grid_views(cx);
                }
                if app.metadata_chunk_pending {
                    app.metadata_chunk_pending = false;
                    app.spawn_coalesced_metadata_chunk_refresh(cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn apply_folder_delta(&mut self, delta: FolderDelta, cx: &mut Context<Self>) {
        if self.is_searching {
            // While searching, prune externally deleted files so search results never retain stale ghosts.
            if delta.removed.is_empty() {
                return;
            }
            let removed: HashSet<String> = delta
                .removed
                .iter()
                .map(|p| normalize_path(p).to_lowercase())
                .collect();
            let before_len = self.library.images.len();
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
            self.library
                .images
                .retain(|it| !removed.contains(&normalize_path(&it.path).to_lowercase()));
            if self.library.images.len() == before_len {
                return;
            }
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
            self.library.batch_map =
                views::batch::compute_batch_map_from_items(&self.library.images);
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

        self.library.batch_map = views::batch::compute_batch_map_from_items(&self.library.images);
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
