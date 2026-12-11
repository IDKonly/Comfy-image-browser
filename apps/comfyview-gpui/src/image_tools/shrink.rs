//! `ShrinkPanel` for PNG `TextQueueLine` metadata deduplication (`comfy_core::shrink::shrink_metadata`).
//!
//! Defaults to `DryRun` mode and `recursive = true`. Streams progress via `async_channel` into
//! `Progress`, requires `AlertDialog` confirmation before `Apply`, renders the skip breakdown
//! (`noQueueNode`, `noParameters`, `nothingToRewrite`, `noSaving`), `Biggest savings` samples,
//! and applies failure-retaining queue clear (`apply && shrunk > 0 && error_count == 0`).

use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use comfy_core::scanner::scan_paths_blocking;
use comfy_core::shrink::{self, ShrinkReport};
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, rgba, Context, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, Styled, Task, Window,
};

use crate::app_state::{bidi_ltr_path, ToastLevel};
use crate::image_tools::converter::{merge_queue_files, normalize_queue_path, LIST_RENDER_CAP};
use crate::startup::CoreServices;
use crate::theme;
use crate::tokio_bridge::{spawn_gpui_event_pump, AppTokioRuntime};
use crate::views::{ActionSink, ShellViewAction};
use crate::win32_shell;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShrinkMode {
    #[default]
    DryRun,
    Apply,
}

pub fn skip_label(id: &str) -> &str {
    match id {
        "noQueueNode" => "no batch queue to remove",
        "noParameters" => "prompt not recorded — left alone",
        "nothingToRewrite" => "queue node present, nothing to replace",
        "noSaving" => "already shrunk",
        _ => id,
    }
}

pub fn format_bytes_human(bytes: u64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if (bytes as f64) >= GB {
        format!("{:.2} GB", bytes as f64 / GB)
    } else {
        format!("{:.1} MB", bytes as f64 / MB)
    }
}

pub fn should_clear_queue_after_shrink(mode: ShrinkMode, report: &ShrinkReport) -> bool {
    mode == ShrinkMode::Apply && report.shrunk > 0 && report.error_count == 0
}

fn file_name_of(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.to_string())
}

pub struct ShrinkPanel {
    core: Arc<CoreServices>,
    tokio_rt: Arc<AppTokioRuntime>,
    sink: ActionSink,
    pub files: Vec<String>,
    pub recursive: bool,
    pub mode: ShrinkMode,
    pub running: bool,
    pub progress: f32,
    pub report: Option<ShrinkReport>,
    pub report_mode: ShrinkMode,
    pub queue_limit: usize,
    viewer_folder: Option<String>,
    _progress_task: Option<Task<()>>,
}

impl ShrinkPanel {
    pub fn new(
        core: Arc<CoreServices>,
        tokio_rt: Arc<AppTokioRuntime>,
        sink: ActionSink,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self {
            core,
            tokio_rt,
            sink,
            files: Vec::new(),
            recursive: true,
            mode: ShrinkMode::DryRun,
            running: false,
            progress: 0.0,
            report: None,
            report_mode: ShrinkMode::DryRun,
            queue_limit: LIST_RENDER_CAP,
            viewer_folder: None,
            _progress_task: None,
        }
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
        let initial_dir = self.dialog_initial_dir();
        let fut = win32_shell::open_files_dialog_with_filter_at(
            window,
            "Select PNG Files",
            "PNG",
            &["png"],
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
                    this.report = None;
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
            "Select Folder of PNG Files",
            initial_dir.as_deref(),
        );
        let db = Arc::clone(&self.core.db);
        let recursive = self.recursive;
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
                            .is_some_and(|e| e.eq_ignore_ascii_case("png"))
                    })
                    .collect::<Vec<String>>()
            });
            let pngs = bg.await;
            let total_found = pngs.len();
            let _ = async_cx.update(|window, cx| {
                let added = weak
                    .update(cx, |this, cx| {
                        let added = merge_queue_files(&mut this.files, pngs);
                        this.report = None;
                        cx.notify();
                        added
                    })
                    .unwrap_or(0);
                let msg = if added == total_found {
                    format!("Added {added} PNG file(s)")
                } else {
                    format!(
                        "Added {added} PNG file(s) — {} already queued",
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
        if self.mode == ShrinkMode::Apply {
            let count = self.files.len();
            let plural = if count != 1 { "s" } else { "" };
            let weak = cx.entity().downgrade();
            window.open_alert_dialog(cx, move |alert, _, _| {
                let weak_ok = weak.clone();
                alert
                    .confirm()
                    .centered()
                    .width(px(460.))
                    .title("Shrink metadata")
                    .description(format!(
                        "Rewrite the metadata of {count} PNG file{plural} in place? The removed batch queue cannot be restored."
                    ))
                    .ok_text("Shrink Files")
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("Cancel")
                    .on_ok(move |_, window, cx| {
                        let _ = weak_ok.update(cx, |this, cx| {
                            this.start_shrink(window, cx);
                        });
                        true
                    })
            });
            return;
        }
        self.start_shrink(window, cx);
    }

    pub fn start_shrink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running || self.files.is_empty() {
            return;
        }
        let run_mode = self.mode;
        let dry_run = run_mode == ShrinkMode::DryRun;
        self.running = true;
        self.progress = 0.0;
        self.report = None;

        let (prog_tx, prog_rx) = self.tokio_rt.bridge_stream::<f32>(128);
        let ent = cx.entity();
        self._progress_task = Some(spawn_gpui_event_pump(prog_rx, &ent, cx, |pct, this, cx| {
            this.progress = pct.clamp(0.0, 100.0);
            cx.notify();
        }));
        cx.notify();

        let paths = self.files.clone();
        let sink = Rc::clone(&self.sink);
        let weak = cx.entity().downgrade();

        let bg = cx.background_executor().spawn(async move {
            shrink::shrink_metadata(&paths, dry_run, move |pct| {
                let _ = prog_tx.try_send(pct);
            })
        });

        cx.spawn_in(window, async move |_, async_cx| {
            let report = bg.await;
            let _ = async_cx.update(|window, cx| {
                let saved = report.orig_bytes.saturating_sub(report.new_bytes);
                let msg = if run_mode == ShrinkMode::DryRun {
                    format!(
                        "{} file(s) would shrink — {} to reclaim",
                        report.shrunk,
                        format_bytes_human(saved)
                    )
                } else {
                    format!(
                        "{} file(s) shrunk — {} reclaimed",
                        report.shrunk,
                        format_bytes_human(saved)
                    )
                };
                let level = if report.error_count > 0 {
                    ToastLevel::Error
                } else {
                    ToastLevel::Success
                };
                let _ = weak.update(cx, |this, cx| {
                    this.running = false;
                    this.progress = 0.0;
                    this._progress_task = None;
                    if should_clear_queue_after_shrink(run_mode, &report) {
                        this.files.clear();
                    }
                    this.report_mode = run_mode;
                    this.report = Some(report);
                    cx.notify();
                });
                sink(
                    ShellViewAction::ShowToast {
                        message: msg,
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

impl Render for ShrinkPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let file_count = self.files.len();

        let config_top = div()
            .id("shrink-config-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .p_3()
            .flex()
            .flex_col()
            .gap_3()
            .child(section_label("What this does"))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("A batch prompt node stores its whole queue inside every image it makes — twice, in workflow and prompt. Replacing it with the one prompt the image used takes roughly 75% off the file. Pixels are copied byte for byte, and the file keeps its original timestamp."),
            )
            .child(section_label("Run"))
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
                        Button::new("shrink-mode-dry")
                            .xsmall()
                            .with_variant(if self.mode == ShrinkMode::DryRun {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Ghost
                            })
                            .flex_1()
                            .disabled(self.running)
                            .label("Dry run")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mode = ShrinkMode::DryRun;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("shrink-mode-apply")
                            .xsmall()
                            .with_variant(if self.mode == ShrinkMode::Apply {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Ghost
                            })
                            .flex_1()
                            .disabled(self.running)
                            .label("Apply")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mode = ShrinkMode::Apply;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(if self.mode == ShrinkMode::Apply {
                        rgb(theme::ACCENT_AMBER_TEXT)
                    } else {
                        rgb(theme::TEXT_MUTED)
                    })
                    .child(if self.mode == ShrinkMode::Apply {
                        "Rewrites each file in place. The removed queue is not recoverable — dry-run first."
                    } else {
                        "Reports what would be saved without touching anything."
                    }),
            )
            .child(section_label("Left alone"))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("A file whose parameters chunk cannot be read is skipped. The queue itself cannot say which line produced the image, so the tool refuses to guess."),
            );

        let mut config_bottom = div()
            .p_3()
            .border_t_1()
            .border_color(rgba(theme::BORDER_SUBTLE))
            .bg(rgb(theme::SOLID_PANEL))
            .flex()
            .flex_col()
            .gap_2();

        if self.running {
            config_bottom =
                config_bottom.child(Progress::new("shrink-progress").value(self.progress));
        }

        if let Some(report) = &self.report {
            if !self.running {
                let saved = report.orig_bytes.saturating_sub(report.new_bytes);
                let pct = if report.orig_bytes > 0 {
                    (saved as f64 / report.orig_bytes as f64) * 100.0
                } else {
                    0.0
                };
                let has_err = report.error_count > 0;

                let mut headline = if self.report_mode == ShrinkMode::DryRun {
                    format!("{} would shrink", report.shrunk)
                } else {
                    format!("{} shrunk", report.shrunk)
                };
                if report.shrunk > 0 {
                    headline.push_str(&format!(
                        " · {} → {} (−{pct:.1}%)",
                        format_bytes_human(report.orig_bytes),
                        format_bytes_human(report.new_bytes)
                    ));
                }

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
                            .child(headline),
                    );

                let mut skipped_items: Vec<(&String, &usize)> = report.skipped.iter().collect();
                skipped_items.sort_by(|a, b| a.0.cmp(b.0));
                for (id, count) in skipped_items {
                    status_box = status_box.child(
                        div()
                            .text_xs()
                            .text_color(if id == "noParameters" {
                                rgb(theme::ACCENT_AMBER_TEXT)
                            } else {
                                rgb(theme::TEXT_SECONDARY)
                            })
                            .child(format!("{count} skipped — {}", skip_label(id))),
                    );
                }

                if report.error_count > 0 {
                    status_box = status_box.child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::ACCENT_RED_TEXT))
                            .child(format!("{} error(s):", report.error_count)),
                    );
                    for err in report.errors.iter().take(3) {
                        status_box = status_box.child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_SECONDARY))
                                .child(err.clone()),
                        );
                    }
                }
                for warn in report.warnings.iter().take(2) {
                    status_box = status_box.child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(warn.clone()),
                    );
                }

                config_bottom = config_bottom.child(status_box);

                if self.report_mode == ShrinkMode::DryRun && report.shrunk > 0 {
                    let unreadable = report.skipped.get("noParameters").copied().unwrap_or(0);
                    let prompt_note = if unreadable > 0 {
                        format!(
                            "{unreadable} file(s) have no recorded prompt and will stay as they are. Switch Mode to Apply to write these changes."
                        )
                    } else {
                        "Every queued file has a recorded prompt. Switch Mode to Apply to write these changes.".to_string()
                    };
                    config_bottom = config_bottom.child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(prompt_note),
                    );
                }
            }
        }

        let run_label = if self.running {
            if self.mode == ShrinkMode::DryRun {
                "Analysing…".to_string()
            } else {
                "Shrinking…".to_string()
            }
        } else {
            let verb = if self.mode == ShrinkMode::DryRun {
                "Analyse"
            } else {
                "Shrink"
            };
            format!(
                "{verb} {file_count} file{}",
                if file_count != 1 { "s" } else { "" }
            )
        };

        config_bottom = config_bottom.child(
            Button::new("shrink-run")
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
                    .child(format!("{file_count} PNG files")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Button::new("shrink-add-files")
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
                        Button::new("shrink-add-folder")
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
                        Button::new("shrink-sub-toggle")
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
                            Button::new("shrink-clear")
                                .xsmall()
                                .ghost()
                                .disabled(self.running)
                                .label("Clear")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.files.clear();
                                    this.report = None;
                                    this.queue_limit = LIST_RENDER_CAP;
                                    cx.notify();
                                })),
                        )
                    }),
            );

        let mut queue_list = div()
            .id("shrink-queue-scroll")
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
                    .child("No PNG files — add them with Files or Folder"),
            );
        } else {
            for (ix, path) in self.files.iter().take(self.queue_limit).enumerate() {
                let p_remove = path.clone();
                let fname = bidi_ltr_path(&file_name_of(path));
                queue_list = queue_list.child(
                    div()
                        .id(("shrink-q-row", ix))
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
                            Button::new(("shrink-rm", ix))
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
                            Button::new("shrink-show-more")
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

        if let Some(report) = &self.report {
            if !report.samples.is_empty() && !self.running {
                let extra = if report.shrunk > report.samples.len() {
                    format!(" of {}", report.shrunk)
                } else {
                    String::new()
                };
                let mut samples_box = div()
                    .id("shrink-samples-scroll")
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
                        "Biggest savings ({}{extra})",
                        report.samples.len()
                    )));
                for sample in report.samples.iter().take(200) {
                    let fname = bidi_ltr_path(&file_name_of(&sample.path));
                    samples_box = samples_box.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_1()
                            .text_xs()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_color(rgb(theme::TEXT_SECONDARY))
                                    .child(SharedString::from(fname)),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(rgb(theme::ACCENT_GREEN_TEXT))
                                    .child(format!(
                                        "{} → {}",
                                        format_bytes_human(sample.orig_size),
                                        format_bytes_human(sample.new_size)
                                    )),
                            ),
                    );
                }
                right_col = right_col.child(samples_box);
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
    use std::sync::Mutex;

    #[test]
    fn image_tools_shrink_skip_labels_and_failure_retaining_queue_clear() {
        assert_eq!(skip_label("noQueueNode"), "no batch queue to remove");
        assert_eq!(
            skip_label("noParameters"),
            "prompt not recorded — left alone"
        );
        assert_eq!(
            skip_label("nothingToRewrite"),
            "queue node present, nothing to replace"
        );
        assert_eq!(skip_label("noSaving"), "already shrunk");

        let dry_ok = ShrinkReport {
            scanned: 2,
            shrunk: 2,
            error_count: 0,
            ..Default::default()
        };
        assert!(!should_clear_queue_after_shrink(
            ShrinkMode::DryRun,
            &dry_ok
        ));
        assert!(should_clear_queue_after_shrink(ShrinkMode::Apply, &dry_ok));

        let apply_zero = ShrinkReport {
            scanned: 2,
            shrunk: 0,
            error_count: 0,
            ..Default::default()
        };
        assert!(!should_clear_queue_after_shrink(
            ShrinkMode::Apply,
            &apply_zero
        ));

        let apply_with_err = ShrinkReport {
            scanned: 2,
            shrunk: 1,
            error_count: 1,
            ..Default::default()
        };
        assert!(!should_clear_queue_after_shrink(
            ShrinkMode::Apply,
            &apply_with_err
        ));
    }

    #[gpui_kit::test]
    fn image_tools_shrink_panel_defaults_recursive_true_and_dry_run(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let app_dir = tempfile::tempdir().unwrap();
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
            ShrinkPanel::new(Arc::clone(&core), Arc::clone(&tokio_rt), sink, window, cx)
        });
        let panel = wh.root(cx).unwrap();
        panel.read_with(cx, |p, _| {
            assert!(p.recursive);
            assert_eq!(p.mode, ShrinkMode::DryRun);
            assert_eq!(p.queue_limit, LIST_RENDER_CAP);
            assert!(p.files.is_empty());
        });
    }
}
