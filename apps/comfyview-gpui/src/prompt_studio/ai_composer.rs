//! Prompt Studio -> `AI Composer` (ex-`v3`) panel & `SharedAiComposerService` ML lifecycle.
//!
//! All `prompt_engine::AiComposerService` async operations execute strictly on
//! [`AppTokioRuntime::spawn_on_tokio`] (`comfyview-tokio`), bridging progress and completion
//! back to GPUI (`smol`) via `async_channel` + `cx.spawn`. Never invokes Tokio I/O or
//! `MlWorkerClient` on GPUI's `smol` executor.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use comfy_core::settings::{AiComposerSettings, WorkshopFilter};
use gpui_kit::assets::IconName as AssetIconName;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{
    Disableable as _, Icon, IconName, IndexPath, Sizable as _, WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, rgba, uniform_list, AnyElement, App, AppContext as _, AsyncApp, ClipboardItem,
    Context, Entity, Focusable as _, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, Styled, Subscription, Task, UniformListScrollHandle, Window,
};
use prompt_engine::bootstrap::{
    format_bytes, BootstrapInstallResult, ComposerEnvironmentStatus, InstallTarget,
    RuntimeProvenance, RuntimeTier,
};
use prompt_engine::comfy_http::{ComfySendResult, ComfyStatus};
use prompt_engine::composer::{
    resolve_effective_bans, AiComposerService, ComfySendRequest, ComposerConfig,
    ComposerMonitorSnapshot, PostProcessedProduceResponse, ProduceRequest, ProduceResponse,
    ResetToBaseResult, RollbackResult, SortedFolderMarkResult,
};
use prompt_engine::normalize_tag;
use prompt_engine::post_process::{
    post_process_prompts, ComposerPostProcessOptions, CAMERA_SHOT_CATALOG, DEFAULT_CAMERA_SHOTS,
};
use prompt_engine::v3_monitor::{SupervisorLockStatus, TrainingState};
use prompt_engine::v3_store::{ActiveModelInfo, RetrainStatus};
use prompt_engine::workshop::ops::save_to_file;
use prompt_engine::ProgressSink;
use tokio_util::sync::CancellationToken;

use crate::app_state::ToastLevel;
use crate::startup::CoreServices;
use crate::theme;
use crate::tokio_bridge::{spawn_gpui_event_pump, AppTokioRuntime};
use crate::views::{ActionSink, ShellViewAction};
use crate::win32_shell;

const SETTINGS_PATCH_DEBOUNCE_MS: u64 = 300;
const PROMPT_ROW_HEIGHT_PX: f32 = 34.0;

// ---------------------------------------------------------------------------
// Shared ML Service Holder (Keyed by `python_override`, Clean Tokio Shutdown)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct ServiceKey {
    python: String,
    training_output_dir: String,
    authorized_folders: Vec<String>,
}

/// Thread-safe holder around `(ServiceKey, Arc<AiComposerService>)`.
///
/// Lazily constructs [`AiComposerService`] on first use (incurring zero Python startup on cold
/// app open), transparently swaps instances when `python_override`, `training_output_dir`, or
/// `authorized_folders` changes (gracefully shutting down the previous worker on
/// [`AppTokioRuntime`]), and exposes [`Self::shutdown`] for
/// `AppTokioRuntime::register_shutdown_hook("ai-composer-ml", ...)`.
pub struct SharedAiComposerService {
    base_config: ComposerConfig,
    inner: Mutex<Option<(ServiceKey, Arc<AiComposerService>)>>,
}

impl SharedAiComposerService {
    /// Construct a lazy service holder rooted at `app_data_dir` with canonical M1.2 defaults
    /// (`idle_unload_secs = 120s`, `unload_ml_vram_before_comfy = true`, `query_gpu_in_monitor = true`).
    pub fn new(app_data_dir: PathBuf) -> Self {
        Self::from_base_config(ComposerConfig {
            app_data_dir,
            idle_unload_secs: Some(120.0),
            unload_ml_vram_before_comfy: true,
            query_gpu_in_monitor: true,
            ..Default::default()
        })
    }

    /// Construct a lazy service holder from an explicit base [`ComposerConfig`] (useful for tests).
    pub fn from_base_config(mut base_config: ComposerConfig) -> Self {
        if base_config.idle_unload_secs.is_none() {
            base_config.idle_unload_secs = Some(120.0);
        }
        Self {
            base_config,
            inner: Mutex::new(None),
        }
    }

    /// Pre-populate the holder with an existing [`AiComposerService`] (e.g. mock `MlWorkerClient` in tests).
    pub fn with_service(
        base_config: ComposerConfig,
        python_key: impl Into<String>,
        service: Arc<AiComposerService>,
    ) -> Self {
        let key = ServiceKey {
            python: python_key.into().trim().to_string(),
            training_output_dir: String::new(),
            authorized_folders: Vec::new(),
        };
        Self {
            base_config,
            inner: Mutex::new(Some((key, service))),
        }
    }

    /// Return the active [`AiComposerService`] for `python_override`, lazily constructing one or
    /// swapping out any stale instance (shutting down the old worker asynchronously on `tokio_rt`).
    pub fn get_or_create(
        &self,
        python_override: &str,
        tokio_rt: Option<&AppTokioRuntime>,
    ) -> Arc<AiComposerService> {
        self.get_or_create_with_roots(python_override, "", &[], tokio_rt)
    }

    /// Return the active [`AiComposerService`] configured with `python_override`,
    /// `training_output_dir`, and ComfyView `authorized_folders`.
    pub fn get_or_create_with_roots(
        &self,
        python_override: &str,
        training_output_dir: &str,
        authorized_folders: &[String],
        tokio_rt: Option<&AppTokioRuntime>,
    ) -> Arc<AiComposerService> {
        let python = python_override.trim().to_string();
        let training_root = training_output_dir.trim().to_string();
        let auth_norm: Vec<String> = authorized_folders
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let key = ServiceKey {
            python: python.clone(),
            training_output_dir: training_root.clone(),
            authorized_folders: auth_norm.clone(),
        };
        let (service, old_service) = {
            let mut guard = self.inner.lock().unwrap();
            if let Some((existing_key, existing_svc)) = guard.as_ref() {
                if existing_key == &key {
                    return Arc::clone(existing_svc);
                }
            }

            let mut cfg = self.base_config.clone();
            cfg.python_override = if python.is_empty() {
                None
            } else {
                Some(python)
            };
            if !training_root.is_empty() {
                cfg.comfy_output_dir = Some(PathBuf::from(&training_root));
            }
            if !auth_norm.is_empty() {
                let mut merged = cfg.authorized_folders.clone();
                for f in auth_norm {
                    let p = PathBuf::from(&f);
                    if !merged
                        .iter()
                        .any(|e| e.to_string_lossy().eq_ignore_ascii_case(&f))
                    {
                        merged.push(p);
                    }
                }
                cfg.authorized_folders = merged;
            }
            let new_svc = Arc::new(AiComposerService::new(cfg));
            let old = guard
                .replace((key, Arc::clone(&new_svc)))
                .map(|(_, svc)| svc);
            (new_svc, old)
        };

        if let Some(old_svc) = old_service {
            if let Some(rt) = tokio_rt {
                let _ = rt.spawn_on_tokio(async move {
                    let _ = old_svc.cancel_active_ml().await;
                    let _ = old_svc.shutdown_ml().await;
                });
            }
        }
        service
    }

    /// Return the currently constructed service if any (without triggering lazy construction).
    pub fn current(&self) -> Option<Arc<AiComposerService>> {
        self.inner
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|(_, svc)| Arc::clone(svc)))
    }

    /// Return the active `python_override` key if a service has been constructed.
    pub fn current_python_key(&self) -> Option<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|(k, _)| k.python.clone()))
    }

    /// Gracefully shut down any active resident ML worker (`AppTokioRuntime` shutdown hook target).
    pub async fn shutdown(&self) {
        let active = self
            .inner
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
            .map(|(_, svc)| svc);
        if let Some(svc) = active {
            let _ = svc.shutdown_ml().await;
        }
    }
}

// ---------------------------------------------------------------------------
// Progress Channel Bridge (`prompt_engine::ProgressSink` -> `async_channel`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ProgressUpdate {
    pct: f64,
    stage: String,
}

/// Non-blocking [`ProgressSink`] forwarding progress events from Tokio ML/HTTP tasks to GPUI.
#[derive(Clone)]
struct ChannelProgressSink {
    tx: async_channel::Sender<ProgressUpdate>,
}

impl ChannelProgressSink {
    fn new(tx: async_channel::Sender<ProgressUpdate>) -> Self {
        Self { tx }
    }
}

impl ProgressSink for ChannelProgressSink {
    fn emit_progress(&self, _event: &str, pct: f64, stage: &str) {
        let _ = self.tx.try_send(ProgressUpdate {
            pct,
            stage: stage.to_string(),
        });
    }
}

// ---------------------------------------------------------------------------
// Pure Helpers & View Models (Thoroughly Unit Tested)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RightTab {
    #[default]
    Prompts,
    SelfImprove,
}

impl RightTab {
    fn index(self) -> usize {
        match self {
            RightTab::Prompts => 0,
            RightTab::SelfImprove => 1,
        }
    }

    fn from_index(ix: usize) -> Self {
        match ix {
            1 => RightTab::SelfImprove,
            _ => RightTab::Prompts,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StringSelectOption {
    pub value: String,
    pub label: SharedString,
}

impl SelectItem for StringSelectOption {
    type Value = String;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MlStatusSummary {
    pub ok: bool,
    pub running: bool,
    pub busy: bool,
    pub loaded: Vec<String>,
    pub in_flight: usize,
    pub device: Option<String>,
    pub error: Option<String>,
}

impl Default for MlStatusSummary {
    fn default() -> Self {
        Self {
            ok: true,
            running: false,
            busy: false,
            loaded: Vec::new(),
            in_flight: 0,
            device: None,
            error: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct RetrainGateReport {
    pub status: String,
    pub reasons: Vec<String>,
    pub snapshot_dir: Option<String>,
    pub dpo_skipped: bool,
    pub dpo_reason: Option<String>,
    pub dpo_pref_acc: Option<f64>,
    pub critic_old_trash_auc: Option<f64>,
    pub critic_new_trash_auc: Option<f64>,
    pub qwen_present: bool,
    pub qwen_old_keep_auc: Option<f64>,
    pub qwen_new_keep_auc: Option<f64>,
    pub base_unique_tag_ratio: Option<f64>,
    pub staged_unique_tag_ratio: Option<f64>,
    pub base_near_copy_rate: Option<f64>,
    pub staged_near_copy_rate: Option<f64>,
}

/// Parse `"WIDTHxHEIGHT"` (`"896x1152"`) into `(Some(width), Some(height))`; `"template"` or
/// malformed values return `(None, None)`.
pub fn parse_comfy_size(size: &str) -> (Option<u32>, Option<u32>) {
    let trimmed = size.trim();
    let Some((w_raw, h_raw)) = trimmed.split_once('x').or_else(|| trimmed.split_once('X')) else {
        return (None, None);
    };
    match (w_raw.trim().parse::<u32>(), h_raw.trim().parse::<u32>()) {
        (Ok(w), Ok(h)) if w > 0 && h > 0 => (Some(w), Some(h)),
        _ => (None, None),
    }
}

/// Format active inference device badge (`cuda+qwen3` -> `GPU + Qwen3`, `cuda` -> `GPU`).
pub fn format_device_badge(device: &str) -> String {
    match device.trim() {
        "cuda+qwen3" => "GPU + Qwen3".to_string(),
        "cuda" => "GPU".to_string(),
        other => other.to_uppercase(),
    }
}

/// Format the active Multi-LoRA model badge for the `Self-Improve` tab:
/// `"Danbooru Base (Taste-Free)"` in Base Mode, `"Personalized Multi-LoRA · Trained <at>"`
/// when user LoRAs are active, or `"Not loaded"` only when no suite exists.
pub fn format_active_model_badge(active: &ActiveModelInfo) -> String {
    if active.mode.as_deref() == Some("base") {
        return active
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(prompt_engine::v3_store::DEFAULT_BASE_MODEL_LABEL)
            .to_string();
    }
    if let Some(at) = active
        .at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return format!("Personalized Multi-LoRA · Trained {at}");
    }
    if let Some(label) = active
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return label.to_string();
    }
    "Not loaded".to_string()
}

/// Format Thompson Sampling arm statistics (`50.0% (5/10)` or `—`).
pub fn format_arm_pct(k: u64, n: u64) -> String {
    if n > 0 {
        format!("{:.1}% ({k}/{n})", (k as f64 / n as f64) * 100.0)
    } else {
        "—".to_string()
    }
}

/// Estimate GPU generation duration label matching `V3Panel.tsx`.
pub fn estimate_generation_label(count: usize) -> String {
    let est_sec = ((count as f64 * 0.09 + 6.0).round() as usize).max(5);
    if est_sec < 60 {
        format!("{est_sec}s")
    } else {
        format!("{:.1} min", est_sec as f64 / 60.0)
    }
}

/// Resolve live effective ban list using `prompt-engine`'s SSOT (`resolve_effective_bans`),
/// combining explicit per-run `ban` tags with `workshop.exact_match - workshop.exceptions` when
/// `use_workshop_filter` is enabled.
pub fn effective_ban_preview(
    use_workshop_filter: bool,
    workshop_filter: &WorkshopFilter,
    explicit_ban: &str,
) -> Vec<String> {
    resolve_effective_bans(use_workshop_filter.then_some(workshop_filter), explicit_ban)
}

/// Parse resident ML worker `status` JSON into [`MlStatusSummary`].
pub fn parse_ml_status_summary(val: &serde_json::Value) -> MlStatusSummary {
    let ok = val.get("ok").and_then(|v| v.as_bool()).unwrap_or(true);
    let running = val
        .get("running")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let busy = val.get("busy").and_then(|v| v.as_bool()).unwrap_or(false);
    let loaded = val
        .get("loaded")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let in_flight = val
        .get("in_flight")
        .and_then(|v| v.as_u64())
        .unwrap_or(if busy { 1 } else { 0 }) as usize;
    let device = val
        .get("device")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let error = val
        .get("error")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    MlStatusSummary {
        ok,
        running,
        busy,
        loaded,
        in_flight,
        device,
        error,
    }
}

/// Parse `lora_retrain` JSON response into [`RetrainGateReport`].
pub fn extract_retrain_report(val: &serde_json::Value) -> Option<RetrainGateReport> {
    let status = val.get("status").and_then(|v| v.as_str())?.to_string();
    let reasons = val
        .get("reasons")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let snapshot_dir = val
        .get("snapshot_dir")
        .and_then(|v| v.as_str())
        .map(str::to_string);

    let metrics = val.get("metrics");
    let dpo = metrics.and_then(|m| m.get("dpo"));
    let critic = metrics.and_then(|m| m.get("critic"));
    let qwen = metrics.and_then(|m| m.get("qwen_reranker"));
    let gate = metrics.and_then(|m| m.get("gate"));
    let base_sim = gate.and_then(|g| g.get("base_sim"));
    let staged_sim = gate.and_then(|g| g.get("staged_sim"));

    Some(RetrainGateReport {
        status,
        reasons,
        snapshot_dir,
        dpo_skipped: dpo
            .and_then(|d| d.get("skipped"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        dpo_reason: dpo
            .and_then(|d| d.get("reason"))
            .and_then(|v| v.as_str())
            .map(str::to_string),
        dpo_pref_acc: dpo.and_then(|d| d.get("pref_acc")).and_then(|v| v.as_f64()),
        critic_old_trash_auc: critic
            .and_then(|c| c.get("old_trash_auc"))
            .and_then(|v| v.as_f64()),
        critic_new_trash_auc: critic
            .and_then(|c| c.get("new_trash_auc"))
            .and_then(|v| v.as_f64()),
        qwen_present: qwen.is_some_and(|q| !q.is_null()),
        qwen_old_keep_auc: qwen
            .and_then(|q| q.get("old_keep_auc"))
            .and_then(|v| v.as_f64()),
        qwen_new_keep_auc: qwen
            .and_then(|q| q.get("new_keep_auc"))
            .and_then(|v| v.as_f64()),
        base_unique_tag_ratio: base_sim
            .and_then(|s| s.get("unique_tag_ratio"))
            .and_then(|v| v.as_f64()),
        staged_unique_tag_ratio: staged_sim
            .and_then(|s| s.get("unique_tag_ratio"))
            .and_then(|v| v.as_f64()),
        base_near_copy_rate: base_sim
            .and_then(|s| s.get("near_copy_rate"))
            .and_then(|v| v.as_f64()),
        staged_near_copy_rate: staged_sim
            .and_then(|s| s.get("near_copy_rate"))
            .and_then(|v| v.as_f64()),
    })
}

fn format_opt_metric(val: Option<f64>) -> String {
    match val {
        Some(v) => format!("{v:.3}"),
        None => "—".to_string(),
    }
}

pub fn format_training_state(state: TrainingState) -> &'static str {
    match state {
        TrainingState::Waiting => "Waiting",
        TrainingState::RunningOrPaused => "Running / Paused",
        TrainingState::WaitingToPromote => "Waiting to promote",
        TrainingState::Completed => "Completed",
        TrainingState::Promoted => "Promoted",
    }
}

pub fn format_supervisor_lock(status: SupervisorLockStatus) -> &'static str {
    match status {
        SupervisorLockStatus::Missing => "Missing",
        SupervisorLockStatus::Unlocked => "Unlocked",
        SupervisorLockStatus::Locked => "Locked",
        SupervisorLockStatus::Unknown => "Unknown",
    }
}

pub const COMFY_SIZE_MIN_PX: u32 = 64;
pub const COMFY_SIZE_MAX_PX: u32 = 8192;
pub const BUILTIN_COMFY_SIZES: &[(u32, u32)] = &[(896, 1152), (1152, 896), (1024, 1024)];

#[inline]
pub fn is_valid_comfy_dims(w: u32, h: u32) -> bool {
    (COMFY_SIZE_MIN_PX..=COMFY_SIZE_MAX_PX).contains(&w)
        && (COMFY_SIZE_MIN_PX..=COMFY_SIZE_MAX_PX).contains(&h)
}

#[inline]
pub fn format_comfy_size_value(w: u32, h: u32) -> String {
    format!("{w}x{h}")
}

pub fn format_comfy_size_label(w: u32, h: u32) -> String {
    let orient = if w < h {
        "Portrait"
    } else if w > h {
        "Landscape"
    } else {
        "Square"
    };
    format!("{w}×{h} ({orient})")
}

/// Parse separate `width`/`height` fields or a combined string (`"832x1216"`, `"832×1216"`,
/// `"832*1216"`, `"832, 1216"`, `"832 1216"`) pasted into the width field.
pub fn parse_custom_size_inputs(width_raw: &str, height_raw: &str) -> Result<(u32, u32), String> {
    let err = || {
        format!(
            "Width and height must be {COMFY_SIZE_MIN_PX}–{COMFY_SIZE_MAX_PX} px (e.g. 832 × 1216)."
        )
    };
    let w_trim = width_raw.trim();
    let h_trim = height_raw.trim();

    let pair = if let Some((left, right)) =
        w_trim.split_once(['x', 'X', '×', '*', ',']).or_else(|| {
            h_trim
                .is_empty()
                .then(|| w_trim.split_once(char::is_whitespace))
                .flatten()
        }) {
        let right_trim = right.trim();
        if h_trim.is_empty() || h_trim == right_trim {
            (left.trim(), right_trim)
        } else {
            (w_trim, h_trim)
        }
    } else {
        (w_trim, h_trim)
    };

    match (pair.0.parse::<u32>(), pair.1.parse::<u32>()) {
        (Ok(w), Ok(h)) if is_valid_comfy_dims(w, h) => Ok((w, h)),
        _ => Err(err()),
    }
}

/// Normalize, validate, and deduplicate custom `"WxH"` sizes (excluding built-ins/`"template"`/`"random"`),
/// preserving a valid saved `active_size` if it is not yet in built-ins or `custom`.
pub fn normalize_custom_comfy_sizes(custom: &[String], active_size: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut push_if_custom = |raw: &str| {
        if let (Some(w), Some(h)) = parse_comfy_size(raw) {
            if is_valid_comfy_dims(w, h) && !BUILTIN_COMFY_SIZES.contains(&(w, h)) {
                let canon = format_comfy_size_value(w, h);
                if !out.contains(&canon) {
                    out.push(canon);
                }
            }
        }
    };
    for raw in custom {
        push_if_custom(raw);
    }
    push_if_custom(active_size);
    out
}

/// Ordered pool of all concrete `(width, height)` presets (built-ins + custom).
pub fn concrete_comfy_size_pool(custom: &[String]) -> Vec<(u32, u32)> {
    let mut pool = BUILTIN_COMFY_SIZES.to_vec();
    for raw in custom {
        if let (Some(w), Some(h)) = parse_comfy_size(raw) {
            if is_valid_comfy_dims(w, h) && !pool.contains(&(w, h)) {
                pool.push((w, h));
            }
        }
    }
    pool
}

/// Returns `true` when `value` matches a removable user-defined custom resolution preset.
pub fn is_custom_comfy_size(custom: &[String], value: &str) -> bool {
    if let (Some(w), Some(h)) = parse_comfy_size(value) {
        if !BUILTIN_COMFY_SIZES.contains(&(w, h)) {
            let canon = format_comfy_size_value(w, h);
            return custom.iter().any(|c| c == &canon);
        }
    }
    false
}

pub fn build_comfy_size_options(custom: &[String]) -> Vec<StringSelectOption> {
    let mut opts = vec![
        StringSelectOption {
            value: "template".to_string(),
            label: "Template default".into(),
        },
        StringSelectOption {
            value: "random".to_string(),
            label: "Random (per prompt)".into(),
        },
    ];
    for (w, h) in concrete_comfy_size_pool(custom) {
        opts.push(StringSelectOption {
            value: format_comfy_size_value(w, h),
            label: format_comfy_size_label(w, h).into(),
        });
    }
    opts
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SizePresetAddState {
    Entering { error: Option<String> },
    ConfirmRotated { width: u32, height: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BootstrapDialogState {
    tier: RuntimeTier,
    target: InstallTarget,
    user_picked_tier: bool,
    user_picked_target: bool,
}

fn normalize_camera_shots(shots: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in shots {
        let norm = normalize_tag(raw);
        if let Some((canon, _)) = CAMERA_SHOT_CATALOG.iter().find(|(tag, _)| *tag == norm) {
            if !out.iter().any(|existing: &String| existing == canon) {
                out.push((*canon).to_string());
            }
        }
    }
    out
}

/// Convert persisted [`AiComposerSettings`] into pure-Rust [`ComposerPostProcessOptions`].
pub fn settings_to_post_process_options(cfg: &AiComposerSettings) -> ComposerPostProcessOptions {
    ComposerPostProcessOptions {
        post_fx_enabled: cfg.post_fx_enabled,
        post_fx_prob: cfg.post_fx_prob.clamp(0.0, 1.0),
        post_fx_optical: cfg.post_fx_optical,
        post_fx_lighting: cfg.post_fx_lighting,
        post_fx_color: cfg.post_fx_color,
        camera_enabled: cfg.camera_enabled,
        camera_shots: normalize_camera_shots(&cfg.camera_shots),
        camera_direction_prob: cfg.camera_direction_prob.clamp(0.0, 1.0),
        camera_extreme_enabled: cfg.camera_extreme_enabled,
    }
}

fn retrain_device_options() -> Vec<StringSelectOption> {
    vec![
        StringSelectOption {
            value: "auto".to_string(),
            label: "auto (GPU when ComfyUI idle)".into(),
        },
        StringSelectOption {
            value: "cpu".to_string(),
            label: "cpu (safe alongside ComfyUI)".into(),
        },
        StringSelectOption {
            value: "cuda".to_string(),
            label: "cuda (requires idle GPU)".into(),
        },
    ]
}

// ---------------------------------------------------------------------------
// GPUI `AiComposerController`
// ---------------------------------------------------------------------------

pub struct AiComposerController {
    core: Arc<CoreServices>,
    tokio_rt: Arc<AppTokioRuntime>,
    shared_service: Arc<SharedAiComposerService>,
    sink: ActionSink,

    cfg: AiComposerSettings,
    workshop_filter: WorkshopFilter,
    viewer_folder: Option<String>,

    // Produce / ComfyUI state
    running: bool,
    produce_pct: f64,
    produce_stage: String,
    active_device: Option<String>,
    base_lines: Vec<String>,
    last_meta: Vec<serde_json::Value>,
    lines: Vec<String>,
    error: Option<String>,

    sending: bool,
    comfy_pct: f64,
    comfy_stage: String,
    comfy_status: Option<ComfyStatus>,
    comfy_checking: bool,

    // Resident ML worker state
    ml_status: MlStatusSummary,
    ml_checking: bool,
    ml_unloading: bool,
    cancelling: bool,

    // On-demand bootstrap & runtime environment state (zero-network, zero-spawn inspection)
    env_status: Option<ComposerEnvironmentStatus>,
    env_checking: bool,
    env_status_token: u64,
    bootstrapping: bool,
    bootstrap_pct: f64,
    bootstrap_stage: String,
    bootstrap_token: u64,
    bootstrap_cancel: Option<CancellationToken>,
    active_bootstrap_dialog: Option<Entity<BootstrapDialogState>>,
    _bootstrap_progress_task: Option<Task<()>>,

    // Right column / Self-Improve state
    right_tab: RightTab,
    retrain_status: Option<RetrainStatus>,
    monitor_snapshot: Option<ComposerMonitorSnapshot>,
    status_loading: bool,
    status_error: Option<String>,
    retrain_device: String,
    retraining: bool,
    rolling_back: bool,
    resetting_to_base: bool,
    retrain_pct: f64,
    retrain_stage: String,
    retrain_report: Option<RetrainGateReport>,

    // Monotonic request tokens + CancellationTokens
    run_token: u64,
    send_token: u64,
    retrain_token: u64,
    comfy_status_token: u64,
    ml_status_token: u64,
    monitor_token: u64,
    produce_cancel: Option<CancellationToken>,
    send_cancel: Option<CancellationToken>,
    retrain_cancel: Option<CancellationToken>,

    // Debounced settings persistence
    settings_patch_seq: u64,
    _settings_patch_task: Option<Task<()>>,

    // Custom Image size preset add & rotated-pair confirmation state
    size_add_state: Option<SizePresetAddState>,
    size_width_input: Entity<InputState>,
    size_height_input: Entity<InputState>,
    random_pick_counter: u64,
    reroll_counter: u64,

    // GPUI child states (created ONCE in `new`)
    count_slider: Entity<SliderState>,
    pair_share_slider: Entity<SliderState>,
    explore_slider: Entity<SliderState>,
    post_fx_prob_slider: Entity<SliderState>,
    camera_dir_prob_slider: Entity<SliderState>,
    character_input: Entity<InputState>,
    must_input: Entity<InputState>,
    ban_input: Entity<InputState>,
    boost_input: Entity<InputState>,
    comfy_url_input: Entity<InputState>,
    comfy_template_input: Entity<InputState>,
    comfy_subfolder_input: Entity<InputState>,
    python_input: Entity<InputState>,
    comfy_size_select: Entity<SelectState<SearchableVec<StringSelectOption>>>,
    retrain_device_select: Entity<SelectState<SearchableVec<StringSelectOption>>>,
    prompts_scroll_handle: UniformListScrollHandle,

    _subscriptions: Vec<Subscription>,
    _produce_progress_task: Option<Task<()>>,
    _comfy_progress_task: Option<Task<()>>,
    _retrain_progress_task: Option<Task<()>>,
}

impl AiComposerController {
    pub fn new(
        core: Arc<CoreServices>,
        tokio_rt: Arc<AppTokioRuntime>,
        shared_service: Arc<SharedAiComposerService>,
        sink: ActionSink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = core.settings.get();
        let mut cfg = settings.ai_composer.clone();
        cfg.count = cfg.count.clamp(10, 2000);
        cfg.pair_share = cfg.pair_share.clamp(0.0, 1.0);
        cfg.explore = cfg.explore.clamp(0.0, 0.4);
        cfg.post_fx_prob = cfg.post_fx_prob.clamp(0.0, 1.0);
        cfg.camera_direction_prob = cfg.camera_direction_prob.clamp(0.0, 1.0);
        cfg.camera_shots = normalize_camera_shots(&cfg.camera_shots);
        cfg.custom_comfy_sizes =
            normalize_custom_comfy_sizes(&cfg.custom_comfy_sizes, &cfg.comfy_size);
        let workshop_filter = settings.workshop.filter.clone();

        let count_slider = cx.new(|_| {
            SliderState::new()
                .min(10.0)
                .max(2000.0)
                .step(10.0)
                .default_value(SliderValue::Single(cfg.count as f32))
        });
        let pair_share_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(1.0)
                .step(0.05)
                .default_value(SliderValue::Single(cfg.pair_share))
        });
        let explore_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(0.4)
                .step(0.05)
                .default_value(SliderValue::Single(cfg.explore))
        });
        let post_fx_prob_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(1.0)
                .step(0.05)
                .default_value(SliderValue::Single(cfg.post_fx_prob))
        });
        let camera_dir_prob_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(1.0)
                .step(0.05)
                .default_value(SliderValue::Single(cfg.camera_direction_prob))
        });

        let character_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("hatsune miku, aqua hair, twintails")
                .default_value(cfg.character.clone())
        });
        let must_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("classroom, school uniform")
                .default_value(cfg.must.clone())
        });
        let ban_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("glasses")
                .default_value(cfg.ban.clone())
        });
        let boost_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("smile, outdoors")
                .default_value(cfg.boost.clone())
        });
        let comfy_url_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("http://127.0.0.1:8188")
                .default_value(cfg.comfy_url.clone())
        });
        let comfy_template_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("default: week1 workflow")
                .default_value(cfg.comfy_template.clone())
        });
        let comfy_subfolder_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("auto screening/v3auto/{date}")
                .default_value(cfg.comfy_subfolder.clone())
        });
        let python_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("auto: .venv beside tools/, then python")
                .default_value(cfg.python.clone())
        });

        let size_opts = build_comfy_size_options(&cfg.custom_comfy_sizes);
        if !size_opts.iter().any(|o| o.value == cfg.comfy_size) {
            cfg.comfy_size = "template".to_string();
        }
        let initial_size_ix = size_opts
            .iter()
            .position(|o| o.value == cfg.comfy_size)
            .unwrap_or(0);
        let comfy_size_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(size_opts),
                Some(IndexPath::new(initial_size_ix)),
                window,
                cx,
            )
        });
        let size_width_input = cx.new(|cx| InputState::new(window, cx).placeholder("Width (832)"));
        let size_height_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Height (1216)"));

        let retrain_device = "auto".to_string();
        let retrain_device_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(retrain_device_options()),
                Some(IndexPath::new(0)),
                window,
                cx,
            )
        });

        let mut subs = Vec::new();
        subs.push(
            cx.subscribe(&count_slider, |this: &mut Self, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    let next = ((val.start() / 10.0).round() as usize * 10).clamp(10, 2000);
                    if this.cfg.count != next {
                        this.cfg.count = next;
                        this.schedule_settings_patch(cx);
                        cx.notify();
                    }
                }
            }),
        );
        subs.push(cx.subscribe(
            &pair_share_slider,
            |this: &mut Self, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    let next = (val.start() * 20.0).round() / 20.0;
                    let clamped = next.clamp(0.0, 1.0);
                    if (this.cfg.pair_share - clamped).abs() > 1e-4 {
                        this.cfg.pair_share = clamped;
                        this.schedule_settings_patch(cx);
                        cx.notify();
                    }
                }
            },
        ));
        subs.push(cx.subscribe(
            &explore_slider,
            |this: &mut Self, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    let next = (val.start() * 20.0).round() / 20.0;
                    let clamped = next.clamp(0.0, 0.4);
                    if (this.cfg.explore - clamped).abs() > 1e-4 {
                        this.cfg.explore = clamped;
                        this.schedule_settings_patch(cx);
                        cx.notify();
                    }
                }
            },
        ));
        subs.push(cx.subscribe(
            &post_fx_prob_slider,
            |this: &mut Self, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    let next = (val.start() * 20.0).round() / 20.0;
                    let clamped = next.clamp(0.0, 1.0);
                    if (this.cfg.post_fx_prob - clamped).abs() > 1e-4 {
                        this.cfg.post_fx_prob = clamped;
                        this.schedule_settings_patch(cx);
                        cx.notify();
                    }
                }
            },
        ));
        subs.push(cx.subscribe(
            &camera_dir_prob_slider,
            |this: &mut Self, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    let next = (val.start() * 20.0).round() / 20.0;
                    let clamped = next.clamp(0.0, 1.0);
                    if (this.cfg.camera_direction_prob - clamped).abs() > 1e-4 {
                        this.cfg.camera_direction_prob = clamped;
                        this.schedule_settings_patch(cx);
                        cx.notify();
                    }
                }
            },
        ));

        subs.push(cx.subscribe_in(
            &character_input,
            window,
            |this: &mut Self, inp, ev: &InputEvent, _, cx| {
                if matches!(
                    ev,
                    InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                ) {
                    let val = inp.read(cx).value().to_string();
                    if this.cfg.character != val {
                        this.cfg.character = val;
                        this.schedule_settings_patch(cx);
                    }
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &must_input,
            window,
            |this: &mut Self, inp, ev: &InputEvent, _, cx| {
                if matches!(
                    ev,
                    InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                ) {
                    let val = inp.read(cx).value().to_string();
                    if this.cfg.must != val {
                        this.cfg.must = val;
                        this.schedule_settings_patch(cx);
                    }
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &ban_input,
            window,
            |this: &mut Self, inp, ev: &InputEvent, _, cx| {
                if matches!(
                    ev,
                    InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                ) {
                    let val = inp.read(cx).value().to_string();
                    if this.cfg.ban != val {
                        this.cfg.ban = val;
                        this.schedule_settings_patch(cx);
                        cx.notify();
                    }
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &boost_input,
            window,
            |this: &mut Self, inp, ev: &InputEvent, _, cx| {
                if matches!(
                    ev,
                    InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                ) {
                    let val = inp.read(cx).value().to_string();
                    if this.cfg.boost != val {
                        this.cfg.boost = val;
                        this.schedule_settings_patch(cx);
                    }
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &comfy_url_input,
            window,
            |this: &mut Self, inp, ev: &InputEvent, _, cx| match ev {
                InputEvent::Change => {
                    let val = inp.read(cx).value().to_string();
                    if this.cfg.comfy_url != val {
                        this.cfg.comfy_url = val;
                        this.schedule_settings_patch(cx);
                    }
                }
                InputEvent::Blur | InputEvent::PressEnter { .. } => {
                    let val = inp.read(cx).value().to_string();
                    if this.cfg.comfy_url != val {
                        this.cfg.comfy_url = val;
                        this.schedule_settings_patch(cx);
                    }
                    this.refresh_comfy_status(cx);
                }
                _ => {}
            },
        ));
        subs.push(cx.subscribe_in(
            &comfy_template_input,
            window,
            |this: &mut Self, inp, ev: &InputEvent, _, cx| {
                if matches!(
                    ev,
                    InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                ) {
                    let val = inp.read(cx).value().to_string();
                    if this.cfg.comfy_template != val {
                        this.cfg.comfy_template = val;
                        this.schedule_settings_patch(cx);
                    }
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &comfy_subfolder_input,
            window,
            |this: &mut Self, inp, ev: &InputEvent, _, cx| {
                if matches!(
                    ev,
                    InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                ) {
                    let val = inp.read(cx).value().to_string();
                    if this.cfg.comfy_subfolder != val {
                        this.cfg.comfy_subfolder = val;
                        this.schedule_settings_patch(cx);
                    }
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &python_input,
            window,
            |this: &mut Self, inp, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    let val = inp.read(cx).value().to_string();
                    if this.cfg.python != val {
                        this.cfg.python = val;
                        this.schedule_settings_patch(cx);
                    }
                }
                InputEvent::Blur | InputEvent::PressEnter { .. } => {
                    let val = inp.read(cx).value().to_string();
                    let trimmed = val.trim().to_string();
                    let changed = this
                        .shared_service
                        .current_python_key()
                        .is_some_and(|prev| prev != trimmed);
                    if this.cfg.python != val {
                        this.cfg.python = val;
                        this.schedule_settings_patch(cx);
                    }
                    if changed {
                        if this.running || this.sending || this.retraining {
                            this.cancel_active_run(window, cx);
                        }
                        let _ = this.current_service();
                        this.refresh_ml_status(cx);
                        this.refresh_env_status(cx);
                    } else {
                        this.refresh_env_status(cx);
                    }
                }
                _ => {}
            },
        ));

        subs.push(cx.subscribe(
            &comfy_size_select,
            |this: &mut Self, _, ev: &SelectEvent<SearchableVec<StringSelectOption>>, cx| {
                let SelectEvent::Confirm(val) = ev;
                if let Some(next) = val.clone() {
                    if this.cfg.comfy_size != next {
                        this.cfg.comfy_size = next;
                        this.schedule_settings_patch(cx);
                        cx.notify();
                    }
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &size_width_input,
            window,
            |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    if matches!(
                        this.size_add_state,
                        Some(SizePresetAddState::Entering { error: Some(_) })
                    ) {
                        this.size_add_state = Some(SizePresetAddState::Entering { error: None });
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { .. } => {
                    this.submit_size_preset_entry(window, cx);
                }
                _ => {}
            },
        ));
        subs.push(cx.subscribe_in(
            &size_height_input,
            window,
            |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    if matches!(
                        this.size_add_state,
                        Some(SizePresetAddState::Entering { error: Some(_) })
                    ) {
                        this.size_add_state = Some(SizePresetAddState::Entering { error: None });
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { .. } => {
                    this.submit_size_preset_entry(window, cx);
                }
                _ => {}
            },
        ));
        subs.push(cx.subscribe(
            &retrain_device_select,
            |this: &mut Self, _, ev: &SelectEvent<SearchableVec<StringSelectOption>>, cx| {
                let SelectEvent::Confirm(val) = ev;
                if let Some(next) = val.clone() {
                    this.retrain_device = next;
                    cx.notify();
                }
            },
        ));

        let initial_viewer_folder = core.settings.get().session.folder_path;
        let mut ctrl = Self {
            core,
            tokio_rt,
            shared_service,
            sink,
            cfg,
            workshop_filter,
            viewer_folder: initial_viewer_folder,
            running: false,
            produce_pct: 0.0,
            produce_stage: String::new(),
            active_device: None,
            base_lines: Vec::new(),
            last_meta: Vec::new(),
            lines: Vec::new(),
            error: None,
            sending: false,
            comfy_pct: 0.0,
            comfy_stage: String::new(),
            comfy_status: None,
            comfy_checking: false,
            ml_status: MlStatusSummary::default(),
            ml_checking: false,
            ml_unloading: false,
            cancelling: false,
            env_status: None,
            env_checking: false,
            env_status_token: 0,
            bootstrapping: false,
            bootstrap_pct: 0.0,
            bootstrap_stage: String::new(),
            bootstrap_token: 0,
            bootstrap_cancel: None,
            active_bootstrap_dialog: None,
            _bootstrap_progress_task: None,
            right_tab: RightTab::Prompts,
            retrain_status: None,
            monitor_snapshot: None,
            status_loading: false,
            status_error: None,
            retrain_device,
            retraining: false,
            rolling_back: false,
            resetting_to_base: false,
            retrain_pct: 0.0,
            retrain_stage: String::new(),
            retrain_report: None,
            run_token: 0,
            send_token: 0,
            retrain_token: 0,
            comfy_status_token: 0,
            ml_status_token: 0,
            monitor_token: 0,
            produce_cancel: None,
            send_cancel: None,
            retrain_cancel: None,
            settings_patch_seq: 0,
            _settings_patch_task: None,
            size_add_state: None,
            size_width_input,
            size_height_input,
            random_pick_counter: 0,
            reroll_counter: 0,
            count_slider,
            pair_share_slider,
            explore_slider,
            post_fx_prob_slider,
            camera_dir_prob_slider,
            character_input,
            must_input,
            ban_input,
            boost_input,
            comfy_url_input,
            comfy_template_input,
            comfy_subfolder_input,
            python_input,
            comfy_size_select,
            retrain_device_select,
            prompts_scroll_handle: UniformListScrollHandle::default(),
            _subscriptions: subs,
            _produce_progress_task: None,
            _comfy_progress_task: None,
            _retrain_progress_task: None,
        };

        ctrl.refresh_comfy_status(cx);
        ctrl.refresh_ml_status(cx);
        ctrl.refresh_env_status(cx);
        ctrl
    }

    /// Returns `(custom_ime_composing, any_input_focused)` so `ComfyShellApp::custom_input_focus_and_ime`
    /// protects text inputs from viewer shortcuts.
    pub fn has_focused_custom_input(&self, window: &Window, cx: &App) -> (bool, bool) {
        let any_focused = [
            &self.character_input,
            &self.must_input,
            &self.ban_input,
            &self.boost_input,
            &self.comfy_url_input,
            &self.comfy_template_input,
            &self.comfy_subfolder_input,
            &self.python_input,
            &self.size_width_input,
            &self.size_height_input,
        ]
        .iter()
        .any(|inp| inp.read(cx).focus_handle(cx).is_focused(window));
        (false, any_focused)
    }

    /// Returns `true` while the transient inline custom-size Width/Height input is focused.
    pub fn is_size_add_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.size_add_state.is_some()
            && (self
                .size_width_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
                || self
                    .size_height_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window))
    }

    /// Handle Escape inside AI Composer before closing the outer `PromptStudio` overlay.
    pub fn handle_escape(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.size_add_state.is_some() {
            self.size_add_state = None;
            cx.notify();
            return true;
        }
        false
    }

    pub fn comfy_size(&self) -> &str {
        &self.cfg.comfy_size
    }

    pub fn custom_comfy_sizes(&self) -> &[String] {
        &self.cfg.custom_comfy_sizes
    }

    pub fn is_adding_size_preset(&self) -> bool {
        self.size_add_state.is_some()
    }

    pub fn is_confirming_rotated_size(&self) -> bool {
        matches!(
            self.size_add_state,
            Some(SizePresetAddState::ConfirmRotated { .. })
        )
    }

    pub fn is_sending(&self) -> bool {
        self.sending
    }

    pub fn set_generated_lines(&mut self, lines: Vec<String>, cx: &mut Context<Self>) {
        self.lines = lines;
        cx.notify();
    }

    pub fn set_comfy_target(
        &mut self,
        url: impl Into<String>,
        template: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let url = url.into();
        let template = template.into();
        self.cfg.comfy_url = url.clone();
        self.cfg.comfy_template = template.clone();
        self.comfy_url_input
            .update(cx, |s, cx| s.set_value(url, window, cx));
        self.comfy_template_input
            .update(cx, |s, cx| s.set_value(template, window, cx));
        self.persist_settings_immediate();
        cx.notify();
    }

    pub fn set_comfy_size_value(
        &mut self,
        value: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = value.into();
        let opts = build_comfy_size_options(&self.cfg.custom_comfy_sizes);
        if opts.iter().any(|o| o.value == next) {
            self.cfg.comfy_size = next;
            self.sync_comfy_size_select(window, cx);
            self.persist_settings_immediate();
            cx.notify();
        }
    }

    pub fn set_size_preset_inputs(
        &mut self,
        width: impl Into<String>,
        height: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let w = width.into();
        let h = height.into();
        self.size_width_input
            .update(cx, |s, cx| s.set_value(w, window, cx));
        self.size_height_input
            .update(cx, |s, cx| s.set_value(h, window, cx));
        cx.notify();
    }

    fn persist_settings_immediate(&mut self) {
        self.settings_patch_seq = self.settings_patch_seq.wrapping_add(1);
        self._settings_patch_task = None;
        let patch_val = serde_json::json!({ "aiComposer": self.cfg });
        if let Err(err) = self.core.settings.patch(patch_val) {
            log::warn!("[ai-composer] Failed to persist settings immediately: {err}");
        }
    }

    fn sync_comfy_size_select(&self, window: &mut Window, cx: &mut Context<Self>) {
        let opts = build_comfy_size_options(&self.cfg.custom_comfy_sizes);
        let active = self.cfg.comfy_size.clone();
        self.comfy_size_select.update(cx, |s, cx| {
            s.set_items(SearchableVec::new(opts), window, cx);
            s.set_selected_value(&active, window, cx);
        });
    }

    fn open_add_size_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.size_add_state.is_some() {
            self.size_add_state = None;
            cx.notify();
            return;
        }
        self.size_width_input
            .update(cx, |s, cx| s.set_value(String::new(), window, cx));
        self.size_height_input
            .update(cx, |s, cx| s.set_value(String::new(), window, cx));
        self.size_add_state = Some(SizePresetAddState::Entering { error: None });
        let width_fh = self.size_width_input.read(cx).focus_handle(cx);
        width_fh.focus(window, cx);
        cx.notify();
    }

    fn submit_size_preset_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let w_raw = self.size_width_input.read(cx).value().to_string();
        let h_raw = self.size_height_input.read(cx).value().to_string();
        let (w, h) = match parse_custom_size_inputs(&w_raw, &h_raw) {
            Ok(dims) => dims,
            Err(msg) => {
                self.size_add_state = Some(SizePresetAddState::Entering { error: Some(msg) });
                cx.notify();
                return;
            }
        };

        let pool = concrete_comfy_size_pool(&self.cfg.custom_comfy_sizes);
        if pool.contains(&(w, h)) {
            self.size_add_state = None;
            self.cfg.comfy_size = format_comfy_size_value(w, h);
            self.sync_comfy_size_select(window, cx);
            self.persist_settings_immediate();
            self.emit_toast(
                format!("{w}×{h} is already in presets"),
                ToastLevel::Info,
                window,
                cx,
            );
            cx.notify();
            return;
        }

        if w == h || pool.contains(&(h, w)) {
            self.commit_new_size_presets(w, h, false, window, cx);
            return;
        }

        // Non-square new resolution whose rotated counterpart is also absent -> ask inline.
        let sel_fh = self.comfy_size_select.read(cx).focus_handle(cx);
        sel_fh.focus(window, cx);
        self.size_add_state = Some(SizePresetAddState::ConfirmRotated {
            width: w,
            height: h,
        });
        cx.notify();
    }

    fn commit_new_size_presets(
        &mut self,
        w: u32,
        h: u32,
        include_rotated: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let primary = format_comfy_size_value(w, h);
        if !BUILTIN_COMFY_SIZES.contains(&(w, h)) && !self.cfg.custom_comfy_sizes.contains(&primary)
        {
            self.cfg.custom_comfy_sizes.push(primary.clone());
        }
        if include_rotated && w != h {
            let rotated = format_comfy_size_value(h, w);
            if !BUILTIN_COMFY_SIZES.contains(&(h, w))
                && !self.cfg.custom_comfy_sizes.contains(&rotated)
            {
                self.cfg.custom_comfy_sizes.push(rotated);
            }
        }
        self.cfg.comfy_size = primary;
        self.size_add_state = None;
        self.sync_comfy_size_select(window, cx);
        self.persist_settings_immediate();
        let msg = if include_rotated && w != h {
            format!("Added {w}×{h} and {h}×{w} presets")
        } else {
            format!("Added {w}×{h} preset")
        };
        self.emit_toast(msg, ToastLevel::Success, window, cx);
        cx.notify();
    }

    fn remove_selected_custom_size(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !is_custom_comfy_size(&self.cfg.custom_comfy_sizes, &self.cfg.comfy_size) {
            return;
        }
        let Some((w, h)) = parse_comfy_size(&self.cfg.comfy_size)
            .0
            .zip(parse_comfy_size(&self.cfg.comfy_size).1)
        else {
            return;
        };
        let target = format_comfy_size_value(w, h);
        self.cfg.custom_comfy_sizes.retain(|s| s != &target);
        self.cfg.comfy_size = "template".to_string();
        self.sync_comfy_size_select(window, cx);
        self.persist_settings_immediate();
        self.emit_toast(
            format!("Removed custom size {w}×{h}"),
            ToastLevel::Info,
            window,
            cx,
        );
        cx.notify();
    }

    fn pick_random_comfy_size(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pool = concrete_comfy_size_pool(&self.cfg.custom_comfy_sizes);
        if pool.is_empty() {
            return;
        }
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        self.random_pick_counter = self.random_pick_counter.wrapping_add(1);
        let mut h = nanos
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            .wrapping_add(self.random_pick_counter.wrapping_mul(0xbf58_476d_1ce4_e5b9));
        h ^= h >> 30;
        h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
        h ^= h >> 31;

        let mut ix = (h as usize) % pool.len();
        let cur_ix = parse_comfy_size(&self.cfg.comfy_size)
            .0
            .zip(parse_comfy_size(&self.cfg.comfy_size).1)
            .and_then(|pair| pool.iter().position(|&p| p == pair));
        if pool.len() > 1 && cur_ix == Some(ix) {
            ix = (ix + 1 + ((h >> 8) as usize % (pool.len() - 1))) % pool.len();
        }
        let (w, h_px) = pool[ix];
        self.cfg.comfy_size = format_comfy_size_value(w, h_px);
        self.sync_comfy_size_select(window, cx);
        self.persist_settings_immediate();
        cx.notify();
    }

    /// Re-sync cached Workshop filter rules from [`CoreServices::settings`] when Workshop or
    /// TagRefiner modifies exclusions.
    pub fn sync_workshop_filter(&mut self, cx: &mut Context<Self>) {
        self.workshop_filter = self.core.settings.get().workshop.filter;
        cx.notify();
    }

    pub fn workshop_filter(&self) -> &WorkshopFilter {
        &self.workshop_filter
    }

    pub fn is_gpu_busy(&self) -> bool {
        self.running
            || self.sending
            || self.ml_unloading
            || self.retraining
            || self.cancelling
            || self.bootstrapping
            || self.resetting_to_base
    }

    pub fn env_status(&self) -> Option<&ComposerEnvironmentStatus> {
        self.env_status.as_ref()
    }

    pub fn is_bootstrapping(&self) -> bool {
        self.bootstrapping
    }

    fn needs_bootstrap_setup(&self) -> bool {
        if self.current_service().has_injected_ml_client() {
            return false;
        }
        self.env_status
            .as_ref()
            .is_some_and(|st| !st.ready && st.custom_python_error.is_none())
    }

    fn custom_python_error(&self) -> Option<&str> {
        if self.current_service().has_injected_ml_client() {
            return None;
        }
        self.env_status
            .as_ref()
            .and_then(|st| st.custom_python_error.as_deref())
    }

    fn default_unprobed_env_status(&self) -> ComposerEnvironmentStatus {
        let cfg = &self.shared_service.base_config;
        ComposerEnvironmentStatus {
            ready: false,
            missing_runtime: true,
            missing_base_pack: true,
            missing_worker_scripts: true,
            python_path: None,
            runtime_provenance: None,
            installed_runtime_tier: None,
            custom_python_error: None,
            tools_dir: None,
            active_suite_dir: None,
            nvidia_gpu_detected: false,
            recommended_tier: RuntimeTier::Cpu,
            beside_exe_writable: false,
            default_install_target: InstallTarget::AppData,
            app_data_pack_root: cfg.app_data_dir.join("ai-composer"),
            beside_exe_pack_root: None,
            release_base_url: prompt_engine::bootstrap::resolve_release_base_url(cfg),
            manifest: prompt_engine::bootstrap::ReleasePackManifest::embedded_default(),
            manifest_error: None,
        }
    }

    fn apply_env_status(&mut self, status: ComposerEnvironmentStatus, cx: &mut Context<Self>) {
        if let Some(dialog_state) = &self.active_bootstrap_dialog {
            let rec_tier = status.recommended_tier;
            let rec_target = if status.beside_exe_writable {
                status.default_install_target
            } else {
                InstallTarget::AppData
            };
            dialog_state.update(cx, |s, cx| {
                if !s.user_picked_tier {
                    s.tier = rec_tier;
                }
                if !s.user_picked_target || !status.beside_exe_writable {
                    s.target = rec_target;
                }
                cx.notify();
            });
        }
        self.env_status = Some(status);
    }

    /// Lazily inspect local runtime & base-pack availability off the UI thread
    /// with ZERO network requests and ZERO Python spawns.
    pub fn refresh_env_status(&mut self, cx: &mut Context<Self>) {
        self.env_status_token = self.env_status_token.wrapping_add(1);
        let token = self.env_status_token;
        self.env_checking = true;
        cx.notify();

        let service = self.current_service();
        let Ok(rx) = self.tokio_rt.spawn_tokio_result(async move {
            tokio::task::spawn_blocking(move || service.environment_status())
                .await
                .ok()
        }) else {
            self.env_checking = false;
            return;
        };

        cx.spawn(async move |weak, async_cx: &mut AsyncApp| {
            let Ok(Some(status)) = rx.recv().await else {
                let _ = weak.update(async_cx, |this, cx| {
                    if this.env_status_token == token {
                        this.env_checking = false;
                        cx.notify();
                    }
                });
                return;
            };
            let _ = weak.update(async_cx, |this, cx| {
                if this.env_status_token != token {
                    return;
                }
                this.env_checking = false;
                this.apply_env_status(status, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Probe `environment_status()` asynchronously via Tokio `spawn_blocking` when the cached
    /// snapshot is not yet populated, then invoke `on_ready` back on the GPUI foreground thread.
    fn probe_env_then(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_ready: fn(&mut Self, &mut Window, &mut Context<Self>),
    ) {
        self.env_status_token = self.env_status_token.wrapping_add(1);
        let token = self.env_status_token;
        self.env_checking = true;
        cx.notify();

        let service = self.current_service();
        let Ok(rx) = self.tokio_rt.spawn_tokio_result(async move {
            tokio::task::spawn_blocking(move || service.environment_status())
                .await
                .ok()
        }) else {
            self.env_checking = false;
            self.emit_toast("Tokio runtime unavailable", ToastLevel::Error, window, cx);
            cx.notify();
            return;
        };

        cx.spawn_in(window, async move |weak, async_cx| {
            let Ok(Some(status)) = rx.recv().await else {
                let _ = async_cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if this.env_status_token == token {
                            this.env_checking = false;
                            cx.notify();
                        }
                    });
                });
                return;
            };
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if this.env_status_token != token {
                        return;
                    }
                    this.env_checking = false;
                    this.apply_env_status(status, cx);
                    cx.notify();
                    on_ready(this, window, cx);
                });
            });
        })
        .detach();
    }

    /// Open the `ADR-0001`-compliant **Confirmation Dialog** requesting explicit user consent
    /// before downloading version-pinned GitHub Release packs or importing offline `.zip` packs.
    pub fn open_bootstrap_confirm_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bootstrapping {
            return;
        }
        let fallback_env = if let Some(cached) = self.env_status.clone() {
            cached
        } else {
            if !self.env_checking {
                self.refresh_env_status(cx);
            }
            self.default_unprobed_env_status()
        };

        if let Some(err) = fallback_env.custom_python_error.clone() {
            self.error = Some(err.clone());
            self.emit_toast(err, ToastLevel::Error, window, cx);
            cx.notify();
            return;
        }

        // Constructed ONCE outside `window.open_alert_dialog`'s per-frame render closure.
        let dialog_state = cx.new(|_| BootstrapDialogState {
            tier: fallback_env.recommended_tier,
            target: fallback_env.default_install_target,
            user_picked_tier: false,
            user_picked_target: false,
        });
        self.active_bootstrap_dialog = Some(dialog_state.clone());

        let ctrl = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let env = ctrl
                .upgrade()
                .and_then(|c| c.read(cx).env_status.clone())
                .unwrap_or_else(|| fallback_env.clone());
            let sel = dialog_state.read(cx).clone();
            let selected_tier = sel.tier;
            let selected_target = if env.beside_exe_writable {
                sel.target
            } else {
                InstallTarget::AppData
            };
            let total_bytes = env.required_download_bytes(selected_tier);
            let total_label = format_bytes(total_bytes);

            let state_cuda = dialog_state.clone();
            let state_cpu = dialog_state.clone();
            let state_appdata = dialog_state.clone();
            let state_portable = dialog_state.clone();
            let state_ok = dialog_state.clone();
            let ctrl_ok = ctrl.clone();
            let ctrl_offline = ctrl.clone();

            let style_selected_toggle = |btn: Button, selected: bool| {
                if selected {
                    btn.secondary()
                        .icon(Icon::new(IconName::Check))
                        .bg(rgb(theme::TINT_INFO))
                        .border_1()
                        .border_color(rgb(theme::ACCENT_BLUE))
                        .text_color(rgb(theme::TEXT_PRIMARY))
                } else {
                    btn.secondary()
                }
            };

            let dest_preview = match selected_target {
                InstallTarget::AppData => env.app_data_pack_root.display().to_string(),
                InstallTarget::BesideExe => env
                    .beside_exe_pack_root
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| env.app_data_pack_root.display().to_string()),
            };

            let cuda_label = format!(
                "CUDA GPU + CPU Fallback ({}){}",
                format_bytes(env.manifest.runtime_cuda.total_bytes),
                if env.nvidia_gpu_detected {
                    " · Recommended"
                } else {
                    ""
                }
            );
            let cpu_label = format!(
                "Lightweight CPU-Only ({}){}",
                format_bytes(env.manifest.runtime_cpu.total_bytes),
                if !env.nvidia_gpu_detected {
                    " · Recommended"
                } else {
                    ""
                }
            );

            let mut body = div().px_6().pb_2().flex().flex_col().gap_3();

            // Component summary
            let mut comps = div()
                .p_2p5()
                .rounded_md()
                .bg(rgb(theme::SOLID_BASE))
                .border_1()
                .border_color(rgba(theme::BORDER_SUBTLE))
                .flex()
                .flex_col()
                .gap_1();
            if env.missing_base_pack {
                comps = comps.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .text_xs()
                        .child(
                            div()
                                .text_color(rgb(theme::TEXT_PRIMARY))
                                .child(env.manifest.base_pack.label.clone()),
                        )
                        .child(
                            div()
                                .text_color(rgb(theme::TEXT_SECONDARY))
                                .child(format_bytes(env.manifest.base_pack.total_bytes)),
                        ),
                );
            }
            if env.missing_runtime {
                let rt_pack = env.manifest.runtime_pack(selected_tier);
                comps = comps.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .text_xs()
                        .child(
                            div()
                                .text_color(rgb(theme::TEXT_PRIMARY))
                                .child(rt_pack.label.clone()),
                        )
                        .child(
                            div()
                                .text_color(rgb(theme::TEXT_SECONDARY))
                                .child(format_bytes(rt_pack.total_bytes)),
                        ),
                );
            }
            comps = comps.child(
                div()
                    .pt_1()
                    .mt_1()
                    .border_t_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .child(
                        div()
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child(format!("Total download (v{})", env.manifest.version)),
                    )
                    .child(
                        div()
                            .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                            .child(total_label.clone()),
                    ),
            );
            body = body.child(comps);

            // Runtime tier selector (active toggles use TINT_INFO + ACCENT_BLUE border, never Primary)
            if env.missing_runtime {
                let cuda_btn = style_selected_toggle(
                    Button::new("ai-bootstrap-tier-cuda-btn")
                        .small()
                        .h(px(30.))
                        .w_full()
                        .label(cuda_label),
                    selected_tier == RuntimeTier::Cuda,
                );
                let cpu_btn = style_selected_toggle(
                    Button::new("ai-bootstrap-tier-cpu-btn")
                        .small()
                        .h(px(30.))
                        .w_full()
                        .label(cpu_label),
                    selected_tier == RuntimeTier::Cpu,
                );

                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(theme::TEXT_SECONDARY))
                                .child(if env.nvidia_gpu_detected {
                                    "Runtime Tier (NVIDIA GPU detected)"
                                } else {
                                    "Runtime Tier (No NVIDIA GPU detected)"
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .debug_selector(|| "ai-bootstrap-tier-cuda".to_string())
                                        .child(cuda_btn.on_click(move |_, window, cx| {
                                            state_cuda.update(cx, |s, cx| {
                                                s.tier = RuntimeTier::Cuda;
                                                s.user_picked_tier = true;
                                                cx.notify();
                                            });
                                            window.refresh();
                                        })),
                                )
                                .child(
                                    div()
                                        .debug_selector(|| "ai-bootstrap-tier-cpu".to_string())
                                        .child(cpu_btn.on_click(move |_, window, cx| {
                                            state_cpu.update(cx, |s, cx| {
                                                s.tier = RuntimeTier::Cpu;
                                                s.user_picked_tier = true;
                                                cx.notify();
                                            });
                                            window.refresh();
                                        })),
                                ),
                        ),
                );
            }

            // Storage target selector (active toggles use TINT_INFO + ACCENT_BLUE border, never Primary)
            let appdata_btn = style_selected_toggle(
                Button::new("ai-bootstrap-target-appdata-btn")
                    .small()
                    .h(px(30.))
                    .label("%APPDATA% (Default)"),
                selected_target == InstallTarget::AppData,
            );
            let portable_label = if env.beside_exe_writable {
                "Beside Executable (Portable)"
            } else {
                "Beside Executable (Read-only)"
            };
            let portable_btn = style_selected_toggle(
                Button::new("ai-bootstrap-target-portable-btn")
                    .small()
                    .h(px(30.))
                    .disabled(!env.beside_exe_writable)
                    .label(portable_label),
                selected_target == InstallTarget::BesideExe,
            );

            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child("Install Location"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .debug_selector(|| "ai-bootstrap-target-appdata".to_string())
                                    .child(appdata_btn.on_click(move |_, window, cx| {
                                        state_appdata.update(cx, |s, cx| {
                                            s.target = InstallTarget::AppData;
                                            s.user_picked_target = true;
                                            cx.notify();
                                        });
                                        window.refresh();
                                    })),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "ai-bootstrap-target-portable".to_string())
                                    .child(portable_btn.on_click(move |_, window, cx| {
                                        if env.beside_exe_writable {
                                            state_portable.update(cx, |s, cx| {
                                                s.target = InstallTarget::BesideExe;
                                                s.user_picked_target = true;
                                                cx.notify();
                                            });
                                            window.refresh();
                                        }
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(format!("Destination: {dest_preview}")),
                    ),
            );

            // Offline pack import secondary action
            body = body.child(
                div()
                    .pt_1()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("Air-gapped PC? Verify & install local GitHub Release .zip packs:"),
                    )
                    .child(
                        div()
                            .debug_selector(|| "ai-bootstrap-import-offline-btn".to_string())
                            .child(
                                Button::new("ai-bootstrap-import-offline")
                                    .small()
                                    .secondary()
                                    .h(px(30.))
                                    .icon(Icon::new(AssetIconName::FolderOpen))
                                    .label("Import Offline Pack (.zip)…")
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        let _ = ctrl_offline.update(cx, |this, cx| {
                                            this.pick_and_import_offline_packs(
                                                selected_target,
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            ),
                    ),
            );

            let ok_target_allowed = env.beside_exe_writable;
            alert
                .confirm()
                .centered()
                .width(px(540.))
                .title("Set Up AI Composer")
                .description(format!(
                    "AI Composer requires the version-pinned Danbooru Base Model and Portable Python/PyTorch Runtime packs from GitHub Releases ({total_label}). SHA-256 checksums are verified before activation."
                ))
                .ok_text(format!("Download & Install ({total_label})"))
                .ok_variant(ButtonVariant::Primary)
                .cancel_text("Cancel")
                .child(body)
                .on_ok(move |_, window, cx| {
                    let chosen = state_ok.read(cx).clone();
                    let eff_target = if ok_target_allowed {
                        chosen.target
                    } else {
                        InstallTarget::AppData
                    };
                    let _ = ctrl_ok.update(cx, |this, cx| {
                        this.start_release_bootstrap(chosen.tier, eff_target, window, cx);
                    });
                    true
                })
        });
    }

    fn pick_and_import_offline_packs(
        &mut self,
        target: InstallTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial_dir = self.dialog_initial_dir(None);
        let fut = win32_shell::open_files_dialog_with_filter_at(
            window,
            "Import AI Composer Offline Pack (.zip)",
            "AI Composer Pack Archive",
            &["zip", "001", "002", "003"],
            initial_dir.as_deref(),
        );
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, async_cx| {
            let paths = fut.await;
            if paths.is_empty() {
                return;
            }
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.start_offline_pack_import(paths, target, window, cx);
                });
            });
        })
        .detach();
    }

    fn launch_bootstrap_task<F, Fut>(
        &mut self,
        initial_pct: f64,
        initial_stage: String,
        success_msg: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        op: F,
    ) where
        F: FnOnce(Arc<AiComposerService>, ChannelProgressSink, CancellationToken) -> Fut,
        Fut: std::future::Future<Output = Result<BootstrapInstallResult, prompt_engine::EngineError>>
            + Send
            + 'static,
    {
        self.bootstrap_token = self.bootstrap_token.wrapping_add(1);
        let token = self.bootstrap_token;
        let cancel = CancellationToken::new();
        self.bootstrap_cancel = Some(cancel.clone());
        self.bootstrapping = true;
        self.bootstrap_pct = initial_pct;
        self.bootstrap_stage = initial_stage;
        self.error = None;
        cx.notify();

        let (prog_tx, prog_rx) = self.tokio_rt.bridge_stream::<ProgressUpdate>(64);
        let pump = spawn_gpui_event_pump(prog_rx, &cx.entity(), cx, move |upd, this, cx| {
            if this.bootstrap_token == token && this.bootstrapping {
                this.bootstrap_pct = upd.pct.clamp(0.0, 100.0);
                if !upd.stage.trim().is_empty() {
                    this.bootstrap_stage = upd.stage;
                }
                cx.notify();
            }
        });
        self._bootstrap_progress_task = Some(pump);

        let service = self.current_service();
        let sink = ChannelProgressSink::new(prog_tx);
        let fut = op(service, sink, cancel);
        let Ok(rx) = self.tokio_rt.spawn_tokio_result(fut) else {
            self.bootstrapping = false;
            self.bootstrap_cancel = None;
            self._bootstrap_progress_task = None;
            self.error = Some("Tokio runtime unavailable".to_string());
            self.emit_toast("Tokio runtime unavailable", ToastLevel::Error, window, cx);
            cx.notify();
            return;
        };

        self.attach_bootstrap_completion(token, rx, success_msg, window, cx);
    }

    /// Start downloading & installing required GitHub Release packs after explicit user confirmation.
    pub fn start_release_bootstrap(
        &mut self,
        tier: RuntimeTier,
        target: InstallTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_gpu_busy() {
            return;
        }
        self.launch_bootstrap_task(
            1.0,
            format!("Preparing {} download…", tier.short_label()),
            "AI Composer setup complete",
            window,
            cx,
            move |service, sink, cancel| async move {
                service
                    .bootstrap_from_release(tier, target, Some(&sink), cancel)
                    .await
            },
        );
    }

    /// Verify SHA-256 integrity and install locally supplied offline `.zip` pack archives.
    pub fn start_offline_pack_import(
        &mut self,
        zip_paths: Vec<PathBuf>,
        target: InstallTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_gpu_busy() || zip_paths.is_empty() {
            return;
        }
        self.launch_bootstrap_task(
            5.0,
            "Verifying offline pack SHA-256 digests…".to_string(),
            "Imported offline AI Composer pack",
            window,
            cx,
            move |service, sink, cancel| async move {
                service
                    .import_offline_packs(zip_paths, target, Some(&sink), cancel)
                    .await
            },
        );
    }

    fn attach_bootstrap_completion(
        &self,
        token: u64,
        rx: async_channel::Receiver<Result<BootstrapInstallResult, prompt_engine::EngineError>>,
        success_msg: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sink = Rc::clone(&self.sink);
        cx.spawn_in(window, async move |weak, async_cx| {
            let recv_res = rx.recv().await;
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if this.bootstrap_token != token {
                        return;
                    }
                    this.bootstrapping = false;
                    this.bootstrap_cancel = None;
                    this.bootstrap_pct = 0.0;
                    this.bootstrap_stage.clear();
                    this._bootstrap_progress_task = None;

                    match recv_res {
                        Ok(Ok(_res)) => {
                            this.error = None;
                            this.refresh_env_status(cx);
                            this.refresh_ml_status(cx);
                            sink(
                                ShellViewAction::ShowToast {
                                    message: success_msg.to_string(),
                                    level: ToastLevel::Success,
                                },
                                window,
                                cx,
                            );
                        }
                        Ok(Err(err)) => {
                            let msg = err.to_string();
                            let first_line = msg.lines().next().unwrap_or(&msg).to_string();
                            this.error = Some(msg);
                            this.refresh_env_status(cx);
                            sink(
                                ShellViewAction::ShowToast {
                                    message: first_line,
                                    level: ToastLevel::Error,
                                },
                                window,
                                cx,
                            );
                        }
                        Err(_) => {
                            this.error = Some("Setup task aborted unexpectedly".to_string());
                            this.refresh_env_status(cx);
                            sink(
                                ShellViewAction::ShowToast {
                                    message: "Setup task aborted".to_string(),
                                    level: ToastLevel::Error,
                                },
                                window,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Cancel an active on-demand download or offline pack import immediately and delete all `.part` files.
    pub fn cancel_bootstrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.bootstrapping {
            return;
        }
        if let Some(tok) = self.bootstrap_cancel.take() {
            tok.cancel();
        }
        self.bootstrap_token = self.bootstrap_token.wrapping_add(1);
        self.bootstrapping = false;
        self.bootstrap_pct = 0.0;
        self.bootstrap_stage.clear();
        self._bootstrap_progress_task = None;
        self.refresh_env_status(cx);
        self.emit_toast("Setup cancelled", ToastLevel::Info, window, cx);
        cx.notify();
    }

    fn current_service(&self) -> Arc<AiComposerService> {
        let auth_folders = self.core.settings.get().mobile_server.authorized_folders;
        self.shared_service.get_or_create_with_roots(
            &self.cfg.python,
            &self.cfg.training_output_dir,
            &auth_folders,
            Some(&self.tokio_rt),
        )
    }

    /// Update `aiComposer.trainingOutputDir`, schedule non-blocking debounced persistence,
    /// and refresh `Self-Improve` folders.
    pub fn set_training_output_dir(&mut self, dir: String, cx: &mut Context<Self>) {
        let trimmed = dir.trim();
        let next = if trimmed.is_empty() {
            String::new()
        } else {
            comfy_core::normalize_path(trimmed)
        };
        if self.cfg.training_output_dir != next {
            self.cfg.training_output_dir = next;
            self.schedule_settings_patch(cx);
            self.refresh_self_improve(cx);
            cx.notify();
        }
    }

    fn clear_training_root(&mut self, cx: &mut Context<Self>) {
        if !self.cfg.training_output_dir.is_empty() {
            self.set_training_output_dir(String::new(), cx);
        }
    }

    fn pick_training_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial_dir = self.dialog_initial_dir(Some(&self.cfg.training_output_dir));
        let fut = win32_shell::open_folder_dialog_at(
            window,
            "Select Training Scan Root Folder",
            initial_dir.as_deref(),
        );
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, async_cx| {
            let Some(path) = fut.await else {
                return;
            };
            let norm = comfy_core::normalize_path(&path.to_string_lossy());
            let _ = async_cx.update(|_, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.set_training_output_dir(norm, cx);
                });
            });
        })
        .detach();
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

    fn schedule_settings_patch(&mut self, cx: &mut Context<Self>) {
        self.settings_patch_seq = self.settings_patch_seq.wrapping_add(1);
        let seq = self.settings_patch_seq;
        let cfg_snapshot = self.cfg.clone();
        let settings = Arc::clone(&self.core.settings);

        self._settings_patch_task = Some(cx.spawn(async move |weak, async_cx: &mut AsyncApp| {
            async_cx
                .background_executor()
                .timer(Duration::from_millis(SETTINGS_PATCH_DEBOUNCE_MS))
                .await;

            let still_current = weak
                .read_with(async_cx, |this, _| this.settings_patch_seq == seq)
                .unwrap_or(false);
            if !still_current {
                return;
            }

            let patch_val = serde_json::json!({ "aiComposer": cfg_snapshot });
            let _ = async_cx
                .background_executor()
                .spawn(async move {
                    if let Err(err) = settings.patch(patch_val) {
                        log::warn!("[ai-composer] Failed to patch settings: {err}");
                    }
                })
                .await;
        }));
    }

    // -----------------------------------------------------------------------
    // Async Tokio Operations (ALL `AiComposerService` calls run on `tokio_rt`)
    // -----------------------------------------------------------------------

    fn refresh_comfy_status(&mut self, cx: &mut Context<Self>) {
        self.comfy_status_token = self.comfy_status_token.wrapping_add(1);
        let token = self.comfy_status_token;
        self.comfy_checking = true;
        cx.notify();

        let service = self.current_service();
        let url = self.cfg.comfy_url.clone();
        let Ok(rx) = self
            .tokio_rt
            .spawn_tokio_result(async move { service.comfy_status(&url).await })
        else {
            self.comfy_checking = false;
            return;
        };

        cx.spawn(async move |weak, async_cx: &mut AsyncApp| {
            let Ok(res) = rx.recv().await else {
                return;
            };
            let _ = weak.update(async_cx, |this, cx| {
                if this.comfy_status_token != token {
                    return;
                }
                this.comfy_checking = false;
                match res {
                    Ok(st) => this.comfy_status = Some(st),
                    Err(err) => {
                        this.comfy_status = Some(ComfyStatus {
                            reachable: false,
                            url: this.cfg.comfy_url.clone(),
                            running: 0,
                            pending: 0,
                            default_template_ready: false,
                            error: Some(err.to_string()),
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_ml_status(&mut self, cx: &mut Context<Self>) {
        self.ml_status_token = self.ml_status_token.wrapping_add(1);
        let token = self.ml_status_token;
        self.ml_checking = true;
        cx.notify();

        // Only query an existing service OR lazily construct without spawning Python:
        // `AiComposerService::ml_status()` returns immediately if `existing_ml_client()` is `None`.
        let service = self.current_service();
        let Ok(rx) = self
            .tokio_rt
            .spawn_tokio_result(async move { service.ml_status().await })
        else {
            self.ml_checking = false;
            return;
        };

        cx.spawn(async move |weak, async_cx: &mut AsyncApp| {
            let Ok(res) = rx.recv().await else {
                return;
            };
            let _ = weak.update(async_cx, |this, cx| {
                if this.ml_status_token != token {
                    return;
                }
                this.ml_checking = false;
                match res {
                    Ok(val) => this.ml_status = parse_ml_status_summary(&val),
                    Err(err) => {
                        this.ml_status.ok = false;
                        this.ml_status.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn unload_vram_clicked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_gpu_busy() {
            return;
        }
        self.ml_unloading = true;
        cx.notify();

        let service = self.current_service();
        let Ok(rx) = self
            .tokio_rt
            .spawn_tokio_result(async move { service.unload_vram().await })
        else {
            self.ml_unloading = false;
            self.emit_toast("Tokio runtime unavailable", ToastLevel::Error, window, cx);
            return;
        };

        let sink = Rc::clone(&self.sink);
        cx.spawn_in(window, async move |weak, async_cx| {
            let res = rx.recv().await;
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.ml_unloading = false;
                    match res {
                        Ok(Ok(_)) => {
                            sink(
                                ShellViewAction::ShowToast {
                                    message: "Unloaded resident ML VRAM".to_string(),
                                    level: ToastLevel::Success,
                                },
                                window,
                                cx,
                            );
                            this.refresh_ml_status(cx);
                        }
                        Ok(Err(err)) => {
                            sink(
                                ShellViewAction::ShowToast {
                                    message: format!("Unload VRAM failed: {err}"),
                                    level: ToastLevel::Error,
                                },
                                window,
                                cx,
                            );
                        }
                        Err(_) => {
                            sink(
                                ShellViewAction::ShowToast {
                                    message: "Unload VRAM task closed".to_string(),
                                    level: ToastLevel::Error,
                                },
                                window,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn cancel_active_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cancelling {
            return;
        }
        if let Some(tok) = self.produce_cancel.take() {
            tok.cancel();
        }
        if let Some(tok) = self.send_cancel.take() {
            tok.cancel();
        }
        if let Some(tok) = self.retrain_cancel.take() {
            tok.cancel();
        }
        if let Some(tok) = self.bootstrap_cancel.take() {
            tok.cancel();
        }

        self.run_token = self.run_token.wrapping_add(1);
        self.send_token = self.send_token.wrapping_add(1);
        self.retrain_token = self.retrain_token.wrapping_add(1);
        self.bootstrap_token = self.bootstrap_token.wrapping_add(1);

        self.running = false;
        self.sending = false;
        self.retraining = false;
        self.bootstrapping = false;
        self.produce_pct = 0.0;
        self.produce_stage.clear();
        self.comfy_pct = 0.0;
        self.comfy_stage.clear();
        self.retrain_pct = 0.0;
        self.retrain_stage.clear();
        self.bootstrap_pct = 0.0;
        self.bootstrap_stage.clear();
        self._produce_progress_task = None;
        self._comfy_progress_task = None;
        self._retrain_progress_task = None;
        self._bootstrap_progress_task = None;

        if let Some(svc) = self.shared_service.current() {
            self.cancelling = true;
            let Ok(rx) = self
                .tokio_rt
                .spawn_tokio_result(async move { svc.cancel_active_ml().await })
            else {
                self.cancelling = false;
                self.emit_toast("Cancelled", ToastLevel::Info, window, cx);
                cx.notify();
                return;
            };
            cx.spawn(async move |weak, async_cx: &mut AsyncApp| {
                let _ = rx.recv().await;
                let _ = weak.update(async_cx, |this, cx| {
                    this.cancelling = false;
                    this.refresh_ml_status(cx);
                    cx.notify();
                });
            })
            .detach();
        }

        self.emit_toast("Cancelled", ToastLevel::Info, window, cx);
        cx.notify();
    }

    fn run_produce(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_gpu_busy() {
            return;
        }
        if !self.current_service().has_injected_ml_client() {
            if self.env_status.is_none() {
                self.probe_env_then(window, cx, Self::run_produce);
                return;
            }
            if let Some(err) = self.custom_python_error().map(str::to_string) {
                self.error = Some(err.clone());
                self.emit_toast(err, ToastLevel::Error, window, cx);
                cx.notify();
                return;
            }
            if self.needs_bootstrap_setup() {
                self.open_bootstrap_confirm_dialog(window, cx);
                return;
            }
        }
        self.sync_workshop_filter(cx);
        self.run_token = self.run_token.wrapping_add(1);
        let token = self.run_token;
        let cancel = CancellationToken::new();
        self.produce_cancel = Some(cancel.clone());
        self.running = true;
        self.produce_pct = 0.0;
        self.produce_stage = "Initializing…".to_string();
        self.active_device = None;
        self.error = None;
        cx.notify();

        let (prog_tx, prog_rx) = self.tokio_rt.bridge_stream::<ProgressUpdate>(64);
        let pump = spawn_gpui_event_pump(prog_rx, &cx.entity(), cx, move |upd, this, cx| {
            if this.run_token == token && this.running {
                this.produce_pct = upd.pct.clamp(0.0, 100.0);
                if !upd.stage.trim().is_empty() {
                    this.produce_stage = upd.stage;
                }
                cx.notify();
            }
        });
        self._produce_progress_task = Some(pump);

        let req = ProduceRequest {
            count: self.cfg.count.clamp(10, 2000),
            pair_share: self.cfg.pair_share as f64,
            explore: self.cfg.explore as f64,
            anti_near: self.cfg.anti_near,
            character: self.cfg.character.clone(),
            must: self.cfg.must.clone(),
            ban: self.cfg.ban.clone(),
            boost: self.cfg.boost.clone(),
            workshop_filter: self
                .cfg
                .use_workshop_filter
                .then(|| self.workshop_filter.clone()),
            device: None,
            seed: None,
            no_ledger: None,
        };

        let post_opts = settings_to_post_process_options(&self.cfg);
        let service = self.current_service();
        let Ok(rx) = self.tokio_rt.spawn_tokio_result(async move {
            let sink = ChannelProgressSink::new(prog_tx);
            service
                .produce_with_post_process(req, Some(post_opts), Some(&sink), cancel)
                .await
        }) else {
            self.running = false;
            self.produce_cancel = None;
            self.error = Some("Tokio runtime unavailable".to_string());
            self.emit_toast("Tokio runtime unavailable", ToastLevel::Error, window, cx);
            cx.notify();
            return;
        };

        let sink = Rc::clone(&self.sink);
        cx.spawn_in(window, async move |weak, async_cx| {
            let recv_res = rx.recv().await;
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if this.run_token != token {
                        return;
                    }
                    this.running = false;
                    this.produce_cancel = None;
                    this.produce_pct = 0.0;
                    this.produce_stage.clear();

                    match recv_res {
                        Ok(Ok(PostProcessedProduceResponse {
                            response:
                                ProduceResponse {
                                    prompts,
                                    device,
                                    meta,
                                    ..
                                },
                            base_prompts,
                        })) => {
                            let n = prompts.len();
                            this.base_lines = base_prompts;
                            this.last_meta = meta;
                            this.lines = prompts.clone();
                            if !device.trim().is_empty() {
                                this.active_device = Some(device);
                            }
                            this.right_tab = RightTab::Prompts;
                            this.refresh_ml_status(cx);
                            sink(
                                ShellViewAction::ShowToast {
                                    message: format!("Generated {n} prompt(s)"),
                                    level: ToastLevel::Success,
                                },
                                window,
                                cx,
                            );
                            if this.cfg.auto_send_comfy && !prompts.is_empty() {
                                this.send_to_comfy(prompts, window, cx);
                            }
                        }
                        Ok(Err(err)) => {
                            let msg = err.to_string();
                            let first_line = msg.lines().next().unwrap_or(&msg).to_string();
                            this.error = Some(msg);
                            sink(
                                ShellViewAction::ShowToast {
                                    message: first_line,
                                    level: ToastLevel::Error,
                                },
                                window,
                                cx,
                            );
                            this.refresh_ml_status(cx);
                        }
                        Err(_) => {
                            this.error = Some("Generation task aborted unexpectedly".to_string());
                            sink(
                                ShellViewAction::ShowToast {
                                    message: "Generation task aborted".to_string(),
                                    level: ToastLevel::Error,
                                },
                                window,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn toggle_camera_shot(&mut self, shot_tag: &'static str, cx: &mut Context<Self>) {
        if let Some(pos) = self.cfg.camera_shots.iter().position(|s| s == shot_tag) {
            self.cfg.camera_shots.remove(pos);
        } else {
            self.cfg.camera_shots.push(shot_tag.to_string());
            self.cfg.camera_shots = normalize_camera_shots(&self.cfg.camera_shots);
        }
        self.schedule_settings_patch(cx);
        cx.notify();
    }

    /// Re-apply Post-FX and Camera Framing/Direction post-processing on cached `base_lines`
    /// in pure Rust (`< 1ms`, zero GPU/Python inference) and sync updated `vocab_hash` entries
    /// to `v3.sqlite` asynchronously on Tokio.
    pub fn reroll_post_process(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.base_lines.is_empty() || self.is_gpu_busy() {
            return;
        }
        self.workshop_filter = self.core.settings.get().workshop.filter;
        let opts = settings_to_post_process_options(&self.cfg);
        if !opts.is_active() {
            self.lines = self.base_lines.clone();
            self.emit_toast(
                "Restored base prompts (post-processing off)",
                ToastLevel::Info,
                window,
                cx,
            );
            cx.notify();
            return;
        }

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0u64, |d| d.as_nanos() as u64);
        self.reroll_counter = self.reroll_counter.wrapping_add(1);
        let seed = nanos ^ self.reroll_counter.wrapping_mul(0x9E37_79B9_7F4A_7C15);

        let next_lines = post_process_prompts(
            &self.base_lines,
            &opts,
            &self.cfg.character,
            &self.cfg.must,
            &self.cfg.ban,
            self.cfg
                .use_workshop_filter
                .then_some(&self.workshop_filter),
            Some(seed),
        );
        let n = next_lines.len();
        self.lines = next_lines.clone();

        if !self.last_meta.is_empty() {
            let service = self.current_service();
            let metas = self.last_meta.clone();
            let _ = self.tokio_rt.spawn_on_tokio(async move {
                if let Err(err) = service
                    .record_postprocessed_prompts(next_lines, metas)
                    .await
                {
                    log::warn!("[ai-composer] Failed to record re-rolled prompts to ledger: {err}");
                }
            });
        }

        self.emit_toast(
            format!("Re-rolled post-processing on {n} prompt(s)"),
            ToastLevel::Success,
            window,
            cx,
        );
        cx.notify();
    }

    fn send_to_comfy(
        &mut self,
        target_lines: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if target_lines.is_empty() || self.is_gpu_busy() {
            return;
        }
        self.send_token = self.send_token.wrapping_add(1);
        let token = self.send_token;
        let cancel = CancellationToken::new();
        self.send_cancel = Some(cancel.clone());
        self.sending = true;
        self.comfy_pct = 1.0;
        self.comfy_stage = "Connecting…".to_string();
        self.error = None;
        cx.notify();

        let (prog_tx, prog_rx) = self.tokio_rt.bridge_stream::<ProgressUpdate>(64);
        let pump = spawn_gpui_event_pump(prog_rx, &cx.entity(), cx, move |upd, this, cx| {
            if this.send_token == token && this.sending {
                this.comfy_pct = upd.pct.clamp(0.0, 100.0);
                if !upd.stage.trim().is_empty() {
                    this.comfy_stage = upd.stage;
                }
                cx.notify();
            }
        });
        self._comfy_progress_task = Some(pump);

        let (width, height, random_sizes) =
            if self.cfg.comfy_size.trim().eq_ignore_ascii_case("random") {
                (
                    None,
                    None,
                    concrete_comfy_size_pool(&self.cfg.custom_comfy_sizes),
                )
            } else {
                let (w, h) = parse_comfy_size(&self.cfg.comfy_size);
                (w, h, Vec::new())
            };
        let template_trimmed = self.cfg.comfy_template.trim();
        let template = (!template_trimmed.is_empty()).then(|| PathBuf::from(template_trimmed));
        let url_trimmed = self.cfg.comfy_url.trim();
        let url = (!url_trimmed.is_empty()).then(|| url_trimmed.to_string());
        let sub_trimmed = self.cfg.comfy_subfolder.trim();
        let subfolder = (!sub_trimmed.is_empty()).then(|| sub_trimmed.to_string());

        let req = ComfySendRequest {
            prompts: target_lines,
            url,
            template,
            subfolder,
            width,
            height,
            random_sizes,
            seed_base: None,
            unload_ml_vram: None,
        };

        let service = self.current_service();
        let Ok(rx) = self.tokio_rt.spawn_tokio_result(async move {
            let sink = ChannelProgressSink::new(prog_tx);
            service.comfy_send(req, Some(&sink), cancel).await
        }) else {
            self.sending = false;
            self.send_cancel = None;
            self.emit_toast("Tokio runtime unavailable", ToastLevel::Error, window, cx);
            cx.notify();
            return;
        };

        let sink = Rc::clone(&self.sink);
        cx.spawn_in(window, async move |weak, async_cx| {
            let recv_res = rx.recv().await;
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if this.send_token != token {
                        return;
                    }
                    this.sending = false;
                    this.send_cancel = None;
                    this.comfy_pct = 0.0;
                    this.comfy_stage.clear();

                    match recv_res {
                        Ok(Ok(ComfySendResult {
                            queued,
                            failed,
                            total,
                            subfolder,
                            errors,
                            ..
                        })) => {
                            if failed > 0 {
                                let first = errors.first().map(String::as_str).unwrap_or("");
                                let msg =
                                    format!("Queued {queued}/{total} in ComfyUI ({failed} failed: {first})");
                                this.error = Some(msg.clone());
                                sink(
                                    ShellViewAction::ShowToast {
                                        message: msg,
                                        level: ToastLevel::Error,
                                    },
                                    window,
                                    cx,
                                );
                            } else {
                                sink(
                                    ShellViewAction::ShowToast {
                                        message: format!(
                                            "Queued {queued}/{total} image(s) in ComfyUI ({subfolder})"
                                        ),
                                        level: ToastLevel::Success,
                                    },
                                    window,
                                    cx,
                                );
                            }
                            this.refresh_comfy_status(cx);
                            this.refresh_ml_status(cx);
                        }
                        Ok(Err(err)) => {
                            let msg = err.to_string();
                            let first_line = msg.lines().next().unwrap_or(&msg).to_string();
                            this.error = Some(msg);
                            sink(
                                ShellViewAction::ShowToast {
                                    message: first_line,
                                    level: ToastLevel::Error,
                                },
                                window,
                                cx,
                            );
                        }
                        Err(_) => {
                            let msg = "ComfyUI send task aborted unexpectedly".to_string();
                            this.error = Some(msg.clone());
                            sink(
                                ShellViewAction::ShowToast {
                                    message: msg,
                                    level: ToastLevel::Error,
                                },
                                window,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub fn set_viewer_folder(&mut self, folder: Option<String>) {
        self.viewer_folder = folder;
    }

    pub fn dialog_initial_dir(&self, preferred: Option<&str>) -> Option<PathBuf> {
        preferred
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                (!self.cfg.comfy_template.trim().is_empty())
                    .then(|| PathBuf::from(&self.cfg.comfy_template))
            })
            .or_else(|| {
                self.viewer_folder
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| {
                self.core
                    .settings
                    .get()
                    .session
                    .folder_path
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
            })
    }

    fn pick_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial_dir = self.dialog_initial_dir(Some(&self.cfg.comfy_template));
        let fut = win32_shell::open_file_dialog_with_filter_at(
            window,
            "Select ComfyUI Template PNG or API JSON",
            "ComfyUI PNG / API JSON",
            &["png", "json"],
            initial_dir.as_deref(),
        );
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, async_cx| {
            let Some(path) = fut.await else {
                return;
            };
            let norm = comfy_core::normalize_path(&path.to_string_lossy());
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.cfg.comfy_template = norm.clone();
                    this.comfy_template_input
                        .update(cx, |s, cx| s.set_value(norm, window, cx));
                    this.schedule_settings_patch(cx);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn save_prompts_to_file(
        &mut self,
        content: String,
        default_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if content.trim().is_empty() {
            return;
        }
        let initial_dir = self.dialog_initial_dir(None);
        let fut = win32_shell::save_file_dialog_with_filter_at(
            window,
            "Save Generated Prompts",
            default_name,
            "Text",
            &["txt"],
            initial_dir.as_deref(),
        );
        let sink = Rc::clone(&self.sink);
        cx.spawn_in(window, async move |_, async_cx| {
            let Some(path) = fut.await else {
                return;
            };
            let write_res = async_cx
                .background_executor()
                .spawn(async move { save_to_file(&path, &content).map(|()| path) })
                .await;
            let _ = async_cx.update(|window, cx| match write_res {
                Ok(saved_path) => sink(
                    ShellViewAction::ShowToast {
                        message: format!("Saved to {}", saved_path.display()),
                        level: ToastLevel::Success,
                    },
                    window,
                    cx,
                ),
                Err(err) => sink(
                    ShellViewAction::ShowToast {
                        message: format!("Save failed: {err}"),
                        level: ToastLevel::Error,
                    },
                    window,
                    cx,
                ),
            });
        })
        .detach();
    }

    fn refresh_self_improve(&mut self, cx: &mut Context<Self>) {
        self.monitor_token = self.monitor_token.wrapping_add(1);
        let token = self.monitor_token;
        self.status_loading = true;
        self.status_error = None;
        cx.notify();

        let service_status = self.current_service();
        let service_monitor = Arc::clone(&service_status);
        let Ok(rx) = self.tokio_rt.spawn_tokio_result(async move {
            let (st_res, mon_res) = tokio::join!(
                service_status.retrain_status(),
                service_monitor.monitor_snapshot()
            );
            (st_res, mon_res)
        }) else {
            self.status_loading = false;
            self.status_error = Some("Tokio runtime unavailable".to_string());
            cx.notify();
            return;
        };

        cx.spawn(async move |weak, async_cx: &mut AsyncApp| {
            let Ok((st_res, mon_res)) = rx.recv().await else {
                return;
            };
            let _ = weak.update(async_cx, |this, cx| {
                if this.monitor_token != token {
                    return;
                }
                this.status_loading = false;
                match st_res {
                    Ok(st) => this.retrain_status = Some(st),
                    Err(err) => this.status_error = Some(err.to_string()),
                }
                match mon_res {
                    Ok(mon) => this.monitor_snapshot = Some(mon),
                    Err(err) => {
                        if this.status_error.is_none() {
                            this.status_error = Some(err.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_sorted_folder(
        &mut self,
        folder_path: String,
        next_done: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let service = self.current_service();
        let folder_req = folder_path.clone();
        let Ok(rx) = self.tokio_rt.spawn_tokio_result(async move {
            service.mark_sorted_folder(&folder_req, next_done).await
        }) else {
            self.emit_toast("Tokio runtime unavailable", ToastLevel::Error, window, cx);
            return;
        };

        let sink = Rc::clone(&self.sink);
        cx.spawn_in(window, async move |weak, async_cx| {
            let recv_res = rx.recv().await;
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| match recv_res {
                    Ok(Ok(SortedFolderMarkResult {
                        path,
                        done,
                        n_keep,
                        n_trash,
                        n_root,
                    })) => {
                        if let Some(st) = &mut this.retrain_status {
                            for f in &mut st.folders {
                                if f.path.eq_ignore_ascii_case(&path)
                                    || f.path.eq_ignore_ascii_case(&folder_path)
                                {
                                    f.done = done;
                                    f.n_keep = n_keep;
                                    f.n_trash = n_trash;
                                    f.n_root = n_root;
                                }
                            }
                        }
                        cx.notify();
                    }
                    Ok(Err(err)) => {
                        let msg = err.to_string();
                        let first = msg.lines().next().unwrap_or(&msg).to_string();
                        sink(
                            ShellViewAction::ShowToast {
                                message: first,
                                level: ToastLevel::Error,
                            },
                            window,
                            cx,
                        );
                    }
                    Err(_) => {}
                });
            });
        })
        .detach();
    }

    fn run_retrain(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_gpu_busy() || self.rolling_back {
            return;
        }
        if !self.current_service().has_injected_ml_client() {
            if self.env_status.is_none() {
                self.probe_env_then(window, cx, Self::run_retrain);
                return;
            }
            if let Some(err) = self.custom_python_error().map(str::to_string) {
                self.status_error = Some(err.clone());
                self.emit_toast(err, ToastLevel::Error, window, cx);
                cx.notify();
                return;
            }
            if self.needs_bootstrap_setup() {
                self.open_bootstrap_confirm_dialog(window, cx);
                return;
            }
        }
        self.retrain_token = self.retrain_token.wrapping_add(1);
        let token = self.retrain_token;
        let cancel = CancellationToken::new();
        self.retrain_cancel = Some(cancel.clone());
        self.retraining = true;
        self.retrain_pct = 1.0;
        self.retrain_stage = "Starting…".to_string();
        self.status_error = None;
        cx.notify();

        let (prog_tx, prog_rx) = self.tokio_rt.bridge_stream::<ProgressUpdate>(64);
        let pump = spawn_gpui_event_pump(prog_rx, &cx.entity(), cx, move |upd, this, cx| {
            if this.retrain_token == token && this.retraining {
                this.retrain_pct = upd.pct.clamp(0.0, 100.0);
                if !upd.stage.trim().is_empty() {
                    this.retrain_stage = upd.stage;
                }
                cx.notify();
            }
        });
        self._retrain_progress_task = Some(pump);

        let device = self.retrain_device.clone();
        let service = self.current_service();
        let Ok(rx) = self.tokio_rt.spawn_tokio_result(async move {
            let sink = ChannelProgressSink::new(prog_tx);
            service.retrain_run(&device, Some(&sink), cancel).await
        }) else {
            self.retraining = false;
            self.retrain_cancel = None;
            self.status_error = Some("Tokio runtime unavailable".to_string());
            self.emit_toast("Tokio runtime unavailable", ToastLevel::Error, window, cx);
            cx.notify();
            return;
        };

        let sink = Rc::clone(&self.sink);
        cx.spawn_in(window, async move |weak, async_cx| {
            let recv_res = rx.recv().await;
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if this.retrain_token != token {
                        return;
                    }
                    this.retraining = false;
                    this.retrain_cancel = None;
                    this.retrain_pct = 0.0;
                    this.retrain_stage.clear();

                    match recv_res {
                        Ok(Ok(val)) => {
                            let parsed = extract_retrain_report(&val);
                            let promoted = parsed.as_ref().is_some_and(|r| r.status == "promoted");
                            this.retrain_report = parsed;
                            sink(
                                ShellViewAction::ShowToast {
                                    message: if promoted {
                                        "Retrain passed safety gate and promoted".to_string()
                                    } else {
                                        "Retrain rejected by safety gate".to_string()
                                    },
                                    level: if promoted {
                                        ToastLevel::Success
                                    } else {
                                        ToastLevel::Error
                                    },
                                },
                                window,
                                cx,
                            );
                            this.refresh_self_improve(cx);
                            this.refresh_ml_status(cx);
                        }
                        Ok(Err(err)) => {
                            let msg = err.to_string();
                            let first = msg.lines().next().unwrap_or(&msg).to_string();
                            this.status_error = Some(msg);
                            sink(
                                ShellViewAction::ShowToast {
                                    message: first,
                                    level: ToastLevel::Error,
                                },
                                window,
                                cx,
                            );
                            this.refresh_ml_status(cx);
                        }
                        Err(_) => {
                            let msg = "Retrain task aborted unexpectedly".to_string();
                            this.status_error = Some(msg.clone());
                            sink(
                                ShellViewAction::ShowToast {
                                    message: msg,
                                    level: ToastLevel::Error,
                                },
                                window,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn confirm_rollback(
        &mut self,
        snapshot_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_gpu_busy() || self.rolling_back {
            return;
        }
        let ctrl = cx.entity().downgrade();
        let snap_for_desc = snapshot_name.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let ctrl_ok = ctrl.clone();
            let snap_ok = snapshot_name.clone();
            alert
                .confirm()
                .centered()
                .width(px(460.))
                .title("Rollback model snapshot")
                .description(format!(
                    "Roll back active models to snapshot \"{snap_for_desc}\"? The current suite will be backed up first."
                ))
                .ok_text("Rollback")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("Cancel")
                .on_ok(move |_, window, cx| {
                    let _ = ctrl_ok.update(cx, |this, cx| {
                        this.execute_rollback(snap_ok.clone(), window, cx);
                    });
                    true
                })
        });
    }

    fn execute_rollback(
        &mut self,
        snapshot_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_gpu_busy() || self.rolling_back {
            return;
        }
        self.rolling_back = true;
        self.status_error = None;
        cx.notify();

        let service = self.current_service();
        let Ok(rx) = self
            .tokio_rt
            .spawn_tokio_result(async move { service.retrain_rollback(&snapshot_name).await })
        else {
            self.rolling_back = false;
            self.emit_toast("Tokio runtime unavailable", ToastLevel::Error, window, cx);
            cx.notify();
            return;
        };

        let sink = Rc::clone(&self.sink);
        cx.spawn_in(window, async move |weak, async_cx| {
            let recv_res = rx.recv().await;
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.rolling_back = false;
                    match recv_res {
                        Ok(Ok(RollbackResult { restored, .. })) => {
                            sink(
                                ShellViewAction::ShowToast {
                                    message: format!("Rolled back to {restored}"),
                                    level: ToastLevel::Success,
                                },
                                window,
                                cx,
                            );
                            this.refresh_self_improve(cx);
                            this.refresh_ml_status(cx);
                        }
                        Ok(Err(err)) => {
                            let msg = err.to_string();
                            let first = msg.lines().next().unwrap_or(&msg).to_string();
                            this.status_error = Some(msg);
                            sink(
                                ShellViewAction::ShowToast {
                                    message: first,
                                    level: ToastLevel::Error,
                                },
                                window,
                                cx,
                            );
                        }
                        Err(_) => {
                            sink(
                                ShellViewAction::ShowToast {
                                    message: "Rollback task aborted".to_string(),
                                    level: ToastLevel::Error,
                                },
                                window,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn confirm_reset_to_base(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_gpu_busy() || self.rolling_back {
            return;
        }
        let is_personalized = self.retrain_status.as_ref().is_some_and(|s| {
            s.active_model.mode.as_deref() != Some("base")
                && format_active_model_badge(&s.active_model) != "Not loaded"
        });
        if !is_personalized {
            return;
        }
        let ctrl = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let ctrl_ok = ctrl.clone();
            let ctrl_confirm = ctrl.clone();
            alert
                .confirm()
                .centered()
                .width(px(480.))
                .title("Reset to Danbooru Base Model")
                .description(
                    "Archive your active personalized Multi-LoRA adapters and user critic checkpoints into a recoverable prev_before_reset_* backup snapshot, unload GPU VRAM, and revert generation to Danbooru Base (Taste-Free)? You can restore this backup anytime in one click from Snapshots & Rollback.",
                )
                .on_ok(move |_, window, cx| {
                    let _ = ctrl_ok.update(cx, |this, cx| {
                        this.execute_reset_to_base(window, cx);
                    });
                    true
                })
                .footer(
                    DialogFooter::new()
                        .gap_2()
                        .child(
                            div()
                                .debug_selector(|| "ai-composer-reset-base-cancel-btn".to_string())
                                .child(
                                    Button::new("ai-composer-reset-base-cancel")
                                        .small()
                                        .secondary()
                                        .h(px(30.))
                                        .label("Cancel")
                                        .on_click(move |_, window, cx| {
                                            window.close_dialog(cx);
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .debug_selector(|| "ai-composer-reset-base-confirm-btn".to_string())
                                .child(
                                    Button::new("ai-composer-reset-base-confirm")
                                        .small()
                                        .danger()
                                        .h(px(30.))
                                        .label("Reset to Base")
                                        .on_click(move |_, window, cx| {
                                            window.close_dialog(cx);
                                            let _ = ctrl_confirm.update(cx, |this, cx| {
                                                this.execute_reset_to_base(window, cx);
                                            });
                                        }),
                                ),
                        ),
                )
        });
    }

    fn execute_reset_to_base(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_gpu_busy() || self.rolling_back {
            return;
        }
        self.resetting_to_base = true;
        self.status_error = None;
        cx.notify();

        let service = self.current_service();
        let Ok(rx) = self
            .tokio_rt
            .spawn_tokio_result(async move { service.reset_to_base().await })
        else {
            self.resetting_to_base = false;
            self.emit_toast("Tokio runtime unavailable", ToastLevel::Error, window, cx);
            cx.notify();
            return;
        };

        let sink = Rc::clone(&self.sink);
        cx.spawn_in(window, async move |weak, async_cx| {
            let recv_res = rx.recv().await;
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.resetting_to_base = false;
                    match recv_res {
                        Ok(Ok(ResetToBaseResult { snapshot, .. })) => {
                            sink(
                                ShellViewAction::ShowToast {
                                    message: format!(
                                        "Reset to Danbooru Base (backup saved: {snapshot})"
                                    ),
                                    level: ToastLevel::Success,
                                },
                                window,
                                cx,
                            );
                            this.refresh_self_improve(cx);
                            this.refresh_ml_status(cx);
                        }
                        Ok(Err(err)) => {
                            let msg = err.to_string();
                            let first = msg.lines().next().unwrap_or(&msg).to_string();
                            this.status_error = Some(msg);
                            sink(
                                ShellViewAction::ShowToast {
                                    message: first,
                                    level: ToastLevel::Error,
                                },
                                window,
                                cx,
                            );
                        }
                        Err(_) => {
                            sink(
                                ShellViewAction::ShowToast {
                                    message: "Reset to Base task aborted".to_string(),
                                    level: ToastLevel::Error,
                                },
                                window,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // Rendering
    // -----------------------------------------------------------------------

    fn render_group_label(text: &'static str) -> AnyElement {
        div()
            .pt_2()
            .pb_0p5()
            .text_xs()
            .font_weight(FontWeight::BOLD)
            .text_color(rgb(theme::TEXT_MUTED))
            .child(text)
            .into_any_element()
    }

    fn render_left_column(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let est_label = estimate_generation_label(self.cfg.count);
        let pair_pct = (self.cfg.pair_share * 100.0).round() as i32;
        let explore_pct = (self.cfg.explore * 100.0).round() as i32;
        let effective_bans = effective_ban_preview(
            self.cfg.use_workshop_filter,
            &self.workshop_filter,
            &self.cfg.ban,
        );
        let show_ban_preview = self.cfg.use_workshop_filter || !self.cfg.ban.trim().is_empty();

        let (comfy_badge_text, comfy_bg, comfy_fg) = match &self.comfy_status {
            None => (
                "ComfyUI: Checking…".to_string(),
                theme::SOLID_BASE,
                theme::TEXT_SECONDARY,
            ),
            Some(st) if st.reachable && (st.running > 0 || st.pending > 0) => (
                format!("Busy ({} run, {} queue)", st.running, st.pending),
                theme::TINT_WARN,
                theme::ACCENT_AMBER_TEXT,
            ),
            Some(st) if st.reachable => (
                "ComfyUI: Ready (idle)".to_string(),
                theme::TINT_SUCCESS,
                theme::ACCENT_EMERALD_TEXT,
            ),
            Some(_) => (
                "ComfyUI: Offline".to_string(),
                theme::SOLID_BASE,
                theme::TEXT_SECONDARY,
            ),
        };
        let comfy_err = self
            .comfy_status
            .as_ref()
            .filter(|s| !s.reachable)
            .and_then(|s| s.error.clone());

        let (ml_badge_text, ml_bg, ml_fg) = if self.ml_checking {
            (
                "ML: Checking…".to_string(),
                theme::SOLID_BASE,
                theme::TEXT_SECONDARY,
            )
        } else if !self.ml_status.ok {
            (
                "ML: Error".to_string(),
                theme::TINT_DANGER,
                theme::ACCENT_RED_TEXT,
            )
        } else if !self.ml_status.running {
            (
                "ML: Idle (not started)".to_string(),
                theme::SOLID_BASE,
                theme::TEXT_SECONDARY,
            )
        } else if self.ml_status.busy || self.ml_status.in_flight > 0 {
            (
                format!("ML: Busy ({} active)", self.ml_status.in_flight.max(1)),
                theme::TINT_WARN,
                theme::ACCENT_AMBER_TEXT,
            )
        } else if self.ml_status.loaded.is_empty() {
            (
                "ML: Ready (VRAM unloaded)".to_string(),
                theme::TINT_INFO,
                theme::ACCENT_BLUE_TEXT,
            )
        } else {
            (
                format!("ML: Ready ({})", self.ml_status.loaded.join(", ")),
                theme::TINT_SUCCESS,
                theme::ACCENT_EMERALD_TEXT,
            )
        };

        let active_pct = if self.bootstrapping {
            self.bootstrap_pct
        } else if self.sending {
            self.comfy_pct
        } else {
            self.produce_pct
        };
        let active_stage = if self.bootstrapping {
            self.bootstrap_stage.clone()
        } else if self.sending {
            self.comfy_stage.clone()
        } else {
            self.produce_stage.clone()
        };
        let busy = self.is_gpu_busy();
        let left_job_active = self.running || self.sending || self.bootstrapping;
        let run_label = if self.cancelling {
            "Cancelling…".to_string()
        } else if self.bootstrapping {
            format!("Setting up… {}%", self.bootstrap_pct.round() as i32)
        } else if self.running {
            match &self.active_device {
                Some(dev) => format!(
                    "Generating ({})… {}%",
                    format_device_badge(dev),
                    self.produce_pct.round() as i32
                ),
                None => format!("Generating… {}%", self.produce_pct.round() as i32),
            }
        } else if self.cfg.auto_send_comfy {
            format!("Generate & Send {}", self.cfg.count)
        } else {
            format!("Generate {} prompts", self.cfg.count)
        };

        let mut scroll_body = div()
            .id("ai-composer-left-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            // Batch
            .child(Self::render_group_label("BATCH"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                    .child("Prompts"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child(format!("{}", self.cfg.count)),
                            ),
                    )
                    .child(Slider::new(&self.count_slider))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(format!(
                                "About {est_label} on GPU (falls back to CPU while ComfyUI renders) — recorded to the prompt ledger."
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                    .child("Girl + boy"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child(format!("{pair_pct}%")),
                            ),
                    )
                    .child(Slider::new(&self.pair_share_slider))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("The rest are one girl alone."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                    .child("Explore"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child(format!("{explore_pct}%")),
                            ),
                    )
                    .child(Slider::new(&self.explore_slider))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("Share drawn via Thompson Sampling across exploration arms (explore_ts, explore_novel)."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .py_1()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                    .child("Avoid near-copies"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child("Penalize drafts closely copying past lines (Jaccard ≥ 0.55)."),
                            ),
                    )
                    .child(
                        Switch::new("ai-composer-anti-near")
                            .xsmall()
                            .checked(self.cfg.anti_near)
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.cfg.anti_near = *checked;
                                this.schedule_settings_patch(cx);
                                cx.notify();
                            })),
                    ),
            )
            // Steer
            .child(Self::render_group_label("STEER"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child("Character"),
                    )
                    .child(Input::new(&self.character_input).small().cleanable(true))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("Fixed step-0 character/appearance (custom names & LoRA triggers preserved)."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child("Include"),
                    )
                    .child(Input::new(&self.must_input).small().cleanable(true))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("In every prompt, placed where the model writes it."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child("Exclude"),
                    )
                    .child(Input::new(&self.ban_input).small().cleanable(true))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("Never chosen."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .py_1()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                    .child("Use Workshop filter bans"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child("Also ban Workshop exact matches (minus exceptions)."),
                            ),
                    )
                    .child(
                        Switch::new("ai-composer-workshop-filter")
                            .xsmall()
                            .checked(self.cfg.use_workshop_filter)
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.cfg.use_workshop_filter = *checked;
                                this.sync_workshop_filter(cx);
                                this.schedule_settings_patch(cx);
                                cx.notify();
                            })),
                    ),
            );

        if show_ban_preview {
            let preview_str = if effective_bans.is_empty() {
                "none (rescued by exceptions)".to_string()
            } else {
                let shown: Vec<&str> = effective_bans.iter().take(12).map(String::as_str).collect();
                if effective_bans.len() > 12 {
                    format!("{}, +{} more", shown.join(", "), effective_bans.len() - 12)
                } else {
                    shown.join(", ")
                }
            };
            scroll_body = scroll_body.child(
                div()
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .bg(rgb(theme::SOLID_BASE))
                    .border_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .text_xs()
                    .text_color(rgb(theme::TEXT_SECONDARY))
                    .child(format!(
                        "Effective bans ({}): {preview_str}",
                        effective_bans.len()
                    )),
            );
        }

        scroll_body = scroll_body
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child("Favour"),
                    )
                    .child(Input::new(&self.boost_input).small().cleanable(true))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("Made likelier, not forced."),
                    ),
            )
            // Post-Processing (Post-FX + Camera Framing & Direction)
            .child(Self::render_group_label("POST-PROCESSING"))
            .child({
                let post_fx_pct = (self.cfg.post_fx_prob * 100.0).round() as i32;
                let mut fx_block = div().flex().flex_col().gap_1p5().child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .py_1()
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_SECONDARY))
                                        .child("Image post-FX"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_MUTED))
                                        .child("Lens, film & lighting finish tags at prompt tail."),
                                ),
                        )
                        .child(
                            div()
                                .debug_selector(|| "ai-composer-post-fx-switch".to_string())
                                .child(
                                    Switch::new("ai-composer-post-fx-switch")
                                        .xsmall()
                                        .checked(self.cfg.post_fx_enabled)
                                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                            this.cfg.post_fx_enabled = *checked;
                                            this.schedule_settings_patch(cx);
                                            cx.notify();
                                        })),
                                ),
                        ),
                );
                if self.cfg.post_fx_enabled {
                    fx_block = fx_block.child(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(rgb(theme::SOLID_CARD))
                            .border_1()
                            .border_color(rgba(theme::BORDER_SUBTLE))
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                                    .child("Apply chance"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                                    .child(format!("{post_fx_pct}%")),
                                            ),
                                    )
                                    .child(Slider::new(&self.post_fx_prob_slider)),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "ai-composer-fx-optical".to_string())
                                    .child(
                                        Checkbox::new("ai-composer-fx-optical")
                                            .xsmall()
                                            .checked(self.cfg.post_fx_optical)
                                            .label("Optical & film (DOF, bokeh, film grain, bloom…)")
                                            .on_change(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    this.cfg.post_fx_optical = *checked;
                                                    this.schedule_settings_patch(cx);
                                                    cx.notify();
                                                },
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "ai-composer-fx-lighting".to_string())
                                    .child(
                                        Checkbox::new("ai-composer-fx-lighting")
                                            .xsmall()
                                            .checked(self.cfg.post_fx_lighting)
                                            .label(
                                                "Lighting & particles (backlighting, light rays…)",
                                            )
                                            .on_change(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    this.cfg.post_fx_lighting = *checked;
                                                    this.schedule_settings_patch(cx);
                                                    cx.notify();
                                                },
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "ai-composer-fx-color".to_string())
                                    .child(
                                        Checkbox::new("ai-composer-fx-color")
                                            .xsmall()
                                            .checked(self.cfg.post_fx_color)
                                            .label(
                                                "Color & stylistic (monochrome, sepia, halftone…)",
                                            )
                                            .on_change(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    this.cfg.post_fx_color = *checked;
                                                    this.schedule_settings_patch(cx);
                                                    cx.notify();
                                                },
                                            )),
                                    ),
                            ),
                    );
                }
                fx_block
            })
            .child({
                let cam_dir_pct = (self.cfg.camera_direction_prob * 100.0).round() as i32;
                let mut cam_block = div().flex().flex_col().gap_1p5().child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .py_1()
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_SECONDARY))
                                        .child("Camera & composition"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_MUTED))
                                        .child(
                                            "Randomize shot distance & non-conflicting 3D angles.",
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .debug_selector(|| "ai-composer-camera-switch".to_string())
                                .child(
                                    Switch::new("ai-composer-camera-switch")
                                        .xsmall()
                                        .checked(self.cfg.camera_enabled)
                                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                            this.cfg.camera_enabled = *checked;
                                            this.schedule_settings_patch(cx);
                                            cx.notify();
                                        })),
                                ),
                        ),
                );
                if self.cfg.camera_enabled {
                    let active_shot_count = self.cfg.camera_shots.len();
                    let shot_summary = match active_shot_count {
                        0 => "Keep base".to_string(),
                        1 => {
                            let tag = &self.cfg.camera_shots[0];
                            let label = CAMERA_SHOT_CATALOG
                                .iter()
                                .find(|(t, _)| *t == tag.as_str())
                                .map(|(_, l)| *l)
                                .unwrap_or(tag.as_str());
                            format!("Pinned: {label}")
                        }
                        n => format!("Random ({n})"),
                    };

                    let mut chips_row = div().flex().flex_wrap().gap_1();
                    for (ix, (shot_tag, short_label)) in CAMERA_SHOT_CATALOG.iter().enumerate() {
                        let active = self.cfg.camera_shots.iter().any(|s| s == shot_tag);
                        let tag_copy = *shot_tag;
                        let slug = shot_tag.replace(' ', "-");
                        let btn = if active {
                            Button::new(("ai-composer-shot-chip", ix))
                                .xsmall()
                                .primary()
                                .label(*short_label)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_camera_shot(tag_copy, cx);
                                }))
                        } else {
                            Button::new(("ai-composer-shot-chip", ix))
                                .xsmall()
                                .secondary()
                                .label(*short_label)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_camera_shot(tag_copy, cx);
                                }))
                        };
                        chips_row = chips_row.child(
                            div()
                                .debug_selector(move || format!("ai-composer-shot-chip-{slug}"))
                                .child(btn),
                        );
                    }

                    cam_block = cam_block.child(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(rgb(theme::SOLID_CARD))
                            .border_1()
                            .border_color(rgba(theme::BORDER_SUBTLE))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(rgb(theme::TEXT_SECONDARY))
                                                            .child("Shot distance"),
                                                    )
                                                    .child(
                                                        div()
                                                            .px_1p5()
                                                            .py_0p5()
                                                            .rounded_sm()
                                                            .bg(rgb(theme::SOLID_BASE))
                                                            .text_xs()
                                                            .text_color(rgb(theme::TEXT_PRIMARY))
                                                            .child(shot_summary),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .child(
                                                        Button::new("ai-composer-shots-standard")
                                                            .xsmall()
                                                            .ghost()
                                                            .label("Standard")
                                                            .on_click(cx.listener(
                                                                |this, _, _, cx| {
                                                                    this.cfg.camera_shots =
                                                                        DEFAULT_CAMERA_SHOTS
                                                                            .iter()
                                                                            .map(|s| {
                                                                                (*s).to_string()
                                                                            })
                                                                            .collect();
                                                                    this.schedule_settings_patch(
                                                                        cx,
                                                                    );
                                                                    cx.notify();
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new("ai-composer-shots-none")
                                                            .xsmall()
                                                            .ghost()
                                                            .label("None")
                                                            .on_click(cx.listener(
                                                                |this, _, _, cx| {
                                                                    this.cfg.camera_shots.clear();
                                                                    this.schedule_settings_patch(
                                                                        cx,
                                                                    );
                                                                    cx.notify();
                                                                },
                                                            )),
                                                    ),
                                            ),
                                    )
                                    .child(chips_row)
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme::TEXT_MUTED))
                                            .child(
                                                "2+ chips = random, 1 chip = pin distance, 0 = keep base framing.",
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                                    .child("Direction chance"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                                    .child(format!("{cam_dir_pct}%")),
                                            ),
                                    )
                                    .child(Slider::new(&self.camera_dir_prob_slider))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme::TEXT_MUTED))
                                            .child(
                                                "Mixes pitch/yaw/roll axes at 1:1, 1:2, 1:3, or 2:3 weights (≤ 1.5).",
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "ai-composer-camera-extreme".to_string())
                                    .child(
                                        Checkbox::new("ai-composer-camera-extreme")
                                            .xsmall()
                                            .checked(self.cfg.camera_extreme_enabled)
                                            .label(
                                                "Allow POV & extreme angles (pov, fisheye, upside-down)",
                                            )
                                            .on_change(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    this.cfg.camera_extreme_enabled = *checked;
                                                    this.schedule_settings_patch(cx);
                                                    cx.notify();
                                                },
                                            )),
                                    ),
                            ),
                    );
                }
                cam_block
            })
            // ComfyUI
            .child(Self::render_group_label("COMFYUI"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgb(comfy_bg))
                            .border_1()
                            .border_color(rgba(theme::BORDER_SUBTLE))
                            .text_xs()
                            .text_color(rgb(comfy_fg))
                            .child(comfy_badge_text),
                    )
                    .child(
                        Button::new("ai-composer-refresh-comfy")
                            .xsmall()
                            .ghost()
                            .disabled(self.comfy_checking)
                            .icon(Icon::new(AssetIconName::RefreshCw))
                            .tooltip("Refresh ComfyUI status")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.refresh_comfy_status(cx);
                            })),
                    ),
            )
            .when_some(comfy_err, |this, err| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::ACCENT_RED_TEXT))
                        .child(err),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child("ComfyUI URL"),
                    )
                    .child(Input::new(&self.comfy_url_input).small()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child("Template PNG"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(div().flex_1().min_w_0().child(Input::new(&self.comfy_template_input).small().cleanable(true)))
                            .child(
                                Button::new("ai-composer-pick-template")
                                    .small()
                                    .ghost()
                                    .icon(Icon::new(AssetIconName::FolderOpen))
                                    .tooltip("Browse ComfyUI PNG or API JSON")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_template(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("Empty uses saved default workflow. Pick any ComfyUI PNG to reuse its workflow."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child("Output folder"),
                    )
                    .child(Input::new(&self.comfy_subfolder_input).small())
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("Subfolder under ComfyUI/output (supports {date})."),
                    ),
            )
            .child({
                let can_remove_custom =
                    is_custom_comfy_size(&self.cfg.custom_comfy_sizes, &self.cfg.comfy_size);
                let mut size_section = div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                    .child("Image size"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .debug_selector(|| {
                                                "ai-composer-size-random-btn".to_string()
                                            })
                                            .child(
                                                Button::new("ai-composer-size-random")
                                                    .xsmall()
                                                    .ghost()
                                                    .icon(Icon::new(AssetIconName::WandSparkles))
                                                    .label("Random")
                                                    .tooltip("Pick random resolution preset")
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.pick_random_comfy_size(window, cx);
                                                    })),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .debug_selector(|| {
                                                "ai-composer-size-add-btn".to_string()
                                            })
                                            .child(
                                                Button::new("ai-composer-size-add")
                                                    .xsmall()
                                                    .ghost()
                                                    .icon(Icon::new(IconName::Plus))
                                                    .label("Add")
                                                    .tooltip("Add custom resolution preset")
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.open_add_size_preset(window, cx);
                                                    })),
                                            ),
                                    )
                                    .when(can_remove_custom, |el| {
                                        el.child(
                                            div()
                                                .debug_selector(|| {
                                                    "ai-composer-size-remove-btn".to_string()
                                                })
                                                .child(
                                                    Button::new("ai-composer-size-remove")
                                                        .xsmall()
                                                        .ghost()
                                                        .icon(Icon::new(AssetIconName::Trash))
                                                        .tooltip("Remove custom resolution preset")
                                                        .on_click(cx.listener(
                                                            |this, _, window, cx| {
                                                                this.remove_selected_custom_size(
                                                                    window, cx,
                                                                );
                                                            },
                                                        )),
                                                ),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .debug_selector(|| "ai-composer-size-select".to_string())
                            .child(Select::new(&self.comfy_size_select).small()),
                    );

                match &self.size_add_state {
                    Some(SizePresetAddState::Entering { error }) => {
                        let err_text = error.clone();
                        size_section = size_section.child(
                            div()
                                .mt_1()
                                .p_2()
                                .rounded_md()
                                .bg(rgb(theme::SOLID_BASE))
                                .border_1()
                                .border_color(rgba(theme::BORDER_DEFAULT))
                                .flex()
                                .flex_col()
                                .gap_1p5()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .debug_selector(|| {
                                                    "ai-composer-size-width-input".to_string()
                                                })
                                                .child(Input::new(&self.size_width_input).xsmall()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(theme::TEXT_MUTED))
                                                .child("×"),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .debug_selector(|| {
                                                    "ai-composer-size-height-input".to_string()
                                                })
                                                .child(
                                                    Input::new(&self.size_height_input).xsmall(),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .debug_selector(|| {
                                                    "ai-composer-size-submit-btn".to_string()
                                                })
                                                .child(
                                                    Button::new("ai-composer-size-submit")
                                                        .xsmall()
                                                        .primary()
                                                        .icon(Icon::new(IconName::Check))
                                                        .tooltip("Add preset (Enter)")
                                                        .on_click(cx.listener(
                                                            |this, _, window, cx| {
                                                                this.submit_size_preset_entry(
                                                                    window, cx,
                                                                );
                                                            },
                                                        )),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .debug_selector(|| {
                                                    "ai-composer-size-cancel-btn".to_string()
                                                })
                                                .child(
                                                    Button::new("ai-composer-size-cancel")
                                                        .xsmall()
                                                        .ghost()
                                                        .icon(Icon::new(IconName::Close))
                                                        .tooltip("Cancel (Esc)")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.size_add_state = None;
                                                            cx.notify();
                                                        })),
                                                ),
                                        ),
                                )
                                .when_some(err_text, |el, msg| {
                                    el.child(
                                        div()
                                            .debug_selector(|| "ai-composer-size-error".to_string())
                                            .text_xs()
                                            .text_color(rgb(theme::ACCENT_RED_TEXT))
                                            .child(msg),
                                    )
                                }),
                        );
                    }
                    Some(SizePresetAddState::ConfirmRotated { width, height }) => {
                        let w = *width;
                        let h = *height;
                        let rotated_label = format_comfy_size_label(h, w);
                        size_section = size_section.child(
                            div()
                                .debug_selector(|| "ai-composer-size-rotate-prompt".to_string())
                                .mt_1()
                                .p_2()
                                .rounded_md()
                                .bg(rgb(theme::TINT_INFO))
                                .border_1()
                                .border_color(rgb(theme::ACCENT_BLUE))
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_PRIMARY))
                                        .child(format!("Also add rotated {rotated_label}?")),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .flex_wrap()
                                        .gap_2()
                                        .child(
                                            div()
                                                .debug_selector(|| {
                                                    "ai-composer-size-add-both-btn".to_string()
                                                })
                                                .child(
                                                    Button::new("ai-composer-size-add-both")
                                                        .xsmall()
                                                        .primary()
                                                        .label("Add Both")
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.commit_new_size_presets(
                                                                    w, h, true, window, cx,
                                                                );
                                                            },
                                                        )),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .debug_selector(|| {
                                                    "ai-composer-size-add-only-btn".to_string()
                                                })
                                                .child(
                                                    Button::new("ai-composer-size-add-only")
                                                        .xsmall()
                                                        .secondary()
                                                        .label(format!("Add {w}×{h} Only"))
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.commit_new_size_presets(
                                                                    w, h, false, window, cx,
                                                                );
                                                            },
                                                        )),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .debug_selector(|| {
                                                    "ai-composer-size-cancel-btn".to_string()
                                                })
                                                .child(
                                                    Button::new("ai-composer-size-rotate-cancel")
                                                        .xsmall()
                                                        .ghost()
                                                        .label("Cancel")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.size_add_state = None;
                                                            cx.notify();
                                                        })),
                                                ),
                                        ),
                                ),
                        );
                    }
                    None => {}
                }

                size_section
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .py_1()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                    .child("Auto-send after generate"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child("Queue all generated prompts into ComfyUI when done."),
                            ),
                    )
                    .child(
                        Switch::new("ai-composer-auto-send")
                            .xsmall()
                            .checked(self.cfg.auto_send_comfy)
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.cfg.auto_send_comfy = *checked;
                                this.schedule_settings_patch(cx);
                                cx.notify();
                            })),
                    ),
            )
            // Setup & Resident ML Controls
            .child(Self::render_group_label("SETUP & RESIDENT ML"))
            .child({
                let active_dev = self
                    .active_device
                    .as_deref()
                    .or(self.ml_status.device.as_deref());
                let (prov_text, prov_bg, prov_fg) = match &self.env_status {
                    Some(st) if st.custom_python_error.is_some() => (
                        st.provenance_badge_text(active_dev),
                        theme::TINT_DANGER,
                        theme::ACCENT_RED_TEXT,
                    ),
                    Some(st) if matches!(
                        st.runtime_provenance,
                        Some(RuntimeProvenance::PortableBesideExe | RuntimeProvenance::PortableAppData)
                    ) => (
                        st.provenance_badge_text(active_dev),
                        theme::TINT_SUCCESS,
                        theme::ACCENT_EMERALD_TEXT,
                    ),
                    Some(st) if st.runtime_provenance.is_some() => (
                        st.provenance_badge_text(active_dev),
                        theme::TINT_INFO,
                        theme::ACCENT_BLUE_TEXT,
                    ),
                    Some(st) => (
                        st.provenance_badge_text(active_dev),
                        theme::TINT_WARN,
                        theme::ACCENT_AMBER_TEXT,
                    ),
                    None => (
                        "Checking runtime…".to_string(),
                        theme::SOLID_BASE,
                        theme::TEXT_SECONDARY,
                    ),
                };
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .child(
                        div()
                            .debug_selector(|| "ai-composer-runtime-provenance-badge".to_string())
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgb(prov_bg))
                            .border_1()
                            .border_color(rgba(theme::BORDER_SUBTLE))
                            .text_xs()
                            .text_color(rgb(prov_fg))
                            .truncate()
                            .child(prov_text),
                    )
                    .when(self.needs_bootstrap_setup(), |d| {
                        d.child(
                            Button::new("ai-composer-setup-inline")
                                .xsmall()
                                .secondary()
                                .disabled(busy)
                                .label("Set Up")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_bootstrap_confirm_dialog(window, cx);
                                })),
                        )
                    })
            })
            .when_some(self.custom_python_error().map(str::to_string), |this, err| {
                this.child(
                    div()
                        .debug_selector(|| "ai-composer-custom-python-error".to_string())
                        .p_1p5()
                        .rounded_sm()
                        .bg(rgb(theme::TINT_DANGER))
                        .border_1()
                        .border_color(rgba(theme::BORDER_DEFAULT))
                        .text_xs()
                        .text_color(rgb(theme::ACCENT_RED_TEXT))
                        .child(err),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child("Python"),
                    )
                    .child(Input::new(&self.python_input).small().cleanable(true))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("Interpreter or venv folder with torch & numpy (auto-discovered when empty)."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .pt_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgb(ml_bg))
                            .border_1()
                            .border_color(rgba(theme::BORDER_SUBTLE))
                            .text_xs()
                            .text_color(rgb(ml_fg))
                            .truncate()
                            .child(ml_badge_text),
                    )
                    .child(
                        Button::new("ai-composer-refresh-ml")
                            .xsmall()
                            .ghost()
                            .disabled(self.ml_checking || self.cancelling)
                            .icon(Icon::new(AssetIconName::RefreshCw))
                            .tooltip("Query resident ML worker status")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.refresh_ml_status(cx);
                            })),
                    )
                    .child(
                        Button::new("ai-composer-unload-vram")
                            .xsmall()
                            .secondary()
                            .disabled(busy)
                            .icon(Icon::new(AssetIconName::Cpu))
                            .label(if self.ml_unloading {
                                "Unloading…"
                            } else {
                                "Unload VRAM"
                            })
                            .tooltip("Free GPU VRAM held by the resident ML worker")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.unload_vram_clicked(window, cx);
                            })),
                    ),
            )
            .when_some(self.ml_status.error.clone(), |this, err| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::ACCENT_RED_TEXT))
                        .child(err),
                )
            })
            .child(Self::render_group_label("HOW A PROMPT IS CHOSEN"))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("Pure Danbooru base + Multi-LoRA (LoRA_ts, LoRA_keep, LoRA_fail) generates eight drafts guided step-by-step by FailurePreferenceCritic. When ComfyUI is idle, Anima's Qwen3-0.6B reranker scores candidates for keep affinity."),
            );

        let footer = div()
            .p_2p5()
            .border_t_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .bg(rgb(theme::SOLID_PANEL))
            .flex()
            .flex_col()
            .gap_1p5()
            .when(left_job_active, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(Progress::new("ai-composer-progress").value(active_pct as f32))
                        .when(!active_stage.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child(active_stage.clone()),
                            )
                        }),
                )
            })
            .when(!left_job_active && self.error.is_some(), |this| {
                this.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(theme::TINT_DANGER))
                        .border_1()
                        .border_color(rgba(theme::BORDER_DEFAULT))
                        .text_xs()
                        .text_color(rgb(theme::ACCENT_RED_TEXT))
                        .child(self.error.clone().unwrap_or_default()),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(div().flex_1().min_w_0().child({
                        let gen_btn = Button::new("ai-composer-generate")
                            .small()
                            .w_full()
                            .disabled(busy)
                            .icon(Icon::new(AssetIconName::WandSparkles))
                            .label(run_label)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.run_produce(window, cx);
                            }));
                        if self.needs_bootstrap_setup() {
                            gen_btn.secondary()
                        } else {
                            gen_btn.primary()
                        }
                    }))
                    .when(left_job_active, |this| {
                        this.child(
                            Button::new("ai-composer-cancel")
                                .small()
                                .danger()
                                .disabled(self.cancelling)
                                .label("Cancel")
                                .tooltip("Cancel immediately (terminates Win32 Job Object)")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.cancel_active_run(window, cx);
                                })),
                        )
                    }),
            );

        div()
            .w(px(360.))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .border_r_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .bg(rgb(theme::SOLID_BASE))
            .flex()
            .flex_col()
            .child(scroll_body)
            .child(footer)
            .into_any_element()
    }

    fn render_prompts_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.bootstrapping {
            let pct = self.bootstrap_pct.clamp(0.0, 100.0);
            let stage = if self.bootstrap_stage.is_empty() {
                "Setting up AI Composer…".to_string()
            } else {
                self.bootstrap_stage.clone()
            };
            return div()
                .flex_1()
                .min_h_0()
                .p_6()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w(px(460.))
                        .p_4()
                        .rounded_lg()
                        .bg(rgb(theme::SOLID_CARD))
                        .border_1()
                        .border_color(rgba(theme::BORDER_DEFAULT))
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(theme::TEXT_PRIMARY))
                                        .child("Setting Up AI Composer"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                                        .child(format!("{}%", pct.round() as i32)),
                                ),
                        )
                        .child(Progress::new("ai-composer-bootstrap-progress").value(pct as f32))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_SECONDARY))
                                .child(stage),
                        )
                        .child(
                            div().flex().justify_end().child(
                                div()
                                    .debug_selector(|| {
                                        "ai-composer-bootstrap-cancel-btn".to_string()
                                    })
                                    .child(
                                        Button::new("ai-composer-bootstrap-cancel")
                                            .small()
                                            .danger()
                                            .h(px(30.))
                                            .label("Cancel")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.cancel_bootstrap(window, cx);
                                            })),
                                    ),
                            ),
                        ),
                )
                .into_any_element();
        }

        if self.lines.is_empty() {
            if let Some(err) = self.custom_python_error().map(str::to_string) {
                return div()
                    .flex_1()
                    .min_h_0()
                    .p_6()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .w(px(460.))
                            .p_4()
                            .rounded_lg()
                            .bg(rgb(theme::TINT_DANGER))
                            .border_1()
                            .border_color(rgba(theme::BORDER_DEFAULT))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(theme::ACCENT_RED_TEXT))
                                    .child("Invalid Custom Python Interpreter"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child(err),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                    .child("Fix the Python path under Setup & Resident ML, or clear it to use the portable runtime."),
                            ),
                    )
                    .into_any_element();
            }

            if self.needs_bootstrap_setup() {
                let env = self.env_status.as_ref().unwrap();
                let rec_tier = env.recommended_tier;
                let rec_bytes = format_bytes(env.required_download_bytes(rec_tier));
                let missing_summary = match (env.missing_base_pack, env.missing_runtime) {
                    (true, true) => format!(
                        "Install the Taste-Free Danbooru Base Model and {} ({rec_bytes}) to generate and personalize prompts locally.",
                        rec_tier.label()
                    ),
                    (true, false) => format!(
                        "Install the Taste-Free Danbooru Base Model & Worker Scripts pack ({rec_bytes}) to start generating prompts."
                    ),
                    (false, true) => format!(
                        "Install the {} ({rec_bytes}) to start the local AI Composer worker.",
                        rec_tier.label()
                    ),
                    (false, false) => "AI Composer setup required.".to_string(),
                };

                return div()
                    .flex_1()
                    .min_h_0()
                    .p_6()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .debug_selector(|| "ai-composer-setup-empty-card".to_string())
                            .w(px(460.))
                            .p_4()
                            .rounded_lg()
                            .bg(rgb(theme::SOLID_CARD))
                            .border_1()
                            .border_color(rgba(theme::BORDER_DEFAULT))
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child("Set Up AI Composer"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                    .child(missing_summary),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child("Nothing is downloaded until you confirm. Library browsing, Triage, Workshop, Tag Taxonomy, Recombiner, and ComfyUI work without downloading."),
                            )
                            .child(
                                div()
                                    .pt_1()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .debug_selector(|| {
                                                "ai-composer-setup-cta-btn".to_string()
                                            })
                                            .child(
                                                Button::new("ai-composer-setup-cta")
                                                    .small()
                                                    .primary()
                                                    .h(px(32.))
                                                    .icon(Icon::new(AssetIconName::Download))
                                                    .label("Set Up AI Composer")
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.open_bootstrap_confirm_dialog(
                                                            window, cx,
                                                        );
                                                    })),
                                            ),
                                    ),
                            ),
                    )
                    .into_any_element();
            }

            return div()
                .flex_1()
                .min_h_0()
                .p_4()
                .text_xs()
                .text_color(rgb(theme::TEXT_MUTED))
                .child("No prompts yet — Generate makes a batch")
                .into_any_element();
        }

        let count = self.lines.len();
        let list = uniform_list(
            "ai-composer-prompts-list",
            count,
            cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                let disabled_send = this.is_gpu_busy();
                let mut rows = Vec::with_capacity(range.len());
                for ix in range {
                    let Some(prompt) = this.lines.get(ix).cloned() else {
                        continue;
                    };
                    let prompt_send = prompt.clone();
                    let prompt_copy = prompt.clone();
                    let prompt_save = prompt.clone();
                    rows.push(
                        div()
                            .id(("ai-prompt-row", ix))
                            .w_full()
                            .h(px(PROMPT_ROW_HEIGHT_PX))
                            .px_2()
                            .flex()
                            .items_center()
                            .gap_2()
                            .rounded_sm()
                            .hover(|s| s.bg(rgb(theme::SOLID_ELEMENT)))
                            .child(
                                div()
                                    .w(px(36.))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child(format!("#{}", ix + 1)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .truncate()
                                    .child(prompt),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        Button::new(("ai-prompt-send", ix))
                                            .xsmall()
                                            .ghost()
                                            .disabled(disabled_send)
                                            .icon(Icon::new(AssetIconName::Send))
                                            .tooltip("Send this prompt to ComfyUI")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.send_to_comfy(
                                                    vec![prompt_send.clone()],
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new(("ai-prompt-copy", ix))
                                            .xsmall()
                                            .ghost()
                                            .icon(Icon::new(AssetIconName::Copy))
                                            .tooltip("Copy prompt")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    prompt_copy.clone(),
                                                ));
                                                this.emit_toast(
                                                    format!("Copied prompt #{}", ix + 1),
                                                    ToastLevel::Success,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new(("ai-prompt-save", ix))
                                            .xsmall()
                                            .ghost()
                                            .icon(Icon::new(AssetIconName::Save))
                                            .tooltip("Save prompt to .txt")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.save_prompts_to_file(
                                                    prompt_save.clone(),
                                                    &format!("v3_prompt_{}.txt", ix + 1),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    ),
                            ),
                    );
                }
                rows
            }),
        )
        .track_scroll(&self.prompts_scroll_handle)
        .size_full();

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .p_1p5()
            .child(list)
            .into_any_element()
    }

    fn render_self_improve_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let mut col = div()
            .id("ai-composer-improve-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .p_3()
            .flex()
            .flex_col()
            .gap_3();

        if let Some(err) = &self.status_error {
            col = col.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(theme::TINT_DANGER))
                    .border_1()
                    .border_color(rgba(theme::BORDER_DEFAULT))
                    .text_xs()
                    .text_color(rgb(theme::ACCENT_RED_TEXT))
                    .child(err.clone()),
            );
        }

        // 1. Active Multi-LoRA Suite & Policy
        let active_badge = self
            .retrain_status
            .as_ref()
            .map(|s| format_active_model_badge(&s.active_model))
            .unwrap_or_else(|| "Not loaded".to_string());
        let is_base_mode = self
            .retrain_status
            .as_ref()
            .is_some_and(|s| s.active_model.mode.as_deref() == Some("base"));
        let is_personalized = !is_base_mode && active_badge != "Not loaded";
        let badge_color = if is_base_mode {
            rgb(theme::ACCENT_BLUE_TEXT)
        } else if is_personalized {
            rgb(theme::ACCENT_GREEN_TEXT)
        } else {
            rgb(theme::TEXT_SECONDARY)
        };

        let mut suite_card = div()
            .p_2p5()
            .rounded_md()
            .bg(rgb(theme::SOLID_CARD))
            .border_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("ACTIVE MULTI-LORA SUITE"),
                    )
                    .child(
                        div()
                            .debug_selector(|| "ai-composer-active-model-badge".to_string())
                            .text_xs()
                            .font_weight(if is_base_mode || is_personalized {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(badge_color)
                            .child(active_badge),
                    ),
            );

        if let Some(st) = &self.retrain_status {
            let ex = &st.policy.exploit;
            let ex_stat = st.policy.arm_stats.get("exploit");
            let mut arms_row = div().flex().flex_wrap().gap_1p5().child(
                div()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .bg(rgb(theme::SOLID_BASE))
                    .border_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .text_xs()
                    .text_color(rgb(theme::TEXT_PRIMARY))
                    .child(format!(
                        "exploit (TS {:.2} / Keep {:.2}): {}",
                        ex.w_ts,
                        ex.w_keep,
                        format_arm_pct(
                            ex_stat.map(|a| a.k).unwrap_or(0),
                            ex_stat.map(|a| a.n).unwrap_or(0)
                        )
                    )),
            );

            for (name, weights) in &st.policy.explore_arms {
                let stat = st.policy.arm_stats.get(name);
                arms_row = arms_row.child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(theme::SOLID_BASE))
                        .border_1()
                        .border_color(rgba(theme::BORDER_SUBTLE))
                        .text_xs()
                        .text_color(rgb(theme::TEXT_SECONDARY))
                        .child(format!(
                            "{name} (novel {:.1}): {}",
                            weights.novel_bonus,
                            format_arm_pct(
                                stat.map(|a| a.k).unwrap_or(0),
                                stat.map(|a| a.n).unwrap_or(0)
                            )
                        )),
                );
            }
            suite_card = suite_card.child(arms_row);
        }

        let suite_hint = if is_personalized {
            "Personalized adapters active — reset archives a recoverable snapshot"
        } else if is_base_mode {
            "Pure taste-free Danbooru Base Model active"
        } else {
            "No active suite loaded"
        };
        suite_card = suite_card.child(
            div()
                .pt_1()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(suite_hint),
                )
                .child(
                    div()
                        .debug_selector(|| "ai-composer-reset-base-btn".to_string())
                        .child(
                            Button::new("ai-composer-reset-base")
                                .small()
                                .danger()
                                .h(px(30.))
                                .disabled(
                                    !is_personalized || self.is_gpu_busy() || self.rolling_back,
                                )
                                .icon(Icon::new(AssetIconName::RotateCcw))
                                .label(if self.resetting_to_base {
                                    "Resetting…"
                                } else {
                                    "Reset to Base"
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.confirm_reset_to_base(window, cx);
                                })),
                        ),
                ),
        );
        col = col.child(suite_card);

        // 2. Live Monitor (`monitor_snapshot()`)
        let mut monitor_card = div()
            .p_2p5()
            .rounded_md()
            .bg(rgb(theme::SOLID_CARD))
            .border_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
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
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("LIVE MONITOR"),
                    )
                    .when_some(self.monitor_snapshot.as_ref(), |d, mon| {
                        let lock_label = format_supervisor_lock(mon.supervisor_lock);
                        let (lock_bg, lock_fg) = match mon.supervisor_lock {
                            SupervisorLockStatus::Locked => {
                                (theme::TINT_WARN, theme::ACCENT_AMBER_TEXT)
                            }
                            SupervisorLockStatus::Unlocked => {
                                (theme::TINT_SUCCESS, theme::ACCENT_EMERALD_TEXT)
                            }
                            _ => (theme::SOLID_BASE, theme::TEXT_SECONDARY),
                        };
                        d.child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(lock_bg))
                                .text_xs()
                                .text_color(rgb(lock_fg))
                                .child(format!("Supervisor: {lock_label}")),
                        )
                    }),
            );

        if let Some(mon) = &self.monitor_snapshot {
            monitor_card = monitor_card.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_SECONDARY))
                    .child(format!(
                        "Jobs — pending: {} | running: {} | done: {} | failed: {} (total {})",
                        mon.jobs.pending,
                        mon.jobs.running,
                        mon.jobs.done,
                        mon.jobs.failed,
                        mon.jobs.total
                    ))
                    .when_some(mon.gpu.as_ref(), |d, gpu| {
                        d.child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(theme::TINT_INFO))
                                .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                                .child(format!(
                                    "GPU: {} / {} MB ({}% util)",
                                    gpu.memory_used_mb, gpu.memory_total_mb, gpu.utilization_pct
                                )),
                        )
                    }),
            );

            if let Some(latest_log) = mon.logs.last() {
                let log_detail = match &latest_log.latest {
                    Some(ep) => format!(
                        "{}: {} — epoch {}{} ({}) train {:.3} / held {:.3} (ppl {})",
                        latest_log.file_name,
                        format_training_state(latest_log.state),
                        ep.epoch,
                        if ep.pretraining { " pretrain" } else { "" },
                        ep.device.as_deref().unwrap_or("?"),
                        ep.train_loss,
                        ep.held_out_loss,
                        ep.perplexity
                    ),
                    None => format!(
                        "{}: {}",
                        latest_log.file_name,
                        format_training_state(latest_log.state)
                    ),
                };
                monitor_card = monitor_card.child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(log_detail),
                );
            }
        } else {
            monitor_card =
                monitor_card.child(div().text_xs().text_color(rgb(theme::TEXT_MUTED)).child(
                    if self.status_loading {
                        "Collecting monitor snapshot…"
                    } else {
                        "No monitor snapshot yet."
                    },
                ));
        }
        col = col.child(monitor_card);

        // 3. Training Scan Root + Sorted Folders Checklist
        let training_root_empty = self.cfg.training_output_dir.trim().is_empty();
        let training_root_display = if training_root_empty {
            "Not set — scanning Authorized Library Folders".to_string()
        } else {
            self.cfg.training_output_dir.clone()
        };
        let training_root_card = div()
            .p_2p5()
            .rounded_md()
            .bg(rgb(theme::SOLID_CARD))
            .border_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("TRAINING SCAN ROOT"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("Authorized Library Folders are automatically included"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(|| "ai-composer-training-root-value".to_string())
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .bg(rgb(theme::SOLID_BASE))
                            .border_1()
                            .border_color(rgba(theme::BORDER_SUBTLE))
                            .text_xs()
                            .text_color(if training_root_empty {
                                rgb(theme::TEXT_MUTED)
                            } else {
                                rgb(theme::TEXT_PRIMARY)
                            })
                            .truncate()
                            .child(training_root_display),
                    )
                    .child(
                        Button::new("ai-composer-pick-training-root")
                            .debug_selector(|| "ai-composer-pick-training-root-btn".to_string())
                            .xsmall()
                            .ghost()
                            .disabled(self.retraining || self.rolling_back)
                            .label("Browse…")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick_training_root(window, cx);
                            })),
                    )
                    .child(
                        Button::new("ai-composer-clear-training-root")
                            .debug_selector(|| "ai-composer-clear-training-root-btn".to_string())
                            .xsmall()
                            .ghost()
                            .disabled(training_root_empty || self.retraining || self.rolling_back)
                            .label("Clear")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.clear_training_root(cx);
                            })),
                    ),
            );
        col = col.child(training_root_card);

        let mut folders_section = div().flex().flex_col().gap_1p5().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("SORTED FOLDERS (KEEP / PASS / TRASH)"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("Authorized Library Folders & central _Keep auto-included"),
                ),
        );

        let mut folders_list = div()
            .id("ai-composer-sorted-folders")
            .max_h(px(210.))
            .overflow_y_scrollbar()
            .flex()
            .flex_col()
            .gap_1();

        match self.retrain_status.as_ref().map(|s| &s.folders) {
            Some(folders) if !folders.is_empty() => {
                for (ix, f) in folders.iter().enumerate() {
                    let path = f.path.clone();
                    let next_done = !f.done;
                    folders_list = folders_list.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_2()
                            .py_1p5()
                            .rounded_md()
                            .bg(rgb(theme::SOLID_CARD))
                            .border_1()
                            .border_color(rgba(theme::BORDER_SUBTLE))
                            .child(
                                div().flex_1().min_w_0().child(
                                    Checkbox::new(("ai-folder-check", ix))
                                        .xsmall()
                                        .checked(f.done)
                                        .label(f.label.clone())
                                        .on_change(cx.listener(move |this, _, window, cx| {
                                            this.toggle_sorted_folder(
                                                path.clone(),
                                                next_done,
                                                window,
                                                cx,
                                            );
                                        })),
                                ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child(format!(
                                        "K:{} | T:{} | Pass:{}",
                                        f.n_keep, f.n_trash, f.n_root
                                    )),
                            ),
                    );
                }
            }
            _ => {
                folders_list =
                    folders_list.child(div().text_xs().text_color(rgb(theme::TEXT_MUTED)).child(
                        if self.status_loading {
                            "Scanning output folders…"
                        } else {
                            "No sorted candidate folders found."
                        },
                    ));
            }
        }
        folders_section = folders_section.child(folders_list);
        col = col.child(folders_section);

        // 4. Retrain & Verify + Live Progress
        let retrain_btn_label = if self.retraining {
            format!("Retraining {}%", self.retrain_pct.round() as i32)
        } else {
            "Retrain & Verify".to_string()
        };
        let retrain_card = div()
            .p_2p5()
            .rounded_md()
            .bg(rgb(theme::SOLID_CARD))
            .border_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child("Device"),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Select::new(&self.retrain_device_select)
                                .small()
                                .disabled(self.is_gpu_busy()),
                        ),
                    )
                    .child(
                        Button::new("ai-composer-retrain-run")
                            .small()
                            .primary()
                            .disabled(self.is_gpu_busy() || self.rolling_back)
                            .icon(Icon::new(AssetIconName::Sparkles))
                            .label(retrain_btn_label)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.run_retrain(window, cx);
                            })),
                    )
                    .when(self.retraining, |this| {
                        this.child(
                            Button::new("ai-composer-retrain-cancel")
                                .small()
                                .danger()
                                .disabled(self.cancelling)
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.cancel_active_run(window, cx);
                                })),
                        )
                    }),
            )
            .when(self.retraining, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            Progress::new("ai-composer-retrain-progress")
                                .value(self.retrain_pct as f32),
                        )
                        .when(!self.retrain_stage.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child(self.retrain_stage.clone()),
                            )
                        }),
                )
            });
        col = col.child(retrain_card);

        // 5. Offline Safety Gate Report
        if let Some(rep) = &self.retrain_report {
            let promoted = rep.status == "promoted";
            let dpo_text = if rep.dpo_skipped {
                format!(
                    "DPO pref acc: skipped ({})",
                    rep.dpo_reason.as_deref().unwrap_or("")
                )
            } else {
                format!("DPO pref acc: {}", format_opt_metric(rep.dpo_pref_acc))
            };
            let mut report_card = div()
                .p_2p5()
                .rounded_md()
                .bg(rgb(theme::SOLID_CARD))
                .border_1()
                .border_color(rgba(theme::BORDER_SUBTLE))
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
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child("OFFLINE SAFETY GATE"),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(if promoted {
                                    theme::TINT_SUCCESS
                                } else {
                                    theme::TINT_DANGER
                                }))
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(if promoted {
                                    theme::ACCENT_EMERALD_TEXT
                                } else {
                                    theme::ACCENT_RED_TEXT
                                }))
                                .child(rep.status.to_uppercase()),
                        ),
                );

            if !rep.reasons.is_empty() {
                report_card = report_card.child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::ACCENT_RED_TEXT))
                        .child(format!("Blocked: {}", rep.reasons.join("; "))),
                );
            }

            report_card = report_card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_SECONDARY))
                    .child(dpo_text)
                    .child(format!(
                        "Critic Trash AUC: {} → {}",
                        format_opt_metric(rep.critic_old_trash_auc),
                        format_opt_metric(rep.critic_new_trash_auc)
                    ))
                    .child(format!(
                        "Sim diversity: {} → {}",
                        format_opt_metric(rep.base_unique_tag_ratio),
                        format_opt_metric(rep.staged_unique_tag_ratio)
                    ))
                    .child(format!(
                        "Near-copy rate: {} → {}",
                        format_opt_metric(rep.base_near_copy_rate),
                        format_opt_metric(rep.staged_near_copy_rate)
                    ))
                    .when(rep.qwen_present, |d| {
                        d.child(format!(
                            "Qwen3 Keep AUC: {} → {}",
                            format_opt_metric(rep.qwen_old_keep_auc),
                            format_opt_metric(rep.qwen_new_keep_auc)
                        ))
                    }),
            );
            col = col.child(report_card);
        }

        // 6. Snapshots & Rollback
        let mut snaps_section = div().flex().flex_col().gap_1p5().child(
            div()
                .text_xs()
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(theme::TEXT_MUTED))
                .child("SNAPSHOTS & ROLLBACK"),
        );

        match self.retrain_status.as_ref().map(|s| &s.snapshots) {
            Some(snaps) if !snaps.is_empty() => {
                for (ix, s) in snaps.iter().enumerate() {
                    let kind_label = if s.has_reranker {
                        "(suite + critic + qwen3)"
                    } else if s.has_critic {
                        "(suite + critic)"
                    } else {
                        "(suite)"
                    };
                    let snap_name = s.name.clone();
                    snaps_section = snaps_section.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_2p5()
                            .py_1p5()
                            .rounded_md()
                            .bg(rgb(theme::SOLID_CARD))
                            .border_1()
                            .border_color(rgba(theme::BORDER_SUBTLE))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                    .child(format!("{} {kind_label}", s.name)),
                            )
                            .child(
                                Button::new(("ai-composer-rollback", ix))
                                    .xsmall()
                                    .ghost()
                                    .disabled(self.is_gpu_busy() || self.rolling_back)
                                    .icon(Icon::new(AssetIconName::RotateCcw))
                                    .label("Rollback")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.confirm_rollback(snap_name.clone(), window, cx);
                                    })),
                            ),
                    );
                }
            }
            _ => {
                snaps_section = snaps_section.child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("No backup snapshots yet."),
                );
            }
        }
        col = col.child(snaps_section);

        col.into_any_element()
    }
}

impl Render for AiComposerController {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let prompt_count = self.lines.len();
        let right_tab = self.right_tab;
        let busy = self.is_gpu_busy();

        let tab_bar = TabBar::new("ai-composer-right-tabs")
            .segmented()
            .small()
            .selected_index(right_tab.index())
            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                let next = RightTab::from_index(*ix);
                this.right_tab = next;
                if next == RightTab::SelfImprove
                    && this.retrain_status.is_none()
                    && !this.status_loading
                    && this.status_error.is_none()
                {
                    this.refresh_self_improve(cx);
                }
                cx.notify();
            }))
            .children([
                Tab::new().label(format!("Prompts ({prompt_count})")),
                Tab::new().label("Self-Improve"),
            ]);

        let mut right_header = div()
            .h(px(36.))
            .flex_shrink_0()
            .px_2p5()
            .border_b_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .bg(rgb(theme::SOLID_PANEL))
            .flex()
            .items_center()
            .gap_1p5()
            .child(tab_bar)
            .child(div().flex_1());

        if let Some(dev) = &self.active_device {
            let cuda = dev.starts_with("cuda");
            right_header = right_header.child(
                div()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(rgb(if cuda {
                        theme::TINT_SUCCESS
                    } else {
                        theme::SOLID_BASE
                    }))
                    .border_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .text_xs()
                    .text_color(rgb(if cuda {
                        theme::ACCENT_EMERALD_TEXT
                    } else {
                        theme::TEXT_SECONDARY
                    }))
                    .child(format_device_badge(dev)),
            );
        }

        right_header = match right_tab {
            RightTab::Prompts => right_header
                .child(
                    div()
                        .debug_selector(|| "ai-composer-reroll-btn".to_string())
                        .child(
                            Button::new("ai-composer-reroll")
                                .xsmall()
                                .secondary()
                                .disabled(self.base_lines.is_empty() || busy)
                                .icon(Icon::new(AssetIconName::RefreshCw))
                                .label("Re-roll")
                                .tooltip(
                                    "Re-apply camera & post-FX randomization on current base prompts without GPU inference",
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.reroll_post_process(window, cx);
                                })),
                        ),
                )
                .child(div().debug_selector(|| "ai-composer-send-all-btn".to_string()).child({
                    let send_btn = Button::new("ai-composer-send-all")
                        .xsmall()
                        .disabled(self.lines.is_empty() || busy)
                        .icon(Icon::new(AssetIconName::Send))
                        .label(if self.sending {
                            format!("Sending… {}%", self.comfy_pct.round() as i32)
                        } else {
                            "Send to ComfyUI".to_string()
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            let all = this.lines.clone();
                            this.send_to_comfy(all, window, cx);
                        }));
                    if self.needs_bootstrap_setup() {
                        send_btn.secondary()
                    } else {
                        send_btn.primary()
                    }
                }))
                .child(
                    Button::new("ai-composer-copy-all")
                        .xsmall()
                        .ghost()
                        .disabled(self.lines.is_empty())
                        .icon(Icon::new(AssetIconName::Copy))
                        .label("Copy")
                        .on_click(cx.listener(|this, _, window, cx| {
                            let n = this.lines.len();
                            cx.write_to_clipboard(ClipboardItem::new_string(this.lines.join("\n")));
                            this.emit_toast(
                                format!("Copied {n} prompt(s)"),
                                ToastLevel::Success,
                                window,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("ai-composer-save-all")
                        .xsmall()
                        .ghost()
                        .disabled(self.lines.is_empty())
                        .icon(Icon::new(AssetIconName::Download))
                        .label("Save")
                        .on_click(cx.listener(|this, _, window, cx| {
                            let content = this.lines.join("\n");
                            this.save_prompts_to_file(content, "v3_prompts.txt", window, cx);
                        })),
                ),
            RightTab::SelfImprove => right_header.child(
                Button::new("ai-composer-refresh-improve")
                    .xsmall()
                    .ghost()
                    .disabled(self.status_loading || self.is_gpu_busy())
                    .icon(Icon::new(AssetIconName::RefreshCw))
                    .label("Refresh")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.refresh_self_improve(cx);
                    })),
            ),
        };

        let right_body = match right_tab {
            RightTab::Prompts => self.render_prompts_tab(cx),
            RightTab::SelfImprove => self.render_self_improve_tab(cx),
        };

        div()
            .size_full()
            .min_h_0()
            .flex()
            .bg(rgb(theme::SOLID_NESTED))
            .child(self.render_left_column(cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(right_header)
                    .child(right_body),
            )
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tempfile::tempdir;

    #[test]
    fn ai_composer_ml_status_no_spawn_and_shutdown_hook_runs_on_tokio() {
        let dir = tempdir().unwrap();
        let base_cfg = ComposerConfig {
            app_data_dir: dir.path().to_path_buf(),
            python_override: Some(
                dir.path()
                    .join("nonexistent_python_binary.exe")
                    .to_string_lossy()
                    .into_owned(),
            ),
            query_gpu_in_monitor: false,
            ..Default::default()
        };

        let shared = Arc::new(SharedAiComposerService::from_base_config(base_cfg));
        let mut rt = AppTokioRuntime::new().expect("create AppTokioRuntime");

        // Register shutdown hook in the exact way Wave 2 `main.rs` wires `ai-composer-ml`.
        let hook_ran = Arc::new(AtomicBool::new(false));
        let hook_flag = Arc::clone(&hook_ran);
        let shared_for_hook = Arc::clone(&shared);
        rt.register_shutdown_hook(
            "ai-composer-ml",
            Box::new(move || {
                Box::pin(async move {
                    shared_for_hook.shutdown().await;
                    hook_flag.store(true, Ordering::Release);
                })
            }),
        );

        let svc = shared.get_or_create(
            &dir.path()
                .join("nonexistent_python_binary.exe")
                .to_string_lossy(),
            Some(&rt),
        );

        // `ml_status()` before any `produce`/`retrain` MUST return `running: false` immediately
        // without trying to spawn the nonexistent Python executable.
        let rx = rt
            .spawn_tokio_result(async move { svc.ml_status().await })
            .expect("spawn ml_status");
        let status_val = rx
            .recv_blocking()
            .expect("channel")
            .expect("ml_status must succeed without spawning Python");
        let summary = parse_ml_status_summary(&status_val);
        assert!(summary.ok);
        assert!(!summary.running);
        assert!(!summary.busy);
        assert_eq!(summary.in_flight, 0);

        rt.shutdown(Duration::from_secs(2));
        assert!(hook_ran.load(Ordering::Acquire));
        assert!(shared.current().is_none());
    }

    #[test]
    fn comfy_size_parsing_and_effective_ban_preview() {
        assert_eq!(parse_comfy_size("template"), (None, None));
        assert_eq!(parse_comfy_size(""), (None, None));
        assert_eq!(parse_comfy_size("0x1024"), (None, None));
        assert_eq!(parse_comfy_size("896x1152"), (Some(896), Some(1152)));
        assert_eq!(parse_comfy_size("1152X896"), (Some(1152), Some(896)));
        assert_eq!(parse_comfy_size(" 1024 x 1024 "), (Some(1024), Some(1024)));

        let wf = WorkshopFilter {
            exact_match: vec![
                "glasses".to_string(),
                "blue_eyes".to_string(),
                "hatsune miku".to_string(),
            ],
            exceptions: vec!["blue eyes".to_string()],
            ..Default::default()
        };

        // Workshop toggle OFF: only explicit bans apply.
        let off = effective_ban_preview(false, &wf, "furry, glasses");
        assert_eq!(off, vec!["furry".to_string(), "glasses".to_string()]);

        // Workshop toggle ON: merges explicit bans + Workshop exact_match minus exceptions,
        // deduplicating across underscore/space normalization.
        let on = effective_ban_preview(true, &wf, "furry, glasses");
        assert_eq!(
            on,
            vec![
                "furry".to_string(),
                "glasses".to_string(),
                "hatsune miku".to_string(),
            ]
        );
    }

    #[test]
    fn cancel_token_aborts_and_invalidates_stale_completion() {
        let mut active_token: u64 = 1;
        let cancel = CancellationToken::new();
        let child_cancel = cancel.clone();

        // Simulate starting a second/cancelled run:
        cancel.cancel();
        active_token += 1;

        assert!(child_cancel.is_cancelled());
        // Late completion carrying token 1 must be ignored when active_token == 2.
        let stale_completion_token = 1u64;
        assert_ne!(stale_completion_token, active_token);

        // Also verify `AiComposerService::produce` rejects immediately on cancelled token
        // without spawning Python.
        let dir = tempdir().unwrap();
        let svc = AiComposerService::new(ComposerConfig {
            app_data_dir: dir.path().to_path_buf(),
            python_override: Some("nonexistent_python.exe".to_string()),
            ..Default::default()
        });
        let rt = AppTokioRuntime::new().unwrap();
        let rx = rt
            .spawn_tokio_result(async move {
                svc.produce(ProduceRequest::default(), None, child_cancel)
                    .await
            })
            .unwrap();
        let err = rx
            .recv_blocking()
            .unwrap()
            .expect_err("cancelled produce must fail immediately");
        assert!(err.to_string().to_lowercase().contains("cancel"));
    }

    #[test]
    fn shared_ai_composer_service_recreates_on_python_override_change_and_shuts_down_old() {
        let dir = tempdir().unwrap();
        let shared = SharedAiComposerService::new(dir.path().to_path_buf());
        let rt = AppTokioRuntime::new().unwrap();

        assert!(shared.current().is_none());
        let s1 = shared.get_or_create("", Some(&rt));
        assert_eq!(shared.current_python_key().as_deref(), Some(""));
        let s1_same = shared.get_or_create("   ", Some(&rt));
        assert!(Arc::ptr_eq(&s1, &s1_same));

        let s2 = shared.get_or_create("C:/venv/py", Some(&rt));
        assert!(!Arc::ptr_eq(&s1, &s2));
        assert_eq!(shared.current_python_key().as_deref(), Some("C:/venv/py"));
        assert_eq!(s2.config().python_override.as_deref(), Some("C:/venv/py"));
    }

    #[test]
    fn retrain_gate_report_and_device_formatting() {
        assert_eq!(format_device_badge("cuda+qwen3"), "GPU + Qwen3");
        assert_eq!(format_device_badge("cuda"), "GPU");
        assert_eq!(format_device_badge("cpu"), "CPU");

        assert_eq!(format_arm_pct(0, 0), "—");
        assert_eq!(format_arm_pct(3, 4), "75.0% (3/4)");
        assert_eq!(estimate_generation_label(200), "24s");
        assert_eq!(estimate_generation_label(1000), "1.6 min");

        let val = serde_json::json!({
            "status": "rejected",
            "reasons": ["near_copy_rate too high"],
            "snapshot_dir": "prev_20261129",
            "metrics": {
                "dpo": { "skipped": false, "pref_acc": 0.812 },
                "critic": { "old_trash_auc": 0.71, "new_trash_auc": 0.78 },
                "qwen_reranker": { "old_keep_auc": 0.65, "new_keep_auc": 0.74 },
                "gate": {
                    "base_sim": { "unique_tag_ratio": 0.41, "near_copy_rate": 0.09 },
                    "staged_sim": { "unique_tag_ratio": 0.44, "near_copy_rate": 0.19 }
                }
            }
        });
        let rep = extract_retrain_report(&val).unwrap();
        assert_eq!(rep.status, "rejected");
        assert_eq!(rep.reasons, vec!["near_copy_rate too high".to_string()]);
        assert_eq!(rep.dpo_pref_acc, Some(0.812));
        assert_eq!(rep.critic_new_trash_auc, Some(0.78));
        assert!(rep.qwen_present);
        assert_eq!(rep.qwen_new_keep_auc, Some(0.74));
        assert_eq!(rep.staged_near_copy_rate, Some(0.19));
    }

    fn init_ai_composer_test_app(
        app_dir: &std::path::Path,
        shared_service: Arc<SharedAiComposerService>,
        toast_log: Rc<std::cell::RefCell<Vec<(String, ToastLevel)>>>,
        cx: &mut gpui_kit::TestAppContext,
    ) -> (gpui_kit::VisualTestContext, Entity<AiComposerController>) {
        struct Harness {
            ctrl: Entity<AiComposerController>,
        }
        impl Render for Harness {
            fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.ctrl.clone())
            }
        }

        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        cx.update(theme::init_theme);

        let core = Arc::new(
            CoreServices::init_in_dir_with_secrets(
                app_dir.to_path_buf(),
                false,
                comfy_core::secrets::SecretStore::with_backend(Arc::new(
                    comfy_core::secrets::MemoryKeyringBackend::new(),
                )),
            )
            .unwrap(),
        );
        core.settings
            .patch(serde_json::json!({
                "aiComposer": {
                    "comfyUrl": "http://127.0.0.1:9"
                }
            }))
            .unwrap();
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
        let sink: ActionSink = Rc::new(move |act, _, _| {
            if let ShellViewAction::ShowToast { message, level } = act {
                toast_log.borrow_mut().push((message, level));
            }
        });

        let (wh, ctrl) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    gpui_kit::WindowOptions {
                        window_bounds: Some(gpui_kit::WindowBounds::Windowed(
                            gpui_kit::Bounds::new(
                                gpui_kit::point(px(0.), px(0.)),
                                gpui_kit::size(px(1080.), px(760.)),
                            ),
                        )),
                        ..Default::default()
                    },
                    cx,
                    {
                        let core = Arc::clone(&core);
                        let tokio_rt = Arc::clone(&tokio_rt);
                        let shared_service = Arc::clone(&shared_service);
                        move |window, cx| {
                            let ctrl = cx.new(|cx| {
                                AiComposerController::new(
                                    core,
                                    tokio_rt,
                                    shared_service,
                                    sink,
                                    window,
                                    cx,
                                )
                            });
                            cx.new(|_| Harness { ctrl })
                        }
                    },
                )
            })
            .unwrap();
        let ctrl = ctrl.read_with(cx, |h, _| h.ctrl.clone());
        let vcx = gpui_kit::VisualTestContext::from_window(wh, cx);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        vcx.run_until_parked();
        while std::time::Instant::now() < deadline
            && ctrl.read_with(&vcx, |this, _| this.ml_checking || this.env_checking)
        {
            std::thread::sleep(Duration::from_millis(10));
            vcx.run_until_parked();
        }
        assert!(
            !ctrl.read_with(&vcx, |this, _| this.ml_checking || this.env_checking),
            "initial refresh_ml_status/refresh_env_status did not settle within 10s"
        );
        (vcx, ctrl)
    }

    fn test_python_exe() -> String {
        prompt_engine::ml_bridge::find_python(None, &prompt_engine::ml_bridge::tools_dir())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "python".to_string())
    }

    #[gpui_kit::test]
    fn ai_composer_controller_busy_guard_symmetry_in_visual_test_context(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let dir = tempdir().unwrap();
        let base_cfg = ComposerConfig {
            app_data_dir: dir.path().to_path_buf(),
            python_override: Some(
                dir.path()
                    .join("nonexistent_python.exe")
                    .to_string_lossy()
                    .into_owned(),
            ),
            query_gpu_in_monitor: false,
            ..Default::default()
        };
        let shared = Arc::new(SharedAiComposerService::from_base_config(base_cfg));
        let toasts = Rc::new(std::cell::RefCell::new(Vec::new()));
        let (mut vcx, ctrl) = init_ai_composer_test_app(dir.path(), shared, Rc::clone(&toasts), cx);

        for flag_ix in 0..5 {
            vcx.update(|window, cx| {
                ctrl.update(cx, |this, cx| {
                    this.running = flag_ix == 0;
                    this.sending = flag_ix == 1;
                    this.ml_unloading = flag_ix == 2;
                    this.retraining = flag_ix == 3;
                    this.cancelling = flag_ix == 4;
                    assert!(this.is_gpu_busy());

                    this.run_produce(window, cx);
                    this.unload_vram_clicked(window, cx);
                    this.send_to_comfy(vec!["1girl".to_string()], window, cx);
                    this.run_retrain(window, cx);
                    this.confirm_rollback("snap_1".to_string(), window, cx);

                    assert_eq!(this.running, flag_ix == 0);
                    assert_eq!(this.sending, flag_ix == 1);
                    assert_eq!(this.ml_unloading, flag_ix == 2);
                    assert_eq!(this.retraining, flag_ix == 3);
                    assert_eq!(this.cancelling, flag_ix == 4);
                    assert!(this.produce_cancel.is_none());
                    assert!(this.send_cancel.is_none());
                    assert!(this.retrain_cancel.is_none());
                    assert!(!window.has_active_dialog(cx));
                });
            });
            vcx.run_until_parked();
        }

        vcx.update(|window, cx| {
            ctrl.update(cx, |this, cx| {
                this.running = false;
                this.sending = false;
                this.ml_unloading = false;
                this.retraining = false;
                this.cancelling = false;
                assert!(!this.is_gpu_busy());

                // When `!is_running` (no ML worker spawned yet), `unload_vram_clicked` returns
                // cleanly without panicking or spawning Python.
                this.unload_vram_clicked(window, cx);
                assert!(this.ml_unloading);
            });
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && ctrl.read_with(&vcx, |this, _| this.ml_unloading || this.ml_checking)
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        ctrl.read_with(&vcx, |this, _| {
            assert!(!this.ml_unloading);
            assert!(!this.is_gpu_busy());
        });
        assert!(
            toasts
                .borrow()
                .iter()
                .any(|(m, _)| m == "Unloaded resident ML VRAM"),
            "expected clean unload toast when !is_running: {:?}",
            toasts.borrow()
        );
    }

    #[gpui_kit::test]
    fn ai_composer_controller_produce_cancel_and_unload_vram_in_visual_test_context(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let dir = tempdir().unwrap();
        let started_marker = dir.path().join("produce_started.txt");
        let unload_marker = dir.path().join("unload_called.txt");
        let worker_starts_marker = dir.path().join("worker_starts.txt");
        let script = format!(
            r#"
import json, sys, time, pathlib, os
started = pathlib.Path(r"{}")
unloaded = pathlib.Path(r"{}")
starts = pathlib.Path(r"{}")
with starts.open("a", encoding="utf-8") as fh:
    fh.write(f"{{os.getpid()}}\n")
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req["id"]
    m = req["method"]
    if m == "status":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"ok": True, "running": True, "busy": False, "loaded": ["lora_ts"], "in_flight": 0}}}}), flush=True)
    elif m == "unload_vram":
        unloaded.write_text("1", encoding="utf-8")
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"unloaded": True}}}}), flush=True)
    elif m == "lora_produce":
        started.write_text("1", encoding="utf-8")
        print(json.dumps({{"jsonrpc": "2.0", "method": "progress", "params": {{"request_id": rid, "pct": 25.0, "stage": "Generating"}}}}), flush=True)
        time.sleep(60)
    elif m == "shutdown":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"ok": True, "shutdown": True}}}}), flush=True)
        break
"#,
            started_marker.display(),
            unload_marker.display(),
            worker_starts_marker.display()
        );

        let ml_client = Arc::new(prompt_engine::MlWorkerClient::new(
            prompt_engine::MlWorkerConfig {
                python: Some(test_python_exe()),
                idle_unload: None,
                request_timeout: Duration::from_secs(30),
                custom_args: Some(vec![
                    "-X".into(),
                    "utf8".into(),
                    "-u".into(),
                    "-c".into(),
                    script,
                ]),
                ..Default::default()
            },
        ));
        let base_cfg = ComposerConfig {
            app_data_dir: dir.path().to_path_buf(),
            query_gpu_in_monitor: false,
            ..Default::default()
        };
        let svc = Arc::new(AiComposerService::with_ml_client(
            base_cfg.clone(),
            Arc::clone(&ml_client),
        ));
        let shared = Arc::new(SharedAiComposerService::with_service(base_cfg, "", svc));
        let toasts = Rc::new(std::cell::RefCell::new(Vec::new()));
        let (mut vcx, ctrl) = init_ai_composer_test_app(dir.path(), shared, Rc::clone(&toasts), cx);

        vcx.update(|window, cx| {
            ctrl.update(cx, |this, cx| {
                this.run_produce(window, cx);
                assert!(this.running);
                assert!(this.is_gpu_busy());
                assert!(this.produce_cancel.is_some());
                // Unload VRAM must be ignored while running
                this.unload_vram_clicked(window, cx);
                assert!(!this.ml_unloading);
            });
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline
            && (!started_marker.exists() || ml_client.in_flight_count() == 0)
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            started_marker.exists(),
            "mock ML worker should start lora_produce"
        );
        assert_eq!(ml_client.in_flight_count(), 1);

        // (a) & (c): `cancel_active_run` enters `cancelling` synchronously, and any immediate
        // `unload_vram_clicked` / `run_produce` while `cancelling` is active is blocked by `is_gpu_busy()`.
        vcx.update(|window, cx| {
            ctrl.update(cx, |this, cx| {
                this.cancel_active_run(window, cx);
                assert!(!this.running);
                assert!(this.produce_cancel.is_none());
                assert!(this.cancelling);
                assert!(this.is_gpu_busy());

                this.unload_vram_clicked(window, cx);
                assert!(
                    !this.ml_unloading,
                    "unload_vram_clicked must be blocked while cancelling is active"
                );
                this.run_produce(window, cx);
                assert!(
                    !this.running,
                    "run_produce must be blocked while cancelling is active"
                );
                assert!(this.produce_cancel.is_none());
            });
        });

        // Wait for `cancel_active_ml().await` and the follow-up `refresh_ml_status(cx)` (which
        // brings up a fresh idle worker and clears `cancelling`) to complete.
        let cancel_deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < cancel_deadline {
            vcx.run_until_parked();
            let ready = ml_client.in_flight_count() == 0
                && ctrl.read_with(&vcx, |this, _| {
                    !this.cancelling
                        && !this.is_gpu_busy()
                        && !this.ml_checking
                        && this.ml_status.running
                });
            if ready {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        assert_eq!(
            ml_client.in_flight_count(),
            0,
            "cancel_active_ml must fail/clear active ML request"
        );
        let starts_count = std::fs::read_to_string(&worker_starts_marker)
            .unwrap_or_default()
            .lines()
            .count();
        assert!(
            starts_count >= 2,
            "expected fresh idle ML worker after cancel_active terminated the first worker (starts={starts_count})"
        );
        assert!(
            toasts.borrow().iter().any(|(m, _)| m == "Cancelled"),
            "expected Cancelled toast: {:?}",
            toasts.borrow()
        );
        ctrl.read_with(&vcx, |this, _| {
            assert!(!this.cancelling);
            assert!(!this.is_gpu_busy());
            assert!(!this.ml_checking);
            assert!(this.ml_status.running);
            assert!(this.error.is_none());
        });

        // (b) Once `cancelling` clears and an active/idle worker is ready, `unload_vram_clicked`
        // genuinely dispatches `unload_vram` JSON-RPC and `is_gpu_busy()` blocks overlapping `run_produce`.
        vcx.update(|window, cx| {
            ctrl.update(cx, |this, cx| {
                this.unload_vram_clicked(window, cx);
                assert!(this.ml_unloading);
                assert!(this.is_gpu_busy());

                this.run_produce(window, cx);
                assert!(
                    !this.running,
                    "overlapping run_produce must be blocked while ml_unloading is active"
                );
                assert!(this.produce_cancel.is_none());
            });
        });
        let deadline2 = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline2 {
            vcx.run_until_parked();
            let done = ctrl.read_with(&vcx, |this, _| !this.ml_unloading && !this.is_gpu_busy());
            if done && unload_marker.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            unload_marker.exists(),
            "unload_vram RPC should execute after cancel"
        );
        assert!(
            toasts
                .borrow()
                .iter()
                .any(|(m, _)| m == "Unloaded resident ML VRAM"),
            "expected unload toast: {:?}",
            toasts.borrow()
        );
        ctrl.read_with(&vcx, |this, _| {
            assert!(!this.ml_unloading);
            assert!(!this.is_gpu_busy());
        });
    }

    #[gpui_kit::test]
    fn ai_composer_controller_python_input_blur_cancels_active_run_in_visual_test_context(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let dir = tempdir().unwrap();
        let started_marker = dir.path().join("blur_produce_started.txt");
        let script = format!(
            r#"
import json, sys, time, pathlib
started = pathlib.Path(r"{}")
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req["id"]
    m = req["method"]
    if m == "status":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"ok": True, "running": True, "busy": False, "loaded": [], "in_flight": 0}}}}), flush=True)
    elif m == "lora_produce":
        started.write_text("1", encoding="utf-8")
        time.sleep(60)
    elif m == "shutdown":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"ok": True, "shutdown": True}}}}), flush=True)
        break
"#,
            started_marker.display()
        );

        let old_ml_client = Arc::new(prompt_engine::MlWorkerClient::new(
            prompt_engine::MlWorkerConfig {
                python: Some(test_python_exe()),
                idle_unload: None,
                request_timeout: Duration::from_secs(30),
                custom_args: Some(vec![
                    "-X".into(),
                    "utf8".into(),
                    "-u".into(),
                    "-c".into(),
                    script,
                ]),
                ..Default::default()
            },
        ));
        let base_cfg = ComposerConfig {
            app_data_dir: dir.path().to_path_buf(),
            query_gpu_in_monitor: false,
            ..Default::default()
        };
        let old_svc = Arc::new(AiComposerService::with_ml_client(
            base_cfg.clone(),
            Arc::clone(&old_ml_client),
        ));
        let shared = Arc::new(SharedAiComposerService::with_service(
            base_cfg,
            "",
            Arc::clone(&old_svc),
        ));
        let toasts = Rc::new(std::cell::RefCell::new(Vec::new()));
        let (mut vcx, ctrl) =
            init_ai_composer_test_app(dir.path(), Arc::clone(&shared), Rc::clone(&toasts), cx);

        vcx.update(|window, cx| {
            ctrl.update(cx, |this, cx| {
                this.run_produce(window, cx);
                assert!(this.running);
            });
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline
            && (!started_marker.exists() || old_ml_client.in_flight_count() == 0)
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(started_marker.exists());
        assert_eq!(old_ml_client.in_flight_count(), 1);

        // Focus `python_input`, commit frame, edit value, then blur by focusing `character_input`
        // (Note: `gpui_pre::TestPlatformWindow::is_active()` returns `false`, so headless
        // `Window::draw` suppresses platform focus-lost events; emit `InputEvent::Blur` on
        // `python_input` right after moving focus to exercise the real `InputEvent::Blur` subscriber.)
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.update(|window, cx| {
            let py_in = ctrl.read(cx).python_input.clone();
            py_in.read(cx).focus_handle(cx).focus(window, cx);
            py_in.update(cx, |inp, cx| {
                inp.set_value("C:/alt_venv/python.exe", window, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
            let py_in = ctrl.read(cx).python_input.clone();
            assert!(
                py_in.read(cx).focus_handle(cx).is_focused(window),
                "python_input should be focused before blurring (focused_input={:?})",
                gpui_kit::component::WindowExt::focused_input(window, cx).is_some()
            );
        });
        vcx.update(|window, cx| {
            let (py_in, char_in) = ctrl.read_with(cx, |this, _| {
                (this.python_input.clone(), this.character_input.clone())
            });
            char_in.read(cx).focus_handle(cx).focus(window, cx);
            py_in.update(cx, |_, cx| cx.emit(InputEvent::Blur));
        });
        vcx.run_until_parked();

        let deadline2 = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline2
            && (old_ml_client.in_flight_count() > 0
                || ctrl.read_with(&vcx, |this, _| this.is_gpu_busy() || this.ml_checking))
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(15));
        }

        vcx.run_until_parked();
        assert_eq!(
            shared.current_python_key().as_deref(),
            Some("C:/alt_venv/python.exe")
        );
        assert_eq!(
            old_ml_client.in_flight_count(),
            0,
            "changing python_input on blur must cancel the old service's active ML call immediately"
        );
        ctrl.read_with(&vcx, |this, _| {
            assert!(!this.running);
            assert!(this.produce_cancel.is_none());
            assert!(!this.is_gpu_busy());
        });
    }

    #[gpui_kit::test]
    fn ai_composer_post_process_produce_and_reroll_in_visual_test_context(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("v3_data");
        let suite_dir = data_dir.join("lm_lora_suite");
        std::fs::create_dir_all(&suite_dir).unwrap();
        std::fs::write(
            suite_dir.join("corpus.json"),
            r#"{"vocab":["<pad>","1girl","solo","hatsune miku","aqua hair","close-up","wide shot","from above","from below","from side","from behind","straight-on","profile","dutch angle","foreshortening","perspective","symmetry","smile","classroom","film grain","depth of field","bloom","backlighting"]}"#,
        )
        .unwrap();

        let produce_calls = dir.path().join("produce_calls.txt");
        let base_prompt =
            "1girl, solo, hatsune miku, aqua hair, cowboy shot, black loafers, smile, classroom";
        let script = format!(
            r#"
import json, sys, pathlib
calls = pathlib.Path(r"{}")
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req["id"]
    m = req["method"]
    if m == "status":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"ok": True, "running": True, "busy": False, "loaded": ["lora_ts"], "in_flight": 0}}}}), flush=True)
    elif m == "lora_produce":
        with calls.open("a", encoding="utf-8") as fh:
            fh.write("1\n")
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{
            "prompts": ["{}"],
            "device": "cpu",
            "short": [[]],
            "count": 1,
            "meta": [{{"arm": "exploit", "w_ts": 0.3, "w_keep": 0.7, "w_fail": 0.6, "novel_bonus": 1.4}}]
        }}}}), flush=True)
    elif m == "shutdown":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"ok": True, "shutdown": True}}}}), flush=True)
        break
"#,
            produce_calls.display(),
            base_prompt
        );

        let ml_client = Arc::new(prompt_engine::MlWorkerClient::new(
            prompt_engine::MlWorkerConfig {
                python: Some(test_python_exe()),
                idle_unload: None,
                request_timeout: Duration::from_secs(30),
                custom_args: Some(vec![
                    "-X".into(),
                    "utf8".into(),
                    "-u".into(),
                    "-c".into(),
                    script,
                ]),
                ..Default::default()
            },
        ));
        let base_cfg = ComposerConfig {
            app_data_dir: dir.path().to_path_buf(),
            data_dir: Some(data_dir.clone()),
            query_gpu_in_monitor: false,
            ..Default::default()
        };
        let svc = Arc::new(AiComposerService::with_ml_client(
            base_cfg.clone(),
            Arc::clone(&ml_client),
        ));
        let shared = Arc::new(SharedAiComposerService::with_service(base_cfg, "", svc));
        let toasts = Rc::new(std::cell::RefCell::new(Vec::new()));
        let (mut vcx, ctrl) = init_ai_composer_test_app(dir.path(), shared, Rc::clone(&toasts), cx);

        // 1. Defaults start OFF.
        ctrl.read_with(&vcx, |this, _| {
            assert!(!this.cfg.post_fx_enabled);
            assert!(!this.cfg.camera_enabled);
            assert!(this.base_lines.is_empty());
        });

        // 2. Enable Post-FX + Camera pinned to `close-up` and run_produce.
        vcx.update(|window, cx| {
            ctrl.update(cx, |this, cx| {
                this.cfg.post_fx_enabled = true;
                this.cfg.post_fx_prob = 1.0;
                this.cfg.camera_enabled = true;
                this.cfg.camera_shots = vec!["close-up".to_string()];
                this.cfg.camera_direction_prob = 1.0;
                this.run_produce(window, cx);
            });
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while std::time::Instant::now() < deadline
            && ctrl.read_with(&vcx, |this, _| this.running || this.lines.is_empty())
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(15));
        }
        vcx.run_until_parked();

        ctrl.read_with(&vcx, |this, _| {
            assert!(!this.running);
            assert_eq!(this.base_lines, vec![base_prompt.to_string()]);
            assert_eq!(this.lines.len(), 1);
            let out = &this.lines[0];
            assert!(out.contains("close-up"), "expected pinned close-up: {out}");
            assert!(
                !out.contains("cowboy shot"),
                "old shot must be replaced: {out}"
            );
            assert!(
                !out.contains("black loafers"),
                "close-up must drop peripheral footwear: {out}"
            );
        });
        assert_eq!(
            std::fs::read_to_string(&produce_calls)
                .unwrap()
                .lines()
                .count(),
            1
        );

        // 3. Re-roll with `wide shot` updates `lines` from `base_lines` with ZERO extra ML calls.
        vcx.update(|window, cx| {
            ctrl.update(cx, |this, cx| {
                this.cfg.camera_shots = vec!["wide shot".to_string()];
                this.reroll_post_process(window, cx);
            });
        });
        vcx.run_until_parked();

        ctrl.read_with(&vcx, |this, _| {
            assert_eq!(this.base_lines, vec![base_prompt.to_string()]);
            let out = &this.lines[0];
            assert!(
                out.contains("wide shot"),
                "expected pinned wide shot after reroll: {out}"
            );
            assert!(
                out.contains("black loafers"),
                "wide shot must restore footwear from base_lines: {out}"
            );
        });
        assert_eq!(
            std::fs::read_to_string(&produce_calls)
                .unwrap()
                .lines()
                .count(),
            1,
            "Re-roll must NOT invoke ML worker again"
        );

        // 4. Turning both switches OFF and re-rolling restores raw `base_lines`.
        vcx.update(|window, cx| {
            ctrl.update(cx, |this, cx| {
                this.cfg.post_fx_enabled = false;
                this.cfg.camera_enabled = false;
                this.reroll_post_process(window, cx);
            });
        });
        vcx.run_until_parked();

        ctrl.read_with(&vcx, |this, _| {
            assert_eq!(this.lines, this.base_lines);
        });
    }

    #[test]
    fn format_active_model_badge_distinguishes_base_personalized_and_not_loaded() {
        use prompt_engine::v3_store::ActiveModelInfo;

        assert_eq!(
            format_active_model_badge(&ActiveModelInfo::default()),
            "Not loaded"
        );
        assert_eq!(
            format_active_model_badge(&ActiveModelInfo {
                mode: Some("base".to_string()),
                label: Some("Danbooru Base (Taste-Free)".to_string()),
                ..Default::default()
            }),
            "Danbooru Base (Taste-Free)"
        );
        assert_eq!(
            format_active_model_badge(&ActiveModelInfo {
                mode: Some("base".to_string()),
                ..Default::default()
            }),
            "Danbooru Base (Taste-Free)"
        );
        assert_eq!(
            format_active_model_badge(&ActiveModelInfo {
                mode: Some("personalized".to_string()),
                at: Some("2026-12-11 10:30".to_string()),
                loras: Some(vec!["keep".to_string()]),
                ..Default::default()
            }),
            "Personalized Multi-LoRA · Trained 2026-12-11 10:30"
        );
        assert_eq!(
            format_active_model_badge(&ActiveModelInfo {
                at: Some("2026-11-29 09:30".to_string()),
                ..Default::default()
            }),
            "Personalized Multi-LoRA · Trained 2026-11-29 09:30"
        );
    }

    #[gpui_kit::test]
    fn ai_composer_fresh_workspace_displays_danbooru_base_badge_in_visual_test_context(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let dir = tempdir().unwrap();
        let app_data = dir.path().join("empty_appdata");
        let data_dir = app_data.join("preference-lab").join("v3");
        let base_suite = dir.path().join("readonly_base_suite");
        let bundled_csv = dir.path().join("bundled_danbooru.csv");
        std::fs::create_dir_all(&app_data).unwrap();
        std::fs::create_dir_all(&base_suite).unwrap();
        std::fs::write(base_suite.join("best.pt"), b"base").unwrap();
        std::fs::write(
            base_suite.join("corpus.json"),
            r#"{"vocab":["<pad>","1girl","solo","smile"],"corpus":[]}"#,
        )
        .unwrap();
        std::fs::write(
            base_suite.join("policy.json"),
            r#"{"exploit":{"w_ts":0.0,"w_keep":0.0,"w_fail":0.0,"w_ml_step":0.0,"novel_bonus":0.0},"explore_arms":{},"arm_stats":{}}"#,
        )
        .unwrap();
        std::fs::write(
            base_suite.join("active_meta.json"),
            r#"{"mode":"base","schema_version":1,"label":"Danbooru Base (Taste-Free)"}"#,
        )
        .unwrap();
        std::fs::write(
            &bundled_csv,
            "1girl,0,6000000,\nyuuka_(blue_archive),4,20000,\n",
        )
        .unwrap();

        let base_cfg = ComposerConfig {
            app_data_dir: app_data.clone(),
            data_dir: Some(data_dir),
            base_suite_dir: Some(base_suite.clone()),
            bundled_danbooru_csv: Some(bundled_csv),
            python_override: Some(r"Z:\nonexistent\python.exe".into()),
            query_gpu_in_monitor: false,
            ..Default::default()
        };
        let shared = Arc::new(SharedAiComposerService::from_base_config(base_cfg));
        let toasts = Rc::new(std::cell::RefCell::new(Vec::new()));
        let (mut vcx, ctrl) = init_ai_composer_test_app(&app_data, shared, Rc::clone(&toasts), cx);

        vcx.update(|_, cx| {
            ctrl.update(cx, |this, cx| {
                this.right_tab = RightTab::SelfImprove;
                this.refresh_self_improve(cx);
                cx.notify();
            });
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline
            && ctrl.read_with(&vcx, |this, _| {
                this.retrain_status.is_none() || this.status_loading
            })
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(15));
        }
        vcx.run_until_parked();

        ctrl.read_with(&vcx, |this, _| {
            let st = this
                .retrain_status
                .as_ref()
                .expect("retrain_status must load from read-only base_suite");
            assert_eq!(st.active_model.mode.as_deref(), Some("base"));
            assert_eq!(
                format_active_model_badge(&st.active_model),
                "Danbooru Base (Taste-Free)"
            );
            assert!(st.policy.explore_arms.is_empty());
        });

        // Verify the rendered Self-Improve tab exposes the active-model badge selector
        let badge_bounds = vcx.debug_bounds("ai-composer-active-model-badge");
        assert!(
            badge_bounds.is_some(),
            "Self-Improve tab must render `ai-composer-active-model-badge`"
        );
    }

    #[gpui_kit::test]
    fn ai_composer_training_root_authorized_folders_and_personalized_badge_in_visual_test_context(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let dir = tempdir().unwrap();
        let app_data = dir.path().join("app_data");
        let data_dir = app_data.join("preference-lab").join("v3");
        let base_suite = dir.path().join("readonly_base_suite");
        let auth_lib = dir.path().join("AuthorizedArt");
        let custom_root = dir.path().join("CustomTrainingRoot");
        let custom_batch = custom_root.join("BatchOne");

        std::fs::create_dir_all(&app_data).unwrap();
        std::fs::create_dir_all(&base_suite).unwrap();
        std::fs::create_dir_all(auth_lib.join("_Keep")).unwrap();
        std::fs::create_dir_all(custom_batch.join("_Keep")).unwrap();
        std::fs::write(auth_lib.join("_Keep").join("fav.webp"), b"webp").unwrap();
        std::fs::write(custom_batch.join("_Keep").join("fav2.png"), b"png").unwrap();

        std::fs::write(base_suite.join("best.pt"), b"base").unwrap();
        std::fs::write(
            base_suite.join("corpus.json"),
            r#"{"vocab":["<pad>","1girl","solo","smile"],"corpus":[]}"#,
        )
        .unwrap();
        std::fs::write(
            base_suite.join("policy.json"),
            r#"{"exploit":{"w_ts":0.0,"w_keep":0.0,"w_fail":0.0,"w_ml_step":0.0,"novel_bonus":0.0},"explore_arms":{},"arm_stats":{}}"#,
        )
        .unwrap();
        std::fs::write(
            base_suite.join("active_meta.json"),
            r#"{"mode":"base","schema_version":1,"label":"Danbooru Base (Taste-Free)"}"#,
        )
        .unwrap();

        let base_cfg = ComposerConfig {
            app_data_dir: app_data.clone(),
            data_dir: Some(data_dir.clone()),
            base_suite_dir: Some(base_suite),
            python_override: Some(r"Z:\nonexistent\python.exe".into()),
            query_gpu_in_monitor: false,
            ..Default::default()
        };
        let shared = Arc::new(SharedAiComposerService::from_base_config(base_cfg));
        let toasts = Rc::new(std::cell::RefCell::new(Vec::new()));
        let (mut vcx, ctrl) = init_ai_composer_test_app(&app_data, shared, Rc::clone(&toasts), cx);

        // Register Authorized Library Folder in SettingsStore (no training_output_dir set yet)
        let auth_norm = comfy_core::normalize_path(&auth_lib.to_string_lossy());
        ctrl.read_with(&vcx, |this, _| {
            this.core
                .settings
                .patch(serde_json::json!({
                    "mobileServer": {
                        "authorizedFolders": [auth_norm]
                    }
                }))
                .unwrap();
        });

        let wait_idle = |vcx: &mut gpui_kit::VisualTestContext,
                         ctrl: &Entity<AiComposerController>| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            vcx.run_until_parked();
            while std::time::Instant::now() < deadline
                && ctrl.read_with(vcx, |this, _| {
                    this.retrain_status.is_none() || this.status_loading
                })
            {
                std::thread::sleep(Duration::from_millis(15));
                vcx.run_until_parked();
            }
            vcx.run_until_parked();
        };

        vcx.update(|_, cx| {
            ctrl.update(cx, |this, cx| {
                this.right_tab = RightTab::SelfImprove;
                this.refresh_self_improve(cx);
                cx.notify();
            });
        });
        wait_idle(&mut vcx, &ctrl);

        // 1. Authorized Library Folder discovered automatically; Browse/Clear selectors rendered
        assert!(vcx
            .debug_bounds("ai-composer-pick-training-root-btn")
            .is_some());
        assert!(vcx
            .debug_bounds("ai-composer-clear-training-root-btn")
            .is_some());
        ctrl.read_with(&vcx, |this, _| {
            let st = this.retrain_status.as_ref().unwrap();
            assert_eq!(
                st.folders.len(),
                1,
                "Authorized Library Folder must be discovered"
            );
            assert_eq!(st.folders[0].n_keep, 1);
            assert_eq!(
                format_active_model_badge(&st.active_model),
                "Danbooru Base (Taste-Free)"
            );
        });

        // 2. Setting `training_output_dir` schedules non-blocking debounced persistence to
        // SettingsStore and discovers both roots.
        let custom_norm = comfy_core::normalize_path(&custom_root.to_string_lossy());
        vcx.update(|_, cx| {
            ctrl.update(cx, |this, cx| {
                this.set_training_output_dir(custom_norm.clone(), cx);
            });
        });
        wait_idle(&mut vcx, &ctrl);
        vcx.executor()
            .advance_clock(Duration::from_millis(SETTINGS_PATCH_DEBOUNCE_MS + 50));
        vcx.run_until_parked();
        let persist_deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < persist_deadline
            && ctrl.read_with(&vcx, |this, _| {
                this.core.settings.get().ai_composer.training_output_dir != custom_norm
            })
        {
            std::thread::sleep(Duration::from_millis(10));
            vcx.run_until_parked();
        }
        ctrl.read_with(&vcx, |this, _| {
            assert_eq!(
                this.core.settings.get().ai_composer.training_output_dir,
                custom_norm
            );
            let st = this.retrain_status.as_ref().unwrap();
            assert_eq!(
                st.folders.len(),
                2,
                "Expected both Authorized Library Folder and training_output_dir child: {:?}",
                st.folders
            );
        });

        // 3. Clicking `Clear` button schedules debounced empty `trainingOutputDir` and refreshes to Authorized Library Folder only
        let clear_bounds = vcx
            .debug_bounds("ai-composer-clear-training-root-btn")
            .expect("Clear button bounds must exist");
        vcx.simulate_click(clear_bounds.center(), gpui_kit::Modifiers::default());
        wait_idle(&mut vcx, &ctrl);
        vcx.executor()
            .advance_clock(Duration::from_millis(SETTINGS_PATCH_DEBOUNCE_MS + 50));
        vcx.run_until_parked();
        let clear_deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < clear_deadline
            && ctrl.read_with(&vcx, |this, _| {
                !this
                    .core
                    .settings
                    .get()
                    .ai_composer
                    .training_output_dir
                    .is_empty()
            })
        {
            std::thread::sleep(Duration::from_millis(10));
            vcx.run_until_parked();
        }
        ctrl.read_with(&vcx, |this, _| {
            assert!(
                this.core
                    .settings
                    .get()
                    .ai_composer
                    .training_output_dir
                    .is_empty(),
                "Clear button must persist empty trainingOutputDir"
            );
            let st = this.retrain_status.as_ref().unwrap();
            assert_eq!(st.folders.len(), 1);
        });

        // 4. After personalized suite promotion into `%APPDATA%`, active model badge updates
        let user_suite = data_dir.join("lm_lora_suite");
        std::fs::create_dir_all(&user_suite).unwrap();
        std::fs::write(user_suite.join("best.pt"), b"personalized").unwrap();
        std::fs::write(
            user_suite.join("corpus.json"),
            r#"{"vocab":["<pad>","1girl","solo","smile"],"corpus":[]}"#,
        )
        .unwrap();
        std::fs::write(
            user_suite.join("active_meta.json"),
            r#"{"mode":"personalized","schema_version":1,"at":"2026-12-11 11:30","loras":["keep"]}"#,
        )
        .unwrap();

        vcx.update(|_, cx| {
            ctrl.update(cx, |this, cx| {
                this.refresh_self_improve(cx);
            });
        });
        wait_idle(&mut vcx, &ctrl);
        ctrl.read_with(&vcx, |this, _| {
            let st = this.retrain_status.as_ref().unwrap();
            assert_eq!(
                format_active_model_badge(&st.active_model),
                "Personalized Multi-LoRA · Trained 2026-12-11 11:30"
            );
        });
    }

    fn build_visual_test_base_pack_zip() -> Vec<u8> {
        let worker_py: &[u8] = br#"import json, os, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req["id"]
    m = req["method"]
    if m == "ping":
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"ok": True, "pid": os.getpid()}}), flush=True)
    elif m == "shutdown":
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"ok": True}}), flush=True)
        break
"#;
        let entries: &[(&str, &[u8])] = &[
            ("tools/v3/__init__.py", b""),
            ("tools/v3/ml_worker.py", worker_py),
            ("base_suite/best.pt", b"VISUAL_TEST_BASE"),
            (
                "base_suite/corpus.json",
                br#"{"vocab":["1girl"],"rows":[]}"#,
            ),
            ("base_suite/active_meta.json", br#"{"mode":"base"}"#),
        ];

        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in entries {
            let local_off = out.len() as u32;
            let raw_crc = prompt_engine::bootstrap::crc32(data);
            let nb = name.as_bytes();

            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // Store method 0
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&raw_crc.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(nb.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(nb);
            out.extend_from_slice(data);

            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes()); // Store method 0
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&raw_crc.to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(nb.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&local_off.to_le_bytes());
            central.extend_from_slice(nb);
        }
        let cd_off = out.len() as u32;
        let cd_len = central.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_len.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn click_debug_selector(vcx: &mut gpui_kit::VisualTestContext, selector: &'static str) {
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let bounds = vcx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("expected visible debug_selector `{selector}`"));
        let center = bounds.center();
        vcx.simulate_click(center, gpui_kit::Modifiers::default());
        vcx.run_until_parked();
    }

    #[gpui_kit::test]
    fn ai_composer_bootstrap_empty_state_consent_gating_and_tier_target_selection_in_visual_test_context(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering as AtOrd};

        // Start a loopback HTTP hit-counter server (std::net -> from_std guardrail compliant!)
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = std_listener.local_addr().unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let rt_srv = AppTokioRuntime::new().unwrap();
        let _ = rt_srv.spawn_on_tokio(async move {
            let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
            while let Ok((_sock, _)) = listener.accept().await {
                hits_bg.fetch_add(1, AtOrd::SeqCst);
            }
        });

        // Case 1: NVIDIA GPU detected + writable portable exe dir
        let dir = tempdir().unwrap();
        let writable_exe = dir.path().join("portable_exe");
        std::fs::create_dir_all(&writable_exe).unwrap();
        let base_cfg = ComposerConfig {
            app_data_dir: dir.path().to_path_buf(),
            exe_dir_override: Some(writable_exe),
            release_base_url: Some(format!("http://{addr}")),
            disable_dev_fallback: true,
            nvidia_gpu_override: Some(true),
            query_gpu_in_monitor: false,
            ..Default::default()
        };
        let shared = Arc::new(SharedAiComposerService::from_base_config(base_cfg));
        let toasts = Rc::new(std::cell::RefCell::new(Vec::new()));
        let (mut vcx, ctrl) = init_ai_composer_test_app(dir.path(), shared, Rc::clone(&toasts), cx);

        // Verify uninstalled empty state & CTA >= 28px height per ADR-0001
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let cta_bounds = vcx
            .debug_bounds("ai-composer-setup-cta-btn")
            .expect("uninstalled AI Composer must render Set Up CTA");
        assert!(
            cta_bounds.size.height >= px(28.),
            "ADR-0001 requires empty-state CTA height >= 28px, got {:?}",
            cta_bounds.size.height
        );
        assert!(
            vcx.debug_bounds("ai-composer-runtime-provenance-badge")
                .is_some(),
            "runtime provenance badge must render in Setup & Resident ML"
        );
        assert_eq!(
            hits.load(AtOrd::SeqCst),
            0,
            "entering AI Composer must make 0 HTTP calls"
        );

        // Triggering Produce opens the Confirmation Dialog with 0 HTTP calls
        vcx.update(|window, cx| {
            ctrl.update(cx, |this, cx| {
                this.run_produce(window, cx);
                assert!(!this.running);
            });
            assert!(window.has_active_dialog(cx));
        });
        vcx.run_until_parked();
        assert_eq!(hits.load(AtOrd::SeqCst), 0);

        // Verify NVIDIA GPU auto-recommended CUDA and user can toggle to CPU & Portable target
        let dlg_state = ctrl.read_with(&vcx, |this, _| {
            this.active_bootstrap_dialog.clone().unwrap()
        });
        dlg_state.read_with(&vcx, |s, _| {
            assert_eq!(s.tier, RuntimeTier::Cuda);
            assert_eq!(s.target, InstallTarget::AppData);
        });
        click_debug_selector(&mut vcx, "ai-bootstrap-tier-cpu");
        click_debug_selector(&mut vcx, "ai-bootstrap-target-portable");
        dlg_state.read_with(&vcx, |s, _| {
            assert_eq!(s.tier, RuntimeTier::Cpu);
            assert_eq!(s.target, InstallTarget::BesideExe);
        });
        assert!(
            vcx.debug_bounds("ai-bootstrap-import-offline-btn")
                .is_some(),
            "dialog must show Import Offline Pack (.zip) button"
        );

        // Dismiss/Cancel leaves 0 HTTP hits and 0 partial files
        vcx.update(|window, cx| {
            window.close_dialog(cx);
            assert!(!window.has_active_dialog(cx));
        });
        vcx.run_until_parked();
        assert_eq!(hits.load(AtOrd::SeqCst), 0);
        assert!(!dir.path().join("ai-composer").exists());

        // Case 2: Non-NVIDIA PC + read-only exe dir -> auto-recommends CPU & locks to %APPDATA%
        let dir2 = tempdir().unwrap();
        let ro_blocker = dir2.path().join("file_blocker");
        std::fs::write(&ro_blocker, b"ro").unwrap();
        let ro_cfg = ComposerConfig {
            app_data_dir: dir2.path().to_path_buf(),
            exe_dir_override: Some(ro_blocker.join("program_files_ro")),
            release_base_url: Some(format!("http://{addr}")),
            disable_dev_fallback: true,
            nvidia_gpu_override: Some(false),
            query_gpu_in_monitor: false,
            ..Default::default()
        };
        let shared2 = Arc::new(SharedAiComposerService::from_base_config(ro_cfg));
        let toasts2 = Rc::new(std::cell::RefCell::new(Vec::new()));
        let (mut vcx2, ctrl2) =
            init_ai_composer_test_app(dir2.path(), shared2, Rc::clone(&toasts2), cx);

        vcx2.update(|window, cx| {
            ctrl2.update(cx, |this, cx| {
                this.run_retrain(window, cx);
                assert!(!this.retraining);
            });
            assert!(window.has_active_dialog(cx));
        });
        vcx2.run_until_parked();
        let dlg_state2 = ctrl2.read_with(&vcx2, |this, _| {
            this.active_bootstrap_dialog.clone().unwrap()
        });
        dlg_state2.read_with(&vcx2, |s, _| {
            assert_eq!(s.tier, RuntimeTier::Cpu);
            assert_eq!(s.target, InstallTarget::AppData);
        });
        // Clicking disabled portable target must stay locked to AppData
        click_debug_selector(&mut vcx2, "ai-bootstrap-target-portable");
        dlg_state2.read_with(&vcx2, |s, _| {
            assert_eq!(s.target, InstallTarget::AppData);
        });
        // Case 3: Unprobed `env_status = None` triggers non-blocking Tokio `spawn_blocking`
        // probe in `run_produce` and opens the Confirmation Dialog asynchronously without blocking UI.
        vcx.update(|window, cx| {
            ctrl.update(cx, |this, cx| {
                this.env_status = None;
                this.run_produce(window, cx);
                assert!(
                    this.env_checking,
                    "run_produce with unprobed env_status must kick off async probe"
                );
                assert!(!this.running);
            });
        });
        let probe_deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < probe_deadline
            && !vcx.update(|window, cx| window.has_active_dialog(cx))
        {
            std::thread::sleep(Duration::from_millis(10));
            vcx.run_until_parked();
        }
        vcx.update(|window, cx| {
            assert!(
                window.has_active_dialog(cx),
                "async env probe from run_produce must open Confirmation Dialog once resolved"
            );
            window.close_dialog(cx);
        });
        vcx.run_until_parked();
        assert_eq!(hits.load(AtOrd::SeqCst), 0);
    }

    #[gpui_kit::test]
    fn ai_composer_bootstrap_live_progress_cancel_and_offline_zip_import_in_visual_test_context(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = tempdir().unwrap();
        let exe_dir = dir.path().join("exe");
        std::fs::create_dir_all(&exe_dir).unwrap();

        let pack_zip = build_visual_test_base_pack_zip();
        let zip_path = dir.path().join("offline_base_pack.zip");
        std::fs::write(&zip_path, &pack_zip).unwrap();

        let manifest = prompt_engine::bootstrap::ReleasePackManifest {
            version: env!("CARGO_PKG_VERSION").to_string(),
            base_pack: prompt_engine::bootstrap::PackDescriptor {
                id: "ai-composer-base-pack".to_string(),
                label: "Base Pack".to_string(),
                total_bytes: pack_zip.len() as u64,
                sha256: prompt_engine::bootstrap::sha256_bytes(&pack_zip),
                shards: vec![prompt_engine::bootstrap::PackShard {
                    file_name: "slow_pack.zip".to_string(),
                    size_bytes: pack_zip.len() as u64,
                    sha256: prompt_engine::bootstrap::sha256_bytes(&pack_zip),
                }],
            },
            runtime_cpu: prompt_engine::bootstrap::ReleasePackManifest::embedded_default()
                .runtime_cpu,
            runtime_cuda: prompt_engine::bootstrap::ReleasePackManifest::embedded_default()
                .runtime_cuda,
        };
        let manifest_path = dir.path().join("manifest.json");
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        // Slow loopback server for mid-download cancel test (std::net -> from_std!)
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = std_listener.local_addr().unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let rt_srv = AppTokioRuntime::new().unwrap();
        let _ = rt_srv.spawn_on_tokio(async move {
            let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req = [0u8; 1024];
                let _ = sock.read(&mut req).await;
                let hdr = "HTTP/1.1 200 OK\r\nContent-Length: 2097152\r\n\r\n";
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&vec![0x11u8; 2048]).await;
                let _ = sock.flush().await;
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });

        let py_exe = test_python_exe();
        let base_cfg = ComposerConfig {
            app_data_dir: dir.path().to_path_buf(),
            exe_dir_override: Some(exe_dir),
            python_override: Some(py_exe.clone()),
            release_base_url: Some(format!("http://{addr}")),
            bootstrap_manifest_path: Some(manifest_path),
            disable_dev_fallback: true,
            nvidia_gpu_override: Some(false),
            query_gpu_in_monitor: false,
            ..Default::default()
        };
        let shared = Arc::new(SharedAiComposerService::from_base_config(base_cfg));
        let toasts = Rc::new(std::cell::RefCell::new(Vec::new()));
        let (mut vcx, ctrl) = init_ai_composer_test_app(dir.path(), shared, Rc::clone(&toasts), cx);

        // Sync python_input value to match base_cfg.python_override so `current_service()` keeps it
        vcx.update(|window, cx| {
            ctrl.update(cx, |this, cx| {
                this.cfg.python = py_exe.clone();
                this.refresh_env_status(cx);
                let _ = window;
            });
        });
        let settle_deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < settle_deadline
            && ctrl.read_with(&vcx, |this, _| this.env_checking)
        {
            std::thread::sleep(Duration::from_millis(10));
            vcx.run_until_parked();
        }

        // 1. Start release download -> verify live progress card + cancel button -> click Cancel
        vcx.update(|window, cx| {
            ctrl.update(cx, |this, cx| {
                this.start_release_bootstrap(RuntimeTier::Cpu, InstallTarget::AppData, window, cx);
                assert!(this.is_bootstrapping());
                assert!(this.is_gpu_busy());
            });
        });
        std::thread::sleep(Duration::from_millis(120));
        vcx.run_until_parked();
        click_debug_selector(&mut vcx, "ai-composer-bootstrap-cancel-btn");

        let cancel_deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < cancel_deadline
            && ctrl.read_with(&vcx, |this, _| this.is_bootstrapping() || this.env_checking)
        {
            std::thread::sleep(Duration::from_millis(15));
            vcx.run_until_parked();
        }
        assert!(!ctrl.read_with(&vcx, |this, _| this.is_bootstrapping()));
        assert!(
            toasts.borrow().iter().any(|(m, _)| m == "Setup cancelled"),
            "expected Setup cancelled toast: {:?}",
            toasts.borrow()
        );
        // Zero partial files after cancel
        let pack_root = dir.path().join("ai-composer");
        if pack_root.exists() {
            for entry in std::fs::read_dir(&pack_root).unwrap().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                assert!(
                    !name.ends_with(".part") && !name.starts_with(".staging_"),
                    "unexpected leftover partial entry: {name}"
                );
            }
        }

        // 2. Import offline `.zip` pack -> verifies SHA-256, health-checks worker, marks ready=true
        vcx.update(|window, cx| {
            ctrl.update(cx, |this, cx| {
                this.start_offline_pack_import(
                    vec![zip_path.clone()],
                    InstallTarget::AppData,
                    window,
                    cx,
                );
                assert!(this.is_bootstrapping());
            });
        });
        let import_deadline = std::time::Instant::now() + Duration::from_secs(15);
        while std::time::Instant::now() < import_deadline
            && ctrl.read_with(&vcx, |this, _| {
                this.is_bootstrapping()
                    || this.env_checking
                    || !this.env_status().is_some_and(|st| st.ready)
            })
        {
            std::thread::sleep(Duration::from_millis(20));
            vcx.run_until_parked();
        }
        ctrl.read_with(&vcx, |this, _| {
            assert!(!this.is_bootstrapping());
            assert!(
                this.env_status().is_some_and(|st| st.ready),
                "env_status should be ready after offline zip import: {:?}",
                this.env_status()
            );
        });
        assert!(
            toasts
                .borrow()
                .iter()
                .any(|(m, _)| m == "Imported offline AI Composer pack"),
            "expected offline import success toast: {:?}",
            toasts.borrow()
        );
    }

    #[gpui_kit::test]
    fn ai_composer_reset_to_base_button_dialog_cancel_noop_and_confirm_workflow_in_visual_test_context(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let dir = tempdir().unwrap();
        let app_data = dir.path().join("app_data");
        let data_dir = app_data.join("preference-lab").join("v3");
        let kb_dir = data_dir.join("kb");
        let base_suite = dir.path().join("readonly_base_suite");
        let user_suite = data_dir.join("lm_lora_suite");
        let events_log = dir.path().join("visual_reset_events.log");

        std::fs::create_dir_all(&app_data).unwrap();
        std::fs::create_dir_all(&base_suite).unwrap();
        std::fs::write(base_suite.join("best.pt"), b"base_best").unwrap();
        std::fs::write(
            base_suite.join("corpus.json"),
            r#"{"vocab":["<pad>","1girl","solo","smile"],"corpus":[]}"#,
        )
        .unwrap();
        std::fs::write(
            base_suite.join("policy.json"),
            r#"{"exploit":{"w_ts":0.0,"w_keep":0.0,"w_fail":0.0,"w_ml_step":0.0,"novel_bonus":0.0},"explore_arms":{},"arm_stats":{}}"#,
        )
        .unwrap();
        std::fs::write(
            base_suite.join("active_meta.json"),
            r#"{"mode":"base","schema_version":1,"label":"Danbooru Base (Taste-Free)"}"#,
        )
        .unwrap();

        let script = format!(
            r#"
import json, pathlib, sys
log_path = pathlib.Path(r"{}")
best_path = pathlib.Path(r"{}")
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req["id"]
    m = req["method"]
    if m == "status":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"ok": True, "running": True, "busy": False, "loaded": [], "in_flight": 0}}}}), flush=True)
    elif m == "unload_vram":
        best_val = best_path.read_text(encoding="utf-8") if best_path.exists() else "<missing>"
        with log_path.open("a", encoding="utf-8") as fh:
            fh.write(f"unload_vram:best={{best_val}}\n")
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"unloaded": True}}}}), flush=True)
    elif m == "shutdown":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"ok": True}}}}), flush=True)
        break
"#,
            events_log.display(),
            user_suite.join("best.pt").display(),
        );

        let ml_client = Arc::new(prompt_engine::MlWorkerClient::new(
            prompt_engine::MlWorkerConfig {
                python: Some(test_python_exe()),
                idle_unload: None,
                request_timeout: Duration::from_secs(10),
                custom_args: Some(vec![
                    "-X".into(),
                    "utf8".into(),
                    "-u".into(),
                    "-c".into(),
                    script,
                ]),
                ..Default::default()
            },
        ));
        let base_cfg = ComposerConfig {
            app_data_dir: app_data.clone(),
            data_dir: Some(data_dir.clone()),
            kb_dir: Some(kb_dir.clone()),
            base_suite_dir: Some(base_suite),
            query_gpu_in_monitor: false,
            ..Default::default()
        };
        let svc = Arc::new(AiComposerService::with_ml_client(
            base_cfg.clone(),
            Arc::clone(&ml_client),
        ));
        let shared = Arc::new(SharedAiComposerService::with_service(base_cfg, "", svc));
        let toasts = Rc::new(std::cell::RefCell::new(Vec::new()));
        let (mut vcx, ctrl) = init_ai_composer_test_app(&app_data, shared, Rc::clone(&toasts), cx);

        let wait_idle = |vcx: &mut gpui_kit::VisualTestContext,
                         ctrl: &Entity<AiComposerController>| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            vcx.run_until_parked();
            while std::time::Instant::now() < deadline
                && ctrl.read_with(vcx, |this, _| {
                    this.retrain_status.is_none()
                        || this.status_loading
                        || this.resetting_to_base
                        || this.rolling_back
                })
            {
                std::thread::sleep(Duration::from_millis(15));
                vcx.run_until_parked();
            }
            vcx.run_until_parked();
            vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };

        // 1. Pure Base Mode: Reset to Base button is rendered (>= 28px ADR-0001) and DISABLED.
        vcx.update(|_, cx| {
            ctrl.update(cx, |this, cx| {
                this.right_tab = RightTab::SelfImprove;
                this.refresh_self_improve(cx);
                cx.notify();
            });
        });
        wait_idle(&mut vcx, &ctrl);

        let reset_bounds_base = vcx
            .debug_bounds("ai-composer-reset-base-btn")
            .expect("Reset to Base button must render in ACTIVE MULTI-LORA SUITE card");
        assert!(
            reset_bounds_base.size.height >= px(28.),
            "ADR-0001 requires destructive button height >= 28px, got {:?}",
            reset_bounds_base.size.height
        );
        click_debug_selector(&mut vcx, "ai-composer-reset-base-btn");
        vcx.update(|window, cx| {
            assert!(
                !window.has_active_dialog(cx),
                "Reset to Base must be disabled in pure Base Mode"
            );
        });

        // 2. Promote personalized user suite + user KB checkpoints; verify disabled while GPU busy.
        std::fs::create_dir_all(&user_suite).unwrap();
        std::fs::create_dir_all(&kb_dir).unwrap();
        for (name, val) in [
            ("best.pt", "user_best"),
            (
                "corpus.json",
                r#"{"vocab":["<pad>","1girl","solo"],"corpus":[]}"#,
            ),
            ("lora_keep.pt", "user_keep"),
            (
                "policy.json",
                r#"{"exploit":{"w_keep":0.7,"w_fail":0.0,"w_ts":0.0,"w_ml_step":0.0,"novel_bonus":1.2}}"#,
            ),
            (
                "active_meta.json",
                r#"{"mode":"personalized","schema_version":1,"at":"2026-12-11 11:30","loras":["keep"]}"#,
            ),
        ] {
            std::fs::write(user_suite.join(name), val).unwrap();
        }
        std::fs::write(kb_dir.join("failure_ml.pt"), "user_critic").unwrap();
        std::fs::write(kb_dir.join("qwen_reranker.pt"), "user_reranker").unwrap();

        vcx.update(|_, cx| {
            ctrl.update(cx, |this, cx| {
                this.refresh_self_improve(cx);
            });
        });
        wait_idle(&mut vcx, &ctrl);
        ctrl.read_with(&vcx, |this, _| {
            let st = this.retrain_status.as_ref().unwrap();
            assert_eq!(
                format_active_model_badge(&st.active_model),
                "Personalized Multi-LoRA · Trained 2026-12-11 11:30"
            );
        });

        // Disabled during GPU busy state
        vcx.update(|_, cx| {
            ctrl.update(cx, |this, cx| {
                this.running = true;
                cx.notify();
            });
        });
        click_debug_selector(&mut vcx, "ai-composer-reset-base-btn");
        vcx.update(|window, cx| {
            assert!(
                !window.has_active_dialog(cx),
                "Reset to Base must be disabled while GPU inference/retraining is in flight"
            );
            ctrl.update(cx, |this, cx| {
                this.running = false;
                cx.notify();
            });
        });

        // 3. Enabled in Personalized mode: clicking opens blocking Confirmation Dialog (ADR-0001 footer).
        click_debug_selector(&mut vcx, "ai-composer-reset-base-btn");
        vcx.update(|window, cx| {
            assert!(
                window.has_active_dialog(cx),
                "Clicking enabled Reset to Base must open blocking Confirmation Dialog"
            );
            let _ = window.draw(cx);
        });
        let cancel_bounds = vcx
            .debug_bounds("ai-composer-reset-base-cancel-btn")
            .expect("Confirmation Dialog must render Cancel button");
        let confirm_bounds = vcx
            .debug_bounds("ai-composer-reset-base-confirm-btn")
            .expect("Confirmation Dialog must render Confirm Reset button");
        assert!(cancel_bounds.size.height >= px(28.));
        assert!(confirm_bounds.size.height >= px(28.));
        assert!(
            confirm_bounds.origin.x - (cancel_bounds.origin.x + cancel_bounds.size.width)
                >= px(7.5),
            "ADR-0001 requires >= 8px gap between Cancel and destructive Reset button: cancel={cancel_bounds:?}, confirm={confirm_bounds:?}"
        );

        // 4. Clicking Cancel is a strict no-op (suite, worker, and history completely untouched).
        click_debug_selector(&mut vcx, "ai-composer-reset-base-cancel-btn");
        vcx.update(|window, cx| {
            assert!(!window.has_active_dialog(cx));
        });
        assert!(user_suite.join("best.pt").is_file());
        assert!(kb_dir.join("failure_ml.pt").is_file());
        assert!(
            !events_log.exists(),
            "Cancel must NOT send unload_vram to resident worker"
        );
        ctrl.read_with(&vcx, |this, _| {
            let st = this.retrain_status.as_ref().unwrap();
            assert_eq!(st.active_model.mode.as_deref(), Some("personalized"));
            assert!(st.history.is_empty());
        });

        // 5. Re-open dialog and Confirm -> unloads VRAM first, resets to Base, updates badge & Snapshots list.
        click_debug_selector(&mut vcx, "ai-composer-reset-base-btn");
        vcx.update(|window, cx| {
            assert!(window.has_active_dialog(cx));
        });
        click_debug_selector(&mut vcx, "ai-composer-reset-base-confirm-btn");
        wait_idle(&mut vcx, &ctrl);

        let log_txt = std::fs::read_to_string(&events_log).unwrap_or_default();
        assert!(
            log_txt.contains("unload_vram:best=user_best"),
            "confirming Reset to Base must unload VRAM before removing best.pt; got: {log_txt}"
        );
        assert!(!user_suite.join("best.pt").exists());
        assert!(!kb_dir.join("failure_ml.pt").exists());
        assert!(!kb_dir.join("qwen_reranker.pt").exists());
        assert!(
            toasts
                .borrow()
                .iter()
                .any(|(m, lvl)| m.contains("Danbooru Base") && *lvl == ToastLevel::Success),
            "expected Reset to Base success toast: {:?}",
            toasts.borrow()
        );

        ctrl.read_with(&vcx, |this, _| {
            let st = this.retrain_status.as_ref().unwrap();
            assert_eq!(st.active_model.mode.as_deref(), Some("base"));
            assert_eq!(
                format_active_model_badge(&st.active_model),
                "Danbooru Base (Taste-Free)"
            );
            let snap = st
                .snapshots
                .iter()
                .find(|s| s.name.starts_with("prev_before_reset_"))
                .expect("prev_before_reset_* must be listed in Snapshots & Rollback");
            assert!(snap.has_critic);
            assert!(snap.has_reranker);
            assert_eq!(st.history[0].status, "reset_to_base");
        });

        // Now back in Base Mode, clicking Reset to Base is disabled again.
        click_debug_selector(&mut vcx, "ai-composer-reset-base-btn");
        vcx.update(|window, cx| {
            assert!(!window.has_active_dialog(cx));
        });
    }
}
