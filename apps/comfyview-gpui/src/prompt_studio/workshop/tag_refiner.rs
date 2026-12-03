use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use comfy_core::paths::normalize_path;
use comfy_core::settings::WorkshopFilter;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, rgba, uniform_list, AnyElement, App, AppContext as _, Context, Entity,
    FocusHandle, Focusable, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement as _, Styled, Subscription, Window,
};
use prompt_engine::tagdict::{self, normalize_tag, TagFacts};
use prompt_engine::workshop::utils::split_prompt_tags;

use super::model::{
    category_label, format_post_count, now_unix_ms, tag_exclusion_reason, TagExclusionReason,
    TagRefinerBucket,
};
use crate::startup::CoreServices;
use crate::theme;
use crate::views::{ActionSink, ShellViewAction};

// ---------------------------------------------------------------------------
// TagRefinerController (`TagRefinerModal`)
// ---------------------------------------------------------------------------

pub type TagRefinerCallback = Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>;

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
    pub(super) editing_partial_tag: Option<(String, String)>, // (tag, old_stem)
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
