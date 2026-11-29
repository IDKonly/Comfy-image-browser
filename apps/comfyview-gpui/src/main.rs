use std::cell::RefCell;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use comfyview_gpui::{
    app_state::{
        self, collect_shortcut_guard, should_dispatch_viewer_shortcut, ActiveOverlay,
        AutoClassifyPreview, EscapeLayerStack, FolderActionConfirm, FolderActionKind,
        FolderActionsMenuState, ImageToolTab, LibraryViewModel, PromptStudioTab, SessionViewModel,
        ShortcutsConfig, ToastLevel, ToastQueue, UndoStack, ViewMode, ViewerCommand,
    },
    elements::{
        batch_crop_canvas::{render_crop_toolbar, BatchCropCanvasElement, BatchCropState},
        compare_pane::{
            render_compare_controls_bar, render_compare_diff_panel, ComparePaneElement,
            CompareState,
        },
        tag_picker_grid::{render_tag_picker_toolbar, TagPickerGrid, TagPickerState},
        zoom_pan::{render_zoom_toolbar, ZoomPanState, ZoomPanViewer},
    },
    ime, masonry, selectable_text, theme, tokio_bridge, win32_shell, PocItemStatus,
    PocVerifyReport,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::{
    div, point, px, rgb, rgba, size, AnyWindowHandle, App, AppContext, AsyncApp,
    AsyncWindowContext, Bounds, ClickEvent, Context, ElementId, Entity, ExternalPaths,
    FocusHandle, Focusable as _, InteractiveElement, IntoElement, KeystrokeEvent, ParentElement,
    Render, SharedString, Stateful, StatefulInteractiveElement, Styled, Subscription, Task, Window,
    WindowBounds, WindowOptions,
};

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

struct CliArgs {
    verify_mode: bool,
    poc_tabs: bool,
    json_out: Option<PathBuf>,
}

fn parse_cli_args() -> CliArgs {
    let mut verify_mode = false;
    let mut poc_tabs = false;
    let mut json_out = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--poc-verify" {
            verify_mode = true;
        } else if arg == "--poc-tabs" {
            poc_tabs = true;
        } else if arg == "--json-out" {
            if let Some(path) = args.next() {
                json_out = Some(PathBuf::from(path));
            }
        } else if let Some(rest) = arg.strip_prefix("--json-out=") {
            json_out = Some(PathBuf::from(rest));
        }
    }
    CliArgs {
        verify_mode,
        poc_tabs,
        json_out,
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
        .hover(|s| {
            s.bg(if active { rgb(0x2563eb) } else { rgb(0x2a303c) })
        })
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
        .child(div().text_xs().text_color(rgb(0x9ca3af)).child(label.into()))
        .child(div().text_xs().text_color(rgb(0xf4f4f5)).child(value.into()))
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
            .with_placeholder("한글 / CJK / ASCII 입력 테스트 (Enter=Submit, Esc=Cancel)", cx)
            .with_hwnd(hwnd, cx);
        let ime_active_flag = ime_input.state.read(cx).ime_active_flag.clone();
        let ime_hook_installed = if !verify_mode {
            hwnd.is_some_and(|raw| ime::install_ime_subclass_hook(raw, ime_active_flag.clone()).is_ok())
        } else {
            false
        };
        let _ime_keystroke_sub =
            ime::install_ime_keystroke_interceptor(ime_input.state.clone(), cx);

        let sample_prompt = "masterpiece, best quality, ultra-detailed, 1girl, blue_eyes, silver_hair, cinematic_lighting\n\
            한국어 프롬프트 테스트: 고해상도 일러스트레이션, 부드러운 역광, 세밀한 배경 묘사\n\
            Steps: 28, Sampler: Euler a, CFG scale: 7, Seed: 421908312, Model: animagine_xl_v31";
        let selectable_state = cx.new(|cx| selectable_text::SelectableTextState::new(sample_prompt, cx));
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
                        div()
                            .text_sm()
                            .text_color(rgb(0xf4f4f5))
                            .child("PoC Item 2: SelectableText (Drag, Double/Triple Click, Ctrl+C)"),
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
                                        let ok = selectable_text::SelectableTextState::copy_to_clipboard(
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
                            .child(
                                poc_button("sel-clear-btn", "Clear", false).on_click(cx.listener(
                                    |this, _: &ClickEvent, _window, cx| {
                                        this.selectable_state
                                            .update(cx, |s, cx| s.clear_selection(cx));
                                        this.copy_feedback = None;
                                        cx.notify();
                                    },
                                )),
                            ),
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
                        div()
                            .text_sm()
                            .text_color(rgb(0xf4f4f5))
                            .child("PoC Item 5: rfd HWND Parent Ownership & OLE ExternalPaths Drop"),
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
            .child(div().flex_1().child(win32_shell::render_drop_zone(&self.drop_zone, cx)))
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
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .children(PocTab::ALL.into_iter().map(|tab| {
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
                            })),
                    )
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
    // Frame 0: let the initial window settle, then run Items 1, 2, 5 and spawn Item 4 HTTP roundtrips.
    if step == 0 {
        let item1 = ime::run_live_ime_check(window, cx);
        let item2 = selectable_text::run_live_selectable_text_check(window, cx);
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
            s.item2 = Some(item2);
            s.item5 = Some(item5);
            s.mem_before = mem_before;
            s.bridge_rx = Some(rx);
            s.last_frame_at = Some(Instant::now());
        }

        app_entity.update(cx, |app, cx| {
            app.verify_stage_label =
                format!("Verifying Item 3 (120 DX11 frames) + Item 4 (Tokio HTTP)...");
            app.masonry_state
                .borrow()
                .scroll_handle
                .set_offset(point(px(0.0), px(0.0)));
            cx.notify();
        });

        schedule_verify_step(session, 1, window);
        return;
    }

    // Steps 1..=VERIFY_SCROLL_FRAMES: drive 120 live DX11 frames scrolling 10k masonry items.
    let app_entity = session.borrow().app_entity.clone();
    {
        let mut s = session.borrow_mut();
        if let Some(prev) = s.last_frame_at {
            s.frame_draw_ms.push(prev.elapsed().as_secs_f64() * 1000.0);
        }
        let painted = app_entity.read(cx).masonry_state.borrow().last_painted_count;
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
// M2.1a ComfyShellApp (Pre-Link Pure GPUI Shell Preview)
// ---------------------------------------------------------------------------

struct ComfyShellApp {
    hwnd: Option<isize>,
    ime_active_flag: Arc<AtomicBool>,
    ime_hook_installed: bool,
    wm_drop_fallback_installed: bool,
    focus_handle: FocusHandle,
    session: SessionViewModel,
    library: LibraryViewModel,
    shortcuts: ShortcutsConfig,
    undo_stack: UndoStack,
    toasts: ToastQueue,
    escape_stack: EscapeLayerStack,
    active_overlay: ActiveOverlay,
    folder_menu_open: bool,
    sidebar_open: bool,
    debug_panel_open: bool,
    search_input: Entity<InputState>,
    masonry_state: Rc<RefCell<masonry::MasonryState>>,
    zoom_state: Entity<ZoomPanState>,
    compare_state: Entity<CompareState>,
    crop_state: Entity<BatchCropState>,
    tag_picker_state: Entity<TagPickerState>,
    custom_ime_inputs: Vec<Entity<ime::ImeTextInputState>>,
    last_dropped_paths: Vec<PathBuf>,
    _subscriptions: Vec<Subscription>,
    _drop_pump_task: Option<Task<()>>,
}

impl ComfyShellApp {
    fn new(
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

        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Search tags (/ )..."));
        let zoom_state = cx.new(ZoomPanState::new);
        let compare_state = cx.new(CompareState::new);
        let crop_state = cx.new(|cx| BatchCropState::new(window, cx));
        let tag_picker_state = cx.new(|_| {
            TagPickerState::new(vec![
                "1girl".into(),
                "blue_eyes".into(),
                "cinematic_lighting".into(),
                "hair".into(),
                "long_hair".into(),
                "masterpiece".into(),
                "silver_hair".into(),
                "solo".into(),
            ])
        });

        let poc_items = masonry::generate_poc_items(24);
        let masonry_state = Rc::new(RefCell::new(masonry::MasonryState::new(
            poc_items,
            4,
            masonry::DEFAULT_MAX_CACHE_ENTRIES,
            masonry::DEFAULT_MAX_CACHE_BYTES,
        )));

        let mut subs = Vec::new();
        for ent_obs in [
            cx.observe(&zoom_state, |_, _, cx| cx.notify()),
            cx.observe(&compare_state, |_, _, cx| cx.notify()),
            cx.observe(&crop_state, |_, _, cx| cx.notify()),
            cx.observe(&tag_picker_state, |_, _, cx| cx.notify()),
        ] {
            subs.push(ent_obs);
        }

        let drop_pump = cx.spawn(async move |weak_self, cx: &mut AsyncApp| {
            while let Ok(paths) = drop_rx.recv().await {
                if weak_self
                    .update(cx, |this, cx| this.handle_external_paths(paths, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        let mut toasts = ToastQueue::default();
        toasts.push("ComfyView GPUI dark shell ready", ToastLevel::Info);

        Self {
            hwnd,
            ime_active_flag,
            ime_hook_installed,
            wm_drop_fallback_installed,
            focus_handle,
            session: SessionViewModel::default(),
            library: LibraryViewModel::default(),
            shortcuts: ShortcutsConfig::default(),
            undo_stack: UndoStack::default(),
            toasts,
            escape_stack: EscapeLayerStack::default(),
            active_overlay: ActiveOverlay::None,
            folder_menu_open: false,
            sidebar_open: true,
            debug_panel_open: false,
            search_input,
            masonry_state,
            zoom_state,
            compare_state,
            crop_state,
            tag_picker_state,
            custom_ime_inputs: Vec::new(),
            last_dropped_paths: Vec::new(),
            _subscriptions: subs,
            _drop_pump_task: Some(drop_pump),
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
            self.escape_stack.push("debug-panel", 20);
        } else {
            self.escape_stack.pop("debug-panel");
        }
        cx.notify();
    }

    fn custom_input_focus_and_ime(&self, window: &Window, cx: &App) -> (bool, bool) {
        let cmp = self.compare_state.read(cx);
        let selectable_focused = cmp.diff_text_a.read(cx).focus_handle(cx).is_focused(window)
            || cmp.diff_text_b.read(cx).focus_handle(cx).is_focused(window);
        let mut custom_ime_focused = false;
        let mut custom_ime_composing = false;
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
        (custom_ime_composing, selectable_focused || custom_ime_focused)
    }

    fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        self.library.view_mode = mode;
        self.set_folder_menu_open(false, cx);
        self.close_overlay(cx);
        let triage = mode == ViewMode::Triage;
        self.masonry_state.borrow_mut().set_triage_mode(triage);
        let cols = match mode {
            ViewMode::Triage => self.session.triage_columns,
            ViewMode::Batch => self.session.batch_columns,
            _ => self.session.single_columns,
        };
        self.masonry_state.borrow_mut().set_cols(cols);
        cx.notify();
    }

    fn handle_external_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let normalized = win32_shell::normalize_dropped_paths(&paths);
        if normalized.is_empty() {
            return;
        }
        let count = normalized.len();
        self.last_dropped_paths = normalized;
        self.toasts
            .push(format!("Received {count} dropped path(s)"), ToastLevel::Success);
        cx.notify();
    }

    fn open_folder_action_confirm(&mut self, kind: FolderActionKind, cx: &mut Context<Self>) {
        self.set_folder_menu_open(false, cx);
        let folder = self
            .session
            .folder_path
            .clone()
            .unwrap_or_else(|| "No folder open (preview)".to_string());
        let confirm = match kind {
            FolderActionKind::AutoClassify => FolderActionConfirm::AutoClassify(AutoClassifyPreview {
                folder,
                recursive: self.session.recursive,
                total_moved: 0,
                folder_summary: Vec::new(),
                non_undoable: true,
            }),
            FolderActionKind::MoveNsfw => FolderActionConfirm::MoveNsfw(
                app_state::MoveNsfwPreview {
                    folder,
                    recursive: self.session.recursive,
                    target_subdir: "nsfw".to_string(),
                    tag_count: 0,
                    planned_moves: None,
                    scanned: None,
                },
            ),
            FolderActionKind::MoveToNas => FolderActionConfirm::MoveToNas(
                app_state::MoveToNasPlan {
                    source_paths: Vec::new(),
                    remote_folder: String::new(),
                    delete_local: false,
                },
            ),
        };
        self.open_overlay(ActiveOverlay::Confirm(confirm), cx);
    }

    fn dispatch_command(
        &mut self,
        cmd: ViewerCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match cmd {
            ViewerCommand::ToggleDebugPanel => {
                self.set_debug_panel_open(!self.debug_panel_open, cx);
            }
            ViewerCommand::EscapeTopLayer => {
                if matches!(self.active_overlay, ActiveOverlay::ImageTools(ImageToolTab::BatchCrop)) {
                    let cleared = self.crop_state.update(cx, |s, cx| s.handle_escape(cx));
                    if cleared {
                        return;
                    }
                }
                if self.folder_menu_open {
                    self.set_folder_menu_open(false, cx);
                } else if self.active_overlay != ActiveOverlay::None {
                    self.close_overlay(cx);
                } else if self.debug_panel_open {
                    self.set_debug_panel_open(false, cx);
                }
            }
            ViewerCommand::ToggleBatchView => {
                let next = if self.library.view_mode == ViewMode::Batch {
                    ViewMode::Single
                } else {
                    ViewMode::Batch
                };
                self.set_view_mode(next, cx);
            }
            ViewerCommand::ToggleTriageView => {
                let next = if self.library.view_mode == ViewMode::Triage {
                    ViewMode::Single
                } else {
                    ViewMode::Triage
                };
                self.set_view_mode(next, cx);
            }
            ViewerCommand::ToggleCompareView => {
                let next = if self.library.view_mode == ViewMode::Compare {
                    ViewMode::Single
                } else {
                    ViewMode::Compare
                };
                self.set_view_mode(next, cx);
            }
            ViewerCommand::FocusSearch => {
                self.sidebar_open = true;
                self.search_input.focus_handle(cx).focus(window, cx);
                cx.notify();
            }
            ViewerCommand::UndoLastMove => {
                if let Some(action) = self.undo_stack.pop() {
                    self.toasts.push(
                        format!("Undid {:?} ({} item(s))", action.kind, action.items.len()),
                        ToastLevel::Info,
                    );
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let mode = self.library.view_mode;
        let menu_state = FolderActionsMenuState {
            has_folder: self.session.folder_path.is_some(),
            has_selection_or_current: !self.library.images.is_empty(),
            nsfw_tags_configured: false,
        };

        let mut mode_bar = div().flex().items_center().gap_1();
        for vm in ViewMode::ALL {
            let active = mode == vm;
            mode_bar = mode_bar.child(
                Button::new(("shell-mode", vm as usize))
                    .xsmall()
                    .with_variant(if active {
                        gpui_kit::component::button::ButtonVariant::Primary
                    } else {
                        gpui_kit::component::button::ButtonVariant::Ghost
                    })
                    .label(vm.label())
                    .on_click(cx.listener(move |this, _, _, cx| this.set_view_mode(vm, cx))),
            );
        }

        let mut header = div()
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .py_2()
            .bg(rgb(theme::SOLID_PANEL))
            .border_b_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .font_bold()
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child("ComfyView GPUI"),
                    )
                    .child(mode_bar),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Button::new("shell-folder-actions")
                            .xsmall()
                            .secondary()
                            .label("Folder Actions")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_folder_menu_open(!this.folder_menu_open, cx);
                            })),
                    )
                    .child(
                        Button::new("shell-prompt-studio")
                            .xsmall()
                            .ghost()
                            .label("Prompt Studio")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_overlay(
                                    ActiveOverlay::PromptStudio(PromptStudioTab::Workshop),
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("shell-image-tools")
                            .xsmall()
                            .ghost()
                            .label("Image Tools")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_overlay(
                                    ActiveOverlay::ImageTools(ImageToolTab::BatchCrop),
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("shell-debug")
                            .xsmall()
                            .ghost()
                            .label("Debug")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_debug_panel_open(!this.debug_panel_open, cx);
                            })),
                    ),
            );

        if self.folder_menu_open {
            header = header.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(rgb(theme::SOLID_CARD))
                    .border_1()
                    .border_color(rgba(theme::BORDER_DEFAULT))
                    .child(
                        Button::new("fa-auto-classify")
                            .xsmall()
                            .ghost()
                            .label(if menu_state.can_run(FolderActionKind::AutoClassify) {
                                "Auto-Classify..."
                            } else {
                                "Auto-Classify (Preview)..."
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_folder_action_confirm(FolderActionKind::AutoClassify, cx);
                            })),
                    )
                    .child(
                        Button::new("fa-move-nsfw")
                            .xsmall()
                            .ghost()
                            .label("Move NSFW...")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_folder_action_confirm(FolderActionKind::MoveNsfw, cx);
                            })),
                    )
                    .child(
                        Button::new("fa-move-nas")
                            .xsmall()
                            .ghost()
                            .label("Move to NAS...")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_folder_action_confirm(FolderActionKind::MoveToNas, cx);
                            })),
                    ),
            );
        }

        header
    }

    fn render_stage(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        match &self.active_overlay {
            ActiveOverlay::PromptStudio(tab) => {
                return div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .bg(rgb(theme::SOLID_BASE))
                    .p_4()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child(format!("Prompt Studio — {}", tab.label())),
                            )
                            .child(
                                Button::new("close-prompt-studio")
                                    .xsmall()
                                    .ghost()
                                    .label("Close")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_overlay(cx);
                                    })),
                            ),
                    )
                    .child(render_tag_picker_toolbar(&self.tag_picker_state, cx))
                    .child(
                        div()
                            .flex_1()
                            .rounded_md()
                            .bg(rgb(theme::SOLID_CANVAS))
                            .child(TagPickerGrid::new(
                                "shell-tag-picker",
                                self.tag_picker_state.clone(),
                                cx,
                            )),
                    );
            }
            ActiveOverlay::ImageTools(tab) => {
                return div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .bg(rgb(theme::SOLID_CANVAS))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_3()
                            .py_1p5()
                            .bg(rgb(theme::SOLID_PANEL))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child(format!("Image Tools — {}", tab.label())),
                            )
                            .child(
                                Button::new("close-image-tools")
                                    .xsmall()
                                    .ghost()
                                    .label("Close")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_overlay(cx);
                                    })),
                            ),
                    )
                    .child(render_crop_toolbar(&self.crop_state, None, cx))
                    .child(
                        div()
                            .flex_1()
                            .child(BatchCropCanvasElement::new("shell-batch-crop", self.crop_state.clone())),
                    );
            }
            ActiveOverlay::Confirm(confirm) => {
                let desc = match confirm {
                    FolderActionConfirm::AutoClassify(p) => {
                        format!("Confirm Auto-Classify for '{}' (non-undoable on disk)", p.folder)
                    }
                    FolderActionConfirm::MoveNsfw(p) => {
                        format!("Confirm Move NSFW into '{}/{}'", p.folder, p.target_subdir)
                    }
                    FolderActionConfirm::MoveToNas(p) => {
                        format!("Confirm Move {} item(s) to NAS", p.source_paths.len())
                    }
                };
                return div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(theme::SOLID_CANVAS))
                    .child(
                        div()
                            .w(px(420.0))
                            .p_4()
                            .rounded_lg()
                            .bg(rgb(theme::SOLID_PANEL))
                            .border_1()
                            .border_color(rgba(theme::BORDER_DEFAULT))
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(div().text_sm().text_color(rgb(theme::TEXT_PRIMARY)).child(desc))
                            .child(
                                Button::new("dismiss-folder-confirm")
                                    .small()
                                    .secondary()
                                    .label("Cancel")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_overlay(cx);
                                    })),
                            ),
                    );
            }
            _ => {}
        }

        match self.library.view_mode {
            ViewMode::Single => div()
                .flex_1()
                .flex()
                .flex_col()
                .bg(rgb(theme::SOLID_CANVAS))
                .child(
                    div()
                        .flex_1()
                        .child(ZoomPanViewer::new("shell-zoom-pan", self.zoom_state.clone())),
                )
                .child(
                    div()
                        .flex()
                        .justify_center()
                        .py_2()
                        .child(render_zoom_toolbar(&self.zoom_state, None, cx)),
                ),
            ViewMode::Batch | ViewMode::Triage => div()
                .flex_1()
                .bg(rgb(theme::SOLID_CANVAS))
                .child(masonry::MasonryGrid::new(
                    "shell-masonry",
                    Rc::clone(&self.masonry_state),
                )),
            ViewMode::Compare => {
                let (slot_count, show_diff) = {
                    let s = self.compare_state.read(cx);
                    (s.slot_count, s.show_diff)
                };
                let mut panes = div().flex_1().flex().gap_1().p_1();
                for i in 0..slot_count {
                    panes = panes.child(
                        div()
                            .flex_1()
                            .h_full()
                            .child(ComparePaneElement::new(
                                ("shell-cmp", i),
                                i,
                                self.compare_state.clone(),
                            )),
                    );
                }
                let mut stage = div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .bg(rgb(theme::SOLID_CANVAS))
                    .child(render_compare_controls_bar(&self.compare_state, cx))
                    .child(panes);
                if show_diff {
                    stage = stage.child(render_compare_diff_panel(&self.compare_state, cx));
                }
                stage
            }
        }
    }
}

impl Render for ComfyShellApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let show_sidebar =
            self.sidebar_open && matches!(self.library.view_mode, ViewMode::Single | ViewMode::Batch);
        let show_inspector = self.library.show_inspector();
        let last_toast = self.toasts.items().back().map(|t| t.message.clone());

        let mut body = div().flex_1().flex().min_h(px(0.0));
        if show_sidebar {
            body = body.child(
                div()
                    .w(px(self.session.single_sidebar_width))
                    .h_full()
                    .p_3()
                    .bg(rgb(theme::SOLID_PANEL))
                    .border_r_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(Input::new(&self.search_input).small())
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child("Folder & Filter Sidebar (M2.1b wiring target)"),
                    ),
            );
        }

        body = body.child(self.render_stage(cx));

        if show_inspector {
            body = body.child(
                div()
                    .w(px(320.0))
                    .h_full()
                    .p_3()
                    .bg(rgb(theme::SOLID_PANEL))
                    .border_l_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_bold()
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child("Inspector"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child("Metadata, Similarity Search & Danbooru (auto-hidden in Triage/Compare)"),
                    ),
            );
        }

        let mut root = div()
            .id("comfy-shell-root")
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(theme::SOLID_BASE))
            .text_color(rgb(theme::TEXT_PRIMARY))
            .key_context("ViewerWorkspace")
            .track_focus(&self.focus_handle)
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                this.handle_external_paths(paths.paths().to_vec(), cx);
            }))
            .child(self.render_header(cx))
            .child(body);

        if self.debug_panel_open {
            root = root.child(
                div()
                    .px_3()
                    .py_2()
                    .bg(rgb(theme::SOLID_NESTED))
                    .border_t_1()
                    .border_color(rgba(theme::BORDER_DEFAULT))
                    .text_xs()
                    .text_color(rgb(theme::TEXT_SECONDARY))
                    .child(format!(
                        "DebugPanel (Ctrl+Alt+D): HWND={:?} ime_hook={} wm_drop_fallback={} ime_active={} drops={}",
                        self.hwnd,
                        self.ime_hook_installed,
                        self.wm_drop_fallback_installed,
                        self.ime_active_flag.load(Ordering::Acquire),
                        self.last_dropped_paths.len()
                    )),
            );
        }

        if let Some(msg) = last_toast {
            root = root.child(
                div()
                    .px_3()
                    .py_1()
                    .bg(rgb(theme::TINT_INFO))
                    .border_t_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .text_xs()
                    .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                    .child(msg),
            );
        }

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

    if custom_ime_composing
        && matches!(event.keystroke.key.as_str(), "enter" | "return" | "escape")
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

    if app_state::intercept_component_input_ime_keystroke(
        event,
        custom_ime_composing,
        window,
        cx,
    ) {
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
        (
            s.shortcuts.clone(),
            !s.library.images.is_empty(),
            false,
            s.folder_menu_open,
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
        let _ = ent.update(cx, |this, cx| this.dispatch_command(cmd, window, cx));
        cx.stop_propagation();
    }
}

fn run_comfy_shell() {
    gpui_kit::application().run(move |cx: &mut App| {
        gpui_kit::init(cx);
        theme::init_theme(cx);
        ime::bind_ime_text_input_keys(cx);
        selectable_text::ensure_key_bindings(cx);
        app_state::bind_viewer_fixed_keys(cx);

        let tokio_rt = match tokio_bridge::AppTokioRuntime::new() {
            Ok(rt) => Some(rt),
            Err(err) => {
                log::error!("AppTokioRuntime failed to start: {err}");
                None
            }
        };
        let tokio_rt = Arc::new(Mutex::new(tokio_rt));

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1360.), px(860.)),
                cx,
            ))),
            ..Default::default()
        };

        let rt_for_close = Arc::clone(&tokio_rt);
        let main_window_handle: Arc<Mutex<Option<AnyWindowHandle>>> = Arc::new(Mutex::new(None));
        let main_window_for_close = Arc::clone(&main_window_handle);

        cx.on_window_closed(move |cx, window_id| {
            let is_main = main_window_for_close
                .lock()
                .ok()
                .and_then(|g| *g)
                .is_some_and(|h| h.window_id() == window_id);
            if is_main {
                if let Ok(mut guard) = rt_for_close.lock() {
                    if let Some(mut rt) = guard.take() {
                        rt.shutdown(Duration::from_secs(2));
                    }
                }
                cx.quit();
            }
        })
        .detach();

        let (window_handle, app_entity) = gpui_kit::open_window(options, cx, move |window, cx| {
            let hwnd = win32_shell::extract_win32_hwnd(window)
                .ok()
                .or_else(|| ime::extract_hwnd(window));
            let ime_active_flag = Arc::new(AtomicBool::new(false));
            let ime_hook_installed = hwnd
                .is_some_and(|h| ime::install_ime_subclass_hook(h, ime_active_flag.clone()).is_ok());

            let (drop_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(32);
            let wm_drop_fallback_installed = hwnd.is_some_and(|h| {
                let diag = win32_shell::inspect_ole_drop_target(h);
                if diag.ole_drop_target_registered {
                    false
                } else if let Ok(res) = win32_shell::install_wm_dropfiles_fallback(h, drop_tx, false)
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
            cx.intercept_keystrokes(move |event: &KeystrokeEvent, window: &mut Window, cx: &mut App| {
                let Some(ent) = weak_ent.upgrade() else {
                    return;
                };
                handle_comfy_keystroke(&ent, event, window, cx);
            })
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
                    .wait_timeout_while(guard, Duration::from_secs(VERIFY_TIMEOUT_SECS), |done| !*done)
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

    gpui_kit::application().run(move |cx: &mut App| {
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
        let main_window_handle: Arc<Mutex<Option<AnyWindowHandle>>> = Arc::new(Mutex::new(None));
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

        let (window_handle, app_entity) = gpui_kit::open_window(options, cx, move |window, cx| {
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
    let args = parse_cli_args();
    if args.verify_mode || args.poc_tabs {
        run_poc_mode(args.verify_mode, args.json_out);
    } else {
        run_comfy_shell();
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

        let (_drop_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(8);
        let ime_flag = Arc::new(AtomicBool::new(false));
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
            assert_eq!(s.escape_stack.top().map(|e| e.id.as_str()), Some("folder-menu"));

            s.set_folder_menu_open(false, cx);
            assert_eq!(s.escape_stack.top().map(|e| e.id.as_str()), Some("prompt-studio"));

            s.close_overlay(cx);
            assert_eq!(s.escape_stack.top().map(|e| e.id.as_str()), Some("debug-panel"));

            s.set_debug_panel_open(false, cx);
            assert!(s.escape_stack.is_empty());

            // Open Prompt Studio overlay for IME escape leak check
            s.open_overlay(ActiveOverlay::PromptStudio(PromptStudioTab::Workshop), cx);
        });
        vcx.run_until_parked();

        // 2. Focus search_input with active marked_text_range -> Escape must NOT close Prompt Studio
        let search_input = shell_ent.read_with(&vcx, |s, _| s.search_input.clone());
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

        // After composition was unmarked, Escape closes the overlay
        vcx.simulate_keystrokes("escape");
        shell_ent.read_with(&vcx, |s, _| {
            assert_eq!(s.active_overlay, ActiveOverlay::None);
            assert!(s.escape_stack.is_empty());
        });

        // 3. Focused CompareDiffPanel SelectableTextState sets custom_text_input_focused = true
        // so single-key shortcuts ('b' -> ToggleBatchView) do NOT fire while selecting diff text.
        shell_ent.update(&mut vcx, |s, cx| {
            s.set_view_mode(ViewMode::Compare, cx);
        });
        vcx.run_until_parked();

        let diff_a = shell_ent.read_with(&vcx, |s, cx| s.compare_state.read(cx).diff_text_a.clone());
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
    }
}
