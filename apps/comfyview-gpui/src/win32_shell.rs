//! PoC Item 5: `rfd` HWND parent ownership + OLE `ExternalPaths` drag-and-drop.

use crate::PocItemStatus;
use anyhow::{anyhow, Context as _};
use gpui_kit::{div, prelude::*, px, rgb, rgba, App, Div, Entity, ExternalPaths, Stateful, Window};
use raw_window_handle::{
    DisplayHandle, HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
    Win32WindowHandle, WindowHandle,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::future::Future;
use std::num::NonZeroIsize;
use std::path::{Path, PathBuf};

#[cfg(target_os = "windows")]
use std::ffi::c_void;

#[cfg(target_os = "windows")]
use windows::core::{w, BOOL, PCWSTR};
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{
    GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Ole::RevokeDragDrop;
#[cfg(target_os = "windows")]
use windows::Win32::System::Threading::GetCurrentProcessId;
#[cfg(target_os = "windows")]
use windows::Win32::UI::Shell::{
    DefSubclassProc, DragAcceptFiles, DragFinish, DragQueryFileW, RemoveWindowSubclass,
    SetWindowSubclass, DROPFILES, HDROP,
};
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, EnumThreadWindows, EnumWindows, GetClassNameW, GetPropW,
    GetWindow, GetWindowThreadProcessId, IsWindow, IsWindowVisible, RemovePropW, SetPropW,
    GW_OWNER, MSGFLT_ALLOW, WM_DROPFILES, WM_NCDESTROY,
};

const WM_COPYGLOBALDATA: u32 = 0x0049;
const SUBCLASS_ID_WM_DROPFILES: usize = 0x4356_4452;

#[cfg(target_os = "windows")]
const OLE_DROP_TARGET_PROP: PCWSTR = w!("OleDropTargetInterface");
#[cfg(target_os = "windows")]
const FALLBACK_STATE_PROP: PCWSTR = w!("ComfyViewWmDropFilesFallback");

// ---------------------------------------------------------------------------
// Part 1: `rfd` HWND Parent Ownership
// ---------------------------------------------------------------------------

/// Extracts the raw Win32 `HWND` (`isize`) from a GPUI [`Window`] via `raw-window-handle`.
///
/// Also checks `HasDisplayHandle` (`RawDisplayHandle::Windows`) and validates `IsWindow` on Windows.
pub fn extract_win32_hwnd(window: &Window) -> anyhow::Result<isize> {
    let display_handle = HasDisplayHandle::display_handle(window)
        .map_err(|err| anyhow!("window display_handle unavailable: {err}"))?;
    if !matches!(display_handle.as_raw(), RawDisplayHandle::Windows(_)) {
        return Err(anyhow!(
            "expected Windows RawDisplayHandle, got {:?}",
            display_handle.as_raw()
        ));
    }

    let window_handle = HasWindowHandle::window_handle(window)
        .map_err(|err| anyhow!("window window_handle unavailable: {err}"))?;

    match window_handle.as_raw() {
        RawWindowHandle::Win32(win32) => {
            let hwnd_val = win32.hwnd.get();
            validate_win32_hwnd(hwnd_val)?;
            Ok(hwnd_val)
        }
        other => Err(anyhow!("expected Win32 RawWindowHandle, got {other:?}")),
    }
}

#[cfg(target_os = "windows")]
fn validate_win32_hwnd(hwnd_val: isize) -> anyhow::Result<()> {
    if hwnd_val == 0 {
        return Err(anyhow!("HWND is 0"));
    }
    let hwnd = HWND(hwnd_val as *mut c_void);
    let is_valid = unsafe { IsWindow(Some(hwnd)).as_bool() };
    if !is_valid {
        return Err(anyhow!("IsWindow(0x{hwnd_val:X}) returned FALSE"));
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn validate_win32_hwnd(hwnd_val: isize) -> anyhow::Result<()> {
    if hwnd_val == 0 {
        return Err(anyhow!("HWND is 0"));
    }
    Ok(())
}

/// Owned, `'static + Send + Sync` Win32 parent handle wrapper implementing both
/// [`HasWindowHandle`] and [`HasDisplayHandle`] (`DisplayHandle::windows()`).
///
/// This lets callers snapshot the GPUI window's validated `HWND` synchronously before
/// `cx.spawn(...)` or `.await` and pass `&parent` into `rfd::FileDialog::set_parent` /
/// `rfd::AsyncFileDialog::set_parent` without borrowing `&Window` across `.await`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Win32WindowParent {
    handle: Win32WindowHandle,
}

impl Win32WindowParent {
    /// Snapshots and validates the Win32 parent handle from a live GPUI [`Window`].
    pub fn from_window(window: &Window) -> anyhow::Result<Self> {
        let display_handle = HasDisplayHandle::display_handle(window)
            .map_err(|err| anyhow!("window display_handle unavailable: {err}"))?;
        if !matches!(display_handle.as_raw(), RawDisplayHandle::Windows(_)) {
            return Err(anyhow!(
                "expected Windows RawDisplayHandle, got {:?}",
                display_handle.as_raw()
            ));
        }

        let window_handle = HasWindowHandle::window_handle(window)
            .map_err(|err| anyhow!("window window_handle unavailable: {err}"))?;

        match window_handle.as_raw() {
            RawWindowHandle::Win32(win32) => {
                validate_win32_hwnd(win32.hwnd.get())?;
                Ok(Self { handle: win32 })
            }
            other => Err(anyhow!("expected Win32 RawWindowHandle, got {other:?}")),
        }
    }

    /// Wraps and validates a raw Win32 `HWND` (`isize`).
    pub fn from_raw_hwnd(hwnd_val: isize) -> anyhow::Result<Self> {
        let nonzero = NonZeroIsize::new(hwnd_val).ok_or_else(|| anyhow!("HWND cannot be 0"))?;
        validate_win32_hwnd(hwnd_val)?;
        Ok(Self {
            handle: Win32WindowHandle::new(nonzero),
        })
    }

    /// Returns the raw `HWND` value as `isize`.
    pub fn hwnd(&self) -> isize {
        self.handle.hwnd.get()
    }

    /// Returns the underlying `raw_window_handle::Win32WindowHandle`.
    pub fn win32_handle(&self) -> Win32WindowHandle {
        self.handle
    }
}

impl HasWindowHandle for Win32WindowParent {
    fn window_handle(&self) -> Result<WindowHandle<'_>, raw_window_handle::HandleError> {
        let raw = RawWindowHandle::Win32(self.handle);
        // SAFETY: `self.handle` is a validated Win32 HWND wrapped for the lifetime of `&self`.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

impl HasDisplayHandle for Win32WindowParent {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, raw_window_handle::HandleError> {
        Ok(DisplayHandle::windows())
    }
}

/// Resolve the nearest existing directory for seeding native OS file/folder pickers.
///
/// On Windows, Win32 `IFileDialog::SetFolder` (`SHCreateItemFromParsingName` inside `rfd`)
/// rejects forward-slash paths (`E:/a/b`) with `E_INVALIDARG`, so `/` is normalized to `\`.
pub fn resolve_initial_dialog_dir(initial_dir: Option<&Path>) -> Option<PathBuf> {
    let raw = initial_dir?;
    let raw_str = raw.to_string_lossy();
    let trimmed = raw_str.trim();
    if trimmed.is_empty() {
        return None;
    }
    #[cfg(target_os = "windows")]
    let candidate = PathBuf::from(trimmed.replace('/', "\\"));
    #[cfg(not(target_os = "windows"))]
    let candidate = PathBuf::from(trimmed);

    for anc in candidate.ancestors() {
        if !anc.as_os_str().is_empty() && anc.is_dir() {
            return Some(anc.to_path_buf());
        }
    }
    None
}

/// Opens a native folder-picker dialog owned by `window` via `rfd::AsyncFileDialog::set_parent`,
/// optionally starting at `initial_dir` (or its nearest existing ancestor).
///
/// The returned future is `'static` and does not borrow `window` across `.await`.
pub fn open_folder_dialog_at(
    window: &Window,
    title: &str,
    initial_dir: Option<&Path>,
) -> impl Future<Output = Option<PathBuf>> + 'static {
    let mut dialog = match Win32WindowParent::from_window(window) {
        Ok(parent) => rfd::AsyncFileDialog::new()
            .set_title(title)
            .set_parent(&parent),
        Err(_) => rfd::AsyncFileDialog::new()
            .set_title(title)
            .set_parent(window),
    };
    if let Some(dir) = resolve_initial_dialog_dir(initial_dir) {
        dialog = dialog.set_directory(&dir);
    }
    let fut = dialog.pick_folder();
    async move { fut.await.map(|handle| handle.path().to_path_buf()) }
}

/// Opens a native folder-picker dialog owned by `window` via `rfd::AsyncFileDialog::set_parent`.
///
/// The returned future is `'static` and does not borrow `window` across `.await`.
pub fn open_folder_dialog(
    window: &Window,
    title: &str,
) -> impl Future<Output = Option<PathBuf>> + 'static {
    open_folder_dialog_at(window, title, None)
}

/// Opens a native file-picker dialog owned by `window` via `rfd::AsyncFileDialog::set_parent`,
/// optionally starting at `initial_dir` (or its nearest existing ancestor).
///
/// The returned future is `'static` and does not borrow `window` across `.await`.
pub fn open_file_dialog_at(
    window: &Window,
    title: &str,
    initial_dir: Option<&Path>,
) -> impl Future<Output = Option<PathBuf>> + 'static {
    let mut dialog = match Win32WindowParent::from_window(window) {
        Ok(parent) => rfd::AsyncFileDialog::new()
            .set_title(title)
            .set_parent(&parent),
        Err(_) => rfd::AsyncFileDialog::new()
            .set_title(title)
            .set_parent(window),
    };
    if let Some(dir) = resolve_initial_dialog_dir(initial_dir) {
        dialog = dialog.set_directory(&dir);
    }
    let fut = dialog.pick_file();
    async move { fut.await.map(|handle| handle.path().to_path_buf()) }
}

/// Opens a native file-picker dialog owned by `window` via `rfd::AsyncFileDialog::set_parent`.
///
/// The returned future is `'static` and does not borrow `window` across `.await`.
pub fn open_file_dialog(
    window: &Window,
    title: &str,
) -> impl Future<Output = Option<PathBuf>> + 'static {
    open_file_dialog_at(window, title, None)
}

/// Opens a native folder-picker dialog owned by a detached [`Win32WindowParent`],
/// optionally starting at `initial_dir` (or its nearest existing ancestor).
pub fn open_folder_dialog_with_parent_at(
    parent: &Win32WindowParent,
    title: &str,
    initial_dir: Option<&Path>,
) -> impl Future<Output = Option<PathBuf>> + 'static {
    let mut dialog = rfd::AsyncFileDialog::new()
        .set_title(title)
        .set_parent(parent);
    if let Some(dir) = resolve_initial_dialog_dir(initial_dir) {
        dialog = dialog.set_directory(&dir);
    }
    let fut = dialog.pick_folder();
    async move { fut.await.map(|handle| handle.path().to_path_buf()) }
}

/// Opens a native folder-picker dialog owned by a detached [`Win32WindowParent`].
pub fn open_folder_dialog_with_parent(
    parent: &Win32WindowParent,
    title: &str,
) -> impl Future<Output = Option<PathBuf>> + 'static {
    open_folder_dialog_with_parent_at(parent, title, None)
}

/// Opens a native file-picker dialog owned by a detached [`Win32WindowParent`],
/// optionally starting at `initial_dir` (or its nearest existing ancestor).
pub fn open_file_dialog_with_parent_at(
    parent: &Win32WindowParent,
    title: &str,
    initial_dir: Option<&Path>,
) -> impl Future<Output = Option<PathBuf>> + 'static {
    let mut dialog = rfd::AsyncFileDialog::new()
        .set_title(title)
        .set_parent(parent);
    if let Some(dir) = resolve_initial_dialog_dir(initial_dir) {
        dialog = dialog.set_directory(&dir);
    }
    let fut = dialog.pick_file();
    async move { fut.await.map(|handle| handle.path().to_path_buf()) }
}

/// Opens a native file-picker dialog owned by a detached [`Win32WindowParent`].
pub fn open_file_dialog_with_parent(
    parent: &Win32WindowParent,
    title: &str,
) -> impl Future<Output = Option<PathBuf>> + 'static {
    open_file_dialog_with_parent_at(parent, title, None)
}

fn build_filtered_async_dialog(
    window: &Window,
    title: &str,
    filter_name: &str,
    extensions: &[&str],
    initial_dir: Option<&Path>,
) -> rfd::AsyncFileDialog {
    let mut dialog = match Win32WindowParent::from_window(window) {
        Ok(parent) => rfd::AsyncFileDialog::new()
            .set_title(title)
            .set_parent(&parent),
        Err(_) => rfd::AsyncFileDialog::new()
            .set_title(title)
            .set_parent(window),
    };
    if let Some(dir) = resolve_initial_dialog_dir(initial_dir) {
        dialog = dialog.set_directory(&dir);
    }
    if !extensions.is_empty() {
        dialog.add_filter(filter_name, extensions)
    } else {
        dialog
    }
}

/// Opens a native single-file picker dialog with extension filtering, owned by `window`,
/// optionally starting at `initial_dir` (or its nearest existing ancestor).
///
/// The returned future is `'static` and does not borrow `window` across `.await`.
pub fn open_file_dialog_with_filter_at(
    window: &Window,
    title: &str,
    filter_name: &str,
    extensions: &[&str],
    initial_dir: Option<&Path>,
) -> impl Future<Output = Option<PathBuf>> + 'static {
    let fut = build_filtered_async_dialog(window, title, filter_name, extensions, initial_dir)
        .pick_file();
    async move { fut.await.map(|handle| handle.path().to_path_buf()) }
}

/// Opens a native single-file picker dialog with extension filtering, owned by `window`.
///
/// The returned future is `'static` and does not borrow `window` across `.await`.
pub fn open_file_dialog_with_filter(
    window: &Window,
    title: &str,
    filter_name: &str,
    extensions: &[&str],
) -> impl Future<Output = Option<PathBuf>> + 'static {
    open_file_dialog_with_filter_at(window, title, filter_name, extensions, None)
}

/// Opens a native multi-file picker dialog with extension filtering, owned by `window`,
/// optionally starting at `initial_dir` (or its nearest existing ancestor).
///
/// The returned future is `'static` and does not borrow `window` across `.await`.
pub fn open_files_dialog_with_filter_at(
    window: &Window,
    title: &str,
    filter_name: &str,
    extensions: &[&str],
    initial_dir: Option<&Path>,
) -> impl Future<Output = Vec<PathBuf>> + 'static {
    let fut = build_filtered_async_dialog(window, title, filter_name, extensions, initial_dir)
        .pick_files();
    async move {
        fut.await
            .map(|handles| {
                handles
                    .into_iter()
                    .map(|h| h.path().to_path_buf())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Opens a native multi-file picker dialog with extension filtering, owned by `window`.
///
/// The returned future is `'static` and does not borrow `window` across `.await`.
pub fn open_files_dialog_with_filter(
    window: &Window,
    title: &str,
    filter_name: &str,
    extensions: &[&str],
) -> impl Future<Output = Vec<PathBuf>> + 'static {
    open_files_dialog_with_filter_at(window, title, filter_name, extensions, None)
}

/// Opens a native save-file dialog with extension filtering, owned by `window`,
/// optionally starting at `initial_dir` (or its nearest existing ancestor).
///
/// The returned future is `'static` and does not borrow `window` across `.await`.
pub fn save_file_dialog_with_filter_at(
    window: &Window,
    title: &str,
    default_name: &str,
    filter_name: &str,
    extensions: &[&str],
    initial_dir: Option<&Path>,
) -> impl Future<Output = Option<PathBuf>> + 'static {
    let mut dialog =
        build_filtered_async_dialog(window, title, filter_name, extensions, initial_dir);
    if !default_name.is_empty() {
        dialog = dialog.set_file_name(default_name);
    }
    let fut = dialog.save_file();
    async move { fut.await.map(|handle| handle.path().to_path_buf()) }
}

/// Opens a native save-file dialog with extension filtering, owned by `window`.
///
/// The returned future is `'static` and does not borrow `window` across `.await`.
pub fn save_file_dialog_with_filter(
    window: &Window,
    title: &str,
    default_name: &str,
    filter_name: &str,
    extensions: &[&str],
) -> impl Future<Output = Option<PathBuf>> + 'static {
    save_file_dialog_with_filter_at(window, title, default_name, filter_name, extensions, None)
}

/// Finds an open child/modal dialog `HWND` in the current process whose Win32 owner
/// (`GetWindow(hwnd, GW_OWNER)`) matches `owner_hwnd`.
///
/// Checks the owner's thread via `EnumThreadWindows` first, then falls back to `EnumWindows`
/// filtered by `GetCurrentProcessId()` (since `rfd::AsyncFileDialog` spawns a dedicated thread
/// for COM `IFileDialog::Show`).
#[cfg(target_os = "windows")]
pub fn find_owned_dialog_hwnd(owner_hwnd: isize) -> Option<isize> {
    if validate_win32_hwnd(owner_hwnd).is_err() {
        return None;
    }

    struct SearchState {
        owner: HWND,
        target_pid: u32,
        visible_match: Option<isize>,
        any_match: Option<isize>,
    }

    fn is_win32_infra_class(hwnd: HWND) -> bool {
        let mut buf = [0u16; 64];
        let len = unsafe { GetClassNameW(hwnd, &mut buf) };
        if len <= 0 {
            return false;
        }
        let class_name = String::from_utf16_lossy(&buf[..len as usize]);
        matches!(
            class_name.as_str(),
            "IME"
                | "MSCTFIME UI"
                | "CicMarshalWndClass"
                | "OleMainThreadWndClass"
                | "OleDdeWndClass"
                | "tooltips_class32"
        )
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = &mut *(lparam.0 as *mut SearchState);
        if hwnd == state.owner {
            return BOOL(1);
        }
        if state.target_pid != 0 {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != state.target_pid {
                return BOOL(1);
            }
        }
        if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
            if owner == state.owner && !is_win32_infra_class(hwnd) {
                let raw = hwnd.0 as isize;
                if IsWindowVisible(hwnd).as_bool() {
                    state.visible_match = Some(raw);
                    return BOOL(0);
                }
                if state.any_match.is_none() {
                    state.any_match = Some(raw);
                }
            }
        }
        BOOL(1)
    }

    let owner = HWND(owner_hwnd as *mut c_void);
    let owner_thread_id = unsafe { GetWindowThreadProcessId(owner, None) };
    let mut state = SearchState {
        owner,
        target_pid: 0,
        visible_match: None,
        any_match: None,
    };

    if owner_thread_id != 0 {
        let _ = unsafe {
            EnumThreadWindows(
                owner_thread_id,
                Some(enum_proc),
                LPARAM(&mut state as *mut SearchState as isize),
            )
        };
        if let Some(found) = state.visible_match {
            return Some(found);
        }
    }

    state.target_pid = unsafe { GetCurrentProcessId() };
    let _ = unsafe {
        EnumWindows(
            Some(enum_proc),
            LPARAM(&mut state as *mut SearchState as isize),
        )
    };
    state.visible_match.or(state.any_match)
}

#[cfg(not(target_os = "windows"))]
pub fn find_owned_dialog_hwnd(_owner_hwnd: isize) -> Option<isize> {
    None
}

// ---------------------------------------------------------------------------
// Part 2: OLE `ExternalPaths` Drag-and-Drop + Win32 Verification & Fallback
// ---------------------------------------------------------------------------

/// GPUI entity state tracking external file/folder drops onto a drop zone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropZoneState {
    pub dropped_paths: Vec<PathBuf>,
    pub is_drag_over: bool,
    pub drop_count: usize,
    pub last_drop_source: &'static str,
}

impl Default for DropZoneState {
    fn default() -> Self {
        Self::new()
    }
}

impl DropZoneState {
    pub fn new() -> Self {
        Self {
            dropped_paths: Vec::new(),
            is_drag_over: false,
            drop_count: 0,
            last_drop_source: "none",
        }
    }

    pub fn set_drag_over(&mut self, drag_over: bool) {
        self.is_drag_over = drag_over;
    }

    pub fn record_drop(&mut self, paths: &[PathBuf], source: &'static str) {
        self.dropped_paths = normalize_dropped_paths(paths);
        self.is_drag_over = false;
        self.drop_count = self.drop_count.saturating_add(1);
        self.last_drop_source = source;
    }

    pub fn clear(&mut self) {
        self.dropped_paths.clear();
        self.is_drag_over = false;
    }
}

/// Summary of filesystem metadata for dropped paths.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DropPathClassification {
    pub files: Vec<PathBuf>,
    pub directories: Vec<PathBuf>,
    pub missing: Vec<PathBuf>,
}

/// Normalizes Windows path separators (`/` -> `\`), trims trailing separators on non-root paths,
/// skips empty paths, and deduplicates while preserving order.
pub fn normalize_dropped_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(paths.len());

    for path in paths {
        let raw = path.to_string_lossy();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }

        #[cfg(target_os = "windows")]
        let normalized_str = {
            let mut s = trimmed.replace('/', "\\");
            while s.len() > 1 && s.ends_with('\\') && !is_windows_drive_root(&s) {
                s.pop();
            }
            s
        };

        #[cfg(not(target_os = "windows"))]
        let normalized_str = {
            let mut s = trimmed.to_string();
            while s.len() > 1 && s.ends_with('/') {
                s.pop();
            }
            s
        };

        let normalized = PathBuf::from(&normalized_str);
        #[cfg(target_os = "windows")]
        let dedup_key = normalized_str.to_lowercase();
        #[cfg(not(target_os = "windows"))]
        let dedup_key = normalized_str;

        if seen.insert(dedup_key) {
            out.push(normalized);
        }
    }

    out
}

#[cfg(target_os = "windows")]
fn is_windows_drive_root(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\'
}

/// Classifies normalized paths into existing files, directories, or missing entries without panicking.
pub fn classify_dropped_paths(paths: &[PathBuf]) -> DropPathClassification {
    let mut summary = DropPathClassification::default();
    for path in normalize_dropped_paths(paths) {
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => summary.directories.push(path),
            Ok(_) => summary.files.push(path),
            Err(_) => summary.missing.push(path),
        }
    }
    summary
}

/// Dispatches an [`ExternalPaths`] payload directly into a [`DropZoneState`] entity.
pub fn dispatch_external_paths_to_drop_zone(
    state: &Entity<DropZoneState>,
    paths: &ExternalPaths,
    source: &'static str,
    cx: &mut App,
) {
    state.update(cx, |zone, cx| {
        zone.record_drop(paths.paths(), source);
        cx.notify();
    });
}

/// Renders a reusable GPUI drop zone wired with `.drag_over::<ExternalPaths>`,
/// `.on_drag_move::<ExternalPaths>`, `.on_file_drop_exit`, and `.on_drop::<ExternalPaths>`.
pub fn render_drop_zone(state: &Entity<DropZoneState>, cx: &mut App) -> Stateful<Div> {
    let snapshot = state.read(cx).clone();
    let classification = classify_dropped_paths(&snapshot.dropped_paths);
    let summary_text = if snapshot.dropped_paths.is_empty() {
        "Drop files or folders here (OLE ExternalPaths)".to_string()
    } else {
        format!(
            "Dropped {} path(s) [{} files, {} dirs, {} virtual] via {} (count={})",
            snapshot.dropped_paths.len(),
            classification.files.len(),
            classification.directories.len(),
            classification.missing.len(),
            snapshot.last_drop_source,
            snapshot.drop_count
        )
    };

    let state_drag_move = state.clone();
    let state_drop_exit = state.clone();
    let state_drop = state.clone();

    div()
        .id("win32-drop-zone")
        .size_full()
        .min_h(px(96.))
        .p_4()
        .flex()
        .flex_col()
        .gap_2()
        .rounded_md()
        .border_2()
        .border_color(if snapshot.is_drag_over {
            rgb(0x3b82f6)
        } else {
            rgb(0x3f3f46)
        })
        .bg(if snapshot.is_drag_over {
            rgba(0x3b82f626)
        } else {
            rgba(0x18181bcc)
        })
        .drag_over::<ExternalPaths>(|style, _paths, _window, _cx| {
            style.border_color(rgb(0x60a5fa)).bg(rgba(0x3b82f633))
        })
        .on_drag_move::<ExternalPaths>(move |event, _window, cx| {
            let inside = event.bounds.contains(&event.event.position);
            state_drag_move.update(cx, |zone, cx| {
                if zone.is_drag_over != inside {
                    zone.set_drag_over(inside);
                    cx.notify();
                }
            });
        })
        .on_file_drop_exit(move |_event, _window, cx| {
            state_drop_exit.update(cx, |zone, cx| {
                if zone.is_drag_over {
                    zone.set_drag_over(false);
                    cx.notify();
                }
            });
        })
        .on_drop::<ExternalPaths>(move |paths, _window, cx| {
            dispatch_external_paths_to_drop_zone(&state_drop, paths, "ole_external_paths", cx);
        })
        .child(summary_text)
        .children(
            snapshot
                .dropped_paths
                .iter()
                .take(8)
                .map(|path| div().text_xs().child(path.to_string_lossy().into_owned())),
        )
}

/// Win32 OLE `IDropTarget` registration diagnostics for an `HWND`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OleDropDiagnostics {
    pub hwnd: isize,
    pub is_valid_window: bool,
    pub ole_drop_target_registered: bool,
    pub ole_drop_target_ptr: usize,
    pub wm_dropfiles_fallback_installed: bool,
    pub notes: String,
}

/// Inspects Win32 `GetPropW(hwnd, "OleDropTargetInterface")` to verify whether OLE
/// `RegisterDragDrop` is actively registered on the `HWND`.
#[cfg(target_os = "windows")]
pub fn inspect_ole_drop_target(hwnd_val: isize) -> OleDropDiagnostics {
    if validate_win32_hwnd(hwnd_val).is_err() {
        return OleDropDiagnostics {
            hwnd: hwnd_val,
            is_valid_window: false,
            ole_drop_target_registered: false,
            ole_drop_target_ptr: 0,
            wm_dropfiles_fallback_installed: false,
            notes: format!("invalid HWND 0x{hwnd_val:X}"),
        };
    }

    let hwnd = HWND(hwnd_val as *mut c_void);
    let ole_prop = unsafe { GetPropW(hwnd, OLE_DROP_TARGET_PROP) };
    let ole_ptr = ole_prop.0 as usize;
    let ole_registered = !ole_prop.is_invalid() && ole_ptr != 0;

    let fallback_prop = unsafe { GetPropW(hwnd, FALLBACK_STATE_PROP) };
    let fallback_installed = !fallback_prop.is_invalid() && !fallback_prop.0.is_null();

    let notes = if ole_registered {
        format!("OleDropTargetInterface active at 0x{ole_ptr:X}")
    } else if fallback_installed {
        "OleDropTargetInterface absent; WM_DROPFILES fallback installed".to_string()
    } else {
        "OleDropTargetInterface property not present on HWND".to_string()
    };

    OleDropDiagnostics {
        hwnd: hwnd_val,
        is_valid_window: true,
        ole_drop_target_registered: ole_registered,
        ole_drop_target_ptr: ole_ptr,
        wm_dropfiles_fallback_installed: fallback_installed,
        notes,
    }
}

#[cfg(not(target_os = "windows"))]
pub fn inspect_ole_drop_target(hwnd_val: isize) -> OleDropDiagnostics {
    OleDropDiagnostics {
        hwnd: hwnd_val,
        is_valid_window: false,
        ole_drop_target_registered: false,
        ole_drop_target_ptr: 0,
        wm_dropfiles_fallback_installed: false,
        notes: "non-Windows platform".to_string(),
    }
}

/// Outcome of [`install_wm_dropfiles_fallback`].
#[derive(Debug)]
pub struct WmDropFilesInstallResult {
    pub installed: bool,
    pub revoked_ole_drop_target: bool,
    pub ole_already_registered: bool,
    pub guard: Option<WmDropFilesGuard>,
}

/// RAII guard for a `WM_DROPFILES` window subclass installed by [`install_wm_dropfiles_fallback`].
#[derive(Debug)]
pub struct WmDropFilesGuard {
    hwnd: isize,
    detached: bool,
}

impl WmDropFilesGuard {
    /// Leaves the `WM_DROPFILES` subclass installed until `WM_NCDESTROY` cleans it up.
    pub fn detach(mut self) {
        self.detached = true;
    }
}

impl Drop for WmDropFilesGuard {
    fn drop(&mut self) {
        if !self.detached {
            uninstall_wm_dropfiles_fallback(self.hwnd);
        }
    }
}

#[cfg(target_os = "windows")]
struct WmDropFilesState {
    tx: async_channel::Sender<Vec<PathBuf>>,
}

/// Installs a `WM_DROPFILES` fallback subclass (`RevokeDragDrop` if needed + `DragAcceptFiles`
/// + `ChangeWindowMessageFilterEx` + `SetWindowSubclass`) on `hwnd`.
///
/// When `force_revoke_ole` is `false` and `OleDropTargetInterface` is already registered,
/// this keeps GPUI's native OLE `IDropTarget` intact and returns `installed: false`.
#[cfg(target_os = "windows")]
pub fn install_wm_dropfiles_fallback(
    hwnd_val: isize,
    tx: async_channel::Sender<Vec<PathBuf>>,
    force_revoke_ole: bool,
) -> anyhow::Result<WmDropFilesInstallResult> {
    validate_win32_hwnd(hwnd_val)?;
    let diag = inspect_ole_drop_target(hwnd_val);

    if diag.ole_drop_target_registered && !force_revoke_ole {
        return Ok(WmDropFilesInstallResult {
            installed: false,
            revoked_ole_drop_target: false,
            ole_already_registered: true,
            guard: None,
        });
    }

    let hwnd = HWND(hwnd_val as *mut c_void);
    let mut revoked_ole = false;
    if diag.ole_drop_target_registered && force_revoke_ole {
        unsafe { RevokeDragDrop(hwnd) }
            .with_context(|| format!("RevokeDragDrop failed for HWND 0x{hwnd_val:X}"))?;
        revoked_ole = true;
    }

    // Remove any previous fallback instance on this HWND before reinstalling.
    uninstall_wm_dropfiles_fallback(hwnd_val);

    unsafe {
        DragAcceptFiles(hwnd, true);
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_DROPFILES, MSGFLT_ALLOW, None);
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYGLOBALDATA, MSGFLT_ALLOW, None);
    }

    let state_ptr = Box::into_raw(Box::new(WmDropFilesState { tx }));
    if let Err(err) = unsafe {
        SetPropW(
            hwnd,
            FALLBACK_STATE_PROP,
            Some(HANDLE(state_ptr as *mut c_void)),
        )
    } {
        unsafe { drop(Box::from_raw(state_ptr)) };
        return Err(anyhow!("SetPropW failed for WM_DROPFILES fallback: {err}"));
    }

    let subclass_ok = unsafe {
        SetWindowSubclass(
            hwnd,
            Some(wm_dropfiles_subclass_proc),
            SUBCLASS_ID_WM_DROPFILES,
            state_ptr as usize,
        )
        .as_bool()
    };

    if !subclass_ok {
        let _ = unsafe { RemovePropW(hwnd, FALLBACK_STATE_PROP) };
        unsafe { drop(Box::from_raw(state_ptr)) };
        return Err(anyhow!("SetWindowSubclass failed for HWND 0x{hwnd_val:X}"));
    }

    Ok(WmDropFilesInstallResult {
        installed: true,
        revoked_ole_drop_target: revoked_ole,
        ole_already_registered: diag.ole_drop_target_registered,
        guard: Some(WmDropFilesGuard {
            hwnd: hwnd_val,
            detached: false,
        }),
    })
}

#[cfg(not(target_os = "windows"))]
pub fn install_wm_dropfiles_fallback(
    _hwnd_val: isize,
    _tx: async_channel::Sender<Vec<PathBuf>>,
    _force_revoke_ole: bool,
) -> anyhow::Result<WmDropFilesInstallResult> {
    Err(anyhow!(
        "WM_DROPFILES fallback is only supported on Windows"
    ))
}

/// Removes the `WM_DROPFILES` subclass and frees its state if still installed on `hwnd`.
#[cfg(target_os = "windows")]
pub fn uninstall_wm_dropfiles_fallback(hwnd_val: isize) {
    if validate_win32_hwnd(hwnd_val).is_err() {
        return;
    }
    let hwnd = HWND(hwnd_val as *mut c_void);
    let _ = unsafe {
        RemoveWindowSubclass(
            hwnd,
            Some(wm_dropfiles_subclass_proc),
            SUBCLASS_ID_WM_DROPFILES,
        )
    };
    if let Ok(prop) = unsafe { RemovePropW(hwnd, FALLBACK_STATE_PROP) } {
        if !prop.is_invalid() && !prop.0.is_null() {
            unsafe { drop(Box::from_raw(prop.0 as *mut WmDropFilesState)) };
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn uninstall_wm_dropfiles_fallback(_hwnd_val: isize) {}

#[cfg(target_os = "windows")]
unsafe extern "system" fn wm_dropfiles_subclass_proc(
    hwnd: HWND,
    umsg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uidsubclass: usize,
    dwrefdata: usize,
) -> LRESULT {
    match umsg {
        WM_DROPFILES => {
            let hdrop = HDROP(wparam.0 as *mut c_void);
            if let Ok(paths) = parse_cf_hdrop(hdrop) {
                if dwrefdata != 0 {
                    let state = &*(dwrefdata as *const WmDropFilesState);
                    let _ = state.tx.try_send(paths);
                }
            }
            DragFinish(hdrop);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(wm_dropfiles_subclass_proc), uidsubclass);
            if let Ok(prop) = RemovePropW(hwnd, FALLBACK_STATE_PROP) {
                if !prop.is_invalid() && !prop.0.is_null() {
                    drop(Box::from_raw(prop.0 as *mut WmDropFilesState));
                }
            }
            DefSubclassProc(hwnd, umsg, wparam, lparam)
        }
        _ => DefSubclassProc(hwnd, umsg, wparam, lparam),
    }
}

/// RAII wrapper around a Win32 `GlobalAlloc` `HGLOBAL` containing a `CF_HDROP` (`DROPFILES`) payload.
#[cfg(target_os = "windows")]
#[derive(Debug)]
pub struct OwnedHGlobal(HGLOBAL);

#[cfg(target_os = "windows")]
impl OwnedHGlobal {
    /// Returns an `HDROP` handle view for `DragQueryFileW` inspection without transferring ownership.
    pub fn as_hdrop(&self) -> HDROP {
        HDROP(self.0 .0)
    }

    /// Returns the raw handle integer (`isize`) for diagnostics or message passing.
    pub fn as_raw_isize(&self) -> isize {
        self.0 .0 as isize
    }

    /// Transfers ownership of the `HGLOBAL` (e.g. when sending `WM_DROPFILES` where `DragFinish` frees it).
    pub fn into_raw(self) -> HGLOBAL {
        let handle = self.0;
        std::mem::forget(self);
        handle
    }
}

#[cfg(target_os = "windows")]
impl Drop for OwnedHGlobal {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { GlobalFree(Some(self.0)) };
        }
    }
}

/// Builds a genuine Win32 `CF_HDROP` (`DROPFILES` + double-null-terminated UTF-16 path list)
/// inside a `GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT)` `HGLOBAL`.
#[cfg(target_os = "windows")]
pub fn build_cf_hdrop_hglobal(paths: &[PathBuf]) -> anyhow::Result<OwnedHGlobal> {
    use std::os::windows::ffi::OsStrExt;

    let normalized = normalize_dropped_paths(paths);
    let mut wide_chars: Vec<u16> = Vec::new();
    for path in &normalized {
        wide_chars.extend(path.as_os_str().encode_wide());
        wide_chars.push(0);
    }
    wide_chars.push(0); // double-null terminator

    let header_size = std::mem::size_of::<DROPFILES>();
    let data_bytes = wide_chars
        .len()
        .checked_mul(std::mem::size_of::<u16>())
        .ok_or_else(|| anyhow!("CF_HDROP size overflow"))?;
    let total_bytes = header_size
        .checked_add(data_bytes)
        .ok_or_else(|| anyhow!("CF_HDROP total byte overflow"))?;

    let hglobal = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total_bytes) }
        .context("GlobalAlloc failed for CF_HDROP")?;
    let owned = OwnedHGlobal(hglobal);

    let locked = unsafe { GlobalLock(owned.0) };
    if locked.is_null() {
        return Err(anyhow!("GlobalLock returned null for CF_HDROP"));
    }

    unsafe {
        let dropfiles = DROPFILES {
            pFiles: header_size as u32,
            pt: POINT { x: 0, y: 0 },
            fNC: BOOL(0),
            fWide: BOOL(1),
        };
        std::ptr::write_unaligned(locked as *mut DROPFILES, dropfiles);
        let payload_dst = (locked as *mut u8).add(header_size) as *mut u16;
        std::ptr::copy_nonoverlapping(wide_chars.as_ptr(), payload_dst, wide_chars.len());
        let _ = GlobalUnlock(owned.0);
    }

    Ok(owned)
}

/// Parses a Win32 `HDROP` (`CF_HDROP`) handle via `DragQueryFileW` into normalized `PathBuf`s.
#[cfg(target_os = "windows")]
pub fn parse_cf_hdrop(hdrop: HDROP) -> anyhow::Result<Vec<PathBuf>> {
    if hdrop.is_invalid() {
        return Err(anyhow!("HDROP handle is invalid/null"));
    }

    let file_count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
    let mut raw_paths = Vec::with_capacity(file_count as usize);

    for index in 0..file_count {
        let char_len = unsafe { DragQueryFileW(hdrop, index, None) } as usize;
        if char_len == 0 {
            continue;
        }
        let mut buf = vec![0u16; char_len + 1];
        let copied = unsafe { DragQueryFileW(hdrop, index, Some(buf.as_mut_slice())) } as usize;
        if copied == 0 {
            return Err(anyhow!(
                "DragQueryFileW failed reading file entry at index {index}"
            ));
        }
        let path_str = String::from_utf16(&buf[..copied])
            .with_context(|| format!("invalid UTF-16 in DragQueryFileW entry {index}"))?;
        raw_paths.push(PathBuf::from(path_str));
    }

    Ok(normalize_dropped_paths(&raw_paths))
}

/// Parses a raw `HDROP` integer handle via `DragQueryFileW`.
#[cfg(target_os = "windows")]
pub fn parse_cf_hdrop_raw(hdrop_raw: isize) -> anyhow::Result<Vec<PathBuf>> {
    parse_cf_hdrop(HDROP(hdrop_raw as *mut c_void))
}

// ---------------------------------------------------------------------------
// Part 3: Live Window PoC Verification + Stub Compatibility
// ---------------------------------------------------------------------------

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs the live Windows GPUI shell check for PoC Item 5 (`rfd` HWND parent ownership +
/// OLE `ExternalPaths` drag-and-drop) on the active `Window` and returns structured diagnostics.
pub fn run_live_win32_shell_check(window: &mut Window, cx: &mut App) -> PocItemStatus {
    let hwnd = match extract_win32_hwnd(window) {
        Ok(hwnd) => hwnd,
        Err(err) => {
            return PocItemStatus::fail(
                5,
                "rfd_hwnd_ole_drop",
                format!("HWND extraction/validation failed: {err}"),
                serde_json::json!({ "error": err.to_string() }),
            );
        }
    };

    let parent = match Win32WindowParent::from_window(window) {
        Ok(parent) => parent,
        Err(err) => {
            return PocItemStatus::fail(
                5,
                "rfd_hwnd_ole_drop",
                format!("Win32WindowParent construction failed: {err}"),
                serde_json::json!({ "hwnd": hwnd, "error": err.to_string() }),
            );
        }
    };

    // Exercise both direct `&Window` and detached `&Win32WindowParent` `rfd::set_parent` calls
    // without blocking on interactive modal execution.
    let _direct_async_dialog = rfd::AsyncFileDialog::new()
        .set_title("ComfyView PoC Direct Parent Check")
        .set_parent(window);
    let _detached_async_dialog = rfd::AsyncFileDialog::new()
        .set_title("ComfyView PoC Detached Parent Check")
        .set_parent(&parent);
    let _sync_dialog = rfd::FileDialog::new()
        .set_title("ComfyView PoC Sync Parent Check")
        .set_parent(&parent);

    let mut ole_diag = inspect_ole_drop_target(hwnd);
    let mut fallback_installed_during_check = false;

    if !ole_diag.ole_drop_target_registered {
        let (tx, _rx) = async_channel::bounded(4);
        match install_wm_dropfiles_fallback(hwnd, tx, false) {
            Ok(outcome) if outcome.installed => {
                if let Some(guard) = outcome.guard {
                    guard.detach();
                }
                fallback_installed_during_check = true;
                ole_diag = inspect_ole_drop_target(hwnd);
            }
            Ok(_) => {}
            Err(err) => {
                return PocItemStatus::fail(
                    5,
                    "rfd_hwnd_ole_drop",
                    format!(
                        "OleDropTargetInterface missing and WM_DROPFILES fallback failed: {err}"
                    ),
                    serde_json::json!({
                        "hwnd": hwnd,
                        "ole_diagnostics": ole_diag,
                        "fallback_error": err.to_string(),
                    }),
                );
            }
        }
    }

    let owned_dialog_hwnd = find_owned_dialog_hwnd(hwnd);

    // Exercise real temp path creation (Korean UTF-8) + CF_HDROP DragQueryFileW + DropZoneState.
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp_root = std::env::temp_dir().join(format!(
        "comfyview_gpui_poc5_{}_{}",
        std::process::id(),
        nonce
    ));
    let _temp_guard = TempDirGuard(temp_root.clone());

    let mut sample_paths = Vec::new();
    if std::fs::create_dir_all(&temp_root).is_ok() {
        let sample_file = temp_root.join("한글_샘플_이미지.png");
        let _ = std::fs::write(&sample_file, b"png-stub");
        sample_paths.push(sample_file);
        sample_paths.push(temp_root.clone());
    }

    #[cfg(target_os = "windows")]
    let cf_hdrop_roundtrip = match build_cf_hdrop_hglobal(&sample_paths)
        .and_then(|hglobal| parse_cf_hdrop(hglobal.as_hdrop()))
    {
        Ok(parsed) => parsed,
        Err(err) => {
            return PocItemStatus::fail(
                5,
                "rfd_hwnd_ole_drop",
                format!("CF_HDROP DragQueryFileW roundtrip failed: {err}"),
                serde_json::json!({ "hwnd": hwnd, "error": err.to_string() }),
            );
        }
    };

    #[cfg(not(target_os = "windows"))]
    let cf_hdrop_roundtrip = normalize_dropped_paths(&sample_paths);

    let drop_state = cx.new(|_| DropZoneState::default());
    let external_paths = ExternalPaths(cf_hdrop_roundtrip.iter().cloned().collect());
    dispatch_external_paths_to_drop_zone(&drop_state, &external_paths, "live_poc_verify", cx);
    let _element = render_drop_zone(&drop_state, cx);

    let recorded = drop_state.read(cx).clone();
    let classification = classify_dropped_paths(&recorded.dropped_paths);
    let drop_ok = recorded.drop_count == 1
        && recorded.dropped_paths == normalize_dropped_paths(&sample_paths)
        && !recorded.is_drag_over;

    let ole_or_fallback_ok =
        ole_diag.ole_drop_target_registered || ole_diag.wm_dropfiles_fallback_installed;

    let details = serde_json::json!({
        "hwnd": hwnd,
        "hwnd_hex": format!("0x{hwnd:X}"),
        "display_handle": "Windows",
        "rfd_set_parent_direct": true,
        "rfd_set_parent_detached": true,
        "owned_dialog_hwnd": owned_dialog_hwnd,
        "ole_diagnostics": ole_diag,
        "fallback_installed_during_check": fallback_installed_during_check,
        "drop_zone": {
            "drop_count": recorded.drop_count,
            "last_drop_source": recorded.last_drop_source,
            "dropped_count": recorded.dropped_paths.len(),
            "files_count": classification.files.len(),
            "directories_count": classification.directories.len(),
            "missing_count": classification.missing.len(),
        }
    });

    if drop_ok && ole_or_fallback_ok {
        PocItemStatus::pass(
            5,
            "rfd_hwnd_ole_drop",
            format!(
                "HWND 0x{hwnd:X} validated; rfd set_parent OK; OLE drop={}; fallback={}",
                ole_diag.ole_drop_target_registered, ole_diag.wm_dropfiles_fallback_installed
            ),
            details,
        )
    } else {
        PocItemStatus::fail(
            5,
            "rfd_hwnd_ole_drop",
            "live Win32 shell verification incomplete",
            details,
        )
    }
}

/// Offline/headless entry point retained for `main.rs` compatibility until `--poc-verify`
/// invokes [`run_live_win32_shell_check`] with the live GPUI `Window`.
pub fn verify_stub() -> PocItemStatus {
    #[cfg(target_os = "windows")]
    {
        let sample = vec![PathBuf::from(r"C:\Temp\한글_테스트.png")];
        match build_cf_hdrop_hglobal(&sample).and_then(|h| parse_cf_hdrop(h.as_hdrop())) {
            Ok(parsed) if parsed == sample => PocItemStatus::pass(
                5,
                "rfd_hwnd_ole_drop",
                "offline CF_HDROP/DragQueryFileW check passed (call run_live_win32_shell_check on live Window for HWND/OLE verification)",
                serde_json::json!({ "cf_hdrop_roundtrip": true }),
            ),
            Ok(parsed) => PocItemStatus::fail(
                5,
                "rfd_hwnd_ole_drop",
                "CF_HDROP roundtrip mismatch",
                serde_json::json!({ "parsed": parsed }),
            ),
            Err(err) => PocItemStatus::fail(
                5,
                "rfd_hwnd_ole_drop",
                format!("CF_HDROP error: {err}"),
                serde_json::json!({ "error": err.to_string() }),
            ),
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        PocItemStatus::fail(
            5,
            "rfd_hwnd_ole_drop",
            "requires Windows live window",
            serde_json::json!({}),
        )
    }
}

// ---------------------------------------------------------------------------
// Part 4: Unit & GPUI Visual Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{
        point, size, Context, FileDropEvent, Render, TestAppContext, VisualTestContext,
    };

    #[cfg(target_os = "windows")]
    mod win32_test_window {
        use super::*;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_OVERLAPPEDWINDOW, WS_POPUP,
        };

        pub struct TempWin32Window {
            pub hwnd: HWND,
        }

        impl TempWin32Window {
            pub fn new_hidden(owner: Option<HWND>) -> anyhow::Result<Self> {
                let style = if owner.is_some() {
                    WS_POPUP
                } else {
                    WS_OVERLAPPEDWINDOW
                };
                let hwnd = unsafe {
                    CreateWindowExW(
                        Default::default(),
                        w!("STATIC"),
                        w!("ComfyViewWin32ShellTest"),
                        style,
                        0,
                        0,
                        64,
                        64,
                        owner,
                        None,
                        None,
                        None,
                    )
                }
                .context("CreateWindowExW failed in test")?;
                Ok(Self { hwnd })
            }

            pub fn as_isize(&self) -> isize {
                self.hwnd.0 as isize
            }
        }

        impl Drop for TempWin32Window {
            fn drop(&mut self) {
                if !self.hwnd.is_invalid() {
                    let _ = unsafe { DestroyWindow(self.hwnd) };
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn win32_window_parent_implements_rwh_and_satisfies_rfd_set_parent() {
        let owner_win = win32_test_window::TempWin32Window::new_hidden(None)
            .expect("create hidden owner Win32 window");
        let owner_isize = owner_win.as_isize();

        let parent = Win32WindowParent::from_raw_hwnd(owner_isize)
            .expect("Win32WindowParent::from_raw_hwnd");
        assert_eq!(parent.hwnd(), owner_isize);
        assert_eq!(parent.win32_handle().hwnd.get(), owner_isize);

        let wh = parent.window_handle().expect("HasWindowHandle");
        assert!(matches!(wh.as_raw(), RawWindowHandle::Win32(h) if h.hwnd.get() == owner_isize));

        let dh = parent.display_handle().expect("HasDisplayHandle");
        assert!(matches!(dh.as_raw(), RawDisplayHandle::Windows(_)));

        // Compile & runtime construction checks for rfd sync & async dialogs.
        // Note: `pick_folder()` / `pick_file()` in `rfd` spawns the OS dialog thread eagerly
        // before `.await`, so unit tests verify builder `.set_parent` + function signatures
        // without opening interactive OS modals.
        let _sync_dialog = rfd::FileDialog::new()
            .set_title("Test Sync Owned")
            .set_parent(&parent);
        let _async_dialog = rfd::AsyncFileDialog::new()
            .set_title("Test Async Owned")
            .set_parent(&parent);
        fn assert_dialog_fn_signatures() {
            let _ = open_folder_dialog;
            let _ = open_folder_dialog_at;
            let _ = open_file_dialog;
            let _ = open_file_dialog_at;
            let _ = open_folder_dialog_with_parent;
            let _ = open_folder_dialog_with_parent_at;
            let _ = open_file_dialog_with_parent;
            let _ = open_file_dialog_with_parent_at;
            let _ = open_file_dialog_with_filter;
            let _ = open_file_dialog_with_filter_at;
            let _ = open_files_dialog_with_filter;
            let _ = open_files_dialog_with_filter_at;
            let _ = save_file_dialog_with_filter;
            let _ = save_file_dialog_with_filter_at;
        }
        assert_dialog_fn_signatures();

        // Verify resolve_initial_dialog_dir normalizes forward slashes and falls back to parent.
        let tmp_dir = tempfile::tempdir().unwrap();
        let nested = tmp_dir.path().join("child_dir");
        std::fs::create_dir_all(&nested).unwrap();
        let existing_file = nested.join("sample.png");
        std::fs::write(&existing_file, b"png").unwrap();
        let forward_path = PathBuf::from(nested.to_string_lossy().replace('\\', "/"));
        let resolved = resolve_initial_dialog_dir(Some(&forward_path)).expect("existing dir");
        assert!(resolved.is_dir());
        #[cfg(target_os = "windows")]
        assert!(
            !resolved.to_string_lossy().contains('/'),
            "Windows initial dialog dir must use backslashes: {resolved:?}"
        );
        let from_file = resolve_initial_dialog_dir(Some(&existing_file)).expect("file -> parent");
        assert_eq!(from_file, resolved);
        let missing_leaf = forward_path.join("not_created_yet/file.png");
        let fallback = resolve_initial_dialog_dir(Some(&missing_leaf)).expect("fallback to parent");
        assert_eq!(fallback, resolved);
        assert_eq!(resolve_initial_dialog_dir(None), None);

        // Verify find_owned_dialog_hwnd detects a real owned Win32 child/dialog window.
        assert_eq!(find_owned_dialog_hwnd(owner_isize), None);
        let owned_win = win32_test_window::TempWin32Window::new_hidden(Some(owner_win.hwnd))
            .expect("create hidden owned Win32 window");
        assert_eq!(
            find_owned_dialog_hwnd(owner_isize),
            Some(owned_win.as_isize())
        );

        drop(owned_win);
        assert_eq!(find_owned_dialog_hwnd(owner_isize), None);
        assert!(Win32WindowParent::from_raw_hwnd(0).is_err());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn win32_cf_hdrop_and_wm_dropfiles_korean_utf8_roundtrip() {
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let sub_dir = temp_dir.path().join("하위_폴더");
        std::fs::create_dir_all(&sub_dir).expect("create korean subdir");

        let korean_file = temp_dir.path().join("한글_프롬프트_테스트_🎨.png");
        let nested_file = sub_dir.path_join_safe("이미지_02.webp");
        std::fs::write(&korean_file, b"img1").expect("write korean png");
        std::fs::write(&nested_file, b"img2").expect("write nested webp");

        // Include forward-slash variant & trailing slash & duplicate to verify normalization.
        let slash_variant = PathBuf::from(korean_file.to_string_lossy().replace('\\', "/"));
        let dir_with_slash = PathBuf::from(format!("{}\\", sub_dir.to_string_lossy()));
        let raw_inputs = vec![
            slash_variant,
            korean_file.clone(),
            nested_file.clone(),
            dir_with_slash,
        ];

        let hglobal = build_cf_hdrop_hglobal(&raw_inputs).expect("build CF_HDROP HGLOBAL");
        let parsed =
            parse_cf_hdrop_raw(hglobal.as_raw_isize()).expect("parse CF_HDROP via DragQueryFileW");
        assert_eq!(
            parsed,
            vec![korean_file.clone(), nested_file.clone(), sub_dir.clone()]
        );

        let classification = classify_dropped_paths(&parsed);
        assert_eq!(
            classification.files,
            vec![korean_file.clone(), nested_file.clone()]
        );
        assert_eq!(classification.directories, vec![sub_dir.clone()]);
        assert!(classification.missing.is_empty());

        // Exercise real HWND WM_DROPFILES fallback installation + SendMessageW delivery.
        let win = win32_test_window::TempWin32Window::new_hidden(None)
            .expect("create hidden Win32 window");
        let hwnd = win.as_isize();

        let diag_before = inspect_ole_drop_target(hwnd);
        assert!(diag_before.is_valid_window);
        assert!(!diag_before.ole_drop_target_registered);
        assert!(!diag_before.wm_dropfiles_fallback_installed);

        let (tx, rx) = async_channel::bounded(4);
        let install =
            install_wm_dropfiles_fallback(hwnd, tx, false).expect("install WM_DROPFILES fallback");
        assert!(install.installed);
        assert!(!install.revoked_ole_drop_target);
        assert!(!install.ole_already_registered);

        let diag_after = inspect_ole_drop_target(hwnd);
        assert!(diag_after.wm_dropfiles_fallback_installed);

        // Transfer ownership of HGLOBAL to WM_DROPFILES; subclass DragFinish frees it.
        let msg_hglobal = build_cf_hdrop_hglobal(&raw_inputs).expect("build WM_DROPFILES HGLOBAL");
        let raw_hglobal = msg_hglobal.into_raw();
        unsafe {
            let _ = SendMessageW(
                win.hwnd,
                WM_DROPFILES,
                Some(WPARAM(raw_hglobal.0 as usize)),
                Some(LPARAM(0)),
            );
        }

        let received = rx
            .try_recv()
            .expect("WM_DROPFILES paths received via channel");
        assert_eq!(received, vec![korean_file, nested_file, sub_dir]);

        // Drop guard explicitly and also drop window cleanly.
        drop(install.guard);
        let diag_uninstalled = inspect_ole_drop_target(hwnd);
        assert!(!diag_uninstalled.wm_dropfiles_fallback_installed);
        drop(win);
    }

    trait PathJoinExt {
        fn path_join_safe(&self, child: &str) -> PathBuf;
    }

    impl PathJoinExt for PathBuf {
        fn path_join_safe(&self, child: &str) -> PathBuf {
            self.join(child)
        }
    }

    struct DropZoneTestView {
        drop_state: Entity<DropZoneState>,
    }

    impl Render for DropZoneTestView {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(render_drop_zone(&self.drop_state, cx))
        }
    }

    #[gpui_kit::test]
    fn drop_zone_handles_external_paths_drag_over_and_drop(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let window_handle = cx.open_window(size(px(640.), px(480.)), |_window, cx| {
            let drop_state = cx.new(|_| DropZoneState::default());
            DropZoneTestView { drop_state }
        });

        let root = window_handle.root(cx).expect("root DropZoneTestView");
        let drop_state = root.read_with(cx, |view, _| view.drop_state.clone());

        let mut vcx = VisualTestContext::from_window(window_handle.into(), cx);
        vcx.run_until_parked();

        let temp_dir = tempfile::tempdir().expect("tempdir");
        let file_a = temp_dir.path().join("한글_작품.png");
        std::fs::write(&file_a, b"png").expect("write temp file");
        let file_a_forward = PathBuf::from(file_a.to_string_lossy().replace('\\', "/"));
        let virtual_path = PathBuf::from("C:/ComfyView/테스트/sample.webp");

        let external =
            ExternalPaths(vec![file_a_forward, file_a.clone(), virtual_path.clone()].into());

        let drop_pt = point(px(120.), px(120.));

        // 1. Simulate drag entering the drop zone -> sets is_drag_over = true.
        vcx.simulate_event(FileDropEvent::Entered {
            position: drop_pt,
            paths: external.clone(),
        });
        vcx.run_until_parked();
        assert!(drop_state.read_with(&vcx, |s, _| s.is_drag_over));

        // 2. Simulate drag exiting -> resets is_drag_over = false without dropping.
        vcx.simulate_event(FileDropEvent::Exited);
        vcx.run_until_parked();
        assert!(!drop_state.read_with(&vcx, |s, _| s.is_drag_over));
        assert_eq!(drop_state.read_with(&vcx, |s, _| s.drop_count), 0);

        // 3. Simulate drag entering + pending move + submit -> records normalized paths.
        vcx.simulate_event(FileDropEvent::Entered {
            position: drop_pt,
            paths: external,
        });
        vcx.simulate_event(FileDropEvent::Pending { position: drop_pt });
        vcx.simulate_event(FileDropEvent::Submit { position: drop_pt });
        vcx.run_until_parked();

        drop_state.read_with(&vcx, |state, _| {
            assert!(!state.is_drag_over);
            assert_eq!(state.drop_count, 1);
            assert_eq!(state.last_drop_source, "ole_external_paths");
            #[cfg(target_os = "windows")]
            assert_eq!(
                state.dropped_paths,
                vec![
                    file_a.clone(),
                    PathBuf::from(r"C:\ComfyView\테스트\sample.webp")
                ]
            );
            #[cfg(not(target_os = "windows"))]
            assert_eq!(
                state.dropped_paths,
                vec![file_a.clone(), virtual_path.clone()]
            );
        });
    }

    #[gpui_kit::test]
    fn extract_win32_hwnd_returns_error_on_headless_test_window(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let window_handle = cx.open_window(size(px(320.), px(240.)), |_window, cx| {
            let drop_state = cx.new(|_| DropZoneState::default());
            DropZoneTestView { drop_state }
        });

        let mut vcx = VisualTestContext::from_window(window_handle.into(), cx);
        vcx.update(|window, _cx| {
            assert!(extract_win32_hwnd(window).is_err());
            assert!(Win32WindowParent::from_window(window).is_err());
        });
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn normalize_dropped_paths_deduplicates_case_insensitively_on_windows() {
        let inputs = vec![
            PathBuf::from(r"C:\ComfyView\Test.png"),
            PathBuf::from(r"c:\comfyview\test.png"),
            PathBuf::from("c:/comfyview/TEST.PNG"),
            PathBuf::from(r"C:\ComfyView\Other.png"),
        ];
        let normalized = normalize_dropped_paths(&inputs);
        assert_eq!(
            normalized,
            vec![
                PathBuf::from(r"C:\ComfyView\Test.png"),
                PathBuf::from(r"C:\ComfyView\Other.png"),
            ]
        );
    }
}
