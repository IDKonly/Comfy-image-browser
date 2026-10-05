//! Booru tag dictionary — what a tag *is*, so the Workshop filter can drop tags by
//! kind instead of by spelling.
//!
//! The source is the tag data shipped with
//! [a1111-sd-webui-tagcomplete](https://github.com/DominikDoom/a1111-sd-webui-tagcomplete):
//! `danbooru.csv`, one row per tag as `name,category,post_count,"alias,alias"`, with
//! category `0` general, `1` artist, `3` copyright, `4` character, `5` meta.
//!
//! Why this exists: the hand-maintained `default_exact_exclusion.txt` had grown to 1135
//! entries, 56% of which were character names — a list that can only ever be completed
//! by adding every new character by hand, dataset after dataset. Category `4` says the
//! same thing in one rule and keeps saying it for characters nobody has drawn yet.
//!
//! The dictionary is a snapshot, so it is deliberately *inert when absent*: with no CSV
//! installed every rule here is a no-op and the filter behaves exactly as it did before.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use tauri::Manager;

use super::facets::{self, facet_of};
use super::identity::{all_group_ids, identity_group_of, GROUPS};

pub const DANBOORU_CSV_URL: &str =
    "https://raw.githubusercontent.com/DominikDoom/a1111-sd-webui-tagcomplete/main/tags/danbooru.csv";

/// What kind of thing a tag names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TagCategory {
    /// Describes the picture — the tags a wildcard is made of.
    General,
    Artist,
    Copyright,
    Character,
    /// Danbooru category 5: `highres`, `absurdres`, `official art`.
    Meta,
    /// Quality words and render directives — `masterpiece`, `8k uhd`, `score_9`. Not a
    /// booru category; see [`QUALITY_TAGS`].
    Quality,
    /// Generator syntax rather than a tag: `<lora:x:1>`, `(abs:0.8)`.
    Syntax,
    /// Not in the dictionary. Typos, LoRA trigger words, and tags newer than the
    /// snapshot all land here.
    Unknown,
}

impl TagCategory {
    fn from_danbooru(code: u8) -> Self {
        match code {
            1 => TagCategory::Artist,
            3 => TagCategory::Copyright,
            4 => TagCategory::Character,
            5 => TagCategory::Meta,
            _ => TagCategory::General,
        }
    }

    /// The id the filter's `drop_categories` list uses for this category.
    pub fn rule_id(self) -> &'static str {
        match self {
            TagCategory::General => "general",
            TagCategory::Artist => "artist",
            TagCategory::Copyright => "copyright",
            TagCategory::Character => "character",
            TagCategory::Meta => "meta",
            TagCategory::Quality => "quality",
            TagCategory::Syntax => "syntax",
            TagCategory::Unknown => "unknown",
        }
    }
}

/// Quality words and render directives.
///
/// These are not booru tags — most are absent from `danbooru.csv` entirely, and the few
/// that are present (`realistic`) are filed as ordinary descriptions. They steer the
/// sampler rather than describe the picture, so they are judged *before* the CSV lookup.
///
/// Seeded from tagcomplete's `extra-quality-tags.csv`, the directive list this project
/// already uses in `tools/tipo-dataset/taglists.py`, and the entries observed in the
/// hand-built exclusion list.
pub const QUALITY_TAGS: &[&str] = &[
    // tagcomplete extra-quality-tags.csv
    "masterpiece", "best quality", "high quality", "normal quality", "low quality",
    "worst quality",
    // scoring / aesthetic vocabularies
    "amazing quality", "great quality", "good quality", "bad quality", "very aesthetic",
    "aesthetic", "score 9", "score 8", "score 7", "score 6", "score 5", "score 4",
    "score 3", "score 2", "score 1", "score 9 up", "score 8 up", "score 7 up",
    "score 6 up", "score 5 up", "score 4 up",
    // recency buckets used by NAI-style models
    "newest", "recent", "mid", "early", "oldest",
    // Aesthetic vocabularies some checkpoints invent. The resolution family — `absurdres`,
    // `highres`, `lowres` — is deliberately absent: danbooru already categorises those as
    // Meta, and shadowing a real dictionary entry here would make the dictionary less
    // faithful without dropping anything the Meta rule does not already drop.
    "very awa", "very displeasing", "displeasing",
    // render directives
    "8k uhd", "4k", "8k", "uhd", "high resolution", "ultra detailed", "ultra-detailed",
    "hyper detailed", "hyper-detailed", "highly detailed", "extremely detailed",
    "extremely detailed cg", "detailed", "intricate details", "ambient occlusion",
    "no lineart", "deformed", "raw photo", "photorealistic", "realistic",
    "cinematic lighting", "professional lighting", "best shadow", "depth of field:0",
    // dataset-source markers
    "source pony", "source anime", "source furry", "source cartoon",
    "rating:safe", "rating:general", "rating:sensitive", "rating:questionable",
    "rating:explicit",
];

/// What the dictionary makes of one tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Judgement {
    pub category: TagCategory,
    /// Danbooru post count, or 0 when the tag has no CSV row.
    pub count: u32,
    /// Whether this came from a CSV row rather than a heuristic. Only rows carry a
    /// meaningful `count`, so the rarity rule keys off this.
    pub in_dict: bool,
}

/// One tag's dictionary entry.
#[derive(Debug, Clone, Copy)]
pub struct TagEntry {
    pub category: TagCategory,
    /// Danbooru post count — how well-established the tag is.
    pub count: u32,
}

pub struct TagDict {
    entries: HashMap<String, TagEntry>,
    /// alias → canonical name, so `blond` resolves through `blonde hair`.
    aliases: HashMap<String, String>,
    /// Every string that appears as the trailing `(...)` of a character tag, plus every
    /// copyright name. Used to recognise character tags newer than the snapshot.
    franchises: HashSet<String>,
    quality: HashSet<&'static str>,
}

/// Whether `open`/`close` at the two ends of `s` are each other's partner.
///
/// `(a) and (b)` starts with `(` and ends with `)` without being wrapped in one pair, so the
/// depth has to return to zero exactly once, at the end. A delimiter written `\(` is an
/// escaped literal — that is how a booru name like `yuuka \(blue archive\)` is spelled — and
/// never counts.
fn is_wrapped(s: &str, open: char, close: char) -> bool {
    let mut depth = 0i32;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            c if c == open => depth += 1,
            c if c == close => {
                depth -= 1;
                if depth == 0 && i + c.len_utf8() != s.len() {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

/// Remove the emphasis a generator UI wraps around a tag, leaving the tag.
///
/// `(tag)` is ×1.1 in ComfyUI and A1111, `((tag))` compounds it, `[tag]` divides, and
/// `(tag:1.2)` states the weight outright. **None of that is part of the tag** — `(bags under
/// eyes)` is the same facial detail as `bags under eyes`, and treating the two as different
/// strings meant the dictionary recognised one and not the other, so an emphasised tag
/// escaped every rule keyed on what it is.
///
/// `{a|b}` is left alone: braces are emphasis in NovelAI but alternation in dynamic prompts,
/// and the alternation reading is the one that must survive here.
fn strip_emphasis(tag: &str) -> &str {
    let mut t = tag.trim();
    loop {
        let inner = [('(', ')'), ('[', ']'), ('{', '}')]
            .iter()
            .find(|(open, close)| {
                t.starts_with(*open)
                    && t.ends_with(*close)
                    && !(*open == '{' && t.contains('|'))
                    && is_wrapped(t, *open, *close)
            })
            .map(|_| t[1..t.len() - 1].trim());
        match inner {
            Some(next) if !next.is_empty() => t = next,
            _ => break,
        }
    }
    // `(tag:1.2)` has become `tag:1.2`. Only a bare number is a weight — `rating:safe` and
    // `hair over one eye` keep whatever follows their colon.
    if let Some((head, weight)) = t.rsplit_once(':') {
        let numeric = !weight.is_empty()
            && weight.chars().all(|c| c.is_ascii_digit() || c == '.');
        if numeric && !head.is_empty() {
            return head.trim();
        }
    }
    t
}

/// Fold a prompt tag into the CSV's spelling: emphasis removed, lowercase, `_` → space,
/// `\(` → `(`, whitespace collapsed.
///
/// Prompt tags arrive escaped, spaced and often emphasised (`(Yuuka \(Blue Archive\))`) while
/// the CSV is underscored and raw (`yuuka_(blue_archive)`); both land on
/// `yuuka (blue archive)`.
pub fn normalize_tag(tag: &str) -> String {
    let tag = strip_emphasis(tag);
    let mut out = String::with_capacity(tag.len());
    let mut last_space = true; // leading whitespace is skipped
    for c in tag.chars() {
        let c = match c {
            '_' => ' ',
            '\\' => continue, // drop the escape, keep the paren it guarded
            c if c.is_whitespace() => ' ',
            c => c,
        };
        if c == ' ' {
            if last_space {
                continue;
            }
            last_space = true;
            out.push(' ');
        } else {
            last_space = false;
            out.extend(c.to_lowercase());
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// `(tag:1.2)` — an A1111 weight, not a tag. `<lora:...>` is handled by
/// [`super::utils::is_prompt_syntax_token`].
fn is_weighted_syntax(tag: &str) -> bool {
    let t = tag.trim();
    if !(t.starts_with('(') && t.ends_with(')')) {
        return false;
    }
    match t[..t.len() - 1].rsplit_once(':') {
        // The tail after the last colon must be a bare number for this to be a weight.
        Some((_, weight)) => {
            !weight.is_empty() && weight.chars().all(|c| c.is_ascii_digit() || c == '.')
        }
        None => false,
    }
}

/// Content of the last top-level `(...)` group, e.g. `blue archive` for
/// `asuna (school uniform) (blue archive)`.
fn trailing_paren_group(tag: &str) -> Option<&str> {
    let inner_end = tag.strip_suffix(')')?.len();
    let open = tag[..inner_end].rfind('(')?;
    let inner = &tag[open + 1..inner_end];
    if inner.is_empty() || inner.contains(')') {
        None
    } else {
        Some(inner)
    }
}

/// Split one CSV line, honouring `"..."` around the alias column.
fn split_csv_line(line: &str) -> Vec<String> {
    let mut fields = Vec::with_capacity(4);
    let mut field = String::new();
    let mut quoted = false;
    for c in line.chars() {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(std::mem::take(&mut field)),
            c => field.push(c),
        }
    }
    fields.push(field);
    fields
}

impl TagDict {
    pub fn parse(csv: &str) -> Self {
        let mut entries: HashMap<String, TagEntry> = HashMap::with_capacity(150_000);
        let mut aliases: HashMap<String, String> = HashMap::with_capacity(32_000);
        let mut franchises: HashSet<String> = HashSet::new();
        // A trailing group is only franchise evidence once several characters share it,
        // so a one-off parenthetical like `(cosplay)` or an artist's handle does not
        // start swallowing tags.
        let mut franchise_hits: HashMap<String, u32> = HashMap::new();

        for line in csv.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let fields = split_csv_line(line);
            if fields.len() < 3 {
                continue;
            }
            let (code, count) = match (fields[1].trim().parse::<u8>(), fields[2].trim().parse::<u32>()) {
                (Ok(c), Ok(n)) => (c, n),
                _ => continue, // header row or malformed line
            };
            let category = TagCategory::from_danbooru(code);
            let name = normalize_tag(&fields[0]);
            if name.is_empty() {
                continue;
            }

            if category == TagCategory::Copyright {
                franchises.insert(name.clone());
            }
            if category == TagCategory::Character {
                if let Some(group) = trailing_paren_group(&name) {
                    *franchise_hits.entry(group.to_string()).or_default() += 1;
                }
            }

            if let Some(raw_aliases) = fields.get(3) {
                for alias in raw_aliases.split(',') {
                    let alias = normalize_tag(alias);
                    // `/lav`-style shorthands are typing aids, never real prompt tags,
                    // but they are harmless here: a prompt would have to contain one
                    // verbatim to resolve through it.
                    if !alias.is_empty() {
                        aliases.entry(alias).or_insert_with(|| name.clone());
                    }
                }
            }

            entries.insert(name, TagEntry { category, count });
        }

        franchises.extend(
            franchise_hits
                .into_iter()
                .filter(|(_, n)| *n >= 3)
                .map(|(group, _)| group),
        );

        TagDict {
            entries,
            aliases,
            franchises,
            quality: QUALITY_TAGS.iter().copied().collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn alias_count(&self) -> usize {
        self.aliases.len()
    }

    /// The dictionary entry for `tag`, resolving one level of alias.
    fn entry(&self, normalized: &str) -> Option<TagEntry> {
        if let Some(e) = self.entries.get(normalized) {
            return Some(*e);
        }
        let canonical = self.aliases.get(normalized)?;
        self.entries.get(canonical).copied()
    }

    /// Category and post count for a raw prompt tag.
    ///
    /// Judgement order: generator syntax, then quality/directive words, then the CSV,
    /// then the franchise heuristic. The heuristic is what keeps this useful as the
    /// snapshot ages — `asuna (school uniform) (blue archive)` is absent from the CSV
    /// but its trailing group names a copyright, so it is read as a character tag. On
    /// the hand-built list it recognised 131 of the 240 entries the CSV had never
    /// heard of.
    pub fn classify(&self, tag: &str) -> Judgement {
        let judge = |category, count, in_dict| Judgement { category, count, in_dict };
        let trimmed = tag.trim();
        if super::utils::is_prompt_syntax_token(trimmed) || is_weighted_syntax(trimmed) {
            return judge(TagCategory::Syntax, 0, false);
        }

        let normalized = normalize_tag(trimmed);
        if self.quality.contains(normalized.as_str()) {
            return judge(TagCategory::Quality, 0, false);
        }
        if let Some(entry) = self.entry(&normalized) {
            return judge(entry.category, entry.count, true);
        }
        if let Some(group) = trailing_paren_group(&normalized) {
            if self.franchises.contains(group) {
                return judge(TagCategory::Character, 0, false);
            }
        }
        judge(TagCategory::Unknown, 0, false)
    }
}

// ---------------------------------------------------------------------------
// Installed copy: location, cache, commands
// ---------------------------------------------------------------------------

lazy_static::lazy_static! {
    /// Parsed dictionary keyed by the file's mtime, so an update through the
    /// download button is picked up without a restart. Roughly 140k entries — parsing
    /// costs well under a second, but a Workshop run would otherwise pay it per call.
    static ref CACHE: Mutex<Option<(u64, Arc<TagDict>)>> = Mutex::new(None);
}

pub fn dict_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let mut path = app.path().app_data_dir().map_err(|e| e.to_string())?;
    path.push("tags");
    path.push("danbooru.csv");
    Ok(path)
}

fn mtime_of(path: &PathBuf) -> Option<u64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(modified.duration_since(UNIX_EPOCH).ok()?.as_secs())
}

/// The installed dictionary, or `None` when nothing is installed.
///
/// Every caller treats `None` as "no dictionary rules apply", which is what makes the
/// whole feature opt-in: before the first download the Workshop filter is byte-for-byte
/// the filter it was.
pub fn load(app: &tauri::AppHandle) -> Option<Arc<TagDict>> {
    let path = dict_path(app).ok()?;
    let mtime = mtime_of(&path)?;

    let mut cache = CACHE.lock().ok()?;
    if let Some((cached_mtime, dict)) = cache.as_ref() {
        if *cached_mtime == mtime {
            return Some(Arc::clone(dict));
        }
    }

    let csv = std::fs::read_to_string(&path).ok()?;
    let dict = Arc::new(TagDict::parse(&csv));
    *cache = Some((mtime, Arc::clone(&dict)));
    Some(dict)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TagDictStatus {
    pub installed: bool,
    pub path: String,
    pub tag_count: usize,
    pub alias_count: usize,
    /// Unix seconds of the installed file's mtime.
    pub updated_at: Option<u64>,
    pub source_url: &'static str,
}

#[tauri::command(async)]
pub fn tag_dict_status(app_handle: tauri::AppHandle) -> Result<TagDictStatus, String> {
    let path = dict_path(&app_handle)?;
    let dict = load(&app_handle);
    Ok(TagDictStatus {
        installed: dict.is_some(),
        path: path.to_string_lossy().to_string(),
        tag_count: dict.as_ref().map_or(0, |d| d.len()),
        alias_count: dict.as_ref().map_or(0, |d| d.alias_count()),
        updated_at: mtime_of(&path),
        source_url: DANBOORU_CSV_URL,
    })
}

/// Fetch `danbooru.csv` (~3.5 MB) into the app data folder, replacing any existing copy.
///
/// A real `async fn`, not `#[tauri::command(async)]` wrapped around a blocking body.
/// Tauri runs the latter *inside* the Tokio runtime, and `reqwest::blocking` refuses to
/// be used from there — in a debug build its `wait::enter()` builds a nested runtime and
/// panics, the command never returns, and the webview reports it as
/// "IPC custom protocol failed … TypeError: Failed to fetch" with no clue as to why.
/// (`twitter.rs` gets away with the blocking client because its command is plain
/// `#[tauri::command]`, which Tauri runs off the runtime.)
///
/// Parsing and installing then go to `spawn_blocking`: validating 140k rows is a second
/// of CPU, and it has no business sitting on an async worker.
#[tauri::command]
pub async fn tag_dict_download(app_handle: tauri::AppHandle) -> Result<TagDictStatus, String> {
    let path = dict_path(&app_handle)?;

    let body = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(180))
        .build()
        .map_err(|e| e.to_string())?
        .get(DANBOORU_CSV_URL)
        .send()
        .await
        .map_err(|e| format!("download failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("download failed: {e}"))?
        .text()
        .await
        .map_err(|e| format!("download failed: {e}"))?;

    let handle = app_handle.clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<TagDictStatus, String> {
        let parent = path
            .parent()
            .ok_or_else(|| "tag dictionary path has no parent".to_string())?;
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;

        // Refuse to install something that is not the CSV we expect, rather than leaving
        // a truncated file that silently classifies everything as unknown.
        let parsed = TagDict::parse(&body).len();
        if parsed < 10_000 {
            return Err(format!(
                "downloaded file parsed to only {parsed} tags — it does not look like danbooru.csv"
            ));
        }

        // Write beside the target then rename, so a failed write cannot destroy the
        // installed copy.
        let temp = path.with_extension("csv.part");
        std::fs::write(&temp, &body).map_err(|e| e.to_string())?;
        std::fs::rename(&temp, &path).map_err(|e| e.to_string())?;

        if let Ok(mut cache) = CACHE.lock() {
            *cache = None;
        }
        tag_dict_status(handle)
    })
    .await
    .map_err(|e| format!("install failed: {e}"))?
}

/// What the dictionary knows about one tag, for the picker's badges and counts.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TagFacts {
    pub tag: String,
    pub category: TagCategory,
    pub count: u32,
    /// Identity group claiming this tag with *every* group enabled, so the UI can show
    /// what each toggle would take. `None` when no group claims it.
    pub identity_group: Option<String>,
    /// Facet family this tag belongs to, regardless of whether that facet is switched
    /// on — the picker counts members per facet from this.
    pub facet: Option<String>,
}

/// One switchable rule, as the UI needs to render it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleOption {
    pub id: String,
    pub label: String,
    pub hint: String,
}

/// Everything the Workshop can switch on, named and described in one place so the UI
/// never hard-codes a rule id that Rust might rename.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleCatalog {
    pub categories: Vec<RuleOption>,
    pub identity_groups: Vec<RuleOption>,
    pub facets: Vec<RuleOption>,
}

const CATEGORY_RULES: &[(&str, &str, &str)] = &[
    ("character", "Character", "Named characters — aris (blue archive), amiya (arknights). Recognised for characters newer than the dictionary too, via the franchise in the trailing parentheses."),
    ("copyright", "Series", "Franchise names — blue archive, touhou, bleach"),
    ("artist", "Artist", "Artist and circle names — wanke, quasarcake"),
    ("meta", "Meta", "Danbooru housekeeping tags — highres, absurdres, official art"),
    ("quality", "Quality", "Quality words and render directives — masterpiece, best quality, 8k uhd, score 9"),
    ("syntax", "Syntax", "Generator syntax rather than tags — <lora:x:1>, (abs:0.8)"),
    ("unknown", "Unknown", "Not in the dictionary at all. Catches typos and LoRA trigger words, but also any genuinely new tag — check the preview before switching this on."),
];

#[tauri::command]
pub fn tag_rule_catalog() -> RuleCatalog {
    RuleCatalog {
        categories: CATEGORY_RULES
            .iter()
            .map(|(id, label, hint)| RuleOption {
                id: (*id).to_string(),
                label: (*label).to_string(),
                hint: (*hint).to_string(),
            })
            .collect(),
        identity_groups: GROUPS
            .iter()
            .map(|g| RuleOption {
                id: g.id.to_string(),
                label: g.label.to_string(),
                hint: g.hint.to_string(),
            })
            .collect(),
        facets: facets::all()
            .iter()
            .map(|f| RuleOption {
                id: f.id.to_string(),
                label: f.label.to_string(),
                hint: f.hint.to_string(),
            })
            .collect(),
    }
}

/// Classify a batch of tags.
///
/// Every field answers what a *run* would do, not what the data could support. With no
/// dictionary installed the category and identity rules cannot fire — `DictRules` needs
/// the dictionary — so each tag reports as plain `general` with no identity group, and
/// every count in the rule UI reads zero, which is exactly right. `facet` is filled in
/// either way: facet matching is pure string work and applies with or without a
/// dictionary.
#[tauri::command(async)]
pub fn tag_dict_classify(app_handle: tauri::AppHandle, tags: Vec<String>) -> Vec<TagFacts> {
    let Some(dict) = load(&app_handle) else {
        return tags
            .into_iter()
            .map(|tag| {
                let facet = facet_of(&normalize_tag(&tag)).map(|f| f.to_string());
                TagFacts {
                    tag,
                    category: TagCategory::General,
                    count: 0,
                    identity_group: None,
                    facet,
                }
            })
            .collect();
    };
    let groups = all_group_ids();
    tags.into_iter()
        .map(|tag| {
            let judgement = dict.classify(&tag);
            let normalized = normalize_tag(&tag);
            let identity_group = identity_group_of(&normalized, &groups).map(|g| g.to_string());
            let facet = facet_of(&normalized).map(|f| f.to_string());
            TagFacts {
                tag,
                category: judgement.category,
                count: judgement.count,
                identity_group,
                facet,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A slice of the real CSV, same shape as the file.
    const SAMPLE: &str = concat!(
        "1girl,0,6008644,\"1girls,sole_female\"\n",
        "highres,5,5256195,\"high_res,high_resolution,hires\"\n",
        "blonde_hair,0,1537942,\"blond,blonde,blondehair\"\n",
        "skirt,0,1557883,\n",
        "blue_archive,3,300000,\n",
        "arknights,3,400000,\n",
        "yuuka_(blue_archive),4,20000,\n",
        "aris_(blue_archive),4,15000,\n",
        "hoshino_(blue_archive),4,18000,\n",
        "amiya_(arknights),4,30000,\n",
        "texas_(arknights),4,25000,\n",
        "ch'en_(arknights),4,22000,\n",
        "wanke,1,50000,\n",
        "obscure_thing,0,3,\n",
    );

    fn dict() -> TagDict {
        TagDict::parse(SAMPLE)
    }

    #[test]
    fn normalizes_prompt_spelling_onto_csv_spelling() {
        assert_eq!(normalize_tag("Yuuka \\(Blue Archive\\)"), "yuuka (blue archive)");
        assert_eq!(normalize_tag("blonde_hair"), "blonde hair");
        assert_eq!(normalize_tag("  long   hair  "), "long hair");
    }

    #[test]
    fn reads_categories_and_counts() {
        let d = dict();
        assert_eq!(d.classify("1girl").category, TagCategory::General);
        assert_eq!(d.classify("1girl").count, 6008644);
        assert_eq!(d.classify("highres").category, TagCategory::Meta);
        assert_eq!(d.classify("blue archive").category, TagCategory::Copyright);
        assert_eq!(d.classify("wanke").category, TagCategory::Artist);
        // The escaped form a real prompt carries.
        assert_eq!(d.classify("yuuka \\(blue archive\\)").category, TagCategory::Character);
    }

    #[test]
    fn resolves_aliases() {
        let d = dict();
        let blond = d.classify("blond");
        assert_eq!(blond.category, TagCategory::General);
        assert_eq!(blond.count, 1537942);
    }

    #[test]
    fn quality_words_beat_the_csv() {
        let d = dict();
        assert_eq!(d.classify("masterpiece").category, TagCategory::Quality);
        assert_eq!(d.classify("8k uhd").category, TagCategory::Quality);
        assert_eq!(d.classify("score 9").category, TagCategory::Quality);
    }

    /// Emphasis is how a generator UI shouts, not part of what it is shouting.
    ///
    /// `(bags under eyes)` is ×1.1 emphasis on a real facial detail. Before this, the two
    /// spellings were different strings, so the dictionary knew one and not the other and an
    /// emphasised tag slipped past every rule keyed on what it is.
    #[test]
    fn emphasis_is_not_part_of_the_tag() {
        assert_eq!(normalize_tag("(bags under eyes)"), "bags under eyes");
        assert_eq!(normalize_tag("((blonde hair))"), "blonde hair");
        assert_eq!(normalize_tag("[smile]"), "smile");
        assert_eq!(normalize_tag("(no lineart:1.5)"), "no lineart");
        assert_eq!(normalize_tag("(deformed:0.6)"), "deformed");
        assert_eq!(normalize_tag("(quasarcake)"), "quasarcake");

        // An emphasised tag is now the same tag as the plain one, everywhere.
        let d = dict();
        assert_eq!(d.classify("(blonde hair)").category, d.classify("blonde hair").category);
        assert_eq!(d.classify("(blonde hair)").count, 1537942);
    }

    #[test]
    fn what_looks_like_emphasis_but_is_not() {
        // A booru name escapes its own parentheses, and they are not a wrapper anyway.
        assert_eq!(normalize_tag(r"yuuka \(blue archive\)"), "yuuka (blue archive)");
        // Two groups side by side are not one wrapper.
        assert_eq!(normalize_tag("(a) and (b)"), "(a) and (b)");
        // A colon tail that is not a number is part of the tag.
        assert_eq!(normalize_tag("rating:safe"), "rating:safe");
        // Braces stay: they mean alternation here, not emphasis.
        assert_eq!(normalize_tag("{red|blue} hair"), "{red|blue} hair");
        // ...but a brace-wrapped single tag is emphasis, as NovelAI writes it.
        assert_eq!(normalize_tag("{smile}"), "smile");
    }

    #[test]
    fn generator_syntax_is_not_a_tag() {
        let d = dict();
        assert_eq!(d.classify("<lora:foo:0.8>").category, TagCategory::Syntax);
        assert_eq!(d.classify("(abs:0.8)").category, TagCategory::Syntax);
        assert_eq!(d.classify("(blonde hair:1.1)").category, TagCategory::Syntax);
        // Parentheses with no weight are ×1.1 emphasis, not syntax and not a category of
        // their own: the tag inside is the tag. `quasarcake` is simply a name this dictionary
        // has never heard of.
        assert_eq!(d.classify("(quasarcake)").category, TagCategory::Unknown);
        // `<3` is a real booru tag, not a syntax token.
        assert_ne!(d.classify("<3").category, TagCategory::Syntax);
    }

    #[test]
    fn franchise_heuristic_catches_characters_newer_than_the_snapshot() {
        let d = dict();
        // Absent from SAMPLE, but `(blue archive)` is a known copyright.
        assert_eq!(
            d.classify("asuna \\(school uniform\\) \\(blue archive\\)").category,
            TagCategory::Character
        );
        // `(arknights)` appears as the trailing group of three character tags, so it is
        // recognised even without its own copyright row.
        let estella = d.classify("estella (arknights)");
        assert_eq!(estella.category, TagCategory::Character);
        // Recognised by heuristic, not by a row — so it carries no post count.
        assert!(!estella.in_dict);
        // An unfamiliar parenthetical is not evidence of anything.
        assert_eq!(d.classify("priestess (cosplay)").category, TagCategory::Unknown);
    }

    #[test]
    fn unknown_stays_unknown() {
        let d = dict();
        assert_eq!(
            d.classify("dokibird"),
            Judgement { category: TagCategory::Unknown, count: 0, in_dict: false }
        );
    }

    #[test]
    fn post_counts_expose_the_long_tail() {
        let d = dict();
        assert_eq!(d.classify("obscure thing").count, 3);
        assert!(d.classify("skirt").count > 1_000_000);
    }

    #[test]
    fn trailing_group_ignores_nested_and_unclosed() {
        assert_eq!(trailing_paren_group("a (b)"), Some("b"));
        assert_eq!(trailing_paren_group("a (b) (c)"), Some("c"));
        assert_eq!(trailing_paren_group("a (b"), None);
        assert_eq!(trailing_paren_group("plain"), None);
    }
}
