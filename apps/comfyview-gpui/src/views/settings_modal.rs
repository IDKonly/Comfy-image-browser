//! `SettingsModal` with full React/Rust parity (`SettingsModal.tsx` + `NasSettings.tsx`):
//! `Library Folders`, `Image Cache Range`, `Metadata Reading`, `Content Filter (NSFW)`,
//! `Mobile Connectivity`, `NAS Server`, `Keyboard Shortcuts`, and `Database Management`.

use std::cell::Cell;
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use comfy_core::folder_index::index_folder_impl;
use comfy_core::metadata;
use comfy_core::nas_assist;
use comfy_core::nas_client::{self, validate_nas_url, NasConfig};
use comfy_core::nsfw::default_nsfw_tags;
use comfy_core::paths::normalize_folder_scope;
use comfy_core::secrets::SecretStore;
use comfy_core::settings::{AppSettings, SettingsStore};
use gpui_kit::assets::IconName as AssetIconName;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, rgba, App, AppContext as _, Context, Entity, FocusHandle, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, Keystroke, ParentElement, Styled, Subscription,
    Window,
};
use mobile_core::{get_local_ip, Auth, MobileServerStatus};

use crate::app_state::{
    bidi_ltr_path, normalize_key_to_gpui, ShortcutSlot, ShortcutsConfig, ToastLevel,
    SHORTCUT_PRIORITY,
};
use crate::ime::is_win32_imm_composing;
use crate::mobile_host;
use crate::startup::CoreServices;
use crate::theme;
use crate::tokio_bridge::AppTokioRuntime;
use crate::views::{dialogs, ActionSink, ShellViewAction};
use crate::win32_shell::{self, Win32WindowParent};

/// Keys that must never be captured as viewer shortcuts (mirroring `SettingsModal.tsx::UNASSIGNABLE`).
pub const UNASSIGNABLE_KEYS: &[&str] = &[
    "tab",
    "escape",
    "esc",
    "enter",
    "return",
    "backspace",
    "shift",
    "control",
    "ctrl",
    "alt",
    "meta",
    "super",
    "capslock",
    "contextmenu",
    "unidentified",
    "process",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    MobileAndFilter,
    Nas,
}

impl SettingsTab {
    pub const ALL: [SettingsTab; 3] = [
        SettingsTab::General,
        SettingsTab::MobileAndFilter,
        SettingsTab::Nas,
    ];

    pub fn index(self) -> usize {
        match self {
            SettingsTab::General => 0,
            SettingsTab::MobileAndFilter => 1,
            SettingsTab::Nas => 2,
        }
    }

    pub fn from_index(ix: usize) -> Self {
        match ix {
            1 => SettingsTab::MobileAndFilter,
            2 => SettingsTab::Nas,
            _ => SettingsTab::General,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SettingsTab::General => "General & Shortcuts",
            SettingsTab::MobileAndFilter => "Mobile & NSFW",
            SettingsTab::Nas => "NAS Server",
        }
    }
}

/// Validate a mobile HTTP server port string (`1..=65535`).
pub fn validate_mobile_port(raw: &str) -> Result<u16, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Port cannot be empty (must be 1–65535)".to_string());
    }
    let parsed: u32 = trimmed
        .parse()
        .map_err(|_| format!("\"{trimmed}\" is not a valid port number (1–65535)"))?;
    if parsed == 0 || parsed > 65535 {
        return Err(format!("\"{trimmed}\" is out of range (1–65535)"));
    }
    Ok(parsed as u16)
}

/// Parse comma-separated NSFW keywords into lowercase deduplicated tags (preserving order).
pub fn parse_nsfw_tags(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for seg in raw.split(',') {
        let tag = seg.trim().to_lowercase();
        if !tag.is_empty() && seen.insert(tag.clone()) {
            out.push(tag);
        }
    }
    out
}

/// Compute the displayed Mobile Connectivity URL (`http://localhost:<port>` or `http://<localIp>:<port>`).
pub fn format_mobile_access_url(local_only: bool, local_ip: Option<&str>, port: u16) -> String {
    if local_only {
        format!("http://localhost:{port}")
    } else {
        match local_ip {
            Some(ip) if !ip.trim().is_empty() => format!("http://{}:{port}", ip.trim()),
            _ => format!("http://unavailable:{port}"),
        }
    }
}

/// True when the mobile server is exposed on LAN without a password set.
pub fn should_show_open_network_warning(
    mobile_enabled: bool,
    local_only: bool,
    password_set: bool,
) -> bool {
    mobile_enabled && !local_only && !password_set
}

/// Tidy a [`NasConfig`] (`NasSettings.tsx::tidy`), preserving token whitespace trimming and normalizing slashes.
pub fn tidy_nas_config(cfg: &NasConfig) -> NasConfig {
    NasConfig {
        url: cfg.url.trim().trim_end_matches('/').to_string(),
        token: cfg.token.trim().to_string(),
        local_root: normalize_folder_scope(cfg.local_root.trim()),
        remote_root: normalize_folder_scope(cfg.remote_root.trim()),
    }
}

/// Validate a NAS server form (`http://`/`https://` URL + paired `local_root` & `remote_root`).
pub fn validate_nas_form(form: &NasConfig) -> Result<NasConfig, String> {
    let tidied = tidy_nas_config(form);
    let url = validate_nas_url(&tidied.url)?;
    let has_local = !tidied.local_root.is_empty();
    let has_remote = !tidied.remote_root.is_empty();
    if has_local != has_remote {
        return Err("Set both folders of the mapping, or neither".to_string());
    }
    Ok(NasConfig {
        url,
        token: tidied.token,
        local_root: tidied.local_root,
        remote_root: tidied.remote_root,
    })
}

/// True when the NAS form differs from the last saved NAS config.
pub fn is_nas_form_dirty(current: &NasConfig, saved: &NasConfig) -> bool {
    let a = tidy_nas_config(current);
    let b = tidy_nas_config(saved);
    a != b
}

/// Save or remove the mobile feed password exclusively in [`SecretStore`] (and update live [`Auth`]).
pub fn save_mobile_password_to_store(
    secrets: &SecretStore,
    auth: Option<&Auth>,
    password: &str,
) -> Result<(), String> {
    if let Some(auth) = auth {
        auth.set_in_store(secrets, password)
    } else {
        secrets.set_mobile_password(password)
    }
}

/// Validate and persist [`NasConfig`] using [`nas_client::save_config`] (non-secret fields in
/// `settings.json`, token exclusively in [`SecretStore`]).
pub fn save_nas_config_to_store(
    settings: &SettingsStore,
    secrets: &SecretStore,
    config: &NasConfig,
) -> Result<NasConfig, String> {
    let validated = validate_nas_form(config)?;
    nas_client::save_config(settings, secrets, validated.clone())?;
    Ok(validated)
}

/// Deduplicated folder insertion (`normFolder` case-insensitive) matching `SettingsModal.tsx`.
pub fn add_authorized_folder_dedup(folders: &mut Vec<String>, candidate: &str) -> Option<String> {
    let norm = normalize_folder_scope(candidate);
    if norm.is_empty() {
        return None;
    }
    let key = norm.to_lowercase();
    if folders
        .iter()
        .any(|f| normalize_folder_scope(f).to_lowercase() == key)
    {
        return None;
    }
    folders.push(norm.clone());
    Some(norm)
}

/// Display label for a stored shortcut key (`" "` -> `"Space"`).
pub fn shortcut_display_label(key: &str) -> String {
    if key == " " {
        "Space".to_string()
    } else {
        key.to_string()
    }
}

/// Returns `true` when `key` is an unassignable navigation/modifier/IME key.
pub fn is_unassignable_shortcut_key(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    UNASSIGNABLE_KEYS.contains(&lower.as_str())
}

/// Validate and normalize a captured shortcut keystroke, rejecting IME `'Process'`, active
/// composition, modified chords (`Ctrl`/`Alt`/`Meta`), and `UNASSIGNABLE` keys.
pub fn capture_shortcut_key(
    key: &str,
    is_composing: bool,
    has_ctrl_alt_meta: bool,
) -> Option<String> {
    if is_composing || has_ctrl_alt_meta {
        return None;
    }
    if key == " " {
        return Some(" ".to_string());
    }
    let trimmed = key.trim();
    if trimmed.is_empty() || is_unassignable_shortcut_key(trimmed) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let canonical = match lower.as_str() {
        "space" | "spacebar" => " ".to_string(),
        "right" | "arrowright" => "ArrowRight".to_string(),
        "left" | "arrowleft" => "ArrowLeft".to_string(),
        "up" | "arrowup" => "ArrowUp".to_string(),
        "down" | "arrowdown" => "ArrowDown".to_string(),
        "delete" | "del" => "Delete".to_string(),
        _ => {
            normalize_key_to_gpui(trimmed)?;
            lower
        }
    };
    Some(canonical)
}

pub fn capture_shortcut_keystroke(keystroke: &Keystroke, is_composing: bool) -> Option<String> {
    let m = &keystroke.modifiers;
    capture_shortcut_key(
        &keystroke.key,
        is_composing,
        m.control || m.alt || m.platform,
    )
}

/// Build the 10 ordered shortcut rows with display labels and conflict / `'r'`-shadow hints.
pub fn shortcut_rows(shortcuts: &ShortcutsConfig) -> Vec<(ShortcutSlot, String, Option<String>)> {
    let notes = shortcuts.analyze_conflicts();
    SHORTCUT_PRIORITY
        .iter()
        .map(|&slot| {
            let key_label = shortcut_display_label(shortcuts.get(slot));
            let note = notes.get(&slot).cloned();
            (slot, key_label, note)
        })
        .collect()
}

/// Optional host hooks supplied by Wave 3 `main.rs` when opening [`SettingsModal`].
#[derive(Default)]
pub struct SettingsModalOptions {
    pub tokio_rt: Option<Arc<AppTokioRuntime>>,
    pub mobile_status_tx: Option<async_channel::Sender<MobileServerStatus>>,
    pub mobile_server_error: Option<String>,
    pub auto_classify_on_scan: bool,
    pub on_auto_classify_on_scan_change: Option<crate::views::BoolWindowCallback>,
    pub ime_active_flag: Option<Arc<AtomicBool>>,
    pub hwnd: Option<isize>,
}

pub struct SettingsModalController {
    services: Arc<CoreServices>,
    sink: ActionSink,
    tokio_rt: Option<Arc<AppTokioRuntime>>,
    mobile_status_tx: Option<async_channel::Sender<MobileServerStatus>>,
    on_auto_classify_change: Option<crate::views::BoolWindowCallback>,
    ime_active_flag: Option<Arc<AtomicBool>>,
    hwnd: Option<isize>,

    active_tab: SettingsTab,
    draft: AppSettings,
    shortcuts: ShortcutsConfig,
    auto_classify_on_scan: bool,

    // Mobile state
    local_ip: Option<String>,
    mobile_password_set: bool,
    sync_error: Option<String>,
    mobile_server_error: Option<String>,

    // NAS state
    nas_form: NasConfig,
    nas_saved: NasConfig,
    nas_roots: Vec<String>,
    nas_testing: bool,
    nas_status: Option<(bool, String)>,

    // Library / Shortcuts state
    syncing_folders: bool,
    capturing_shortcut: Option<ShortcutSlot>,
    focus_handle: FocusHandle,

    // Persistent child entities created ONCE before `window.open_dialog`
    cache_slider: Entity<SliderState>,
    nsfw_textarea: Entity<TextareaState>,
    port_input: Entity<InputState>,
    mobile_password_input: Entity<InputState>,
    nas_url_input: Entity<InputState>,
    nas_token_input: Entity<InputState>,
    nas_local_root_input: Entity<InputState>,
    nas_remote_root_input: Entity<InputState>,
    nas_remote_root_select: Entity<SelectState<SearchableVec<String>>>,

    _subs: Vec<Subscription>,
}

impl SettingsModalController {
    fn new(
        services: Arc<CoreServices>,
        sink: ActionSink,
        opts: SettingsModalOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let draft = services.settings.get();
        let shortcuts = ShortcutsConfig::from_core(&draft.viewer.shortcuts);
        let nas_saved = tidy_nas_config(&nas_client::load_config());
        let nas_form = nas_saved.clone();
        let mobile_password_set = services
            .secrets
            .get_mobile_password()
            .ok()
            .flatten()
            .is_some();
        let local_ip = get_local_ip().map(|ip| ip.to_string());

        let cache_val = (draft.viewer.image_cache_size as f32).clamp(1.0, 20.0);
        let cache_slider = cx.new(|_| {
            SliderState::new()
                .min(1.0)
                .max(20.0)
                .step(1.0)
                .default_value(SliderValue::Single(cache_val))
        });
        let nsfw_initial = draft.mobile_server.nsfw_tags.join(", ");
        let nsfw_textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .placeholder("sex, nipple, penis, pussy, ...")
                .default_value(nsfw_initial)
        });
        let port_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("4882")
                .default_value(draft.mobile_server.port.to_string())
        });
        let mobile_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(if mobile_password_set {
                    "New password"
                } else {
                    "Password for phones"
                })
        });
        let nas_url_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("http://192.168.50.48:4882")
                .default_value(nas_form.url.clone())
        });
        let nas_token_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("FEED_PASSWORD on the server")
                .default_value(nas_form.token.clone())
        });
        let nas_local_root_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Z:/home/Photos/comfy")
                .default_value(nas_form.local_root.clone())
        });
        let nas_remote_root_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("/images (Test connection lists them)")
                .default_value(nas_form.remote_root.clone())
        });
        let initial_remote_choices = if nas_form.remote_root.is_empty() {
            Vec::new()
        } else {
            vec![nas_form.remote_root.clone()]
        };
        let nas_remote_root_select = cx.new(|cx| {
            SelectState::new(SearchableVec::new(initial_remote_choices), None, window, cx)
        });
        if !nas_form.remote_root.is_empty() {
            let val = nas_form.remote_root.clone();
            nas_remote_root_select.update(cx, |s, cx| s.set_selected_value(&val, window, cx));
        }

        let mut subs = Vec::new();
        subs.push(
            cx.subscribe(&cache_slider, |this: &mut Self, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    let n = (val.start().round() as usize).clamp(1, 20);
                    this.draft.viewer.image_cache_size = n;
                    cx.notify();
                }
            }),
        );
        subs.push(cx.subscribe(
            &nas_remote_root_select,
            |this: &mut Self, _, ev: &SelectEvent<SearchableVec<String>>, cx| {
                let SelectEvent::Confirm(val) = ev;
                this.nas_form.remote_root = val.clone().unwrap_or_default();
                cx.notify();
            },
        ));

        Self {
            services,
            sink,
            tokio_rt: opts.tokio_rt,
            mobile_status_tx: opts.mobile_status_tx,
            on_auto_classify_change: opts.on_auto_classify_on_scan_change,
            ime_active_flag: opts.ime_active_flag,
            hwnd: opts.hwnd,
            active_tab: SettingsTab::General,
            draft,
            shortcuts,
            auto_classify_on_scan: opts.auto_classify_on_scan,
            local_ip,
            mobile_password_set,
            sync_error: None,
            mobile_server_error: opts.mobile_server_error,
            nas_form,
            nas_saved,
            nas_roots: Vec::new(),
            nas_testing: false,
            nas_status: None,
            syncing_folders: false,
            capturing_shortcut: None,
            focus_handle: cx.focus_handle(),
            cache_slider,
            nsfw_textarea,
            port_input,
            mobile_password_input,
            nas_url_input,
            nas_token_input,
            nas_local_root_input,
            nas_remote_root_input,
            nas_remote_root_select,
            _subs: subs,
        }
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

    fn sync_nas_inputs_into_form(&mut self, cx: &App) {
        self.nas_form.url = self.nas_url_input.read(cx).value().to_string();
        self.nas_form.token = self.nas_token_input.read(cx).value().to_string();
        self.nas_form.local_root = self.nas_local_root_input.read(cx).value().to_string();
        if self.nas_roots.is_empty() {
            self.nas_form.remote_root = self.nas_remote_root_input.read(cx).value().to_string();
        } else {
            self.nas_form.remote_root = self
                .nas_remote_root_select
                .read(cx)
                .selected_value()
                .cloned()
                .unwrap_or_default();
        }
    }

    fn commit_nsfw_tags(&mut self, window: &mut Window, cx: &mut App) {
        let raw = self.nsfw_textarea.read(cx).value().to_string();
        let parsed = parse_nsfw_tags(&raw);
        let formatted = parsed.join(", ");
        self.draft.mobile_server.nsfw_tags = parsed;
        self.nsfw_textarea.update(cx, |s, cx| {
            s.set_value(formatted, window, cx);
        });
    }

    fn commit_port(&mut self, window: &mut Window, cx: &mut App) -> bool {
        let raw = self.port_input.read(cx).value().to_string();
        match validate_mobile_port(&raw) {
            Ok(port) => {
                self.draft.mobile_server.port = port;
                self.port_input
                    .update(cx, |s, cx| s.set_value(port.to_string(), window, cx));
                true
            }
            Err(err) => {
                let current = self.draft.mobile_server.port;
                self.port_input
                    .update(cx, |s, cx| s.set_value(current.to_string(), window, cx));
                self.emit_toast(
                    format!("{err}; keeping {current}"),
                    ToastLevel::Error,
                    window,
                    cx,
                );
                false
            }
        }
    }

    fn persist_non_secret_settings(
        &mut self,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<(), String> {
        self.draft.viewer.shortcuts = self.shortcuts.to_core();
        metadata::set_graph_metadata_fallback(self.draft.viewer.graph_metadata_fallback);
        // Preserve any `last_folder`, `session`, and `migrated_sources` written externally
        // (e.g., concurrent folder scans or one-time migrations), while keeping `delete_local` from draft.
        let latest = self.services.settings.get();
        let mut next = self.draft.clone();
        next.nas.url = latest.nas.url;
        next.nas.local_root = latest.nas.local_root;
        next.nas.remote_root = latest.nas.remote_root;
        next.nas.last_folder = latest.nas.last_folder;
        next.session = latest.session;
        next.migrated_sources = latest.migrated_sources;

        let saved = self.services.settings.update(next.clone())?;
        if let Some(rt) = &self.tokio_rt {
            let _ = mobile_host::start_or_update_mobile_server(
                rt,
                Arc::clone(&self.services.mobile_controller),
                saved.mobile_server.clone(),
                mobile_host::effective_mobile_recents(&saved),
                Arc::clone(&self.services.mobile_auth),
                self.mobile_status_tx.clone(),
            );
        }
        (self.sink)(
            ShellViewAction::SaveSettings {
                settings: Box::new(saved),
                mobile_password: None,
                nas_token: None,
            },
            window,
            cx,
        );
        Ok(())
    }

    fn save_nas(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.sync_nas_inputs_into_form(cx);
        match save_nas_config_to_store(
            &self.services.settings,
            &self.services.secrets,
            &self.nas_form,
        ) {
            Ok(saved) => {
                self.nas_saved = saved.clone();
                self.nas_form = saved.clone();
                self.draft.nas.url = saved.url.clone();
                self.draft.nas.local_root = saved.local_root.clone();
                self.draft.nas.remote_root = saved.remote_root.clone();
                self.nas_url_input
                    .update(cx, |s, cx| s.set_value(saved.url, window, cx));
                self.nas_local_root_input
                    .update(cx, |s, cx| s.set_value(saved.local_root, window, cx));
                self.nas_remote_root_input
                    .update(cx, |s, cx| s.set_value(saved.remote_root, window, cx));
                self.emit_toast("NAS settings saved", ToastLevel::Success, window, cx);
                cx.notify();
                true
            }
            Err(err) => {
                self.emit_toast(err, ToastLevel::Error, window, cx);
                false
            }
        }
    }

    fn save_mobile_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pw = self.mobile_password_input.read(cx).value().to_string();
        if pw.is_empty() {
            return;
        }
        match save_mobile_password_to_store(
            &self.services.secrets,
            Some(&self.services.mobile_auth),
            &pw,
        ) {
            Ok(()) => {
                self.mobile_password_set = true;
                self.mobile_password_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.emit_toast(
                    "Mobile password saved — phones sign in once with it",
                    ToastLevel::Success,
                    window,
                    cx,
                );
                cx.notify();
            }
            Err(err) => {
                self.emit_toast(
                    format!("Could not save the password: {err}"),
                    ToastLevel::Error,
                    window,
                    cx,
                );
            }
        }
    }

    fn confirm_remove_mobile_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entity = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let entity_ok = entity.clone();
            alert
                .confirm()
                .centered()
                .width(px(420.))
                .title("Remove Mobile Password")
                .description(
                    "Remove the mobile password? The server is then open to anyone who can reach it.",
                )
                .ok_text("Remove")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("Cancel")
                .on_ok(move |_, window, cx| {
                    let _ = entity_ok.update(cx, |this, cx| {
                        match save_mobile_password_to_store(
                            &this.services.secrets,
                            Some(&this.services.mobile_auth),
                            "",
                        ) {
                            Ok(()) => {
                                this.mobile_password_set = false;
                                this.emit_toast("Mobile password removed", ToastLevel::Info, window, cx);
                                cx.notify();
                            }
                            Err(err) => {
                                this.emit_toast(
                                    format!("Could not remove the password: {err}"),
                                    ToastLevel::Error,
                                    window,
                                    cx,
                                );
                            }
                        }
                    });
                    true
                })
        });
    }

    fn force_sync_mobile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_nsfw_tags(window, cx);
        if !self.commit_port(window, cx) {
            return;
        }
        self.sync_error = None;
        self.mobile_server_error = None;

        let Some(rt) = &self.tokio_rt else {
            self.emit_toast("Tokio runtime unavailable", ToastLevel::Error, window, cx);
            return;
        };

        let mobile_settings = self.draft.mobile_server.clone();
        let recents = mobile_host::effective_mobile_recents(&self.draft);
        let controller = Arc::clone(&self.services.mobile_controller);
        let auth = Arc::clone(&self.services.mobile_auth);
        let status_tx = self.mobile_status_tx.clone();
        let weak = cx.entity().downgrade();
        let sink = Rc::clone(&self.sink);

        if let Ok(join) = mobile_host::start_or_update_mobile_server(
            rt,
            controller,
            mobile_settings,
            recents,
            auth,
            status_tx,
        ) {
            cx.spawn_in(window, async move |_, cx| {
                let res = join.await;
                let _ = cx.update(|window, cx| {
                    let (msg, level, err_opt) = match res {
                        Ok(Ok(status)) => {
                            if let Some(err) = status.last_error {
                                (format!("Sync failed: {err}"), ToastLevel::Error, Some(err))
                            } else {
                                ("Manual sync success".to_string(), ToastLevel::Success, None)
                            }
                        }
                        Ok(Err(err)) => {
                            (format!("Sync failed: {err}"), ToastLevel::Error, Some(err))
                        }
                        Err(err) => (
                            format!("Sync failed: {err}"),
                            ToastLevel::Error,
                            Some(err.to_string()),
                        ),
                    };
                    let _ = weak.update(cx, |this, cx| {
                        this.sync_error = err_opt.clone();
                        this.mobile_server_error = err_opt;
                        cx.notify();
                    });
                    sink(
                        ShellViewAction::ShowToast {
                            message: msg,
                            level,
                        },
                        window,
                        cx,
                    );
                });
            })
            .detach();
        }
    }

    fn test_nas_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_nas_inputs_into_form(cx);
        if is_nas_form_dirty(&self.nas_form, &self.nas_saved) && !self.save_nas(window, cx) {
            return;
        }
        let Some(rt) = &self.tokio_rt else {
            self.nas_status = Some((false, "Async runtime unavailable".to_string()));
            cx.notify();
            return;
        };
        self.nas_testing = true;
        self.nas_status = None;
        cx.notify();

        let weak = cx.entity().downgrade();
        if let Ok(join) = rt.spawn_on_tokio(async move { nas_client::nas_roots().await }) {
            cx.spawn_in(window, async move |_, cx| {
                let res = join.await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.nas_testing = false;
                        match res {
                            Ok(Ok(roots)) => {
                                let joined = roots.join(", ");
                                this.nas_roots = roots.clone();
                                let mut choices = roots;
                                if !this.nas_form.remote_root.is_empty()
                                    && !choices.contains(&this.nas_form.remote_root)
                                {
                                    choices.push(this.nas_form.remote_root.clone());
                                }
                                let current_sel = this.nas_form.remote_root.clone();
                                this.nas_remote_root_select.update(cx, |sel, cx| {
                                    sel.set_items(SearchableVec::new(choices), window, cx);
                                    if !current_sel.is_empty() {
                                        sel.set_selected_value(&current_sel, window, cx);
                                    }
                                });
                                this.nas_status = Some((true, format!("Connected — {joined}")));
                            }
                            Ok(Err(err)) => {
                                this.nas_status = Some((false, err));
                            }
                            Err(err) => {
                                this.nas_status = Some((false, err.to_string()));
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        }
    }

    fn pick_authorized_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(parent) = Win32WindowParent::from_window(window) else {
            return;
        };
        let initial_dir = self
            .draft
            .mobile_server
            .authorized_folders
            .last()
            .cloned()
            .or_else(|| self.draft.session.folder_path.clone())
            .filter(|s| !s.trim().is_empty())
            .map(std::path::PathBuf::from);
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let picked = win32_shell::open_folder_dialog_with_parent_at(
                &parent,
                "Add Library Folder",
                initial_dir.as_deref(),
            )
            .await;
            let Some(path) = picked else {
                return;
            };
            let path_str = path.to_string_lossy().to_string();
            let _ = cx.update(|window, cx| {
                let added = weak
                    .update(cx, |this, cx| {
                        let res = add_authorized_folder_dedup(
                            &mut this.draft.mobile_server.authorized_folders,
                            &path_str,
                        );
                        cx.notify();
                        res
                    })
                    .ok()
                    .flatten();

                if let Some(folder) = added {
                    let _ = weak.update(cx, |this, cx| {
                        this.emit_toast(
                            format!("Indexing folder in background: {folder}"),
                            ToastLevel::Info,
                            window,
                            cx,
                        );
                        if let Some(rt) = &this.tokio_rt {
                            let db = Arc::clone(&this.services.db);
                            let folder_bg = folder.clone();
                            let weak2 = cx.entity().downgrade();
                            if let Ok(join) = rt.spawn_on_tokio(async move {
                                tokio::task::spawn_blocking(move || {
                                    index_folder_impl(&db, Path::new(&folder_bg), false)
                                })
                                .await
                                .map_err(|e| e.to_string())?
                            }) {
                                cx.spawn_in(window, async move |_, cx| {
                                    let res = join.await;
                                    let _ = cx.update(|window, cx| {
                                        let _ = weak2.update(cx, |this, cx| match res {
                                            Ok(Ok(_)) => this.emit_toast(
                                                format!(
                                                    "Successfully indexed library folder: {folder}"
                                                ),
                                                ToastLevel::Success,
                                                window,
                                                cx,
                                            ),
                                            Ok(Err(e)) => this.emit_toast(
                                                format!("Failed to index folder: {e}"),
                                                ToastLevel::Error,
                                                window,
                                                cx,
                                            ),
                                            Err(e) => this.emit_toast(
                                                format!("Failed to index folder: {e}"),
                                                ToastLevel::Error,
                                                window,
                                                cx,
                                            ),
                                        });
                                    });
                                })
                                .detach();
                            }
                        }
                    });
                }
            });
        })
        .detach();
    }

    fn pick_nas_local_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(parent) = Win32WindowParent::from_window(window) else {
            return;
        };
        let initial_dir = (!self.nas_form.local_root.trim().is_empty())
            .then(|| self.nas_form.local_root.clone())
            .or_else(|| self.draft.session.folder_path.clone())
            .filter(|s| !s.trim().is_empty())
            .map(std::path::PathBuf::from);
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let picked = win32_shell::open_folder_dialog_with_parent_at(
                &parent,
                "NAS folder on this PC",
                initial_dir.as_deref(),
            )
            .await;
            let Some(path) = picked else {
                return;
            };
            let norm = normalize_folder_scope(&path.to_string_lossy());
            let _ = cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.nas_form.local_root = norm.clone();
                    this.nas_local_root_input
                        .update(cx, |s, cx| s.set_value(norm, window, cx));
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn index_and_sync_library_folders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.syncing_folders {
            return;
        }
        let folders = self.draft.mobile_server.authorized_folders.clone();
        if folders.is_empty() {
            self.emit_toast(
                "No library folders yet — add them at the top of Settings.",
                ToastLevel::Info,
                window,
                cx,
            );
            return;
        }
        let Some(rt) = &self.tokio_rt else {
            self.emit_toast("Async runtime unavailable", ToastLevel::Error, window, cx);
            return;
        };
        self.syncing_folders = true;
        self.emit_toast(
            "Indexing all library folders...",
            ToastLevel::Info,
            window,
            cx,
        );
        cx.notify();

        let db = Arc::clone(&self.services.db);
        let weak = cx.entity().downgrade();
        if let Ok(join) = rt.spawn_on_tokio(async move {
            let mut results = Vec::with_capacity(folders.len());
            for folder in folders {
                let db_one = Arc::clone(&db);
                let f_one = folder.clone();
                let r = tokio::task::spawn_blocking(move || {
                    index_folder_impl(&db_one, Path::new(&f_one), false)
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|inner| inner);
                results.push((folder, r));
            }
            results
        }) {
            cx.spawn_in(window, async move |_, cx| {
                let res = join.await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.syncing_folders = false;
                        if let Ok(items) = res {
                            for (folder, r) in items {
                                match r {
                                    Ok(n) => this.emit_toast(
                                        format!("Finished indexing {folder} ({n} new/updated)"),
                                        ToastLevel::Success,
                                        window,
                                        cx,
                                    ),
                                    Err(e) => this.emit_toast(
                                        format!("Indexing failed for {folder}: {e}"),
                                        ToastLevel::Error,
                                        window,
                                        cx,
                                    ),
                                }
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        }
    }

    fn attempt_save_and_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.commit_nsfw_tags(window, cx);
        if !self.commit_port(window, cx) {
            return false;
        }
        self.sync_nas_inputs_into_form(cx);
        if is_nas_form_dirty(&self.nas_form, &self.nas_saved) {
            self.open_discard_nas_confirm(window, cx);
            return false;
        }
        if let Err(err) = self.persist_non_secret_settings(window, cx) {
            self.emit_toast(
                format!("Failed to save settings: {err}"),
                ToastLevel::Error,
                window,
                cx,
            );
            return false;
        }
        true
    }

    fn open_discard_nas_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let controller = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let controller_ok = controller.clone();
            alert
                .confirm()
                .centered()
                .width(px(420.))
                .title("Unsaved NAS Settings")
                .description("Discard unsaved NAS settings?")
                .ok_text("Discard")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("Keep Editing")
                .on_ok(move |_, window, cx| {
                    let _ = controller_ok.update(cx, |this, cx| {
                        let _ = this.persist_non_secret_settings(window, cx);
                    });
                    window.close_all_dialogs(cx);
                    true
                })
        });
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.capturing_shortcut else {
            return;
        };
        let imm_composing = self.hwnd.is_some_and(is_win32_imm_composing)
            || self
                .ime_active_flag
                .as_ref()
                .is_some_and(|f| f.load(Ordering::Acquire));

        let lower = event.keystroke.key.to_ascii_lowercase();
        if lower == "escape" {
            self.capturing_shortcut = None;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if lower == "tab" {
            self.capturing_shortcut = None;
            cx.notify();
            return;
        }
        if let Some(captured) = capture_shortcut_keystroke(&event.keystroke, imm_composing) {
            self.shortcuts.set(slot, captured);
            self.capturing_shortcut = None;
            cx.stop_propagation();
            cx.notify();
        } else {
            let _ = window;
        }
    }

    fn render_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = div()
            .id("settings-modal-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .flex()
            .flex_col()
            .gap_3();

        let tab_bar = TabBar::new("settings-tabs")
            .segmented()
            .selected_index(self.active_tab.index())
            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                this.active_tab = SettingsTab::from_index(*ix);
                this.capturing_shortcut = None;
                cx.notify();
            }))
            .children(SettingsTab::ALL.iter().map(|t| Tab::new().label(t.label())));

        let content = match self.active_tab {
            SettingsTab::General => self.render_general_tab(cx).into_any_element(),
            SettingsTab::MobileAndFilter => self.render_mobile_tab(cx).into_any_element(),
            SettingsTab::Nas => self.render_nas_tab(window, cx).into_any_element(),
        };

        root = root.child(tab_bar).child(
            div()
                .id("settings-tab-scroll")
                .max_h(px(500.))
                .overflow_y_scrollbar()
                .pr_2()
                .child(content),
        );
        root
    }

    fn render_general_tab(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let folders = self.draft.mobile_server.authorized_folders.clone();
        let cache_size = self.draft.viewer.image_cache_size;
        let graph_fallback = self.draft.viewer.graph_metadata_fallback;
        let auto_classify = self.auto_classify_on_scan;
        let syncing = self.syncing_folders;
        let shortcut_list = shortcut_rows(&self.shortcuts);
        let capturing = self.capturing_shortcut;

        let mut folder_list = div().flex().flex_col().gap_1p5();
        if folders.is_empty() {
            folder_list = folder_list.child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("No library folders yet — add the folders your images live in."),
            );
        } else {
            for (idx, folder) in folders.iter().enumerate() {
                let folder_rm = folder.clone();
                folder_list = folder_list.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .bg(rgb(theme::SOLID_BASE))
                        .border_1()
                        .border_color(rgba(theme::BORDER_SUBTLE))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_SECONDARY))
                                .truncate()
                                .child(bidi_ltr_path(folder)),
                        )
                        .child(
                            Button::new(("settings-rm-folder", idx))
                                .xsmall()
                                .ghost()
                                .icon(Icon::new(AssetIconName::Trash))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.draft
                                        .mobile_server
                                        .authorized_folders
                                        .retain(|f| f != &folder_rm);
                                    cx.notify();
                                })),
                        ),
                );
            }
        }

        let mut shortcuts_col = div().flex().flex_col().gap_2();
        for (slot, label, note) in shortcut_list {
            let is_capturing = capturing == Some(slot);
            let btn_label = if is_capturing {
                "Press key…".to_string()
            } else {
                label
            };
            let row = div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_SECONDARY))
                        .child(slot.label()),
                )
                .child(
                    Button::new(("shortcut-cap", slot as usize))
                        .small()
                        .with_variant(if is_capturing {
                            ButtonVariant::Primary
                        } else if note.is_some() {
                            ButtonVariant::Warning
                        } else {
                            ButtonVariant::Secondary
                        })
                        .w(px(136.))
                        .label(btn_label)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.capturing_shortcut = Some(slot);
                            this.focus_handle.focus(window, cx);
                            cx.notify();
                        })),
                );
            let mut block = div().flex().flex_col().gap_0p5().child(row);
            if let Some(note_text) = note {
                block = block.child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::ACCENT_AMBER_TEXT))
                        .child(note_text),
                );
            }
            shortcuts_col = shortcuts_col.child(block);
        }

        div()
            .flex()
            .flex_col()
            .gap_4()
            // Library Folders
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                                    .child("Library Folders"),
                            )
                            .child(
                                Button::new("settings-add-folder")
                                    .xsmall()
                                    .secondary()
                                    .icon(Icon::new(AssetIconName::Plus))
                                    .label("Add Folder")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_authorized_folder(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("Folders indexed as one library for similarity search, Danbooru search, Search Library Folders, and mobile sharing."),
                    )
                    .child(folder_list),
            )
            // Performance
            .child(
                div()
                    .pt_3()
                    .border_t_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                            .child("Performance"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_4()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme::TEXT_PRIMARY))
                                            .child("Image Cache Range"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme::TEXT_MUTED))
                                            .child("Number of images to pre-cache forward/backward (1–20)."),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .w(px(200.))
                                    .child(div().flex_1().child(Slider::new(&self.cache_slider)))
                                    .child(
                                        div()
                                            .w(px(28.))
                                            .text_xs()
                                            .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                                            .child(cache_size.to_string()),
                                    ),
                            ),
                    ),
            )
            // Metadata Reading
            .child(
                div()
                    .pt_3()
                    .border_t_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                            .child("Metadata Reading"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_4()
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme::TEXT_PRIMARY))
                                            .child("Read From Workflow Graph"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme::TEXT_MUTED))
                                            .child("Fallback to embedded ComfyUI graph when Image Saver metadata is missing."),
                                    ),
                            )
                            .child(
                                Switch::new("settings-graph-fallback")
                                    .checked(graph_fallback)
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.draft.viewer.graph_metadata_fallback = *checked;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_4()
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme::TEXT_PRIMARY))
                                            .child("Auto-classify on new folder scans"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme::TEXT_MUTED))
                                            .child("Automatically sort incoming images into matching subfolders on scan."),
                                    ),
                            )
                            .child(
                                Switch::new("settings-auto-classify-scan")
                                    .checked(auto_classify)
                                    .on_change(cx.listener(|this, checked: &bool, window, cx| {
                                        this.auto_classify_on_scan = *checked;
                                        if let Some(cb) = &this.on_auto_classify_change {
                                            cb(*checked, window, cx);
                                        }
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // Keyboard Shortcuts
            .child(
                div()
                    .pt_3()
                    .border_t_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                                    .child("Keyboard Shortcuts"),
                            )
                            .child(
                                Button::new("settings-reset-shortcuts")
                                    .xsmall()
                                    .ghost()
                                    .label("Reset Shortcuts to Default")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.shortcuts = ShortcutsConfig::default();
                                        this.capturing_shortcut = None;
                                        this.emit_toast(
                                            "Shortcuts Reset",
                                            ToastLevel::Info,
                                            window,
                                            cx,
                                        );
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("Click a button, then press a key. Esc cancels capture, Tab moves on."),
                    )
                    .child(shortcuts_col),
            )
            // Database Management
            .child(
                div()
                    .pt_3()
                    .border_t_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::ACCENT_RED_TEXT))
                            .child("Database Management"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("settings-sync-folders")
                                    .small()
                                    .secondary()
                                    .disabled(syncing)
                                    .label(if syncing {
                                        "Indexing Library Folders…"
                                    } else {
                                        "Index & Sync Library Folders"
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.index_and_sync_library_folders(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("settings-init-db")
                                    .small()
                                    .danger()
                                    .label("Initialize & Rebuild Database")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        dialogs::confirm_init_db(
                                            Arc::clone(&this.services),
                                            Rc::clone(&this.sink),
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            )
    }

    fn render_mobile_tab(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mob = &self.draft.mobile_server;
        let enabled = mob.enabled;
        let local_only = mob.local_only;
        let share_recent = mob.share_recent_folders.unwrap_or(true);
        let password_set = self.mobile_password_set;
        let has_pw_input = !self.mobile_password_input.read(cx).value().is_empty();
        let active_err = self
            .sync_error
            .as_ref()
            .or(self.mobile_server_error.as_ref())
            .cloned();
        let access_url = format_mobile_access_url(local_only, self.local_ip.as_deref(), mob.port);
        let show_open_warn = should_show_open_network_warning(enabled, local_only, password_set);

        let mut col = div()
            .flex()
            .flex_col()
            .gap_4()
            // Content Filter (NSFW)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::ACCENT_RED_TEXT))
                                    .child("Content Filter (NSFW)"),
                            )
                            .child(
                                Button::new("settings-reset-nsfw")
                                    .xsmall()
                                    .ghost()
                                    .label("Reset to default list")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let defaults = default_nsfw_tags();
                                        let joined = defaults.join(", ");
                                        this.draft.mobile_server.nsfw_tags = defaults;
                                        this.nsfw_textarea.update(cx, |s, cx| {
                                            s.set_value(joined, window, cx);
                                        });
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("Comma-separated keywords used by Move NSFW and mobile SFW mode (lowercased & deduped on commit)."),
                    )
                    .child(Textarea::new(&self.nsfw_textarea).h(px(88.))),
            )
            // Mobile Connectivity
            .child(
                div()
                    .pt_3()
                    .border_t_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                            .child("Mobile Connectivity"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child("Enable Server"),
                            )
                            .child(
                                Switch::new("settings-mobile-enabled")
                                    .checked(enabled)
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.draft.mobile_server.enabled = *checked;
                                        if !*checked {
                                            this.sync_error = None;
                                            this.mobile_server_error = None;
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_4()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                    .child("Port (1–65535)"),
                            )
                            .child(div().w(px(120.)).child(Input::new(&self.port_input))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme::TEXT_PRIMARY))
                                            .child("Restrict to this PC"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme::TEXT_MUTED))
                                            .child("Only allow access from localhost."),
                                    ),
                            )
                            .child(
                                Switch::new("settings-mobile-local-only")
                                    .checked(local_only)
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.draft.mobile_server.local_only = *checked;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        Checkbox::new("settings-mobile-share-recents")
                            .checked(share_recent)
                            .label("Share recent folders")
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.draft.mobile_server.share_recent_folders = Some(*checked);
                                cx.notify();
                            })),
                    )
                    // Password row
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme::TEXT_SECONDARY))
                                            .child("Password (OS Keychain)"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(if password_set {
                                                rgb(theme::ACCENT_EMERALD_TEXT)
                                            } else {
                                                rgb(theme::TEXT_MUTED)
                                            })
                                            .child(if password_set { "Set" } else { "None" }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .child(Input::new(&self.mobile_password_input).mask_toggle()),
                                    )
                                    .child(
                                        Button::new("settings-mobile-pw-save")
                                            .small()
                                            .secondary()
                                            .disabled(!has_pw_input)
                                            .label("Save")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.save_mobile_password(window, cx);
                                            })),
                                    )
                                    .when(password_set, |this| {
                                        this.child(
                                            Button::new("settings-mobile-pw-remove")
                                                .small()
                                                .danger()
                                                .label("Remove")
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.confirm_remove_mobile_password(window, cx);
                                                })),
                                        )
                                    }),
                            ),
                    ),
            );

        if show_open_warn {
            col = col.child(
                div()
                    .p_2p5()
                    .rounded_md()
                    .bg(rgb(theme::TINT_WARN))
                    .border_1()
                    .border_color(rgb(theme::ACCENT_AMBER))
                    .text_xs()
                    .text_color(rgb(theme::ACCENT_AMBER_TEXT))
                    .child("Open to the network without a password: anyone who can reach this PC can browse and trash images. Set a password."),
            );
        }

        if enabled {
            let mut url_box = div()
                .p_3()
                .rounded_lg()
                .bg(rgb(theme::TINT_INFO))
                .border_1()
                .border_color(rgba(theme::BORDER_DEFAULT))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                                .child("Access URL"),
                        )
                        .child(
                            Button::new("settings-mobile-force-sync")
                                .xsmall()
                                .ghost()
                                .label("Force Sync")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.force_sync_mobile(window, cx);
                                })),
                        ),
                );
            if let Some(err) = active_err {
                url_box = url_box.child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::ACCENT_RED_TEXT))
                        .child(err),
                );
            } else {
                url_box = url_box.child(
                    div()
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .bg(rgb(theme::SOLID_BASE))
                        .text_xs()
                        .text_color(rgb(theme::TEXT_PRIMARY))
                        .child(access_url),
                );
            }
            col = col.child(url_box);
        }

        col
    }

    fn render_nas_tab(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_nas_inputs_into_form(cx);
        let dirty = is_nas_form_dirty(&self.nas_form, &self.nas_saved);
        let has_roots = !self.nas_roots.is_empty();
        let has_url = !self.nas_form.url.trim().is_empty();
        let testing = self.nas_testing;
        let delete_local = self.draft.nas.delete_local;
        let status = self.nas_status.clone();

        let mut col = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                    .child("NAS Server (nas-feed)"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("Address and folder mapping live in settings.json; the password token is stored exclusively in OS Keychain."),
            )
            // Address
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .w(px(170.))
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child("Address"),
                    )
                    .child(div().flex_1().child(Input::new(&self.nas_url_input))),
            )
            // Password
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .w(px(170.))
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child("Password"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.nas_token_input).mask_toggle()),
                    ),
            )
            // NAS folder on this PC
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .w(px(170.))
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child("NAS folder on this PC"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.nas_local_root_input)))
                            .child(
                                Button::new("settings-nas-browse")
                                    .small()
                                    .secondary()
                                    .icon(Icon::new(AssetIconName::FolderOpen))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_nas_local_root(window, cx);
                                    })),
                            ),
                    ),
            )
            // Same folder on the server
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .w(px(170.))
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child("Same folder on the server"),
                    )
                    .child(div().flex_1().child(if has_roots {
                        Select::new(&self.nas_remote_root_select)
                            .placeholder("(none)")
                            .cleanable(true)
                            .into_any_element()
                    } else {
                        Input::new(&self.nas_remote_root_input).into_any_element()
                    })),
            )
            // Delete local after upload
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pt_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child("Delete local after upload (default in Move to NAS)"),
                    )
                    .child(
                        Switch::new("settings-nas-delete-local")
                            .checked(delete_local)
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.draft.nas.delete_local = *checked;
                                cx.notify();
                            })),
                    ),
            )
            // Action buttons
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .pt_2()
                    .child(
                        Button::new("settings-nas-forget")
                            .small()
                            .ghost()
                            .label("Forget mapping")
                            .on_click(cx.listener(|this, _, window, cx| {
                                nas_assist::forget_mapping();
                                this.nas_form.local_root.clear();
                                this.nas_form.remote_root.clear();
                                this.nas_local_root_input
                                    .update(cx, |s, cx| s.set_value("", window, cx));
                                this.nas_remote_root_input
                                    .update(cx, |s, cx| s.set_value("", window, cx));
                                (this.sink)(ShellViewAction::ForgetNasMapping, window, cx);
                                this.emit_toast(
                                    "Cleared cached NAS folder mapping",
                                    ToastLevel::Info,
                                    window,
                                    cx,
                                );
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(dirty, |this| {
                                this.child(
                                    Button::new("settings-nas-save")
                                        .small()
                                        .secondary()
                                        .label("Save")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.save_nas(window, cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("settings-nas-test")
                                    .small()
                                    .primary()
                                    .disabled(testing || !has_url)
                                    .label(if testing {
                                        "Testing…"
                                    } else {
                                        "Test connection"
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.test_nas_connection(window, cx);
                                    })),
                            ),
                    ),
            );

        if let Some((ok, text)) = status {
            col = col.child(
                div()
                    .text_xs()
                    .text_color(if ok {
                        rgb(theme::ACCENT_EMERALD_TEXT)
                    } else {
                        rgb(theme::ACCENT_RED_TEXT)
                    })
                    .child(text),
            );
        }
        col
    }
}

/// Open the GPUI `SettingsModal` using `window.open_dialog`.
///
/// All child `InputState`, `TextareaState`, `SelectState`, and `SliderState` entities live on
/// [`SettingsModalController`] and are constructed ONCE before `window.open_dialog` is invoked.
pub fn open_settings_modal(
    services: Arc<CoreServices>,
    sink: ActionSink,
    opts: SettingsModalOptions,
    window: &mut Window,
    cx: &mut App,
) -> Entity<SettingsModalController> {
    let controller = cx.new(|cx| SettingsModalController::new(services, sink, opts, window, cx));
    let initial_focus = Cell::new(true);

    let ctrl_for_dialog = controller.clone();
    window.open_dialog(cx, move |dialog, window, cx| {
        if initial_focus.replace(false) {
            let fh = ctrl_for_dialog.read(cx).focus_handle.clone();
            fh.focus(window, cx);
        }
        let body = ctrl_for_dialog.update(cx, |this, cx| this.render_body(window, cx));
        let ctrl_ok = ctrl_for_dialog.clone();
        let ctrl_cancel = ctrl_for_dialog.clone();

        dialog
            .title("Settings")
            .w(px(720.))
            .centered()
            .close_button(true)
            .overlay_closable(false)
            .on_ok(move |_, window, cx| {
                ctrl_ok.update(cx, |this, cx| this.attempt_save_and_close(window, cx))
            })
            .on_cancel(move |_, window, cx| {
                ctrl_cancel.update(cx, |this, cx| this.attempt_save_and_close(window, cx))
            })
            .child(body)
            .footer(
                DialogFooter::new()
                    .child(DialogClose::new().trigger(|b| b.label("Cancel")))
                    .child({
                        let ctrl_save = ctrl_for_dialog.clone();
                        Button::new("settings-save-close")
                            .primary()
                            .label("Save & Close")
                            .on_click(move |_, window, cx| {
                                let can_close = ctrl_save
                                    .update(cx, |this, cx| this.attempt_save_and_close(window, cx));
                                if can_close {
                                    window.close_dialog(cx);
                                }
                            })
                    }),
            )
    });

    controller
}

#[cfg(test)]
mod tests {
    use super::*;
    use comfy_core::secrets::{MemoryKeyringBackend, ENTRY_MOBILE_PASSWORD, ENTRY_NAS_TOKEN};
    use tempfile::tempdir;

    #[test]
    fn dialog_settings_mobile_port_validation_rejects_zero_and_overflow() {
        assert_eq!(validate_mobile_port("1").unwrap(), 1);
        assert_eq!(validate_mobile_port("4882").unwrap(), 4882);
        assert_eq!(validate_mobile_port(" 65535 ").unwrap(), 65535);
        assert!(validate_mobile_port("0").is_err());
        assert!(validate_mobile_port("65536").is_err());
        assert!(validate_mobile_port("-1").is_err());
        assert!(validate_mobile_port("abc").is_err());
        assert!(validate_mobile_port("   ").is_err());
    }

    #[test]
    fn dialog_settings_nas_url_paired_mapping_and_dirty_check() {
        // Invalid URL scheme rejected
        let bad_url = NasConfig {
            url: "ftp://nas.local:21".into(),
            token: "".into(),
            local_root: "".into(),
            remote_root: "".into(),
        };
        assert!(validate_nas_form(&bad_url).is_err());

        // Paired local_root / remote_root validation
        let only_local = NasConfig {
            url: "http://192.168.1.50:4882".into(),
            token: "".into(),
            local_root: "Z:/pics".into(),
            remote_root: "".into(),
        };
        assert!(validate_nas_form(&only_local).is_err());

        let only_remote = NasConfig {
            url: "http://192.168.1.50:4882".into(),
            token: "".into(),
            local_root: "".into(),
            remote_root: "/pics".into(),
        };
        assert!(validate_nas_form(&only_remote).is_err());

        let both_set = NasConfig {
            url: "https://nas.local:4882/".into(),
            token: " tok ".into(),
            local_root: r"Z:\pics\".into(),
            remote_root: "/pics/".into(),
        };
        let validated = validate_nas_form(&both_set).unwrap();
        assert_eq!(validated.url, "https://nas.local:4882");
        assert_eq!(validated.token, "tok");
        assert_eq!(validated.local_root, "Z:/pics");
        assert_eq!(validated.remote_root, "/pics");

        // Dirty tracking ignores trailing slash / whitespace noise after tidy
        assert!(!is_nas_form_dirty(&both_set, &validated));
        let mut modified = validated.clone();
        modified.url = "https://nas.local:4883".into();
        assert!(is_nas_form_dirty(&modified, &validated));
    }

    #[test]
    fn dialog_settings_secret_store_isolation_never_writes_secrets_to_settings_json() {
        let dir = tempdir().unwrap();
        let backend = Arc::new(MemoryKeyringBackend::new());
        let secrets = SecretStore::with_backend(backend.clone());
        let settings = SettingsStore::load_or_init(dir.path(), &[], &secrets).unwrap();
        let auth = Auth::from_secret_store(&secrets).unwrap();

        save_mobile_password_to_store(&secrets, Some(&auth), "super-secret-mob").unwrap();
        assert!(auth.is_set());
        assert_eq!(
            secrets
                .get_secret(ENTRY_MOBILE_PASSWORD)
                .unwrap()
                .as_deref(),
            Some("super-secret-mob")
        );

        let nas_cfg = NasConfig {
            url: "http://192.168.50.48:4882".into(),
            token: "super-secret-nas".into(),
            local_root: "Z:/img".into(),
            remote_root: "/img".into(),
        };
        save_nas_config_to_store(&settings, &secrets, &nas_cfg).unwrap();
        assert_eq!(
            secrets.get_secret(ENTRY_NAS_TOKEN).unwrap().as_deref(),
            Some("super-secret-nas")
        );

        let raw_json = std::fs::read_to_string(settings.settings_path()).unwrap();
        assert!(!raw_json.contains("super-secret-mob"));
        assert!(!raw_json.contains("super-secret-nas"));

        // Clear password -> updates live Auth and deletes keychain secret
        save_mobile_password_to_store(&secrets, Some(&auth), "").unwrap();
        assert!(!auth.is_set());
        assert_eq!(secrets.get_secret(ENTRY_MOBILE_PASSWORD).unwrap(), None);
    }

    #[test]
    fn dialog_settings_shortcut_capture_ime_process_and_conflict_rejection() {
        assert_eq!(capture_shortcut_key("Process", false, false), None);
        assert_eq!(capture_shortcut_key("process", false, false), None);
        assert_eq!(capture_shortcut_key("k", true, false), None);
        assert_eq!(capture_shortcut_key("k", false, true), None);
        assert_eq!(capture_shortcut_key("Tab", false, false), None);
        assert_eq!(capture_shortcut_key("Escape", false, false), None);
        assert_eq!(capture_shortcut_key("Enter", false, false), None);
        assert_eq!(capture_shortcut_key("Backspace", false, false), None);

        assert_eq!(
            capture_shortcut_key("space", false, false).as_deref(),
            Some(" ")
        );
        assert_eq!(
            capture_shortcut_key("right", false, false).as_deref(),
            Some("ArrowRight")
        );
        assert_eq!(
            capture_shortcut_key("R", false, false).as_deref(),
            Some("r")
        );

        let cfg = ShortcutsConfig {
            keep: "r".to_string(),
            search: "k".to_string(),
            ..Default::default()
        };
        let rows = shortcut_rows(&cfg);
        assert_eq!(rows.len(), 10);
        let triage_row = rows
            .iter()
            .find(|(s, _, _)| *s == ShortcutSlot::Peaking)
            .unwrap();
        assert_eq!(triage_row.0.label(), "Triage View");
        let keep_row = rows
            .iter()
            .find(|(s, _, _)| *s == ShortcutSlot::Keep)
            .unwrap();
        assert!(keep_row
            .2
            .as_deref()
            .is_some_and(|n| n.contains("R no longer reloads")));
    }

    #[test]
    fn dialog_settings_nsfw_tags_dedup_and_open_network_warning() {
        let parsed = parse_nsfw_tags(" Sex, nude, SEX , , Nipple , nude ");
        assert_eq!(parsed, vec!["sex", "nude", "nipple"]);
        assert!(should_show_open_network_warning(true, false, false));
        assert!(!should_show_open_network_warning(true, false, true));
        assert!(!should_show_open_network_warning(true, true, false));
        assert!(!should_show_open_network_warning(false, false, false));
        assert_eq!(
            format_mobile_access_url(true, Some("192.168.1.5"), 4882),
            "http://localhost:4882"
        );
        assert_eq!(
            format_mobile_access_url(false, Some("192.168.1.5"), 4882),
            "http://192.168.1.5:4882"
        );
    }

    #[gpui_kit::test]
    fn dialog_settings_save_preserves_concurrent_session_and_migrated_sources(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.update(theme::init_theme);

        let app_dir = tempdir().unwrap();
        let secrets = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
        let core = Arc::new(
            CoreServices::init_in_dir_with_secrets(app_dir.path().to_path_buf(), false, secrets)
                .unwrap(),
        );
        core.settings
            .patch(serde_json::json!({
                "session": {
                    "folderPath": "C:/initial",
                    "recentFolders": ["C:/initial"]
                }
            }))
            .unwrap();

        struct DummyHost(Entity<SettingsModalController>);
        impl gpui_kit::Render for DummyHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
            }
        }

        let sink: ActionSink = Rc::new(|_, _, _| {});
        let core_for_win = Arc::clone(&core);
        let wh = cx.open_window(gpui_kit::size(px(800.), px(600.)), move |window, cx| {
            let ctrl = cx.new(|cx| {
                SettingsModalController::new(
                    core_for_win,
                    sink,
                    SettingsModalOptions::default(),
                    window,
                    cx,
                )
            });
            DummyHost(ctrl)
        });
        let host = wh.root(cx).unwrap();
        let ctrl = host.read_with(cx, |h, _| h.0.clone());
        let mut vcx = gpui_kit::VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();

        // Simulate concurrent folder scan + migration completing while SettingsModal is open
        core.settings
            .patch(serde_json::json!({
                "session": {
                    "folderPath": "C:/concurrent_scan",
                    "recentFolders": ["C:/concurrent_scan", "C:/initial"]
                },
                "migratedSources": {
                    "backendLegacyV1": true,
                    "frontendLocalstorageV1": true
                }
            }))
            .unwrap();

        vcx.update(|window, cx| {
            ctrl.update(cx, |this, cx| {
                this.draft.viewer.image_cache_size = 12;
                this.persist_non_secret_settings(window, cx).unwrap();
            });
        });

        let saved = core.settings.get();
        assert_eq!(saved.viewer.image_cache_size, 12);
        assert_eq!(
            saved.session.folder_path.as_deref(),
            Some("C:/concurrent_scan")
        );
        assert_eq!(
            saved.session.recent_folders,
            vec!["C:/concurrent_scan".to_string(), "C:/initial".to_string()]
        );
        assert!(saved.migrated_sources.backend_legacy_v1);
        assert!(saved.migrated_sources.frontend_localstorage_v1);
    }
}
