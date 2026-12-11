//! Framework-agnostic AI Composer service (`Prompt Studio -> AI Composer`).
//!
//! Unifies:
//! - Pure-Rust rule & tag SSOT (`resolve_effective_bans`, `screen_prompt_tags`),
//! - Pure-Rust V3 corpus/snapshot/folder operations (`v3_store`),
//! - Pure-Rust training/job/lock/GPU monitoring (`v3_monitor`),
//! - Pure-Rust ComfyUI HTTP workflow submission (`comfy_http`),
//! - Resident PyTorch JSON-RPC 2.0 ML worker orchestration (`ml_bridge`), including
//!   Win32 Job Object cancellation, idle VRAM unload, ComfyUI VRAM contention avoidance,
//!   and VRAM-safe atomic snapshot rollback.
//!
//! Zero `tauri` imports: directly consumable by both Phase 1 `src-tauri` and Phase 2 GPUI.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

use crate::bootstrap::{
    inspect_environment, BootstrapInstallResult, BootstrapInstaller, ComposerEnvironmentStatus,
    InstallTarget, RuntimeTier,
};
use crate::comfy_http::{self, ComfySendOptions, ComfySendResult, ComfyStatus};
use crate::ml_bridge::{resolve_tools_dir, MlWorkerClient, MlWorkerConfig};
use crate::post_process::{post_process_prompts, ComposerPostProcessOptions};
use crate::recombine::boilerplate::Boilerplate;
use crate::recombine::conflicts::{self, Edit, ResolveOptions};
use crate::recombine::decompose::{decompose, PlacedTag};
use crate::recombine::outfits;
use crate::recombine::screen;
use crate::recombine::solo;
use crate::tagdict::{self, normalize_tag, TagDict};
use crate::traits::{EngineError, NoopProgress, ProgressSink};
use crate::v3_monitor::{self, MonitorSnapshot};
pub use crate::v3_store::ResetToBaseResult;
use crate::v3_store::{self, MarkFolderResult, RetrainStatus};
use crate::workshop::filter::{effective_exact_bans, effective_partial_bans};
use crate::workshop::types::WildcardFilter;
use crate::workshop::utils::split_prompt_tags;

/// Pure-Rust folder mark result returned by [`AiComposerService::mark_sorted_folder`].
pub type SortedFolderMarkResult = MarkFolderResult;

/// Pure-Rust monitor snapshot returned by [`AiComposerService::monitor_snapshot`].
pub type ComposerMonitorSnapshot = MonitorSnapshot;

/// Managed files whose absence from a target snapshot causes atomic orphan cleanup.
const ROLLBACK_SUITE_MANAGED: &[&str] = &[
    "corpus.json",
    "best.pt",
    "lora_ts.pt",
    "lora_keep.pt",
    "lora_fail.pt",
    "policy.json",
    "active_meta.json",
];
const ROLLBACK_KB_MANAGED: &[&str] = &["failure_ml.pt", "qwen_reranker.pt"];

/// Configuration for [`AiComposerService`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposerConfig {
    /// Application data root (`app_data_dir`), used for `danbooru.csv` and default V3 paths.
    pub app_data_dir: PathBuf,
    /// Optional explicit V3 data directory (overrides `<app_data_dir>/preference-lab/v3`).
    #[serde(default)]
    pub data_dir: Option<PathBuf>,
    /// Optional explicit knowledge-base directory holding `failure_ml.pt` and `qwen_reranker.pt`.
    #[serde(default)]
    pub kb_dir: Option<PathBuf>,
    /// Optional explicit `tools/` directory containing `v3/ml_worker.py`.
    #[serde(default)]
    pub tools_dir: Option<PathBuf>,
    /// Optional Python executable or virtualenv directory override.
    #[serde(default)]
    pub python_override: Option<String>,
    /// Optional ComfyUI / training output root directory.
    #[serde(default)]
    pub comfy_output_dir: Option<PathBuf>,
    /// Registered ComfyView Authorized Library Folders automatically included in retraining scan discovery.
    #[serde(default)]
    pub authorized_folders: Vec<PathBuf>,
    /// Optional explicit ComfyView SQLite library DB path (overrides `<app_data_dir>/.image_manager_v3.db`).
    #[serde(default)]
    pub comfyview_db_path: Option<PathBuf>,
    /// Idle seconds before ML worker automatically unloads GPU VRAM (`None` = 120s, `<= 0` disables).
    #[serde(default)]
    pub idle_unload_secs: Option<f64>,
    /// Optional default ComfyUI workflow template directory (`template_api.json` / `template_ui.json`).
    #[serde(default)]
    pub default_template_dir: Option<PathBuf>,
    /// Unload active ML worker VRAM before sending jobs to ComfyUI so both never contend for GPU memory.
    #[serde(default = "default_true")]
    pub unload_ml_vram_before_comfy: bool,
    /// Query `nvidia-smi` during `monitor_snapshot()` (`true` by default).
    #[serde(default = "default_true")]
    pub query_gpu_in_monitor: bool,
    /// Request timeout for ML worker RPC calls (`None` uses 600s).
    #[serde(default)]
    pub ml_request_timeout: Option<Duration>,
    /// Optional executable directory override (for deterministic beside-exe path resolution in tests).
    #[serde(default)]
    pub exe_dir_override: Option<PathBuf>,
    /// Optional explicit read-only Danbooru Base Suite directory.
    #[serde(default)]
    pub base_suite_dir: Option<PathBuf>,
    /// Optional explicit read-only bundled `danbooru.csv` fallback path.
    #[serde(default)]
    pub bundled_danbooru_csv: Option<PathBuf>,
    /// Optional GitHub Releases asset base URL override (defaults to `v<CARGO_PKG_VERSION>`).
    #[serde(default)]
    pub release_base_url: Option<String>,
    /// Optional local JSON manifest path override (for loopback HTTP / offline tests).
    #[serde(default)]
    pub bootstrap_manifest_path: Option<PathBuf>,
    /// Optional NVIDIA GPU detection override (for deterministic CUDA/CPU tier recommendation).
    #[serde(default)]
    pub nvidia_gpu_override: Option<bool>,
    /// Disable local dev workspace Python/tools fallback (also honors `COMFYVIEW_DISABLE_DEV_FALLBACK=1`).
    #[serde(default)]
    pub disable_dev_fallback: bool,
}

fn default_true() -> bool {
    true
}

impl Default for ComposerConfig {
    fn default() -> Self {
        Self {
            app_data_dir: v3_store::default_app_data_dir(),
            data_dir: None,
            kb_dir: None,
            tools_dir: None,
            python_override: None,
            comfy_output_dir: None,
            authorized_folders: Vec::new(),
            comfyview_db_path: None,
            idle_unload_secs: Some(120.0),
            default_template_dir: None,
            unload_ml_vram_before_comfy: true,
            query_gpu_in_monitor: true,
            ml_request_timeout: None,
            exe_dir_override: None,
            base_suite_dir: None,
            bundled_danbooru_csv: None,
            release_base_url: None,
            bootstrap_manifest_path: None,
            nvidia_gpu_override: None,
            disable_dev_fallback: false,
        }
    }
}

/// Request payload for [`AiComposerService::produce`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProduceRequest {
    pub count: usize,
    pub pair_share: f64,
    pub explore: f64,
    pub anti_near: bool,
    #[serde(default)]
    pub character: String,
    #[serde(default)]
    pub must: String,
    #[serde(default)]
    pub ban: String,
    #[serde(default)]
    pub boost: String,
    /// Optional Workshop filter for Rust SSOT ban resolution (`exact_match - exceptions`).
    #[serde(default)]
    pub workshop_filter: Option<WildcardFilter>,
    /// Optional device override (`"auto"`, `"cpu"`, `"cuda"`).
    #[serde(default)]
    pub device: Option<String>,
    /// Optional deterministic RNG seed.
    #[serde(default)]
    pub seed: Option<u64>,
    /// When `Some(true)`, skips writing generated prompts into `v3.sqlite`.
    #[serde(default)]
    pub no_ledger: Option<bool>,
}

impl Default for ProduceRequest {
    fn default() -> Self {
        Self {
            count: 200,
            pair_share: 0.5,
            explore: 0.15,
            anti_near: true,
            character: String::new(),
            must: String::new(),
            ban: String::new(),
            boost: String::new(),
            workshop_filter: None,
            device: None,
            seed: None,
            no_ledger: None,
        }
    }
}

/// Output returned by [`AiComposerService::produce`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProduceResponse {
    pub prompts: Vec<String>,
    pub device: String,
    #[serde(default)]
    pub short: Vec<Vec<String>>,
    pub count: usize,
    #[serde(default)]
    pub meta: Vec<Value>,
    /// Canonical normalized ban list applied after `Workshop` exception subtraction.
    pub effective_bans: Vec<String>,
}

/// Output returned by [`AiComposerService::produce_with_post_process`], carrying both the final
/// post-processed prompts (in `response.prompts`) and the raw ML `base_prompts` for instant Re-roll.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostProcessedProduceResponse {
    pub response: ProduceResponse,
    pub base_prompts: Vec<String>,
}

/// Request payload for [`AiComposerService::comfy_send`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComfySendRequest {
    pub prompts: Vec<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub template: Option<PathBuf>,
    #[serde(default)]
    pub subfolder: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub random_sizes: Vec<(u32, u32)>,
    #[serde(default)]
    pub seed_base: Option<u64>,
    /// Per-call override for [`ComposerConfig::unload_ml_vram_before_comfy`].
    #[serde(default)]
    pub unload_ml_vram: Option<bool>,
}

/// Result returned by [`AiComposerService::retrain_rollback`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackResult {
    pub status: String,
    pub restored: String,
    pub backup: String,
    pub removed_orphans: Vec<String>,
}

/// Outfit cluster summary in [`PromptScreenResult`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenedOutfit {
    pub kind: String,
    pub tags: Vec<String>,
}

/// Result of pure-Rust non-ML prompt tag screening via `recombine` & `workshop::filter` SSOT.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptScreenResult {
    pub normalized_tags: Vec<String>,
    pub boilerplate_tags: Vec<String>,
    pub named_tags: Vec<String>,
    pub companion_tags: Vec<String>,
    pub one_girl_alone: bool,
    pub has_solo_conflict: bool,
    pub outfits: Vec<ScreenedOutfit>,
    pub has_multiple_outfits: bool,
    pub banned_tags: Vec<String>,
    pub conflict_edits: Vec<Edit>,
    pub clean_tags: Vec<String>,
    pub clean_prompt: String,
}

/// Single Source of Truth for merging user `explicit_ban` tags with
/// [`effective_exact_bans`] (`workshop.exact_match - workshop.exceptions`).
///
/// Rescues `workshop.exceptions` from `workshop.exact_match` case-insensitively and across
/// underscore/space/escape variations, while always preserving the user's explicit per-run `ban`
/// input and deduplicating normalized tags in order.
pub fn resolve_effective_bans(
    workshop: Option<&WildcardFilter>,
    explicit_ban: &str,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    for raw in split_prompt_tags(explicit_ban) {
        let norm = normalize_tag(&raw);
        if !norm.is_empty() && seen.insert(norm.clone()) {
            out.push(norm);
        }
    }

    if let Some(filter) = workshop {
        for norm in effective_exact_bans(filter) {
            if !norm.is_empty() && seen.insert(norm.clone()) {
                out.push(norm);
            }
        }
    }

    out
}

/// Screen a prompt's tags purely in Rust using the `recombine` & `workshop::filter` SSOT
/// (`boilerplate`, `solo`, `outfits`, `conflicts`, `screen`, and `effective_exact_bans`).
pub fn screen_prompt_tags(
    tags: &[String],
    workshop: Option<&WildcardFilter>,
) -> PromptScreenResult {
    screen_prompt_tags_with_dict(tags, workshop, None)
}

/// Variant of [`screen_prompt_tags`] that also consults an optional [`TagDict`] for
/// dictionary-backed character/copyright/artist detection.
pub fn screen_prompt_tags_with_dict(
    tags: &[String],
    workshop: Option<&WildcardFilter>,
    dict: Option<&TagDict>,
) -> PromptScreenResult {
    let mut seen = HashSet::new();
    let mut normalized_tags = Vec::new();
    for raw in tags {
        for piece in split_prompt_tags(raw) {
            let norm = normalize_tag(&piece);
            if !norm.is_empty() && seen.insert(norm.clone()) {
                normalized_tags.push(norm);
            }
        }
    }

    let bp = Boilerplate::default();
    let mut boilerplate_tags = Vec::new();
    let mut named_tags = Vec::new();
    let mut companion_tags = Vec::new();

    for t in &normalized_tags {
        if bp.contains(t, dict) {
            boilerplate_tags.push(t.clone());
        }
        if screen::is_named_tag(t, dict) {
            named_tags.push(t.clone());
        }
        if solo::is_companion_tag(t) {
            companion_tags.push(t.clone());
        }
    }

    let tag_set: BTreeSet<String> = normalized_tags.iter().cloned().collect();
    let one_girl_alone = solo::one_girl_alone(&tag_set);
    let has_solo_conflict = tag_set.contains("solo") && !solo::others(&tag_set).is_empty();

    let norm_refs: Vec<&str> = normalized_tags.iter().map(String::as_str).collect();
    let outfits: Vec<ScreenedOutfit> = outfits::split(&norm_refs)
        .into_iter()
        .map(|o| ScreenedOutfit {
            kind: o.kind,
            tags: o.tags,
        })
        .collect();
    let has_multiple_outfits = outfits.len() > 1;

    let banned_tags = if let Some(filter) = workshop {
        let exact_bans: HashSet<String> = effective_exact_bans(filter).into_iter().collect();
        let partial_bans = effective_partial_bans(filter);
        let exceptions: HashSet<String> = filter
            .exceptions
            .iter()
            .map(|s| normalize_tag(s))
            .filter(|s| !s.is_empty())
            .collect();
        let simple_exclusions: Vec<String> = if filter.simple_mode {
            filter
                .simple_exclusions
                .iter()
                .map(|s| {
                    let norm = normalize_tag(s);
                    if norm.is_empty() {
                        s.trim().to_lowercase()
                    } else {
                        norm
                    }
                })
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            Vec::new()
        };

        normalized_tags
            .iter()
            .filter(|t| {
                if exceptions.contains(t.as_str()) {
                    return false;
                }
                if filter.simple_mode {
                    return simple_exclusions
                        .iter()
                        .any(|ex| t.as_str() == ex || t.contains(ex.as_str()));
                }
                exact_bans.contains(t.as_str())
                    || partial_bans.iter().any(|p| t.contains(p.as_str()))
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    let banned_set: HashSet<&str> = banned_tags.iter().map(String::as_str).collect();
    let surviving: Vec<String> = normalized_tags
        .iter()
        .filter(|t| !banned_set.contains(t.as_str()))
        .cloned()
        .collect();

    let decomp = decompose(&surviving, dict);
    let placed: Vec<PlacedTag> = decomp.placed().cloned().collect();
    let (resolved, conflict_edits) = conflicts::resolve(placed, &ResolveOptions::default());
    let clean_tags: Vec<String> = resolved.into_iter().map(|p| p.normalized).collect();
    let clean_prompt = clean_tags.join(", ");

    PromptScreenResult {
        normalized_tags,
        boilerplate_tags,
        named_tags,
        companion_tags,
        one_girl_alone,
        has_solo_conflict,
        outfits,
        has_multiple_outfits,
        banned_tags,
        conflict_edits,
        clean_tags,
        clean_prompt,
    }
}

/// Framework-agnostic async service coordinating AI Composer workflows across
/// Phase 1 (`src-tauri`) and Phase 2 (`apps/comfyview-gpui`).
pub struct AiComposerService {
    config: ComposerConfig,
    ml_client: OnceCell<Arc<MlWorkerClient>>,
    injected_ml_client: bool,
    http_client: reqwest::Client,
}

impl AiComposerService {
    /// Construct a new [`AiComposerService`]. The resident ML worker is spawned lazily on the
    /// first ML RPC call so pure-Rust status/monitor/ComfyUI/screening calls incur zero Python startup.
    pub fn new(config: ComposerConfig) -> Self {
        let http_client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            config,
            ml_client: OnceCell::new(),
            injected_ml_client: false,
            http_client,
        }
    }

    /// Construct an [`AiComposerService`] with a pre-configured [`MlWorkerClient`] (primarily for tests).
    pub fn with_ml_client(config: ComposerConfig, ml_client: Arc<MlWorkerClient>) -> Self {
        let cell = OnceCell::new();
        let _ = cell.set(ml_client);
        let http_client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            config,
            ml_client: cell,
            injected_ml_client: true,
            http_client,
        }
    }

    /// Returns `true` when constructed via [`Self::with_ml_client`] (pre-injected test/mock worker).
    pub fn has_injected_ml_client(&self) -> bool {
        self.injected_ml_client
    }

    /// Inspect local AI Composer runtime & base pack environment with ZERO network calls and ZERO Python spawns.
    pub fn environment_status(&self) -> ComposerEnvironmentStatus {
        inspect_environment(&self.config)
    }

    /// Download, SHA-256 verify, extract, health-check, and atomically install required AI Composer
    /// packs from GitHub Releases (or configured `release_base_url`).
    pub async fn bootstrap_from_release(
        &self,
        tier: RuntimeTier,
        target: InstallTarget,
        progress: Option<&dyn ProgressSink>,
        cancel: CancellationToken,
    ) -> Result<BootstrapInstallResult, EngineError> {
        let installer = BootstrapInstaller::with_default_http(self.config.clone());
        installer
            .install_from_release(tier, target, progress, cancel)
            .await
    }

    /// SHA-256 verify, extract, health-check, and atomically install locally transferred offline `.zip` packs.
    pub async fn import_offline_packs(
        &self,
        zip_paths: Vec<PathBuf>,
        target: InstallTarget,
        progress: Option<&dyn ProgressSink>,
        cancel: CancellationToken,
    ) -> Result<BootstrapInstallResult, EngineError> {
        let installer = BootstrapInstaller::with_default_http(self.config.clone());
        installer
            .import_offline_packs(&zip_paths, target, progress, cancel)
            .await
    }

    /// Access service configuration.
    pub fn config(&self) -> &ComposerConfig {
        &self.config
    }

    /// Shared `reqwest::Client` held by the service.
    pub fn http_client(&self) -> &reqwest::Client {
        &self.http_client
    }

    /// Resolve effective V3 data directory.
    pub fn resolved_data_dir(&self) -> PathBuf {
        self.config
            .data_dir
            .clone()
            .unwrap_or_else(|| v3_store::v3_data_dir(Some(&self.config.app_data_dir)))
    }

    /// Resolve effective ComfyUI / training output root directory (empty if unconfigured).
    pub fn resolved_output_dir(&self) -> PathBuf {
        v3_store::comfy_output_dir(self.config.comfy_output_dir.as_deref())
    }

    /// Resolve deduplicated candidate scan roots (`training_output_dir` + `authorized_folders`).
    pub fn resolved_scan_roots(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut push_root = |p: PathBuf| {
            let trimmed = p.to_string_lossy().trim().to_string();
            if trimmed.is_empty() {
                return;
            }
            let key = comfy_core::normalize_path(&trimmed)
                .trim_end_matches('/')
                .to_lowercase();
            if !key.is_empty() && seen.insert(key) {
                out.push(PathBuf::from(trimmed));
            }
        };
        let output_dir = self.resolved_output_dir();
        if !output_dir.as_os_str().is_empty() {
            push_root(output_dir);
        }
        for folder in &self.config.authorized_folders {
            push_root(folder.clone());
        }
        out
    }

    /// Resolve ComfyView SQLite library DB path (`.image_manager_v3.db` with fallback to `.image_manager_v2.db`).
    pub fn resolved_comfyview_db_path(&self) -> PathBuf {
        self.config
            .comfyview_db_path
            .clone()
            .unwrap_or_else(|| v3_store::comfyview_db_path(Some(&self.config.app_data_dir)))
    }

    /// Resolve effective `tools/` directory.
    pub fn resolved_tools_dir(&self) -> PathBuf {
        resolve_tools_dir(
            self.config.tools_dir.as_deref(),
            self.config.exe_dir_override.as_deref(),
            Some(&self.config.app_data_dir),
        )
    }

    /// Resolve effective mutable KB directory (`failure_ml.pt`, `qwen_reranker.pt`).
    /// Always routes mutable KB writes to `<data_dir>/kb` under `%APPDATA%` unless overridden.
    pub fn resolved_kb_dir(&self) -> PathBuf {
        if let Some(dir) = &self.config.kb_dir {
            return dir.clone();
        }
        if let Some(env_kb) = std::env::var_os("COMFYVIEW_V3_KB").filter(|p| !p.is_empty()) {
            return PathBuf::from(env_kb);
        }
        self.resolved_data_dir().join("kb")
    }

    /// Resolve read-only Danbooru `base_suite` fallback directory if present.
    pub fn resolved_base_suite_dir(&self) -> Option<PathBuf> {
        let tools = self.resolved_tools_dir();
        v3_store::resolve_base_suite_dir(
            self.config.base_suite_dir.as_deref(),
            self.config.exe_dir_override.as_deref(),
            Some(&self.config.app_data_dir),
            Some(&tools),
        )
    }

    /// Resolve active Multi-LoRA suite directory: user `<data_dir>/lm_lora_suite` first,
    /// falling back read-only to `base_suite`.
    pub fn resolved_active_suite(&self) -> Option<(PathBuf, v3_store::SuiteSource)> {
        let data_dir = self.resolved_data_dir();
        let tools = self.resolved_tools_dir();
        v3_store::resolve_active_suite_dir(
            &data_dir,
            self.config.base_suite_dir.as_deref(),
            self.config.exe_dir_override.as_deref(),
            Some(&self.config.app_data_dir),
            Some(&tools),
        )
    }

    fn build_ml_config(&self) -> MlWorkerConfig {
        let defaults = MlWorkerConfig::default();
        let idle_unload = match self.config.idle_unload_secs {
            None => defaults.idle_unload,
            Some(secs) if secs <= 0.0 => None,
            Some(secs) => Some(Duration::from_secs_f64(secs)),
        };
        MlWorkerConfig {
            python: self.config.python_override.clone(),
            tools_dir: self.config.tools_dir.clone(),
            app_data_dir: Some(self.config.app_data_dir.clone()),
            data_dir: Some(self.resolved_data_dir()),
            exe_dir_override: self.config.exe_dir_override.clone(),
            base_suite_dir: self.resolved_base_suite_dir(),
            bundled_danbooru_csv: self.config.bundled_danbooru_csv.clone(),
            idle_unload,
            request_timeout: self
                .config
                .ml_request_timeout
                .unwrap_or(defaults.request_timeout),
            custom_args: None,
        }
    }

    async fn ml_client(&self) -> &Arc<MlWorkerClient> {
        self.ml_client
            .get_or_init(|| async { Arc::new(MlWorkerClient::new(self.build_ml_config())) })
            .await
    }

    fn existing_ml_client(&self) -> Option<&Arc<MlWorkerClient>> {
        self.ml_client.get()
    }

    /// SSOT ban list resolution (`explicit_ban` + `effective_exact_bans(workshop)`).
    pub fn resolve_effective_bans(
        &self,
        workshop: Option<&WildcardFilter>,
        explicit_ban: &str,
    ) -> Vec<String> {
        resolve_effective_bans(workshop, explicit_ban)
    }

    /// Pure-Rust non-ML prompt tag screening using `recombine` SSOT + `app_data_dir` dictionary (or bundled read-only fallback).
    pub fn screen_prompt_tags(
        &self,
        tags: &[String],
        workshop: Option<&WildcardFilter>,
    ) -> PromptScreenResult {
        let dict = tagdict::load_with_fallback(
            &self.config.app_data_dir,
            self.config.bundled_danbooru_csv.as_deref(),
        );
        screen_prompt_tags_with_dict(tags, workshop, dict.as_deref())
    }

    /// Generate prompts via the resident Python ML worker, enforcing Rust Workshop ban SSOT.
    pub async fn produce(
        &self,
        req: ProduceRequest,
        progress: Option<&dyn ProgressSink>,
        cancel: CancellationToken,
    ) -> Result<ProduceResponse, EngineError> {
        let effective_bans = resolve_effective_bans(req.workshop_filter.as_ref(), &req.ban);
        let count = req.count.max(1);
        let pair_share = req.pair_share.clamp(0.0, 1.0);
        let explore = req.explore.clamp(0.0, 0.5);

        let mut params = serde_json::Map::new();
        params.insert("count".into(), json!(count));
        params.insert("pair_share".into(), json!(pair_share));
        params.insert("explore".into(), json!(explore));
        params.insert("anti_near".into(), json!(req.anti_near));
        params.insert("character".into(), json!(req.character));
        params.insert("must".into(), json!(req.must));
        params.insert("ban".into(), json!(effective_bans));
        params.insert("boost".into(), json!(req.boost));

        let data_dir = self.resolved_data_dir();
        params.insert(
            "state_path".into(),
            json!(data_dir.join("lora_produce_state.json")),
        );

        let active_suite = self.resolved_active_suite();
        match active_suite {
            Some((suite_path, v3_store::SuiteSource::UserPersonalized)) => {
                params.insert("suite_dir".into(), json!(suite_path));
                let kb = self.resolved_kb_dir();
                let critic_file = kb.join("failure_ml.pt");
                if critic_file.is_file() {
                    params.insert("critic_path".into(), json!(critic_file));
                }
                let reranker_file = kb.join("qwen_reranker.pt");
                if reranker_file.is_file() {
                    params.insert("reranker_path".into(), json!(reranker_file));
                }
            }
            Some((suite_path, v3_store::SuiteSource::BundledBase)) => {
                // Taste-Free Base Mode: read-only base_suite, NEVER point at author critic/reranker.
                params.insert("suite_dir".into(), json!(suite_path));
            }
            None => {
                if self.config.data_dir.is_some() {
                    params.insert("suite_dir".into(), json!(v3_store::suite_dir(&data_dir)));
                }
                let kb = self.resolved_kb_dir();
                let critic_file = kb.join("failure_ml.pt");
                if critic_file.is_file() {
                    params.insert("critic_path".into(), json!(critic_file));
                }
                let reranker_file = kb.join("qwen_reranker.pt");
                if reranker_file.is_file() {
                    params.insert("reranker_path".into(), json!(reranker_file));
                }
            }
        }
        if let Some(dev) = req
            .device
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            params.insert("device".into(), json!(dev));
        }
        if let Some(seed) = req.seed {
            params.insert("seed".into(), json!(seed));
        }
        if let Some(no_ledger) = req.no_ledger {
            params.insert("no_ledger".into(), json!(no_ledger));
        }

        let client = self.ml_client().await;
        let res = client
            .lora_produce(Value::Object(params), progress, &cancel)
            .await?;

        Ok(ProduceResponse {
            prompts: res.prompts,
            device: res.device,
            short: res.short,
            count: res.count,
            meta: res.meta,
            effective_bans,
        })
    }

    /// Generate prompts via [`Self::produce`] and optionally apply pure-Rust Post-FX / Camera
    /// post-processing, recording post-processed `vocab_hash` rows into `v3.sqlite` when enabled.
    pub async fn produce_with_post_process(
        &self,
        req: ProduceRequest,
        post_process: Option<ComposerPostProcessOptions>,
        progress: Option<&dyn ProgressSink>,
        cancel: CancellationToken,
    ) -> Result<PostProcessedProduceResponse, EngineError> {
        let character = req.character.clone();
        let must = req.must.clone();
        let ban = req.ban.clone();
        let wf = req.workshop_filter.clone();
        let seed = req.seed;
        let no_ledger = req.no_ledger.unwrap_or(false);

        let mut response = self.produce(req, progress, cancel).await?;
        let base_prompts = response.prompts.clone();

        if let Some(pp) = post_process.filter(|p| p.is_active()) {
            let final_prompts = post_process_prompts(
                &base_prompts,
                &pp,
                &character,
                &must,
                &ban,
                wf.as_ref(),
                seed,
            );
            if !no_ledger && !final_prompts.is_empty() {
                if let Err(err) = self
                    .record_postprocessed_prompts(final_prompts.clone(), response.meta.clone())
                    .await
                {
                    log::warn!("[ai-composer] Failed to record post-processed ledger: {err}");
                }
            }
            response.prompts = final_prompts;
        }

        Ok(PostProcessedProduceResponse {
            response,
            base_prompts,
        })
    }

    /// Record post-processed or re-rolled prompts into `v3.sqlite`'s `generated_prompt` ledger
    /// on a blocking Tokio thread so callers never block the UI executor.
    pub async fn record_postprocessed_prompts(
        &self,
        prompts: Vec<String>,
        metas: Vec<Value>,
    ) -> Result<usize, EngineError> {
        let data_dir = self.resolved_data_dir();
        let active_suite = self.resolved_active_suite().map(|(p, _)| p);
        tokio::task::spawn_blocking(move || {
            v3_store::record_postprocessed_prompts_with_suite(
                &data_dir,
                active_suite.as_deref(),
                &prompts,
                &metas,
            )
        })
        .await
        .map_err(|e| EngineError::Metadata(format!("record_postprocessed_prompts failed: {e}")))?
    }

    /// Read active model metadata, snapshots, policy, sorted folders, and history in pure Rust (zero Python).
    pub async fn retrain_status(&self) -> Result<RetrainStatus, EngineError> {
        let data_dir = self.resolved_data_dir();
        let scan_roots = self.resolved_scan_roots();
        let base_suite = self.resolved_base_suite_dir();
        tokio::task::spawn_blocking(move || {
            v3_store::get_retrain_status_with_roots(&data_dir, &scan_roots, base_suite.as_deref())
        })
        .await
        .map_err(|e| EngineError::Metadata(format!("retrain_status task failed: {e}")))?
    }

    /// Mark or unmark a sorted folder as done in `v3.sqlite` in pure Rust (zero Python).
    pub async fn mark_sorted_folder(
        &self,
        folder: &str,
        done: bool,
    ) -> Result<SortedFolderMarkResult, EngineError> {
        let trimmed = folder.trim();
        if trimmed.is_empty() {
            return Err(EngineError::InvalidInput(
                "Folder path must not be empty".into(),
            ));
        }
        let folder_buf = PathBuf::from(trimmed);
        let data_dir = self.resolved_data_dir();
        let scan_roots = self.resolved_scan_roots();
        tokio::task::spawn_blocking(move || {
            let db_path = v3_store::v3_db_path(&data_dir);
            let con = v3_store::open_v3_db(&db_path)?;
            v3_store::mark_sorted_folder_multi(&con, &scan_roots, &folder_buf, done)
        })
        .await
        .map_err(|e| EngineError::Metadata(format!("mark_sorted_folder task failed: {e}")))?
    }

    /// Run self-improvement retraining via the resident ML worker (`ml_worker` automatically unloads VRAM).
    pub async fn retrain_run(
        &self,
        device: &str,
        progress: Option<&dyn ProgressSink>,
        cancel: CancellationToken,
    ) -> Result<Value, EngineError> {
        let dev = match device.trim() {
            "" | "auto" => "auto",
            "cpu" => "cpu",
            "cuda" => "cuda",
            other => {
                return Err(EngineError::InvalidInput(format!(
                    "Invalid retrain device `{other}` (expected auto, cpu, or cuda)"
                )));
            }
        };
        let data_dir = self.resolved_data_dir();
        let scan_roots = self.resolved_scan_roots();
        let comfy_db = self.resolved_comfyview_db_path();
        let scan_roots_for_collect = scan_roots.clone();
        let comfy_db_for_collect = comfy_db.clone();
        let extra_prompts = tokio::task::spawn_blocking(move || {
            let db_path = v3_store::v3_db_path(&data_dir);
            let con = v3_store::open_v3_db(&db_path)?;
            v3_store::collect_curated_prompts(
                &con,
                &scan_roots_for_collect,
                Some(&comfy_db_for_collect),
            )
        })
        .await
        .map_err(|e| EngineError::Metadata(format!("collect_curated_prompts failed: {e}")))??;

        let scan_roots_str: Vec<String> = scan_roots
            .iter()
            .map(|p| comfy_core::normalize_path(&p.to_string_lossy()))
            .collect();

        let client = self.ml_client().await;
        client
            .lora_retrain(
                json!({
                    "action": "train",
                    "device": dev,
                    "scan_roots": scan_roots_str,
                    "comfy_db": comfy_core::normalize_path(&comfy_db.to_string_lossy()),
                    "extra_prompts": extra_prompts,
                }),
                progress,
                &cancel,
            )
            .await
    }

    /// Orchestrate VRAM-safe atomic model rollback:
    /// 1) If ML worker is active, send `unload_vram` so no stale tensors/weights remain loaded.
    /// 2) Execute atomic `v3_store::rollback_snapshot` (backup, swap, orphan cleanup).
    /// 3) Return `RollbackResult` including `removed_orphans`.
    pub async fn retrain_rollback(&self, snapshot: &str) -> Result<RollbackResult, EngineError> {
        if let Some(client) = self.existing_ml_client() {
            client.unload_vram().await?;
        }

        let data_dir = self.resolved_data_dir();
        let kb_dir = self.resolved_kb_dir();
        let snapshot_owned = snapshot.to_string();

        tokio::task::spawn_blocking(move || {
            let suite = v3_store::suite_dir(&data_dir);
            let snap_dir = suite.join(&snapshot_owned);

            let mut candidate_orphans: Vec<(String, PathBuf)> = Vec::new();
            if snap_dir.is_dir() {
                for name in ROLLBACK_SUITE_MANAGED {
                    let active = suite.join(name);
                    if active.exists() && !snap_dir.join(name).exists() {
                        candidate_orphans.push(((*name).to_string(), active));
                    }
                }
                for name in ROLLBACK_KB_MANAGED {
                    let active = kb_dir.join(name);
                    if active.exists() && !snap_dir.join(name).exists() {
                        candidate_orphans.push(((*name).to_string(), active));
                    }
                }
            }

            let store_res = v3_store::rollback_snapshot(&data_dir, &kb_dir, &snapshot_owned)?;
            let removed_orphans = candidate_orphans
                .into_iter()
                .filter(|(_, p)| !p.exists())
                .map(|(name, _)| name)
                .collect();

            Ok(RollbackResult {
                status: store_res.status,
                restored: store_res.restored,
                backup: store_res.backup,
                removed_orphans,
            })
        })
        .await
        .map_err(|e| EngineError::Metadata(format!("retrain_rollback task failed: {e}")))?
    }

    /// Orchestrate VRAM-safe atomic reset back to the read-only Danbooru Base Model:
    /// 1) If the resident ML worker is active, send `unload_vram` BEFORE touching any files on disk.
    /// 2) Archive the active user suite and user `kb` checkpoints into a recoverable
    ///    `prev_before_reset_*` snapshot via `v3_store::reset_to_base`, remove active overrides so
    ///    suite resolution reverts immediately to `base_suite`, and record `reset_to_base` history.
    pub async fn reset_to_base(&self) -> Result<ResetToBaseResult, EngineError> {
        if let Some(client) = self.existing_ml_client() {
            client.unload_vram().await?;
        }

        let data_dir = self.resolved_data_dir();
        let kb_dir = self.resolved_kb_dir();
        let base_suite_dir = self.resolved_base_suite_dir();

        tokio::task::spawn_blocking(move || {
            v3_store::reset_to_base(&data_dir, &kb_dir, base_suite_dir.as_deref())
        })
        .await
        .map_err(|e| EngineError::Metadata(format!("reset_to_base task failed: {e}")))?
    }

    /// Query ComfyUI reachability, queue depth, and default template readiness in pure Rust (zero Python).
    pub async fn comfy_status(&self, url: &str) -> Result<ComfyStatus, EngineError> {
        comfy_http::comfy_status(url, self.config.default_template_dir.as_deref()).await
    }

    /// Submit prompts to ComfyUI in pure Rust, optionally unloading resident ML VRAM beforehand
    /// so PyTorch and ComfyUI never contend for GPU memory.
    pub async fn comfy_send(
        &self,
        req: ComfySendRequest,
        progress: Option<&dyn ProgressSink>,
        cancel: CancellationToken,
    ) -> Result<ComfySendResult, EngineError> {
        if req
            .unload_ml_vram
            .unwrap_or(self.config.unload_ml_vram_before_comfy)
        {
            if let Some(client) = self.existing_ml_client() {
                if let Err(err) = client.unload_vram().await {
                    log::warn!("unload_vram before comfy_send failed: {err}");
                }
            }
        }

        let opts = ComfySendOptions {
            url: req.url,
            template: req.template,
            subfolder: req.subfolder,
            width: req.width,
            height: req.height,
            random_sizes: req.random_sizes,
            seed_base: req.seed_base,
        };
        let sink = progress.unwrap_or(&NoopProgress);
        comfy_http::comfy_send(&req.prompts, &opts, sink, &cancel).await
    }

    /// Collect pure-Rust training log, job queue, supervisor lock, and optional GPU telemetry.
    pub async fn monitor_snapshot(&self) -> Result<ComposerMonitorSnapshot, EngineError> {
        let data_dir = self.resolved_data_dir();
        let query_gpu = self.config.query_gpu_in_monitor;
        tokio::task::spawn_blocking(move || {
            v3_monitor::collect_monitor_snapshot(&data_dir, query_gpu)
        })
        .await
        .map_err(|e| EngineError::Metadata(format!("monitor_snapshot task failed: {e}")))?
    }

    /// Query resident ML worker status without spawning Python if the worker has not yet started.
    pub async fn ml_status(&self) -> Result<Value, EngineError> {
        if let Some(client) = self.existing_ml_client() {
            client.status().await
        } else {
            Ok(json!({
                "ok": true,
                "running": false,
                "busy": false,
                "loaded": [],
                "in_flight": 0,
            }))
        }
    }

    /// Unload GPU VRAM in the resident ML worker (no-op if not running).
    pub async fn unload_vram(&self) -> Result<Value, EngineError> {
        if let Some(client) = self.existing_ml_client() {
            client.unload_vram().await
        } else {
            Ok(json!({ "unloaded": true }))
        }
    }

    /// Immediately terminate the resident ML worker's Win32 Job Object and fail all pending calls.
    pub async fn cancel_active_ml(&self) -> Result<(), EngineError> {
        if let Some(client) = self.existing_ml_client() {
            client.cancel_active().await
        } else {
            Ok(())
        }
    }

    /// Gracefully shut down the resident ML worker if running.
    pub async fn shutdown_ml(&self) -> Result<Value, EngineError> {
        if let Some(client) = self.existing_ml_client() {
            client.shutdown().await
        } else {
            Ok(json!({ "ok": true, "shutdown": true }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ml_bridge::{find_python, tools_dir};
    use crate::v3_monitor::{SupervisorLockStatus, TrainingState};
    use crate::v3_store::open_v3_db;
    use rusqlite::params;
    use std::fs;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn test_python_exe() -> String {
        find_python(None, &tools_dir())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "python".to_string())
    }

    #[test]
    fn resolve_effective_bans_rescues_exceptions_and_preserves_explicit_bans() {
        let workshop = WildcardFilter {
            exact_match: vec![
                "Futanari".into(),
                "white_shirt".into(),
                "yuuka_(blue_archive)".into(),
                "bad_tag".into(),
                "WHITE SHIRT".into(),
            ],
            exceptions: vec!["White Shirt".into(), r"yuuka \(blue archive\)".into()],
            ..Default::default()
        };

        // `white shirt` and `yuuka (blue archive)` are rescued from workshop.exact_match;
        // `futanari` and `bad tag` remain banned alongside explicit per-run bans.
        let bans = resolve_effective_bans(
            Some(&workshop),
            "glasses, White_Shirt, FUTANARI\nspeech_bubble",
        );
        assert_eq!(
            bans,
            vec![
                "glasses",
                "white shirt",
                "futanari",
                "speech bubble",
                "bad tag"
            ]
        );

        // When workshop has no explicit ban overlapping exceptions, rescued tags never appear.
        let workshop_only = resolve_effective_bans(Some(&workshop), "glasses");
        assert_eq!(workshop_only, vec!["glasses", "futanari", "bad tag"]);
        assert!(!workshop_only.contains(&"white shirt".to_string()));
        assert!(!workshop_only.contains(&"yuuka (blue archive)".to_string()));

        // Without workshop filter, only normalized explicit bans are returned.
        assert_eq!(
            resolve_effective_bans(None, "glasses, Blue_Skirt, glasses"),
            vec!["glasses", "blue skirt"]
        );
    }

    #[test]
    fn screen_prompt_tags_exercises_recombine_ssot_and_workshop_bans() {
        let workshop = WildcardFilter {
            exact_match: vec![
                "futanari".into(),
                "white_shirt".into(),
                "hair_ribbon".into(),
                "speech_bubble".into(),
            ],
            partial_match: vec!["censor".into()],
            exceptions: vec!["White Shirt".into(), "Hair Ribbon".into()],
            ..Default::default()
        };

        let tags: Vec<String> = [
            "masterpiece",
            "best quality",
            "@shim 46",
            "1girl",
            "solo",
            "1boy",
            "hetero",
            "yuuka_(blue_archive)",
            "covered_eyes",
            "red_eyes",
            "bikini",
            "white_dress",
            "white_shirt",
            "hair_ribbon",
            "futanari",
            "mosaic_censoring",
            "smile",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let res = screen_prompt_tags(&tags, Some(&workshop));

        // Boilerplate (`masterpiece`, `best quality`, `@shim 46`)
        assert!(res.boilerplate_tags.contains(&"masterpiece".to_string()));
        assert!(res.boilerplate_tags.contains(&"best quality".to_string()));
        assert!(res.boilerplate_tags.contains(&"@shim 46".to_string()));

        // Named character (`yuuka (blue archive)`) via `screen::is_named_tag`
        assert!(res.named_tags.contains(&"yuuka (blue archive)".to_string()));

        // Solo / companion conflict (`solo` + `1boy` + `hetero`)
        assert_eq!(
            res.companion_tags,
            vec!["1boy".to_string(), "hetero".to_string()]
        );
        assert!(!res.one_girl_alone);
        assert!(res.has_solo_conflict);

        // Multiple outfits (`bikini` + `white dress` + `white shirt`)
        assert!(res.has_multiple_outfits);
        assert!(res.outfits.len() >= 2);

        // Workshop bans (`futanari` exact + `mosaic censoring` partial), while `white shirt` is rescued by exceptions
        assert!(res.banned_tags.contains(&"futanari".to_string()));
        assert!(res.banned_tags.contains(&"mosaic censoring".to_string()));
        assert!(!res.banned_tags.contains(&"white shirt".to_string()));

        // Conflicts resolved (`covered eyes` drops `red eyes`, `hetero` drops `solo`, `KeepOneOutfit` resolves outfits)
        assert!(res.conflict_edits.iter().any(|e| e.tag == "red eyes"));
        assert!(res.conflict_edits.iter().any(|e| e.tag == "solo"));
        assert!(res
            .conflict_edits
            .iter()
            .any(|e| e.rule_id == "attire.one-outfit"));
        assert!(!res.clean_tags.contains(&"futanari".to_string()));
        assert!(!res.clean_tags.contains(&"mosaic censoring".to_string()));
        assert!(!res.clean_tags.contains(&"red eyes".to_string()));
        assert!(!res.clean_tags.contains(&"solo".to_string()));
        // Rescued non-outfit exception (`hair ribbon`) survives all the way into `clean_tags`.
        assert!(res.clean_tags.contains(&"hair ribbon".to_string()));
        assert!(res.clean_tags.contains(&"smile".to_string()));

        // Clean solo prompt check
        let clean = screen_prompt_tags(
            &[
                "1girl".into(),
                "solo".into(),
                "smile".into(),
                "outdoors".into(),
            ],
            None,
        );
        assert!(clean.one_girl_alone);
        assert!(!clean.has_solo_conflict);
        assert!(clean.conflict_edits.is_empty());
        assert_eq!(clean.clean_prompt, "1girl, solo, smile, outdoors");
    }

    #[test]
    fn simple_exclusions_normalizes_underscore_to_match_space_tags() {
        let filter = WildcardFilter {
            simple_mode: true,
            simple_exclusions: vec!["white_shirt".into()],
            ..Default::default()
        };
        let res = screen_prompt_tags(
            &["1girl".into(), "white shirt".into(), "smile".into()],
            Some(&filter),
        );
        assert!(
            res.banned_tags.contains(&"white shirt".to_string()),
            "expected 'white shirt' to be flagged in banned_tags: {:?}",
            res.banned_tags
        );
        assert!(!res.clean_tags.contains(&"white shirt".to_string()));
        assert_eq!(res.clean_tags, vec!["1girl", "smile"]);
    }

    #[tokio::test]
    async fn retrain_status_mark_folder_monitor_and_comfy_status_run_in_pure_rust() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("app_data");
        let data_dir = dir.path().join("v3_data");
        let suite = v3_store::suite_dir(&data_dir);
        let out_dir = dir.path().join("comfy_output");
        let folder = out_dir
            .join("auto screening")
            .join("v3auto")
            .join("2026-11-29");
        fs::create_dir_all(&suite).unwrap();
        fs::create_dir_all(folder.join("_Keep")).unwrap();
        fs::create_dir_all(folder.join("_Trash")).unwrap();
        fs::write(folder.join("a.png"), b"png").unwrap();
        fs::write(folder.join("_Keep").join("b.png"), b"png").unwrap();
        fs::write(folder.join("_Trash").join("c.png"), b"png").unwrap();

        fs::write(
            suite.join("active_meta.json"),
            r#"{"at":"2026-11-29 09:30","loras":["ts","keep","fail"]}"#,
        )
        .unwrap();
        fs::write(
            data_dir.join("retrain.log"),
            "epoch 1 on cuda: train 3.80 held out 3.60 (perplexity 37) best\nthe new model is in use\n",
        )
        .unwrap();

        let db_path = v3_store::v3_db_path(&data_dir);
        let con = open_v3_db(&db_path).unwrap();
        con.execute(
            "INSERT INTO job(id, kind, payload, status) VALUES ('j1', 'render', '{}', 'failed')",
            params![],
        )
        .unwrap();
        drop(con);

        // Mock ComfyUI TcpListener
        let listener = crate::bind_test_loopback_listener();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = socket.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let body = match path {
                        "/system_stats" => json!({"system": {"os": "windows"}}).to_string(),
                        "/queue" => json!({"queue_running": [], "queue_pending": [["0", "p1"], ["1", "p2"]]}).to_string(),
                        _ => "{}".to_string(),
                    };
                    let raw = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(raw.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });

        let tpl_dir = dir.path().join("tpl");
        fs::create_dir_all(&tpl_dir).unwrap();
        fs::write(tpl_dir.join("template_api.json"), "{}").unwrap();

        // Point python_override to a nonexistent interpreter to prove ZERO Python is spawned!
        let service = AiComposerService::new(ComposerConfig {
            app_data_dir: app_data,
            data_dir: Some(data_dir),
            kb_dir: Some(dir.path().join("kb")),
            tools_dir: None,
            python_override: Some(r"Z:\nonexistent\python.exe".into()),
            comfy_output_dir: Some(out_dir),
            authorized_folders: Vec::new(),
            comfyview_db_path: None,
            idle_unload_secs: None,
            default_template_dir: Some(tpl_dir),
            unload_ml_vram_before_comfy: true,
            query_gpu_in_monitor: false,
            ml_request_timeout: None,
            exe_dir_override: None,
            ..Default::default()
        });

        let st = service.retrain_status().await.unwrap();
        assert_eq!(st.active_model.at.as_deref(), Some("2026-11-29 09:30"));
        assert_eq!(st.folders.len(), 1);
        assert_eq!(st.folders[0].label, "v3auto/2026-11-29");
        assert!(!st.folders[0].done);

        let folder_str = folder.to_string_lossy().into_owned();
        let marked = service.mark_sorted_folder(&folder_str, true).await.unwrap();
        assert!(marked.done);
        assert_eq!(marked.n_keep, 1);
        assert!(service.retrain_status().await.unwrap().folders[0].done);

        let mon = service.monitor_snapshot().await.unwrap();
        assert_eq!(mon.logs.len(), 1);
        assert_eq!(mon.logs[0].state, TrainingState::Promoted);
        assert_eq!(mon.jobs.failed, 1);
        assert_eq!(mon.supervisor_lock, SupervisorLockStatus::Missing);

        let cs = service
            .comfy_status(&format!("http://{addr}"))
            .await
            .unwrap();
        assert!(cs.reachable);
        assert_eq!(cs.pending, 2);
        assert!(cs.default_template_ready);

        // ML status without spawning Python reports running: false.
        let ml = service.ml_status().await.unwrap();
        assert_eq!(ml["running"], json!(false));

        server.abort();
    }

    #[tokio::test]
    async fn retrain_rollback_unloads_vram_before_atomic_swap_and_reports_removed_orphans() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("app_data");
        let data_dir = dir.path().join("v3_data");
        let kb_dir = dir.path().join("kb");
        let suite = v3_store::suite_dir(&data_dir);
        let snap = suite.join("prev_20261129_1200");
        let events_log = dir.path().join("worker_events.log");
        fs::create_dir_all(&snap).unwrap();
        fs::create_dir_all(&kb_dir).unwrap();

        for (name, val) in [
            ("best.pt", "new_best"),
            ("corpus.json", r#"{"v":2}"#),
            ("lora_ts.pt", "new_ts"),
            ("lora_keep.pt", "new_keep"),
            ("lora_fail.pt", "new_fail"),
            ("policy.json", r#"{"exploit":{"w_ts":0.4}}"#),
            ("active_meta.json", r#"{"at":"2026-11-29 12:00"}"#),
        ] {
            fs::write(suite.join(name), val).unwrap();
        }
        fs::write(kb_dir.join("failure_ml.pt"), "new_critic").unwrap();
        fs::write(kb_dir.join("qwen_reranker.pt"), "new_reranker").unwrap();

        for (name, val) in [
            ("best.pt", "old_best"),
            ("corpus.json", r#"{"v":1}"#),
            ("lora_ts.pt", "old_ts"),
            ("lora_keep.pt", "old_keep"),
        ] {
            fs::write(snap.join(name), val).unwrap();
        }

        // Mock Python JSON-RPC worker verifying `unload_vram` fires before `best.pt` is replaced.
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
    if m == "lora_produce":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"prompts": ["1girl, solo"], "device": "cpu", "short": [[]], "count": 1, "meta": []}}}}), flush=True)
    elif m == "unload_vram":
        best_val = best_path.read_text(encoding="utf-8") if best_path.exists() else ""
        with log_path.open("a", encoding="utf-8") as fh:
            fh.write(f"unload_vram:best={{best_val}}\n")
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"unloaded": True}}}}), flush=True)
    elif m == "shutdown":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"ok": True}}}}), flush=True)
        break
"#,
            events_log.display(),
            suite.join("best.pt").display(),
        );

        let ml_client = Arc::new(MlWorkerClient::new(MlWorkerConfig {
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
        }));

        let service = AiComposerService::with_ml_client(
            ComposerConfig {
                app_data_dir: app_data,
                data_dir: Some(data_dir),
                kb_dir: Some(kb_dir.clone()),
                tools_dir: None,
                python_override: None,
                comfy_output_dir: None,
                authorized_folders: Vec::new(),
                comfyview_db_path: None,
                idle_unload_secs: None,
                default_template_dir: None,
                unload_ml_vram_before_comfy: true,
                query_gpu_in_monitor: false,
                ml_request_timeout: None,
                exe_dir_override: None,
                ..Default::default()
            },
            Arc::clone(&ml_client),
        );

        // Activate the resident mock worker via `produce` first.
        let wf = WildcardFilter {
            exact_match: vec!["futanari".into(), "white_shirt".into()],
            exceptions: vec!["white shirt".into()],
            ..Default::default()
        };
        let prod = service
            .produce(
                ProduceRequest {
                    count: 1,
                    ban: "glasses".into(),
                    workshop_filter: Some(wf),
                    ..Default::default()
                },
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(prod.prompts, vec!["1girl, solo"]);
        assert_eq!(prod.effective_bans, vec!["glasses", "futanari"]);

        // Now orchestrate rollback: must send `unload_vram` BEFORE swapping `best.pt`, then remove orphans.
        let rb = service
            .retrain_rollback("prev_20261129_1200")
            .await
            .unwrap();
        assert_eq!(rb.status, "rolled_back");
        assert_eq!(rb.restored, "prev_20261129_1200");
        assert!(suite.join(&rb.backup).is_dir());

        let log_txt = fs::read_to_string(&events_log).unwrap();
        assert!(
            log_txt.contains("unload_vram:best=new_best"),
            "unload_vram must execute before rollback swaps best.pt; got: {log_txt}"
        );
        assert_eq!(
            fs::read_to_string(suite.join("best.pt")).unwrap(),
            "old_best"
        );
        assert!(!suite.join("policy.json").exists());
        assert!(!suite.join("lora_fail.pt").exists());
        assert!(!suite.join("active_meta.json").exists());
        assert!(!kb_dir.join("failure_ml.pt").exists());
        assert!(!kb_dir.join("qwen_reranker.pt").exists());
        for expected in [
            "lora_fail.pt",
            "policy.json",
            "active_meta.json",
            "failure_ml.pt",
            "qwen_reranker.pt",
        ] {
            assert!(
                rb.removed_orphans.contains(&expected.to_string()),
                "missing {expected} in removed_orphans: {:?}",
                rb.removed_orphans
            );
        }

        let _ = service.shutdown_ml().await;
    }

    #[tokio::test]
    async fn comfy_send_unloads_active_ml_vram_before_queuing_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let tpl_path = dir.path().join("tpl.json");
        fs::write(
            &tpl_path,
            json!({
                "4": {"class_type": "CLIPTextEncode", "inputs": {"text": ""}},
                "6": {"class_type": "KSampler", "inputs": {"positive": ["4", 0], "seed": 1}},
                "7": {"class_type": "SaveImage", "inputs": {"filename_prefix": "init"}}
            })
            .to_string(),
        )
        .unwrap();

        let order_log = Arc::new(Mutex::new(Vec::<String>::new()));
        let order_c = Arc::clone(&order_log);
        let unload_flag = dir.path().join("unloaded.flag");
        let unload_flag_c = unload_flag.clone();

        let listener = crate::bind_test_loopback_listener();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let order_c = Arc::clone(&order_c);
                let unload_flag_c = unload_flag_c.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end;
                    loop {
                        let Ok(n) = socket.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }
                    let req = String::from_utf8_lossy(&buf[..header_end]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let body = match path {
                        "/system_stats" => json!({"system": {"os": "windows"}}).to_string(),
                        "/queue" => json!({"queue_running": [], "queue_pending": []}).to_string(),
                        "/prompt" => {
                            let unloaded_first = unload_flag_c.exists();
                            order_c
                                .lock()
                                .unwrap()
                                .push(format!("prompt:unloaded={unloaded_first}"));
                            json!({"prompt_id": "pid-1", "node_errors": {}}).to_string()
                        }
                        _ => "{}".to_string(),
                    };
                    let raw = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(raw.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });

        let script = format!(
            r#"
import json, pathlib, sys
flag = pathlib.Path(r"{}")
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req["id"]
    m = req["method"]
    if m == "ping":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"ok": True}}}}), flush=True)
    elif m == "unload_vram":
        flag.write_text("1", encoding="utf-8")
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"unloaded": True}}}}), flush=True)
    elif m == "shutdown":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"ok": True}}}}), flush=True)
        break
"#,
            unload_flag.display()
        );

        let ml_client = Arc::new(MlWorkerClient::new(MlWorkerConfig {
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
        }));

        let service = AiComposerService::with_ml_client(
            ComposerConfig {
                app_data_dir: dir.path().join("app"),
                unload_ml_vram_before_comfy: true,
                query_gpu_in_monitor: false,
                ..Default::default()
            },
            Arc::clone(&ml_client),
        );

        // Start the worker so `unload_vram` actually fires over JSON-RPC.
        assert_eq!(ml_client.ping().await.unwrap()["ok"], json!(true));

        let send_res = service
            .comfy_send(
                ComfySendRequest {
                    prompts: vec!["1girl, solo, smile".into()],
                    url: Some(format!("http://{addr}")),
                    template: Some(tpl_path),
                    subfolder: Some("v3auto/test".into()),
                    ..Default::default()
                },
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert_eq!(send_res.queued, 1);
        assert_eq!(
            order_log.lock().unwrap().as_slice(),
            &["prompt:unloaded=true".to_string()]
        );

        let _ = service.shutdown_ml().await;
        server.abort();
    }

    #[tokio::test]
    async fn produce_with_post_process_records_postprocessed_vocab_hash_and_keeps_base_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("v3_data");
        let suite = v3_store::suite_dir(&data_dir);
        fs::create_dir_all(&suite).unwrap();
        fs::write(
            suite.join("corpus.json"),
            r#"{"vocab":["<pad>","1girl","solo","hatsune miku","aqua hair","close-up","from above","from below","from side","from behind","straight-on","profile","dutch angle","foreshortening","perspective","symmetry","smile","classroom","film grain","depth of field","bloom","backlighting"]}"#,
        )
        .unwrap();

        let base_prompt =
            "1girl, solo, hatsune miku, aqua hair, cowboy shot, black loafers, smile, classroom";
        let script = format!(
            r#"
import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req["id"]
    m = req["method"]
    if m == "lora_produce":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{
            "prompts": ["{base_prompt}"],
            "device": "cpu",
            "short": [[]],
            "count": 1,
            "meta": [{{"arm": "explore_ts", "w_ts": 0.7, "w_keep": 0.3, "w_fail": 0.6, "novel_bonus": 1.8}}]
        }}}}), flush=True)
    elif m == "shutdown":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"ok": True}}}}), flush=True)
        break
"#
        );

        let ml_client = Arc::new(MlWorkerClient::new(MlWorkerConfig {
            python: Some(test_python_exe()),
            idle_unload: None,
            request_timeout: Duration::from_secs(15),
            custom_args: Some(vec![
                "-X".into(),
                "utf8".into(),
                "-u".into(),
                "-c".into(),
                script,
            ]),
            ..Default::default()
        }));
        let service = AiComposerService::with_ml_client(
            ComposerConfig {
                app_data_dir: dir.path().join("app"),
                data_dir: Some(data_dir.clone()),
                query_gpu_in_monitor: false,
                ..Default::default()
            },
            Arc::clone(&ml_client),
        );

        let pp = ComposerPostProcessOptions {
            post_fx_enabled: true,
            post_fx_prob: 1.0,
            post_fx_optical: true,
            post_fx_lighting: true,
            post_fx_color: false,
            camera_enabled: true,
            camera_shots: vec!["close-up".into()],
            camera_direction_prob: 1.0,
            camera_extreme_enabled: false,
        };
        let out = service
            .produce_with_post_process(
                ProduceRequest {
                    count: 1,
                    seed: Some(77),
                    ..Default::default()
                },
                Some(pp),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert_eq!(out.base_prompts, vec![base_prompt.to_string()]);
        assert_eq!(out.response.prompts.len(), 1);
        let final_prompt = &out.response.prompts[0];
        assert!(final_prompt.contains("close-up"));
        assert!(!final_prompt.contains("cowboy shot"));
        assert!(!final_prompt.contains("black loafers"));

        let vocab_set = v3_store::load_suite_vocab_set(&data_dir).unwrap();
        let expected_vh = v3_store::vocab_hash_of(
            "solo",
            &v3_store::clean_raw_prompt(final_prompt),
            &vocab_set,
        );
        let con = open_v3_db(&v3_store::v3_db_path(&data_dir)).unwrap();
        let (vh, arm): (String, String) = con
            .query_row("SELECT vocab_hash, arm FROM generated_prompt", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(vh, expected_vh);
        assert_eq!(arm, "explore_ts");

        let _ = service.shutdown_ml().await;
    }

    #[test]
    fn composer_routes_kb_and_ml_config_to_app_data_and_exe_override() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("appdata");
        let exe_dir = dir.path().join("install");
        let exe_tools = exe_dir.join("ai-composer").join("tools");
        fs::create_dir_all(exe_tools.join("v3")).unwrap();
        fs::write(exe_tools.join("v3").join("ml_worker.py"), b"# stub").unwrap();

        let svc = AiComposerService::new(ComposerConfig {
            app_data_dir: app_data.clone(),
            exe_dir_override: Some(exe_dir.clone()),
            ..Default::default()
        });

        let ml_cfg = svc.build_ml_config();
        assert_eq!(ml_cfg.app_data_dir.as_deref(), Some(app_data.as_path()));
        assert_eq!(
            ml_cfg.data_dir.as_deref(),
            Some(svc.resolved_data_dir().as_path())
        );
        assert_eq!(ml_cfg.exe_dir_override.as_deref(), Some(exe_dir.as_path()));

        if std::env::var_os("COMFYVIEW_V3_KB").is_none() {
            assert_eq!(svc.resolved_kb_dir(), svc.resolved_data_dir().join("kb"));
        }
        if std::env::var_os("COMFYVIEW_TOOLS_DIR").is_none() {
            assert_eq!(svc.resolved_tools_dir(), exe_tools);
        }
    }

    #[tokio::test]
    async fn produce_and_retrain_status_use_readonly_base_suite_and_appdata_state_without_author_critic(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("app_data");
        let data_dir = dir.path().join("v3_data");
        let base_suite = dir.path().join("base_suite_ro");
        let bundled_csv = dir.path().join("bundled_danbooru.csv");
        let captured_params = dir.path().join("captured_params.jsonl");

        fs::create_dir_all(&base_suite).unwrap();
        fs::write(base_suite.join("best.pt"), b"base").unwrap();
        fs::write(
            base_suite.join("corpus.json"),
            r#"{"vocab":["<pad>","1girl","solo","smile"],"corpus":[]}"#,
        )
        .unwrap();
        fs::write(
            base_suite.join("policy.json"),
            r#"{"exploit":{"w_ts":0.0,"w_keep":0.0,"w_fail":0.0,"w_ml_step":0.0,"novel_bonus":0.0},"explore_arms":{},"arm_stats":{}}"#,
        )
        .unwrap();
        fs::write(
            base_suite.join("active_meta.json"),
            r#"{"mode":"base","schema_version":1,"label":"Danbooru Base (Taste-Free)"}"#,
        )
        .unwrap();
        fs::write(
            &bundled_csv,
            "1girl,0,6000000,\nyuuka_(blue_archive),4,20000,\nblue_archive,3,300000,\n",
        )
        .unwrap();

        let script = format!(
            r#"
import json, pathlib, sys
cap = pathlib.Path(r"{}")
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req["id"]
    m = req["method"]
    if m == "lora_produce":
        with cap.open("a", encoding="utf-8") as fh:
            fh.write(json.dumps(req.get("params", {{}})) + "\n")
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"prompts": ["1girl, solo, smile"], "device": "cpu", "short": [[]], "count": 1, "meta": []}}}}), flush=True)
    elif m == "shutdown":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"ok": True}}}}), flush=True)
        break
"#,
            captured_params.display()
        );

        let ml_client = Arc::new(MlWorkerClient::new(MlWorkerConfig {
            python: Some(test_python_exe()),
            idle_unload: None,
            request_timeout: Duration::from_secs(15),
            custom_args: Some(vec![
                "-X".into(),
                "utf8".into(),
                "-u".into(),
                "-c".into(),
                script,
            ]),
            ..Default::default()
        }));

        let service = AiComposerService::with_ml_client(
            ComposerConfig {
                app_data_dir: app_data.clone(),
                data_dir: Some(data_dir.clone()),
                base_suite_dir: Some(base_suite.clone()),
                bundled_danbooru_csv: Some(bundled_csv.clone()),
                query_gpu_in_monitor: false,
                ..Default::default()
            },
            Arc::clone(&ml_client),
        );

        // 1. Retrain status reports Taste-Free Base Mode
        let st = service.retrain_status().await.unwrap();
        assert_eq!(st.active_model.mode.as_deref(), Some("base"));
        assert_eq!(
            st.active_model.label.as_deref(),
            Some("Danbooru Base (Taste-Free)")
        );
        assert_eq!(st.policy.exploit.w_keep, 0.0);
        assert!(st.policy.explore_arms.is_empty());

        // 2. Screening uses bundled_danbooru_csv read-only fallback
        let screened = service.screen_prompt_tags(&["yuuka \\(blue archive\\)".into()], None);
        assert!(screened
            .named_tags
            .contains(&"yuuka (blue archive)".to_string()));

        // 3. Base Mode produce routes suite_dir to base_suite, state_path to <data_dir>/lora_produce_state.json,
        //    and omits critic_path / reranker_path.
        service
            .produce(
                ProduceRequest {
                    count: 1,
                    ..Default::default()
                },
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();

        // 4. Once user suite + user critic exist under data_dir, produce switches to user suite + user critic.
        let user_suite = v3_store::suite_dir(&data_dir);
        let user_kb = data_dir.join("kb");
        fs::create_dir_all(&user_suite).unwrap();
        fs::create_dir_all(&user_kb).unwrap();
        fs::write(user_suite.join("best.pt"), b"user").unwrap();
        fs::write(user_suite.join("corpus.json"), r#"{"vocab":["1girl"]}"#).unwrap();
        fs::write(user_kb.join("failure_ml.pt"), b"user_critic").unwrap();

        service
            .produce(
                ProduceRequest {
                    count: 1,
                    ..Default::default()
                },
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();

        let _ = service.shutdown_ml().await;

        let calls: Vec<Value> = fs::read_to_string(&captured_params)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(calls.len(), 2);

        // First call: Base Mode
        assert_eq!(
            PathBuf::from(calls[0]["suite_dir"].as_str().unwrap()),
            base_suite
        );
        assert_eq!(
            PathBuf::from(calls[0]["state_path"].as_str().unwrap()),
            data_dir.join("lora_produce_state.json")
        );
        assert!(calls[0].get("critic_path").is_none());
        assert!(calls[0].get("reranker_path").is_none());

        // Second call: User Personalized Mode
        assert_eq!(
            PathBuf::from(calls[1]["suite_dir"].as_str().unwrap()),
            user_suite
        );
        assert_eq!(
            PathBuf::from(calls[1]["state_path"].as_str().unwrap()),
            data_dir.join("lora_produce_state.json")
        );
        assert_eq!(
            PathBuf::from(calls[1]["critic_path"].as_str().unwrap()),
            user_kb.join("failure_ml.pt")
        );
        assert!(calls[1].get("reranker_path").is_none());
    }

    #[tokio::test]
    async fn retrain_status_and_retrain_run_discover_authorized_folders_and_forward_curated_prompts(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("app_data");
        let data_dir = dir.path().join("v3_data");
        let train_root = dir.path().join("training_root");
        let auth_dir = dir.path().join("authorized_lib");
        let batch_dir = train_root.join("curated_batch");
        fs::create_dir_all(batch_dir.join("_Keep")).unwrap();
        fs::create_dir_all(auth_dir.join("_Keep")).unwrap();

        let keep_img = auth_dir.join("_Keep").join("fav_img.webp");
        fs::write(&keep_img, b"webp-placeholder").unwrap();
        fs::write(batch_dir.join("_Keep").join("b1.jpg"), b"jpg-placeholder").unwrap();

        // Populate `.image_manager_v3.db` with the prompt for `fav_img.webp`
        let comfy_db = app_data.join(comfy_core::db::DB_FILE_NAME);
        fs::create_dir_all(&app_data).unwrap();
        {
            let mut db = comfy_core::db::DB::open(&comfy_db).unwrap();
            let info = comfy_core::types::ImageInfo {
                path: keep_img.to_string_lossy().into_owned(),
                name: "fav_img.webp".into(),
                mtime: 100,
                size: 16,
            };
            let meta = comfy_core::types::ImageMetadata {
                prompt: Some("1girl, solo, silver_hair, blue_eyes, smile, dress".into()),
                ..Default::default()
            };
            db.insert_image(&info, &meta).unwrap();
        }

        let captured = dir.path().join("retrain_params.json");
        let script = format!(
            r#"
import json, pathlib, sys
cap = pathlib.Path(r"{}")
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req["id"]
    m = req["method"]
    if m == "lora_retrain":
        cap.write_text(json.dumps(req.get("params", {{}})), encoding="utf-8")
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"status": "promoted", "reasons": [], "metrics": {{}}}}}}), flush=True)
    elif m == "shutdown":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"ok": True}}}}), flush=True)
        break
"#,
            captured.display()
        );

        let ml_client = Arc::new(MlWorkerClient::new(MlWorkerConfig {
            python: Some(test_python_exe()),
            idle_unload: None,
            request_timeout: Duration::from_secs(15),
            custom_args: Some(vec![
                "-X".into(),
                "utf8".into(),
                "-u".into(),
                "-c".into(),
                script,
            ]),
            ..Default::default()
        }));

        let service = AiComposerService::with_ml_client(
            ComposerConfig {
                app_data_dir: app_data,
                data_dir: Some(data_dir),
                comfy_output_dir: Some(train_root),
                authorized_folders: vec![auth_dir.clone()],
                comfyview_db_path: Some(comfy_db.clone()),
                query_gpu_in_monitor: false,
                ..Default::default()
            },
            Arc::clone(&ml_client),
        );

        let st = service.retrain_status().await.unwrap();
        assert_eq!(
            st.folders.len(),
            2,
            "expected both training_root child and authorized_dir: {:?}",
            st.folders
        );

        let auth_str = auth_dir.to_string_lossy().into_owned();
        let marked = service.mark_sorted_folder(&auth_str, true).await.unwrap();
        assert!(marked.done);
        assert_eq!(marked.n_keep, 1);

        let res = service
            .retrain_run("cpu", None, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(res["status"], json!("promoted"));

        let _ = service.shutdown_ml().await;

        let params: Value = serde_json::from_str(&fs::read_to_string(&captured).unwrap()).unwrap();
        let scan_roots = params["scan_roots"].as_array().expect("scan_roots passed");
        assert_eq!(scan_roots.len(), 2);
        assert_eq!(
            PathBuf::from(params["comfy_db"].as_str().unwrap()),
            comfy_db
        );
        let extra = params["extra_prompts"]
            .as_object()
            .expect("extra_prompts passed");
        let keep_key = comfy_core::normalize_path(&keep_img.to_string_lossy()).to_lowercase();
        let tags = extra
            .get(&keep_key)
            .expect("curated prompt extracted from v3 DB");
        assert!(tags.as_array().unwrap().iter().any(|t| t == "silver hair"));
    }

    #[tokio::test]
    async fn reset_to_base_unloads_vram_strictly_before_file_deletion_reverts_to_base_and_supports_rollback(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("app_data");
        let data_dir = dir.path().join("v3_data");
        let kb_dir = dir.path().join("kb");
        let base_suite = dir.path().join("base_suite");
        let suite = v3_store::suite_dir(&data_dir);
        let events_log = dir.path().join("reset_events.log");

        fs::create_dir_all(&base_suite).unwrap();
        fs::write(base_suite.join("best.pt"), "base_best").unwrap();
        fs::write(
            base_suite.join("corpus.json"),
            r#"{"vocab":["<pad>","1girl","solo"],"corpus":[]}"#,
        )
        .unwrap();
        fs::write(
            base_suite.join("policy.json"),
            r#"{"exploit":{"w_ts":0.0,"w_keep":0.0,"w_fail":0.0,"w_ml_step":0.0,"novel_bonus":0.0},"explore_arms":{},"arm_stats":{}}"#,
        )
        .unwrap();
        fs::write(
            base_suite.join("active_meta.json"),
            r#"{"mode":"base","schema_version":1,"label":"Danbooru Base (Taste-Free)"}"#,
        )
        .unwrap();

        fs::create_dir_all(&suite).unwrap();
        fs::create_dir_all(&kb_dir).unwrap();
        for (name, val) in [
            ("best.pt", "user_best"),
            ("corpus.json", r#"{"vocab":["1girl"],"v":2}"#),
            ("lora_keep.pt", "user_keep"),
            ("lora_fail.pt", "user_fail"),
            ("policy.json", r#"{"exploit":{"w_keep":0.7,"w_fail":0.6}}"#),
            (
                "active_meta.json",
                r#"{"mode":"personalized","schema_version":1,"at":"2026-12-11 11:00","loras":["keep","fail"]}"#,
            ),
        ] {
            fs::write(suite.join(name), val).unwrap();
        }
        fs::write(kb_dir.join("failure_ml.pt"), "user_critic").unwrap();
        fs::write(kb_dir.join("qwen_reranker.pt"), "user_reranker").unwrap();
        fs::write(data_dir.join("lora_produce_state.json"), r#"{"recent":[]}"#).unwrap();

        // Mock Python JSON-RPC worker verifying `unload_vram` fires STRICTLY BEFORE best.pt or critic is deleted.
        let script = format!(
            r#"
import json, pathlib, sys
log_path = pathlib.Path(r"{}")
best_path = pathlib.Path(r"{}")
critic_path = pathlib.Path(r"{}")
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req["id"]
    m = req["method"]
    if m == "lora_produce":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"prompts": ["1girl, solo"], "device": "cpu", "short": [[]], "count": 1, "meta": []}}}}), flush=True)
    elif m == "unload_vram":
        best_val = best_path.read_text(encoding="utf-8") if best_path.exists() else "<missing>"
        critic_exists = critic_path.exists()
        with log_path.open("a", encoding="utf-8") as fh:
            fh.write(f"unload_vram:best={{best_val}}:critic={{critic_exists}}\n")
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"unloaded": True}}}}), flush=True)
    elif m == "shutdown":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"ok": True}}}}), flush=True)
        break
"#,
            events_log.display(),
            suite.join("best.pt").display(),
            kb_dir.join("failure_ml.pt").display(),
        );

        let ml_client = Arc::new(MlWorkerClient::new(MlWorkerConfig {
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
        }));

        let service = AiComposerService::with_ml_client(
            ComposerConfig {
                app_data_dir: app_data,
                data_dir: Some(data_dir.clone()),
                kb_dir: Some(kb_dir.clone()),
                base_suite_dir: Some(base_suite),
                query_gpu_in_monitor: false,
                ..Default::default()
            },
            Arc::clone(&ml_client),
        );

        // Activate resident worker first.
        let prod = service
            .produce(
                ProduceRequest {
                    count: 1,
                    ..Default::default()
                },
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(prod.count, 1);

        // Reset to Base: must unload VRAM BEFORE touching any files on disk.
        let res: ResetToBaseResult = service.reset_to_base().await.unwrap();
        assert_eq!(res.status, "reset_to_base");
        assert!(res.snapshot.starts_with("prev_before_reset_"));

        let log_txt = fs::read_to_string(&events_log).unwrap();
        assert!(
            log_txt.contains("unload_vram:best=user_best:critic=True"),
            "unload_vram must run STRICTLY BEFORE files are deleted; got: {log_txt}"
        );
        assert!(!suite.join("best.pt").exists());
        assert!(!kb_dir.join("failure_ml.pt").exists());
        assert!(!kb_dir.join("qwen_reranker.pt").exists());
        assert!(!data_dir.join("lora_produce_state.json").exists());

        // Retrain status immediately reports Base Mode with recoverable prev_before_reset_* snapshot.
        let st_base = service.retrain_status().await.unwrap();
        assert_eq!(st_base.active_model.mode.as_deref(), Some("base"));
        assert_eq!(
            st_base.active_model.label.as_deref(),
            Some("Danbooru Base (Taste-Free)")
        );
        assert!(st_base.snapshots.iter().any(|s| s.name == res.snapshot));
        assert_eq!(st_base.history[0].status, "reset_to_base");

        // Second reset in pure Base Mode is rejected cleanly.
        assert!(service.reset_to_base().await.is_err());

        // 1-click rollback restores personalized suite + critic + reranker without creating empty orphan backup dir.
        let rb = service.retrain_rollback(&res.snapshot).await.unwrap();
        assert_eq!(rb.status, "rolled_back");
        assert_eq!(rb.restored, res.snapshot);
        assert!(rb.backup.is_empty());
        assert_eq!(
            fs::read_to_string(suite.join("best.pt")).unwrap(),
            "user_best"
        );
        assert_eq!(
            fs::read_to_string(kb_dir.join("failure_ml.pt")).unwrap(),
            "user_critic"
        );
        assert_eq!(
            fs::read_to_string(kb_dir.join("qwen_reranker.pt")).unwrap(),
            "user_reranker"
        );
        let st_restored = service.retrain_status().await.unwrap();
        assert_eq!(
            st_restored.active_model.mode.as_deref(),
            Some("personalized")
        );

        let _ = service.shutdown_ml().await;
    }
}
