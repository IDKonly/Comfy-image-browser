//! Booru tag dictionary — what a tag *is*, so the Workshop filter can drop tags by
//! kind instead of by spelling.
//!
//! Source format: `danbooru.csv`, one row per tag as `name,category,post_count,"alias,alias"`,
//! with category `0` general, `1` artist, `3` copyright, `4` character, `5` meta.
//! Inert when absent: with no CSV installed, every rule here is a no-op.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use super::workshop::facets::{self, facet_of};
use super::workshop::identity::{all_group_ids, identity_group_of, GROUPS};
use super::workshop::utils::is_prompt_syntax_token;

pub const DANBOORU_CSV_URL: &str =
    "https://raw.githubusercontent.com/DominikDoom/a1111-sd-webui-tagcomplete/main/tags/danbooru.csv";

/// What kind of thing a tag names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TagCategory {
    General,
    Artist,
    Copyright,
    Character,
    Meta,
    Quality,
    Syntax,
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
pub const QUALITY_TAGS: &[&str] = &[
    // tagcomplete extra-quality-tags.csv
    "masterpiece",
    "best quality",
    "high quality",
    "normal quality",
    "low quality",
    "worst quality",
    // scoring / aesthetic vocabularies
    "amazing quality",
    "great quality",
    "good quality",
    "bad quality",
    "very aesthetic",
    "aesthetic",
    "score 9",
    "score 8",
    "score 7",
    "score 6",
    "score 5",
    "score 4",
    "score 3",
    "score 2",
    "score 1",
    "score 9 up",
    "score 8 up",
    "score 7 up",
    "score 6 up",
    "score 5 up",
    "score 4 up",
    // recency buckets used by NAI-style models
    "newest",
    "recent",
    "mid",
    "early",
    "oldest",
    "very awa",
    "very displeasing",
    "displeasing",
    // render directives
    "8k uhd",
    "4k",
    "8k",
    "uhd",
    "high resolution",
    "ultra detailed",
    "ultra-detailed",
    "hyper detailed",
    "hyper-detailed",
    "highly detailed",
    "extremely detailed",
    "extremely detailed cg",
    "detailed",
    "intricate details",
    "ambient occlusion",
    "no lineart",
    "deformed",
    "raw photo",
    "photorealistic",
    "realistic",
    "cinematic lighting",
    "professional lighting",
    "best shadow",
    "depth of field:0",
    // dataset-source markers
    "source pony",
    "source anime",
    "source furry",
    "source cartoon",
    "rating:safe",
    "rating:general",
    "rating:sensitive",
    "rating:questionable",
    "rating:explicit",
];

/// What the dictionary makes of one tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Judgement {
    pub category: TagCategory,
    pub count: u32,
    pub in_dict: bool,
}

/// One tag's dictionary entry.
#[derive(Debug, Clone, Copy)]
pub struct TagEntry {
    pub category: TagCategory,
    pub count: u32,
}

pub struct TagDict {
    entries: HashMap<String, TagEntry>,
    aliases: HashMap<String, String>,
    franchises: HashSet<String>,
    quality: HashSet<&'static str>,
}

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
    if let Some((head, weight)) = t.rsplit_once(':') {
        let numeric = !weight.is_empty() && weight.chars().all(|c| c.is_ascii_digit() || c == '.');
        if numeric && !head.is_empty() {
            return head.trim();
        }
    }
    t
}

/// Fold a prompt tag into the CSV's spelling: emphasis removed, lowercase, `_` → space,
/// `\(` → `(`, whitespace collapsed.
pub fn normalize_tag(tag: &str) -> String {
    let tag = strip_emphasis(tag);
    let mut out = String::with_capacity(tag.len());
    let mut last_space = true;
    for c in tag.chars() {
        let c = match c {
            '_' => ' ',
            '\\' => continue,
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

fn is_weighted_syntax(tag: &str) -> bool {
    let t = tag.trim();
    if !(t.starts_with('(') && t.ends_with(')')) {
        return false;
    }
    match t[..t.len() - 1].rsplit_once(':') {
        Some((_, weight)) => {
            !weight.is_empty() && weight.chars().all(|c| c.is_ascii_digit() || c == '.')
        }
        None => false,
    }
}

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
        let mut franchise_hits: HashMap<String, u32> = HashMap::new();

        for line in csv.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let fields = split_csv_line(line);
            if fields.len() < 3 {
                continue;
            }
            let (code, count) = match (
                fields[1].trim().parse::<u8>(),
                fields[2].trim().parse::<u32>(),
            ) {
                (Ok(c), Ok(n)) => (c, n),
                _ => continue,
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

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn alias_count(&self) -> usize {
        self.aliases.len()
    }

    fn entry(&self, normalized: &str) -> Option<TagEntry> {
        if let Some(e) = self.entries.get(normalized) {
            return Some(*e);
        }
        let canonical = self.aliases.get(normalized)?;
        self.entries.get(canonical).copied()
    }

    pub fn classify(&self, tag: &str) -> Judgement {
        let judge = |category, count, in_dict| Judgement {
            category,
            count,
            in_dict,
        };
        let trimmed = tag.trim();
        if is_prompt_syntax_token(trimmed) || is_weighted_syntax(trimmed) {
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
// Installed copy: location, cache, pure Rust operations
// ---------------------------------------------------------------------------

type CachedTagDict = (PathBuf, u64, Arc<TagDict>);

static CACHE: LazyLock<Mutex<Option<CachedTagDict>>> = LazyLock::new(|| Mutex::new(None));

pub fn dict_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("tags").join("danbooru.csv")
}

fn current_exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
}

/// Resolve `danbooru.csv` read-only with user copy winning over bundled fallbacks:
/// `<app_data_dir>/tags/danbooru.csv` -> explicit `fallback_csv` -> `COMFYVIEW_BUNDLED_DANBOORU_CSV`
/// -> `<exe_dir>/ai-composer/tags/danbooru.csv` -> `<exe_dir>/tags/danbooru.csv`
/// -> `<app_data_dir>/ai-composer/tags/danbooru.csv` -> `<tools_dir>/v3/kb/danbooru.csv`.
pub fn resolve_dict_path_with_dirs(
    app_data_dir: &Path,
    fallback_csv: Option<&Path>,
    exe_dir_override: Option<&Path>,
    tools_dir_override: Option<&Path>,
) -> Option<PathBuf> {
    let user_copy = dict_path(app_data_dir);
    if user_copy.is_file() {
        return Some(user_copy);
    }
    if let Some(p) = fallback_csv.filter(|p| p.is_file()) {
        return Some(p.to_path_buf());
    }
    if let Some(env_p) =
        std::env::var_os("COMFYVIEW_BUNDLED_DANBOORU_CSV").filter(|p| !p.is_empty())
    {
        let cand = PathBuf::from(env_p);
        if cand.is_file() {
            return Some(cand);
        }
    }
    let exe_dir = exe_dir_override
        .map(Path::to_path_buf)
        .or_else(current_exe_dir);
    if let Some(dir) = exe_dir {
        for cand in [
            dir.join("ai-composer").join("tags").join("danbooru.csv"),
            dir.join("tags").join("danbooru.csv"),
        ] {
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let app_bundled = app_data_dir
        .join("ai-composer")
        .join("tags")
        .join("danbooru.csv");
    if app_bundled.is_file() {
        return Some(app_bundled);
    }
    let tools = tools_dir_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| {
            crate::ml_bridge::resolve_tools_dir(None, exe_dir_override, Some(app_data_dir))
        });
    let tools_kb = tools.join("v3").join("kb").join("danbooru.csv");
    if tools_kb.is_file() {
        return Some(tools_kb);
    }
    None
}

/// Resolve `danbooru.csv` read-only (`<app_data_dir>/tags/danbooru.csv` first, then bundled fallbacks).
pub fn resolve_dict_path(app_data_dir: &Path, fallback_csv: Option<&Path>) -> Option<PathBuf> {
    resolve_dict_path_with_dirs(app_data_dir, fallback_csv, None, None)
}

fn mtime_of(path: &Path) -> Option<u64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(modified.duration_since(UNIX_EPOCH).ok()?.as_secs())
}

/// Load the tag dictionary from `<app_data_dir>/tags/danbooru.csv` or read-only bundled fallback,
/// cached by resolved path + mtime.
pub fn load_with_fallback(
    app_data_dir: &Path,
    fallback_csv: Option<&Path>,
) -> Option<Arc<TagDict>> {
    let path = resolve_dict_path(app_data_dir, fallback_csv)?;
    let mtime = mtime_of(&path)?;

    let mut cache = CACHE.lock().ok()?;
    if let Some((cached_path, cached_mtime, dict)) = cache.as_ref() {
        if *cached_path == path && *cached_mtime == mtime {
            return Some(Arc::clone(dict));
        }
    }

    let csv = std::fs::read_to_string(&path).ok()?;
    let dict = Arc::new(TagDict::parse(&csv));
    *cache = Some((path, mtime, Arc::clone(&dict)));
    Some(dict)
}

/// Load the installed dictionary from `app_data_dir/tags/danbooru.csv` (or bundled read-only fallback),
/// cached by path + mtime.
pub fn load(app_data_dir: &Path) -> Option<Arc<TagDict>> {
    load_with_fallback(app_data_dir, None)
}

/// Clear the in-memory cached dictionary (primarily after installing/updating CSV).
pub fn clear_cache() {
    if let Ok(mut cache) = CACHE.lock() {
        *cache = None;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagDictStatus {
    pub installed: bool,
    pub path: String,
    pub tag_count: usize,
    pub alias_count: usize,
    pub updated_at: Option<u64>,
    pub source_url: String,
}

pub fn tag_dict_status_with_fallback(
    app_data_dir: &Path,
    fallback_csv: Option<&Path>,
) -> TagDictStatus {
    let resolved = resolve_dict_path(app_data_dir, fallback_csv);
    let dict = load_with_fallback(app_data_dir, fallback_csv);
    let display_path = resolved.clone().unwrap_or_else(|| dict_path(app_data_dir));
    TagDictStatus {
        installed: dict.is_some(),
        path: display_path.to_string_lossy().to_string(),
        tag_count: dict.as_ref().map_or(0, |d| d.len()),
        alias_count: dict.as_ref().map_or(0, |d| d.alias_count()),
        updated_at: resolved.as_deref().and_then(mtime_of),
        source_url: DANBOORU_CSV_URL.to_string(),
    }
}

pub fn tag_dict_status(app_data_dir: &Path) -> TagDictStatus {
    tag_dict_status_with_fallback(app_data_dir, None)
}

/// Install a validated CSV body atomically into `app_data_dir/tags/danbooru.csv`.
pub fn install_csv(app_data_dir: &Path, body: &str) -> Result<TagDictStatus, String> {
    let path = dict_path(app_data_dir);
    let parent = path
        .parent()
        .ok_or_else(|| "tag dictionary path has no parent".to_string())?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;

    let parsed = TagDict::parse(body).len();
    if parsed < 10_000 {
        return Err(format!(
            "downloaded file parsed to only {parsed} tags — it does not look like danbooru.csv"
        ));
    }

    let temp = path.with_extension("csv.part");
    std::fs::write(&temp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&temp, &path).map_err(|e| e.to_string())?;
    clear_cache();
    Ok(tag_dict_status(app_data_dir))
}

/// Fetch `danbooru.csv` (~3.5 MB) into `app_data_dir/tags/danbooru.csv`, replacing any existing copy.
pub async fn tag_dict_download(app_data_dir: &Path) -> Result<TagDictStatus, String> {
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

    let dir = app_data_dir.to_path_buf();
    tokio::task::spawn_blocking(move || install_csv(&dir, &body))
        .await
        .map_err(|e| format!("install failed: {e}"))?
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TagFacts {
    pub tag: String,
    pub category: TagCategory,
    pub count: u32,
    pub identity_group: Option<String>,
    pub facet: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleOption {
    pub id: String,
    pub label: String,
    pub hint: String,
}

#[derive(Debug, Clone, Serialize)]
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

pub fn tag_dict_classify(app_data_dir: &Path, tags: Vec<String>) -> Vec<TagFacts> {
    let Some(dict) = load(app_data_dir) else {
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
        assert_eq!(
            normalize_tag("Yuuka \\(Blue Archive\\)"),
            "yuuka (blue archive)"
        );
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
        assert_eq!(
            d.classify("yuuka \\(blue archive\\)").category,
            TagCategory::Character
        );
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

    #[test]
    fn emphasis_is_not_part_of_the_tag() {
        assert_eq!(normalize_tag("(bags under eyes)"), "bags under eyes");
        assert_eq!(normalize_tag("((blonde hair))"), "blonde hair");
        assert_eq!(normalize_tag("[smile]"), "smile");
        assert_eq!(normalize_tag("(no lineart:1.5)"), "no lineart");
        assert_eq!(normalize_tag("(deformed:0.6)"), "deformed");
        assert_eq!(normalize_tag("(quasarcake)"), "quasarcake");

        let d = dict();
        assert_eq!(
            d.classify("(blonde hair)").category,
            d.classify("blonde hair").category
        );
        assert_eq!(d.classify("(blonde hair)").count, 1537942);
    }

    #[test]
    fn what_looks_like_emphasis_but_is_not() {
        assert_eq!(
            normalize_tag(r"yuuka \(blue archive\)"),
            "yuuka (blue archive)"
        );
        assert_eq!(normalize_tag("(a) and (b)"), "(a) and (b)");
        assert_eq!(normalize_tag("rating:safe"), "rating:safe");
        assert_eq!(normalize_tag("{red|blue} hair"), "{red|blue} hair");
        assert_eq!(normalize_tag("{smile}"), "smile");
    }

    #[test]
    fn generator_syntax_is_not_a_tag() {
        let d = dict();
        assert_eq!(d.classify("<lora:foo:0.8>").category, TagCategory::Syntax);
        assert_eq!(d.classify("(abs:0.8)").category, TagCategory::Syntax);
        assert_eq!(
            d.classify("(blonde hair:1.1)").category,
            TagCategory::Syntax
        );
        assert_eq!(d.classify("(quasarcake)").category, TagCategory::Unknown);
        assert_ne!(d.classify("<3").category, TagCategory::Syntax);
    }

    #[test]
    fn franchise_heuristic_catches_characters_newer_than_the_snapshot() {
        let d = dict();
        assert_eq!(
            d.classify("asuna \\(school uniform\\) \\(blue archive\\)")
                .category,
            TagCategory::Character
        );
        let estella = d.classify("estella (arknights)");
        assert_eq!(estella.category, TagCategory::Character);
        assert!(!estella.in_dict);
        assert_eq!(
            d.classify("priestess (cosplay)").category,
            TagCategory::Unknown
        );
    }

    #[test]
    fn unknown_stays_unknown() {
        let d = dict();
        assert_eq!(
            d.classify("dokibird"),
            Judgement {
                category: TagCategory::Unknown,
                count: 0,
                in_dict: false
            }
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
        assert_eq!(trailing_paren_group("a ((b))"), None);
        assert_eq!(trailing_paren_group("a (b"), None);
    }

    #[test]
    fn load_and_status_work_with_explicit_app_data_dir() {
        let dir = tempfile::tempdir().unwrap();
        let status = tag_dict_status(dir.path());
        assert!(!status.installed);
        assert_eq!(status.tag_count, 0);

        let csv_path = dict_path(dir.path());
        std::fs::create_dir_all(csv_path.parent().unwrap()).unwrap();
        std::fs::write(&csv_path, SAMPLE).unwrap();

        let status = tag_dict_status(dir.path());
        assert!(status.installed);
        assert_eq!(status.tag_count, 14);
        assert!(status.alias_count >= 5);

        let facts = tag_dict_classify(
            dir.path(),
            vec!["yuuka \\(blue archive\\)".into(), "blonde_hair".into()],
        );
        assert_eq!(facts[0].category, TagCategory::Character);
        assert_eq!(facts[1].facet.as_deref(), Some("color:hair"));
    }

    #[test]
    fn bundled_danbooru_csv_fallback_is_readonly_and_user_copy_wins() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("app_data");
        let exe_dir = dir.path().join("install_exe");
        let tools_dir = dir.path().join("tools");
        let explicit_csv = dir.path().join("explicit_danbooru.csv");
        let exe_ai_csv = exe_dir
            .join("ai-composer")
            .join("tags")
            .join("danbooru.csv");
        let exe_tags_csv = exe_dir.join("tags").join("danbooru.csv");
        let app_ai_csv = app_data
            .join("ai-composer")
            .join("tags")
            .join("danbooru.csv");
        let tools_kb_csv = tools_dir.join("v3").join("kb").join("danbooru.csv");

        for p in [
            &explicit_csv,
            &exe_ai_csv,
            &exe_tags_csv,
            &app_ai_csv,
            &tools_kb_csv,
        ] {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, SAMPLE).unwrap();
        }

        // Precedence: tools_kb -> app_ai -> exe_tags -> exe_ai -> explicit -> user copy
        assert_eq!(
            resolve_dict_path_with_dirs(
                &app_data,
                Some(&explicit_csv),
                Some(&exe_dir),
                Some(&tools_dir),
            ),
            Some(explicit_csv.clone())
        );
        assert_eq!(
            resolve_dict_path_with_dirs(&app_data, None, Some(&exe_dir), Some(&tools_dir)),
            Some(exe_ai_csv.clone())
        );
        std::fs::remove_file(&exe_ai_csv).unwrap();
        assert_eq!(
            resolve_dict_path_with_dirs(&app_data, None, Some(&exe_dir), Some(&tools_dir)),
            Some(exe_tags_csv.clone())
        );
        std::fs::remove_file(&exe_tags_csv).unwrap();
        assert_eq!(
            resolve_dict_path_with_dirs(&app_data, None, Some(&exe_dir), Some(&tools_dir)),
            Some(app_ai_csv.clone())
        );
        std::fs::remove_file(&app_ai_csv).unwrap();
        assert_eq!(
            resolve_dict_path_with_dirs(&app_data, None, Some(&exe_dir), Some(&tools_dir)),
            Some(tools_kb_csv.clone())
        );

        // `load_with_fallback` reads the bundled CSV when user copy is absent
        clear_cache();
        let bundled = load_with_fallback(&app_data, Some(&explicit_csv)).unwrap();
        assert_eq!(
            bundled.classify("yuuka \\(blue archive\\)").category,
            TagCategory::Character
        );
        assert_eq!(
            bundled.classify("blue archive").category,
            TagCategory::Copyright
        );

        // `load` and `tag_dict_status` pick up `<app_data>/ai-composer/tags/danbooru.csv`
        std::fs::write(&app_ai_csv, SAMPLE).unwrap();
        clear_cache();
        let st_fallback = tag_dict_status(&app_data);
        assert!(st_fallback.installed);
        assert_eq!(st_fallback.tag_count, 14);
        assert_eq!(PathBuf::from(&st_fallback.path), app_ai_csv);

        // `install_csv` always writes strictly to `<app_data>/tags/danbooru.csv` and never mutates bundled copy
        let mut big_csv = String::from(SAMPLE);
        for i in 0..10_010 {
            big_csv.push_str(&format!("custom_tag_{i},0,10,\n"));
        }
        let installed = install_csv(&app_data, &big_csv).unwrap();
        assert!(installed.installed);
        assert_eq!(PathBuf::from(&installed.path), dict_path(&app_data));
        assert!(dict_path(&app_data).is_file());
        assert_eq!(
            std::fs::read_to_string(&app_ai_csv).unwrap(),
            SAMPLE,
            "bundled fallback CSV must never be mutated by install_csv"
        );
        assert_eq!(
            resolve_dict_path(&app_data, Some(&explicit_csv)),
            Some(dict_path(&app_data)),
            "user copy under app_data_dir/tags/danbooru.csv must take precedence"
        );
    }
}
