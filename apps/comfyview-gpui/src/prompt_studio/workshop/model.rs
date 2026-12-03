use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use comfy_core::paths::normalize_folder_scope;
use comfy_core::settings::{AppSettings, ClassifierSettings, PipelineSettings, WorkshopFilter};
use gpui_kit::component::select::SelectItem;
use gpui_kit::{App, AsyncApp, SharedString};
use prompt_engine::pipeline::batch::{
    run_workshop_batch, SeparationMode, WorkshopBatchRequest, WorkshopBatchResult,
};
use prompt_engine::tagdict::{normalize_tag, TagCategory, TagFacts};
use prompt_engine::taxonomy::TaxonomyPreset;
use prompt_engine::traits::DefaultMetadataSource;

use crate::startup::CoreServices;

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

pub(super) fn shuffle_lines(lines: &[String], seed: u64) -> Vec<String> {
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

pub(super) fn sort_by_similarity(lines: &[String]) -> Vec<String> {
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

pub(super) fn format_post_count(count: u32) -> String {
    if count >= 1_000_000 {
        format!("{:.1}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}k", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}

pub(super) fn category_label(cat: TagCategory) -> &'static str {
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
