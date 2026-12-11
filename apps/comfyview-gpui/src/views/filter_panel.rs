//! Filter & search panel (`FTS5`/`LIKE` search, 300ms debounced `suggest_tags`,
//! `Model`/`Sampler` `Select<SearchableVec<...>>`, `SortMethod`, `Recursive`,
//! `Search Library Folders`, `Save N Results`, match count + `Clear`).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Icon, IconName, IndexPath, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::{
    div, rgb, rgba, App, AsyncApp, Context, Entity, Focusable as _, InteractiveElement,
    KeyDownEvent, ParentElement, SharedString, StatefulInteractiveElement, Styled, Subscription,
    Task, Window,
};

use comfy_core::db::DbState;
use comfy_core::file_ops::{move_files_to_folder, MoveBatchResult};
use comfy_core::scanner::suggest_tags;

use crate::theme::{
    ACCENT_BLUE_TEXT, BORDER_DEFAULT, BORDER_SUBTLE, SOLID_ACTIVE, SOLID_BASE, SOLID_PANEL,
    TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, TINT_INFO,
};
use crate::views::{ActionSink, SearchFilterState, ShellViewAction, SortMethod};

const TAG_SUGGEST_DEBOUNCE_MS: u64 = 300;
const TAG_SUGGEST_MIN_CHARS: usize = 2;

/// Select option for `Model` and `Sampler` dropdowns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterSelectOption {
    pub value: String,
    pub label: SharedString,
}

impl SelectItem for FilterSelectOption {
    type Value = String;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

/// Select option for [`SortMethod`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortSelectOption {
    pub value: SortMethod,
    pub label: SharedString,
}

impl SelectItem for SortSelectOption {
    type Value = SortMethod;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

/// Extract the trimmed final comma-separated segment from `query`.
pub fn extract_current_tag_segment(query: &str) -> &str {
    query.rsplit(',').next().map(str::trim).unwrap_or("")
}

/// Return `Some(segment)` when the current comma-separated query segment has `>= 2` characters,
/// matching `Sidebar.tsx:126-131` autocomplete threshold (stripping an optional leading `-`/`+`
/// polarity prefix so `-mon` still autocompletes `monochrome`).
pub fn should_request_tag_suggestions(query: &str) -> Option<String> {
    let raw_seg = extract_current_tag_segment(query);
    let seg = raw_seg
        .strip_prefix('-')
        .or_else(|| raw_seg.strip_prefix('+'))
        .map(str::trim)
        .unwrap_or(raw_seg);
    if seg.chars().count() >= TAG_SUGGEST_MIN_CHARS {
        Some(seg.to_string())
    } else {
        None
    }
}

/// Replace the active (last) comma-separated segment with `suggestion` and append `", "`
/// matching `Sidebar.tsx:146-152` (preserving any leading `-` exclusion prefix on that segment).
pub fn apply_tag_suggestion(query: &str, suggestion: &str) -> String {
    let mut parts: Vec<String> = query.split(',').map(|s| s.to_string()).collect();
    if parts.is_empty() {
        return format!("{}, ", suggestion.trim());
    }
    let last_ix = parts.len() - 1;
    let keep_minus = parts[last_ix].trim_start().starts_with('-');
    let clean = suggestion.trim();
    let formatted = if keep_minus {
        format!("-{clean}")
    } else {
        clean.to_string()
    };
    parts[last_ix] = if last_ix > 0 {
        format!(" {formatted}")
    } else {
        formatted
    };
    let joined = parts.join(",");
    format!("{}, ", joined.trim_start())
}

fn normalized_tag_key(tag: &str) -> String {
    tag.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn parse_query_token(raw: &str) -> Option<(bool, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('-') {
        let bare = rest.trim();
        if bare.is_empty() {
            None
        } else {
            Some((true, bare.to_string()))
        }
    } else {
        let bare = trimmed
            .strip_prefix('+')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(trimmed);
        Some((false, bare.to_string()))
    }
}

/// Inspect whether `tag` is currently included (`Some(false)`) or excluded (`Some(true)`)
/// in a comma-separated search `query`.
pub fn query_tag_polarity(query: &str, tag: &str) -> Option<bool> {
    let target_key = normalized_tag_key(
        tag.trim()
            .strip_prefix('-')
            .or_else(|| tag.trim().strip_prefix('+'))
            .unwrap_or(tag.trim()),
    );
    if target_key.is_empty() {
        return None;
    }
    let mut found = None;
    for raw in query.split(',') {
        if let Some((is_excluded, bare)) = parse_query_token(raw) {
            if normalized_tag_key(&bare) == target_key {
                found = Some(is_excluded);
            }
        }
    }
    found
}

/// Toggle `tag` inside comma-separated search `query`:
/// - If already present with the same `exclude` polarity -> remove it.
/// - If present with the opposite polarity -> flip it in-place (`tag` <-> `-tag`).
/// - Otherwise -> append `tag` (or `-tag` when `exclude` is true).
pub fn toggle_query_tag(query: &str, tag: &str, exclude: bool) -> String {
    let clean_tag = tag
        .trim()
        .strip_prefix('-')
        .or_else(|| tag.trim().strip_prefix('+'))
        .map(str::trim)
        .unwrap_or_else(|| tag.trim());
    let target_key = normalized_tag_key(clean_tag);
    if target_key.is_empty() {
        return query.trim().to_string();
    }

    let mut out: Vec<String> = Vec::new();
    let mut matched = false;
    for raw in query.split(',') {
        let Some((is_excluded, bare)) = parse_query_token(raw) else {
            continue;
        };
        if normalized_tag_key(&bare) == target_key {
            if !matched {
                matched = true;
                if is_excluded != exclude {
                    if exclude {
                        out.push(format!("-{clean_tag}"));
                    } else {
                        out.push(clean_tag.to_string());
                    }
                }
            }
            continue;
        }
        if is_excluded {
            out.push(format!("-{bare}"));
        } else {
            out.push(bare);
        }
    }
    if !matched {
        if exclude {
            out.push(format!("-{clean_tag}"));
        } else {
            out.push(clean_tag.to_string());
        }
    }
    out.join(", ")
}

/// Partition comma-separated query terms into FTS5 (`>= 3` chars) and SQL `LIKE` (`< 3` chars)
/// buckets, mirroring `comfy_core::db` search dispatch.
pub fn split_search_terms(query: &str) -> (Vec<String>, Vec<String>) {
    let mut fts_terms = Vec::new();
    let mut like_terms = Vec::new();
    for raw in query.split(',') {
        let term = raw.trim();
        if term.is_empty() {
            continue;
        }
        if term.chars().count() >= 3 {
            fts_terms.push(term.to_string());
        } else {
            like_terms.push(term.to_string());
        }
    }
    (fts_terms, like_terms)
}

pub use crate::views::sanitize_search_folder_name;

/// Query tag autocomplete suggestions synchronously from `DbState`.
pub fn fetch_tag_suggestions_sync(
    db: &DbState,
    folder: &str,
    recursive: bool,
    prefix: &str,
) -> Result<Vec<(String, usize)>, String> {
    let trimmed = prefix.trim();
    if trimmed.chars().count() < TAG_SUGGEST_MIN_CHARS {
        return Ok(Vec::new());
    }
    suggest_tags(db, folder, recursive, &trimmed.to_lowercase())
}

/// Move search result paths into `<dest_root>/<sanitized_query>` via `comfy_core::file_ops`.
pub fn save_search_results_to_folder(
    db: &DbState,
    dest_root: &Path,
    paths: &[String],
    query: &str,
) -> Result<MoveBatchResult, String> {
    let folder_name = sanitize_search_folder_name(query);
    move_files_to_folder(db, dest_root, paths, &folder_name)
}

fn build_model_options(models: &[String]) -> Vec<FilterSelectOption> {
    let mut out = Vec::with_capacity(models.len() + 1);
    out.push(FilterSelectOption {
        value: String::new(),
        label: SharedString::from("All Models"),
    });
    for m in models {
        out.push(FilterSelectOption {
            value: m.clone(),
            label: SharedString::from(m.clone()),
        });
    }
    out
}

fn build_sampler_options(samplers: &[String]) -> Vec<FilterSelectOption> {
    let mut out = Vec::with_capacity(samplers.len() + 1);
    out.push(FilterSelectOption {
        value: String::new(),
        label: SharedString::from("All Samplers"),
    });
    for s in samplers {
        out.push(FilterSelectOption {
            value: s.clone(),
            label: SharedString::from(s.clone()),
        });
    }
    out
}

fn build_sort_options() -> Vec<SortSelectOption> {
    SortMethod::ALL
        .iter()
        .map(|&m| SortSelectOption {
            value: m,
            label: SharedString::from(m.label()),
        })
        .collect()
}

/// Interactive state and renderer for the sidebar Search & Filter panel.
pub struct FilterPanelState {
    pub search_input: Entity<InputState>,
    pub model_select: Entity<SelectState<SearchableVec<FilterSelectOption>>>,
    pub sampler_select: Entity<SelectState<SearchableVec<FilterSelectOption>>>,
    pub sort_select: Entity<SelectState<SearchableVec<SortSelectOption>>>,
    pub filter: SearchFilterState,
    pub suggestion_counts: Vec<(String, usize)>,
    pub sort_method: SortMethod,
    pub recursive: bool,
    pub is_searching: bool,
    pub executed_query: String,
    pub match_count: usize,
    pub filters_expanded: bool,
    folder_path: Option<String>,
    db: Option<Arc<DbState>>,
    debounce_seq: u64,
    _debounce_task: Option<Task<()>>,
    on_action: ActionSink,
    _subscriptions: Vec<Subscription>,
}

impl FilterPanelState {
    pub fn new(on_action: ActionSink, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter prompt... (/)"));
        let model_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(build_model_options(&[])),
                Some(IndexPath::default()),
                window,
                cx,
            )
            .searchable(true)
        });
        let sampler_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(build_sampler_options(&[])),
                Some(IndexPath::default()),
                window,
                cx,
            )
            .searchable(true)
        });
        let sort_opts = build_sort_options();
        let default_sort_ix = sort_opts
            .iter()
            .position(|o| o.value == SortMethod::NameAsc)
            .unwrap_or(0);
        let sort_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(sort_opts),
                Some(IndexPath::default().row(default_sort_ix)),
                window,
                cx,
            )
        });

        let sub_input = cx.subscribe_in(
            &search_input,
            window,
            |this: &mut Self, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let val = input.read(cx).value().to_string();
                    this.on_query_changed(val, window, cx);
                }
                InputEvent::PressEnter { .. } => {
                    this.on_press_enter(window, cx);
                }
                InputEvent::Blur => {
                    this.filter.suggestions_open = false;
                    cx.notify();
                }
                InputEvent::Focus => {
                    if !this.suggestion_counts.is_empty() {
                        this.filter.suggestions_open = true;
                        cx.notify();
                    }
                }
            },
        );

        let sub_model = cx.subscribe_in(
            &model_select,
            window,
            |this: &mut Self,
             _,
             event: &SelectEvent<SearchableVec<FilterSelectOption>>,
             window,
             cx| {
                let SelectEvent::Confirm(val) = event;
                this.filter.selected_model = val.clone().unwrap_or_default();
                this.emit_apply_search(window, cx);
                cx.notify();
            },
        );

        let sub_sampler = cx.subscribe_in(
            &sampler_select,
            window,
            |this: &mut Self,
             _,
             event: &SelectEvent<SearchableVec<FilterSelectOption>>,
             window,
             cx| {
                let SelectEvent::Confirm(val) = event;
                this.filter.selected_sampler = val.clone().unwrap_or_default();
                this.emit_apply_search(window, cx);
                cx.notify();
            },
        );

        let sub_sort = cx.subscribe_in(
            &sort_select,
            window,
            |this: &mut Self,
             _,
             event: &SelectEvent<SearchableVec<SortSelectOption>>,
             window,
             cx| {
                let SelectEvent::Confirm(sort_opt) = event;
                if let Some(sort) = sort_opt {
                    this.sort_method = *sort;
                    this.emit_apply_search(window, cx);
                    cx.notify();
                }
            },
        );

        Self {
            search_input,
            model_select,
            sampler_select,
            sort_select,
            filter: SearchFilterState::default(),
            suggestion_counts: Vec::new(),
            sort_method: SortMethod::NameAsc,
            recursive: false,
            is_searching: false,
            executed_query: String::new(),
            match_count: 0,
            filters_expanded: true,
            folder_path: None,
            db: None,
            debounce_seq: 0,
            _debounce_task: None,
            on_action,
            _subscriptions: vec![sub_input, sub_model, sub_sampler, sub_sort],
        }
    }

    pub fn set_db(&mut self, db: Arc<DbState>) {
        self.db = Some(db);
    }

    pub fn focus_search(&self, window: &mut Window, cx: &mut App) {
        self.search_input
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
    }

    pub fn has_focused_input(&self, window: &Window, cx: &App) -> bool {
        self.search_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    }

    pub fn has_open_dropdown(&self, _cx: &App) -> bool {
        self.filter.suggestions_open && !self.suggestion_counts.is_empty()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sync_from_state(
        &mut self,
        folder_path: Option<String>,
        sort_method: SortMethod,
        recursive: bool,
        match_count: usize,
        is_searching: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.folder_path = folder_path;
        self.recursive = recursive;
        self.match_count = match_count;
        self.is_searching = is_searching;
        if self.sort_method != sort_method {
            self.sort_method = sort_method;
            self.sort_select.update(cx, |s, cx| {
                s.set_selected_value(&sort_method, window, cx);
            });
        }
        cx.notify();
    }

    pub fn set_filter_options(
        &mut self,
        models: Vec<String>,
        samplers: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filter.available_models = models.clone();
        self.filter.available_samplers = samplers.clone();
        let selected_model = self.filter.selected_model.clone();
        let selected_sampler = self.filter.selected_sampler.clone();
        self.model_select.update(cx, |s, cx| {
            s.set_items(SearchableVec::new(build_model_options(&models)), window, cx);
            s.set_selected_value(&selected_model, window, cx);
        });
        self.sampler_select.update(cx, |s, cx| {
            s.set_items(
                SearchableVec::new(build_sampler_options(&samplers)),
                window,
                cx,
            );
            s.set_selected_value(&selected_sampler, window, cx);
        });
        cx.notify();
    }

    pub fn set_suggestions(&mut self, suggestions: Vec<(String, usize)>, cx: &mut Context<Self>) {
        self.filter.suggestions = suggestions.iter().map(|(t, _)| t.clone()).collect();
        self.suggestion_counts = suggestions;
        self.filter.suggestion_index = 0;
        self.filter.suggestions_open = !self.suggestion_counts.is_empty();
        cx.notify();
    }

    fn on_query_changed(&mut self, val: String, window: &mut Window, cx: &mut Context<Self>) {
        let was_empty_clear = val.is_empty() && self.is_searching;
        self.filter.query = val.clone();
        if was_empty_clear {
            self.executed_query.clear();
            self.clear_suggestions(cx);
            let has_other_filters = !self.filter.selected_model.trim().is_empty()
                || !self.filter.selected_sampler.trim().is_empty()
                || self.filter.search_library_folders;
            if has_other_filters {
                self.emit_apply_search(window, cx);
            } else {
                self.is_searching = false;
                (self.on_action)(ShellViewAction::ClearSearchFilters, window, cx);
            }
            cx.notify();
            return;
        }

        let Some(prefix) = should_request_tag_suggestions(&val) else {
            self.debounce_seq = self.debounce_seq.wrapping_add(1);
            self._debounce_task = None;
            self.clear_suggestions(cx);
            cx.notify();
            return;
        };

        self.filter.suggestions_open = true;
        self.debounce_seq = self.debounce_seq.wrapping_add(1);
        let seq = self.debounce_seq;
        let db = self.db.clone();
        let folder = self.folder_path.clone();
        let recursive = self.recursive;
        let on_action = self.on_action.clone();

        if db.is_none() {
            on_action(
                ShellViewAction::RequestTagSuggestions(prefix.clone()),
                window,
                cx,
            );
        }

        self._debounce_task = Some(cx.spawn(async move |weak, async_cx: &mut AsyncApp| {
            async_cx
                .background_executor()
                .timer(Duration::from_millis(TAG_SUGGEST_DEBOUNCE_MS))
                .await;

            let hits = if let (Some(db_arc), Some(folder_str)) = (db, folder) {
                let prefix_bg = prefix.clone();
                async_cx
                    .background_executor()
                    .spawn(async move {
                        fetch_tag_suggestions_sync(&db_arc, &folder_str, recursive, &prefix_bg)
                            .unwrap_or_default()
                    })
                    .await
            } else {
                return;
            };

            let _ = weak.update(async_cx, |this, cx| {
                if this.debounce_seq == seq {
                    this.set_suggestions(hits, cx);
                }
            });
        }));
        cx.notify();
    }

    fn clear_suggestions(&mut self, cx: &mut Context<Self>) {
        self.suggestion_counts.clear();
        self.filter.suggestions.clear();
        self.filter.suggestion_index = 0;
        self.filter.suggestions_open = false;
        cx.notify();
    }

    fn apply_suggestion_at(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((tag, _)) = self.suggestion_counts.get(idx).cloned() else {
            return;
        };
        let next_query = apply_tag_suggestion(&self.filter.query, &tag);
        self.filter.query = next_query.clone();
        self.search_input.update(cx, |input, cx| {
            input.set_value(next_query, window, cx);
        });
        self.clear_suggestions(cx);
        self.focus_search(window, cx);
        cx.notify();
    }

    fn on_press_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.filter.suggestions_open && !self.suggestion_counts.is_empty() {
            let idx = self
                .filter
                .suggestion_index
                .min(self.suggestion_counts.len() - 1);
            self.apply_suggestion_at(idx, window, cx);
            return;
        }
        self.filter.suggestions_open = false;
        self.executed_query = self.filter.query.clone();
        self.emit_apply_search(window, cx);
        cx.notify();
    }

    /// Handle keyboard navigation (`Up`/`Down`/`Tab`/`Enter`/`Escape`) inside the search box.
    pub fn handle_search_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let has_suggestions = self.filter.suggestions_open && !self.suggestion_counts.is_empty();
        match key {
            "down" | "ArrowDown" if has_suggestions => {
                self.filter.suggestion_index =
                    (self.filter.suggestion_index + 1) % self.suggestion_counts.len();
                cx.notify();
                true
            }
            "up" | "ArrowUp" if has_suggestions => {
                if self.filter.suggestion_index == 0 {
                    self.filter.suggestion_index = self.suggestion_counts.len() - 1;
                } else {
                    self.filter.suggestion_index -= 1;
                }
                cx.notify();
                true
            }
            "tab" | "Tab" if has_suggestions => {
                let idx = self
                    .filter
                    .suggestion_index
                    .min(self.suggestion_counts.len() - 1);
                self.apply_suggestion_at(idx, window, cx);
                true
            }
            "enter" | "return" | "Enter" => {
                self.on_press_enter(window, cx);
                true
            }
            "escape" | "Escape" => {
                if has_suggestions {
                    self.filter.suggestions_open = false;
                    cx.notify();
                } else if !self.filter.query.is_empty() || self.is_searching {
                    self.clear_filters(window, cx);
                } else {
                    window.blur(cx);
                }
                true
            }
            _ => false,
        }
    }

    pub fn reset_model_sampler(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.selected_model.clear();
        self.filter.selected_sampler.clear();
        self.model_select.update(cx, |s, cx| {
            s.set_selected_value(&String::new(), window, cx);
        });
        self.sampler_select.update(cx, |s, cx| {
            s.set_selected_value(&String::new(), window, cx);
        });
        (self.on_action)(ShellViewAction::ResetFilterModelSampler, window, cx);
        self.emit_apply_search(window, cx);
        cx.notify();
    }

    /// Update the search input box from an external shell action (e.g., clicking a tag chip
    /// in the Inspector) without re-triggering autocomplete suggestions.
    pub fn set_query_external(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filter.query = query.clone();
        self.executed_query = query.clone();
        self.clear_suggestions(cx);
        self.search_input.update(cx, |input, cx| {
            input.set_value(query, window, cx);
        });
        cx.notify();
    }

    /// Clear filter inputs and local state without emitting `ClearSearchFilters`
    /// (safe to call from the shell's `ClearSearchFilters` handler without recursion).
    pub fn reset_ui_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.query.clear();
        self.executed_query.clear();
        self.filter.selected_model.clear();
        self.filter.selected_sampler.clear();
        self.filter.search_library_folders = false;
        self.is_searching = false;
        self.clear_suggestions(cx);
        self.search_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        self.model_select.update(cx, |s, cx| {
            s.set_selected_value(&String::new(), window, cx);
        });
        self.sampler_select.update(cx, |s, cx| {
            s.set_selected_value(&String::new(), window, cx);
        });
        cx.notify();
    }

    pub fn clear_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_ui_inputs(window, cx);
        (self.on_action)(ShellViewAction::ClearSearchFilters, window, cx);
    }

    fn emit_apply_search(&self, window: &mut Window, cx: &mut App) {
        (self.on_action)(
            ShellViewAction::ApplySearch {
                query: self.filter.query.clone(),
                model: self.filter.selected_model.clone(),
                sampler: self.filter.selected_sampler.clone(),
                sort_method: self.sort_method,
                recursive: self.recursive,
                search_library_folders: self.filter.search_library_folders,
            },
            window,
            cx,
        );
    }

    pub fn render_panel(
        &mut self,
        folder_path: Option<&str>,
        image_paths_count: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        self.folder_path = folder_path.map(str::to_string);
        self.match_count = image_paths_count;

        let has_active_filters = !self.filter.query.trim().is_empty()
            || !self.filter.selected_model.is_empty()
            || !self.filter.selected_sampler.is_empty()
            || self.filter.search_library_folders
            || self.is_searching;

        let effective_query = if !self.executed_query.trim().is_empty() {
            self.executed_query.trim()
        } else {
            self.filter.query.trim()
        };
        let can_save_results = self.is_searching
            && image_paths_count > 0
            && folder_path.is_some()
            && !effective_query.is_empty();
        let save_dest_name = sanitize_search_folder_name(effective_query);

        let search_row = div()
            .relative()
            .flex()
            .flex_col()
            .gap_1()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.handle_search_key(event.keystroke.key.as_str(), window, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.search_input)
                                .small()
                                .prefix(Icon::new(IconName::Search))
                                .cleanable(true),
                        ),
                    )
                    .when(has_active_filters, |el| {
                        el.child(
                            Button::new("filter-clear-all")
                                .xsmall()
                                .ghost()
                                .label("Clear")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.clear_filters(window, cx);
                                })),
                        )
                    }),
            )
            .when(
                self.filter.suggestions_open && !self.suggestion_counts.is_empty(),
                |el| {
                    let mut list = div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .rounded_md()
                        .bg(rgb(SOLID_ACTIVE))
                        .border_1()
                        .border_color(rgba(BORDER_DEFAULT))
                        .overflow_hidden();

                    for (ix, (tag, count)) in self.suggestion_counts.iter().enumerate() {
                        let is_active = ix == self.filter.suggestion_index;
                        let tag_label = tag.clone();
                        let count_label = count.to_string();
                        list = list.child(
                            div()
                                .id(("tag-suggest", ix))
                                .px_2()
                                .py_1()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .cursor_pointer()
                                .bg(if is_active {
                                    rgb(TINT_INFO)
                                } else {
                                    rgb(SOLID_ACTIVE)
                                })
                                .hover(|s| s.bg(rgb(TINT_INFO)))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.apply_suggestion_at(ix, window, cx);
                                }))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(if is_active {
                                            rgb(ACCENT_BLUE_TEXT)
                                        } else {
                                            rgb(TEXT_PRIMARY)
                                        })
                                        .child(SharedString::from(tag_label)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(rgb(SOLID_PANEL))
                                        .text_color(rgb(TEXT_SECONDARY))
                                        .child(SharedString::from(count_label)),
                                ),
                        );
                    }
                    el.child(list)
                },
            );

        let toggles_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                Checkbox::new("filter-search-library")
                    .xsmall()
                    .checked(self.filter.search_library_folders)
                    .label("Search Library Folders")
                    .on_change(cx.listener(|this, checked, window, cx| {
                        this.filter.search_library_folders = *checked;
                        this.emit_apply_search(window, cx);
                        cx.notify();
                    })),
            )
            .child(
                Switch::new("filter-recursive")
                    .xsmall()
                    .checked(self.recursive)
                    .label("Recursive")
                    .on_change(cx.listener(|this, checked, window, cx| {
                        this.recursive = *checked;
                        this.emit_apply_search(window, cx);
                        cx.notify();
                    })),
            );

        let select_grid = div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT_MUTED))
                            .child("Model & Sampler"),
                    )
                    .when(
                        !self.filter.selected_model.is_empty()
                            || !self.filter.selected_sampler.is_empty(),
                        |el| {
                            el.child(
                                Button::new("filter-reset-model-sampler")
                                    .xsmall()
                                    .ghost()
                                    .label("Reset")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.reset_model_sampler(window, cx);
                                    })),
                            )
                        },
                    ),
            )
            .child(
                Select::new(&self.model_select)
                    .xsmall()
                    .placeholder("All Models")
                    .cleanable(true),
            )
            .child(
                Select::new(&self.sampler_select)
                    .xsmall()
                    .placeholder("All Samplers")
                    .cleanable(true),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child("Sort"))
                    .child(
                        div()
                            .flex_1()
                            .child(Select::new(&self.sort_select).xsmall()),
                    ),
            );

        let status_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .pt_1()
            .child(
                div()
                    .text_xs()
                    .text_color(if self.is_searching {
                        rgb(ACCENT_BLUE_TEXT)
                    } else {
                        rgb(TEXT_SECONDARY)
                    })
                    .child(SharedString::from(if self.is_searching {
                        format!("{image_paths_count} matches")
                    } else {
                        format!("{image_paths_count} images")
                    })),
            )
            .when(can_save_results, |el| {
                let dest = save_dest_name.clone();
                let label = format!("Save {image_paths_count} Results");
                let tip = format!("Move matches to /{dest}");
                el.child(
                    Button::new("filter-save-results")
                        .xsmall()
                        .primary()
                        .icon(Icon::new(IconName::Folder))
                        .label(label)
                        .tooltip(tip)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            (this.on_action)(
                                ShellViewAction::ConfirmSaveSearchResults {
                                    dest_folder_name: dest.clone(),
                                },
                                window,
                                cx,
                            );
                        })),
                )
            });

        div()
            .w_full()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .bg(rgb(SOLID_PANEL))
            .border_b_1()
            .border_color(rgba(BORDER_SUBTLE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::BOLD)
                            .text_color(rgb(TEXT_SECONDARY))
                            .child("SEARCH & FILTERS"),
                    )
                    .child(
                        Button::new("filter-toggle-collapse")
                            .xsmall()
                            .ghost()
                            .icon(Icon::new(if self.filters_expanded {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            }))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.filters_expanded = !this.filters_expanded;
                                cx.notify();
                            })),
                    ),
            )
            .child(search_row)
            .when(self.filters_expanded, |el| {
                el.child(toggles_row).child(select_grid).child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Button::new("filter-apply-search")
                                .xsmall()
                                .primary()
                                .label("Search")
                                .disabled(
                                    folder_path.is_none() && !self.filter.search_library_folders,
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.executed_query = this.filter.query.clone();
                                    this.emit_apply_search(window, cx);
                                })),
                        )
                        .child(
                            div()
                                .text_xs()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(SOLID_BASE))
                                .border_1()
                                .border_color(rgba(BORDER_SUBTLE))
                                .text_color(rgb(TEXT_MUTED))
                                .child(SharedString::from(format!(
                                    "FTS/LIKE: {}+{}",
                                    split_search_terms(&self.filter.query).0.len(),
                                    split_search_terms(&self.filter.query).1.len()
                                ))),
                        ),
                )
            })
            .child(status_row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_filter_suggest_prefix_and_query_splitting() {
        assert_eq!(extract_current_tag_segment("1girl, solo, bl"), "bl");
        assert_eq!(should_request_tag_suggestions("1girl, b"), None);
        assert_eq!(
            should_request_tag_suggestions("1girl, bl"),
            Some("bl".to_string())
        );

        assert_eq!(apply_tag_suggestion("bl", "blue_eyes"), "blue_eyes, ");
        assert_eq!(
            apply_tag_suggestion("1girl, bl", "blue_eyes"),
            "1girl, blue_eyes, "
        );

        let (fts, like) = split_search_terms("1girl, 2, blue_eyes, x");
        assert_eq!(fts, vec!["1girl", "blue_eyes"]);
        assert_eq!(like, vec!["2", "x"]);

        assert_eq!(
            sanitize_search_folder_name("1girl, blue:eyes?"),
            "1girl,_blueeyes"
        );
        assert_eq!(sanitize_search_folder_name("..."), "filtered_results");
    }

    #[test]
    fn view_filter_suggest_tags_and_save_results_against_db() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("lib");
        std::fs::create_dir_all(&folder).unwrap();
        let img1_path = folder.join("a.png");
        let img2_path = folder.join("b.png");
        std::fs::write(&img1_path, b"png1").unwrap();
        std::fs::write(&img2_path, b"png2").unwrap();

        let db = DbState::open(temp.path()).unwrap();
        let norm_folder = comfy_core::normalize_folder_scope(&folder.to_string_lossy());
        let p1 = comfy_core::normalize_path(&img1_path.to_string_lossy());
        let p2 = comfy_core::normalize_path(&img2_path.to_string_lossy());
        let info1 = comfy_core::ImageInfo {
            path: p1.clone(),
            name: "a.png".into(),
            mtime: 100,
            size: 4,
        };
        let info2 = comfy_core::ImageInfo {
            path: p2.clone(),
            name: "b.png".into(),
            mtime: 200,
            size: 4,
        };
        let meta1 = comfy_core::ImageMetadata {
            prompt: Some("1girl, blue_eyes, starry_sky".into()),
            ..Default::default()
        };
        let meta2 = comfy_core::ImageMetadata {
            prompt: Some("1girl, blue_hair, blush".into()),
            ..Default::default()
        };
        db.write(|conn| {
            conn.insert_images_batch(vec![(&info1, meta1), (&info2, meta2)])
                .map_err(|e| e.to_string())
        })
        .unwrap();

        // < 2 chars returns empty without hitting DB
        assert!(fetch_tag_suggestions_sync(&db, &norm_folder, false, "b")
            .unwrap()
            .is_empty());

        // >= 2 chars returns matching tags case-insensitively
        let hits = fetch_tag_suggestions_sync(&db, &norm_folder, false, "BL").unwrap();
        let names: Vec<&str> = hits.iter().map(|(t, _)| t.as_str()).collect();
        assert!(names.contains(&"blue_eyes"));
        assert!(names.contains(&"blue_hair"));
        assert!(names.contains(&"blush"));

        // Save search results moves files into <folder>/<sanitized_query>
        let moved = save_search_results_to_folder(&db, &folder, &[p1], "blue:eyes?").unwrap();
        assert_eq!(moved.moved.len(), 1);
        assert!(folder.join("blueeyes").join("a.png").exists());
        assert!(!img1_path.exists());
    }

    #[gpui_kit::test]
    fn view_filter_clearing_query_preserves_selected_model_filter(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{
            div, px, size, AppContext as _, IntoElement, Render, Styled as _, VisualTestContext,
            WindowOptions,
        };
        use std::cell::RefCell;
        use std::rc::Rc;

        cx.update(gpui_kit::init);
        let actions: Rc<RefCell<Vec<ShellViewAction>>> = Rc::new(RefCell::new(Vec::new()));
        let actions_cap = Rc::clone(&actions);
        let sink: ActionSink = Rc::new(move |act, _, _| {
            actions_cap.borrow_mut().push(act);
        });

        struct Host {
            fp: Entity<FilterPanelState>,
        }
        impl Render for Host {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().size_full()
            }
        }

        let (wh, host) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(gpui_kit::WindowBounds::Windowed(
                            gpui_kit::Bounds::new(
                                gpui_kit::point(px(0.), px(0.)),
                                size(px(400.), px(400.)),
                            ),
                        )),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let fp = cx.new(|cx| FilterPanelState::new(sink.clone(), window, cx));
                        cx.new(|_| Host { fp })
                    },
                )
            })
            .unwrap();
        let fp = host.read_with(cx, |h, _| h.fp.clone());
        let mut vcx = VisualTestContext::from_window(wh, cx);

        // 1. When a model filter is active, clearing the query re-applies search keeping the model.
        vcx.update(|window, cx| {
            fp.update(cx, |this, cx| {
                this.is_searching = true;
                this.filter.selected_model = "sdxl.safetensors".to_string();
                this.on_query_changed(String::new(), window, cx);
            });
        });
        assert!(matches!(
            actions.borrow().last(),
            Some(ShellViewAction::ApplySearch { query, model, .. })
                if query.is_empty() && model == "sdxl.safetensors"
        ));

        // 2. When no other filters remain, clearing the query emits ClearSearchFilters.
        actions.borrow_mut().clear();
        vcx.update(|window, cx| {
            fp.update(cx, |this, cx| {
                this.is_searching = true;
                this.filter.selected_model.clear();
                this.filter.selected_sampler.clear();
                this.filter.search_library_folders = false;
                this.on_query_changed(String::new(), window, cx);
            });
        });
        assert!(matches!(
            actions.borrow().last(),
            Some(ShellViewAction::ClearSearchFilters)
        ));
    }

    #[test]
    fn toggle_query_tag_and_polarity_roundtrip_include_flip_exclude_remove() {
        assert_eq!(query_tag_polarity("", "1girl"), None);
        let q1 = toggle_query_tag("", "1girl", false);
        assert_eq!(q1, "1girl");
        assert_eq!(query_tag_polarity(&q1, "1girl"), Some(false));

        let q2 = toggle_query_tag(&q1, "monochrome", true);
        assert_eq!(q2, "1girl, -monochrome");
        assert_eq!(query_tag_polarity(&q2, "monochrome"), Some(true));

        // Flip `-monochrome` -> `monochrome`
        let q3 = toggle_query_tag(&q2, "monochrome", false);
        assert_eq!(q3, "1girl, monochrome");
        assert_eq!(query_tag_polarity(&q3, "monochrome"), Some(false));

        // Clicking active `1girl` toggles it off
        let q4 = toggle_query_tag(&q3, "1girl", false);
        assert_eq!(q4, "monochrome");

        // Clicking active `monochrome` removes the last tag
        let q5 = toggle_query_tag(&q4, "monochrome", false);
        assert_eq!(q5, "");

        // Autocomplete segment & suggestion preserve leading `-`
        assert_eq!(
            should_request_tag_suggestions("1girl, -mo").as_deref(),
            Some("mo")
        );
        assert_eq!(
            apply_tag_suggestion("1girl, -mo", "monochrome"),
            "1girl, -monochrome, "
        );
    }
}
