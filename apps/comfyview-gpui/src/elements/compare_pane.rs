//! 2-up / 3-up / 4-up `ComparePane` GPUI `Element` + `CompareDiffPanel`:
//! delta-normalized `Sync` pan/zoom, `Follow` + pairing bars, `baseSlot`/`otherSlot`
//! 4-up diffing, and 4 exact diff tabs (`Prompt`, `Enhanced`, `Params`, `Workflow`) with `SelectableText`.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::Sizable as _;
use gpui_kit::{
    div, fill, point, px, quad, relative, rgb, rgba, size, App, AppContext as _, BorderStyle,
    Bounds, ContentMask, Context, Corners, CursorStyle, Edges, Element, ElementId, Entity,
    GlobalElementId, Hitbox, Hsla, InspectorElementId, InteractiveElement, Interactivity,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels,
    Point, RenderImage, ScrollEvent, StatefulInteractiveElement, StyleRefinement, Styled, Window,
};

use crate::elements::{
    clamp_zoom_scale, contain_rect, is_prompt_syntax_token_pure, paint_badge, scroll_delta_y_px,
    split_prompt_tags_pure, transformed_image_bounds, WHEEL_ZOOM_FACTOR,
};
use crate::selectable_text::{SelectableTextElement, SelectableTextState};
use crate::theme::selectable_text_style_dark;

pub const COMPARE_SLOT_LABELS: [&str; 4] = ["A", "B", "C", "D"];
pub const PAIR_THRESHOLDS: [f32; 3] = [0.4, 0.6, 0.9];
const MAX_TAG_WORDS: usize = 6;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompareImageMeta {
    pub prompt: Option<String>,
    pub enhanced_prompt: Option<String>,
    pub negative_prompt: Option<String>,
    pub steps: Option<u32>,
    pub sampler: Option<String>,
    pub cfg: Option<f32>,
    pub seed: Option<u64>,
    pub model: Option<String>,
    pub raw: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompareWorkflowNode {
    pub id: String,
    pub class_type: String,
    pub title: String,
    pub values: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompareWorkflowSummary {
    pub available: bool,
    pub source: String,
    pub nodes: Vec<CompareWorkflowNode>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ComparePromptPair {
    pub a: String,
    pub b: Option<String>,
    pub score: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComparePairingOrigin {
    Groups { left: String, right: String },
    Folder { path: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ComparePairingState {
    pub origin: ComparePairingOrigin,
    pub label: String,
    pub pairs: Vec<ComparePromptPair>,
    pub pair_index: usize,
    pub unmatched_b: usize,
    pub without_prompt: usize,
    pub skipped_unindexed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareFolderGroup {
    pub folder: String,
    pub label: String,
    pub count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaneTransform {
    pub scale: f32,
    pub x: f32,
    pub y: f32,
}

impl PaneTransform {
    pub const IDENTITY: Self = Self {
        scale: 1.0,
        x: 0.0,
        y: 0.0,
    };
}

impl Default for PaneTransform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

#[derive(Debug, Clone, Default)]
pub struct CompareSlotData {
    pub path: String,
    pub mtime: u64,
    pub caption: Option<String>,
    pub preview_image: Option<Arc<RenderImage>>,
    pub full_image: Option<Arc<RenderImage>>,
    pub natural_size: Option<(u32, u32)>,
    pub original_error: bool,
    pub meta: Option<CompareImageMeta>,
    pub workflow: Option<CompareWorkflowSummary>,
    pub loading_meta: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompareDiffTab {
    #[default]
    Prompt,
    Enhanced,
    Params,
    Workflow,
}

impl CompareDiffTab {
    pub const ALL: [CompareDiffTab; 4] = [
        CompareDiffTab::Prompt,
        CompareDiffTab::Enhanced,
        CompareDiffTab::Params,
        CompareDiffTab::Workflow,
    ];

    pub fn label(self) -> &'static str {
        match self {
            CompareDiffTab::Prompt => "Prompt",
            CompareDiffTab::Enhanced => "Enhanced",
            CompareDiffTab::Params => "Params",
            CompareDiffTab::Workflow => "Workflow",
        }
    }

    pub fn index(self) -> usize {
        match self {
            CompareDiffTab::Prompt => 0,
            CompareDiffTab::Enhanced => 1,
            CompareDiffTab::Params => 2,
            CompareDiffTab::Workflow => 3,
        }
    }

    pub fn from_index(ix: usize) -> Self {
        match ix {
            1 => CompareDiffTab::Enhanced,
            2 => CompareDiffTab::Params,
            3 => CompareDiffTab::Workflow,
            _ => CompareDiffTab::Prompt,
        }
    }
}

// ---------------------------------------------------------------------------
// Pure Diff Engine (1:1 parity with `src/components/compare/utils.ts`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PromptDiff {
    pub only_a: Vec<String>,
    pub only_b: Vec<String>,
    pub shared: Vec<String>,
    pub identical: bool,
}

fn tag_key(tag: &str) -> String {
    tag.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn unique_tags(prompt: Option<&str>) -> Vec<(String, String)> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for tag in split_prompt_tags_pure(prompt.unwrap_or("")) {
        let key = tag_key(&tag);
        if !key.is_empty() && seen.insert(key.clone()) {
            out.push((key, tag));
        }
    }
    out
}

pub fn diff_prompts(a: Option<&str>, b: Option<&str>) -> PromptDiff {
    let list_a = unique_tags(a);
    let list_b = unique_tags(b);
    let map_a: BTreeSet<&str> = list_a.iter().map(|(k, _)| k.as_str()).collect();
    let map_b: BTreeSet<&str> = list_b.iter().map(|(k, _)| k.as_str()).collect();

    let mut only_a = Vec::new();
    let mut shared = Vec::new();
    for (k, tag) in &list_a {
        if map_b.contains(k.as_str()) {
            shared.push(tag.clone());
        } else {
            only_a.push(tag.clone());
        }
    }
    let only_b: Vec<String> = list_b
        .into_iter()
        .filter(|(k, _)| !map_a.contains(k.as_str()))
        .map(|(_, tag)| tag)
        .collect();

    let identical = only_a.is_empty() && only_b.is_empty();
    PromptDiff {
        only_a,
        only_b,
        shared,
        identical,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EnhancementDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub prose: Vec<String>,
    pub input_count: usize,
    pub enhanced_count: usize,
    pub available: bool,
}

fn fragments_of(text: &str) -> Vec<String> {
    split_prompt_tags_pure(text)
        .into_iter()
        .filter(|f| !is_prompt_syntax_token_pure(f))
        .collect()
}

fn is_sentence_length(fragment: &str) -> bool {
    fragment.split_whitespace().count() > MAX_TAG_WORDS
}

fn ends_sentence(s: &str) -> bool {
    s.ends_with('.') || s.ends_with('!') || s.ends_with('?')
}

fn has_sentence_cue(fragment: &str, idx: usize, all: &[String]) -> bool {
    fragment
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_uppercase())
        || ends_sentence(fragment)
        || all[idx + 1..].iter().any(|f| ends_sentence(f))
}

fn split_blank_line_paragraphs(text: &str) -> Vec<String> {
    let mut paragraphs = Vec::new();
    let mut current = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            if !current.is_empty() {
                paragraphs.push(current.join("\n").trim().to_string());
                current.clear();
            }
        } else {
            current.push(line);
        }
    }
    if !current.is_empty() {
        paragraphs.push(current.join("\n").trim().to_string());
    }
    paragraphs.into_iter().filter(|p| !p.is_empty()).collect()
}

pub fn split_tags_from_prose(text: &str) -> (Vec<String>, Vec<String>) {
    let paragraphs = split_blank_line_paragraphs(text);
    if paragraphs.len() > 1 {
        let mut tags = Vec::new();
        let mut prose = Vec::new();
        for p in paragraphs {
            let frags = fragments_of(&p);
            if frags.iter().any(|f| is_sentence_length(f)) {
                prose.extend(frags);
            } else {
                tags.extend(frags);
            }
        }
        return (tags, prose);
    }

    let frags = fragments_of(text);
    let start = frags
        .iter()
        .enumerate()
        .position(|(idx, f)| is_sentence_length(f) && has_sentence_cue(f, idx, &frags));
    match start {
        None => (frags, Vec::new()),
        Some(i) => (frags[..i].to_vec(), frags[i..].to_vec()),
    }
}

pub fn diff_enhanced_prompts(a: Option<&str>, b: Option<&str>) -> PromptDiff {
    let (tags_a, _) = split_tags_from_prose(a.unwrap_or(""));
    let (tags_b, _) = split_tags_from_prose(b.unwrap_or(""));
    let joined_a = tags_a.join(", ");
    let joined_b = tags_b.join(", ");
    diff_prompts(Some(&joined_a), Some(&joined_b))
}

pub fn diff_enhancement(prompt: Option<&str>, enhanced: Option<&str>) -> EnhancementDiff {
    let Some(enh) = enhanced.filter(|s| !s.trim().is_empty()) else {
        return EnhancementDiff::default();
    };

    let collect_content = |text: &str| {
        let (tags, prose) = split_tags_from_prose(text);
        let mut map = Vec::new();
        let mut keys = BTreeSet::new();
        for t in tags {
            let k = tag_key(&t);
            if !k.is_empty() && keys.insert(k.clone()) {
                map.push((k, t));
            }
        }
        (map, keys, prose)
    };

    let (in_list, in_keys, in_prose) = collect_content(prompt.unwrap_or(""));
    let (out_list, out_keys, out_prose) = collect_content(enh);

    let added = out_list
        .iter()
        .filter(|(k, _)| !in_keys.contains(k))
        .map(|(_, t)| t.clone())
        .collect();
    let removed = in_list
        .iter()
        .filter(|(k, _)| !out_keys.contains(k))
        .map(|(_, t)| t.clone())
        .collect();
    let prose = out_prose
        .into_iter()
        .filter(|line| !in_prose.contains(line))
        .collect();

    EnhancementDiff {
        added,
        removed,
        prose,
        input_count: in_list.len(),
        enhanced_count: out_list.len(),
        available: true,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDiff {
    pub label: &'static str,
    pub a: String,
    pub b: String,
    pub same: bool,
}

fn show_opt(v: Option<String>) -> String {
    v.filter(|s| !s.is_empty())
        .unwrap_or_else(|| "—".to_string())
}

pub fn diff_params(a: Option<&CompareImageMeta>, b: Option<&CompareImageMeta>) -> Vec<FieldDiff> {
    let rows: [(&'static str, String, String); 6] = [
        (
            "Model",
            show_opt(a.and_then(|m| m.model.clone())),
            show_opt(b.and_then(|m| m.model.clone())),
        ),
        (
            "Sampler",
            show_opt(a.and_then(|m| m.sampler.clone())),
            show_opt(b.and_then(|m| m.sampler.clone())),
        ),
        (
            "Steps",
            show_opt(a.and_then(|m| m.steps).map(|v| v.to_string())),
            show_opt(b.and_then(|m| m.steps).map(|v| v.to_string())),
        ),
        (
            "CFG",
            show_opt(a.and_then(|m| m.cfg).map(|v| v.to_string())),
            show_opt(b.and_then(|m| m.cfg).map(|v| v.to_string())),
        ),
        (
            "Seed",
            show_opt(a.and_then(|m| m.seed).map(|v| v.to_string())),
            show_opt(b.and_then(|m| m.seed).map(|v| v.to_string())),
        ),
        (
            "Negative",
            show_opt(a.and_then(|m| m.negative_prompt.clone())),
            show_opt(b.and_then(|m| m.negative_prompt.clone())),
        ),
    ];

    rows.into_iter()
        .filter(|(_, av, bv)| av != "—" || bv != "—")
        .map(|(label, a, b)| {
            let same = a == b;
            FieldDiff { label, a, b, same }
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeValueDiff {
    pub class_type: String,
    pub title: String,
    pub field: String,
    pub a: Option<String>,
    pub b: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkflowDiff {
    pub comparable: bool,
    pub only_a: Vec<CompareWorkflowNode>,
    pub only_b: Vec<CompareWorkflowNode>,
    pub changed: Vec<NodeValueDiff>,
    pub matched: usize,
}

pub fn diff_workflows(
    a: Option<&CompareWorkflowSummary>,
    b: Option<&CompareWorkflowSummary>,
) -> WorkflowDiff {
    let (Some(wa), Some(wb)) = (a, b) else {
        return WorkflowDiff::default();
    };
    if !wa.available || !wb.available {
        return WorkflowDiff::default();
    }

    let mut groups_a: BTreeMap<(String, String), Vec<&CompareWorkflowNode>> = BTreeMap::new();
    for node in &wa.nodes {
        groups_a
            .entry((node.class_type.clone(), node.title.clone()))
            .or_default()
            .push(node);
    }
    let mut groups_b: BTreeMap<(String, String), Vec<&CompareWorkflowNode>> = BTreeMap::new();
    for node in &wb.nodes {
        groups_b
            .entry((node.class_type.clone(), node.title.clone()))
            .or_default()
            .push(node);
    }

    let mut only_a = Vec::new();
    let mut only_b = Vec::new();
    let mut changed = Vec::new();
    let mut matched = 0usize;

    let mut compare_pair = |na: &CompareWorkflowNode, nb: &CompareWorkflowNode| {
        matched += 1;
        let mut fields = BTreeSet::new();
        for k in na.values.keys() {
            fields.insert(k.as_str());
        }
        for k in nb.values.keys() {
            fields.insert(k.as_str());
        }
        for field in fields {
            let va = na.values.get(field).cloned();
            let vb = nb.values.get(field).cloned();
            if va != vb {
                changed.push(NodeValueDiff {
                    class_type: na.class_type.clone(),
                    title: na.title.clone(),
                    field: field.to_string(),
                    a: va,
                    b: vb,
                });
            }
        }
    };

    for (key, list_a) in &groups_a {
        let list_b = groups_b.get(key).map(Vec::as_slice).unwrap_or(&[]);
        let mut used_a = vec![false; list_a.len()];
        let mut used_b = vec![false; list_b.len()];

        // 1) Exact node.id tiebreak within same (class_type, title)
        for (i, na) in list_a.iter().enumerate() {
            if let Some(j) = list_b
                .iter()
                .enumerate()
                .position(|(idx, nb)| !used_b[idx] && nb.id == na.id)
            {
                used_a[i] = true;
                used_b[j] = true;
                compare_pair(na, list_b[j]);
            }
        }

        // 2) Positional fallback for remaining nodes
        let rem_a: Vec<&CompareWorkflowNode> = list_a
            .iter()
            .enumerate()
            .filter_map(|(i, n)| (!used_a[i]).then_some(*n))
            .collect();
        let rem_b: Vec<&CompareWorkflowNode> = list_b
            .iter()
            .enumerate()
            .filter_map(|(j, n)| (!used_b[j]).then_some(*n))
            .collect();
        let pair_count = rem_a.len().min(rem_b.len());
        for k in 0..pair_count {
            compare_pair(rem_a[k], rem_b[k]);
        }
        for n in &rem_a[pair_count..] {
            only_a.push((*n).clone());
        }
        for n in &rem_b[pair_count..] {
            only_b.push((*n).clone());
        }
    }

    for (key, list_b) in &groups_b {
        if !groups_a.contains_key(key) {
            for n in list_b {
                only_b.push((*n).clone());
            }
        }
    }

    WorkflowDiff {
        comparable: true,
        only_a,
        only_b,
        changed,
        matched,
    }
}

pub fn count_workflow_diffs(diff: &WorkflowDiff) -> usize {
    diff.only_a.len() + diff.only_b.len() + diff.changed.len()
}

// ---------------------------------------------------------------------------
// `CompareState` — Multi-Pane Sync, Follow, Pairing & Diff Panel Coordination
// ---------------------------------------------------------------------------

pub struct CompareState {
    pub slot_count: usize,
    pub slots: [Option<CompareSlotData>; 4],
    pub transforms: [PaneTransform; 4],
    pub pane_stage_bounds: [Bounds<Pixels>; 4],
    pub active_slot: usize,
    pub slot_history: Vec<usize>,
    pub sync_view: bool,
    pub show_diff: bool,
    pub follow_enabled: bool,
    pub follow_scope: Option<String>,
    pub follow_score: Option<f32>,
    pub follow_searching: bool,
    pub folder_groups: Vec<CompareFolderGroup>,
    pub left_folder: Option<String>,
    pub right_folder: Option<String>,
    pub pairing: Option<ComparePairingState>,
    pub pairing_in_flight: bool,
    pub threshold: f32,
    pub diff_tab: CompareDiffTab,
    pub show_shared_tags: bool,
    dragging_slot: Option<usize>,
    drag_start_cursor: Point<f32>,
    drag_last_cursor: Point<f32>,
    pending_drops: Vec<Arc<RenderImage>>,
    pub diff_text_a: Entity<SelectableTextState>,
    pub diff_text_b: Entity<SelectableTextState>,
}

impl CompareState {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let style = selectable_text_style_dark();
        let diff_text_a = cx.new(|cx| SelectableTextState::new("", cx).with_style(style.clone()));
        let diff_text_b = cx.new(|cx| SelectableTextState::new("", cx).with_style(style));
        let default_bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(400.0), px(400.0)));
        Self {
            slot_count: 2,
            slots: [None, None, None, None],
            transforms: [PaneTransform::IDENTITY; 4],
            pane_stage_bounds: [default_bounds; 4],
            active_slot: 0,
            slot_history: Vec::new(),
            sync_view: true,
            show_diff: true,
            follow_enabled: false,
            follow_scope: None,
            follow_score: None,
            follow_searching: false,
            folder_groups: Vec::new(),
            left_folder: None,
            right_folder: None,
            pairing: None,
            pairing_in_flight: false,
            threshold: 0.6,
            diff_tab: CompareDiffTab::Prompt,
            show_shared_tags: false,
            dragging_slot: None,
            drag_start_cursor: point(0.0, 0.0),
            drag_last_cursor: point(0.0, 0.0),
            pending_drops: Vec::new(),
            diff_text_a,
            diff_text_b,
        }
    }

    pub fn set_slot_count(&mut self, count: usize, cx: &mut Context<Self>) {
        self.slot_count = count.clamp(2, 4);
        if self.active_slot >= self.slot_count {
            self.active_slot = self.slot_count - 1;
        }
        cx.notify();
    }

    pub fn set_slot_data(
        &mut self,
        slot: usize,
        data: Option<CompareSlotData>,
        cx: &mut Context<Self>,
    ) {
        if slot >= 4 {
            return;
        }
        if let Some(old) = self.slots[slot].take() {
            if let Some(img) = old.full_image {
                self.pending_drops.push(img);
            }
            if let Some(img) = old.preview_image {
                self.pending_drops.push(img);
            }
        }
        let is_some = data.is_some();
        self.slots[slot] = data;
        if is_some {
            self.record_slot_touch(slot);
        } else {
            self.slot_history.retain(|&s| s != slot);
        }
        self.sync_diff_selectables(cx);
        cx.notify();
    }

    fn record_slot_touch(&mut self, slot: usize) {
        self.active_slot = slot;
        self.slot_history.retain(|&s| s != slot);
        self.slot_history.push(slot);
    }

    /// Exact `baseSlot` / `otherSlot` algorithm from `CompareView.tsx:359-374`:
    /// picks the two most recently touched active non-empty slots ordered `sA < sB`
    /// so 4-up can diff `C ↔ D`.
    pub fn diff_slot_pair(&self) -> (usize, Option<usize>) {
        let mut active: Vec<usize> = self
            .slot_history
            .iter()
            .copied()
            .filter(|&s| s < self.slot_count && self.slots[s].is_some())
            .collect();
        for s in 0..self.slot_count {
            if self.slots[s].is_some() && !active.contains(&s) {
                active.insert(0, s);
            }
        }
        if active.len() >= 2 {
            let a = active[active.len() - 2];
            let b = active[active.len() - 1];
            if a < b {
                (a, Some(b))
            } else {
                (b, Some(a))
            }
        } else if let Some(&only) = active.last() {
            (only, None)
        } else {
            (0, None)
        }
    }

    pub fn rotate_slots(&mut self, cx: &mut Context<Self>) {
        let filled: Vec<usize> = (0..self.slot_count)
            .filter(|&i| self.slots[i].is_some())
            .collect();
        if filled.len() < 2 {
            return;
        }
        let first = self.slots[filled[0]].take();
        for w in filled.windows(2) {
            self.slots[w[0]] = self.slots[w[1]].take();
        }
        if let Some(&last_idx) = filled.last() {
            self.slots[last_idx] = first;
        }
        self.sync_diff_selectables(cx);
        cx.notify();
    }

    pub fn clear_slot(&mut self, slot: usize, cx: &mut Context<Self>) {
        if slot >= 4 {
            return;
        }
        if slot == 0 || slot == 1 {
            self.pairing = None;
        }
        self.set_slot_data(slot, None, cx);
        self.transforms[slot] = PaneTransform::IDENTITY;
    }

    pub fn clear_all(&mut self, cx: &mut Context<Self>) {
        for i in 0..4 {
            if let Some(old) = self.slots[i].take() {
                if let Some(img) = old.full_image {
                    self.pending_drops.push(img);
                }
                if let Some(img) = old.preview_image {
                    self.pending_drops.push(img);
                }
            }
            self.transforms[i] = PaneTransform::IDENTITY;
        }
        self.slot_history.clear();
        self.pairing = None;
        self.follow_score = None;
        self.sync_diff_selectables(cx);
        cx.notify();
    }

    pub fn step_pair(&mut self, delta: isize, wrap: bool, cx: &mut Context<Self>) -> Option<usize> {
        let p = self.pairing.as_mut()?;
        if p.pairs.is_empty() {
            return None;
        }
        let n = p.pairs.len() as isize;
        let next = if wrap {
            (p.pair_index as isize + delta).rem_euclid(n) as usize
        } else {
            (p.pair_index as isize + delta).clamp(0, n - 1) as usize
        };
        p.pair_index = next;
        cx.notify();
        Some(next)
    }

    pub fn reset_all_transforms(&mut self, cx: &mut Context<Self>) {
        for i in 0..4 {
            self.transforms[i] = PaneTransform::IDENTITY;
            if let Some(slot) = self.slots[i].as_mut() {
                if let Some(full) = slot.full_image.take() {
                    self.pending_drops.push(full);
                }
            }
        }
        cx.notify();
    }

    pub fn reset_slot_transform(&mut self, slot: usize, cx: &mut Context<Self>) {
        if slot >= 4 {
            return;
        }
        self.transforms[slot] = PaneTransform::IDENTITY;
        if let Some(s) = self.slots[slot].as_mut() {
            if let Some(full) = s.full_image.take() {
                self.pending_drops.push(full);
            }
        }
        cx.notify();
    }

    fn pane_fitted_size(&self, slot: usize) -> (f32, f32) {
        let stage = self.pane_stage_bounds[slot];
        if let Some((nw, nh)) = self.slots[slot].as_ref().and_then(|s| s.natural_size) {
            let r = contain_rect(stage, nw, nh);
            (
                f32::from(r.size.width).max(1.0),
                f32::from(r.size.height).max(1.0),
            )
        } else {
            (
                f32::from(stage.size.width).max(1.0),
                f32::from(stage.size.height).max(1.0),
            )
        }
    }

    /// Delta-normalized pan across synced panes (`ComparePane.tsx` delta sync).
    pub fn apply_pane_pan(&mut self, slot: usize, dx: f32, dy: f32, cx: &mut Context<Self>) {
        if slot >= self.slot_count {
            return;
        }
        if !self.sync_view {
            self.transforms[slot].x += dx;
            self.transforms[slot].y += dy;
            cx.notify();
            return;
        }

        let (src_w, src_h) = self.pane_fitted_size(slot);
        for i in 0..self.slot_count {
            let (dst_w, dst_h) = self.pane_fitted_size(i);
            self.transforms[i].x += dx * (dst_w / src_w);
            self.transforms[i].y += dy * (dst_h / src_h);
        }
        cx.notify();
    }

    /// Delta-normalized cursor-anchored zoom. Returns slot indices that crossed `scale > 1.0`
    /// without a loaded `full_image`, and releases `full_image` into `pending_drops` at `<= 1.0`.
    pub fn apply_pane_zoom(
        &mut self,
        slot: usize,
        cursor: Point<Pixels>,
        wheel_delta_y: f32,
        cx: &mut Context<Self>,
    ) -> Vec<usize> {
        if slot >= self.slot_count || wheel_delta_y.abs() <= f32::EPSILON {
            return Vec::new();
        }

        let factor = if wheel_delta_y > 0.0 {
            WHEEL_ZOOM_FACTOR
        } else {
            1.0 / WHEEL_ZOOM_FACTOR
        };

        let src_stage = self.pane_stage_bounds[slot];
        let src_w = f32::from(src_stage.size.width).max(1.0);
        let src_h = f32::from(src_stage.size.height).max(1.0);
        let src_cx = f32::from(src_stage.origin.x) + src_w * 0.5;
        let src_cy = f32::from(src_stage.origin.y) + src_h * 0.5;
        let nx = (f32::from(cursor.x) - src_cx) / src_w;
        let ny = (f32::from(cursor.y) - src_cy) / src_h;

        let targets: Vec<usize> = if self.sync_view {
            (0..self.slot_count).collect()
        } else {
            vec![slot]
        };

        let mut need_original = Vec::new();
        for i in targets {
            let prev = self.transforms[i].scale.max(0.01);
            let next = clamp_zoom_scale(prev * factor);
            if (next - prev).abs() > f32::EPSILON {
                let stage_i = self.pane_stage_bounds[i];
                let mx = nx * f32::from(stage_i.size.width).max(1.0);
                let my = ny * f32::from(stage_i.size.height).max(1.0);
                let k = next / prev;
                self.transforms[i].scale = next;
                self.transforms[i].x = mx - (mx - self.transforms[i].x) * k;
                self.transforms[i].y = my - (my - self.transforms[i].y) * k;
            }
            if let Some(s) = self.slots[i].as_mut() {
                if self.transforms[i].scale > 1.0 {
                    if s.full_image.is_none() && !s.original_error {
                        need_original.push(i);
                    }
                } else if let Some(full) = s.full_image.take() {
                    self.pending_drops.push(full);
                }
            }
        }
        cx.notify();
        need_original
    }

    pub fn set_pane_full_image(
        &mut self,
        slot: usize,
        path: &str,
        img: Arc<RenderImage>,
        w: u32,
        h: u32,
        cx: &mut Context<Self>,
    ) {
        if let Some(s) = self.slots.get_mut(slot).and_then(|o| o.as_mut()) {
            if s.path == path {
                if let Some(old) = s.full_image.replace(img) {
                    self.pending_drops.push(old);
                }
                s.natural_size = Some((w.max(1), h.max(1)));
                s.original_error = false;
                cx.notify();
            } else {
                self.pending_drops.push(img);
            }
        } else {
            self.pending_drops.push(img);
        }
    }

    pub fn flush_pending_drops(&mut self, window: &mut Window, cx: &mut App) -> usize {
        let count = self.pending_drops.len();
        for img in self.pending_drops.drain(..) {
            cx.drop_image(img, Some(window));
        }
        count
    }

    pub fn begin_pane_drag(&mut self, slot: usize, pos: Point<Pixels>, cx: &mut Context<Self>) {
        self.active_slot = slot;
        self.dragging_slot = Some(slot);
        let p = point(f32::from(pos.x), f32::from(pos.y));
        self.drag_start_cursor = p;
        self.drag_last_cursor = p;
        cx.notify();
    }

    pub fn update_pane_drag(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(slot) = self.dragging_slot else {
            return;
        };
        let px_f = f32::from(pos.x);
        let py_f = f32::from(pos.y);
        let dx = px_f - self.drag_last_cursor.x;
        let dy = py_f - self.drag_last_cursor.y;
        self.drag_last_cursor = point(px_f, py_f);
        self.apply_pane_pan(slot, dx, dy, cx);
    }

    pub fn end_pane_drag(&mut self, cx: &mut Context<Self>) {
        if self.dragging_slot.take().is_some() {
            cx.notify();
        }
    }

    pub fn set_diff_tab(&mut self, tab: CompareDiffTab, cx: &mut Context<Self>) {
        self.diff_tab = tab;
        self.sync_diff_selectables(cx);
        cx.notify();
    }

    fn sync_diff_selectables(&self, cx: &mut App) {
        let (sa, sb_opt) = self.diff_slot_pair();
        let meta_a = self.slots[sa].as_ref().and_then(|s| s.meta.as_ref());
        let meta_b = sb_opt.and_then(|sb| self.slots[sb].as_ref().and_then(|s| s.meta.as_ref()));
        let wf_a = self.slots[sa].as_ref().and_then(|s| s.workflow.as_ref());
        let wf_b = sb_opt.and_then(|sb| self.slots[sb].as_ref().and_then(|s| s.workflow.as_ref()));

        let (text_a, text_b) = match self.diff_tab {
            CompareDiffTab::Prompt => {
                let d = diff_prompts(
                    meta_a.and_then(|m| m.prompt.as_deref()),
                    meta_b.and_then(|m| m.prompt.as_deref()),
                );
                (d.only_a.join(", "), d.only_b.join(", "))
            }
            CompareDiffTab::Enhanced => {
                let da = diff_enhancement(
                    meta_a.and_then(|m| m.prompt.as_deref()),
                    meta_a.and_then(|m| m.enhanced_prompt.as_deref()),
                );
                let db = diff_enhancement(
                    meta_b.and_then(|m| m.prompt.as_deref()),
                    meta_b.and_then(|m| m.enhanced_prompt.as_deref()),
                );
                if meta_a.is_some() && meta_b.is_some() {
                    let cross = diff_enhanced_prompts(
                        meta_a.and_then(|m| m.enhanced_prompt.as_deref()),
                        meta_b.and_then(|m| m.enhanced_prompt.as_deref()),
                    );
                    (
                        format_enhanced_side(&cross.only_a, &da),
                        format_enhanced_side(&cross.only_b, &db),
                    )
                } else if meta_a.is_some() {
                    (da.added.join(", "), da.prose.join("\n"))
                } else {
                    (db.added.join(", "), db.prose.join("\n"))
                }
            }
            CompareDiffTab::Params => {
                let rows = diff_params(meta_a, meta_b);
                let lines: Vec<String> = rows
                    .iter()
                    .map(|r| format!("{}: {}  |  {}", r.label, r.a, r.b))
                    .collect();
                (lines.join("\n"), String::new())
            }
            CompareDiffTab::Workflow => {
                let d = diff_workflows(wf_a, wf_b);
                let lines: Vec<String> = d
                    .changed
                    .iter()
                    .map(|c| {
                        format!(
                            "{}.{} [{}]: {:?} -> {:?}",
                            c.class_type, c.title, c.field, c.a, c.b
                        )
                    })
                    .collect();
                (lines.join("\n"), String::new())
            }
        };

        self.diff_text_a.update(cx, |s, cx| s.set_text(text_a, cx));
        self.diff_text_b.update(cx, |s, cx| s.set_text(text_b, cx));
    }
}

type PaneOriginalHandler = Rc<dyn Fn(usize, &str, &mut Window, &mut App)>;
type PaneContextMenuHandler = Rc<dyn Fn(usize, &str, Point<Pixels>, &mut Window, &mut App)>;

/// Interactive GPUI `Element` rendering a single compare slot (`A`..`D`).
pub struct ComparePaneElement {
    slot: usize,
    state: Entity<CompareState>,
    interactivity: Interactivity,
    on_request_original: Option<PaneOriginalHandler>,
    on_context_menu: Option<PaneContextMenuHandler>,
}

pub struct ComparePanePrepaintState {
    hitbox: Option<Hitbox>,
}

impl ComparePaneElement {
    pub fn new(id: impl Into<ElementId>, slot: usize, state: Entity<CompareState>) -> Self {
        let mut base_style = StyleRefinement::default();
        base_style.size.width = Some(relative(1.0).into());
        base_style.size.height = Some(relative(1.0).into());

        let mut interactivity = Interactivity::new();
        interactivity.element_id = Some(id.into());
        interactivity.base_style = Box::new(base_style);

        Self {
            slot,
            state,
            interactivity,
            on_request_original: None,
            on_context_menu: None,
        }
    }

    pub fn on_request_original(
        mut self,
        handler: impl Fn(usize, &str, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_request_original = Some(Rc::new(handler));
        self
    }

    pub fn on_context_menu(
        mut self,
        handler: impl Fn(usize, &str, Point<Pixels>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_context_menu = Some(Rc::new(handler));
        self
    }
}

impl Styled for ComparePaneElement {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl InteractiveElement for ComparePaneElement {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl StatefulInteractiveElement for ComparePaneElement {}

impl Element for ComparePaneElement {
    type RequestLayoutState = ();
    type PrepaintState = ComparePanePrepaintState;

    fn id(&self) -> Option<ElementId> {
        self.interactivity.element_id.clone()
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let layout_id = self.interactivity.request_layout(
            global_id,
            inspector_id,
            window,
            cx,
            |style, window, cx| window.request_layout(style, std::iter::empty(), cx),
        );
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let slot = self.slot;
        self.state.update(cx, |s, _| {
            if slot < 4 {
                s.pane_stage_bounds[slot] = bounds;
            }
        });

        {
            let state = self.state.clone();
            let on_orig = self.on_request_original.clone();
            self.interactivity
                .on_scroll(move |event: &ScrollEvent, window, cx| {
                    let dy = scroll_delta_y_px(event.delta, 32.0);
                    let need_orig = state.update(cx, |s, cx| {
                        s.apply_pane_zoom(slot, event.position, dy, cx)
                    });
                    if let Some(cb) = on_orig.as_ref() {
                        for idx in need_orig {
                            if let Some(path) =
                                state.read(cx).slots[idx].as_ref().map(|d| d.path.clone())
                            {
                                cb(idx, &path, window, cx);
                            }
                        }
                    }
                    cx.stop_propagation();
                });
        }

        {
            let state = self.state.clone();
            self.interactivity.on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, _window, cx| {
                    if event.click_count >= 2 {
                        state.update(cx, |s, cx| {
                            if s.sync_view {
                                s.reset_all_transforms(cx);
                            } else {
                                s.reset_slot_transform(slot, cx);
                            }
                        });
                    } else {
                        state.update(cx, |s, cx| s.begin_pane_drag(slot, event.position, cx));
                    }
                    cx.stop_propagation();
                },
            );
        }

        if let Some(on_ctx) = self.on_context_menu.clone() {
            let state = self.state.clone();
            self.interactivity.on_mouse_down(
                MouseButton::Right,
                move |event: &MouseDownEvent, window, cx| {
                    let path_opt = state.read(cx).slots[slot].as_ref().map(|d| d.path.clone());
                    if let Some(path) = path_opt {
                        on_ctx(slot, &path, event.position, window, cx);
                        cx.stop_propagation();
                    }
                },
            );
        }

        let content_size = bounds.size;
        self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            content_size,
            window,
            cx,
            |_style, _scroll_offset, hitbox, _window, _cx| ComparePanePrepaintState { hitbox },
        )
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.state.update(cx, |s, cx| {
            s.flush_pending_drops(window, cx);
        });

        let slot = self.slot;
        let state_paint = self.state.clone();
        let hitbox = prepaint.hitbox.clone();

        self.interactivity.paint(
            global_id,
            inspector_id,
            bounds,
            prepaint.hitbox.as_ref(),
            window,
            cx,
            |_style, window, cx| {
                let state_move = state_paint.clone();
                window.on_mouse_event(
                    move |event: &MouseMoveEvent, phase, _window, cx| {
                        let active_drag = state_move.read(cx).dragging_slot == Some(slot);
                        if !active_drag {
                            return;
                        }
                        if phase.capture() && event.pressed_button != Some(MouseButton::Left) {
                            state_move.update(cx, |s, cx| s.end_pane_drag(cx));
                        } else if phase.bubble() {
                            state_move.update(cx, |s, cx| s.update_pane_drag(event.position, cx));
                        }
                    },
                );

                let state_up = state_paint.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                    if phase.capture()
                        && event.button == MouseButton::Left
                        && state_up.read(cx).dragging_slot == Some(slot)
                    {
                        state_up.update(cx, |s, cx| s.end_pane_drag(cx));
                    }
                });

                let (is_active, is_dragging, tf, slot_img, caption, err) = {
                    let s = state_paint.read(cx);
                    let slot_data = s.slots.get(slot).and_then(|o| o.as_ref());
                    let img = slot_data.and_then(|d| {
                        let pic = d.full_image.as_ref().or(d.preview_image.as_ref())?;
                        let (w, h) = d.natural_size.unwrap_or_else(|| {
                            let sz = pic.size(0);
                            (sz.width.0.max(1) as u32, sz.height.0.max(1) as u32)
                        });
                        Some((Arc::clone(pic), w, h))
                    });
                    (
                        s.active_slot == slot,
                        s.dragging_slot == Some(slot),
                        s.transforms[slot],
                        img,
                        slot_data.and_then(|d| d.caption.clone()),
                        slot_data.is_some_and(|d| d.original_error),
                    )
                };

                if let Some(hb) = hitbox.as_ref() {
                    window.set_cursor_style(
                        if is_dragging {
                            CursorStyle::ClosedHand
                        } else {
                            CursorStyle::OpenHand
                        },
                        hb,
                    );
                }

                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    window.paint_quad(fill(bounds, rgb(0x050505)));

                    if let Some((img, nat_w, nat_h)) = slot_img {
                        let img_bounds = transformed_image_bounds(
                            bounds, nat_w, nat_h, tf.scale, tf.x, tf.y,
                        );
                        let _ = window.paint_image(
                            bounds,
                            img_bounds,
                            Corners::default(),
                            img,
                            0,
                            false,
                        );
                    } else {
                        let label = COMPARE_SLOT_LABELS.get(slot).copied().unwrap_or("?");
                        let center = bounds.center();
                        paint_badge(
                            point(center.x - px(52.0), center.y - px(12.0)),
                            &format!("Drop / Pick Slot {label}"),
                            px(11.0),
                            px(10.0),
                            px(24.0),
                            px(6.0),
                            rgb(0x181818).into(),
                            Some(rgba(0xffffff1a).into()),
                            rgb(0xa3a3a3).into(),
                            window,
                            cx,
                        );
                    }

                    // Active slot badge (`A`..`D`) + zoom pct top-left
                    let label = COMPARE_SLOT_LABELS.get(slot).copied().unwrap_or("?");
                    let badge_bg = if is_active {
                        rgb(0x2563eb)
                    } else {
                        rgb(0x181818)
                    };
                    let badge_text = if is_active {
                        rgb(0xffffff)
                    } else {
                        rgb(0xd4d4d8)
                    };
                    let title = if let Some(cap) = caption.as_deref() {
                        format!("{label} · {cap} · {}%", (tf.scale * 100.0).round() as i32)
                    } else if err {
                        format!("{label} · preview")
                    } else {
                        format!("{label} · {}%", (tf.scale * 100.0).round() as i32)
                    };
                    paint_badge(
                        bounds.origin + point(px(8.0), px(8.0)),
                        &title,
                        px(11.0),
                        px(8.0),
                        px(20.0),
                        px(5.0),
                        badge_bg.into(),
                        Some(rgba(0xffffff1a).into()),
                        badge_text.into(),
                        window,
                        cx,
                    );

                    window.paint_quad(quad(
                        bounds,
                        Corners::default(),
                        rgba(0x00000000),
                        Edges::all(px(if is_active { 1.5 } else { 1.0 })),
                        if is_active {
                            Hsla::from(rgb(0x3b82f6))
                        } else {
                            Hsla::from(rgba(0xffffff12))
                        },
                        BorderStyle::Solid,
                    ));
                });
            },
        );
    }
}

fn format_enhanced_side(cross_only: &[String], side: &EnhancementDiff) -> String {
    let mut parts = Vec::new();
    if !cross_only.is_empty() {
        parts.push(format!("Unique: {}", cross_only.join(", ")));
    }
    if side.available {
        if !side.added.is_empty() {
            parts.push(format!("+Added: {}", side.added.join(", ")));
        }
        if !side.removed.is_empty() {
            parts.push(format!("-Removed: {}", side.removed.join(", ")));
        }
        if !side.prose.is_empty() {
            parts.push(side.prose.join("\n"));
        }
    }
    parts.join("\n")
}

/// Top Compare toolbar (`2-up`/`3-up`/`4-up`, `Sync`, `Fit`, `Swap`, `Clear`, `Differences`).
pub fn render_compare_controls_bar(state: &Entity<CompareState>, cx: &App) -> gpui_kit::Div {
    let (slot_count, sync_view, show_diff) = {
        let s = state.read(cx);
        (s.slot_count, s.sync_view, s.show_diff)
    };

    let mut bar = div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .py_1p5()
        .bg(rgb(0x181818))
        .border_b_1()
        .border_color(rgba(0xffffff0d));

    let mut left = div().flex().items_center().gap_1();
    for count in [2usize, 3, 4] {
        let st = state.clone();
        left = left.child(
            Button::new(("cmp-up", count))
                .xsmall()
                .with_variant(if slot_count == count {
                    gpui_kit::component::button::ButtonVariant::Primary
                } else {
                    gpui_kit::component::button::ButtonVariant::Ghost
                })
                .label(format!("{count}-up"))
                .on_click(move |_, _, cx| st.update(cx, |s, cx| s.set_slot_count(count, cx))),
        );
    }

    let st_sync = state.clone();
    let st_fit = state.clone();
    let st_swap = state.clone();
    let st_clear = state.clone();
    let st_diff = state.clone();

    let right = div()
        .flex()
        .items_center()
        .gap_1()
        .child(
            Button::new("cmp-sync")
                .xsmall()
                .with_variant(if sync_view {
                    gpui_kit::component::button::ButtonVariant::Primary
                } else {
                    gpui_kit::component::button::ButtonVariant::Ghost
                })
                .label("Sync")
                .on_click(move |_, _, cx| {
                    st_sync.update(cx, |s, cx| {
                        s.sync_view = !s.sync_view;
                        cx.notify();
                    });
                }),
        )
        .child(
            Button::new("cmp-fit")
                .xsmall()
                .ghost()
                .label("Fit")
                .on_click(move |_, _, cx| st_fit.update(cx, |s, cx| s.reset_all_transforms(cx))),
        )
        .child(
            Button::new("cmp-swap")
                .xsmall()
                .ghost()
                .label("Swap")
                .on_click(move |_, _, cx| st_swap.update(cx, |s, cx| s.rotate_slots(cx))),
        )
        .child(
            Button::new("cmp-clear")
                .xsmall()
                .ghost()
                .label("Clear")
                .on_click(move |_, _, cx| st_clear.update(cx, |s, cx| s.clear_all(cx))),
        )
        .child(
            Button::new("cmp-diff")
                .xsmall()
                .with_variant(if show_diff {
                    gpui_kit::component::button::ButtonVariant::Primary
                } else {
                    gpui_kit::component::button::ButtonVariant::Ghost
                })
                .label("Differences")
                .on_click(move |_, _, cx| {
                    st_diff.update(cx, |s, cx| {
                        s.show_diff = !s.show_diff;
                        cx.notify();
                    });
                }),
        );

    bar = bar.child(left).child(right);
    bar
}

/// Render `CompareDiffPanel` with exact 4 tabs (`Prompt`, `Enhanced`, `Params`, `Workflow`)
/// and `SelectableText` copyable diff readout.
pub fn render_compare_diff_panel(state: &Entity<CompareState>, cx: &mut App) -> gpui_kit::Div {
    let (
        sa,
        sb_opt,
        diff_tab,
        prompt_diffs,
        enh_diffs,
        param_diffs,
        wf_diffs,
        diff_text_a,
        diff_text_b,
    ) = {
        let s = state.read(cx);
        let (sa, sb_opt) = s.diff_slot_pair();
        let meta_a = s.slots[sa].as_ref().and_then(|d| d.meta.as_ref());
        let meta_b = sb_opt.and_then(|sb| s.slots[sb].as_ref().and_then(|d| d.meta.as_ref()));
        let wf_a = s.slots[sa].as_ref().and_then(|d| d.workflow.as_ref());
        let wf_b = sb_opt.and_then(|sb| s.slots[sb].as_ref().and_then(|d| d.workflow.as_ref()));

        let pd = diff_prompts(
            meta_a.and_then(|m| m.prompt.as_deref()),
            meta_b.and_then(|m| m.prompt.as_deref()),
        );
        let ed_a = diff_enhancement(
            meta_a.and_then(|m| m.prompt.as_deref()),
            meta_a.and_then(|m| m.enhanced_prompt.as_deref()),
        );
        let ed_b = diff_enhancement(
            meta_b.and_then(|m| m.prompt.as_deref()),
            meta_b.and_then(|m| m.enhanced_prompt.as_deref()),
        );
        let enh_count = if meta_a.is_some() && meta_b.is_some() {
            let cross = diff_enhanced_prompts(
                meta_a.and_then(|m| m.enhanced_prompt.as_deref()),
                meta_b.and_then(|m| m.enhanced_prompt.as_deref()),
            );
            cross.only_a.len()
                + cross.only_b.len()
                + ed_a.added.len()
                + ed_a.removed.len()
                + ed_a.prose.len()
                + ed_b.added.len()
                + ed_b.removed.len()
                + ed_b.prose.len()
        } else {
            ed_a.added.len()
                + ed_a.removed.len()
                + ed_a.prose.len()
                + ed_b.added.len()
                + ed_b.removed.len()
                + ed_b.prose.len()
        };
        let params = diff_params(meta_a, meta_b);
        let wf = diff_workflows(wf_a, wf_b);

        (
            sa,
            sb_opt,
            s.diff_tab,
            pd.only_a.len() + pd.only_b.len(),
            enh_count,
            params.iter().filter(|r| !r.same).count(),
            count_workflow_diffs(&wf),
            s.diff_text_a.clone(),
            s.diff_text_b.clone(),
        )
    };

    let label_a = COMPARE_SLOT_LABELS.get(sa).copied().unwrap_or("A");
    let label_b = sb_opt
        .and_then(|sb| COMPARE_SLOT_LABELS.get(sb).copied())
        .unwrap_or("—");

    let counts = [prompt_diffs, enh_diffs, param_diffs, wf_diffs];
    let st_tab = state.clone();
    let mut tab_bar = TabBar::new("compare-diff-tabs")
        .segmented()
        .selected_index(diff_tab.index())
        .on_click(move |ix: &usize, _, cx| {
            let tab = CompareDiffTab::from_index(*ix);
            st_tab.update(cx, |s, cx| s.set_diff_tab(tab, cx));
        });
    for (i, tab) in CompareDiffTab::ALL.iter().enumerate() {
        let count = counts[i];
        let text = if count > 0 {
            format!("{} ({count})", tab.label())
        } else {
            tab.label().to_string()
        };
        tab_bar = tab_bar.child(Tab::new().label(text));
    }

    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .bg(rgb(0x181818))
        .border_t_1()
        .border_color(rgba(0xffffff0d))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(tab_bar)
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(0xa3a3a3))
                        .child(format!("{label_a} ↔ {label_b}")),
                ),
        )
        .child(
            div()
                .flex()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(0x0a0a0a))
                        .child(SelectableTextElement::new(diff_text_a)),
                )
                .child(
                    div()
                        .flex_1()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(0x0a0a0a))
                        .child(SelectableTextElement::new(diff_text_b)),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::masonry::generate_solid_render_image;
    use gpui_kit::{IntoElement, Render, TestAppContext, VisualTestContext};

    #[test]
    fn compare_pure_diff_prompts_enhancement_params_and_workflow_parity() {
        // diff_prompts ignores order and preserves LoRA tokens
        let pd = diff_prompts(
            Some("1girl, <lora:style,v1:0.8>, blue_eyes, solo"),
            Some("solo, blue_eyes, <lora:style,v1:0.8>, red_ribbon"),
        );
        assert_eq!(pd.only_a, vec!["1girl"]);
        assert_eq!(pd.only_b, vec!["red_ribbon"]);
        assert_eq!(pd.shared, vec!["<lora:style,v1:0.8>", "blue_eyes", "solo"]);
        assert!(!pd.identical);

        // split_tags_from_prose + diff_enhancement
        let enh = "1girl, blue_eyes, glowing_halo\n\nA young girl stands in soft light, framed by shadows.";
        let (tags, prose) = split_tags_from_prose(enh);
        assert_eq!(tags, vec!["1girl", "blue_eyes", "glowing_halo"]);
        assert_eq!(
            prose,
            vec!["A young girl stands in soft light", "framed by shadows."]
        );

        let ed = diff_enhancement(Some("1girl, <lora:x:1>, silver_hair"), Some(enh));
        assert!(ed.available);
        assert_eq!(ed.added, vec!["blue_eyes", "glowing_halo"]);
        assert_eq!(ed.removed, vec!["silver_hair"]); // <lora:x:1> ignored!
        assert_eq!(ed.prose.len(), 2);

        // diff_params exact 6 rows (drops rows where both are empty)
        let ma = CompareImageMeta {
            model: Some("animagine".into()),
            steps: Some(28),
            cfg: Some(7.0),
            ..Default::default()
        };
        let mb = CompareImageMeta {
            model: Some("animagine".into()),
            steps: Some(32),
            cfg: Some(7.0),
            ..Default::default()
        };
        let params = diff_params(Some(&ma), Some(&mb));
        assert_eq!(params.len(), 3);
        assert_eq!(params[0].label, "Model");
        assert!(params[0].same);
        assert_eq!(params[1].label, "Steps");
        assert!(!params[1].same);

        // diff_workflows: exact node.id match prevents inserted node from cascading
        let node = |id: &str, seed: &str| CompareWorkflowNode {
            id: id.into(),
            class_type: "KSampler".into(),
            title: "KSampler".into(),
            values: BTreeMap::from([("seed".into(), seed.into())]),
        };
        let wa = CompareWorkflowSummary {
            available: true,
            source: "prompt".into(),
            nodes: vec![node("10", "111")],
        };
        let wb = CompareWorkflowSummary {
            available: true,
            source: "prompt".into(),
            nodes: vec![node("99", "222"), node("10", "111")],
        };
        let wf = diff_workflows(Some(&wa), Some(&wb));
        assert!(wf.comparable);
        assert_eq!(wf.matched, 1);
        assert_eq!(wf.only_b.len(), 1);
        assert_eq!(wf.only_b[0].id, "99");
        assert!(wf.changed.is_empty());
        assert_eq!(count_workflow_diffs(&wf), 1);
    }

    #[gpui_kit::test]
    fn compare_state_delta_sync_unequal_panes_4up_diff_and_original_upgrade(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);

        let state = cx.update(|cx| cx.new(CompareState::new));
        let preview_a = generate_solid_render_image(64, 64, [10, 20, 30, 255]);
        let preview_b = generate_solid_render_image(64, 64, [40, 50, 60, 255]);
        let full_a = generate_solid_render_image(512, 512, [90, 90, 90, 255]);

        state.update(cx, |s, cx| {
            s.set_slot_count(4, cx);
            s.pane_stage_bounds[0] = Bounds::new(point(px(0.), px(0.)), size(px(400.), px(400.)));
            s.pane_stage_bounds[1] = Bounds::new(point(px(400.), px(0.)), size(px(800.), px(400.)));
            s.set_slot_data(
                0,
                Some(CompareSlotData {
                    path: "C:/a.png".into(),
                    preview_image: Some(preview_a),
                    natural_size: Some((1000, 1000)),
                    ..Default::default()
                }),
                cx,
            );
            s.set_slot_data(
                1,
                Some(CompareSlotData {
                    path: "C:/b.png".into(),
                    preview_image: Some(preview_b.clone()),
                    natural_size: Some((1000, 1000)),
                    ..Default::default()
                }),
                cx,
            );
            s.set_slot_data(
                2,
                Some(CompareSlotData {
                    path: "C:/c.png".into(),
                    ..Default::default()
                }),
                cx,
            );
            s.set_slot_data(
                3,
                Some(CompareSlotData {
                    path: "C:/d.png".into(),
                    ..Default::default()
                }),
                cx,
            );
        });

        // 4-up diffs C <-> D (most recent active slots ordered C < D)
        assert_eq!(state.read_with(cx, |s, _| s.diff_slot_pair()), (2, Some(3)));

        // Delta-normalized pan scales across unequal pane widths (400x400 -> fitted 400 vs 800x400 -> fitted 400)
        // Use 800x800 vs 400x400 so fitted sizes differ 2:1!
        state.update(cx, |s, cx| {
            s.pane_stage_bounds[1] = Bounds::new(point(px(400.), px(0.)), size(px(800.), px(800.)));
            s.apply_pane_pan(0, 20.0, 10.0, cx);
        });
        state.read_with(cx, |s, _| {
            assert!((s.transforms[0].x - 20.0).abs() < 1e-3);
            assert!((s.transforms[1].x - 40.0).abs() < 1e-3);
            assert!((s.transforms[1].y - 20.0).abs() < 1e-3);
        });

        // Zoom in requests original on slots > 1.0 lacking full_image, then zoom out drops full_image
        let need = state.update(cx, |s, cx| {
            s.apply_pane_zoom(0, point(px(200.), px(200.)), 120.0, cx)
        });
        assert!(need.contains(&0));
        state.update(cx, |s, cx| {
            s.set_pane_full_image(0, "C:/a.png", full_a.clone(), 512, 512, cx);
        });
        assert!(state.read_with(cx, |s, _| s.slots[0].as_ref().unwrap().full_image.is_some()));

        let _ = state.update(cx, |s, cx| {
            s.apply_pane_zoom(0, point(px(200.), px(200.)), -120.0, cx)
        });
        assert!(state.read_with(cx, |s, _| s.slots[0].as_ref().unwrap().full_image.is_none()));
        assert_eq!(state.read_with(cx, |s, _| s.pending_drops.len()), 1);

        // Render interactive ComparePaneElement in VisualTestContext
        struct CompareTestView {
            state: Entity<CompareState>,
        }
        impl Render for CompareTestView {
            fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .flex()
                    .size_full()
                    .child(ComparePaneElement::new("cmp-0", 0, self.state.clone()))
                    .child(ComparePaneElement::new("cmp-1", 1, self.state.clone()))
            }
        }

        let wh = cx.open_window(size(px(800.), px(400.)), {
            let state = state.clone();
            move |_, _| CompareTestView { state }
        });
        let mut vcx = VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();
        vcx.update(|window, _| {
            assert!(window.has_image_atlas_entry(&preview_b));
        });
    }

    #[gpui_kit::test]
    fn compare_diff_panel_enhanced_tab_diffs_both_sides_and_renders_without_entity_churn(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let state = cx.update(|cx| cx.new(CompareState::new));

        state.update(cx, |s, cx| {
            s.set_slot_data(
                0,
                Some(CompareSlotData {
                    path: "C:/a.png".into(),
                    meta: Some(CompareImageMeta {
                        prompt: Some("1girl, blue_eyes".into()),
                        enhanced_prompt: Some("1girl, blue_eyes, silver_hair\n\nSoft daylight.".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                cx,
            );
            s.set_slot_data(
                1,
                Some(CompareSlotData {
                    path: "C:/b.png".into(),
                    meta: Some(CompareImageMeta {
                        prompt: Some("1girl, red_eyes".into()),
                        enhanced_prompt: Some("1girl, red_eyes, golden_crown\n\nWarm twilight.".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                cx,
            );
            s.set_diff_tab(CompareDiffTab::Enhanced, cx);
        });

        let (text_a, text_b, id_a, id_b) = state.read_with(cx, |s, cx| {
            (
                s.diff_text_a.read(cx).text().to_string(),
                s.diff_text_b.read(cx).text().to_string(),
                s.diff_text_a.entity_id(),
                s.diff_text_b.entity_id(),
            )
        });
        assert!(text_a.contains("blue_eyes"), "expected cross-side unique A tag in {text_a:?}");
        assert!(text_a.contains("silver_hair"), "expected per-side added A tag in {text_a:?}");
        assert!(text_a.contains("Soft daylight."), "expected prose A in {text_a:?}");
        assert!(text_b.contains("red_eyes"), "expected cross-side unique B tag in {text_b:?}");
        assert!(text_b.contains("golden_crown"), "expected per-side added B tag in {text_b:?}");
        assert!(text_b.contains("Warm twilight."), "expected prose B in {text_b:?}");

        struct DiffPanelTestView {
            state: Entity<CompareState>,
        }
        impl Render for DiffPanelTestView {
            fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .child(render_compare_diff_panel(&self.state, cx))
            }
        }

        let wh = cx.open_window(size(px(800.), px(400.)), {
            let state = state.clone();
            move |_, _| DiffPanelTestView { state }
        });
        let mut vcx = VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();

        // Trigger multiple re-renders and verify diff_text_a / diff_text_b keep identical entity IDs
        for _ in 0..3 {
            wh.update(&mut vcx, |_, window, cx| {
                window.refresh();
                cx.notify();
            })
            .expect("refresh diff panel");
            vcx.run_until_parked();
        }
        state.read_with(&vcx, |s, _| {
            assert_eq!(s.diff_text_a.entity_id(), id_a);
            assert_eq!(s.diff_text_b.entity_id(), id_b);
        });
    }
}
