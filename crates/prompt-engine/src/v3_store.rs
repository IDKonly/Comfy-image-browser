//! Pure-Rust V3 SQLite store, folder/corpus/snapshot inspection, and atomic rollback.
//!
//! Replaces the non-ML portions of `tools/v3/store.py` and `tools/v3/lora_retrain.py`
//! (`folders_cmd`, `mark_cmd`, `rollback_snapshot`, `read_comfyview_prompts`, `discover_folders`)
//! with zero `torch.load` calls and strict atomic snapshot rollback.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Local};
use comfy_core::db::{DbState, DB};
use comfy_core::normalize_path;
use regex::Regex;
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::traits::EngineError;

const V3_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS prompt (
  id TEXT PRIMARY KEY, text TEXT NOT NULL, n_tags INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS render (
  id TEXT PRIMARY KEY, prompt_id TEXT NOT NULL REFERENCES prompt(id), seed INTEGER NOT NULL,
  workflow TEXT NOT NULL, source TEXT NOT NULL, task TEXT, mode TEXT, file TEXT, made REAL
);
CREATE INDEX IF NOT EXISTS render_prompt ON render(prompt_id);
CREATE INDEX IF NOT EXISTS render_source ON render(source);
CREATE TABLE IF NOT EXISTS tagger (
  render_id TEXT NOT NULL REFERENCES render(id), tagger TEXT NOT NULL, tags TEXT NOT NULL, read REAL,
  PRIMARY KEY (render_id, tagger)
);
CREATE TABLE IF NOT EXISTS label (
  render_id TEXT NOT NULL REFERENCES render(id), source TEXT NOT NULL, value TEXT NOT NULL, at REAL,
  PRIMARY KEY (render_id, source)
);
CREATE TABLE IF NOT EXISTS job (
  id TEXT PRIMARY KEY, kind TEXT NOT NULL, payload TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'pending',
  attempts INTEGER NOT NULL DEFAULT 0, beat REAL, result TEXT, made REAL
);
CREATE INDEX IF NOT EXISTS job_kind_status ON job(kind, status);
CREATE TABLE IF NOT EXISTS generated_prompt (
  id TEXT PRIMARY KEY,
  vocab_hash TEXT NOT NULL,
  text TEXT NOT NULL,
  cast TEXT NOT NULL,
  arm TEXT NOT NULL,
  w_ts REAL,
  w_keep REAL,
  w_fail REAL,
  novel_bonus REAL,
  character_lock TEXT,
  made REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS gen_vocab_hash ON generated_prompt(vocab_hash);
CREATE TABLE IF NOT EXISTS sorted_folder (
  path TEXT PRIMARY KEY,
  marked_at REAL NOT NULL,
  n_keep INTEGER DEFAULT 0,
  n_pass INTEGER DEFAULT 0,
  n_trash INTEGER DEFAULT 0
);
CREATE TABLE IF NOT EXISTS retrain_history (
  id TEXT PRIMARY KEY,
  created_at REAL NOT NULL,
  status TEXT NOT NULL,
  metrics_json TEXT NOT NULL,
  snapshot_dir TEXT
);
"#;

const EXCLUDED_TOP: &[&str] = &["_keep", "_trash", "tag screening", "auto screening"];

const SUITE_MANAGED: &[&str] = &[
    "corpus.json",
    "best.pt",
    "lora_ts.pt",
    "lora_keep.pt",
    "lora_fail.pt",
    "policy.json",
    "active_meta.json",
];

static LORA_RX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<lora:[^>]+>").unwrap());
static BREAK_RX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bBREAK\b").unwrap());
static WEIGHT_RX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r":\s*[-+]?\d+(?:\.\d+)?\s*$").unwrap());

/// Matches `V3FolderInfo` in `src/api/v3.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FolderInfo {
    pub path: String,
    pub label: String,
    pub n_root: usize,
    pub n_keep: usize,
    pub n_trash: usize,
    pub done: bool,
    pub marked_at: Option<f64>,
    pub modified: f64,
}

/// Matches `V3SnapshotInfo` in `src/api/v3.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotInfo {
    pub name: String,
    pub created_at: f64,
    pub has_critic: bool,
    pub has_reranker: bool,
}

/// Matches `V3ArmWeights` in `src/api/v3.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArmWeights {
    pub w_ts: f64,
    pub w_keep: f64,
    pub w_fail: f64,
    pub w_ml_step: f64,
    pub novel_bonus: f64,
}

/// Matches `V3ArmStat` in `src/api/v3.ts`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArmStat {
    pub n: u64,
    pub k: u64,
}

/// Matches `V3Policy` in `src/api/v3.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    pub exploit: ArmWeights,
    pub explore_arms: BTreeMap<String, ArmWeights>,
    pub arm_stats: BTreeMap<String, ArmStat>,
}

impl Default for Policy {
    fn default() -> Self {
        let mut explore_arms = BTreeMap::new();
        explore_arms.insert(
            "explore_ts".to_string(),
            ArmWeights {
                w_ts: 0.7,
                w_keep: 0.3,
                w_fail: 0.6,
                w_ml_step: 0.8,
                novel_bonus: 1.8,
            },
        );
        explore_arms.insert(
            "explore_novel".to_string(),
            ArmWeights {
                w_ts: 0.4,
                w_keep: 0.6,
                w_fail: 0.6,
                w_ml_step: 0.8,
                novel_bonus: 2.4,
            },
        );

        let mut arm_stats = BTreeMap::new();
        arm_stats.insert("exploit".to_string(), ArmStat::default());
        arm_stats.insert("explore_ts".to_string(), ArmStat::default());
        arm_stats.insert("explore_novel".to_string(), ArmStat::default());

        Self {
            exploit: ArmWeights {
                w_ts: 0.3,
                w_keep: 0.7,
                w_fail: 0.6,
                w_ml_step: 0.8,
                novel_bonus: 1.4,
            },
            explore_arms,
            arm_stats,
        }
    }
}

/// Matches `V3RetrainHistoryItem` in `src/api/v3.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RetrainHistoryItem {
    pub id: String,
    pub created_at: f64,
    pub status: String,
    pub metrics: Value,
    pub snapshot_dir: Option<String>,
}

/// Matches `V3RetrainStatus.active_model` in `src/api/v3.ts`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveModelInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loras: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corpus: Option<String>,
}

/// Provenance of the resolved Multi-LoRA suite directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuiteSource {
    UserPersonalized,
    BundledBase,
}

pub const DEFAULT_BASE_MODEL_LABEL: &str = "Danbooru Base (Taste-Free)";

/// Matches `V3RetrainStatus` in `src/api/v3.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RetrainStatus {
    pub active_model: ActiveModelInfo,
    pub snapshots: Vec<SnapshotInfo>,
    pub policy: Policy,
    pub folders: Vec<FolderInfo>,
    pub history: Vec<RetrainHistoryItem>,
}

/// Returned by [`mark_sorted_folder`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkFolderResult {
    pub path: String,
    pub done: bool,
    pub n_keep: usize,
    pub n_trash: usize,
    pub n_root: usize,
}

/// Returned by [`rollback_snapshot`], matching `v3RetrainRollback` in `src/api/v3.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackResult {
    pub status: String,
    pub restored: String,
    pub backup: String,
}

/// Returned by [`reset_to_base`] and [`crate::composer::AiComposerService::reset_to_base`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetToBaseResult {
    pub status: String,
    pub snapshot: String,
    pub removed_files: Vec<String>,
}

/// Job queue count row from `v3.sqlite`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobCount {
    pub kind: String,
    pub status: String,
    pub count: i64,
}

/// Default ComfyView app data root (`%APPDATA%/com.kill9.comfyview` on Windows).
pub fn default_app_data_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.trim().is_empty() {
            return PathBuf::from(appdata).join("com.kill9.comfyview");
        }
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("com.kill9.comfyview");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("com.kill9.comfyview");
        }
    }
    PathBuf::from("com.kill9.comfyview")
}

/// Resolve V3 data directory (`COMFYVIEW_V3_DATA` -> `<app_data_dir>/preference-lab/v3`).
pub fn v3_data_dir(app_data_dir: Option<&Path>) -> PathBuf {
    if let Ok(env_dir) = std::env::var("COMFYVIEW_V3_DATA") {
        if !env_dir.trim().is_empty() {
            return PathBuf::from(env_dir);
        }
    }
    let root = app_data_dir
        .map(PathBuf::from)
        .unwrap_or_else(default_app_data_dir);
    root.join("preference-lab").join("v3")
}

/// Resolve `v3.sqlite` path (`COMFYVIEW_V3_DB` -> `<data_dir>/v3.sqlite`).
pub fn v3_db_path(data_dir: &Path) -> PathBuf {
    if let Ok(env_db) = std::env::var("COMFYVIEW_V3_DB") {
        if !env_db.trim().is_empty() {
            return PathBuf::from(env_db);
        }
    }
    data_dir.join("v3.sqlite")
}

/// Resolve the Multi-LoRA suite directory (`<data_dir>/lm_lora_suite`).
pub fn suite_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("lm_lora_suite")
}

fn is_valid_suite_dir(dir: &Path) -> bool {
    dir.join("best.pt").is_file() && dir.join("corpus.json").is_file()
}

fn current_exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
}

/// Resolve the immutable read-only Danbooru `base_suite` directory:
/// explicit `base_suite_dir` -> `COMFYVIEW_BASE_SUITE_DIR` -> `<exe_dir>/ai-composer/base_suite`
/// -> `<exe_dir>/base_suite` -> `<app_data_dir>/ai-composer/base_suite` -> `<tools_dir>/v3/base_suite`.
pub fn resolve_base_suite_dir(
    base_suite_dir: Option<&Path>,
    exe_dir_override: Option<&Path>,
    app_data_dir: Option<&Path>,
    tools_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = base_suite_dir.filter(|d| is_valid_suite_dir(d)) {
        return Some(dir.to_path_buf());
    }
    if let Some(env_dir) = std::env::var_os("COMFYVIEW_BASE_SUITE_DIR").filter(|p| !p.is_empty()) {
        let cand = PathBuf::from(env_dir);
        if is_valid_suite_dir(&cand) {
            return Some(cand);
        }
    }
    let exe_dir = exe_dir_override
        .map(Path::to_path_buf)
        .or_else(current_exe_dir);
    if let Some(dir) = exe_dir {
        for cand in [
            dir.join("ai-composer").join("base_suite"),
            dir.join("base_suite"),
        ] {
            if is_valid_suite_dir(&cand) {
                return Some(cand);
            }
        }
    }
    let eff_app_data = app_data_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(default_app_data_dir);
    let app_base = eff_app_data.join("ai-composer").join("base_suite");
    if is_valid_suite_dir(&app_base) {
        return Some(app_base);
    }
    let eff_tools = tools_dir.map(Path::to_path_buf).unwrap_or_else(|| {
        crate::ml_bridge::resolve_tools_dir(None, exe_dir_override, app_data_dir)
    });
    let tools_base = eff_tools.join("v3").join("base_suite");
    if is_valid_suite_dir(&tools_base) {
        return Some(tools_base);
    }
    None
}

/// Resolve the active Multi-LoRA suite directory:
/// mutable `<data_dir>/lm_lora_suite` (`best.pt` + `corpus.json`) first, falling back
/// read-only to `base_suite` when user suite is absent.
pub fn resolve_active_suite_dir(
    data_dir: &Path,
    base_suite_dir: Option<&Path>,
    exe_dir_override: Option<&Path>,
    app_data_dir: Option<&Path>,
    tools_dir: Option<&Path>,
) -> Option<(PathBuf, SuiteSource)> {
    let user_suite = suite_dir(data_dir);
    if is_valid_suite_dir(&user_suite) {
        return Some((user_suite, SuiteSource::UserPersonalized));
    }
    resolve_base_suite_dir(base_suite_dir, exe_dir_override, app_data_dir, tools_dir)
        .map(|base| (base, SuiteSource::BundledBase))
}

/// Resolve ComfyUI / training output root (`configured` -> `COMFYVIEW_COMFY_OUTPUT` -> `COMFYVIEW_OUTPUT_DIR` -> empty).
pub fn comfy_output_dir(configured: Option<&Path>) -> PathBuf {
    if let Some(p) = configured.filter(|p| !p.to_string_lossy().trim().is_empty()) {
        return p.to_path_buf();
    }
    for key in ["COMFYVIEW_COMFY_OUTPUT", "COMFYVIEW_OUTPUT_DIR"] {
        if let Ok(val) = std::env::var(key) {
            if !val.trim().is_empty() {
                return PathBuf::from(val);
            }
        }
    }
    PathBuf::new()
}

/// Resolve ComfyView library DB (`COMFYVIEW_DB` -> `.image_manager_v3.db` with fallback to `.image_manager_v2.db`).
pub fn comfyview_db_path(app_data_dir: Option<&Path>) -> PathBuf {
    if let Ok(env_db) = std::env::var("COMFYVIEW_DB") {
        if !env_db.trim().is_empty() {
            return PathBuf::from(env_db);
        }
    }
    let root = app_data_dir
        .map(PathBuf::from)
        .unwrap_or_else(default_app_data_dir);
    let v3 = root.join(comfy_core::db::DB_FILE_NAME);
    if v3.exists() {
        return v3;
    }
    let v2 = root.join(".image_manager_v2.db");
    if v2.exists() {
        return v2;
    }
    v3
}

/// Pure-Rust RFC 3174 SHA-1 returning 40 lowercase hex characters.
pub fn sha1_hex(data: &[u8]) -> String {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0x00);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (dst, word_bytes) in w[..16].iter_mut().zip(chunk.as_chunks::<4>().0) {
            *dst = u32::from_be_bytes(*word_bytes);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    format!("{h0:08x}{h1:08x}{h2:08x}{h3:08x}{h4:08x}")
}

/// SHA-1 over `parts` joined by ASCII Unit Separator `\x1f`, matching Python `store.sha1(*parts)`.
pub fn sha1_parts(parts: &[&str]) -> String {
    let joined = parts.join("\x1f");
    sha1_hex(joined.as_bytes())
}

fn balanced_outer_parens(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'(' || bytes[bytes.len() - 1] != b')' {
        return false;
    }
    let mut depth: i32 = 0;
    for (idx, ch) in s.char_indices() {
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
            if depth == 0 && idx + ch.len_utf8() < s.len() {
                return false;
            }
            if depth < 0 {
                return false;
            }
        }
    }
    depth == 0
}

/// Normalize a raw prompt string (including LoRA tags, `BREAK`, weights, and escaped parens)
/// into clean lowercase space-separated Danbooru tags, preserving qualifiers like `(blue archive)`.
pub fn clean_raw_prompt(raw: &str) -> Vec<String> {
    if raw.is_empty() {
        return Vec::new();
    }
    let step1 = LORA_RX.replace_all(raw, " ");
    let step2 = BREAK_RX.replace_all(&step1, ",");
    let normalized_breaks = step2.replace(['\r', '\n'], ",");

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for part in normalized_breaks.split(',') {
        let mut t = part.trim().to_string();
        if t.is_empty() {
            continue;
        }
        t = t.replace(r"\(", "(").replace(r"\)", ")");
        while balanced_outer_parens(&t) {
            let inner = t[1..t.len() - 1].trim().to_string();
            if WEIGHT_RX.is_match(&inner) {
                t = WEIGHT_RX.replace(&inner, "").trim().to_string();
            } else if !inner.contains('(') || balanced_outer_parens(&inner) {
                t = inner;
            } else {
                break;
            }
        }
        if WEIGHT_RX.is_match(&t) && !t.contains('(') {
            t = WEIGHT_RX.replace(&t, "").trim().to_string();
        }
        let cleaned = t
            .replace('_', " ")
            .to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !cleaned.is_empty() && seen.insert(cleaned.clone()) {
            out.push(cleaned);
        }
    }
    out
}

/// Order-invariant SHA-1 over `(cast, sorted known non-special tags)`, matching `store.vocab_hash_of`.
pub fn vocab_hash_of(cast: &str, tags: &[String], vocab_set: &HashSet<String>) -> String {
    let core: BTreeSet<&str> = tags
        .iter()
        .map(String::as_str)
        .filter(|t| vocab_set.contains(*t) && !t.starts_with('<'))
        .collect();
    let joined: String = core.into_iter().collect::<Vec<_>>().join(",");
    sha1_parts(&[cast, &joined])
}

#[derive(Deserialize)]
struct CorpusVocabOnly {
    #[serde(default)]
    vocab: Vec<String>,
}

/// Load only the `vocab` set from `<suite_dir>/corpus.json` if present.
pub fn load_suite_vocab_set_from_dir(suite_dir: &Path) -> Option<HashSet<String>> {
    let corpus_path = suite_dir.join("corpus.json");
    let raw = fs::read_to_string(&corpus_path).ok()?;
    let parsed: CorpusVocabOnly = serde_json::from_str(&raw).ok()?;
    if parsed.vocab.is_empty() {
        None
    } else {
        Some(parsed.vocab.into_iter().collect())
    }
}

/// Load only the `vocab` set from `<data_dir>/lm_lora_suite/corpus.json` if present.
pub fn load_suite_vocab_set(data_dir: &Path) -> Option<HashSet<String>> {
    load_suite_vocab_set_from_dir(&suite_dir(data_dir))
}

/// Record post-processed or re-rolled prompts into `v3.sqlite`'s `generated_prompt` ledger
/// so `Self-Improve (Retrain)` matches rendered PNG `vocab_hash` values seamlessly.
///
/// Returns `Ok(0)` gracefully when `corpus.json` is absent (e.g., isolated mock tests).
pub fn record_postprocessed_prompts(
    data_dir: &Path,
    prompts: &[String],
    metas: &[Value],
) -> Result<usize, EngineError> {
    record_postprocessed_prompts_with_suite(data_dir, None, prompts, metas)
}

/// Variant of [`record_postprocessed_prompts`] that reads `vocab` from an explicit active suite
/// directory (such as read-only `base_suite`) when `<data_dir>/lm_lora_suite/corpus.json` is absent.
pub fn record_postprocessed_prompts_with_suite(
    data_dir: &Path,
    active_suite_dir: Option<&Path>,
    prompts: &[String],
    metas: &[Value],
) -> Result<usize, EngineError> {
    if prompts.is_empty() {
        return Ok(0);
    }
    let Some(vocab_set) = load_suite_vocab_set(data_dir)
        .or_else(|| active_suite_dir.and_then(load_suite_vocab_set_from_dir))
    else {
        return Ok(0);
    };

    let db_path = v3_db_path(data_dir);
    let con = open_v3_db(&db_path)?;
    let now = system_time_secs(SystemTime::now());
    let tx = con
        .unchecked_transaction()
        .map_err(|e| EngineError::Db(e.to_string()))?;

    {
        let mut stmt = tx
            .prepare(
                "INSERT OR IGNORE INTO generated_prompt \
                 (id, vocab_hash, text, \"cast\", arm, w_ts, w_keep, w_fail, novel_bonus, character_lock, made) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )
            .map_err(|e| EngineError::Db(e.to_string()))?;

        for (idx, prompt) in prompts.iter().enumerate() {
            let cleaned = clean_raw_prompt(prompt);
            let meta = metas.get(idx);
            let cast = meta
                .and_then(|m| m.get("cast"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if cleaned.iter().any(|t| t == "1boy") {
                        "pair"
                    } else {
                        "solo"
                    }
                });
            let vh = vocab_hash_of(cast, &cleaned, &vocab_set);
            let arm = meta
                .and_then(|m| m.get("arm"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("exploit");
            let w_ts = meta.and_then(|m| m.get("w_ts")).and_then(|v| v.as_f64());
            let w_keep = meta.and_then(|m| m.get("w_keep")).and_then(|v| v.as_f64());
            let w_fail = meta.and_then(|m| m.get("w_fail")).and_then(|v| v.as_f64());
            let novel_bonus = meta
                .and_then(|m| m.get("novel_bonus"))
                .and_then(|v| v.as_f64());
            let character_lock = meta
                .and_then(|m| m.get("character_lock"))
                .and_then(|v| v.as_str());

            let canon_tags: Vec<&str> = prompt
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            let pid = sha1_parts(&[&canon_tags.join(", ")]);
            let made = now + (idx as f64) * 1e-4;
            let made_str = format!("{made:.6}");
            let idx_str = idx.to_string();
            let row_id = sha1_parts(&[&pid, arm, &made_str, &idx_str]);

            stmt.execute(params![
                row_id,
                vh,
                prompt,
                cast,
                arm,
                w_ts,
                w_keep,
                w_fail,
                novel_bonus,
                character_lock,
                made
            ])
            .map_err(|e| EngineError::Db(e.to_string()))?;
        }
    }

    tx.commit().map_err(|e| EngineError::Db(e.to_string()))?;
    Ok(prompts.len())
}

/// Open `v3.sqlite` in WAL mode and ensure all tables exist.
pub fn open_v3_db(path: &Path) -> Result<Connection, EngineError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let con = Connection::open(path).map_err(|e| EngineError::Db(e.to_string()))?;
    con.busy_timeout(std::time::Duration::from_secs(60))
        .map_err(|e| EngineError::Db(e.to_string()))?;
    con.execute_batch(
        "PRAGMA synchronous=NORMAL;
         PRAGMA foreign_keys=ON;
         PRAGMA journal_mode=WAL;",
    )
    .map_err(|e| EngineError::Db(e.to_string()))?;
    con.execute_batch(V3_SCHEMA)
        .map_err(|e| EngineError::Db(e.to_string()))?;
    Ok(con)
}

fn open_v3_db_readonly(path: &Path) -> Result<Option<Connection>, EngineError> {
    if !path.exists() {
        return Ok(None);
    }
    let con = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| EngineError::Db(e.to_string()))?;
    con.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|e| EngineError::Db(e.to_string()))?;
    Ok(Some(con))
}

fn system_time_secs(t: SystemTime) -> f64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

const SUPPORTED_IMAGE_EXTS: &[&str] = &[".png", ".webp", ".jpg", ".jpeg"];

fn is_supported_image_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SUPPORTED_IMAGE_EXTS.iter().any(|ext| lower.ends_with(ext))
}

fn count_images(folder: &Path) -> (usize, f64) {
    let Ok(rd) = fs::read_dir(folder) else {
        return (0, 0.0);
    };
    let mut count = 0usize;
    let mut latest = 0.0f64;
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() {
            continue;
        }
        let is_img = entry
            .file_name()
            .to_str()
            .is_some_and(is_supported_image_name);
        if !is_img {
            continue;
        }
        count += 1;
        if let Ok(meta) = entry.metadata() {
            if let Ok(mtime) = meta.modified() {
                let secs = system_time_secs(mtime);
                if secs > latest {
                    latest = secs;
                }
            }
        }
    }
    (count, latest)
}

fn norm_path_str(p: &Path) -> String {
    normalize_path(&p.to_string_lossy())
}

/// Discover candidate output folders across multiple roots (`training_output_dir` + Authorized Library Folders)
/// and merge completion marks from `sorted_folder`.
///
/// For each root directory, inspects:
/// 1) The root itself when it directly contains `_Keep` or `_Trash`,
/// 2) Immediate child subdirectories (excluding `_keep`, `_trash`, `tag screening`, `auto screening`),
/// 3) `auto screening/{v3auto,v3eval}/*` if present.
///
/// Deduplicates case-insensitively by normalized path.
pub fn discover_folders_multi(
    con: &Connection,
    roots: &[PathBuf],
) -> Result<Vec<FolderInfo>, EngineError> {
    let mut marked: HashMap<String, (f64, i64, i64, i64)> = HashMap::new();
    {
        let mut stmt = con
            .prepare("SELECT path, marked_at, n_keep, n_pass, n_trash FROM sorted_folder")
            .map_err(|e| EngineError::Db(e.to_string()))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })
            .map_err(|e| EngineError::Db(e.to_string()))?;
        for row in rows {
            let (p, ma, nk, np, nt) = row.map_err(|e| EngineError::Db(e.to_string()))?;
            marked.insert(normalize_path(&p).to_lowercase(), (ma, nk, np, nt));
        }
    }

    let mut candidates: Vec<(String, PathBuf)> = Vec::new();
    let mut seen_roots = HashSet::new();
    for root in roots {
        if root.as_os_str().is_empty() || !root.is_dir() {
            continue;
        }
        let root_norm = norm_path_str(root);
        let root_key = root_norm.trim_end_matches('/').to_lowercase();
        if !seen_roots.insert(root_key) {
            continue;
        }

        // Inspect root itself when directly curated with `_Keep` or `_Trash`,
        // skipping ComfyUI central output roots (`auto screening`/`tag screening`) that only hold a central `_Keep`.
        let has_keep_dir = root.join("_Keep").is_dir();
        let has_trash_dir = root.join("_Trash").is_dir();
        if has_keep_dir || has_trash_dir {
            let is_comfy_central_root =
                root.join("auto screening").is_dir() || root.join("tag screening").is_dir();
            let direct_curated = if is_comfy_central_root {
                count_images(root).0 > 0 || count_images(&root.join("_Trash")).0 > 0
            } else {
                true
            };
            if direct_curated {
                let root_label = root
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| root_norm.clone());
                candidates.push((root_label, root.clone()));
            }
        }

        if let Ok(rd) = fs::read_dir(root) {
            for entry in rd.flatten() {
                if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if !EXCLUDED_TOP.contains(&name.to_ascii_lowercase().as_str()) {
                    candidates.push((name, entry.path()));
                }
            }
        }
        for sub in ["v3auto", "v3eval"] {
            let parent = root.join("auto screening").join(sub);
            if parent.is_dir() {
                if let Ok(rd) = fs::read_dir(&parent) {
                    for entry in rd.flatten() {
                        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                            continue;
                        }
                        let name = entry.file_name().to_string_lossy().into_owned();
                        let lower = name.to_ascii_lowercase();
                        if lower != "_keep" && lower != "_trash" {
                            candidates.push((format!("{sub}/{name}"), entry.path()));
                        }
                    }
                }
            }
        }
    }

    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for (label, path) in candidates {
        let np_str = norm_path_str(&path);
        let np_lower = np_str.trim_end_matches('/').to_lowercase();
        if !seen.insert(np_lower.clone()) {
            continue;
        }
        let (n_root, mt0) = count_images(&path);
        let (n_keep, mt1) = count_images(&path.join("_Keep"));
        let (n_trash, mt2) = count_images(&path.join("_Trash"));
        if n_root + n_keep + n_trash == 0 {
            continue;
        }
        let dir_mt = fs::metadata(&path)
            .and_then(|m| m.modified())
            .map(system_time_secs)
            .unwrap_or(0.0);
        let modified = mt0.max(mt1).max(mt2).max(dir_mt);
        let mark_row = marked.get(&np_lower);
        rows.push(FolderInfo {
            path: np_str,
            label,
            n_root,
            n_keep,
            n_trash,
            done: mark_row.is_some(),
            marked_at: mark_row.map(|m| m.0),
            modified,
        });
    }

    rows.sort_by(|a, b| {
        b.modified
            .partial_cmp(&a.modified)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(rows)
}

/// Discover candidate output folders under `output_root` and merge completion marks from `sorted_folder`.
pub fn discover_folders(
    con: &Connection,
    output_root: &Path,
) -> Result<Vec<FolderInfo>, EngineError> {
    if output_root.as_os_str().is_empty() {
        return discover_folders_multi(con, &[]);
    }
    discover_folders_multi(con, &[output_root.to_path_buf()])
}

/// Mark or unmark a sorted folder in `v3.sqlite`'s `sorted_folder` table across multiple roots.
pub fn mark_sorted_folder_multi(
    con: &Connection,
    roots: &[PathBuf],
    folder: &Path,
    done: bool,
) -> Result<MarkFolderResult, EngineError> {
    if !folder.is_dir() {
        return Err(EngineError::InvalidInput(format!(
            "Folder does not exist: {}",
            folder.display()
        )));
    }
    let target = norm_path_str(folder);
    let folders = discover_folders_multi(con, roots)?;
    let matched = folders
        .into_iter()
        .find(|f| f.path.eq_ignore_ascii_case(&target));
    let (canonical, n_keep, n_trash, n_root) = match matched {
        Some(f) => (f.path, f.n_keep, f.n_trash, f.n_root),
        None => (
            target,
            count_images(&folder.join("_Keep")).0,
            count_images(&folder.join("_Trash")).0,
            count_images(folder).0,
        ),
    };

    if done {
        let now = system_time_secs(SystemTime::now());
        con.execute(
            "INSERT INTO sorted_folder(path, marked_at, n_keep, n_pass, n_trash)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(path) DO UPDATE SET
                marked_at = excluded.marked_at,
                n_keep = excluded.n_keep,
                n_pass = excluded.n_pass,
                n_trash = excluded.n_trash",
            params![canonical, now, n_keep as i64, n_root as i64, n_trash as i64],
        )
        .map_err(|e| EngineError::Db(e.to_string()))?;
    } else {
        con.execute(
            "DELETE FROM sorted_folder WHERE lower(path) = lower(?1)",
            params![canonical],
        )
        .map_err(|e| EngineError::Db(e.to_string()))?;
    }

    Ok(MarkFolderResult {
        path: canonical,
        done,
        n_keep,
        n_trash,
        n_root,
    })
}

/// Mark or unmark a sorted folder in `v3.sqlite`'s `sorted_folder` table.
pub fn mark_sorted_folder(
    con: &Connection,
    output_root: &Path,
    folder: &Path,
    done: bool,
) -> Result<MarkFolderResult, EngineError> {
    if output_root.as_os_str().is_empty() {
        return mark_sorted_folder_multi(con, &[], folder, done);
    }
    mark_sorted_folder_multi(con, &[output_root.to_path_buf()], folder, done)
}

fn query_prompts_from_v3_db(db: &DB, out: &mut HashMap<String, Vec<String>>) -> Result<(), String> {
    let mut stmt = db
        .conn
        .prepare(
            "SELECT i.path, p.prompt
             FROM images i
             INNER JOIN image_prompts p ON p.image_id = i.id
             WHERE p.prompt IS NOT NULL AND p.prompt != ''",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?;
    for row in rows.flatten() {
        let (path, raw) = row;
        if path.is_empty() || raw.is_empty() {
            continue;
        }
        let cleaned = clean_raw_prompt(&raw);
        if cleaned.len() >= 4 {
            out.insert(normalize_path(&path).to_lowercase(), cleaned);
        }
    }
    Ok(())
}

/// Read prompts directly from an active [`DbState`] (`.image_manager_v3.db`) via `DbState::read`.
pub fn read_comfyview_prompts_from_state(
    db_state: &DbState,
) -> Result<HashMap<String, Vec<String>>, EngineError> {
    let mut out = HashMap::new();
    db_state
        .read(|db| query_prompts_from_v3_db(db, &mut out))
        .map_err(EngineError::Db)?;
    Ok(out)
}

/// Read image prompts read-only from `.image_manager_v3.db` (via [`comfy_core::db::DB`] `images JOIN image_prompts`),
/// falling back to `.image_manager_v2.db` (`images.prompt`) and optional `requests_*.jsonl`.
pub fn read_comfyview_prompts(
    comfy_db: Option<&Path>,
    requests_jsonl: Option<&Path>,
) -> Result<HashMap<String, Vec<String>>, EngineError> {
    let db_path = comfy_db
        .map(PathBuf::from)
        .unwrap_or_else(|| comfyview_db_path(None));

    let mut by_path: HashMap<String, Vec<String>> = HashMap::new();
    if db_path.exists() {
        let conn = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| EngineError::Db(e.to_string()))?;
        conn.busy_timeout(std::time::Duration::from_secs(10))
            .map_err(|e| EngineError::Db(e.to_string()))?;

        let has_image_prompts: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='image_prompts')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);

        if has_image_prompts {
            let db = DB { conn };
            query_prompts_from_v3_db(&db, &mut by_path).map_err(EngineError::Db)?;
        } else {
            // Legacy `.image_manager_v2.db` fallback
            let mut stmt = conn
                .prepare(
                    "SELECT path, prompt FROM images WHERE prompt IS NOT NULL AND prompt != ''",
                )
                .map_err(|e| EngineError::Db(e.to_string()))?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(|e| EngineError::Db(e.to_string()))?;
            for row in rows.flatten() {
                let (path, raw) = row;
                if path.is_empty() || raw.is_empty() {
                    continue;
                }
                let cleaned = clean_raw_prompt(&raw);
                if cleaned.len() >= 4 {
                    by_path.insert(normalize_path(&path).to_lowercase(), cleaned);
                }
            }
        }
    }

    if let Some(req_path) = requests_jsonl.filter(|p| p.exists()) {
        let file = File::open(req_path)?;
        let reader = BufReader::new(file);
        for line in reader.lines() {
            let line = match line {
                Ok(l) => l,
                Err(_) => continue,
            };
            if line.trim().is_empty() {
                continue;
            }
            let Ok(rec) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let Some(fp) = rec.get("file").and_then(|v| v.as_str()) else {
                continue;
            };
            let key = normalize_path(fp).to_lowercase();
            if key.is_empty() || by_path.contains_key(&key) {
                continue;
            }
            let Some(tags_arr) = rec.get("tags").and_then(|v| v.as_array()) else {
                continue;
            };
            let joined = tags_arr
                .iter()
                .filter_map(|t| t.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let cleaned = clean_raw_prompt(&joined);
            if cleaned.len() >= 4 {
                by_path.insert(key, cleaned);
            }
        }
    }

    Ok(by_path)
}

/// Collect cleaned prompt tag lists for curated `.png`/`.webp`/`.jpg`/`.jpeg` images across
/// all checked `sorted_folder`s (plus central `_Keep` / `tag screening` under `scan_roots` if present),
/// reading ComfyView's SQLite `v3` DB first and falling back to direct on-disk image metadata extraction
/// via [`comfy_core::metadata::read_metadata`] for any unindexed image files (zero `requests_*.jsonl`).
pub fn collect_curated_prompts(
    con: &Connection,
    scan_roots: &[PathBuf],
    comfy_db: Option<&Path>,
) -> Result<HashMap<String, Vec<String>>, EngineError> {
    let db_prompts = read_comfyview_prompts(comfy_db, None).unwrap_or_default();
    let mut out: HashMap<String, Vec<String>> = HashMap::new();

    let mut scan_dirs: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    {
        let mut stmt = con
            .prepare("SELECT path FROM sorted_folder")
            .map_err(|e| EngineError::Db(e.to_string()))?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| EngineError::Db(e.to_string()))?;
        for row in rows.flatten() {
            let folder = PathBuf::from(row);
            if !folder.is_dir() {
                continue;
            }
            scan_dirs.push((folder.join("_Keep"), Some(folder.clone())));
            scan_dirs.push((folder.join("_Trash"), Some(folder.clone())));
            scan_dirs.push((folder, None));
        }
    }

    for root in scan_roots {
        if root.as_os_str().is_empty() || !root.is_dir() {
            continue;
        }
        let central_keep = root.join("_Keep");
        if central_keep.is_dir() {
            scan_dirs.push((central_keep, Some(root.clone())));
        }
        let central_ts = root.join("tag screening");
        if central_ts.is_dir() {
            scan_dirs.push((central_ts, None));
        }
    }

    let mut visited_dirs = HashSet::new();
    for (dir_path, pre_move_parent) in scan_dirs {
        if !dir_path.is_dir() {
            continue;
        }
        let dir_key = norm_path_str(&dir_path).to_lowercase();
        if !visited_dirs.insert(dir_key) {
            continue;
        }
        let Ok(rd) = fs::read_dir(&dir_path) else {
            continue;
        };
        for entry in rd.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let fname = entry.file_name();
            let Some(fname_str) = fname.to_str() else {
                continue;
            };
            if !is_supported_image_name(fname_str) {
                continue;
            }
            let file_path = entry.path();
            let key = norm_path_str(&file_path).to_lowercase();
            if out.contains_key(&key) {
                continue;
            }
            if let Some(tags) = db_prompts.get(&key) {
                out.insert(key, tags.clone());
                continue;
            }
            if let Some(parent) = &pre_move_parent {
                let alt_key = norm_path_str(&parent.join(fname_str)).to_lowercase();
                if let Some(tags) = db_prompts.get(&alt_key) {
                    out.insert(key, tags.clone());
                    continue;
                }
            }
            if let Ok(meta) = comfy_core::metadata::read_metadata(&file_path) {
                if let Some(raw_prompt) = meta.prompt.as_deref() {
                    let cleaned = clean_raw_prompt(raw_prompt);
                    if cleaned.len() >= 4 {
                        out.insert(key, cleaned);
                    }
                }
            }
        }
    }

    Ok(out)
}

/// Read active model metadata from `active_meta.json`, falling back to `best.pt` mtime
/// (never calls `torch.load` or spawns Python).
pub fn read_active_model(suite_dir: &Path) -> ActiveModelInfo {
    let meta_path = suite_dir.join("active_meta.json");
    if meta_path.is_file() {
        if let Ok(raw) = fs::read_to_string(&meta_path) {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                let src = val.get("retrained").unwrap_or(&val);
                if let Ok(mut parsed) = serde_json::from_value::<ActiveModelInfo>(src.clone()) {
                    if parsed.mode.is_some()
                        || parsed.label.is_some()
                        || parsed.at.is_some()
                        || parsed.loras.is_some()
                        || parsed.corpus.is_some()
                    {
                        if parsed.mode.as_deref() == Some("base") && parsed.label.is_none() {
                            parsed.label = Some(DEFAULT_BASE_MODEL_LABEL.to_string());
                        }
                        return parsed;
                    }
                }
            }
        }
    }

    let best_pt = suite_dir.join("best.pt");
    if !best_pt.is_file() {
        return ActiveModelInfo::default();
    }

    let at = fs::metadata(&best_pt)
        .and_then(|m| m.modified())
        .ok()
        .map(|mtime| {
            let dt: DateTime<Local> = mtime.into();
            dt.format("%Y-%m-%d %H:%M").to_string()
        });
    let loras: Vec<String> = ["ts", "keep", "fail"]
        .into_iter()
        .filter(|name| suite_dir.join(format!("lora_{name}.pt")).is_file())
        .map(String::from)
        .collect();

    ActiveModelInfo {
        mode: None,
        label: None,
        at,
        loras: if loras.is_empty() { None } else { Some(loras) },
        corpus: None,
    }
}

/// Load `policy.json` merged over measured defaults (`lora_produce.load_policy`).
/// Explicit `explore_arms` / `arm_stats` objects (including `{}` in Base Mode) replace defaults.
pub fn load_policy(suite_dir: &Path) -> Policy {
    let mut base = Policy::default();
    let policy_path = suite_dir.join("policy.json");
    let Ok(raw_text) = fs::read_to_string(&policy_path) else {
        return base;
    };
    let Ok(raw) = serde_json::from_str::<Value>(&raw_text) else {
        return base;
    };

    if let Some(ex) = raw.get("exploit").and_then(|v| v.as_object()) {
        merge_arm_weights(&mut base.exploit, ex);
    }
    if let Some(arms) = raw.get("explore_arms").and_then(|v| v.as_object()) {
        let mut parsed_arms = BTreeMap::new();
        for (k, v) in arms {
            if let Some(obj) = v.as_object() {
                let mut entry = base.exploit.clone();
                merge_arm_weights(&mut entry, obj);
                parsed_arms.insert(k.clone(), entry);
            }
        }
        base.explore_arms = parsed_arms;
    }
    if let Some(stats) = raw.get("arm_stats").and_then(|v| v.as_object()) {
        let mut parsed_stats = BTreeMap::new();
        for (k, v) in stats {
            if let Some(obj) = v.as_object() {
                let mut entry = ArmStat::default();
                if let Some(n) = obj.get("n").and_then(|x| x.as_u64()) {
                    entry.n = n;
                }
                if let Some(kv) = obj.get("k").and_then(|x| x.as_u64()) {
                    entry.k = kv;
                }
                parsed_stats.insert(k.clone(), entry);
            }
        }
        base.arm_stats = parsed_stats;
    }
    base
}

fn merge_arm_weights(dst: &mut ArmWeights, src: &serde_json::Map<String, Value>) {
    if let Some(v) = src.get("w_ts").and_then(|x| x.as_f64()) {
        dst.w_ts = v;
    }
    if let Some(v) = src.get("w_keep").and_then(|x| x.as_f64()) {
        dst.w_keep = v;
    }
    if let Some(v) = src.get("w_fail").and_then(|x| x.as_f64()) {
        dst.w_fail = v;
    }
    if let Some(v) = src.get("w_ml_step").and_then(|x| x.as_f64()) {
        dst.w_ml_step = v;
    }
    if let Some(v) = src.get("novel_bonus").and_then(|x| x.as_f64()) {
        dst.novel_bonus = v;
    }
}

/// List valid `prev_*` snapshots under `suite_dir` sorted newest-first.
pub fn list_snapshots(suite_dir: &Path) -> Vec<SnapshotInfo> {
    let mut snaps = Vec::new();
    let Ok(rd) = fs::read_dir(suite_dir) else {
        return snaps;
    };
    for entry in rd.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("prev_") {
            continue;
        }
        let dir = entry.path();
        if dir.join("best.pt").exists() && dir.join("corpus.json").exists() {
            let created_at = fs::metadata(&dir)
                .and_then(|m| m.modified())
                .map(system_time_secs)
                .unwrap_or(0.0);
            snaps.push(SnapshotInfo {
                name,
                created_at,
                has_critic: dir.join("failure_ml.pt").exists(),
                has_reranker: dir.join("qwen_reranker.pt").exists(),
            });
        }
    }
    snaps.sort_by(|a, b| {
        b.created_at
            .partial_cmp(&a.created_at)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    snaps
}

/// Read recent `retrain_history` rows from `v3.sqlite`.
pub fn list_retrain_history(
    con: &Connection,
    limit: usize,
) -> Result<Vec<RetrainHistoryItem>, EngineError> {
    let mut stmt = con
        .prepare(
            "SELECT id, created_at, status, metrics_json, snapshot_dir
             FROM retrain_history
             ORDER BY created_at DESC
             LIMIT ?1",
        )
        .map_err(|e| EngineError::Db(e.to_string()))?;
    let rows = stmt
        .query_map(params![limit as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
            ))
        })
        .map_err(|e| EngineError::Db(e.to_string()))?;

    let mut out = Vec::new();
    for row in rows {
        let (id, created_at, status, mj, snapshot_dir) =
            row.map_err(|e| EngineError::Db(e.to_string()))?;
        let metrics = serde_json::from_str::<Value>(&mj).unwrap_or_else(|_| json!({}));
        out.push(RetrainHistoryItem {
            id,
            created_at,
            status,
            metrics,
            snapshot_dir,
        });
    }
    Ok(out)
}

/// Query job queue counts grouped by `(kind, status)` (including `'failed'`).
pub fn job_counts(con: &Connection) -> Result<Vec<JobCount>, EngineError> {
    let mut stmt = con
        .prepare(
            "SELECT kind, status, count(*) FROM job GROUP BY kind, status ORDER BY kind, status",
        )
        .map_err(|e| EngineError::Db(e.to_string()))?;
    let rows = stmt
        .query_map([], |r| {
            Ok(JobCount {
                kind: r.get(0)?,
                status: r.get(1)?,
                count: r.get(2)?,
            })
        })
        .map_err(|e| EngineError::Db(e.to_string()))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| EngineError::Db(e.to_string()))?);
    }
    Ok(out)
}

/// Build full [`RetrainStatus`] (`V3RetrainStatus`) in pure Rust without spawning Python or `torch.load`.
pub fn get_retrain_status(
    data_dir: &Path,
    output_root: &Path,
) -> Result<RetrainStatus, EngineError> {
    let base_suite = resolve_base_suite_dir(None, None, None, None);
    get_retrain_status_with_base(data_dir, output_root, base_suite.as_deref())
}

/// Build [`RetrainStatus`] with an explicit read-only `base_suite_dir` fallback and multiple scan roots.
///
/// When `<data_dir>/lm_lora_suite` has no active user suite, `active_model` and `policy` are read
/// read-only from `base_suite_dir` (reporting `mode = Some("base")` and `label = Some("Danbooru Base (Taste-Free)")`)
/// while `snapshots`, `folders`, and `history` always read strictly from `<data_dir>`.
pub fn get_retrain_status_with_roots(
    data_dir: &Path,
    scan_roots: &[PathBuf],
    base_suite_dir: Option<&Path>,
) -> Result<RetrainStatus, EngineError> {
    let user_suite = suite_dir(data_dir);
    let user_has_suite =
        user_suite.join("best.pt").is_file() || user_suite.join("active_meta.json").is_file();

    let (active_model, policy) = if user_has_suite {
        (read_active_model(&user_suite), load_policy(&user_suite))
    } else if let Some(base) = base_suite_dir
        .filter(|b| b.join("best.pt").is_file() || b.join("active_meta.json").is_file())
    {
        let mut active = read_active_model(base);
        if active.mode.is_none() {
            active.mode = Some("base".to_string());
        }
        if active.mode.as_deref() == Some("base") && active.label.is_none() {
            active.label = Some(DEFAULT_BASE_MODEL_LABEL.to_string());
        }
        (active, load_policy(base))
    } else {
        (read_active_model(&user_suite), load_policy(&user_suite))
    };

    let db_path = v3_db_path(data_dir);
    let (folders, history) = if let Some(con) = open_v3_db_readonly(&db_path)? {
        (
            discover_folders_multi(&con, scan_roots)?,
            list_retrain_history(&con, 8)?,
        )
    } else {
        let con = open_v3_db(&db_path)?;
        (
            discover_folders_multi(&con, scan_roots)?,
            list_retrain_history(&con, 8)?,
        )
    };

    Ok(RetrainStatus {
        active_model,
        snapshots: list_snapshots(&user_suite),
        policy,
        folders,
        history,
    })
}

/// Build [`RetrainStatus`] with an explicit read-only `base_suite_dir` fallback.
pub fn get_retrain_status_with_base(
    data_dir: &Path,
    output_root: &Path,
    base_suite_dir: Option<&Path>,
) -> Result<RetrainStatus, EngineError> {
    if output_root.as_os_str().is_empty() {
        return get_retrain_status_with_roots(data_dir, &[], base_suite_dir);
    }
    get_retrain_status_with_roots(data_dir, &[output_root.to_path_buf()], base_suite_dir)
}

fn validate_snapshot_name(snapshot_name: &str) -> Result<(), EngineError> {
    if snapshot_name.is_empty()
        || snapshot_name.trim() != snapshot_name
        || snapshot_name.ends_with('.')
        || snapshot_name.contains('/')
        || snapshot_name.contains('\\')
        || snapshot_name.contains("..")
        || !snapshot_name.starts_with("prev_")
    {
        return Err(EngineError::InvalidInput(format!(
            "Invalid snapshot name: {snapshot_name}"
        )));
    }
    let p = Path::new(snapshot_name);
    let mut comps = p.components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(c)), None) if c == OsStr::new(snapshot_name) => Ok(()),
        _ => Err(EngineError::InvalidInput(format!(
            "Invalid snapshot name: {snapshot_name}"
        ))),
    }
}

fn atomic_copy_replace<F>(
    src: &Path,
    dst: &Path,
    tmp_files: &mut Vec<PathBuf>,
    replace_fn: &mut F,
) -> Result<(), EngineError>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    if let Some(parent) = dst.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("artifact");
    let tmp = dst.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    tmp_files.push(tmp.clone());
    fs::copy(src, &tmp)?;
    replace_fn(&tmp, dst)?;
    Ok(())
}

/// Atomically roll back to `snapshot_name` (`prev_*`), backing up current managed files first,
/// staging `.tmp` replacements, **explicitly deleting** managed files absent from the snapshot,
/// and restoring from backup on any intermediate error.
pub fn rollback_snapshot(
    data_dir: &Path,
    kb_dir: &Path,
    snapshot_name: &str,
) -> Result<RollbackResult, EngineError> {
    rollback_snapshot_with_replace(data_dir, kb_dir, snapshot_name, |src, dst| {
        fs::rename(src, dst)
    })
}

fn rollback_snapshot_with_replace<F>(
    data_dir: &Path,
    kb_dir: &Path,
    snapshot_name: &str,
    mut replace_fn: F,
) -> Result<RollbackResult, EngineError>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    validate_snapshot_name(snapshot_name)?;
    let suite = suite_dir(data_dir);
    let snap_dir = suite.join(snapshot_name);
    if !snap_dir.is_dir()
        || !snap_dir.join("best.pt").exists()
        || !snap_dir.join("corpus.json").exists()
    {
        return Err(EngineError::InvalidInput(format!(
            "Snapshot incomplete or not found: {}",
            snap_dir.display()
        )));
    }

    let has_active_suite = is_valid_suite_dir(&suite);
    let (backup_name, backup_dir) = if has_active_suite {
        let base_backup = format!(
            "prev_before_rollback_{}",
            Local::now().format("%Y%m%d_%H%M%S")
        );
        let mut backup_name = base_backup.clone();
        let mut backup_dir = suite.join(&backup_name);
        let mut suffix = 1u32;
        while backup_dir.exists() {
            backup_name = format!("{base_backup}_{suffix}");
            backup_dir = suite.join(&backup_name);
            suffix += 1;
        }
        fs::create_dir_all(&backup_dir)?;
        (backup_name, Some(backup_dir))
    } else {
        (String::new(), None)
    };

    let mut targets: Vec<(PathBuf, PathBuf, Option<PathBuf>)> = SUITE_MANAGED
        .iter()
        .map(|f| {
            (
                snap_dir.join(f),
                suite.join(f),
                backup_dir.as_ref().map(|b| b.join(f)),
            )
        })
        .collect();
    for kb_file in ["failure_ml.pt", "qwen_reranker.pt"] {
        targets.push((
            snap_dir.join(kb_file),
            kb_dir.join(kb_file),
            backup_dir.as_ref().map(|b| b.join(kb_file)),
        ));
    }

    // Back up currently active managed files before mutating anything (skipped in pure Base Mode).
    for (_, active_dst, bkp_dst) in &targets {
        if let Some(bkp) = bkp_dst {
            if active_dst.exists() {
                fs::copy(active_dst, bkp)?;
            }
        }
    }

    let mut tmp_files = Vec::new();
    let swap_res: Result<(), EngineError> = (|| {
        for (snap_src, active_dst, _) in &targets {
            if snap_src.exists() {
                atomic_copy_replace(snap_src, active_dst, &mut tmp_files, &mut replace_fn)?;
            } else if active_dst.exists() {
                fs::remove_file(active_dst)?;
            }
        }
        Ok(())
    })();

    if let Err(err) = swap_res {
        // Restore every managed target from backup using direct fs::rename (or clean up if Base Mode).
        for (_, active_dst, bkp_src) in &targets {
            if let Some(bkp) = bkp_src.as_ref().filter(|p| p.exists()) {
                let _ = atomic_copy_replace(bkp, active_dst, &mut tmp_files, &mut |s, d| {
                    fs::rename(s, d)
                });
            } else if active_dst.exists() {
                let _ = fs::remove_file(active_dst);
            }
        }
        for tp in tmp_files {
            if tp.exists() {
                let _ = fs::remove_file(tp);
            }
        }
        return Err(err);
    }

    for tp in tmp_files {
        if tp.exists() {
            let _ = fs::remove_file(tp);
        }
    }

    let db_path = v3_db_path(data_dir);
    if db_path.exists() {
        if let Ok(con) = open_v3_db(&db_path) {
            let now = system_time_secs(SystemTime::now());
            let rid = sha1_parts(&["rollback", snapshot_name, &now.to_string()]);
            let snap_opt = (!backup_name.is_empty()).then_some(backup_name.as_str());
            let metrics = json!({ "restored": snapshot_name, "backup": snap_opt }).to_string();
            let _ = con.execute(
                "INSERT INTO retrain_history(id, created_at, status, metrics_json, snapshot_dir)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![rid, now, "rollback", metrics, snap_opt],
            );
        }
    }

    Ok(RollbackResult {
        status: "rolled_back".to_string(),
        restored: snapshot_name.to_string(),
        backup: backup_name,
    })
}

/// Atomically archive the active personalized user suite and user `kb` checkpoints into a
/// recoverable `prev_before_reset_<YYYYMMDD_HHMMSS_ffffff>` snapshot under `<data_dir>/lm_lora_suite/`,
/// remove active user override files so suite resolution reverts immediately to read-only `base_suite`,
/// and record a `reset_to_base` row in `retrain_history`.
pub fn reset_to_base(
    data_dir: &Path,
    kb_dir: &Path,
    base_suite_dir: Option<&Path>,
) -> Result<ResetToBaseResult, EngineError> {
    let suite = suite_dir(data_dir);
    if !is_valid_suite_dir(&suite) {
        return Err(EngineError::InvalidInput(
            "Already using Danbooru Base Model (no personalized user suite active)".to_string(),
        ));
    }
    if !base_suite_dir.is_some_and(is_valid_suite_dir) {
        return Err(EngineError::InvalidInput(
            "Cannot reset to base: Danbooru Base Suite (best.pt + corpus.json) is not available"
                .to_string(),
        ));
    }

    let base_snap = format!(
        "prev_before_reset_{}",
        Local::now().format("%Y%m%d_%H%M%S_%6f")
    );
    let mut snap_name = base_snap.clone();
    let mut snap_dir = suite.join(&snap_name);
    let mut suffix = 1u32;
    while snap_dir.exists() {
        snap_name = format!("{base_snap}_{suffix}");
        snap_dir = suite.join(&snap_name);
        suffix += 1;
    }

    let staging_dir = suite.join(format!(".tmp_{snap_name}_{}", std::process::id()));
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    fs::create_dir_all(&staging_dir)?;

    let mut managed_sources: Vec<(&str, PathBuf)> = SUITE_MANAGED
        .iter()
        .map(|name| (*name, suite.join(name)))
        .collect();
    for kb_file in ["failure_ml.pt", "qwen_reranker.pt"] {
        managed_sources.push((kb_file, kb_dir.join(kb_file)));
    }

    let copy_res: Result<(), EngineError> = (|| {
        for (fname, src) in &managed_sources {
            if src.is_file() {
                fs::copy(src, staging_dir.join(fname))?;
            }
        }
        fs::rename(&staging_dir, &snap_dir)?;
        Ok(())
    })();
    if let Err(err) = copy_res {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(err);
    }

    let mut removed_files = Vec::new();
    let remove_res: Result<(), EngineError> = (|| {
        for (fname, active_path) in &managed_sources {
            if active_path.is_file() {
                fs::remove_file(active_path)?;
                removed_files.push((*fname).to_string());
            }
        }
        let produce_state = data_dir.join("lora_produce_state.json");
        if produce_state.is_file() {
            fs::remove_file(&produce_state)?;
            removed_files.push("lora_produce_state.json".to_string());
        }
        Ok(())
    })();

    if let Err(err) = remove_res {
        // Restore active user files from the completed snapshot so no partial state remains.
        let mut tmp_files = Vec::new();
        for (fname, active_path) in &managed_sources {
            let bkp_src = snap_dir.join(fname);
            if bkp_src.is_file() && !active_path.exists() {
                let _ = atomic_copy_replace(&bkp_src, active_path, &mut tmp_files, &mut |s, d| {
                    fs::rename(s, d)
                });
            }
        }
        for tp in tmp_files {
            if tp.exists() {
                let _ = fs::remove_file(tp);
            }
        }
        return Err(err);
    }

    let db_path = v3_db_path(data_dir);
    let con = open_v3_db(&db_path)?;
    let now = system_time_secs(SystemTime::now());
    let rid = sha1_parts(&["reset_to_base", &snap_name, &format!("{now:.6}")]);
    let metrics = json!({
        "backup": snap_name,
        "restored": "base_suite",
    })
    .to_string();
    con.execute(
        "INSERT INTO retrain_history(id, created_at, status, metrics_json, snapshot_dir)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![rid, now, "reset_to_base", metrics, snap_name],
    )
    .map_err(|e| EngineError::Db(e.to_string()))?;

    Ok(ResetToBaseResult {
        status: "reset_to_base".to_string(),
        snapshot: snap_name,
        removed_files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use comfy_core::types::{ImageInfo, ImageMetadata};

    #[test]
    fn sha1_and_vocab_hash_match_rfc3174_and_python_store() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );

        let raw = "masterpiece, best quality, <lora:my_style:0.8>, (smile:1.2), reze \\(chainsaw man\\), ((aqua_hair)), marsha \\(reverse:1999\\)\nBREAK\noutdoors, smile";
        let cleaned = clean_raw_prompt(raw);
        assert!(cleaned.contains(&"reze (chainsaw man)".to_string()));
        assert!(cleaned.contains(&"marsha (reverse:1999)".to_string()));
        assert!(cleaned.contains(&"aqua hair".to_string()));
        assert_eq!(cleaned.iter().filter(|t| *t == "smile").count(), 1);
        assert!(!cleaned.iter().any(|t| t.contains("lora:")));

        let vocab_set: HashSet<String> = [
            "smile",
            "aqua hair",
            "outdoors",
            "reze (chainsaw man)",
            "dress",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let t1: Vec<String> = [
            "1girl",
            "solo",
            "reze (chainsaw man)",
            "outdoors",
            "smile",
            "aqua hair",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let mut t2 = cleaned.clone();
        t2.push("masterpiece".to_string());
        t2.push("unknown_artist".to_string());

        let h1 = vocab_hash_of("solo", &t1, &vocab_set);
        let h2 = vocab_hash_of("solo", &t2, &vocab_set);
        assert_eq!(h1, h2);
        // Exact match with sha1("solo\x1faqua hair,outdoors,reze (chainsaw man),smile")
        assert_eq!(
            h1,
            sha1_hex(b"solo\x1faqua hair,outdoors,reze (chainsaw man),smile")
        );
    }

    #[test]
    fn discover_folders_and_mark_sorted_folder_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("output");
        let f_auto = out.join("auto screening").join("v3auto").join("2026-11-29");
        fs::create_dir_all(f_auto.join("_Keep")).unwrap();
        fs::create_dir_all(f_auto.join("_Trash")).unwrap();
        fs::write(f_auto.join("a.png"), b"png").unwrap();
        fs::write(f_auto.join("_Keep").join("b.png"), b"png").unwrap();
        fs::write(f_auto.join("_Trash").join("c.png"), b"png").unwrap();
        // Excluded top-level directory should be ignored.
        fs::create_dir_all(out.join("_Keep")).unwrap();
        fs::write(out.join("_Keep").join("ignored.png"), b"png").unwrap();

        let db_path = dir.path().join("v3.sqlite");
        let con = open_v3_db(&db_path).unwrap();

        let folders = discover_folders(&con, &out).unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].label, "v3auto/2026-11-29");
        assert_eq!(folders[0].n_root, 1);
        assert_eq!(folders[0].n_keep, 1);
        assert_eq!(folders[0].n_trash, 1);
        assert!(!folders[0].done);

        let marked = mark_sorted_folder(&con, &out, &f_auto, true).unwrap();
        assert!(marked.done);
        assert_eq!(marked.n_keep, 1);
        let folders_after = discover_folders(&con, &out).unwrap();
        assert!(folders_after[0].done);

        let unmarked = mark_sorted_folder(&con, &out, &f_auto, false).unwrap();
        assert!(!unmarked.done);
        assert!(!discover_folders(&con, &out).unwrap()[0].done);
    }

    #[test]
    fn read_comfyview_prompts_reads_v3_and_v2_dbs() {
        let dir = tempfile::tempdir().unwrap();

        // 1. `.image_manager_v3.db` via `comfy_core::db::DB`
        let v3_db_file = dir.path().join(".image_manager_v3.db");
        {
            let mut db = DB::open(&v3_db_file).unwrap();
            let info = ImageInfo {
                path: r"E:\out\v3\img1.png".into(),
                name: "img1.png".into(),
                mtime: 100,
                size: 1024,
            };
            let meta = ImageMetadata {
                prompt: Some("1girl, solo, smile, blue_hair, outdoors".into()),
                ..Default::default()
            };
            db.insert_image(&info, &meta).unwrap();
        }
        let map_v3 = read_comfyview_prompts(Some(&v3_db_file), None).unwrap();
        let tags = map_v3.get("e:/out/v3/img1.png").unwrap();
        assert!(tags.contains(&"blue hair".to_string()));
        assert!(tags.contains(&"outdoors".to_string()));

        // 2. Legacy `.image_manager_v2.db` fallback
        let v2_db_file = dir.path().join(".image_manager_v2.db");
        {
            let con = Connection::open(&v2_db_file).unwrap();
            con.execute(
                "CREATE TABLE images (path TEXT PRIMARY KEY, prompt TEXT)",
                [],
            )
            .unwrap();
            con.execute(
                "INSERT INTO images (path, prompt) VALUES (?1, ?2)",
                params![
                    r"E:\out\v2\img2.png",
                    "1girl, solo, classroom, dress, smile"
                ],
            )
            .unwrap();
        }
        let map_v2 = read_comfyview_prompts(Some(&v2_db_file), None).unwrap();
        assert!(map_v2.contains_key("e:/out/v2/img2.png"));
    }

    #[test]
    fn rollback_snapshot_rejects_traversal_removes_orphans_and_recovers_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("v3_data");
        let suite = suite_dir(&data_dir);
        let snap = suite.join("prev_20261104_0958");
        let kb_dir = dir.path().join("kb");
        fs::create_dir_all(&snap).unwrap();
        fs::create_dir_all(&kb_dir).unwrap();

        // Active suite has newer files absent from the older snapshot.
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

        // Reject traversal & non-prev names.
        assert!(rollback_snapshot(&data_dir, &kb_dir, "../escape").is_err());
        assert!(rollback_snapshot(&data_dir, &kb_dir, "prev_foo/bar").is_err());
        assert!(rollback_snapshot(&data_dir, &kb_dir, "not_prev").is_err());
        assert!(rollback_snapshot(&data_dir, &kb_dir, "prev_1.").is_err());
        assert!(rollback_snapshot(&data_dir, &kb_dir, "prev_1 ").is_err());
        assert!(rollback_snapshot(&data_dir, &kb_dir, " prev_1").is_err());

        // Simulate mid-swap failure on 2nd rename -> must restore original active state.
        let mut calls = 0usize;
        let err =
            rollback_snapshot_with_replace(&data_dir, &kb_dir, "prev_20261104_0958", |s, d| {
                calls += 1;
                if calls == 2 {
                    return Err(std::io::Error::other("simulated disk failure"));
                }
                fs::rename(s, d)
            })
            .unwrap_err();
        assert!(err.to_string().contains("simulated disk failure"));
        assert_eq!(
            fs::read_to_string(suite.join("best.pt")).unwrap(),
            "new_best"
        );
        assert!(suite.join("policy.json").exists());
        assert!(kb_dir.join("qwen_reranker.pt").exists());

        // Clean rollback succeeds and deletes orphan newer-only files.
        let res = rollback_snapshot(&data_dir, &kb_dir, "prev_20261104_0958").unwrap();
        assert_eq!(res.status, "rolled_back");
        assert_eq!(res.restored, "prev_20261104_0958");
        assert!(suite.join(&res.backup).is_dir());
        assert_eq!(
            fs::read_to_string(suite.join("best.pt")).unwrap(),
            "old_best"
        );
        assert!(!suite.join("policy.json").exists());
        assert!(!suite.join("lora_fail.pt").exists());
        assert!(!suite.join("active_meta.json").exists());
        assert!(!kb_dir.join("failure_ml.pt").exists());
        assert!(!kb_dir.join("qwen_reranker.pt").exists());
    }

    #[test]
    fn rollback_snapshot_rejects_trailing_dot_and_whitespace_even_when_target_exists() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("v3_data");
        let suite = suite_dir(&data_dir);
        let snap = suite.join("prev_1");
        let kb_dir = dir.path().join("kb");
        fs::create_dir_all(&snap).unwrap();
        fs::create_dir_all(&kb_dir).unwrap();
        fs::write(snap.join("best.pt"), "old_best").unwrap();

        assert!(rollback_snapshot(&data_dir, &kb_dir, "prev_1.").is_err());
        assert!(rollback_snapshot(&data_dir, &kb_dir, "prev_1 ").is_err());
        assert!(rollback_snapshot(&data_dir, &kb_dir, " prev_1").is_err());
    }

    #[test]
    fn record_postprocessed_prompts_syncs_vocab_hash_for_weighted_camera_tags() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("v3_data");
        let suite = suite_dir(&data_dir);
        fs::create_dir_all(&suite).unwrap();

        // Missing corpus.json returns Ok(0) gracefully.
        let prompt = "1girl, solo, close-up, (from above:1.5), (from side:0.75), smile, film grain";
        assert_eq!(
            record_postprocessed_prompts(&data_dir, &[prompt.to_string()], &[]).unwrap(),
            0
        );

        fs::write(
            suite.join("corpus.json"),
            r#"{"vocab":["<pad>","1girl","solo","close-up","from above","from side","smile","film grain"]}"#,
        )
        .unwrap();

        let meta = vec![json!({
            "arm": "explore_novel",
            "w_ts": 0.4,
            "w_keep": 0.6,
            "w_fail": 0.6,
            "novel_bonus": 2.4,
            "character_lock": "hatsune miku"
        })];
        let written =
            record_postprocessed_prompts(&data_dir, &[prompt.to_string()], &meta).unwrap();
        assert_eq!(written, 1);

        let vocab_set = load_suite_vocab_set(&data_dir).unwrap();
        let expected_vh = vocab_hash_of("solo", &clean_raw_prompt(prompt), &vocab_set);

        let con = open_v3_db(&v3_db_path(&data_dir)).unwrap();
        let (vh, arm, cast, char_lock): (String, String, String, Option<String>) = con
            .query_row(
                "SELECT vocab_hash, arm, \"cast\", character_lock FROM generated_prompt",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(vh, expected_vh);
        assert_eq!(arm, "explore_novel");
        assert_eq!(cast, "solo");
        assert_eq!(char_lock.as_deref(), Some("hatsune miku"));
    }

    #[test]
    fn resolve_active_suite_dir_and_retrain_status_fallback_to_readonly_base_suite() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("app_data");
        let data_dir = dir.path().join("v3_data");
        let exe_dir = dir.path().join("install_exe");
        let tools_dir = dir.path().join("tools");
        let output_root = dir.path().join("output");

        let explicit_base = dir.path().join("explicit_base_suite");
        let exe_ai_base = exe_dir.join("ai-composer").join("base_suite");
        let exe_base = exe_dir.join("base_suite");
        let app_ai_base = app_data.join("ai-composer").join("base_suite");
        let tools_base = tools_dir.join("v3").join("base_suite");

        let seed_base = |p: &Path| {
            fs::create_dir_all(p).unwrap();
            fs::write(p.join("best.pt"), b"base_weights").unwrap();
            fs::write(
                p.join("corpus.json"),
                r#"{"vocab":["<pad>","1girl","solo","smile"],"corpus":[]}"#,
            )
            .unwrap();
            fs::write(
                p.join("policy.json"),
                r#"{"exploit":{"w_ts":0.0,"w_keep":0.0,"w_fail":0.0,"w_ml_step":0.0,"novel_bonus":0.0},"explore_arms":{},"arm_stats":{}}"#,
            )
            .unwrap();
            fs::write(
                p.join("active_meta.json"),
                r#"{"mode":"base","schema_version":1,"label":"Danbooru Base (Taste-Free)"}"#,
            )
            .unwrap();
        };

        for cand in [
            &explicit_base,
            &exe_ai_base,
            &exe_base,
            &app_ai_base,
            &tools_base,
        ] {
            seed_base(cand);
        }

        // Fallback precedence when user suite is absent
        assert_eq!(
            resolve_active_suite_dir(
                &data_dir,
                Some(&explicit_base),
                Some(&exe_dir),
                Some(&app_data),
                Some(&tools_dir),
            ),
            Some((explicit_base.clone(), SuiteSource::BundledBase))
        );
        assert_eq!(
            resolve_active_suite_dir(
                &data_dir,
                None,
                Some(&exe_dir),
                Some(&app_data),
                Some(&tools_dir),
            ),
            Some((exe_ai_base.clone(), SuiteSource::BundledBase))
        );
        fs::remove_dir_all(&exe_ai_base).unwrap();
        assert_eq!(
            resolve_active_suite_dir(
                &data_dir,
                None,
                Some(&exe_dir),
                Some(&app_data),
                Some(&tools_dir),
            ),
            Some((exe_base.clone(), SuiteSource::BundledBase))
        );
        fs::remove_dir_all(&exe_base).unwrap();
        assert_eq!(
            resolve_active_suite_dir(
                &data_dir,
                None,
                Some(&exe_dir),
                Some(&app_data),
                Some(&tools_dir),
            ),
            Some((app_ai_base.clone(), SuiteSource::BundledBase))
        );
        fs::remove_dir_all(&app_ai_base).unwrap();
        assert_eq!(
            resolve_active_suite_dir(
                &data_dir,
                None,
                Some(&exe_dir),
                Some(&app_data),
                Some(&tools_dir),
            ),
            Some((tools_base.clone(), SuiteSource::BundledBase))
        );

        // Retrain status reads Base Mode metadata and zeroed policy without mutating base_suite
        let st =
            get_retrain_status_with_base(&data_dir, &output_root, Some(&explicit_base)).unwrap();
        assert_eq!(st.active_model.mode.as_deref(), Some("base"));
        assert_eq!(
            st.active_model.label.as_deref(),
            Some("Danbooru Base (Taste-Free)")
        );
        assert_eq!(st.policy.exploit.w_ts, 0.0);
        assert_eq!(st.policy.exploit.w_keep, 0.0);
        assert_eq!(st.policy.exploit.w_fail, 0.0);
        assert_eq!(st.policy.exploit.w_ml_step, 0.0);
        assert_eq!(st.policy.exploit.novel_bonus, 0.0);
        assert!(st.policy.explore_arms.is_empty());
        assert!(st.policy.arm_stats.is_empty());
        assert!(st.snapshots.is_empty());

        // User suite takes precedence once populated
        let user_suite = suite_dir(&data_dir);
        fs::create_dir_all(&user_suite).unwrap();
        fs::write(user_suite.join("best.pt"), b"user_weights").unwrap();
        fs::write(user_suite.join("corpus.json"), r#"{"vocab":["1girl"]}"#).unwrap();
        fs::write(
            user_suite.join("active_meta.json"),
            r#"{"mode":"personalized","at":"2026-12-11 10:00","loras":["keep"]}"#,
        )
        .unwrap();
        assert_eq!(
            resolve_active_suite_dir(
                &data_dir,
                Some(&explicit_base),
                Some(&exe_dir),
                Some(&app_data),
                Some(&tools_dir),
            ),
            Some((user_suite, SuiteSource::UserPersonalized))
        );
        let st_user =
            get_retrain_status_with_base(&data_dir, &output_root, Some(&explicit_base)).unwrap();
        assert_eq!(st_user.active_model.mode.as_deref(), Some("personalized"));
        assert_eq!(st_user.active_model.at.as_deref(), Some("2026-12-11 10:00"));
    }

    fn test_crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                if crc & 1 != 0 {
                    crc = (crc >> 1) ^ 0xEDB8_8320;
                } else {
                    crc >>= 1;
                }
            }
        }
        !crc
    }

    fn make_png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + data.len());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let mut crc_in = Vec::with_capacity(4 + data.len());
        crc_in.extend_from_slice(kind);
        crc_in.extend_from_slice(data);
        out.extend_from_slice(&test_crc32(&crc_in).to_be_bytes());
        out
    }

    fn make_minimal_png_with_text(keyword: &str, value: &str) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
        // 1x1 RGB IHDR
        out.extend_from_slice(&make_png_chunk(
            b"IHDR",
            &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0],
        ));
        let mut text_data = Vec::new();
        text_data.extend_from_slice(keyword.as_bytes());
        text_data.push(0);
        text_data.extend_from_slice(value.as_bytes());
        out.extend_from_slice(&make_png_chunk(b"tEXt", &text_data));
        // Minimal zlib stream for 1x1 RGB row [0, 0, 0, 0]
        let idat_payload = [
            0x78, 0x01, 0x63, 0x60, 0x60, 0x60, 0x00, 0x00, 0x00, 0x05, 0x00, 0x01,
        ];
        out.extend_from_slice(&make_png_chunk(b"IDAT", &idat_payload));
        out.extend_from_slice(&make_png_chunk(b"IEND", &[]));
        out
    }

    #[test]
    fn comfy_output_dir_never_falls_back_to_hardcoded_author_drive() {
        let resolved = comfy_output_dir(None);
        let lower = resolved.to_string_lossy().to_ascii_lowercase();
        assert!(
            !lower.contains("comfyui_windows_portable_nvidia"),
            "comfy_output_dir must never return hardcoded author drive: {lower}"
        );
        if std::env::var("COMFYVIEW_COMFY_OUTPUT")
            .unwrap_or_default()
            .trim()
            .is_empty()
            && std::env::var("COMFYVIEW_OUTPUT_DIR")
                .unwrap_or_default()
                .trim()
                .is_empty()
        {
            assert!(resolved.as_os_str().is_empty());
        }
    }

    #[test]
    fn discover_folders_multi_supports_authorized_roots_direct_curated_root_and_multi_format_images(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let train_root = dir.path().join("training_root");
        let batch_a = train_root.join("batch_a");
        fs::create_dir_all(batch_a.join("_Keep")).unwrap();
        fs::create_dir_all(batch_a.join("_Trash")).unwrap();
        fs::write(batch_a.join("pass1.png"), b"png").unwrap();
        fs::write(batch_a.join("_Keep").join("keep1.webp"), b"webp").unwrap();
        fs::write(batch_a.join("_Trash").join("trash1.jpg"), b"jpg").unwrap();
        fs::write(batch_a.join("_Trash").join("trash2.JPEG"), b"jpeg").unwrap();
        fs::write(batch_a.join("_Trash").join("notes.txt"), b"ignore").unwrap();

        // Authorized library folder that directly contains _Keep/_Trash (no child subfolder)
        let auth_root = dir.path().join("AuthorizedLibrary");
        fs::create_dir_all(auth_root.join("_Keep")).unwrap();
        fs::create_dir_all(auth_root.join("_Trash")).unwrap();
        fs::write(auth_root.join("root_pass.jpeg"), b"jpeg").unwrap();
        fs::write(auth_root.join("_Keep").join("fav.WebP"), b"webp").unwrap();
        fs::write(auth_root.join("_Trash").join("bad.PNG"), b"png").unwrap();

        let con = open_v3_db(&dir.path().join("v3.sqlite")).unwrap();
        let roots = vec![
            train_root.clone(),
            auth_root.clone(),
            // Duplicate with trailing slash / case variation must deduplicate cleanly
            PathBuf::from(auth_root.to_string_lossy().to_uppercase()),
        ];

        let folders = discover_folders_multi(&con, &roots).unwrap();
        assert_eq!(
            folders.len(),
            2,
            "expected batch_a + direct auth_root: {folders:?}"
        );

        let f_batch = folders
            .iter()
            .find(|f| f.label == "batch_a")
            .expect("batch_a discovered");
        assert_eq!(f_batch.n_root, 1);
        assert_eq!(f_batch.n_keep, 1);
        assert_eq!(f_batch.n_trash, 2);

        let f_auth = folders
            .iter()
            .find(|f| f.path.eq_ignore_ascii_case(&norm_path_str(&auth_root)))
            .expect("direct curated auth_root discovered");
        assert_eq!(f_auth.n_root, 1);
        assert_eq!(f_auth.n_keep, 1);
        assert_eq!(f_auth.n_trash, 1);

        let marked = mark_sorted_folder_multi(&con, &roots, &auth_root, true).unwrap();
        assert!(marked.done);
        assert_eq!(marked.n_keep, 1);
        assert_eq!(marked.n_trash, 1);
        assert_eq!(marked.n_root, 1);
    }

    #[test]
    fn collect_curated_prompts_reads_v3_db_and_falls_back_to_disk_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("curated_root");
        let batch = root.join("round_1");
        fs::create_dir_all(batch.join("_Keep")).unwrap();
        fs::create_dir_all(batch.join("_Trash")).unwrap();

        // 1. Indexed in `.image_manager_v3.db` under pre-move root path, moved to `_Keep`
        let moved_keep = batch.join("_Keep").join("indexed_moved.webp");
        fs::write(&moved_keep, b"not-parsed-from-disk").unwrap();
        let v3_db_file = dir.path().join(".image_manager_v3.db");
        {
            let mut db = DB::open(&v3_db_file).unwrap();
            let pre_move = batch.join("indexed_moved.webp");
            let info = ImageInfo {
                path: pre_move.to_string_lossy().into_owned(),
                name: "indexed_moved.webp".into(),
                mtime: 100,
                size: 20,
            };
            let meta = ImageMetadata {
                prompt: Some("1girl, solo, silver_hair, classroom, smile, dress".into()),
                ..Default::default()
            };
            db.insert_image(&info, &meta).unwrap();
        }

        // 2. Unindexed PNG on disk with A1111 `parameters` chunk in `_Keep`
        let disk_a1111 = batch.join("_Keep").join("unindexed_a1111.png");
        fs::write(
            &disk_a1111,
            make_minimal_png_with_text(
                "parameters",
                "1girl, solo, blue_eyes, outdoors, hat, long_hair\nNegative prompt: lowres\nSteps: 20",
            ),
        )
        .unwrap();

        // 3. Unindexed PNG on disk with ComfyUI JSON `prompt` chunk in `_Trash`
        let disk_comfy = batch.join("_Trash").join("unindexed_comfy.png");
        let comfy_json = json!({
            "6": {"class_type": "CLIPTextEncode", "inputs": {"text": "1girl, solo, dark_room, blur, indoors, frown"}},
            "3": {"class_type": "KSampler", "inputs": {"positive": ["6", 0]}}
        })
        .to_string();
        fs::write(
            &disk_comfy,
            make_minimal_png_with_text("prompt", &comfy_json),
        )
        .unwrap();

        let con = open_v3_db(&dir.path().join("v3.sqlite")).unwrap();
        mark_sorted_folder_multi(&con, std::slice::from_ref(&root), &batch, true).unwrap();

        let prompts = collect_curated_prompts(&con, &[root], Some(&v3_db_file)).unwrap();
        let k1 = normalize_path(&moved_keep.to_string_lossy()).to_lowercase();
        let k2 = normalize_path(&disk_a1111.to_string_lossy()).to_lowercase();
        let k3 = normalize_path(&disk_comfy.to_string_lossy()).to_lowercase();

        assert!(prompts
            .get(&k1)
            .unwrap()
            .contains(&"silver hair".to_string()));
        assert!(prompts.get(&k2).unwrap().contains(&"blue eyes".to_string()));
        assert!(prompts.get(&k3).unwrap().contains(&"dark room".to_string()));
    }

    #[test]
    fn reset_to_base_archives_suite_and_kb_reverts_to_base_and_rolls_back_without_orphan_dir() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("v3_data");
        let kb_dir = dir.path().join("kb");
        let base_suite = dir.path().join("base_suite");
        let output_root = dir.path().join("output");
        let user_suite = suite_dir(&data_dir);

        fs::create_dir_all(&base_suite).unwrap();
        fs::write(base_suite.join("best.pt"), b"base_best").unwrap();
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

        // 1. Rejects when already in pure Base Mode (no personalized user suite active).
        let err_base = reset_to_base(&data_dir, &kb_dir, Some(&base_suite)).unwrap_err();
        assert!(
            err_base
                .to_string()
                .contains("Already using Danbooru Base Model"),
            "unexpected error: {err_base}"
        );

        // Seed active personalized suite + KB checkpoints + produce state + existing snapshot.
        let existing_snap = user_suite.join("prev_20261101_000000");
        fs::create_dir_all(&existing_snap).unwrap();
        fs::write(existing_snap.join("best.pt"), b"older_best").unwrap();
        fs::write(existing_snap.join("corpus.json"), r#"{"v":0}"#).unwrap();
        fs::create_dir_all(&kb_dir).unwrap();

        for (name, val) in [
            ("best.pt", "user_best"),
            ("corpus.json", r#"{"vocab":["1girl"],"v":2}"#),
            ("lora_ts.pt", "user_ts"),
            ("lora_keep.pt", "user_keep"),
            ("lora_fail.pt", "user_fail"),
            ("policy.json", r#"{"exploit":{"w_keep":0.7}}"#),
            (
                "active_meta.json",
                r#"{"mode":"personalized","at":"2026-12-11 10:00","loras":["ts","keep","fail"]}"#,
            ),
        ] {
            fs::write(user_suite.join(name), val).unwrap();
        }
        fs::write(kb_dir.join("failure_ml.pt"), "user_critic").unwrap();
        fs::write(kb_dir.join("qwen_reranker.pt"), "user_reranker").unwrap();
        fs::write(data_dir.join("lora_produce_state.json"), r#"{"recent":[]}"#).unwrap();

        // 2. Rejects when base_suite fallback is missing or incomplete so app never loses its generator.
        let missing_base = dir.path().join("missing_base");
        assert!(reset_to_base(&data_dir, &kb_dir, None).is_err());
        assert!(reset_to_base(&data_dir, &kb_dir, Some(&missing_base)).is_err());
        assert!(user_suite.join("best.pt").is_file());

        // 3. Atomic reset to base archives all user artifacts and reverts immediately to Base Mode.
        let res = reset_to_base(&data_dir, &kb_dir, Some(&base_suite)).unwrap();
        assert_eq!(res.status, "reset_to_base");
        assert!(
            res.snapshot.starts_with("prev_before_reset_"),
            "unexpected snapshot name: {}",
            res.snapshot
        );
        for expected in [
            "corpus.json",
            "best.pt",
            "lora_ts.pt",
            "lora_keep.pt",
            "lora_fail.pt",
            "policy.json",
            "active_meta.json",
            "failure_ml.pt",
            "qwen_reranker.pt",
            "lora_produce_state.json",
        ] {
            assert!(
                res.removed_files.contains(&expected.to_string()),
                "missing {expected} in removed_files: {:?}",
                res.removed_files
            );
        }

        // Active user overrides and produce state are gone, existing prev_* intact, backup complete.
        for name in SUITE_MANAGED {
            assert!(
                !user_suite.join(name).exists(),
                "active suite file should be removed: {name}"
            );
        }
        assert!(!kb_dir.join("failure_ml.pt").exists());
        assert!(!kb_dir.join("qwen_reranker.pt").exists());
        assert!(!data_dir.join("lora_produce_state.json").exists());
        assert!(existing_snap.join("best.pt").is_file());

        let snap_dir = user_suite.join(&res.snapshot);
        assert!(snap_dir.is_dir());
        assert_eq!(
            fs::read_to_string(snap_dir.join("best.pt")).unwrap(),
            "user_best"
        );
        assert_eq!(
            fs::read_to_string(snap_dir.join("lora_keep.pt")).unwrap(),
            "user_keep"
        );
        assert_eq!(
            fs::read_to_string(snap_dir.join("failure_ml.pt")).unwrap(),
            "user_critic"
        );
        assert_eq!(
            fs::read_to_string(snap_dir.join("qwen_reranker.pt")).unwrap(),
            "user_reranker"
        );

        // Status immediately reports Base Mode, history records reset_to_base, snapshot is listed.
        let st_base =
            get_retrain_status_with_base(&data_dir, &output_root, Some(&base_suite)).unwrap();
        assert_eq!(st_base.active_model.mode.as_deref(), Some("base"));
        assert_eq!(
            st_base.active_model.label.as_deref(),
            Some("Danbooru Base (Taste-Free)")
        );
        assert_eq!(st_base.policy.exploit.w_keep, 0.0);
        let listed = st_base
            .snapshots
            .iter()
            .find(|s| s.name == res.snapshot)
            .expect("prev_before_reset_* must appear in snapshots");
        assert!(listed.has_critic);
        assert!(listed.has_reranker);
        assert_eq!(st_base.history[0].status, "reset_to_base");
        assert_eq!(
            st_base.history[0].snapshot_dir.as_deref(),
            Some(res.snapshot.as_str())
        );
        assert_eq!(st_base.history[0].metrics["backup"], json!(res.snapshot));
        assert_eq!(st_base.history[0].metrics["restored"], json!("base_suite"));

        // 4. Rolling back prev_before_reset_* from pure Base Mode skips empty prev_before_rollback_* dir.
        let rb = rollback_snapshot(&data_dir, &kb_dir, &res.snapshot).unwrap();
        assert_eq!(rb.status, "rolled_back");
        assert_eq!(rb.restored, res.snapshot);
        assert!(
            rb.backup.is_empty(),
            "rollback from Base Mode must not create an empty backup dir, got: {}",
            rb.backup
        );
        let orphan_rollbacks: Vec<_> = fs::read_dir(&user_suite)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("prev_before_rollback_")
            })
            .collect();
        assert!(
            orphan_rollbacks.is_empty(),
            "unexpected orphan prev_before_rollback_* dirs: {orphan_rollbacks:?}"
        );
        assert_eq!(
            fs::read_to_string(user_suite.join("best.pt")).unwrap(),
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
        let st_restored =
            get_retrain_status_with_base(&data_dir, &output_root, Some(&base_suite)).unwrap();
        assert_eq!(
            st_restored.active_model.mode.as_deref(),
            Some("personalized")
        );
        assert_eq!(
            st_restored.active_model.at.as_deref(),
            Some("2026-12-11 10:00")
        );
    }
}
