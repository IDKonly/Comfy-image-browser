//! Tag Taxonomy (`Prompt Studio -> Tag Taxonomy`): subset waterfall rules,
//! `{var}` word-group aliases, whole-line scene registers, preset management
//! (`default` + `settings.classifier.presets` + JSON import/export), live
//! `Flow Result` preview, `LibraryView` (`TagPickerGrid`), `TagSizeControl`,
//! and `OutputPanel` export streams.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use comfy_core::settings::{
    ClassifierPreset, ClassifierSettings, Register, SettingsStore, Subset, WordGroup,
};
use gpui_kit::assets::IconName as AssetIconName;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState};
use gpui_kit::component::{
    Disableable as _, Icon, IconName, IndexPath, Sizable as _, WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, rgba, AnyElement, App, AppContext as _, AsyncWindowContext, ClickEvent, Context,
    Entity, Focusable as _, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement as _, Styled, Subscription, Task, Window,
};
use prompt_engine::taxonomy::{
    classify_prompts, classify_registers, TaxonomyRegister, TaxonomyResult, TaxonomySubset,
    TaxonomyWordGroup,
};
use prompt_engine::workshop::ops::save_to_file;
use prompt_engine::workshop::utils::split_prompt_tags;
use regex::{Regex, RegexSet};
use serde::{Deserialize, Serialize};

use crate::app_state::ToastLevel;
use crate::elements::tag_picker_grid::{
    render_tag_picker_toolbar, TagPickerGrid, TagPickerState, TagTone, TagVisual,
};
use crate::startup::CoreServices;
use crate::theme;
use crate::views::{ActionSink, ShellViewAction};
use crate::win32_shell;

pub const TAG_SIZE_MIN: u32 = 8;
pub const TAG_SIZE_MAX: u32 = 18;
pub const TAG_SIZE_DEFAULT: u32 = 12;
const OUTPUT_RENDER_CAP: usize = 200;
const SETTINGS_DEBOUNCE_MS: u64 = 300;
const PREVIEW_DEBOUNCE_MS: u64 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RulesTab {
    Groups,
    Vars,
    Regs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaxonomyViewMode {
    Editor,
    Source,
    Library,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryActionMode {
    Include,
    Exclude,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PresetSelectOption {
    value: String,
    label: SharedString,
}

impl SelectItem for PresetSelectOption {
    type Value = String;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

/// Serde wrapper accepting both `camelCase` (settings.json / React export) and `snake_case` fields.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct PortablePresetJson {
    subsets: Vec<PortableSubset>,
    #[serde(alias = "word_groups")]
    word_groups: Vec<WordGroup>,
    registers: Vec<PortableRegister>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct PortableSubset {
    id: u64,
    name: String,
    keywords: Vec<String>,
    #[serde(alias = "exclude_keywords")]
    exclude_keywords: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct PortableRegister {
    id: u64,
    name: String,
    keywords: Vec<String>,
    #[serde(alias = "exclude_keywords")]
    exclude_keywords: Vec<String>,
    #[serde(alias = "is_fallback")]
    is_fallback: Option<bool>,
}

impl From<&ClassifierPreset> for PortablePresetJson {
    fn from(p: &ClassifierPreset) -> Self {
        Self {
            subsets: p
                .subsets
                .iter()
                .map(|s| PortableSubset {
                    id: s.id,
                    name: s.name.clone(),
                    keywords: s.keywords.clone(),
                    exclude_keywords: s.exclude_keywords.clone(),
                })
                .collect(),
            word_groups: p.word_groups.clone(),
            registers: p
                .registers
                .iter()
                .map(|r| PortableRegister {
                    id: r.id,
                    name: r.name.clone(),
                    keywords: r.keywords.clone(),
                    exclude_keywords: r.exclude_keywords.clone(),
                    is_fallback: r.is_fallback,
                })
                .collect(),
        }
    }
}

impl From<PortablePresetJson> for ClassifierPreset {
    fn from(p: PortablePresetJson) -> Self {
        Self {
            subsets: p
                .subsets
                .into_iter()
                .map(|s| Subset {
                    id: s.id,
                    name: s.name,
                    keywords: s.keywords,
                    exclude_keywords: s.exclude_keywords,
                })
                .collect(),
            word_groups: p.word_groups,
            registers: p
                .registers
                .into_iter()
                .map(|r| Register {
                    id: r.id,
                    name: r.name,
                    keywords: r.keywords,
                    exclude_keywords: r.exclude_keywords,
                    is_fallback: r.is_fallback,
                })
                .collect(),
        }
    }
}

/// Clamp tag chip font size to `8..=18px`.
pub fn clamp_tag_size(n: i32) -> u32 {
    (n.clamp(TAG_SIZE_MIN as i32, TAG_SIZE_MAX as i32)) as u32
}

/// Seed subset used when `"default"` has no subsets yet.
pub fn default_taxonomy_subsets() -> Vec<Subset> {
    vec![Subset {
        id: 1,
        name: "Tags".to_string(),
        keywords: Vec::new(),
        exclude_keywords: Vec::new(),
    }]
}

/// Seed scene registers matching `src/components/tagclassifier/types.ts::DEFAULT_REGISTERS`.
pub fn default_registers_seed(base_id: u64) -> Vec<Register> {
    let explicit_kw = [
        "sex",
        "penetration",
        "cum",
        "ejaculation",
        "fellatio",
        "cunnilingus",
        "masturbation",
        "vaginal",
        "anal",
        "hetero",
        "dildo",
        "object insertion",
        "paizuri",
        "handjob",
        "gangbang",
    ];
    let exposure_kw = [
        "nude",
        "nudity",
        "naked",
        "topless",
        "bottomless",
        "nipple",
        "areola",
        "penis",
        "pussy",
        "vagina",
        "anus",
        "clitoris",
        "testicle",
        "pubic",
        "ahegao",
        "cameltoe",
        "no panties",
        "no bra",
        "nsfw",
    ];
    vec![
        Register {
            id: base_id,
            name: "explicit".to_string(),
            keywords: explicit_kw.iter().map(|s| (*s).to_string()).collect(),
            exclude_keywords: Vec::new(),
            is_fallback: None,
        },
        Register {
            id: base_id + 1,
            name: "exposure".to_string(),
            keywords: exposure_kw.iter().map(|s| (*s).to_string()).collect(),
            exclude_keywords: Vec::new(),
            is_fallback: None,
        },
        Register {
            id: base_id + 2,
            name: "daily".to_string(),
            keywords: Vec::new(),
            exclude_keywords: Vec::new(),
            is_fallback: Some(true),
        },
    ]
}

/// Parse comma/newline-separated tags, trimming and deduplicating while preserving order.
pub fn parse_tag_list(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for part in raw.split([',', '\n', '\r']) {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// Replace `WordGroup` member words in `tag` with `{group_name}` (length-sorted, word-boundary safe),
/// matching `classify.ts::getMergedTag` and `prompt_engine::taxonomy::prompts::CompiledWordGroups`.
pub fn merge_word_groups(tag: &str, groups: &[WordGroup]) -> String {
    if groups.is_empty() {
        return tag.to_string();
    }
    let mut raw_patterns = Vec::new();
    let mut patterns: Vec<(Regex, String)> = Vec::new();
    for wg in groups {
        let name = wg.name.trim();
        if name.is_empty() || wg.words.is_empty() {
            continue;
        }
        let mut sorted = wg.words.clone();
        sorted.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        let escaped_name = name.replace('$', "$$");
        let replacement = format!("${{1}}{{{escaped_name}}}${{2}}");
        for word in sorted {
            let w = word.trim().to_lowercase();
            if w.is_empty() {
                continue;
            }
            let pat = format!(r"(?i)(^|\s){}(\s|$)", regex::escape(&w));
            if let Ok(re) = Regex::new(&pat) {
                raw_patterns.push(pat);
                patterns.push((re, replacement.clone()));
            }
        }
    }
    if patterns.is_empty() {
        return tag.to_string();
    }
    let mut merged = tag.to_string();
    if let Ok(set) = RegexSet::new(&raw_patterns) {
        let m = set.matches(&merged);
        if !m.matched_any() {
            return merged;
        }
        for idx in m.iter() {
            let (re, repl) = &patterns[idx];
            merged = re.replace_all(&merged, repl.as_str()).into_owned();
        }
    } else {
        for (re, repl) in &patterns {
            if re.is_match(&merged) {
                merged = re.replace_all(&merged, repl.as_str()).into_owned();
            }
        }
    }
    merged
}

/// True when `sub` would claim `tag` (expected lowercased & variable-merged) at its waterfall stage.
pub fn subset_claims(tag: &str, sub: &Subset) -> bool {
    let low = tag.to_lowercase();
    let is_exact_inc = sub
        .keywords
        .iter()
        .any(|k| !k.is_empty() && low == k.to_lowercase());
    let is_inc = is_exact_inc
        || sub
            .keywords
            .iter()
            .any(|k| !k.is_empty() && low.contains(&k.to_lowercase()));
    let is_exc = !is_exact_inc
        && sub
            .exclude_keywords
            .iter()
            .any(|k| !k.is_empty() && low.contains(&k.to_lowercase()));
    is_inc && !is_exc
}

/// Compute tags claimed by subsets earlier in the waterfall (`0..active_idx`), mapped to owner name.
pub fn compute_upstream_claimed(
    subsets: &[Subset],
    active_subset_id: Option<u64>,
    unique_tags: &[String],
) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(active_id) = active_subset_id else {
        return map;
    };
    let Some(active_idx) = subsets.iter().position(|s| s.id == active_id) else {
        return map;
    };
    let upstream = &subsets[..active_idx];
    if upstream.is_empty() {
        return map;
    }
    for tag in unique_tags {
        let low = tag.to_lowercase();
        if let Some(owner) = upstream.iter().find(|s| subset_claims(&low, s)) {
            map.insert(tag.clone(), owner.name.clone());
        }
    }
    map
}

fn contains_var_placeholder(s: &str) -> bool {
    let Some(open) = s.find('{') else {
        return false;
    };
    s[open + 1..].contains('}')
}

/// Strip `{...}` variable placeholders and collapse spaces, matching `LibraryView.tsx` / `TagClassifier.tsx`.
pub fn strip_var_placeholders(tag: &str) -> String {
    let mut out = String::with_capacity(tag.len());
    let mut depth = 0usize;
    for ch in tag.chars() {
        match ch {
            '{' => depth += 1,
            '}' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 3-click cycle on `{var}`-containing tags (`base -> full -> clear`), or 2-click toggle otherwise.
pub fn toggle_var_tag(current: &[String], tag: &str) -> Vec<String> {
    let mut next = current.to_vec();
    if contains_var_placeholder(tag) {
        let base_tag = strip_var_placeholders(tag);
        if next.iter().any(|t| t == tag) {
            next.retain(|t| t != tag);
        } else if !base_tag.is_empty() && next.iter().any(|t| t == &base_tag) {
            next.retain(|t| t != &base_tag);
            next.push(tag.to_string());
        } else if !base_tag.is_empty() {
            next.push(base_tag);
        } else {
            next.push(tag.to_string());
        }
    } else if next.iter().any(|t| t == tag) {
        next.retain(|t| t != tag);
    } else {
        next.push(tag.to_string());
    }
    next
}

/// Resolve `TagVisual` for `LibraryView`, preserving explicit rules above upstream dimming.
pub fn resolve_library_tag_visual(
    tag: &str,
    active_sub: Option<&Subset>,
    upstream_claimed: &HashMap<String, String>,
) -> TagVisual {
    let lower_tag = tag.to_lowercase();
    let is_inc = active_sub.is_some_and(|s| {
        s.keywords
            .iter()
            .any(|k| !k.is_empty() && k.to_lowercase() == lower_tag)
    });
    let is_exc = active_sub.is_some_and(|s| {
        s.exclude_keywords
            .iter()
            .any(|k| !k.is_empty() && k.to_lowercase() == lower_tag)
    });

    let matches_broad = |k: &str| {
        let kl = k.to_lowercase();
        if kl.is_empty() {
            return false;
        }
        if contains_var_placeholder(&kl) {
            let stem = strip_var_placeholders(&kl).to_lowercase();
            (!stem.is_empty() && lower_tag.contains(&stem)) || lower_tag.contains(&kl)
        } else {
            lower_tag.contains(&kl)
        }
    };

    let is_inc_var =
        !is_inc && active_sub.is_some_and(|s| s.keywords.iter().any(|k| matches_broad(k)));
    let is_exc_var =
        !is_exc && active_sub.is_some_and(|s| s.exclude_keywords.iter().any(|k| matches_broad(k)));

    let tone = if is_inc {
        TagTone::Include
    } else if is_exc {
        TagTone::Exclude
    } else if is_inc_var {
        TagTone::IncludeSoft
    } else if is_exc_var {
        TagTone::ExcludeSoft
    } else {
        TagTone::None
    };

    let taken_by = upstream_claimed.get(tag);
    let note = taken_by.map(|owner| {
        SharedString::from(format!(
            "Already claimed upstream by \"{owner}\" — this group never sees it"
        ))
    });
    let hint = if contains_var_placeholder(tag) {
        Some(SharedString::from(
            "Click 1: base | Click 2: full | Click 3: clear",
        ))
    } else {
        None
    };
    let dimmed = taken_by.is_some() && !is_inc && !is_exc;

    TagVisual {
        tone,
        note,
        hint,
        dimmed,
    }
}

pub fn load_preset_from_settings(
    cls: &ClassifierSettings,
    preset_name: &str,
) -> Result<ClassifierPreset, String> {
    if preset_name == "default" || preset_name.trim().is_empty() {
        return Ok(ClassifierPreset {
            subsets: if cls.subsets.is_empty() {
                default_taxonomy_subsets()
            } else {
                cls.subsets.clone()
            },
            word_groups: cls.word_groups.clone(),
            registers: cls.registers.clone(),
        });
    }
    cls.presets
        .get(preset_name)
        .cloned()
        .ok_or_else(|| format!("Preset '{preset_name}' not found."))
}

pub fn save_preset_to_store(
    store: &SettingsStore,
    name: &str,
    preset: &ClassifierPreset,
) -> Result<ClassifierSettings, String> {
    let clean = name.trim();
    if clean.is_empty() || clean == "default" {
        return Err("Preset name must be non-empty and cannot be 'default'.".to_string());
    }
    let mut settings = store.get();
    settings.classifier.last_preset = clean.to_string();
    settings
        .classifier
        .presets
        .insert(clean.to_string(), preset.clone());
    let saved = store.update(settings)?;
    Ok(saved.classifier)
}

pub fn delete_preset_from_store(
    store: &SettingsStore,
    name: &str,
) -> Result<ClassifierSettings, String> {
    let clean = name.trim();
    if clean.is_empty() || clean == "default" {
        return Err("Cannot delete the 'default' preset.".to_string());
    }
    let mut settings = store.get();
    settings.classifier.presets.remove(clean);
    settings.classifier.last_preset = "default".to_string();
    let saved = store.update(settings)?;
    Ok(saved.classifier)
}

pub fn preset_to_json(preset: &ClassifierPreset) -> Result<String, String> {
    serde_json::to_string_pretty(&PortablePresetJson::from(preset)).map_err(|e| e.to_string())
}

pub fn preset_from_json(raw: &str) -> Result<ClassifierPreset, String> {
    let portable: PortablePresetJson = serde_json::from_str(raw).map_err(|e| e.to_string())?;
    Ok(ClassifierPreset::from(portable))
}

fn compute_unique_tags(lines: &[String], word_groups: &[WordGroup]) -> Vec<String> {
    let mut set = HashSet::new();
    for line in lines {
        for tag in split_prompt_tags(line) {
            let low = tag.trim().to_lowercase();
            if low.is_empty() {
                continue;
            }
            let merged = merge_word_groups(&low, word_groups);
            if !merged.is_empty() {
                set.insert(merged);
            }
        }
    }
    let mut out: Vec<String> = set.into_iter().collect();
    out.sort();
    out
}

fn to_taxonomy_subsets(subsets: &[Subset]) -> Vec<TaxonomySubset> {
    subsets
        .iter()
        .map(|s| TaxonomySubset {
            id: s.id,
            name: s.name.clone(),
            keywords: s.keywords.clone(),
            exclude_keywords: s.exclude_keywords.clone(),
        })
        .collect()
}

fn to_taxonomy_word_groups(groups: &[WordGroup]) -> Vec<TaxonomyWordGroup> {
    groups
        .iter()
        .map(|g| TaxonomyWordGroup {
            id: g.id,
            name: g.name.clone(),
            words: g.words.clone(),
        })
        .collect()
}

fn to_taxonomy_registers(regs: &[Register]) -> Vec<TaxonomyRegister> {
    regs.iter()
        .map(|r| TaxonomyRegister {
            id: r.id,
            name: r.name.clone(),
            keywords: r.keywords.clone(),
            exclude_keywords: r.exclude_keywords.clone(),
            is_fallback: r.is_fallback.unwrap_or(false),
        })
        .collect()
}

fn build_preset_options(presets: &BTreeMap<String, ClassifierPreset>) -> Vec<PresetSelectOption> {
    let mut out = Vec::with_capacity(presets.len() + 1);
    out.push(PresetSelectOption {
        value: "default".to_string(),
        label: SharedString::from("Default"),
    });
    for name in presets.keys() {
        out.push(PresetSelectOption {
            value: name.clone(),
            label: SharedString::from(name.to_uppercase()),
        });
    }
    out
}

struct SubsetCardInputs {
    name: Entity<InputState>,
    include: Entity<InputState>,
    exclude: Entity<InputState>,
    _subs: Vec<Subscription>,
}

struct VarCardInputs {
    name: Entity<InputState>,
    words: Entity<InputState>,
    _subs: Vec<Subscription>,
}

struct RegisterCardInputs {
    name: Entity<InputState>,
    include: Entity<InputState>,
    exclude: Entity<InputState>,
    _subs: Vec<Subscription>,
}

pub struct TaxonomyController {
    core: Arc<CoreServices>,
    sink: ActionSink,
    viewer_folder: Option<String>,
    workshop_import_handler: Option<Arc<dyn Fn() -> Vec<String> + Send + Sync>>,

    // Rules & dataset state
    subsets: Vec<Subset>,
    word_groups: Vec<WordGroup>,
    registers: Vec<Register>,
    next_id: u64,
    lines: Vec<String>,
    current_index: usize,
    unique_tags: Vec<String>,
    upstream_claimed: HashMap<String, String>,

    // Preset state
    presets: BTreeMap<String, ClassifierPreset>,
    active_preset: String,
    is_dirty: bool,
    naming_preset: Option<String>,

    // UI mode / toolbar state
    rules_tab: RulesTab,
    view_mode: TaxonomyViewMode,
    tag_font_size: u32,
    is_right_sidebar_open: bool,
    flow_collapsed: bool,
    collapsed_subsets: HashSet<u64>,
    dict_active_subset_id: Option<u64>,
    dict_action_mode: LibraryActionMode,
    tag_search_query: String,

    // Live preview & compile output state
    preview_data: Option<TaxonomyResult>,
    preview_register_id: u64,
    full_results: Vec<TaxonomyResult>,
    has_processed: bool,
    expanded_lines: HashSet<usize>,
    remove_duplicates: bool,
    output_render_cap: usize,
    is_running: bool,

    // Persistent child entities (created outside `render`)
    preset_select: Entity<SelectState<SearchableVec<PresetSelectOption>>>,
    save_preset_input: Entity<InputState>,
    single_line_textarea: Entity<TextareaState>,
    bulk_source_textarea: Entity<TextareaState>,
    library_search_input: Entity<InputState>,
    tag_picker_state: Entity<TagPickerState>,
    subset_inputs: HashMap<u64, SubsetCardInputs>,
    var_inputs: HashMap<u64, VarCardInputs>,
    register_inputs: HashMap<u64, RegisterCardInputs>,

    // Debounce tasks & subscriptions
    save_seq: u64,
    _save_task: Option<Task<()>>,
    size_save_seq: u64,
    _size_save_task: Option<Task<()>>,
    preview_seq: u64,
    _preview_task: Option<Task<()>>,
    suppress_editor_sync: bool,
    _subs: Vec<Subscription>,
}

impl TaxonomyController {
    pub fn new(
        core: Arc<CoreServices>,
        sink: ActionSink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = core.settings.get();
        let cls = &settings.classifier;
        let presets = cls.presets.clone();
        let active_preset = if !cls.last_preset.is_empty()
            && (cls.last_preset == "default" || presets.contains_key(&cls.last_preset))
        {
            cls.last_preset.clone()
        } else {
            "default".to_string()
        };
        let loaded = load_preset_from_settings(cls, &active_preset)
            .unwrap_or_else(|_| load_preset_from_settings(cls, "default").unwrap());
        let tag_font_size = clamp_tag_size(cls.tag_font_size as i32);
        let dict_active_subset_id = loaded.subsets.first().map(|s| s.id);

        let max_existing = loaded
            .subsets
            .iter()
            .map(|s| s.id)
            .chain(loaded.word_groups.iter().map(|w| w.id))
            .chain(loaded.registers.iter().map(|r| r.id))
            .max()
            .unwrap_or(0);
        let next_id = max_existing.saturating_add(1).max(10);

        let preset_opts = build_preset_options(&presets);
        let preset_ix = preset_opts
            .iter()
            .position(|o| o.value == active_preset)
            .unwrap_or(0);
        let preset_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(preset_opts),
                Some(IndexPath::default().row(preset_ix)),
                window,
                cx,
            )
        });

        let save_preset_input = cx.new(|cx| InputState::new(window, cx).placeholder("Preset name"));
        let single_line_textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(6)
                .placeholder("Input dataset tag lists separated by commas…")
        });
        let bulk_source_textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(16)
                .placeholder("One prompt per line…")
        });
        let library_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter unique tags…"));
        let tag_picker_state = cx.new(|_| TagPickerState::new(Vec::new()));
        tag_picker_state.update(cx, |s, cx| s.set_font_size(tag_font_size as f32, cx));

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(
            &preset_select,
            window,
            |this: &mut Self,
             _,
             ev: &SelectEvent<SearchableVec<PresetSelectOption>>,
             window,
             cx| {
                let SelectEvent::Confirm(val) = ev;
                if let Some(name) = val.clone() {
                    this.request_load_preset(name, window, cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &save_preset_input,
            window,
            |this: &mut Self, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    if this.naming_preset.is_some() {
                        this.naming_preset = Some(input.read(cx).value().to_string());
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { .. } => {
                    this.commit_save_preset(window, cx);
                }
                _ => {}
            },
        ));
        subs.push(cx.subscribe_in(
            &single_line_textarea,
            window,
            |this: &mut Self, ta, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::Change) && !this.suppress_editor_sync {
                    let val = ta.read(cx).value().to_string();
                    this.on_active_line_changed(val, window, cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &bulk_source_textarea,
            window,
            |this: &mut Self, ta, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::Change) && !this.suppress_editor_sync {
                    let raw = ta.read(cx).value().to_string();
                    this.on_bulk_source_changed(raw, window, cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &library_search_input,
            window,
            |this: &mut Self, input, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::Change) {
                    let q = input.read(cx).value().to_string();
                    this.tag_search_query = q.clone();
                    this.tag_picker_state.update(cx, |s, cx| s.set_query(q, cx));
                    cx.notify();
                }
            },
        ));

        let mut ctrl = Self {
            core,
            sink,
            viewer_folder: settings.session.folder_path.clone(),
            workshop_import_handler: None,
            subsets: loaded.subsets,
            word_groups: loaded.word_groups,
            registers: loaded.registers,
            next_id,
            lines: Vec::new(),
            current_index: 0,
            unique_tags: Vec::new(),
            upstream_claimed: HashMap::new(),
            presets,
            active_preset,
            is_dirty: false,
            naming_preset: None,
            rules_tab: RulesTab::Groups,
            view_mode: TaxonomyViewMode::Editor,
            tag_font_size,
            is_right_sidebar_open: true,
            flow_collapsed: false,
            collapsed_subsets: HashSet::new(),
            dict_active_subset_id,
            dict_action_mode: LibraryActionMode::Include,
            tag_search_query: String::new(),
            preview_data: None,
            preview_register_id: 0,
            full_results: Vec::new(),
            has_processed: false,
            expanded_lines: HashSet::new(),
            remove_duplicates: false,
            output_render_cap: OUTPUT_RENDER_CAP,
            is_running: false,
            preset_select,
            save_preset_input,
            single_line_textarea,
            bulk_source_textarea,
            library_search_input,
            tag_picker_state,
            subset_inputs: HashMap::new(),
            var_inputs: HashMap::new(),
            register_inputs: HashMap::new(),
            save_seq: 0,
            _save_task: None,
            size_save_seq: 0,
            _size_save_task: None,
            preview_seq: 0,
            _preview_task: None,
            suppress_editor_sync: false,
            _subs: subs,
        };
        ctrl.sync_rule_card_entities(window, cx);
        ctrl.refresh_library_tags_and_preview(cx);
        ctrl
    }

    pub fn set_viewer_folder(&mut self, folder_path: Option<String>, cx: &mut Context<Self>) {
        self.viewer_folder = folder_path;
        cx.notify();
    }

    pub fn set_workshop_import_handler(&mut self, cb: Arc<dyn Fn() -> Vec<String> + Send + Sync>) {
        self.workshop_import_handler = Some(cb);
    }

    pub fn import_prompts(
        &mut self,
        prompts: Vec<String>,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cleaned: Vec<String> = prompts
            .into_iter()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        if cleaned.is_empty() {
            self.emit_toast(
                format!("No prompts to import from {label}"),
                ToastLevel::Info,
                window,
                cx,
            );
            return;
        }
        let n = cleaned.len();
        self.lines = cleaned;
        self.current_index = 0;
        self.has_processed = false;
        self.full_results.clear();
        self.sync_textareas_from_lines(window, cx);
        self.refresh_library_tags_and_preview(cx);
        self.emit_toast(
            format!("Loaded {n} prompt(s) from {label}"),
            ToastLevel::Success,
            window,
            cx,
        );
        cx.notify();
    }

    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    pub fn has_focused_custom_input(&self, _window: &Window, _cx: &App) -> (bool, bool) {
        // All Taxonomy inputs are gpui-component `InputState` / `TextareaState`,
        // already tracked by `window.has_focused_input(cx)` and `focused_component_input_has_marked_text`.
        (false, false)
    }

    pub fn handle_escape(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.naming_preset.is_some() {
            self.naming_preset = None;
            cx.notify();
            return true;
        }
        false
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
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

    fn sync_rule_card_entities(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sub_ids: HashSet<u64> = self.subsets.iter().map(|s| s.id).collect();
        self.subset_inputs.retain(|id, _| sub_ids.contains(id));
        for sub in self.subsets.clone() {
            if let Some(existing) = self.subset_inputs.get(&sub.id) {
                if existing.name.read(cx).value().as_str() != sub.name {
                    existing
                        .name
                        .update(cx, |s, cx| s.set_value(sub.name.clone(), window, cx));
                }
                continue;
            }
            let id = sub.id;
            let name_input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Group name")
                    .default_value(sub.name.clone())
            });
            let inc_input = cx.new(|cx| InputState::new(window, cx).placeholder("include…"));
            let exc_input = cx.new(|cx| InputState::new(window, cx).placeholder("exclude…"));
            let s_name = cx.subscribe_in(
                &name_input,
                window,
                move |this: &mut Self, input, ev: &InputEvent, _window, cx| {
                    if matches!(ev, InputEvent::Change) {
                        let val = input.read(cx).value().to_string();
                        if let Some(target) = this.subsets.iter_mut().find(|s| s.id == id) {
                            if target.name != val {
                                target.name = val;
                                this.mark_rules_dirty(cx);
                            }
                        }
                    }
                },
            );
            let s_inc = cx.subscribe_in(
                &inc_input,
                window,
                move |this: &mut Self, input, ev: &InputEvent, window, cx| {
                    this.handle_tag_input_event(input, ev, window, cx, move |this, tags| {
                        if let Some(target) = this.subsets.iter_mut().find(|s| s.id == id) {
                            merge_unique_tags(&mut target.keywords, &tags);
                        }
                    });
                },
            );
            let s_exc = cx.subscribe_in(
                &exc_input,
                window,
                move |this: &mut Self, input, ev: &InputEvent, window, cx| {
                    this.handle_tag_input_event(input, ev, window, cx, move |this, tags| {
                        if let Some(target) = this.subsets.iter_mut().find(|s| s.id == id) {
                            merge_unique_tags(&mut target.exclude_keywords, &tags);
                        }
                    });
                },
            );
            self.subset_inputs.insert(
                id,
                SubsetCardInputs {
                    name: name_input,
                    include: inc_input,
                    exclude: exc_input,
                    _subs: vec![s_name, s_inc, s_exc],
                },
            );
        }

        let var_ids: HashSet<u64> = self.word_groups.iter().map(|w| w.id).collect();
        self.var_inputs.retain(|id, _| var_ids.contains(id));
        for wg in self.word_groups.clone() {
            if let Some(existing) = self.var_inputs.get(&wg.id) {
                if existing.name.read(cx).value().as_str() != wg.name {
                    existing
                        .name
                        .update(cx, |s, cx| s.set_value(wg.name.clone(), window, cx));
                }
                continue;
            }
            let id = wg.id;
            let name_input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("var")
                    .default_value(wg.name.clone())
            });
            let words_input = cx.new(|cx| InputState::new(window, cx).placeholder("alias…"));
            let s_name = cx.subscribe_in(
                &name_input,
                window,
                move |this: &mut Self, input, ev: &InputEvent, _window, cx| {
                    if matches!(ev, InputEvent::Change) {
                        let val = input.read(cx).value().to_lowercase();
                        if let Some(target) = this.word_groups.iter_mut().find(|w| w.id == id) {
                            if target.name != val {
                                target.name = val;
                                this.mark_rules_dirty(cx);
                            }
                        }
                    }
                },
            );
            let s_words = cx.subscribe_in(
                &words_input,
                window,
                move |this: &mut Self, input, ev: &InputEvent, window, cx| {
                    this.handle_tag_input_event(input, ev, window, cx, move |this, tags| {
                        if let Some(target) = this.word_groups.iter_mut().find(|w| w.id == id) {
                            merge_unique_tags(&mut target.words, &tags);
                        }
                    });
                },
            );
            self.var_inputs.insert(
                id,
                VarCardInputs {
                    name: name_input,
                    words: words_input,
                    _subs: vec![s_name, s_words],
                },
            );
        }

        let reg_ids: HashSet<u64> = self.registers.iter().map(|r| r.id).collect();
        self.register_inputs.retain(|id, _| reg_ids.contains(id));
        for reg in self.registers.clone() {
            if let Some(existing) = self.register_inputs.get(&reg.id) {
                if existing.name.read(cx).value().as_str() != reg.name {
                    existing
                        .name
                        .update(cx, |s, cx| s.set_value(reg.name.clone(), window, cx));
                }
                continue;
            }
            let id = reg.id;
            let name_input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("register")
                    .default_value(reg.name.clone())
            });
            let inc_input = cx.new(|cx| InputState::new(window, cx).placeholder("include…"));
            let exc_input = cx.new(|cx| InputState::new(window, cx).placeholder("exclude…"));
            let s_name = cx.subscribe_in(
                &name_input,
                window,
                move |this: &mut Self, input, ev: &InputEvent, _window, cx| {
                    if matches!(ev, InputEvent::Change) {
                        let val = input.read(cx).value().to_lowercase();
                        if let Some(target) = this.registers.iter_mut().find(|r| r.id == id) {
                            if target.name != val {
                                target.name = val;
                                this.mark_rules_dirty(cx);
                            }
                        }
                    }
                },
            );
            let s_inc = cx.subscribe_in(
                &inc_input,
                window,
                move |this: &mut Self, input, ev: &InputEvent, window, cx| {
                    this.handle_tag_input_event(input, ev, window, cx, move |this, tags| {
                        if let Some(target) = this.registers.iter_mut().find(|r| r.id == id) {
                            merge_unique_tags(&mut target.keywords, &tags);
                        }
                    });
                },
            );
            let s_exc = cx.subscribe_in(
                &exc_input,
                window,
                move |this: &mut Self, input, ev: &InputEvent, window, cx| {
                    this.handle_tag_input_event(input, ev, window, cx, move |this, tags| {
                        if let Some(target) = this.registers.iter_mut().find(|r| r.id == id) {
                            merge_unique_tags(&mut target.exclude_keywords, &tags);
                        }
                    });
                },
            );
            self.register_inputs.insert(
                id,
                RegisterCardInputs {
                    name: name_input,
                    include: inc_input,
                    exclude: exc_input,
                    _subs: vec![s_name, s_inc, s_exc],
                },
            );
        }
    }

    fn handle_tag_input_event<F>(
        &mut self,
        input: &Entity<InputState>,
        ev: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
        apply: F,
    ) where
        F: FnOnce(&mut Self, Vec<String>),
    {
        match ev {
            InputEvent::PressEnter { .. } => {
                let raw = input.read(cx).value().to_string();
                let parsed = parse_tag_list(&raw);
                if !parsed.is_empty() {
                    apply(self, parsed);
                    input.update(cx, |s, cx| s.set_value("", window, cx));
                    self.mark_rules_dirty(cx);
                }
            }
            InputEvent::Change => {
                let raw = input.read(cx).value().to_string();
                if raw.contains(',') || raw.contains('\n') {
                    let parsed = parse_tag_list(&raw);
                    if !parsed.is_empty() {
                        apply(self, parsed);
                    }
                    input.update(cx, |s, cx| s.set_value("", window, cx));
                    self.mark_rules_dirty(cx);
                } else {
                    cx.notify();
                }
            }
            InputEvent::Focus | InputEvent::Blur => {
                cx.notify();
            }
        }
    }

    fn sync_textareas_from_lines(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.suppress_editor_sync = true;
        let active = self
            .lines
            .get(self.current_index)
            .cloned()
            .unwrap_or_default();
        let bulk = self.lines.join("\n");
        self.single_line_textarea
            .update(cx, |s, cx| s.set_value(active, window, cx));
        self.bulk_source_textarea
            .update(cx, |s, cx| s.set_value(bulk, window, cx));
        self.suppress_editor_sync = false;
    }

    fn on_active_line_changed(
        &mut self,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lines.is_empty() {
            self.lines.push(value);
            self.current_index = 0;
        } else {
            let idx = self.current_index.min(self.lines.len() - 1);
            self.lines[idx] = value;
            self.current_index = idx;
        }
        self.suppress_editor_sync = true;
        let bulk = self.lines.join("\n");
        self.bulk_source_textarea
            .update(cx, |s, cx| s.set_value(bulk, window, cx));
        self.suppress_editor_sync = false;
        self.refresh_library_tags_and_preview(cx);
        cx.notify();
    }

    fn on_bulk_source_changed(&mut self, raw: String, window: &mut Window, cx: &mut Context<Self>) {
        let new_lines: Vec<String> = raw.split('\n').map(|s| s.to_string()).collect();
        self.lines = if new_lines.len() == 1 && new_lines[0].is_empty() {
            Vec::new()
        } else {
            new_lines
        };
        self.current_index = if self.lines.is_empty() {
            0
        } else {
            self.current_index.min(self.lines.len() - 1)
        };
        self.suppress_editor_sync = true;
        let active = self
            .lines
            .get(self.current_index)
            .cloned()
            .unwrap_or_default();
        self.single_line_textarea
            .update(cx, |s, cx| s.set_value(active, window, cx));
        self.suppress_editor_sync = false;
        self.refresh_library_tags_and_preview(cx);
        cx.notify();
    }

    fn mark_rules_dirty(&mut self, cx: &mut Context<Self>) {
        self.is_dirty = true;
        if self.subsets.is_empty() {
            self.dict_active_subset_id = None;
        } else if self
            .dict_active_subset_id
            .is_none_or(|id| !self.subsets.iter().any(|s| s.id == id))
        {
            self.dict_active_subset_id = self.subsets.first().map(|s| s.id);
        }
        self.refresh_library_tags_and_preview(cx);
        if self.active_preset == "default" {
            self.schedule_default_rules_save(cx);
        }
        cx.notify();
    }

    fn schedule_default_rules_save(&mut self, cx: &mut Context<Self>) {
        self.save_seq = self.save_seq.wrapping_add(1);
        let seq = self.save_seq;
        let core = Arc::clone(&self.core);
        let subsets = self.subsets.clone();
        let word_groups = self.word_groups.clone();
        let registers = self.registers.clone();

        self._save_task = Some(cx.spawn(async move |weak, async_cx| {
            async_cx
                .background_executor()
                .timer(Duration::from_millis(SETTINGS_DEBOUNCE_MS))
                .await;
            let still_current = weak
                .read_with(async_cx, |this, _| {
                    this.save_seq == seq && this.active_preset == "default"
                })
                .unwrap_or(false);
            if !still_current {
                return;
            }
            let patch = serde_json::json!({
                "classifier": {
                    "subsets": subsets,
                    "wordGroups": word_groups,
                    "registers": registers,
                }
            });
            let _ = core.settings.patch(patch);
        }));
    }

    fn set_tag_font_size(&mut self, next: u32, cx: &mut Context<Self>) {
        let clamped = clamp_tag_size(next as i32);
        if self.tag_font_size == clamped {
            return;
        }
        self.tag_font_size = clamped;
        self.tag_picker_state
            .update(cx, |s, cx| s.set_font_size(clamped as f32, cx));

        self.size_save_seq = self.size_save_seq.wrapping_add(1);
        let seq = self.size_save_seq;
        let core = Arc::clone(&self.core);
        self._size_save_task = Some(cx.spawn(async move |weak, async_cx| {
            async_cx
                .background_executor()
                .timer(Duration::from_millis(SETTINGS_DEBOUNCE_MS))
                .await;
            let current = weak
                .read_with(async_cx, |this, _| this.size_save_seq == seq)
                .unwrap_or(false);
            if current {
                let _ = core
                    .settings
                    .patch(serde_json::json!({ "classifier": { "tagFontSize": clamped } }));
            }
        }));
        cx.notify();
    }

    fn refresh_library_tags_and_preview(&mut self, cx: &mut Context<Self>) {
        let unique = compute_unique_tags(&self.lines, &self.word_groups);
        let upstream = compute_upstream_claimed(&self.subsets, self.dict_active_subset_id, &unique);
        if unique != self.unique_tags {
            self.unique_tags = unique.clone();
            self.tag_picker_state.update(cx, |s, cx| {
                s.set_tags(unique, cx);
            });
        }
        let claimed_keys: HashSet<String> = upstream.keys().cloned().collect();
        self.upstream_claimed = upstream;
        self.tag_picker_state.update(cx, |s, cx| {
            s.upstream_claimed = claimed_keys;
            cx.notify();
        });
        self.schedule_live_preview(cx);
    }

    fn schedule_live_preview(&mut self, cx: &mut Context<Self>) {
        let line = self
            .lines
            .get(self.current_index)
            .cloned()
            .unwrap_or_default();
        if line.trim().is_empty() {
            self.preview_data = None;
            self.preview_register_id = 0;
            self._preview_task = None;
            return;
        }

        self.preview_seq = self.preview_seq.wrapping_add(1);
        let seq = self.preview_seq;
        let tax_subsets = to_taxonomy_subsets(&self.subsets);
        let tax_groups = to_taxonomy_word_groups(&self.word_groups);
        let tax_regs = to_taxonomy_registers(&self.registers);

        self._preview_task = Some(cx.spawn(async move |weak, async_cx| {
            async_cx
                .background_executor()
                .timer(Duration::from_millis(PREVIEW_DEBOUNCE_MS))
                .await;
            let line_bg = line.clone();
            let (prompt_res, reg_id) = async_cx
                .background_executor()
                .spawn(async move {
                    let p =
                        classify_prompts(std::slice::from_ref(&line_bg), &tax_subsets, &tax_groups)
                            .into_iter()
                            .next();
                    let r = if tax_regs.is_empty() {
                        0
                    } else {
                        classify_registers(&[line_bg], &tax_regs)
                            .into_iter()
                            .next()
                            .unwrap_or(0)
                    };
                    (p, r)
                })
                .await;
            let _ = weak.update(async_cx, |this, cx| {
                if this.preview_seq == seq {
                    this.preview_data = prompt_res;
                    this.preview_register_id = reg_id;
                    cx.notify();
                }
            });
        }));
    }

    fn sync_preset_select(&self, window: &mut Window, cx: &mut Context<Self>) {
        let opts = build_preset_options(&self.presets);
        let active = self.active_preset.clone();
        self.preset_select.update(cx, |s, cx| {
            s.set_items(SearchableVec::new(opts), window, cx);
            s.set_selected_value(&active, window, cx);
        });
    }

    fn request_load_preset(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if name == self.active_preset {
            return;
        }
        if self.is_dirty {
            let current = self.active_preset.clone();
            let next_name = name.clone();
            let entity = cx.entity().clone();
            let revert_entity = cx.entity().clone();
            window.open_alert_dialog(cx, move |alert, _, _| {
                let entity_ok = entity.clone();
                let revert = revert_entity.clone();
                let target = next_name.clone();
                let prev = current.clone();
                alert
                    .confirm()
                    .centered()
                    .width(px(420.))
                    .title("Discard Unsaved Preset Changes?")
                    .description(format!(
                        "Discard unsaved changes to preset '{prev}' and switch to '{target}'?"
                    ))
                    .ok_text("Switch")
                    .ok_variant(ButtonVariant::Warning)
                    .cancel_text("Cancel")
                    .on_ok(move |_, window, cx| {
                        entity_ok.update(cx, |this, cx| {
                            this.apply_load_preset(&target, window, cx);
                        });
                        true
                    })
                    .on_cancel(move |_, window, cx| {
                        revert.update(cx, |this, cx| {
                            this.sync_preset_select(window, cx);
                        });
                        true
                    })
            });
        } else {
            self.apply_load_preset(&name, window, cx);
        }
    }

    fn apply_load_preset(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let cls = self.core.settings.get().classifier;
        match load_preset_from_settings(&cls, name) {
            Ok(loaded) => {
                self.subsets = loaded.subsets;
                self.word_groups = loaded.word_groups;
                self.registers = loaded.registers;
                self.active_preset = name.to_string();
                self.is_dirty = false;
                self.dict_active_subset_id = self.subsets.first().map(|s| s.id);
                let _ = self
                    .core
                    .settings
                    .patch(serde_json::json!({ "classifier": { "lastPreset": name } }));
                self.sync_preset_select(window, cx);
                self.sync_rule_card_entities(window, cx);
                self.refresh_library_tags_and_preview(cx);
                self.emit_toast(
                    format!("Loaded preset: {name}"),
                    ToastLevel::Info,
                    window,
                    cx,
                );
                cx.notify();
            }
            Err(err) => {
                self.sync_preset_select(window, cx);
                self.emit_toast(err, ToastLevel::Error, window, cx);
            }
        }
    }

    fn begin_save_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial = if self.active_preset != "default" {
            self.active_preset.clone()
        } else {
            String::new()
        };
        self.naming_preset = Some(initial.clone());
        self.save_preset_input.update(cx, |s, cx| {
            s.set_value(initial, window, cx);
            s.focus_handle(cx).focus(window, cx);
        });
        cx.notify();
    }

    fn commit_save_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self
            .naming_preset
            .take()
            .unwrap_or_else(|| self.save_preset_input.read(cx).value().to_string())
            .trim()
            .to_string();
        if name.is_empty() || name == "default" {
            if !name.is_empty() {
                self.emit_toast(
                    "Preset name cannot be 'default'",
                    ToastLevel::Error,
                    window,
                    cx,
                );
            }
            cx.notify();
            return;
        }
        let preset = ClassifierPreset {
            subsets: self.subsets.clone(),
            word_groups: self.word_groups.clone(),
            registers: self.registers.clone(),
        };
        match save_preset_to_store(&self.core.settings, &name, &preset) {
            Ok(updated_cls) => {
                self.presets = updated_cls.presets;
                self.active_preset = name.clone();
                self.is_dirty = false;
                self.sync_preset_select(window, cx);
                self.emit_toast(
                    format!("Preset '{name}' saved"),
                    ToastLevel::Success,
                    window,
                    cx,
                );
                cx.notify();
            }
            Err(err) => {
                self.emit_toast(format!("Save failed: {err}"), ToastLevel::Error, window, cx);
            }
        }
    }

    fn confirm_delete_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_preset == "default" {
            return;
        }
        let name = self.active_preset.clone();
        let entity = cx.entity().clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let entity_ok = entity.clone();
            let target = name.clone();
            alert
                .confirm()
                .centered()
                .width(px(400.))
                .title("Delete Preset")
                .description(format!(
                    "Are you sure you want to delete preset '{target}'?"
                ))
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("Cancel")
                .on_ok(move |_, window, cx| {
                    entity_ok.update(cx, |this, cx| {
                        match delete_preset_from_store(&this.core.settings, &target) {
                            Ok(updated_cls) => {
                                this.presets = updated_cls.presets;
                                this.emit_toast(
                                    format!("Preset '{target}' deleted"),
                                    ToastLevel::Info,
                                    window,
                                    cx,
                                );
                                this.apply_load_preset("default", window, cx);
                            }
                            Err(err) => {
                                this.emit_toast(
                                    format!("Delete failed: {err}"),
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

    pub fn dialog_initial_dir(&self) -> Option<std::path::PathBuf> {
        self.viewer_folder
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| {
                self.core
                    .settings
                    .get()
                    .session
                    .folder_path
                    .filter(|s| !s.trim().is_empty())
                    .map(std::path::PathBuf::from)
            })
    }

    fn handle_import_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial_dir = self.dialog_initial_dir();
        let fut = win32_shell::open_file_dialog_with_filter_at(
            window,
            "Import Tag Taxonomy Config",
            "JSON",
            &["json"],
            initial_dir.as_deref(),
        );
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let Some(path) = fut.await else {
                return;
            };
            let content = cx
                .background_executor()
                .spawn(async move { std::fs::read_to_string(&path).map_err(|e| e.to_string()) })
                .await;
            let _ = cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| match content {
                    Ok(raw) => match preset_from_json(&raw) {
                        Ok(preset) => {
                            if !preset.subsets.is_empty() {
                                this.subsets = preset.subsets;
                            }
                            this.word_groups = preset.word_groups;
                            this.registers = preset.registers;
                            this.dict_active_subset_id = this.subsets.first().map(|s| s.id);
                            this.sync_rule_card_entities(window, cx);
                            this.mark_rules_dirty(cx);
                            this.emit_toast(
                                "Config imported successfully",
                                ToastLevel::Success,
                                window,
                                cx,
                            );
                        }
                        Err(err) => {
                            this.emit_toast(
                                format!("Import failed: {err}"),
                                ToastLevel::Error,
                                window,
                                cx,
                            );
                        }
                    },
                    Err(err) => {
                        this.emit_toast(
                            format!("Import failed: {err}"),
                            ToastLevel::Error,
                            window,
                            cx,
                        );
                    }
                });
            });
        })
        .detach();
    }

    fn handle_export_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let preset = ClassifierPreset {
            subsets: self.subsets.clone(),
            word_groups: self.word_groups.clone(),
            registers: self.registers.clone(),
        };
        let json = match preset_to_json(&preset) {
            Ok(s) => s,
            Err(err) => {
                self.emit_toast(
                    format!("Export failed: {err}"),
                    ToastLevel::Error,
                    window,
                    cx,
                );
                return;
            }
        };
        let initial_dir = self.dialog_initial_dir();
        let fut = win32_shell::save_file_dialog_with_filter_at(
            window,
            "Export Tag Taxonomy Config",
            "tag_classifier_settings.json",
            "JSON",
            &["json"],
            initial_dir.as_deref(),
        );
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let Some(path) = fut.await else {
                return;
            };
            let res = cx
                .background_executor()
                .spawn(async move { save_to_file(&path, &json) })
                .await;
            let _ = cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| match res {
                    Ok(()) => this.emit_toast(
                        "Config exported successfully",
                        ToastLevel::Success,
                        window,
                        cx,
                    ),
                    Err(err) => this.emit_toast(
                        format!("Export failed: {err}"),
                        ToastLevel::Error,
                        window,
                        cx,
                    ),
                });
            });
        })
        .detach();
    }

    fn confirm_replace_if_non_empty(
        &self,
        source_label: &str,
        window: &mut Window,
        cx: &mut App,
        on_confirmed: impl FnOnce(&mut Window, &mut App) + 'static,
    ) {
        let filled = self.lines.iter().filter(|l| !l.trim().is_empty()).count();
        // Defer when empty instead of invoking `on_confirmed` synchronously: this method is called
        // while `TaxonomyController` is mutably leased by its button click listener, so calling
        // `on_confirmed` inline would trigger a re-entrant entity lease panic when it updates
        // `TaxonomyController`.
        if filled == 0 {
            window.defer(cx, move |window, cx| {
                on_confirmed(window, cx);
            });
            return;
        }
        let plural = if filled == 1 { "" } else { "s" };
        let description = format!(
            "Replace the {filled} line{plural} in the editor with the prompts from {source_label}?"
        );
        type ConfirmOnceCell =
            std::rc::Rc<std::cell::RefCell<Option<Box<dyn FnOnce(&mut Window, &mut App)>>>>;
        let cb: ConfirmOnceCell =
            std::rc::Rc::new(std::cell::RefCell::new(Some(Box::new(on_confirmed))));
        window.open_alert_dialog(cx, move |alert, _, _| {
            let cb_ok = std::rc::Rc::clone(&cb);
            alert
                .confirm()
                .centered()
                .width(px(420.))
                .title("Replace Editor Lines?")
                .description(description.clone())
                .ok_text("Replace")
                .ok_variant(ButtonVariant::Warning)
                .cancel_text("Cancel")
                .on_ok(move |_, window, cx| {
                    if let Some(f) = cb_ok.borrow_mut().take() {
                        f(window, cx);
                    }
                    true
                })
        });
    }

    fn import_from_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.viewer_folder.clone().filter(|f| !f.trim().is_empty()) else {
            self.emit_toast(
                "Select a folder in ComfyView first",
                ToastLevel::Error,
                window,
                cx,
            );
            return;
        };
        let entity = cx.entity().clone();
        self.confirm_replace_if_non_empty("the open folder", window, cx, move |window, cx| {
            entity.update(cx, |this, cx| {
                this.is_running = true;
                cx.notify();
                let db = Arc::clone(&this.core.db);
                let recursive = this.core.settings.get().viewer.recursive;
                let folder_bg = folder.clone();
                let weak = cx.entity().downgrade();
                cx.spawn_in(window, async move |_, cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move {
                            db.read(|c| {
                                c.get_all_prompts(&folder_bg, recursive)
                                    .map_err(|e| e.to_string())
                            })
                        })
                        .await;
                    let _ = cx.update(|window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.is_running = false;
                            match res {
                                Ok(raw) => {
                                    let cleaned: Vec<String> = raw
                                        .into_iter()
                                        .map(|l| l.trim().to_string())
                                        .filter(|l| !l.is_empty())
                                        .collect();
                                    if cleaned.is_empty() {
                                        let suffix = if recursive {
                                            " (recursive)"
                                        } else {
                                            " — try enabling recursive"
                                        };
                                        this.emit_toast(
                                            format!("No indexed prompts in this folder{suffix}"),
                                            ToastLevel::Info,
                                            window,
                                            cx,
                                        );
                                    } else {
                                        this.import_prompts(cleaned, "open folder", window, cx);
                                    }
                                }
                                Err(err) => {
                                    this.emit_toast(
                                        format!("Import failed: {err}"),
                                        ToastLevel::Error,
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
            });
        });
    }

    fn import_from_workshop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(handler) = self.workshop_import_handler.clone() else {
            self.emit_toast(
                "No active images loaded in workshop",
                ToastLevel::Error,
                window,
                cx,
            );
            return;
        };
        let entity = cx.entity().clone();
        self.confirm_replace_if_non_empty("the Workshop images", window, cx, move |window, cx| {
            let weak = entity.downgrade();
            entity.update(cx, |this, cx| {
                this.is_running = true;
                cx.notify();
            });
            window
                .spawn(cx, async move |async_cx: &mut AsyncWindowContext| {
                    let prompts = async_cx
                        .background_executor()
                        .spawn(async move { handler() })
                        .await;
                    let _ = async_cx.update(|window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.is_running = false;
                            let non_empty: Vec<String> = prompts
                                .into_iter()
                                .filter(|l| !l.trim().is_empty())
                                .collect();
                            if non_empty.is_empty() {
                                this.emit_toast(
                                    "No prompts match current workshop filters",
                                    ToastLevel::Info,
                                    window,
                                    cx,
                                );
                            } else {
                                this.import_prompts(non_empty, "Workshop", window, cx);
                            }
                            cx.notify();
                        });
                    });
                })
                .detach();
        });
    }

    fn run_compile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lines.is_empty() || self.is_running {
            return;
        }
        self.is_running = true;
        cx.notify();

        let lines = self.lines.clone();
        let subsets = to_taxonomy_subsets(&self.subsets);
        let word_groups = to_taxonomy_word_groups(&self.word_groups);
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let results = cx
                .background_executor()
                .spawn(async move { classify_prompts(&lines, &subsets, &word_groups) })
                .await;
            let _ = cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.full_results = results;
                    this.has_processed = true;
                    this.is_running = false;
                    this.output_render_cap = OUTPUT_RENDER_CAP;
                    this.emit_toast("Compilation complete", ToastLevel::Success, window, cx);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn on_library_toggle_tag(&mut self, tag: &str, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_id) = self.dict_active_subset_id else {
            return;
        };
        let mode = self.dict_action_mode;
        if let Some(sub) = self.subsets.iter_mut().find(|s| s.id == active_id) {
            match mode {
                LibraryActionMode::Include => {
                    sub.keywords = toggle_var_tag(&sub.keywords, tag);
                }
                LibraryActionMode::Exclude => {
                    sub.exclude_keywords = toggle_var_tag(&sub.exclude_keywords, tag);
                }
            }
            self.mark_rules_dirty(cx);
        }
    }

    fn export_lines_to_txt(
        &mut self,
        default_name: &str,
        lines_to_export: Vec<String>,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut lines = lines_to_export
            .into_iter()
            .filter(|l| !l.trim().is_empty())
            .collect::<Vec<_>>();
        if self.remove_duplicates {
            let mut seen = HashSet::new();
            lines.retain(|l| seen.insert(l.clone()));
        }
        let body = lines.join("\n");
        let label_owned = label.to_string();
        let initial_dir = self.dialog_initial_dir();
        let fut = win32_shell::save_file_dialog_with_filter_at(
            window,
            "Export Classified Prompts",
            default_name,
            "Text",
            &["txt"],
            initial_dir.as_deref(),
        );
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let Some(path) = fut.await else {
                return;
            };
            let res = cx
                .background_executor()
                .spawn(async move { save_to_file(&path, &body) })
                .await;
            let _ = cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| match res {
                    Ok(()) => this.emit_toast(
                        format!("Saved: {label_owned}"),
                        ToastLevel::Success,
                        window,
                        cx,
                    ),
                    Err(err) => this.emit_toast(
                        format!("Export failed: {err}"),
                        ToastLevel::Error,
                        window,
                        cx,
                    ),
                });
            });
        })
        .detach();
    }

    fn add_rule_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.alloc_id();
        match self.rules_tab {
            RulesTab::Groups => {
                self.subsets.push(Subset {
                    id,
                    name: "New Group".to_string(),
                    keywords: Vec::new(),
                    exclude_keywords: Vec::new(),
                });
                self.dict_active_subset_id = Some(id);
            }
            RulesTab::Vars => {
                self.word_groups.push(WordGroup {
                    id,
                    name: "var".to_string(),
                    words: Vec::new(),
                });
            }
            RulesTab::Regs => {
                self.registers.push(Register {
                    id,
                    name: "register".to_string(),
                    keywords: Vec::new(),
                    exclude_keywords: Vec::new(),
                    is_fallback: None,
                });
            }
        }
        self.sync_rule_card_entities(window, cx);
        self.mark_rules_dirty(cx);
    }

    fn render_config_bar(&mut self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let mut bar = div()
            .h(px(34.))
            .px_2()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .bg(rgb(theme::SOLID_PANEL))
            .border_b_1()
            .border_color(rgba(theme::BORDER_SUBTLE));

        let mut left = div()
            .flex()
            .items_center()
            .gap_1p5()
            .min_w_0()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(theme::TEXT_PRIMARY))
                    .child("Tag Taxonomy"),
            )
            .child(div().w(px(1.)).h(px(14.)).bg(rgba(theme::BORDER_DEFAULT)))
            .child(
                div()
                    .w(px(140.))
                    .child(Select::new(&self.preset_select).xsmall()),
            );

        if let Some(naming) = &self.naming_preset {
            let can_save = !naming.trim().is_empty() && naming.trim() != "default";
            left = left
                .child(
                    div()
                        .w(px(130.))
                        .child(Input::new(&self.save_preset_input).xsmall()),
                )
                .child(
                    Button::new("tax-preset-commit")
                        .xsmall()
                        .primary()
                        .disabled(!can_save)
                        .icon(Icon::new(IconName::Check))
                        .tooltip("Save preset (Enter)")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.commit_save_preset(window, cx);
                        })),
                )
                .child(
                    Button::new("tax-preset-cancel")
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(IconName::Close))
                        .tooltip("Cancel (Esc)")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.naming_preset = None;
                            cx.notify();
                        })),
                );
        } else {
            left = left.child(
                Button::new("tax-preset-save")
                    .xsmall()
                    .ghost()
                    .label("Save")
                    .tooltip("Save current rules as a preset")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.begin_save_preset(window, cx);
                    })),
            );
            if self.active_preset != "default" {
                left = left.child(
                    Button::new("tax-preset-delete")
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(AssetIconName::Trash))
                        .tooltip(format!("Delete preset '{}'", self.active_preset))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.confirm_delete_preset(window, cx);
                        })),
                );
            }
        }

        left = left
            .child(div().w(px(1.)).h(px(14.)).bg(rgba(theme::BORDER_DEFAULT)))
            .child(
                Button::new("tax-import-json")
                    .xsmall()
                    .ghost()
                    .label("Import JSON")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.handle_import_json(window, cx);
                    })),
            )
            .child(
                Button::new("tax-export-json")
                    .xsmall()
                    .ghost()
                    .label("Export JSON")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.handle_export_json(window, cx);
                    })),
            );

        let right = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(format!(
                        "{} lines · {} unique tags",
                        self.lines.len(),
                        self.unique_tags.len()
                    )),
            )
            .child(
                Button::new("tax-toggle-output")
                    .xsmall()
                    .with_variant(if self.is_right_sidebar_open {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .label("Output")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.is_right_sidebar_open = !this.is_right_sidebar_open;
                        cx.notify();
                    })),
            );

        bar = bar.child(left).child(right);
        bar
    }

    fn render_rules_rail(&mut self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let tabs = [
            (RulesTab::Groups, "Groups", self.subsets.len()),
            (RulesTab::Vars, "Vars", self.word_groups.len()),
            (RulesTab::Regs, "Regs", self.registers.len()),
        ];

        let mut tab_row = div().flex().items_center().gap_1().flex_1().min_w_0();
        for (tab, label, count) in tabs {
            let active = self.rules_tab == tab;
            tab_row = tab_row.child(
                Button::new(("tax-rules-tab", tab as usize))
                    .xsmall()
                    .with_variant(if active {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .label(format!("{label} ({count})"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.rules_tab = tab;
                        cx.notify();
                    })),
            );
        }

        let header = div()
            .h(px(30.))
            .px_1p5()
            .flex()
            .items_center()
            .gap_1()
            .bg(rgb(theme::SOLID_PANEL))
            .border_b_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .child(tab_row)
            .child(
                Button::new("tax-rules-add")
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(IconName::Plus))
                    .tooltip("Add rule")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.add_rule_item(window, cx);
                    })),
            );

        let body_items: Vec<AnyElement> = match self.rules_tab {
            RulesTab::Groups => self.render_groups_list(cx),
            RulesTab::Vars => self.render_vars_list(cx),
            RulesTab::Regs => self.render_regs_list(cx),
        };

        div()
            .w(px(278.))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .min_h_0()
            .bg(rgb(theme::SOLID_NESTED))
            .border_r_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .child(header)
            .child(
                div()
                    .id("tax-rules-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p_1p5()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .children(body_items),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_tag_chip_editor(
        &self,
        id_prefix: String,
        tags: &[String],
        input_entity: Option<&Entity<InputState>>,
        is_exclude: bool,
        is_var_words: bool,
        on_remove: impl Fn(&mut Self, String, &mut Context<Self>) + Clone + 'static,
        on_pick_suggestion: impl Fn(&mut Self, String, &mut Window, &mut Context<Self>)
            + Clone
            + 'static,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let (chip_bg, chip_border, chip_fg) = if is_exclude {
            (
                theme::TINT_DANGER,
                theme::ACCENT_RED,
                theme::ACCENT_RED_TEXT,
            )
        } else if is_var_words {
            (
                theme::TINT_SUCCESS,
                theme::ACCENT_EMERALD,
                theme::ACCENT_EMERALD_TEXT,
            )
        } else {
            (
                theme::TINT_INFO,
                theme::ACCENT_BLUE,
                theme::ACCENT_BLUE_TEXT,
            )
        };

        let mut chips = div().flex().flex_wrap().gap_1();
        for (i, tag) in tags.iter().enumerate() {
            let tag_rm = tag.clone();
            let rm_cb = on_remove.clone();
            chips = chips.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(rgb(chip_bg))
                    .border_1()
                    .border_color(rgb(chip_border))
                    .child(
                        div()
                            .text_size(px(self.tag_font_size as f32))
                            .text_color(rgb(chip_fg))
                            .child(tag.clone()),
                    )
                    .child(
                        Button::new(SharedString::from(format!("{id_prefix}-rm-{i}")))
                            .xsmall()
                            .ghost()
                            .icon(Icon::new(IconName::Close))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                rm_cb(this, tag_rm.clone(), cx);
                            })),
                    ),
            );
        }

        let mut box_div = div()
            .p_1()
            .rounded_md()
            .bg(rgb(theme::SOLID_BASE))
            .border_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .flex()
            .flex_col()
            .gap_1()
            .when(!tags.is_empty(), |d| d.child(chips));

        if let Some(ent) = input_entity {
            let typed = ent.read(cx).value().trim().to_lowercase();
            let suggestions: Vec<String> = if !typed.is_empty() {
                self.unique_tags
                    .iter()
                    .filter(|t| {
                        t.contains(&typed) && !tags.iter().any(|ex| ex.eq_ignore_ascii_case(t))
                    })
                    .take(6)
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            };

            box_div = box_div.child(Input::new(ent).xsmall());
            if !suggestions.is_empty() {
                let mut sug_row = div().flex().flex_wrap().gap_1();
                for (si, sug) in suggestions.into_iter().enumerate() {
                    let sug_val = sug.clone();
                    let pick_cb = on_pick_suggestion.clone();
                    let inp = ent.clone();
                    sug_row = sug_row.child(
                        Button::new(SharedString::from(format!("{id_prefix}-sug-{si}")))
                            .xsmall()
                            .ghost()
                            .label(sug)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                pick_cb(this, sug_val.clone(), window, cx);
                                inp.update(cx, |s, cx| s.set_value("", window, cx));
                            })),
                    );
                }
                box_div = box_div.child(sug_row);
            }
        }
        box_div
    }

    fn render_groups_list(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let len = self.subsets.len();
        let subsets = self.subsets.clone();
        subsets
            .into_iter()
            .enumerate()
            .map(|(idx, sub)| {
                let id = sub.id;
                let is_active = self.dict_active_subset_id == Some(id);
                let is_active_in_lib = is_active && self.view_mode == TaxonomyViewMode::Library;
                let is_collapsed = self.collapsed_subsets.contains(&id);
                let inputs = self.subset_inputs.get(&id);
                let name_ent = inputs.map(|i| i.name.clone());
                let inc_ent = inputs.map(|i| i.include.clone());
                let exc_ent = inputs.map(|i| i.exclude.clone());

                let mut header = div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new(("tax-sub-col", id as usize))
                            .xsmall()
                            .ghost()
                            .icon(Icon::new(if is_collapsed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            }))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.collapsed_subsets.remove(&id) {
                                    this.collapsed_subsets.insert(id);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("tax-sub-act", id as usize))
                            .xsmall()
                            .with_variant(if is_active {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Secondary
                            })
                            .label(format!("{}", idx + 1))
                            .tooltip("Activate this group for the Library view")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dict_active_subset_id = Some(id);
                                this.refresh_library_tags_and_preview(cx);
                                cx.notify();
                            })),
                    );

                if let Some(ne) = name_ent {
                    header = header.child(div().flex_1().min_w_0().child(Input::new(&ne).xsmall()));
                }
                if is_active_in_lib {
                    header = header.child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                            .child("●"),
                    );
                }

                if is_collapsed {
                    header =
                        header.child(div().text_xs().text_color(rgb(theme::TEXT_MUTED)).child(
                            format!("{}/{}", sub.keywords.len(), sub.exclude_keywords.len()),
                        ));
                } else {
                    header = header
                        .child(
                            Button::new(("tax-sub-up", id as usize))
                                .xsmall()
                                .ghost()
                                .disabled(idx == 0)
                                .icon(Icon::new(IconName::ChevronUp))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if idx > 0 && idx < this.subsets.len() {
                                        this.subsets.swap(idx, idx - 1);
                                        this.mark_rules_dirty(cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new(("tax-sub-dn", id as usize))
                                .xsmall()
                                .ghost()
                                .disabled(idx + 1 >= len)
                                .icon(Icon::new(IconName::ChevronDown))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if idx + 1 < this.subsets.len() {
                                        this.subsets.swap(idx, idx + 1);
                                        this.mark_rules_dirty(cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new(("tax-sub-del", id as usize))
                                .xsmall()
                                .ghost()
                                .icon(Icon::new(AssetIconName::Trash))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.subsets.retain(|s| s.id != id);
                                    this.sync_rule_card_entities(window, cx);
                                    this.mark_rules_dirty(cx);
                                })),
                        );
                }

                let mut card = div()
                    .p_1p5()
                    .rounded_md()
                    .bg(rgb(if is_active_in_lib {
                        theme::SOLID_ELEMENT
                    } else {
                        theme::SOLID_CARD
                    }))
                    .border_1()
                    .border_color(if is_active_in_lib {
                        rgb(theme::ACCENT_BLUE_LIGHT)
                    } else {
                        rgba(theme::BORDER_SUBTLE)
                    })
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(header);

                if !is_collapsed {
                    let inc_box = self.render_tag_chip_editor(
                        format!("sub-inc-{id}"),
                        &sub.keywords,
                        inc_ent.as_ref(),
                        false,
                        false,
                        move |this, tag, cx| {
                            if let Some(target) = this.subsets.iter_mut().find(|s| s.id == id) {
                                target.keywords.retain(|t| t != &tag);
                                this.mark_rules_dirty(cx);
                            }
                        },
                        move |this, tag, _window, cx| {
                            if let Some(target) = this.subsets.iter_mut().find(|s| s.id == id) {
                                merge_unique_tags(&mut target.keywords, &[tag]);
                                this.mark_rules_dirty(cx);
                            }
                        },
                        cx,
                    );
                    let exc_box = self.render_tag_chip_editor(
                        format!("sub-exc-{id}"),
                        &sub.exclude_keywords,
                        exc_ent.as_ref(),
                        true,
                        false,
                        move |this, tag, cx| {
                            if let Some(target) = this.subsets.iter_mut().find(|s| s.id == id) {
                                target.exclude_keywords.retain(|t| t != &tag);
                                this.mark_rules_dirty(cx);
                            }
                        },
                        move |this, tag, _window, cx| {
                            if let Some(target) = this.subsets.iter_mut().find(|s| s.id == id) {
                                merge_unique_tags(&mut target.exclude_keywords, &[tag]);
                                this.mark_rules_dirty(cx);
                            }
                        },
                        cx,
                    );
                    card = card.child(inc_box).child(exc_box);
                }

                card.into_any_element()
            })
            .collect()
    }

    fn render_vars_list(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.word_groups.is_empty() {
            return vec![div()
                .p_2()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("No variables. A variable collapses interchangeable tags into one placeholder — define {color} as red, blue, pink… and a rule matching {color} dress catches every colour."),
                )
                .child(
                    Button::new("tax-vars-empty-add")
                        .xsmall()
                        .secondary()
                        .label("+ Add variable")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_rule_item(window, cx);
                        })),
                )
                .into_any_element()];
        }

        let groups = self.word_groups.clone();
        groups
            .into_iter()
            .map(|wg| {
                let id = wg.id;
                let inputs = self.var_inputs.get(&id);
                let name_ent = inputs.map(|i| i.name.clone());
                let words_ent = inputs.map(|i| i.words.clone());

                let mut header = div().flex().items_center().gap_1().child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(theme::ACCENT_AMBER_TEXT))
                        .child("{"),
                );
                if let Some(ne) = name_ent {
                    header = header.child(div().flex_1().min_w_0().child(Input::new(&ne).xsmall()));
                }
                header = header
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::ACCENT_AMBER_TEXT))
                            .child("}"),
                    )
                    .child(
                        Button::new(("tax-var-del", id as usize))
                            .xsmall()
                            .ghost()
                            .icon(Icon::new(AssetIconName::Trash))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.word_groups.retain(|w| w.id != id);
                                this.sync_rule_card_entities(window, cx);
                                this.mark_rules_dirty(cx);
                            })),
                    );

                let words_box = self.render_tag_chip_editor(
                    format!("var-words-{id}"),
                    &wg.words,
                    words_ent.as_ref(),
                    false,
                    true,
                    move |this, tag, cx| {
                        if let Some(target) = this.word_groups.iter_mut().find(|w| w.id == id) {
                            target.words.retain(|t| t != &tag);
                            this.mark_rules_dirty(cx);
                        }
                    },
                    move |this, tag, _window, cx| {
                        if let Some(target) = this.word_groups.iter_mut().find(|w| w.id == id) {
                            merge_unique_tags(&mut target.words, &[tag]);
                            this.mark_rules_dirty(cx);
                        }
                    },
                    cx,
                );

                div()
                    .p_1p5()
                    .rounded_md()
                    .bg(rgb(theme::SOLID_CARD))
                    .border_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(header)
                    .child(words_box)
                    .into_any_element()
            })
            .collect()
    }

    fn render_regs_list(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.registers.is_empty() {
            return vec![div()
                .p_2()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("No registers — output is split by SFW/NSFW mode instead. Registers partition prompts by scene (explicit / exposure / daily)."),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Button::new("tax-regs-defaults")
                                .xsmall()
                                .secondary()
                                .label("Add defaults")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let base = this.alloc_id();
                                    this.next_id = base + 3;
                                    this.registers = default_registers_seed(base);
                                    this.sync_rule_card_entities(window, cx);
                                    this.mark_rules_dirty(cx);
                                })),
                        )
                        .child(
                            Button::new("tax-regs-blank")
                                .xsmall()
                                .ghost()
                                .label("+ Blank")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.add_rule_item(window, cx);
                                })),
                        ),
                )
                .into_any_element()];
        }

        let regs = self.registers.clone();
        let len = regs.len();
        regs.into_iter()
            .enumerate()
            .map(|(idx, reg)| {
                let id = reg.id;
                let is_fallback = reg.is_fallback.unwrap_or(false);
                let inputs = self.register_inputs.get(&id);
                let name_ent = inputs.map(|i| i.name.clone());
                let inc_ent = inputs.map(|i| i.include.clone());
                let exc_ent = inputs.map(|i| i.exclude.clone());

                let mut header = div().flex().items_center().gap_1().child(
                    div()
                        .w(px(18.))
                        .h(px(18.))
                        .rounded_sm()
                        .bg(rgb(theme::TINT_VIOLET))
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(theme::ACCENT_PURPLE_TEXT))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(format!("{}", idx + 1)),
                );
                if let Some(ne) = name_ent {
                    header = header.child(div().flex_1().min_w_0().child(Input::new(&ne).xsmall()));
                }
                header = header
                    .child(
                        Checkbox::new(("tax-reg-fb", id as usize))
                            .xsmall()
                            .checked(is_fallback)
                            .label("Fallback")
                            .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                                if let Some(target) = this.registers.iter_mut().find(|r| r.id == id)
                                {
                                    target.is_fallback = Some(*checked);
                                    this.mark_rules_dirty(cx);
                                }
                            })),
                    )
                    .child(
                        Button::new(("tax-reg-up", id as usize))
                            .xsmall()
                            .ghost()
                            .disabled(idx == 0)
                            .icon(Icon::new(IconName::ChevronUp))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if idx > 0 && idx < this.registers.len() {
                                    this.registers.swap(idx, idx - 1);
                                    this.mark_rules_dirty(cx);
                                }
                            })),
                    )
                    .child(
                        Button::new(("tax-reg-dn", id as usize))
                            .xsmall()
                            .ghost()
                            .disabled(idx + 1 >= len)
                            .icon(Icon::new(IconName::ChevronDown))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if idx + 1 < this.registers.len() {
                                    this.registers.swap(idx, idx + 1);
                                    this.mark_rules_dirty(cx);
                                }
                            })),
                    )
                    .child(
                        Button::new(("tax-reg-del", id as usize))
                            .xsmall()
                            .ghost()
                            .icon(Icon::new(AssetIconName::Trash))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.registers.retain(|r| r.id != id);
                                this.sync_rule_card_entities(window, cx);
                                this.mark_rules_dirty(cx);
                            })),
                    );

                let mut card = div()
                    .p_1p5()
                    .rounded_md()
                    .bg(rgb(theme::SOLID_CARD))
                    .border_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(header);

                if !is_fallback {
                    let inc_box = self.render_tag_chip_editor(
                        format!("reg-inc-{id}"),
                        &reg.keywords,
                        inc_ent.as_ref(),
                        false,
                        false,
                        move |this, tag, cx| {
                            if let Some(target) = this.registers.iter_mut().find(|r| r.id == id) {
                                target.keywords.retain(|t| t != &tag);
                                this.mark_rules_dirty(cx);
                            }
                        },
                        move |this, tag, _window, cx| {
                            if let Some(target) = this.registers.iter_mut().find(|r| r.id == id) {
                                merge_unique_tags(&mut target.keywords, &[tag]);
                                this.mark_rules_dirty(cx);
                            }
                        },
                        cx,
                    );
                    let exc_box = self.render_tag_chip_editor(
                        format!("reg-exc-{id}"),
                        &reg.exclude_keywords,
                        exc_ent.as_ref(),
                        true,
                        false,
                        move |this, tag, cx| {
                            if let Some(target) = this.registers.iter_mut().find(|r| r.id == id) {
                                target.exclude_keywords.retain(|t| t != &tag);
                                this.mark_rules_dirty(cx);
                            }
                        },
                        move |this, tag, _window, cx| {
                            if let Some(target) = this.registers.iter_mut().find(|r| r.id == id) {
                                merge_unique_tags(&mut target.exclude_keywords, &[tag]);
                                this.mark_rules_dirty(cx);
                            }
                        },
                        cx,
                    );
                    card = card.child(inc_box).child(exc_box);
                }

                card.into_any_element()
            })
            .collect()
    }

    fn render_workstation_toolbar(&mut self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let mode_items = [
            (TaxonomyViewMode::Editor, "Editor"),
            (TaxonomyViewMode::Source, "Source"),
            (TaxonomyViewMode::Library, "Library"),
        ];

        let mut mode_row = div()
            .flex()
            .items_center()
            .gap_0p5()
            .p_0p5()
            .rounded_md()
            .bg(rgb(theme::SOLID_BASE))
            .border_1()
            .border_color(rgba(theme::BORDER_SUBTLE));
        for (mode, label) in mode_items {
            mode_row = mode_row.child(
                Button::new(("tax-view-mode", mode as usize))
                    .xsmall()
                    .with_variant(if self.view_mode == mode {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .label(label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.view_mode = mode;
                        this.sync_textareas_from_lines(window, cx);
                        cx.notify();
                    })),
            );
        }

        let mut bar = div()
            .min_h(px(34.))
            .px_2()
            .py_1()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .bg(rgb(theme::SOLID_PANEL))
            .border_b_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .child(mode_row);

        if self.view_mode == TaxonomyViewMode::Editor {
            let reg_name = self
                .registers
                .iter()
                .find(|r| r.id == self.preview_register_id)
                .map(|r| r.name.clone());
            let total_lines = self.lines.len();
            let line_num = if total_lines == 0 {
                0
            } else {
                self.current_index + 1
            };

            bar = bar
                .child(div().w(px(1.)).h(px(14.)).bg(rgba(theme::BORDER_DEFAULT)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            Button::new("tax-line-prev")
                                .xsmall()
                                .ghost()
                                .disabled(self.current_index == 0)
                                .icon(Icon::new(IconName::ChevronLeft))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if this.current_index > 0 {
                                        this.current_index -= 1;
                                        this.sync_textareas_from_lines(window, cx);
                                        this.schedule_live_preview(cx);
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            Button::new("tax-line-next")
                                .xsmall()
                                .ghost()
                                .disabled(self.current_index + 1 >= total_lines)
                                .icon(Icon::new(IconName::ChevronRight))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if this.current_index + 1 < this.lines.len() {
                                        this.current_index += 1;
                                        this.sync_textareas_from_lines(window, cx);
                                        this.schedule_live_preview(cx);
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                                .child(format!("#L-{:04} / {}", line_num, total_lines)),
                        )
                        .child(
                            Button::new("tax-line-insert")
                                .xsmall()
                                .ghost()
                                .icon(Icon::new(IconName::Plus))
                                .tooltip("Insert prompt line")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if this.lines.is_empty() {
                                        this.lines.push(String::new());
                                        this.current_index = 0;
                                    } else {
                                        let idx = this.current_index.min(this.lines.len() - 1);
                                        this.lines.insert(idx + 1, String::new());
                                        this.current_index = idx + 1;
                                    }
                                    this.sync_textareas_from_lines(window, cx);
                                    this.refresh_library_tags_and_preview(cx);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("tax-line-delete")
                                .xsmall()
                                .ghost()
                                .disabled(total_lines <= 1)
                                .icon(Icon::new(AssetIconName::Trash))
                                .tooltip("Delete current prompt line")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if this.lines.len() <= 1 {
                                        return;
                                    }
                                    let idx = this.current_index.min(this.lines.len() - 1);
                                    this.lines.remove(idx);
                                    this.current_index =
                                        idx.saturating_sub(1).min(this.lines.len() - 1);
                                    this.sync_textareas_from_lines(window, cx);
                                    this.refresh_library_tags_and_preview(cx);
                                    cx.notify();
                                })),
                        ),
                );

            if let Some(rname) = reg_name {
                bar = bar.child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(theme::TINT_VIOLET))
                        .border_1()
                        .border_color(rgb(theme::ACCENT_PURPLE))
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(theme::ACCENT_PURPLE_TEXT))
                        .child(rname),
                );
            }
        }

        let size_control = div()
            .flex()
            .items_center()
            .gap_0p5()
            .px_1()
            .rounded_md()
            .bg(rgb(theme::SOLID_BASE))
            .border_1()
            .border_color(rgba(theme::BORDER_DEFAULT))
            .child(
                Button::new("tax-size-dec")
                    .xsmall()
                    .ghost()
                    .disabled(self.tag_font_size <= TAG_SIZE_MIN)
                    .icon(Icon::new(IconName::Minus))
                    .tooltip("Smaller tag text")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_tag_font_size(this.tag_font_size.saturating_sub(1), cx);
                    })),
            )
            .child(
                div()
                    .id("tax-size-readout")
                    .px_1p5()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(theme::TEXT_PRIMARY))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, ev: &ClickEvent, _, cx| {
                        if ev.click_count() >= 2 {
                            this.set_tag_font_size(TAG_SIZE_DEFAULT, cx);
                        }
                    }))
                    .child(format!("{}px", self.tag_font_size)),
            )
            .child(
                Button::new("tax-size-inc")
                    .xsmall()
                    .ghost()
                    .disabled(self.tag_font_size >= TAG_SIZE_MAX)
                    .icon(Icon::new(IconName::Plus))
                    .tooltip("Larger tag text")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_tag_font_size(this.tag_font_size.saturating_add(1), cx);
                    })),
            );

        bar.child(div().flex_1())
            .child(size_control)
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new("tax-import-folder")
                            .xsmall()
                            .secondary()
                            .disabled(self.is_running)
                            .icon(Icon::new(IconName::Folder))
                            .label("Folder")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.import_from_folder(window, cx);
                            })),
                    )
                    .child(
                        Button::new("tax-import-workshop")
                            .debug_selector(|| "tax-import-workshop".to_string())
                            .xsmall()
                            .secondary()
                            .disabled(self.is_running)
                            .label("Workshop")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.import_from_workshop(window, cx);
                            })),
                    )
                    .child(
                        Button::new("tax-compile")
                            .xsmall()
                            .primary()
                            .disabled(self.is_running || self.lines.is_empty())
                            .label(if self.is_running {
                                "Compiling…"
                            } else {
                                "Compile"
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.run_compile(window, cx);
                            })),
                    ),
            )
    }

    fn render_center_canvas(&mut self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let body = match self.view_mode {
            TaxonomyViewMode::Editor => self.render_single_editor(cx),
            TaxonomyViewMode::Source => self.render_bulk_source(cx),
            TaxonomyViewMode::Library => self.render_library_view(cx),
        };

        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(theme::SOLID_SURFACE_ELEVATED))
            .child(self.render_workstation_toolbar(cx))
            .child(div().flex_1().min_h_0().p_2().flex().flex_col().child(body))
    }

    fn render_single_editor(&mut self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let flow_header = div()
            .h(px(28.))
            .px_2()
            .flex()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .child(
                Button::new("tax-flow-collapse")
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(if self.flow_collapsed {
                        IconName::ChevronRight
                    } else {
                        IconName::ChevronDown
                    }))
                    .label("Flow Result")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.flow_collapsed = !this.flow_collapsed;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                    .child("Live"),
            );

        let mut flow_panel = div()
            .flex_shrink_0()
            .rounded_md()
            .bg(rgb(theme::SOLID_PANEL))
            .border_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(flow_header);

        if !self.flow_collapsed {
            let mut rows = div()
                .id("tax-flow-scroll")
                .h(px(220.))
                .overflow_y_scrollbar()
                .p_2()
                .flex()
                .flex_col()
                .gap_1p5();

            if let Some(preview) = &self.preview_data {
                for bucket in &preview.data {
                    let is_unclassified = bucket.id == 0;
                    let mut chips = div().flex_1().min_w_0().flex().flex_wrap().gap_1();
                    if bucket.matches.is_empty() {
                        chips = chips.child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_FAINT))
                                .child("No match"),
                        );
                    } else {
                        for m in &bucket.matches {
                            chips = chips.child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(rgb(if is_unclassified {
                                        theme::SOLID_CARD
                                    } else {
                                        theme::TINT_INFO
                                    }))
                                    .border_1()
                                    .border_color(if is_unclassified {
                                        rgba(theme::BORDER_SUBTLE)
                                    } else {
                                        rgb(theme::ACCENT_BLUE)
                                    })
                                    .text_size(px(self.tag_font_size as f32))
                                    .text_color(rgb(if is_unclassified {
                                        theme::TEXT_SECONDARY
                                    } else {
                                        theme::ACCENT_BLUE_TEXT
                                    }))
                                    .child(m.clone()),
                            );
                        }
                    }

                    rows = rows.child(
                        div()
                            .flex()
                            .items_start()
                            .gap_2()
                            .pb_1()
                            .border_b_1()
                            .border_color(rgba(theme::BORDER_SUBTLE))
                            .child(
                                div()
                                    .w(px(96.))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(if is_unclassified {
                                        theme::TEXT_MUTED
                                    } else {
                                        theme::ACCENT_BLUE_TEXT
                                    }))
                                    .truncate()
                                    .child(bucket.name.clone()),
                            )
                            .child(chips),
                    );
                }
            } else {
                rows = rows.child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("Type a prompt to see it classified"),
                );
            }
            flow_panel = flow_panel.child(rows);
        }

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_h(px(120.))
                    .child(Textarea::new(&self.single_line_textarea).h_full()),
            )
            .child(flow_panel)
    }

    fn render_bulk_source(&mut self, _cx: &mut Context<Self>) -> gpui_kit::Div {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(Textarea::new(&self.bulk_source_textarea).h_full())
    }

    fn render_library_view(&mut self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let mut target_pills = div().flex().flex_wrap().items_center().gap_1();
        for sub in &self.subsets {
            let sid = sub.id;
            let active = self.dict_active_subset_id == Some(sid);
            target_pills = target_pills.child(
                Button::new(("tax-lib-target", sid as usize))
                    .xsmall()
                    .with_variant(if active {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Secondary
                    })
                    .label(sub.name.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.dict_active_subset_id = Some(sid);
                        this.refresh_library_tags_and_preview(cx);
                        cx.notify();
                    })),
            );
        }

        let action_toggle = div()
            .flex()
            .items_center()
            .gap_0p5()
            .p_0p5()
            .rounded_md()
            .bg(rgb(theme::SOLID_BASE))
            .border_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .child(
                Button::new("tax-lib-inc")
                    .xsmall()
                    .with_variant(if self.dict_action_mode == LibraryActionMode::Include {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .label("Include +")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.dict_action_mode = LibraryActionMode::Include;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("tax-lib-exc")
                    .xsmall()
                    .with_variant(if self.dict_action_mode == LibraryActionMode::Exclude {
                        ButtonVariant::Danger
                    } else {
                        ButtonVariant::Ghost
                    })
                    .label("Exclude −")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.dict_action_mode = LibraryActionMode::Exclude;
                        cx.notify();
                    })),
            );

        let top_controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("Target"),
            )
            .child(target_pills)
            .child(action_toggle)
            .child(render_tag_picker_toolbar(&self.tag_picker_state, cx))
            .child(
                div().w(px(200.)).child(
                    Input::new(&self.library_search_input)
                        .xsmall()
                        .cleanable(true),
                ),
            );

        let active_sub = self
            .subsets
            .iter()
            .find(|s| Some(s.id) == self.dict_active_subset_id)
            .cloned();
        let upstream = self.upstream_claimed.clone();
        let entity = cx.entity().clone();

        let grid_box = if self.unique_tags.is_empty() {
            div()
                .flex_1()
                .min_h_0()
                .rounded_md()
                .bg(rgb(theme::SOLID_BASE))
                .border_1()
                .border_color(rgba(theme::BORDER_SUBTLE))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("No tags yet — import prompts to populate the library"),
                )
        } else {
            div()
                .flex_1()
                .min_h_0()
                .rounded_md()
                .bg(rgb(theme::SOLID_BASE))
                .border_1()
                .border_color(rgba(theme::BORDER_SUBTLE))
                .child(
                    TagPickerGrid::new("tax-library-tag-grid", self.tag_picker_state.clone(), cx)
                        .resolve_visual(move |tag, _| {
                            resolve_library_tag_visual(tag, active_sub.as_ref(), &upstream)
                        })
                        .on_toggle(move |tag, window, cx| {
                            let tag_owned = tag.to_string();
                            entity.update(cx, |this, cx| {
                                this.on_library_toggle_tag(&tag_owned, window, cx);
                            });
                        }),
                )
        };

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(top_controls)
            .child(grid_box)
    }

    fn render_output_panel(&mut self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let mut rail = div()
            .w(px(296.))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .min_h_0()
            .bg(rgb(theme::SOLID_NESTED))
            .border_l_1()
            .border_color(rgba(theme::BORDER_SUBTLE));

        if !self.has_processed {
            return rail.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .p_4()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child("System idle"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("Compile to explore results"),
                    ),
            );
        }

        let mut subset_buttons = div().flex().flex_wrap().gap_1();
        for sub in self.subsets.clone() {
            let sid = sub.id;
            let sname = sub.name.clone();
            subset_buttons = subset_buttons.child(
                Button::new(("tax-out-exp", sid as usize))
                    .xsmall()
                    .secondary()
                    .label(sname.clone())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let lines: Vec<String> = this
                            .full_results
                            .iter()
                            .map(|res| {
                                res.data
                                    .iter()
                                    .find(|s| s.id == sid)
                                    .map(|s| s.matches.join(", "))
                                    .unwrap_or_default()
                            })
                            .collect();
                        let fname = format!("tags_{}.txt", sname.to_lowercase());
                        this.export_lines_to_txt(&fname, lines, &sname, window, cx);
                    })),
            );
        }
        subset_buttons = subset_buttons.child(
            Button::new("tax-out-exp-unclassified")
                .xsmall()
                .danger()
                .label("Unclassified")
                .on_click(cx.listener(|this, _, window, cx| {
                    let lines: Vec<String> = this
                        .full_results
                        .iter()
                        .map(|res| {
                            res.data
                                .iter()
                                .find(|s| s.id == 0)
                                .map(|s| s.matches.join(", "))
                                .unwrap_or_default()
                        })
                        .collect();
                    this.export_lines_to_txt(
                        "tags_unclassified.txt",
                        lines,
                        "Unclassified",
                        window,
                        cx,
                    );
                })),
        );

        let top_header = div()
            .p_2()
            .bg(rgb(theme::SOLID_PANEL))
            .border_b_1()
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
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child(format!("{} records", self.full_results.len())),
                    )
                    .child(
                        Checkbox::new("tax-out-unique")
                            .xsmall()
                            .checked(self.remove_duplicates)
                            .label("Unique only")
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.remove_duplicates = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("tax-out-export-all")
                            .xsmall()
                            .primary()
                            .label("Export All")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let lines: Vec<String> = this
                                    .full_results
                                    .iter()
                                    .map(|res| {
                                        res.data
                                            .iter()
                                            .flat_map(|s| s.matches.iter().cloned())
                                            .collect::<Vec<_>>()
                                            .join(", ")
                                    })
                                    .collect();
                                this.export_lines_to_txt(
                                    "tags_all_merged.txt",
                                    lines,
                                    "All",
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
            .child(subset_buttons);

        let total = self.full_results.len();
        let cap = self.output_render_cap.min(total);
        let mut records_list = div()
            .id("tax-output-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .p_1p5()
            .flex()
            .flex_col()
            .gap_1();

        for res in self.full_results.iter().take(cap) {
            let line_index = res.line_index; // 1-based from Rust classify_prompts
            let is_open = self.expanded_lines.contains(&line_index);
            let hits: Vec<_> = res.data.iter().filter(|s| !s.matches.is_empty()).collect();

            let mut badges = div().flex_1().min_w_0().flex().flex_wrap().gap_1();
            if !is_open {
                for s in &hits {
                    let unclass = s.id == 0;
                    badges = badges.child(
                        div()
                            .px_1()
                            .rounded_sm()
                            .bg(rgb(if unclass {
                                theme::SOLID_PANEL
                            } else {
                                theme::TINT_INFO
                            }))
                            .text_xs()
                            .text_color(rgb(if unclass {
                                theme::TEXT_MUTED
                            } else {
                                theme::ACCENT_BLUE_TEXT
                            }))
                            .child(s.name.clone()),
                    );
                }
            }

            let row_btn = div()
                .id(("tax-rec-hdr", line_index))
                .flex()
                .items_center()
                .gap_1p5()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.expanded_lines.remove(&line_index) {
                        this.expanded_lines.insert(line_index);
                    }
                    cx.notify();
                }))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(format!("#L-{line_index:04}")),
                )
                .child(badges)
                .child(Icon::new(if is_open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                }));

            let mut card = div()
                .p_1p5()
                .rounded_md()
                .bg(rgb(if is_open {
                    theme::SOLID_ELEMENT
                } else {
                    theme::SOLID_CARD
                }))
                .border_1()
                .border_color(if is_open {
                    rgb(theme::ACCENT_BLUE_LIGHT)
                } else {
                    rgba(theme::BORDER_SUBTLE)
                })
                .flex()
                .flex_col()
                .gap_1()
                .child(row_btn);

            if is_open {
                for s in &hits {
                    let unclass = s.id == 0;
                    card = card.child(
                        div()
                            .flex()
                            .items_start()
                            .gap_1p5()
                            .child(
                                div()
                                    .w(px(72.))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(if unclass {
                                        theme::TEXT_MUTED
                                    } else {
                                        theme::ACCENT_BLUE_TEXT
                                    }))
                                    .truncate()
                                    .child(s.name.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child(s.matches.join(", ")),
                            ),
                    );
                }
                if let Some(src_line) = line_index.checked_sub(1).and_then(|i| self.lines.get(i)) {
                    card = card.child(
                        div()
                            .pt_1()
                            .border_t_1()
                            .border_color(rgba(theme::BORDER_SUBTLE))
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_FAINT))
                                    .child("Source"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                    .child(src_line.clone()),
                            ),
                    );
                }
            }

            records_list = records_list.child(card);
        }

        if total > cap {
            records_list = records_list.child(
                Button::new("tax-output-more")
                    .xsmall()
                    .ghost()
                    .label(format!(
                        "Show {} more",
                        (total - cap).min(OUTPUT_RENDER_CAP)
                    ))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.output_render_cap =
                            this.output_render_cap.saturating_add(OUTPUT_RENDER_CAP);
                        cx.notify();
                    })),
            );
        }

        rail = rail.child(top_header).child(records_list);
        rail
    }
}

impl Render for TaxonomyController {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut main_row = div()
            .flex_1()
            .min_h_0()
            .flex()
            .overflow_hidden()
            .child(self.render_rules_rail(cx))
            .child(self.render_center_canvas(cx));

        if self.is_right_sidebar_open {
            main_row = main_row.child(self.render_output_panel(cx));
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .bg(rgb(theme::SOLID_BASE))
            .child(self.render_config_bar(cx))
            .child(main_row)
    }
}

fn merge_unique_tags(target: &mut Vec<String>, incoming: &[String]) {
    let mut seen: HashSet<String> = target.iter().map(|t| t.to_lowercase()).collect();
    for tag in incoming {
        let clean = tag.trim();
        if !clean.is_empty() && seen.insert(clean.to_lowercase()) {
            target.push(clean.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use comfy_core::secrets::SecretStore;
    use tempfile::tempdir;

    #[test]
    fn preset_save_load_delete_and_json_roundtrip() {
        let dir = tempdir().unwrap();
        let secrets =
            SecretStore::with_backend(Arc::new(comfy_core::secrets::MemoryKeyringBackend::new()));
        let store = SettingsStore::load_or_init(dir.path(), &[], &secrets).unwrap();

        let empty_default = load_preset_from_settings(&store.get().classifier, "default").unwrap();
        assert_eq!(empty_default.subsets.len(), 1);
        assert_eq!(empty_default.subsets[0].name, "Tags");

        let custom = ClassifierPreset {
            subsets: vec![Subset {
                id: 10,
                name: "Characters".to_string(),
                keywords: vec!["1girl".to_string()],
                exclude_keywords: vec!["2girls".to_string()],
            }],
            word_groups: vec![WordGroup {
                id: 20,
                name: "color".to_string(),
                words: vec!["blue".to_string(), "red".to_string()],
            }],
            registers: default_registers_seed(30),
        };

        let after_save = save_preset_to_store(&store, "anime", &custom).unwrap();
        assert_eq!(after_save.last_preset, "anime");
        assert!(after_save.presets.contains_key("anime"));

        let reloaded = load_preset_from_settings(&after_save, "anime").unwrap();
        assert_eq!(reloaded, custom);
        assert_eq!(reloaded.registers.last().unwrap().is_fallback, Some(true));

        let json = preset_to_json(&reloaded).unwrap();
        let roundtripped = preset_from_json(&json).unwrap();
        assert_eq!(roundtripped, custom);

        let after_del = delete_preset_from_store(&store, "anime").unwrap();
        assert!(!after_del.presets.contains_key("anime"));
        assert_eq!(after_del.last_preset, "default");
        assert!(load_preset_from_settings(&after_del, "anime").is_err());
    }

    #[test]
    fn word_group_merging_and_upstream_claimed_dimming() {
        let groups = vec![WordGroup {
            id: 1,
            name: "color".to_string(),
            words: vec!["light blue".to_string(), "blue".to_string()],
        }];
        assert_eq!(
            merge_word_groups("light blue dress", &groups),
            "{color} dress"
        );
        assert_eq!(merge_word_groups("bluebird", &groups), "bluebird");

        let subsets = vec![
            Subset {
                id: 1,
                name: "Cast".to_string(),
                keywords: vec!["1girl".to_string()],
                exclude_keywords: vec![],
            },
            Subset {
                id: 2,
                name: "Outfit".to_string(),
                keywords: vec!["{color} dress".to_string()],
                exclude_keywords: vec!["wet".to_string()],
            },
        ];
        let unique = vec![
            "1girl".to_string(),
            "{color} dress".to_string(),
            "wet {color} dress".to_string(),
        ];
        let claimed = compute_upstream_claimed(&subsets, Some(2), &unique);
        assert_eq!(claimed.get("1girl").map(String::as_str), Some("Cast"));
        assert!(!claimed.contains_key("{color} dress"));

        let dimmed_vis = resolve_library_tag_visual("1girl", Some(&subsets[1]), &claimed);
        assert!(dimmed_vis.dimmed);
        assert!(dimmed_vis.note.is_some());

        // Explicit include on active subset overrides dimming so user can see/edit it.
        let mut active_with_override = subsets[1].clone();
        active_with_override.keywords.push("1girl".to_string());
        let active_vis = resolve_library_tag_visual("1girl", Some(&active_with_override), &claimed);
        assert_eq!(active_vis.tone, TagTone::Include);
        assert!(!active_vis.dimmed);
    }

    #[test]
    fn var_tag_three_click_cycle() {
        let start: Vec<String> = Vec::new();
        let click1 = toggle_var_tag(&start, "{color} dress");
        assert_eq!(click1, vec!["dress".to_string()]);

        let click2 = toggle_var_tag(&click1, "{color} dress");
        assert_eq!(click2, vec!["{color} dress".to_string()]);

        let click3 = toggle_var_tag(&click2, "{color} dress");
        assert!(click3.is_empty());

        // Non-variable tag toggles cleanly in 2 clicks.
        let p1 = toggle_var_tag(&[], "1girl");
        assert_eq!(p1, vec!["1girl".to_string()]);
        let p2 = toggle_var_tag(&p1, "1girl");
        assert!(p2.is_empty());
    }

    #[test]
    fn tag_size_control_clamps_8_to_18() {
        assert_eq!(clamp_tag_size(2), TAG_SIZE_MIN);
        assert_eq!(clamp_tag_size(8), 8);
        assert_eq!(clamp_tag_size(14), 14);
        assert_eq!(clamp_tag_size(18), 18);
        assert_eq!(clamp_tag_size(99), TAG_SIZE_MAX);
    }

    #[gpui_kit::test]
    fn deleting_active_subset_falls_back_cleanly_without_panic(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = tempdir().unwrap();
        let core = Arc::new(CoreServices::init_in_dir(dir.path().to_path_buf(), false).unwrap());
        let sink: ActionSink = std::rc::Rc::new(|_, _, _| {});

        struct Harness {
            tax: Entity<TaxonomyController>,
        }
        impl Render for Harness {
            fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.tax.clone())
            }
        }

        let wh = cx.open_window(gpui_kit::size(px(1100.), px(760.)), move |window, cx| {
            let tax = cx.new(|cx| TaxonomyController::new(core, sink, window, cx));
            Harness { tax }
        });
        let mut vcx = gpui_kit::VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();

        let tax = wh
            .root(&mut vcx)
            .unwrap()
            .read_with(&vcx, |h, _| h.tax.clone());
        vcx.update(|_window, cx| {
            tax.update(cx, |ctrl, cx| {
                ctrl.subsets = vec![
                    Subset {
                        id: 101,
                        name: "ActiveGroup".to_string(),
                        keywords: Vec::new(),
                        exclude_keywords: Vec::new(),
                    },
                    Subset {
                        id: 102,
                        name: "FallbackGroup".to_string(),
                        keywords: Vec::new(),
                        exclude_keywords: Vec::new(),
                    },
                ];
                ctrl.dict_active_subset_id = Some(101);

                // Delete active subset -> falls back to 102 without dangling ID or panic
                ctrl.subsets.retain(|s| s.id != 101);
                ctrl.mark_rules_dirty(cx);
                assert_eq!(ctrl.dict_active_subset_id, Some(102));

                if let Some(active) = ctrl
                    .subsets
                    .iter_mut()
                    .find(|s| Some(s.id) == ctrl.dict_active_subset_id)
                {
                    active.keywords = toggle_var_tag(&active.keywords, "1girl");
                }
                assert_eq!(ctrl.subsets.len(), 1);
                assert!(ctrl.subsets[0].keywords.contains(&"1girl".to_string()));

                // Delete last remaining subset -> dict_active_subset_id cleanly becomes None
                ctrl.subsets.clear();
                ctrl.mark_rules_dirty(cx);
                assert_eq!(ctrl.dict_active_subset_id, None);
            });
        });
        vcx.run_until_parked();
    }

    #[test]
    fn pure_var_tag_toggle_never_inserts_empty_keyword() {
        let added = toggle_var_tag(&[], "{hair}");
        assert_eq!(added, vec!["{hair}".to_string()]);
        assert!(!added.iter().any(|k| k.is_empty()));

        let removed = toggle_var_tag(&added, "{hair}");
        assert!(removed.is_empty());

        let sub = Subset {
            id: 1,
            name: "HairGroup".to_string(),
            keywords: added,
            exclude_keywords: Vec::new(),
        };
        assert!(!subset_claims("blue eyes", &sub));
    }
}
