use std::cell::RefCell;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use comfyview_gpui::{
    ime, masonry, selectable_text, tokio_bridge, win32_shell, PocItemStatus, PocVerifyReport,
};
use gpui_kit::{
    div, point, px, rgb, size, AnyWindowHandle, App, AppContext, AsyncApp, AsyncWindowContext,
    Bounds, ClickEvent, Context, ElementId, Entity, FocusHandle, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, Stateful, StatefulInteractiveElement, Styled,
    Subscription, Task, Window, WindowBounds, WindowOptions,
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

pub(crate) fn run_poc_mode(verify_mode: bool, json_out: Option<PathBuf>) {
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
