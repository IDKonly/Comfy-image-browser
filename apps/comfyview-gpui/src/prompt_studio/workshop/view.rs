use std::ops::Range;
use std::path::Path;

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::Select;
use gpui_kit::component::slider::Slider;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, rgba, uniform_list, App, Context, FocusHandle, Focusable, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Window,
};
use prompt_engine::tagdict::{normalize_tag, TagFacts};

use super::*;
use crate::app_state::bidi_ltr_path;
use crate::elements::tag_picker_grid::{
    render_tag_picker_toolbar, TagPickerGrid, TagTone, TagVisual,
};
use crate::theme;

impl WorkshopController {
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
