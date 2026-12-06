//! Debug panel (`Ctrl+Alt+D` toggle, Escape via `escape_stack`):
//! `comfy_core::logging::read_logs(&app_data_dir, 100)`, `DbState::status`,
//! `MobileServerController::status()`, `Refresh`, and `Initialize Database` confirmation.

use std::path::Path;

use comfy_core::db::{DbState, DbStatus};
use comfy_core::logging;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::{
    Disableable as _, IconName, Sizable as _, StyledExt as _, WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, rgba, App, InteractiveElement, ParentElement, StatefulInteractiveElement as _,
    Styled, Window,
};
use mobile_core::MobileServerStatus;

use crate::theme::{ComfyTheme, ACCENT_AMBER_TEXT, ACCENT_GREEN_TEXT, ACCENT_RED_TEXT};
use crate::views::{bidi_ltr_path, ActionSink, ShellViewAction};

pub const DEBUG_LOG_LINE_LIMIT: usize = 100;

/// Pure diagnostic snapshot rendered by [`render_debug_panel`].
#[derive(Debug, Clone, Default)]
pub struct DebugPanelState {
    pub folder_path: Option<String>,
    pub logs: String,
    pub db_status: Option<DbStatus>,
    pub mobile_status: MobileServerStatus,
    pub loading: bool,
    pub last_error: Option<String>,
}

impl DebugPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Refresh logs (`read_logs(&app_data_dir, 100)`), DB status, and mobile server status.
    pub fn refresh_from_services(
        &mut self,
        app_data_dir: &Path,
        db: &DbState,
        folder_path: Option<&str>,
        mobile_status: MobileServerStatus,
    ) {
        self.loading = false;
        self.folder_path = folder_path.map(ToOwned::to_owned);
        self.mobile_status = mobile_status;
        self.last_error = None;

        match logging::read_logs(app_data_dir, DEBUG_LOG_LINE_LIMIT) {
            Ok(text) => self.logs = text,
            Err(err) => {
                self.logs = format!("Failed to read logs: {err}");
                self.last_error = Some(err);
            }
        }

        match db.status(folder_path.unwrap_or("")) {
            Ok(status) => self.db_status = Some(status),
            Err(err) => {
                self.db_status = None;
                self.last_error = Some(err);
            }
        }
    }

    /// Execute `db.clear()` and refresh the snapshot.
    pub fn clear_and_refresh(
        &mut self,
        app_data_dir: &Path,
        db: &DbState,
        folder_path: Option<&str>,
        mobile_status: MobileServerStatus,
    ) -> Result<(), String> {
        db.clear()?;
        self.refresh_from_services(app_data_dir, db, folder_path, mobile_status);
        Ok(())
    }
}

/// Open the confirmation `AlertDialog` before clearing the SQLite v3 index.
pub fn open_initialize_db_confirm_dialog(
    window: &mut Window,
    cx: &mut App,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
) {
    let on_confirm = std::rc::Rc::new(on_confirm);
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let on_confirm = std::rc::Rc::clone(&on_confirm);
        alert
            .confirm()
            .title("Clear database")
            .description(
                "Are you sure you want to CLEAR the entire image database? This cannot be undone and will trigger full re-indexing of all folders.",
            )
            .ok_text("Initialize Database")
            .ok_variant(ButtonVariant::Danger)
            .cancel_text("Cancel")
            .width(px(460.))
            .on_ok(move |_, window, cx| {
                on_confirm(window, cx);
                true
            })
    });
}

/// Open the confirmation `AlertDialog` dispatching [`ShellViewAction::ConfirmInitializeDatabase`].
pub fn open_initialize_db_confirm_with_sink(window: &mut Window, cx: &mut App, sink: ActionSink) {
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let sink_ok = sink.clone();
        alert
            .confirm()
            .title("Clear database")
            .description(
                "Are you sure you want to CLEAR the entire image database? This cannot be undone and will trigger full re-indexing of all folders.",
            )
            .ok_text("Initialize Database")
            .ok_variant(ButtonVariant::Danger)
            .cancel_text("Cancel")
            .width(px(460.))
            .on_ok(move |_, window, cx| {
                sink_ok(ShellViewAction::ConfirmInitializeDatabase, window, cx);
                true
            })
    });
}

/// Render the floating bottom-left `DebugPanel` overlay.
pub fn render_debug_panel(state: &DebugPanelState, sink: ActionSink) -> gpui_kit::Div {
    let sink_refresh = sink.clone();
    let sink_close = sink.clone();
    let sink_init = sink;

    let folder_display = state
        .folder_path
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(bidi_ltr_path)
        .unwrap_or_else(|| "None".to_string());

    let mobile_badge = if state.mobile_status.running {
        let url = state
            .mobile_status
            .url
            .as_deref()
            .unwrap_or("Running (URL pending)");
        if state.mobile_status.local_only {
            format!("Running (localhost) · {url}")
        } else {
            format!("Running (LAN) · {url}")
        }
    } else if let Some(err) = state.mobile_status.last_error.as_deref() {
        format!("Error: {err}")
    } else {
        "Stopped".to_string()
    };

    let mobile_color = if state.mobile_status.running {
        rgb(ACCENT_GREEN_TEXT)
    } else if state.mobile_status.last_error.is_some() {
        rgb(ACCENT_RED_TEXT)
    } else {
        rgb(0xa3a3a3)
    };

    let logs_text = if state.logs.trim().is_empty() {
        "Waiting for logs...".to_string()
    } else {
        state.logs.clone()
    };

    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .px_4()
        .py_2p5()
        .bg(ComfyTheme::solid_base())
        .border_b_1()
        .border_color(ComfyTheme::border_subtle())
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .font_semibold()
                .text_color(rgb(ACCENT_AMBER_TEXT))
                .child(IconName::SquareTerminal)
                .child("Backend Debugger"),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    Button::new("debug-panel-refresh")
                        .xsmall()
                        .ghost()
                        .disabled(state.loading)
                        .icon(IconName::RefreshCw)
                        .on_click(move |_, window, cx| {
                            sink_refresh(ShellViewAction::RefreshDebugLogs, window, cx);
                        }),
                )
                .child(
                    Button::new("debug-panel-close")
                        .xsmall()
                        .ghost()
                        .icon(IconName::Close)
                        .on_click(move |_, window, cx| {
                            sink_close(ShellViewAction::ToggleDebugPanel, window, cx);
                        }),
                ),
        );

    let db_section = if let Some(ref status) = state.db_status {
        let db_path = status
            .db_path
            .as_deref()
            .map(bidi_ltr_path)
            .unwrap_or_else(|| "N/A".to_string());
        let mut samples_col = div().flex().flex_col().gap_1();
        if status.samples.is_empty() {
            samples_col = samples_col.child(
                div()
                    .text_xs()
                    .text_color(ComfyTheme::text_muted())
                    .child("No indexed paths yet."),
            );
        } else {
            for sample in &status.samples {
                samples_col = samples_col.child(
                    div()
                        .p_1p5()
                        .rounded_md()
                        .bg(ComfyTheme::solid_base())
                        .border_1()
                        .border_color(ComfyTheme::border_subtle())
                        .text_xs()
                        .text_color(ComfyTheme::text_secondary())
                        .child(bidi_ltr_path(sample)),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .p_2p5()
                            .rounded_lg()
                            .bg(ComfyTheme::solid_base())
                            .border_1()
                            .border_color(ComfyTheme::border_subtle())
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(ComfyTheme::text_muted())
                                    .child("Total Indexed"),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(ComfyTheme::accent_blue_text())
                                    .child(status.total_images.to_string()),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .p_2p5()
                            .rounded_lg()
                            .bg(ComfyTheme::solid_base())
                            .border_1()
                            .border_color(ComfyTheme::border_subtle())
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(ComfyTheme::text_muted())
                                    .child("In Current Folder"),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(rgb(ACCENT_GREEN_TEXT))
                                    .child(status.folder_images.to_string()),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(ComfyTheme::text_muted())
                            .child("DB File Path"),
                    )
                    .child(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(ComfyTheme::solid_base())
                            .border_1()
                            .border_color(ComfyTheme::border_subtle())
                            .text_xs()
                            .text_color(ComfyTheme::text_secondary())
                            .child(db_path),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(ComfyTheme::text_muted())
                            .child("Sample Paths in DB"),
                    )
                    .child(samples_col),
            )
    } else {
        div()
            .py_4()
            .text_xs()
            .text_color(ComfyTheme::text_muted())
            .child("No Database Status Data")
    };

    let body = div()
        .id("debug-panel-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(ComfyTheme::text_muted())
                        .child("Active Folder"),
                )
                .child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(ComfyTheme::solid_base())
                        .border_1()
                        .border_color(ComfyTheme::border_subtle())
                        .text_xs()
                        .text_color(ComfyTheme::text_secondary())
                        .child(folder_display),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(ComfyTheme::text_muted())
                        .child("Mobile Feed Server"),
                )
                .child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(ComfyTheme::solid_base())
                        .border_1()
                        .border_color(ComfyTheme::border_subtle())
                        .text_xs()
                        .text_color(mobile_color)
                        .child(mobile_badge),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(ComfyTheme::text_muted())
                        .child("Backend Logs (Recent 100 lines)"),
                )
                .child(
                    div()
                        .id("debug-panel-logs-scroll")
                        .h(px(160.))
                        .overflow_y_scroll()
                        .p_2()
                        .rounded_md()
                        .bg(ComfyTheme::solid_base())
                        .border_1()
                        .border_color(ComfyTheme::border_subtle())
                        .text_xs()
                        .text_color(ComfyTheme::text_secondary())
                        .child(logs_text),
                ),
        )
        .when_some(state.last_error.clone(), |this, err| {
            this.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(ComfyTheme::tint_danger())
                    .border_1()
                    .border_color(rgba(0xef44444d))
                    .text_xs()
                    .text_color(rgb(ACCENT_RED_TEXT))
                    .child(err),
            )
        })
        .child(db_section);

    let footer = div()
        .p_3()
        .bg(ComfyTheme::solid_base())
        .border_t_1()
        .border_color(ComfyTheme::border_subtle())
        .child(
            Button::new("debug-panel-init-db")
                .small()
                .danger()
                .disabled(state.loading)
                .icon(IconName::HardDrive)
                .label("Initialize Database")
                .on_click(move |_, window, cx| {
                    open_initialize_db_confirm_with_sink(window, cx, sink_init.clone());
                }),
        );

    div()
        .w(px(460.))
        .max_h(px(600.))
        .flex()
        .flex_col()
        .rounded_xl()
        .overflow_hidden()
        .bg(ComfyTheme::solid_panel())
        .border_1()
        .border_color(ComfyTheme::border_default())
        .shadow_lg()
        .child(header)
        .child(body)
        .child(footer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use comfy_core::types::{ImageInfo, ImageMetadata};
    use gpui_kit::{
        size, Context as GpuiContext, IntoElement, Render, TestAppContext, VisualTestContext,
    };
    use std::io::Write;
    use std::rc::Rc;
    use tempfile::tempdir;

    #[test]
    fn view_debug_panel_reads_logs_db_stats_mobile_status_and_clears_db() {
        let app_dir = tempdir().unwrap();
        let log_path = app_dir.path().join(logging::LOG_FILE_NAME);
        {
            let mut f = std::fs::File::create(&log_path).unwrap();
            for i in 0..120 {
                writeln!(f, "line-{i:03}: debug entry").unwrap();
            }
        }

        let db = DbState::open(app_dir.path()).unwrap();
        let img_a = comfy_core::paths::normalize_path(
            &app_dir.path().join("folder_a/img1.png").to_string_lossy(),
        );
        let img_b = comfy_core::paths::normalize_path(
            &app_dir.path().join("folder_b/img2.png").to_string_lossy(),
        );
        let folder_a = comfy_core::paths::normalize_folder_scope(
            &app_dir.path().join("folder_a").to_string_lossy(),
        );

        {
            let mut g = db.0.lock().unwrap();
            let conn = g.as_mut().unwrap();
            conn.insert_image(
                &ImageInfo {
                    path: img_a.clone(),
                    name: "img1.png".into(),
                    mtime: 10,
                    size: 100,
                },
                &ImageMetadata::default(),
            )
            .unwrap();
            conn.insert_image(
                &ImageInfo {
                    path: img_b.clone(),
                    name: "img2.png".into(),
                    mtime: 11,
                    size: 100,
                },
                &ImageMetadata::default(),
            )
            .unwrap();
        }

        let mobile_status = MobileServerStatus {
            running: true,
            bound_port: Some(4882),
            local_only: false,
            url: Some("http://192.168.1.10:4882".into()),
            last_error: None,
        };

        let mut panel = DebugPanelState::new();
        panel.refresh_from_services(app_dir.path(), &db, Some(&folder_a), mobile_status.clone());

        assert_eq!(panel.logs.lines().count(), 100);
        assert!(panel.logs.contains("line-119"));
        assert!(!panel.logs.contains("line-000"));
        let status = panel.db_status.as_ref().unwrap();
        assert_eq!(status.total_images, 2);
        assert_eq!(status.folder_images, 1);
        assert!(status.db_path.is_some());
        assert_eq!(
            panel.mobile_status.url.as_deref(),
            Some("http://192.168.1.10:4882")
        );

        panel
            .clear_and_refresh(app_dir.path(), &db, Some(&folder_a), mobile_status)
            .unwrap();
        let cleared_status = panel.db_status.as_ref().unwrap();
        assert_eq!(cleared_status.total_images, 0);
        assert_eq!(cleared_status.folder_images, 0);
    }

    #[gpui_kit::test]
    fn view_debug_panel_renders_without_panic(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        struct DebugHarness {
            state: DebugPanelState,
        }
        impl Render for DebugHarness {
            fn render(&mut self, _w: &mut Window, _cx: &mut GpuiContext<Self>) -> impl IntoElement {
                let sink: ActionSink = Rc::new(|_, _, _| {});
                div()
                    .size_full()
                    .child(render_debug_panel(&self.state, sink))
            }
        }

        let wh = cx.open_window(size(px(640.), px(720.)), |_, _| DebugHarness {
            state: DebugPanelState {
                folder_path: Some(r"C:\한글\2026_set".into()),
                logs: "2026-11-29 [INFO] booted".into(),
                db_status: Some(DbStatus {
                    total_images: 12,
                    folder_images: 4,
                    samples: vec!["C:/한글/2026_set/01.png".into()],
                    db_path: Some("C:/appdata/.image_manager_v3.db".into()),
                }),
                mobile_status: MobileServerStatus::default(),
                loading: false,
                last_error: None,
            },
        });
        let vcx = VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();
    }
}
