//! Shared confirmation modals (`Auto-Classify`, `Move NSFW`, `Save Search Results`,
//! `Initialize DB`, `Permanent Delete`) and OLE/`WM_DROPFILES` drop-guard helpers.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use comfy_core::db::DbState;
use comfy_core::file_ops;
use comfy_core::nsfw::{plan_nsfw_moves, NsfwMatcher};
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::WindowExt as _;
use gpui_kit::{div, px, App, AppContext as _, IntoElement, ParentElement, Styled, Window};

use crate::app_state::{
    bidi_ltr_path, ActiveOverlay, AutoClassifyPreview, FolderActionKind, MoveNsfwPreview,
    PromptStudioTab, ToastLevel,
};
use crate::startup::CoreServices;
use crate::views::{ActionSink, ShellViewAction};

pub fn render_dialogs_placeholder() -> impl IntoElement {
    div().child("Dialogs")
}

/// Guard check ensuring folder-level actions never execute without a confirmation payload.
pub fn requires_confirmation(kind: FolderActionKind) -> bool {
    matches!(
        kind,
        FolderActionKind::AutoClassify
            | FolderActionKind::MoveNsfw
            | FolderActionKind::MoveToNas
    )
}

/// Guard for `main.rs` OLE / `WM_DROPFILES` drop handling: rejects external folder/file drops
/// while any `Dialog`/`AlertDialog` or non-`None` shell overlay is open.
pub fn should_accept_external_drop(has_active_dialog: bool, has_active_overlay: bool) -> bool {
    !has_active_dialog && !has_active_overlay
}

/// Overlay-aware drop guard for `main.rs`: allows external drops when `!has_active_dialog` and
/// either no overlay is open (`ActiveOverlay::None`) or `Prompt Studio -> Workshop` is active
/// (routing dropped paths to Workshop inputs instead of blocking).
pub fn should_accept_drop_for_overlay(has_active_dialog: bool, overlay: &ActiveOverlay) -> bool {
    if has_active_dialog {
        return false;
    }
    matches!(
        overlay,
        ActiveOverlay::None | ActiveOverlay::PromptStudio(PromptStudioTab::Workshop)
    )
}

/// Sanitize a search query into a valid single folder name under the active directory,
/// matching `Sidebar.tsx::sanitizeSearchFolderName`.
pub fn sanitize_search_folder_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_sep = false;
    for ch in raw.chars() {
        if matches!(
            ch,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'..='\x1f'
        ) {
            continue;
        }
        if ch.is_whitespace() || ch == '_' {
            if !prev_sep {
                out.push('_');
                prev_sep = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_sep = false;
        }
    }
    let trimmed = out
        .trim_matches(|c: char| c == '.' || c.is_whitespace() || c == '_')
        .to_string();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "filtered_results".to_string()
    } else {
        trimmed
    }
}

/// Run [`file_ops::preview_auto_classify`] and build a deterministic, sorted [`AutoClassifyPreview`].
pub fn build_auto_classify_preview(
    db: &DbState,
    folder: &str,
    recursive: bool,
) -> Result<AutoClassifyPreview, String> {
    let plan = file_ops::preview_auto_classify(db, Path::new(folder), recursive)?;
    let mut folder_summary: Vec<(String, usize)> = plan.folder_summary.into_iter().collect();
    folder_summary.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    Ok(AutoClassifyPreview {
        folder: comfy_core::normalize_folder_scope(folder),
        recursive,
        total_moved: plan.total_moved,
        folder_summary,
        non_undoable: true,
    })
}

/// Validate `nsfw_tags` (non-empty) and build [`MoveNsfwPreview`] for `<root>/nsfw`.
/// When `db` is supplied, also runs [`plan_nsfw_moves`] to compute exact counts.
pub fn build_move_nsfw_preview(
    db: Option<&DbState>,
    folder: &str,
    recursive: bool,
    nsfw_tags: &[String],
) -> Result<MoveNsfwPreview, String> {
    let cleaned_tags: Vec<String> = nsfw_tags
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if cleaned_tags.is_empty() {
        return Err("No NSFW keywords configured (set them in Settings).".to_string());
    }

    let norm_folder = comfy_core::normalize_folder_scope(folder);
    let (planned_moves, scanned) = if let Some(db) = db {
        let matcher = NsfwMatcher::new(&cleaned_tags);
        match plan_nsfw_moves(db, Path::new(&norm_folder), recursive, &matcher) {
            Ok(plan) => (Some(plan.to_move.len()), Some(plan.scanned)),
            Err(_) => (None, None),
        }
    } else {
        (None, None)
    };

    Ok(MoveNsfwPreview {
        folder: norm_folder,
        recursive,
        target_subdir: "nsfw".to_string(),
        tag_count: cleaned_tags.len(),
        planned_moves,
        scanned,
    })
}

pub fn format_auto_classify_description(preview: &AutoClassifyPreview) -> String {
    let scope = if preview.recursive {
        "this folder and its subfolders"
    } else {
        "this folder"
    };
    let mut lines = String::new();
    for (name, count) in preview.folder_summary.iter().take(12) {
        lines.push_str(&format!("\n• {name}: {count}"));
    }
    if preview.folder_summary.len() > 12 {
        lines.push_str(&format!(
            "\n• … and {} more subfolder(s)",
            preview.folder_summary.len() - 12
        ));
    }
    let noun = if preview.total_moved == 1 {
        "image file"
    } else {
        "image files"
    };
    format!(
        "Move {} {noun} from {scope} ({}) into the subfolders their name or prompt mentions?\n{lines}\n\nWarning: Files are moved directly on disk. Undo (Ctrl+Z) does not revert auto-classify.",
        preview.total_moved,
        bidi_ltr_path(&preview.folder),
    )
}

pub fn format_move_nsfw_description(preview: &MoveNsfwPreview) -> String {
    let scope = if preview.recursive {
        "Recursive (this folder and subfolders)"
    } else {
        "Current folder only (non-recursive)"
    };
    let target = format!(
        "{}/{}",
        preview.folder.trim_end_matches('/'),
        preview.target_subdir
    );
    let count_line = match (preview.planned_moves, preview.scanned) {
        (Some(m), Some(s)) => format!("\nMatched: {m} of {s} indexed image(s)"),
        _ => String::new(),
    };
    format!(
        "Move NSFW-tagged images into {}?\n\nScope: {scope}\nConfigured keywords: {}{count_line}",
        bidi_ltr_path(&target),
        preview.tag_count,
    )
}

struct AutoClassifyConfirmState {
    enable_on_scan: bool,
}

/// Confirmation modal for `Folder Actions -> Auto-Classify`.
///
/// Runs `comfy_core::file_ops::preview_auto_classify` first, shows the subfolder breakdown,
/// non-undoable warning, and `"Auto-classify on new folder scans"` checkbox, then executes
/// `file_ops::auto_classify` on OK and emits `ShowToast` + `ReloadFolder` through `sink`.
#[allow(clippy::too_many_arguments)]
pub fn confirm_auto_classify(
    services: Arc<CoreServices>,
    folder: String,
    recursive: bool,
    initial_enable_on_scan: bool,
    sink: ActionSink,
    on_enable_on_scan: Option<Rc<dyn Fn(bool, &mut Window, &mut App)>>,
    window: &mut Window,
    cx: &mut App,
) {
    let preview = match build_auto_classify_preview(&services.db, &folder, recursive) {
        Ok(p) => p,
        Err(err) => {
            sink(
                ShellViewAction::ShowToast {
                    message: format!("Auto-sort failed: {err}"),
                    level: ToastLevel::Error,
                },
                window,
                cx,
            );
            return;
        }
    };

    if preview.total_moved == 0 {
        sink(
            ShellViewAction::ShowToast {
                message: "Auto-sort: no image mentions a subfolder's name — nothing to move"
                    .to_string(),
                level: ToastLevel::Info,
            },
            window,
            cx,
        );
        return;
    }

    // Constructed ONCE outside `window.open_alert_dialog`'s per-frame render closure.
    let confirm_state = cx.new(|_| AutoClassifyConfirmState {
        enable_on_scan: initial_enable_on_scan,
    });
    let description = format_auto_classify_description(&preview);

    window.open_alert_dialog(cx, move |alert, _, cx| {
        let checked = confirm_state.read(cx).enable_on_scan;
        let state_for_toggle = confirm_state.clone();
        let state_for_ok = confirm_state.clone();
        let services_for_ok = Arc::clone(&services);
        let folder_for_ok = folder.clone();
        let sink_for_ok = Rc::clone(&sink);
        let on_enable_cb = on_enable_on_scan.clone();

        alert
            .confirm()
            .centered()
            .width(px(480.))
            .title("Auto-sort into subfolders")
            .description(description.clone())
            .ok_text("Move Files")
            .ok_variant(ButtonVariant::Danger)
            .cancel_text("Cancel")
            .child(
                div().px_6().pb_2().child(
                    Checkbox::new("confirm-auto-classify-on-scan")
                        .checked(checked)
                        .label("Auto-classify on new folder scans")
                        .on_change(move |next, window, cx| {
                            state_for_toggle.update(cx, |s, cx| {
                                s.enable_on_scan = *next;
                                cx.notify();
                            });
                            window.refresh();
                        }),
                ),
            )
            .on_ok(move |_, window, cx| {
                let enable_on_scan = state_for_ok.read(cx).enable_on_scan;
                if let Some(cb) = &on_enable_cb {
                    cb(enable_on_scan, window, cx);
                }
                match file_ops::auto_classify(
                    &services_for_ok.db,
                    Path::new(&folder_for_ok),
                    recursive,
                ) {
                    Ok(res) if res.total_moved > 0 => {
                        let mut parts: Vec<String> = res
                            .folder_summary
                            .iter()
                            .filter(|(_, c)| **c > 0)
                            .map(|(k, v)| format!("{k}: {v}"))
                            .collect();
                        parts.sort();
                        sink_for_ok(
                            ShellViewAction::ShowToast {
                                message: format!(
                                    "Auto-sorted {} image(s) ({})",
                                    res.total_moved,
                                    parts.join(", ")
                                ),
                                level: ToastLevel::Success,
                            },
                            window,
                            cx,
                        );
                        sink_for_ok(ShellViewAction::ReloadFolder, window, cx);
                    }
                    Ok(_) => {
                        sink_for_ok(
                            ShellViewAction::ShowToast {
                                message: "No images were moved".to_string(),
                                level: ToastLevel::Info,
                            },
                            window,
                            cx,
                        );
                    }
                    Err(err) => {
                        sink_for_ok(
                            ShellViewAction::ShowToast {
                                message: format!("Auto-sort failed: {err}"),
                                level: ToastLevel::Error,
                            },
                            window,
                            cx,
                        );
                    }
                }
                true
            })
    });
}

/// Confirmation modal for `Folder Actions -> Move NSFW`.
///
/// Verifies `nsfw_tags` is non-empty, displays `recursive` scope, target `<root>/nsfw`, and
/// keyword count, then executes `file_ops::classify_nsfw` on OK.
pub fn confirm_move_nsfw(
    services: Arc<CoreServices>,
    folder: String,
    recursive: bool,
    nsfw_tags: Vec<String>,
    sink: ActionSink,
    window: &mut Window,
    cx: &mut App,
) {
    let preview = match build_move_nsfw_preview(Some(&services.db), &folder, recursive, &nsfw_tags)
    {
        Ok(p) => p,
        Err(err) => {
            sink(
                ShellViewAction::ShowToast {
                    message: err,
                    level: ToastLevel::Info,
                },
                window,
                cx,
            );
            return;
        }
    };

    let description = format_move_nsfw_description(&preview);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let services_for_ok = Arc::clone(&services);
        let folder_for_ok = folder.clone();
        let tags_for_ok = nsfw_tags.clone();
        let sink_for_ok = Rc::clone(&sink);

        alert
            .confirm()
            .centered()
            .width(px(460.))
            .title("Move NSFW Images")
            .description(description.clone())
            .ok_text("Move NSFW")
            .ok_variant(ButtonVariant::Danger)
            .cancel_text("Cancel")
            .on_ok(move |_, window, cx| {
                match file_ops::classify_nsfw(
                    &services_for_ok.db,
                    Path::new(&folder_for_ok),
                    recursive,
                    &tags_for_ok,
                ) {
                    Ok(res) if res.moved > 0 => {
                        sink_for_ok(
                            ShellViewAction::ShowToast {
                                message: format!(
                                    "Moved {} NSFW image(s) to /nsfw (scanned {}).",
                                    res.moved, res.scanned
                                ),
                                level: ToastLevel::Success,
                            },
                            window,
                            cx,
                        );
                        sink_for_ok(ShellViewAction::ReloadFolder, window, cx);
                    }
                    Ok(res) => {
                        sink_for_ok(
                            ShellViewAction::ShowToast {
                                message: format!(
                                    "No NSFW images found (scanned {}).",
                                    res.scanned
                                ),
                                level: ToastLevel::Info,
                            },
                            window,
                            cx,
                        );
                    }
                    Err(err) => {
                        sink_for_ok(
                            ShellViewAction::ShowToast {
                                message: format!("Move NSFW failed: {err}"),
                                level: ToastLevel::Error,
                            },
                            window,
                            cx,
                        );
                    }
                }
                true
            })
    });
}

/// Confirmation modal for `"Save N Results"` (`Sidebar` / `FilterPanel`): moves `paths` into
/// `<dest_root>/<sanitized_query>`.
pub fn confirm_save_search_results(
    services: Arc<CoreServices>,
    dest_root: PathBuf,
    paths: Vec<String>,
    query: String,
    sink: ActionSink,
    window: &mut Window,
    cx: &mut App,
) {
    if paths.is_empty() {
        return;
    }
    let folder_name = sanitize_search_folder_name(&query);
    let count = paths.len();
    let dest_display = bidi_ltr_path(&format!(
        "{}/{}",
        comfy_core::normalize_folder_scope(&dest_root.to_string_lossy()).trim_end_matches('/'),
        folder_name
    ));
    let description = format!(
        "Move {count} matching image(s) into subfolder /{folder_name} ({dest_display})?"
    );

    window.open_alert_dialog(cx, move |alert, _, _| {
        let services_for_ok = Arc::clone(&services);
        let dest_root_ok = dest_root.clone();
        let paths_ok = paths.clone();
        let folder_name_ok = folder_name.clone();
        let sink_for_ok = Rc::clone(&sink);

        alert
            .confirm()
            .centered()
            .width(px(460.))
            .title("Save Search Results")
            .description(description.clone())
            .ok_text(format!("Move {count} File(s)"))
            .ok_variant(ButtonVariant::Primary)
            .cancel_text("Cancel")
            .on_ok(move |_, window, cx| {
                match file_ops::move_files_to_folder(
                    &services_for_ok.db,
                    &dest_root_ok,
                    &paths_ok,
                    &folder_name_ok,
                ) {
                    Ok(res) => {
                        let level = if res.failed.is_empty() {
                            ToastLevel::Success
                        } else {
                            ToastLevel::Error
                        };
                        let msg = if res.failed.is_empty() {
                            format!(
                                "Moved {} search result(s) to /{folder_name_ok}.",
                                res.moved.len()
                            )
                        } else {
                            format!(
                                "Moved {} of {} to /{folder_name_ok} ({} failed: {}).",
                                res.moved.len(),
                                paths_ok.len(),
                                res.failed.len(),
                                res.failed[0].error
                            )
                        };
                        sink_for_ok(
                            ShellViewAction::ShowToast {
                                message: msg,
                                level,
                            },
                            window,
                            cx,
                        );
                        sink_for_ok(ShellViewAction::ReloadFolder, window, cx);
                    }
                    Err(err) => {
                        sink_for_ok(
                            ShellViewAction::ShowToast {
                                message: format!("Save search results failed: {err}"),
                                level: ToastLevel::Error,
                            },
                            window,
                            cx,
                        );
                    }
                }
                true
            })
    });
}

/// Confirmation modal for `"Initialize & Rebuild Database"` (calls `db.clear()` and notifies the
/// shell via `ShellViewAction::ConfirmInitializeDatabase` to clear caches and re-scan).
pub fn confirm_init_db(
    services: Arc<CoreServices>,
    sink: ActionSink,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        let services_for_ok = Arc::clone(&services);
        let sink_for_ok = Rc::clone(&sink);

        alert
            .confirm()
            .centered()
            .width(px(460.))
            .title("Initialize & Rebuild Database")
            .description(
                "Are you sure you want to CLEAR the entire image database? \
                 This will reset indexed metadata and trigger full re-indexing of the active folder.",
            )
            .ok_text("Clear & Rebuild")
            .ok_variant(ButtonVariant::Danger)
            .cancel_text("Cancel")
            .on_ok(move |_, window, cx| {
                match services_for_ok.db.clear() {
                    Ok(()) => {
                        sink_for_ok(
                            ShellViewAction::ShowToast {
                                message: "Database initialized. Re-scanning folder…".to_string(),
                                level: ToastLevel::Success,
                            },
                            window,
                            cx,
                        );
                        sink_for_ok(ShellViewAction::ConfirmInitializeDatabase, window, cx);
                    }
                    Err(err) => {
                        sink_for_ok(
                            ShellViewAction::ShowToast {
                                message: format!("Failed to clear database: {err}"),
                                level: ToastLevel::Error,
                            },
                            window,
                            cx,
                        );
                    }
                }
                true
            })
    });
}

/// Confirmation modal for permanent deletion when deleting images already inside `_Trash`.
pub fn confirm_permanent_delete(
    services: Arc<CoreServices>,
    paths: Vec<String>,
    sink: ActionSink,
    window: &mut Window,
    cx: &mut App,
) {
    if paths.is_empty() {
        return;
    }
    let count = paths.len();
    let noun = if count == 1 { "image" } else { "images" };
    let description = format!(
        "Permanently delete {count} {noun} from _Trash?\n\nThis removes the files from disk permanently and cannot be undone."
    );

    window.open_alert_dialog(cx, move |alert, _, _| {
        let services_for_ok = Arc::clone(&services);
        let paths_ok = paths.clone();
        let sink_for_ok = Rc::clone(&sink);

        alert
            .confirm()
            .centered()
            .width(px(440.))
            .title("Permanently Delete")
            .description(description.clone())
            .ok_text("Delete Permanently")
            .ok_variant(ButtonVariant::Danger)
            .cancel_text("Cancel")
            .on_ok(move |_, window, cx| {
                match file_ops::delete_to_trash(&services_for_ok.db, &paths_ok) {
                    Ok(res) if res.failed.is_empty() => {
                        sink_for_ok(
                            ShellViewAction::ShowToast {
                                message: format!("Permanently deleted {} image(s).", res.moved.len()),
                                level: ToastLevel::Info,
                            },
                            window,
                            cx,
                        );
                        sink_for_ok(ShellViewAction::ReloadFolder, window, cx);
                    }
                    Ok(res) => {
                        sink_for_ok(
                            ShellViewAction::ShowToast {
                                message: format!(
                                    "Deleted {}/{} — failed: {}",
                                    res.moved.len(),
                                    paths_ok.len(),
                                    res.failed[0].error
                                ),
                                level: ToastLevel::Error,
                            },
                            window,
                            cx,
                        );
                        sink_for_ok(ShellViewAction::ReloadFolder, window, cx);
                    }
                    Err(err) => {
                        sink_for_ok(
                            ShellViewAction::ShowToast {
                                message: format!("Permanent delete failed: {err}"),
                                level: ToastLevel::Error,
                            },
                            window,
                            cx,
                        );
                    }
                }
                true
            })
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use comfy_core::db::DB;
    use comfy_core::types::{ImageInfo, ImageMetadata};
    use tempfile::tempdir;

    use crate::app_state::{FolderActionConfirm, FolderActionsMenuState};

    #[test]
    fn dialog_folder_actions_require_confirmation_and_menu_guards() {
        assert!(requires_confirmation(FolderActionKind::AutoClassify));
        assert!(requires_confirmation(FolderActionKind::MoveNsfw));
        assert!(requires_confirmation(FolderActionKind::MoveToNas));

        let menu = FolderActionsMenuState {
            has_folder: true,
            has_selection_or_current: true,
            nsfw_tags_configured: false,
        };
        assert!(menu.can_run(FolderActionKind::AutoClassify));
        assert!(!menu.can_run(FolderActionKind::MoveNsfw));
        assert!(menu.can_run(FolderActionKind::MoveToNas));
        let _ = std::any::type_name::<FolderActionConfirm>();
    }

    #[test]
    fn dialog_should_accept_external_drop_respects_dialogs_and_overlays() {
        assert!(should_accept_external_drop(false, false));
        assert!(!should_accept_external_drop(true, false));
        assert!(!should_accept_external_drop(false, true));
        assert!(!should_accept_external_drop(true, true));
    }

    #[test]
    fn dialog_should_accept_drop_for_overlay_allows_workshop_only() {
        use crate::app_state::ImageToolTab;

        assert!(should_accept_drop_for_overlay(false, &ActiveOverlay::None));
        assert!(should_accept_drop_for_overlay(
            false,
            &ActiveOverlay::PromptStudio(PromptStudioTab::Workshop)
        ));
        assert!(!should_accept_drop_for_overlay(
            true,
            &ActiveOverlay::PromptStudio(PromptStudioTab::Workshop)
        ));
        assert!(!should_accept_drop_for_overlay(
            false,
            &ActiveOverlay::PromptStudio(PromptStudioTab::TagTaxonomy)
        ));
        assert!(!should_accept_drop_for_overlay(
            false,
            &ActiveOverlay::PromptStudio(PromptStudioTab::Recombiner)
        ));
        assert!(!should_accept_drop_for_overlay(
            false,
            &ActiveOverlay::PromptStudio(PromptStudioTab::AiComposer)
        ));
        assert!(!should_accept_drop_for_overlay(
            false,
            &ActiveOverlay::ImageTools(ImageToolTab::BatchCrop)
        ));
        assert!(!should_accept_drop_for_overlay(false, &ActiveOverlay::TagRefiner));
        assert!(!should_accept_drop_for_overlay(false, &ActiveOverlay::Settings));
    }

    #[test]
    fn dialog_auto_classify_preview_and_move_nsfw_preview_verify_scopes_and_guards() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("gallery");
        std::fs::create_dir_all(root.join("sunset")).unwrap();
        std::fs::create_dir_all(root.join("beach")).unwrap();

        let p1 = comfy_core::normalize_path(&root.join("a.png").to_string_lossy());
        let p2 = comfy_core::normalize_path(&root.join("b.png").to_string_lossy());
        std::fs::write(&p1, b"x").unwrap();
        std::fs::write(&p2, b"y").unwrap();

        let db = DbState::with(DB::open(&dir.path().join("idx.db")).unwrap());
        let i1 = ImageInfo {
            path: p1,
            name: "a.png".into(),
            mtime: 1,
            size: 1,
        };
        let i2 = ImageInfo {
            path: p2,
            name: "b.png".into(),
            mtime: 2,
            size: 1,
        };
        let m1 = ImageMetadata {
            prompt: Some("1girl, sunset, nude".into()),
            ..Default::default()
        };
        let m2 = ImageMetadata {
            prompt: Some("1girl, beach".into()),
            ..Default::default()
        };
        db.write(|c| {
            c.insert_images_batch(vec![(&i1, m1), (&i2, m2)])
                .map_err(|e| e.to_string())
        })
        .unwrap();

        let ac = build_auto_classify_preview(&db, &root.to_string_lossy(), false).unwrap();
        assert!(ac.non_undoable);
        assert_eq!(ac.total_moved, 2);
        assert_eq!(ac.folder_summary.len(), 2);
        let desc = format_auto_classify_description(&ac);
        assert!(desc.contains("Undo (Ctrl+Z) does not revert auto-classify"));

        // Empty NSFW tags must be rejected
        assert!(build_move_nsfw_preview(Some(&db), &root.to_string_lossy(), true, &[]).is_err());
        assert!(build_move_nsfw_preview(
            Some(&db),
            &root.to_string_lossy(),
            true,
            &["  ".to_string()]
        )
        .is_err());

        let nsfw = build_move_nsfw_preview(
            Some(&db),
            &root.to_string_lossy(),
            true,
            &["nude".to_string(), "nsfw".to_string()],
        )
        .unwrap();
        assert_eq!(nsfw.target_subdir, "nsfw");
        assert!(nsfw.recursive);
        assert_eq!(nsfw.tag_count, 2);
        assert_eq!(nsfw.planned_moves, Some(1));
        assert_eq!(nsfw.scanned, Some(2));
        let nsfw_desc = format_move_nsfw_description(&nsfw);
        assert!(nsfw_desc.contains("Recursive"));
        assert!(nsfw_desc.contains("nsfw"));
    }

    #[test]
    fn dialog_sanitize_search_folder_name_and_permanent_delete_and_init_db() {
        assert_eq!(sanitize_search_folder_name("1girl, blue eyes"), "1girl,_blue_eyes");
        assert_eq!(sanitize_search_folder_name("  ..foo/bar\\:*?\"<>|  "), "foobar");
        assert_eq!(sanitize_search_folder_name("..."), "filtered_results");
        assert_eq!(sanitize_search_folder_name("   "), "filtered_results");

        let dir = tempdir().unwrap();
        let root = dir.path().join("out");
        std::fs::create_dir_all(root.join("_Trash")).unwrap();
        let trashed = root.join("_Trash/del.png");
        std::fs::write(&trashed, b"png").unwrap();

        let db = DbState::with(DB::open(&dir.path().join("idx.db")).unwrap());
        let norm_trashed = comfy_core::normalize_path(&trashed.to_string_lossy());
        let info = ImageInfo {
            path: norm_trashed.clone(),
            name: "del.png".into(),
            mtime: 1,
            size: 3,
        };
        db.write(|c| {
            c.insert_image(&info, &ImageMetadata::default())
                .map_err(|e| e.to_string())
        })
        .unwrap();

        assert!(file_ops::has_trash_ancestor(&trashed));
        let res = file_ops::delete_to_trash(&db, &[norm_trashed]).unwrap();
        assert_eq!(res.moved.len(), 1);
        assert_eq!(res.moved[0].to, "");
        assert!(!trashed.exists());

        // Verify db.clear() empties all rows cleanly
        let keep = root.join("keep.png");
        std::fs::write(&keep, b"png").unwrap();
        let info2 = ImageInfo {
            path: comfy_core::normalize_path(&keep.to_string_lossy()),
            name: "keep.png".into(),
            mtime: 1,
            size: 3,
        };
        db.write(|c| {
            c.insert_image(&info2, &ImageMetadata::default())
                .map_err(|e| e.to_string())
        })
        .unwrap();
        db.clear().unwrap();
        let status = db
            .status(&comfy_core::normalize_folder_scope(&root.to_string_lossy()))
            .unwrap();
        assert_eq!(status.total_images, 0);
    }
}
