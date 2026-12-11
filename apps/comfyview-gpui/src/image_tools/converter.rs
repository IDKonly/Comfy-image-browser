//! `ConverterPanel` (`PNG ↔ WebP` batch converter preserving symmetric EXIF & PNG metadata).
//!
//! Config column left (`Direction`, `Lossless` + `Quality` slider `1..=100`, `Delete source`
//! danger toggle + `AlertDialog` confirmation, status & run button), file queue right (`Files`,
//! `Folder` + `Sub` recursive toggle default `false`, `Clear`, 500-row cap + `"Show next 500"`,
//! per-row remove, converted results drawer, and normalized destination queue cleanup).

use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use comfy_core::convert::{self, ConvertResult};
use comfy_core::paths::normalize_path;
use comfy_core::scanner::scan_paths_blocking;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, rgba, AppContext as _, Context, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, Styled, Subscription, Window,
};

use crate::app_state::{bidi_ltr_path, ToastLevel};
use crate::startup::CoreServices;
use crate::theme;
use crate::tokio_bridge::AppTokioRuntime;
use crate::views::{ActionSink, ShellViewAction};
use crate::win32_shell;

pub const LIST_RENDER_CAP: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConvertDirection {
    #[default]
    ToWebp,
    ToPng,
}

impl ConvertDirection {
    pub fn src_ext(self) -> &'static str {
        match self {
            ConvertDirection::ToWebp => "png",
            ConvertDirection::ToPng => "webp",
        }
    }

    pub fn dest_ext(self) -> &'static str {
        match self {
            ConvertDirection::ToWebp => "webp",
            ConvertDirection::ToPng => "png",
        }
    }

    pub fn dot_src_ext(self) -> &'static str {
        match self {
            ConvertDirection::ToWebp => ".png",
            ConvertDirection::ToPng => ".webp",
        }
    }
}

pub fn normalize_queue_path(path: &str) -> String {
    normalize_path(path)
}

fn queue_dedup_key(norm_path: &str) -> String {
    #[cfg(target_os = "windows")]
    {
        norm_path.to_ascii_lowercase()
    }
    #[cfg(not(target_os = "windows"))]
    {
        norm_path.to_string()
    }
}

/// Destination path matching `Path::with_extension` in `comfy_core::convert::convert_all`.
pub fn dest_path_for(path: &str, direction: ConvertDirection) -> String {
    let norm = normalize_queue_path(path);
    let dst = Path::new(&norm).with_extension(direction.dest_ext());
    normalize_queue_path(&dst.to_string_lossy())
}

pub fn merge_queue_files<I>(existing: &mut Vec<String>, incoming: I) -> usize
where
    I: IntoIterator<Item = String>,
{
    let mut seen: HashSet<String> = existing.iter().map(|p| queue_dedup_key(p)).collect();
    let mut added = 0usize;
    for raw in incoming {
        let norm = normalize_queue_path(&raw);
        if norm.is_empty() {
            continue;
        }
        let key = queue_dedup_key(&norm);
        if seen.insert(key) {
            existing.push(norm);
            added += 1;
        }
    }
    added
}

pub fn prune_converted_from_queue(
    files: &mut Vec<String>,
    converted: &[String],
    direction: ConvertDirection,
) {
    if converted.is_empty() {
        return;
    }
    let done: HashSet<String> = converted
        .iter()
        .map(|p| queue_dedup_key(&normalize_queue_path(p)))
        .collect();
    files.retain(|p| {
        let dest = dest_path_for(p, direction);
        !done.contains(&queue_dedup_key(&dest))
    });
}

fn file_name_of(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.to_string())
}

pub struct ConverterPanel {
    core: Arc<CoreServices>,
    _tokio_rt: Arc<AppTokioRuntime>,
    sink: ActionSink,
    pub direction: ConvertDirection,
    pub files: Vec<String>,
    pub quality: u8,
    pub lossless: bool,
    pub delete_original: bool,
    pub recursive: bool,
    pub running: bool,
    pub result: Option<ConvertResult>,
    pub queue_limit: usize,
    pub converted_limit: usize,
    viewer_folder: Option<String>,
    quality_slider: Entity<SliderState>,
    _subs: Vec<Subscription>,
}

impl ConverterPanel {
    pub fn new(
        core: Arc<CoreServices>,
        tokio_rt: Arc<AppTokioRuntime>,
        sink: ActionSink,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let quality: u8 = 85;
        let quality_slider = cx.new(|_| {
            SliderState::new()
                .min(1.0)
                .max(100.0)
                .step(1.0)
                .default_value(SliderValue::Single(f32::from(quality)))
        });
        let sub = cx.subscribe(
            &quality_slider,
            |this: &mut Self, _, ev: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = ev {
                    let q = (val.start().round() as i32).clamp(1, 100) as u8;
                    if this.quality != q {
                        this.quality = q;
                        cx.notify();
                    }
                }
            },
        );

        Self {
            core,
            _tokio_rt: tokio_rt,
            sink,
            direction: ConvertDirection::ToWebp,
            files: Vec::new(),
            quality,
            lossless: false,
            delete_original: false,
            recursive: false,
            running: false,
            result: None,
            queue_limit: LIST_RENDER_CAP,
            converted_limit: LIST_RENDER_CAP,
            viewer_folder: None,
            quality_slider,
            _subs: vec![sub],
        }
    }

    pub fn switch_direction(&mut self, next: ConvertDirection, cx: &mut Context<Self>) {
        if self.direction == next {
            return;
        }
        self.direction = next;
        self.files.clear();
        self.result = None;
        self.queue_limit = LIST_RENDER_CAP;
        self.converted_limit = LIST_RENDER_CAP;
        cx.notify();
    }

    pub fn set_viewer_folder(&mut self, folder: Option<String>) {
        self.viewer_folder = folder;
    }

    pub fn dialog_initial_dir(&self) -> Option<std::path::PathBuf> {
        self.files
            .last()
            .map(std::path::PathBuf::from)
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

    fn add_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ext = self.direction.src_ext();
        let initial_dir = self.dialog_initial_dir();
        let fut = win32_shell::open_files_dialog_with_filter_at(
            window,
            "Select Images to Convert",
            "Images",
            &[ext],
            initial_dir.as_deref(),
        );
        let weak = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, async_cx| {
            let picked = fut.await;
            if picked.is_empty() {
                return;
            }
            let _ = async_cx.update(|_, cx| {
                let _ = weak.update(cx, |this, cx| {
                    merge_queue_files(
                        &mut this.files,
                        picked.into_iter().map(|p| p.to_string_lossy().to_string()),
                    );
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn add_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial_dir = self.dialog_initial_dir();
        let fut = win32_shell::open_folder_dialog_at(
            window,
            "Select Folder to Convert",
            initial_dir.as_deref(),
        );
        let db = Arc::clone(&self.core.db);
        let recursive = self.recursive;
        let direction = self.direction;
        let sink = Rc::clone(&self.sink);
        let weak = cx.entity().downgrade();
        let bg_exec = cx.background_executor().clone();

        cx.spawn_in(window, async move |_, async_cx| {
            let Some(folder) = fut.await else {
                return;
            };
            let folder_str = normalize_queue_path(&folder.to_string_lossy());
            let bg = bg_exec.spawn(async move {
                let imgs = scan_paths_blocking(&db, vec![folder_str], recursive);
                imgs.into_iter()
                    .map(|img| normalize_queue_path(&img.path))
                    .filter(|p| {
                        Path::new(p)
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case(direction.src_ext()))
                    })
                    .collect::<Vec<String>>()
            });
            let filtered = bg.await;
            let total_found = filtered.len();
            let _ = async_cx.update(|window, cx| {
                let added = weak
                    .update(cx, |this, cx| {
                        let added = merge_queue_files(&mut this.files, filtered);
                        cx.notify();
                        added
                    })
                    .unwrap_or(0);
                let dot_ext = direction.dot_src_ext();
                let msg = if added == total_found {
                    format!("Added {added} {dot_ext} file(s)")
                } else {
                    format!(
                        "Added {added} {dot_ext} file(s) — {} already queued",
                        total_found.saturating_sub(added)
                    )
                };
                sink(
                    ShellViewAction::ShowToast {
                        message: msg,
                        level: ToastLevel::Success,
                    },
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    fn on_run_clicked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        if self.files.is_empty() {
            (self.sink)(
                ShellViewAction::ShowToast {
                    message: "No files selected".to_string(),
                    level: ToastLevel::Error,
                },
                window,
                cx,
            );
            return;
        }
        if self.delete_original {
            let count = self.files.len();
            let plural = if count != 1 { "s" } else { "" };
            let weak = cx.entity().downgrade();
            window.open_alert_dialog(cx, move |alert, _, _| {
                let weak_ok = weak.clone();
                alert
                    .confirm()
                    .centered()
                    .width(px(440.))
                    .title("Delete source files")
                    .description(format!(
                        "Convert {count} file{plural} and permanently delete the original{plural}? This cannot be undone."
                    ))
                    .ok_text("Convert & Delete")
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("Cancel")
                    .on_ok(move |_, window, cx| {
                        let _ = weak_ok.update(cx, |this, cx| {
                            this.start_conversion(window, cx);
                        });
                        true
                    })
            });
            return;
        }
        self.start_conversion(window, cx);
    }

    pub fn start_conversion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running || self.files.is_empty() {
            return;
        }
        self.running = true;
        self.result = None;
        self.converted_limit = LIST_RENDER_CAP;
        cx.notify();

        let db = Arc::clone(&self.core.db);
        let paths = self.files.clone();
        let direction = self.direction;
        let quality = self.quality;
        let lossless = self.lossless;
        let delete_original = self.delete_original;
        let sink = Rc::clone(&self.sink);
        let weak = cx.entity().downgrade();

        let bg = cx.background_executor().spawn(async move {
            match direction {
                ConvertDirection::ToWebp => convert::convert_to_webp_batch(
                    Some(&db),
                    &paths,
                    quality,
                    lossless,
                    delete_original,
                ),
                ConvertDirection::ToPng => {
                    convert::convert_to_png_batch(Some(&db), &paths, delete_original)
                }
            }
        });

        cx.spawn_in(window, async move |_, async_cx| {
            let res = bg.await;
            let _ = async_cx.update(|window, cx| {
                let summary = format!(
                    "{} converted · {} skipped · {} errors",
                    res.converted.len(),
                    res.skipped.len(),
                    res.errors.len()
                );
                let level = if res.errors.is_empty() {
                    ToastLevel::Success
                } else {
                    ToastLevel::Error
                };
                let _ = weak.update(cx, |this, cx| {
                    this.running = false;
                    prune_converted_from_queue(&mut this.files, &res.converted, direction);
                    this.result = Some(res);
                    cx.notify();
                });
                sink(
                    ShellViewAction::ShowToast {
                        message: summary,
                        level,
                    },
                    window,
                    cx,
                );
            });
        })
        .detach();
    }
}

impl Render for ConverterPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let src_ext = self.direction.dot_src_ext();
        let file_count = self.files.len();
        let quality_label = if self.lossless {
            "—".to_string()
        } else {
            self.quality.to_string()
        };

        // Left config column
        let mut config_top = div()
            .id("converter-config-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .p_3()
            .flex()
            .flex_col()
            .gap_3()
            .child(section_label("Direction"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .p_1()
                    .rounded_md()
                    .bg(rgb(theme::SOLID_BASE))
                    .border_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .child(
                        Button::new("conv-dir-webp")
                            .xsmall()
                            .with_variant(if self.direction == ConvertDirection::ToWebp {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Ghost
                            })
                            .flex_1()
                            .disabled(self.running)
                            .label("PNG → WebP")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.switch_direction(ConvertDirection::ToWebp, cx);
                            })),
                    )
                    .child(
                        Button::new("conv-dir-png")
                            .xsmall()
                            .with_variant(if self.direction == ConvertDirection::ToPng {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Ghost
                            })
                            .flex_1()
                            .disabled(self.running)
                            .label("WebP → PNG")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.switch_direction(ConvertDirection::ToPng, cx);
                            })),
                    ),
            )
            .child(div().text_xs().text_color(rgb(theme::TEXT_MUTED)).child(
                "Switching direction clears the queue — the two modes take different source types.",
            ));

        if self.direction == ConvertDirection::ToWebp {
            config_top = config_top
                .child(section_label("Encoding"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_PRIMARY))
                                .child("Lossless"),
                        )
                        .child(
                            Switch::new("conv-lossless")
                                .xsmall()
                                .checked(self.lossless)
                                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                    this.lossless = *checked;
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .w(px(64.))
                                .text_xs()
                                .text_color(rgb(theme::TEXT_SECONDARY))
                                .child("Quality"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(Slider::new(&self.quality_slider).disabled(self.lossless)),
                        )
                        .child(
                            div()
                                .w(px(28.))
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(theme::ACCENT_BLUE_TEXT))
                                .child(quality_label),
                        ),
                );
        }

        config_top = config_top
            .child(section_label("After convert"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .text_color(if self.delete_original {
                                rgb(theme::ACCENT_RED_TEXT)
                            } else {
                                rgb(theme::TEXT_PRIMARY)
                            })
                            .child("Delete source"),
                    )
                    .child(
                        Switch::new("conv-delete-source")
                            .xsmall()
                            .checked(self.delete_original)
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.delete_original = *checked;
                                cx.notify();
                            })),
                    ),
            )
            .when(self.delete_original, |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::ACCENT_RED_TEXT))
                        .child("Originals are permanently removed — this cannot be undone."),
                )
            });

        let mut config_bottom = div()
            .p_3()
            .border_t_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .bg(rgb(theme::SOLID_PANEL))
            .flex()
            .flex_col()
            .gap_2();

        if let Some(res) = &self.result {
            if !self.running {
                let has_err = !res.errors.is_empty();
                let mut status_box = div()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(if has_err {
                        rgba(0xef444444)
                    } else {
                        rgba(0x22c55e44)
                    })
                    .bg(if has_err {
                        rgb(theme::TINT_DANGER)
                    } else {
                        rgb(theme::TINT_SUCCESS)
                    })
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(if has_err {
                                rgb(theme::ACCENT_RED_TEXT)
                            } else {
                                rgb(theme::ACCENT_GREEN_TEXT)
                            })
                            .child(format!(
                                "{} converted · {} skipped · {} errors",
                                res.converted.len(),
                                res.skipped.len(),
                                res.errors.len()
                            )),
                    );
                for err in res.errors.iter().take(3) {
                    status_box = status_box.child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child(err.clone()),
                    );
                }
                config_bottom = config_bottom.child(status_box);
            }
        }

        let run_label = if self.running {
            "Converting…".to_string()
        } else {
            format!(
                "Convert {file_count} file{}",
                if file_count != 1 { "s" } else { "" }
            )
        };
        config_bottom = config_bottom.child(
            Button::new("conv-run")
                .small()
                .primary()
                .disabled(self.running || self.files.is_empty())
                .label(run_label)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.on_run_clicked(window, cx);
                })),
        );

        let config_col = div()
            .w(px(360.))
            .flex_shrink_0()
            .border_r_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .bg(rgb(theme::SOLID_PANEL))
            .flex()
            .flex_col()
            .min_h_0()
            .child(config_top)
            .child(config_bottom);

        // Right file queue column
        let queue_header = div()
            .h_9()
            .px_3()
            .border_b_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .bg(rgb(theme::SOLID_PANEL))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::TEXT_SECONDARY))
                    .child(format!("{file_count} {src_ext} files")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Button::new("conv-add-files")
                            .xsmall()
                            .ghost()
                            .disabled(self.running)
                            .icon(Icon::new(IconName::File))
                            .label("Files")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_files(window, cx);
                            })),
                    )
                    .child(
                        Button::new("conv-add-folder")
                            .xsmall()
                            .ghost()
                            .disabled(self.running)
                            .icon(Icon::new(IconName::FolderOpen))
                            .label("Folder")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_folder(window, cx);
                            })),
                    )
                    .child(
                        Button::new("conv-sub-toggle")
                            .xsmall()
                            .with_variant(if self.recursive {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Ghost
                            })
                            .disabled(self.running)
                            .label("Sub")
                            .tooltip("Include subfolders when adding a folder")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.recursive = !this.recursive;
                                cx.notify();
                            })),
                    )
                    .when(!self.files.is_empty(), |el| {
                        el.child(
                            Button::new("conv-clear")
                                .xsmall()
                                .ghost()
                                .disabled(self.running)
                                .label("Clear")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.files.clear();
                                    this.queue_limit = LIST_RENDER_CAP;
                                    cx.notify();
                                })),
                        )
                    }),
            );

        let mut queue_list = div()
            .id("converter-queue-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .p_2()
            .flex()
            .flex_col()
            .gap_0p5();

        if self.files.is_empty() {
            queue_list = queue_list.child(
                div()
                    .p_2()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(format!(
                        "No {src_ext} files — add them with Files or Folder"
                    )),
            );
        } else {
            for (ix, path) in self.files.iter().take(self.queue_limit).enumerate() {
                let p_remove = path.clone();
                let fname = bidi_ltr_path(&file_name_of(path));
                queue_list = queue_list.child(
                    div()
                        .id(("conv-q-row", ix))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .hover(|s| s.bg(rgba(0xffffff08)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_SECONDARY))
                                .child(SharedString::from(fname)),
                        )
                        .child(
                            Button::new(("conv-rm", ix))
                                .xsmall()
                                .ghost()
                                .disabled(self.running)
                                .icon(Icon::new(IconName::Close))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.files.retain(|p| p != &p_remove);
                                    cx.notify();
                                })),
                        ),
                );
            }
            if self.files.len() > self.queue_limit {
                let remaining = self.files.len() - self.queue_limit;
                let step = remaining.min(LIST_RENDER_CAP);
                queue_list = queue_list.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child(format!("+{remaining} more not shown")),
                        )
                        .child(
                            Button::new("conv-show-more-queue")
                                .xsmall()
                                .ghost()
                                .label(format!("Show next {step}"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.queue_limit += LIST_RENDER_CAP;
                                    cx.notify();
                                })),
                        ),
                );
            }
        }

        let mut right_col = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(rgb(theme::SOLID_NESTED))
            .flex()
            .flex_col()
            .child(queue_header)
            .child(queue_list);

        if let Some(res) = &self.result {
            if !res.converted.is_empty() && !self.running {
                let mut conv_box = div()
                    .id("converter-results-scroll")
                    .max_h(px(180.))
                    .overflow_y_scrollbar()
                    .border_t_1()
                    .border_color(rgba(theme::BORDER_SUBTLE))
                    .bg(rgb(theme::SOLID_BASE))
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(section_label(&format!(
                        "Converted ({})",
                        res.converted.len()
                    )));
                for path in res.converted.iter().take(self.converted_limit) {
                    let fname = bidi_ltr_path(&file_name_of(path));
                    conv_box = conv_box.child(
                        div()
                            .px_1()
                            .text_xs()
                            .text_color(rgb(theme::ACCENT_GREEN_TEXT))
                            .child(SharedString::from(fname)),
                    );
                }
                if res.converted.len() > self.converted_limit {
                    let remaining = res.converted.len() - self.converted_limit;
                    let step = remaining.min(LIST_RENDER_CAP);
                    conv_box = conv_box.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_1()
                            .py_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child(format!("+{remaining} more not shown")),
                            )
                            .child(
                                Button::new("conv-show-more-converted")
                                    .xsmall()
                                    .ghost()
                                    .label(format!("Show next {step}"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.converted_limit += LIST_RENDER_CAP;
                                        cx.notify();
                                    })),
                            ),
                    );
                }
                right_col = right_col.child(conv_box);
            }
        }

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .child(config_col)
            .child(right_col)
    }
}

fn section_label(title: &str) -> gpui_kit::Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .pt_1()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(theme::TEXT_MUTED))
                .child(title.to_string()),
        )
        .child(div().flex_1().h(px(1.)).bg(rgba(theme::BORDER_SUBTLE)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;
    use std::path::PathBuf;
    use std::sync::Mutex;

    #[test]
    fn image_tools_converter_queue_cleanup_retains_skipped_and_errored() {
        let mut files = vec![
            r"E:\art\a.png".to_string(),
            "E:/art/b.png".to_string(),
            "E:/art/c.png".to_string(),
        ];
        // Normalize & dedup case-insensitively on Windows
        let mut normalized = Vec::new();
        let added = merge_queue_files(&mut normalized, files.drain(..));
        assert_eq!(added, 3);
        assert_eq!(
            merge_queue_files(&mut normalized, vec!["e:/art/A.png".to_string()]),
            0
        );

        let converted = vec!["E:/art/a.webp".to_string()];
        prune_converted_from_queue(&mut normalized, &converted, ConvertDirection::ToWebp);
        assert_eq!(
            normalized,
            vec!["E:/art/b.png".to_string(), "E:/art/c.png".to_string()]
        );
    }

    #[gpui_kit::test]
    fn image_tools_converter_direction_switch_clears_queue_and_roundtrips_via_core(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let app_dir = tempfile::tempdir().unwrap();
        let work_dir = tempfile::tempdir().unwrap();
        let core =
            Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
        let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
        let toasts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let t_clone = Arc::clone(&toasts);
        let sink: ActionSink = Rc::new(move |act, _, _| {
            if let ShellViewAction::ShowToast { message, .. } = act {
                t_clone.lock().unwrap().push(message);
            }
        });

        let wh = cx.open_window(gpui_kit::size(px(800.), px(600.)), |window, cx| {
            ConverterPanel::new(Arc::clone(&core), Arc::clone(&tokio_rt), sink, window, cx)
        });
        let panel = wh.root(cx).unwrap();

        let png_path = work_dir.path().join("test.png");
        image::RgbaImage::from_pixel(16, 16, image::Rgba([80, 120, 160, 255]))
            .save(&png_path)
            .unwrap();
        let png_norm = normalize_queue_path(&png_path.to_string_lossy());

        panel.update(cx, |p, cx| {
            assert_eq!(p.direction, ConvertDirection::ToWebp);
            assert!(!p.recursive);
            assert!(!p.lossless);
            assert_eq!(p.quality, 85);
            merge_queue_files(&mut p.files, vec![png_norm.clone()]);
            assert_eq!(p.files.len(), 1);

            // Direction switch clears queue & result
            p.result = Some(ConvertResult::default());
            p.switch_direction(ConvertDirection::ToPng, cx);
            assert!(p.files.is_empty());
            assert!(p.result.is_none());
            p.switch_direction(ConvertDirection::ToWebp, cx);
        });

        // Verify PNG -> WebP -> PNG roundtrip with CoreServices::db
        let webp_res = convert::convert_to_webp_batch(
            Some(&core.db),
            std::slice::from_ref(&png_norm),
            90,
            true,
            false,
        );
        assert_eq!(webp_res.converted.len(), 1);
        assert!(webp_res.errors.is_empty());

        let webp_path = PathBuf::from(&webp_res.converted[0]);
        assert!(webp_path.exists());
        std::fs::remove_file(&png_path).unwrap();

        let png_res = convert::convert_to_png_batch(
            Some(&core.db),
            std::slice::from_ref(&webp_res.converted[0]),
            false,
        );
        assert_eq!(png_res.converted.len(), 1);
        assert!(png_path.exists());
    }
}
