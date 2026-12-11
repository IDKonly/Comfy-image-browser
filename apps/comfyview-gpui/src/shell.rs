mod actions;
mod scanning;
#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use comfy_core::db::DbState;
use comfy_core::file_ops;
use comfy_core::metadata;
use comfy_core::nas_assist;
use comfy_core::paths::{normalize_folder_scope, normalize_path};
use comfy_core::scanner::{self, IndexProgress, ScanEvent};
use comfy_core::settings::{FolderPosition, SettingsStore};
use comfy_core::thumbnails::{RgbaThumbnail, ThumbPriority, ThumbScheduler};
use comfy_core::types::ImageInfo;
use comfyview_gpui::{
    app_state::{
        self, collect_shortcut_guard, should_dispatch_viewer_shortcut, ActiveOverlay,
        EscapeLayerStack, FolderActionsMenuState, FolderPositionDto, ImageItemDto,
        ImageMetadataDto, ImageToolTab, LibraryViewModel, PromptStudioTab, SearchFilterState,
        SessionViewModel, ShortcutsConfig, ToastLevel, ToastQueue, UndoStack, ViewMode,
        ViewerCommand, MAX_FOLDER_POSITIONS,
    },
    elements::{compare_pane::CompareState, zoom_pan::ZoomPanState},
    image_tools::{batch_crop::resolve_allowed_root, ImageToolsPanel},
    ime, masonry, mobile_host,
    prompt_studio::{
        self, ai_composer::SharedAiComposerService, workshop::TagRefinerController,
        PromptStudioController,
    },
    selectable_text,
    startup::{self, CoreServices, PositionalLaunchOutcome},
    theme,
    tokio_bridge::{self, AppTokioRuntime},
    views::{self, ActionSink},
    win32_shell,
};
use gpui_kit::component::WindowExt as _;
use gpui_kit::{
    div, px, rgb, size, AnyElement, AnyWindowHandle, App, AppContext, AsyncApp, AsyncWindowContext,
    Bounds, Context, Entity, ExternalPaths, FocusHandle, Focusable as _, InteractiveElement,
    IntoElement, KeystrokeEvent, ParentElement, Render, SharedString, Styled, Subscription, Task,
    Window, WindowBounds, WindowOptions,
};
use mobile_core::MobileServerStatus;

// ---------------------------------------------------------------------------
// M2.1b ComfyShellApp (Full GPUI Shell Integration)
// ---------------------------------------------------------------------------

/// Debounce delay before persisting image navigation state to `settings.json` off the UI thread.
const SESSION_PERSIST_DEBOUNCE_MS: u64 = 300;

/// Detached snapshot of session and viewer layout settings persisted atomically to `settings.json`.
struct SessionSettingsSnapshot {
    folder_path: Option<String>,
    recent_folders: Vec<String>,
    favorite_folders: Vec<String>,
    current_index: usize,
    folder_positions: HashMap<String, FolderPosition>,
    view_mode: &'static str,
    batch_mode: bool,
    batch_sub_mode: &'static str,
    recursive: bool,
    sort_method: &'static str,
    single_sidebar_width: u32,
    single_columns: u32,
    batch_sidebar_width: u32,
    batch_columns: u32,
    peaking_columns: u32,
    inspector_collapsed: bool,
}

fn apply_session_snapshot_to_settings(
    next: &mut comfy_core::settings::AppSettings,
    snap: SessionSettingsSnapshot,
) {
    next.session.folder_path = snap.folder_path;
    next.session.recent_folders = snap.recent_folders;
    next.session.favorite_folders = snap.favorite_folders;
    next.session.current_index = snap.current_index;
    next.session.folder_positions = snap.folder_positions;
    next.viewer.view_mode = snap.view_mode.to_string();
    next.viewer.batch_mode = snap.batch_mode;
    next.viewer.batch_sub_mode = snap.batch_sub_mode.to_string();
    next.viewer.recursive = snap.recursive;
    next.viewer.sort_method = snap.sort_method.to_string();
    next.viewer.single_sidebar_width = snap.single_sidebar_width;
    next.viewer.single_columns = snap.single_columns;
    next.viewer.batch_sidebar_width = snap.batch_sidebar_width;
    next.viewer.batch_columns = snap.batch_columns;
    next.viewer.peaking_columns = snap.peaking_columns;
    next.viewer.inspector_collapsed = snap.inspector_collapsed;
}

fn apply_and_save_session_snapshot(store: &SettingsStore, snap: SessionSettingsSnapshot) {
    if let Err(err) = store.update_with(|next| apply_session_snapshot_to_settings(next, snap)) {
        log::warn!("Failed to persist settings.json: {err}");
    }
}

fn hydrate_image_dtos(db: &DbState, images: &[ImageInfo]) -> Vec<ImageItemDto> {
    if images.is_empty() {
        return Vec::new();
    }
    let paths: Vec<String> = images.iter().map(|i| i.path.clone()).collect();
    let layout_meta = db
        .read(|conn| {
            conn.get_image_layout_meta(&paths)
                .map_err(|e| e.to_string())
        })
        .unwrap_or_default();

    images
        .iter()
        .enumerate()
        .map(|(ix, info)| {
            let (bkey, w, h) = layout_meta.get(ix).copied().unwrap_or((0, 0, 0));
            ImageItemDto::from_image_info(info, w, h, bkey as u64)
        })
        .collect()
}

fn load_image_metadata_blocking(
    db: &DbState,
    path: &str,
    need_dims: bool,
) -> (Option<ImageMetadataDto>, Option<(u32, u32)>) {
    let meta = match db.read(|conn| conn.get_metadata(path).map_err(|e| e.to_string())) {
        Ok(Some(m)) => Some(ImageMetadataDto::from_core(&m)),
        _ => metadata::extract_metadata(path)
            .ok()
            .map(|ex| ImageMetadataDto::from_core(&ex.metadata)),
    };
    let dims = if need_dims {
        image::image_dimensions(path).ok()
    } else {
        None
    };
    (meta, dims)
}

fn reveal_path_in_explorer(path: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let native = path.replace('/', "\\");
        let mut cmd = std::process::Command::new("explorer.exe");
        let is_drive_root = Path::new(&native)
            .parent()
            .is_none_or(|p| p.as_os_str().is_empty());
        if is_drive_root {
            cmd.arg(&native);
        } else {
            cmd.arg(format!("/select,{native}"));
        }
        cmd.spawn()
            .map_err(|e| format!("Failed to open Explorer: {e}"))?;
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let dir = Path::new(path)
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| path.to_string());
        std::process::Command::new("xdg-open")
            .arg(dir)
            .spawn()
            .map_err(|e| format!("Failed to open file manager: {e}"))?;
        Ok(())
    }
}

fn pseudo_random_index(len: usize, exclude: usize) -> usize {
    static RNG_SEQ: AtomicU64 = AtomicU64::new(0);
    if len <= 1 {
        return 0;
    }
    let seq = RNG_SEQ.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    let time_mix = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_secs() << 32) ^ u64::from(d.subsec_nanos()))
        .unwrap_or(0x9e37_79b9_7f4a_7c15);
    let mut z = time_mix.wrapping_add(seq.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    let mut candidate = (z as usize) % len;
    if candidate == exclude {
        candidate = (candidate + 1) % len;
    }
    candidate
}

fn build_tile_miss_callback(
    weak_app: gpui_kit::WeakEntity<ComfyShellApp>,
    thumbs: Arc<ThumbScheduler>,
    tokio_rt: Arc<AppTokioRuntime>,
) -> views::sidebar::TileMissCallback {
    Rc::new(move |idx, item, key, _window, cx| {
        let Some((cancel_flag, cancel_token, permit, path)) = weak_app.upgrade().and_then(|ent| {
            let app = ent.read(cx);
            let mut state = app.masonry_state.borrow_mut();
            let (flag, token) = state.decode_coordinator.register_paired(key)?;
            let permit = state.decode_permit.clone();
            Some((flag, token, permit, item.path.clone()))
        }) else {
            return;
        };

        let thumbs_bg = Arc::clone(&thumbs);
        let rt_bg = Arc::clone(&tokio_rt);
        let cancel_bg = Arc::clone(&cancel_flag);
        let token_bg = cancel_token.clone();
        let path_bg = path.clone();

        let bg_task = cx.background_executor().spawn(async move {
            let Some(_guard) = permit.acquire(Some(&cancel_bg)) else {
                return Err(None);
            };
            if cancel_bg.load(Ordering::Acquire) || token_bg.is_cancelled() {
                return Err(None);
            }

            let nas_cached = rt_bg
                .runtime_handle()
                .and_then(|h| h.block_on(nas_assist::thumbnail(&path_bg, key.target_size)));

            let thumb_res: Result<RgbaThumbnail, String> = match nas_cached {
                Some(Ok(cached_path)) => match image::open(&cached_path) {
                    Ok(img) => {
                        let rgba = img.to_rgba8();
                        let (w, h) = rgba.dimensions();
                        Ok(RgbaThumbnail {
                            width: w,
                            height: h,
                            pixels: rgba.into_raw(),
                            cache_path: Some(cached_path),
                        })
                    }
                    Err(_) => thumbs_bg.request_rgba(
                        &path_bg,
                        key.target_size,
                        ThumbPriority::Visible,
                        Some(&token_bg),
                    ),
                },
                Some(Err(_)) | None => thumbs_bg.request_rgba(
                    &path_bg,
                    key.target_size,
                    ThumbPriority::Visible,
                    Some(&token_bg),
                ),
            };

            let thumb = match thumb_res {
                Ok(t) => t,
                Err(e) => {
                    if cancel_bg.load(Ordering::Acquire) || token_bg.is_cancelled() {
                        return Err(None);
                    }
                    return Err(Some(e));
                }
            };
            if cancel_bg.load(Ordering::Acquire) || token_bg.is_cancelled() {
                return Err(None);
            }
            let w = thumb.width;
            let h = thumb.height;
            let (render_img, byte_len) =
                masonry::rgba_thumbnail_to_render_image(thumb).map_err(|e| Some(e.to_string()))?;
            Ok((render_img, byte_len, w, h))
        });

        let weak_done = weak_app.clone();
        let cancel_done = Arc::clone(&cancel_flag);
        cx.spawn(async move |async_cx: &mut AsyncApp| {
            let decoded = bg_task.await;
            let schedule_retry = weak_done
                .update(async_cx, |app, cx| {
                    let mut retry_after_delay = false;
                    {
                        let mut state = app.masonry_state.borrow_mut();
                        match decoded {
                            Ok((img, byte_len, w, h)) => {
                                state.insert_texture(key, img, Some(byte_len));
                                if state.items.get(idx).is_some_and(|it| {
                                    it.path == key_path_hint(&state, idx, &key)
                                        && (it.width == 0 || it.height == 0)
                                }) {
                                    state.set_item_dims(idx, w, h);
                                }
                                state.reset_item_retry(idx);
                                if let Some(dto) = app.library.images.get_mut(idx) {
                                    if dto.path == path && (dto.width == 0 || dto.height == 0) {
                                        dto.width = w;
                                        dto.height = h;
                                    }
                                }
                            }
                            Err(err_opt) => {
                                state.decode_coordinator.finish(&key);
                                if !cancel_done.load(Ordering::Acquire) {
                                    if let Some(reason) = err_opt {
                                        if state.increment_item_retry(idx) <= 1 {
                                            retry_after_delay = true;
                                        } else {
                                            state.set_item_error_detail(idx, true, Some(reason));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    app.notify_grid_views(cx);
                    retry_after_delay
                })
                .unwrap_or(false);

            if schedule_retry {
                async_cx
                    .background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                let _ = weak_done.update(async_cx, |app, cx| {
                    app.notify_grid_views(cx);
                });
            }
        })
        .detach();
    })
}

fn key_path_hint<'a>(
    state: &'a masonry::MasonryState,
    idx: usize,
    key: &masonry::TextureKey,
) -> &'a str {
    state
        .items
        .get(idx)
        .filter(|it| it.id == key.id && it.mtime == key.mtime && it.size == key.size)
        .map(|it| it.path.as_str())
        .unwrap_or("")
}

struct ShellScannerHost {
    inner: Arc<scanner::DirectScannerHost>,
    scan_gen: u64,
    active_scan_gen: Arc<AtomicU64>,
}

impl scanner::ScannerHost for ShellScannerHost {
    fn watcher_snapshot(&self, folder_str: &str) -> Option<(bool, comfy_core::types::SortMethod)> {
        self.inner.watcher_snapshot(folder_str)
    }

    fn with_db(&self, f: &mut dyn FnMut(&DbState)) {
        self.inner.with_db(f);
    }

    fn emit(&self, event: ScanEvent) {
        self.inner.emit(event);
    }

    fn is_current(&self) -> bool {
        self.active_scan_gen.load(Ordering::Acquire) == self.scan_gen
    }
}

struct ComfyShellApp {
    core: Arc<CoreServices>,
    tokio_rt: Arc<AppTokioRuntime>,
    shared_ai_composer: Arc<SharedAiComposerService>,
    hwnd: Option<isize>,
    ime_active_flag: Arc<AtomicBool>,
    _ime_hook_installed: bool,
    _wm_drop_fallback_installed: bool,
    focus_handle: FocusHandle,

    session: SessionViewModel,
    library: LibraryViewModel,
    search_filter: SearchFilterState,
    shortcuts: ShortcutsConfig,
    undo_stack: UndoStack,
    toasts: ToastQueue,
    escape_stack: EscapeLayerStack,
    active_overlay: ActiveOverlay,
    folder_menu_open: bool,
    debug_panel_open: bool,

    debug_panel: views::debug_panel::DebugPanelState,
    context_menu: views::context_menu::ImageContextMenuController,
    sidebar: Entity<views::sidebar::SidebarPanel>,
    inspector: Entity<views::inspector::InspectorPanel>,
    triage_panel: Entity<views::triage::TriagePanel>,
    compare_view: Entity<views::compare::CompareViewController>,
    prompt_studio: Option<Entity<PromptStudioController>>,
    tag_refiner: Option<Entity<TagRefinerController>>,
    image_tools: Option<Entity<ImageToolsPanel>>,

    masonry_state: Rc<RefCell<masonry::MasonryState>>,
    zoom_state: Entity<ZoomPanState>,
    compare_state: Entity<CompareState>,
    tile_miss_cb: Option<views::sidebar::TileMissCallback>,

    scan_tx: async_channel::Sender<(u64, ScanEvent)>,
    mobile_status_tx: async_channel::Sender<MobileServerStatus>,
    mobile_server_error: Option<String>,
    index_progress: Option<IndexProgress>,
    auto_classify_on_scan: bool,
    pending_auto_classify_folder: Option<String>,
    pending_auto_workshop_folder: Option<String>,
    pending_selected_file: Option<String>,
    loaded_folder_path: Option<String>,
    is_searching: bool,
    folder_epoch: u64,
    cached_models: Vec<String>,
    cached_samplers: Vec<String>,
    header_subfolders: Vec<comfy_core::types::FolderNode>,
    header_sibling_folders: Vec<comfy_core::types::FolderNode>,
    header_folders_gen: u64,

    needs_view_sync: bool,
    needs_filter_options_sync: bool,
    needs_compare_sync: bool,
    needs_inspector_clear_sim: bool,
    needs_single_load: bool,

    full_res_gen: Arc<AtomicU64>,
    metadata_gen: Arc<AtomicU64>,
    scan_gen: Arc<AtomicU64>,
    search_gen: u64,
    active_similarity_query: Option<(String, usize)>,
    file_op_in_flight: bool,
    redo_stack: app_state::RedoStack,
    nsfw_tags_configured: bool,
    nav_history: Vec<usize>,
    full_res_prefetch: views::single::FullResPrefetchCache,
    metadata_chunk_in_flight: bool,
    metadata_chunk_pending: bool,
    last_keystroke_cmd: Option<(ViewerCommand, Instant)>,
    last_keystroke_was_repeat: bool,
    completed_folder_scans: u64,
    last_loaded_image_key: Option<String>,

    custom_ime_inputs: Vec<Entity<ime::ImeTextInputState>>,
    last_dropped_paths: Vec<PathBuf>,
    _subscriptions: Vec<Subscription>,
    _pump_tasks: Vec<Task<()>>,
    _full_res_task: Option<Task<()>>,
    _toast_timer_task: Option<Task<()>>,
    session_persist_seq: u64,
    session_settings_dirty: bool,
    _session_persist_task: Option<Task<()>>,
}

impl ComfyShellApp {
    #[allow(clippy::too_many_arguments)]
    fn new(
        core: Arc<CoreServices>,
        tokio_rt: Arc<AppTokioRuntime>,
        shared_ai_composer: Arc<SharedAiComposerService>,
        open_path: Option<PathBuf>,
        hwnd: Option<isize>,
        ime_active_flag: Arc<AtomicBool>,
        ime_hook_installed: bool,
        wm_drop_fallback_installed: bool,
        drop_rx: async_channel::Receiver<Vec<PathBuf>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);

        let initial_settings = core.settings.get();
        let mut session = SessionViewModel::default();
        session.sync_from_settings(&initial_settings);
        let shortcuts = ShortcutsConfig::from_core(&initial_settings.viewer.shortcuts);
        let initial_view_mode = ViewMode::from_legacy_viewer(
            &initial_settings.viewer.view_mode,
            &initial_settings.viewer.batch_sub_mode,
        );

        let library = LibraryViewModel {
            view_mode: initial_view_mode,
            ..Default::default()
        };

        let masonry_state = Rc::new(RefCell::new(masonry::MasonryState::new(
            Vec::new(),
            session.columns_for(initial_view_mode),
            masonry::DEFAULT_MAX_CACHE_ENTRIES,
            masonry::DEFAULT_MAX_CACHE_BYTES,
        )));
        masonry_state
            .borrow_mut()
            .set_triage_mode(initial_view_mode == ViewMode::Triage);

        let zoom_state = cx.new(ZoomPanState::new);
        let compare_state = cx.new(CompareState::new);
        compare_state.update(cx, |cs, cx| {
            cs.set_follow_enabled(initial_settings.viewer.compare_follow, cx);
        });

        let weak_self = cx.entity().downgrade();
        let action_sink: ActionSink = Rc::new(move |action, window, cx| {
            let _ = weak_self.update(cx, |this, cx| {
                this.handle_action(action, window, cx);
            });
        });

        let tile_miss_cb = build_tile_miss_callback(
            cx.entity().downgrade(),
            Arc::clone(&core.thumbs),
            Arc::clone(&tokio_rt),
        );

        let sidebar = cx.new(|cx| {
            views::sidebar::SidebarPanel::new(
                action_sink.clone(),
                Rc::clone(&masonry_state),
                window,
                cx,
            )
        });
        sidebar.update(cx, |sb, cx| {
            sb.set_on_tile_miss(Rc::clone(&tile_miss_cb));
            sb.filter_panel
                .update(cx, |fp, _| fp.set_db(Arc::clone(&core.db)));
        });

        let inspector = cx.new(|cx| views::inspector::InspectorPanel::new(action_sink.clone(), cx));
        inspector.update(cx, |ins, _| {
            ins.set_db(Arc::clone(&core.db));
            ins.authorized_folders = initial_settings.mobile_server.authorized_folders.clone();
            ins.collapsed = session.inspector_collapsed;
        });

        let triage_panel = cx.new(|cx| {
            views::triage::TriagePanel::new(
                action_sink.clone(),
                Rc::clone(&masonry_state),
                window,
                cx,
            )
        });
        triage_panel.update(cx, |tp, _| {
            tp.set_on_tile_miss(Rc::clone(&tile_miss_cb));
        });

        let compare_view = cx.new(|cx| {
            views::compare::CompareViewController::new(
                compare_state.clone(),
                Some(Arc::clone(&core.db)),
                Some(Arc::clone(&core.compare_cache)),
                Some(Arc::clone(&core.thumbs)),
                window,
                cx,
            )
        });
        let weak_for_cmp_toast = cx.entity().downgrade();
        compare_view.update(cx, |cv, _| {
            cv.set_tokio_rt(Arc::clone(&tokio_rt));
            cv.set_action_sink(action_sink.clone());
            cv.set_on_toast(move |msg, lvl, cx| {
                let _ = weak_for_cmp_toast.update(cx, |app, cx| {
                    app.push_toast(msg, lvl, cx);
                });
            });
        });

        let own_window_id = window.window_handle().window_id();
        let weak_on_close = cx.entity().downgrade();
        let subs = vec![
            cx.observe(&zoom_state, |_, _, cx| cx.notify()),
            cx.observe(&compare_state, |_, _, cx| cx.notify()),
            cx.observe(&sidebar, |_, _, cx| cx.notify()),
            cx.observe(&inspector, |_, _, cx| cx.notify()),
            cx.observe(&triage_panel, |_, _, cx| cx.notify()),
            cx.observe(&compare_view, |_, _, cx| cx.notify()),
            cx.on_window_closed(move |cx, closed_window_id| {
                if closed_window_id == own_window_id {
                    let _ = weak_on_close.update(cx, |app, _| {
                        if app.record_current_folder_position() {
                            app.session_settings_dirty = true;
                        }
                        app.flush_session_settings_if_dirty();
                    });
                }
            }),
        ];

        let (scan_tx, scan_rx) = tokio_rt.bridge_stream::<(u64, ScanEvent)>(256);
        let (mobile_status_tx, mobile_status_rx) = tokio_rt.bridge_stream::<MobileServerStatus>(16);

        let entity = cx.entity();
        let scan_pump =
            tokio_bridge::spawn_gpui_event_pump(scan_rx, &entity, cx, |(ev_gen, ev), app, cx| {
                if ev_gen != app.scan_gen.load(Ordering::Acquire) {
                    return;
                }
                app.handle_scan_event(ev, cx);
            });
        let mobile_pump =
            tokio_bridge::spawn_gpui_event_pump(mobile_status_rx, &entity, cx, |st, app, cx| {
                app.handle_mobile_status(st, cx);
            });

        let weak_drop = cx.entity().downgrade();
        let drop_pump = window.spawn(cx, async move |async_cx: &mut AsyncWindowContext| {
            while let Ok(paths) = drop_rx.recv().await {
                let res = async_cx.update(|window, cx| {
                    let _ = weak_drop.update(cx, |this, cx| {
                        this.accept_dropped_paths(paths, window, cx);
                    });
                });
                if res.is_err() {
                    break;
                }
            }
        });

        let mut debug_panel = views::debug_panel::DebugPanelState::new();
        debug_panel.refresh_from_services(
            &core.app_data_dir,
            &core.db,
            session.folder_path.as_deref(),
            core.mobile_controller.status(),
        );

        let mut app = Self {
            core: Arc::clone(&core),
            tokio_rt: Arc::clone(&tokio_rt),
            shared_ai_composer,
            hwnd,
            ime_active_flag,
            _ime_hook_installed: ime_hook_installed,
            _wm_drop_fallback_installed: wm_drop_fallback_installed,
            focus_handle,
            session,
            library,
            search_filter: SearchFilterState::default(),
            shortcuts,
            undo_stack: UndoStack::default(),
            toasts: ToastQueue::default(),
            escape_stack: EscapeLayerStack::default(),
            active_overlay: ActiveOverlay::None,
            folder_menu_open: false,
            debug_panel_open: false,
            debug_panel,
            context_menu: views::context_menu::ImageContextMenuController::new(),
            sidebar,
            inspector,
            triage_panel,
            compare_view,
            prompt_studio: None,
            tag_refiner: None,
            image_tools: None,
            masonry_state,
            zoom_state,
            compare_state,
            tile_miss_cb: Some(tile_miss_cb),
            scan_tx,
            mobile_status_tx,
            mobile_server_error: None,
            index_progress: None,
            auto_classify_on_scan: false,
            pending_auto_classify_folder: None,
            pending_auto_workshop_folder: None,
            pending_selected_file: None,
            loaded_folder_path: None,
            is_searching: false,
            folder_epoch: 0,
            cached_models: Vec::new(),
            cached_samplers: Vec::new(),
            header_subfolders: Vec::new(),
            header_sibling_folders: Vec::new(),
            header_folders_gen: 0,
            needs_view_sync: true,
            needs_filter_options_sync: false,
            needs_compare_sync: false,
            needs_inspector_clear_sim: false,
            needs_single_load: false,
            full_res_gen: Arc::new(AtomicU64::new(0)),
            metadata_gen: Arc::new(AtomicU64::new(0)),
            scan_gen: Arc::new(AtomicU64::new(0)),
            search_gen: 0,
            active_similarity_query: None,
            file_op_in_flight: false,
            redo_stack: app_state::RedoStack::default(),
            nsfw_tags_configured: !initial_settings.mobile_server.nsfw_tags.is_empty(),
            nav_history: Vec::new(),
            full_res_prefetch: views::single::FullResPrefetchCache::new(2),
            metadata_chunk_in_flight: false,
            metadata_chunk_pending: false,
            last_keystroke_cmd: None,
            last_keystroke_was_repeat: false,
            completed_folder_scans: 0,
            last_loaded_image_key: None,
            custom_ime_inputs: Vec::new(),
            last_dropped_paths: Vec::new(),
            _subscriptions: subs,
            _pump_tasks: vec![scan_pump, mobile_pump, drop_pump],
            _full_res_task: None,
            _toast_timer_task: None,
            session_persist_seq: 0,
            session_settings_dirty: false,
            _session_persist_task: None,
        };

        let launch = match open_path.as_deref() {
            Some(p) => Some(core.prepare_positional_launch(p)),
            None => core.restore_session_launch(),
        };
        match launch {
            Some(PositionalLaunchOutcome::Ready {
                folder,
                selected_file,
                recursive,
                sort_method,
                ..
            }) => {
                app.session.sync_from_settings(&core.settings.get());
                app.session.folder_path = Some(folder.clone());
                app.session.recursive = recursive;
                app.session.sort_method = app_state::SortMethod::from_core(sort_method);
                app.pending_selected_file = selected_file;
                app.refresh_header_folder_neighbors(Some(&folder), cx);
                app.start_folder_scan(folder, recursive, app.session.sort_method, false, cx);
            }
            Some(PositionalLaunchOutcome::Missing { raw, .. }) => {
                app.push_toast(
                    format!("Folder or file not found: {raw}"),
                    ToastLevel::Error,
                    cx,
                );
            }
            None => {}
        }

        app.sync_mobile_server_from_settings();

        app
    }

    fn action_sink(&self, cx: &Context<Self>) -> ActionSink {
        let weak_self = cx.entity().downgrade();
        Rc::new(move |action, window, cx| {
            let _ = weak_self.update(cx, |this, cx| {
                this.handle_action(action, window, cx);
            });
        })
    }

    fn is_trash_folder(&self) -> bool {
        self.session
            .folder_path
            .as_deref()
            .is_some_and(|p| file_ops::has_trash_ancestor(&Path::new(p).join("probe.png")))
    }

    fn resolve_current_action_targets(&self) -> Vec<String> {
        self.library
            .resolve_action_targets()
            .into_iter()
            .filter_map(|ix| self.library.images.get(ix).map(|it| it.path.clone()))
            .collect()
    }

    fn push_toast(
        &mut self,
        message: impl Into<String>,
        level: ToastLevel,
        cx: &mut Context<Self>,
    ) {
        self.toasts.push(message, level);
        self.schedule_toast_prune(cx);
        cx.notify();
    }

    fn push_undoable_toast(
        &mut self,
        message: impl Into<String>,
        level: ToastLevel,
        cx: &mut Context<Self>,
    ) {
        self.toasts.push_undoable(message, level);
        self.schedule_toast_prune(cx);
        cx.notify();
    }

    fn schedule_toast_prune(&mut self, cx: &mut Context<Self>) {
        let Some(delay) = views::toast::next_toast_expiry(&self.toasts, Instant::now()) else {
            self._toast_timer_task = None;
            return;
        };
        let wait = delay + Duration::from_millis(20);
        self._toast_timer_task = Some(cx.spawn(async move |weak, async_cx: &mut AsyncApp| {
            async_cx.background_executor().timer(wait).await;
            let _ = weak.update(async_cx, |this, cx| {
                if views::toast::prune_expired_toasts(&mut this.toasts, Instant::now()) {
                    cx.notify();
                }
                this.schedule_toast_prune(cx);
            });
        }));
    }

    pub(super) fn active_loaded_folder(&self) -> Option<String> {
        let active = self.session.folder_path.as_deref()?;
        let norm_active = normalize_folder_scope(active);
        if let Some(loaded) = self.loaded_folder_path.as_deref() {
            if !normalize_folder_scope(loaded).eq_ignore_ascii_case(&norm_active) {
                return None;
            }
        }
        Some(norm_active)
    }

    fn capture_session_settings_snapshot(&self) -> SessionSettingsSnapshot {
        let current_index = if !self.is_searching
            && !self.library.images.is_empty()
            && self.active_loaded_folder().is_some()
        {
            self.library.current_index
        } else {
            self.session
                .folder_path
                .as_deref()
                .and_then(|fp| {
                    self.session
                        .folder_positions
                        .get(&normalize_folder_scope(fp).to_lowercase())
                })
                .map(|p| p.index)
                .unwrap_or(0)
        };
        let (vm, sub) = self.library.view_mode.to_legacy_viewer();
        SessionSettingsSnapshot {
            folder_path: self.session.folder_path.clone(),
            recent_folders: self.session.recent_folders.clone(),
            favorite_folders: self.session.favorite_folders.clone(),
            current_index,
            folder_positions: self
                .session
                .folder_positions
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        FolderPosition {
                            path: v.path.clone(),
                            index: v.index,
                        },
                    )
                })
                .collect(),
            view_mode: vm,
            batch_mode: self.library.view_mode == ViewMode::Batch,
            batch_sub_mode: sub,
            recursive: self.session.recursive,
            sort_method: self.session.sort_method.as_setting_str(),
            single_sidebar_width: self.session.single_sidebar_width.round() as u32,
            single_columns: self.session.single_columns as u32,
            batch_sidebar_width: self.session.batch_sidebar_width.round() as u32,
            batch_columns: self.session.batch_columns as u32,
            peaking_columns: self.session.triage_columns as u32,
            inspector_collapsed: self.session.inspector_collapsed,
        }
    }

    pub(super) fn refresh_header_folder_neighbors(
        &mut self,
        folder: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.header_folders_gen = self.header_folders_gen.wrapping_add(1);
        let seq = self.header_folders_gen;
        let Some(raw) = folder.map(str::trim).filter(|s| !s.is_empty()) else {
            self.header_subfolders.clear();
            self.header_sibling_folders.clear();
            cx.notify();
            return;
        };
        let norm_cur = normalize_folder_scope(raw);
        let parent_opt = views::parent_folder_scope(&norm_cur);
        let cur_req = norm_cur.clone();
        let parent_req = parent_opt.clone();

        let Ok(join) = self.tokio_rt.spawn_on_tokio(async move {
            let subs = match nas_assist::tree(&cur_req).await {
                Some(Ok(nodes)) => nodes,
                _ => {
                    let c = cur_req.clone();
                    tokio::task::spawn_blocking(move || {
                        comfy_core::folder_browser::local_subfolders(Path::new(&c))
                    })
                    .await
                    .unwrap_or_default()
                }
            };
            let sibs = match parent_req {
                Some(parent) => match nas_assist::tree(&parent).await {
                    Some(Ok(nodes)) => nodes,
                    _ => tokio::task::spawn_blocking(move || {
                        comfy_core::folder_browser::local_subfolders(Path::new(&parent))
                    })
                    .await
                    .unwrap_or_default(),
                },
                None => Vec::new(),
            };
            (subs, sibs)
        }) else {
            return;
        };

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, async_cx: &mut AsyncApp| {
            let Ok((subs, sibs)) = join.await else {
                return;
            };
            let _ = weak.update(async_cx, |app, cx| {
                if app.header_folders_gen != seq {
                    return;
                }
                if app
                    .session
                    .folder_path
                    .as_deref()
                    .is_some_and(|f| !normalize_folder_scope(f).eq_ignore_ascii_case(&norm_cur))
                {
                    return;
                }
                app.header_subfolders = subs;
                app.header_sibling_folders = sibs;
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn persist_session_settings(&mut self) {
        self.session_persist_seq = self.session_persist_seq.wrapping_add(1);
        self._session_persist_task = None;
        self.session_settings_dirty = false;
        let snap = self.capture_session_settings_snapshot();
        apply_and_save_session_snapshot(&self.core.settings, snap);
    }

    pub(super) fn schedule_persist_session_settings(&mut self, cx: &mut Context<Self>) {
        // Apply immediately in-memory under the SettingsStore mutex (50ns, zero RMW race) so
        // `core.settings.get()` reflects the latest session state without blocking on disk I/O.
        let snap = self.capture_session_settings_snapshot();
        let _ = self
            .core
            .settings
            .mutate_in_memory(|s| apply_session_snapshot_to_settings(s, snap));

        self.session_settings_dirty = true;
        self.session_persist_seq = self.session_persist_seq.wrapping_add(1);
        let seq = self.session_persist_seq;
        self._session_persist_task = Some(cx.spawn(async move |weak, async_cx: &mut AsyncApp| {
            async_cx
                .background_executor()
                .timer(Duration::from_millis(SESSION_PERSIST_DEBOUNCE_MS))
                .await;

            let settings_opt = weak
                .update(async_cx, |this, _| {
                    if this.session_persist_seq != seq || !this.session_settings_dirty {
                        return None;
                    }
                    Some(Arc::clone(&this.core.settings))
                })
                .ok()
                .flatten();

            let Some(settings) = settings_opt else {
                return;
            };

            let saved_ok = async_cx
                .background_executor()
                .spawn(async move {
                    match settings.save_atomic() {
                        Ok(()) => true,
                        Err(err) => {
                            log::warn!("Failed to persist settings.json: {err}");
                            false
                        }
                    }
                })
                .await;

            if saved_ok {
                let _ = weak.update(async_cx, |this, _| {
                    if this.session_persist_seq == seq {
                        this.session_settings_dirty = false;
                    }
                });
            }
        }));
    }

    pub(super) fn flush_session_settings_if_dirty(&mut self) {
        if self.session_settings_dirty {
            self.persist_session_settings();
        }
    }

    fn sync_mobile_server_from_settings(&self) {
        let snap = self.core.settings.get();
        if snap.mobile_server.enabled {
            let _ = mobile_host::start_or_update_mobile_server(
                &self.tokio_rt,
                Arc::clone(&self.core.mobile_controller),
                snap.mobile_server.clone(),
                mobile_host::effective_mobile_recents(&snap),
                Arc::clone(&self.core.mobile_auth),
                Some(self.mobile_status_tx.clone()),
            );
        }
    }

    pub(super) fn record_current_folder_position(&mut self) -> bool {
        if self.is_searching {
            return false;
        }
        let Some(folder) = self.active_loaded_folder() else {
            return false;
        };
        let Some(item) = self.library.images.get(self.library.current_index) else {
            return false;
        };
        let key = folder.to_lowercase();
        let next_pos = FolderPositionDto {
            path: normalize_path(&item.path),
            index: self.library.current_index,
        };
        if self.session.folder_positions.get(&key) == Some(&next_pos) {
            return false;
        }
        self.session.folder_positions.remove(&key);
        if self.session.folder_positions.len() >= MAX_FOLDER_POSITIONS {
            if let Some(oldest_key) = self.session.folder_positions.keys().next().cloned() {
                self.session.folder_positions.remove(&oldest_key);
            }
        }
        self.session.folder_positions.insert(key, next_pos);
        true
    }

    pub(super) fn notify_grid_views(&mut self, cx: &mut Context<Self>) {
        if self.library.view_mode == ViewMode::Triage {
            self.triage_panel.update(cx, |_, cx| cx.notify());
        } else {
            self.sidebar.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    fn sync_image_tools_current_image(&mut self, cx: &mut Context<Self>) {
        if let Some(it) = self.image_tools.clone() {
            let folder = self.session.folder_path.clone();
            let current_image = self
                .library
                .images
                .get(self.library.current_index)
                .map(|i| i.path.clone());
            it.update(cx, |panel, cx| {
                panel.set_viewer_context(folder, current_image, cx);
            });
        }
    }

    fn sync_tool_viewer_context(&mut self, cx: &mut Context<Self>) {
        let folder = self.session.folder_path.clone();
        if let Some(ps) = self.prompt_studio.clone() {
            let folder_c = folder.clone();
            let images = self.library.images.clone();
            ps.update(cx, |p, cx| {
                p.set_viewer_context(folder_c, images, cx);
            });
        }
        self.sync_image_tools_current_image(cx);
    }

    fn ensure_prompt_studio(
        &mut self,
        tab: PromptStudioTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<PromptStudioController> {
        if let Some(ps) = self.prompt_studio.clone() {
            ps.update(cx, |p, cx| p.set_active_tab(tab, cx));
            return ps;
        }
        let sink = self.action_sink(cx);
        let ps = cx.new(|cx| {
            PromptStudioController::new(
                Arc::clone(&self.core),
                Arc::clone(&self.tokio_rt),
                Arc::clone(&self.shared_ai_composer),
                sink,
                tab,
                window,
                cx,
            )
        });
        let folder = self.session.folder_path.clone();
        let images = self.library.images.clone();
        ps.update(cx, |p, cx| {
            p.set_viewer_context(folder, images, cx);
        });
        self._subscriptions
            .push(cx.observe(&ps, |_, _, cx| cx.notify()));
        self.prompt_studio = Some(ps.clone());
        ps
    }

    fn ensure_tag_refiner(
        &mut self,
        image_path: Option<String>,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TagRefinerController> {
        if let Some(tr) = self.tag_refiner.clone() {
            tr.update(cx, |ctrl, cx| {
                ctrl.load_prompt(image_path, prompt, cx);
            });
            return tr;
        }
        let weak_saved = cx.entity().downgrade();
        let on_saved: prompt_studio::workshop::TagRefinerCallback = Arc::new(move |window, cx| {
            let _ = weak_saved.update(cx, |app, cx| {
                if let Some(ps) = app.prompt_studio.clone() {
                    ps.update(cx, |p, cx| p.sync_workshop_filter(window, cx));
                }
            });
        });
        let weak_close = cx.entity().downgrade();
        let on_close: prompt_studio::workshop::TagRefinerCallback = Arc::new(move |_, cx| {
            let _ = weak_close.update(cx, |app, cx| {
                app.close_overlay(cx);
            });
        });
        let sink = self.action_sink(cx);
        let tr = cx.new(|cx| {
            let mut ctrl = TagRefinerController::new(
                Arc::clone(&self.core),
                sink,
                image_path,
                prompt,
                Some(on_saved),
                window,
                cx,
            );
            ctrl.set_on_close(on_close);
            ctrl
        });
        self._subscriptions
            .push(cx.observe(&tr, |_, _, cx| cx.notify()));
        self.tag_refiner = Some(tr.clone());
        tr
    }

    fn ensure_image_tools(
        &mut self,
        tab: ImageToolTab,
        opened_from_single: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ImageToolsPanel> {
        let viewer_folder = self.session.folder_path.clone();
        let current_image = self
            .library
            .images
            .get(self.library.current_index)
            .map(|i| i.path.clone());

        let already_in_image_tools = matches!(self.active_overlay, ActiveOverlay::ImageTools(_));
        if let Some(it) = self.image_tools.clone() {
            it.update(cx, |panel, cx| {
                panel.set_viewer_context(viewer_folder.clone(), current_image.clone(), cx);
                if opened_from_single {
                    let allowed_root = current_image
                        .as_deref()
                        .and_then(|p| resolve_allowed_root(viewer_folder.as_deref(), p));
                    panel.open_batch_crop_for_image(current_image, allowed_root, true, window, cx);
                } else if already_in_image_tools {
                    panel.activate_tab(tab, window, cx);
                } else if tab == ImageToolTab::BatchCrop {
                    panel.open_batch_crop_for_image(None, None, false, window, cx);
                } else {
                    panel.activate_tab(tab, window, cx);
                }
            });
            return it;
        }

        let sink = self.action_sink(cx);
        let init_image = if opened_from_single {
            current_image.clone()
        } else {
            None
        };
        let it = cx.new(|cx| {
            ImageToolsPanel::new(
                Arc::clone(&self.core),
                Arc::clone(&self.tokio_rt),
                sink,
                tab,
                viewer_folder.clone(),
                init_image,
                opened_from_single,
                window,
                cx,
            )
        });
        if !opened_from_single {
            it.update(cx, |panel, cx| {
                panel.set_viewer_context(viewer_folder, current_image, cx);
            });
        }
        self._subscriptions
            .push(cx.observe(&it, |_, _, cx| cx.notify()));
        self.image_tools = Some(it.clone());
        it
    }

    fn schedule_neighbor_full_res_prefetch(&mut self, expected_gen: u64, cx: &mut Context<Self>) {
        if self.library.view_mode != ViewMode::Single || self.library.images.len() <= 1 {
            return;
        }
        let cur = self.library.current_index;
        let mut neighbors = Vec::with_capacity(2);
        if cur + 1 < self.library.images.len() {
            neighbors.push(cur + 1);
        }
        if cur > 0 {
            neighbors.push(cur - 1);
        }

        for idx in neighbors {
            let Some(item) = self.library.images.get(idx) else {
                continue;
            };
            let path = item.path.clone();
            let mtime = item.mtime;
            if !self.full_res_prefetch.mark_in_flight(&path, mtime) {
                continue;
            }
            let (tx, rx) = tokio::sync::oneshot::channel();
            let path_bg = path.clone();
            let gen_bg = Arc::clone(&self.full_res_gen);
            if self
                .tokio_rt
                .spawn_on_tokio(async move {
                    let res = views::single::load_full_res_image_cancellable_async(
                        path_bg,
                        gen_bg,
                        expected_gen,
                    )
                    .await;
                    let _ = tx.send(res);
                })
                .is_err()
            {
                self.full_res_prefetch.finish_in_flight(&path, mtime);
                continue;
            }

            let weak_app = cx.entity().downgrade();
            cx.spawn(async move |_, async_cx: &mut AsyncApp| {
                let res = rx.await.ok().flatten();
                let _ = weak_app.update(async_cx, |app, cx| match res {
                    Some(Ok((img, w, h, _)))
                        if app.full_res_gen.load(Ordering::Acquire) == expected_gen =>
                    {
                        let evicted = app.full_res_prefetch.insert(path, mtime, img, w, h);
                        if !evicted.is_empty() {
                            app.zoom_state.update(cx, |zs, _| {
                                for old in evicted {
                                    zs.queue_drop_if_not_active(old);
                                }
                            });
                        }
                    }
                    Some(Ok((img, _, _, _))) => {
                        app.full_res_prefetch.finish_in_flight(&path, mtime);
                        drop(img);
                    }
                    _ => {
                        app.full_res_prefetch.finish_in_flight(&path, mtime);
                    }
                });
            })
            .detach();
        }
    }

    pub(super) fn clear_full_res_prefetch(&mut self, cx: &mut Context<Self>) {
        let evicted = self.full_res_prefetch.clear();
        if !evicted.is_empty() {
            self.zoom_state.update(cx, |zs, _| {
                for old in evicted {
                    zs.queue_drop_if_not_active(old);
                }
            });
        }
    }

    fn on_current_image_changed(&mut self, cx: &mut Context<Self>) {
        self.library.clamp_current_index();
        scanner::update_scan_focus(self.library.current_index);
        self.library.batch_range = views::batch::batch_range_for_index(
            &self.library.batch_map,
            self.library.current_index,
            self.library.images.len(),
        );
        if self.record_current_folder_position() {
            self.schedule_persist_session_settings(cx);
        }
        self.sync_image_tools_current_image(cx);

        {
            let mut ms = self.masonry_state.borrow_mut();
            let cur = if self.library.images.is_empty() {
                None
            } else {
                Some(self.library.current_index)
            };
            ms.set_current_index(cur);
            ms.set_batch_range(self.library.batch_range);
        }

        let Some(item) = self.library.images.get(self.library.current_index).cloned() else {
            self.last_loaded_image_key = None;
            self.library.current_metadata = None;
            self._full_res_task = None;
            self.zoom_state
                .update(cx, |zs, cx| zs.set_source("", None, None, true, cx));
            let auth = self.core.settings.get().mobile_server.authorized_folders;
            let search_lib = self.search_filter.search_library_folders;
            self.inspector.update(cx, |ins, cx| {
                ins.sync_metadata(None, None, auth, search_lib, cx);
            });
            cx.notify();
            return;
        };

        if self.library.view_mode == ViewMode::Single {
            let image_key = format!("{}|{}", item.path, item.mtime);
            let path_changed = self.last_loaded_image_key.as_deref() != Some(&image_key);
            self.last_loaded_image_key = Some(image_key);

            if path_changed {
                let preview_tex = {
                    let ms = self.masonry_state.borrow();
                    let m_item = item.to_stable_masonry_item(0x3b82f6);
                    ms.texture_cache
                        .peek(&m_item.texture_key(ms.target_size))
                        .cloned()
                };
                let nat_dims =
                    (item.width > 0 && item.height > 0).then_some((item.width, item.height));
                let next_gen = self.full_res_gen.fetch_add(1, Ordering::AcqRel) + 1;
                let prefetched = self.full_res_prefetch.take_if_match(&item.path, item.mtime);
                self.zoom_state.update(cx, |zs, cx| {
                    zs.set_source(item.path.clone(), preview_tex, nat_dims, true, cx);
                    if let Some((img, w, h)) = prefetched.as_ref() {
                        zs.set_full_image(&item.path, img.clone(), *w, *h, cx);
                    }
                });
                if prefetched.is_some() {
                    self._full_res_task = None;
                    self.schedule_neighbor_full_res_prefetch(next_gen, cx);
                } else {
                    let weak_prefetch = cx.entity().downgrade();
                    self._full_res_task = views::single::spawn_full_res_image_load_with_hook(
                        &self.tokio_rt,
                        Arc::clone(&self.full_res_gen),
                        next_gen,
                        item.path.clone(),
                        self.zoom_state.clone(),
                        Some(Box::new(move |cx| {
                            let _ = weak_prefetch.update(cx, |app, cx| {
                                app.schedule_neighbor_full_res_prefetch(next_gen, cx);
                            });
                        })),
                        cx,
                    );
                }
            }
        } else {
            // Do not waste background disk/CPU decoding hidden Single-view originals in Triage/Batch/Compare.
            self.full_res_gen.fetch_add(1, Ordering::AcqRel);
            self._full_res_task = None;
            self.last_loaded_image_key = None;
        }

        let meta_gen = self.metadata_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let db = Arc::clone(&self.core.db);
        let path_for_meta = item.path.clone();
        let expected_path = item.path.clone();
        let need_dims = item.width == 0 || item.height == 0;
        let weak_meta = cx.entity().downgrade();
        let bg_meta = cx
            .background_executor()
            .spawn(async move { load_image_metadata_blocking(&db, &path_for_meta, need_dims) });

        cx.spawn(async move |_, async_cx: &mut AsyncApp| {
            let (meta_dto, dims_opt) = bg_meta.await;
            let _ = weak_meta.update(async_cx, |app, cx| {
                if app.metadata_gen.load(Ordering::Acquire) != meta_gen {
                    return;
                }
                if let Some((w, h)) = dims_opt {
                    if let Some(cur) = app.library.images.get_mut(app.library.current_index) {
                        if cur.path == expected_path {
                            cur.width = w;
                            cur.height = h;
                        }
                    }
                }
                app.library.current_metadata = meta_dto.clone();
                let auth = app.core.settings.get().mobile_server.authorized_folders;
                let search_lib = app.search_filter.search_library_folders;
                let cur_item = app.library.images.get(app.library.current_index).cloned();
                app.inspector.update(cx, |ins, cx| {
                    ins.sync_metadata(cur_item.as_ref(), meta_dto.as_ref(), auth, search_lib, cx);
                });
                cx.notify();
            });
        })
        .detach();

        if self.compare_state.read(cx).follow_enabled {
            let p = item.path.clone();
            let mt = item.mtime;
            self.compare_view.update(cx, |cv, cx| {
                cv.assign_slot(0, p, mt, cx);
            });
        }
    }

    fn sync_compare_labels_in_masonry(&mut self, cx: &App) {
        let cs = self.compare_state.read(cx);
        let mut by_path: HashMap<String, SharedString> = HashMap::new();
        for (slot, lbl) in ["A", "B", "C", "D"].iter().enumerate() {
            if slot < cs.slot_count {
                if let Some(ref data) = cs.slots[slot] {
                    by_path.insert(data.path.clone(), SharedString::from(*lbl));
                }
            }
        }
        self.masonry_state
            .borrow_mut()
            .set_compare_labels_by_path(&by_path);
    }

    fn flush_pending_syncs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.needs_filter_options_sync {
            self.needs_filter_options_sync = false;
            let models = self.cached_models.clone();
            let samplers = self.cached_samplers.clone();
            self.sidebar.update(cx, |sb, cx| {
                sb.filter_panel.update(cx, |fp, cx| {
                    fp.set_filter_options(models, samplers, window, cx);
                });
            });
        }

        if self.needs_inspector_clear_sim {
            self.needs_inspector_clear_sim = false;
            self.inspector.update(cx, |ins, cx| {
                let n = ins.similarity_num_tags;
                ins.set_similarity_state(false, n, Vec::new(), cx);
            });
        }

        if self.needs_view_sync {
            self.needs_view_sync = false;

            // Preserve any already-decoded aspect ratios in MasonryState using Copy integer keys
            // `(stable_id, mtime)` with zero String allocations.
            let prev_dims: HashMap<(u64, u64), (u32, u32)> = {
                let ms = self.masonry_state.borrow();
                ms.items
                    .iter()
                    .filter(|it| it.width > 0 && it.height > 0)
                    .map(|it| ((it.id, it.mtime), (it.width, it.height)))
                    .collect()
            };

            if self.library.view_mode == ViewMode::Triage {
                self.triage_panel.update(cx, |tp, cx| {
                    tp.sync_state(
                        &self.library,
                        &self.session,
                        &self.search_filter,
                        self.folder_epoch,
                        window,
                        cx,
                    );
                });
            } else {
                self.sidebar.update(cx, |sb, cx| {
                    sb.sync_state(
                        &self.library,
                        &self.session,
                        self.folder_epoch,
                        self.is_searching,
                        window,
                        cx,
                    );
                });
            }

            if !prev_dims.is_empty() {
                let mut ms = self.masonry_state.borrow_mut();
                let mut restored = Vec::new();
                for (ix, it) in ms.items.iter().enumerate() {
                    if it.width == 0 || it.height == 0 {
                        if let Some(&(w, h)) = prev_dims.get(&(it.id, it.mtime)) {
                            restored.push((ix, w, h));
                        }
                    }
                }
                for (ix, w, h) in restored {
                    ms.set_item_dims(ix, w, h);
                }
            }
            self.sync_compare_labels_in_masonry(cx);
        }

        if self.needs_compare_sync {
            self.needs_compare_sync = false;
            let imgs = self.library.images.clone();
            let rec = self.session.recursive;
            self.compare_view.update(cx, |cv, cx| {
                cv.sync_library(&imgs, rec, window, cx);
            });
        }

        if self.needs_single_load {
            self.needs_single_load = false;
            self.on_current_image_changed(cx);
        }
    }

    fn set_folder_menu_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.folder_menu_open = open;
        if open {
            self.escape_stack.push("folder-menu", 50);
        } else {
            self.escape_stack.pop("folder-menu");
        }
        cx.notify();
    }

    fn open_overlay(&mut self, overlay: ActiveOverlay, cx: &mut Context<Self>) {
        for id in [
            "settings-modal",
            "open-folder-dialog",
            "nas-move-dialog",
            "prompt-studio",
            "image-tools",
            "tag-refiner",
            "folder-confirm",
        ] {
            self.escape_stack.pop(id);
        }
        match &overlay {
            ActiveOverlay::None => {}
            ActiveOverlay::Settings => self.escape_stack.push("settings-modal", 40),
            ActiveOverlay::OpenFolder => self.escape_stack.push("open-folder-dialog", 40),
            ActiveOverlay::NasMove => self.escape_stack.push("nas-move-dialog", 40),
            ActiveOverlay::PromptStudio(_) => self.escape_stack.push("prompt-studio", 30),
            ActiveOverlay::ImageTools(_) => self.escape_stack.push("image-tools", 30),
            ActiveOverlay::TagRefiner => self.escape_stack.push("tag-refiner", 35),
            ActiveOverlay::Confirm(_) => self.escape_stack.push("folder-confirm", 40),
        }
        self.active_overlay = overlay;
        cx.notify();
    }

    fn close_overlay(&mut self, cx: &mut Context<Self>) {
        self.open_overlay(ActiveOverlay::None, cx);
    }

    fn set_debug_panel_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.debug_panel_open = open;
        if open {
            self.debug_panel.refresh_from_services(
                &self.core.app_data_dir,
                &self.core.db,
                self.session.folder_path.as_deref(),
                self.core.mobile_controller.status(),
            );
            self.escape_stack.push("debug-panel", 20);
        } else {
            self.escape_stack.pop("debug-panel");
        }
        cx.notify();
    }

    fn custom_input_focus_and_ime(&self, window: &Window, cx: &App) -> (bool, bool) {
        let inspector_focused = self
            .inspector
            .read(cx)
            .has_focused_selectable_text(window, cx);
        let compare_focused = self
            .compare_state
            .read(cx)
            .any_selectable_focused(window, cx);
        let prompt_studio_pair = self
            .prompt_studio
            .as_ref()
            .map(|ps| ps.read(cx).has_focused_custom_input(window, cx))
            .unwrap_or((false, false));
        let tag_refiner_pair = self
            .tag_refiner
            .as_ref()
            .map(|tr| tr.read(cx).has_focused_custom_input(window, cx))
            .unwrap_or((false, false));
        let image_tools_pair = self
            .image_tools
            .as_ref()
            .map(|it| it.read(cx).has_focused_custom_input(window, cx))
            .unwrap_or((false, false));

        let selectable_focused = inspector_focused
            || compare_focused
            || prompt_studio_pair.1
            || tag_refiner_pair.1
            || image_tools_pair.1;

        let mut custom_ime_focused = false;
        let mut custom_ime_composing =
            prompt_studio_pair.0 || tag_refiner_pair.0 || image_tools_pair.0;
        for ime_ent in &self.custom_ime_inputs {
            let s = ime_ent.read(cx);
            if s.focus_handle(cx).is_focused(window) {
                custom_ime_focused = true;
                if s.should_suppress_action_for_ime(s.hwnd) {
                    custom_ime_composing = true;
                    break;
                }
            }
        }
        (
            custom_ime_composing,
            selectable_focused || custom_ime_focused,
        )
    }

    fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        self.library.view_mode = mode;
        self.set_folder_menu_open(false, cx);
        self.close_overlay(cx);
        let triage = mode == ViewMode::Triage;
        self.masonry_state.borrow_mut().set_triage_mode(triage);
        self.masonry_state
            .borrow_mut()
            .set_cols(self.session.columns_for(mode));
        if !self.library.images.is_empty() {
            self.masonry_state
                .borrow_mut()
                .request_reveal(Some(self.library.current_index));
        }
        self.needs_view_sync = true;
        if mode == ViewMode::Compare {
            self.needs_compare_sync = true;
        }
        if mode == ViewMode::Single {
            self.last_loaded_image_key = None;
            self.needs_single_load = true;
        }
        self.schedule_persist_session_settings(cx);
        cx.notify();
    }

    fn render_overlay_panel(&self, _cx: &mut Context<Self>) -> Option<AnyElement> {
        match &self.active_overlay {
            ActiveOverlay::PromptStudio(_) => self
                .prompt_studio
                .as_ref()
                .map(|ps| ps.clone().into_any_element()),
            ActiveOverlay::TagRefiner => self
                .tag_refiner
                .as_ref()
                .map(|tr| tr.clone().into_any_element()),
            ActiveOverlay::ImageTools(_) => self
                .image_tools
                .as_ref()
                .map(|it| it.clone().into_any_element()),
            _ => None,
        }
    }
}

impl Render for ComfyShellApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.library.has_active_filter = self.is_searching || self.search_filter.has_criteria();
        self.flush_pending_syncs(window, cx);
        self.masonry_state
            .borrow_mut()
            .flush_pending_drops(window, cx);
        self.zoom_state.update(cx, |zs, cx| {
            zs.flush_pending_drops(window, cx);
        });
        self.compare_state.update(cx, |cs, cx| {
            cs.flush_pending_drops(window, cx);
        });
        if let Some(it) = self.image_tools.clone() {
            it.update(cx, |panel, cx| {
                panel.flush_pending_drops(window, cx);
            });
        }

        self.masonry_state.borrow_mut().workspace_focused = self.focus_handle.is_focused(window);

        let sink = self.action_sink(cx);
        let action_target_count = self.library.action_target_count();
        let nsfw_tags_configured = self.nsfw_tags_configured;

        if self.inspector.read(cx).collapsed != self.session.inspector_collapsed {
            let collapsed = self.session.inspector_collapsed;
            self.inspector.update(cx, |ins, _| {
                ins.collapsed = collapsed;
            });
        }

        let header_props = views::header::HeaderProps {
            folder_path: self.session.folder_path.clone(),
            recent_folders: self.session.recent_folders.clone(),
            current_subfolders: self.header_subfolders.clone(),
            sibling_folders: self.header_sibling_folders.clone(),
            view_mode: self.library.view_mode,
            recursive: self.session.recursive,
            image_count: self.library.images.len(),
            checked_count: self.library.checked_indices.len(),
            action_target_count,
            is_trash_folder: self.is_trash_folder(),
            can_undo: !self.undo_stack.is_empty(),
            inspector_collapsed: self.session.inspector_collapsed,
            debug_panel_open: self.debug_panel_open,
            folder_actions_state: FolderActionsMenuState {
                has_folder: self.session.folder_path.is_some(),
                has_selection_or_current: action_target_count > 0,
                nsfw_tags_configured,
            },
            index_progress: self.index_progress.clone(),
            active_overlay: self.active_overlay.clone(),
        };

        let header = views::header::render_app_header(&header_props, sink.clone(), cx);

        let workspace: AnyElement = match self.library.view_mode {
            ViewMode::Single => views::single::render_single_view(
                &self.library,
                self.session.folder_path.as_deref(),
                &self.sidebar,
                &self.zoom_state,
                &self.inspector,
                sink.clone(),
                window,
                cx,
            )
            .into_any_element(),
            ViewMode::Batch => views::batch::render_batch_view(
                &self.library,
                self.session.folder_path.as_deref(),
                self.is_trash_folder(),
                &self.sidebar,
                &self.inspector,
                self.tile_miss_cb.as_ref(),
                sink.clone(),
                window,
                cx,
            )
            .into_any_element(),
            ViewMode::Triage => self
                .triage_panel
                .update(cx, |tp, cx| {
                    tp.render_triage(
                        &self.library,
                        self.is_trash_folder(),
                        !self.undo_stack.is_empty(),
                        window,
                        cx,
                    )
                })
                .into_any_element(),
            ViewMode::Compare => {
                let cmp_el = self.compare_view.clone().into_any_element();
                self.sidebar.update(cx, |sb, cx| {
                    sb.render_with_main_content(
                        "compare-sidebar-split",
                        &self.library,
                        self.session.folder_path.as_deref(),
                        cmp_el,
                        window,
                        cx,
                    )
                    .into_any_element()
                })
            }
        };

        let mut root = div()
            .id("comfy-shell-root")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(theme::SOLID_BASE))
            .text_color(rgb(theme::TEXT_PRIMARY))
            .key_context("ViewerWorkspace")
            .track_focus(&self.focus_handle)
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.accept_dropped_paths(paths.paths().to_vec(), window, cx);
            }))
            .child(header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .overflow_hidden()
                    .child(workspace)
                    .children(self.render_overlay_panel(cx).map(|overlay| {
                        div()
                            .id("active-overlay-sheet")
                            .occlude()
                            .absolute()
                            .inset_0()
                            .flex()
                            .flex_col()
                            .bg(rgb(theme::SOLID_BASE))
                            .child(overlay)
                    })),
            );

        if self.debug_panel_open {
            root = root.child(div().absolute().bottom(px(16.)).left(px(16.)).child(
                views::debug_panel::render_debug_panel(&self.debug_panel, sink.clone()),
            ));
        }

        root = root
            .children(views::toast::render_toast_overlay(&self.toasts, sink))
            .children(self.context_menu.render());

        root
    }
}

impl Drop for ComfyShellApp {
    fn drop(&mut self) {
        self.flush_session_settings_if_dirty();
    }
}

fn handle_comfy_keystroke(
    ent: &Entity<ComfyShellApp>,
    event: &KeystrokeEvent,
    window: &mut Window,
    cx: &mut App,
) {
    let (custom_ime_composing, custom_text_input_focused, custom_ime_inputs) = {
        let s = ent.read(cx);
        let (ime_comp, focused) = s.custom_input_focus_and_ime(window, cx);
        (ime_comp, focused, s.custom_ime_inputs.clone())
    };

    if custom_ime_composing && matches!(event.keystroke.key.as_str(), "enter" | "return" | "escape")
    {
        for ime_ent in &custom_ime_inputs {
            let matches_focused = {
                let s = ime_ent.read(cx);
                s.focus_handle(cx).is_focused(window) && s.should_suppress_action_for_ime(s.hwnd)
            };
            if matches_focused {
                ime_ent.update(cx, |s, cx| match event.keystroke.key.as_str() {
                    "enter" | "return" => {
                        let _ = s.handle_enter(window, cx);
                    }
                    "escape" => {
                        let _ = s.handle_escape(window, cx);
                    }
                    _ => {}
                });
                break;
            }
        }
        cx.stop_propagation();
        return;
    }

    if app_state::intercept_component_input_ime_keystroke(event, custom_ime_composing, window, cx) {
        return;
    }

    let (
        shortcuts,
        has_images,
        context_menu_open,
        dropdown_open,
        overlay_open,
        debug_panel_open,
        hwnd_opt,
        ime_active_flag,
    ) = {
        let s = ent.read(cx);
        let filter_dropdown_open = s
            .sidebar
            .read(cx)
            .filter_panel
            .read(cx)
            .has_open_dropdown(cx);
        let image_tools_popover_open = matches!(s.active_overlay, ActiveOverlay::ImageTools(_))
            && s.image_tools
                .as_ref()
                .is_some_and(|it| it.read(cx).has_open_popover(cx));
        let gpui_popup_open = gpui_kit::base::GlobalState::is_in_deferred_context(cx);
        (
            s.shortcuts.clone(),
            !s.library.images.is_empty(),
            s.context_menu.is_open(),
            filter_dropdown_open
                || s.folder_menu_open
                || image_tools_popover_open
                || gpui_popup_open,
            s.active_overlay != ActiveOverlay::None,
            s.debug_panel_open,
            s.hwnd,
            Arc::clone(&s.ime_active_flag),
        )
    };

    let Some(cmd) = shortcuts.resolve_keystroke(&event.keystroke, has_images) else {
        return;
    };

    let guard = collect_shortcut_guard(
        hwnd_opt,
        &ime_active_flag,
        custom_ime_composing,
        custom_text_input_focused,
        context_menu_open,
        dropdown_open,
        overlay_open,
        debug_panel_open,
        window,
        cx,
    );

    if should_dispatch_viewer_shortcut(cmd, &guard) {
        if cmd == ViewerCommand::EscapeTopLayer {
            if !guard.dropdown_open && window.has_focused_input(cx) {
                let transient_ai_size_ps = {
                    let s = ent.read(cx);
                    if matches!(
                        s.active_overlay,
                        ActiveOverlay::PromptStudio(PromptStudioTab::AiComposer)
                    ) {
                        s.prompt_studio.as_ref().and_then(|ps| {
                            ps.read(cx)
                                .is_ai_composer_size_input_focused(window, cx)
                                .then(|| ps.clone())
                        })
                    } else {
                        None
                    }
                };
                let target_focus = {
                    let s = ent.read(cx);
                    match &s.active_overlay {
                        ActiveOverlay::ImageTools(_) => s
                            .image_tools
                            .as_ref()
                            .map(|it| it.read(cx).focus_handle_for_active_tab(cx))
                            .unwrap_or_else(|| s.focus_handle.clone()),
                        ActiveOverlay::PromptStudio(_) => s
                            .prompt_studio
                            .as_ref()
                            .map(|ps| ps.read(cx).focus_handle(cx))
                            .unwrap_or_else(|| s.focus_handle.clone()),
                        ActiveOverlay::TagRefiner => s
                            .tag_refiner
                            .as_ref()
                            .map(|tr| tr.read(cx).focus_handle(cx))
                            .unwrap_or_else(|| s.focus_handle.clone()),
                        _ => s.focus_handle.clone(),
                    }
                };
                target_focus.focus(window, cx);
                if let Some(ps) = transient_ai_size_ps {
                    let _ = ps.update(cx, |p, cx| p.handle_escape(window, cx));
                }
                cx.stop_propagation();
                return;
            }
            let (overlay, tr_opt, ps_opt, it_opt) = {
                let s = ent.read(cx);
                (
                    s.active_overlay.clone(),
                    s.tag_refiner.clone(),
                    s.prompt_studio.clone(),
                    s.image_tools.clone(),
                )
            };
            match overlay {
                ActiveOverlay::TagRefiner => {
                    if tr_opt.is_some_and(|tr| tr.update(cx, |t, cx| t.handle_escape(window, cx))) {
                        cx.stop_propagation();
                        return;
                    }
                }
                ActiveOverlay::PromptStudio(_) => {
                    if ps_opt.is_some_and(|ps| ps.update(cx, |p, cx| p.handle_escape(window, cx))) {
                        cx.stop_propagation();
                        return;
                    }
                }
                ActiveOverlay::ImageTools(_) => {
                    if let Some(it) = it_opt {
                        let handled = it.update(cx, |p, cx| p.handle_escape(window, cx));
                        if !handled {
                            ent.update(cx, |this, cx| this.close_overlay(cx));
                        }
                        cx.stop_propagation();
                        return;
                    }
                }
                _ => {}
            }
        }
        let handled = ent.update(cx, |this, cx| {
            let now = Instant::now();
            let is_rapid_repeat = this.last_keystroke_cmd.is_some_and(|(prev_cmd, prev_at)| {
                prev_cmd == cmd && now.duration_since(prev_at) < Duration::from_millis(180)
            });
            if is_rapid_repeat
                && matches!(
                    cmd,
                    ViewerCommand::KeepImage
                        | ViewerCommand::TrashOrDelete
                        | ViewerCommand::UndoLastMove
                        | ViewerCommand::RedoLastMove
                        | ViewerCommand::ReloadFolder
                )
            {
                return true;
            }
            this.last_keystroke_cmd = Some((cmd, now));
            this.last_keystroke_was_repeat = is_rapid_repeat;
            let ok = this.dispatch_command(cmd, window, cx);
            this.last_keystroke_was_repeat = false;
            ok
        });
        if handled {
            cx.stop_propagation();
        }
    }
}

pub(crate) fn run_comfy_shell(open_path: Option<PathBuf>) {
    let core_services = match startup::CoreServices::init(true) {
        Ok(svc) => Arc::new(svc),
        Err(err) => {
            eprintln!("CoreServices init failed: {err}");
            std::process::exit(1);
        }
    };

    let tokio_rt = match tokio_bridge::AppTokioRuntime::new() {
        Ok(rt) => Arc::new(rt),
        Err(err) => {
            eprintln!("AppTokioRuntime failed to start: {err}");
            std::process::exit(1);
        }
    };

    mobile_host::register_mobile_shutdown_hook(
        &tokio_rt,
        Arc::clone(&core_services.mobile_controller),
    );

    let shared_ai_composer = Arc::new(SharedAiComposerService::new(
        core_services.app_data_dir.clone(),
    ));
    let ai_for_shutdown = Arc::clone(&shared_ai_composer);
    tokio_rt.register_shutdown_hook(
        "ai-composer-ml",
        Box::new(move || {
            Box::pin(async move {
                ai_for_shutdown.shutdown().await;
            })
        }),
    );

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            theme::init_theme(cx);
            ime::bind_ime_text_input_keys(cx);
            selectable_text::ensure_key_bindings(cx);
            app_state::bind_viewer_fixed_keys(cx);

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1360.), px(860.)),
                    cx,
                ))),
                ..Default::default()
            };

            let rt_for_close = Arc::clone(&tokio_rt);
            let core_for_close = Arc::clone(&core_services);
            let ai_for_close = Arc::clone(&shared_ai_composer);
            let main_window_handle: Arc<Mutex<Option<AnyWindowHandle>>> =
                Arc::new(Mutex::new(None));
            let main_window_for_close = Arc::clone(&main_window_handle);
            let main_app_entity: Arc<Mutex<Option<gpui_kit::WeakEntity<ComfyShellApp>>>> =
                Arc::new(Mutex::new(None));
            let main_app_for_close = Arc::clone(&main_app_entity);

            cx.on_window_closed(move |cx, window_id| {
                let is_main = main_window_for_close
                    .lock()
                    .ok()
                    .and_then(|g| *g)
                    .is_some_and(|h| h.window_id() == window_id);
                if is_main {
                    if let Some(weak_app) = main_app_for_close.lock().ok().and_then(|g| g.clone()) {
                        let _ = weak_app.update(cx, |app, _| {
                            if app.record_current_folder_position() {
                                app.session_settings_dirty = true;
                            }
                            app.flush_session_settings_if_dirty();
                        });
                    }
                    let ctrl = Arc::clone(&core_for_close.mobile_controller);
                    let ai = Arc::clone(&ai_for_close);
                    let _ = rt_for_close.spawn_on_tokio(async move {
                        let _ = ctrl.stop().await;
                        ai.shutdown().await;
                    });
                    cx.quit();
                }
            })
            .detach();

            let core_for_win = Arc::clone(&core_services);
            let rt_for_win = Arc::clone(&tokio_rt);
            let ai_for_win = Arc::clone(&shared_ai_composer);
            let open_path_for_win = open_path.clone();

            let (window_handle, app_entity) =
                gpui_kit::open_window(options, cx, move |window, cx| {
                    let hwnd = win32_shell::extract_win32_hwnd(window)
                        .ok()
                        .or_else(|| ime::extract_hwnd(window));
                    let ime_active_flag = Arc::new(AtomicBool::new(false));
                    let ime_hook_installed = hwnd.is_some_and(|h| {
                        ime::install_ime_subclass_hook(h, ime_active_flag.clone()).is_ok()
                    });

                    let (drop_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(32);
                    let wm_drop_fallback_installed = hwnd.is_some_and(|h| {
                        let diag = win32_shell::inspect_ole_drop_target(h);
                        if diag.ole_drop_target_registered {
                            false
                        } else if let Ok(res) =
                            win32_shell::install_wm_dropfiles_fallback(h, drop_tx, false)
                        {
                            if let Some(guard) = res.guard {
                                guard.detach();
                            }
                            res.installed
                        } else {
                            false
                        }
                    });

                    let entity = cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core_for_win),
                            Arc::clone(&rt_for_win),
                            Arc::clone(&ai_for_win),
                            open_path_for_win.clone(),
                            hwnd,
                            ime_active_flag.clone(),
                            ime_hook_installed,
                            wm_drop_fallback_installed,
                            drop_rx,
                            window,
                            cx,
                        )
                    });

                    let weak_ent = entity.downgrade();
                    cx.intercept_keystrokes(
                        move |event: &KeystrokeEvent, window: &mut Window, cx: &mut App| {
                            let Some(ent) = weak_ent.upgrade() else {
                                return;
                            };
                            handle_comfy_keystroke(&ent, event, window, cx);
                        },
                    )
                    .detach();

                    entity
                })
                .expect("open ComfyView GPUI main window");

            if let Ok(mut guard) = main_window_handle.lock() {
                *guard = Some(window_handle);
            }
            if let Ok(mut guard) = main_app_entity.lock() {
                *guard = Some(app_entity.downgrade());
            };
        });
}
