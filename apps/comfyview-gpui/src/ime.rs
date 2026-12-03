//! PoC Item 1: Windows Korean (CJK) IME (`EntityInputHandler`, composition guard, Win32 subclass hook).
//!
//! Addresses `gpui-pre-windows 0.3.14` gaps identified during exploration:
//! 1. `gpui-pre-windows` does not suppress `WM_KEYDOWN` (`VK_RETURN` / `VK_ESCAPE`) while
//!    `marked_text_range().is_some()` nor handle `WM_IME_ENDCOMPOSITION`.
//! 2. `ImeTextInputState` provides full UTF-8 <-> UTF-16 offset conversion, `WindowTextSystem::shape_line`-backed
//!    `bounds_for_range` for candidate window tracking, `accepts_text_input` focus gating, and an explicit
//!    `Enter` / `Escape` composition defense.
//! 3. On Windows, `install_ime_subclass_hook` installs a `SetWindowSubclass` procedure handling
//!    `WM_IME_STARTCOMPOSITION`, `WM_IME_COMPOSITION` (`GCS_COMPSTR` / `GCS_RESULTSTR`),
//!    `WM_IME_ENDCOMPOSITION`, and `WM_KEYDOWN` (`VK_RETURN` / `VK_ESCAPE`) defense.

use std::ops::Range;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use gpui_kit::{
    actions, div, fill, hsla, point, prelude::*, px, relative, rgb, rgba, size, AnyElement, App,
    Bounds, Context, Element, ElementId, ElementInputHandler, Entity, EntityInputHandler,
    FocusHandle, Focusable, GlobalElementId, InspectorElementId, KeyBinding, KeyDownEvent,
    KeystrokeEvent, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad,
    Pixels, Point, Render, ShapedLine, SharedString, Style, Subscription, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, Window,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use unicode_segmentation::UnicodeSegmentation;

use crate::PocItemStatus;

actions!(
    ime_text_input,
    [
        Submit, Cancel, Backspace, Delete, MoveLeft, MoveRight, Home, End, SelectAll, Copy, Cut,
        Paste,
    ]
);

/// Preserved stub entry point for `main.rs --poc-verify` compatibility before integration.
pub fn verify_stub() -> PocItemStatus {
    PocItemStatus::fail(
        1,
        "windows_korean_ime",
        "stub pending main.rs live window integration (use ime::run_live_ime_check)",
        serde_json::json!({}),
    )
}

/// Registers default key bindings for the `"ImeTextInput"` key context.
pub fn bind_ime_text_input_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("enter", Submit, Some("ImeTextInput")),
        KeyBinding::new("escape", Cancel, Some("ImeTextInput")),
        KeyBinding::new("backspace", Backspace, Some("ImeTextInput")),
        KeyBinding::new("delete", Delete, Some("ImeTextInput")),
        KeyBinding::new("left", MoveLeft, Some("ImeTextInput")),
        KeyBinding::new("right", MoveRight, Some("ImeTextInput")),
        KeyBinding::new("home", Home, Some("ImeTextInput")),
        KeyBinding::new("end", End, Some("ImeTextInput")),
        KeyBinding::new("ctrl-a", SelectAll, Some("ImeTextInput")),
        KeyBinding::new("ctrl-c", Copy, Some("ImeTextInput")),
        KeyBinding::new("ctrl-x", Cut, Some("ImeTextInput")),
        KeyBinding::new("ctrl-v", Paste, Some("ImeTextInput")),
    ]);
}

/// Converts a UTF-8 byte offset within `text` into a UTF-16 code unit offset.
pub fn str_offset_to_utf16(text: &str, byte_offset: usize) -> usize {
    let clamped = byte_offset.min(text.len());
    let mut utf16_offset = 0;
    let mut utf8_count = 0;

    for ch in text.chars() {
        if utf8_count >= clamped {
            break;
        }
        utf8_count += ch.len_utf8();
        utf16_offset += ch.len_utf16();
    }

    utf16_offset
}

/// Converts a UTF-16 code unit offset within `text` into a valid UTF-8 byte boundary.
pub fn str_offset_from_utf16(text: &str, utf16_offset: usize) -> usize {
    let mut utf8_offset = 0;
    let mut utf16_count = 0;

    for ch in text.chars() {
        if utf16_count >= utf16_offset {
            break;
        }
        if utf16_count + ch.len_utf16() > utf16_offset {
            break;
        }
        utf16_count += ch.len_utf16();
        utf8_offset += ch.len_utf8();
    }

    utf8_offset
}

/// Extracts the native Win32 `HWND` value (`isize`) from a live GPUI `Window`, if available.
pub fn extract_hwnd(window: &Window) -> Option<isize> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    }
}

/// Snapshot of Win32 IME subclass hook counters for diagnostics and verification.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImeHookSnapshot {
    pub active: bool,
    pub start_count: usize,
    pub composition_count: usize,
    pub result_commit_count: usize,
    pub end_count: usize,
    pub suppressed_return_count: usize,
    pub suppressed_escape_count: usize,
    pub last_comp_utf16_len: usize,
    pub last_result_utf16_len: usize,
}

#[cfg(target_os = "windows")]
mod win32_ime {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Mutex, OnceLock};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::Ime::{
        ImmAssociateContextEx, ImmGetCompositionStringW, ImmGetContext, ImmNotifyIME,
        ImmReleaseContext, CPS_CANCEL, CPS_COMPLETE, GCS_COMPSTR, GCS_RESULTSTR, HIMC,
        IACE_DEFAULT, NI_COMPOSITIONSTR,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowThreadProcessId, IsWindow, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION,
        WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_NCDESTROY,
    };

    const IME_SUBCLASS_ID: usize = 0x4356_494D; // "CVIM"
    static NEXT_HOOK_ID: AtomicUsize = AtomicUsize::new(1);

    struct ImeHookState {
        hook_id: usize,
        active: Arc<AtomicBool>,
        start_count: AtomicUsize,
        composition_count: AtomicUsize,
        result_commit_count: AtomicUsize,
        end_count: AtomicUsize,
        suppressed_return_count: AtomicUsize,
        suppressed_escape_count: AtomicUsize,
        last_comp_utf16_len: AtomicUsize,
        last_result_utf16_len: AtomicUsize,
    }

    impl ImeHookState {
        fn new(hook_id: usize, active: Arc<AtomicBool>) -> Self {
            Self {
                hook_id,
                active,
                start_count: AtomicUsize::new(0),
                composition_count: AtomicUsize::new(0),
                result_commit_count: AtomicUsize::new(0),
                end_count: AtomicUsize::new(0),
                suppressed_return_count: AtomicUsize::new(0),
                suppressed_escape_count: AtomicUsize::new(0),
                last_comp_utf16_len: AtomicUsize::new(0),
                last_result_utf16_len: AtomicUsize::new(0),
            }
        }

        fn snapshot(&self) -> ImeHookSnapshot {
            ImeHookSnapshot {
                active: self.active.load(Ordering::Acquire),
                start_count: self.start_count.load(Ordering::Relaxed),
                composition_count: self.composition_count.load(Ordering::Relaxed),
                result_commit_count: self.result_commit_count.load(Ordering::Relaxed),
                end_count: self.end_count.load(Ordering::Relaxed),
                suppressed_return_count: self.suppressed_return_count.load(Ordering::Relaxed),
                suppressed_escape_count: self.suppressed_escape_count.load(Ordering::Relaxed),
                last_comp_utf16_len: self.last_comp_utf16_len.load(Ordering::Relaxed),
                last_result_utf16_len: self.last_result_utf16_len.load(Ordering::Relaxed),
            }
        }
    }

    fn hook_registry() -> &'static Mutex<HashMap<isize, Arc<ImeHookState>>> {
        static REGISTRY: OnceLock<Mutex<HashMap<isize, Arc<ImeHookState>>>> = OnceLock::new();
        REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
    }

    /// Acquires a strong `Arc<ImeHookState>` handle for `hwnd` matching `hook_id`.
    /// Never dereferences raw pointers from `dwrefdata`, preventing cross-thread UAF even
    /// if `remove_ime_subclass_hook` runs concurrently.
    fn lookup_hook_state(hwnd: isize, hook_id: usize) -> Option<Arc<ImeHookState>> {
        if hook_id == 0 {
            return None;
        }
        let map = hook_registry().lock().ok()?;
        map.get(&hwnd)
            .filter(|state| state.hook_id == hook_id)
            .cloned()
    }

    /// Queries the live Win32 IMM32 context on `hwnd` for an active composition string.
    pub fn is_win32_imm_composing(hwnd: isize) -> bool {
        if hwnd == 0 {
            return false;
        }
        let hwnd = HWND(hwnd as *mut core::ffi::c_void);
        unsafe {
            let himc = ImmGetContext(hwnd);
            if himc.is_invalid() {
                return false;
            }
            let comp_bytes = ImmGetCompositionStringW(himc, GCS_COMPSTR, None, 0);
            let _ = ImmReleaseContext(hwnd, himc);
            comp_bytes > 0
        }
    }

    /// Checks whether `ImmGetContext(hwnd)` returns a valid `HIMC` (associating the default
    /// IME context if `gpui-pre-windows` temporarily disassociated it when no input was focused).
    pub(super) fn verify_imm_context(hwnd: isize) -> (bool, bool) {
        if hwnd == 0 {
            return (false, false);
        }
        let hwnd_win = HWND(hwnd as *mut core::ffi::c_void);
        unsafe {
            let himc = ImmGetContext(hwnd_win);
            if !himc.is_invalid() {
                let _ = ImmReleaseContext(hwnd_win, himc);
                return (true, false);
            }
            let _ = ImmAssociateContextEx(hwnd_win, HIMC::default(), IACE_DEFAULT);
            let himc_after = ImmGetContext(hwnd_win);
            if !himc_after.is_invalid() {
                let _ = ImmReleaseContext(hwnd_win, himc_after);
                return (true, true);
            }
        }
        (false, false)
    }

    fn read_imm_utf16_len(
        himc: HIMC,
        flag: windows::Win32::UI::Input::Ime::IME_COMPOSITION_STRING,
    ) -> Option<usize> {
        let bytes_len = unsafe { ImmGetCompositionStringW(himc, flag, None, 0) };
        if bytes_len < 0 {
            return None;
        }
        let len_usize = bytes_len as usize;
        if len_usize == 0 {
            return Some(0);
        }
        let mut buf = vec![0u16; (len_usize / 2) + 1];
        let copied = unsafe {
            ImmGetCompositionStringW(himc, flag, Some(buf.as_mut_ptr().cast()), bytes_len as u32)
        };
        if copied < 0 {
            None
        } else {
            Some((copied as usize) / 2)
        }
    }

    unsafe extern "system" fn ime_subclass_proc(
        hwnd: HWND,
        umsg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        uidsubclass: usize,
        dwrefdata: usize,
    ) -> LRESULT {
        let hwnd_raw = hwnd.0 as isize;
        let Some(state) = lookup_hook_state(hwnd_raw, dwrefdata) else {
            return unsafe { DefSubclassProc(hwnd, umsg, wparam, lparam) };
        };

        match umsg {
            WM_IME_STARTCOMPOSITION => {
                state.active.store(true, Ordering::Release);
                state.start_count.fetch_add(1, Ordering::Relaxed);
            }
            WM_IME_COMPOSITION => {
                state.composition_count.fetch_add(1, Ordering::Relaxed);
                let flags = lparam.0 as u32;
                if flags == 0 {
                    state.active.store(false, Ordering::Release);
                    state.last_comp_utf16_len.store(0, Ordering::Relaxed);
                } else {
                    let himc = unsafe { ImmGetContext(hwnd) };
                    if !himc.is_invalid() {
                        if (flags & GCS_RESULTSTR.0) != 0 {
                            if let Some(res_len) = read_imm_utf16_len(himc, GCS_RESULTSTR) {
                                state
                                    .last_result_utf16_len
                                    .store(res_len, Ordering::Relaxed);
                                if res_len > 0 {
                                    state.result_commit_count.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        }
                        if (flags & GCS_COMPSTR.0) != 0 {
                            match read_imm_utf16_len(himc, GCS_COMPSTR) {
                                Some(comp_len) if comp_len > 0 => {
                                    state.last_comp_utf16_len.store(comp_len, Ordering::Relaxed);
                                    state.active.store(true, Ordering::Release);
                                }
                                Some(_) => {
                                    state.last_comp_utf16_len.store(0, Ordering::Relaxed);
                                    state.active.store(false, Ordering::Release);
                                }
                                None => {}
                            }
                        } else if (flags & GCS_RESULTSTR.0) != 0 {
                            state.last_comp_utf16_len.store(0, Ordering::Relaxed);
                            state.active.store(false, Ordering::Release);
                        }
                        let _ = unsafe { ImmReleaseContext(hwnd, himc) };
                    }
                }
            }
            WM_IME_ENDCOMPOSITION => {
                // `gpui-pre-windows 0.3.14` does not match `WM_IME_ENDCOMPOSITION`; clear active flag here.
                state.active.store(false, Ordering::Release);
                state.last_comp_utf16_len.store(0, Ordering::Relaxed);
                state.end_count.fetch_add(1, Ordering::Relaxed);
            }
            WM_KEYDOWN => {
                // Two-layer IME keydown defense:
                // 1) Win32 subclass (`ime_subclass_proc`) blocks raw `VK_RETURN` / `VK_ESCAPE`
                //    before GPUI dispatches them while `state.active` or IMM32 `GCS_COMPSTR` is
                //    active. If a live OS IMM32 `GCS_COMPSTR` is present, we also notify IMM32
                //    via `ImmNotifyIME(CPS_COMPLETE / CPS_CANCEL)` so the OS IME finalizes or
                //    cancels its composition and emits `WM_IME_ENDCOMPOSITION` cleanly (clearing
                //    `state.active`), rather than leaving composition stuck. Synthetic
                //    `WM_IME_STARTCOMPOSITION` transitions without an OS `GCS_COMPSTR` keep
                //    `state.active` true until `WM_IME_ENDCOMPOSITION` arrives.
                // 2) GPUI-side `install_ime_keystroke_interceptor` + `ImeTextInputState::handle_enter`
                //    / `handle_escape` guard `marked_range` & `ime_active_flag` after Win32 dispatch.
                let vkey = wparam.0 as u16;
                if vkey == VK_RETURN.0 || vkey == VK_ESCAPE.0 {
                    let himc_composing = is_win32_imm_composing(hwnd_raw);
                    let imm_active = state.active.load(Ordering::Acquire) || himc_composing;
                    if imm_active {
                        if himc_composing {
                            let himc = unsafe { ImmGetContext(hwnd) };
                            if !himc.is_invalid() {
                                let action = if vkey == VK_RETURN.0 {
                                    CPS_COMPLETE
                                } else {
                                    CPS_CANCEL
                                };
                                let _ = unsafe { ImmNotifyIME(himc, NI_COMPOSITIONSTR, action, 0) };
                                let _ = unsafe { ImmReleaseContext(hwnd, himc) };
                            }
                        }
                        if vkey == VK_RETURN.0 {
                            state
                                .suppressed_return_count
                                .fetch_add(1, Ordering::Relaxed);
                        } else {
                            state
                                .suppressed_escape_count
                                .fetch_add(1, Ordering::Relaxed);
                        }
                        return LRESULT(0);
                    }
                }
            }
            WM_NCDESTROY => {
                state.active.store(false, Ordering::Release);
                let _ = unsafe { RemoveWindowSubclass(hwnd, Some(ime_subclass_proc), uidsubclass) };
                let res = unsafe { DefSubclassProc(hwnd, umsg, wparam, lparam) };
                if let Ok(mut map) = hook_registry().lock() {
                    if map.get(&hwnd_raw).is_some_and(|s| s.hook_id == dwrefdata) {
                        map.remove(&hwnd_raw);
                    }
                }
                return res;
            }
            _ => {}
        }

        unsafe { DefSubclassProc(hwnd, umsg, wparam, lparam) }
    }

    /// Installs the Win32 `SetWindowSubclass` IME hook on `hwnd`.
    ///
    /// Must be called on the thread that owns `hwnd` (`GetWindowThreadProcessId == GetCurrentThreadId`).
    pub fn install_ime_subclass_hook(
        hwnd: isize,
        active_flag: Arc<AtomicBool>,
    ) -> anyhow::Result<()> {
        if hwnd == 0 {
            anyhow::bail!("cannot install IME subclass hook on null HWND");
        }
        let hwnd_win = HWND(hwnd as *mut core::ffi::c_void);
        if !unsafe { IsWindow(Some(hwnd_win)).as_bool() } {
            anyhow::bail!("cannot install IME subclass hook on invalid HWND {hwnd:#x}");
        }
        let owner_tid = unsafe { GetWindowThreadProcessId(hwnd_win, None) };
        let current_tid = unsafe { GetCurrentThreadId() };
        if owner_tid == 0 || owner_tid != current_tid {
            anyhow::bail!(
                "install_ime_subclass_hook requires HWND {hwnd:#x} owning UI thread ({owner_tid}), called from thread {current_tid}"
            );
        }

        let _ = remove_ime_subclass_hook(hwnd);

        let hook_id = NEXT_HOOK_ID.fetch_add(1, Ordering::Relaxed);
        let state = Arc::new(ImeHookState::new(hook_id, active_flag));
        {
            let mut map = hook_registry()
                .lock()
                .map_err(|_| anyhow::anyhow!("IME hook registry mutex poisoned"))?;
            map.insert(hwnd, state);
        }

        let ok = unsafe {
            SetWindowSubclass(hwnd_win, Some(ime_subclass_proc), IME_SUBCLASS_ID, hook_id)
        };
        if !ok.as_bool() {
            if let Ok(mut map) = hook_registry().lock() {
                if map.get(&hwnd).is_some_and(|s| s.hook_id == hook_id) {
                    map.remove(&hwnd);
                }
            }
            anyhow::bail!("SetWindowSubclass failed for HWND {hwnd:#x}");
        }
        Ok(())
    }

    /// Removes the Win32 `SetWindowSubclass` IME hook from `hwnd`, returning `true` if one was installed.
    ///
    /// Single-thread contract: `SetWindowSubclass` / `RemoveWindowSubclass` must run on `hwnd`'s
    /// owning UI thread while the window is alive. Cross-thread calls while the window is still
    /// valid return `false` without mutating `comctl32` subclass state.
    pub fn remove_ime_subclass_hook(hwnd: isize) -> bool {
        if hwnd == 0 {
            return false;
        }
        let hwnd_win = HWND(hwnd as *mut core::ffi::c_void);
        let is_valid = unsafe { IsWindow(Some(hwnd_win)).as_bool() };
        let removed_win32 = if is_valid {
            let owner_tid = unsafe { GetWindowThreadProcessId(hwnd_win, None) };
            let current_tid = unsafe { GetCurrentThreadId() };
            if owner_tid != 0 && owner_tid != current_tid {
                return false;
            }
            unsafe { RemoveWindowSubclass(hwnd_win, Some(ime_subclass_proc), IME_SUBCLASS_ID) }
                .as_bool()
        } else {
            false
        };
        let removed_map = hook_registry()
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&hwnd))
            .is_some();
        removed_win32 || removed_map
    }

    /// Returns a snapshot of the Win32 IME subclass hook counters for `hwnd`, if installed.
    pub fn ime_hook_metrics(hwnd: isize) -> Option<ImeHookSnapshot> {
        let map = hook_registry().lock().ok()?;
        map.get(&hwnd).map(|state| state.snapshot())
    }
}

#[cfg(not(target_os = "windows"))]
mod win32_ime {
    use super::*;

    pub fn is_win32_imm_composing(_hwnd: isize) -> bool {
        false
    }

    pub fn install_ime_subclass_hook(
        _hwnd: isize,
        _active_flag: Arc<AtomicBool>,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    pub fn remove_ime_subclass_hook(_hwnd: isize) -> bool {
        false
    }

    pub fn ime_hook_metrics(_hwnd: isize) -> Option<ImeHookSnapshot> {
        None
    }
}

pub use win32_ime::{
    ime_hook_metrics, install_ime_subclass_hook, is_win32_imm_composing, remove_ime_subclass_hook,
};

/// State entity for [`ImeTextInput`], implementing `gpui_kit::EntityInputHandler`,
/// `Focusable`, `Render`, and IME composition defense for `Enter` / `Escape`.
pub struct ImeTextInputState {
    pub focus_handle: FocusHandle,
    pub content: SharedString,
    pub placeholder: SharedString,
    pub selected_range: Range<usize>,
    pub selection_reversed: bool,
    pub marked_range: Option<Range<usize>>,
    pub last_layout: Option<ShapedLine>,
    pub last_bounds: Option<Bounds<Pixels>>,
    pub is_selecting: bool,
    pub hwnd: Option<isize>,
    pub ime_active_flag: Arc<AtomicBool>,
    pub submit_count: usize,
    pub escape_cancel_count: usize,
    pub composition_commit_count: usize,
    pub composition_cancel_count: usize,
    pub last_submitted_text: Option<String>,
    suppress_next_escape_keydown: bool,
}

impl ImeTextInputState {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content: SharedString::default(),
            placeholder: SharedString::new_static("Type Korean / CJK or ASCII..."),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            is_selecting: false,
            hwnd: None,
            ime_active_flag: Arc::new(AtomicBool::new(false)),
            submit_count: 0,
            escape_cancel_count: 0,
            composition_commit_count: 0,
            composition_cancel_count: 0,
            last_submitted_text: None,
            suppress_next_escape_keydown: false,
        }
    }

    pub fn set_placeholder(
        &mut self,
        placeholder: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.placeholder = placeholder.into();
        cx.notify();
    }

    pub fn set_hwnd(&mut self, hwnd: Option<isize>) {
        self.hwnd = hwnd;
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    /// Returns `true` while either GPUI marked text or the Win32 IME active flag is active.
    pub fn is_composing(&self) -> bool {
        self.marked_range.is_some() || self.ime_active_flag.load(Ordering::Acquire)
    }

    /// Returns `true` when action shortcuts (`Enter`, `Escape`, global hotkeys) must be suppressed
    /// because an IME composition session is active in GPUI or Win32 IMM32.
    pub fn should_suppress_action_for_ime(&self, hwnd: Option<isize>) -> bool {
        if self.marked_range.is_some() || self.ime_active_flag.load(Ordering::Acquire) {
            return true;
        }
        let target_hwnd = hwnd.or(self.hwnd);
        target_hwnd.is_some_and(is_win32_imm_composing)
    }

    pub fn offset_to_utf16(&self, offset: usize) -> usize {
        str_offset_to_utf16(&self.content, offset)
    }

    pub fn offset_from_utf16(&self, offset_utf16: usize) -> usize {
        str_offset_from_utf16(&self.content, offset_utf16)
    }

    pub fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    pub fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn normalize_utf8_range(&self, range: Range<usize>) -> Range<usize> {
        let len = self.content.len();
        let start = range.start.min(range.end).min(len);
        let end = range.start.max(range.end).min(len);
        start..end
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }

    fn move_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        let clamped = offset.min(self.content.len());
        self.selected_range = clamped..clamped;
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        let clamped = offset.min(self.content.len());
        if self.selection_reversed {
            self.selected_range.start = clamped;
        } else {
            self.selected_range.end = clamped;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }
        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return 0;
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.content.len();
        }
        line.closest_index_for_x(position.x - bounds.left())
    }

    fn shape_current_line(&self, window: &Window) -> ShapedLine {
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let display_text: SharedString = if self.content.contains('\n') {
            self.content.replace('\n', " ").into()
        } else {
            self.content.clone()
        };
        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: style.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if run.len > 0 { vec![run] } else { Vec::new() };
        window
            .text_system()
            .shape_line(display_text, font_size, &runs, None)
    }

    /// Handles `Enter` with IME defense:
    /// - While composing (`should_suppress_action_for_ime`), commits/unmarks composition
    ///   without incrementing `submit_count`, returning `true` (suppressed).
    /// - When idle, records submission (`submit_count += 1`), returning `false`.
    pub fn handle_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.should_suppress_action_for_ime(self.hwnd) {
            if let Some(marked) = self.marked_range.take() {
                let end = marked.end.min(self.content.len());
                self.selected_range = end..end;
                self.selection_reversed = false;
            }
            self.ime_active_flag.store(false, Ordering::Release);
            self.composition_commit_count += 1;
            window.notify_text_input_changed(&self.focus_handle);
            cx.notify();
            true
        } else {
            self.submit_count += 1;
            self.last_submitted_text = Some(self.content.to_string());
            cx.notify();
            false
        }
    }

    /// Handles `Escape` with IME defense:
    /// - While composing (`should_suppress_action_for_ime`), unmarks/cancels composition
    ///   cleanly without incrementing `escape_cancel_count`, returning `true` (suppressed; caller
    ///   must stop event propagation so parent modals stay open).
    /// - When idle, increments `escape_cancel_count += 1` and returns `false` (allow propagation).
    pub fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.should_suppress_action_for_ime(self.hwnd) {
            self.marked_range = None;
            self.ime_active_flag.store(false, Ordering::Release);
            self.composition_cancel_count += 1;
            window.notify_text_input_changed(&self.focus_handle);
            cx.notify();
            true
        } else {
            self.escape_cancel_count += 1;
            cx.notify();
            false
        }
    }

    fn on_submit_action(&mut self, _: &Submit, window: &mut Window, cx: &mut Context<Self>) {
        let suppressed = self.handle_enter(window, cx);
        if suppressed {
            cx.stop_propagation();
        }
    }

    fn on_cancel_action(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        let suppressed = self.handle_escape(window, cx);
        if suppressed {
            cx.stop_propagation();
        } else {
            self.suppress_next_escape_keydown = true;
            let weak = cx.entity().downgrade();
            cx.defer(move |app| {
                let _ = weak.update(app, |this, _| {
                    this.suppress_next_escape_keydown = false;
                });
            });
            cx.propagate();
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "enter" | "return" => {
                if self.handle_enter(window, cx) {
                    cx.stop_propagation();
                }
            }
            "escape" => {
                if self.suppress_next_escape_keydown {
                    self.suppress_next_escape_keydown = false;
                    return;
                }
                if self.handle_escape(window, cx) {
                    cx.stop_propagation();
                }
            }
            _ => {}
        }
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let prev = self.previous_boundary(self.cursor_offset());
            if self.cursor_offset() == prev {
                return;
            }
            self.select_to(prev, window, cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let next = self.next_boundary(self.cursor_offset());
            if self.cursor_offset() == next {
                return;
            }
            self.select_to(next, window, cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn move_left(&mut self, _: &MoveLeft, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), window, cx);
        } else {
            self.move_to(self.selected_range.start, window, cx);
        }
    }

    fn move_right(&mut self, _: &MoveRight, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), window, cx);
        } else {
            self.move_to(self.selected_range.end, window, cx);
        }
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
        self.select_to(self.content.len(), window, cx);
    }

    fn copy(&mut self, _: &Copy, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            let text = self.content[self.selected_range.clone()].to_string();
            let _ = crate::selectable_text::write_clipboard_with_retry(&text, cx);
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            let text = self.content[self.selected_range.clone()].to_string();
            if !crate::selectable_text::write_clipboard_with_retry(&text, cx) {
                log::warn!("ImeTextInputState::cut clipboard write did not verify after retries");
            }
            self.replace_text_in_range(None, "", window, cx);
        }
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = crate::selectable_text::read_clipboard_text_with_retry(None, cx) {
            let single_line = text.replace("\r\n", " ").replace(['\r', '\n'], " ");
            self.replace_text_in_range(None, &single_line, window, cx);
        }
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_selecting = true;
        self.focus_handle.focus(window, cx);
        window.request_virtual_keyboard();
        let idx = self.index_for_mouse_position(event.position);
        if event.modifiers.shift {
            self.select_to(idx, window, cx);
        } else {
            self.move_to(idx, window, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_selecting {
            let idx = self.index_for_mouse_position(event.position);
            self.select_to(idx, window, cx);
        }
    }
}

impl Focusable for ImeTextInputState {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for ImeTextInputState {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let raw_range = self.range_from_utf16(&range_utf16);
        let start = raw_range.start.min(raw_range.end);
        let end = raw_range.start.max(raw_range.end);
        let range = start..end;
        adjusted_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.range_from_utf16(&range_utf16);
        let start = range.start.min(range.end);
        let end = range.start.max(range.end);
        self.selected_range = start..end;
        self.selection_reversed = range.start > range.end;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked_range.take().is_some() {
            self.ime_active_flag.store(false, Ordering::Release);
            window.notify_text_input_changed(&self.focus_handle);
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had_marked = self.marked_range.is_some();
        let raw_range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        let normalized = self.normalize_utf8_range(raw_range);
        let (start, end) = (normalized.start, normalized.end);

        let mut updated =
            String::with_capacity(self.content.len() - (end - start) + new_text.len());
        updated.push_str(&self.content[..start]);
        updated.push_str(new_text);
        updated.push_str(&self.content[end..]);
        self.content = updated.into();

        let caret = start + new_text.len();
        self.selected_range = caret..caret;
        self.selection_reversed = false;
        self.marked_range = None;
        self.ime_active_flag.store(false, Ordering::Release);
        if had_marked && !new_text.is_empty() {
            self.composition_commit_count += 1;
        }
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let raw_range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        let normalized = self.normalize_utf8_range(raw_range);
        let (start, end) = (normalized.start, normalized.end);

        let mut updated =
            String::with_capacity(self.content.len() - (end - start) + new_text.len());
        updated.push_str(&self.content[..start]);
        updated.push_str(new_text);
        updated.push_str(&self.content[end..]);
        self.content = updated.into();

        if new_text.is_empty() {
            self.marked_range = None;
            self.ime_active_flag.store(false, Ordering::Release);
        } else {
            self.marked_range = Some(start..start + new_text.len());
            self.ime_active_flag.store(true, Ordering::Release);
        }

        let insertion_start_utf16 = self.offset_to_utf16(start);
        let inserted_len_utf16 = new_text.encode_utf16().count();
        self.selected_range = new_selected_range_utf16
            .map(|sel| {
                let s = insertion_start_utf16 + sel.start.min(inserted_len_utf16);
                let e = insertion_start_utf16 + sel.end.min(inserted_len_utf16);
                self.range_from_utf16(&(s.min(e)..s.max(e)))
            })
            .unwrap_or_else(|| start + new_text.len()..start + new_text.len());
        self.selection_reversed = false;

        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let effective_bounds =
            if element_bounds.size.width > px(0.) && element_bounds.size.height > px(0.) {
                element_bounds
            } else {
                self.last_bounds.unwrap_or(Bounds::new(
                    element_bounds.origin,
                    size(px(240.0), window.line_height()),
                ))
            };

        let line = match self.last_layout.as_ref() {
            Some(cached) if cached.text == self.content => cached.clone(),
            _ => self.shape_current_line(window),
        };

        let range = self.normalize_utf8_range(self.range_from_utf16(&range_utf16));
        let x_start = line.x_for_index(range.start);
        let x_end = line.x_for_index(range.end);
        let span_width = (x_end - x_start).max(px(2.0));
        let line_height = effective_bounds.size.height.max(window.line_height());

        Some(Bounds::new(
            point(effective_bounds.left() + x_start, effective_bounds.top()),
            size(span_width, line_height),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range_utf16, element_bounds, window, cx)
            .into_iter()
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let bounds = self.last_bounds?;
        let line_point = bounds.localize(&point)?;
        let line = match self.last_layout.as_ref() {
            Some(cached) if cached.text == self.content => cached.clone(),
            _ => self.shape_current_line(window),
        };
        let utf8_index = line.closest_index_for_x(line_point.x);
        Some(self.offset_to_utf16(utf8_index))
    }

    fn accepts_text_input(&self, window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.focus_handle.is_focused(window)
    }
}

/// Custom GPUI [`Element`] that shapes text, draws IME underline / selection / cursor,
/// and registers `ElementInputHandler` during `Element::paint`.
pub struct ImeTextElement {
    pub state: Entity<ImeTextInputState>,
}

#[doc(hidden)]
pub struct ImeTextPrepaint {
    line: ShapedLine,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
}

impl Element for ImeTextElement {
    type RequestLayoutState = ();
    type PrepaintState = ImeTextPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, std::iter::empty(), cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.state.read(cx);
        let content = input.content.clone();
        let selected_range = input.selected_range.clone();
        let cursor_offset = input.cursor_offset();
        let style = window.text_style();

        let (display_text, text_color) = if content.is_empty() {
            (input.placeholder.clone(), hsla(0., 0., 0.65, 0.5))
        } else {
            (content.clone(), style.color)
        };

        let base_run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };

        let runs: Vec<TextRun> = if !content.is_empty() {
            if let Some(marked) = input.marked_range.as_ref() {
                let start = marked.start.min(display_text.len());
                let end = marked.end.min(display_text.len()).max(start);
                vec![
                    TextRun {
                        len: start,
                        ..base_run.clone()
                    },
                    TextRun {
                        len: end - start,
                        underline: Some(UnderlineStyle {
                            color: Some(base_run.color),
                            thickness: px(1.5),
                            wavy: false,
                        }),
                        ..base_run.clone()
                    },
                    TextRun {
                        len: display_text.len() - end,
                        ..base_run
                    },
                ]
                .into_iter()
                .filter(|r| r.len > 0)
                .collect()
            } else if base_run.len > 0 {
                vec![base_run]
            } else {
                Vec::new()
            }
        } else if base_run.len > 0 {
            vec![base_run]
        } else {
            Vec::new()
        };

        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(display_text, font_size, &runs, None);

        let cursor_x = if content.is_empty() {
            px(0.)
        } else {
            line.x_for_index(cursor_offset)
        };

        let (selection, cursor) = if selected_range.is_empty() {
            (
                None,
                Some(fill(
                    Bounds::new(
                        point(bounds.left() + cursor_x, bounds.top()),
                        size(px(2.0), bounds.size.height.max(window.line_height())),
                    ),
                    rgb(0x60a5fa),
                )),
            )
        } else {
            (
                Some(fill(
                    Bounds::from_corners(
                        point(
                            bounds.left() + line.x_for_index(selected_range.start),
                            bounds.top(),
                        ),
                        point(
                            bounds.left() + line.x_for_index(selected_range.end),
                            bounds.bottom(),
                        ),
                    ),
                    rgba(0x3b82f644),
                )),
                None,
            )
        };

        ImeTextPrepaint {
            line,
            cursor,
            selection,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.state.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.state.clone()),
            cx,
        );

        if let Some(selection) = prepaint.selection.take() {
            window.paint_quad(selection);
        }

        let line = std::mem::take(&mut prepaint.line);
        let _ = line.paint(
            bounds.origin,
            window.line_height(),
            TextAlign::Left,
            None,
            window,
            cx,
        );

        if focus_handle.is_focused(window) {
            if let Some(cursor) = prepaint.cursor.take() {
                window.paint_quad(cursor);
            }
        }

        let has_content = !self.state.read(cx).content.is_empty();
        self.state.update(cx, |input, _cx| {
            input.last_layout = if has_content { Some(line) } else { None };
            input.last_bounds = Some(bounds);
        });
    }
}

impl Render for ImeTextInputState {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_focused = self.focus_handle.is_focused(window);
        let is_composing = self.is_composing();

        div()
            .flex()
            .items_center()
            .w_full()
            .px_3()
            .py_2()
            .rounded_md()
            .border_1()
            .border_color(if is_composing {
                rgb(0xf59e0b)
            } else if is_focused {
                rgb(0x3b82f6)
            } else {
                rgb(0x3f3f46)
            })
            .bg(rgb(0x18181b))
            .text_color(rgb(0xf4f4f5))
            .key_context("ImeTextInput")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_submit_action))
            .on_action(cx.listener(Self::on_cancel_action))
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::move_left))
            .on_action(cx.listener(Self::move_right))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .child(ImeTextElement { state: cx.entity() })
    }
}

/// Reusable handle wrapping `Entity<ImeTextInputState>`.
#[derive(Clone)]
pub struct ImeTextInput {
    pub state: Entity<ImeTextInputState>,
}

impl ImeTextInput {
    pub fn new(cx: &mut App) -> Self {
        Self {
            state: cx.new(ImeTextInputState::new),
        }
    }

    pub fn with_placeholder(self, placeholder: impl Into<SharedString>, cx: &mut App) -> Self {
        let placeholder = placeholder.into();
        self.state
            .update(cx, |s, cx| s.set_placeholder(placeholder, cx));
        self
    }

    pub fn with_hwnd(self, hwnd: Option<isize>, cx: &mut App) -> Self {
        self.state.update(cx, |s, _| s.set_hwnd(hwnd));
        self
    }

    pub fn state(&self) -> &Entity<ImeTextInputState> {
        &self.state
    }

    pub fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.state.read(cx).focus_handle.clone()
    }
}

impl IntoElement for ImeTextInput {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        self.state.into_any_element()
    }
}

/// Installs an app-level `cx.intercept_keystrokes` guard that suppresses global keybindings
/// (`Enter`, `Escape`, or single-key shortcuts) whenever `state` is focused and actively composing.
pub fn install_ime_keystroke_interceptor(
    state: Entity<ImeTextInputState>,
    cx: &mut App,
) -> Subscription {
    cx.intercept_keystrokes(
        move |event: &KeystrokeEvent, window: &mut Window, cx: &mut App| {
            let (focused, composing) = {
                let s = state.read(cx);
                (
                    s.focus_handle.is_focused(window),
                    s.should_suppress_action_for_ime(s.hwnd),
                )
            };
            if !focused || !composing {
                return;
            }
            let key = event.keystroke.key.as_str();
            if key == "enter" || key == "return" {
                state.update(cx, |s, cx| {
                    let _ = s.handle_enter(window, cx);
                });
                cx.stop_propagation();
            } else if key == "escape" {
                state.update(cx, |s, cx| {
                    let _ = s.handle_escape(window, cx);
                });
                cx.stop_propagation();
            }
        },
    )
}

/// Exercises PoC Item 1 against a live GPUI `Window` and `App` (for `--poc-verify`).
///
/// 1. Extracts the real Win32 `HWND` via `HasWindowHandle` (`extract_hwnd`).
/// 2. Installs the `SetWindowSubclass` IME hook, verifies `ImmGetContext(hwnd)` works on the live
///    window, and dispatches `WM_IME_STARTCOMPOSITION` -> `WM_KEYDOWN(VK_RETURN)` ->
///    `WM_KEYDOWN(VK_ESCAPE)` -> `WM_IME_ENDCOMPOSITION` directly to the subclassed `HWND`.
/// 3. Exercises `ImeTextInputState` Hangul composition `"ㅎ"` -> `"하"` -> `"한"`,
///    `bounds_for_range` (`WindowTextSystem::shape_line`), and `Enter`/`Escape` composition defense.
pub fn run_live_ime_check(window: &mut Window, cx: &mut App) -> PocItemStatus {
    let hwnd_opt = extract_hwnd(window);
    #[cfg(target_os = "windows")]
    let (hook_installed, imm_valid, imm_reassociated, hook_snapshot) = match hwnd_opt {
        Some(raw_hwnd) if raw_hwnd != 0 => {
            use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
            use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};
            use windows::Win32::UI::WindowsAndMessaging::{
                SendMessageW, WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WM_KEYDOWN,
            };

            let active_flag = Arc::new(AtomicBool::new(false));
            if let Err(err) = install_ime_subclass_hook(raw_hwnd, active_flag.clone()) {
                return PocItemStatus::fail(
                    1,
                    "windows_korean_ime",
                    format!("failed to install Win32 IME subclass hook: {err}"),
                    serde_json::json!({ "hwnd": raw_hwnd }),
                );
            }

            let (imm_valid, imm_reassociated) = win32_ime::verify_imm_context(raw_hwnd);
            let hwnd_win = HWND(raw_hwnd as *mut core::ffi::c_void);

            unsafe {
                let _ = SendMessageW(hwnd_win, WM_IME_STARTCOMPOSITION, None, None);
            }
            let active_after_start = active_flag.load(Ordering::Acquire);

            unsafe {
                let _ = SendMessageW(
                    hwnd_win,
                    WM_KEYDOWN,
                    Some(WPARAM(VK_RETURN.0 as usize)),
                    Some(LPARAM(0)),
                );
                let _ = SendMessageW(
                    hwnd_win,
                    WM_KEYDOWN,
                    Some(WPARAM(VK_ESCAPE.0 as usize)),
                    Some(LPARAM(0)),
                );
            }

            unsafe {
                let _ = SendMessageW(hwnd_win, WM_IME_ENDCOMPOSITION, None, None);
            }
            let active_after_end = active_flag.load(Ordering::Acquire);
            let snapshot = ime_hook_metrics(raw_hwnd).unwrap_or_default();
            let _ = remove_ime_subclass_hook(raw_hwnd);

            if !imm_valid
                || !active_after_start
                || active_after_end
                || snapshot.start_count < 1
                || snapshot.suppressed_return_count < 1
                || snapshot.suppressed_escape_count < 1
                || snapshot.end_count < 1
            {
                return PocItemStatus::fail(
                    1,
                    "windows_korean_ime",
                    "Win32 IME hook or IMM32 context verification failed on live HWND",
                    serde_json::json!({
                        "hwnd": raw_hwnd,
                        "imm_valid": imm_valid,
                        "imm_reassociated": imm_reassociated,
                        "active_after_start": active_after_start,
                        "active_after_end": active_after_end,
                        "start_count": snapshot.start_count,
                        "suppressed_return_count": snapshot.suppressed_return_count,
                        "suppressed_escape_count": snapshot.suppressed_escape_count,
                        "end_count": snapshot.end_count,
                    }),
                );
            }
            (true, imm_valid, imm_reassociated, snapshot)
        }
        _ => {
            return PocItemStatus::fail(
                1,
                "windows_korean_ime",
                "live window did not expose a valid Win32 HWND",
                serde_json::json!({ "hwnd": hwnd_opt }),
            );
        }
    };

    #[cfg(not(target_os = "windows"))]
    let (hook_installed, imm_valid, imm_reassociated, hook_snapshot) =
        (false, false, false, ImeHookSnapshot::default());

    let input = ImeTextInput::new(cx).with_hwnd(hwnd_opt, cx);
    let elem_bounds = Bounds::new(point(px(24.0), px(48.0)), size(px(320.0), px(28.0)));

    let (
        bounds_width_px,
        bounds_height_px,
        enter_suppressed_while_composing,
        escape_suppressed_while_composing,
        submit_after_commit,
        escape_after_commit,
        final_text,
        composition_commit_count,
        composition_cancel_count,
    ) = input.state.update(cx, |state, cx| {
        state.focus_handle.focus(window, cx);

        state.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
        state.replace_and_mark_text_in_range(None, "하", None, window, cx);
        state.replace_and_mark_text_in_range(None, "한", None, window, cx);

        let marked_bounds = state
            .bounds_for_range(0..1, elem_bounds, window, cx)
            .unwrap_or_default();

        let suppressed_enter = state.handle_enter(window, cx);
        let submit_during_ime = state.submit_count;

        state.replace_and_mark_text_in_range(None, "글", None, window, cx);
        let suppressed_escape = state.handle_escape(window, cx);
        let escape_during_ime = state.escape_cancel_count;

        let post_commit_enter_suppressed = state.handle_enter(window, cx);
        let post_commit_escape_suppressed = state.handle_escape(window, cx);

        (
            marked_bounds.size.width.as_f32(),
            marked_bounds.size.height.as_f32(),
            suppressed_enter && submit_during_ime == 0,
            suppressed_escape && escape_during_ime == 0,
            !post_commit_enter_suppressed && state.submit_count == 1,
            !post_commit_escape_suppressed && state.escape_cancel_count == 1,
            state.content.to_string(),
            state.composition_commit_count,
            state.composition_cancel_count,
        )
    });

    let gpui_ok = bounds_width_px > 0.0
        && bounds_height_px > 0.0
        && enter_suppressed_while_composing
        && escape_suppressed_while_composing
        && submit_after_commit
        && escape_after_commit
        && final_text == "한글";

    let details = serde_json::json!({
        "hwnd": hwnd_opt,
        "hook_installed": hook_installed,
        "imm_context_valid": imm_valid,
        "imm_reassociated": imm_reassociated,
        "win32_start_count": hook_snapshot.start_count,
        "win32_end_count": hook_snapshot.end_count,
        "win32_suppressed_return_count": hook_snapshot.suppressed_return_count,
        "win32_suppressed_escape_count": hook_snapshot.suppressed_escape_count,
        "bounds_for_range_width_px": bounds_width_px,
        "bounds_for_range_height_px": bounds_height_px,
        "enter_suppressed_while_composing": enter_suppressed_while_composing,
        "escape_suppressed_while_composing": escape_suppressed_while_composing,
        "submit_after_commit": submit_after_commit,
        "escape_after_commit": escape_after_commit,
        "composition_commit_count": composition_commit_count,
        "composition_cancel_count": composition_cancel_count,
        "final_text": final_text,
    });

    if gpui_ok {
        PocItemStatus::pass(
            1,
            "windows_korean_ime",
            "Live HWND IMM32 context, SetWindowSubclass hook, Hangul composition, bounds_for_range, and Enter/Esc defense verified",
            details,
        )
    } else {
        PocItemStatus::fail(
            1,
            "windows_korean_ime",
            "ImeTextInputState verification failed during live IME check",
            details,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, VisualTestContext};

    struct ModalHarness {
        input: ImeTextInput,
        parent_escape_count: usize,
        parent_enter_count: usize,
    }

    impl Render for ModalHarness {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .p_4()
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, _cx| {
                    match event.keystroke.key.as_str() {
                        "escape" => this.parent_escape_count += 1,
                        "enter" | "return" => this.parent_enter_count += 1,
                        _ => {}
                    }
                }))
                .child(self.input.clone())
        }
    }

    #[test]
    fn utf8_utf16_conversion_handles_hangul_ascii_and_surrogates() {
        let sample = "a가나다b한글 조합😀z";
        assert_eq!(str_offset_to_utf16(sample, 0), 0);
        // 'a' (1B, 1 UTF-16)
        assert_eq!(str_offset_to_utf16(sample, 1), 1);
        // "a가나다" -> 1 + 3*3 = 10 bytes, 1 + 3*1 = 4 UTF-16 units
        assert_eq!(str_offset_to_utf16(sample, 10), 4);
        assert_eq!(str_offset_from_utf16(sample, 4), 10);

        // "한글 조합" ends right before '😀'
        let before_emoji = "a가나다b한글 조합";
        let before_emoji_bytes = before_emoji.len();
        let before_emoji_u16 = before_emoji.encode_utf16().count();
        assert_eq!(
            str_offset_to_utf16(sample, before_emoji_bytes),
            before_emoji_u16
        );
        assert_eq!(
            str_offset_from_utf16(sample, before_emoji_u16),
            before_emoji_bytes
        );

        // '😀' is 4 UTF-8 bytes and 2 UTF-16 code units (surrogate pair)
        let after_emoji_bytes = before_emoji_bytes + '😀'.len_utf8();
        assert_eq!(
            str_offset_to_utf16(sample, after_emoji_bytes),
            before_emoji_u16 + 2
        );
        assert_eq!(
            str_offset_from_utf16(sample, before_emoji_u16 + 2),
            after_emoji_bytes
        );
        // Mid-surrogate offset clamps safely to start of emoji instead of splitting UTF-8
        assert_eq!(
            str_offset_from_utf16(sample, before_emoji_u16 + 1),
            before_emoji_bytes
        );
        // End of string roundtrip
        assert_eq!(
            str_offset_from_utf16(sample, sample.encode_utf16().count() + 10),
            sample.len()
        );
    }

    #[gpui_kit::test]
    fn hangul_composition_and_bounds_for_range_work(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(bind_ime_text_input_keys);

        let window_handle = cx.open_window(size(px(640.), px(240.)), |_window, cx| {
            let input = ImeTextInput::new(cx);
            ModalHarness {
                input,
                parent_escape_count: 0,
                parent_enter_count: 0,
            }
        });

        let harness = window_handle.root(cx).expect("root harness");
        let input_entity = cx.read(|app| harness.read(app).input.state.clone());
        let mut vcx = VisualTestContext::from_window(window_handle.into(), cx);

        // Initial draw so layout & last_bounds exist
        vcx.draw(
            point(px(0.), px(0.)),
            size(px(400.), px(120.)),
            |_w, _cx| harness.clone().into_any_element(),
        );

        vcx.update(|window, cx| {
            input_entity.update(cx, |state, cx| {
                // Before focus, accepts_text_input must be false
                assert!(!state.accepts_text_input(window, cx));
                state.focus_handle.focus(window, cx);
                assert!(state.accepts_text_input(window, cx));

                // Hangul jamo -> syllable composition: "ㅎ" -> "하" -> "한"
                state.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
                assert_eq!(state.content.as_ref(), "ㅎ");
                assert_eq!(state.marked_text_range(window, cx), Some(0..1));
                assert!(state.is_composing());

                state.replace_and_mark_text_in_range(None, "하", None, window, cx);
                assert_eq!(state.content.as_ref(), "하");
                assert_eq!(state.marked_text_range(window, cx), Some(0..1));

                state.replace_and_mark_text_in_range(None, "한", None, window, cx);
                assert_eq!(state.content.as_ref(), "한");
                assert_eq!(state.marked_text_range(window, cx), Some(0..1));
                assert_eq!(
                    state
                        .selected_text_range(false, window, cx)
                        .map(|s| s.range),
                    Some(1..1)
                );

                // Verify text_for_range & UTF-16 range slicing with Hangul + ASCII
                state.replace_text_in_range(None, "한글 조합 abc", window, cx);
                assert_eq!(state.content.as_ref(), "한글 조합 abc");
                assert_eq!(state.marked_text_range(window, cx), None);
                assert_eq!(state.composition_commit_count, 1);

                let mut adjusted = None;
                let slice = state.text_for_range(0..5, &mut adjusted, window, cx);
                assert_eq!(slice.as_deref(), Some("한글 조합"));
                assert_eq!(adjusted, Some(0..5));
            });
        });

        // Draw updated text and check bounds_for_range returns non-zero Bounds<Pixels>
        vcx.draw(
            point(px(0.), px(0.)),
            size(px(400.), px(120.)),
            |_w, _cx| harness.clone().into_any_element(),
        );

        vcx.update(|window, cx| {
            input_entity.update(cx, |state, cx| {
                let elem_bounds = state.last_bounds.expect("last_bounds after draw");
                let b = state
                    .bounds_for_range(0..2, elem_bounds, window, cx)
                    .expect("bounds_for_range");
                assert!(b.size.width > px(0.), "expected non-zero width: {b:?}");
                assert!(b.size.height > px(0.), "expected non-zero height: {b:?}");

                let idx = state.character_index_for_point(
                    point(elem_bounds.left() + b.size.width, elem_bounds.center().y),
                    window,
                    cx,
                );
                assert!(idx.is_some());
            });
        });
    }

    #[gpui_kit::test]
    fn enter_and_escape_defend_active_composition_without_modal_leak(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(bind_ime_text_input_keys);

        let window_handle = cx.open_window(size(px(640.), px(240.)), |_window, cx| {
            let input = ImeTextInput::new(cx);
            ModalHarness {
                input,
                parent_escape_count: 0,
                parent_enter_count: 0,
            }
        });

        let harness = window_handle.root(cx).expect("root harness");
        let input_entity = cx.read(|app| harness.read(app).input.state.clone());
        let mut vcx = VisualTestContext::from_window(window_handle.into(), cx);

        vcx.draw(
            point(px(0.), px(0.)),
            size(px(400.), px(120.)),
            |_w, _cx| harness.clone().into_any_element(),
        );

        vcx.update(|window, cx| {
            input_entity.update(cx, |state, cx| {
                state.focus_handle.focus(window, cx);
                state.replace_and_mark_text_in_range(None, "한", None, window, cx);
                assert!(state.should_suppress_action_for_ime(None));
            });
        });

        // Re-draw so focus & key context ("ImeTextInput") are in the dispatch tree
        vcx.draw(
            point(px(0.), px(0.)),
            size(px(400.), px(120.)),
            |_w, _cx| harness.clone().into_any_element(),
        );

        // 1. Pressing Enter while composing must commit composition without submitting or leaking to parent
        vcx.simulate_keystrokes("enter");
        vcx.read(|app| {
            let s = input_entity.read(app);
            let h = harness.read(app);
            assert_eq!(
                s.submit_count, 0,
                "Enter during composition must NOT submit"
            );
            assert_eq!(s.composition_commit_count, 1);
            assert_eq!(s.marked_range, None);
            assert_eq!(s.content.as_ref(), "한");
            assert_eq!(h.parent_enter_count, 0);
        });

        // 2. Compose again ("글"), then press Escape: must cancel/unmark composition and NOT propagate to parent modal
        vcx.update(|window, cx| {
            input_entity.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "글", None, window, cx);
                assert!(state.marked_text_range(window, cx).is_some());
            });
        });
        vcx.simulate_keystrokes("escape");
        vcx.read(|app| {
            let s = input_entity.read(app);
            let h = harness.read(app);
            assert_eq!(
                s.escape_cancel_count, 0,
                "Escape during composition must NOT trigger normal escape"
            );
            assert_eq!(s.composition_cancel_count, 1);
            assert_eq!(s.marked_range, None);
            assert_eq!(
                h.parent_escape_count, 0,
                "Escape during composition must NOT bubble to parent modal"
            );
        });

        // 3. After composition has ended, normal Enter submits and normal Escape propagates to parent modal
        vcx.simulate_keystrokes("enter");
        vcx.read(|app| {
            let s = input_entity.read(app);
            assert_eq!(s.submit_count, 1);
            assert_eq!(s.last_submitted_text.as_deref(), Some("한글"));
        });

        vcx.simulate_keystrokes("escape");
        vcx.read(|app| {
            let s = input_entity.read(app);
            let h = harness.read(app);
            assert_eq!(s.escape_cancel_count, 1);
            assert_eq!(
                h.parent_escape_count, 1,
                "Escape after commit should propagate to parent modal"
            );
        });
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn win32_subclass_hook_transitions_and_defends_vk_return_escape() {
        use windows::core::w;
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SendMessageW, HWND_MESSAGE, WINDOW_EX_STYLE,
            WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WS_POPUP,
        };

        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("ComfyImeSubclassTest"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("CreateWindowExW message-only window");

        let raw_hwnd = hwnd.0 as isize;
        let active_flag = Arc::new(AtomicBool::new(false));
        install_ime_subclass_hook(raw_hwnd, active_flag.clone())
            .expect("install_ime_subclass_hook");

        assert!(!active_flag.load(Ordering::Acquire));

        // 1. WM_IME_STARTCOMPOSITION activates composition state
        unsafe {
            let _ = SendMessageW(hwnd, WM_IME_STARTCOMPOSITION, None, None);
        }
        assert!(active_flag.load(Ordering::Acquire));

        // 2. VK_RETURN & VK_ESCAPE while active are intercepted & counted
        unsafe {
            let _ = SendMessageW(
                hwnd,
                WM_KEYDOWN,
                Some(WPARAM(VK_RETURN.0 as usize)),
                Some(LPARAM(0)),
            );
            let _ = SendMessageW(
                hwnd,
                WM_KEYDOWN,
                Some(WPARAM(VK_ESCAPE.0 as usize)),
                Some(LPARAM(0)),
            );
        }

        let mid_snap = ime_hook_metrics(raw_hwnd).expect("hook metrics while active");
        assert!(mid_snap.active);
        assert_eq!(mid_snap.start_count, 1);
        assert_eq!(mid_snap.suppressed_return_count, 1);
        assert_eq!(mid_snap.suppressed_escape_count, 1);
        assert_eq!(mid_snap.end_count, 0);

        // 3. WM_IME_ENDCOMPOSITION clears active state cleanly
        unsafe {
            let _ = SendMessageW(hwnd, WM_IME_ENDCOMPOSITION, None, None);
        }
        assert!(!active_flag.load(Ordering::Acquire));

        let end_snap = ime_hook_metrics(raw_hwnd).expect("hook metrics after end");
        assert!(!end_snap.active);
        assert_eq!(end_snap.end_count, 1);

        // 4. VK_RETURN after WM_IME_ENDCOMPOSITION is NOT suppressed
        unsafe {
            let _ = SendMessageW(
                hwnd,
                WM_KEYDOWN,
                Some(WPARAM(VK_RETURN.0 as usize)),
                Some(LPARAM(0)),
            );
        }
        let after_snap = ime_hook_metrics(raw_hwnd).expect("hook metrics after post-end return");
        assert_eq!(after_snap.suppressed_return_count, 1);

        assert!(remove_ime_subclass_hook(raw_hwnd));
        assert!(ime_hook_metrics(raw_hwnd).is_none());

        unsafe {
            DestroyWindow(hwnd).expect("DestroyWindow");
        }
    }

    #[gpui_kit::test]
    #[allow(clippy::reversed_empty_ranges)]
    fn reversed_utf16_text_for_range_and_set_selected_text_range_never_panic(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.update(bind_ime_text_input_keys);

        let window_handle = cx.open_window(size(px(640.), px(240.)), |_window, cx| {
            let input = ImeTextInput::new(cx);
            ModalHarness {
                input,
                parent_escape_count: 0,
                parent_enter_count: 0,
            }
        });

        let harness = window_handle.root(cx).expect("root harness");
        let input_entity = cx.read(|app| harness.read(app).input.state.clone());
        let mut vcx = VisualTestContext::from_window(window_handle.into(), cx);

        vcx.update(|window, cx| {
            input_entity.update(cx, |state, cx| {
                // "한😀글abc": UTF-16 indices: 한(0..1), 😀(1..3), 글(3..4), a(4..5), b(5..6), c(6..7)
                state.replace_text_in_range(None, "한😀글abc", window, cx);

                // Reversed UTF-16 range 5..2 -> clamped to 1..5 ("😀글a") without panicking
                let mut adjusted = None;
                let slice = state.text_for_range(5..2, &mut adjusted, window, cx);
                assert_eq!(slice.as_deref(), Some("😀글a"));
                assert_eq!(adjusted, Some(1..5));

                // Reversed mid-surrogate range 2..1 clamps cleanly to empty at byte 3 (UTF-16 1..1)
                let mut adjusted_mid = None;
                let slice_mid = state.text_for_range(2..1, &mut adjusted_mid, window, cx);
                assert_eq!(slice_mid.as_deref(), Some(""));
                assert_eq!(adjusted_mid, Some(1..1));

                // Reversed OOB range 99..1 -> 1..7 ("😀글abc")
                let mut adjusted_oob = None;
                let slice_oob = state.text_for_range(99..1, &mut adjusted_oob, window, cx);
                assert_eq!(slice_oob.as_deref(), Some("😀글abc"));
                assert_eq!(adjusted_oob, Some(1..7));

                // Reversed set_selected_text_range(5..2) normalizes selected_range and marks selection_reversed = true
                state.set_selected_text_range(5..2, window, cx);
                assert_eq!(state.selected_range, 3..11);
                assert!(state.selection_reversed);
                let sel = state
                    .selected_text_range(false, window, cx)
                    .expect("selected_text_range");
                assert_eq!(sel.range, 1..5);
                assert!(sel.reversed);

                // Forward set_selected_text_range clears selection_reversed
                state.set_selected_text_range(1..4, window, cx);
                assert_eq!(state.selected_range, 3..10);
                assert!(!state.selection_reversed);
            });
        });
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn win32_subclass_hook_rejects_cross_thread_removal_safely() {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WS_POPUP,
        };

        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("ComfyImeThreadAffinityTest"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("CreateWindowExW");

        let raw_hwnd = hwnd.0 as isize;
        let active_flag = Arc::new(AtomicBool::new(false));
        install_ime_subclass_hook(raw_hwnd, active_flag).expect("install hook on owner thread");

        // Attempting removal from a non-owner thread must fail safely without corrupting state
        let cross_thread_removed = std::thread::spawn(move || remove_ime_subclass_hook(raw_hwnd))
            .join()
            .expect("join thread");
        assert!(!cross_thread_removed);
        assert!(ime_hook_metrics(raw_hwnd).is_some());

        // Owner thread removal succeeds cleanly
        assert!(remove_ime_subclass_hook(raw_hwnd));
        assert!(ime_hook_metrics(raw_hwnd).is_none());

        unsafe {
            DestroyWindow(hwnd).expect("DestroyWindow");
        }
    }

    #[gpui_kit::test]
    fn ime_copy_cut_paste_roundtrip_hangul_and_ascii(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(bind_ime_text_input_keys);

        let window_handle = cx.open_window(size(px(640.), px(240.)), |_window, cx| {
            let input = ImeTextInput::new(cx);
            ModalHarness {
                input,
                parent_escape_count: 0,
                parent_enter_count: 0,
            }
        });

        let harness = window_handle.root(cx).expect("root harness");
        let input_entity = cx.read(|app| harness.read(app).input.state.clone());
        let mut vcx = VisualTestContext::from_window(window_handle.into(), cx);

        vcx.draw(
            point(px(0.), px(0.)),
            size(px(400.), px(120.)),
            |_w, _cx| harness.clone().into_any_element(),
        );

        vcx.update(|window, cx| {
            input_entity.update(cx, |state, cx| {
                state.focus_handle.focus(window, cx);
                state.replace_text_in_range(None, "한글 copy-cut 테스트", window, cx);
                // Select "copy-cut 테스트" (UTF-16: "한글 " = 3..15)
                state.set_selected_text_range(3..15, window, cx);
            });
        });

        vcx.draw(
            point(px(0.), px(0.)),
            size(px(400.), px(120.)),
            |_w, _cx| harness.clone().into_any_element(),
        );

        // Copy via action keybinding
        vcx.simulate_keystrokes("ctrl-c");
        vcx.update(|_window, cx| {
            let clip =
                crate::selectable_text::read_clipboard_text_with_retry(Some("copy-cut 테스트"), cx);
            assert_eq!(clip.as_deref(), Some("copy-cut 테스트"));
        });

        // Cut via action keybinding
        vcx.simulate_keystrokes("ctrl-x");
        vcx.update(|_window, cx| {
            assert_eq!(input_entity.read(cx).text(), "한글 ");
            let clip =
                crate::selectable_text::read_clipboard_text_with_retry(Some("copy-cut 테스트"), cx);
            assert_eq!(clip.as_deref(), Some("copy-cut 테스트"));
        });

        // Put multiline text in clipboard, move caret to 0, and Paste
        vcx.update(|window, cx| {
            assert!(crate::selectable_text::write_clipboard_with_retry(
                "line1\r\nline2",
                cx
            ));
            input_entity.update(cx, |state, cx| {
                state.set_selected_text_range(0..0, window, cx);
            });
        });
        vcx.simulate_keystrokes("ctrl-v");
        vcx.read(|app| {
            assert_eq!(input_entity.read(app).text(), "line1 line2한글 ");
        });
    }

    #[gpui_kit::test]
    #[allow(clippy::reversed_empty_ranges)]
    fn reversed_utf16_replace_mark_and_bounds_never_panic(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(bind_ime_text_input_keys);

        let window_handle = cx.open_window(size(px(640.), px(240.)), |_window, cx| {
            let input = ImeTextInput::new(cx);
            ModalHarness {
                input,
                parent_escape_count: 0,
                parent_enter_count: 0,
            }
        });

        let harness = window_handle.root(cx).expect("root harness");
        let input_entity = cx.read(|app| harness.read(app).input.state.clone());
        let mut vcx = VisualTestContext::from_window(window_handle.into(), cx);

        vcx.draw(
            point(px(0.), px(0.)),
            size(px(400.), px(120.)),
            |_w, _cx| harness.clone().into_any_element(),
        );

        vcx.update(|window, cx| {
            input_entity.update(cx, |state, cx| {
                state.focus_handle.focus(window, cx);
                // "한😀글abc": UTF-16: 한(0..1), 😀(1..3), 글(3..4), a(4..5), b(5..6), c(6..7)
                state.replace_text_in_range(None, "한😀글abc", window, cx);

                // Reversed UTF-16 range 5..2 -> clamped to 1..5 ("😀글a") -> "한Xbc"
                state.replace_text_in_range(Some(5..2), "X", window, cx);
                assert_eq!(state.text(), "한Xbc");

                // Reversed replace_and_mark_text_in_range(4..1, "ㅁ") -> replaces "Xbc" -> "한ㅁ"
                state.replace_and_mark_text_in_range(Some(4..1), "ㅁ", None, window, cx);
                assert_eq!(state.text(), "한ㅁ");
                assert_eq!(state.marked_text_range(window, cx), Some(1..2));
            });
        });

        vcx.draw(
            point(px(0.), px(0.)),
            size(px(400.), px(120.)),
            |_w, _cx| harness.clone().into_any_element(),
        );

        vcx.update(|window, cx| {
            input_entity.update(cx, |state, cx| {
                let elem_bounds = state.last_bounds.expect("last_bounds after draw");
                let b_rev = state
                    .bounds_for_range(2..0, elem_bounds, window, cx)
                    .expect("reversed bounds_for_range");
                let b_fwd = state
                    .bounds_for_range(0..2, elem_bounds, window, cx)
                    .expect("forward bounds_for_range");
                assert_eq!(b_rev.origin.x, b_fwd.origin.x);
                assert_eq!(b_rev.size.width, b_fwd.size.width);
                assert!(b_rev.size.width > px(0.));
            });
        });
    }
}
