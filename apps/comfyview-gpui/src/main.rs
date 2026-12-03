use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use comfy_core::db::DbState;
use comfy_core::file_ops;
use comfy_core::metadata;
use comfy_core::nas_assist;
use comfy_core::paths::{normalize_folder_scope, normalize_path};
use comfy_core::scanner::{self, FolderDelta, IndexProgress, ScanEvent};
use comfy_core::settings::FolderPosition;
use comfy_core::thumbnails::{RgbaThumbnail, ThumbPriority, ThumbScheduler};
use comfy_core::types::ImageInfo;
use comfyview_gpui::{
    app_state::{
        self, collect_shortcut_guard, should_dispatch_viewer_shortcut, ActiveOverlay,
        EscapeLayerStack, FolderActionConfirm, FolderActionKind, FolderActionsMenuState,
        FolderPositionDto, ImageItemDto, ImageMetadataDto, ImageToolTab, LibraryViewModel,
        PromptStudioTab, SearchFilterState, SessionViewModel, ShortcutsConfig, ToastLevel,
        ToastQueue, UndoAction, UndoActionKind, UndoImageEntry, UndoStack, ViewMode, ViewerCommand,
        MAX_FOLDER_POSITIONS,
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
    views::{self, ActionSink, ShellViewAction},
    win32_shell, PocItemStatus, PocVerifyReport,
};
use gpui_kit::component::WindowExt as _;
use gpui_kit::{
    div, point, px, rgb, size, AnyElement, AnyWindowHandle, App, AppContext, AsyncApp,
    AsyncWindowContext, Bounds, ClickEvent, ClipboardItem, Context, ElementId, Entity,
    ExternalPaths, FocusHandle, Focusable as _, InteractiveElement, IntoElement, KeystrokeEvent,
    ParentElement, Render, SharedString, Stateful, StatefulInteractiveElement, Styled,
    Subscription, Task, Window, WindowBounds, WindowOptions,
};
use mobile_core::MobileServerStatus;

const VERIFY_SCROLL_FRAMES: usize = 120;
const VERIFY_SCROLL_STEP_PX: f32 = 140.0;
const VERIFY_LRU_MAX_ENTRIES: usize = 48;
const VERIFY_TIMEOUT_SECS: u64 = 90;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PocTab {
    Ime,
    SelectableText,
    Masonry,
    TokioBridge,
    Win32Shell,
}

impl PocTab {
    const ALL: [PocTab; 5] = [
        PocTab::Ime,
        PocTab::SelectableText,
        PocTab::Masonry,
        PocTab::TokioBridge,
        PocTab::Win32Shell,
    ];

    fn id(self) -> &'static str {
        match self {
            PocTab::Ime => "tab-ime",
            PocTab::SelectableText => "tab-selectable-text",
            PocTab::Masonry => "tab-masonry",
            PocTab::TokioBridge => "tab-tokio-bridge",
            PocTab::Win32Shell => "tab-win32-shell",
        }
    }

    fn label(self) -> &'static str {
        match self {
            PocTab::Ime => "1. Korean IME",
            PocTab::SelectableText => "2. SelectableText",
            PocTab::Masonry => "3. 10k Masonry & LRU",
            PocTab::TokioBridge => "4. Tokio Axum Bridge",
            PocTab::Win32Shell => "5. rfd HWND & OLE Drop",
        }
    }
}

fn generate_sample_image_blobs() -> Arc<Vec<Vec<u8>>> {
    let mut blobs = Vec::with_capacity(12);
    for i in 0..6u64 {
        let (w, h) = if i % 2 == 0 { (160, 224) } else { (224, 160) };
        if let Ok(png) = masonry::generate_synthetic_png_bytes(w, h, i + 1) {
            blobs.push(png);
        }
        if let Ok(jpg) = masonry::generate_synthetic_jpeg_bytes(w, h, i + 101) {
            blobs.push(jpg);
        }
    }
    Arc::new(blobs)
}

fn poc_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
) -> Stateful<gpui_kit::Div> {
    div()
        .id(id)
        .px_3()
        .py_1p5()
        .rounded_md()
        .border_1()
        .cursor_pointer()
        .text_xs()
        .border_color(if active { rgb(0x3b82f6) } else { rgb(0x303642) })
        .bg(if active { rgb(0x1d4ed8) } else { rgb(0x1f242d) })
        .text_color(if active { rgb(0xffffff) } else { rgb(0xd4d4d8) })
        .hover(|s| s.bg(if active { rgb(0x2563eb) } else { rgb(0x2a303c) }))
        .child(label.into())
}

fn info_row(label: impl Into<SharedString>, value: impl Into<SharedString>) -> gpui_kit::Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .py_1()
        .border_b_1()
        .border_color(rgb(0x232731))
        .child(
            div()
                .text_xs()
                .text_color(rgb(0x9ca3af))
                .child(label.into()),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(0xf4f4f5))
                .child(value.into()),
        )
}

struct PocApp {
    active_tab: PocTab,
    hwnd: Option<isize>,
    frame_count: u64,

    // Item 1: Windows Korean IME
    ime_input: ime::ImeTextInput,
    ime_active_flag: Arc<AtomicBool>,
    ime_hook_installed: bool,
    _ime_keystroke_sub: Subscription,

    // Item 2: SelectableText
    selectable_state: Entity<selectable_text::SelectableTextState>,
    selectable_view: Entity<selectable_text::SelectableText>,
    copy_feedback: Option<String>,

    // Item 3: 10,000+ Virtualized Masonry & GPU Texture LRU
    masonry_state: Rc<RefCell<masonry::MasonryState>>,
    masonry_blobs: Arc<Vec<Vec<u8>>>,
    masonry_cols: usize,
    masonry_folder_epoch: u64,

    // Item 4: smol + tokio Axum bridge
    bridge_addr: Option<SocketAddr>,
    bridge_error: Option<String>,
    _bridge_listener_task: Option<Task<()>>,
    bridge_roundtrip_status: Option<String>,
    bridge_last_metrics: Option<tokio_bridge::RoundtripMetrics>,
    bridge_running_check: bool,

    // Item 5: rfd HWND + OLE ExternalPaths drop
    drop_zone: Entity<win32_shell::DropZoneState>,
    picked_folder: Option<PathBuf>,
    picked_file: Option<PathBuf>,
    ole_diag: Option<win32_shell::OleDropDiagnostics>,

    // Verification mode state
    verify_stage_label: String,
    _focus_handle: FocusHandle,
}

impl PocApp {
    #[allow(clippy::too_many_arguments)]
    fn new(
        verify_mode: bool,
        hwnd: Option<isize>,
        bridge: Arc<Mutex<Option<tokio_bridge::TokioBridge>>>,
        bridge_addr: Option<SocketAddr>,
        bridge_error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        ime::bind_ime_text_input_keys(cx);
        let ime_input = ime::ImeTextInput::new(cx)
            .with_placeholder(
                "한글 / CJK / ASCII 입력 테스트 (Enter=Submit, Esc=Cancel)",
                cx,
            )
            .with_hwnd(hwnd, cx);
        let ime_active_flag = ime_input.state.read(cx).ime_active_flag.clone();
        let ime_hook_installed = if !verify_mode {
            hwnd.is_some_and(|raw| {
                ime::install_ime_subclass_hook(raw, ime_active_flag.clone()).is_ok()
            })
        } else {
            false
        };
        let _ime_keystroke_sub =
            ime::install_ime_keystroke_interceptor(ime_input.state.clone(), cx);

        let sample_prompt = "masterpiece, best quality, ultra-detailed, 1girl, blue_eyes, silver_hair, cinematic_lighting\n\
            한국어 프롬프트 테스트: 고해상도 일러스트레이션, 부드러운 역광, 세밀한 배경 묘사\n\
            Steps: 28, Sampler: Euler a, CFG scale: 7, Seed: 421908312, Model: animagine_xl_v31";
        let selectable_state =
            cx.new(|cx| selectable_text::SelectableTextState::new(sample_prompt, cx));
        let state_for_view = selectable_state.clone();
        let selectable_view = cx.new(|cx| {
            cx.observe(&state_for_view, |_, _, cx| cx.notify()).detach();
            selectable_text::SelectableText::new(state_for_view)
        });

        let items = masonry::generate_poc_items(10_000);
        let max_entries = if verify_mode {
            VERIFY_LRU_MAX_ENTRIES
        } else {
            masonry::DEFAULT_MAX_CACHE_ENTRIES
        };
        let masonry_cols = 5;
        let masonry_state = Rc::new(RefCell::new(masonry::MasonryState::new(
            items,
            masonry_cols,
            max_entries,
            masonry::DEFAULT_MAX_CACHE_BYTES,
        )));
        let masonry_blobs = generate_sample_image_blobs();

        let entity = cx.entity();
        let _bridge_listener_task = bridge.lock().ok().and_then(|guard| {
            guard.as_ref().map(|b| {
                tokio_bridge::attach_bridge_listener(b, &entity, cx, |app, _cx| {
                    let masonry = app.masonry_state.borrow();
                    tokio_bridge::PocUiSnapshot {
                        frame_count: app.frame_count,
                        items_count: masonry.items.len(),
                        lru_entries: masonry.texture_cache.len(),
                    }
                })
            })
        });

        let drop_zone = cx.new(|_| win32_shell::DropZoneState::new());
        let ole_diag = hwnd.map(win32_shell::inspect_ole_drop_target);

        let active_tab = if verify_mode {
            PocTab::Masonry
        } else {
            PocTab::Ime
        };

        if !verify_mode {
            let focus = ime_input.focus_handle(cx);
            focus.focus(window, cx);
        }

        Self {
            active_tab,
            hwnd,
            frame_count: 0,
            ime_input,
            ime_active_flag,
            ime_hook_installed,
            _ime_keystroke_sub,
            selectable_state,
            selectable_view,
            copy_feedback: None,
            masonry_state,
            masonry_blobs,
            masonry_cols,
            masonry_folder_epoch: 0,
            bridge_addr,
            bridge_error,
            _bridge_listener_task,
            bridge_roundtrip_status: None,
            bridge_last_metrics: None,
            bridge_running_check: false,
            drop_zone,
            picked_folder: None,
            picked_file: None,
            ole_diag,
            verify_stage_label: if verify_mode {
                "Running automated live DX11 PoC verification...".to_string()
            } else {
                "Interactive PoC Shell".to_string()
            },
            _focus_handle: cx.focus_handle(),
        }
    }

    fn render_masonry_panel(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let weak_app = cx.entity().downgrade();
        let blobs = Arc::clone(&self.masonry_blobs);

        let grid = masonry::MasonryGrid::new("poc-masonry-grid", Rc::clone(&self.masonry_state))
            .on_tile_miss(move |idx, _item, key, _window, cx| {
                if blobs.is_empty() {
                    return;
                }
                let Some((cancel, permit, blob)) = weak_app.upgrade().and_then(|app_ent| {
                    let app = app_ent.read(cx);
                    let mut state = app.masonry_state.borrow_mut();
                    let cancel = state.decode_coordinator.register(key)?;
                    let permit = state.decode_permit.clone();
                    let blob = blobs[idx % blobs.len()].clone();
                    Some((cancel, permit, blob))
                }) else {
                    return;
                };

                let bg_task = cx.background_executor().spawn(async move {
                    let _guard = permit.acquire(Some(&cancel))?;
                    match masonry::decode_and_resize_to_render_image(
                        &blob,
                        key.target_size,
                        Some(&cancel),
                    ) {
                        Ok(Some((img, byte_len))) => Some((img, byte_len)),
                        _ => None,
                    }
                });

                let weak_done = weak_app.clone();
                cx.spawn(async move |async_cx: &mut AsyncApp| {
                    let decoded = bg_task.await;
                    let _ = weak_done.update(async_cx, |app, cx| {
                        let mut state = app.masonry_state.borrow_mut();
                        if let Some((img, byte_len)) = decoded {
                            state.insert_texture(key, img, Some(byte_len));
                        } else {
                            state.decode_coordinator.finish(&key);
                        }
                        cx.notify();
                    });
                })
                .detach();
            });

        let (
            item_count,
            painted_count,
            lru_entries,
            lru_max_entries,
            lru_bytes,
            evictions,
            hits,
            misses,
            in_flight,
            epoch,
        ) = {
            let s = self.masonry_state.borrow();
            (
                s.items.len(),
                s.last_painted_count,
                s.texture_cache.len(),
                s.texture_cache.max_entries(),
                s.texture_cache.current_bytes(),
                s.texture_cache.eviction_count(),
                s.paint_cache_hits,
                s.paint_cache_misses,
                s.decode_coordinator.in_flight_len(),
                s.folder_epoch,
            )
        };

        div()
            .flex_1()
            .w_full()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(0x161920))
                    .border_1()
                    .border_color(rgb(0x262b36))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .children([3usize, 5usize, 7usize].into_iter().map(|cols| {
                                poc_button(
                                    SharedString::from(format!("masonry-cols-{cols}")),
                                    format!("{cols} Cols"),
                                    self.masonry_cols == cols,
                                )
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, _window, cx| {
                                        this.masonry_cols = cols;
                                        this.masonry_state.borrow_mut().set_cols(cols);
                                        cx.notify();
                                    },
                                ))
                            }))
                            .child(
                                poc_button("masonry-epoch", "New Folder Epoch", false).on_click(
                                    cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        this.masonry_folder_epoch += 1;
                                        let next_epoch = this.masonry_folder_epoch;
                                        let new_items = masonry::generate_poc_items(10_000);
                                        this.masonry_state
                                            .borrow_mut()
                                            .set_items(new_items, Some(next_epoch));
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                poc_button("masonry-clear-lru", "Clear Texture LRU", false)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        let mut state = this.masonry_state.borrow_mut();
                                        let cleared = state.texture_cache.clear();
                                        state.pending_drops.extend(cleared);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0xa1a1aa))
                            .child(format!(
                                "items={item_count} | painted={painted_count} | lru={lru_entries}/{lru_max_entries} ({:.1} MiB) | evictions={evictions} | hits={hits} misses={misses} | in_flight={in_flight} | epoch={epoch}",
                                lru_bytes as f64 / (1024.0 * 1024.0)
                            )),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .min_h(px(0.))
                    .overflow_hidden()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(0x262b36))
                    .bg(rgb(0x101217))
                    .child(grid),
            )
    }

    fn render_ime_tab(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let input_state = self.ime_input.state.read(cx);
        let is_composing = input_state.is_composing();
        let marked_range = format!("{:?}", input_state.marked_range);
        let selected_range = format!("{:?}", input_state.selected_range);
        let content_preview = input_state.content.clone();
        let submit_count = input_state.submit_count;
        let escape_cancel_count = input_state.escape_cancel_count;
        let composition_commit_count = input_state.composition_commit_count;
        let composition_cancel_count = input_state.composition_cancel_count;
        let last_submitted = input_state
            .last_submitted_text
            .clone()
            .unwrap_or_else(|| "<none>".to_string());
        let hook_snapshot = self.hwnd.and_then(ime::ime_hook_metrics);

        div()
            .flex_1()
            .flex()
            .flex_col()
            .gap_4()
            .p_4()
            .rounded_md()
            .bg(rgb(0x161920))
            .border_1()
            .border_color(rgb(0x262b36))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(0xf4f4f5))
                            .child("PoC Item 1: Windows Korean (CJK) IME & Composition Defense"),
                    )
                    .child(
                        poc_button("ime-focus-btn", "Focus IME Input", false).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                let focus = this.ime_input.focus_handle(cx);
                                focus.focus(window, cx);
                            }),
                        ),
                    ),
            )
            .child(self.ime_input.clone())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(0x101217))
                    .border_1()
                    .border_color(rgb(0x232731))
                    .child(info_row(
                        "HWND / Subclass Hook Installed",
                        format!(
                            "{} / {}",
                            self.hwnd
                                .map_or_else(|| "None".to_string(), |h| format!("0x{h:X}")),
                            self.ime_hook_installed
                        ),
                    ))
                    .child(info_row(
                        "is_composing / win32_ime_active / marked / selected",
                        format!(
                            "{is_composing} / {} / {marked_range} / {selected_range}",
                            self.ime_active_flag.load(Ordering::Relaxed)
                        ),
                    ))
                    .child(info_row("Current Text", content_preview))
                    .child(info_row(
                        "enter_submit / escape_cancel",
                        format!("{submit_count} / {escape_cancel_count}"),
                    ))
                    .child(info_row(
                        "composition_commit / composition_cancel",
                        format!("{composition_commit_count} / {composition_cancel_count}"),
                    ))
                    .child(info_row("last_submitted_text", last_submitted))
                    .child(info_row(
                        "Win32 Hook Metrics",
                        match hook_snapshot {
                            Some(m) => format!(
                                "active={} start={} comp={} result={} end={} suppressed_ret={} suppressed_esc={}",
                                m.active,
                                m.start_count,
                                m.composition_count,
                                m.result_commit_count,
                                m.end_count,
                                m.suppressed_return_count,
                                m.suppressed_escape_count
                            ),
                            None => "not attached".to_string(),
                        },
                    )),
            )
    }

    fn render_selectable_text_tab(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let s = self.selectable_state.read(cx);
        let sel_range = format!("{:?}", s.selection_range());
        let selected_preview = s
            .selected_text()
            .unwrap_or_else(|| "<empty selection>".to_string());
        let line_count = s.line_count();
        let visual_rows = s.visual_row_count();

        div()
            .flex_1()
            .flex()
            .flex_col()
            .gap_4()
            .p_4()
            .rounded_md()
            .bg(rgb(0x161920))
            .border_1()
            .border_color(rgb(0x262b36))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div().text_sm().text_color(rgb(0xf4f4f5)).child(
                            "PoC Item 2: SelectableText (Drag, Double/Triple Click, Ctrl+C)",
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                poc_button("sel-all-btn", "Select All (Ctrl+A)", false).on_click(
                                    cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        this.selectable_state.update(cx, |s, cx| s.select_all(cx));
                                    }),
                                ),
                            )
                            .child(
                                poc_button("sel-copy-btn", "Copy Selection (Ctrl+C)", true)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        let ok =
                                            selectable_text::SelectableTextState::copy_to_clipboard(
                                                &this.selectable_state,
                                                cx,
                                            );
                                        this.copy_feedback = Some(if ok {
                                            "Copied selected text to Windows clipboard".to_string()
                                        } else {
                                            "No selection to copy".to_string()
                                        });
                                        cx.notify();
                                    })),
                            )
                            .child(poc_button("sel-clear-btn", "Clear", false).on_click(
                                cx.listener(|this, _: &ClickEvent, _window, cx| {
                                    this.selectable_state
                                        .update(cx, |s, cx| s.clear_selection(cx));
                                    this.copy_feedback = None;
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            .child(
                div()
                    .p_4()
                    .rounded_md()
                    .bg(rgb(0x101217))
                    .border_1()
                    .border_color(rgb(0x2c323f))
                    .child(self.selectable_view.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(0x101217))
                    .border_1()
                    .border_color(rgb(0x232731))
                    .child(info_row("Selection Byte Range", sel_range))
                    .child(info_row(
                        "Line Count / Visual Rows",
                        format!("{line_count} / {visual_rows}"),
                    ))
                    .child(info_row("Selected Slice", selected_preview))
                    .child(info_row(
                        "Clipboard Status",
                        self.copy_feedback
                            .clone()
                            .unwrap_or_else(|| "Idle (press Ctrl+C or Copy button)".to_string()),
                    )),
            )
    }

    fn render_tokio_bridge_tab(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let addr_str = self
            .bridge_addr
            .map_or_else(|| "Not started".to_string(), |a| format!("http://{a}"));
        let lru_entries = self.masonry_state.borrow().texture_cache.len();
        let items_count = self.masonry_state.borrow().items.len();

        div()
            .flex_1()
            .flex()
            .flex_col()
            .gap_4()
            .p_4()
            .rounded_md()
            .bg(rgb(0x161920))
            .border_1()
            .border_color(rgb(0x262b36))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(0xf4f4f5))
                            .child("PoC Item 4: smol (GPUI) + tokio (Axum) Coexistence Bridge"),
                    )
                    .child(
                        poc_button(
                            "bridge-run-btn",
                            if self.bridge_running_check {
                                "Running 32 Roundtrips..."
                            } else {
                                "Run 32 Live HTTP Roundtrips"
                            },
                            !self.bridge_running_check,
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                            let Some(addr) = this.bridge_addr else {
                                return;
                            };
                            if this.bridge_running_check {
                                return;
                            }
                            this.bridge_running_check = true;
                            this.bridge_roundtrip_status =
                                Some("Sending /health, /api/poc-echo, 32x /api/poc-status...".to_string());
                            cx.notify();

                            let bg_task = cx.background_executor().spawn(async move {
                                tokio_bridge::run_live_bridge_roundtrip(addr, 32)
                            });

                            cx.spawn(async move |weak, async_cx: &mut AsyncApp| {
                                let metrics = bg_task.await;
                                let _ = weak.update(async_cx, |app, cx| {
                                    app.bridge_running_check = false;
                                    app.bridge_roundtrip_status = Some(format!(
                                        "all_ok={} ({}/{} OK, p50={:.2}ms, p95={:.2}ms, max={:.2}ms)",
                                        metrics.all_ok,
                                        metrics.succeeded,
                                        metrics.total_requests,
                                        metrics.p50_ms,
                                        metrics.p95_ms,
                                        metrics.max_ms
                                    ));
                                    app.bridge_last_metrics = Some(metrics);
                                    cx.notify();
                                });
                            })
                            .detach();
                        })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(0x101217))
                    .border_1()
                    .border_color(rgb(0x232731))
                    .child(info_row("Axum Bound Address", addr_str))
                    .child(info_row(
                        "Startup Status",
                        self.bridge_error
                            .clone()
                            .unwrap_or_else(|| "Running on comfyview-tokio runtime".to_string()),
                    ))
                    .child(info_row(
                        "Live PocUiSnapshot",
                        format!(
                            "frame_count={} | items_count={} | lru_entries={}",
                            self.frame_count, items_count, lru_entries
                        ),
                    ))
                    .child(info_row(
                        "Last Roundtrip Result",
                        self.bridge_roundtrip_status
                            .clone()
                            .unwrap_or_else(|| "Not yet triggered".to_string()),
                    ))
                    .child(info_row(
                        "Server Threads",
                        self.bridge_last_metrics
                            .as_ref()
                            .map_or_else(|| "-".to_string(), |m| m.server_threads.join(", ")),
                    )),
            )
    }

    fn render_win32_shell_tab(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let diag_summary = match &self.ole_diag {
            Some(d) => format!(
                "HWND=0x{:X} valid={} ole_drop_target={} ptr=0x{:X} fallback={} ({})",
                d.hwnd,
                d.is_valid_window,
                d.ole_drop_target_registered,
                d.ole_drop_target_ptr,
                d.wm_dropfiles_fallback_installed,
                d.notes
            ),
            None => "HWND unavailable".to_string(),
        };

        div()
            .flex_1()
            .flex()
            .flex_col()
            .gap_4()
            .p_4()
            .rounded_md()
            .bg(rgb(0x161920))
            .border_1()
            .border_color(rgb(0x262b36))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div().text_sm().text_color(rgb(0xf4f4f5)).child(
                            "PoC Item 5: rfd HWND Parent Ownership & OLE ExternalPaths Drop",
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                poc_button("pick-folder-btn", "Open Folder (rfd HWND)", true)
                                    .on_click(cx.listener(|_this, _: &ClickEvent, window, cx| {
                                        let fut = win32_shell::open_folder_dialog(
                                            window,
                                            "ComfyView GPUI - Select Folder",
                                        );
                                        cx.spawn(async move |weak, async_cx: &mut AsyncApp| {
                                            let chosen = fut.await;
                                            let _ = weak.update(async_cx, |app, cx| {
                                                if let Some(path) = chosen {
                                                    app.picked_folder = Some(path);
                                                    cx.notify();
                                                }
                                            });
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                poc_button("pick-file-btn", "Open File (rfd HWND)", false)
                                    .on_click(cx.listener(|_this, _: &ClickEvent, window, cx| {
                                        let fut = win32_shell::open_file_dialog(
                                            window,
                                            "ComfyView GPUI - Select File",
                                        );
                                        cx.spawn(async move |weak, async_cx: &mut AsyncApp| {
                                            let chosen = fut.await;
                                            let _ = weak.update(async_cx, |app, cx| {
                                                if let Some(path) = chosen {
                                                    app.picked_file = Some(path);
                                                    cx.notify();
                                                }
                                            });
                                        })
                                        .detach();
                                    })),
                            )
                            .child(
                                poc_button("refresh-ole-btn", "Refresh OLE Diag", false).on_click(
                                    cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.hwnd = win32_shell::extract_win32_hwnd(window).ok();
                                        this.ole_diag =
                                            this.hwnd.map(win32_shell::inspect_ole_drop_target);
                                        cx.notify();
                                    }),
                                ),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(0x101217))
                    .border_1()
                    .border_color(rgb(0x232731))
                    .child(info_row("OleDropTargetInterface", diag_summary))
                    .child(info_row(
                        "Picked Folder",
                        self.picked_folder
                            .as_ref()
                            .map_or_else(|| "<none>".to_string(), |p| p.display().to_string()),
                    ))
                    .child(info_row(
                        "Picked File",
                        self.picked_file
                            .as_ref()
                            .map_or_else(|| "<none>".to_string(), |p| p.display().to_string()),
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .child(win32_shell::render_drop_zone(&self.drop_zone, cx)),
            )
    }
}

impl Render for PocApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frame_count += 1;

        let hwnd_badge = self
            .hwnd
            .map_or_else(|| "HWND: none".to_string(), |h| format!("HWND: 0x{h:X}"));
        let bridge_badge = self
            .bridge_addr
            .map_or_else(|| "Bridge: off".to_string(), |a| format!("Bridge: {a}"));

        let body = match self.active_tab {
            PocTab::Ime => self.render_ime_tab(cx),
            PocTab::SelectableText => self.render_selectable_text_tab(cx),
            PocTab::Masonry => self.render_masonry_panel(cx),
            PocTab::TokioBridge => self.render_tokio_bridge_tab(cx),
            PocTab::Win32Shell => self.render_win32_shell_tab(cx),
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x0d0f14))
            .text_color(rgb(0xf4f4f5))
            .p_3()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(0x161920))
                    .border_1()
                    .border_color(rgb(0x262b36))
                    .child(div().flex().items_center().gap_2().children(
                        PocTab::ALL.into_iter().map(|tab| {
                            poc_button(tab.id(), tab.label(), self.active_tab == tab).on_click(
                                cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.active_tab = tab;
                                    if tab == PocTab::Ime {
                                        let focus = this.ime_input.focus_handle(cx);
                                        focus.focus(window, cx);
                                    }
                                    cx.notify();
                                }),
                            )
                        }),
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .text_xs()
                            .text_color(rgb(0x9ca3af))
                            .child(self.verify_stage_label.clone())
                            .child(hwnd_badge)
                            .child(bridge_badge)
                            .child(format!("frame={}", self.frame_count)),
                    ),
            )
            .child(body)
    }
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

struct VerifySession {
    app_entity: Entity<PocApp>,
    bridge: Arc<Mutex<Option<tokio_bridge::TokioBridge>>>,
    bridge_addr: Option<SocketAddr>,
    exit_code: Arc<AtomicI32>,
    done_signal: Arc<(Mutex<bool>, Condvar)>,
    json_out: Option<PathBuf>,
    item1: Option<PocItemStatus>,
    item2: Option<PocItemStatus>,
    item5: Option<PocItemStatus>,
    bridge_rx: Option<async_channel::Receiver<tokio_bridge::RoundtripMetrics>>,
    mem_before: (u64, u64),
    mem_mid: (u64, u64),
    frame_draw_ms: Vec<f64>,
    max_painted_tiles: usize,
    last_frame_at: Option<Instant>,
}

fn schedule_verify_step(session: Rc<RefCell<VerifySession>>, step: usize, window: &Window) {
    window.on_next_frame(move |window, cx| {
        run_verify_step(session, step, window, cx);
    });
}

fn run_verify_step(
    session: Rc<RefCell<VerifySession>>,
    step: usize,
    window: &mut Window,
    cx: &mut App,
) {
    // Frame 0: let the initial window settle, run Items 1 & 5, spawn Item 4 HTTP roundtrips,
    // and run Item 2 asynchronously via `window.spawn` + timer yields before starting Item 3 frames.
    if step == 0 {
        let item1 = ime::run_live_ime_check(window, cx);
        let item5 = win32_shell::run_live_win32_shell_check(window, cx);
        let mem_before = masonry::process_memory_bytes();

        let (bridge_addr, app_entity) = {
            let s = session.borrow();
            (s.bridge_addr, s.app_entity.clone())
        };

        let (tx, rx) = async_channel::bounded::<tokio_bridge::RoundtripMetrics>(1);
        if let Some(addr) = bridge_addr {
            let _ = std::thread::Builder::new()
                .name("poc-verify-http".to_string())
                .spawn(move || {
                    let metrics = tokio_bridge::run_live_bridge_roundtrip(addr, 32);
                    let _ = tx.send_blocking(metrics);
                });
        } else {
            let _ = tx.send_blocking(tokio_bridge::RoundtripMetrics {
                addr: "unbound".to_string(),
                total_requests: 32,
                sequential_count: 0,
                concurrent_count: 0,
                succeeded: 0,
                failed: 32,
                health_ok: false,
                echo_ok: false,
                echo_sequence: 0,
                min_ms: 0.0,
                p50_ms: 0.0,
                p95_ms: 0.0,
                max_ms: 0.0,
                first_frame_count: 0,
                last_frame_count: 0,
                server_threads: Vec::new(),
                all_ok: false,
                error: Some("TokioBridge failed to start".to_string()),
            });
        }

        {
            let mut s = session.borrow_mut();
            s.item1 = Some(item1);
            s.item5 = Some(item5);
            s.mem_before = mem_before;
            s.bridge_rx = Some(rx);
        }

        app_entity.update(cx, |app, cx| {
            app.verify_stage_label =
                "Verifying Item 2 (SelectableText OS clipboard roundtrip)...".to_string();
            cx.notify();
        });

        let session_for_item2 = Rc::clone(&session);
        let app_entity_for_item2 = app_entity.clone();
        window
            .spawn(cx, async move |async_cx: &mut AsyncWindowContext| {
                let item2 = selectable_text::run_live_selectable_text_check_async(async_cx).await;
                {
                    let mut s = session_for_item2.borrow_mut();
                    s.item2 = Some(item2);
                    s.last_frame_at = Some(Instant::now());
                }
                let _ = async_cx.update(|window, cx| {
                    app_entity_for_item2.update(cx, |app, cx| {
                        app.verify_stage_label =
                            "Verifying Item 3 (120 DX11 frames) + Item 4 (Tokio HTTP)..."
                                .to_string();
                        app.masonry_state
                            .borrow()
                            .scroll_handle
                            .set_offset(point(px(0.0), px(0.0)));
                        cx.notify();
                    });
                    schedule_verify_step(session_for_item2, 1, window);
                });
            })
            .detach();
        return;
    }

    // Steps 1..=VERIFY_SCROLL_FRAMES: drive 120 live DX11 frames scrolling 10k masonry items.
    let app_entity = session.borrow().app_entity.clone();
    {
        let mut s = session.borrow_mut();
        if let Some(prev) = s.last_frame_at {
            s.frame_draw_ms.push(prev.elapsed().as_secs_f64() * 1000.0);
        }
        let painted = app_entity
            .read(cx)
            .masonry_state
            .borrow()
            .last_painted_count;
        s.max_painted_tiles = s.max_painted_tiles.max(painted);
        if step == VERIFY_SCROLL_FRAMES / 2 {
            s.mem_mid = masonry::process_memory_bytes();
        }
        s.last_frame_at = Some(Instant::now());
    }

    if step < VERIFY_SCROLL_FRAMES {
        let next_y = -(step as f32 * VERIFY_SCROLL_STEP_PX);
        app_entity.update(cx, |app, cx| {
            app.masonry_state
                .borrow()
                .scroll_handle
                .set_offset(point(px(0.0), px(next_y)));
            cx.notify();
        });
        schedule_verify_step(session, step + 1, window);
        return;
    }

    // Completed 120 live DX11 frames: collect Item 3 metrics and finish Item 4 + shutdown.
    let mem_after = masonry::process_memory_bytes();
    let bench = masonry::run_masonry_benchmarks();

    let (
        items_total,
        lru_capacity,
        lru_entries,
        lru_bytes,
        lru_evictions,
        paint_cache_hits,
        paint_cache_misses,
        dx11_frames_rendered,
    ) = {
        let app = app_entity.read(cx);
        let state = app.masonry_state.borrow();
        (
            state.items.len(),
            state.texture_cache.max_entries(),
            state.texture_cache.len(),
            state.texture_cache.current_bytes(),
            state.texture_cache.eviction_count(),
            state.paint_cache_hits,
            state.paint_cache_misses,
            app.frame_count,
        )
    };

    let (
        max_painted_tiles,
        mut frame_samples,
        mem_before,
        mem_mid,
        item1,
        item2,
        item5,
        bridge_rx,
        bridge,
        bridge_addr,
        exit_code,
        done_signal,
        json_out,
    ) = {
        let mut s = session.borrow_mut();
        (
            s.max_painted_tiles,
            std::mem::take(&mut s.frame_draw_ms),
            s.mem_before,
            s.mem_mid,
            s.item1.take().expect("item1"),
            s.item2.take().expect("item2"),
            s.item5.take().expect("item5"),
            s.bridge_rx.take().expect("bridge_rx"),
            Arc::clone(&s.bridge),
            s.bridge_addr,
            Arc::clone(&s.exit_code),
            Arc::clone(&s.done_signal),
            s.json_out.clone(),
        )
    };

    let mean_ms = if frame_samples.is_empty() {
        0.0
    } else {
        frame_samples.iter().sum::<f64>() / frame_samples.len() as f64
    };
    frame_samples.sort_by(|a, b| a.total_cmp(b));
    let p50_ms = percentile_sorted(&frame_samples, 0.50);
    let p95_ms = percentile_sorted(&frame_samples, 0.95);
    let p99_ms = percentile_sorted(&frame_samples, 0.99);
    let max_ms = frame_samples.last().copied().unwrap_or(0.0);

    let item3_ok = items_total == 10_000
        && max_painted_tiles > 0
        && max_painted_tiles < 100
        && lru_evictions > 0
        && paint_cache_hits > 0
        && bench.decode_resize_count == bench.encode_sample_count
        && bench.decode_resize_count > 0;

    let item3_details = serde_json::json!({
        "items_total": items_total,
        "frames_scrolled": VERIFY_SCROLL_FRAMES,
        "app_frame_count": dx11_frames_rendered,
        "max_painted_tiles": max_painted_tiles,
        "lru_capacity_entries": lru_capacity,
        "lru_entries": lru_entries,
        "lru_bytes": lru_bytes,
        "lru_evictions": lru_evictions,
        "paint_cache_hits": paint_cache_hits,
        "paint_cache_misses": paint_cache_misses,
        "dx11_frame_draw_ms": {
            "samples": frame_samples.len(),
            "mean": mean_ms,
            "p50": p50_ms,
            "p95": p95_ms,
            "p99": p99_ms,
            "max": max_ms,
        },
        "memory_bytes": {
            "before": { "working_set": mem_before.0, "private": mem_before.1 },
            "mid": { "working_set": mem_mid.0, "private": mem_mid.1 },
            "after": { "working_set": mem_after.0, "private": mem_after.1 },
        },
        "bench": bench,
    });

    let item3 = if item3_ok {
        PocItemStatus::pass(
            3,
            "virtual_masonry_gpu_lru",
            format!(
                "10k items across {VERIFY_SCROLL_FRAMES} DX11 frames: max_painted_tiles={max_painted_tiles}<100, lru_evictions={lru_evictions}, hits={paint_cache_hits}, p50={p50_ms:.2}ms p95={p95_ms:.2}ms"
            ),
            item3_details,
        )
    } else {
        PocItemStatus::fail(
            3,
            "virtual_masonry_gpu_lru",
            format!(
                "live DX11 masonry/LRU invariant failed (max_painted_tiles={max_painted_tiles}, lru_evictions={lru_evictions}, hits={paint_cache_hits})"
            ),
            item3_details,
        )
    };

    window
        .spawn(cx, async move |async_cx: &mut AsyncWindowContext| {
            let metrics = bridge_rx.recv().await.unwrap_or_else(|_| tokio_bridge::RoundtripMetrics {
                addr: bridge_addr
                    .map_or_else(|| "unbound".to_string(), |a| a.to_string()),
                total_requests: 32,
                sequential_count: 0,
                concurrent_count: 0,
                succeeded: 0,
                failed: 32,
                health_ok: false,
                echo_ok: false,
                echo_sequence: 0,
                min_ms: 0.0,
                p50_ms: 0.0,
                p95_ms: 0.0,
                max_ms: 0.0,
                first_frame_count: 0,
                last_frame_count: 0,
                server_threads: Vec::new(),
                all_ok: false,
                error: Some("bridge roundtrip channel closed".to_string()),
            });

            if let Ok(mut guard) = bridge.lock() {
                if let Some(mut b) = guard.take() {
                    b.shutdown(Duration::from_secs(3));
                }
            }
            let port_closed = bridge_addr.is_some_and(tokio_bridge::assert_port_closed);

            let item4 = if metrics.all_ok && port_closed && metrics.last_frame_count >= 1 {
                PocItemStatus::pass(
                    4,
                    "smol_tokio_bridge",
                    format!(
                        "Live GPUI+TokioBridge {}/{} roundtrips OK (p50={:.2}ms p95={:.2}ms max={:.2}ms, frames {}..{}), shutdown closed port",
                        metrics.succeeded,
                        metrics.total_requests,
                        metrics.p50_ms,
                        metrics.p95_ms,
                        metrics.max_ms,
                        metrics.first_frame_count,
                        metrics.last_frame_count,
                    ),
                    serde_json::json!({
                        "metrics": metrics,
                        "port_closed": port_closed,
                    }),
                )
            } else {
                PocItemStatus::fail(
                    4,
                    "smol_tokio_bridge",
                    format!(
                        "Live TokioBridge check failed (all_ok={}, port_closed={}, last_frame={})",
                        metrics.all_ok, port_closed, metrics.last_frame_count
                    ),
                    serde_json::json!({
                        "metrics": metrics,
                        "port_closed": port_closed,
                    }),
                )
            };

            let report = PocVerifyReport::from_items(vec![item1, item2, item3, item4, item5]);
            let compact_json =
                serde_json::to_string(&report).expect("serialize PocVerifyReport");
            println!("POC_VERIFY_JSON:{compact_json}");

            if let Some(path) = json_out {
                if let Some(parent) = path.parent() {
                    if !parent.as_os_str().is_empty() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                }
                let pretty = serde_json::to_string_pretty(&report)
                    .expect("serialize pretty PocVerifyReport");
                if let Err(err) = std::fs::write(&path, pretty) {
                    eprintln!("failed to write --json-out {}: {err}", path.display());
                    exit_code.store(1, Ordering::Release);
                }
            }

            if !report.all_passed {
                exit_code.store(1, Ordering::Release);
            } else {
                exit_code.store(0, Ordering::Release);
            }

            {
                let (lock, cvar) = &*done_signal;
                if let Ok(mut done) = lock.lock() {
                    *done = true;
                    cvar.notify_all();
                }
            }

            let _ = async_cx.update(|window, cx| {
                window.remove_window();
                cx.quit();
            });
        })
        .detach();
}

// ---------------------------------------------------------------------------
// M2.1b ComfyShellApp (Full GPUI Shell Integration)
// ---------------------------------------------------------------------------

fn hydrate_image_dtos(db: &DbState, images: &[ImageInfo]) -> Vec<ImageItemDto> {
    if images.is_empty() {
        return Vec::new();
    }
    let paths: Vec<String> = images.iter().map(|i| i.path.clone()).collect();
    let batch_keys = db
        .read(|conn| conn.get_batch_keys(&paths).map_err(|e| e.to_string()))
        .unwrap_or_default();

    images
        .iter()
        .enumerate()
        .map(|(ix, info)| {
            let bkey = batch_keys.get(ix).copied().unwrap_or(0) as u64;
            ImageItemDto::from_image_info(info, 0, 0, bkey)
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
        std::process::Command::new("explorer.exe")
            .arg(format!("/select,{native}"))
            .spawn()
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
    if len <= 1 {
        return 0;
    }
    let seed = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as usize ^ (d.as_secs() as usize).wrapping_mul(2654435761))
        .unwrap_or(1);
    let mut candidate = seed % len;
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

        let bg_task = cx.background_executor().spawn(async move {
            let _guard = permit.acquire(Some(&cancel_bg))?;
            if cancel_bg.load(Ordering::Acquire) || token_bg.is_cancelled() {
                return None;
            }

            let nas_cached = rt_bg
                .runtime_handle()
                .and_then(|h| h.block_on(nas_assist::thumbnail(&path, key.target_size)));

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
                        &path,
                        key.target_size,
                        ThumbPriority::Visible,
                        Some(&token_bg),
                    ),
                },
                Some(Err(_)) | None => thumbs_bg.request_rgba(
                    &path,
                    key.target_size,
                    ThumbPriority::Visible,
                    Some(&token_bg),
                ),
            };

            let thumb = thumb_res.ok()?;
            if cancel_bg.load(Ordering::Acquire) || token_bg.is_cancelled() {
                return None;
            }
            let w = thumb.width;
            let h = thumb.height;
            let (render_img, byte_len) = masonry::rgba_thumbnail_to_render_image(thumb).ok()?;
            Some((render_img, byte_len, w, h))
        });

        let weak_done = weak_app.clone();
        let cancel_done = Arc::clone(&cancel_flag);
        cx.spawn(async move |async_cx: &mut AsyncApp| {
            let decoded = bg_task.await;
            let _ = weak_done.update(async_cx, |app, cx| {
                let mut state = app.masonry_state.borrow_mut();
                if let Some((img, byte_len, w, h)) = decoded {
                    state.insert_texture(key, img, Some(byte_len));
                    if state.items.get(idx).is_some_and(|it| {
                        it.path == key_path_hint(&state, idx, &key)
                            && (it.width == 0 || it.height == 0)
                    }) {
                        state.set_item_dims(idx, w, h);
                    }
                    state.set_item_error(idx, false);
                } else {
                    state.decode_coordinator.finish(&key);
                    if !cancel_done.load(Ordering::Acquire) {
                        state.set_item_error(idx, true);
                    }
                }
                cx.notify();
            });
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
        .filter(|it| it.id == key.id && it.mtime == key.mtime)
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
    is_searching: bool,
    folder_epoch: u64,
    cached_models: Vec<String>,
    cached_samplers: Vec<String>,

    needs_view_sync: bool,
    needs_filter_options_sync: bool,
    needs_compare_sync: bool,
    needs_inspector_clear_sim: bool,
    needs_single_load: bool,

    full_res_gen: Arc<AtomicU64>,
    metadata_gen: Arc<AtomicU64>,
    scan_gen: Arc<AtomicU64>,
    completed_folder_scans: u64,
    last_loaded_image_key: Option<String>,

    custom_ime_inputs: Vec<Entity<ime::ImeTextInputState>>,
    last_dropped_paths: Vec<PathBuf>,
    _subscriptions: Vec<Subscription>,
    _pump_tasks: Vec<Task<()>>,
    _full_res_task: Option<Task<()>>,
    _toast_timer_task: Option<Task<()>>,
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

        let subs = vec![
            cx.observe(&zoom_state, |_, _, cx| cx.notify()),
            cx.observe(&compare_state, |_, _, cx| cx.notify()),
            cx.observe(&sidebar, |_, _, cx| cx.notify()),
            cx.observe(&inspector, |_, _, cx| cx.notify()),
            cx.observe(&triage_panel, |_, _, cx| cx.notify()),
            cx.observe(&compare_view, |_, _, cx| cx.notify()),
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
            is_searching: false,
            folder_epoch: 0,
            cached_models: Vec::new(),
            cached_samplers: Vec::new(),
            needs_view_sync: true,
            needs_filter_options_sync: false,
            needs_compare_sync: false,
            needs_inspector_clear_sim: false,
            needs_single_load: false,
            full_res_gen: Arc::new(AtomicU64::new(0)),
            metadata_gen: Arc::new(AtomicU64::new(0)),
            scan_gen: Arc::new(AtomicU64::new(0)),
            completed_folder_scans: 0,
            last_loaded_image_key: None,
            custom_ime_inputs: Vec::new(),
            last_dropped_paths: Vec::new(),
            _subscriptions: subs,
            _pump_tasks: vec![scan_pump, mobile_pump, drop_pump],
            _full_res_task: None,
            _toast_timer_task: None,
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

    fn persist_session_settings(&mut self) {
        let mut next = self.core.settings.get();
        next.session.folder_path = self.session.folder_path.clone();
        next.session.recent_folders = self.session.recent_folders.clone();
        next.session.favorite_folders = self.session.favorite_folders.clone();
        next.session.current_index = self.library.current_index;
        next.session.folder_positions = self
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
            .collect();
        let (vm, sub) = self.library.view_mode.to_legacy_viewer();
        next.viewer.view_mode = vm.to_string();
        next.viewer.batch_mode = self.library.view_mode == ViewMode::Batch;
        next.viewer.batch_sub_mode = sub.to_string();
        next.viewer.recursive = self.session.recursive;
        next.viewer.sort_method = self.session.sort_method.as_setting_str().to_string();
        next.viewer.single_sidebar_width = self.session.single_sidebar_width.round() as u32;
        next.viewer.single_columns = self.session.single_columns as u32;
        next.viewer.batch_sidebar_width = self.session.batch_sidebar_width.round() as u32;
        next.viewer.batch_columns = self.session.batch_columns as u32;
        next.viewer.peaking_columns = self.session.triage_columns as u32;
        if let Err(err) = self.core.settings.update(next) {
            log::warn!("Failed to persist settings.json: {err}");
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

    fn record_current_folder_position(&mut self) {
        if self.is_searching {
            return;
        }
        let Some(folder) = self.session.folder_path.clone() else {
            return;
        };
        let Some(item) = self.library.images.get(self.library.current_index) else {
            return;
        };
        let key = normalize_folder_scope(&folder).to_lowercase();
        self.session.folder_positions.remove(&key);
        if self.session.folder_positions.len() >= MAX_FOLDER_POSITIONS {
            if let Some(oldest_key) = self.session.folder_positions.keys().next().cloned() {
                self.session.folder_positions.remove(&oldest_key);
            }
        }
        self.session.folder_positions.insert(
            key,
            FolderPositionDto {
                path: item.path.clone(),
                index: self.library.current_index,
            },
        );
    }

    fn make_scan_host(&self, scan_gen: u64, expected_folder: String) -> Arc<ShellScannerHost> {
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

    fn start_folder_scan(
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

    fn handle_mobile_status(&mut self, status: MobileServerStatus, cx: &mut Context<Self>) {
        self.mobile_server_error = status.last_error.clone();
        self.debug_panel.mobile_status = status.clone();
        if let Some(err) = status.last_error {
            self.push_toast(format!("Mobile feed failed: {err}"), ToastLevel::Error, cx);
        }
        cx.notify();
    }

    fn handle_scan_event(&mut self, event: ScanEvent, cx: &mut Context<Self>) {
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
                let folder_changed = self.session.folder_path.as_deref() != Some(&norm_folder);
                if folder_changed {
                    self.folder_epoch = self.folder_epoch.wrapping_add(1);
                    self.library.checked_indices.clear();
                    self.last_loaded_image_key = None;
                }
                self.session.folder_path = Some(norm_folder.clone());
                self.session.push_recent_folder(norm_folder.clone());

                let dtos = hydrate_image_dtos(&self.core.db, &res.images);
                let total = dtos.len();
                let target_index = if let Some(sel) = self.pending_selected_file.take() {
                    let sel_ci = normalize_path(&sel).to_lowercase();
                    dtos.iter()
                        .position(|d| normalize_path(&d.path).to_lowercase() == sel_ci)
                        .unwrap_or(0)
                } else if res.initial_index < total && res.initial_index > 0 {
                    res.initial_index
                } else if !folder_changed && self.library.current_index < total {
                    self.library.current_index
                } else if let Some(saved_pos) = self
                    .session
                    .folder_positions
                    .get(&norm_folder.to_lowercase())
                    .cloned()
                {
                    let saved_ci = normalize_path(&saved_pos.path).to_lowercase();
                    dtos.iter()
                        .position(|d| normalize_path(&d.path).to_lowercase() == saved_ci)
                        .unwrap_or_else(|| saved_pos.index.min(total.saturating_sub(1)))
                } else {
                    0
                };

                self.library.images = dtos;
                self.library.current_index = target_index;
                self.library.clamp_current_index();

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

    fn apply_folder_delta(&mut self, delta: FolderDelta, cx: &mut Context<Self>) {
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

    fn maybe_run_auto_workshop_on_scan(&mut self, folder: &str, cx: &mut Context<Self>) {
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

    fn sync_tool_viewer_context(&mut self, cx: &mut Context<Self>) {
        let folder = self.session.folder_path.clone();
        let images = self.library.images.clone();
        let current_image = images
            .get(self.library.current_index)
            .map(|i| i.path.clone());

        if let Some(ps) = self.prompt_studio.clone() {
            let folder_c = folder.clone();
            ps.update(cx, |p, cx| {
                p.set_viewer_context(folder_c, images, cx);
            });
        }
        if let Some(it) = self.image_tools.clone() {
            it.update(cx, |panel, cx| {
                panel.set_viewer_context(folder, current_image, cx);
            });
        }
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

    fn maybe_run_auto_classify_on_scan(&mut self, folder: &str, cx: &mut Context<Self>) {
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

    fn on_current_image_changed(&mut self, cx: &mut Context<Self>) {
        self.library.clamp_current_index();
        scanner::update_scan_focus(self.library.current_index);
        self.library.batch_range = views::batch::batch_range_for_index(
            &self.library.batch_map,
            self.library.current_index,
            self.library.images.len(),
        );
        self.record_current_folder_position();
        self.sync_tool_viewer_context(cx);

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

        let image_key = format!("{}|{}", item.path, item.mtime);
        let path_changed = self.last_loaded_image_key.as_deref() != Some(&image_key);
        self.last_loaded_image_key = Some(image_key);

        if path_changed {
            let preview_tex = {
                let ms = self.masonry_state.borrow();
                let m_item = item.to_masonry_item(self.library.current_index as u64 + 1, 0x3b82f6);
                ms.texture_cache
                    .peek(&m_item.texture_key(ms.target_size))
                    .cloned()
            };
            let nat_dims = (item.width > 0 && item.height > 0).then_some((item.width, item.height));
            self.zoom_state.update(cx, |zs, cx| {
                zs.set_source(item.path.clone(), preview_tex, nat_dims, true, cx);
            });
            let next_gen = self.full_res_gen.fetch_add(1, Ordering::AcqRel) + 1;
            self._full_res_task = views::single::spawn_full_res_image_load(
                &self.tokio_rt,
                Arc::clone(&self.full_res_gen),
                next_gen,
                item.path.clone(),
                self.zoom_state.clone(),
                cx,
            );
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

            // Preserve any already-decoded aspect ratios in MasonryState when syncing items.
            let prev_dims: HashMap<(String, u64), (u32, u32)> = {
                let ms = self.masonry_state.borrow();
                ms.items
                    .iter()
                    .filter(|it| it.width > 0 && it.height > 0)
                    .map(|it| ((it.path.clone(), it.mtime), (it.width, it.height)))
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
                        if let Some(&(w, h)) = prev_dims.get(&(it.path.clone(), it.mtime)) {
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
        self.needs_view_sync = true;
        if mode == ViewMode::Compare {
            self.needs_compare_sync = true;
        }
        self.persist_session_settings();
        cx.notify();
    }

    fn accept_dropped_paths(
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
                self.pending_auto_classify_folder = Some(folder.clone());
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

    fn execute_file_move_action(
        &mut self,
        kind: UndoActionKind,
        paths: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let target_folder = self.session.folder_path.clone().unwrap_or_default();
        let snapshot_entries: Vec<(usize, ImageItemDto)> = paths
            .iter()
            .filter_map(|p| {
                let norm = normalize_path(p).to_lowercase();
                self.library
                    .images
                    .iter()
                    .enumerate()
                    .find(|(_, it)| normalize_path(&it.path).to_lowercase() == norm)
                    .map(|(ix, it)| (ix, it.clone()))
            })
            .collect();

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
            let _ = weak_done.update(async_cx, |app, cx| match res {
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
                            if let Some((ix, dto)) = snapshot_entries
                                .iter()
                                .find(|(_, d)| normalize_path(&d.path).to_lowercase() == from_ci)
                            {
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
                        app.library.images.retain(|it| {
                            !moved_from.contains(&normalize_path(&it.path).to_lowercase())
                        });
                        app.library.checked_indices.clear();
                        app.library.clamp_current_index();
                        let remaining_paths: Vec<String> =
                            app.library.images.iter().map(|i| i.path.clone()).collect();
                        app.library.batch_map =
                            views::batch::compute_batch_map_from_db(&app.core.db, &remaining_paths)
                                .unwrap_or_else(|_| {
                                    views::batch::compute_batch_map_from_items(&app.library.images)
                                });
                        app.library.batch_range = views::batch::batch_range_for_index(
                            &app.library.batch_map,
                            app.library.current_index,
                            app.library.images.len(),
                        );
                        app.needs_view_sync = true;
                        app.needs_compare_sync = true;
                        app.needs_single_load = true;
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
            });
        })
        .detach();
    }

    fn execute_undo_last_move(&mut self, cx: &mut Context<Self>) {
        let Some(action) = self.undo_stack.pop() else {
            return;
        };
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
                    if let Some(first_restored) = restored.first().map(|(_, p)| p.clone()) {
                        app.pending_selected_file = Some(first_restored);
                    }
                    if let Some(folder) = app.session.folder_path.clone() {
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

    #[allow(clippy::too_many_arguments)]
    fn execute_search(
        &mut self,
        query: String,
        model: String,
        sampler: String,
        sort_method: app_state::SortMethod,
        recursive: bool,
        search_library_folders: bool,
        cx: &mut Context<Self>,
    ) {
        let layout_changed =
            self.session.recursive != recursive || self.session.sort_method != sort_method;
        self.session.recursive = recursive;
        self.session.sort_method = sort_method;
        self.search_filter.query = query.clone();
        self.search_filter.selected_model = model.clone();
        self.search_filter.selected_sampler = sampler.clone();
        self.search_filter.search_library_folders = search_library_folders;
        if layout_changed {
            self.persist_session_settings();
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
            let paths: Vec<String> = dtos.iter().map(|d| d.path.clone()).collect();
            let batch_map = views::batch::compute_batch_map_from_db(&db, &paths)
                .unwrap_or_else(|_| views::batch::compute_batch_map_from_items(&dtos));
            Ok::<_, String>((dtos, batch_map))
        });

        let weak_done = cx.entity().downgrade();
        cx.spawn(async move |_, async_cx: &mut AsyncApp| {
            let res = bg.await;
            let _ = weak_done.update(async_cx, |app, cx| match res {
                Ok((dtos, batch_map)) => {
                    app.folder_epoch = app.folder_epoch.wrapping_add(1);
                    app.library.images = dtos;
                    app.library.current_index = 0;
                    app.library.checked_indices.clear();
                    app.library.batch_map = batch_map;
                    app.library.batch_range = views::batch::batch_range_for_index(
                        &app.library.batch_map,
                        0,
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
            });
        })
        .detach();
    }

    fn execute_similarity_search(&mut self, path: String, num_tags: usize, cx: &mut Context<Self>) {
        let auth_folders = self.core.settings.get().mobile_server.authorized_folders;
        if auth_folders.is_empty() {
            self.push_toast(
                "Add folders in Settings → Library Folders first.",
                ToastLevel::Info,
                cx,
            );
            return;
        }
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
            let paths: Vec<String> = dtos.iter().map(|d| d.path.clone()).collect();
            let batch_map = views::batch::compute_batch_map_from_db(&db, &paths)
                .unwrap_or_else(|_| views::batch::compute_batch_map_from_items(&dtos));
            Ok::<_, String>((dtos, batch_map, sim.matched_tags))
        });

        let weak_done = cx.entity().downgrade();
        cx.spawn(async move |_, async_cx: &mut AsyncApp| {
            let res = bg.await;
            let _ = weak_done.update(async_cx, |app, cx| match res {
                Ok((dtos, batch_map, matched_tags)) => {
                    if dtos.is_empty() {
                        app.inspector.update(cx, |ins, cx| {
                            ins.set_similarity_state(false, num_tags, Vec::new(), cx);
                        });
                        app.push_toast("No similar images found.", ToastLevel::Info, cx);
                        return;
                    }
                    app.is_searching = true;
                    app.folder_epoch = app.folder_epoch.wrapping_add(1);
                    app.library.images = dtos;
                    app.library.current_index = 0;
                    app.library.checked_indices.clear();
                    app.library.batch_map = batch_map;
                    app.library.batch_range = views::batch::batch_range_for_index(
                        &app.library.batch_map,
                        0,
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
                    app.push_toast(
                        format!("Similarity search failed: {err}"),
                        ToastLevel::Error,
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    fn handle_action(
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
                    self.library.current_index = idx;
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
                    self.needs_view_sync = true;
                    self.on_current_image_changed(cx);
                    cx.notify();
                }
            }
            ShellViewAction::OpenSingleAt(idx) => {
                if idx < self.library.images.len() {
                    self.library.current_index = idx;
                }
                self.set_view_mode(ViewMode::Single, cx);
                self.on_current_image_changed(cx);
            }
            ShellViewAction::NextImage => {
                if !self.library.images.is_empty()
                    && self.library.current_index + 1 < self.library.images.len()
                {
                    self.library.current_index += 1;
                    self.needs_view_sync = true;
                    self.on_current_image_changed(cx);
                    cx.notify();
                }
            }
            ShellViewAction::PrevImage => {
                if !self.library.images.is_empty() && self.library.current_index > 0 {
                    self.library.current_index -= 1;
                    self.needs_view_sync = true;
                    self.on_current_image_changed(cx);
                    cx.notify();
                }
            }
            ShellViewAction::RandomImage => {
                let len = self.library.images.len();
                if len > 1 {
                    self.library.current_index =
                        pseudo_random_index(len, self.library.current_index);
                    self.needs_view_sync = true;
                    self.on_current_image_changed(cx);
                    cx.notify();
                }
            }
            ShellViewAction::ReloadFolder => {
                if let Some(folder) = self.session.folder_path.clone() {
                    self.is_searching = false;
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
                    self.masonry_state.borrow_mut().toggle_checked(idx);
                    self.needs_view_sync = true;
                    cx.notify();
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
                self.needs_view_sync = true;
                cx.notify();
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
                self.persist_session_settings();
                self.needs_view_sync = true;
                cx.notify();
            }
            ShellViewAction::SidebarResized { mode, width } => {
                let clamped = views::sidebar::clamp_sidebar_width(width);
                match mode {
                    ViewMode::Batch => self.session.batch_sidebar_width = clamped,
                    _ => self.session.single_sidebar_width = clamped,
                }
                self.persist_session_settings();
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
            ShellViewAction::UndoLastMove => {
                self.execute_undo_last_move(cx);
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
                self.search_filter.query.clear();
                self.search_filter.selected_model.clear();
                self.search_filter.selected_sampler.clear();
                self.search_filter.search_library_folders = false;
                self.is_searching = false;
                self.library.has_active_filter = false;
                self.needs_inspector_clear_sim = true;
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
                self.needs_inspector_clear_sim = true;
                self.pending_auto_classify_folder = Some(norm.clone());
                self.persist_session_settings();
                self.sync_mobile_server_from_settings();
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
                self.persist_session_settings();
                cx.notify();
            }
            ShellViewAction::OpenOverlay(overlay) => match overlay {
                ActiveOverlay::Settings => {
                    self.open_settings_dialog(window, cx);
                }
                ActiveOverlay::OpenFolder => {
                    let sink = self.action_sink(cx);
                    views::open_folder_dialog::open_folder_dialog(
                        Arc::clone(&self.core),
                        sink,
                        Arc::clone(&self.tokio_rt),
                        window,
                        cx,
                    );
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
                let auth_folders = settings.mobile_server.authorized_folders.clone();
                let search_lib = self.search_filter.search_library_folders;
                let cur_item = self.library.images.get(self.library.current_index).cloned();
                let cur_meta = self.library.current_metadata.clone();
                self.inspector.update(cx, |ins, cx| {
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

    fn open_settings_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn open_nas_move_modal(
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

    fn dispatch_command(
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

        let sink = self.action_sink(cx);
        let action_targets = self.resolve_current_action_targets();
        let nsfw_tags_configured = !self.core.settings.get().mobile_server.nsfw_tags.is_empty();

        let header_props = views::header::HeaderProps {
            folder_path: self.session.folder_path.clone(),
            recent_folders: self.session.recent_folders.clone(),
            view_mode: self.library.view_mode,
            recursive: self.session.recursive,
            image_count: self.library.images.len(),
            checked_count: self.library.checked_indices.len(),
            action_targets: action_targets.clone(),
            is_trash_folder: self.is_trash_folder(),
            can_undo: !self.undo_stack.is_empty(),
            debug_panel_open: self.debug_panel_open,
            folder_actions_state: FolderActionsMenuState {
                has_folder: self.session.folder_path.is_some(),
                has_selection_or_current: !action_targets.is_empty(),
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
        let handled = ent.update(cx, |this, cx| this.dispatch_command(cmd, window, cx));
        if handled {
            cx.stop_propagation();
        }
    }
}

fn run_comfy_shell(open_path: Option<PathBuf>) {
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

            cx.on_window_closed(move |cx, window_id| {
                let is_main = main_window_for_close
                    .lock()
                    .ok()
                    .and_then(|g| *g)
                    .is_some_and(|h| h.window_id() == window_id);
                if is_main {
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
            let _ = app_entity;
        });
}

fn run_poc_mode(verify_mode: bool, json_out: Option<PathBuf>) {
    let exit_code = Arc::new(AtomicI32::new(if verify_mode { 1 } else { 0 }));
    let done_signal = Arc::new((Mutex::new(false), Condvar::new()));

    if verify_mode {
        let watchdog_signal = Arc::clone(&done_signal);
        let _ = std::thread::Builder::new()
            .name("poc-verify-watchdog".to_string())
            .spawn(move || {
                let (lock, cvar) = &*watchdog_signal;
                let guard = lock.lock().unwrap();
                let (guard, timeout) = cvar
                    .wait_timeout_while(guard, Duration::from_secs(VERIFY_TIMEOUT_SECS), |done| {
                        !*done
                    })
                    .unwrap();
                if !*guard && timeout.timed_out() {
                    eprintln!(
                        "POC_VERIFY_ERROR: live verification timed out after {VERIFY_TIMEOUT_SECS}s"
                    );
                    std::process::exit(2);
                }
            });
    }

    let exit_code_app = Arc::clone(&exit_code);
    let done_signal_app = Arc::clone(&done_signal);

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);

            let (bridge_opt, bridge_addr, bridge_error) = match tokio_bridge::TokioBridge::start() {
                Ok(b) => {
                    let addr = b.bound_addr();
                    (Some(b), Some(addr), None)
                }
                Err(err) => (None, None, Some(err.to_string())),
            };
            let bridge = Arc::new(Mutex::new(bridge_opt));

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1280.), px(800.)),
                    cx,
                ))),
                ..Default::default()
            };

            let bridge_for_close = Arc::clone(&bridge);
            let main_window_handle: Arc<Mutex<Option<AnyWindowHandle>>> =
                Arc::new(Mutex::new(None));
            let main_window_for_close = Arc::clone(&main_window_handle);

            cx.on_window_closed(move |cx, window_id| {
                let is_main = main_window_for_close
                    .lock()
                    .ok()
                    .and_then(|g| *g)
                    .is_some_and(|h| h.window_id() == window_id);
                if is_main {
                    if let Ok(mut guard) = bridge_for_close.lock() {
                        if let Some(mut b) = guard.take() {
                            b.shutdown(Duration::from_secs(2));
                        }
                    }
                    cx.quit();
                }
            })
            .detach();

            let bridge_for_window = Arc::clone(&bridge);
            let json_out_for_window = json_out.clone();
            let exit_code_for_window = Arc::clone(&exit_code_app);
            let done_for_window = Arc::clone(&done_signal_app);

            let (window_handle, app_entity) =
                gpui_kit::open_window(options, cx, move |window, cx| {
                    let hwnd = win32_shell::extract_win32_hwnd(window)
                        .ok()
                        .or_else(|| ime::extract_hwnd(window));
                    let entity = cx.new(|cx| {
                        PocApp::new(
                            verify_mode,
                            hwnd,
                            Arc::clone(&bridge_for_window),
                            bridge_addr,
                            bridge_error,
                            window,
                            cx,
                        )
                    });

                    if verify_mode {
                        let session = Rc::new(RefCell::new(VerifySession {
                            app_entity: entity.clone(),
                            bridge: Arc::clone(&bridge_for_window),
                            bridge_addr,
                            exit_code: exit_code_for_window,
                            done_signal: done_for_window,
                            json_out: json_out_for_window,
                            item1: None,
                            item2: None,
                            item5: None,
                            bridge_rx: None,
                            mem_before: (0, 0),
                            mem_mid: (0, 0),
                            frame_draw_ms: Vec::with_capacity(VERIFY_SCROLL_FRAMES),
                            max_painted_tiles: 0,
                            last_frame_at: None,
                        }));
                        schedule_verify_step(session, 0, window);
                    }

                    entity
                })
                .expect("open ComfyView GPUI PoC window");

            if let Ok(mut guard) = main_window_handle.lock() {
                *guard = Some(window_handle);
            }
            let _ = app_entity;
        });

    let code = exit_code.load(Ordering::Acquire);
    if code != 0 {
        std::process::exit(code);
    }
}

fn main() {
    let action = match comfyview_gpui::cli::parse_cli_args() {
        Ok(action) => action,
        Err(err) => {
            eprintln!("{err}\n\n{}", comfyview_gpui::cli::usage_text());
            std::process::exit(2);
        }
    };

    if let Some(code) = comfyview_gpui::cli::run_headless_cli(&action) {
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }

    match action {
        comfyview_gpui::cli::CliAction::Poc {
            verify_mode,
            poc_tabs,
            json_out,
        } => {
            let _ = poc_tabs;
            run_poc_mode(verify_mode, json_out);
        }
        comfyview_gpui::cli::CliAction::Gui { open_path } => {
            run_comfy_shell(open_path);
        }
        _ => unreachable!("headless CLI actions handled above"),
    }
}

#[cfg(test)]
mod comfy_shell_tests {
    use super::*;
    use gpui_kit::{EntityInputHandler as _, TestAppContext, VisualTestContext};

    #[gpui_kit::test]
    fn comfy_shell_ime_guard_custom_text_focus_and_escape_stack_sync(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(theme::init_theme);
        cx.update(ime::bind_ime_text_input_keys);
        cx.update(selectable_text::ensure_key_bindings);
        cx.update(app_state::bind_viewer_fixed_keys);

        let app_dir = tempfile::tempdir().expect("temp app dir");
        let core = Arc::new(
            CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).expect("init core"),
        );
        let tokio_rt = Arc::new(AppTokioRuntime::new().expect("tokio rt"));
        let (_drop_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(8);
        let ime_flag = Arc::new(AtomicBool::new(false));
        let core_clone = Arc::clone(&core);
        let rt_clone = Arc::clone(&tokio_rt);
        let ai_clone = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

        let (wh, shell_ent) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(1280.), px(800.)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let ent = cx.new(|cx| {
                            ComfyShellApp::new(
                                Arc::clone(&core_clone),
                                Arc::clone(&rt_clone),
                                Arc::clone(&ai_clone),
                                None,
                                None,
                                ime_flag.clone(),
                                false,
                                false,
                                drop_rx,
                                window,
                                cx,
                            )
                        });
                        let weak = ent.downgrade();
                        cx.intercept_keystrokes(move |event, window, cx| {
                            if let Some(e) = weak.upgrade() {
                                handle_comfy_keystroke(&e, event, window, cx);
                            }
                        })
                        .detach();
                        ent
                    },
                )
            })
            .expect("open ComfyShellApp test window");

        let mut vcx = VisualTestContext::from_window(wh, cx);
        vcx.run_until_parked();

        // 1. Sync escape_stack across open/close helpers (header/close click equivalents)
        shell_ent.update(&mut vcx, |s, cx| {
            s.set_debug_panel_open(true, cx);
            s.open_overlay(ActiveOverlay::PromptStudio(PromptStudioTab::Workshop), cx);
            s.set_folder_menu_open(true, cx);
            assert_eq!(
                s.escape_stack.top().map(|e| e.id.as_str()),
                Some("folder-menu")
            );

            s.set_folder_menu_open(false, cx);
            assert_eq!(
                s.escape_stack.top().map(|e| e.id.as_str()),
                Some("prompt-studio")
            );

            s.close_overlay(cx);
            assert_eq!(
                s.escape_stack.top().map(|e| e.id.as_str()),
                Some("debug-panel")
            );

            s.set_debug_panel_open(false, cx);
            assert!(s.escape_stack.is_empty());

            // Open Prompt Studio overlay for IME escape leak check
            s.open_overlay(ActiveOverlay::PromptStudio(PromptStudioTab::Workshop), cx);
        });
        vcx.run_until_parked();

        // 2. Focus FilterPanel's search_input with active marked_text_range -> Escape must NOT close Prompt Studio
        let search_input = shell_ent.read_with(&vcx, |s, cx| {
            s.sidebar
                .read(cx)
                .filter_panel
                .read(cx)
                .search_input
                .clone()
        });
        vcx.update(|window, cx| {
            search_input.update(cx, |s, cx| {
                s.focus_handle(cx).focus(window, cx);
                s.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
                assert!(s.marked_text_range(window, cx).is_some());
            });
        });
        vcx.run_until_parked();

        vcx.simulate_keystrokes("escape");
        shell_ent.read_with(&vcx, |s, _| {
            assert_ne!(
                s.active_overlay,
                ActiveOverlay::None,
                "Escape during search_input IME composition must not close overlay"
            );
        });

        // After composition was unmarked, first Escape blurs focused input; second Escape closes overlay.
        vcx.simulate_keystrokes("escape");
        vcx.update(|window, cx| {
            assert!(!window.has_focused_input(cx));
            assert_ne!(
                shell_ent.read(cx).active_overlay,
                ActiveOverlay::None,
                "First non-IME Escape must blur focused input before closing overlay"
            );
        });
        vcx.simulate_keystrokes("escape");
        shell_ent.read_with(&vcx, |s, _| {
            assert_eq!(s.active_overlay, ActiveOverlay::None);
            assert!(s.escape_stack.is_empty());
        });

        // 3. Focused InspectorPanel SelectableTextStates (all 3: positive, negative, raw) set
        // custom_text_input_focused = true so single-key shortcuts ('c' -> ToggleCompareView) do NOT fire.
        let inspector_selectables = shell_ent.read_with(&vcx, |s, cx| {
            let ins = s.inspector.read(cx);
            ins.selectable_states().map(|e| e.clone())
        });
        for sel_ent in inspector_selectables {
            vcx.update(|window, cx| {
                sel_ent.read(cx).focus_handle(cx).focus(window, cx);
            });
            vcx.run_until_parked();
            vcx.update(|window, cx| {
                let (_, focused) = shell_ent.read(cx).custom_input_focus_and_ime(window, cx);
                assert!(
                    focused,
                    "Inspector SelectableTextState focus must be reported"
                );
            });
            vcx.simulate_keystrokes("c");
            shell_ent.read_with(&vcx, |s, _| {
                assert_eq!(
                    s.library.view_mode,
                    ViewMode::Single,
                    "single-key shortcut 'c' must be suppressed while Inspector SelectableText is focused"
                );
            });
        }

        // 4. Focused CompareDiffPanel SelectableTextState sets custom_text_input_focused = true
        // so single-key shortcuts ('b' -> ToggleBatchView) do NOT fire while selecting diff text.
        shell_ent.update(&mut vcx, |s, cx| {
            s.set_view_mode(ViewMode::Compare, cx);
        });
        vcx.run_until_parked();

        let diff_a =
            shell_ent.read_with(&vcx, |s, cx| s.compare_state.read(cx).diff_text_a.clone());
        vcx.update(|window, cx| {
            diff_a.read(cx).focus_handle(cx).focus(window, cx);
        });
        vcx.run_until_parked();

        vcx.simulate_keystrokes("b");
        shell_ent.read_with(&vcx, |s, _| {
            assert_eq!(
                s.library.view_mode,
                ViewMode::Compare,
                "single-key shortcut 'b' must be suppressed while CompareDiffPanel SelectableText is focused"
            );
        });

        // 5. Drop guard blocks external drops while a non-Workshop overlay is open (leaving a toast)
        shell_ent.update(&mut vcx, |s, cx| {
            s.open_overlay(
                ActiveOverlay::PromptStudio(PromptStudioTab::TagTaxonomy),
                cx,
            );
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.accept_dropped_paths(vec![app_dir.path().to_path_buf()], window, cx);
            });
        });
        shell_ent.read_with(&vcx, |s, _| {
            assert!(s.last_dropped_paths.is_empty());
            assert!(s
                .toasts
                .items()
                .back()
                .is_some_and(|t| t.message.contains("Close the open window")));
        });
    }

    #[gpui_kit::test]
    fn comfy_shell_mobile_server_syncs_positional_and_folder_updated_recents(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        cx.update(theme::init_theme);
        cx.update(ime::bind_ime_text_input_keys);
        cx.update(selectable_text::ensure_key_bindings);
        cx.update(app_state::bind_viewer_fixed_keys);

        let app_dir = tempfile::tempdir().unwrap();
        let lib_dir = tempfile::tempdir().unwrap();
        let folder_a = lib_dir.path().join("한글_set_a");
        let folder_b = lib_dir.path().join("set_b");
        std::fs::create_dir_all(&folder_a).unwrap();
        std::fs::create_dir_all(&folder_b).unwrap();

        let core = Arc::new(
            startup::CoreServices::init_in_dir_with_secrets(
                app_dir.path().to_path_buf(),
                false,
                comfy_core::secrets::SecretStore::with_backend(Arc::new(
                    comfy_core::secrets::MemoryKeyringBackend::new(),
                )),
            )
            .unwrap(),
        );
        core.settings
            .patch(serde_json::json!({
                "mobileServer": {
                    "enabled": true,
                    "port": 0,
                    "localOnly": true,
                    "shareRecentFolders": true
                }
            }))
            .unwrap();
        let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());

        let wh = cx.open_window(size(px(1000.), px(700.)), {
            let core = Arc::clone(&core);
            let tokio_rt = Arc::clone(&tokio_rt);
            let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));
            let open_a = folder_a.clone();
            move |window, cx| {
                let (_tx, rx) = async_channel::bounded(4);
                ComfyShellApp::new(
                    core,
                    tokio_rt,
                    ai,
                    Some(open_a),
                    None,
                    Arc::new(AtomicBool::new(false)),
                    false,
                    false,
                    rx,
                    window,
                    cx,
                )
            }
        });
        let shell_ent = wh.root(cx).unwrap();
        let mut vcx = VisualTestContext::from_window(wh.into(), cx);

        // Wait for BOTH initial mobile server startup AND initial positional folder scan completion
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut bound_port = None;
        let mut initial_scan_done = false;
        while std::time::Instant::now() < deadline {
            vcx.run_until_parked();
            let st = core.mobile_controller.status();
            let scans_done = shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 1);
            if st.running && scans_done {
                bound_port = st.bound_port;
                initial_scan_done = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            initial_scan_done,
            "initial positional folder scan should complete before injecting FolderUpdated"
        );
        let port = bound_port.expect("mobile server should bind and run");

        let fetch_recents = |port: u16| -> Vec<String> {
            let url = format!("http://127.0.0.1:{port}/api/state");
            let json: serde_json::Value = tokio_rt.runtime_handle().unwrap().block_on(async move {
                let client = reqwest::Client::builder()
                    .timeout(Duration::from_secs(3))
                    .no_proxy()
                    .build()
                    .unwrap();
                client
                    .get(url)
                    .send()
                    .await
                    .unwrap()
                    .json::<serde_json::Value>()
                    .await
                    .unwrap()
            });
            json["recentFolders"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        };

        let norm_a = normalize_folder_scope(&folder_a.to_string_lossy());
        let norm_b = normalize_folder_scope(&folder_b.to_string_lossy());

        let initial_recents = fetch_recents(port);
        assert_eq!(initial_recents, vec![norm_a.clone()]);

        // Simulate opening/scanning folder_b via ScanEvent::FolderUpdated
        vcx.update(|_window, cx| {
            shell_ent.update(cx, |app, cx| {
                app.session.folder_path = Some(norm_b.clone());
                app.handle_scan_event(
                    ScanEvent::FolderUpdated(comfy_core::scanner::ScanResult {
                        folder: norm_b.clone(),
                        images: Vec::new(),
                        initial_index: 0,
                    }),
                    cx,
                );
            });
        });

        let deadline2 = std::time::Instant::now() + Duration::from_secs(3);
        let mut updated_recents = Vec::new();
        while std::time::Instant::now() < deadline2 {
            vcx.run_until_parked();
            updated_recents = fetch_recents(port);
            if updated_recents.first() == Some(&norm_b) {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(updated_recents, vec![norm_b, norm_a]);
        // Same endpoint must NOT rebind to a different port
        assert_eq!(core.mobile_controller.status().bound_port, Some(port));

        let _ = tokio_rt
            .runtime_handle()
            .unwrap()
            .block_on(core.mobile_controller.stop());
    }

    #[gpui_kit::test]
    fn gpui_test_drop_policy_allows_workshop_overlay_only(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        cx.update(theme::init_theme);
        cx.update(ime::bind_ime_text_input_keys);
        cx.update(selectable_text::ensure_key_bindings);
        cx.update(app_state::bind_viewer_fixed_keys);

        assert!(views::dialogs::should_accept_drop_for_overlay(
            false,
            &ActiveOverlay::None
        ));
        assert!(views::dialogs::should_accept_drop_for_overlay(
            false,
            &ActiveOverlay::PromptStudio(PromptStudioTab::Workshop)
        ));
        assert!(!views::dialogs::should_accept_drop_for_overlay(
            true,
            &ActiveOverlay::PromptStudio(PromptStudioTab::Workshop)
        ));
        assert!(!views::dialogs::should_accept_drop_for_overlay(
            false,
            &ActiveOverlay::PromptStudio(PromptStudioTab::TagTaxonomy)
        ));
        assert!(!views::dialogs::should_accept_drop_for_overlay(
            false,
            &ActiveOverlay::ImageTools(ImageToolTab::Converter)
        ));

        let app_dir = tempfile::tempdir().unwrap();
        let img_dir = tempfile::tempdir().unwrap();
        let img_path = img_dir.path().join("drop_sample.png");
        image::RgbaImage::from_pixel(16, 16, image::Rgba([10, 20, 30, 255]))
            .save(&img_path)
            .unwrap();

        let core =
            Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
        let (_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(4);
        let ime_flag = Arc::new(AtomicBool::new(false));
        let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

        let (wh, shell_ent) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(1200.), px(780.)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let ent = cx.new(|cx| {
                            ComfyShellApp::new(
                                Arc::clone(&core),
                                Arc::clone(&tokio_rt),
                                Arc::clone(&ai),
                                None,
                                None,
                                ime_flag.clone(),
                                false,
                                false,
                                drop_rx,
                                window,
                                cx,
                            )
                        });
                        let weak = ent.downgrade();
                        cx.intercept_keystrokes(move |event, window, cx| {
                            if let Some(e) = weak.upgrade() {
                                handle_comfy_keystroke(&e, event, window, cx);
                            }
                        })
                        .detach();
                        ent
                    },
                )
            })
            .unwrap();
        let mut vcx = VisualTestContext::from_window(wh, cx);
        vcx.run_until_parked();

        // Open PromptStudio(Workshop) and drop an image file -> routes to Workshop, not library
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.handle_action(
                    ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                        PromptStudioTab::Workshop,
                    )),
                    window,
                    cx,
                );
                s.accept_dropped_paths(vec![img_path.clone()], window, cx);
            });
        });
        vcx.run_until_parked();

        shell_ent.read_with(&vcx, |s, cx| {
            assert!(s.last_dropped_paths.is_empty());
            assert!(s.session.folder_path.is_none());
            let ps = s.prompt_studio.as_ref().expect("prompt_studio initialized");
            let ws_targets = ps.read(cx).workshop.read(cx).target_paths().to_vec();
            assert_eq!(ws_targets.len(), 1);
            assert_eq!(ws_targets[0], normalize_path(&img_path.to_string_lossy()));
        });

        // Switch to TagTaxonomy and drop -> blocked with toast
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.handle_action(
                    ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                        PromptStudioTab::TagTaxonomy,
                    )),
                    window,
                    cx,
                );
                s.accept_dropped_paths(vec![img_dir.path().to_path_buf()], window, cx);
            });
        });
        vcx.run_until_parked();

        shell_ent.read_with(&vcx, |s, _| {
            assert!(s
                .toasts
                .items()
                .back()
                .is_some_and(|t| t.message.contains("Close the open window")));
        });
    }

    #[gpui_kit::test]
    fn gpui_test_escape_stack_closes_tag_refiner_before_prompt_studio(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        cx.update(theme::init_theme);
        cx.update(ime::bind_ime_text_input_keys);
        cx.update(selectable_text::ensure_key_bindings);
        cx.update(app_state::bind_viewer_fixed_keys);

        let app_dir = tempfile::tempdir().unwrap();
        let core =
            Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
        let (_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(4);
        let ime_flag = Arc::new(AtomicBool::new(false));
        let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

        let (wh, shell_ent) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(1200.), px(780.)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let ent = cx.new(|cx| {
                            ComfyShellApp::new(
                                Arc::clone(&core),
                                Arc::clone(&tokio_rt),
                                Arc::clone(&ai),
                                None,
                                None,
                                ime_flag.clone(),
                                false,
                                false,
                                drop_rx,
                                window,
                                cx,
                            )
                        });
                        let weak = ent.downgrade();
                        cx.intercept_keystrokes(move |event, window, cx| {
                            if let Some(e) = weak.upgrade() {
                                handle_comfy_keystroke(&e, event, window, cx);
                            }
                        })
                        .detach();
                        ent
                    },
                )
            })
            .unwrap();
        let mut vcx = VisualTestContext::from_window(wh, cx);
        vcx.run_until_parked();

        // Open Prompt Studio -> Workshop and open Workshop's nested TagRefiner
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.handle_action(
                    ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                        PromptStudioTab::Workshop,
                    )),
                    window,
                    cx,
                );
            });
            let ws = shell_ent
                .read(cx)
                .prompt_studio
                .as_ref()
                .unwrap()
                .read(cx)
                .workshop
                .clone();
            ws.update(cx, |w, cx| {
                w.open_tag_refiner_for_prompt("1girl, blonde hair, smile".to_string(), window, cx);
            });
        });
        vcx.run_until_parked();

        shell_ent.read_with(&vcx, |s, cx| {
            assert_eq!(
                s.active_overlay,
                ActiveOverlay::PromptStudio(PromptStudioTab::Workshop)
            );
            let ps = s.prompt_studio.as_ref().unwrap().read(cx);
            assert!(ps.workshop.read(cx).has_open_tag_refiner());
        });

        // First Escape closes TagRefiner while keeping Prompt Studio open
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        shell_ent.read_with(&vcx, |s, cx| {
            assert_eq!(
                s.active_overlay,
                ActiveOverlay::PromptStudio(PromptStudioTab::Workshop)
            );
            let ps = s.prompt_studio.as_ref().unwrap().read(cx);
            assert!(!ps.workshop.read(cx).has_open_tag_refiner());
        });

        // Second Escape closes Prompt Studio
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        shell_ent.read_with(&vcx, |s, _| {
            assert_eq!(s.active_overlay, ActiveOverlay::None);
        });
    }

    #[gpui_kit::test]
    fn gpui_test_open_batch_crop_from_single_vs_header_and_tag_refiner_sync(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        cx.update(theme::init_theme);
        cx.update(ime::bind_ime_text_input_keys);
        cx.update(selectable_text::ensure_key_bindings);
        cx.update(app_state::bind_viewer_fixed_keys);

        let app_dir = tempfile::tempdir().unwrap();
        let img_dir = tempfile::tempdir().unwrap();
        let img_path = img_dir.path().join("single_img.png");
        image::RgbaImage::from_pixel(32, 32, image::Rgba([40, 80, 120, 255]))
            .save(&img_path)
            .unwrap();
        let norm_img = normalize_path(&img_path.to_string_lossy());
        let norm_dir = normalize_folder_scope(&img_dir.path().to_string_lossy());

        let core =
            Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
        let (_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(4);
        let ime_flag = Arc::new(AtomicBool::new(false));
        let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

        let (wh, shell_ent) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(1200.), px(780.)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let ent = cx.new(|cx| {
                            ComfyShellApp::new(
                                Arc::clone(&core),
                                Arc::clone(&tokio_rt),
                                Arc::clone(&ai),
                                None,
                                None,
                                ime_flag.clone(),
                                false,
                                false,
                                drop_rx,
                                window,
                                cx,
                            )
                        });
                        let weak = ent.downgrade();
                        cx.intercept_keystrokes(move |event, window, cx| {
                            if let Some(e) = weak.upgrade() {
                                handle_comfy_keystroke(&e, event, window, cx);
                            }
                        })
                        .detach();
                        ent
                    },
                )
            })
            .unwrap();
        let mut vcx = VisualTestContext::from_window(wh, cx);
        vcx.run_until_parked();

        // Populate viewer with one image
        vcx.update(|_window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.session.folder_path = Some(norm_dir.clone());
                s.library.images = vec![ImageItemDto {
                    path: norm_img.clone(),
                    name: "single_img.png".to_string(),
                    mtime: 1,
                    size: 100,
                    width: 32,
                    height: 32,
                    batch_key: 1,
                }];
                s.library.current_index = 0;
                s.library.current_metadata = Some(ImageMetadataDto {
                    prompt: Some("1girl, silver hair, starry sky".to_string()),
                    ..Default::default()
                });
                cx.notify();
            });
        });

        // 1. Header Image Tools -> opened_from_single = false, target_path = None
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.handle_action(
                    ShellViewAction::OpenOverlay(ActiveOverlay::ImageTools(
                        ImageToolTab::BatchCrop,
                    )),
                    window,
                    cx,
                );
            });
        });
        vcx.run_until_parked();

        shell_ent.read_with(&vcx, |s, cx| {
            let it = s.image_tools.as_ref().unwrap().read(cx);
            let bc = it.batch_crop.read(cx);
            assert!(!bc.opened_from_single);
            assert!(bc.target_path.is_none());
            assert_eq!(bc.viewer_current_image.as_deref(), Some(norm_img.as_str()));
        });

        // 2. Single Batch Crop -> opened_from_single = true, target_path = Some(norm_img)
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.handle_action(ShellViewAction::OpenBatchCropFromSingle, window, cx);
            });
        });
        vcx.run_until_parked();

        shell_ent.read_with(&vcx, |s, cx| {
            let it = s.image_tools.as_ref().unwrap().read(cx);
            let bc = it.batch_crop.read(cx);
            assert!(bc.opened_from_single);
            assert_eq!(bc.target_path.as_deref(), Some(norm_img.as_str()));
        });

        // Pressing Esc closes ImageTools cleanly via handle_escape -> CloseOverlay without re-entrancy panic
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        shell_ent.read_with(&vcx, |s, _| {
            assert_eq!(s.active_overlay, ActiveOverlay::None);
        });

        // 3. TagRefiner on_saved syncs Workshop filter -> PromptStudio
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.handle_action(
                    ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                        PromptStudioTab::Workshop,
                    )),
                    window,
                    cx,
                );
                s.handle_action(
                    ShellViewAction::OpenOverlay(ActiveOverlay::TagRefiner),
                    window,
                    cx,
                );
            });
            let tr = shell_ent.read(cx).tag_refiner.clone().unwrap();
            tr.update(cx, |r, cx| {
                r.assign_tag_bucket(
                    "silver hair",
                    prompt_studio::workshop::TagRefinerBucket::Exact,
                    None,
                    Some(window),
                    cx,
                );
            });
        });
        vcx.run_until_parked();

        shell_ent.read_with(&vcx, |s, cx| {
            let ps = s.prompt_studio.as_ref().unwrap().read(cx);
            assert!(ps
                .workshop
                .read(cx)
                .filter()
                .exact_match
                .contains(&"silver hair".to_string()));
            assert!(core
                .settings
                .get()
                .workshop
                .filter
                .exact_match
                .contains(&"silver hair".to_string()));
        });
    }

    #[gpui_kit::test]
    fn gpui_test_batch_crop_canvas_click_and_esc_input_blur_shortcuts(cx: &mut TestAppContext) {
        use gpui_kit::{Modifiers, MouseButton};

        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        cx.update(theme::init_theme);
        cx.update(ime::bind_ime_text_input_keys);
        cx.update(selectable_text::ensure_key_bindings);
        cx.update(app_state::bind_viewer_fixed_keys);

        let app_dir = tempfile::tempdir().unwrap();
        let img_dir = tempfile::tempdir().unwrap();
        let img_path = img_dir.path().join("crop_focus_test.png");
        image::RgbaImage::from_pixel(400, 400, image::Rgba([30, 60, 90, 255]))
            .save(&img_path)
            .unwrap();
        let norm_img = normalize_path(&img_path.to_string_lossy());
        let norm_dir = normalize_folder_scope(&img_dir.path().to_string_lossy());

        let core =
            Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
        let (_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(4);
        let ime_flag = Arc::new(AtomicBool::new(false));
        let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

        let (wh, shell_ent) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(1200.), px(780.)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let ent = cx.new(|cx| {
                            ComfyShellApp::new(
                                Arc::clone(&core),
                                Arc::clone(&tokio_rt),
                                Arc::clone(&ai),
                                None,
                                None,
                                ime_flag.clone(),
                                false,
                                false,
                                drop_rx,
                                window,
                                cx,
                            )
                        });
                        let weak = ent.downgrade();
                        cx.intercept_keystrokes(move |event, window, cx| {
                            if let Some(e) = weak.upgrade() {
                                handle_comfy_keystroke(&e, event, window, cx);
                            }
                        })
                        .detach();
                        ent
                    },
                )
            })
            .unwrap();
        let mut vcx = VisualTestContext::from_window(wh, cx);
        vcx.run_until_parked();

        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.session.folder_path = Some(norm_dir.clone());
                s.library.images = vec![ImageItemDto {
                    path: norm_img.clone(),
                    name: "crop_focus_test.png".to_string(),
                    mtime: 1,
                    size: 100,
                    width: 400,
                    height: 400,
                    batch_key: 1,
                }];
                s.library.current_index = 0;
                s.handle_action(ShellViewAction::OpenBatchCropFromSingle, window, cx);
            });
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            vcx.run_until_parked();
            let done = shell_ent.read_with(&vcx, |s, cx| {
                !s.image_tools
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .batch_crop
                    .read(cx)
                    .loading
            });
            if done {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        vcx.update(|_window, cx| {
            let bc = shell_ent
                .read(cx)
                .image_tools
                .as_ref()
                .unwrap()
                .read(cx)
                .batch_crop
                .clone();
            bc.update(cx, |p, cx| {
                p.crop_state.update(cx, |cs, cx| {
                    assert!(
                        cs.image.is_some(),
                        "OpenBatchCropFromSingle must decode image"
                    );
                    assert!(cs.add_grid(2, 2, cx));
                });
            });
        });
        vcx.run_until_parked();

        // Scenario 1: Clicking BatchCropCanvasElement focuses BatchCropState::focus_handle,
        // and ctrl-c / ctrl-v / delete mutate rects (4 -> 5 -> 4).
        let rect0_center = shell_ent.read_with(&vcx, |s, cx| {
            let bc = s.image_tools.as_ref().unwrap().read(cx).batch_crop.read(cx);
            let cs = bc.crop_state.read(cx);
            assert_eq!(cs.rects.len(), 4);
            cs.natural_rect_to_screen(cs.rects[0]).center()
        });
        vcx.simulate_mouse_down(rect0_center, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(rect0_center, MouseButton::Left, Modifiers::none());
        vcx.run_until_parked();

        vcx.update(|window, cx| {
            let cs_fh = shell_ent
                .read(cx)
                .image_tools
                .as_ref()
                .unwrap()
                .read(cx)
                .batch_crop
                .read(cx)
                .crop_state
                .read(cx)
                .focus_handle
                .clone();
            assert!(cs_fh.is_focused(window));
        });

        vcx.simulate_keystrokes("ctrl-c ctrl-v");
        vcx.run_until_parked();
        shell_ent.read_with(&vcx, |s, cx| {
            let cs = s
                .image_tools
                .as_ref()
                .unwrap()
                .read(cx)
                .batch_crop
                .read(cx)
                .crop_state
                .read(cx);
            assert_eq!(cs.rects.len(), 5);
        });

        vcx.simulate_keystrokes("delete");
        vcx.run_until_parked();
        shell_ent.read_with(&vcx, |s, cx| {
            let cs = s
                .image_tools
                .as_ref()
                .unwrap()
                .read(cx)
                .batch_crop
                .read(cx)
                .crop_state
                .read(cx);
            assert_eq!(cs.rects.len(), 4);
        });

        // Scenario 2: Focusing R x C InputState inside ComfyShellApp blocks shortcuts while
        // focused, pressing Esc blurs input without closing overlay, and then ctrl-c / ctrl-v /
        // delete immediately work (4 -> 5 -> 4).
        vcx.update(|window, cx| {
            let bc = shell_ent
                .read(cx)
                .image_tools
                .as_ref()
                .unwrap()
                .read(cx)
                .batch_crop
                .clone();
            let input_fh = bc.read(cx).grid_rows_input().read(cx).focus_handle(cx);
            input_fh.focus(window, cx);
            bc.update(cx, |p, cx| {
                p.crop_state.update(cx, |cs, cx| {
                    cs.selected_ids = vec![cs.rects[0].id];
                    cx.notify();
                });
            });
        });
        vcx.run_until_parked();
        assert!(vcx.update(|window, cx| window.has_focused_input(cx)));

        vcx.simulate_keystrokes("ctrl-c ctrl-v delete");
        vcx.run_until_parked();
        shell_ent.read_with(&vcx, |s, cx| {
            let cs = s
                .image_tools
                .as_ref()
                .unwrap()
                .read(cx)
                .batch_crop
                .read(cx)
                .crop_state
                .read(cx);
            assert_eq!(cs.rects.len(), 4);
        });

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert!(
                !window.has_focused_input(cx),
                "Esc must blur focused R x C input"
            );
            let s = shell_ent.read(cx);
            assert_eq!(
                s.active_overlay,
                ActiveOverlay::ImageTools(ImageToolTab::BatchCrop),
                "Esc while input is focused must NOT close ImageTools overlay"
            );
            let cs_fh = s
                .image_tools
                .as_ref()
                .unwrap()
                .read(cx)
                .batch_crop
                .read(cx)
                .crop_state
                .read(cx)
                .focus_handle
                .clone();
            assert!(
                cs_fh.is_focused(window),
                "Esc blur must land focus on BatchCrop canvas focus_handle"
            );
        });

        vcx.simulate_keystrokes("ctrl-c ctrl-v");
        vcx.run_until_parked();
        shell_ent.read_with(&vcx, |s, cx| {
            let cs = s
                .image_tools
                .as_ref()
                .unwrap()
                .read(cx)
                .batch_crop
                .read(cx)
                .crop_state
                .read(cx);
            assert_eq!(cs.rects.len(), 5);
        });

        vcx.simulate_keystrokes("delete");
        vcx.run_until_parked();
        shell_ent.read_with(&vcx, |s, cx| {
            let cs = s
                .image_tools
                .as_ref()
                .unwrap()
                .read(cx)
                .batch_crop
                .read(cx)
                .crop_state
                .read(cx);
            assert_eq!(cs.rects.len(), 4);
        });
    }

    #[gpui_kit::test]
    fn gpui_test_workshop_submodal_blocks_external_drop(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        cx.update(theme::init_theme);
        cx.update(ime::bind_ime_text_input_keys);
        cx.update(selectable_text::ensure_key_bindings);
        cx.update(app_state::bind_viewer_fixed_keys);

        let app_dir = tempfile::tempdir().unwrap();
        let img_dir = tempfile::tempdir().unwrap();
        let img_path = img_dir.path().join("modal_guard.png");
        image::RgbaImage::from_pixel(16, 16, image::Rgba([10, 20, 30, 255]))
            .save(&img_path)
            .unwrap();

        let core =
            Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
        let (_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(4);
        let ime_flag = Arc::new(AtomicBool::new(false));
        let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

        let (wh, shell_ent) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(1200.), px(780.)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        cx.new(|cx| {
                            ComfyShellApp::new(
                                Arc::clone(&core),
                                Arc::clone(&tokio_rt),
                                Arc::clone(&ai),
                                None,
                                None,
                                ime_flag.clone(),
                                false,
                                false,
                                drop_rx,
                                window,
                                cx,
                            )
                        })
                    },
                )
            })
            .unwrap();
        let mut vcx = VisualTestContext::from_window(wh, cx);
        vcx.run_until_parked();

        // Open Workshop + MergeFilterModal -> external drop rejected with toast
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.handle_action(
                    ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                        PromptStudioTab::Workshop,
                    )),
                    window,
                    cx,
                );
                let ps = s.prompt_studio.as_ref().unwrap().clone();
                ps.update(cx, |p, cx| {
                    p.workshop
                        .update(cx, |ws, cx| ws.open_merge_filter_modal(cx));
                    assert!(p.is_workshop_modal_open(cx));
                });
                s.accept_dropped_paths(vec![img_path.clone()], window, cx);
            });
        });
        vcx.run_until_parked();

        shell_ent.read_with(&vcx, |s, cx| {
            let ps = s.prompt_studio.as_ref().unwrap().read(cx);
            assert!(ps.workshop.read(cx).target_paths().is_empty());
            assert!(s
                .toasts
                .items()
                .back()
                .is_some_and(|t| t.message.contains("Close the open window")));
        });

        // Switch from MergeFilterModal to TagRefiner inside Workshop -> external drop still blocked
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                let ps = s.prompt_studio.as_ref().unwrap().clone();
                ps.update(cx, |p, cx| {
                    p.workshop.update(cx, |ws, cx| {
                        assert!(ws.handle_escape(window, cx)); // close MergeFilterModal
                        ws.open_tag_refiner_for_prompt("1girl, smile".to_string(), window, cx);
                    });
                });
            });
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                let ps = s.prompt_studio.as_ref().unwrap().clone();
                assert!(ps.read(cx).is_workshop_modal_open(cx));
                s.accept_dropped_paths(vec![img_path.clone()], window, cx);
            });
        });
        vcx.run_until_parked();

        shell_ent.read_with(&vcx, |s, cx| {
            let ps = s.prompt_studio.as_ref().unwrap().read(cx);
            assert!(ps.workshop.read(cx).target_paths().is_empty());
        });
    }

    #[gpui_kit::test]
    fn gpui_test_batch_crop_color_picker_escape_dismisses_popover_without_closing_overlay(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        cx.update(theme::init_theme);
        cx.update(ime::bind_ime_text_input_keys);
        cx.update(selectable_text::ensure_key_bindings);
        cx.update(app_state::bind_viewer_fixed_keys);

        let app_dir = tempfile::tempdir().unwrap();
        let img_dir = tempfile::tempdir().unwrap();
        let img_path = img_dir.path().join("cp_esc_test.png");
        image::RgbaImage::from_pixel(256, 256, image::Rgba([20, 40, 60, 255]))
            .save(&img_path)
            .unwrap();
        let norm_img = normalize_path(&img_path.to_string_lossy());
        let norm_dir = normalize_folder_scope(&img_dir.path().to_string_lossy());

        let core =
            Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
        let (_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(4);
        let ime_flag = Arc::new(AtomicBool::new(false));
        let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

        let (wh, shell_ent) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(1200.), px(780.)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let ent = cx.new(|cx| {
                            ComfyShellApp::new(
                                Arc::clone(&core),
                                Arc::clone(&tokio_rt),
                                Arc::clone(&ai),
                                None,
                                None,
                                ime_flag.clone(),
                                false,
                                false,
                                drop_rx,
                                window,
                                cx,
                            )
                        });
                        let weak = ent.downgrade();
                        cx.intercept_keystrokes(move |event, window, cx| {
                            if let Some(e) = weak.upgrade() {
                                handle_comfy_keystroke(&e, event, window, cx);
                            }
                        })
                        .detach();
                        ent
                    },
                )
            })
            .unwrap();
        let mut vcx = VisualTestContext::from_window(wh, cx);
        vcx.run_until_parked();

        // Open BatchCrop and wait for image decode, then add a 2x2 grid with 1 selected box
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.session.folder_path = Some(norm_dir.clone());
                s.library.images = vec![ImageItemDto {
                    path: norm_img.clone(),
                    name: "cp_esc_test.png".to_string(),
                    mtime: 1,
                    size: 100,
                    width: 256,
                    height: 256,
                    batch_key: 1,
                }];
                s.library.current_index = 0;
                s.handle_action(ShellViewAction::OpenBatchCropFromSingle, window, cx);
            });
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            vcx.run_until_parked();
            let done = shell_ent.read_with(&vcx, |s, cx| {
                !s.image_tools
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .batch_crop
                    .read(cx)
                    .loading
            });
            if done {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let (bc_ent, cp_ent) = vcx.update(|_window, cx| {
            let bc = shell_ent
                .read(cx)
                .image_tools
                .as_ref()
                .unwrap()
                .read(cx)
                .batch_crop
                .clone();
            let cp = bc.read(cx).color_picker(cx);
            bc.update(cx, |p, cx| {
                p.crop_state.update(cx, |cs, cx| {
                    assert!(cs.image.is_some());
                    assert!(cs.add_grid(2, 2, cx));
                    cs.selected_ids = vec![cs.rects[0].id];
                    cx.notify();
                });
            });
            (bc, cp)
        });
        vcx.run_until_parked();

        // 1. With 1 selected box + open ColorPicker popover: Esc dismisses popover only,
        // preserving the selected box and keeping BatchCrop overlay open.
        vcx.update(|_window, cx| {
            cp_ent.update(cx, |cp, cx| cp.set_open(true, cx));
        });
        vcx.run_until_parked();
        shell_ent.read_with(&vcx, |s, cx| {
            assert!(cp_ent.read(cx).is_open());
            assert!(s
                .image_tools
                .as_ref()
                .unwrap()
                .read(cx)
                .has_open_popover(cx));
        });

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        shell_ent.read_with(&vcx, |s, cx| {
            assert!(
                !cp_ent.read(cx).is_open(),
                "Esc must close ColorPicker popover"
            );
            assert_eq!(
                s.active_overlay,
                ActiveOverlay::ImageTools(ImageToolTab::BatchCrop),
                "Esc must NOT close ImageTools overlay when dismissing ColorPicker"
            );
            assert_eq!(
                bc_ent.read(cx).crop_state.read(cx).selected_ids.len(),
                1,
                "Esc dismissing ColorPicker must NOT deselect crop boxes"
            );
        });

        // 2. With 0 selected boxes + open ColorPicker popover: first Esc dismisses popover only,
        // second Esc closes ImageTools overlay.
        vcx.update(|_window, cx| {
            bc_ent.update(cx, |p, cx| {
                p.crop_state.update(cx, |cs, cx| {
                    cs.selected_ids.clear();
                    cx.notify();
                });
            });
            cp_ent.update(cx, |cp, cx| cp.set_open(true, cx));
        });
        vcx.run_until_parked();
        assert!(vcx.read(|cx| cp_ent.read(cx).is_open()));

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        shell_ent.read_with(&vcx, |s, cx| {
            assert!(
                !cp_ent.read(cx).is_open(),
                "Esc with 0 selected boxes must close ColorPicker popover"
            );
            assert_eq!(
                s.active_overlay,
                ActiveOverlay::ImageTools(ImageToolTab::BatchCrop),
                "Esc with 0 selected boxes must keep ImageTools overlay open when ColorPicker was open"
            );
        });

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        shell_ent.read_with(&vcx, |s, _| {
            assert_eq!(
                s.active_overlay,
                ActiveOverlay::None,
                "Second Esc after ColorPicker closed and 0 boxes selected closes ImageTools"
            );
        });

        // 3. With ColorPicker popover open AND hex InputState focused inside it: Esc dismisses
        // ColorPicker popover cleanly without stealing focus or closing ImageTools.
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.handle_action(
                    ShellViewAction::OpenOverlay(ActiveOverlay::ImageTools(
                        ImageToolTab::BatchCrop,
                    )),
                    window,
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        vcx.update(|_window, cx| {
            cp_ent.update(cx, |cp, cx| cp.set_open(true, cx));
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let hex_fh = cp_ent.read(cx).hex_input().read(cx).focus_handle(cx);
            hex_fh.focus(window, cx);
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert!(window.has_focused_input(cx));
            assert!(cp_ent.read(cx).is_open());
        });

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        shell_ent.read_with(&vcx, |s, cx| {
            assert!(
                !cp_ent.read(cx).is_open(),
                "Esc while hex InputState is focused inside ColorPicker must dismiss popover"
            );
            assert_eq!(
                s.active_overlay,
                ActiveOverlay::ImageTools(ImageToolTab::BatchCrop),
                "Esc while hex InputState is focused must keep ImageTools overlay open"
            );
        });
    }

    #[gpui_kit::test]
    fn gpui_test_prompt_studio_select_dropdown_escape_closes_dropdown_without_closing_overlay(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        cx.update(theme::init_theme);
        cx.update(ime::bind_ime_text_input_keys);
        cx.update(selectable_text::ensure_key_bindings);
        cx.update(app_state::bind_viewer_fixed_keys);

        let app_dir = tempfile::tempdir().unwrap();
        let core =
            Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
        let (_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(4);
        let ime_flag = Arc::new(AtomicBool::new(false));
        let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

        let (wh, shell_ent) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(1280.), px(860.)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let ent = cx.new(|cx| {
                            ComfyShellApp::new(
                                Arc::clone(&core),
                                Arc::clone(&tokio_rt),
                                Arc::clone(&ai),
                                None,
                                None,
                                ime_flag.clone(),
                                false,
                                false,
                                drop_rx,
                                window,
                                cx,
                            )
                        });
                        let weak = ent.downgrade();
                        cx.intercept_keystrokes(move |event, window, cx| {
                            if let Some(e) = weak.upgrade() {
                                handle_comfy_keystroke(&e, event, window, cx);
                            }
                        })
                        .detach();
                        ent
                    },
                )
            })
            .unwrap();
        let mut vcx = VisualTestContext::from_window(wh, cx);
        vcx.run_until_parked();

        let open_first_select_in_prompt_studio = |vcx: &mut VisualTestContext, max_steps: usize| {
            vcx.update(|window, cx| {
                let ps = shell_ent.read(cx).prompt_studio.as_ref().unwrap().clone();
                ps.read(cx).focus_handle(cx).focus(window, cx);
            });
            vcx.run_until_parked();
            for _ in 0..max_steps {
                vcx.update(|window, cx| {
                    window.focus_next(cx);
                });
                vcx.run_until_parked();
                vcx.simulate_keystrokes("down");
                vcx.run_until_parked();
                let open = vcx.read(gpui_kit::base::GlobalState::is_in_deferred_context);
                if open {
                    return true;
                }
            }
            false
        };

        // 1. PromptStudio -> TagTaxonomy (`preset_select`):
        // Esc #1 closes the open Select dropdown without closing the PromptStudio overlay;
        // Esc #2 closes the PromptStudio overlay.
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.handle_action(
                    ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                        PromptStudioTab::TagTaxonomy,
                    )),
                    window,
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        assert!(
            open_first_select_in_prompt_studio(&mut vcx, 25),
            "TagTaxonomy preset_select dropdown should open via keyboard focus + down"
        );
        vcx.read(|cx| {
            assert!(gpui_kit::base::GlobalState::is_in_deferred_context(cx));
            assert_eq!(
                shell_ent.read(cx).active_overlay,
                ActiveOverlay::PromptStudio(PromptStudioTab::TagTaxonomy)
            );
        });

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.read(|cx| {
            assert!(
                !gpui_kit::base::GlobalState::is_in_deferred_context(cx),
                "First Esc must dismiss TagTaxonomy Select dropdown"
            );
            assert_eq!(
                shell_ent.read(cx).active_overlay,
                ActiveOverlay::PromptStudio(PromptStudioTab::TagTaxonomy),
                "First Esc dismissing Select dropdown must NOT close PromptStudio overlay"
            );
        });

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        shell_ent.read_with(&vcx, |s, _| {
            assert_eq!(
                s.active_overlay,
                ActiveOverlay::None,
                "Second Esc after Select closed must close PromptStudio overlay"
            );
        });

        // 2. PromptStudio -> AiComposer (`comfy_size_select`):
        // Esc #1 closes the open Select dropdown without closing the PromptStudio overlay;
        // Esc #2 closes the PromptStudio overlay.
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.handle_action(
                    ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                        PromptStudioTab::AiComposer,
                    )),
                    window,
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        assert!(
            open_first_select_in_prompt_studio(&mut vcx, 40),
            "AiComposer Select dropdown should open via keyboard focus + down"
        );
        vcx.read(|cx| {
            assert!(gpui_kit::base::GlobalState::is_in_deferred_context(cx));
            assert_eq!(
                shell_ent.read(cx).active_overlay,
                ActiveOverlay::PromptStudio(PromptStudioTab::AiComposer)
            );
        });

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.read(|cx| {
            assert!(
                !gpui_kit::base::GlobalState::is_in_deferred_context(cx),
                "First Esc must dismiss AiComposer Select dropdown"
            );
            assert_eq!(
                shell_ent.read(cx).active_overlay,
                ActiveOverlay::PromptStudio(PromptStudioTab::AiComposer),
                "First Esc dismissing AiComposer Select must NOT close PromptStudio overlay"
            );
        });

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        shell_ent.read_with(&vcx, |s, _| {
            assert_eq!(
                s.active_overlay,
                ActiveOverlay::None,
                "Second Esc after AiComposer Select closed must close PromptStudio overlay"
            );
        });

        // 3. FilterPanel searchable `model_select`:
        // Esc must dismiss the Select dropdown (and not get intercepted by blur-to-shell
        // while the Select's internal search query input is focused).
        let model_select = shell_ent.read_with(&vcx, |s, cx| {
            s.sidebar
                .read(cx)
                .filter_panel
                .read(cx)
                .model_select
                .clone()
        });
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.sidebar.update(cx, |sb, cx| {
                    sb.filter_panel.update(cx, |fp, cx| {
                        fp.filters_expanded = true;
                        cx.notify();
                    });
                });
                cx.notify();
            });
            let ms_fh = model_select.read(cx).focus_handle(cx);
            ms_fh.focus(window, cx);
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert!(
                gpui_kit::base::GlobalState::is_in_deferred_context(cx),
                "FilterPanel model_select dropdown should open on down"
            );
            assert!(
                window.has_focused_input(cx),
                "Searchable FilterPanel model_select focuses its internal query input when open"
            );
        });

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert!(
                !gpui_kit::base::GlobalState::is_in_deferred_context(cx),
                "Esc must dismiss FilterPanel searchable Select instead of leaving it stuck open"
            );
            assert!(
                !window.has_focused_input(cx),
                "Esc dismissing FilterPanel model_select must restore focus to Select trigger"
            );
        });
    }

    #[gpui_kit::test]
    fn comfy_shell_view_modes_switch_cleanly_and_inspector_auto_hides_in_triage_and_compare(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        cx.update(theme::init_theme);
        cx.update(ime::bind_ime_text_input_keys);
        cx.update(selectable_text::ensure_key_bindings);
        cx.update(app_state::bind_viewer_fixed_keys);

        let app_dir = tempfile::tempdir().unwrap();
        let lib_dir = tempfile::tempdir().unwrap();
        image::RgbaImage::from_pixel(16, 16, image::Rgba([20, 40, 80, 255]))
            .save(lib_dir.path().join("one.png"))
            .unwrap();
        image::RgbaImage::from_pixel(16, 16, image::Rgba([80, 40, 20, 255]))
            .save(lib_dir.path().join("two.png"))
            .unwrap();

        let core = Arc::new(
            startup::CoreServices::init_in_dir_with_secrets(
                app_dir.path().to_path_buf(),
                false,
                comfy_core::secrets::SecretStore::with_backend(Arc::new(
                    comfy_core::secrets::MemoryKeyringBackend::new(),
                )),
            )
            .unwrap(),
        );
        let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());

        let (wh, shell_ent) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(1280.), px(800.)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let (_tx, rx) = async_channel::bounded(4);
                        let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));
                        let open = lib_dir.path().to_path_buf();
                        cx.new(|cx| {
                            ComfyShellApp::new(
                                Arc::clone(&core),
                                Arc::clone(&tokio_rt),
                                ai,
                                Some(open),
                                None,
                                Arc::new(AtomicBool::new(false)),
                                false,
                                false,
                                rx,
                                window,
                                cx,
                            )
                        })
                    },
                )
            })
            .unwrap();
        let mut vcx = VisualTestContext::from_window(wh, cx);

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            vcx.run_until_parked();
            if shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 1) {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 1));

        for (mode, expect_inspector) in [
            (ViewMode::Single, true),
            (ViewMode::Batch, true),
            (ViewMode::Triage, false),
            (ViewMode::Compare, false),
        ] {
            vcx.update(|window, cx| {
                shell_ent.update(cx, |app, cx| {
                    app.handle_action(ShellViewAction::SetViewMode(mode), window, cx);
                });
            });
            vcx.run_until_parked();
            shell_ent.read_with(&vcx, |app, _| {
                assert_eq!(app.library.view_mode, mode);
                assert_eq!(
                    views::inspector::is_inspector_visible(app.library.view_mode),
                    expect_inspector
                );
                assert_eq!(
                    app.masonry_state.borrow().is_triage_mode,
                    mode == ViewMode::Triage
                );
            });
            let (vm_str, _) = mode.to_legacy_viewer();
            assert_eq!(core.settings.get().viewer.view_mode, vm_str);
        }
    }

    #[gpui_kit::test]
    fn comfy_shell_folder_actions_dialogs_cancel_without_mutating_files(cx: &mut TestAppContext) {
        use gpui_kit::component::WindowExt as _;

        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        cx.update(theme::init_theme);
        cx.update(ime::bind_ime_text_input_keys);
        cx.update(selectable_text::ensure_key_bindings);
        cx.update(app_state::bind_viewer_fixed_keys);

        let app_dir = tempfile::tempdir().unwrap();
        let lib_dir = tempfile::tempdir().unwrap();
        let sunset_dir = lib_dir.path().join("sunset");
        std::fs::create_dir_all(&sunset_dir).unwrap();
        let img_path = lib_dir.path().join("sunset_nude.png");
        image::RgbaImage::from_pixel(16, 16, image::Rgba([255, 120, 40, 255]))
            .save(&img_path)
            .unwrap();

        let core = Arc::new(
            startup::CoreServices::init_in_dir_with_secrets(
                app_dir.path().to_path_buf(),
                false,
                comfy_core::secrets::SecretStore::with_backend(Arc::new(
                    comfy_core::secrets::MemoryKeyringBackend::new(),
                )),
            )
            .unwrap(),
        );
        core.settings
            .patch(serde_json::json!({
                "mobileServer": {
                    "nsfwTags": ["nude"]
                }
            }))
            .unwrap();
        let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());

        let (wh, shell_ent) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(1280.), px(800.)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let (_tx, rx) = async_channel::bounded(4);
                        let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));
                        let open = lib_dir.path().to_path_buf();
                        cx.new(|cx| {
                            ComfyShellApp::new(
                                Arc::clone(&core),
                                Arc::clone(&tokio_rt),
                                ai,
                                Some(open),
                                None,
                                Arc::new(AtomicBool::new(false)),
                                false,
                                false,
                                rx,
                                window,
                                cx,
                            )
                        })
                    },
                )
            })
            .unwrap();
        let mut vcx = VisualTestContext::from_window(wh, cx);

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            vcx.run_until_parked();
            if shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 1) {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 1));

        // Ensure DB row carries prompt tags so both Auto-Classify and Move NSFW open confirmation dialogs
        let norm_img = normalize_path(&img_path.to_string_lossy());
        let info = comfy_core::types::ImageInfo {
            path: norm_img,
            name: "sunset_nude.png".into(),
            mtime: 1,
            size: std::fs::metadata(&img_path).unwrap().len(),
        };
        let meta = comfy_core::types::ImageMetadata {
            prompt: Some("1girl, sunset, nude".into()),
            ..Default::default()
        };
        core.db
            .write(|c| {
                c.insert_images_batch(vec![(&info, meta)])
                    .map_err(|e| e.to_string())
            })
            .unwrap();

        for kind in [
            FolderActionKind::AutoClassify,
            FolderActionKind::MoveNsfw,
            FolderActionKind::MoveToNas,
        ] {
            vcx.update(|window, cx| {
                shell_ent.update(cx, |app, cx| {
                    app.handle_action(ShellViewAction::TriggerFolderAction(kind), window, cx);
                });
            });
            vcx.run_until_parked();
            vcx.update(|window, cx| {
                assert!(
                    window.has_active_dialog(cx),
                    "{kind:?} must open a confirmation dialog before mutating files"
                );
                window.close_dialog(cx);
            });
            vcx.run_until_parked();
            vcx.update(|window, cx| {
                assert!(
                    !window.has_active_dialog(cx),
                    "Cancel/close must dismiss {kind:?} dialog cleanly"
                );
            });
            assert!(
                img_path.exists(),
                "Cancelling {kind:?} dialog must NOT move or delete {img_path:?}"
            );
            assert!(!sunset_dir.join("sunset_nude.png").exists());
            assert!(!lib_dir.path().join("nsfw/sunset_nude.png").exists());
        }
    }

    #[gpui_kit::test]
    fn comfy_shell_active_folder_b_scan_survives_stale_folder_a_updates(cx: &mut TestAppContext) {
        use comfy_core::scanner::ScannerHost as _;

        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        cx.update(theme::init_theme);
        cx.update(ime::bind_ime_text_input_keys);
        cx.update(selectable_text::ensure_key_bindings);
        cx.update(app_state::bind_viewer_fixed_keys);

        let app_dir = tempfile::tempdir().unwrap();
        let lib_dir = tempfile::tempdir().unwrap();
        let folder_a = lib_dir.path().join("folder_a");
        let folder_b = lib_dir.path().join("folder_b");
        std::fs::create_dir_all(&folder_a).unwrap();
        std::fs::create_dir_all(&folder_b).unwrap();
        let img_a = folder_a.join("a1.png");
        let img_b1 = folder_b.join("b1.png");
        let img_b2 = folder_b.join("b2.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255]))
            .save(&img_a)
            .unwrap();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([40, 50, 60, 255]))
            .save(&img_b1)
            .unwrap();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([70, 80, 90, 255]))
            .save(&img_b2)
            .unwrap();

        let norm_a = normalize_folder_scope(&folder_a.to_string_lossy());
        let norm_b = normalize_folder_scope(&folder_b.to_string_lossy());

        let core = Arc::new(
            startup::CoreServices::init_in_dir_with_secrets(
                app_dir.path().to_path_buf(),
                false,
                comfy_core::secrets::SecretStore::with_backend(Arc::new(
                    comfy_core::secrets::MemoryKeyringBackend::new(),
                )),
            )
            .unwrap(),
        );
        let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());

        let (wh, shell_ent) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(1200.), px(780.)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let (_tx, rx) = async_channel::bounded(4);
                        let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));
                        let open = folder_a.clone();
                        cx.new(|cx| {
                            ComfyShellApp::new(
                                Arc::clone(&core),
                                Arc::clone(&tokio_rt),
                                ai,
                                Some(open),
                                None,
                                Arc::new(AtomicBool::new(false)),
                                false,
                                false,
                                rx,
                                window,
                                cx,
                            )
                        })
                    },
                )
            })
            .unwrap();
        let mut vcx = VisualTestContext::from_window(wh, cx);

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            vcx.run_until_parked();
            if shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 1) {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans == 1));

        let (gen_a, stale_host_a) = shell_ent.read_with(&vcx, |app, _| {
            let g = app.scan_gen.load(Ordering::Acquire);
            let h = app.make_scan_host(g, norm_a.clone());
            (g, h)
        });
        assert_eq!(gen_a, 1);

        // Switch to folder_b and immediately inject stale folder_a FolderUpdated events across all 3 paths:
        // 1) stale watcher host_a.emit(...), 2) already-queued (gen_a, FolderUpdated(folder_a)) on scan_tx,
        // 3) direct handle_scan_event(FolderUpdated(folder_a)).
        let stale_res_a = comfy_core::scanner::ScanResult {
            folder: norm_a.clone(),
            images: vec![ImageInfo {
                path: normalize_path(&img_a.to_string_lossy()),
                name: "a1.png".to_string(),
                mtime: 1,
                size: 10,
            }],
            initial_index: 0,
        };
        let gen_b = vcx.update(|window, cx| {
            shell_ent.update(cx, |app, cx| {
                app.handle_action(
                    ShellViewAction::OpenFolder {
                        path: norm_b.clone(),
                        recursive: false,
                    },
                    window,
                    cx,
                );
                let g_b = app.scan_gen.load(Ordering::Acquire);
                assert!(g_b > gen_a);

                // Path 1: stale watcher sink from folder_a
                stale_host_a.emit(ScanEvent::FolderUpdated(stale_res_a.clone()));
                // Path 2: pre-queued event stamped with gen_a
                let _ = app
                    .scan_tx
                    .try_send((gen_a, ScanEvent::FolderUpdated(stale_res_a.clone())));
                // Path 3: direct FolderUpdated for folder_a while active folder is folder_b
                app.handle_scan_event(ScanEvent::FolderUpdated(stale_res_a), cx);
                g_b
            })
        });

        let deadline2 = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline2 {
            vcx.run_until_parked();
            if shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 2) {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        shell_ent.read_with(&vcx, |app, _| {
            assert_eq!(
                app.session.folder_path.as_deref(),
                Some(norm_b.as_str()),
                "stale folder_a FolderUpdated must NOT revert session.folder_path"
            );
            assert_eq!(
                app.scan_gen.load(Ordering::Acquire),
                gen_b,
                "FolderUpdated must NOT increment scan_gen or invalidate folder_b's active scan"
            );
            assert_eq!(app.completed_folder_scans, 2);
            let names: Vec<&str> = app.library.images.iter().map(|i| i.name.as_str()).collect();
            assert_eq!(names, vec!["b1.png", "b2.png"]);
        });
    }

    fn write_settled_test_png(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        image::RgbaImage::from_pixel(16, 16, image::Rgba([30, 120, 210, 255]))
            .save(path)
            .unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(10);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();
    }

    #[gpui_kit::test]
    fn comfy_shell_same_scope_rescan_preserves_live_watcher_events(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        cx.update(theme::init_theme);
        cx.update(ime::bind_ime_text_input_keys);
        cx.update(selectable_text::ensure_key_bindings);
        cx.update(app_state::bind_viewer_fixed_keys);

        let app_dir = tempfile::tempdir().unwrap();
        let lib_dir = tempfile::tempdir().unwrap();
        let first_path = lib_dir.path().join("01_first.png");
        write_settled_test_png(&first_path);

        let core = Arc::new(
            startup::CoreServices::init_in_dir_with_secrets(
                app_dir.path().to_path_buf(),
                false,
                comfy_core::secrets::SecretStore::with_backend(Arc::new(
                    comfy_core::secrets::MemoryKeyringBackend::new(),
                )),
            )
            .unwrap(),
        );
        let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());

        let (wh, shell_ent) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(1200.), px(780.)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let (_tx, rx) = async_channel::bounded(4);
                        let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));
                        let open = lib_dir.path().to_path_buf();
                        cx.new(|cx| {
                            ComfyShellApp::new(
                                Arc::clone(&core),
                                Arc::clone(&tokio_rt),
                                ai,
                                Some(open),
                                None,
                                Arc::new(AtomicBool::new(false)),
                                false,
                                false,
                                rx,
                                window,
                                cx,
                            )
                        })
                    },
                )
            })
            .unwrap();
        let mut vcx = VisualTestContext::from_window(wh, cx);

        let wait_scans = |vcx: &mut VisualTestContext, target: u64| {
            let deadline = std::time::Instant::now() + Duration::from_secs(6);
            while std::time::Instant::now() < deadline {
                vcx.run_until_parked();
                if shell_ent.read_with(vcx, |app, _| app.completed_folder_scans >= target) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            panic!(
                "timed out waiting for completed_folder_scans >= {target} (got {})",
                shell_ent.read_with(vcx, |app, _| app.completed_folder_scans)
            );
        };

        wait_scans(&mut vcx, 1);
        shell_ent.read_with(&vcx, |app, _| {
            assert_eq!(app.scan_gen.load(Ordering::Acquire), 1);
            assert_eq!(app.library.images.len(), 1);
        });

        // Re-scan same folder & recursive=false via SortMethod change (NameAsc -> Newest)
        vcx.update(|window, cx| {
            shell_ent.update(cx, |app, cx| {
                app.handle_action(
                    ShellViewAction::ApplySearch {
                        query: String::new(),
                        model: String::new(),
                        sampler: String::new(),
                        sort_method: app_state::SortMethod::Newest,
                        recursive: false,
                        search_library_folders: false,
                    },
                    window,
                    cx,
                );
            });
        });
        wait_scans(&mut vcx, 2);

        // Re-scan again via ReloadFolder (same folder, same recursive, same SortMethod)
        vcx.update(|window, cx| {
            shell_ent.update(cx, |app, cx| {
                app.handle_action(ShellViewAction::ReloadFolder, window, cx);
            });
        });
        wait_scans(&mut vcx, 3);
        shell_ent.read_with(&vcx, |app, _| {
            assert_eq!(app.scan_gen.load(Ordering::Acquire), 3);
        });

        // Write a new image on disk and verify live watcher FolderDelta + DB indexing arrive
        std::thread::sleep(Duration::from_millis(80));
        let added_path = lib_dir.path().join("02_live_added.png");
        write_settled_test_png(&added_path);
        let added_norm = normalize_path(&added_path.to_string_lossy());

        let deadline_add = std::time::Instant::now() + Duration::from_secs(6);
        let mut saw_added = false;
        while std::time::Instant::now() < deadline_add {
            vcx.run_until_parked();
            let in_ui = shell_ent.read_with(&vcx, |app, _| {
                app.library
                    .images
                    .iter()
                    .any(|i| i.name == "02_live_added.png")
            });
            let in_db = core
                .db
                .read(|conn| {
                    conn.conn
                        .query_row(
                            "SELECT width, height FROM images WHERE path = ?1 COLLATE NOCASE",
                            [&added_norm],
                            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                        )
                        .map_err(|e| e.to_string())
                })
                .is_ok_and(|(w, h)| w == 16 && h == 16);
            if in_ui && in_db {
                saw_added = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            saw_added,
            "same-scope rescans must NOT silence live watcher FolderDelta/MetadataChunkUpdated (images={:?})",
            shell_ent.read_with(&vcx, |app, _| {
                app.library
                    .images
                    .iter()
                    .map(|i| i.name.clone())
                    .collect::<Vec<_>>()
            })
        );

        // Delete 01_first.png and verify live removal delta updates library.images
        std::fs::remove_file(&first_path).unwrap();
        let deadline_del = std::time::Instant::now() + Duration::from_secs(6);
        let mut saw_removed = false;
        while std::time::Instant::now() < deadline_del {
            vcx.run_until_parked();
            let names = shell_ent.read_with(&vcx, |app, _| {
                app.library
                    .images
                    .iter()
                    .map(|i| i.name.clone())
                    .collect::<Vec<_>>()
            });
            if names == vec!["02_live_added.png".to_string()] {
                saw_removed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            saw_removed,
            "live watcher deletion delta should remove 01_first.png after same-scope rescans"
        );
    }

    #[gpui_kit::test]
    fn comfy_shell_recursive_toggle_resets_watcher_scope_and_drops_stale_events(
        cx: &mut TestAppContext,
    ) {
        use comfy_core::scanner::ScannerHost as _;

        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        cx.update(theme::init_theme);
        cx.update(ime::bind_ime_text_input_keys);
        cx.update(selectable_text::ensure_key_bindings);
        cx.update(app_state::bind_viewer_fixed_keys);

        let app_dir = tempfile::tempdir().unwrap();
        let lib_dir = tempfile::tempdir().unwrap();
        write_settled_test_png(&lib_dir.path().join("top.png"));
        write_settled_test_png(&lib_dir.path().join("sub/nested_init.png"));
        let norm_lib = normalize_folder_scope(&lib_dir.path().to_string_lossy());

        let core = Arc::new(
            startup::CoreServices::init_in_dir_with_secrets(
                app_dir.path().to_path_buf(),
                false,
                comfy_core::secrets::SecretStore::with_backend(Arc::new(
                    comfy_core::secrets::MemoryKeyringBackend::new(),
                )),
            )
            .unwrap(),
        );
        let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());

        let (wh, shell_ent) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(1200.), px(780.)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let (_tx, rx) = async_channel::bounded(4);
                        let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));
                        let open = lib_dir.path().to_path_buf();
                        cx.new(|cx| {
                            ComfyShellApp::new(
                                Arc::clone(&core),
                                Arc::clone(&tokio_rt),
                                ai,
                                Some(open),
                                None,
                                Arc::new(AtomicBool::new(false)),
                                false,
                                false,
                                rx,
                                window,
                                cx,
                            )
                        })
                    },
                )
            })
            .unwrap();
        let mut vcx = VisualTestContext::from_window(wh, cx);

        let deadline1 = std::time::Instant::now() + Duration::from_secs(6);
        while std::time::Instant::now() < deadline1 {
            vcx.run_until_parked();
            if shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 1) {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(
            shell_ent.read_with(&vcx, |app, _| app.library.images.len()),
            1
        );

        let (stale_gen, stale_host) = shell_ent.read_with(&vcx, |app, _| {
            let g = app.scan_gen.load(Ordering::Acquire);
            let h = app.make_scan_host(g, norm_lib.clone());
            (g, h)
        });

        // Toggle recursive=true and immediately inject stale non-recursive FolderDelta
        vcx.update(|window, cx| {
            shell_ent.update(cx, |app, cx| {
                app.handle_action(
                    ShellViewAction::ApplySearch {
                        query: String::new(),
                        model: String::new(),
                        sampler: String::new(),
                        sort_method: app_state::SortMethod::NameAsc,
                        recursive: true,
                        search_library_folders: false,
                    },
                    window,
                    cx,
                );
                let stale_delta = FolderDelta {
                    folder: norm_lib.clone(),
                    removed: vec![normalize_path(
                        &lib_dir.path().join("top.png").to_string_lossy(),
                    )],
                    added: Vec::new(),
                    total: 0,
                    checksum: 0,
                };
                stale_host.emit(ScanEvent::FolderDelta(stale_delta.clone()));
                let _ = app
                    .scan_tx
                    .try_send((stale_gen, ScanEvent::FolderDelta(stale_delta)));
            });
        });

        let deadline2 = std::time::Instant::now() + Duration::from_secs(6);
        while std::time::Instant::now() < deadline2 {
            vcx.run_until_parked();
            if shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 2) {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(
            shell_ent.read_with(&vcx, |app, _| app.library.images.len()),
            2,
            "recursive=true scan must find both top.png and sub/nested_init.png and drop stale non-recursive deltas"
        );

        // Live nested write must be observed by the new recursive watcher
        std::thread::sleep(Duration::from_millis(80));
        write_settled_test_png(&lib_dir.path().join("sub/03_live_nested.png"));
        let deadline3 = std::time::Instant::now() + Duration::from_secs(6);
        let mut saw_nested = false;
        while std::time::Instant::now() < deadline3 {
            vcx.run_until_parked();
            if shell_ent.read_with(&vcx, |app, _| {
                app.library
                    .images
                    .iter()
                    .any(|i| i.name == "03_live_nested.png")
            }) {
                saw_nested = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            saw_nested,
            "toggling recursive=true must install recursive watcher delivering nested FolderDelta"
        );
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&[0, 0, 0, 0]);
        out
    }

    fn write_png_with_prompt(path: &Path, parameters: &str) {
        let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&16u32.to_be_bytes());
        ihdr[4..8].copy_from_slice(&16u32.to_be_bytes());
        png.extend(png_chunk(b"IHDR", &ihdr));
        let mut text = b"parameters\0".to_vec();
        text.extend_from_slice(parameters.as_bytes());
        png.extend(png_chunk(b"tEXt", &text));
        png.extend(png_chunk(b"IDAT", &[0u8; 4]));
        png.extend(png_chunk(b"IEND", &[]));
        std::fs::write(path, png).unwrap();
    }

    fn click_selector(vcx: &mut VisualTestContext, selector: &'static str) {
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
        let bounds = vcx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("expected debug_bounds for `{selector}`"));
        vcx.simulate_click(bounds.center(), gpui_kit::Modifiers::none());
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
    }

    struct PromptStudioShellHarness {
        _app_dir: tempfile::TempDir,
        _drop_tx: async_channel::Sender<Vec<PathBuf>>,
        core: Arc<CoreServices>,
        shell_ent: Entity<ComfyShellApp>,
        vcx: VisualTestContext,
    }

    fn open_prompt_studio_shell_harness(cx: &mut TestAppContext) -> PromptStudioShellHarness {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        cx.update(theme::init_theme);
        cx.update(ime::bind_ime_text_input_keys);
        cx.update(selectable_text::ensure_key_bindings);
        cx.update(app_state::bind_viewer_fixed_keys);

        let app_dir = tempfile::tempdir().unwrap();
        let core =
            Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
        let (drop_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(4);
        let ime_flag = Arc::new(AtomicBool::new(false));
        let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

        let (wh, shell_ent) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(1280.), px(860.)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let ent = cx.new(|cx| {
                            ComfyShellApp::new(
                                Arc::clone(&core),
                                Arc::clone(&tokio_rt),
                                Arc::clone(&ai),
                                None,
                                None,
                                ime_flag.clone(),
                                false,
                                false,
                                drop_rx,
                                window,
                                cx,
                            )
                        });
                        let weak = ent.downgrade();
                        cx.intercept_keystrokes(move |event, window, cx| {
                            if let Some(e) = weak.upgrade() {
                                handle_comfy_keystroke(&e, event, window, cx);
                            }
                        })
                        .detach();
                        ent
                    },
                )
            })
            .unwrap();
        let vcx = VisualTestContext::from_window(wh, cx);
        vcx.run_until_parked();

        PromptStudioShellHarness {
            _app_dir: app_dir,
            _drop_tx: drop_tx,
            core,
            shell_ent,
            vcx,
        }
    }

    fn prompt_studio_entity(
        shell_ent: &Entity<ComfyShellApp>,
        cx: &App,
    ) -> Entity<PromptStudioController> {
        shell_ent
            .read(cx)
            .prompt_studio
            .clone()
            .expect("prompt_studio initialized")
    }

    fn read_prompt_studio<R>(
        shell_ent: &Entity<ComfyShellApp>,
        vcx: &VisualTestContext,
        f: impl FnOnce(&ComfyShellApp, &PromptStudioController, &App) -> R,
    ) -> R {
        shell_ent.read_with(vcx, |s, cx| {
            let ps = s.prompt_studio.as_ref().expect("prompt_studio initialized");
            f(s, ps.read(cx), cx)
        })
    }

    fn run_workshop_generate_and_wait(
        shell_ent: &Entity<ComfyShellApp>,
        vcx: &mut VisualTestContext,
        failure_msg: &str,
    ) -> Vec<String> {
        click_selector(vcx, "ws-run-generate");
        let gen_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < gen_deadline {
            vcx.run_until_parked();
            let ready = read_prompt_studio(shell_ent, vcx, |_, ps, cx| {
                !ps.workshop.read(cx).generated_prompts().is_empty()
            });
            if ready {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let generated_prompts = read_prompt_studio(shell_ent, vcx, |_, ps, cx| {
            ps.workshop.read(cx).generated_prompts()
        });
        assert!(!generated_prompts.is_empty(), "{failure_msg}");
        generated_prompts
    }

    #[gpui_kit::test]
    fn gpui_test_prompt_studio_tab_bar_clicks_and_drop_guard_sync_without_lease_panic(
        cx: &mut TestAppContext,
    ) {
        let media_dir = tempfile::tempdir().unwrap();
        let drop_dir = tempfile::tempdir().unwrap();
        let first_img = media_dir.path().join("workshop_source_1.png");
        let second_img = media_dir.path().join("workshop_source_2.png");
        write_png_with_prompt(
            &first_img,
            "1girl, silver hair, cathedral\nNegative prompt: blurry\nSteps: 20, Sampler: Euler a",
        );
        write_png_with_prompt(
            &second_img,
            "1girl, blue eyes, starry sky\nSteps: 20, Sampler: Euler a",
        );

        let PromptStudioShellHarness {
            _app_dir,
            _drop_tx,
            core,
            shell_ent,
            mut vcx,
        } = open_prompt_studio_shell_harness(cx);

        let assert_prompt_studio_tab = |vcx: &VisualTestContext, expected: PromptStudioTab| {
            read_prompt_studio(&shell_ent, vcx, |s, ps, _| {
                assert_eq!(
                    s.active_overlay,
                    ActiveOverlay::PromptStudio(expected),
                    "ComfyShellApp::active_overlay must match clicked tab {expected:?}"
                );
                assert_eq!(
                    ps.active_tab, expected,
                    "PromptStudioController::active_tab must match clicked tab {expected:?}"
                );
            });
        };

        // 1. Open Prompt Studio (Workshop), drop a prompted PNG, and generate Workshop output.
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.handle_action(
                    ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                        PromptStudioTab::Workshop,
                    )),
                    window,
                    cx,
                );
                s.accept_dropped_paths(vec![first_img.clone()], window, cx);
            });
        });
        vcx.run_until_parked();
        assert_prompt_studio_tab(&vcx, PromptStudioTab::Workshop);

        let generated_prompts = run_workshop_generate_and_wait(
            &shell_ent,
            &mut vcx,
            "Workshop must generate prompt results from dropped PNG metadata",
        );

        // 2. Click Tag Taxonomy via segmented TabBar: no lease panic, lockstep overlay/tab sync,
        //    and Workshop prompt cache is refreshed & importable inside Tag Taxonomy.
        click_selector(&mut vcx, "prompt-studio-tab-taxonomy");
        assert_prompt_studio_tab(&vcx, PromptStudioTab::TagTaxonomy);
        read_prompt_studio(&shell_ent, &vcx, |_, ps, _| {
            assert_eq!(
                ps.cached_workshop_prompts(),
                generated_prompts,
                "Switching to Tag Taxonomy must keep shared Workshop prompt cache synced"
            );
        });

        click_selector(&mut vcx, "tax-import-workshop");
        let import_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < import_deadline {
            vcx.run_until_parked();
            let imported = read_prompt_studio(&shell_ent, &vcx, |_, ps, cx| {
                !ps.taxonomy.read(cx).lines().is_empty()
            });
            if imported {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let imported_lines = read_prompt_studio(&shell_ent, &vcx, |_, ps, cx| {
            ps.taxonomy.read(cx).lines().to_vec()
        });
        assert_eq!(
            imported_lines, generated_prompts,
            "Tag Taxonomy Workshop import must read the latest Workshop prompt cache"
        );

        // 3. Post-click drop-guard integrity: dropping a folder while on Tag Taxonomy must emit
        //    the blocking toast without mutating library folder or Workshop target paths.
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.accept_dropped_paths(vec![drop_dir.path().to_path_buf()], window, cx);
            });
        });
        vcx.run_until_parked();
        read_prompt_studio(&shell_ent, &vcx, |s, ps, cx| {
            assert!(
                s.toasts
                    .items()
                    .back()
                    .is_some_and(|t| t.message.contains("Close the open window")),
                "Dropping a folder while on Tag Taxonomy must emit blocking informational toast"
            );
            assert!(
                s.session.folder_path.is_none(),
                "Blocked drop must not mutate Desktop Workspace library folder"
            );
            let ws_targets = ps.workshop.read(cx).target_paths().to_vec();
            assert_eq!(
                ws_targets,
                vec![normalize_path(&first_img.to_string_lossy())],
                "Blocked drop on Tag Taxonomy must not mutate hidden Workshop target paths"
            );
        });

        // 4. Click Recombiner via segmented TabBar.
        click_selector(&mut vcx, "prompt-studio-tab-recombiner");
        assert_prompt_studio_tab(&vcx, PromptStudioTab::Recombiner);

        // 5. Update Workshop filter in settings and click AI Composer via segmented TabBar ->
        //    assert AI Composer synchronizes the updated Workshop filter.
        let synced_tag = "tab_bar_sync_excluded_tag".to_string();
        let mut next_settings = core.settings.get();
        next_settings
            .workshop
            .filter
            .exact_match
            .push(synced_tag.clone());
        core.settings.update(next_settings).unwrap();
        read_prompt_studio(&shell_ent, &vcx, |_, ps, cx| {
            assert!(
                !ps.ai_composer
                    .read(cx)
                    .workshop_filter()
                    .exact_match
                    .contains(&synced_tag),
                "AI Composer should not hold the newly saved Workshop filter before switching"
            );
        });

        click_selector(&mut vcx, "prompt-studio-tab-ai-composer");
        assert_prompt_studio_tab(&vcx, PromptStudioTab::AiComposer);
        read_prompt_studio(&shell_ent, &vcx, |_, ps, cx| {
            assert!(
                ps.ai_composer
                    .read(cx)
                    .workshop_filter()
                    .exact_match
                    .contains(&synced_tag),
                "Clicking AI Composer tab must sync active Workshop filter rules"
            );
        });

        // 6. Click Workshop via segmented TabBar, then repeat-click Workshop (safe no-op).
        click_selector(&mut vcx, "prompt-studio-tab-workshop");
        assert_prompt_studio_tab(&vcx, PromptStudioTab::Workshop);

        click_selector(&mut vcx, "prompt-studio-tab-workshop");
        assert_prompt_studio_tab(&vcx, PromptStudioTab::Workshop);

        // 7. Dropping a second image while back on Workshop routes into Workshop.
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.accept_dropped_paths(vec![second_img.clone()], window, cx);
            });
        });
        vcx.run_until_parked();
        read_prompt_studio(&shell_ent, &vcx, |s, ps, cx| {
            assert!(s.session.folder_path.is_none());
            let ws_targets = ps.workshop.read(cx).target_paths().to_vec();
            assert_eq!(ws_targets.len(), 2);
            assert!(ws_targets.contains(&normalize_path(&second_img.to_string_lossy())));
        });

        // 8. Click Close (Esc) button via simulated click -> Overlay closes cleanly,
        //    and reopening Prompt Studio + clicking Tag Taxonomy preserves prior Taxonomy lines.
        click_selector(&mut vcx, "close-prompt-studio");
        shell_ent.read_with(&vcx, |s, _| {
            assert_eq!(
                s.active_overlay,
                ActiveOverlay::None,
                "Clicking close-prompt-studio must close the Prompt Studio overlay"
            );
        });

        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.handle_action(
                    ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                        PromptStudioTab::Workshop,
                    )),
                    window,
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        assert_prompt_studio_tab(&vcx, PromptStudioTab::Workshop);

        click_selector(&mut vcx, "prompt-studio-tab-taxonomy");
        assert_prompt_studio_tab(&vcx, PromptStudioTab::TagTaxonomy);
        read_prompt_studio(&shell_ent, &vcx, |_, ps, cx| {
            assert_eq!(
                ps.taxonomy.read(cx).lines(),
                imported_lines.as_slice(),
                "Reopening Prompt Studio must preserve prior Tag Taxonomy lines without crashing"
            );
        });
    }

    #[gpui_kit::test]
    fn gpui_test_workshop_send_to_taxonomy_button_click_handoff_without_lease_panic(
        cx: &mut TestAppContext,
    ) {
        let media_dir = tempfile::tempdir().unwrap();
        let first_img = media_dir.path().join("handoff_source_1.png");
        let second_img = media_dir.path().join("handoff_source_2.png");
        write_png_with_prompt(
            &first_img,
            "1girl, silver hair, cathedral, stained glass\nNegative prompt: blurry\nSteps: 20, Sampler: Euler a",
        );
        write_png_with_prompt(
            &second_img,
            "1girl, golden eyes, moonlight garden\nSteps: 20, Sampler: Euler a",
        );

        let PromptStudioShellHarness {
            _app_dir,
            _drop_tx,
            core: _,
            shell_ent,
            mut vcx,
        } = open_prompt_studio_shell_harness(cx);

        // 1. Open Prompt Studio on Workshop with no generated results yet.
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.handle_action(
                    ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                        PromptStudioTab::Workshop,
                    )),
                    window,
                    cx,
                );
            });
        });
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();

        assert!(
            vcx.debug_bounds("ws-send-taxonomy").is_none(),
            "ws-send-taxonomy button is only rendered once Workshop has generated results"
        );

        // Trigger empty-results Send to Taxonomy path -> informational toast, stay on Workshop, no panic.
        vcx.update(|window, cx| {
            let ws = prompt_studio_entity(&shell_ent, cx)
                .read(cx)
                .workshop
                .clone();
            ws.update(cx, |ws, cx| {
                ws.send_results_to_taxonomy(window, cx);
            });
        });
        vcx.run_until_parked();

        read_prompt_studio(&shell_ent, &vcx, |s, ps, cx| {
            let toast = s
                .toasts
                .items()
                .back()
                .expect("empty Send to Taxonomy must emit an informational toast");
            assert_eq!(toast.level, ToastLevel::Info);
            assert_eq!(toast.message, "Generate prompts first");
            assert_eq!(
                s.active_overlay,
                ActiveOverlay::PromptStudio(PromptStudioTab::Workshop),
                "empty Send to Taxonomy must stay on Workshop"
            );
            assert_eq!(ps.active_tab, PromptStudioTab::Workshop);
            assert!(
                ps.taxonomy.read(cx).lines().is_empty(),
                "empty Send to Taxonomy must not modify Tag Taxonomy lines"
            );
        });

        // 2. Drop prompted PNGs into Workshop and generate results via live ws-run-generate click.
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.accept_dropped_paths(vec![first_img.clone(), second_img.clone()], window, cx);
            });
        });
        vcx.run_until_parked();

        let generated_prompts = run_workshop_generate_and_wait(
            &shell_ent,
            &mut vcx,
            "Workshop must generate prompt results before clicking Send to Taxonomy",
        );

        // 3. Click the rendered Send to Taxonomy button through GPUI's live mouse hit-test path.
        click_selector(&mut vcx, "ws-send-taxonomy");

        // 4. Verify zero lease panic, synchronized overlay/tab transition, cache update, and import.
        read_prompt_studio(&shell_ent, &vcx, |s, ps, cx| {
            assert_eq!(
                s.active_overlay,
                ActiveOverlay::PromptStudio(PromptStudioTab::TagTaxonomy),
                "ComfyShellApp::active_overlay must transition to TagTaxonomy after Send to Taxonomy"
            );
            assert_eq!(
                ps.active_tab,
                PromptStudioTab::TagTaxonomy,
                "PromptStudioController::active_tab must transition to TagTaxonomy"
            );
            assert_eq!(
                ps.cached_workshop_prompts(),
                generated_prompts,
                "shared Workshop prompt cache must contain the transferred prompts"
            );
            assert_eq!(
                ps.taxonomy.read(cx).lines(),
                generated_prompts.as_slice(),
                "TaxonomyController must hold the transferred prompt lines"
            );
            assert!(
                s.toasts.items().back().is_some_and(
                    |t| t.level == ToastLevel::Success && t.message.contains("from Workshop")
                ),
                "Send to Taxonomy must emit the Workshop import success toast"
            );
        });
    }

    #[gpui_kit::test]
    fn gpui_test_image_tools_tab_bar_clicks_sync_active_overlay_and_preserve_single_origin(
        cx: &mut TestAppContext,
    ) {
        let media_dir = tempfile::tempdir().unwrap();
        let img_path = media_dir.path().join("crop_source.png");
        write_png_with_prompt(&img_path, "1girl, test crop source\nSteps: 20");
        let norm_folder =
            comfy_core::paths::normalize_folder_scope(&media_dir.path().to_string_lossy());
        let norm_img = comfy_core::paths::normalize_path(&img_path.to_string_lossy());

        let PromptStudioShellHarness {
            _app_dir,
            _drop_tx,
            core: _,
            shell_ent,
            mut vcx,
        } = open_prompt_studio_shell_harness(cx);

        // Seed library with one image and open Image Tools from Single view (`opened_from_single = true`).
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.session.folder_path = Some(norm_folder.clone());
                s.library.images = vec![ImageItemDto {
                    path: norm_img.clone(),
                    name: "crop_source.png".to_string(),
                    size: 128,
                    mtime: 1,
                    width: 1,
                    height: 1,
                    batch_key: 0,
                }];
                s.library.current_index = 0;
                s.handle_action(ShellViewAction::OpenBatchCropFromSingle, window, cx);
            });
        });
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();

        let assert_image_tools_tab = |vcx: &VisualTestContext, expected: ImageToolTab| {
            shell_ent.read_with(vcx, |s, cx| {
                assert_eq!(
                    s.active_overlay,
                    ActiveOverlay::ImageTools(expected),
                    "ComfyShellApp::active_overlay must match ImageTools({expected:?})"
                );
                let it = s
                    .image_tools
                    .as_ref()
                    .expect("image_tools initialized")
                    .read(cx);
                assert_eq!(
                    it.active_tab, expected,
                    "ImageToolsPanel::active_tab must match {expected:?}"
                );
            });
        };

        assert_image_tools_tab(&vcx, ImageToolTab::BatchCrop);
        shell_ent.read_with(&vcx, |s, cx| {
            let bc = s.image_tools.as_ref().unwrap().read(cx).batch_crop.read(cx);
            assert!(
                bc.opened_from_single,
                "OpenBatchCropFromSingle must set opened_from_single"
            );
        });

        // Cycle Converter -> Shrink -> BatchCrop -> repeat BatchCrop via live simulated clicks.
        click_selector(&mut vcx, "image-tools-tab-converter");
        assert_image_tools_tab(&vcx, ImageToolTab::Converter);

        click_selector(&mut vcx, "image-tools-tab-shrink");
        assert_image_tools_tab(&vcx, ImageToolTab::Shrink);

        click_selector(&mut vcx, "image-tools-tab-batch-crop");
        assert_image_tools_tab(&vcx, ImageToolTab::BatchCrop);

        click_selector(&mut vcx, "image-tools-tab-batch-crop");
        assert_image_tools_tab(&vcx, ImageToolTab::BatchCrop);

        // Switching tabs inside an already-open Image Tools overlay must preserve `opened_from_single`
        // and restore BatchCrop canvas focus when returning to BatchCrop.
        vcx.update(|window, cx| {
            let bc = shell_ent
                .read(cx)
                .image_tools
                .as_ref()
                .unwrap()
                .read(cx)
                .batch_crop
                .read(cx);
            assert!(
                bc.opened_from_single,
                "In-overlay tab switching must preserve opened_from_single"
            );
            assert!(
                bc.canvas_focus_handle(cx).is_focused(window),
                "Returning to BatchCrop via tab bar must focus the crop canvas"
            );
        });

        // Closing and reopening via header (not Single) must reset `opened_from_single = false`.
        click_selector(&mut vcx, "close-image-tools");
        shell_ent.read_with(&vcx, |s, _| {
            assert_eq!(s.active_overlay, ActiveOverlay::None);
        });

        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.handle_action(
                    ShellViewAction::OpenOverlay(ActiveOverlay::ImageTools(
                        ImageToolTab::BatchCrop,
                    )),
                    window,
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        assert_image_tools_tab(&vcx, ImageToolTab::BatchCrop);
        shell_ent.read_with(&vcx, |s, cx| {
            let bc = s.image_tools.as_ref().unwrap().read(cx).batch_crop.read(cx);
            assert!(
                !bc.opened_from_single,
                "Fresh header launch into BatchCrop must reset opened_from_single"
            );
        });
    }
}
