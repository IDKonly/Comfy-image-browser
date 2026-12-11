//! Prompt Studio — Wildcard Workshop, absorbed Batch pipeline, Tag Refiner modal,
//! and Merge Filter modal (`apps/comfyview-gpui`).

mod model;
mod tag_refiner;
#[cfg(test)]
mod tests;
mod view;

pub use model::*;
pub use tag_refiner::{TagRefinerCallback, TagRefinerController};

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use comfy_core::paths::{normalize_folder_scope, normalize_path};
use comfy_core::scanner;
use comfy_core::settings::{PipelineSettings, WorkshopFilter};
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::select::{SearchableVec, SelectEvent, SelectState};
use gpui_kit::component::slider::{SliderEvent, SliderState, SliderValue};
use gpui_kit::component::IndexPath;
use gpui_kit::{
    App, AppContext as _, AsyncApp, ClipboardItem, Context, Entity, ExternalPaths, FocusHandle,
    Focusable as _, SharedString, Subscription, Task, UniformListScrollHandle, Window,
};
use prompt_engine::pipeline::batch::{run_workshop_batch, SeparationMode, WorkshopBatchResult};
use prompt_engine::tagdict::{self, RuleCatalog, TagDictStatus, TagFacts};
use prompt_engine::traits::{DefaultMetadataSource, ProgressSink};
use prompt_engine::workshop::ops;
use prompt_engine::workshop::utils::split_prompt_tags;

use crate::app_state::{ImageItemDto, ToastLevel};
use crate::elements::tag_picker_grid::TagPickerState;
use crate::selectable_text::write_clipboard_with_retry;
use crate::startup::CoreServices;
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

pub type SendToTaxonomyCallback = Rc<dyn Fn(Vec<String>, &mut Window, &mut App) + 'static>;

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

    pub fn dialog_initial_dir(&self, preferred: Option<&str>) -> Option<PathBuf> {
        preferred
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                self.target_paths
                    .last()
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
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

    fn pick_add_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial_dir = self.dialog_initial_dir(None);
        let fut = win32_shell::open_files_dialog_with_filter_at(
            window,
            "Add Image Files",
            "Images",
            &["png", "jpg", "jpeg", "webp"],
            initial_dir.as_deref(),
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
        let initial_dir = self.dialog_initial_dir(None);
        let fut =
            win32_shell::open_folder_dialog_at(window, "Add Image Folder", initial_dir.as_deref());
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
        let initial_dir = self.dialog_initial_dir(None);
        let fut = win32_shell::open_file_dialog_with_filter_at(
            window,
            "Load Prompts (.txt)",
            "Text files",
            &["txt"],
            initial_dir.as_deref(),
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
        let initial_dir = self.dialog_initial_dir(self.comparison_path.as_deref());
        let fut = win32_shell::open_file_dialog_with_filter_at(
            window,
            "Choose Cleaning Base Image",
            "Images",
            &["png", "jpg", "jpeg", "webp"],
            initial_dir.as_deref(),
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
        let initial_dir = self.dialog_initial_dir(None);
        let fut = win32_shell::open_file_dialog_with_filter_at(
            window,
            "Install Danbooru Tag CSV",
            "CSV files",
            &["csv"],
            initial_dir.as_deref(),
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
        let initial_dir = self.dialog_initial_dir(None);
        let fut = win32_shell::open_file_dialog_with_filter_at(
            window,
            "Select Filter List (.txt)",
            "Text files",
            &["txt"],
            initial_dir.as_deref(),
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
        let initial_dir = self.dialog_initial_dir(Some(&self.pipeline.output_folder));
        let fut = win32_shell::save_file_dialog_with_filter_at(
            window,
            "Export Wildcards",
            "wildcards.txt",
            "Text files",
            &["txt"],
            initial_dir.as_deref(),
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
        let preferred = if is_source {
            self.pipeline.source_folder.as_str()
        } else {
            self.pipeline.output_folder.as_str()
        };
        let initial_dir = self.dialog_initial_dir(Some(preferred));
        let fut = win32_shell::open_folder_dialog_at(window, title, initial_dir.as_deref());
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
}
