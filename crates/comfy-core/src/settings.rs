//! Unified application settings (`app_data_dir()/settings.json`) with atomic writes
//! and 1-time idempotent migration from legacy `.settings.json`, `.tag_classifier.json`,
//! `classifier_presets/*.json`, `default_*_exclusion.txt`, Keychain `"nas_feed"`, and
//! WebView2 `localStorage`.

use crate::paths::normalize_folder_scope;
use crate::secrets::SecretStore;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub const SETTINGS_FILE_NAME: &str = "settings.json";
pub const CURRENT_SETTINGS_VERSION: u32 = 1;

static WRITE_SEQ: AtomicU64 = AtomicU64::new(0);
static PATH_WRITE_LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();

fn acquire_path_write_lock(target_path: &Path) -> Arc<Mutex<()>> {
    let canonical = target_path
        .parent()
        .and_then(|p| p.canonicalize().ok())
        .map(|p| p.join(target_path.file_name().unwrap_or_default()))
        .unwrap_or_else(|| target_path.to_path_buf());
    let key = crate::paths::normalize_path(&canonical.to_string_lossy()).to_ascii_lowercase();
    let map_mutex = PATH_WRITE_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = map_mutex.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(map.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
}

pub use crate::nsfw::default_nsfw_tags;

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct MigratedSources {
    pub backend_legacy_v1: bool,
    pub frontend_localstorage_v1: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct FolderPosition {
    pub path: String,
    pub index: usize,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionSettings {
    pub folder_path: Option<String>,
    pub recent_folders: Vec<String>,
    pub favorite_folders: Vec<String>,
    pub folder_positions: HashMap<String, FolderPosition>,
    pub current_index: usize,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Shortcuts {
    pub next: String,
    pub prev: String,
    pub delete: String,
    pub keep: String,
    pub batch: String,
    pub peaking: String,
    pub compare: String,
    pub check: String,
    pub search: String,
    pub random: String,
}

impl Default for Shortcuts {
    fn default() -> Self {
        Self {
            next: "ArrowRight".to_string(),
            prev: "ArrowLeft".to_string(),
            delete: "Delete".to_string(),
            keep: "k".to_string(),
            batch: "b".to_string(),
            peaking: "p".to_string(),
            compare: "c".to_string(),
            check: " ".to_string(),
            search: "/".to_string(),
            random: "q".to_string(),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct ViewerSettings {
    pub shortcuts: Shortcuts,
    pub view_mode: String,
    pub batch_mode: bool,
    pub batch_sub_mode: String,
    pub compare_follow: bool,
    pub recursive: bool,
    pub sort_method: String,
    pub image_cache_size: usize,
    pub sidebar_width: u32,
    pub peaking_columns: u32,
    pub single_sidebar_width: u32,
    pub single_columns: u32,
    pub batch_sidebar_width: u32,
    pub batch_columns: u32,
    pub graph_metadata_fallback: bool,
    #[serde(default)]
    pub inspector_collapsed: bool,
}

impl Default for ViewerSettings {
    fn default() -> Self {
        Self {
            shortcuts: Shortcuts::default(),
            view_mode: "Single".to_string(),
            batch_mode: false,
            batch_sub_mode: "grid".to_string(),
            compare_follow: false,
            recursive: false,
            sort_method: "NameAsc".to_string(),
            image_cache_size: 5,
            sidebar_width: 288,
            peaking_columns: 4,
            single_sidebar_width: 288,
            single_columns: 2,
            batch_sidebar_width: 288,
            batch_columns: 2,
            graph_metadata_fallback: true,
            inspector_collapsed: false,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct MobileServerSettings {
    pub enabled: bool,
    pub port: u16,
    pub local_only: bool,
    pub authorized_folders: Vec<String>,
    pub nsfw_tags: Vec<String>,
    pub share_recent_folders: Option<bool>,
}

impl Default for MobileServerSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 4882,
            local_only: true,
            authorized_folders: Vec::new(),
            nsfw_tags: default_nsfw_tags(),
            share_recent_folders: None,
        }
    }
}

/// Non-secret NAS configuration (`token` is stored exclusively in OS Keychain).
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct NasSettings {
    pub url: String,
    pub local_root: String,
    pub remote_root: String,
    pub last_folder: String,
    pub delete_local: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct WorkshopFilter {
    pub partial_match: Vec<String>,
    pub exact_match: Vec<String>,
    pub exceptions: Vec<String>,
    pub max_words: u32,
    pub min_tags: u32,
    pub max_depth: u32,
    pub simple_mode: bool,
    pub simple_exclusions: Vec<String>,
    pub mix_mode: bool,
    pub mix_depth: u32,
    pub mix_tandem_min_branches: u32,
    pub mix_tandem_ratio: f32,
    pub preserve_order: bool,
    pub use_enhanced: bool,
    pub drop_categories: Vec<String>,
    pub identity_groups: Vec<String>,
    pub abstract_facets: Vec<String>,
    pub min_post_count: u32,
    pub result_order: String,
    pub order_seed: u64,
}

impl Default for WorkshopFilter {
    fn default() -> Self {
        Self {
            partial_match: Vec::new(),
            exact_match: Vec::new(),
            exceptions: Vec::new(),
            max_words: 5,
            min_tags: 1,
            max_depth: 5,
            simple_mode: false,
            simple_exclusions: Vec::new(),
            mix_mode: false,
            mix_depth: 2,
            mix_tandem_min_branches: 2,
            mix_tandem_ratio: 0.51,
            preserve_order: false,
            use_enhanced: false,
            drop_categories: vec![
                "character".to_string(),
                "copyright".to_string(),
                "artist".to_string(),
                "meta".to_string(),
                "quality".to_string(),
                "syntax".to_string(),
            ],
            identity_groups: vec![
                "hair".to_string(),
                "eyes".to_string(),
                "kemonomimi".to_string(),
                "body".to_string(),
                "skin".to_string(),
                "count".to_string(),
            ],
            abstract_facets: Vec::new(),
            min_post_count: 0,
            result_order: "source".to_string(),
            order_seed: 0,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkshopSettings {
    pub filter: WorkshopFilter,
    pub filter_saved_at: u64,
    pub threshold: f32,
    pub recursive: bool,
    pub similarity_search_num_tags: usize,
    pub search_auth_folders: bool,
}

impl Default for WorkshopSettings {
    fn default() -> Self {
        Self {
            filter: WorkshopFilter::default(),
            filter_saved_at: 0,
            threshold: 0.5,
            recursive: false,
            similarity_search_num_tags: 2,
            search_auth_folders: false,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Subset {
    pub id: u64,
    pub name: String,
    pub keywords: Vec<String>,
    pub exclude_keywords: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct WordGroup {
    pub id: u64,
    pub name: String,
    pub words: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Register {
    pub id: u64,
    pub name: String,
    pub keywords: Vec<String>,
    pub exclude_keywords: Vec<String>,
    pub is_fallback: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct ClassifierPreset {
    pub subsets: Vec<Subset>,
    pub word_groups: Vec<WordGroup>,
    pub registers: Vec<Register>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct ClassifierSettings {
    pub subsets: Vec<Subset>,
    pub word_groups: Vec<WordGroup>,
    pub registers: Vec<Register>,
    pub last_preset: String,
    pub tag_font_size: u32,
    pub presets: BTreeMap<String, ClassifierPreset>,
}

impl Default for ClassifierSettings {
    fn default() -> Self {
        Self {
            subsets: Vec::new(),
            word_groups: Vec::new(),
            registers: Vec::new(),
            last_preset: String::new(),
            tag_font_size: 12,
            presets: BTreeMap::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct PipelineSettings {
    pub source_folder: String,
    pub output_folder: String,
    pub recursive: bool,
    pub preset_name: String,
    pub workshop_threshold: f32,
    pub auto_run_on_scan: bool,
    pub remove_duplicates: bool,
    pub separation_mode: String,
    pub date_prefix: bool,
    pub save_raw: bool,
}

impl Default for PipelineSettings {
    fn default() -> Self {
        Self {
            source_folder: String::new(),
            output_folder: String::new(),
            recursive: false,
            preset_name: "default".to_string(),
            workshop_threshold: 0.5,
            auto_run_on_scan: false,
            remove_duplicates: true,
            separation_mode: "all".to_string(),
            date_prefix: true,
            save_raw: false,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct RecombinerSettings {
    pub source_folder: String,
    pub recursive: bool,
    pub sample_size: usize,
    pub pasted_prompts: String,
    pub vary: Vec<String>,
    pub pinned_character: String,
    pub pin_policy: String,
    pub independent_donors: bool,
    pub outfit_pieces: bool,
    pub conflicts_enabled: bool,
    pub replace_unclassified: bool,
    pub disabled_rules: Vec<String>,
    pub enabled_extra_rules: Vec<String>,
    pub keep_quality: bool,
    pub exclude_tags: String,
    pub dislike_words: String,
    pub dislike_tags: String,
    pub dislike_exceptions: String,
    pub use_workshop_filter: bool,
    pub minor_tag_cap: usize,
    pub decolour_enabled: bool,
    pub strip_patterns: bool,
    pub strip_materials: bool,
    pub recolour_enabled: bool,
    pub donor_ratio: f32,
    pub min_tag_count: u32,
    pub count: usize,
    pub seed: u64,
    pub export_dialect: String,
    pub export_mode: String,
    pub export_colours: String,
    pub export_on_unexportable: String,
}

impl Default for RecombinerSettings {
    fn default() -> Self {
        Self {
            source_folder: String::new(),
            recursive: true,
            sample_size: 200,
            pasted_prompts: String::new(),
            vary: vec!["character".to_string()],
            pinned_character: String::new(),
            pin_policy: "occluderWins".to_string(),
            independent_donors: false,
            outfit_pieces: false,
            conflicts_enabled: true,
            replace_unclassified: false,
            disabled_rules: Vec::new(),
            enabled_extra_rules: Vec::new(),
            keep_quality: false,
            exclude_tags: String::new(),
            dislike_words: [
                "inset",
                "program",
                "software",
                "text",
                "censor",
                "censored",
                "watermark",
                "speech bubble",
                "logo",
                "web address",
                "username",
                "signature",
                "artist name",
                "character name",
                "copyright name",
                "happy birthday",
                "greyscale",
                "multiple views",
                "reference sheet",
                "character sheet",
                "color guide",
                "zoom layer",
                "pubic hair",
                "condom",
                "futa",
                "futanari",
                "fat",
                "makeup",
                "lipstick",
                "eyeshadow",
                "eyeliner",
                "mascara",
                "lip gloss",
                "mandarin",
                "|",
                "<lora:",
            ]
            .join(", "),
            dislike_tags: [
                "furry",
                "furry female",
                "furry male",
                "furry with furry",
                "furry with non-furry",
                "body fur",
                "yaoi",
                "alien",
                "creature",
                "mutation",
                "tentacles",
                "tentacle girl",
                "arthropod girl",
                "amputee",
                "quadruple amputee",
                "hole in chest",
                "hole on body",
                "horse penis",
                "dark anus",
                "dark labia",
                "long labia",
                "pee",
                "peeing",
                "peeing self",
                "meme",
                "qr code",
                "pixelated",
                "cover",
                "cover page",
                "doujin cover",
                "copyright notice",
                "gameplay mechanics",
                "twitter strip game",
                "milestone celebration",
                "thank you",
                "one-hour drawing challenge",
                "dated",
                "chibi",
                "chibi only",
                "alternate art style",
                "anime coloring",
                "artist self-insert",
                "red lips",
                "pink lips",
                "black lips",
                "aqua lips",
                "blue lips",
                "purple lips",
            ]
            .join(", "),
            dislike_exceptions: ":|".to_string(),
            minor_tag_cap: 0,
            use_workshop_filter: false,
            decolour_enabled: false,
            strip_patterns: true,
            strip_materials: false,
            recolour_enabled: false,
            donor_ratio: 0.5,
            min_tag_count: 500,
            count: 40,
            seed: 0,
            export_dialect: "extended".to_string(),
            export_mode: "compact".to_string(),
            export_colours: "dictValidated".to_string(),
            export_on_unexportable: "degrade".to_string(),
        }
    }
}

pub const DEFAULT_AI_COMPOSER_CAMERA_SHOTS: &[&str] = &[
    "close-up",
    "portrait",
    "upper body",
    "cowboy shot",
    "full body",
    "wide shot",
    "very wide shot",
];

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AiComposerSettings {
    pub count: usize,
    pub pair_share: f32,
    pub explore: f32,
    pub anti_near: bool,
    pub character: String,
    pub must: String,
    pub ban: String,
    pub boost: String,
    pub python: String,
    #[serde(default)]
    pub training_output_dir: String,
    pub use_workshop_filter: bool,
    pub comfy_url: String,
    pub comfy_template: String,
    pub comfy_subfolder: String,
    pub comfy_size: String,
    #[serde(default)]
    pub custom_comfy_sizes: Vec<String>,
    pub auto_send_comfy: bool,
    pub post_fx_enabled: bool,
    pub post_fx_prob: f32,
    pub post_fx_optical: bool,
    pub post_fx_lighting: bool,
    pub post_fx_color: bool,
    pub camera_enabled: bool,
    pub camera_shots: Vec<String>,
    pub camera_direction_prob: f32,
    pub camera_extreme_enabled: bool,
}

impl Default for AiComposerSettings {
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
            python: String::new(),
            training_output_dir: String::new(),
            use_workshop_filter: false,
            comfy_url: "http://127.0.0.1:8188".to_string(),
            comfy_template: String::new(),
            comfy_subfolder: "auto screening/v3auto/{date}".to_string(),
            comfy_size: "template".to_string(),
            custom_comfy_sizes: Vec::new(),
            auto_send_comfy: false,
            post_fx_enabled: false,
            post_fx_prob: 0.60,
            post_fx_optical: true,
            post_fx_lighting: true,
            post_fx_color: false,
            camera_enabled: false,
            camera_shots: DEFAULT_AI_COMPOSER_CAMERA_SHOTS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            camera_direction_prob: 0.75,
            camera_extreme_enabled: false,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct BatchCropSettings {
    pub recent_grids: Vec<[u32; 2]>,
    pub recent_ratios: Vec<[u32; 2]>,
}

/// Complete Rust-owned application settings shared across Phase 1 Tauri and Phase 2 GPUI.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AppSettings {
    pub version: u32,
    pub migrated_sources: MigratedSources,
    pub session: SessionSettings,
    pub viewer: ViewerSettings,
    pub mobile_server: MobileServerSettings,
    pub nas: NasSettings,
    pub workshop: WorkshopSettings,
    pub classifier: ClassifierSettings,
    pub pipeline: PipelineSettings,
    pub recombiner: RecombinerSettings,
    pub ai_composer: AiComposerSettings,
    pub batch_crop: BatchCropSettings,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            version: CURRENT_SETTINGS_VERSION,
            migrated_sources: MigratedSources::default(),
            session: SessionSettings::default(),
            viewer: ViewerSettings::default(),
            mobile_server: MobileServerSettings::default(),
            nas: NasSettings::default(),
            workshop: WorkshopSettings::default(),
            classifier: ClassifierSettings::default(),
            pipeline: PipelineSettings::default(),
            recombiner: RecombinerSettings::default(),
            ai_composer: AiComposerSettings::default(),
            batch_crop: BatchCropSettings::default(),
        }
    }
}

/// Thread-safe persistent store for `app_data_dir()/settings.json` with atomic write-temp-rename.
pub struct SettingsStore {
    app_data_dir: PathBuf,
    state: Mutex<AppSettings>,
}

impl SettingsStore {
    /// Load `settings.json` (or initialize defaults), run 1-time idempotent legacy migration,
    /// and persist atomically when newly created or migrated.
    pub fn load_or_init(
        app_data_dir: &Path,
        resource_dirs: &[&Path],
        secrets: &SecretStore,
    ) -> Result<Self, String> {
        std::fs::create_dir_all(app_data_dir).map_err(|e| e.to_string())?;
        let path = app_data_dir.join(SETTINGS_FILE_NAME);
        let existed = path.exists();
        let mut settings = if existed {
            let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
            serde_json::from_slice::<AppSettings>(&bytes)
                .map_err(|e| format!("Failed to parse {}: {}", path.display(), e))?
        } else {
            AppSettings::default()
        };
        if settings.version == 0 {
            settings.version = CURRENT_SETTINGS_VERSION;
        }

        let (migrated, delete_legacy_nas) =
            migrate_legacy_settings_once_inner(&mut settings, app_data_dir, resource_dirs, secrets);

        let store = Self {
            app_data_dir: app_data_dir.to_path_buf(),
            state: Mutex::new(settings),
        };
        if !existed || migrated {
            store.save_atomic()?;
        }
        if migrated && delete_legacy_nas {
            let _ = secrets.delete_secret(crate::secrets::ENTRY_NAS_LEGACY_JSON);
        }
        Ok(store)
    }

    pub fn app_data_dir(&self) -> &Path {
        &self.app_data_dir
    }

    pub fn settings_path(&self) -> PathBuf {
        self.app_data_dir.join(SETTINGS_FILE_NAME)
    }

    pub fn get(&self) -> AppSettings {
        self.state.lock().unwrap().clone()
    }

    /// Replace settings and persist atomically.
    pub fn update(&self, mut next: AppSettings) -> Result<AppSettings, String> {
        if next.version == 0 {
            next.version = CURRENT_SETTINGS_VERSION;
        }
        let mut guard = self.state.lock().unwrap();
        self.save_atomic_locked(&next)?;
        *guard = next.clone();
        Ok(next)
    }

    /// Atomically mutate in-memory settings under the store mutex without blocking on disk I/O.
    /// Pair with [`SettingsStore::save_atomic`] on a background thread for debounced persistence.
    pub fn mutate_in_memory<F>(&self, f: F) -> AppSettings
    where
        F: FnOnce(&mut AppSettings),
    {
        let mut guard = self.state.lock().unwrap();
        f(&mut guard);
        if guard.version == 0 {
            guard.version = CURRENT_SETTINGS_VERSION;
        }
        guard.clone()
    }

    /// Atomically read-modify-write settings under the store mutex and persist to disk.
    pub fn update_with<F>(&self, f: F) -> Result<AppSettings, String>
    where
        F: FnOnce(&mut AppSettings),
    {
        let mut guard = self.state.lock().unwrap();
        let mut next = guard.clone();
        f(&mut next);
        if next.version == 0 {
            next.version = CURRENT_SETTINGS_VERSION;
        }
        self.save_atomic_locked(&next)?;
        *guard = next.clone();
        Ok(next)
    }

    /// Deep-merge a JSON patch into current settings (stripping forbidden legacy/secret keys)
    /// and persist atomically.
    pub fn patch(&self, mut patch_val: Value) -> Result<AppSettings, String> {
        sanitize_settings_value(&mut patch_val);
        let mut guard = self.state.lock().unwrap();
        let mut current_val = serde_json::to_value(&*guard).map_err(|e| e.to_string())?;
        deep_merge_json(&mut current_val, patch_val);
        sanitize_settings_value(&mut current_val);
        let mut next: AppSettings =
            serde_json::from_value(current_val).map_err(|e| e.to_string())?;
        if next.version == 0 {
            next.version = CURRENT_SETTINGS_VERSION;
        }
        self.save_atomic_locked(&next)?;
        *guard = next.clone();
        Ok(next)
    }

    /// Update only non-secret NAS connection/mapping fields (`url`, `local_root`, `remote_root`)
    /// without touching `token` (stored in OS Keychain).
    pub fn update_nas_mapping(
        &self,
        url: String,
        local_root: String,
        remote_root: String,
    ) -> Result<AppSettings, String> {
        let mut guard = self.state.lock().unwrap();
        let mut next = guard.clone();
        next.nas.url = url;
        next.nas.local_root = local_root;
        next.nas.remote_root = remote_root;
        self.save_atomic_locked(&next)?;
        *guard = next.clone();
        Ok(next)
    }

    /// Persist the current in-memory settings atomically via `settings.json.tmp.<pid>.<seq>` +
    /// `sync_all()` + `std::fs::rename`.
    pub fn save_atomic(&self) -> Result<(), String> {
        let guard = self.state.lock().unwrap();
        self.save_atomic_locked(&guard)
    }

    fn save_atomic_locked(&self, settings: &AppSettings) -> Result<(), String> {
        std::fs::create_dir_all(&self.app_data_dir).map_err(|e| e.to_string())?;
        let target_path = self.settings_path();
        let path_lock = acquire_path_write_lock(&target_path);
        let _path_guard = path_lock.lock().unwrap_or_else(|e| e.into_inner());
        let seq = WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!("{}.tmp.{}.{}", SETTINGS_FILE_NAME, std::process::id(), seq);
        let tmp_path = self.app_data_dir.join(tmp_name);

        let data = serde_json::to_vec_pretty(settings).map_err(|e| e.to_string())?;
        let write_result = (|| -> Result<(), String> {
            let mut file = std::fs::File::create(&tmp_path).map_err(|e| e.to_string())?;
            file.write_all(&data).map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            drop(file);
            for attempt in 0..20u32 {
                match std::fs::rename(&tmp_path, &target_path) {
                    Ok(()) => return Ok(()),
                    Err(e)
                        if attempt < 19
                            && (e.kind() == std::io::ErrorKind::PermissionDenied
                                || matches!(e.raw_os_error(), Some(5 | 32))) =>
                    {
                        let backoff_ms = ((attempt as u64 + 1) * 5).min(50);
                        std::thread::sleep(std::time::Duration::from_millis(backoff_ms));
                    }
                    Err(e) => return Err(e.to_string()),
                }
            }
            Ok(())
        })();
        if write_result.is_err() {
            let _ = std::fs::remove_file(&tmp_path);
        }
        write_result
    }

    /// 1-time idempotent migration of frontend `localStorage` state into `settings.json`.
    ///
    /// Accepts either the raw `localStorage` map (`"comfy-image-browser-storage"`, `"cv_nas_folder"`,
    /// `"cv_nas_delete_local"`, `".settings.json:*"`, `"browser_preset:*"`, `"recent_crop_*"`)
    /// or pre-parsed JSON objects. Strips dead `twitterSettings` / `shortcuts.twitter`, honors
    /// `workshopFilterSavedAt` timestamp precedence, and marks `migratedSources.frontendLocalstorageV1`.
    pub fn migrate_frontend_state(&self, payload: Value) -> Result<AppSettings, String> {
        let mut guard = self.state.lock().unwrap();
        if guard.migrated_sources.frontend_localstorage_v1 {
            return Ok(guard.clone());
        }

        let mut next = guard.clone();
        let Some(root_obj) = payload.as_object() else {
            next.migrated_sources.frontend_localstorage_v1 = true;
            self.save_atomic_locked(&next)?;
            *guard = next.clone();
            return Ok(next);
        };

        // 1. Extract main Zustand `comfy-image-browser-storage` state (may be JSON string or object,
        // optionally wrapped in `{ state: {...}, version: N }`).
        let zustand_val = root_obj
            .get("comfy-image-browser-storage")
            .or_else(|| root_obj.get("comfyStorage"))
            .and_then(parse_json_or_object)
            .map(|mut v| {
                if let Some(inner) = v.get("state").cloned() {
                    if inner.is_object() {
                        v = inner;
                    }
                }
                sanitize_settings_value(&mut v);
                v
            });

        if let Some(state_val) = zustand_val.as_ref().and_then(|v| v.as_object()) {
            // Session
            if let Some(fp) = state_val.get("folderPath") {
                if let Ok(parsed) = serde_json::from_value::<Option<String>>(fp.clone()) {
                    if parsed.is_some() {
                        next.session.folder_path = parsed;
                    }
                }
            }
            if let Some(rf) = state_val.get("recentFolders") {
                if let Ok(parsed) = serde_json::from_value::<Vec<String>>(rf.clone()) {
                    if !parsed.is_empty() {
                        next.session.recent_folders = parsed;
                    }
                }
            }
            if let Some(ff) = state_val.get("favoriteFolders") {
                if let Ok(parsed) = serde_json::from_value::<Vec<String>>(ff.clone()) {
                    if !parsed.is_empty() {
                        next.session.favorite_folders = parsed;
                    }
                }
            }
            if let Some(pos) = state_val.get("folderPositions") {
                if let Ok(parsed) =
                    serde_json::from_value::<HashMap<String, FolderPosition>>(pos.clone())
                {
                    if !parsed.is_empty() {
                        next.session.folder_positions = parsed;
                    }
                }
            }
            if let Some(idx) = state_val.get("currentIndex").and_then(|v| v.as_u64()) {
                next.session.current_index = idx as usize;
            }

            // Viewer
            if let Some(sc) = state_val.get("shortcuts") {
                let mut sc_val = sc.clone();
                if let Some(obj) = sc_val.as_object_mut() {
                    obj.remove("twitter");
                }
                if let Ok(parsed) = serde_json::from_value::<Shortcuts>(sc_val) {
                    next.viewer.shortcuts = parsed;
                }
            }
            if let Some(v) = state_val.get("viewMode").and_then(|v| v.as_str()) {
                next.viewer.view_mode = v.to_string();
            }
            if let Some(v) = state_val.get("batchMode").and_then(|v| v.as_bool()) {
                next.viewer.batch_mode = v;
            }
            if let Some(v) = state_val.get("batchSubMode").and_then(|v| v.as_str()) {
                next.viewer.batch_sub_mode = v.to_string();
            }
            if let Some(v) = state_val.get("compareFollow").and_then(|v| v.as_bool()) {
                next.viewer.compare_follow = v;
            }
            if let Some(v) = state_val.get("recursive").and_then(|v| v.as_bool()) {
                next.viewer.recursive = v;
            }
            if let Some(v) = state_val.get("sortMethod").and_then(|v| v.as_str()) {
                next.viewer.sort_method = v.to_string();
            }
            if let Some(v) = state_val.get("imageCacheSize").and_then(|v| v.as_u64()) {
                next.viewer.image_cache_size = v as usize;
            }
            if let Some(v) = state_val.get("sidebarWidth").and_then(|v| v.as_u64()) {
                next.viewer.sidebar_width = v as u32;
            }
            if let Some(v) = state_val.get("peakingColumns").and_then(|v| v.as_u64()) {
                next.viewer.peaking_columns = v as u32;
            }
            if let Some(v) = state_val.get("singleSidebarWidth").and_then(|v| v.as_u64()) {
                next.viewer.single_sidebar_width = v as u32;
            }
            if let Some(v) = state_val.get("singleColumns").and_then(|v| v.as_u64()) {
                next.viewer.single_columns = v as u32;
            }
            if let Some(v) = state_val.get("batchSidebarWidth").and_then(|v| v.as_u64()) {
                next.viewer.batch_sidebar_width = v as u32;
            }
            if let Some(v) = state_val.get("batchColumns").and_then(|v| v.as_u64()) {
                next.viewer.batch_columns = v as u32;
            }
            if let Some(v) = state_val
                .get("graphMetadataFallback")
                .and_then(|v| v.as_bool())
            {
                next.viewer.graph_metadata_fallback = v;
            }

            // Mobile server
            if let Some(ms) = state_val.get("mobileServerSettings") {
                if let Ok(parsed) = serde_json::from_value::<MobileServerSettings>(ms.clone()) {
                    next.mobile_server = parsed;
                }
            }

            // Workshop (timestamp precedence!)
            let incoming_saved_at = state_val
                .get("workshopFilterSavedAt")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            if let Some(wf) = state_val.get("workshopFilter") {
                if let Ok(parsed_filter) = serde_json::from_value::<WorkshopFilter>(wf.clone()) {
                    let should_apply = if next.workshop.filter_saved_at == 0 {
                        incoming_saved_at > 0 || !is_filter_lists_empty(&parsed_filter)
                    } else {
                        incoming_saved_at > next.workshop.filter_saved_at
                    };
                    if should_apply {
                        next.workshop.filter = parsed_filter;
                        next.workshop.filter_saved_at = incoming_saved_at;
                    }
                }
            }
            if let Some(v) = state_val
                .get("similaritySearchNumTags")
                .and_then(|v| v.as_u64())
            {
                next.workshop.similarity_search_num_tags = v as usize;
            }
            if let Some(v) = state_val.get("searchAuthFolders").and_then(|v| v.as_bool()) {
                next.workshop.search_auth_folders = v;
            }
        }

        // 2. NAS dialog preferences (`cv_nas_folder`, `cv_nas_delete_local`)
        if let Some(folder) = root_obj.get("cv_nas_folder").and_then(|v| v.as_str()) {
            if !folder.is_empty() {
                next.nas.last_folder = folder.to_string();
            }
        }
        if let Some(del_val) = root_obj.get("cv_nas_delete_local") {
            if let Some(s) = del_val.as_str() {
                next.nas.delete_local = s == "1" || s.eq_ignore_ascii_case("true");
            } else if let Some(b) = del_val.as_bool() {
                next.nas.delete_local = b;
            }
        }

        // 3. Stranded legacy `.settings.json:*` and `browser_preset:*` keys
        if next.classifier.subsets.is_empty() {
            if let Some(v) = root_obj
                .get(".settings.json:subsets")
                .and_then(parse_json_or_object)
            {
                if let Ok(subsets) = serde_json::from_value::<Vec<Subset>>(v) {
                    next.classifier.subsets = subsets;
                }
            }
        }
        if next.classifier.word_groups.is_empty() {
            if let Some(v) = root_obj
                .get(".settings.json:wordGroups")
                .and_then(parse_json_or_object)
            {
                if let Ok(groups) = serde_json::from_value::<Vec<WordGroup>>(v) {
                    next.classifier.word_groups = groups;
                }
            }
        }
        if next.classifier.registers.is_empty() {
            if let Some(v) = root_obj
                .get(".settings.json:registers")
                .and_then(parse_json_or_object)
            {
                if let Ok(regs) = serde_json::from_value::<Vec<Register>>(v) {
                    next.classifier.registers = regs;
                }
            }
        }
        if next.classifier.last_preset.is_empty() {
            if let Some(v) = root_obj
                .get(".settings.json:last_preset")
                .and_then(parse_json_or_object)
            {
                if let Ok(lp) = serde_json::from_value::<String>(v) {
                    next.classifier.last_preset = lp;
                }
            }
        }

        for (k, v) in root_obj {
            if let Some(preset_name) = k.strip_prefix("browser_preset:") {
                if !preset_name.is_empty() && !next.classifier.presets.contains_key(preset_name) {
                    if let Some(parsed_val) = parse_json_or_object(v) {
                        if let Ok(preset) = serde_json::from_value::<ClassifierPreset>(parsed_val) {
                            next.classifier
                                .presets
                                .insert(preset_name.to_string(), preset);
                        }
                    }
                }
            }
        }

        // 4. Stranded crop recents
        if next.batch_crop.recent_grids.is_empty() {
            if let Some(v) = root_obj
                .get("recent_crop_grids")
                .and_then(parse_json_or_object)
            {
                if let Ok(grids) = serde_json::from_value::<Vec<[u32; 2]>>(v) {
                    next.batch_crop.recent_grids = grids;
                }
            }
        }
        if next.batch_crop.recent_ratios.is_empty() {
            if let Some(v) = root_obj
                .get("recent_crop_ratios")
                .and_then(parse_json_or_object)
            {
                if let Ok(ratios) = serde_json::from_value::<Vec<[u32; 2]>>(v) {
                    next.batch_crop.recent_ratios = ratios;
                }
            }
        }

        next.migrated_sources.frontend_localstorage_v1 = true;
        self.save_atomic_locked(&next)?;
        *guard = next.clone();
        Ok(next)
    }
}

fn is_filter_lists_empty(f: &WorkshopFilter) -> bool {
    f.exact_match.is_empty()
        && f.partial_match.is_empty()
        && f.exceptions.is_empty()
        && f.simple_exclusions.is_empty()
}

fn parse_json_or_object(v: &Value) -> Option<Value> {
    match v {
        Value::String(s) => serde_json::from_str::<Value>(s).ok(),
        other if !other.is_null() => Some(other.clone()),
        _ => None,
    }
}

fn sanitize_settings_value(val: &mut Value) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    obj.remove("twitterSettings");
    if let Some(shortcuts) = obj.get_mut("shortcuts").and_then(|v| v.as_object_mut()) {
        shortcuts.remove("twitter");
    }
    if let Some(viewer) = obj.get_mut("viewer").and_then(|v| v.as_object_mut()) {
        if let Some(shortcuts) = viewer.get_mut("shortcuts").and_then(|v| v.as_object_mut()) {
            shortcuts.remove("twitter");
        }
    }
    if let Some(nas) = obj.get_mut("nas").and_then(|v| v.as_object_mut()) {
        nas.remove("token");
    }
}

fn deep_merge_json(dst: &mut Value, src: Value) {
    match (dst, src) {
        (Value::Object(dst_map), Value::Object(src_map)) => {
            for (k, v) in src_map {
                match dst_map.get_mut(&k) {
                    Some(existing) if existing.is_object() && v.is_object() => {
                        deep_merge_json(existing, v);
                    }
                    _ => {
                        dst_map.insert(k, v);
                    }
                }
            }
        }
        (dst_slot, src_val) => *dst_slot = src_val,
    }
}

fn split_comma_or_newline(content: &str) -> Vec<String> {
    content
        .trim_start_matches('\u{FEFF}')
        .split([',', '\n', '\r'])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn read_exclusion_txt(
    name: &str,
    app_data_dir: &Path,
    resource_dirs: &[&Path],
) -> Option<Vec<String>> {
    let mut candidates = Vec::with_capacity(1 + resource_dirs.len() * 2);
    candidates.push(app_data_dir.join(name));
    for dir in resource_dirs {
        candidates.push(dir.join(name));
        candidates.push(dir.join("reference").join(name));
    }
    for candidate in candidates {
        if candidate.is_file() {
            if let Ok(text) = std::fs::read_to_string(&candidate) {
                return Some(split_comma_or_newline(&text));
            }
        }
    }
    None
}

/// 1-time idempotent migration from backend legacy files and Keychain `"nas_feed"` JSON.
/// Returns `true` when migration actually ran (`backend_legacy_v1` transitioned `false -> true`).
pub fn migrate_legacy_settings_once(
    settings: &mut AppSettings,
    app_data_dir: &Path,
    resource_dirs: &[&Path],
    secrets: &SecretStore,
) -> bool {
    migrate_legacy_settings_once_inner(settings, app_data_dir, resource_dirs, secrets).0
}

fn migrate_legacy_settings_once_inner(
    settings: &mut AppSettings,
    app_data_dir: &Path,
    resource_dirs: &[&Path],
    secrets: &SecretStore,
) -> (bool, bool) {
    if settings.migrated_sources.backend_legacy_v1 {
        return (false, false);
    }

    // 1. `.settings.json` (tauri-plugin-store LazyStore file with all 15 keys)
    let legacy_settings_path = app_data_dir.join(".settings.json");
    if legacy_settings_path.is_file() {
        if let Ok(raw) = std::fs::read_to_string(&legacy_settings_path) {
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) {
                let saved_at = map
                    .get("workshop_filter_saved_at")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                if let Some(wf) = map.get("workshop_filter") {
                    if let Ok(parsed) = serde_json::from_value::<WorkshopFilter>(wf.clone()) {
                        if saved_at >= settings.workshop.filter_saved_at
                            || settings.workshop.filter_saved_at == 0
                        {
                            settings.workshop.filter = parsed;
                            settings.workshop.filter_saved_at = saved_at;
                        }
                    }
                } else if saved_at > settings.workshop.filter_saved_at {
                    settings.workshop.filter_saved_at = saved_at;
                }

                if let Some(v) = map.get("workshop_threshold").and_then(|v| v.as_f64()) {
                    settings.workshop.threshold = v as f32;
                }
                if let Some(v) = map.get("workshop_recursive").and_then(|v| v.as_bool()) {
                    settings.workshop.recursive = v;
                }
                if let Some(v) = map.get("subsets") {
                    if let Ok(parsed) = serde_json::from_value::<Vec<Subset>>(v.clone()) {
                        settings.classifier.subsets = parsed;
                    }
                }
                if let Some(v) = map.get("wordGroups") {
                    if let Ok(parsed) = serde_json::from_value::<Vec<WordGroup>>(v.clone()) {
                        settings.classifier.word_groups = parsed;
                    }
                }
                if let Some(v) = map.get("registers") {
                    if let Ok(parsed) = serde_json::from_value::<Vec<Register>>(v.clone()) {
                        settings.classifier.registers = parsed;
                    }
                }
                if let Some(v) = map.get("last_preset").and_then(|v| v.as_str()) {
                    settings.classifier.last_preset = v.to_string();
                }
                if let Some(v) = map.get("tag_font_size").and_then(|v| v.as_u64()) {
                    settings.classifier.tag_font_size = v as u32;
                }
                if let Some(v) = map.get("pipeline_settings") {
                    if let Ok(parsed) = serde_json::from_value::<PipelineSettings>(v.clone()) {
                        settings.pipeline = parsed;
                    }
                }
                if let Some(v) = map.get("recombiner_settings") {
                    if let Ok(parsed) = serde_json::from_value::<RecombinerSettings>(v.clone()) {
                        settings.recombiner = parsed;
                    }
                }
                if let Some(v) = map.get("v3_producer") {
                    if let Ok(parsed) = serde_json::from_value::<AiComposerSettings>(v.clone()) {
                        settings.ai_composer = parsed;
                    }
                }
                if let Some(v) = map.get("recent_crop_grids") {
                    if let Ok(parsed) = serde_json::from_value::<Vec<[u32; 2]>>(v.clone()) {
                        settings.batch_crop.recent_grids = parsed;
                    }
                }
                if let Some(v) = map.get("recent_crop_ratios") {
                    if let Ok(parsed) = serde_json::from_value::<Vec<[u32; 2]>>(v.clone()) {
                        settings.batch_crop.recent_ratios = parsed;
                    }
                }
            }
        }
    }

    // 2. Legacy `.tag_classifier.json` (fallback when `.settings.json` had none)
    let legacy_classifier_path = app_data_dir.join(".tag_classifier.json");
    if legacy_classifier_path.is_file() {
        if let Ok(raw) = std::fs::read_to_string(&legacy_classifier_path) {
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) {
                if settings.classifier.subsets.is_empty() {
                    if let Some(v) = map.get("subsets") {
                        if let Ok(parsed) = serde_json::from_value::<Vec<Subset>>(v.clone()) {
                            settings.classifier.subsets = parsed;
                        }
                    }
                }
                if settings.classifier.word_groups.is_empty() {
                    if let Some(v) = map.get("wordGroups") {
                        if let Ok(parsed) = serde_json::from_value::<Vec<WordGroup>>(v.clone()) {
                            settings.classifier.word_groups = parsed;
                        }
                    }
                }
                if settings.classifier.last_preset.is_empty() {
                    if let Some(v) = map.get("last_preset").and_then(|v| v.as_str()) {
                        settings.classifier.last_preset = v.to_string();
                    }
                }
            }
        }
    }

    // 3. `classifier_presets/*.json`
    let presets_dir = app_data_dir.join("classifier_presets");
    if presets_dir.is_dir() {
        if let Ok(entries) = std::fs::read_dir(&presets_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("json") {
                    if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                        if let Ok(raw) = std::fs::read_to_string(&p) {
                            if let Ok(preset) = serde_json::from_str::<ClassifierPreset>(&raw) {
                                settings.classifier.presets.insert(stem.to_string(), preset);
                            }
                        }
                    }
                }
            }
        }
    }

    // 4. Default `.txt` exclusion lists (seed empty lists)
    if settings.workshop.filter.exact_match.is_empty() {
        if let Some(list) =
            read_exclusion_txt("default_exact_exclusion.txt", app_data_dir, resource_dirs)
        {
            settings.workshop.filter.exact_match = list;
        }
    }
    if settings.workshop.filter.partial_match.is_empty() {
        if let Some(list) =
            read_exclusion_txt("default_partial_exclusion.txt", app_data_dir, resource_dirs)
        {
            settings.workshop.filter.partial_match = list;
        }
    }
    if settings.workshop.filter.exceptions.is_empty() {
        if let Some(list) = read_exclusion_txt(
            "default_exception_exclusion.txt",
            app_data_dir,
            resource_dirs,
        ) {
            settings.workshop.filter.exceptions = list;
        }
    }

    // 5. Legacy OS Keychain `"nas_feed"` JSON -> non-secret `settings.nas` + `nas_feed_token`
    let mut delete_legacy_nas = false;
    if let Ok(Some(legacy_nas)) = secrets.read_legacy_nas_config() {
        if settings.nas.url.is_empty() && !legacy_nas.url.is_empty() {
            settings.nas.url = legacy_nas.url.trim().trim_end_matches('/').to_string();
        }
        if settings.nas.local_root.is_empty() && !legacy_nas.local_root.is_empty() {
            settings.nas.local_root = normalize_folder_scope(legacy_nas.local_root.trim());
        }
        if settings.nas.remote_root.is_empty() && !legacy_nas.remote_root.is_empty() {
            settings.nas.remote_root = normalize_folder_scope(legacy_nas.remote_root.trim());
        }
        if legacy_nas.token.is_empty() {
            delete_legacy_nas = true;
        } else {
            match secrets.get_secret(crate::secrets::ENTRY_NAS_TOKEN) {
                Ok(Some(_)) => {
                    delete_legacy_nas = true;
                }
                Ok(None) => {
                    if secrets.set_nas_token(&legacy_nas.token).is_ok() {
                        delete_legacy_nas = true;
                    }
                }
                Err(_) => {}
            }
        }
    }

    settings.migrated_sources.backend_legacy_v1 = true;
    (true, delete_legacy_nas)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::{
        KeyringBackend, MemoryKeyringBackend, ENTRY_NAS_LEGACY_JSON, KEYRING_SERVICE,
    };
    use std::sync::Arc;
    use tempfile::tempdir;

    #[test]
    fn atomic_save_leaves_no_tmp_files_and_persists_round_trip() {
        let dir = tempdir().unwrap();
        let secrets = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
        let store = SettingsStore::load_or_init(dir.path(), &[], &secrets).unwrap();

        let mut next = store.get();
        next.viewer.peaking_columns = 6;
        next.nas.url = "http://nas:4882".to_string();
        next.nas.local_root = "C:/".to_string();
        store.update(next).unwrap();

        let leftover_tmp = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains(".tmp."));
        assert!(!leftover_tmp, "atomic save must not leave .tmp files");

        let reloaded = SettingsStore::load_or_init(dir.path(), &[], &secrets).unwrap();
        assert_eq!(reloaded.get().viewer.peaking_columns, 6);
        assert_eq!(reloaded.get().nas.url, "http://nas:4882");
        assert_eq!(reloaded.get().nas.local_root, "C:/");
    }

    #[test]
    fn legacy_migration_imports_all_sources_and_is_idempotent() {
        let app_dir = tempdir().unwrap();
        let res_dir = tempdir().unwrap();

        // Seed all 15 `.settings.json` keys (with empty exact_match to test .txt fallback too)
        std::fs::write(
            app_dir.path().join(".settings.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "workshop_filter": {
                    "partial_match": ["bad_partial"],
                    "exact_match": [],
                    "exceptions": [],
                    "max_words": 7,
                    "min_tags": 2,
                    "max_depth": 4,
                    "simple_mode": true,
                    "simple_exclusions": ["simple_x"],
                    "mix_mode": false,
                    "mix_depth": 3,
                    "mix_tandem_min_branches": 2,
                    "mix_tandem_ratio": 0.6,
                    "preserve_order": true,
                    "use_enhanced": true,
                    "drop_categories": ["character"],
                    "identity_groups": ["hair"],
                    "abstract_facets": ["pose"],
                    "min_post_count": 50,
                    "result_order": "similarity",
                    "order_seed": 42
                },
                "workshop_filter_saved_at": 1000,
                "workshop_threshold": 0.75,
                "workshop_recursive": true,
                "subsets": [{"id": 1, "name": "clothes", "keywords": ["dress"], "excludeKeywords": []}],
                "wordGroups": [{"id": 2, "name": "colors", "words": ["red", "blue"]}],
                "registers": [{"id": 3, "name": "daily", "keywords": [], "excludeKeywords": [], "isFallback": true}],
                "last_preset": "anime",
                "tag_font_size": 15,
                "classifier_localstorage_rescued": true,
                "pipeline_settings": {"sourceFolder": "D:/in", "outputFolder": "D:/out", "recursive": true, "presetName": "anime", "workshopThreshold": 0.7, "autoRunOnScan": true, "removeDuplicates": false, "separationMode": "split", "datePrefix": false, "saveRaw": true},
                "recombiner_settings": {"sourceFolder": "D:/rec", "count": 88, "seed": 9},
                "v3_producer": {"count": 120, "python": "C:/venv/python.exe", "autoSendComfy": true},
                "recent_crop_grids": [[2, 2], [3, 1]],
                "recent_crop_ratios": [[16, 9]]
            }))
            .unwrap(),
        )
        .unwrap();

        // `.tag_classifier.json` should NOT override `.settings.json` subsets
        std::fs::write(
            app_dir.path().join(".tag_classifier.json"),
            r#"{"subsets":[{"id":99,"name":"old","keywords":[],"excludeKeywords":[]}],"last_preset":"old_p"}"#,
        )
        .unwrap();

        // Preset file
        std::fs::create_dir_all(app_dir.path().join("classifier_presets")).unwrap();
        std::fs::write(
            app_dir.path().join("classifier_presets/anime.json"),
            r#"{"subsets":[{"id":10,"name":"bg","keywords":["sky"],"excludeKeywords":[]}],"wordGroups":[],"registers":[]}"#,
        )
        .unwrap();

        // Exclusion txt files in resource dir
        std::fs::write(
            res_dir.path().join("default_exact_exclusion.txt"),
            "1girl\nsolo\n",
        )
        .unwrap();
        std::fs::write(
            res_dir.path().join("default_partial_exclusion.txt"),
            "artist,\nwatermark\n",
        )
        .unwrap();
        std::fs::write(
            res_dir.path().join("default_exception_exclusion.txt"),
            "<3\n",
        )
        .unwrap();

        // Legacy Keychain nas_feed JSON
        let backend = Arc::new(MemoryKeyringBackend::new());
        backend
            .set(
                KEYRING_SERVICE,
                ENTRY_NAS_LEGACY_JSON,
                r#"{"url":"http://192.168.1.10:4882/","token":"secret-tok","localRoot":"Z:\\img\\","remoteRoot":"/img/"}"#,
            )
            .unwrap();
        let secrets = SecretStore::with_backend(backend);

        let store =
            SettingsStore::load_or_init(app_dir.path(), &[res_dir.path()], &secrets).unwrap();
        let s = store.get();
        assert!(s.migrated_sources.backend_legacy_v1);
        assert_eq!(s.workshop.threshold, 0.75);
        assert!(s.workshop.recursive);
        assert_eq!(s.workshop.filter.max_words, 7);
        assert!(s.workshop.filter.preserve_order);
        assert_eq!(s.workshop.filter.exact_match, vec!["1girl", "solo"]);
        assert_eq!(s.workshop.filter.partial_match, vec!["bad_partial"]);
        assert_eq!(s.workshop.filter.exceptions, vec!["<3"]);
        assert_eq!(s.classifier.subsets[0].name, "clothes");
        assert_eq!(s.classifier.word_groups[0].name, "colors");
        assert_eq!(s.classifier.registers[0].name, "daily");
        assert_eq!(s.classifier.last_preset, "anime");
        assert_eq!(s.classifier.tag_font_size, 15);
        assert!(s.classifier.presets.contains_key("anime"));
        assert_eq!(s.pipeline.output_folder, "D:/out");
        assert_eq!(s.recombiner.count, 88);
        assert_eq!(s.ai_composer.count, 120);
        assert_eq!(s.batch_crop.recent_grids, vec![[2, 2], [3, 1]]);
        assert_eq!(s.batch_crop.recent_ratios, vec![[16, 9]]);
        assert_eq!(s.nas.url, "http://192.168.1.10:4882");
        assert_eq!(s.nas.local_root, "Z:/img");
        assert_eq!(s.nas.remote_root, "/img");
        assert_eq!(
            secrets.get_nas_token().unwrap().as_deref(),
            Some("secret-tok")
        );

        // Verify token is NEVER written into settings.json
        let raw_settings = std::fs::read_to_string(store.settings_path()).unwrap();
        assert!(!raw_settings.contains("secret-tok"));

        // Modify a value and re-run load_or_init: migration must NOT overwrite user changes
        let mut modified = store.get();
        modified.workshop.threshold = 0.9;
        store.update(modified).unwrap();
        let store2 =
            SettingsStore::load_or_init(app_dir.path(), &[res_dir.path()], &secrets).unwrap();
        assert_eq!(store2.get().workshop.threshold, 0.9);
    }

    #[test]
    fn frontend_migration_strips_twitter_honors_timestamp_and_is_idempotent() {
        let dir = tempdir().unwrap();
        let secrets = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
        let store = SettingsStore::load_or_init(dir.path(), &[], &secrets).unwrap();

        // Seed existing filter saved at ts=2000
        let mut initial = store.get();
        initial.workshop.filter.exact_match = vec!["newer_tag".to_string()];
        initial.workshop.filter_saved_at = 2000;
        store.update(initial).unwrap();

        let payload = serde_json::json!({
            "comfy-image-browser-storage": {
                "version": 9,
                "state": {
                    "folderPath": "D:/art",
                    "recentFolders": ["D:/art"],
                    "favoriteFolders": ["D:/fav"],
                    "folderPositions": { "d:/art": { "path": "D:/art/1.png", "index": 3 } },
                    "currentIndex": 3,
                    "viewMode": "Peaking",
                    "peakingColumns": 5,
                    "twitterSettings": { "apiKey": "dead" },
                    "shortcuts": { "next": "d", "twitter": "t" },
                    "mobileServerSettings": { "enabled": true, "port": 5000, "localOnly": false, "authorizedFolders": ["D:/art"], "nsfwTags": ["nsfw"] },
                    "workshopFilter": { "exact_match": ["older_tag"] },
                    "workshopFilterSavedAt": 1000,
                    "similaritySearchNumTags": 4,
                    "searchAuthFolders": true
                }
            },
            "cv_nas_folder": "/photos/keep",
            "cv_nas_delete_local": "1",
            "browser_preset:custom": { "subsets": [{"id": 5, "name": "s", "keywords": ["k"], "excludeKeywords": []}], "wordGroups": [], "registers": [] },
            "recent_crop_grids": [[4, 4]]
        });

        let migrated = store.migrate_frontend_state(payload).unwrap();
        assert!(migrated.migrated_sources.frontend_localstorage_v1);
        assert_eq!(migrated.session.folder_path.as_deref(), Some("D:/art"));
        assert_eq!(migrated.viewer.view_mode, "Peaking");
        assert_eq!(migrated.viewer.peaking_columns, 5);
        assert_eq!(migrated.viewer.shortcuts.next, "d");
        assert!(migrated.mobile_server.enabled);
        assert_eq!(migrated.mobile_server.port, 5000);
        // Existing saved_at=2000 must beat incoming saved_at=1000
        assert_eq!(migrated.workshop.filter.exact_match, vec!["newer_tag"]);
        assert_eq!(migrated.workshop.filter_saved_at, 2000);
        assert_eq!(migrated.nas.last_folder, "/photos/keep");
        assert!(migrated.nas.delete_local);
        assert!(migrated.classifier.presets.contains_key("custom"));
        assert_eq!(migrated.batch_crop.recent_grids, vec![[4, 4]]);

        let raw = std::fs::read_to_string(store.settings_path()).unwrap();
        assert!(!raw.contains("twitterSettings"));
        assert!(!raw.contains("\"twitter\""));

        // Second call with different payload must be a no-op
        let second = store
            .migrate_frontend_state(serde_json::json!({
                "comfy-image-browser-storage": { "state": { "folderPath": "Z:/should_not_overwrite" } }
            }))
            .unwrap();
        assert_eq!(second.session.folder_path.as_deref(), Some("D:/art"));
    }

    #[test]
    fn frontend_migration_accepts_newer_workshop_filter() {
        let dir = tempdir().unwrap();
        let secrets = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
        let store = SettingsStore::load_or_init(dir.path(), &[], &secrets).unwrap();

        let mut initial = store.get();
        initial.workshop.filter.exact_match = vec!["older".to_string()];
        initial.workshop.filter_saved_at = 1000;
        store.update(initial).unwrap();

        let migrated = store
            .migrate_frontend_state(serde_json::json!({
                "comfy-image-browser-storage": {
                    "state": {
                        "workshopFilter": { "exact_match": ["newer"] },
                        "workshopFilterSavedAt": 5000
                    }
                }
            }))
            .unwrap();
        assert_eq!(migrated.workshop.filter.exact_match, vec!["newer"]);
        assert_eq!(migrated.workshop.filter_saved_at, 5000);
    }

    #[test]
    fn legacy_nas_token_clear_does_not_resurrect_after_migration() {
        let dir = tempdir().unwrap();
        let backend = Arc::new(MemoryKeyringBackend::new());
        backend
            .set(
                KEYRING_SERVICE,
                ENTRY_NAS_LEGACY_JSON,
                r#"{"url":"http://nas:4882/","token":"legacy-secret","localRoot":"Z:\\img\\","remoteRoot":"/img/"}"#,
            )
            .unwrap();
        let secrets = SecretStore::with_backend(backend.clone());

        let store = SettingsStore::load_or_init(dir.path(), &[], &secrets).unwrap();
        assert_eq!(store.get().nas.url, "http://nas:4882");
        assert_eq!(
            secrets.get_nas_token().unwrap().as_deref(),
            Some("legacy-secret")
        );
        // Legacy JSON entry must be deleted after migration + atomic save succeed
        assert_eq!(
            backend.get(KEYRING_SERVICE, ENTRY_NAS_LEGACY_JSON).unwrap(),
            None
        );

        // Clearing the NAS token must keep get_nas_token() == None and preserve NAS mapping
        secrets.set_nas_token("").unwrap();
        assert_eq!(secrets.get_nas_token().unwrap(), None);
        let reloaded = SettingsStore::load_or_init(dir.path(), &[], &secrets).unwrap();
        let nas = reloaded.get().nas;
        assert_eq!(nas.url, "http://nas:4882");
        assert_eq!(nas.local_root, "Z:/img");
        assert_eq!(nas.remote_root, "/img");
        assert_eq!(secrets.get_nas_token().unwrap(), None);
    }

    #[test]
    fn concurrent_two_store_instances_patch_without_errors() {
        let dir = tempdir().unwrap();
        let secrets = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
        let store_a = Arc::new(SettingsStore::load_or_init(dir.path(), &[], &secrets).unwrap());
        let store_b = Arc::new(SettingsStore::load_or_init(dir.path(), &[], &secrets).unwrap());

        let errors = std::thread::scope(|s| {
            let a = Arc::clone(&store_a);
            let h1 = s.spawn(move || {
                let mut errs = Vec::new();
                for i in 0..50u32 {
                    if let Err(e) = a.patch(serde_json::json!({
                        "viewer": { "peakingColumns": (i % 6) + 1 }
                    })) {
                        errs.push(format!("A@{i}: {e}"));
                    }
                }
                errs
            });
            let b = Arc::clone(&store_b);
            let h2 = s.spawn(move || {
                let mut errs = Vec::new();
                for i in 0..50u32 {
                    if let Err(e) = b.patch(serde_json::json!({
                        "viewer": { "singleColumns": (i % 4) + 1 }
                    })) {
                        errs.push(format!("B@{i}: {e}"));
                    }
                }
                errs
            });
            let mut all = h1.join().unwrap();
            all.extend(h2.join().unwrap());
            all
        });

        assert!(
            errors.is_empty(),
            "two SettingsStore instances must not collide on temp files: {:?}",
            errors
        );
        let bytes = std::fs::read(dir.path().join(SETTINGS_FILE_NAME)).unwrap();
        serde_json::from_slice::<AppSettings>(&bytes).expect("final settings.json must be valid");
        let leftover_tmp = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains(".tmp."));
        assert!(!leftover_tmp, "must leave zero .tmp files");
    }

    #[test]
    fn exclusion_txt_strips_leading_utf8_bom() {
        let app_dir = tempdir().unwrap();
        let res_dir = tempdir().unwrap();
        std::fs::write(
            res_dir.path().join("default_exact_exclusion.txt"),
            "\u{FEFF}1girl\nsolo\n",
        )
        .unwrap();

        let secrets = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
        let store =
            SettingsStore::load_or_init(app_dir.path(), &[res_dir.path()], &secrets).unwrap();
        assert_eq!(
            store.get().workshop.filter.exact_match,
            vec!["1girl".to_string(), "solo".to_string()]
        );
    }

    #[test]
    fn ai_composer_custom_comfy_sizes_backward_compat_and_round_trip() {
        let legacy: AiComposerSettings = serde_json::from_value(serde_json::json!({
            "comfySize": "896x1152"
        }))
        .expect("legacy AiComposerSettings without customComfySizes must deserialize");
        assert_eq!(legacy.comfy_size, "896x1152");
        assert!(legacy.custom_comfy_sizes.is_empty());

        let app_dir = tempdir().unwrap();
        let secrets = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
        let store = SettingsStore::load_or_init(app_dir.path(), &[], &secrets).unwrap();
        store
            .patch(serde_json::json!({
                "aiComposer": {
                    "comfySize": "random",
                    "customComfySizes": ["832x1216", "1216x832"]
                }
            }))
            .unwrap();

        let reloaded = SettingsStore::load_or_init(app_dir.path(), &[], &secrets).unwrap();
        let ai = reloaded.get().ai_composer;
        assert_eq!(ai.comfy_size, "random");
        assert_eq!(
            ai.custom_comfy_sizes,
            vec!["832x1216".to_string(), "1216x832".to_string()]
        );
    }

    #[test]
    fn ai_composer_post_process_settings_backward_compat_and_round_trip() {
        let legacy: AiComposerSettings = serde_json::from_value(serde_json::json!({
            "comfySize": "896x1152"
        }))
        .expect("legacy AiComposerSettings without post-process fields must deserialize");
        assert!(!legacy.post_fx_enabled);
        assert!((legacy.post_fx_prob - 0.60).abs() < 1e-6);
        assert!(legacy.post_fx_optical);
        assert!(legacy.post_fx_lighting);
        assert!(!legacy.post_fx_color);
        assert!(!legacy.camera_enabled);
        assert_eq!(
            legacy.camera_shots,
            DEFAULT_AI_COMPOSER_CAMERA_SHOTS
                .iter()
                .map(|s| (*s).to_string())
                .collect::<Vec<_>>()
        );
        assert!((legacy.camera_direction_prob - 0.75).abs() < 1e-6);
        assert!(!legacy.camera_extreme_enabled);

        let empty_shots: AiComposerSettings = serde_json::from_value(serde_json::json!({
            "cameraEnabled": true,
            "cameraShots": []
        }))
        .expect("explicit empty cameraShots must deserialize as empty Vec");
        assert!(empty_shots.camera_enabled);
        assert!(empty_shots.camera_shots.is_empty());

        let app_dir = tempdir().unwrap();
        let secrets = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
        let store = SettingsStore::load_or_init(app_dir.path(), &[], &secrets).unwrap();
        store
            .patch(serde_json::json!({
                "aiComposer": {
                    "postFxEnabled": true,
                    "postFxProb": 0.85,
                    "postFxOptical": true,
                    "postFxLighting": false,
                    "postFxColor": true,
                    "cameraEnabled": true,
                    "cameraShots": ["close-up", "wide shot"],
                    "cameraDirectionProb": 0.90,
                    "cameraExtremeEnabled": true
                }
            }))
            .unwrap();

        let reloaded = SettingsStore::load_or_init(app_dir.path(), &[], &secrets).unwrap();
        let ai = reloaded.get().ai_composer;
        assert!(ai.post_fx_enabled);
        assert!((ai.post_fx_prob - 0.85).abs() < 1e-6);
        assert!(ai.post_fx_optical);
        assert!(!ai.post_fx_lighting);
        assert!(ai.post_fx_color);
        assert!(ai.camera_enabled);
        assert_eq!(
            ai.camera_shots,
            vec!["close-up".to_string(), "wide shot".to_string()]
        );
        assert!((ai.camera_direction_prob - 0.90).abs() < 1e-6);
        assert!(ai.camera_extreme_enabled);
    }

    #[test]
    fn atomic_mutate_in_memory_and_update_with_preserve_disjoint_sections() {
        let app_dir = tempdir().unwrap();
        let secrets = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
        let store = Arc::new(SettingsStore::load_or_init(app_dir.path(), &[], &secrets).unwrap());

        let s1 = Arc::clone(&store);
        let s2 = Arc::clone(&store);
        std::thread::scope(|scope| {
            let h1 = scope.spawn(move || {
                for i in 0..40usize {
                    s1.mutate_in_memory(|cfg| {
                        cfg.session.current_index = i;
                        cfg.viewer.single_columns = (i as u32 % 4) + 1;
                    });
                }
                s1.save_atomic().unwrap();
            });
            let h2 = scope.spawn(move || {
                for i in 0..20usize {
                    s2.update_with(|cfg| {
                        cfg.nas.url = format!("http://127.0.0.1:{}", 4880 + i);
                        cfg.mobile_server.port = 5000 + i as u16;
                    })
                    .unwrap();
                }
            });
            h1.join().unwrap();
            h2.join().unwrap();
        });

        let final_mem = store.get();
        assert_eq!(final_mem.session.current_index, 39);
        assert_eq!(final_mem.nas.url, "http://127.0.0.1:4899");
        assert_eq!(final_mem.mobile_server.port, 5019);

        store.save_atomic().unwrap();
        let reloaded = SettingsStore::load_or_init(app_dir.path(), &[], &secrets).unwrap();
        let final_disk = reloaded.get();
        assert_eq!(final_disk.session.current_index, 39);
        assert_eq!(final_disk.nas.url, "http://127.0.0.1:4899");
        assert_eq!(final_disk.mobile_server.port, 5019);
    }

    #[test]
    fn ai_composer_training_output_dir_defaults_empty_and_roundtrips() {
        let def = AiComposerSettings::default();
        assert!(
            def.training_output_dir.is_empty(),
            "training_output_dir must default empty with zero hardcoded drive paths"
        );

        let legacy: AiComposerSettings = serde_json::from_value(serde_json::json!({
            "count": 50
        }))
        .expect("legacy AiComposerSettings without trainingOutputDir must deserialize");
        assert!(legacy.training_output_dir.is_empty());

        let app_dir = tempdir().unwrap();
        let secrets = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
        let store = SettingsStore::load_or_init(app_dir.path(), &[], &secrets).unwrap();
        store
            .patch(serde_json::json!({
                "aiComposer": {
                    "trainingOutputDir": "D:/my_art/curated_batches"
                }
            }))
            .unwrap();

        let reloaded = SettingsStore::load_or_init(app_dir.path(), &[], &secrets).unwrap();
        assert_eq!(
            reloaded.get().ai_composer.training_output_dir,
            "D:/my_art/curated_batches"
        );

        store
            .patch(serde_json::json!({
                "aiComposer": {
                    "trainingOutputDir": ""
                }
            }))
            .unwrap();
        let cleared = SettingsStore::load_or_init(app_dir.path(), &[], &secrets).unwrap();
        assert!(cleared.get().ai_composer.training_output_dir.is_empty());
    }
}
