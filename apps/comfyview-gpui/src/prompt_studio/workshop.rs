//! Prompt Studio — Wildcard Workshop, absorbed Batch pipeline, Tag Refiner modal,
//! and Merge Filter modal (`apps/comfyview-gpui`).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use comfy_core::paths::{normalize_folder_scope, normalize_path};
use comfy_core::scanner;
use comfy_core::settings::{AppSettings, ClassifierSettings, PipelineSettings, WorkshopFilter};
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    Disableable as _, Icon, IconName, IndexPath, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, rgba, uniform_list, AnyElement, App, AppContext as _, AsyncApp, ClipboardItem,
    Context, Entity, ExternalPaths, FocusHandle, Focusable, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled, Subscription,
    Task, UniformListScrollHandle, Window,
};
use prompt_engine::pipeline::batch::{
    run_workshop_batch, SeparationMode, WorkshopBatchRequest, WorkshopBatchResult,
};
use prompt_engine::tagdict::{
    self, normalize_tag, RuleCatalog, TagCategory, TagDictStatus, TagFacts,
};
use prompt_engine::taxonomy::TaxonomyPreset;
use prompt_engine::traits::{DefaultMetadataSource, ProgressSink};
use prompt_engine::workshop::ops;
use prompt_engine::workshop::utils::split_prompt_tags;

use crate::app_state::{bidi_ltr_path, ImageItemDto, ToastLevel};
use crate::elements::tag_picker_grid::{
    render_tag_picker_toolbar, TagPickerGrid, TagPickerState, TagTone, TagVisual,
};
use crate::selectable_text::write_clipboard_with_retry;
use crate::startup::CoreServices;
use crate::theme;
use crate::tokio_bridge::{spawn_gpui_event_pump, AppTokioRuntime};
use crate::views::{ActionSink, ShellViewAction};
use crate::win32_shell;

const PERSIST_DEBOUNCE_MS: u64 = 300;
const EXPAND_PREVIEW_CAP: usize = 200;

// ---------------------------------------------------------------------------
// Progress & Helper Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ProgressUpdate {
    event: String,
    pct: f64,
    stage: String,
}

#[derive(Clone)]
struct ChannelProgressSink(async_channel::Sender<ProgressUpdate>);

impl ProgressSink for ChannelProgressSink {
    fn emit_progress(&self, event: &str, pct: f64, stage: &str) {
        let _ = self.0.try_send(ProgressUpdate {
            event: event.to_string(),
            pct,
            stage: stage.to_string(),
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkshopMode {
    #[default]
    Workshop,
    Batch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputTab {
    #[default]
    Images,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilterBucket {
    #[default]
    Partial,
    Exact,
    Exceptions,
}

impl FilterBucket {
    pub const ALL: [FilterBucket; 3] = [
        FilterBucket::Partial,
        FilterBucket::Exact,
        FilterBucket::Exceptions,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FilterBucket::Partial => "Partial",
            FilterBucket::Exact => "Exact",
            FilterBucket::Exceptions => "Exceptions",
        }
    }

    pub fn default_filename(self) -> &'static str {
        match self {
            FilterBucket::Partial => "default_partial_exclusion.txt",
            FilterBucket::Exact => "default_exact_exclusion.txt",
            FilterBucket::Exceptions => "default_exception_exclusion.txt",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            FilterBucket::Partial => "Drops any tag containing these as a substring",
            FilterBucket::Exact => "Drops tags matching exactly",
            FilterBucket::Exceptions => "Always kept, even when another rule drops them",
        }
    }

    pub fn list(self, filter: &WorkshopFilter) -> &[String] {
        match self {
            FilterBucket::Partial => &filter.partial_match,
            FilterBucket::Exact => &filter.exact_match,
            FilterBucket::Exceptions => &filter.exceptions,
        }
    }

    pub fn list_mut(self, filter: &mut WorkshopFilter) -> &mut Vec<String> {
        match self {
            FilterBucket::Partial => &mut filter.partial_match,
            FilterBucket::Exact => &mut filter.exact_match,
            FilterBucket::Exceptions => &mut filter.exceptions,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetSelectOption {
    pub value: String,
    pub label: SharedString,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagExclusionReason {
    Exact,
    Partial,
    MaxWords,
    Simple,
    Category,
    Identity,
    Rarity,
    Facet,
    Exception,
}

impl TagExclusionReason {
    pub fn badge_label(self) -> &'static str {
        match self {
            TagExclusionReason::Exact => "exact",
            TagExclusionReason::Partial => "partial",
            TagExclusionReason::MaxWords => "length",
            TagExclusionReason::Simple => "simple",
            TagExclusionReason::Category => "category",
            TagExclusionReason::Identity => "attribute",
            TagExclusionReason::Rarity => "rare",
            TagExclusionReason::Facet => "varied",
            TagExclusionReason::Exception => "kept",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagRefinerBucket {
    Unassigned,
    Exact,
    Partial,
    Exceptions,
}

impl TagRefinerBucket {
    pub fn label(self) -> &'static str {
        match self {
            TagRefinerBucket::Unassigned => "None",
            TagRefinerBucket::Exact => "Exact",
            TagRefinerBucket::Partial => "Partial",
            TagRefinerBucket::Exceptions => "Except",
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            TagRefinerBucket::Unassigned => TagRefinerBucket::Exact,
            TagRefinerBucket::Exact => TagRefinerBucket::Partial,
            TagRefinerBucket::Partial => TagRefinerBucket::Exceptions,
            TagRefinerBucket::Exceptions => TagRefinerBucket::Unassigned,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MergeFilterPreview {
    pub incoming: Vec<String>,
    pub added: Vec<String>,
    pub already_present: Vec<String>,
}

// ---------------------------------------------------------------------------
// Pure Helpers (Tested Directly)
// ---------------------------------------------------------------------------

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Split comma- or newline-separated tag entries, trimming whitespace and dropping empties.
pub fn parse_tag_list(input: &str) -> Vec<String> {
    input
        .split([',', '\n', '\r'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn split_lines(input: &str) -> Vec<String> {
    input
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Order-preserving set-union of `existing` and `incoming`.
pub fn unique_merge(existing: &[String], incoming: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::with_capacity(existing.len() + incoming.len());
    let mut out = Vec::with_capacity(existing.len() + incoming.len());
    for item in existing.iter().chain(incoming.iter()) {
        if seen.insert(item.clone()) {
            out.push(item.clone());
        }
    }
    out
}

/// Compute deduplicated `added` vs `already_present` preview for `MergeFilterModal`.
pub fn merge_filter_preview(existing: &[String], raw_text: &str) -> MergeFilterPreview {
    let parsed = parse_tag_list(raw_text);
    let existing_norm: HashSet<String> = existing
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let mut seen_incoming: HashSet<String> = HashSet::new();
    let mut incoming = Vec::new();
    let mut added = Vec::new();
    let mut already_present = Vec::new();

    for tag in parsed {
        let key = tag.to_ascii_lowercase();
        if !seen_incoming.insert(key.clone()) {
            continue;
        }
        incoming.push(tag.clone());
        if existing_norm.contains(&key) {
            already_present.push(tag);
        } else {
            added.push(tag);
        }
    }

    MergeFilterPreview {
        incoming,
        added,
        already_present,
    }
}

#[inline]
pub fn compute_effective_similarity(preserve_order: bool, threshold: f32) -> f32 {
    if preserve_order {
        1.0
    } else if threshold.is_finite() {
        threshold.clamp(0.0, 1.0)
    } else {
        0.5
    }
}

#[inline]
pub fn is_image_file_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp"
            )
        })
}

pub fn parse_separation_mode(raw: &str) -> SeparationMode {
    match raw {
        "split" => SeparationMode::Split,
        "sfwOnly" | "sfw_only" => SeparationMode::SfwOnly,
        "nsfwOnly" | "nsfw_only" => SeparationMode::NsfwOnly,
        _ => SeparationMode::All,
    }
}

pub fn separation_mode_to_str(mode: SeparationMode) -> &'static str {
    match mode {
        SeparationMode::All => "all",
        SeparationMode::Split => "split",
        SeparationMode::SfwOnly => "sfwOnly",
        SeparationMode::NsfwOnly => "nsfwOnly",
    }
}

pub fn list_available_presets(app_data_dir: &Path, settings: &ClassifierSettings) -> Vec<String> {
    let mut names: BTreeSet<String> = BTreeSet::new();
    for key in settings.presets.keys() {
        if !key.trim().is_empty() && key != "default" {
            names.insert(key.clone());
        }
    }
    let legacy_dir = app_data_dir.join("classifier_presets");
    if let Ok(entries) = std::fs::read_dir(&legacy_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    if !stem.trim().is_empty() && stem != "default" {
                        names.insert(stem.to_string());
                    }
                }
            }
        }
    }
    let mut out = vec!["default".to_string()];
    out.extend(names);
    out
}

pub fn resolve_preset_registers(
    app_data_dir: &Path,
    settings: &ClassifierSettings,
    preset_name: &str,
) -> Option<Vec<String>> {
    if let Some(preset) = TaxonomyPreset::from_classifier_settings(settings, preset_name) {
        if !preset.registers.is_empty() {
            return Some(preset.registers.into_iter().map(|r| r.name).collect());
        }
        return None;
    }
    if !preset_name.is_empty() && !preset_name.contains(['/', '\\', ':', '.']) {
        let legacy_path = app_data_dir
            .join("classifier_presets")
            .join(format!("{preset_name}.json"));
        if let Ok(bytes) = std::fs::read(legacy_path) {
            if let Ok(preset) = serde_json::from_slice::<TaxonomyPreset>(&bytes) {
                if !preset.registers.is_empty() {
                    return Some(preset.registers.into_iter().map(|r| r.name).collect());
                }
            }
        }
    }
    None
}

pub fn build_workshop_batch_request(
    pipeline: &PipelineSettings,
    workshop_filter: &WorkshopFilter,
    nsfw_tags: &[String],
) -> WorkshopBatchRequest {
    WorkshopBatchRequest {
        source_folder: normalize_folder_scope(&pipeline.source_folder),
        output_folder: normalize_folder_scope(&pipeline.output_folder),
        recursive: pipeline.recursive,
        preset_name: if pipeline.preset_name.trim().is_empty() {
            "default".to_string()
        } else {
            pipeline.preset_name.clone()
        },
        preset: None,
        prompts: None,
        workshop_threshold: pipeline.workshop_threshold.clamp(0.0, 1.0),
        workshop_filter: workshop_filter.clone(),
        remove_duplicates: pipeline.remove_duplicates,
        separation_mode: parse_separation_mode(&pipeline.separation_mode),
        nsfw_tags: nsfw_tags.to_vec(),
        save_raw: pipeline.save_raw,
        date_prefix: pipeline.date_prefix,
        date_stamp_override: None,
    }
}

pub fn build_auto_run_batch_request(
    settings: &AppSettings,
    scanned_source_folder: &str,
) -> Option<WorkshopBatchRequest> {
    if !settings.pipeline.auto_run_on_scan {
        return None;
    }
    if settings.pipeline.output_folder.trim().is_empty() {
        return None;
    }
    let mut pipeline = settings.pipeline.clone();
    if pipeline.source_folder.trim().is_empty() {
        pipeline.source_folder = scanned_source_folder.to_string();
    }
    if pipeline.source_folder.trim().is_empty() {
        return None;
    }
    Some(build_workshop_batch_request(
        &pipeline,
        &settings.workshop.filter,
        &settings.mobile_server.nsfw_tags,
    ))
}

/// Execute auto-run Workshop Batch synchronously (helper for background tasks & tests).
pub fn run_auto_batch_sync(
    core: &CoreServices,
    scanned_source_folder: &str,
) -> Option<Result<WorkshopBatchResult, String>> {
    let settings = core.settings.get();
    let request = build_auto_run_batch_request(&settings, scanned_source_folder)?;
    let meta = DefaultMetadataSource::default();
    Some(run_workshop_batch(
        Some(&core.db),
        &meta,
        Some(&core.app_data_dir),
        &request,
        &prompt_engine::traits::NoopProgress,
    ))
}

/// Trigger Workshop Batch in the background (`cx.background_executor()`) from `ScanEvent`
/// completion when `settings.pipeline.auto_run_on_scan` is `true` and `output_folder` is set.
///
/// Returns `true` if a batch run was scheduled, `false` if disabled or unconfigured.
pub fn trigger_auto_run_workshop_batch<F>(
    core: Arc<CoreServices>,
    source_folder: String,
    on_done: F,
    cx: &mut App,
) -> bool
where
    F: FnOnce(Result<WorkshopBatchResult, String>, &mut AsyncApp) + 'static,
{
    let settings = core.settings.get();
    let Some(request) = build_auto_run_batch_request(&settings, &source_folder) else {
        return false;
    };

    let bg = cx.background_executor().spawn(async move {
        let meta = DefaultMetadataSource::default();
        run_workshop_batch(
            Some(&core.db),
            &meta,
            Some(&core.app_data_dir),
            &request,
            &prompt_engine::traits::NoopProgress,
        )
    });

    cx.spawn(async move |async_cx: &mut AsyncApp| {
        let res = bg.await;
        on_done(res, async_cx);
    })
    .detach();
    true
}

/// Deterministic presentation permutation of result lines (`source` | `similarity` | `random`),
/// mirroring `src/components/wildcardtools/resultOrder.ts`.
pub fn order_results(lines: &[String], order: &str, seed: u64) -> Vec<String> {
    match order {
        "random" => shuffle_lines(lines, seed),
        "similarity" => sort_by_similarity(lines),
        _ => lines.to_vec(),
    }
}

fn shuffle_lines(lines: &[String], seed: u64) -> Vec<String> {
    let mut out = lines.to_vec();
    if out.len() < 2 {
        return out;
    }
    let mut rng = prompt_engine::workshop::utils::Rng(seed ^ 0x6D2B_79F5);
    for i in (1..out.len()).rev() {
        let j = (rng.next_f64() * ((i + 1) as f64)) as usize;
        let j = j.min(i);
        out.swap(i, j);
    }
    out
}

fn sort_by_similarity(lines: &[String]) -> Vec<String> {
    if lines.len() < 3 {
        return lines.to_vec();
    }
    let mut ids: HashMap<String, usize> = HashMap::new();
    let mut sets: Vec<HashSet<usize>> = Vec::with_capacity(lines.len());
    for line in lines {
        let mut s = HashSet::new();
        for raw in line.split([',', '{', '}', '|']) {
            let tag = raw.trim();
            if tag.is_empty() {
                continue;
            }
            let next_id = ids.len();
            let id = *ids.entry(tag.to_string()).or_insert(next_id);
            s.insert(id);
        }
        sets.push(s);
    }

    let mut remaining: Vec<usize> = (0..lines.len()).collect();
    remaining.sort_by(|&a, &b| sets[b].len().cmp(&sets[a].len()).then_with(|| a.cmp(&b)));

    let jaccard = |a: &HashSet<usize>, b: &HashSet<usize>| -> f64 {
        let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
        let shared = small.iter().filter(|id| large.contains(id)).count();
        let union = a.len() + b.len() - shared;
        if union == 0 {
            1.0
        } else {
            shared as f64 / union as f64
        }
    };

    let mut out = Vec::with_capacity(lines.len());
    let mut current = remaining.remove(0);
    out.push(lines[current].clone());

    const WINDOW: usize = 100;
    while !remaining.is_empty() {
        let mut best_at = 0;
        let mut best_sim = -1.0_f64;
        let window = remaining.len().min(WINDOW);
        for (i, &cand) in remaining.iter().take(window).enumerate() {
            let sim = jaccard(&sets[current], &sets[cand]);
            if sim > best_sim {
                best_sim = sim;
                best_at = i;
            }
            if sim > 0.95 {
                break;
            }
        }
        current = remaining.remove(best_at);
        out.push(lines[current].clone());
    }
    out
}

/// Evaluate what `WorkshopFilter` does to `tag` (matching `prompt_engine::workshop::filter::TagRules::judge`).
pub fn tag_exclusion_reason(
    tag: &str,
    filter: &WorkshopFilter,
    facts: Option<&TagFacts>,
) -> Option<TagExclusionReason> {
    if filter.simple_mode {
        let low = tag.to_lowercase();
        let hit = filter
            .simple_exclusions
            .iter()
            .any(|ex| !ex.is_empty() && low.contains(&ex.to_lowercase()));
        return hit.then_some(TagExclusionReason::Simple);
    }

    let norm = normalize_tag(tag);
    let tag_low = tag.to_lowercase();
    let mut reason: Option<TagExclusionReason> = None;

    if filter
        .exact_match
        .iter()
        .any(|e| !e.is_empty() && (e == tag || normalize_tag(e) == norm))
    {
        reason = Some(TagExclusionReason::Exact);
    }

    if reason.is_none() {
        for p in &filter.partial_match {
            let p_norm = normalize_tag(p);
            let p_low = p.trim().to_lowercase();
            let hit = if !p_norm.is_empty() {
                norm.contains(p_norm.as_str()) || tag_low.contains(p_low.as_str())
            } else {
                !p_low.is_empty() && tag_low.contains(p_low.as_str())
            };
            if hit {
                reason = Some(TagExclusionReason::Partial);
                break;
            }
        }
    }

    if reason.is_none()
        && filter.max_words > 0
        && tag.split_whitespace().count() > filter.max_words as usize
    {
        reason = Some(TagExclusionReason::MaxWords);
    }

    if reason.is_none() {
        if let Some(f) = facts {
            if let Some(ref facet) = f.facet {
                if filter.abstract_facets.contains(facet) {
                    reason = Some(TagExclusionReason::Facet);
                }
            }
        }
    }

    if reason.is_none() {
        if let Some(f) = facts {
            if filter
                .drop_categories
                .iter()
                .any(|c| c == f.category.rule_id())
            {
                reason = Some(TagExclusionReason::Category);
            } else if f
                .identity_group
                .as_ref()
                .is_some_and(|g| filter.identity_groups.contains(g))
            {
                reason = Some(TagExclusionReason::Identity);
            } else if filter.min_post_count > 0 && f.count > 0 && f.count < filter.min_post_count {
                reason = Some(TagExclusionReason::Rarity);
            }
        }
    }

    if reason.is_some()
        && filter
            .exceptions
            .iter()
            .any(|e| !e.is_empty() && (e == tag || normalize_tag(e) == norm))
    {
        return Some(TagExclusionReason::Exception);
    }

    reason
}

fn format_post_count(count: u32) -> String {
    if count >= 1_000_000 {
        format!("{:.1}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}k", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}

fn category_label(cat: TagCategory) -> &'static str {
    match cat {
        TagCategory::General => "general",
        TagCategory::Artist => "artist",
        TagCategory::Copyright => "series",
        TagCategory::Character => "character",
        TagCategory::Meta => "meta",
        TagCategory::Quality => "quality",
        TagCategory::Syntax => "syntax",
        TagCategory::Unknown => "unknown",
    }
}

// ---------------------------------------------------------------------------
// TagRefinerController (`TagRefinerModal`)
// ---------------------------------------------------------------------------

pub type TagRefinerCallback = Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>;
pub type SendToTaxonomyCallback = Rc<dyn Fn(Vec<String>, &mut Window, &mut App) + 'static>;

pub struct TagRefinerController {
    core: Arc<CoreServices>,
    sink: ActionSink,
    on_saved: Option<TagRefinerCallback>,
    on_close: Option<TagRefinerCallback>,

    image_path: Option<String>,
    source_prompt: String,
    tag_counts: Vec<(String, u32)>,
    facts: HashMap<String, TagFacts>,
    filter: WorkshopFilter,
    last_saved_at: u64,

    hide_assigned: bool,
    editing_partial_tag: Option<(String, String)>, // (tag, old_stem)
    search_query: String,

    search_input: Entity<InputState>,
    partial_stem_input: Entity<InputState>,
    focus_handle: FocusHandle,
    _subs: Vec<Subscription>,
}

impl TagRefinerController {
    pub fn new(
        core: Arc<CoreServices>,
        sink: ActionSink,
        image_path: Option<String>,
        prompt: String,
        on_saved: Option<TagRefinerCallback>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = core.settings.get();
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter source tags..."));
        let partial_stem_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Partial match stem..."));

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(
            &search_input,
            window,
            |this: &mut Self, input, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.search_query = input.read(cx).value().to_string();
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &partial_stem_input,
            window,
            |this: &mut Self, input, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    let stem = input.read(cx).value().to_string();
                    this.commit_partial_stem_edit(&stem, Some(window), cx);
                }
            },
        ));

        let mut ctrl = Self {
            core,
            sink,
            on_saved,
            on_close: None,
            image_path: None,
            source_prompt: String::new(),
            tag_counts: Vec::new(),
            facts: HashMap::new(),
            filter: settings.workshop.filter,
            last_saved_at: settings.workshop.filter_saved_at,
            hide_assigned: false,
            editing_partial_tag: None,
            search_query: String::new(),
            search_input,
            partial_stem_input,
            focus_handle: cx.focus_handle(),
            _subs: subs,
        };
        ctrl.load_prompt(image_path, prompt, cx);
        ctrl
    }

    pub fn set_on_close(&mut self, cb: TagRefinerCallback) {
        self.on_close = Some(cb);
    }

    pub fn load_prompt(
        &mut self,
        image_path: Option<String>,
        prompt: String,
        cx: &mut Context<Self>,
    ) {
        let effective_prompt = if prompt.trim().is_empty() {
            image_path
                .as_deref()
                .and_then(|p| self.lookup_prompt_for_path(p))
                .unwrap_or(prompt)
        } else {
            prompt
        };

        let mut counts: HashMap<String, u32> = HashMap::new();
        for tag in split_prompt_tags(&effective_prompt) {
            *counts.entry(tag).or_insert(0) += 1;
        }
        self.source_prompt = effective_prompt;
        self.load_tag_counts(image_path, counts, cx);
    }

    pub fn load_tag_counts(
        &mut self,
        image_path: Option<String>,
        counts: HashMap<String, u32>,
        cx: &mut Context<Self>,
    ) {
        self.image_path = image_path;
        let settings = self.core.settings.get();
        self.filter = settings.workshop.filter;
        self.last_saved_at = settings.workshop.filter_saved_at;
        self.editing_partial_tag = None;

        let mut sorted: Vec<(String, u32)> = counts.into_iter().collect();
        sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let all_tags: Vec<String> = sorted.iter().map(|(t, _)| t.clone()).collect();
        let facts_vec = tagdict::tag_dict_classify(&self.core.app_data_dir, all_tags);
        self.facts = facts_vec.into_iter().map(|f| (f.tag.clone(), f)).collect();
        self.tag_counts = sorted;
        cx.notify();
    }

    fn lookup_prompt_for_path(&self, path: &str) -> Option<String> {
        let norm = normalize_path(path);
        if let Ok(Some(meta)) = self
            .core
            .db
            .read(|db| db.get_metadata(&norm).map_err(|e| e.to_string()))
        {
            if let Some(p) = meta.prompt {
                return Some(p);
            }
        }
        comfy_core::metadata::extract_metadata(&norm)
            .ok()
            .and_then(|ex| ex.metadata.prompt)
    }

    pub fn has_focused_custom_input(&self, window: &Window, cx: &App) -> (bool, bool) {
        let focused = self
            .search_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
            || self
                .partial_stem_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window);
        (false, focused)
    }

    pub fn handle_escape(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.editing_partial_tag.is_some() {
            self.editing_partial_tag = None;
            cx.notify();
            return true;
        }
        false
    }

    pub fn bucket_for_tag(&self, tag: &str) -> (TagRefinerBucket, Option<String>) {
        let norm = normalize_tag(tag);
        if self
            .filter
            .exceptions
            .iter()
            .any(|e| !e.is_empty() && (e == tag || normalize_tag(e) == norm))
        {
            return (TagRefinerBucket::Exceptions, None);
        }
        if self
            .filter
            .exact_match
            .iter()
            .any(|e| !e.is_empty() && (e == tag || normalize_tag(e) == norm))
        {
            return (TagRefinerBucket::Exact, None);
        }
        let tag_low = tag.to_lowercase();
        if let Some(pat) = self.filter.partial_match.iter().find(|p| {
            let p_norm = normalize_tag(p);
            let p_low = p.trim().to_lowercase();
            if !p_norm.is_empty() {
                norm.contains(p_norm.as_str()) || tag_low.contains(p_low.as_str())
            } else {
                !p_low.is_empty() && tag_low.contains(p_low.as_str())
            }
        }) {
            return (TagRefinerBucket::Partial, Some(pat.clone()));
        }
        (TagRefinerBucket::Unassigned, None)
    }

    pub fn assign_tag_bucket(
        &mut self,
        tag: &str,
        bucket: TagRefinerBucket,
        partial_stem: Option<&str>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let norm = normalize_tag(tag);
        self.filter
            .exact_match
            .retain(|e| e != tag && normalize_tag(e) != norm);
        self.filter
            .exceptions
            .retain(|e| e != tag && normalize_tag(e) != norm);
        // Remove an exact-tag or previously identical stem from partial_match when moving away
        if bucket != TagRefinerBucket::Partial {
            self.filter
                .partial_match
                .retain(|p| p != tag && normalize_tag(p) != norm);
        }

        match bucket {
            TagRefinerBucket::Unassigned => {}
            TagRefinerBucket::Exact => {
                if !self
                    .filter
                    .exact_match
                    .iter()
                    .any(|e| e == tag || normalize_tag(e) == norm)
                {
                    self.filter.exact_match.push(tag.to_string());
                }
            }
            TagRefinerBucket::Partial => {
                let stem = partial_stem
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(tag)
                    .to_string();
                let stem_norm = normalize_tag(&stem);
                if !self
                    .filter
                    .partial_match
                    .iter()
                    .any(|p| p == &stem || (!stem_norm.is_empty() && normalize_tag(p) == stem_norm))
                {
                    self.filter.partial_match.push(stem);
                }
            }
            TagRefinerBucket::Exceptions => {
                if !self
                    .filter
                    .exceptions
                    .iter()
                    .any(|e| e == tag || normalize_tag(e) == norm)
                {
                    self.filter.exceptions.push(tag.to_string());
                }
            }
        }

        self.persist_filter_now(window, cx);
        cx.notify();
    }

    pub fn cycle_tag_bucket(
        &mut self,
        tag: &str,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let (cur, _) = self.bucket_for_tag(tag);
        let next = cur.cycle();
        self.assign_tag_bucket(tag, next, None, window, cx);
    }

    pub fn commit_partial_stem_edit(
        &mut self,
        new_stem_raw: &str,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let Some((_tag, old_stem)) = self.editing_partial_tag.take() else {
            return;
        };
        let new_stem = new_stem_raw.trim().to_string();
        let old_norm = normalize_tag(&old_stem);
        self.filter
            .partial_match
            .retain(|p| p != &old_stem && (!old_norm.is_empty() && normalize_tag(p) != old_norm));
        if !new_stem.is_empty() {
            let new_norm = normalize_tag(&new_stem);
            if !self
                .filter
                .partial_match
                .iter()
                .any(|p| p == &new_stem || (!new_norm.is_empty() && normalize_tag(p) == new_norm))
            {
                self.filter.partial_match.push(new_stem);
            }
        }
        self.persist_filter_now(window, cx);
        cx.notify();
    }

    fn persist_filter_now(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let saved_at = now_unix_ms().max(self.last_saved_at.saturating_add(1));
        self.last_saved_at = saved_at;
        let patch = serde_json::json!({
            "workshop": {
                "filter": self.filter,
                "filterSavedAt": saved_at,
            }
        });
        if let Err(err) = self.core.settings.patch(patch) {
            log::warn!("TagRefiner failed to persist workshop filter: {err}");
        }
        if let (Some(win), Some(cb)) = (window, self.on_saved.clone()) {
            cb(win, cx);
        }
    }

    pub fn filter(&self) -> &WorkshopFilter {
        &self.filter
    }

    pub fn last_saved_at(&self) -> u64 {
        self.last_saved_at
    }

    fn filtered_rows(&self) -> Vec<(String, u32)> {
        let q = self.search_query.trim().to_lowercase();
        self.tag_counts
            .iter()
            .filter(|(tag, _)| {
                if !q.is_empty() && !tag.to_lowercase().contains(&q) {
                    return false;
                }
                if self.hide_assigned {
                    let reason = tag_exclusion_reason(tag, &self.filter, self.facts.get(tag));
                    return reason.is_none() || reason == Some(TagExclusionReason::Exception);
                }
                true
            })
            .cloned()
            .collect()
    }

    fn close_modal(&self, window: &mut Window, cx: &mut App) {
        if let Some(cb) = self.on_close.as_ref() {
            cb(window, cx);
        } else {
            (self.sink)(ShellViewAction::CloseOverlay, window, cx);
        }
    }
}

impl Focusable for TagRefinerController {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TagRefinerController {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.filtered_rows();
        let row_count = rows.len();
        let subtitle = self
            .image_path
            .as_deref()
            .and_then(|p| Path::new(p).file_name().and_then(|n| n.to_str()))
            .map(str::to_string)
            .unwrap_or_else(|| "Current Workshop input".to_string());

        let exact_cnt = self.filter.exact_match.len();
        let partial_cnt = self.filter.partial_match.len();
        let exc_cnt = self.filter.exceptions.len();
        let editing = self.editing_partial_tag.clone();

        div()
            .id("tag-refiner-backdrop")
            .occlude()
            .track_focus(&self.focus_handle)
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x000000b8))
            .p_6()
            .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .w(px(680.))
                    .h(px(620.))
                    .max_w_full()
                    .max_h_full()
                    .flex()
                    .flex_col()
                    .rounded_xl()
                    .border_1()
                    .border_color(rgba(theme::BORDER_DEFAULT))
                    .bg(rgb(theme::SOLID_PANEL))
                    .shadow_lg()
                    .overflow_hidden()
                    // Header
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_4()
                            .py_3()
                            .border_b_1()
                            .border_color(rgba(theme::BORDER_SUBTLE))
                            .bg(rgb(theme::SOLID_CARD))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_bold()
                                            .text_color(rgb(theme::TEXT_PRIMARY))
                                            .child("Tag Refiner"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme::TEXT_SECONDARY))
                                            .child(format!(
                                                "{subtitle} · Exact {exact_cnt} · Partial {partial_cnt} · Exceptions {exc_cnt}"
                                            )),
                                    ),
                            )
                            .child(
                                Button::new("tag-refiner-close")
                                    .xsmall()
                                    .ghost()
                                    .label("Close (Esc)")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_modal(window, cx);
                                    })),
                            ),
                    )
                    // Toolbar
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_4()
                            .py_2()
                            .border_b_1()
                            .border_color(rgba(theme::BORDER_SUBTLE))
                            .bg(rgb(theme::SOLID_NESTED))
                            .child(div().flex_1().child(Input::new(&self.search_input).small().cleanable(true)))
                            .child(
                                Checkbox::new("tag-refiner-hide-assigned")
                                    .xsmall()
                                    .checked(self.hide_assigned)
                                    .label("Hide excluded")
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.hide_assigned = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("tag-refiner-all-exact")
                                    .xsmall()
                                    .ghost()
                                    .label("All Exact")
                                    .on_click({
                                        let visible = rows.clone();
                                        cx.listener(move |this, _, window, cx| {
                                            for (t, _) in &visible {
                                                let norm = normalize_tag(t);
                                                if !this
                                                    .filter
                                                    .exact_match
                                                    .iter()
                                                    .any(|e| e == t || normalize_tag(e) == norm)
                                                {
                                                    this.filter.exact_match.push(t.clone());
                                                }
                                            }
                                            this.persist_filter_now(Some(window), cx);
                                            cx.notify();
                                        })
                                    }),
                            )
                            .child(
                                Button::new("tag-refiner-clear-visible")
                                    .xsmall()
                                    .ghost()
                                    .label("Clear Visible")
                                    .on_click({
                                        let visible = rows.clone();
                                        cx.listener(move |this, _, window, cx| {
                                            for (t, _) in &visible {
                                                let norm = normalize_tag(t);
                                                this.filter
                                                    .exact_match
                                                    .retain(|e| e != t && normalize_tag(e) != norm);
                                                this.filter
                                                    .exceptions
                                                    .retain(|e| e != t && normalize_tag(e) != norm);
                                                this.filter
                                                    .partial_match
                                                    .retain(|p| p != t && normalize_tag(p) != norm);
                                            }
                                            this.persist_filter_now(Some(window), cx);
                                            cx.notify();
                                        })
                                    }),
                            ),
                    )
                    // Optional inline partial-stem editor
                    .when_some(editing, |el, (tag, _old_stem)| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_4()
                                .py_2()
                                .border_b_1()
                                .border_color(rgba(theme::BORDER_DEFAULT))
                                .bg(rgb(theme::TINT_INFO))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                                        .child(format!("Partial stem for '{tag}':")),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .child(Input::new(&self.partial_stem_input).small()),
                                )
                                .child(
                                    Button::new("tag-refiner-stem-save")
                                        .xsmall()
                                        .primary()
                                        .label("Save Stem")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            let stem =
                                                this.partial_stem_input.read(cx).value().to_string();
                                            this.commit_partial_stem_edit(&stem, Some(window), cx);
                                        })),
                                )
                                .child(
                                    Button::new("tag-refiner-stem-cancel")
                                        .xsmall()
                                        .ghost()
                                        .label("Cancel")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.editing_partial_tag = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                    })
                    // Virtualized tag list
                    .child(
                        div().flex_1().min_h_0().p_2().child(if row_count == 0 {
                            div()
                                .size_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child("No matching tags in scope.")
                                .into_any_element()
                        } else {
                            let rows_arc = Arc::new(rows);
                            uniform_list(
                                "tag-refiner-list",
                                row_count,
                                cx.processor(move |this, range: Range<usize>, _window, _cx| {
                                    range
                                        .filter_map(|ix| {
                                            let (tag, occ) = rows_arc.get(ix)?.clone();
                                            let (bucket, matched_stem) = this.bucket_for_tag(&tag);
                                            let fact = this.facts.get(&tag).cloned();
                                            let reason = tag_exclusion_reason(
                                                &tag,
                                                &this.filter,
                                                fact.as_ref(),
                                            );
                                            Some(render_refiner_row(
                                                ix,
                                                tag,
                                                occ,
                                                bucket,
                                                matched_stem,
                                                fact,
                                                reason,
                                                _cx,
                                            ))
                                        })
                                        .collect::<Vec<_>>()
                                }),
                            )
                            .size_full()
                            .into_any_element()
                        }),
                    )
                    // Footer
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_4()
                            .py_2p5()
                            .border_t_1()
                            .border_color(rgba(theme::BORDER_SUBTLE))
                            .bg(rgb(theme::SOLID_CARD))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child("Changes save immediately to settings.json (Click tag to cycle: None -> Exact -> Partial -> Except)"),
                            )
                            .child(
                                Button::new("tag-refiner-done")
                                    .small()
                                    .primary()
                                    .label("Done")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_modal(window, cx);
                                    })),
                            ),
                    ),
            )
    }
}

#[allow(clippy::too_many_arguments)]
fn render_refiner_row(
    ix: usize,
    tag: String,
    occ: u32,
    bucket: TagRefinerBucket,
    matched_stem: Option<String>,
    fact: Option<TagFacts>,
    reason: Option<TagExclusionReason>,
    cx: &mut Context<TagRefinerController>,
) -> AnyElement {
    let row_bg = match bucket {
        TagRefinerBucket::Exceptions => theme::TINT_SUCCESS,
        TagRefinerBucket::Exact | TagRefinerBucket::Partial => theme::TINT_DANGER,
        TagRefinerBucket::Unassigned => {
            if matches!(
                reason,
                Some(
                    TagExclusionReason::Category
                        | TagExclusionReason::Identity
                        | TagExclusionReason::Rarity
                )
            ) {
                theme::TINT_WARN
            } else {
                theme::SOLID_BASE
            }
        }
    };

    let tag_cycle = tag.clone();
    let tag_exact = tag.clone();
    let tag_partial = tag.clone();
    let tag_exc = tag.clone();
    let tag_edit = tag.clone();

    let fact_badge = fact.as_ref().map(|f| {
        if f.count > 0 {
            format!(
                "{} · {}",
                category_label(f.category),
                format_post_count(f.count)
            )
        } else {
            category_label(f.category).to_string()
        }
    });

    div()
        .id(("refiner-row", ix))
        .w_full()
        .h(px(36.))
        .px_2p5()
        .mb_1()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .rounded_md()
        .border_1()
        .border_color(rgba(theme::BORDER_SUBTLE))
        .bg(rgb(row_bg))
        .child(
            div()
                .id(("refiner-cycle", ix))
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.cycle_tag_bucket(&tag_cycle, Some(window), cx);
                }))
                .child(
                    div()
                        .text_xs()
                        .font_medium()
                        .text_color(rgb(theme::TEXT_PRIMARY))
                        .truncate()
                        .child(tag.clone()),
                )
                .when_some(fact_badge, |el, badge| {
                    el.child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgb(theme::SOLID_ELEMENT))
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child(badge),
                    )
                })
                .when_some(reason, |el, r| {
                    el.child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgb(theme::SOLID_ACTIVE))
                            .text_xs()
                            .text_color(rgb(theme::ACCENT_AMBER_TEXT))
                            .child(r.badge_label()),
                    )
                })
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(format!("×{occ}")),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .when(bucket == TagRefinerBucket::Partial, |el| {
                    let stem_label = matched_stem.clone().unwrap_or_else(|| tag.clone());
                    let stem_for_edit = stem_label.clone();
                    el.child(
                        Button::new(("refiner-stem-btn", ix))
                            .xsmall()
                            .ghost()
                            .label(format!("stem:{stem_label}"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.editing_partial_tag =
                                    Some((tag_edit.clone(), stem_for_edit.clone()));
                                this.partial_stem_input
                                    .update(cx, |s, cx| s.set_value(&stem_for_edit, window, cx));
                                cx.notify();
                            })),
                    )
                })
                .child(
                    Button::new(("refiner-b-exact", ix))
                        .xsmall()
                        .with_variant(if bucket == TagRefinerBucket::Exact {
                            ButtonVariant::Danger
                        } else {
                            ButtonVariant::Ghost
                        })
                        .label("Exact")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let target = if bucket == TagRefinerBucket::Exact {
                                TagRefinerBucket::Unassigned
                            } else {
                                TagRefinerBucket::Exact
                            };
                            this.assign_tag_bucket(&tag_exact, target, None, Some(window), cx);
                        })),
                )
                .child(
                    Button::new(("refiner-b-partial", ix))
                        .xsmall()
                        .with_variant(if bucket == TagRefinerBucket::Partial {
                            ButtonVariant::Danger
                        } else {
                            ButtonVariant::Ghost
                        })
                        .label("Partial")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let target = if bucket == TagRefinerBucket::Partial {
                                TagRefinerBucket::Unassigned
                            } else {
                                TagRefinerBucket::Partial
                            };
                            this.assign_tag_bucket(&tag_partial, target, None, Some(window), cx);
                        })),
                )
                .child(
                    Button::new(("refiner-b-exc", ix))
                        .xsmall()
                        .with_variant(if bucket == TagRefinerBucket::Exceptions {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Ghost
                        })
                        .label("Except")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let target = if bucket == TagRefinerBucket::Exceptions {
                                TagRefinerBucket::Unassigned
                            } else {
                                TagRefinerBucket::Exceptions
                            };
                            this.assign_tag_bucket(&tag_exc, target, None, Some(window), cx);
                        })),
                ),
        )
        .into_any_element()
}

// ---------------------------------------------------------------------------
// MergeFilterModal & ExpandPreview State
// ---------------------------------------------------------------------------

struct MergeFilterModalState {
    open: bool,
    target: FilterBucket,
    loaded_file_name: Option<String>,
    raw_text: String,
    text_input: Entity<TextareaState>,
}

struct ExpandPreviewModalState {
    open: bool,
    lines: Vec<String>,
    truncated: bool,
}

// ---------------------------------------------------------------------------
// WorkshopController (3-Rail Interactive + Batch Mode)
// ---------------------------------------------------------------------------

pub struct WorkshopController {
    core: Arc<CoreServices>,
    tokio_rt: Arc<AppTokioRuntime>,
    sink: ActionSink,
    on_send_to_taxonomy: Option<SendToTaxonomyCallback>,

    // Viewer context
    viewer_folder: Option<String>,
    viewer_images: Vec<ImageItemDto>,

    // Top-level Workshop mode & layout
    mode: WorkshopMode,
    input_tab: InputTab,
    results_open: bool,
    show_tag_rules: bool,
    show_facets: bool,
    show_exclusions: bool,
    active_filter_bucket: FilterBucket,

    // Interactive state
    target_paths: Vec<String>,
    text_prompts_raw: String,
    comparison_path: Option<String>,
    comparison_text_raw: String,

    threshold: f32,
    recursive: bool,
    filter: WorkshopFilter,
    filter_saved_at: u64,

    // Generated outputs
    raw_results: Vec<String>,
    ordered_results: Vec<String>,
    generating: bool,
    gen_progress: f64,
    gen_stage: String,

    // Tag dictionary & scanned input tags
    dict_status: Option<TagDictStatus>,
    rule_catalog: RuleCatalog,
    downloading_dict: bool,
    scanning_tags: bool,
    pruning_lists: bool,
    tag_counts: HashMap<String, u32>,
    input_tags: Vec<String>,
    tag_facts: HashMap<String, TagFacts>,

    // Sub-modals
    merge_modal: MergeFilterModalState,
    expand_modal: ExpandPreviewModalState,
    tag_refiner: Option<Entity<TagRefinerController>>,

    // Batch mode (`PipelineSettings`)
    pipeline: PipelineSettings,
    available_presets: Vec<String>,
    preset_registers: Option<Vec<String>>,
    batch_running: bool,
    batch_progress: f64,
    batch_stage: String,
    batch_result: Option<Result<WorkshopBatchResult, String>>,

    // Scroll handles
    target_scroll_handle: UniformListScrollHandle,
    results_scroll_handle: UniformListScrollHandle,

    // Persistent GPUI entities created ONCE in `new`
    text_prompts_input: Entity<TextareaState>,
    cleaning_base_text_input: Entity<TextareaState>,
    similarity_slider: Entity<SliderState>,
    max_words_input: Entity<InputState>,
    min_tags_input: Entity<InputState>,
    max_depth_input: Entity<InputState>,
    mix_depth_slider: Entity<SliderState>,
    mix_branches_slider: Entity<SliderState>,
    mix_ratio_slider: Entity<SliderState>,
    simple_exclusions_input: Entity<TextareaState>,
    min_posts_input: Entity<InputState>,
    exclusion_search_input: Entity<InputState>,
    manual_tag_input: Entity<InputState>,
    tag_picker_state: Entity<TagPickerState>,
    batch_threshold_slider: Entity<SliderState>,
    batch_preset_select: Entity<SelectState<SearchableVec<PresetSelectOption>>>,

    // Debounce & background tasks
    persist_seq: u64,
    _persist_task: Option<Task<()>>,
    _gen_pump_task: Option<Task<()>>,
    _batch_pump_task: Option<Task<()>>,
    focus_handle: FocusHandle,
    _subs: Vec<Subscription>,
}

impl WorkshopController {
    pub fn new(
        core: Arc<CoreServices>,
        tokio_rt: Arc<AppTokioRuntime>,
        sink: ActionSink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut settings = core.settings.get();
        let mut filter = settings.workshop.filter.clone();

        let has_saved_filter = settings.workshop.filter_saved_at > 0
            || !filter.exact_match.is_empty()
            || !filter.partial_match.is_empty()
            || !filter.exceptions.is_empty()
            || !filter.simple_exclusions.is_empty();
        if !has_saved_filter {
            if let Ok(c) = ops::load_filter_file(&core.app_data_dir, "default_exact_exclusion.txt")
            {
                if !c.trim().is_empty() {
                    filter.exact_match = parse_tag_list(&c);
                }
            }
            if let Ok(c) =
                ops::load_filter_file(&core.app_data_dir, "default_partial_exclusion.txt")
            {
                if !c.trim().is_empty() {
                    filter.partial_match = parse_tag_list(&c);
                }
            }
            if let Ok(c) =
                ops::load_filter_file(&core.app_data_dir, "default_exception_exclusion.txt")
            {
                if !c.trim().is_empty() {
                    filter.exceptions = parse_tag_list(&c);
                }
            }
        }
        settings.workshop.filter = filter.clone();

        let threshold = settings.workshop.threshold.clamp(0.0, 1.0);
        let eff_sim = compute_effective_similarity(filter.preserve_order, threshold);
        let pipeline = settings.pipeline.clone();

        let dict_status = Some(tagdict::tag_dict_status(&core.app_data_dir));
        let rule_catalog = tagdict::tag_rule_catalog();
        let available_presets = list_available_presets(&core.app_data_dir, &settings.classifier);
        let preset_registers = resolve_preset_registers(
            &core.app_data_dir,
            &settings.classifier,
            &pipeline.preset_name,
        );

        let text_prompts_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(14)
                .placeholder("Paste prompts (one per line)...")
        });
        let cleaning_base_text_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .placeholder("masterpiece, best quality, solo...")
        });
        let similarity_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(1.0)
                .step(0.05)
                .default_value(SliderValue::Single(eff_sim))
        });
        let max_words_input =
            cx.new(|cx| InputState::new(window, cx).default_value(filter.max_words.to_string()));
        let min_tags_input =
            cx.new(|cx| InputState::new(window, cx).default_value(filter.min_tags.to_string()));
        let max_depth_input =
            cx.new(|cx| InputState::new(window, cx).default_value(filter.max_depth.to_string()));
        let mix_depth_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(10.0)
                .step(1.0)
                .default_value(SliderValue::Single(filter.mix_depth as f32))
        });
        let mix_branches_slider = cx.new(|_| {
            SliderState::new()
                .min(1.0)
                .max(10.0)
                .step(1.0)
                .default_value(SliderValue::Single(filter.mix_tandem_min_branches as f32))
        });
        let mix_ratio_slider = cx.new(|_| {
            SliderState::new()
                .min(0.1)
                .max(1.0)
                .step(0.01)
                .default_value(SliderValue::Single(filter.mix_tandem_ratio.clamp(0.1, 1.0)))
        });
        let simple_exclusions_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(2)
                .placeholder("masterpiece, best quality, solo...")
                .default_value(filter.simple_exclusions.join(", "))
        });
        let min_posts_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("0")
                .default_value(filter.min_post_count.to_string())
        });
        let exclusion_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter input tags..."));
        let manual_tag_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Add tags (comma/newline)..."));
        let tag_picker_state = cx.new(|_| TagPickerState::new(Vec::new()));
        let merge_text_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(8)
                .placeholder("Paste tags (comma or newline separated) or pick a .txt file...")
        });
        let batch_threshold_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(1.0)
                .step(0.01)
                .default_value(SliderValue::Single(
                    pipeline.workshop_threshold.clamp(0.0, 1.0),
                ))
        });

        let preset_opts: Vec<PresetSelectOption> = available_presets
            .iter()
            .map(|p| PresetSelectOption {
                value: p.clone(),
                label: SharedString::from(if p == "default" {
                    "default (current)".to_string()
                } else {
                    p.clone()
                }),
            })
            .collect();
        let selected_preset_ix = preset_opts
            .iter()
            .position(|o| o.value == pipeline.preset_name)
            .unwrap_or(0);
        let batch_preset_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(preset_opts),
                Some(IndexPath::default().row(selected_preset_ix)),
                window,
                cx,
            )
        });

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(
            &text_prompts_input,
            window,
            |this: &mut Self, input, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.text_prompts_raw = input.read(cx).value().to_string();
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &cleaning_base_text_input,
            window,
            |this: &mut Self, input, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.comparison_text_raw = input.read(cx).value().to_string();
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe(
            &similarity_slider,
            |this: &mut Self, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    if !this.filter.preserve_order {
                        this.threshold = val.start().clamp(0.0, 1.0);
                        this.schedule_persist_workshop(cx);
                        cx.notify();
                    }
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &max_words_input,
            window,
            |this: &mut Self, input, ev: &InputEvent, window, cx| {
                if matches!(
                    ev,
                    InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                ) {
                    let raw = input.read(cx).value().to_string();
                    if let Ok(v) = raw.trim().parse::<u32>() {
                        let clamped = v.clamp(1, 20);
                        this.filter.max_words = clamped;
                        this.schedule_persist_workshop(cx);
                        if matches!(ev, InputEvent::Blur | InputEvent::PressEnter { .. })
                            && clamped != v
                        {
                            input.update(cx, |s, cx| s.set_value(clamped.to_string(), window, cx));
                        }
                        cx.notify();
                    } else if matches!(ev, InputEvent::Blur) {
                        let fallback = this.filter.max_words.to_string();
                        input.update(cx, |s, cx| s.set_value(fallback, window, cx));
                    }
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &min_tags_input,
            window,
            |this: &mut Self, input, ev: &InputEvent, window, cx| {
                if matches!(
                    ev,
                    InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                ) {
                    let raw = input.read(cx).value().to_string();
                    if let Ok(v) = raw.trim().parse::<u32>() {
                        let clamped = v.clamp(1, 20);
                        this.filter.min_tags = clamped;
                        this.schedule_persist_workshop(cx);
                        if matches!(ev, InputEvent::Blur | InputEvent::PressEnter { .. })
                            && clamped != v
                        {
                            input.update(cx, |s, cx| s.set_value(clamped.to_string(), window, cx));
                        }
                        cx.notify();
                    } else if matches!(ev, InputEvent::Blur) {
                        let fallback = this.filter.min_tags.to_string();
                        input.update(cx, |s, cx| s.set_value(fallback, window, cx));
                    }
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &max_depth_input,
            window,
            |this: &mut Self, input, ev: &InputEvent, window, cx| {
                if matches!(
                    ev,
                    InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                ) {
                    let raw = input.read(cx).value().to_string();
                    if let Ok(v) = raw.trim().parse::<u32>() {
                        let clamped = v.clamp(1, 10);
                        this.filter.max_depth = clamped;
                        this.schedule_persist_workshop(cx);
                        if matches!(ev, InputEvent::Blur | InputEvent::PressEnter { .. })
                            && clamped != v
                        {
                            input.update(cx, |s, cx| s.set_value(clamped.to_string(), window, cx));
                        }
                        cx.notify();
                    } else if matches!(ev, InputEvent::Blur) {
                        let fallback = this.filter.max_depth.to_string();
                        input.update(cx, |s, cx| s.set_value(fallback, window, cx));
                    }
                }
            },
        ));
        subs.push(cx.subscribe(
            &mix_depth_slider,
            |this: &mut Self, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    this.filter.mix_depth = (val.start().round() as u32).clamp(0, 10);
                    this.schedule_persist_workshop(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe(
            &mix_branches_slider,
            |this: &mut Self, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    this.filter.mix_tandem_min_branches = (val.start().round() as u32).clamp(1, 10);
                    this.schedule_persist_workshop(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe(
            &mix_ratio_slider,
            |this: &mut Self, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    this.filter.mix_tandem_ratio = val.start().clamp(0.1, 1.0);
                    this.schedule_persist_workshop(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &simple_exclusions_input,
            window,
            |this: &mut Self, input, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::Change) {
                    let raw = input.read(cx).value().to_string();
                    this.filter.simple_exclusions = parse_tag_list(&raw);
                    this.schedule_persist_workshop(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &min_posts_input,
            window,
            |this: &mut Self, input, ev: &InputEvent, window, cx| {
                if matches!(
                    ev,
                    InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                ) {
                    let raw = input.read(cx).value().to_string();
                    if raw.trim().is_empty() {
                        this.filter.min_post_count = 0;
                        this.schedule_persist_workshop(cx);
                        cx.notify();
                    } else if let Ok(v) = raw.trim().parse::<u32>() {
                        this.filter.min_post_count = v;
                        this.schedule_persist_workshop(cx);
                        cx.notify();
                    } else if matches!(ev, InputEvent::Blur) {
                        let fallback = this.filter.min_post_count.to_string();
                        input.update(cx, |s, cx| s.set_value(fallback, window, cx));
                    }
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &exclusion_search_input,
            window,
            |this: &mut Self, input, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::Change) {
                    let q = input.read(cx).value().to_string();
                    this.tag_picker_state.update(cx, |s, cx| s.set_query(q, cx));
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &manual_tag_input,
            window,
            |this: &mut Self, _input, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.add_manual_tags(window, cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &merge_text_input,
            window,
            |this: &mut Self, input, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.merge_modal.raw_text = input.read(cx).value().to_string();
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe(
            &batch_threshold_slider,
            |this: &mut Self, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    this.pipeline.workshop_threshold = val.start().clamp(0.0, 1.0);
                    this.schedule_persist_pipeline(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &batch_preset_select,
            window,
            |this: &mut Self,
             _,
             ev: &SelectEvent<SearchableVec<PresetSelectOption>>,
             _window,
             cx| {
                let SelectEvent::Confirm(val) = ev;
                let next = val.clone().unwrap_or_else(|| "default".to_string());
                this.pipeline.preset_name = next;
                this.refresh_preset_registers();
                this.schedule_persist_pipeline(cx);
                cx.notify();
            },
        ));

        Self {
            core,
            tokio_rt,
            sink,
            on_send_to_taxonomy: None,
            viewer_folder: None,
            viewer_images: Vec::new(),
            mode: WorkshopMode::Workshop,
            input_tab: InputTab::Images,
            results_open: true,
            show_tag_rules: false,
            show_facets: false,
            show_exclusions: false,
            active_filter_bucket: FilterBucket::Partial,
            target_paths: Vec::new(),
            text_prompts_raw: String::new(),
            comparison_path: None,
            comparison_text_raw: String::new(),
            threshold,
            recursive: settings.workshop.recursive,
            filter,
            filter_saved_at: settings.workshop.filter_saved_at,
            raw_results: Vec::new(),
            ordered_results: Vec::new(),
            generating: false,
            gen_progress: 0.0,
            gen_stage: String::new(),
            dict_status,
            rule_catalog,
            downloading_dict: false,
            scanning_tags: false,
            pruning_lists: false,
            tag_counts: HashMap::new(),
            input_tags: Vec::new(),
            tag_facts: HashMap::new(),
            merge_modal: MergeFilterModalState {
                open: false,
                target: FilterBucket::Partial,
                loaded_file_name: None,
                raw_text: String::new(),
                text_input: merge_text_input,
            },
            expand_modal: ExpandPreviewModalState {
                open: false,
                lines: Vec::new(),
                truncated: false,
            },
            tag_refiner: None,
            pipeline,
            available_presets,
            preset_registers,
            batch_running: false,
            batch_progress: 0.0,
            batch_stage: String::new(),
            batch_result: None,
            target_scroll_handle: UniformListScrollHandle::new(),
            results_scroll_handle: UniformListScrollHandle::new(),
            text_prompts_input,
            cleaning_base_text_input,
            similarity_slider,
            max_words_input,
            min_tags_input,
            max_depth_input,
            mix_depth_slider,
            mix_branches_slider,
            mix_ratio_slider,
            simple_exclusions_input,
            min_posts_input,
            exclusion_search_input,
            manual_tag_input,
            tag_picker_state,
            batch_threshold_slider,
            batch_preset_select,
            persist_seq: 0,
            _persist_task: None,
            _gen_pump_task: None,
            _batch_pump_task: None,
            focus_handle: cx.focus_handle(),
            _subs: subs,
        }
    }

    pub fn set_viewer_context(
        &mut self,
        folder_path: Option<String>,
        images: Vec<ImageItemDto>,
        cx: &mut Context<Self>,
    ) {
        self.viewer_folder = folder_path;
        self.viewer_images = images;
        cx.notify();
    }

    pub fn set_send_to_taxonomy_handler(&mut self, cb: SendToTaxonomyCallback) {
        self.on_send_to_taxonomy = Some(cb);
    }

    pub fn accept_dropped_paths(
        &mut self,
        paths: Vec<PathBuf>,
        is_cleaning_base: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_open_modal() {
            return;
        }
        let normalized = win32_shell::normalize_dropped_paths(&paths);
        if normalized.is_empty() {
            return;
        }

        if is_cleaning_base {
            if let Some(img) = normalized.iter().find(|p| is_image_file_path(p)) {
                let norm_str = normalize_path(&img.to_string_lossy());
                self.comparison_path = Some(norm_str.clone());
                let name = img.file_name().and_then(|n| n.to_str()).unwrap_or("image");
                self.emit_toast(
                    format!("Cleaning base image: {name}"),
                    ToastLevel::Success,
                    window,
                    cx,
                );
                cx.notify();
                return;
            }
            if let Some(txt) = normalized
                .iter()
                .find(|p| p.extension().and_then(|e| e.to_str()) == Some("txt"))
            {
                if let Ok(content) = std::fs::read_to_string(txt) {
                    let existing = self.comparison_text_raw.trim();
                    let next = if existing.is_empty() {
                        content
                    } else {
                        format!("{existing}\n{content}")
                    };
                    self.comparison_text_raw = next.clone();
                    self.cleaning_base_text_input
                        .update(cx, |s, cx| s.set_value(&next, window, cx));
                    self.emit_toast(
                        "Loaded cleaning base tags from .txt",
                        ToastLevel::Success,
                        window,
                        cx,
                    );
                    cx.notify();
                    return;
                }
            }
            self.emit_toast(
                "Drop an image (.png/.jpg/.webp) or .txt file onto Cleaning Base",
                ToastLevel::Info,
                window,
                cx,
            );
            return;
        }

        let raw_strs: Vec<String> = normalized
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        let recursive = self.recursive;
        let db = Arc::clone(&self.core.db);
        let bg = cx
            .background_executor()
            .spawn(async move { scanner::scan_paths_blocking(&db, raw_strs, recursive) });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, async_cx: &mut AsyncApp| {
            let scanned = bg.await;
            let _ = weak.update(async_cx, |this, cx| {
                let new_paths: Vec<String> = scanned
                    .into_iter()
                    .map(|img| normalize_path(&img.path))
                    .collect();
                let current_norm: Vec<String> = this
                    .target_paths
                    .iter()
                    .map(|p| normalize_path(p))
                    .collect();
                let before = current_norm.len();
                let merged = unique_merge(&current_norm, &new_paths);
                let added = merged.len().saturating_sub(before);
                this.target_paths = merged;
                if added > 0 {
                    this.input_tab = InputTab::Images;
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn generated_prompts(&self) -> Vec<String> {
        self.ordered_results.clone()
    }

    pub fn sync_filter_from_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.core.settings.get();
        self.filter = settings.workshop.filter;
        self.filter_saved_at = settings.workshop.filter_saved_at;
        self.threshold = settings.workshop.threshold.clamp(0.0, 1.0);
        self.recursive = settings.workshop.recursive;

        let eff_sim = compute_effective_similarity(self.filter.preserve_order, self.threshold);
        self.similarity_slider
            .update(cx, |s, cx| s.set_value(eff_sim, window, cx));
        self.max_words_input.update(cx, |s, cx| {
            s.set_value(self.filter.max_words.to_string(), window, cx)
        });
        self.min_tags_input.update(cx, |s, cx| {
            s.set_value(self.filter.min_tags.to_string(), window, cx)
        });
        self.max_depth_input.update(cx, |s, cx| {
            s.set_value(self.filter.max_depth.to_string(), window, cx)
        });
        self.min_posts_input.update(cx, |s, cx| {
            s.set_value(self.filter.min_post_count.to_string(), window, cx)
        });
        self.simple_exclusions_input.update(cx, |s, cx| {
            s.set_value(self.filter.simple_exclusions.join(", "), window, cx)
        });
        self.recompute_ordered_results();
        cx.notify();
    }

    pub fn has_focused_custom_input(&self, window: &Window, cx: &App) -> (bool, bool) {
        let mut focused = self
            .text_prompts_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
            || self
                .cleaning_base_text_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .max_words_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .min_tags_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .max_depth_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .simple_exclusions_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .min_posts_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .exclusion_search_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .manual_tag_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || (self.merge_modal.open
                && self
                    .merge_modal
                    .text_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window));

        if let Some(ref refiner) = self.tag_refiner {
            let (m, f) = refiner.read(cx).has_focused_custom_input(window, cx);
            if m || f {
                return (m, true);
            }
            focused = focused || f;
        }
        (false, focused)
    }

    pub fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(refiner) = self.tag_refiner.clone() {
            let handled_inner = refiner.update(cx, |r, cx| r.handle_escape(window, cx));
            if !handled_inner {
                self.tag_refiner = None;
                cx.notify();
            }
            return true;
        }
        if self.merge_modal.open {
            self.merge_modal.open = false;
            cx.notify();
            return true;
        }
        if self.expand_modal.open {
            self.expand_modal.open = false;
            cx.notify();
            return true;
        }
        false
    }

    // -----------------------------------------------------------------------
    // Internal Actions & State Mutations (Testable)
    // -----------------------------------------------------------------------

    pub fn set_preserve_order(
        &mut self,
        preserve_order: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.filter.preserve_order = preserve_order;
        let eff = compute_effective_similarity(preserve_order, self.threshold);
        if let Some(win) = window {
            self.similarity_slider
                .update(cx, |s, cx| s.set_value(eff, win, cx));
        }
        self.schedule_persist_workshop(cx);
        cx.notify();
    }

    pub fn effective_similarity_threshold(&self) -> f32 {
        compute_effective_similarity(self.filter.preserve_order, self.threshold)
    }

    pub fn target_paths(&self) -> &[String] {
        &self.target_paths
    }

    pub fn comparison_path(&self) -> Option<&str> {
        self.comparison_path.as_deref()
    }

    pub fn has_open_tag_refiner(&self) -> bool {
        self.tag_refiner.is_some()
    }

    pub fn has_open_modal(&self) -> bool {
        self.merge_modal.open || self.expand_modal.open || self.tag_refiner.is_some()
    }

    pub fn open_merge_filter_modal(&mut self, cx: &mut Context<Self>) {
        self.merge_modal.target = self.active_filter_bucket;
        self.merge_modal.open = true;
        cx.notify();
    }

    pub fn filter(&self) -> &WorkshopFilter {
        &self.filter
    }

    pub fn open_tag_refiner_for_prompt(
        &mut self,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.text_prompts_raw = prompt;
        self.open_refiner_modal(window, cx);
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

    fn recompute_ordered_results(&mut self) {
        self.ordered_results = order_results(
            &self.raw_results,
            &self.filter.result_order,
            self.filter.order_seed,
        );
    }

    fn schedule_persist_workshop(&mut self, cx: &mut Context<Self>) {
        self.persist_seq = self.persist_seq.wrapping_add(1);
        let seq = self.persist_seq;
        let core = Arc::clone(&self.core);
        let filter = self.filter.clone();
        let threshold = self.threshold;
        let recursive = self.recursive;
        let saved_at = now_unix_ms().max(self.filter_saved_at.saturating_add(1));
        self.filter_saved_at = saved_at;

        self._persist_task = Some(cx.spawn(async move |this, async_cx| {
            async_cx
                .background_executor()
                .timer(Duration::from_millis(PERSIST_DEBOUNCE_MS))
                .await;
            let still_latest = this
                .read_with(async_cx, |ctrl, _| ctrl.persist_seq == seq)
                .unwrap_or(false);
            if still_latest {
                let _ = core.settings.patch(serde_json::json!({
                    "workshop": {
                        "filter": filter,
                        "filterSavedAt": saved_at,
                        "threshold": threshold,
                        "recursive": recursive,
                    }
                }));
            }
        }));
    }

    fn schedule_persist_pipeline(&mut self, cx: &mut Context<Self>) {
        self.persist_seq = self.persist_seq.wrapping_add(1);
        let seq = self.persist_seq;
        let core = Arc::clone(&self.core);
        let pipeline = self.pipeline.clone();

        self._persist_task = Some(cx.spawn(async move |this, async_cx| {
            async_cx
                .background_executor()
                .timer(Duration::from_millis(PERSIST_DEBOUNCE_MS))
                .await;
            let still_latest = this
                .read_with(async_cx, |ctrl, _| ctrl.persist_seq == seq)
                .unwrap_or(false);
            if still_latest {
                let _ = core.settings.patch(serde_json::json!({
                    "pipeline": pipeline,
                }));
            }
        }));
    }

    fn persist_filter_immediately(&mut self) {
        let saved_at = now_unix_ms().max(self.filter_saved_at.saturating_add(1));
        self.filter_saved_at = saved_at;
        let _ = self.core.settings.patch(serde_json::json!({
            "workshop": {
                "filter": self.filter,
                "filterSavedAt": saved_at,
                "threshold": self.threshold,
                "recursive": self.recursive,
            }
        }));
    }

    fn import_from_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.viewer_images.is_empty() {
            self.emit_toast("No images loaded in viewer", ToastLevel::Info, window, cx);
            return;
        }
        let incoming: Vec<String> = self
            .viewer_images
            .iter()
            .map(|img| normalize_path(&img.path))
            .collect();
        let current_norm: Vec<String> = self
            .target_paths
            .iter()
            .map(|p| normalize_path(p))
            .collect();
        let merged = unique_merge(&current_norm, &incoming);
        let added = merged.len().saturating_sub(current_norm.len());
        self.target_paths = merged;
        self.input_tab = InputTab::Images;
        self.emit_toast(
            format!(
                "Imported {} image(s) from viewer (+{added} new)",
                incoming.len()
            ),
            ToastLevel::Success,
            window,
            cx,
        );
        cx.notify();
    }

    fn pick_add_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fut = win32_shell::open_files_dialog_with_filter(
            window,
            "Add Image Files",
            "Images",
            &["png", "jpg", "jpeg", "webp"],
        );
        let weak = cx.entity().downgrade();
        let db = Arc::clone(&self.core.db);
        let recursive = self.recursive;

        cx.spawn_in(window, async move |_, async_cx| {
            let paths = fut.await;
            if paths.is_empty() {
                return;
            }
            let raw_strs: Vec<String> = paths
                .into_iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect();
            let scanned = async_cx
                .background_executor()
                .spawn(async move { scanner::scan_paths_blocking(&db, raw_strs, recursive) })
                .await;
            let _ = weak.update(async_cx, |this, cx| {
                let incoming: Vec<String> = scanned
                    .into_iter()
                    .map(|i| normalize_path(&i.path))
                    .collect();
                let current_norm: Vec<String> = this
                    .target_paths
                    .iter()
                    .map(|p| normalize_path(p))
                    .collect();
                this.target_paths = unique_merge(&current_norm, &incoming);
                this.input_tab = InputTab::Images;
                cx.notify();
            });
        })
        .detach();
    }

    fn pick_add_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fut = win32_shell::open_folder_dialog(window, "Add Image Folder");
        let weak = cx.entity().downgrade();
        let db = Arc::clone(&self.core.db);
        let recursive = self.recursive;

        cx.spawn_in(window, async move |_, async_cx| {
            let Some(folder) = fut.await else {
                return;
            };
            let raw_strs = vec![folder.to_string_lossy().to_string()];
            let scanned = async_cx
                .background_executor()
                .spawn(async move { scanner::scan_paths_blocking(&db, raw_strs, recursive) })
                .await;
            let _ = weak.update(async_cx, |this, cx| {
                let incoming: Vec<String> = scanned
                    .into_iter()
                    .map(|i| normalize_path(&i.path))
                    .collect();
                let current_norm: Vec<String> = this
                    .target_paths
                    .iter()
                    .map(|p| normalize_path(p))
                    .collect();
                this.target_paths = unique_merge(&current_norm, &incoming);
                this.input_tab = InputTab::Images;
                cx.notify();
            });
        })
        .detach();
    }

    fn pick_load_text_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fut = win32_shell::open_file_dialog_with_filter(
            window,
            "Load Prompts (.txt)",
            "Text files",
            &["txt"],
        );
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, async_cx| {
            let Some(path) = fut.await else {
                return;
            };
            let content = async_cx
                .background_executor()
                .spawn(async move { std::fs::read_to_string(&path).map_err(|e| e.to_string()) })
                .await;
            let _ = async_cx.update(|window, cx| {
                if let Ok(text) = content {
                    let _ = weak.update(cx, |this, cx| {
                        let next = if this.text_prompts_raw.trim().is_empty() {
                            text
                        } else {
                            format!("{}\n{}", this.text_prompts_raw, text)
                        };
                        this.text_prompts_raw = next.clone();
                        this.text_prompts_input
                            .update(cx, |s, cx| s.set_value(&next, window, cx));
                        this.input_tab = InputTab::Text;
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }

    fn pick_comparison_base(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fut = win32_shell::open_file_dialog_with_filter(
            window,
            "Choose Cleaning Base Image",
            "Images",
            &["png", "jpg", "jpeg", "webp"],
        );
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, async_cx| {
            let Some(path) = fut.await else {
                return;
            };
            let _ = weak.update(async_cx, |this, cx| {
                this.comparison_path = Some(normalize_path(&path.to_string_lossy()));
                cx.notify();
            });
        })
        .detach();
    }

    fn run_generate_or_compare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.generating {
            return;
        }
        let target_prompts = split_lines(&self.text_prompts_raw);
        let comparison_prompts = parse_tag_list(&self.comparison_text_raw);
        if self.target_paths.is_empty() && target_prompts.is_empty() {
            self.emit_toast(
                "Add target images or text prompts first",
                ToastLevel::Error,
                window,
                cx,
            );
            return;
        }

        self.generating = true;
        self.gen_progress = 0.0;
        self.gen_stage = "Starting...".to_string();
        cx.notify();

        let (prog_tx, prog_rx) = self.tokio_rt.bridge_stream::<ProgressUpdate>(64);
        let entity = cx.entity();
        self._gen_pump_task = Some(spawn_gpui_event_pump(
            prog_rx,
            &entity,
            cx,
            |upd, this, cx| {
                let _ = &upd.event;
                this.gen_progress = upd.pct.clamp(0.0, 100.0);
                this.gen_stage = upd.stage;
                cx.notify();
            },
        ));

        let core = Arc::clone(&self.core);
        let target_paths = self.target_paths.clone();
        let comparison_path = self.comparison_path.clone();
        let threshold = self.effective_similarity_threshold();
        let filter = self.filter.clone();

        let bg = cx.background_executor().spawn(async move {
            let meta = DefaultMetadataSource::default();
            let sink = ChannelProgressSink(prog_tx);
            if comparison_path.is_some() || !comparison_prompts.is_empty() {
                let comp_paths: Vec<String> = comparison_path.into_iter().collect();
                ops::compare_tags(
                    Some(&core.db),
                    &meta,
                    Some(&core.app_data_dir),
                    &target_paths,
                    &target_prompts,
                    &comp_paths,
                    &comparison_prompts,
                    threshold,
                    &filter,
                    &sink,
                )
            } else {
                ops::generate_wildcards(
                    Some(&core.db),
                    &meta,
                    Some(&core.app_data_dir),
                    &target_paths,
                    &target_prompts,
                    threshold,
                    &filter,
                    &sink,
                )
            }
        });

        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, async_cx| {
            let res = bg.await;
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.generating = false;
                    this.gen_progress = 0.0;
                    this.gen_stage.clear();
                    this._gen_pump_task = None;
                    match res {
                        Ok(lines) => {
                            let count = lines.len();
                            this.raw_results = lines;
                            this.recompute_ordered_results();
                            this.emit_toast(
                                format!("Workshop complete: {count} result(s)"),
                                ToastLevel::Success,
                                window,
                                cx,
                            );
                        }
                        Err(err) => {
                            this.emit_toast(err, ToastLevel::Error, window, cx);
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn rescan_input_tags(&mut self, cx: &mut Context<Self>) {
        if self.scanning_tags {
            return;
        }
        self.scanning_tags = true;
        cx.notify();

        let core = Arc::clone(&self.core);
        let paths = self.target_paths.clone();
        let text_prompts = split_lines(&self.text_prompts_raw);

        let bg = cx.background_executor().spawn(async move {
            let meta = DefaultMetadataSource::default();
            let mut counts = if paths.is_empty() {
                HashMap::new()
            } else {
                ops::get_tag_counts(Some(&core.db), &meta, &paths)?
            };
            for line in text_prompts {
                for tag in split_prompt_tags(&line) {
                    *counts.entry(tag).or_insert(0) += 1;
                }
            }
            let mut unique: Vec<String> = counts.keys().cloned().collect();
            unique.sort();
            let facts_vec = tagdict::tag_dict_classify(&core.app_data_dir, unique.clone());
            let facts: HashMap<String, TagFacts> =
                facts_vec.into_iter().map(|f| (f.tag.clone(), f)).collect();
            Ok::<_, String>((counts, unique, facts))
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, async_cx| {
            let res = bg.await;
            let _ = weak.update(async_cx, |this, cx| {
                this.scanning_tags = false;
                if let Ok((counts, unique, facts)) = res {
                    this.tag_counts = counts;
                    this.input_tags = unique.clone();
                    this.tag_facts = facts;
                    this.tag_picker_state
                        .update(cx, |s, cx| s.set_tags(unique, cx));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_refiner_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let core = Arc::clone(&self.core);
        let sink = self.sink.clone();
        let paths = self.target_paths.clone();
        let text_prompts = split_lines(&self.text_prompts_raw);
        let workshop_entity = cx.entity().downgrade();

        if paths.is_empty() && text_prompts.is_empty() {
            self.emit_toast(
                "Add images or text prompts first",
                ToastLevel::Info,
                window,
                cx,
            );
            return;
        }

        self.scanning_tags = true;
        cx.notify();

        let bg = cx.background_executor().spawn(async move {
            let meta = DefaultMetadataSource::default();
            let mut counts = if paths.is_empty() {
                HashMap::new()
            } else {
                ops::get_tag_counts(Some(&core.db), &meta, &paths)?
            };
            for line in text_prompts {
                for tag in split_prompt_tags(&line) {
                    *counts.entry(tag).or_insert(0) += 1;
                }
            }
            Ok::<_, String>(counts)
        });

        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, async_cx| {
            let res = bg.await;
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.scanning_tags = false;
                    match res {
                        Ok(counts) => {
                            let mut unique: Vec<String> = counts.keys().cloned().collect();
                            unique.sort();
                            let facts_vec =
                                tagdict::tag_dict_classify(&this.core.app_data_dir, unique.clone());
                            this.tag_facts =
                                facts_vec.into_iter().map(|f| (f.tag.clone(), f)).collect();
                            this.tag_counts = counts.clone();
                            this.input_tags = unique.clone();
                            this.tag_picker_state
                                .update(cx, |s, cx| s.set_tags(unique, cx));

                            let on_saved_ws = workshop_entity.clone();
                            let on_saved: TagRefinerCallback = Arc::new(move |window, cx| {
                                let _ = on_saved_ws.update(cx, |ws, cx| {
                                    ws.sync_filter_from_settings(window, cx);
                                });
                            });
                            let on_close_ws = workshop_entity.clone();
                            let on_close: TagRefinerCallback = Arc::new(move |_window, cx| {
                                let _ = on_close_ws.update(cx, |ws, cx| {
                                    ws.tag_refiner = None;
                                    cx.notify();
                                });
                            });
                            let core_r = Arc::clone(&this.core);
                            let sink_r = sink.clone();
                            let refiner = cx.new(|cx| {
                                let mut r = TagRefinerController::new(
                                    core_r,
                                    sink_r,
                                    None,
                                    String::new(),
                                    Some(on_saved),
                                    window,
                                    cx,
                                );
                                r.set_on_close(on_close);
                                r.load_tag_counts(None, counts, cx);
                                r
                            });
                            this.tag_refiner = Some(refiner);
                        }
                        Err(err) => {
                            this.emit_toast(err, ToastLevel::Error, window, cx);
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn download_danbooru_dict(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.downloading_dict {
            return;
        }
        self.downloading_dict = true;
        cx.notify();

        let dir = self.core.app_data_dir.clone();
        let (tx, rx) = async_channel::bounded::<Result<TagDictStatus, String>>(1);
        if let Err(err) = self.tokio_rt.spawn_on_tokio(async move {
            let res = tagdict::tag_dict_download(&dir).await;
            let _ = tx.send(res).await;
        }) {
            self.downloading_dict = false;
            self.emit_toast(err.to_string(), ToastLevel::Error, window, cx);
            cx.notify();
            return;
        }

        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, async_cx| {
            let Ok(res) = rx.recv().await else {
                return;
            };
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.downloading_dict = false;
                    match res {
                        Ok(status) => {
                            let tag_cnt = status.tag_count;
                            this.dict_status = Some(status);
                            if !this.input_tags.is_empty() {
                                let facts_vec = tagdict::tag_dict_classify(
                                    &this.core.app_data_dir,
                                    this.input_tags.clone(),
                                );
                                this.tag_facts =
                                    facts_vec.into_iter().map(|f| (f.tag.clone(), f)).collect();
                            }
                            this.emit_toast(
                                format!("Tag dictionary installed — {tag_cnt} tags"),
                                ToastLevel::Success,
                                window,
                                cx,
                            );
                        }
                        Err(err) => {
                            this.emit_toast(err, ToastLevel::Error, window, cx);
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn install_local_csv(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fut = win32_shell::open_file_dialog_with_filter(
            window,
            "Install Danbooru Tag CSV",
            "CSV files",
            &["csv"],
        );
        let dir = self.core.app_data_dir.clone();
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, async_cx| {
            let Some(path) = fut.await else {
                return;
            };
            let res = async_cx
                .background_executor()
                .spawn(async move {
                    let body = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
                    tagdict::install_csv(&dir, &body)
                })
                .await;
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    match res {
                        Ok(status) => {
                            let cnt = status.tag_count;
                            this.dict_status = Some(status);
                            if !this.input_tags.is_empty() {
                                let facts_vec = tagdict::tag_dict_classify(
                                    &this.core.app_data_dir,
                                    this.input_tags.clone(),
                                );
                                this.tag_facts =
                                    facts_vec.into_iter().map(|f| (f.tag.clone(), f)).collect();
                            }
                            this.emit_toast(
                                format!("Installed local CSV ({cnt} tags)"),
                                ToastLevel::Success,
                                window,
                                cx,
                            );
                        }
                        Err(err) => this.emit_toast(err, ToastLevel::Error, window, cx),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn prune_covered_entries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pruning_lists {
            return;
        }
        let entries: Vec<String> = self
            .filter
            .exact_match
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if entries.is_empty() {
            self.emit_toast("Exact list is empty", ToastLevel::Info, window, cx);
            return;
        }
        let facts_vec = tagdict::tag_dict_classify(&self.core.app_data_dir, entries);
        if facts_vec.is_empty() {
            self.emit_toast(
                "Install the tag dictionary first",
                ToastLevel::Info,
                window,
                cx,
            );
            return;
        }
        let facts_map: HashMap<String, TagFacts> =
            facts_vec.into_iter().map(|f| (f.tag.clone(), f)).collect();

        let mut rule_only_filter = self.filter.clone();
        rule_only_filter.exact_match.clear();
        rule_only_filter.partial_match.clear();

        let before = self.filter.exact_match.len();
        self.filter.exact_match.retain(|entry| {
            let reason = tag_exclusion_reason(entry, &rule_only_filter, facts_map.get(entry));
            !matches!(
                reason,
                Some(
                    TagExclusionReason::Category
                        | TagExclusionReason::Identity
                        | TagExclusionReason::Rarity
                )
            )
        });
        let removed = before.saturating_sub(self.filter.exact_match.len());
        if removed == 0 {
            self.emit_toast(
                "Nothing to prune — no list entry is covered by an active rule",
                ToastLevel::Info,
                window,
                cx,
            );
        } else {
            self.schedule_persist_workshop(cx);
            self.emit_toast(
                format!("Pruned {removed} covered exact-match entry(s)"),
                ToastLevel::Success,
                window,
                cx,
            );
        }
        cx.notify();
    }

    fn add_manual_tags(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.manual_tag_input.read(cx).value().to_string();
        let incoming = parse_tag_list(&raw);
        if incoming.is_empty() {
            return;
        }
        let bucket = self.active_filter_bucket;
        let list = bucket.list_mut(&mut self.filter);
        let merged = unique_merge(list, &incoming);
        let added = merged.len().saturating_sub(list.len());
        *list = merged;
        self.manual_tag_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.schedule_persist_workshop(cx);
        if added > 0 {
            self.emit_toast(
                format!("Added {added} tag(s) to {}", bucket.label()),
                ToastLevel::Success,
                window,
                cx,
            );
        }
        cx.notify();
    }

    fn save_active_filter_file(&self, window: &mut Window, cx: &mut App) {
        let bucket = self.active_filter_bucket;
        let content = bucket.list(&self.filter).join(", ");
        let filename = bucket.default_filename();
        match ops::save_filter_file(&self.core.app_data_dir, filename, &content) {
            Ok(()) => self.emit_toast(format!("Saved {filename}"), ToastLevel::Success, window, cx),
            Err(err) => self.emit_toast(err, ToastLevel::Error, window, cx),
        }
    }

    fn load_default_filter_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let bucket = self.active_filter_bucket;
        let filename = bucket.default_filename();
        match ops::load_filter_file(&self.core.app_data_dir, filename) {
            Ok(content) => {
                let parsed = parse_tag_list(&content);
                let count = parsed.len();
                *bucket.list_mut(&mut self.filter) = parsed;
                self.persist_filter_immediately();
                self.emit_toast(
                    format!("Loaded {count} tag(s) from {filename}"),
                    ToastLevel::Success,
                    window,
                    cx,
                );
                cx.notify();
            }
            Err(err) => self.emit_toast(err, ToastLevel::Error, window, cx),
        }
    }

    fn pick_merge_filter_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fut = win32_shell::open_file_dialog_with_filter(
            window,
            "Select Filter List (.txt)",
            "Text files",
            &["txt"],
        );
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, async_cx| {
            let Some(path) = fut.await else {
                return;
            };
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string);
            let content = async_cx
                .background_executor()
                .spawn(async move { std::fs::read_to_string(&path).map_err(|e| e.to_string()) })
                .await;
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    match content {
                        Ok(text) => {
                            this.merge_modal.loaded_file_name = file_name;
                            this.merge_modal.raw_text = text.clone();
                            this.merge_modal
                                .text_input
                                .update(cx, |s, cx| s.set_value(&text, window, cx));
                        }
                        Err(err) => this.emit_toast(err, ToastLevel::Error, window, cx),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn apply_merge_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.merge_modal.target;
        let raw = self.merge_modal.raw_text.clone();
        let preview = merge_filter_preview(target.list(&self.filter), &raw);
        let added_count = preview.added.len();
        if added_count > 0 {
            let list = target.list_mut(&mut self.filter);
            *list = unique_merge(list, &preview.added);
            self.persist_filter_immediately();
        }
        self.merge_modal.open = false;
        self.merge_modal.raw_text.clear();
        self.merge_modal.loaded_file_name = None;
        self.merge_modal
            .text_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.emit_toast(
            format!(
                "Merged {added_count} new tag(s) into {} ({} already present)",
                target.label(),
                preview.already_present.len()
            ),
            ToastLevel::Success,
            window,
            cx,
        );
        cx.notify();
    }

    fn copy_results(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ordered_results.is_empty() {
            return;
        }
        let text = self.ordered_results.join("\n");
        let count = self.ordered_results.len();
        if write_clipboard_with_retry(&text, cx) {
            self.emit_toast(
                format!("Copied {count} line(s) to clipboard"),
                ToastLevel::Success,
                window,
                cx,
            );
        } else {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.emit_toast(
                format!("Copied {count} line(s) to clipboard"),
                ToastLevel::Success,
                window,
                cx,
            );
        }
    }

    fn expand_results_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ordered_results.is_empty() {
            return;
        }
        let input = self.ordered_results.clone();
        let bg = cx
            .background_executor()
            .spawn(async move { ops::expand_wildcards(&input, Some(EXPAND_PREVIEW_CAP + 1)) });
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, async_cx| {
            let res = bg.await;
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    match res {
                        Ok(mut expanded) => {
                            let truncated = expanded.len() > EXPAND_PREVIEW_CAP;
                            if truncated {
                                expanded.truncate(EXPAND_PREVIEW_CAP);
                            }
                            this.expand_modal = ExpandPreviewModalState {
                                open: true,
                                lines: expanded,
                                truncated,
                            };
                        }
                        Err(err) => this.emit_toast(err, ToastLevel::Error, window, cx),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn export_results(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ordered_results.is_empty() {
            return;
        }
        let content = self.ordered_results.join("\n");
        let fut = win32_shell::save_file_dialog_with_filter(
            window,
            "Export Wildcards",
            "wildcards.txt",
            "Text files",
            &["txt"],
        );
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, async_cx| {
            let Some(path) = fut.await else {
                return;
            };
            let res = async_cx
                .background_executor()
                .spawn(async move { ops::save_to_file(&path, &content) })
                .await;
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| match res {
                    Ok(()) => {
                        this.emit_toast("Exported wildcards", ToastLevel::Success, window, cx)
                    }
                    Err(err) => this.emit_toast(err, ToastLevel::Error, window, cx),
                });
            });
        })
        .detach();
    }

    pub fn send_results_to_taxonomy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ordered_results.is_empty() {
            self.emit_toast("Generate prompts first", ToastLevel::Info, window, cx);
            return;
        }
        if let Some(cb) = self.on_send_to_taxonomy.clone() {
            cb(self.ordered_results.clone(), window, cx);
        } else {
            self.emit_toast(
                "Tag Taxonomy handoff is not wired in this host",
                ToastLevel::Info,
                window,
                cx,
            );
        }
    }

    // -----------------------------------------------------------------------
    // Batch Mode Actions
    // -----------------------------------------------------------------------

    fn refresh_preset_registers(&mut self) {
        let settings = self.core.settings.get();
        self.preset_registers = resolve_preset_registers(
            &self.core.app_data_dir,
            &settings.classifier,
            &self.pipeline.preset_name,
        );
    }

    fn refresh_presets_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.core.settings.get();
        self.available_presets =
            list_available_presets(&self.core.app_data_dir, &settings.classifier);
        let opts: Vec<PresetSelectOption> = self
            .available_presets
            .iter()
            .map(|p| PresetSelectOption {
                value: p.clone(),
                label: SharedString::from(if p == "default" {
                    "default (current)".to_string()
                } else {
                    p.clone()
                }),
            })
            .collect();
        let selected_ix = opts
            .iter()
            .position(|o| o.value == self.pipeline.preset_name)
            .unwrap_or(0);
        self.batch_preset_select.update(cx, |sel, cx| {
            sel.set_items(SearchableVec::new(opts), window, cx);
            sel.set_selected_index(Some(IndexPath::default().row(selected_ix)), window, cx);
        });
        self.refresh_preset_registers();
        self.emit_toast(
            format!("Found {} preset(s)", self.available_presets.len()),
            ToastLevel::Success,
            window,
            cx,
        );
        cx.notify();
    }

    fn pick_batch_folder(&mut self, is_source: bool, window: &mut Window, cx: &mut Context<Self>) {
        let title = if is_source {
            "Select Batch Source Folder"
        } else {
            "Select Batch Output Folder"
        };
        let fut = win32_shell::open_folder_dialog(window, title);
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, async_cx| {
            let Some(path) = fut.await else {
                return;
            };
            let norm = normalize_folder_scope(&path.to_string_lossy());
            let _ = weak.update(async_cx, |this, cx| {
                if is_source {
                    this.pipeline.source_folder = norm;
                } else {
                    this.pipeline.output_folder = norm;
                }
                this.schedule_persist_pipeline(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn run_batch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.batch_running {
            return;
        }
        if self.pipeline.source_folder.trim().is_empty()
            || self.pipeline.output_folder.trim().is_empty()
        {
            self.emit_toast(
                "Set source and output folders first",
                ToastLevel::Error,
                window,
                cx,
            );
            return;
        }

        self.batch_running = true;
        self.batch_progress = 0.0;
        self.batch_stage = "Starting batch...".to_string();
        self.batch_result = None;
        cx.notify();

        let (prog_tx, prog_rx) = self.tokio_rt.bridge_stream::<ProgressUpdate>(64);
        let entity = cx.entity();
        self._batch_pump_task = Some(spawn_gpui_event_pump(
            prog_rx,
            &entity,
            cx,
            |upd, this, cx| {
                let _ = &upd.event;
                this.batch_progress = upd.pct.clamp(0.0, 100.0);
                this.batch_stage = upd.stage;
                cx.notify();
            },
        ));

        let core = Arc::clone(&self.core);
        let settings = core.settings.get();
        let request = build_workshop_batch_request(
            &self.pipeline,
            &self.filter,
            &settings.mobile_server.nsfw_tags,
        );

        let bg = cx.background_executor().spawn(async move {
            let meta = DefaultMetadataSource::default();
            let sink = ChannelProgressSink(prog_tx);
            run_workshop_batch(
                Some(&core.db),
                &meta,
                Some(&core.app_data_dir),
                &request,
                &sink,
            )
        });

        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, async_cx| {
            let res = bg.await;
            let _ = async_cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.batch_running = false;
                    this.batch_progress = 0.0;
                    this.batch_stage.clear();
                    this._batch_pump_task = None;
                    match &res {
                        Ok(out) => {
                            this.emit_toast(
                                format!("Batch done — {} file(s) saved", out.saved_files.len()),
                                ToastLevel::Success,
                                window,
                                cx,
                            );
                        }
                        Err(err) => {
                            this.emit_toast(err.clone(), ToastLevel::Error, window, cx);
                        }
                    }
                    this.batch_result = Some(res);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // Render Helpers
    // -----------------------------------------------------------------------

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let text_lines = split_lines(&self.text_prompts_raw).len();
        let mode_ix = match self.mode {
            WorkshopMode::Workshop => 0,
            WorkshopMode::Batch => 1,
        };

        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .bg(rgb(theme::SOLID_PANEL))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        TabBar::new("workshop-mode-tabs")
                            .segmented()
                            .small()
                            .selected_index(mode_ix)
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                this.mode = if *ix == 1 {
                                    WorkshopMode::Batch
                                } else {
                                    WorkshopMode::Workshop
                                };
                                cx.notify();
                            }))
                            .children([
                                gpui_kit::component::tab::Tab::new().label("Workshop"),
                                gpui_kit::component::tab::Tab::new().label("Batch"),
                            ]),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child(match self.mode {
                                WorkshopMode::Workshop => format!(
                                    "{} images · {} text lines · {} results",
                                    self.target_paths.len(),
                                    text_lines,
                                    self.ordered_results.len()
                                ),
                                WorkshopMode::Batch => {
                                    "Extract -> Clean -> Classify -> Save batch output".to_string()
                                }
                            }),
                    ),
            )
            .when(self.mode == WorkshopMode::Workshop, |el| {
                el.child(
                    Button::new("workshop-toggle-results")
                        .xsmall()
                        .with_variant(if self.results_open {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Ghost
                        })
                        .label(if self.results_open {
                            "Hide Results"
                        } else {
                            "Show Results"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.results_open = !this.results_open;
                            cx.notify();
                        })),
                )
            })
    }

    fn render_input_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let text_lines = split_lines(&self.text_prompts_raw).len();
        let tab_ix = match self.input_tab {
            InputTab::Images => 0,
            InputTab::Text => 1,
        };
        let target_count = self.target_paths.len();

        div()
            .id("workshop-input-rail")
            .w(px(276.))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(theme::SOLID_NESTED))
            .border_r_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .drag_over::<ExternalPaths>(|style, _, _, _| {
                style.border_color(rgb(theme::ACCENT_BLUE_LIGHT))
            })
            .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.accept_dropped_paths(paths.paths().to_vec(), false, window, cx);
                cx.stop_propagation();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .px_2()
                    .py_1p5()
                    .border_b_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .bg(rgb(theme::SOLID_PANEL))
                    .child(
                        TabBar::new("workshop-input-tabs")
                            .segmented()
                            .small()
                            .selected_index(tab_ix)
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                this.input_tab = if *ix == 1 {
                                    InputTab::Text
                                } else {
                                    InputTab::Images
                                };
                                cx.notify();
                            }))
                            .children([
                                Tab::new().label(format!("Images ({target_count})")),
                                Tab::new().label(format!("Text ({text_lines})")),
                            ]),
                    ),
            )
            // Action buttons row
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1p5()
                    .border_b_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .when(self.input_tab == InputTab::Images, |el| {
                        el.child(
                            Button::new("ws-import-viewer")
                                .xsmall()
                                .primary()
                                .label("Viewer")
                                .tooltip("Import current viewer images")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.import_from_viewer(window, cx);
                                })),
                        )
                        .child(
                            Button::new("ws-add-files")
                                .xsmall()
                                .ghost()
                                .label("+ Files")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.pick_add_files(window, cx);
                                })),
                        )
                        .child(
                            Button::new("ws-add-folder")
                                .xsmall()
                                .ghost()
                                .label("+ Folder")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.pick_add_folder(window, cx);
                                })),
                        )
                        .when(!self.target_paths.is_empty(), |el| {
                            el.child(
                                Button::new("ws-clear-images")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Delete)
                                    .tooltip("Clear target images")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.target_paths.clear();
                                        cx.notify();
                                    })),
                            )
                        })
                    })
                    .when(self.input_tab == InputTab::Text, |el| {
                        el.child(
                            Button::new("ws-load-txt")
                                .xsmall()
                                .ghost()
                                .label("Load .txt")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.pick_load_text_file(window, cx);
                                })),
                        )
                        .when(!self.text_prompts_raw.is_empty(), |el| {
                            el.child(
                                Button::new("ws-clear-text")
                                    .xsmall()
                                    .ghost()
                                    .label("Clear")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.text_prompts_raw.clear();
                                        this.text_prompts_input
                                            .update(cx, |s, cx| s.set_value("", window, cx));
                                        cx.notify();
                                    })),
                            )
                        })
                    }),
            )
            // Body
            .child(
                div().flex_1().min_h_0().p_2().child(match self.input_tab {
                    InputTab::Images => {
                        if self.target_paths.is_empty() {
                            div()
                                .size_full()
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap_1()
                                .p_3()
                                .rounded_md()
                                .border_1()
                                .border_color(rgba(theme::BORDER_SUBTLE))
                                .text_xs()
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child("Drop image files or folders here")
                                .child("or click Viewer / + Files / + Folder")
                                .into_any_element()
                        } else {
                            uniform_list(
                                "ws-target-paths-list",
                                target_count,
                                cx.processor(|this, range: Range<usize>, _window, _cx| {
                                    range
                                        .filter_map(|ix| {
                                            let path = this.target_paths.get(ix)?.clone();
                                            let name = Path::new(&path)
                                                .file_name()
                                                .and_then(|n| n.to_str())
                                                .unwrap_or(&path)
                                                .to_string();
                                            let path_remove = path.clone();
                                            let path_tip = bidi_ltr_path(&path);
                                            Some(
                                                div()
                                                    .id(("ws-target-row", ix))
                                                    .w_full()
                                                    .h(px(28.))
                                                    .px_2()
                                                    .mb_1()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_1()
                                                    .rounded_md()
                                                    .bg(rgb(theme::SOLID_CARD))
                                                    .border_1()
                                                    .border_color(rgba(theme::BORDER_SUBTLE))
                                                    .tooltip(move |window, cx| {
                                                        Tooltip::new(path_tip.clone())
                                                            .build(window, cx)
                                                    })
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .text_xs()
                                                            .text_color(rgb(theme::TEXT_PRIMARY))
                                                            .truncate()
                                                            .child(name),
                                                    )
                                                    .child(
                                                        Button::new(("ws-rm-path", ix))
                                                            .xsmall()
                                                            .ghost()
                                                            .label("×")
                                                            .on_click(_cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.target_paths.retain(|p| {
                                                                        normalize_path(p)
                                                                            != normalize_path(
                                                                                &path_remove,
                                                                            )
                                                                    });
                                                                    cx.notify();
                                                                },
                                                            )),
                                                    ),
                                            )
                                        })
                                        .collect::<Vec<_>>()
                                }),
                            )
                            .track_scroll(&self.target_scroll_handle)
                            .size_full()
                            .into_any_element()
                        }
                    }
                    InputTab::Text => div()
                        .size_full()
                        .child(Textarea::new(&self.text_prompts_input).h_full())
                        .into_any_element(),
                }),
            )
    }

    fn render_cleaning_base_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let base_label = self
            .comparison_path
            .as_deref()
            .and_then(|p| Path::new(p).file_name().and_then(|n| n.to_str()))
            .map(str::to_string);

        div()
            .id("ws-cleaning-base-card")
            .p_2p5()
            .rounded_lg()
            .border_1()
            .border_color(rgba(0xf59e0b44))
            .bg(rgb(theme::TINT_WARN))
            .flex()
            .flex_col()
            .gap_2()
            .drag_over::<ExternalPaths>(|style, _, _, _| {
                style.border_color(rgb(theme::ACCENT_AMBER_TEXT))
            })
            .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.accept_dropped_paths(paths.paths().to_vec(), true, window, cx);
                cx.stop_propagation();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_bold()
                            .text_color(rgb(theme::ACCENT_AMBER_TEXT))
                            .child("CLEANING BASE"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("Tags subtracted from every result"),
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
                            .min_w_0()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(theme::SOLID_BASE))
                            .border_1()
                            .border_color(rgba(theme::BORDER_DEFAULT))
                            .text_xs()
                            .text_color(rgb(if base_label.is_some() {
                                theme::TEXT_PRIMARY
                            } else {
                                theme::TEXT_MUTED
                            }))
                            .truncate()
                            .child(base_label.unwrap_or_else(|| {
                                "Drop base image here, or Pick Base…".to_string()
                            })),
                    )
                    .child(
                        Button::new("ws-pick-base")
                            .xsmall()
                            .ghost()
                            .label("Pick Base…")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick_comparison_base(window, cx);
                            })),
                    )
                    .when(
                        self.comparison_path.is_some()
                            || !self.comparison_text_raw.trim().is_empty(),
                        |el| {
                            el.child(
                                Button::new("ws-clear-base")
                                    .xsmall()
                                    .ghost()
                                    .label("Clear")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.comparison_path = None;
                                        this.comparison_text_raw.clear();
                                        this.cleaning_base_text_input
                                            .update(cx, |s, cx| s.set_value("", window, cx));
                                        cx.notify();
                                    })),
                            )
                        },
                    ),
            )
            .child(Textarea::new(&self.cleaning_base_text_input).h(px(56.)))
    }

    fn render_workshop_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let eff_sim = self.effective_similarity_threshold();
        let preserve = self.filter.preserve_order;

        div()
            .p_2p5()
            .rounded_lg()
            .border_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .bg(rgb(theme::SOLID_PANEL))
            .flex()
            .flex_col()
            .gap_2()
            .when(!self.filter.simple_mode, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .w(px(210.))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_SECONDARY))
                                        .child("Similarity"),
                                )
                                .child(
                                    div().flex_1().child(
                                        Slider::new(&self.similarity_slider).disabled(preserve),
                                    ),
                                )
                                .child(
                                    div()
                                        .w(px(36.))
                                        .text_xs()
                                        .font_bold()
                                        .text_color(rgb(if preserve {
                                            theme::ACCENT_EMERALD_TEXT
                                        } else {
                                            theme::ACCENT_BLUE_TEXT
                                        }))
                                        .child(format!("{eff_sim:.2}")),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_SECONDARY))
                                        .child("Max words"),
                                )
                                .child(
                                    div()
                                        .w(px(52.))
                                        .child(Input::new(&self.max_words_input).small()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_SECONDARY))
                                        .child("Min tags"),
                                )
                                .child(
                                    div()
                                        .w(px(52.))
                                        .child(Input::new(&self.min_tags_input).small()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_SECONDARY))
                                        .child("Max depth"),
                                )
                                .child(
                                    div()
                                        .w(px(52.))
                                        .child(Input::new(&self.max_depth_input).small()),
                                ),
                        ),
                )
            })
            // Mode pills row
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Button::new("ws-mode-simple")
                            .xsmall()
                            .with_variant(if self.filter.simple_mode {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Ghost
                            })
                            .label("Simple")
                            .tooltip("Simple string removal only, no similarity clustering")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.filter.simple_mode = !this.filter.simple_mode;
                                this.schedule_persist_workshop(cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ws-mode-mix")
                            .xsmall()
                            .with_variant(if self.filter.mix_mode {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Ghost
                            })
                            .label("Mix")
                            .tooltip("Recombine branches across prompts")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.filter.mix_mode = !this.filter.mix_mode;
                                this.schedule_persist_workshop(cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ws-mode-tag-order")
                            .xsmall()
                            .with_variant(if self.filter.preserve_order {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Ghost
                            })
                            .label("Tag order")
                            .tooltip("Preserve original tag order and lock similarity to 1.00")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let next = !this.filter.preserve_order;
                                this.set_preserve_order(next, Some(window), cx);
                            })),
                    )
                    .child(
                        Button::new("ws-mode-enhanced")
                            .xsmall()
                            .with_variant(if self.filter.use_enhanced {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Ghost
                            })
                            .label("Enhanced")
                            .tooltip("Read enhancer prompt output instead of raw prompt")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.filter.use_enhanced = !this.filter.use_enhanced;
                                this.schedule_persist_workshop(cx);
                                cx.notify();
                            })),
                    ),
            )
            // Simple exclusions textarea
            .when(self.filter.simple_mode, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::ACCENT_AMBER_TEXT))
                                .child("Simple exclusions"),
                        )
                        .child(Textarea::new(&self.simple_exclusions_input).h(px(52.))),
                )
            })
            // Mix mode controls
            .when(!self.filter.simple_mode && self.filter.mix_mode, |el| {
                el.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(theme::TINT_VIOLET))
                        .border_1()
                        .border_color(rgba(0xa855f744))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .w(px(170.))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_SECONDARY))
                                        .child("Mix depth"),
                                )
                                .child(div().flex_1().child(Slider::new(&self.mix_depth_slider)))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::ACCENT_PURPLE_TEXT))
                                        .child(self.filter.mix_depth.to_string()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .w(px(195.))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_SECONDARY))
                                        .child("Tandem branches"),
                                )
                                .child(div().flex_1().child(Slider::new(&self.mix_branches_slider)))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::ACCENT_PURPLE_TEXT))
                                        .child(self.filter.mix_tandem_min_branches.to_string()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .w(px(185.))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_SECONDARY))
                                        .child("Tandem ratio"),
                                )
                                .child(div().flex_1().child(Slider::new(&self.mix_ratio_slider)))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::ACCENT_PURPLE_TEXT))
                                        .child(format!(
                                            "{:.0}%",
                                            self.filter.mix_tandem_ratio * 100.0
                                        )),
                                ),
                        ),
                )
            })
    }

    fn render_tag_rules_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let installed = self.dict_status.as_ref().is_some_and(|s| s.installed);
        let status_summary = match &self.dict_status {
            Some(s) if s.installed => {
                format!(
                    "Installed ({} tags, {} aliases)",
                    s.tag_count, s.alias_count
                )
            }
            _ => "Not installed — dictionary rules are inert".to_string(),
        };

        let mut cat_counts: HashMap<&'static str, usize> = HashMap::new();
        let mut id_counts: HashMap<String, usize> = HashMap::new();
        let mut facet_counts: HashMap<String, usize> = HashMap::new();
        for tag in &self.input_tags {
            if let Some(f) = self.tag_facts.get(tag) {
                *cat_counts.entry(f.category.rule_id()).or_insert(0) += 1;
                if let Some(ref g) = f.identity_group {
                    *id_counts.entry(g.clone()).or_insert(0) += 1;
                }
                if let Some(ref fac) = f.facet {
                    *facet_counts.entry(fac.clone()).or_insert(0) += 1;
                }
            }
        }

        div()
            .rounded_lg()
            .border_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .bg(rgb(theme::SOLID_PANEL))
            .overflow_hidden()
            .child(
                div()
                    .id("ws-toggle-tag-rules")
                    .px_2p5()
                    .py_1p5()
                    .flex()
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .bg(rgb(theme::SOLID_CARD))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_tag_rules = !this.show_tag_rules;
                        if this.show_tag_rules && this.input_tags.is_empty() {
                            this.rescan_input_tags(cx);
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Icon::new(if self.show_tag_rules {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .xsmall(),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_bold()
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child("TAG RULES (DANBOORU)"),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(if installed {
                                theme::TEXT_SECONDARY
                            } else {
                                theme::ACCENT_AMBER_TEXT
                            }))
                            .child(status_summary.clone()),
                    ),
            )
            .when(self.show_tag_rules, |el| {
                el.child(
                    div()
                        .p_2p5()
                        .flex()
                        .flex_col()
                        .gap_2()
                        // Dict actions
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    Button::new("ws-dict-download")
                                        .xsmall()
                                        .primary()
                                        .disabled(self.downloading_dict)
                                        .label(if self.downloading_dict {
                                            "Downloading..."
                                        } else if installed {
                                            "Update Danbooru CSV"
                                        } else {
                                            "Download Danbooru CSV"
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.download_danbooru_dict(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("ws-dict-local")
                                        .xsmall()
                                        .ghost()
                                        .label("Install local CSV…")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.install_local_csv(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("ws-dict-prune")
                                        .xsmall()
                                        .ghost()
                                        .label("Prune covered entries")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.prune_covered_entries(window, cx);
                                        })),
                                ),
                        )
                        // Categories
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .w(px(76.))
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_SECONDARY))
                                        .child("Categories"),
                                )
                                .children(self.rule_catalog.categories.iter().enumerate().map(
                                    |(ix, rule)| {
                                        let active = self.filter.drop_categories.contains(&rule.id);
                                        let cnt =
                                            cat_counts.get(rule.id.as_str()).copied().unwrap_or(0);
                                        let id_clone = rule.id.clone();
                                        Button::new(("ws-cat", ix))
                                            .xsmall()
                                            .with_variant(if active {
                                                ButtonVariant::Danger
                                            } else {
                                                ButtonVariant::Ghost
                                            })
                                            .label(format!("{} ({cnt})", rule.label))
                                            .tooltip(rule.hint.clone())
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(pos) = this
                                                    .filter
                                                    .drop_categories
                                                    .iter()
                                                    .position(|x| x == &id_clone)
                                                {
                                                    this.filter.drop_categories.remove(pos);
                                                } else {
                                                    this.filter
                                                        .drop_categories
                                                        .push(id_clone.clone());
                                                }
                                                this.schedule_persist_workshop(cx);
                                                cx.notify();
                                            }))
                                    },
                                )),
                        )
                        // Identity groups
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .w(px(76.))
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_SECONDARY))
                                        .child("Identity"),
                                )
                                .children(
                                    self.rule_catalog.identity_groups.iter().enumerate().map(
                                        |(ix, rule)| {
                                            let active =
                                                self.filter.identity_groups.contains(&rule.id);
                                            let cnt = id_counts.get(&rule.id).copied().unwrap_or(0);
                                            let id_clone = rule.id.clone();
                                            Button::new(("ws-id", ix))
                                                .xsmall()
                                                .with_variant(if active {
                                                    ButtonVariant::Danger
                                                } else {
                                                    ButtonVariant::Ghost
                                                })
                                                .label(format!("{} ({cnt})", rule.label))
                                                .tooltip(rule.hint.clone())
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Some(pos) = this
                                                        .filter
                                                        .identity_groups
                                                        .iter()
                                                        .position(|x| x == &id_clone)
                                                    {
                                                        this.filter.identity_groups.remove(pos);
                                                    } else {
                                                        this.filter
                                                            .identity_groups
                                                            .push(id_clone.clone());
                                                    }
                                                    this.schedule_persist_workshop(cx);
                                                    cx.notify();
                                                }))
                                        },
                                    ),
                                ),
                        )
                        // Abstract facets (collapsible sub-section)
                        .child(
                            div()
                                .rounded_md()
                                .border_1()
                                .border_color(rgba(theme::BORDER_SUBTLE))
                                .bg(rgb(theme::SOLID_BASE))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .id("ws-toggle-facets")
                                        .px_2()
                                        .py_1()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.show_facets = !this.show_facets;
                                            cx.notify();
                                        }))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_1p5()
                                                .child(
                                                    Icon::new(if self.show_facets {
                                                        IconName::ChevronDown
                                                    } else {
                                                        IconName::ChevronRight
                                                    })
                                                    .xsmall(),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(rgb(theme::TEXT_SECONDARY))
                                                        .child(format!(
                                                            "Vary instead of drop ({}/{})",
                                                            self.filter.abstract_facets.len(),
                                                            self.rule_catalog.facets.len()
                                                        )),
                                                ),
                                        ),
                                )
                                .when(self.show_facets, |el| {
                                    el.child(
                                        div()
                                            .p_1p5()
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap_1()
                                            .children(
                                                self.rule_catalog.facets.iter().enumerate().map(
                                                    |(ix, rule)| {
                                                        let active = self
                                                            .filter
                                                            .abstract_facets
                                                            .contains(&rule.id);
                                                        let cnt = facet_counts
                                                            .get(&rule.id)
                                                            .copied()
                                                            .unwrap_or(0);
                                                        let id_clone = rule.id.clone();
                                                        Button::new(("ws-facet", ix))
                                                            .xsmall()
                                                            .with_variant(if active {
                                                                ButtonVariant::Primary
                                                            } else {
                                                                ButtonVariant::Ghost
                                                            })
                                                            .label(format!(
                                                                "{} ({cnt})",
                                                                rule.label
                                                            ))
                                                            .tooltip(rule.hint.clone())
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if let Some(pos) = this
                                                                        .filter
                                                                        .abstract_facets
                                                                        .iter()
                                                                        .position(|x| {
                                                                            x == &id_clone
                                                                        })
                                                                    {
                                                                        this.filter
                                                                            .abstract_facets
                                                                            .remove(pos);
                                                                    } else {
                                                                        this.filter
                                                                            .abstract_facets
                                                                            .push(id_clone.clone());
                                                                    }
                                                                    this.schedule_persist_workshop(
                                                                        cx,
                                                                    );
                                                                    cx.notify();
                                                                },
                                                            ))
                                                    },
                                                ),
                                            ),
                                    )
                                }),
                        )
                        // Min posts
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .w(px(76.))
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_SECONDARY))
                                        .child("Min posts"),
                                )
                                .child(
                                    div()
                                        .w(px(90.))
                                        .child(Input::new(&self.min_posts_input).small()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_MUTED))
                                        .child("0 = off (drops dictionary tags with fewer posts)"),
                                ),
                        ),
                )
            })
    }

    fn render_exclusion_filters_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let counts_summary = format!(
            "{} / {} / {}",
            self.filter.partial_match.len(),
            self.filter.exact_match.len(),
            self.filter.exceptions.len()
        );
        let active_bucket = self.active_filter_bucket;
        let filter_snapshot = self.filter.clone();
        let facts_snapshot = self.tag_facts.clone();
        let workshop_entity = cx.entity().downgrade();

        div()
            .rounded_lg()
            .border_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .bg(rgb(theme::SOLID_PANEL))
            .overflow_hidden()
            .child(
                div()
                    .id("ws-toggle-exclusions")
                    .px_2p5()
                    .py_1p5()
                    .flex()
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .bg(rgb(theme::SOLID_CARD))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_exclusions = !this.show_exclusions;
                        if this.show_exclusions && this.input_tags.is_empty() {
                            this.rescan_input_tags(cx);
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Icon::new(if self.show_exclusions {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .xsmall(),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_bold()
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child("EXCLUSION FILTERS"),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child(counts_summary),
                    ),
            )
            .when(self.show_exclusions, |el| {
                el.child(
                    div()
                        .p_2p5()
                        .flex()
                        .flex_col()
                        .gap_2()
                        // Target bucket tabs & file buttons
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_1p5()
                                .child(div().flex().items_center().gap_1().children(
                                    FilterBucket::ALL.into_iter().map(|b| {
                                        let selected = active_bucket == b;
                                        let count = b.list(&self.filter).len();
                                        let variant = if selected {
                                            if b == FilterBucket::Exceptions {
                                                ButtonVariant::Primary
                                            } else {
                                                ButtonVariant::Danger
                                            }
                                        } else {
                                            ButtonVariant::Ghost
                                        };
                                        Button::new(("ws-bucket", b as usize))
                                            .xsmall()
                                            .with_variant(variant)
                                            .label(format!("{} ({count})", b.label()))
                                            .tooltip(b.hint())
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.active_filter_bucket = b;
                                                cx.notify();
                                            }))
                                    }),
                                ))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            Button::new("ws-rescan-tags")
                                                .xsmall()
                                                .ghost()
                                                .disabled(self.scanning_tags)
                                                .label(if self.scanning_tags {
                                                    "Scanning…"
                                                } else {
                                                    "Rescan Tags"
                                                })
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.rescan_input_tags(cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("ws-merge-filter")
                                                .xsmall()
                                                .ghost()
                                                .label("Merge Filter…")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.open_merge_filter_modal(cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("ws-save-filter-txt")
                                                .xsmall()
                                                .ghost()
                                                .label("Save .txt")
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.save_active_filter_file(window, cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("ws-load-default-txt")
                                                .xsmall()
                                                .ghost()
                                                .label("Load default .txt")
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.load_default_filter_file(window, cx);
                                                })),
                                        ),
                                ),
                        )
                        // Manual add row
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(div().flex_1().child(
                                    Input::new(&self.manual_tag_input).small().cleanable(true),
                                ))
                                .child(
                                    Button::new("ws-add-manual-tag")
                                        .xsmall()
                                        .primary()
                                        .label(format!("Add to {}", active_bucket.label()))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.add_manual_tags(window, cx);
                                        })),
                                ),
                        )
                        // TagPickerGrid toolbar + search
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(render_tag_picker_toolbar(&self.tag_picker_state, cx))
                                .child(
                                    div().flex_1().child(
                                        Input::new(&self.exclusion_search_input)
                                            .small()
                                            .cleanable(true),
                                    ),
                                ),
                        )
                        // TagPickerGrid
                        .child(
                            div()
                                .h(px(210.))
                                .rounded_md()
                                .border_1()
                                .border_color(rgba(theme::BORDER_SUBTLE))
                                .bg(rgb(theme::SOLID_CANVAS))
                                .child(
                                    TagPickerGrid::new(
                                        "ws-exclusion-picker",
                                        self.tag_picker_state.clone(),
                                        cx,
                                    )
                                    .resolve_visual(move |tag, _state| {
                                        resolve_workshop_tag_visual(
                                            tag,
                                            active_bucket,
                                            &filter_snapshot,
                                            facts_snapshot.get(tag),
                                        )
                                    })
                                    .on_toggle(
                                        move |tag, _window, cx| {
                                            let tag_owned = tag.to_string();
                                            let _ = workshop_entity.update(cx, |this, cx| {
                                                let norm = normalize_tag(&tag_owned);
                                                let list = this
                                                    .active_filter_bucket
                                                    .list_mut(&mut this.filter);
                                                if let Some(pos) = list.iter().position(|t| {
                                                    t == &tag_owned || normalize_tag(t) == norm
                                                }) {
                                                    list.remove(pos);
                                                } else {
                                                    list.push(tag_owned);
                                                }
                                                this.schedule_persist_workshop(cx);
                                                cx.notify();
                                            });
                                        },
                                    ),
                                ),
                        ),
                )
            })
    }

    fn render_center_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let text_lines = split_lines(&self.text_prompts_raw).len();
        let has_input = !self.target_paths.is_empty() || text_lines > 0;
        let has_base =
            self.comparison_path.is_some() || !self.comparison_text_raw.trim().is_empty();

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(theme::SOLID_SURFACE_ELEVATED))
            .child(
                div()
                    .id("ws-center-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p_2p5()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(self.render_cleaning_base_card(cx))
                    .child(self.render_workshop_settings(cx))
                    .child(self.render_tag_rules_section(cx))
                    .child(self.render_exclusion_filters_section(cx)),
            )
            // Bottom Action Bar
            .child(
                div()
                    .px_2p5()
                    .py_2()
                    .border_t_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .bg(rgb(theme::SOLID_PANEL))
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .when(self.generating, |el| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div().flex_1().child(
                                        Progress::new("ws-gen-progress")
                                            .value(self.gen_progress as f32),
                                    ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                                        .child(format!(
                                            "{} ({:.0}%)",
                                            self.gen_stage, self.gen_progress
                                        )),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("ws-run-generate")
                                    .debug_selector(|| "ws-run-generate".to_string())
                                    .small()
                                    .primary()
                                    .disabled(self.generating || !has_input)
                                    .label(if self.generating {
                                        "Processing…".to_string()
                                    } else if has_base {
                                        format!(
                                            "Compare ({} img + {} text)",
                                            self.target_paths.len(),
                                            text_lines
                                        )
                                    } else {
                                        format!(
                                            "Generate ({} img + {} text)",
                                            self.target_paths.len(),
                                            text_lines
                                        )
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.run_generate_or_compare(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("ws-open-refiner")
                                    .small()
                                    .ghost()
                                    .disabled(!has_input || self.scanning_tags)
                                    .label("Refine")
                                    .tooltip("Open Tag Refiner on scanned input tags")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_refiner_modal(window, cx);
                                    })),
                            ),
                    ),
            )
    }

    fn render_results_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.ordered_results.len();
        let order = self.filter.result_order.as_str();

        div()
            .w(px(340.))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(theme::SOLID_NESTED))
            .border_l_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .child(
                div()
                    .px_2p5()
                    .py_2()
                    .border_b_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .bg(rgb(theme::SOLID_PANEL))
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_bold()
                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                    .child(format!("{count} RESULTS")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .children(
                                        [
                                            ("source", "Source"),
                                            ("similarity", "Similar"),
                                            ("random", "Random"),
                                        ]
                                        .into_iter()
                                        .enumerate()
                                        .map(
                                            |(ix, (id, label))| {
                                                let active = order == id
                                                    || (id == "source"
                                                        && order != "similarity"
                                                        && order != "random");
                                                Button::new(("ws-order", ix))
                                                    .xsmall()
                                                    .with_variant(if active {
                                                        ButtonVariant::Primary
                                                    } else {
                                                        ButtonVariant::Ghost
                                                    })
                                                    .label(label)
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.filter.result_order = id.to_string();
                                                        this.recompute_ordered_results();
                                                        this.schedule_persist_workshop(cx);
                                                        cx.notify();
                                                    }))
                                            },
                                        ),
                                    )
                                    .when(order == "random", |el| {
                                        el.child(
                                            Button::new("ws-order-reroll")
                                                .xsmall()
                                                .ghost()
                                                .icon(IconName::RefreshCw)
                                                .tooltip(format!(
                                                    "Reroll random seed ({})",
                                                    self.filter.order_seed
                                                ))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.filter.order_seed =
                                                        this.filter.order_seed.wrapping_add(1);
                                                    this.recompute_ordered_results();
                                                    this.schedule_persist_workshop(cx);
                                                    cx.notify();
                                                })),
                                        )
                                    }),
                            ),
                    )
                    .when(count > 0, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_1()
                                .child(
                                    Button::new("ws-copy-results")
                                        .xsmall()
                                        .ghost()
                                        .label("Copy")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.copy_results(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("ws-expand-results")
                                        .xsmall()
                                        .ghost()
                                        .label("Expand")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.expand_results_preview(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("ws-export-results")
                                        .xsmall()
                                        .ghost()
                                        .label("Export .txt")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.export_results(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("ws-send-taxonomy")
                                        .debug_selector(|| "ws-send-taxonomy".to_string())
                                        .xsmall()
                                        .primary()
                                        .label("Send to Taxonomy")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.send_results_to_taxonomy(window, cx);
                                        })),
                                ),
                        )
                    }),
            )
            .child(div().flex_1().min_h_0().p_2().child(if count == 0 {
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("Generate wildcards to see results here")
                    .into_any_element()
            } else {
                uniform_list(
                    "ws-results-list",
                    count,
                    cx.processor(|this, range: Range<usize>, _window, _cx| {
                        range
                            .filter_map(|ix| {
                                let line = this.ordered_results.get(ix)?.clone();
                                Some(
                                    div()
                                        .id(("ws-res-row", ix))
                                        .w_full()
                                        .min_h(px(28.))
                                        .px_2()
                                        .py_1()
                                        .mb_1()
                                        .flex()
                                        .items_start()
                                        .gap_2()
                                        .rounded_md()
                                        .bg(rgb(theme::SOLID_CARD))
                                        .border_1()
                                        .border_color(rgba(theme::BORDER_SUBTLE))
                                        .child(
                                            div()
                                                .w(px(28.))
                                                .flex_shrink_0()
                                                .text_xs()
                                                .text_color(rgb(theme::TEXT_MUTED))
                                                .child(format!("{}", ix + 1)),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_xs()
                                                .text_color(rgb(theme::TEXT_PRIMARY))
                                                .child(line),
                                        ),
                                )
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.results_scroll_handle)
                .size_full()
                .into_any_element()
            }))
    }

    fn render_batch_mode(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let sep_mode = parse_separation_mode(&self.pipeline.separation_mode);
        let can_run = !self.batch_running
            && !self.pipeline.source_folder.trim().is_empty()
            && !self.pipeline.output_folder.trim().is_empty();

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .child(
                // Left Config Column
                div()
                    .w(px(420.))
                    .flex_shrink_0()
                    .h_full()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .border_r_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .bg(rgb(theme::SOLID_PANEL))
                    .child(
                        div()
                            .id("ws-batch-config-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scrollbar()
                            .p_3()
                            .flex()
                            .flex_col()
                            .gap_3()
                            // Folders
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_bold()
                                            .text_color(rgb(theme::TEXT_SECONDARY))
                                            .child("FOLDERS"),
                                    )
                                    .child(render_folder_picker_row(
                                        "batch-src",
                                        "Source",
                                        &self.pipeline.source_folder,
                                        cx.listener(|this, _, window, cx| {
                                            this.pick_batch_folder(true, window, cx);
                                        }),
                                    ))
                                    .child(render_folder_picker_row(
                                        "batch-out",
                                        "Output",
                                        &self.pipeline.output_folder,
                                        cx.listener(|this, _, window, cx| {
                                            this.pick_batch_folder(false, window, cx);
                                        }),
                                    ))
                                    .child(
                                        Switch::new("batch-recursive")
                                            .xsmall()
                                            .checked(self.pipeline.recursive)
                                            .label("Recursive subfolders")
                                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                                this.pipeline.recursive = *checked;
                                                this.schedule_persist_pipeline(cx);
                                                cx.notify();
                                            })),
                                    ),
                            )
                            // Classification & Registers
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_bold()
                                            .text_color(rgb(theme::TEXT_SECONDARY))
                                            .child("CLASSIFICATION"),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .w(px(72.))
                                                    .text_xs()
                                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                                    .child("Preset"),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .child(Select::new(&self.batch_preset_select).small()),
                                            )
                                            .child(
                                                Button::new("batch-refresh-presets")
                                                    .xsmall()
                                                    .ghost()
                                                    .icon(IconName::RefreshCw)
                                                    .tooltip("Refresh presets")
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.refresh_presets_list(window, cx);
                                                    })),
                                            ),
                                    )
                                    .child(if let Some(regs) = &self.preset_registers {
                                        div()
                                            .p_2()
                                            .rounded_md()
                                            .bg(rgb(theme::TINT_VIOLET))
                                            .border_1()
                                            .border_color(rgba(0xa855f744))
                                            .flex()
                                            .flex_col()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_bold()
                                                    .text_color(rgb(theme::ACCENT_PURPLE_TEXT))
                                                    .child(format!("Registers: {}", regs.join(" · "))),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(theme::TEXT_MUTED))
                                                    .child("Preset defines registers — SFW/NSFW split is overridden by register partitioning."),
                                            )
                                            .into_any_element()
                                    } else {
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .w(px(72.))
                                                    .text_xs()
                                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                                    .child("SFW Split"),
                                            )
                                            .child(
                                                div().flex().items_center().gap_1().children(
                                                    [
                                                        (SeparationMode::All, "All"),
                                                        (SeparationMode::Split, "Split"),
                                                        (SeparationMode::SfwOnly, "SFW Only"),
                                                        (SeparationMode::NsfwOnly, "NSFW Only"),
                                                    ]
                                                    .into_iter()
                                                    .enumerate()
                                                    .map(|(ix, (m, label))| {
                                                        Button::new(("batch-sep", ix))
                                                            .xsmall()
                                                            .with_variant(if sep_mode == m {
                                                                ButtonVariant::Primary
                                                            } else {
                                                                ButtonVariant::Ghost
                                                            })
                                                            .label(label)
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.pipeline.separation_mode =
                                                                        separation_mode_to_str(m)
                                                                            .to_string();
                                                                    this.schedule_persist_pipeline(
                                                                        cx,
                                                                    );
                                                                    cx.notify();
                                                                },
                                                            ))
                                                    }),
                                                ),
                                            )
                                            .into_any_element()
                                    })
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .w(px(72.))
                                                    .text_xs()
                                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                                    .child("Threshold"),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .child(Slider::new(&self.batch_threshold_slider)),
                                            )
                                            .child(
                                                div()
                                                    .w(px(40.))
                                                    .text_xs()
                                                    .font_bold()
                                                    .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                                                    .child(format!(
                                                        "{:.2}",
                                                        self.pipeline.workshop_threshold
                                                    )),
                                            ),
                                    ),
                            )
                            // Output Options
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_bold()
                                            .text_color(rgb(theme::TEXT_SECONDARY))
                                            .child("OUTPUT OPTIONS"),
                                    )
                                    .child(
                                        Switch::new("batch-dedupe")
                                            .xsmall()
                                            .checked(self.pipeline.remove_duplicates)
                                            .label("Remove duplicates")
                                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                                this.pipeline.remove_duplicates = *checked;
                                                this.schedule_persist_pipeline(cx);
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Switch::new("batch-date-prefix")
                                            .xsmall()
                                            .checked(self.pipeline.date_prefix)
                                            .label("Date prefix (YYMMDD_)")
                                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                                this.pipeline.date_prefix = *checked;
                                                this.schedule_persist_pipeline(cx);
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Switch::new("batch-save-raw")
                                            .xsmall()
                                            .checked(self.pipeline.save_raw)
                                            .label("Save raw.txt")
                                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                                this.pipeline.save_raw = *checked;
                                                this.schedule_persist_pipeline(cx);
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Switch::new("batch-auto-run")
                                            .xsmall()
                                            .checked(self.pipeline.auto_run_on_scan)
                                            .label("Auto-run on scan")
                                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                                this.pipeline.auto_run_on_scan = *checked;
                                                this.schedule_persist_pipeline(cx);
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .p_3()
                            .border_t_1()
                            .border_color(rgba(theme::BORDER_SUBTLE))
                            .bg(rgb(theme::SOLID_CARD))
                            .child(
                                Button::new("batch-run-btn")
                                    .small()
                                    .primary()
                                    .disabled(!can_run)
                                    .label(if self.batch_running {
                                        "Running Batch…"
                                    } else {
                                        "Run Batch"
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.run_batch(window, cx);
                                    })),
                            ),
                    ),
            )
            // Right Run Log Column
            .child(
                div()
                    .id("ws-batch-log-scroll")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scrollbar()
                    .p_3()
                    .bg(rgb(theme::SOLID_NESTED))
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .when(self.batch_running, |el| {
                        el.child(
                            div()
                                .p_3()
                                .rounded_lg()
                                .bg(rgb(theme::TINT_INFO))
                                .border_1()
                                .border_color(rgba(theme::BORDER_DEFAULT))
                                .flex()
                                .flex_col()
                                .gap_1p5()
                                .child(
                                    Progress::new("batch-progress")
                                        .value(self.batch_progress as f32),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                                        .child(format!(
                                            "{} ({:.0}%)",
                                            self.batch_stage, self.batch_progress
                                        )),
                                ),
                        )
                    })
                    .when_some(self.batch_result.as_ref(), |el, res| match res {
                        Ok(out) => el
                            .child(
                                div()
                                    .p_3()
                                    .rounded_lg()
                                    .bg(rgb(theme::TINT_SUCCESS))
                                    .border_1()
                                    .border_color(rgba(0x22c55e44))
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_bold()
                                            .text_color(rgb(theme::ACCENT_GREEN_TEXT))
                                            .child(format!(
                                                "{} -> {} prompts -> {} file(s) saved",
                                                out.total_lines,
                                                out.cleaned_lines,
                                                out.saved_files.len()
                                            )),
                                    )
                                    .when_some(out.lane_counts.as_ref(), |el, lanes| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(theme::TEXT_SECONDARY))
                                                .child(format!(
                                                    "SFW {} · NSFW {}",
                                                    lanes.sfw, lanes.nsfw
                                                )),
                                        )
                                    })
                                    .when_some(out.register_counts.as_ref(), |el, regs| {
                                        let summary = regs
                                            .iter()
                                            .map(|(k, v)| format!("{k} {v}"))
                                            .collect::<Vec<_>>()
                                            .join(" · ");
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(theme::TEXT_SECONDARY))
                                                .child(summary),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_bold()
                                            .text_color(rgb(theme::TEXT_SECONDARY))
                                            .child(format!("SAVED FILES ({})", out.saved_files.len())),
                                    )
                                    .children(out.saved_files.iter().map(|p| {
                                        div()
                                            .px_2()
                                            .py_1()
                                            .rounded_sm()
                                            .bg(rgb(theme::SOLID_CARD))
                                            .text_xs()
                                            .text_color(rgb(theme::TEXT_PRIMARY))
                                            .child(bidi_ltr_path(p))
                                    })),
                            ),
                        Err(err) => el.child(
                            div()
                                .p_3()
                                .rounded_lg()
                                .bg(rgb(theme::TINT_DANGER))
                                .border_1()
                                .border_color(rgba(0xef444444))
                                .text_xs()
                                .text_color(rgb(theme::ACCENT_RED_TEXT))
                                .child(err.clone()),
                        ),
                    })
                    .when(!self.batch_running && self.batch_result.is_none(), |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child("Configure source/output folders and click Run Batch to generate classified wildcard files."),
                        )
                    }),
            )
    }

    fn render_merge_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let target = self.merge_modal.target;
        let preview = merge_filter_preview(target.list(&self.filter), &self.merge_modal.raw_text);
        let added_count = preview.added.len();
        let present_count = preview.already_present.len();

        div()
            .id("merge-filter-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x000000b8))
            .p_6()
            .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .w(px(500.))
                    .max_w_full()
                    .flex()
                    .flex_col()
                    .rounded_xl()
                    .border_1()
                    .border_color(rgba(theme::BORDER_DEFAULT))
                    .bg(rgb(theme::SOLID_PANEL))
                    .shadow_lg()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_4()
                            .py_3()
                            .border_b_1()
                            .border_color(rgba(theme::BORDER_SUBTLE))
                            .bg(rgb(theme::SOLID_CARD))
                            .child(
                                div()
                                    .text_sm()
                                    .font_bold()
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child("Merge Filter Tags"),
                            )
                            .child(
                                Button::new("merge-modal-close")
                                    .xsmall()
                                    .ghost()
                                    .label("Close (Esc)")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.merge_modal.open = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .p_4()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(div().flex().items_center().gap_1().children(
                                        FilterBucket::ALL.into_iter().map(|b| {
                                            Button::new(("merge-target", b as usize))
                                                .xsmall()
                                                .with_variant(if target == b {
                                                    ButtonVariant::Primary
                                                } else {
                                                    ButtonVariant::Ghost
                                                })
                                                .label(b.label())
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.merge_modal.target = b;
                                                    cx.notify();
                                                }))
                                        }),
                                    ))
                                    .child(
                                        Button::new("merge-pick-txt")
                                            .xsmall()
                                            .ghost()
                                            .label("Pick .txt File…")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.pick_merge_filter_file(window, cx);
                                            })),
                                    ),
                            )
                            .when_some(self.merge_modal.loaded_file_name.as_ref(), |el, fname| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                                        .child(format!("Loaded: {fname}")),
                                )
                            })
                            .child(Textarea::new(&self.merge_modal.text_input).h(px(170.)))
                            .child(
                                div()
                                    .px_2p5()
                                    .py_1p5()
                                    .rounded_md()
                                    .bg(rgb(theme::SOLID_BASE))
                                    .border_1()
                                    .border_color(rgba(theme::BORDER_SUBTLE))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_xs()
                                    .child(
                                        div()
                                            .text_color(rgb(theme::ACCENT_GREEN_TEXT))
                                            .child(format!("Will add: {added_count}")),
                                    )
                                    .child(
                                        div()
                                            .text_color(rgb(theme::TEXT_MUTED))
                                            .child(format!("Already present: {present_count}")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_end()
                                    .gap_2()
                                    .child(
                                        Button::new("merge-cancel")
                                            .small()
                                            .ghost()
                                            .label("Cancel")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.merge_modal.open = false;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("merge-apply")
                                            .small()
                                            .primary()
                                            .disabled(added_count == 0)
                                            .label(format!("Merge {added_count} Tag(s)"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.apply_merge_modal(window, cx);
                                            })),
                                    ),
                            ),
                    ),
            )
    }

    fn render_expand_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.expand_modal.lines.len();
        let text_all = self.expand_modal.lines.join("\n");

        div()
            .id("expand-preview-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x000000b8))
            .p_6()
            .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .w(px(640.))
                    .h(px(520.))
                    .max_w_full()
                    .max_h_full()
                    .flex()
                    .flex_col()
                    .rounded_xl()
                    .border_1()
                    .border_color(rgba(theme::BORDER_DEFAULT))
                    .bg(rgb(theme::SOLID_PANEL))
                    .shadow_lg()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_4()
                            .py_3()
                            .border_b_1()
                            .border_color(rgba(theme::BORDER_SUBTLE))
                            .bg(rgb(theme::SOLID_CARD))
                            .child(
                                div()
                                    .text_sm()
                                    .font_bold()
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child(if self.expand_modal.truncated {
                                        format!("Expanded Preview (first {count} lines)")
                                    } else {
                                        format!("Expanded Preview ({count} lines)")
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        Button::new("expand-copy")
                                            .xsmall()
                                            .ghost()
                                            .label("Copy")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                let _ = write_clipboard_with_retry(&text_all, cx);
                                                this.emit_toast(
                                                    format!("Copied {count} expanded line(s)"),
                                                    ToastLevel::Success,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new("expand-close")
                                            .xsmall()
                                            .ghost()
                                            .label("Close (Esc)")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.expand_modal.open = false;
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("expand-preview-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scrollbar()
                            .p_3()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .children(self.expand_modal.lines.iter().enumerate().map(
                                |(i, line)| {
                                    div()
                                        .px_2()
                                        .py_1()
                                        .rounded_sm()
                                        .bg(rgb(theme::SOLID_CARD))
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_PRIMARY))
                                        .child(format!("{}. {line}", i + 1))
                                },
                            )),
                    ),
            )
    }
}

impl Focusable for WorkshopController {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for WorkshopController {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("workshop-root")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(theme::SOLID_BASE))
            .child(self.render_header(cx))
            .child(match self.mode {
                WorkshopMode::Workshop => div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .overflow_hidden()
                    .child(self.render_input_rail(cx))
                    .child(self.render_center_rail(cx))
                    .when(self.results_open, |el| {
                        el.child(self.render_results_rail(cx))
                    })
                    .into_any_element(),
                WorkshopMode::Batch => self.render_batch_mode(cx).into_any_element(),
            })
            .when(self.expand_modal.open, |el| {
                el.child(self.render_expand_modal(cx))
            })
            .when(self.merge_modal.open, |el| {
                el.child(self.render_merge_modal(cx))
            })
            .when_some(self.tag_refiner.as_ref(), |el, refiner| {
                el.child(refiner.clone())
            })
    }
}

fn render_folder_picker_row(
    id: &'static str,
    label: &'static str,
    value: &str,
    on_pick: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let display = if value.trim().is_empty() {
        "Not selected".to_string()
    } else {
        bidi_ltr_path(value)
    };
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(72.))
                .text_xs()
                .text_color(rgb(theme::TEXT_SECONDARY))
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(rgb(theme::SOLID_BASE))
                .border_1()
                .border_color(rgba(theme::BORDER_DEFAULT))
                .text_xs()
                .text_color(rgb(if value.trim().is_empty() {
                    theme::TEXT_MUTED
                } else {
                    theme::TEXT_PRIMARY
                }))
                .truncate()
                .child(display),
        )
        .child(
            Button::new(id)
                .xsmall()
                .ghost()
                .label("Browse…")
                .on_click(on_pick),
        )
}

fn resolve_workshop_tag_visual(
    tag: &str,
    target: FilterBucket,
    filter: &WorkshopFilter,
    facts: Option<&TagFacts>,
) -> TagVisual {
    let norm = normalize_tag(tag);
    let is_exc = filter
        .exceptions
        .iter()
        .any(|e| !e.is_empty() && (e == tag || normalize_tag(e) == norm));

    let mut rule_only = filter.clone();
    rule_only.exact_match.clear();
    rule_only.partial_match.clear();
    let by_rule = tag_exclusion_reason(tag, &rule_only, facts).and_then(|r| match r {
        TagExclusionReason::Category => Some("category rules"),
        TagExclusionReason::Identity => Some("attribute rule"),
        TagExclusionReason::Rarity => Some("rarity floor"),
        TagExclusionReason::Facet => Some("facet abstraction"),
        _ => None,
    });

    if target == FilterBucket::Exceptions {
        let dropped_exact = filter
            .exact_match
            .iter()
            .any(|e| !e.is_empty() && (e == tag || normalize_tag(e) == norm));
        let dropped_partial = filter.partial_match.iter().any(|p| {
            let p_norm = normalize_tag(p);
            !p_norm.is_empty() && norm.contains(p_norm.as_str())
        });
        let inert = !dropped_exact && !dropped_partial && by_rule.is_none();
        return TagVisual {
            tone: if is_exc {
                TagTone::Include
            } else {
                TagTone::None
            },
            note: None,
            hint: Some(SharedString::from(if is_exc {
                "Kept — overrides exclusion rules"
            } else if inert {
                "Nothing currently drops this tag"
            } else {
                "Add to Exceptions to rescue"
            })),
            dimmed: inert && !is_exc,
        };
    }

    let list = target.list(filter);
    let listed = list
        .iter()
        .any(|e| !e.is_empty() && (e == tag || normalize_tag(e) == norm));
    if listed {
        return TagVisual {
            tone: TagTone::Exclude,
            note: None,
            hint: Some(SharedString::from(if is_exc {
                "Rescued by Exceptions"
            } else {
                target.hint()
            })),
            dimmed: is_exc,
        };
    }

    let covered_by_partial = filter.partial_match.iter().any(|p| {
        let p_norm = normalize_tag(p);
        !p_norm.is_empty() && p_norm != norm && norm.contains(p_norm.as_str())
    });

    if covered_by_partial || by_rule.is_some() {
        return TagVisual {
            tone: TagTone::ExcludeSoft,
            note: by_rule.map(SharedString::from),
            hint: Some(SharedString::from("Already handled by another rule")),
            dimmed: true,
        };
    }

    TagVisual {
        tone: TagTone::None,
        note: None,
        hint: None,
        dimmed: false,
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use comfy_core::settings::{Register, Subset, WordGroup};
    use gpui_kit::{size, TestAppContext, VisualTestContext};
    use tempfile::tempdir;

    fn test_sink() -> ActionSink {
        std::rc::Rc::new(|_, _, _| {})
    }

    #[gpui_kit::test]
    fn preserve_order_locks_similarity_threshold_to_one(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = tempdir().unwrap();
        let core = Arc::new(CoreServices::init_in_dir(dir.path().to_path_buf(), false).unwrap());
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());

        struct Harness {
            ws: Entity<WorkshopController>,
        }
        impl Render for Harness {
            fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.ws.clone())
            }
        }

        let core_clone = Arc::clone(&core);
        let rt_clone = Arc::clone(&tokio_rt);
        let wh = cx.open_window(size(px(1100.), px(760.)), move |window, cx| {
            let ws =
                cx.new(|cx| WorkshopController::new(core_clone, rt_clone, test_sink(), window, cx));
            Harness { ws }
        });
        let mut vcx = VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();

        let ws = wh
            .root(&mut vcx)
            .unwrap()
            .read_with(&vcx, |h, _| h.ws.clone());
        ws.update(&mut vcx, |ctrl, cx| {
            ctrl.threshold = 0.65;
            assert!(!ctrl.filter.preserve_order);
            assert!((ctrl.effective_similarity_threshold() - 0.65).abs() < 1e-5);
            ctrl.set_preserve_order(true, None, cx);
            assert!(ctrl.filter.preserve_order);
            assert_eq!(ctrl.effective_similarity_threshold(), 1.0);
        });

        // Verify window-backed slider sync also locks to 1.00 when preserve_order = true
        vcx.update(|window, cx| {
            ws.update(cx, |ctrl, cx| {
                ctrl.set_preserve_order(false, Some(window), cx);
                assert!((ctrl.similarity_slider.read(cx).value().start() - 0.65).abs() < 1e-5);
                ctrl.set_preserve_order(true, Some(window), cx);
                assert!((ctrl.similarity_slider.read(cx).value().start() - 1.0).abs() < 1e-5);
            });
        });
    }

    #[gpui_kit::test]
    fn drop_routing_distinguishes_cleaning_base_vs_targets(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let app_dir = tempdir().unwrap();
        let img_dir = tempdir().unwrap();
        let base_img = img_dir.path().join("base_clean.png");
        let target_a = img_dir.path().join("target_a.png");
        let target_b = img_dir.path().join("target_b.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255]))
            .save(&base_img)
            .unwrap();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([40, 50, 60, 255]))
            .save(&target_a)
            .unwrap();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([70, 80, 90, 255]))
            .save(&target_b)
            .unwrap();

        let core =
            Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());

        struct Harness {
            ws: Entity<WorkshopController>,
        }
        impl Render for Harness {
            fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.ws.clone())
            }
        }

        let wh = cx.open_window(size(px(1100.), px(760.)), move |window, cx| {
            let ws = cx.new(|cx| WorkshopController::new(core, tokio_rt, test_sink(), window, cx));
            Harness { ws }
        });
        let mut vcx = VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();

        let ws = wh
            .root(&mut vcx)
            .unwrap()
            .read_with(&vcx, |h, _| h.ws.clone());

        // Drop onto CleaningBase: sets comparison_path, leaves target_paths empty
        vcx.update(|window, cx| {
            ws.update(cx, |ctrl, cx| {
                ctrl.accept_dropped_paths(vec![base_img.clone()], true, window, cx);
            });
        });
        vcx.run_until_parked();
        ws.read_with(&vcx, |ctrl, _| {
            assert_eq!(
                ctrl.comparison_path(),
                Some(normalize_path(&base_img.to_string_lossy()).as_str())
            );
            assert!(ctrl.target_paths().is_empty());
        });

        // Drop onto target list (with duplicate): merges deduplicated image paths without touching comparison_path
        vcx.update(|window, cx| {
            ws.update(cx, |ctrl, cx| {
                ctrl.accept_dropped_paths(
                    vec![target_a.clone(), target_b.clone(), target_a.clone()],
                    false,
                    window,
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        ws.read_with(&vcx, |ctrl, _| {
            assert_eq!(
                ctrl.comparison_path(),
                Some(normalize_path(&base_img.to_string_lossy()).as_str())
            );
            assert_eq!(ctrl.target_paths().len(), 2);
        });
    }

    #[gpui_kit::test]
    fn tag_refiner_assigns_cycles_and_persists_with_timestamp(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = tempdir().unwrap();
        let core = Arc::new(CoreServices::init_in_dir(dir.path().to_path_buf(), false).unwrap());
        let saved_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let saved_count_cb = Arc::clone(&saved_count);
        let on_saved: TagRefinerCallback = Arc::new(move |_, _| {
            saved_count_cb.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });

        struct Harness {
            refiner: Entity<TagRefinerController>,
        }
        impl Render for Harness {
            fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.refiner.clone())
            }
        }

        let core_clone = Arc::clone(&core);
        let wh = cx.open_window(size(px(800.), px(700.)), move |window, cx| {
            let refiner = cx.new(|cx| {
                TagRefinerController::new(
                    core_clone,
                    test_sink(),
                    None,
                    "1girl, blonde hair, blue dress".to_string(),
                    Some(on_saved),
                    window,
                    cx,
                )
            });
            Harness { refiner }
        });
        let mut vcx = VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();

        let refiner = wh
            .root(&mut vcx)
            .unwrap()
            .read_with(&vcx, |h, _| h.refiner.clone());
        let mut timestamps = Vec::new();

        // Cycle "blonde hair": Unassigned -> Exact -> Partial -> Exceptions -> Unassigned
        vcx.update(|window, cx| {
            refiner.update(cx, |r, cx| {
                assert_eq!(
                    r.bucket_for_tag("blonde hair").0,
                    TagRefinerBucket::Unassigned
                );
                r.cycle_tag_bucket("blonde hair", Some(window), cx);
                assert_eq!(r.bucket_for_tag("blonde hair").0, TagRefinerBucket::Exact);
                timestamps.push(core.settings.get().workshop.filter_saved_at);

                r.cycle_tag_bucket("blonde hair", Some(window), cx);
                assert_eq!(r.bucket_for_tag("blonde hair").0, TagRefinerBucket::Partial);
                timestamps.push(core.settings.get().workshop.filter_saved_at);

                // Edit partial stem
                r.editing_partial_tag =
                    Some(("blonde hair".to_string(), "blonde hair".to_string()));
                r.commit_partial_stem_edit("blonde_", Some(window), cx);
                assert!(core
                    .settings
                    .get()
                    .workshop
                    .filter
                    .partial_match
                    .contains(&"blonde_".to_string()));
                timestamps.push(core.settings.get().workshop.filter_saved_at);

                r.cycle_tag_bucket("blonde hair", Some(window), cx);
                assert_eq!(
                    r.bucket_for_tag("blonde hair").0,
                    TagRefinerBucket::Exceptions
                );
                timestamps.push(core.settings.get().workshop.filter_saved_at);
            });
        });

        assert_eq!(saved_count.load(std::sync::atomic::Ordering::SeqCst), 4);
        assert!(timestamps[0] > 0);
        for w in timestamps.windows(2) {
            assert!(
                w[1] > w[0],
                "filterSavedAt must strictly advance: {timestamps:?}"
            );
        }
    }

    #[test]
    fn merge_filter_modal_parses_newlines_and_commas_dedup() {
        let existing = vec!["masterpiece".to_string(), "best quality".to_string()];
        let raw = "best quality, solo\n1girl, MASTERPIECE\nsolo, smile\r\n";
        let preview = merge_filter_preview(&existing, raw);

        assert_eq!(
            preview.incoming,
            vec!["best quality", "solo", "1girl", "MASTERPIECE", "smile"]
        );
        assert_eq!(preview.already_present, vec!["best quality", "MASTERPIECE"]);
        assert_eq!(preview.added, vec!["solo", "1girl", "smile"]);

        let merged = unique_merge(&existing, &preview.added);
        assert_eq!(
            merged,
            vec!["masterpiece", "best quality", "solo", "1girl", "smile"]
        );
    }

    #[test]
    fn result_order_and_auto_run_batch_request_behave_deterministically() {
        let lines = vec![
            "1girl, blue dress, smile".to_string(),
            "1boy, suit".to_string(),
            "1girl, blue dress, outdoors".to_string(),
        ];
        assert_eq!(order_results(&lines, "source", 0), lines);
        let sim = order_results(&lines, "similarity", 0);
        assert_eq!(sim.len(), 3);
        let r1 = order_results(&lines, "random", 42);
        let r2 = order_results(&lines, "random", 42);
        assert_eq!(r1, r2);

        let mut settings = AppSettings::default();
        assert!(build_auto_run_batch_request(&settings, "D:/scanned").is_none());
        settings.pipeline.auto_run_on_scan = true;
        assert!(build_auto_run_batch_request(&settings, "D:/scanned").is_none());
        settings.pipeline.output_folder = r"D:\out".to_string();
        let req = build_auto_run_batch_request(&settings, r"D:\scanned").unwrap();
        assert_eq!(req.source_folder, "D:/scanned");
        assert_eq!(req.output_folder, "D:/out");
    }

    #[test]
    fn batch_separation_mode_and_register_precedence_roundtrip() {
        let dir = tempdir().unwrap();
        let mut classifier = ClassifierSettings::default();
        classifier.presets.insert(
            "with_regs".to_string(),
            comfy_core::settings::ClassifierPreset {
                subsets: vec![Subset {
                    id: 1,
                    name: "Subject".to_string(),
                    keywords: vec!["1girl".to_string()],
                    exclude_keywords: vec![],
                }],
                word_groups: vec![WordGroup::default()],
                registers: vec![
                    Register {
                        id: 1,
                        name: "explicit".to_string(),
                        keywords: vec!["nude".to_string()],
                        exclude_keywords: vec![],
                        is_fallback: Some(false),
                    },
                    Register {
                        id: 2,
                        name: "daily".to_string(),
                        keywords: vec![],
                        exclude_keywords: vec![],
                        is_fallback: Some(true),
                    },
                ],
            },
        );
        classifier.presets.insert(
            "no_regs".to_string(),
            comfy_core::settings::ClassifierPreset {
                subsets: vec![Subset {
                    id: 1,
                    name: "Subject".to_string(),
                    keywords: vec!["1girl".to_string()],
                    exclude_keywords: vec![],
                }],
                word_groups: vec![],
                registers: vec![],
            },
        );

        assert_eq!(
            resolve_preset_registers(dir.path(), &classifier, "with_regs"),
            Some(vec!["explicit".to_string(), "daily".to_string()])
        );
        assert_eq!(
            resolve_preset_registers(dir.path(), &classifier, "no_regs"),
            None
        );

        for mode in [
            SeparationMode::All,
            SeparationMode::Split,
            SeparationMode::SfwOnly,
            SeparationMode::NsfwOnly,
        ] {
            let s = separation_mode_to_str(mode);
            assert_eq!(parse_separation_mode(s), mode);

            let pipeline = PipelineSettings {
                source_folder: r"D:\images\raw".to_string(),
                output_folder: r"D:\images\out".to_string(),
                recursive: true,
                preset_name: "no_regs".to_string(),
                workshop_threshold: 0.72,
                auto_run_on_scan: true,
                remove_duplicates: true,
                separation_mode: s.to_string(),
                date_prefix: false,
                save_raw: true,
            };
            let req = build_workshop_batch_request(
                &pipeline,
                &WorkshopFilter::default(),
                &["nsfw".to_string()],
            );
            assert_eq!(req.source_folder, "D:/images/raw");
            assert_eq!(req.output_folder, "D:/images/out");
            assert_eq!(req.separation_mode, mode);
            assert!(req.recursive);
            assert!(req.save_raw);
            assert!(!req.date_prefix);
        }
    }

    #[gpui_kit::test]
    fn workshop_submodals_block_drops_via_has_open_modal(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let app_dir = tempdir().unwrap();
        let img_dir = tempdir().unwrap();
        let img_path = img_dir.path().join("drop_modal_guard.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255]))
            .save(&img_path)
            .unwrap();

        let core =
            Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());

        struct Harness {
            ws: Entity<WorkshopController>,
        }
        impl Render for Harness {
            fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.ws.clone())
            }
        }

        let wh = cx.open_window(size(px(1100.), px(760.)), move |window, cx| {
            let ws = cx.new(|cx| WorkshopController::new(core, tokio_rt, test_sink(), window, cx));
            Harness { ws }
        });
        let mut vcx = VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();

        let ws = wh
            .root(&mut vcx)
            .unwrap()
            .read_with(&vcx, |h, _| h.ws.clone());
        ws.read_with(&vcx, |ctrl, _| assert!(!ctrl.has_open_modal()));

        // 1. MergeFilterModal open -> has_open_modal() is true and drop is ignored
        vcx.update(|window, cx| {
            ws.update(cx, |ctrl, cx| {
                ctrl.open_merge_filter_modal(cx);
                assert!(ctrl.has_open_modal());
                ctrl.accept_dropped_paths(vec![img_path.clone()], false, window, cx);
            });
        });
        vcx.run_until_parked();
        ws.read_with(&vcx, |ctrl, _| {
            assert!(ctrl.target_paths().is_empty());
        });

        // 2. TagRefiner open -> has_open_modal() is true and drop is ignored
        vcx.update(|window, cx| {
            ws.update(cx, |ctrl, cx| {
                ctrl.merge_modal.open = false;
                ctrl.open_tag_refiner_for_prompt("1girl, smile".to_string(), window, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            ws.update(cx, |ctrl, cx| {
                assert!(ctrl.has_open_modal());
                ctrl.accept_dropped_paths(vec![img_path.clone()], false, window, cx);
            });
        });
        vcx.run_until_parked();
        ws.read_with(&vcx, |ctrl, _| {
            assert!(ctrl.target_paths().is_empty());
        });

        // 3. ExpandPreviewModal open -> has_open_modal() is true and drop is ignored
        vcx.update(|window, cx| {
            ws.update(cx, |ctrl, cx| {
                ctrl.tag_refiner = None;
                ctrl.expand_modal.open = true;
                assert!(ctrl.has_open_modal());
                ctrl.accept_dropped_paths(vec![img_path.clone()], false, window, cx);
                ctrl.expand_modal.open = false;
                assert!(!ctrl.has_open_modal());
            });
        });
        vcx.run_until_parked();
        ws.read_with(&vcx, |ctrl, _| {
            assert!(ctrl.target_paths().is_empty());
        });
    }

    #[gpui_kit::test]
    fn workshop_numeric_inputs_reject_invalid_and_revert_on_blur(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let app_dir = tempdir().unwrap();
        let core =
            Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());

        struct Harness {
            ws: Entity<WorkshopController>,
        }
        impl Render for Harness {
            fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.ws.clone())
            }
        }

        let wh = cx.open_window(size(px(1100.), px(760.)), move |window, cx| {
            let ws = cx.new(|cx| WorkshopController::new(core, tokio_rt, test_sink(), window, cx));
            Harness { ws }
        });
        let mut vcx = VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();

        let ws = wh
            .root(&mut vcx)
            .unwrap()
            .read_with(&vcx, |h, _| h.ws.clone());
        let (orig_words, orig_min, orig_depth, mw_in, mt_in, md_in) =
            ws.read_with(&vcx, |ctrl, _| {
                (
                    ctrl.filter.max_words,
                    ctrl.filter.min_tags,
                    ctrl.filter.max_depth,
                    ctrl.max_words_input.clone(),
                    ctrl.min_tags_input.clone(),
                    ctrl.max_depth_input.clone(),
                )
            });

        // 1. Invalid strings ("", "-3", "abc", "1.5") must not mutate filter and must revert on blur
        for bad in ["", "-3", "abc", "1.5"] {
            vcx.update(|window, cx| {
                mw_in.update(cx, |s, cx| {
                    s.set_value(bad, window, cx);
                    cx.emit(InputEvent::Change);
                });
                mt_in.update(cx, |s, cx| {
                    s.set_value(bad, window, cx);
                    cx.emit(InputEvent::Change);
                });
                md_in.update(cx, |s, cx| {
                    s.set_value(bad, window, cx);
                    cx.emit(InputEvent::Change);
                });
                mw_in.update(cx, |_, cx| cx.emit(InputEvent::Blur));
                mt_in.update(cx, |_, cx| cx.emit(InputEvent::Blur));
                md_in.update(cx, |_, cx| cx.emit(InputEvent::Blur));
            });
            vcx.run_until_parked();
            ws.read_with(&vcx, |ctrl, cx| {
                assert_eq!(ctrl.filter.max_words, orig_words);
                assert_eq!(ctrl.filter.min_tags, orig_min);
                assert_eq!(ctrl.filter.max_depth, orig_depth);
                assert_eq!(
                    ctrl.max_words_input.read(cx).value().as_ref(),
                    orig_words.to_string()
                );
                assert_eq!(
                    ctrl.min_tags_input.read(cx).value().as_ref(),
                    orig_min.to_string()
                );
                assert_eq!(
                    ctrl.max_depth_input.read(cx).value().as_ref(),
                    orig_depth.to_string()
                );
            });
        }

        // 2. Valid integers update and out-of-range integers clamp safely on blur
        vcx.update(|window, cx| {
            mw_in.update(cx, |s, cx| {
                s.set_value("6", window, cx);
                cx.emit(InputEvent::Change);
            });
            mt_in.update(cx, |s, cx| {
                s.set_value("3", window, cx);
                cx.emit(InputEvent::Change);
            });
            md_in.update(cx, |s, cx| {
                s.set_value("5", window, cx);
                cx.emit(InputEvent::Change);
            });
        });
        vcx.run_until_parked();
        ws.read_with(&vcx, |ctrl, _| {
            assert_eq!(ctrl.filter.max_words, 6);
            assert_eq!(ctrl.filter.min_tags, 3);
            assert_eq!(ctrl.filter.max_depth, 5);
        });

        vcx.update(|window, cx| {
            mw_in.update(cx, |s, cx| {
                s.set_value("99", window, cx);
                cx.emit(InputEvent::Change);
            });
            md_in.update(cx, |s, cx| {
                s.set_value("99", window, cx);
                cx.emit(InputEvent::Change);
            });
            mw_in.update(cx, |_, cx| cx.emit(InputEvent::Blur));
            md_in.update(cx, |_, cx| cx.emit(InputEvent::Blur));
        });
        vcx.run_until_parked();
        ws.read_with(&vcx, |ctrl, cx| {
            assert_eq!(ctrl.filter.max_words, 20);
            assert_eq!(ctrl.filter.max_depth, 10);
            assert_eq!(ctrl.max_words_input.read(cx).value().as_ref(), "20");
            assert_eq!(ctrl.max_depth_input.read(cx).value().as_ref(), "10");
        });
    }

    #[gpui_kit::test]
    fn prune_covered_entries_preserves_exceptions_and_partial_match(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let app_dir = tempdir().unwrap();
        let tags_dir = app_dir.path().join("tags");
        std::fs::create_dir_all(&tags_dir).unwrap();
        let csv = [
            "aris_(blue_archive),4,15000,\"\"",
            "hoshino_(blue_archive),4,12000,\"\"",
            "blonde_hair,0,500000,\"\"",
            "watermark,0,200000,\"\"",
            "custom_keep_exact,0,10000,\"\"",
        ]
        .join("\n");
        std::fs::write(tags_dir.join("danbooru.csv"), csv).unwrap();
        tagdict::clear_cache();

        let core =
            Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());

        struct Harness {
            ws: Entity<WorkshopController>,
        }
        impl Render for Harness {
            fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.ws.clone())
            }
        }

        let wh = cx.open_window(size(px(1100.), px(760.)), move |window, cx| {
            let ws = cx.new(|cx| WorkshopController::new(core, tokio_rt, test_sink(), window, cx));
            Harness { ws }
        });
        let mut vcx = VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();

        let ws = wh
            .root(&mut vcx)
            .unwrap()
            .read_with(&vcx, |h, _| h.ws.clone());
        vcx.update(|window, cx| {
            ws.update(cx, |ctrl, cx| {
                ctrl.filter.drop_categories = vec!["character".to_string()];
                ctrl.filter.identity_groups = vec!["hair".to_string()];
                ctrl.filter.exact_match = vec![
                    "aris (blue archive)".to_string(),
                    "hoshino (blue archive)".to_string(),
                    "custom_keep_exact".to_string(),
                ];
                ctrl.filter.exceptions = vec!["hoshino (blue archive)".to_string()];
                ctrl.filter.partial_match =
                    vec!["blonde hair".to_string(), "watermark".to_string()];
                ctrl.prune_covered_entries(window, cx);
            });
        });
        vcx.run_until_parked();

        ws.read_with(&vcx, |ctrl, _| {
            assert!(
                !ctrl
                    .filter
                    .exact_match
                    .contains(&"aris (blue archive)".to_string()),
                "rule-covered exact_match entry should be pruned"
            );
            assert!(
                ctrl.filter
                    .exact_match
                    .contains(&"hoshino (blue archive)".to_string()),
                "exception-protected entry must not be pruned"
            );
            assert!(
                ctrl.filter
                    .exact_match
                    .contains(&"custom_keep_exact".to_string()),
                "uncovered exact_match entry must be preserved"
            );
            assert!(ctrl
                .filter
                .partial_match
                .contains(&"blonde hair".to_string()));
            assert!(ctrl.filter.partial_match.contains(&"watermark".to_string()));
        });
        tagdict::clear_cache();
    }
}
