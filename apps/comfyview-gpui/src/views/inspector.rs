//! Right metadata inspector (`SelectableText` prompts/raw, `diff_enhancement`,
//! `Danbooru` search URL builder, `Similarity Search` `[2,3,5,7,10]`, hidden in
//! `Triage` and `Compare`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::{
    div, px, rgb, rgba, App, ClickEvent, Context, Entity, Focusable as _, MouseButton,
    MouseDownEvent, ParentElement, SharedString, Styled, Window,
};

use comfy_core::db::DbState;
use comfy_core::scanner::search_similar_impl;
use comfy_core::{is_prompt_syntax_token, split_prompt_tags};

use crate::selectable_text::{SelectableTextElement, SelectableTextState};
use crate::theme::{
    selectable_text_style_dark, ACCENT_AMBER_TEXT, ACCENT_BLUE, ACCENT_BLUE_TEXT,
    ACCENT_EMERALD_TEXT, ACCENT_GREEN, ACCENT_GREEN_TEXT, ACCENT_RED_TEXT, BORDER_DEFAULT,
    BORDER_SUBTLE, SOLID_BASE, SOLID_ELEMENT, SOLID_PANEL, TEXT_MUTED, TEXT_PRIMARY,
    TEXT_SECONDARY, TINT_DANGER, TINT_INFO, TINT_SUCCESS, TINT_WARN,
};
use crate::views::{ActionSink, ImageItemDto, ImageMetadataDto, ShellViewAction, ViewMode};

pub const SIMILARITY_TAG_COUNTS: [usize; 5] = [2, 3, 5, 7, 10];
const MAX_TAG_WORDS: usize = 6;

/// Right Inspector is shown ONLY in `Single` and `Batch` (hidden in `Triage` and `Compare`).
#[inline]
pub fn is_inspector_visible(mode: ViewMode) -> bool {
    matches!(mode, ViewMode::Single | ViewMode::Batch)
}

/// Output of [`diff_enhancement`] matching `src/components/compare/utils.ts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnhancementDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub prose: Vec<String>,
    pub input_count: usize,
    pub enhanced_count: usize,
    pub available: bool,
}

fn tag_key(tag: &str) -> String {
    tag.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn fragments_of(text: &str) -> Vec<String> {
    split_prompt_tags(text)
        .into_iter()
        .filter(|f| !is_prompt_syntax_token(f))
        .collect()
}

fn is_sentence_length(fragment: &str) -> bool {
    fragment.split_whitespace().count() > MAX_TAG_WORDS
}

fn has_sentence_cue(fragment: &str, idx: usize, all: &[String]) -> bool {
    let starts_upper = fragment
        .trim_start()
        .chars()
        .next()
        .is_some_and(|c| c.is_uppercase());
    let ends_punct = |s: &str| matches!(s.trim_end().chars().last(), Some('.' | '!' | '?'));
    starts_upper || ends_punct(fragment) || all[idx + 1..].iter().any(|f| ends_punct(f))
}

fn split_paragraphs_blank_lines(text: &str) -> Vec<String> {
    let mut paragraphs = Vec::new();
    let mut current = String::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            if !current.trim().is_empty() {
                paragraphs.push(current.trim().to_string());
                current.clear();
            }
        } else {
            if !current.is_empty() {
                current.push('\n');
            }
            current.push_str(line);
        }
    }
    if !current.trim().is_empty() {
        paragraphs.push(current.trim().to_string());
    }
    paragraphs
}

/// Split an enhanced prompt into booru tags and written enhancer prose (`compare/utils.ts`).
pub fn split_tags_from_prose(text: &str) -> (Vec<String>, Vec<String>) {
    let paragraphs = split_paragraphs_blank_lines(text);
    if paragraphs.len() > 1 {
        let mut tags = Vec::new();
        let mut prose = Vec::new();
        for paragraph in paragraphs {
            let fragments = fragments_of(&paragraph);
            if fragments.iter().any(|f| is_sentence_length(f)) {
                prose.extend(fragments);
            } else {
                tags.extend(fragments);
            }
        }
        return (tags, prose);
    }

    let fragments = fragments_of(text);
    let start = fragments
        .iter()
        .enumerate()
        .position(|(idx, f)| is_sentence_length(f) && has_sentence_cue(f, idx, &fragments));
    match start {
        None => (fragments, Vec::new()),
        Some(ix) => (fragments[..ix].to_vec(), fragments[ix..].to_vec()),
    }
}

/// Compute what a prompt enhancer added/dropped between `prompt` and `enhanced_prompt`.
pub fn diff_enhancement(prompt: Option<&str>, enhanced: Option<&str>) -> EnhancementDiff {
    let Some(enh) = enhanced.filter(|s| !s.trim().is_empty()) else {
        return EnhancementDiff::default();
    };

    type CollectedContent = (Vec<(String, String)>, HashMap<String, String>, Vec<String>);
    let collect_content = |src: Option<&str>| -> CollectedContent {
        let (tags, prose) = split_tags_from_prose(src.unwrap_or(""));
        let mut ordered = Vec::new();
        let mut map = HashMap::new();
        for tag in tags {
            let key = tag_key(&tag);
            if !key.is_empty() && !map.contains_key(&key) {
                map.insert(key.clone(), tag.clone());
                ordered.push((key, tag));
            }
        }
        (ordered, map, prose)
    };

    let (in_list, in_map, in_prose) = collect_content(prompt);
    let (out_list, out_map, out_prose) = collect_content(Some(enh));

    let added = out_list
        .into_iter()
        .filter(|(k, _)| !in_map.contains_key(k))
        .map(|(_, t)| t)
        .collect();
    let removed = in_list
        .into_iter()
        .filter(|(k, _)| !out_map.contains_key(k))
        .map(|(_, t)| t)
        .collect();
    let in_prose_set: HashSet<String> = in_prose.into_iter().collect();
    let prose = out_prose
        .into_iter()
        .filter(|line| !in_prose_set.contains(line))
        .collect();

    EnhancementDiff {
        added,
        removed,
        prose,
        input_count: in_map.len(),
        enhanced_count: out_map.len(),
        available: true,
    }
}

/// Format a Danbooru tag-search URL from up to 2 rarest non-syntax tags (`Inspector.tsx:45-83`).
pub fn build_danbooru_url(tags: &[String]) -> Option<String> {
    let formatted: Vec<String> = tags
        .iter()
        .filter(|t| !is_prompt_syntax_token(t))
        .map(|t| {
            t.replace('\\', "")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join("_")
        })
        .filter(|t| !t.is_empty())
        .take(2)
        .collect();

    if formatted.is_empty() {
        None
    } else {
        Some(format!(
            "https://danbooru.donmai.us/posts?tags={}",
            formatted.join("+")
        ))
    }
}

/// Query up to 2 rarest non-syntax tags for `current_image_path` via `comfy_core::scanner::search_similar_impl`.
pub fn find_danbooru_tags_from_db(
    db: &DbState,
    auth_folders: &[String],
    current_image_path: &str,
    active_folder: Option<&str>,
) -> Result<Vec<String>, String> {
    let res = search_similar_impl(
        db,
        auth_folders,
        current_image_path,
        2,
        active_folder,
        true,
        |tags| tags,
    )?;
    Ok(res.matched_tags)
}

/// Open an `http(s)://` URL in the user's default browser without blocking the UI thread.
pub fn open_external_url(url: &str) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("Refusing to open non-HTTP URL".to_string());
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn()
            .map_err(|e| format!("Failed to open URL: {e}"))?;
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map_err(|e| format!("Failed to open URL: {e}"))?;
        Ok(())
    }
}

pub fn format_file_size(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".to_string();
    }
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if (bytes as f64) >= MB {
        format!("{:.2} MB", bytes as f64 / MB)
    } else if (bytes as f64) >= KB {
        format!("{:.1} KB", bytes as f64 / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Persistent Inspector state owning the 3 [`SelectableTextState`] blocks (`positive_text`,
/// `negative_text`, `raw_text`) and Similarity Search / Danbooru controls.
pub struct InspectorPanel {
    pub positive_text: Entity<SelectableTextState>,
    pub negative_text: Entity<SelectableTextState>,
    pub raw_text: Entity<SelectableTextState>,
    pub similarity_active: bool,
    pub similarity_num_tags: usize,
    pub similarity_tags: Vec<String>,
    pub search_library_folders: bool,
    pub authorized_folders: Vec<String>,
    pub collapsed: bool,
    pub prompt_chips_mode: bool,
    pub active_search_query: String,
    last_synced_key: String,
    raw_expanded: bool,
    db: Option<Arc<DbState>>,
    on_action: ActionSink,
}

impl InspectorPanel {
    pub fn new(on_action: ActionSink, cx: &mut Context<Self>) -> Self {
        let style = selectable_text_style_dark();
        let positive_text = cx.new(|cx| SelectableTextState::new("", cx).with_style(style.clone()));
        let negative_text = cx.new(|cx| SelectableTextState::new("", cx).with_style(style.clone()));
        let raw_text = cx.new(|cx| SelectableTextState::new("", cx).with_style(style));

        Self {
            positive_text,
            negative_text,
            raw_text,
            similarity_active: false,
            similarity_num_tags: 2,
            similarity_tags: Vec::new(),
            search_library_folders: false,
            authorized_folders: Vec::new(),
            collapsed: false,
            prompt_chips_mode: false,
            active_search_query: String::new(),
            last_synced_key: String::new(),
            raw_expanded: false,
            db: None,
            on_action,
        }
    }

    /// Expose all 3 `SelectableTextState` entities so Wave 3 `ComfyShellApp::custom_input_focus_and_ime`
    /// prevents single-key shortcuts from firing while selecting prompt/raw text.
    pub fn selectable_states(&self) -> [&Entity<SelectableTextState>; 3] {
        [&self.positive_text, &self.negative_text, &self.raw_text]
    }

    pub fn has_focused_selectable_text(&self, window: &Window, cx: &App) -> bool {
        self.selectable_states()
            .iter()
            .any(|ent| ent.read(cx).focus_handle(cx).is_focused(window))
    }

    pub fn set_db(&mut self, db: Arc<DbState>) {
        self.db = Some(db);
    }

    pub fn sync_metadata(
        &mut self,
        item: Option<&ImageItemDto>,
        meta: Option<&ImageMetadataDto>,
        authorized_folders: Vec<String>,
        search_library_folders: bool,
        cx: &mut Context<Self>,
    ) {
        self.authorized_folders = authorized_folders;
        self.search_library_folders = search_library_folders;

        let path_key = item
            .map(|i| format!("{}|{}", i.path, i.mtime))
            .unwrap_or_default();
        let pos = meta.and_then(|m| m.prompt.as_deref()).unwrap_or("");
        let neg = meta
            .and_then(|m| m.negative_prompt.as_deref())
            .unwrap_or("");
        let raw = meta.map(|m| m.raw.as_str()).unwrap_or("");
        let full_key = format!("{path_key}|{}|{}|{}", pos.len(), neg.len(), raw.len());

        if full_key != self.last_synced_key {
            self.last_synced_key = full_key;
            self.positive_text
                .update(cx, |s, cx| s.set_text(pos.to_string(), cx));
            self.negative_text
                .update(cx, |s, cx| s.set_text(neg.to_string(), cx));
            self.raw_text
                .update(cx, |s, cx| s.set_text(raw.to_string(), cx));
            cx.notify();
        }
    }

    pub fn set_similarity_state(
        &mut self,
        active: bool,
        num_tags: usize,
        tags: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.similarity_active = active;
        self.similarity_num_tags = num_tags;
        self.similarity_tags = tags;
        cx.notify();
    }

    pub fn set_active_search_query(&mut self, query: String, cx: &mut Context<Self>) {
        if self.active_search_query != query {
            self.active_search_query = query;
            cx.notify();
        }
    }

    fn trigger_danbooru_search(
        &self,
        image: Option<&ImageItemDto>,
        meta: Option<&ImageMetadataDto>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.similarity_active {
            if let Some(url) = build_danbooru_url(&self.similarity_tags) {
                (self.on_action)(ShellViewAction::OpenExternalUrl(url), window, cx);
                return;
            }
        }
        if let (Some(db), Some(img)) = (self.db.as_ref(), image) {
            if !self.authorized_folders.is_empty() {
                if let Ok(tags) =
                    find_danbooru_tags_from_db(db, &self.authorized_folders, &img.path, None)
                {
                    if let Some(url) = build_danbooru_url(&tags) {
                        (self.on_action)(ShellViewAction::OpenExternalUrl(url), window, cx);
                        return;
                    }
                }
            }
        }
        if let Some(prompt) = meta.and_then(|m| m.prompt.as_deref()) {
            let tags = split_prompt_tags(prompt);
            if let Some(url) = build_danbooru_url(&tags) {
                (self.on_action)(ShellViewAction::OpenExternalUrl(url), window, cx);
                return;
            }
        }
        (self.on_action)(
            ShellViewAction::ShowToast {
                message: "No searchable tags found for Danbooru.".to_string(),
                level: crate::views::ToastLevel::Info,
            },
            window,
            cx,
        );
    }

    /// Render the Inspector only if `view_mode` shows it (`Single` | `Batch`) and it is not
    /// collapsed; returns `None` in `Triage`, `Compare`, or when collapsed via `Ctrl+I`.
    pub fn render_if_visible(
        &mut self,
        view_mode: ViewMode,
        image: Option<&ImageItemDto>,
        meta: Option<&ImageMetadataDto>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::Div> {
        if !is_inspector_visible(view_mode) || self.collapsed {
            return None;
        }
        Some(self.render_panel(image, meta, cx))
    }

    pub fn render_panel(
        &mut self,
        image: Option<&ImageItemDto>,
        meta: Option<&ImageMetadataDto>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let img_owned = image.cloned();
        let meta_owned = meta.cloned();
        let has_auth_folders = !self.authorized_folders.is_empty();
        let enhancement = diff_enhancement(
            meta.and_then(|m| m.prompt.as_deref()),
            meta.and_then(|m| m.enhanced_prompt.as_deref()),
        );

        let img_for_danbooru = img_owned.clone();
        let meta_for_danbooru = meta_owned.clone();
        let img_for_sim = img_owned.clone();

        let on_collapse = self.on_action.clone();
        let mut header_actions = div().flex().items_center().gap_1();
        if let Some(m) = meta_owned.clone() {
            let raw_copy = m.raw.clone();
            let on_copy_raw = self.on_action.clone();
            let img_d = img_for_danbooru.clone();
            let meta_d = meta_for_danbooru.clone();
            let img_s = img_for_sim.clone();
            let sim_active = self.similarity_active;
            let sim_n = self.similarity_num_tags;

            header_actions = header_actions
                .child(
                    Button::new("inspector-danbooru")
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(IconName::ExternalLink))
                        .tooltip("Search in Danbooru")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.trigger_danbooru_search(
                                img_d.as_ref(),
                                meta_d.as_ref(),
                                window,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("inspector-similarity-toggle")
                        .xsmall()
                        .with_variant(if sim_active {
                            gpui_kit::component::button::ButtonVariant::Primary
                        } else {
                            gpui_kit::component::button::ButtonVariant::Ghost
                        })
                        .icon(Icon::new(IconName::Search))
                        .tooltip(if sim_active {
                            "Clear Similarity Search"
                        } else {
                            "Find Similar Images"
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if sim_active {
                                this.set_similarity_state(false, sim_n, Vec::new(), cx);
                                (this.on_action)(ShellViewAction::ClearSearchFilters, window, cx);
                            } else if let Some(ref im) = img_s {
                                (this.on_action)(
                                    ShellViewAction::SimilaritySearch {
                                        path: im.path.clone(),
                                        num_tags: sim_n,
                                    },
                                    window,
                                    cx,
                                );
                            }
                        })),
                )
                .child(
                    Button::new("inspector-copy-raw-hdr")
                        .xsmall()
                        .ghost()
                        .label("Raw")
                        .tooltip("Copy raw metadata")
                        .on_click(move |_, window, cx| {
                            on_copy_raw(ShellViewAction::CopyText(raw_copy.clone()), window, cx);
                        }),
                );
        }

        header_actions = header_actions.child(
            div()
                .id("inspector-collapse-wrap")
                .debug_selector(|| "inspector-collapse-btn".to_string())
                .child(
                    Button::new("inspector-collapse-btn")
                        .xsmall()
                        .ghost()
                        .icon(Icon::new(IconName::ChevronRight))
                        .tooltip("Hide Inspector (Ctrl+I)")
                        .on_click(move |_, window, cx| {
                            on_collapse(ShellViewAction::ToggleInspector, window, cx);
                        }),
                ),
        );

        let header = div()
            .w_full()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(rgba(BORDER_SUBTLE))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_xs()
                    .font_weight(gpui_kit::FontWeight::BOLD)
                    .text_color(rgb(TEXT_PRIMARY))
                    .child("INSPECTOR"),
            )
            .child(header_actions);

        let mut body = div()
            .id("inspector-scroll-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_4();

        if let Some(m) = meta_owned.as_ref() {
            // 1. Prompt (SelectableText or clickable Tag Chips + Copy)
            if m.prompt.as_deref().is_some_and(|p| !p.is_empty()) {
                let prompt_copy = m.prompt.clone().unwrap_or_default();
                let on_copy_prompt = self.on_action.clone();
                let chips_mode = self.prompt_chips_mode;
                let prompt_tags = if chips_mode {
                    split_prompt_tags(&prompt_copy)
                } else {
                    Vec::new()
                };
                let prompt_body = if chips_mode && !prompt_tags.is_empty() {
                    let mut chips_wrap = div()
                        .id("inspector-prompt-chips")
                        .flex()
                        .flex_wrap()
                        .gap_1();
                    for (ix, tag) in prompt_tags.into_iter().enumerate() {
                        let polarity = crate::views::filter_panel::query_tag_polarity(
                            &self.active_search_query,
                            &tag,
                        );
                        let label = match polarity {
                            Some(true) => format!("−{tag}"),
                            _ => tag.clone(),
                        };
                        let tag_click = tag.clone();
                        let tag_copy = tag.clone();
                        let on_chip_click = self.on_action.clone();
                        let on_chip_copy = self.on_action.clone();
                        let chip = match polarity {
                            Some(false) => div()
                                .bg(rgb(TINT_INFO))
                                .border_color(rgb(ACCENT_BLUE))
                                .text_color(rgb(ACCENT_BLUE_TEXT)),
                            Some(true) => div()
                                .bg(rgb(TINT_DANGER))
                                .border_color(rgba(BORDER_DEFAULT))
                                .text_color(rgb(ACCENT_RED_TEXT)),
                            None => div()
                                .bg(rgb(SOLID_PANEL))
                                .border_color(rgba(BORDER_SUBTLE))
                                .text_color(rgb(TEXT_SECONDARY))
                                .hover(|s| s.bg(rgb(SOLID_ELEMENT)).text_color(rgb(TEXT_PRIMARY))),
                        };
                        chips_wrap = chips_wrap.child(
                            chip.id(("inspector-prompt-chip", ix))
                                .debug_selector(move || format!("inspector-prompt-chip-{ix}"))
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .border_1()
                                .cursor_pointer()
                                .text_xs()
                                .on_click(move |ev: &ClickEvent, window, cx| {
                                    let exclude = ev.modifiers().alt || ev.modifiers().shift;
                                    on_chip_click(
                                        ShellViewAction::ToggleSearchTag {
                                            tag: tag_click.clone(),
                                            exclude,
                                        },
                                        window,
                                        cx,
                                    );
                                })
                                .on_mouse_down(
                                    MouseButton::Right,
                                    move |_: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        on_chip_copy(
                                            ShellViewAction::CopyText(tag_copy.clone()),
                                            window,
                                            cx,
                                        );
                                    },
                                )
                                .child(SharedString::from(label)),
                        );
                    }
                    chips_wrap.into_any_element()
                } else {
                    SelectableTextElement::new(self.positive_text.clone())
                        .w_full()
                        .into_any_element()
                };
                body = body.child(
                    div()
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
                                        .font_weight(gpui_kit::FontWeight::BOLD)
                                        .text_color(rgb(ACCENT_BLUE_TEXT))
                                        .child("PROMPT"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            div()
                                                .id("inspector-prompt-chips-toggle-wrap")
                                                .debug_selector(|| {
                                                    "inspector-prompt-chips-toggle".to_string()
                                                })
                                                .child(
                                                    Button::new("inspector-prompt-chips-toggle")
                                                        .xsmall()
                                                        .ghost()
                                                        .when(chips_mode, |b| {
                                                            b.bg(rgb(TINT_INFO))
                                                                .border_1()
                                                                .border_color(rgb(ACCENT_BLUE))
                                                                .text_color(rgb(TEXT_PRIMARY))
                                                        })
                                                        .label("Chips")
                                                        .tooltip("Toggle clickable tag chips (Click: filter, Alt/Shift+Click: exclude, Right-click: copy)")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.prompt_chips_mode =
                                                                !this.prompt_chips_mode;
                                                            cx.notify();
                                                        })),
                                                ),
                                        )
                                        .child(
                                            Button::new("inspector-copy-prompt")
                                                .xsmall()
                                                .ghost()
                                                .icon(Icon::new(IconName::Copy))
                                                .label("Copy")
                                                .on_click(move |_, window, cx| {
                                                    on_copy_prompt(
                                                        ShellViewAction::CopyText(
                                                            prompt_copy.clone(),
                                                        ),
                                                        window,
                                                        cx,
                                                    );
                                                }),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .p_3()
                                .rounded_lg()
                                .bg(rgb(SOLID_BASE))
                                .border_1()
                                .border_color(rgba(BORDER_SUBTLE))
                                .child(prompt_body),
                        ),
                );
            }

            // 2. Added by enhancer (`diffEnhancement`)
            if enhancement.available {
                let enh_copy = m.enhanced_prompt.clone().unwrap_or_default();
                let on_copy_enh = self.on_action.clone();
                let mut enh_card = div()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(SOLID_BASE))
                    .border_1()
                    .border_color(rgba(BORDER_SUBTLE))
                    .flex()
                    .flex_col()
                    .gap_2();

                if !enhancement.added.is_empty() {
                    let mut chips = div().flex().flex_wrap().gap_1();
                    for tag in &enhancement.added {
                        chips = chips.child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(TINT_SUCCESS))
                                .border_1()
                                .border_color(rgb(ACCENT_GREEN))
                                .text_xs()
                                .text_color(rgb(ACCENT_EMERALD_TEXT))
                                .child(SharedString::from(tag.clone())),
                        );
                    }
                    enh_card = enh_card.child(chips);
                } else {
                    enh_card = enh_card.child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child("No tags added."),
                    );
                }

                if !enhancement.removed.is_empty() {
                    let mut dropped = div().flex().flex_wrap().gap_1();
                    for tag in &enhancement.removed {
                        dropped = dropped.child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(TINT_WARN))
                                .text_xs()
                                .text_color(rgb(ACCENT_AMBER_TEXT))
                                .child(SharedString::from(tag.clone())),
                        );
                    }
                    enh_card = enh_card.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui_kit::FontWeight::BOLD)
                                    .text_color(rgb(ACCENT_AMBER_TEXT))
                                    .child("DROPPED"),
                            )
                            .child(dropped),
                    );
                }

                if !enhancement.prose.is_empty() {
                    enh_card = enh_card.child(
                        div()
                            .pt_1()
                            .border_t_1()
                            .border_color(rgba(BORDER_SUBTLE))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui_kit::FontWeight::BOLD)
                                    .text_color(rgb(TEXT_MUTED))
                                    .child("WRITTEN DESCRIPTION"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(TEXT_SECONDARY))
                                    .child(SharedString::from(enhancement.prose.join(", "))),
                            ),
                    );
                }

                enh_card = enh_card.child(
                    Button::new("inspector-copy-enhanced")
                        .xsmall()
                        .secondary()
                        .icon(Icon::new(IconName::Copy))
                        .label("Copy full enhanced prompt")
                        .on_click(move |_, window, cx| {
                            on_copy_enh(ShellViewAction::CopyText(enh_copy.clone()), window, cx);
                        }),
                );

                body = body.child(
                    div()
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
                                        .font_weight(gpui_kit::FontWeight::BOLD)
                                        .text_color(rgb(ACCENT_EMERALD_TEXT))
                                        .child("ADDED BY ENHANCER"),
                                )
                                .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(
                                    SharedString::from(format!(
                                        "{} → {} tags",
                                        enhancement.input_count, enhancement.enhanced_count
                                    )),
                                )),
                        )
                        .child(enh_card),
                );
            }

            // 3. Negative Prompt (SelectableText + Copy)
            if m.negative_prompt.as_deref().is_some_and(|n| !n.is_empty()) {
                let neg_copy = m.negative_prompt.clone().unwrap_or_default();
                let on_copy_neg = self.on_action.clone();
                body = body.child(
                    div()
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
                                        .font_weight(gpui_kit::FontWeight::BOLD)
                                        .text_color(rgb(ACCENT_RED_TEXT))
                                        .child("NEGATIVE"),
                                )
                                .child(
                                    Button::new("inspector-copy-negative")
                                        .xsmall()
                                        .ghost()
                                        .icon(Icon::new(IconName::Copy))
                                        .label("Copy")
                                        .on_click(move |_, window, cx| {
                                            on_copy_neg(
                                                ShellViewAction::CopyText(neg_copy.clone()),
                                                window,
                                                cx,
                                            );
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .p_3()
                                .rounded_lg()
                                .bg(rgb(SOLID_BASE))
                                .border_1()
                                .border_color(rgba(BORDER_SUBTLE))
                                .child(
                                    SelectableTextElement::new(self.negative_text.clone()).w_full(),
                                ),
                        ),
                );
            }

            // 4. Metadata Grid: Steps, CFG, Seed, Sampler, Model, Dimensions, File Size
            let mut param_rows: Vec<(&'static str, String, bool)> = Vec::new();
            if let Some(steps) = m.steps {
                param_rows.push(("STEPS", steps.to_string(), false));
            }
            if let Some(cfg) = m.cfg {
                param_rows.push(("CFG", format!("{cfg}"), false));
            }
            if let Some(seed) = m.seed {
                param_rows.push(("SEED", seed.to_string(), true));
            }
            if let Some(sampler) = m.sampler.as_deref().filter(|s| !s.is_empty()) {
                param_rows.push(("SAMPLER", sampler.to_string(), true));
            }
            if let Some(model) = m.model.as_deref().filter(|s| !s.is_empty()) {
                param_rows.push(("MODEL", model.to_string(), true));
            }
            if let Some(im) = img_owned.as_ref() {
                if im.width > 0 && im.height > 0 {
                    param_rows.push(("DIMENSIONS", format!("{} × {}", im.width, im.height), false));
                }
                if im.size > 0 {
                    param_rows.push(("FILE SIZE", format_file_size(im.size), false));
                }
            }

            if !param_rows.is_empty() {
                let mut pairs_row = div().flex().flex_wrap().gap_2();
                for (label, val, full_width) in param_rows {
                    let card = div()
                        .p_2p5()
                        .rounded_lg()
                        .bg(rgb(SOLID_BASE))
                        .border_1()
                        .border_color(rgba(BORDER_SUBTLE))
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .when(full_width, |d| d.w_full())
                        .when(!full_width, |d| d.min_w(px(120.0)).flex_1())
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui_kit::FontWeight::BOLD)
                                .text_color(rgb(TEXT_MUTED))
                                .child(label),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .child(SharedString::from(val)),
                        );
                    pairs_row = pairs_row.child(card);
                }
                body = body.child(pairs_row);
            }

            // 5. Raw Metadata (Collapsible SelectableText + Copy)
            if !m.raw.is_empty() {
                let raw_copy = m.raw.clone();
                let on_copy_raw = self.on_action.clone();
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    Button::new("inspector-toggle-raw")
                                        .xsmall()
                                        .ghost()
                                        .icon(Icon::new(if self.raw_expanded {
                                            IconName::ChevronUp
                                        } else {
                                            IconName::ChevronDown
                                        }))
                                        .label("RAW METADATA")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.raw_expanded = !this.raw_expanded;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("inspector-copy-raw-btn")
                                        .xsmall()
                                        .ghost()
                                        .icon(Icon::new(IconName::Copy))
                                        .label("Copy")
                                        .on_click(move |_, window, cx| {
                                            on_copy_raw(
                                                ShellViewAction::CopyText(raw_copy.clone()),
                                                window,
                                                cx,
                                            );
                                        }),
                                ),
                        )
                        .when(self.raw_expanded, |el| {
                            el.child(
                                div()
                                    .max_h(px(220.0))
                                    .overflow_hidden()
                                    .p_3()
                                    .rounded_lg()
                                    .bg(rgb(SOLID_BASE))
                                    .border_1()
                                    .border_color(rgba(BORDER_SUBTLE))
                                    .child(
                                        SelectableTextElement::new(self.raw_text.clone()).w_full(),
                                    ),
                            )
                        }),
                );
            }

            // 6. Similarity Search Card
            let sim_img = img_owned.clone();
            let sim_meta = meta_owned.clone();
            let mut count_chips = div().flex().items_center().gap_1();
            for &val in &SIMILARITY_TAG_COUNTS {
                let selected = self.similarity_num_tags == val;
                let sim_img_c = sim_img.clone();
                let active_now = self.similarity_active;
                count_chips = count_chips.child(
                    Button::new(SharedString::from(format!("sim-count-{val}")))
                        .xsmall()
                        .with_variant(if selected {
                            gpui_kit::component::button::ButtonVariant::Primary
                        } else {
                            gpui_kit::component::button::ButtonVariant::Secondary
                        })
                        .label(val.to_string())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.similarity_num_tags = val;
                            if active_now {
                                if let Some(ref im) = sim_img_c {
                                    (this.on_action)(
                                        ShellViewAction::SimilaritySearch {
                                            path: im.path.clone(),
                                            num_tags: val,
                                        },
                                        window,
                                        cx,
                                    );
                                }
                            }
                            cx.notify();
                        })),
                );
            }

            let mut sim_card = div()
                .p_3()
                .rounded_lg()
                .bg(rgb(SOLID_BASE))
                .border_1()
                .border_color(rgba(BORDER_SUBTLE))
                .flex()
                .flex_col()
                .gap_3()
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
                                .child("MATCH RAREST TAGS"),
                        )
                        .child(div().text_xs().text_color(rgb(ACCENT_BLUE_TEXT)).child(
                            SharedString::from(format!("{} Tags", self.similarity_num_tags)),
                        )),
                )
                .child(count_chips)
                .child(
                    Checkbox::new("inspector-sim-search-library")
                        .xsmall()
                        .checked(self.search_library_folders)
                        .label("Search Library Folders")
                        .on_change(cx.listener(|this, checked, window, cx| {
                            this.search_library_folders = *checked;
                            (this.on_action)(
                                ShellViewAction::ApplySearch {
                                    query: String::new(),
                                    model: String::new(),
                                    sampler: String::new(),
                                    sort_method: crate::views::SortMethod::NameAsc,
                                    recursive: false,
                                    search_library_folders: *checked,
                                },
                                window,
                                cx,
                            );
                            cx.notify();
                        })),
                );

            if self.similarity_active {
                let mut matched_chips = div().flex().flex_wrap().gap_1();
                for tag in &self.similarity_tags {
                    matched_chips = matched_chips.child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgb(TINT_INFO))
                            .border_1()
                            .border_color(rgb(ACCENT_BLUE))
                            .text_xs()
                            .text_color(rgb(ACCENT_BLUE_TEXT))
                            .child(SharedString::from(tag.clone())),
                    );
                }
                let sim_num = self.similarity_num_tags;
                let sim_img_d = sim_img.clone();
                let sim_meta_d = sim_meta.clone();

                sim_card = sim_card
                    .child(div().text_xs().text_color(rgb(ACCENT_GREEN_TEXT)).child(
                        SharedString::from(format!(
                            "Search Active · {} rarest tags",
                            self.similarity_tags.len()
                        )),
                    ))
                    .child(matched_chips)
                    .child(
                        Button::new("inspector-sim-danbooru")
                            .small()
                            .secondary()
                            .icon(Icon::new(IconName::ExternalLink))
                            .label("Search in Danbooru")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.trigger_danbooru_search(
                                    sim_img_d.as_ref(),
                                    sim_meta_d.as_ref(),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("inspector-sim-clear")
                            .small()
                            .ghost()
                            .label("Clear Search")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_similarity_state(false, sim_num, Vec::new(), cx);
                                (this.on_action)(ShellViewAction::ClearSearchFilters, window, cx);
                            })),
                    );
            } else if !has_auth_folders {
                sim_card = sim_card.child(
                    div()
                        .p_2p5()
                        .rounded_md()
                        .bg(rgb(TINT_WARN))
                        .text_xs()
                        .text_color(rgb(ACCENT_AMBER_TEXT))
                        .child("Add the folders to search in Settings → Library Folders."),
                );
            } else {
                let sim_num = self.similarity_num_tags;
                let sim_img_go = sim_img.clone();
                sim_card = sim_card.child(
                    Button::new("inspector-sim-find")
                        .small()
                        .primary()
                        .icon(Icon::new(IconName::Search))
                        .label("Find Similar Images")
                        .disabled(sim_img_go.is_none())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let Some(ref im) = sim_img_go {
                                (this.on_action)(
                                    ShellViewAction::SimilaritySearch {
                                        path: im.path.clone(),
                                        num_tags: sim_num,
                                    },
                                    window,
                                    cx,
                                );
                            }
                        })),
                );
            }

            body = body.child(
                div()
                    .pt_3()
                    .border_t_1()
                    .border_color(rgba(BORDER_SUBTLE))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::BOLD)
                            .text_color(rgb(ACCENT_BLUE_TEXT))
                            .child("SIMILARITY SEARCH"),
                    )
                    .child(sim_card),
            );
        } else {
            body = body.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(rgb(TEXT_MUTED))
                    .child("No Metadata"),
            );
        }

        div()
            .w(px(320.0))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(rgb(SOLID_PANEL))
            .border_l_1()
            .border_color(rgba(BORDER_DEFAULT))
            .overflow_hidden()
            .child(header)
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_inspector_diff_enhancement_and_danbooru_url() {
        let diff = diff_enhancement(
            Some("<lora:foo:0.8>, 1girl, blue eyes, removed_tag"),
            Some("1girl, blue  eyes, smile, upper body\n\nA young girl smiling gently in a bright meadow under blue skies."),
        );
        assert!(diff.available);
        assert_eq!(diff.input_count, 3);
        assert_eq!(diff.enhanced_count, 4);
        assert_eq!(diff.added, vec!["smile", "upper body"]);
        assert_eq!(diff.removed, vec!["removed_tag"]);
        assert_eq!(
            diff.prose,
            vec!["A young girl smiling gently in a bright meadow under blue skies."]
        );

        let empty_diff = diff_enhancement(Some("1girl"), None);
        assert!(!empty_diff.available);

        let url = build_danbooru_url(&[
            "<lora:abc:1>".to_string(),
            "blue\\ eyes".to_string(),
            "starry sky".to_string(),
            "extra_ignored".to_string(),
        ]);
        assert_eq!(
            url.as_deref(),
            Some("https://danbooru.donmai.us/posts?tags=blue_eyes+starry_sky")
        );
        assert_eq!(build_danbooru_url(&["<lora:only:1>".to_string()]), None);
    }

    #[gpui_kit::test]
    fn view_inspector_selectable_states_and_visibility(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        assert!(is_inspector_visible(ViewMode::Single));
        assert!(is_inspector_visible(ViewMode::Batch));
        assert!(!is_inspector_visible(ViewMode::Triage));
        assert!(!is_inspector_visible(ViewMode::Compare));

        let sink: ActionSink = std::rc::Rc::new(|_, _, _| {});
        let panel = cx.update(|cx| cx.new(|cx| InspectorPanel::new(sink, cx)));

        let item = ImageItemDto {
            path: "C:/a.png".into(),
            name: "a.png".into(),
            mtime: 10,
            size: 1024,
            width: 512,
            height: 768,
            batch_key: 1,
        };
        let meta = ImageMetadataDto {
            prompt: Some("1girl, smile".into()),
            negative_prompt: Some("bad_hands".into()),
            raw: "{\"steps\":20}".into(),
            steps: Some(20),
            ..Default::default()
        };

        panel.update(cx, |p, cx| {
            p.sync_metadata(Some(&item), Some(&meta), vec![], false, cx);
            let states = p.selectable_states();
            assert_eq!(states.len(), 3);
            assert_eq!(states[0].read(cx).text().as_ref(), "1girl, smile");
            assert_eq!(states[1].read(cx).text().as_ref(), "bad_hands");
            assert_eq!(states[2].read(cx).text().as_ref(), "{\"steps\":20}");
        });
    }
}
