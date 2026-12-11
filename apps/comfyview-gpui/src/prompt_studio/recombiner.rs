//! Recombiner (`Prompt Studio -> Recombiner`): corpus-driven mechanical prompt
//! recombination, prompt decomposition inspection, conflict rule toggles with
//! empirical evidence badges, and ComfyUI node rule export.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use comfy_core::settings::{RecombinerSettings, WorkshopFilter};
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Icon, IconName, IndexPath, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, rgba, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Task, Window,
};
use prompt_engine::recombine::colour::{DecolourOptions, RecolourOptions};
use prompt_engine::recombine::conflicts::{Evidence, Kind, PinPolicy};
use prompt_engine::recombine::export::{
    ColourSource, Dialect, ExportOptions, ExportResult, Mode, OnUnexportable,
};
use prompt_engine::recombine::lexicon::Role;
use prompt_engine::recombine::ops::{
    recombine_conflict_rules, recombine_decompose, recombine_detect_injections,
    recombine_export_rules, recombine_lexicon_catalog, recombine_run,
    recombine_workflow_injections, ConflictRuleInfo, DecomposeResult, InjectionCandidate,
    InjectionNode, LexiconCatalog,
};
use prompt_engine::recombine::swap::{RecombineOptions, RecombineRunResult, StageTrace};
use prompt_engine::workshop::ops::save_to_file;

use crate::app_state::{bidi_ltr_path, ToastLevel};
use crate::startup::CoreServices;
use crate::theme;
use crate::views::{ActionSink, ShellViewAction};
use crate::win32_shell;

const SETTINGS_DEBOUNCE_MS: u64 = 300;
const LIST_RENDER_CAP: usize = 200;
const COMMON_POSTS: u32 = 100_000;
const MIN_RENDERED_EFFECT: f32 = 0.15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecombineMode {
    Recombine,
    Inspect,
    Rules,
    Export,
}

impl RecombineMode {
    const ALL: [RecombineMode; 4] = [
        RecombineMode::Recombine,
        RecombineMode::Inspect,
        RecombineMode::Rules,
        RecombineMode::Export,
    ];

    fn label(self) -> &'static str {
        match self {
            RecombineMode::Recombine => "Recombine",
            RecombineMode::Inspect => "Inspect",
            RecombineMode::Rules => "Rules",
            RecombineMode::Export => "Export",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PinPolicyOption {
    value: String,
    label: SharedString,
}

impl SelectItem for PinPolicyOption {
    type Value = String;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectionConfidence {
    Certain,
    Likely,
    Ambiguous,
}

impl InjectionConfidence {
    fn rank_order(self) -> u8 {
        match self {
            InjectionConfidence::Certain => 0,
            InjectionConfidence::Likely => 1,
            InjectionConfidence::Ambiguous => 2,
        }
    }

    fn label(self) -> &'static str {
        match self {
            InjectionConfidence::Certain => "Injected",
            InjectionConfidence::Likely => "Probably injected",
            InjectionConfidence::Ambiguous => "Could be your subject",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RankedInjection {
    pub tag: String,
    pub count: usize,
    pub share: f32,
    pub component: &'static str,
    pub posts: u32,
    pub confidence: InjectionConfidence,
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnclassifiedTagSummary {
    pub tag: String,
    pub count: usize,
    pub last_word: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SourceShareSummary {
    pub name: &'static str,
    pub count: usize,
    pub share: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LexiconSummary {
    pub prompts: usize,
    pub total_tags: usize,
    pub coverage: f32,
    pub exact_share: f32,
    pub distinct_unclassified: usize,
    pub sources: Vec<SourceShareSummary>,
    pub unclassified: Vec<UnclassifiedTagSummary>,
}

/// Split comma- or newline-separated tag entries, trimming and dropping empties.
pub fn split_comma_or_newline(input: &str) -> Vec<String> {
    input
        .split([',', '\n', '\r'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Split newline-separated prompt lines, trimming and dropping empties.
pub fn split_pasted_prompts(input: &str) -> Vec<String> {
    input
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// True when pasted prompts override a configured source folder (`RecombinerPanel.tsx:540-544`).
pub fn uses_pasted_override(pasted_prompts: &str, source_folder: &str) -> bool {
    !split_pasted_prompts(pasted_prompts).is_empty() && !source_folder.trim().is_empty()
}

/// Append `extra` tags onto `base` without case-insensitive duplicates.
pub fn with_extra_tags(mut base: Vec<String>, extra: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = base.iter().map(|t| t.trim().to_lowercase()).collect();
    for t in extra {
        let clean = t.trim();
        if !clean.is_empty() && seen.insert(clean.to_lowercase()) {
            base.push(clean.to_string());
        }
    }
    base
}

/// Append tags onto a comma-separated string list without duplicating existing items.
pub fn add_tags_comma(existing: &str, tags: &[String]) -> String {
    let mut current = split_comma_or_newline(existing);
    let mut seen: HashSet<String> = current.iter().map(|t| t.to_lowercase()).collect();
    for tag in tags {
        let clean = tag.trim();
        if !clean.is_empty() && seen.insert(clean.to_lowercase()) {
            current.push(clean.to_string());
        }
    }
    current.join(", ")
}

/// Map `RecombinerSettings` + optional `WorkshopFilter` into [`RecombineOptions`].
pub fn settings_to_recombine_options(
    cfg: &RecombinerSettings,
    workshop: &WorkshopFilter,
    resolved_seed: u64,
) -> RecombineOptions {
    let mut exclude_tags = [
        split_comma_or_newline(&cfg.exclude_tags),
        split_comma_or_newline(&cfg.dislike_tags),
    ]
    .concat();
    let mut exclude_contains = split_comma_or_newline(&cfg.dislike_words);
    let mut exclude_exceptions = split_comma_or_newline(&cfg.dislike_exceptions);

    if cfg.use_workshop_filter {
        exclude_tags = with_extra_tags(exclude_tags, &workshop.exact_match);
        exclude_contains = with_extra_tags(exclude_contains, &workshop.partial_match);
        exclude_exceptions = with_extra_tags(exclude_exceptions, &workshop.exceptions);
    }

    let pin_policy = if cfg.pin_policy == "pinWins" {
        PinPolicy::PinWins
    } else {
        PinPolicy::OccluderWins
    };

    RecombineOptions {
        count: cfg.count.clamp(1, 2000) as u32,
        seed: resolved_seed,
        vary: cfg.vary.clone(),
        pinned_character: split_comma_or_newline(&cfg.pinned_character),
        pin_policy,
        independent_donors: cfg.independent_donors,
        outfit_pieces: cfg.outfit_pieces,
        conflicts_enabled: cfg.conflicts_enabled,
        disabled_rules: cfg.disabled_rules.clone(),
        enabled_extra_rules: cfg.enabled_extra_rules.clone(),
        dedupe_corpus: true,
        replace_unclassified: cfg.replace_unclassified,
        keep_quality: cfg.keep_quality,
        exclude_tags,
        exclude_contains,
        exclude_exceptions,
        minor_tag_cap: cfg.minor_tag_cap as u32,
        decolour: DecolourOptions {
            enabled: cfg.decolour_enabled,
            strip_patterns: cfg.strip_patterns,
            strip_materials: cfg.strip_materials,
            ..Default::default()
        },
        recolour: RecolourOptions {
            enabled: cfg.recolour_enabled,
            donor_ratio: cfg.donor_ratio,
            min_tag_count: cfg.min_tag_count,
            ..Default::default()
        },
        bindings: None,
    }
}

/// Map `RecombinerSettings` into [`ExportOptions`], wiring `disabled_rules`,
/// `enabled_extra_rules`, and `min_tag_count`.
pub fn settings_to_export_options(cfg: &RecombinerSettings) -> ExportOptions {
    ExportOptions {
        dialect: if cfg.export_dialect == "legacy" {
            Dialect::Legacy
        } else {
            Dialect::Extended
        },
        mode: if cfg.export_mode == "explicit" {
            Mode::Explicit
        } else {
            Mode::Compact
        },
        colours: if cfg.export_colours == "all" {
            ColourSource::All
        } else {
            ColourSource::DictValidated
        },
        on_unexportable: if cfg.export_on_unexportable == "skip" {
            OnUnexportable::Skip
        } else {
            OnUnexportable::Degrade
        },
        min_tag_count: cfg.min_tag_count,
        include_disabled: false,
        include_comments: true,
        disabled_rules: cfg.disabled_rules.clone(),
        enabled_extra_rules: cfg.enabled_extra_rules.clone(),
    }
}

/// Rank injection candidates into `certain` / `likely` / `ambiguous`, deduplicating tags
/// already emitted by constant non-negative workflow `InjectionNode`s.
pub fn rank_injections(
    candidates: &[InjectionCandidate],
    constant_nodes: &[InjectionNode],
) -> Vec<RankedInjection> {
    let mut node_tags = HashSet::new();
    for node in constant_nodes {
        if node.constant && !node.negative {
            for t in &node.tags {
                let low = t.trim().to_lowercase();
                if !low.is_empty() {
                    node_tags.insert(low);
                }
            }
        }
    }

    let mut ranked: Vec<RankedInjection> = candidates
        .iter()
        .filter(|c| !node_tags.contains(&c.tag.trim().to_lowercase()))
        .map(|c| {
            let (confidence, why) = if c.component == "quality" {
                (
                    InjectionConfidence::Certain,
                    "a quality or style word — injected by definition, never describes the picture"
                        .to_string(),
                )
            } else if c.posts == 0 {
                (
                    InjectionConfidence::Likely,
                    "on nearly every prompt and unknown to danbooru — the shape of a trigger word"
                        .to_string(),
                )
            } else if c.posts < COMMON_POSTS {
                (
                    InjectionConfidence::Likely,
                    format!(
                        "on nearly every prompt but only {} posts — too specific to be a coincidence",
                        format_thousands(c.posts as usize)
                    ),
                )
            } else {
                (
                    InjectionConfidence::Ambiguous,
                    "a common danbooru tag — this may simply be what your library is about"
                        .to_string(),
                )
            };
            RankedInjection {
                tag: c.tag.clone(),
                count: c.count,
                share: c.share,
                component: c.component,
                posts: c.posts,
                confidence,
                why,
            }
        })
        .collect();

    ranked.sort_by(|a, b| {
        a.confidence
            .rank_order()
            .cmp(&b.confidence.rank_order())
            .then_with(|| {
                b.share
                    .partial_cmp(&a.share)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.tag.cmp(&b.tag))
    });
    ranked
}

/// Fold decomposed prompt results into weighted tag coverage, source shares, and sorted unclassified tags.
pub fn summarise_decomposed(results: &[DecomposeResult]) -> LexiconSummary {
    let mut total_tags = 0usize;
    let mut unplaced = 0usize;
    let mut head = 0usize;
    let mut exact = 0usize;
    let mut prefix = 0usize;
    let mut facet = 0usize;
    let mut identity = 0usize;
    let mut morphology = 0usize;
    let mut dict = 0usize;
    let mut quality = 0usize;
    let mut none = 0usize;
    let mut counts: HashMap<String, UnclassifiedTagSummary> = HashMap::new();

    for res in results {
        total_tags += res.decomposition.total_tags;
        unplaced += res.decomposition.unclassified;
        head += res.sources.head;
        exact += res.sources.exact;
        prefix += res.sources.prefix;
        facet += res.sources.facet;
        identity += res.sources.identity;
        morphology += res.sources.morphology;
        dict += res.sources.dict;
        quality += res.sources.quality;
        none += res.sources.none;

        for block in &res.decomposition.blocks {
            if block.component != "unclassified" {
                continue;
            }
            for placed in &block.tags {
                counts
                    .entry(placed.normalized.clone())
                    .and_modify(|u| u.count += 1)
                    .or_insert_with(|| {
                        let last_word = placed
                            .normalized
                            .split(' ')
                            .next_back()
                            .unwrap_or("")
                            .to_string();
                        UnclassifiedTagSummary {
                            tag: placed.normalized.clone(),
                            count: 1,
                            last_word,
                        }
                    });
            }
        }
    }

    let denom = total_tags.max(1) as f32;
    let coverage = if total_tags == 0 {
        1.0
    } else {
        (total_tags.saturating_sub(unplaced)) as f32 / total_tags as f32
    };
    let exact_share = exact as f32 / denom;

    let raw_sources = [
        ("head", head),
        ("exact", exact),
        ("prefix", prefix),
        ("facet", facet),
        ("identity", identity),
        ("morphology", morphology),
        ("dict", dict),
        ("quality", quality),
        ("none", none),
    ];
    let sources = raw_sources
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|(name, count)| SourceShareSummary {
            name,
            count,
            share: count as f32 / denom,
        })
        .collect();

    let mut unclassified: Vec<UnclassifiedTagSummary> = counts.into_values().collect();
    unclassified.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.tag.cmp(&b.tag)));

    LexiconSummary {
        prompts: results.len(),
        total_tags,
        coverage,
        exact_share,
        distinct_unclassified: unclassified.len(),
        sources,
        unclassified,
    }
}

fn format_thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn format_pct(n: f32) -> String {
    format!("{:.1}%", n * 100.0)
}

fn fresh_random_seed() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x1234_5678);
    let mut z = nanos ^ 0x9E37_79B9_7F4A_7C15;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((z ^ (z >> 31)) % 2_147_483_646) + 1
}

fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Occlusion => "occlusion",
        Kind::State => "state",
        Kind::Exclusivity => "exclusivity",
        Kind::Cast => "cast",
        Kind::Framing => "framing",
    }
}

const KIND_ORDER: [Kind; 5] = [
    Kind::Occlusion,
    Kind::State,
    Kind::Exclusivity,
    Kind::Cast,
    Kind::Framing,
];

fn stage_label(stage: &str) -> &str {
    match stage {
        "swap" => "Swapped",
        "conflict" => "Resolved",
        "cap" => "Capped",
        "decolour" => "Decoloured",
        "recolour" => "Recoloured",
        other => other,
    }
}

fn component_border_and_fg(component: &str) -> (u32, u32) {
    match component {
        "cast" => (0x737373, 0xd4d4d4),
        "character" => (theme::ACCENT_PURPLE, theme::ACCENT_PURPLE_TEXT),
        "expression" => (0xec4899, 0xf472b6),
        "pose" => (0x0ea5e9, 0x38bdf8),
        "action" => (0x06b6d4, 0x22d3ee),
        "clothing" => (theme::ACCENT_EMERALD, theme::ACCENT_EMERALD_TEXT),
        "accessory" => (0x14b8a6, 0x2dd4bf),
        "exposure" => (0xf43f5e, 0xfb7185),
        "composition" => (0x6366f1, 0x818cf8),
        "concept" => (theme::ACCENT_BLUE, theme::ACCENT_BLUE_TEXT),
        "quality" => (0x525252, 0x737373),
        _ => (theme::ACCENT_AMBER, theme::ACCENT_AMBER_TEXT),
    }
}

pub struct RecombinerController {
    core: Arc<CoreServices>,
    sink: ActionSink,
    viewer_folder: Option<String>,

    cfg: RecombinerSettings,
    mode: RecombineMode,
    catalog: LexiconCatalog,
    rules: Vec<ConflictRuleInfo>,

    decomposed: Vec<DecomposeResult>,
    summary: Option<LexiconSummary>,
    run: Option<RecombineRunResult>,
    exported: Option<ExportResult>,
    expanded: Option<usize>,
    render_cap: usize,
    running: bool,
    step: String,
    last_seed: u64,
    error: Option<String>,
    injections: Option<Vec<RankedInjection>>,
    nodes: Option<Vec<InjectionNode>>,
    workshop_list_open: bool,

    // Persistent child entities (created ONCE in `new`)
    sample_slider: Entity<SliderState>,
    pasted_textarea: Entity<TextareaState>,
    pinned_textarea: Entity<TextareaState>,
    pin_policy_select: Entity<SelectState<SearchableVec<PinPolicyOption>>>,
    exclude_tags_textarea: Entity<TextareaState>,
    dislike_words_textarea: Entity<TextareaState>,
    dislike_tags_textarea: Entity<TextareaState>,
    dislike_exceptions_textarea: Entity<TextareaState>,
    donor_ratio_slider: Entity<SliderState>,
    min_tag_count_slider: Entity<SliderState>,
    minor_tag_cap_input: Entity<InputState>,
    count_slider: Entity<SliderState>,
    seed_input: Entity<InputState>,

    suppress_sync: bool,
    save_seq: u64,
    _save_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl RecombinerController {
    pub fn new(
        core: Arc<CoreServices>,
        sink: ActionSink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = core.settings.get();
        let cfg = settings.recombiner.clone();
        let catalog = recombine_lexicon_catalog(&core.app_data_dir);
        let rules = recombine_conflict_rules();

        let sample_slider = cx.new(|_| {
            SliderState::new()
                .min(10.0)
                .max(2000.0)
                .step(10.0)
                .default_value(SliderValue::Single(
                    (cfg.sample_size as f32).clamp(10.0, 2000.0),
                ))
        });
        let pasted_textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .placeholder("1girl, solo, blonde hair, white shirt, ...")
                .default_value(cfg.pasted_prompts.clone())
        });
        let pinned_textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .placeholder("1girl, black hair, red eyes, absurdly long hair, ahoge")
                .default_value(cfg.pinned_character.clone())
        });
        let policy_opts = vec![
            PinPolicyOption {
                value: "occluderWins".to_string(),
                label: SharedString::from("Hidden goes, the rest stays"),
            },
            PinPolicyOption {
                value: "pinWins".to_string(),
                label: SharedString::from("Never drop the pin"),
            },
        ];
        let policy_ix = policy_opts
            .iter()
            .position(|o| o.value == cfg.pin_policy)
            .unwrap_or(0);
        let pin_policy_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(policy_opts),
                Some(IndexPath::default().row(policy_ix)),
                window,
                cx,
            )
        });
        let exclude_tags_textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(2)
                .placeholder("simple background, quasarcake")
                .default_value(cfg.exclude_tags.clone())
        });
        let dislike_words_textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .default_value(cfg.dislike_words.clone())
        });
        let dislike_tags_textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .default_value(cfg.dislike_tags.clone())
        });
        let dislike_exceptions_textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(2)
                .default_value(cfg.dislike_exceptions.clone())
        });
        let donor_ratio_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(1.0)
                .step(0.1)
                .default_value(SliderValue::Single(cfg.donor_ratio.clamp(0.0, 1.0)))
        });
        let min_tag_count_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(5000.0)
                .step(100.0)
                .default_value(SliderValue::Single(
                    (cfg.min_tag_count as f32).clamp(0.0, 5000.0),
                ))
        });
        let minor_tag_cap_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("0")
                .default_value(cfg.minor_tag_cap.to_string())
        });
        let count_slider = cx.new(|_| {
            SliderState::new()
                .min(1.0)
                .max(2000.0)
                .step(1.0)
                .default_value(SliderValue::Single((cfg.count as f32).clamp(1.0, 2000.0)))
        });
        let seed_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("0")
                .default_value(cfg.seed.to_string())
        });

        let mut subs = Vec::new();
        subs.push(cx.subscribe(
            &sample_slider,
            |this: &mut Self, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    let n = (val.start().round() as usize).clamp(10, 2000);
                    this.cfg.sample_size = n;
                    this.schedule_save(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &pasted_textarea,
            window,
            |this: &mut Self, ta, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Change) && !this.suppress_sync {
                    this.cfg.pasted_prompts = ta.read(cx).value().to_string();
                    this.schedule_save(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &pinned_textarea,
            window,
            |this: &mut Self, ta, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Change) && !this.suppress_sync {
                    this.cfg.pinned_character = ta.read(cx).value().to_string();
                    this.schedule_save(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &pin_policy_select,
            window,
            |this: &mut Self, _, ev: &SelectEvent<SearchableVec<PinPolicyOption>>, _w, cx| {
                let SelectEvent::Confirm(val) = ev;
                if let Some(policy) = val.clone() {
                    this.cfg.pin_policy = policy;
                    this.schedule_save(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &exclude_tags_textarea,
            window,
            |this: &mut Self, ta, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Change) && !this.suppress_sync {
                    this.cfg.exclude_tags = ta.read(cx).value().to_string();
                    this.schedule_save(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &dislike_words_textarea,
            window,
            |this: &mut Self, ta, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Change) && !this.suppress_sync {
                    this.cfg.dislike_words = ta.read(cx).value().to_string();
                    this.schedule_save(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &dislike_tags_textarea,
            window,
            |this: &mut Self, ta, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Change) && !this.suppress_sync {
                    this.cfg.dislike_tags = ta.read(cx).value().to_string();
                    this.schedule_save(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &dislike_exceptions_textarea,
            window,
            |this: &mut Self, ta, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::Change) && !this.suppress_sync {
                    this.cfg.dislike_exceptions = ta.read(cx).value().to_string();
                    this.schedule_save(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe(
            &donor_ratio_slider,
            |this: &mut Self, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    this.cfg.donor_ratio = (val.start() * 10.0).round() / 10.0;
                    this.schedule_save(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe(
            &min_tag_count_slider,
            |this: &mut Self, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    let n = ((val.start() / 100.0).round() as u32 * 100).clamp(0, 5000);
                    this.cfg.min_tag_count = n;
                    this.schedule_save(cx);
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &minor_tag_cap_input,
            window,
            |this: &mut Self, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change if !this.suppress_sync => {
                    let raw = input.read(cx).value();
                    let n = raw.trim().parse::<usize>().unwrap_or(0).min(40);
                    this.cfg.minor_tag_cap = n;
                    this.schedule_save(cx);
                    cx.notify();
                }
                InputEvent::Blur => {
                    let n = this.cfg.minor_tag_cap.min(40);
                    this.cfg.minor_tag_cap = n;
                    this.suppress_sync = true;
                    input.update(cx, |s, cx| s.set_value(n.to_string(), window, cx));
                    this.suppress_sync = false;
                }
                _ => {}
            },
        ));
        subs.push(
            cx.subscribe(&count_slider, |this: &mut Self, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    let n = (val.start().round() as usize).clamp(1, 2000);
                    this.cfg.count = n;
                    this.schedule_save(cx);
                    cx.notify();
                }
            }),
        );
        subs.push(cx.subscribe_in(
            &seed_input,
            window,
            |this: &mut Self, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change if !this.suppress_sync => {
                    let raw = input.read(cx).value();
                    let n = raw.trim().parse::<u64>().unwrap_or(0);
                    this.cfg.seed = n;
                    this.schedule_save(cx);
                    cx.notify();
                }
                InputEvent::Blur => {
                    let n = this.cfg.seed;
                    this.suppress_sync = true;
                    input.update(cx, |s, cx| s.set_value(n.to_string(), window, cx));
                    this.suppress_sync = false;
                }
                _ => {}
            },
        ));

        Self {
            core,
            sink,
            viewer_folder: settings.session.folder_path,
            cfg,
            mode: RecombineMode::Recombine,
            catalog,
            rules,
            decomposed: Vec::new(),
            summary: None,
            run: None,
            exported: None,
            expanded: Some(0),
            render_cap: LIST_RENDER_CAP,
            running: false,
            step: String::new(),
            last_seed: 0,
            error: None,
            injections: None,
            nodes: None,
            workshop_list_open: false,
            sample_slider,
            pasted_textarea,
            pinned_textarea,
            pin_policy_select,
            exclude_tags_textarea,
            dislike_words_textarea,
            dislike_tags_textarea,
            dislike_exceptions_textarea,
            donor_ratio_slider,
            min_tag_count_slider,
            minor_tag_cap_input,
            count_slider,
            seed_input,
            suppress_sync: false,
            save_seq: 0,
            _save_task: None,
            _subs: subs,
        }
    }

    pub fn set_viewer_folder(&mut self, folder_path: Option<String>, cx: &mut Context<Self>) {
        self.viewer_folder = folder_path;
        cx.notify();
    }

    pub fn has_focused_custom_input(&self, _window: &Window, _cx: &App) -> (bool, bool) {
        (false, false)
    }

    pub fn handle_escape(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        false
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

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.save_seq = self.save_seq.wrapping_add(1);
        let seq = self.save_seq;
        let core = Arc::clone(&self.core);
        let cfg = self.cfg.clone();

        self._save_task = Some(cx.spawn(async move |weak, async_cx| {
            async_cx
                .background_executor()
                .timer(Duration::from_millis(SETTINGS_DEBOUNCE_MS))
                .await;
            let current = weak
                .read_with(async_cx, |this, _| this.save_seq == seq)
                .unwrap_or(false);
            if current {
                let _ = core
                    .settings
                    .patch(serde_json::json!({ "recombiner": cfg }));
            }
        }));
    }

    fn can_run_corpus(&self) -> bool {
        !split_pasted_prompts(&self.cfg.pasted_prompts).is_empty()
            || !self.cfg.source_folder.trim().is_empty()
    }

    pub fn dialog_initial_dir(&self) -> Option<std::path::PathBuf> {
        (!self.cfg.source_folder.trim().is_empty())
            .then(|| std::path::PathBuf::from(&self.cfg.source_folder))
            .or_else(|| {
                self.viewer_folder
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(std::path::PathBuf::from)
            })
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

    fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial_dir = self.dialog_initial_dir();
        let fut = win32_shell::open_folder_dialog_at(
            window,
            "Select Recombiner Corpus Folder",
            initial_dir.as_deref(),
        );
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let Some(path) = fut.await else {
                return;
            };
            let norm = comfy_core::normalize_folder_scope(&path.to_string_lossy());
            let _ = cx.update(|_, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.cfg.source_folder = norm;
                    this.schedule_save(cx);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn resolve_corpus_lines(
        core: &CoreServices,
        pasted: &[String],
        source_folder: &str,
        recursive: bool,
        sample_size: usize,
    ) -> Result<Vec<String>, String> {
        if !pasted.is_empty() {
            return Ok(pasted.to_vec());
        }
        let lines = core.db.read(|c| {
            c.get_all_prompts(source_folder, recursive)
                .map_err(|e| e.to_string())
        })?;
        let cleaned: Vec<String> = lines
            .into_iter()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .take(sample_size.clamp(10, 2000))
            .collect();
        if cleaned.is_empty() {
            return Err("No prompts found. Run a scan on the source folder first.".to_string());
        }
        Ok(cleaned)
    }

    fn do_recombine(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_run_corpus() {
            self.error = Some("Pick a source folder, or paste prompts.".to_string());
            cx.notify();
            return;
        }
        self.running = true;
        self.error = None;
        self.expanded = Some(0);
        self.decomposed.clear();
        self.summary = None;
        self.render_cap = LIST_RENDER_CAP;

        let pasted = split_pasted_prompts(&self.cfg.pasted_prompts);
        let resolved_seed = if self.cfg.seed == 0 {
            fresh_random_seed()
        } else {
            self.cfg.seed
        };
        self.last_seed = resolved_seed;
        self.step = format!("Recombining {} prompts...", self.cfg.count);
        cx.notify();

        let core = Arc::clone(&self.core);
        let cfg = self.cfg.clone();
        let workshop = core.settings.get().workshop.filter;
        let weak = cx.entity().downgrade();

        cx.spawn_in(window, async move |_, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let lines = Self::resolve_corpus_lines(
                        &core,
                        &pasted,
                        &cfg.source_folder,
                        cfg.recursive,
                        cfg.sample_size,
                    )?;
                    let opts = settings_to_recombine_options(&cfg, &workshop, resolved_seed);
                    Ok::<_, String>(recombine_run(&core.app_data_dir, lines, opts))
                })
                .await;

            let _ = cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.running = false;
                    this.step.clear();
                    match res {
                        Ok(result) => {
                            let n = result.prompts.len();
                            this.run = Some(result);
                            this.emit_toast(
                                format!("Recombined {n} prompt(s)"),
                                ToastLevel::Success,
                                window,
                                cx,
                            );
                        }
                        Err(err) => {
                            this.error = Some(err.clone());
                            this.emit_toast(err, ToastLevel::Error, window, cx);
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn do_inspect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_run_corpus() {
            self.error = Some("Pick a source folder, or paste prompts.".to_string());
            cx.notify();
            return;
        }
        self.running = true;
        self.error = None;
        self.expanded = Some(0);
        self.run = None;
        self.render_cap = LIST_RENDER_CAP;
        self.step = "Decomposing prompts...".to_string();
        cx.notify();

        let pasted = split_pasted_prompts(&self.cfg.pasted_prompts);
        let core = Arc::clone(&self.core);
        let cfg = self.cfg.clone();
        let weak = cx.entity().downgrade();

        cx.spawn_in(window, async move |_, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let lines = Self::resolve_corpus_lines(
                        &core,
                        &pasted,
                        &cfg.source_folder,
                        cfg.recursive,
                        cfg.sample_size,
                    )?;
                    let dec = recombine_decompose(&core.app_data_dir, lines);
                    let sum = summarise_decomposed(&dec);
                    Ok::<_, String>((dec, sum))
                })
                .await;

            let _ = cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.running = false;
                    this.step.clear();
                    match res {
                        Ok((dec, sum)) => {
                            let n = dec.len();
                            this.decomposed = dec;
                            this.summary = Some(sum);
                            this.emit_toast(
                                format!("Decomposed {n} prompt(s)"),
                                ToastLevel::Success,
                                window,
                                cx,
                            );
                        }
                        Err(err) => {
                            this.error = Some(err.clone());
                            this.emit_toast(err, ToastLevel::Error, window, cx);
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn do_detect_injections(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_run_corpus() {
            self.error = Some("Pick a source folder, or paste prompts.".to_string());
            cx.notify();
            return;
        }
        self.running = true;
        self.error = None;
        self.nodes = None;
        self.step = "Scanning workflow & frequency injections...".to_string();
        cx.notify();

        let pasted = split_pasted_prompts(&self.cfg.pasted_prompts);
        let core = Arc::clone(&self.core);
        let cfg = self.cfg.clone();
        let weak = cx.entity().downgrade();

        cx.spawn_in(window, async move |_, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let nodes: Vec<InjectionNode> = if !cfg.source_folder.trim().is_empty() {
                        recombine_workflow_injections(&cfg.source_folder, cfg.recursive, 12)
                            .into_iter()
                            .filter(|n| n.constant && !n.negative && !n.tags.is_empty())
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let lines = Self::resolve_corpus_lines(
                        &core,
                        &pasted,
                        &cfg.source_folder,
                        cfg.recursive,
                        cfg.sample_size,
                    )?;
                    let candidates = recombine_detect_injections(&core.app_data_dir, lines, 0.85);
                    let ranked = rank_injections(&candidates, &nodes);
                    Ok::<_, String>((nodes, ranked))
                })
                .await;

            let _ = cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.running = false;
                    this.step.clear();
                    match res {
                        Ok((nodes, ranked)) => {
                            this.nodes = Some(nodes);
                            this.injections = Some(ranked);
                        }
                        Err(err) => {
                            this.error = Some(err.clone());
                            this.emit_toast(err, ToastLevel::Error, window, cx);
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn do_build_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.running = true;
        self.error = None;
        self.step = "Writing the rules the node can express...".to_string();
        cx.notify();

        let core = Arc::clone(&self.core);
        let opts = settings_to_export_options(&self.cfg);
        let weak = cx.entity().downgrade();

        cx.spawn_in(window, async move |_, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { recombine_export_rules(&core.app_data_dir, opts) })
                .await;
            let _ = cx.update(|_, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.running = false;
                    this.step.clear();
                    this.exported = Some(res);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn save_text_via_dialog(
        &mut self,
        default_name: &str,
        content: String,
        toast_label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label = toast_label.to_string();
        let initial_dir = self.dialog_initial_dir();
        let fut = win32_shell::save_file_dialog_with_filter_at(
            window,
            "Save Text File",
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
                .spawn(async move { save_to_file(&path, &content) })
                .await;
            let _ = cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| match res {
                    Ok(()) => this.emit_toast(label, ToastLevel::Success, window, cx),
                    Err(err) => this.emit_toast(
                        format!("Save failed: {err}"),
                        ToastLevel::Error,
                        window,
                        cx,
                    ),
                });
            });
        })
        .detach();
    }

    fn pin_character_from_text(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let core = Arc::clone(&self.core);
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let char_tags = cx
                .background_executor()
                .spawn(async move {
                    let dec = recombine_decompose(&core.app_data_dir, vec![text]);
                    dec.into_iter()
                        .next()
                        .and_then(|d| {
                            d.decomposition
                                .blocks
                                .into_iter()
                                .find(|b| b.component == "character")
                        })
                        .map(|b| b.tags.into_iter().map(|t| t.tag).collect::<Vec<_>>())
                        .unwrap_or_default()
                })
                .await;
            let _ = cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if char_tags.is_empty() {
                        this.emit_toast(
                            "No character tags found in that prompt",
                            ToastLevel::Error,
                            window,
                            cx,
                        );
                        return;
                    }
                    let count = char_tags.len();
                    let joined = char_tags.join(", ");
                    this.cfg.pinned_character = joined.clone();
                    this.suppress_sync = true;
                    this.pinned_textarea
                        .update(cx, |s, cx| s.set_value(joined, window, cx));
                    this.suppress_sync = false;
                    this.schedule_save(cx);
                    this.emit_toast(
                        format!("Pinned {count} character tag(s)"),
                        ToastLevel::Success,
                        window,
                        cx,
                    );
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn append_exclude_tags(
        &mut self,
        tags: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = add_tags_comma(&self.cfg.exclude_tags, tags);
        self.cfg.exclude_tags = next.clone();
        self.suppress_sync = true;
        self.exclude_tags_textarea
            .update(cx, |s, cx| s.set_value(next, window, cx));
        self.suppress_sync = false;
        self.schedule_save(cx);
        cx.notify();
    }

    fn reset_dislikes_to_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let def = RecombinerSettings::default();
        self.cfg.dislike_words = def.dislike_words.clone();
        self.cfg.dislike_tags = def.dislike_tags.clone();
        self.cfg.dislike_exceptions = def.dislike_exceptions.clone();
        self.suppress_sync = true;
        self.dislike_words_textarea
            .update(cx, |s, cx| s.set_value(def.dislike_words, window, cx));
        self.dislike_tags_textarea
            .update(cx, |s, cx| s.set_value(def.dislike_tags, window, cx));
        self.dislike_exceptions_textarea
            .update(cx, |s, cx| s.set_value(def.dislike_exceptions, window, cx));
        self.suppress_sync = false;
        self.schedule_save(cx);
        cx.notify();
    }

    fn toggle_rule(
        &mut self,
        rule_id: &'static str,
        off_by_default: bool,
        turn_on: bool,
        cx: &mut Context<Self>,
    ) {
        if off_by_default {
            if turn_on {
                if !self.cfg.enabled_extra_rules.iter().any(|r| r == rule_id) {
                    self.cfg.enabled_extra_rules.push(rule_id.to_string());
                }
            } else {
                self.cfg.enabled_extra_rules.retain(|r| r != rule_id);
            }
        } else if turn_on {
            self.cfg.disabled_rules.retain(|r| r != rule_id);
        } else if !self.cfg.disabled_rules.iter().any(|r| r == rule_id) {
            self.cfg.disabled_rules.push(rule_id.to_string());
        }
        self.schedule_save(cx);
        cx.notify();
    }

    fn render_group_label(text: &'static str) -> gpui_kit::Div {
        div()
            .pt_2()
            .pb_0p5()
            .text_xs()
            .font_weight(FontWeight::BOLD)
            .text_color(rgb(theme::ACCENT_BLUE_TEXT))
            .child(text)
    }

    fn render_field_row(label: &'static str, control: impl IntoElement) -> gpui_kit::Div {
        div()
            .flex()
            .items_start()
            .gap_2()
            .child(
                div()
                    .w(px(110.))
                    .flex_shrink_0()
                    .pt_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::TEXT_SECONDARY))
                    .child(label),
            )
            .child(div().flex_1().min_w_0().child(control))
    }

    fn render_left_column(&mut self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let mut mode_bar = div()
            .flex()
            .items_center()
            .gap_1()
            .p_0p5()
            .rounded_md()
            .bg(rgb(theme::SOLID_BASE))
            .border_1()
            .border_color(rgba(theme::BORDER_SUBTLE));
        for m in RecombineMode::ALL {
            mode_bar = mode_bar.child(
                Button::new(("rec-mode", m as usize))
                    .xsmall()
                    .with_variant(if self.mode == m {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .label(m.label())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.mode = m;
                        cx.notify();
                    })),
            );
        }

        let mut body = div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(Self::render_field_row("View", mode_bar));

        if matches!(self.mode, RecombineMode::Recombine | RecombineMode::Inspect) {
            body = self.append_corpus_controls(body, cx);
        }

        match self.mode {
            RecombineMode::Recombine => {
                body = self.append_recombine_controls(body, cx);
            }
            RecombineMode::Inspect => {}
            RecombineMode::Rules => {
                body = self.append_rules_controls(body, cx);
            }
            RecombineMode::Export => {
                body = self.append_export_controls(body, cx);
            }
        }

        if !self.catalog.dict_installed
            && matches!(self.mode, RecombineMode::Recombine | RecombineMode::Inspect)
        {
            body = body.child(
                div()
                    .mt_2()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(theme::TINT_INFO))
                    .border_1()
                    .border_color(rgb(theme::ACCENT_BLUE))
                    .text_xs()
                    .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                    .child("No tag dictionary installed. The lexicon still runs — every rule but the last is plain string matching — but character names have nowhere to go and land in Unclassified. Install it from Workshop."),
            );
        }

        if matches!(self.mode, RecombineMode::Recombine | RecombineMode::Inspect) {
            let can_run = self.can_run_corpus();
            let is_recomb = self.mode == RecombineMode::Recombine;
            body = body.child(
                div().pt_2().child(
                    Button::new("rec-run-btn")
                        .small()
                        .primary()
                        .w_full()
                        .disabled(self.running || !can_run)
                        .label(if self.running {
                            if is_recomb {
                                "Recombining…"
                            } else {
                                "Decomposing…"
                            }
                        } else if is_recomb {
                            "Recombine"
                        } else {
                            "Decompose"
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if is_recomb {
                                this.do_recombine(window, cx);
                            } else {
                                this.do_inspect(window, cx);
                            }
                        })),
                ),
            );
        }

        div()
            .w(px(416.))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .min_h_0()
            .bg(rgb(theme::SOLID_NESTED))
            .border_r_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .child(
                div()
                    .id("rec-left-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p_2()
                    .child(body),
            )
    }

    fn append_corpus_controls(
        &mut self,
        mut body: gpui_kit::Div,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let folder_display = if self.cfg.source_folder.trim().is_empty() {
            "No folder selected".to_string()
        } else {
            bidi_ltr_path(&self.cfg.source_folder)
        };
        let mut folder_btns = div()
            .flex()
            .items_center()
            .gap_1p5()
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
                    .text_color(rgb(if self.cfg.source_folder.is_empty() {
                        theme::TEXT_MUTED
                    } else {
                        theme::TEXT_PRIMARY
                    }))
                    .truncate()
                    .child(folder_display),
            )
            .child(
                Button::new("rec-pick-folder")
                    .xsmall()
                    .secondary()
                    .icon(Icon::new(IconName::FolderOpen))
                    .label("Browse")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.pick_folder(window, cx);
                    })),
            );
        if let Some(vf) = self.viewer_folder.clone().filter(|f| !f.trim().is_empty()) {
            folder_btns = folder_btns.child(
                Button::new("rec-use-viewer-folder")
                    .xsmall()
                    .ghost()
                    .label("Viewer")
                    .tooltip("Use current library folder")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.cfg.source_folder = vf.clone();
                        this.schedule_save(cx);
                        cx.notify();
                    })),
            );
        }

        body = body
            .child(Self::render_group_label("Source"))
            .child(Self::render_field_row("Folder", folder_btns))
            .child(Self::render_field_row(
                "Recursive",
                Switch::new("rec-recursive")
                    .xsmall()
                    .checked(self.cfg.recursive)
                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                        this.cfg.recursive = *checked;
                        this.schedule_save(cx);
                        cx.notify();
                    })),
            ))
            .child(Self::render_field_row(
                "Sample",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(Slider::new(&self.sample_slider)))
                    .child(
                        div()
                            .w(px(44.))
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child(format!("{}", self.cfg.sample_size)),
                    ),
            ))
            .child(Self::render_field_row(
                "Or paste",
                Textarea::new(&self.pasted_textarea).h(px(64.)),
            ));

        if uses_pasted_override(&self.cfg.pasted_prompts, &self.cfg.source_folder) {
            let n = split_pasted_prompts(&self.cfg.pasted_prompts).len();
            let plural = if n == 1 { "" } else { "s" };
            body = body.child(
                div()
                    .pl(px(118.))
                    .text_xs()
                    .text_color(rgb(theme::ACCENT_AMBER_TEXT))
                    .child(format!(
                        "Using the {n} pasted prompt{plural} — the source folder is ignored while this box is non-empty."
                    )),
            );
        }
        body
    }

    fn append_recombine_controls(
        &mut self,
        mut body: gpui_kit::Div,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let mut comp_pills = div().flex().flex_wrap().gap_1();
        for c in self.catalog.components.iter().filter(|c| c.varies) {
            let id = c.id.to_string();
            let active = self.cfg.vary.iter().any(|v| v == c.id);
            comp_pills = comp_pills.child(
                Button::new(SharedString::from(format!("rec-vary-{}", c.id)))
                    .xsmall()
                    .with_variant(if active {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Secondary
                    })
                    .label(c.label)
                    .tooltip(c.hint)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.cfg.vary.iter().any(|v| v == &id) {
                            this.cfg.vary.retain(|v| v != &id);
                        } else {
                            this.cfg.vary.push(id.clone());
                        }
                        this.schedule_save(cx);
                        cx.notify();
                    })),
            );
        }

        body = body
            .child(Self::render_group_label("Change"))
            .child(Self::render_field_row("Components", comp_pills))
            .child(Self::render_field_row(
                "Mix donors",
                Switch::new("rec-mix-donors")
                    .xsmall()
                    .checked(self.cfg.independent_donors)
                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                        this.cfg.independent_donors = *checked;
                        this.schedule_save(cx);
                        cx.notify();
                    })),
            ));

        if self.cfg.vary.iter().any(|v| v == "clothing") {
            body = body.child(Self::render_field_row(
                "Outfit by slot",
                Switch::new("rec-outfit-pieces")
                    .xsmall()
                    .checked(self.cfg.outfit_pieces)
                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                        this.cfg.outfit_pieces = *checked;
                        this.schedule_save(cx);
                        cx.notify();
                    })),
            ));
        }

        body = body
            .child(Self::render_group_label("Pin a character"))
            .child(Self::render_field_row(
                "Tags",
                Textarea::new(&self.pinned_textarea).h(px(58.)),
            ));

        if !self.cfg.pinned_character.trim().is_empty() {
            body = body
                .child(Self::render_field_row(
                    "Clear names",
                    Switch::new("rec-clear-names")
                        .xsmall()
                        .checked(self.cfg.replace_unclassified)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.cfg.replace_unclassified = *checked;
                            this.schedule_save(cx);
                            cx.notify();
                        })),
                ))
                .child(Self::render_field_row(
                    "If it clashes",
                    Select::new(&self.pin_policy_select).xsmall(),
                ));
        }

        let mut detect_row = div().flex().items_center().gap_1p5().child(
            Button::new("rec-detect-inj")
                .xsmall()
                .secondary()
                .disabled(self.running || !self.can_run_corpus())
                .icon(Icon::new(IconName::Search))
                .label("Detect")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.do_detect_injections(window, cx);
                })),
        );
        if self.injections.is_some() || self.nodes.is_some() {
            detect_row = detect_row.child(
                Button::new("rec-hide-inj")
                    .xsmall()
                    .ghost()
                    .label("Hide")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.injections = None;
                        this.nodes = None;
                        cx.notify();
                    })),
            );
        }

        body = body
            .child(Self::render_group_label("Leave out"))
            .child(Self::render_field_row(
                "Boosters",
                Switch::new("rec-keep-quality")
                    .xsmall()
                    .checked(self.cfg.keep_quality)
                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                        this.cfg.keep_quality = *checked;
                        this.schedule_save(cx);
                        cx.notify();
                    })),
            ))
            .child(Self::render_field_row(
                "Never include",
                Textarea::new(&self.exclude_tags_textarea).h(px(48.)),
            ))
            .child(Self::render_field_row("", detect_row));

        if let Some(nodes) = self.nodes.as_deref().filter(|n| !n.is_empty()) {
            let mut node_list = div().pl(px(118.)).flex().flex_col().gap_1().child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("Fixed in the workflow"),
            );
            let node_views: Vec<(Vec<String>, String, String)> = nodes
                .iter()
                .map(|node| {
                    let title = if node.title.is_empty() {
                        node.class_type.clone()
                    } else {
                        node.title.clone()
                    };
                    (node.tags.clone(), title, node.text.clone())
                })
                .collect();
            for (ni, (tags, title, text)) in node_views.into_iter().enumerate() {
                let tag_count = tags.len();
                node_list = node_list.child(
                    div()
                        .flex()
                        .items_start()
                        .gap_1p5()
                        .child(
                            Button::new(("rec-node-add", ni))
                                .xsmall()
                                .danger()
                                .label(format!("Add {tag_count}"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.append_exclude_tags(&tags, window, cx);
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(theme::TEXT_SECONDARY))
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_MUTED))
                                        .child(text),
                                ),
                        ),
                );
            }
            body = body.child(node_list);
        }

        if let Some(found) = self.injections.clone().filter(|f| !f.is_empty()) {
            let mut inj_box = div().pl(px(118.)).pt_1().flex().flex_col().gap_1p5().child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("Also on nearly every prompt"),
            );
            for conf in [
                InjectionConfidence::Certain,
                InjectionConfidence::Likely,
                InjectionConfidence::Ambiguous,
            ] {
                let rows: Vec<_> = found
                    .iter()
                    .filter(|r| r.confidence == conf)
                    .cloned()
                    .collect();
                if rows.is_empty() {
                    continue;
                }
                let all_tags: Vec<String> = rows.iter().map(|r| r.tag.clone()).collect();
                let mut pills = div().flex().flex_wrap().gap_1();
                for (ri, row) in rows.iter().enumerate() {
                    let tag_one = row.tag.clone();
                    let variant = match conf {
                        InjectionConfidence::Certain => ButtonVariant::Danger,
                        InjectionConfidence::Likely => ButtonVariant::Warning,
                        InjectionConfidence::Ambiguous => ButtonVariant::Secondary,
                    };
                    pills = pills.child(
                        Button::new(SharedString::from(format!(
                            "rec-inj-{}-{}",
                            conf.rank_order(),
                            ri
                        )))
                        .xsmall()
                        .with_variant(variant)
                        .label(format!("{} ({:.0}%)", row.tag, row.share * 100.0))
                        .tooltip(format!(
                            "{:.1}% of prompts · {} · {}",
                            row.share * 100.0,
                            row.component,
                            row.why
                        ))
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.append_exclude_tags(
                                    std::slice::from_ref(&tag_one),
                                    window,
                                    cx,
                                );
                            },
                        )),
                    );
                }
                inj_box = inj_box.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(theme::TEXT_SECONDARY))
                                        .child(conf.label()),
                                )
                                .child(
                                    Button::new(("rec-inj-all", conf.rank_order() as usize))
                                        .xsmall()
                                        .ghost()
                                        .label(format!("Add all {}", rows.len()))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.append_exclude_tags(&all_tags, window, cx);
                                        })),
                                ),
                        )
                        .child(pills),
                );
            }
            body = body.child(inj_box);
        }

        let workshop_filter = self.core.settings.get().workshop.filter;
        let ws_tags = workshop_filter.exact_match;
        let ws_words = workshop_filter.partial_match;
        let ws_exc = workshop_filter.exceptions;
        let ws_total = ws_tags.len() + ws_words.len() + ws_exc.len();
        let ws_summary = if ws_total == 0 {
            "empty".to_string()
        } else {
            format!(
                "{} tag(s) · {} word(s) · {} exception(s)",
                ws_tags.len(),
                ws_words.len(),
                ws_exc.len()
            )
        };

        let mut ws_col = div().flex().flex_col().gap_1().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Switch::new("rec-ws-filter")
                        .xsmall()
                        .checked(self.cfg.use_workshop_filter)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.cfg.use_workshop_filter = *checked;
                            this.schedule_save(cx);
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_SECONDARY))
                        .child(ws_summary),
                )
                .when(ws_total > 0, |d| {
                    d.child(
                        Button::new("rec-ws-toggle-list")
                            .xsmall()
                            .ghost()
                            .label(if self.workshop_list_open {
                                "Hide list"
                            } else {
                                "Show list"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.workshop_list_open = !this.workshop_list_open;
                                cx.notify();
                            })),
                    )
                }),
        );
        if self.workshop_list_open && ws_total > 0 {
            ws_col = ws_col.child(
                div()
                    .p_1p5()
                    .rounded_md()
                    .bg(rgb(theme::SOLID_BASE))
                    .border_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .when(!ws_tags.is_empty(), |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_SECONDARY))
                                .child(format!("Tags: {}", ws_tags.join(", "))),
                        )
                    })
                    .when(!ws_words.is_empty(), |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_SECONDARY))
                                .child(format!("Words: {}", ws_words.join(", "))),
                        )
                    })
                    .when(!ws_exc.is_empty(), |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_SECONDARY))
                                .child(format!("Exceptions: {}", ws_exc.join(", "))),
                        )
                    }),
            );
        }

        body = body
            .child(Self::render_field_row(
                "Unwanted words",
                Textarea::new(&self.dislike_words_textarea).h(px(58.)),
            ))
            .child(Self::render_field_row(
                "Unwanted tags",
                Textarea::new(&self.dislike_tags_textarea).h(px(58.)),
            ))
            .child(Self::render_field_row(
                "Keep anyway",
                Textarea::new(&self.dislike_exceptions_textarea).h(px(44.)),
            ))
            .child(Self::render_field_row("Workshop filter", ws_col))
            .child(Self::render_field_row(
                "",
                Button::new("rec-reset-dislikes")
                    .xsmall()
                    .ghost()
                    .label("Reset to defaults")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.reset_dislikes_to_defaults(window, cx);
                    })),
            ));

        body = body
            .child(Self::render_group_label("Colour"))
            .child(Self::render_field_row(
                "Decolour",
                Switch::new("rec-decolour")
                    .xsmall()
                    .checked(self.cfg.decolour_enabled)
                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                        this.cfg.decolour_enabled = *checked;
                        this.schedule_save(cx);
                        cx.notify();
                    })),
            ));

        if self.cfg.decolour_enabled {
            body = body
                .child(Self::render_field_row(
                    "Patterns too",
                    Switch::new("rec-strip-patterns")
                        .xsmall()
                        .checked(self.cfg.strip_patterns)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.cfg.strip_patterns = *checked;
                            this.schedule_save(cx);
                            cx.notify();
                        })),
                ))
                .child(Self::render_field_row(
                    "Materials too",
                    Switch::new("rec-strip-materials")
                        .xsmall()
                        .checked(self.cfg.strip_materials)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.cfg.strip_materials = *checked;
                            this.schedule_save(cx);
                            cx.notify();
                        })),
                ))
                .child(Self::render_field_row(
                    "Recolour",
                    Switch::new("rec-recolour")
                        .xsmall()
                        .checked(self.cfg.recolour_enabled)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.cfg.recolour_enabled = *checked;
                            this.schedule_save(cx);
                            cx.notify();
                        })),
                ));

            if self.cfg.recolour_enabled {
                let palette_label = if self.cfg.donor_ratio >= 0.99 {
                    "copy".to_string()
                } else if self.cfg.donor_ratio <= 0.01 {
                    "wheel".to_string()
                } else {
                    format!("{:.0}%", self.cfg.donor_ratio * 100.0)
                };
                let rarity_label = if self.cfg.min_tag_count >= 1000 {
                    format!("{:.1}k", self.cfg.min_tag_count as f32 / 1000.0)
                } else {
                    format!("{}", self.cfg.min_tag_count)
                };
                body = body
                    .child(Self::render_field_row(
                        "Palette",
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().child(Slider::new(&self.donor_ratio_slider)))
                            .child(
                                div()
                                    .w(px(44.))
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child(palette_label),
                            ),
                    ))
                    .child(Self::render_field_row(
                        "Rarity floor",
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .child(Slider::new(&self.min_tag_count_slider)),
                            )
                            .child(
                                div()
                                    .w(px(44.))
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child(rarity_label),
                            ),
                    ));
            }
        }

        let mut seed_row = div()
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .w(px(110.))
                    .child(Input::new(&self.seed_input).xsmall()),
            )
            .child(
                Button::new("rec-seed-lock")
                    .xsmall()
                    .ghost()
                    .label("Lock")
                    .tooltip("Lock the last batch's seed")
                    .on_click(cx.listener(|this, _, window, cx| {
                        let s = if this.last_seed > 0 {
                            this.last_seed
                        } else {
                            fresh_random_seed()
                        };
                        this.cfg.seed = s;
                        this.suppress_sync = true;
                        this.seed_input
                            .update(cx, |inp, cx| inp.set_value(s.to_string(), window, cx));
                        this.suppress_sync = false;
                        this.schedule_save(cx);
                        cx.notify();
                    })),
            );
        if self.cfg.seed != 0 {
            seed_row = seed_row.child(
                Button::new("rec-seed-auto")
                    .xsmall()
                    .ghost()
                    .label("Auto")
                    .tooltip("Back to a fresh batch each run")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.cfg.seed = 0;
                        this.suppress_sync = true;
                        this.seed_input
                            .update(cx, |inp, cx| inp.set_value("0", window, cx));
                        this.suppress_sync = false;
                        this.schedule_save(cx);
                        cx.notify();
                    })),
            );
        }

        body.child(Self::render_group_label("Output"))
            .child(Self::render_field_row(
                "Rules",
                Switch::new("rec-conflicts-enabled")
                    .xsmall()
                    .checked(self.cfg.conflicts_enabled)
                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                        this.cfg.conflicts_enabled = *checked;
                        this.schedule_save(cx);
                        cx.notify();
                    })),
            ))
            .child(Self::render_field_row(
                "Detail cap",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(px(84.))
                            .child(Input::new(&self.minor_tag_cap_input).xsmall()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("0 = off (0..=40)"),
                    ),
            ))
            .child(Self::render_field_row(
                "Count",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(Slider::new(&self.count_slider)))
                    .child(
                        div()
                            .w(px(44.))
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child(format!("{}", self.cfg.count)),
                    ),
            ))
            .child(Self::render_field_row("Seed", seed_row))
    }

    fn append_rules_controls(
        &mut self,
        mut body: gpui_kit::Div,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        if self.rules.is_empty() {
            return body.child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("No rules available."),
            );
        }

        struct RuleCardView {
            id: &'static str,
            off_by_default: bool,
            on: bool,
            ev_label: String,
            ev_border: u32,
            ev_fg: u32,
            action: String,
            note: &'static str,
        }

        let mut sections: Vec<(&'static str, Vec<RuleCardView>)> = Vec::new();
        for kind in KIND_ORDER {
            let group: Vec<RuleCardView> = self
                .rules
                .iter()
                .filter(|r| r.kind == kind)
                .map(|rule| {
                    let on = if rule.off_by_default {
                        self.cfg.enabled_extra_rules.iter().any(|r| r == rule.id)
                    } else {
                        !self.cfg.disabled_rules.iter().any(|r| r == rule.id)
                    };
                    let (ev_label, ev_border, ev_fg) = match rule.evidence {
                        Evidence::Rendered {
                            conflict, resolved, ..
                        } => {
                            let label = format!(
                                "rendered {:.0}% → {:.0}%",
                                conflict * 100.0,
                                resolved * 100.0
                            );
                            if conflict - resolved >= MIN_RENDERED_EFFECT {
                                (label, 0x0ea5e9, 0x7dd3fc)
                            } else {
                                (label, theme::ACCENT_RED, theme::ACCENT_RED_TEXT)
                            }
                        }
                        Evidence::Measured { raw, keep } => (
                            format!("measured {raw:.2} / {keep:.2}"),
                            theme::ACCENT_EMERALD,
                            theme::ACCENT_EMERALD_TEXT,
                        ),
                        Evidence::Contradicted { raw, keep } => (
                            format!("rejected {raw:.2} / {keep:.2}"),
                            theme::ACCENT_RED,
                            theme::ACCENT_RED_TEXT,
                        ),
                        Evidence::Curated => (
                            "curated".to_string(),
                            theme::ACCENT_AMBER,
                            theme::ACCENT_AMBER_TEXT,
                        ),
                    };
                    RuleCardView {
                        id: rule.id,
                        off_by_default: rule.off_by_default,
                        on,
                        ev_label,
                        ev_border,
                        ev_fg,
                        action: rule.action.clone(),
                        note: rule.note,
                    }
                })
                .collect();
            if !group.is_empty() {
                sections.push((kind_label(kind), group));
            }
        }

        for (label, group) in sections {
            body = body.child(Self::render_group_label(label));
            for rule in group {
                let rule_id = rule.id;
                let off_by_default = rule.off_by_default;
                let on = rule.on;
                body = body.child(
                    div()
                        .p_1p5()
                        .rounded_md()
                        .bg(rgb(theme::SOLID_CARD))
                        .border_1()
                        .border_color(rgba(theme::BORDER_SUBTLE))
                        .flex()
                        .items_start()
                        .gap_2()
                        .child(
                            Switch::new(SharedString::from(format!("rec-rule-{}", rule.id)))
                                .xsmall()
                                .checked(on)
                                .on_change(cx.listener(move |this, next: &bool, _, cx| {
                                    this.toggle_rule(rule_id, off_by_default, *next, cx);
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(if on {
                                                    theme::TEXT_PRIMARY
                                                } else {
                                                    theme::TEXT_MUTED
                                                }))
                                                .child(rule.id),
                                        )
                                        .child(
                                            div()
                                                .px_1()
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(rgb(rule.ev_border))
                                                .text_xs()
                                                .text_color(rgb(rule.ev_fg))
                                                .child(rule.ev_label),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_SECONDARY))
                                        .child(rule.action),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::TEXT_MUTED))
                                        .child(rule.note),
                                ),
                        ),
                );
            }
        }
        body
    }

    fn render_segment_buttons(
        id_prefix: &'static str,
        current: &str,
        options: &[(&'static str, &'static str)],
        on_pick: impl Fn(&mut Self, &'static str, &mut Context<Self>) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let mut row = div().flex().items_center().gap_1();
        for (idx, &(val, label)) in options.iter().enumerate() {
            let active = current == val;
            let cb = on_pick.clone();
            row = row.child(
                Button::new((id_prefix, idx))
                    .xsmall()
                    .with_variant(if active {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Secondary
                    })
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cb(this, val, cx);
                    })),
            );
        }
        row
    }

    fn append_export_controls(
        &mut self,
        mut body: gpui_kit::Div,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let dialect_seg = Self::render_segment_buttons(
            "rec-exp-dialect",
            &self.cfg.export_dialect,
            &[("extended", "Updated"), ("legacy", "Original")],
            |this, val, cx| {
                this.cfg.export_dialect = val.to_string();
                this.schedule_save(cx);
                cx.notify();
            },
            cx,
        );
        let mode_seg = Self::render_segment_buttons(
            "rec-exp-mode",
            &self.cfg.export_mode,
            &[("explicit", "One per line"), ("compact", "Use {color}")],
            |this, val, cx| {
                this.cfg.export_mode = val.to_string();
                this.schedule_save(cx);
                cx.notify();
            },
            cx,
        );
        let colours_seg = Self::render_segment_buttons(
            "rec-exp-colours",
            &self.cfg.export_colours,
            &[("dictValidated", "Real tags"), ("all", "All 52")],
            |this, val, cx| {
                this.cfg.export_colours = val.to_string();
                this.schedule_save(cx);
                cx.notify();
            },
            cx,
        );
        let exc_seg = Self::render_segment_buttons(
            "rec-exp-exc",
            &self.cfg.export_on_unexportable,
            &[("degrade", "Export anyway"), ("skip", "Leave out")],
            |this, val, cx| {
                this.cfg.export_on_unexportable = val.to_string();
                this.schedule_save(cx);
                cx.notify();
            },
            cx,
        );

        body = body
            .child(Self::render_group_label("For the ComfyUI node"))
            .child(Self::render_field_row("Node", dialect_seg))
            .child(Self::render_field_row("Colours", mode_seg))
            .child(Self::render_field_row("Which", colours_seg));

        if self.cfg.export_colours == "dictValidated" {
            let rarity_label = if self.cfg.min_tag_count >= 1000 {
                format!("{:.1}k", self.cfg.min_tag_count as f32 / 1000.0)
            } else {
                format!("{}", self.cfg.min_tag_count)
            };
            body = body.child(Self::render_field_row(
                "Rarity floor",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .child(Slider::new(&self.min_tag_count_slider)),
                    )
                    .child(
                        div()
                            .w(px(44.))
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child(rarity_label),
                    ),
            ));
        }

        body.child(Self::render_field_row("Exceptions", exc_seg))
            .child(
                div().pt_2().child(
                    Button::new("rec-build-export")
                        .small()
                        .primary()
                        .w_full()
                        .disabled(self.running)
                        .label(if self.running {
                            "Writing…"
                        } else {
                            "Build rules file"
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.do_build_export(window, cx);
                        })),
                ),
            )
    }

    fn render_right_column(&mut self, cx: &mut Context<Self>) -> gpui_kit::Div {
        if self.mode == RecombineMode::Export {
            if let Some(exp) = self.exported.as_ref() {
                let snapshot = ExportResult {
                    text: exp.text.clone(),
                    rules_written: exp.rules_written,
                    lines: exp.lines,
                    skipped: exp
                        .skipped
                        .iter()
                        .map(|s| prompt_engine::recombine::export::Skipped {
                            id: s.id,
                            reason: s.reason.clone(),
                        })
                        .collect(),
                    colours_patch: exp.colours_patch.clone(),
                };
                return self.render_export_view(snapshot, cx);
            }
        }

        let header_title = if let Some(run) = &self.run {
            format!("{} prompts", run.prompts.len())
        } else {
            format!("{} decomposed", self.decomposed.len())
        };

        let mut header = div()
            .h(px(32.))
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .bg(rgb(theme::SOLID_PANEL))
            .border_b_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(theme::TEXT_PRIMARY))
                    .child(header_title),
            );
        if self.run.is_some() && self.last_seed > 0 {
            header = header.child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(format!("seed {}", self.last_seed)),
            );
        }
        header = header.child(div().flex_1());
        if let Some(run) = &self.run {
            if !run.prompts.is_empty() {
                let joined = run
                    .prompts
                    .iter()
                    .map(|p| p.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                let joined_copy = joined.clone();
                header = header
                    .child(
                        Button::new("rec-copy-all")
                            .xsmall()
                            .secondary()
                            .icon(Icon::new(IconName::Copy))
                            .label("Copy")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                (this.sink)(
                                    ShellViewAction::CopyText(joined_copy.clone()),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("rec-export-all")
                            .xsmall()
                            .secondary()
                            .label("Export")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.save_text_via_dialog(
                                    "recombined_prompts.txt",
                                    joined.clone(),
                                    "Exported",
                                    window,
                                    cx,
                                );
                            })),
                    );
            }
        }

        let mut scroll = div()
            .id("rec-right-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .flex()
            .flex_col();

        if self.running {
            scroll = scroll.child(
                div()
                    .m_2()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(theme::TINT_INFO))
                    .border_1()
                    .border_color(rgb(theme::ACCENT_BLUE))
                    .text_xs()
                    .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                    .child(self.step.clone()),
            );
        }
        if let Some(err) = &self.error {
            scroll = scroll.child(
                div()
                    .m_2()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(theme::TINT_DANGER))
                    .border_1()
                    .border_color(rgb(theme::ACCENT_RED))
                    .text_xs()
                    .text_color(rgb(theme::ACCENT_RED_TEXT))
                    .child(err.clone()),
            );
        }

        if !self.running {
            if let Some(run) = self.run.as_ref() {
                scroll = scroll.child(Self::render_run_stats(&run.stats));
            }
            if let Some(sum) = self.summary.as_ref() {
                scroll = scroll.child(Self::render_coverage_panel(sum));
            }
        }

        if !self.running && self.run.is_none() && self.decomposed.is_empty() && self.error.is_none()
        {
            scroll = scroll.child(
                div()
                    .p_4()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("Every result starts as one of your own prompts. Choose which components may be replaced and the rest is kept exactly as that prompt had it. Whatever no longer fits afterwards is removed by rule, and each result shows what changed and why."),
            );
        }

        if let Some(run) = self.run.as_ref() {
            let total = run.prompts.len();
            let cap = self.render_cap.min(total);
            for (i, prompt) in run.prompts.iter().take(cap).enumerate() {
                let is_open = self.expanded == Some(i);
                let drops: usize = prompt
                    .stages
                    .iter()
                    .map(|s| s.edits.iter().filter(|e| e.op == "drop").count())
                    .sum();
                let text_for_pin = prompt.text.clone();
                let mut row_card = div()
                    .border_b_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id(("rec-prompt-row", i))
                            .px_2()
                            .py_1p5()
                            .flex()
                            .items_start()
                            .gap_2()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(theme::SOLID_CARD)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.expanded = if this.expanded == Some(i) {
                                    None
                                } else {
                                    Some(i)
                                };
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .w(px(36.))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child(format!("{:.2}", prompt.score)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_PRIMARY))
                                    .child(prompt.text.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child(format!("{drops}▾ {}✕", prompt.contradictions)),
                            ),
                    );
                if is_open {
                    row_card = row_card
                        .child(Self::render_stage_trace(&prompt.stages))
                        .child(
                            div().px_2().pb_2().pl(px(44.)).child(
                                Button::new(("rec-pin-prompt", i))
                                    .xsmall()
                                    .ghost()
                                    .label("Pin this character")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.pin_character_from_text(
                                            text_for_pin.clone(),
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                        );
                }
                scroll = scroll.child(row_card);
            }
            if total > cap {
                scroll = scroll.child(
                    div().p_2().child(
                        Button::new("rec-run-more")
                            .xsmall()
                            .ghost()
                            .label(format!("Show {} more", (total - cap).min(LIST_RENDER_CAP)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.render_cap = this.render_cap.saturating_add(LIST_RENDER_CAP);
                                cx.notify();
                            })),
                    ),
                );
            }
        }

        if !self.decomposed.is_empty() {
            let total = self.decomposed.len();
            let cap = self.render_cap.min(total);
            for (i, result) in self.decomposed.iter().take(cap).enumerate() {
                let is_open = self.expanded == Some(i);
                let line_for_pin = result.line.clone();
                let mut row_card = div()
                    .border_b_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id(("rec-dec-row", i))
                            .px_2()
                            .py_1p5()
                            .flex()
                            .items_start()
                            .gap_2()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(theme::SOLID_CARD)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.expanded = if this.expanded == Some(i) {
                                    None
                                } else {
                                    Some(i)
                                };
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .w(px(40.))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child(format!(
                                        "{:.0}%",
                                        result.decomposition.coverage * 100.0
                                    )),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                    .child(result.line.clone()),
                            ),
                    );
                if is_open {
                    row_card = row_card.child(Self::render_component_blocks(result)).child(
                        div().px_2().pb_2().pl(px(96.)).child(
                            Button::new(("rec-pin-dec", i))
                                .xsmall()
                                .ghost()
                                .label("Pin this character")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.pin_character_from_text(line_for_pin.clone(), window, cx);
                                })),
                        ),
                    );
                }
                scroll = scroll.child(row_card);
            }
            if total > cap {
                scroll = scroll.child(
                    div().p_2().child(
                        Button::new("rec-dec-more")
                            .xsmall()
                            .ghost()
                            .label(format!("Show {} more", (total - cap).min(LIST_RENDER_CAP)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.render_cap = this.render_cap.saturating_add(LIST_RENDER_CAP);
                                cx.notify();
                            })),
                    ),
                );
            }
        }

        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(theme::SOLID_BASE))
            .child(header)
            .child(scroll)
    }

    fn render_stat_cell(label: &'static str, value: String) -> gpui_kit::Div {
        div()
            .p_1p5()
            .rounded_md()
            .bg(rgb(theme::SOLID_CARD))
            .border_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .flex()
            .flex_col()
            .gap_0p5()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(theme::TEXT_PRIMARY))
                    .truncate()
                    .child(value),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(label),
            )
    }

    fn render_run_stats(stats: &prompt_engine::recombine::swap::RecombineStats) -> gpui_kit::Div {
        let recolour_str = if stats.recoloured > 0.0 {
            if stats.left_bare > 0.0 {
                format!("{:.1} ({:.1} bare)", stats.recoloured, stats.left_bare)
            } else {
                format!("{:.1}", stats.recoloured)
            }
        } else {
            "—".to_string()
        };

        let cards = [
            (
                "Coherence",
                format!(
                    "{}{:.3}",
                    if stats.coherence >= 0.0 { "+" } else { "" },
                    stats.coherence
                ),
            ),
            ("Novelty", format_pct(stats.novelty)),
            ("New outfits", format_pct(stats.novel_outfits)),
            ("Conflicts", format!("{:.2}", stats.conflicts_resolved)),
            ("Contradictions", format!("{:.2}", stats.contradictions)),
            ("Corpus", format_thousands(stats.distinct_lines)),
            ("Coverage", format_pct(stats.coverage)),
            (
                "Pin is new",
                if stats.pin_unseen > 0.0 {
                    format!("{:.0}", stats.pin_unseen)
                } else {
                    "—".to_string()
                },
            ),
            (
                "Decoloured",
                if stats.decoloured > 0.0 {
                    format!("{:.1}", stats.decoloured)
                } else {
                    "—".to_string()
                },
            ),
            ("Recoloured", recolour_str),
            ("Avg tags", format!("{:.1}", stats.avg_tags)),
            (
                "Dictionary",
                if stats.dict_installed { "yes" } else { "no" }.to_string(),
            ),
        ];

        let mut grid = div()
            .p_2()
            .border_b_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .flex()
            .flex_col()
            .gap_1p5();

        for row in cards.chunks(4) {
            let mut r = div().flex().items_stretch().gap_1p5();
            for (lbl, val) in row {
                r = r.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Self::render_stat_cell(lbl, val.clone())),
                );
            }
            grid = grid.child(r);
        }
        grid
    }

    fn render_coverage_panel(summary: &LexiconSummary) -> gpui_kit::Div {
        let top_row = div()
            .flex()
            .items_stretch()
            .gap_1p5()
            .child(div().flex_1().child(Self::render_stat_cell(
                "Coverage",
                format_pct(summary.coverage),
            )))
            .child(div().flex_1().child(Self::render_stat_cell(
                "Prompts",
                format_thousands(summary.prompts),
            )))
            .child(div().flex_1().child(Self::render_stat_cell(
                "Tags",
                format_thousands(summary.total_tags),
            )))
            .child(div().flex_1().child(Self::render_stat_cell(
                "By exact",
                format_pct(summary.exact_share),
            )));

        let mut src_row = div().flex().flex_wrap().gap_2();
        for s in &summary.sources {
            src_row = src_row.child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_SECONDARY))
                    .child(format!("{} {}", s.name, format_pct(s.share))),
            );
        }

        let mut panel = div()
            .p_2()
            .border_b_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .flex()
            .flex_col()
            .gap_1p5()
            .child(top_row)
            .child(src_row);

        if !summary.unclassified.is_empty() {
            let mut pills = div().flex().flex_wrap().gap_1();
            for u in summary.unclassified.iter().take(60) {
                pills = pills.child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(theme::SOLID_PANEL))
                        .border_1()
                        .border_color(rgba(theme::BORDER_SUBTLE))
                        .text_xs()
                        .text_color(rgb(theme::TEXT_SECONDARY))
                        .child(format!("{} · {} ({})", u.tag, u.count, u.last_word)),
                );
            }
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("Unclassified, most frequent first"),
                    )
                    .child(pills),
            );
        }
        panel
    }

    fn render_stage_trace(stages: &[StageTrace]) -> gpui_kit::Div {
        let shown: Vec<_> = stages.iter().filter(|s| !s.edits.is_empty()).collect();
        if shown.is_empty() {
            return div()
                .px_2()
                .pb_2()
                .pl(px(44.))
                .text_xs()
                .text_color(rgb(theme::TEXT_MUTED))
                .child("Nothing to change — this prompt came through as it was.");
        }

        let mut container = div().px_2().pb_2().pl(px(44.)).flex().flex_col().gap_1p5();
        for stage in shown {
            let mut edits_col = div().flex().flex_col().gap_0p5();
            for edit in &stage.edits {
                let (glyph, glyph_color) = match edit.op {
                    "drop" => ("−", theme::ACCENT_RED_TEXT),
                    "add" => ("+", theme::ACCENT_EMERALD_TEXT),
                    "replace" => ("→", theme::ACCENT_BLUE_TEXT),
                    _ => ("·", theme::TEXT_MUTED),
                };
                let caption = if edit.rule_id == "swap" || edit.rule_id == "colour" {
                    edit.reason.clone()
                } else {
                    edit.rule_id.to_string()
                };
                let tag_text = if edit.op == "replace" {
                    if let Some(to) = &edit.to {
                        format!("{} → {to}", edit.tag)
                    } else {
                        edit.tag.clone()
                    }
                } else {
                    edit.tag.clone()
                };
                edits_col = edits_col.child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap_1p5()
                        .child(
                            div()
                                .w(px(12.))
                                .text_xs()
                                .text_color(rgb(glyph_color))
                                .child(glyph),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(if edit.op == "drop" {
                                    theme::TEXT_MUTED
                                } else {
                                    theme::TEXT_PRIMARY
                                }))
                                .child(tag_text),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_MUTED))
                                .truncate()
                                .child(caption),
                        ),
                );
            }
            container = container.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(stage_label(stage.stage).to_string()),
                    )
                    .child(edits_col),
            );
        }
        container
    }

    fn render_component_blocks(result: &DecomposeResult) -> gpui_kit::Div {
        let mut container = div().px_2().pb_2().flex().flex_col().gap_1();
        for block in &result.decomposition.blocks {
            let (border_hex, fg_hex) = component_border_and_fg(&block.component);
            let mut chips = div().flex_1().min_w_0().flex().flex_wrap().gap_1();
            for placed in &block.tags {
                let is_occluder = placed.assignment.role == Role::Occluder;
                let border = if is_occluder {
                    theme::ACCENT_AMBER
                } else {
                    border_hex
                };
                let role_str = format!("{:?}", placed.assignment.role).to_lowercase();
                chips = chips.child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(theme::SOLID_CARD))
                        .border_1()
                        .border_color(rgb(border))
                        .text_xs()
                        .text_color(rgb(fg_hex))
                        .child(if is_occluder {
                            format!("{} [{}]", placed.tag, role_str)
                        } else {
                            placed.tag.clone()
                        }),
                );
            }
            container = container.child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .w(px(84.))
                            .flex_shrink_0()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(block.label.clone()),
                    )
                    .child(chips),
            );
        }
        container
    }

    fn render_export_view(
        &mut self,
        result: ExportResult,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let text_copy = result.text.clone();
        let text_save = result.text.clone();

        let header = div()
            .h(px(32.))
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .bg(rgb(theme::SOLID_PANEL))
            .border_b_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(theme::TEXT_PRIMARY))
                    .child(format!(
                        "{} rules · {} lines",
                        result.rules_written, result.lines
                    )),
            )
            .child(div().flex_1())
            .child(
                Button::new("rec-exp-copy")
                    .xsmall()
                    .secondary()
                    .icon(Icon::new(IconName::Copy))
                    .label("Copy")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        (this.sink)(ShellViewAction::CopyText(text_copy.clone()), window, cx);
                    })),
            )
            .child(
                Button::new("rec-exp-save")
                    .xsmall()
                    .secondary()
                    .label("Save .txt")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.save_text_via_dialog(
                            "conflict_rules.txt",
                            text_save.clone(),
                            "Saved",
                            window,
                            cx,
                        );
                    })),
            );

        let mut body = div()
            .id("rec-export-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .p_2()
            .flex()
            .flex_col()
            .gap_2();

        if !result.skipped.is_empty() {
            let mut skipped_box = div()
                .p_2()
                .rounded_md()
                .bg(rgb(theme::SOLID_PANEL))
                .border_1()
                .border_color(rgba(theme::BORDER_SUBTLE))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(theme::ACCENT_AMBER_TEXT))
                        .child(format!(
                            "{} rules the node's DSL cannot express",
                            result.skipped.len()
                        )),
                );
            for s in &result.skipped {
                skipped_box = skipped_box.child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap_2()
                        .child(
                            div()
                                .w(px(140.))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(rgb(theme::ACCENT_AMBER_TEXT))
                                .truncate()
                                .child(s.id),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_SECONDARY))
                                .child(s.reason.clone()),
                        ),
                );
            }
            body = body.child(skipped_box);
        }

        if let Some(patch) = &result.colours_patch {
            body = body.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(theme::SOLID_PANEL))
                    .border_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child("Patch the node first (rule_based_prompt_modifier.py COLORS)"),
                    )
                    .child(
                        div()
                            .p_1p5()
                            .rounded_sm()
                            .bg(rgb(theme::SOLID_BASE))
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child(patch.clone()),
                    ),
            );
        }

        body = body.child(
            div()
                .p_2()
                .rounded_md()
                .bg(rgb(theme::SOLID_PANEL))
                .border_1()
                .border_color(rgba(theme::BORDER_SUBTLE))
                .text_xs()
                .text_color(rgb(theme::TEXT_PRIMARY))
                .child(result.text),
        );

        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(theme::SOLID_BASE))
            .child(header)
            .child(body)
    }
}

impl Render for RecombinerController {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .min_h_0()
            .bg(rgb(theme::SOLID_BASE))
            .child(self.render_left_column(cx))
            .child(self.render_right_column(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prompt_engine::recombine::decompose::{Block, Decomposition, PlacedTag, SourceCounts};
    use prompt_engine::recombine::lexicon::{Assignment, Component, Region, Source};

    #[test]
    fn settings_to_recombine_options_merges_workshop_exclusions_and_extra_rules() {
        let cfg = RecombinerSettings {
            exclude_tags: "simple background, watermark".to_string(),
            dislike_tags: "furry, Simple Background".to_string(),
            dislike_words: "inset, text".to_string(),
            dislike_exceptions: ":|".to_string(),
            use_workshop_filter: true,
            minor_tag_cap: 6,
            disabled_rules: vec!["occlusion.mouth".to_string()],
            enabled_extra_rules: vec!["framing.from-behind".to_string()],
            min_tag_count: 700,
            ..Default::default()
        };

        let workshop = WorkshopFilter {
            exact_match: vec!["chibi".to_string(), "watermark".to_string()],
            partial_match: vec!["censor".to_string(), "text".to_string()],
            exceptions: vec!["chibi inset".to_string()],
            ..Default::default()
        };

        let opts = settings_to_recombine_options(&cfg, &workshop, 42);
        assert_eq!(opts.seed, 42);
        assert_eq!(opts.minor_tag_cap, 6);
        assert!(opts.exclude_tags.contains(&"simple background".to_string()));
        assert!(opts.exclude_tags.contains(&"furry".to_string()));
        assert!(opts.exclude_tags.contains(&"chibi".to_string()));
        // Case-insensitive dedup from workshop merge:
        assert_eq!(
            opts.exclude_tags
                .iter()
                .filter(|t| t.eq_ignore_ascii_case("watermark"))
                .count(),
            1
        );
        assert!(opts.exclude_contains.contains(&"censor".to_string()));
        assert_eq!(
            opts.exclude_contains
                .iter()
                .filter(|t| t.eq_ignore_ascii_case("text"))
                .count(),
            1
        );
        assert!(opts.exclude_exceptions.contains(&"chibi inset".to_string()));
        assert_eq!(opts.enabled_extra_rules, vec!["framing.from-behind"]);
        assert_eq!(opts.disabled_rules, vec!["occlusion.mouth"]);
        assert_eq!(opts.recolour.min_tag_count, 700);

        let exp = settings_to_export_options(&cfg);
        assert_eq!(exp.enabled_extra_rules, vec!["framing.from-behind"]);
        assert_eq!(exp.disabled_rules, vec!["occlusion.mouth"]);
        assert_eq!(exp.min_tag_count, 700);
    }

    #[test]
    fn pasted_prompts_override_notice_condition() {
        assert!(!uses_pasted_override("", "C:/images"));
        assert!(!uses_pasted_override("   \n  ", "C:/images"));
        assert!(!uses_pasted_override("1girl, solo", ""));
        assert!(uses_pasted_override("1girl, solo\n", "C:/images"));
    }

    #[test]
    fn rank_injections_dedupes_constant_workflow_nodes() {
        let nodes = vec![InjectionNode {
            id: "1".to_string(),
            title: "Quality".to_string(),
            class_type: "CLIPTextEncode".to_string(),
            text: "masterpiece, best quality".to_string(),
            tags: vec!["Masterpiece".to_string(), "best quality".to_string()],
            images: 10,
            negative: false,
            constant: true,
        }];
        let candidates = vec![
            InjectionCandidate {
                tag: "masterpiece".to_string(),
                count: 100,
                share: 1.0,
                component: "quality",
                posts: 0,
            },
            InjectionCandidate {
                tag: "score 9".to_string(),
                count: 98,
                share: 0.98,
                component: "quality",
                posts: 0,
            },
            InjectionCandidate {
                tag: "quasarcake".to_string(),
                count: 95,
                share: 0.95,
                component: "unclassified",
                posts: 0,
            },
            InjectionCandidate {
                tag: "narrow waist".to_string(),
                count: 90,
                share: 0.90,
                component: "character",
                posts: 91_000,
            },
            InjectionCandidate {
                tag: "1girl".to_string(),
                count: 99,
                share: 0.99,
                component: "cast",
                posts: 6_000_000,
            },
        ];

        let ranked = rank_injections(&candidates, &nodes);
        // `masterpiece` was already emitted by constant workflow node 1 -> deduped out.
        assert!(!ranked.iter().any(|r| r.tag == "masterpiece"));
        assert_eq!(
            ranked.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(),
            vec!["score 9", "quasarcake", "narrow waist", "1girl"]
        );
        assert_eq!(ranked[0].confidence, InjectionConfidence::Certain);
        assert_eq!(ranked[1].confidence, InjectionConfidence::Likely);
        assert_eq!(ranked[2].confidence, InjectionConfidence::Likely);
        assert_eq!(ranked[3].confidence, InjectionConfidence::Ambiguous);
    }

    fn mk_decompose(placed: Vec<(&str, Component, Source)>) -> DecomposeResult {
        let mut by_comp: HashMap<&'static str, Vec<PlacedTag>> = HashMap::new();
        let mut sources = SourceCounts::default();
        let mut unclassified = 0usize;
        let total = placed.len();
        for (tag, comp, src) in placed {
            let assignment = Assignment {
                component: comp,
                secondary: None,
                region: Region::None,
                role: Role::None,
                source: src,
            };
            sources.add(&assignment);
            if comp == Component::Unclassified {
                unclassified += 1;
            }
            by_comp.entry(comp.id()).or_default().push(PlacedTag {
                tag: tag.to_string(),
                normalized: tag.to_string(),
                assignment,
            });
        }
        let blocks = by_comp
            .into_iter()
            .map(|(cid, tags)| Block {
                component: cid.to_string(),
                label: cid.to_string(),
                tags,
            })
            .collect();
        DecomposeResult {
            line: String::new(),
            decomposition: Decomposition {
                blocks,
                coverage: if total == 0 {
                    1.0
                } else {
                    (total - unclassified) as f32 / total as f32
                },
                total_tags: total,
                unclassified,
            },
            sources,
        }
    }

    #[test]
    fn summarise_decomposed_aggregates_weighted_coverage_and_unclassified() {
        let empty = summarise_decomposed(&[]);
        assert_eq!(empty.coverage, 1.0);
        assert_eq!(empty.total_tags, 0);

        let r1 = mk_decompose(
            (0..10)
                .map(|i| match i {
                    0 => ("exact_tag", Component::Clothing, Source::Exact),
                    _ => ("shirt", Component::Clothing, Source::Head),
                })
                .collect(),
        );
        let r2 = mk_decompose(vec![
            ("cherry blossoms", Component::Unclassified, Source::None),
            ("zzz", Component::Unclassified, Source::None),
        ]);
        let r3 = mk_decompose(vec![
            ("cherry blossoms", Component::Unclassified, Source::None),
            ("aaa", Component::Unclassified, Source::None),
        ]);

        let sum = summarise_decomposed(&[r1, r2, r3]);
        assert_eq!(sum.prompts, 3);
        assert_eq!(sum.total_tags, 14);
        // 10 placed / 14 total tags (NOT unweighted average of 1.0, 0.0, 0.0)
        assert!((sum.coverage - (10.0 / 14.0)).abs() < 1e-5);
        assert!((sum.exact_share - (1.0 / 14.0)).abs() < 1e-5);
        assert_eq!(sum.unclassified[0].tag, "cherry blossoms");
        assert_eq!(sum.unclassified[0].count, 2);
        assert_eq!(sum.unclassified[0].last_word, "blossoms");
        // Tie-break alphabetically: aaa before zzz
        assert_eq!(sum.unclassified[1].tag, "aaa");
        assert_eq!(sum.unclassified[2].tag, "zzz");
    }
}
