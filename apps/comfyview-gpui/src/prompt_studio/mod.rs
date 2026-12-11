//! `Prompt Studio` overlay shell (`Workshop`, `Tag Taxonomy`, `Recombiner`, `AI Composer`)
//! for `apps/comfyview-gpui` (M2.2).

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, RwLock};

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::Sizable as _;
use gpui_kit::{
    div, rgb, rgba, App, AppContext as _, Context, Entity, FocusHandle, Focusable,
    InteractiveElement, IntoElement, ParentElement, Render, Styled, Subscription, Window,
};

use crate::app_state::{ImageItemDto, PromptStudioTab};
use crate::startup::CoreServices;
use crate::theme;
use crate::tokio_bridge::AppTokioRuntime;
use crate::views::{ActionSink, ActiveOverlay, ShellViewAction};

pub mod ai_composer;
pub mod recombiner;
pub mod taxonomy;
pub mod workshop;

pub use ai_composer::{AiComposerController, SharedAiComposerService};
pub use recombiner::RecombinerController;
pub use taxonomy::TaxonomyController;
pub use workshop::{TagRefinerController, WorkshopController};

fn tab_index(tab: PromptStudioTab) -> usize {
    PromptStudioTab::ALL
        .iter()
        .position(|&t| t == tab)
        .unwrap_or(0)
}

fn tab_debug_selector(tab: PromptStudioTab) -> &'static str {
    match tab {
        PromptStudioTab::Workshop => "prompt-studio-tab-workshop",
        PromptStudioTab::TagTaxonomy => "prompt-studio-tab-taxonomy",
        PromptStudioTab::Recombiner => "prompt-studio-tab-recombiner",
        PromptStudioTab::AiComposer => "prompt-studio-tab-ai-composer",
    }
}

/// Persistent `Prompt Studio` panel controller hosting `Workshop`, `Tag Taxonomy`, `Recombiner`,
/// and `AI Composer`.
pub struct PromptStudioController {
    pub active_tab: PromptStudioTab,
    pub workshop: Entity<WorkshopController>,
    pub taxonomy: Entity<TaxonomyController>,
    pub recombiner: Entity<RecombinerController>,
    pub ai_composer: Entity<AiComposerController>,
    workshop_prompts_cache: Arc<RwLock<Vec<String>>>,
    sink: ActionSink,
    focus_handle: FocusHandle,
    _subs: Vec<Subscription>,
}

impl PromptStudioController {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        core: Arc<CoreServices>,
        tokio_rt: Arc<AppTokioRuntime>,
        shared_ai_composer: Arc<SharedAiComposerService>,
        sink: ActionSink,
        initial_tab: PromptStudioTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let workshop = cx.new(|cx| {
            WorkshopController::new(
                Arc::clone(&core),
                Arc::clone(&tokio_rt),
                Rc::clone(&sink),
                window,
                cx,
            )
        });
        let taxonomy =
            cx.new(|cx| TaxonomyController::new(Arc::clone(&core), Rc::clone(&sink), window, cx));
        let recombiner =
            cx.new(|cx| RecombinerController::new(Arc::clone(&core), Rc::clone(&sink), window, cx));
        let ai_composer = cx.new(|cx| {
            AiComposerController::new(
                Arc::clone(&core),
                Arc::clone(&tokio_rt),
                shared_ai_composer,
                Rc::clone(&sink),
                window,
                cx,
            )
        });

        let workshop_prompts_cache = Arc::new(RwLock::new(workshop.read(cx).generated_prompts()));

        // Wire Workshop -> Tag Taxonomy ("Send to Taxonomy") without re-entering
        // WorkshopController or PromptStudioController entity leases.
        let cache_for_send = Arc::clone(&workshop_prompts_cache);
        let tax_for_send = taxonomy.clone();
        let sink_for_send = Rc::clone(&sink);
        workshop.update(cx, |ws, _| {
            ws.set_send_to_taxonomy_handler(Rc::new(move |prompts, window, cx| {
                if let Ok(mut guard) = cache_for_send.write() {
                    *guard = prompts.clone();
                }
                tax_for_send.update(cx, |tax, cx| {
                    tax.import_prompts(prompts, "Workshop", window, cx);
                });
                let sink_for_defer = Rc::clone(&sink_for_send);
                window.defer(cx, move |window, cx| {
                    sink_for_defer(
                        ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                            PromptStudioTab::TagTaxonomy,
                        )),
                        window,
                        cx,
                    );
                });
            }));
        });

        // Wire Tag Taxonomy -> Workshop ("Workshop" import button, runs on background executor)
        let cache_for_import = Arc::clone(&workshop_prompts_cache);
        taxonomy.update(cx, |tax, _| {
            tax.set_workshop_import_handler(Arc::new(move || {
                cache_for_import
                    .read()
                    .map(|g| g.clone())
                    .unwrap_or_default()
            }));
        });

        let mut subs = Vec::new();
        subs.push(cx.observe(&workshop, |this, ws, cx| {
            if let Ok(mut guard) = this.workshop_prompts_cache.write() {
                *guard = ws.read(cx).generated_prompts();
            }
            cx.notify();
        }));
        subs.push(cx.observe(&taxonomy, |_, _, cx| cx.notify()));
        subs.push(cx.observe(&recombiner, |_, _, cx| cx.notify()));
        subs.push(cx.observe(&ai_composer, |_, _, cx| cx.notify()));

        Self {
            active_tab: initial_tab,
            workshop,
            taxonomy,
            recombiner,
            ai_composer,
            workshop_prompts_cache,
            sink,
            focus_handle: cx.focus_handle(),
            _subs: subs,
        }
    }

    pub fn set_active_tab(&mut self, tab: PromptStudioTab, cx: &mut Context<Self>) {
        if tab == PromptStudioTab::TagTaxonomy {
            if let Ok(mut guard) = self.workshop_prompts_cache.write() {
                *guard = self.workshop.read(cx).generated_prompts();
            }
        } else if tab == PromptStudioTab::AiComposer {
            self.ai_composer.update(cx, |ac, cx| {
                ac.sync_workshop_filter(cx);
            });
        }
        if self.active_tab != tab {
            self.active_tab = tab;
            cx.notify();
        }
    }

    pub fn set_viewer_context(
        &mut self,
        folder_path: Option<String>,
        images: Vec<ImageItemDto>,
        cx: &mut Context<Self>,
    ) {
        let folder_tax = folder_path.clone();
        let folder_rec = folder_path.clone();
        let folder_ai = folder_path.clone();
        self.workshop.update(cx, |ws, cx| {
            ws.set_viewer_context(folder_path, images, cx);
        });
        self.taxonomy.update(cx, |tax, cx| {
            tax.set_viewer_folder(folder_tax, cx);
        });
        self.recombiner.update(cx, |rec, cx| {
            rec.set_viewer_folder(folder_rec, cx);
        });
        self.ai_composer.update(cx, |ac, _| {
            ac.set_viewer_folder(folder_ai);
        });
    }

    pub fn sync_workshop_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workshop.update(cx, |ws, cx| {
            ws.sync_filter_from_settings(window, cx);
        });
        self.ai_composer.update(cx, |ac, cx| {
            ac.sync_workshop_filter(cx);
        });
        cx.notify();
    }

    pub fn accept_dropped_paths(
        &mut self,
        paths: Vec<PathBuf>,
        is_cleaning_base: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workshop.update(cx, |ws, cx| {
            ws.accept_dropped_paths(paths, is_cleaning_base, window, cx);
        });
    }

    pub fn cached_workshop_prompts(&self) -> Vec<String> {
        self.workshop_prompts_cache
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn is_workshop_modal_open(&self, cx: &App) -> bool {
        self.workshop.read(cx).has_open_modal()
    }

    pub fn is_ai_composer_size_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.active_tab == PromptStudioTab::AiComposer
            && self
                .ai_composer
                .read(cx)
                .is_size_add_input_focused(window, cx)
    }

    pub fn has_focused_custom_input(&self, window: &Window, cx: &App) -> (bool, bool) {
        match self.active_tab {
            PromptStudioTab::Workshop => {
                self.workshop.read(cx).has_focused_custom_input(window, cx)
            }
            PromptStudioTab::TagTaxonomy => {
                self.taxonomy.read(cx).has_focused_custom_input(window, cx)
            }
            PromptStudioTab::Recombiner => self
                .recombiner
                .read(cx)
                .has_focused_custom_input(window, cx),
            PromptStudioTab::AiComposer => self
                .ai_composer
                .read(cx)
                .has_focused_custom_input(window, cx),
        }
    }

    pub fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.active_tab {
            PromptStudioTab::Workshop => self
                .workshop
                .update(cx, |ws, cx| ws.handle_escape(window, cx)),
            PromptStudioTab::TagTaxonomy => self
                .taxonomy
                .update(cx, |tax, cx| tax.handle_escape(window, cx)),
            PromptStudioTab::Recombiner => self
                .recombiner
                .update(cx, |rec, cx| rec.handle_escape(window, cx)),
            PromptStudioTab::AiComposer => self
                .ai_composer
                .update(cx, |ac, cx| ac.handle_escape(window, cx)),
        }
    }
}

impl Focusable for PromptStudioController {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PromptStudioController {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let active_tab = self.active_tab;
        let sink_tabs = Rc::clone(&self.sink);
        let sink_close = Rc::clone(&self.sink);

        let tabs = TabBar::new("prompt-studio-tabs")
            .segmented()
            .small()
            .selected_index(tab_index(active_tab))
            .children(PromptStudioTab::ALL.iter().map(|&t| {
                let selector = tab_debug_selector(t);
                Tab::new()
                    .label(t.label())
                    .debug_selector(move || selector.to_string())
            }))
            .on_click(move |ix: &usize, window, cx| {
                if let Some(&tab) = PromptStudioTab::ALL.get(*ix) {
                    sink_tabs(
                        ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(tab)),
                        window,
                        cx,
                    );
                }
            });

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .px_4()
            .py_2p5()
            .bg(rgb(theme::SOLID_PANEL))
            .border_b_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::BOLD)
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child(format!("Prompt Studio — {}", active_tab.label())),
                    )
                    .child(tabs),
            )
            .child(
                Button::new("close-prompt-studio")
                    .debug_selector(|| "close-prompt-studio".to_string())
                    .xsmall()
                    .with_variant(ButtonVariant::Ghost)
                    .label("Close (Esc)")
                    .on_click(move |_, window, cx| {
                        sink_close(ShellViewAction::CloseOverlay, window, cx);
                    }),
            );

        let body = match active_tab {
            PromptStudioTab::Workshop => self.workshop.clone().into_any_element(),
            PromptStudioTab::TagTaxonomy => self.taxonomy.clone().into_any_element(),
            PromptStudioTab::Recombiner => self.recombiner.clone().into_any_element(),
            PromptStudioTab::AiComposer => self.ai_composer.clone().into_any_element(),
        };

        div()
            .id("prompt-studio-panel")
            .track_focus(&self.focus_handle)
            .flex_1()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(theme::SOLID_BASE))
            .child(header)
            .child(div().flex_1().min_h_0().flex().flex_col().child(body))
    }
}
