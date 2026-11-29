//! Right-click `PopupMenu` overlay controller for `MasonryGrid`, `ZoomPanViewer`, and `ComparePaneElement`.

use std::collections::BTreeSet;
use std::path::Path;

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::IconName;
use gpui_kit::{
    anchored, deferred, px, AnyElement, Context, DismissEvent, Entity, Focusable as _, IntoElement,
    ParentElement, Pixels, Point, Subscription, Window,
};

use crate::app_state::{
    ActiveOverlay, FolderActionConfirm, ImageItemDto, MoveToNasPlan,
};
use crate::elements::compare_pane::normalize_compare_path_key;
use crate::views::{ActionSink, ContextMenuTarget, ShellViewAction};

/// Context passed when opening [`ImageContextMenuController`].
#[derive(Debug, Clone)]
pub struct ContextMenuOpenParams {
    pub target: ContextMenuTarget,
    pub position: Point<Pixels>,
    pub compare_target_slot: usize,
    pub nas_move_paths: Vec<String>,
    pub is_trash_folder: bool,
}

/// Context menu item label matching `AppHeader` / `TriagePanel` (`"Delete"` inside `_Trash`, else `"Move to Trash"`).
#[inline]
pub fn trash_action_label(is_trash_folder: bool) -> &'static str {
    if is_trash_folder {
        "Delete"
    } else {
        "Move to Trash"
    }
}

/// Resolve `Move to NAS…` source paths matching `ImageContextMenu.tsx:93-100`:
/// if `target_path` is among `checked_indices`, return all checked image paths;
/// otherwise return `[target_path]`.
pub fn resolve_nas_move_paths(
    target_path: &str,
    images: &[ImageItemDto],
    checked_indices: &BTreeSet<usize>,
) -> Vec<String> {
    let target_key = normalize_compare_path_key(target_path);
    let checked_paths: Vec<String> = checked_indices
        .iter()
        .filter_map(|&idx| images.get(idx).map(|img| img.path.clone()))
        .collect();
    if checked_paths
        .iter()
        .any(|p| normalize_compare_path_key(p) == target_key)
    {
        checked_paths
    } else {
        vec![target_path.to_string()]
    }
}

/// Resolve the Compare slot index for "Add to Compare": next empty slot in `0..slot_count`,
/// falling back to `active_slot`.
pub fn resolve_compare_target_slot(
    slot_paths: &[Option<String>],
    slot_count: usize,
    active_slot: usize,
) -> usize {
    let count = slot_count.clamp(1, slot_paths.len().max(1));
    if active_slot < count && slot_paths.get(active_slot).is_some_and(Option::is_none) {
        return active_slot;
    }
    if let Some(empty) = (0..count).find(|&i| slot_paths.get(i).is_some_and(Option::is_none)) {
        return empty;
    }
    active_slot.min(count.saturating_sub(1))
}

/// Copy an image file's decoded RGBA pixels onto the OS clipboard via `comfy_core::clipboard`.
pub fn copy_image_file_to_clipboard(root: Option<&Path>, target: &Path) -> Result<(), String> {
    comfy_core::clipboard::copy_image_to_clipboard(root, target)
}

/// Single-instance `PopupMenu` overlay controller invoked from `MasonryGrid`,
/// `ZoomPanViewer`, and `ComparePaneElement` right-click callbacks.
#[derive(Default)]
pub struct ImageContextMenuController {
    popup: Option<Entity<PopupMenu>>,
    position: Point<Pixels>,
    target: Option<ContextMenuTarget>,
    _dismiss_sub: Option<Subscription>,
}

impl ImageContextMenuController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Accurate open status for `ShortcutGuardInput.context_menu_open`.
    #[inline]
    pub fn is_open(&self) -> bool {
        self.popup.is_some()
    }

    pub fn current_target(&self) -> Option<&ContextMenuTarget> {
        self.target.as_ref()
    }

    pub fn close<T: 'static>(&mut self, cx: &mut Context<T>) {
        if self.popup.is_some() || self.target.is_some() {
            self.popup = None;
            self.target = None;
            self._dismiss_sub = None;
            cx.notify();
        }
    }

    /// Build and open the right-click `PopupMenu` anchored at `params.position`,
    /// subscribing to `DismissEvent` so `is_open()` stays synchronized.
    pub fn open<T: 'static>(
        &mut self,
        params: ContextMenuOpenParams,
        sink: ActionSink,
        window: &mut Window,
        cx: &mut Context<T>,
        on_dismiss: impl Fn(&mut T, &mut Context<T>) + 'static,
    ) {
        let path = params.target.path().to_string();
        let compare_slot = params.compare_target_slot;
        let nas_paths = if params.nas_move_paths.is_empty() {
            vec![path.clone()]
        } else {
            params.nas_move_paths
        };

        let sink_reveal = sink.clone();
        let path_reveal = path.clone();

        let sink_compare = sink.clone();
        let path_compare = path.clone();

        let sink_copy_img = sink.clone();
        let path_copy_img = path.clone();

        let sink_nas = sink.clone();

        let sink_copy_path = sink.clone();
        let path_copy_path = path.clone();

        let sink_keep = sink.clone();
        let path_keep = path.clone();

        let sink_trash = sink.clone();
        let path_trash = path.clone();
        let trash_label = trash_action_label(params.is_trash_folder);

        let sink_similar = sink;
        let path_similar = path;

        let popup = PopupMenu::build(window, cx, move |menu, _window, _cx| {
            menu.min_w(px(200.))
                .item(
                    PopupMenuItem::new("Open file location")
                        .icon(IconName::FolderOpen)
                        .on_click(move |_, window, cx| {
                            sink_reveal(
                                ShellViewAction::RevealInExplorer(path_reveal.clone()),
                                window,
                                cx,
                            );
                        }),
                )
                .item(
                    PopupMenuItem::new("Add to Compare")
                        .icon(IconName::GalleryVerticalEnd)
                        .on_click(move |_, window, cx| {
                            sink_compare(
                                ShellViewAction::AssignCompareSlot {
                                    slot: compare_slot,
                                    path: path_compare.clone(),
                                },
                                window,
                                cx,
                            );
                        }),
                )
                .item(
                    PopupMenuItem::new("Copy image")
                        .icon(IconName::File)
                        .on_click(move |_, window, cx| {
                            sink_copy_img(
                                ShellViewAction::CopyImageToClipboard(path_copy_img.clone()),
                                window,
                                cx,
                            );
                        }),
                )
                .item(
                    PopupMenuItem::new("Move to NAS…")
                        .icon(IconName::HardDrive)
                        .on_click(move |_, window, cx| {
                            sink_nas(
                                ShellViewAction::OpenOverlay(ActiveOverlay::Confirm(
                                    FolderActionConfirm::MoveToNas(MoveToNasPlan {
                                        source_paths: nas_paths.clone(),
                                        remote_folder: String::new(),
                                        delete_local: false,
                                    }),
                                )),
                                window,
                                cx,
                            );
                        }),
                )
                .item(
                    PopupMenuItem::new("Copy file path")
                        .icon(IconName::Copy)
                        .on_click(move |_, window, cx| {
                            sink_copy_path(
                                ShellViewAction::CopyText(path_copy_path.clone()),
                                window,
                                cx,
                            );
                        }),
                )
                .item(PopupMenuItem::separator())
                .item(
                    PopupMenuItem::new("Keep")
                        .icon(IconName::ThumbsUp)
                        .on_click(move |_, window, cx| {
                            sink_keep(
                                ShellViewAction::KeepTargets(vec![path_keep.clone()]),
                                window,
                                cx,
                            );
                        }),
                )
                .item(
                    PopupMenuItem::new(trash_label)
                        .icon(IconName::Delete)
                        .on_click(move |_, window, cx| {
                            sink_trash(
                                ShellViewAction::TrashTargets(vec![path_trash.clone()]),
                                window,
                                cx,
                            );
                        }),
                )
                .item(
                    PopupMenuItem::new("Find Similar (5)")
                        .icon(IconName::Search)
                        .on_click(move |_, window, cx| {
                            sink_similar(
                                ShellViewAction::SimilaritySearch {
                                    path: path_similar.clone(),
                                    num_tags: 5,
                                },
                                window,
                                cx,
                            );
                        }),
                )
        });

        popup.read(cx).focus_handle(cx).focus(window, cx);
        let dismiss_sub = cx.subscribe(&popup, move |this: &mut T, _, _: &DismissEvent, cx| {
            on_dismiss(this, cx);
        });

        self.popup = Some(popup);
        self.position = params.position;
        self.target = Some(params.target);
        self._dismiss_sub = Some(dismiss_sub);
        cx.notify();
    }

    /// Render the deferred window-clamped overlay layer when open.
    pub fn render(&self) -> Option<AnyElement> {
        let menu = self.popup.as_ref()?;
        Some(
            deferred(
                anchored()
                    .position(self.position)
                    .snap_to_window_with_margin(px(8.))
                    .child(menu.clone()),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{
        point, size, Context as GpuiContext, Render, Styled as _, TestAppContext, VisualTestContext,
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    fn sample_images() -> Vec<ImageItemDto> {
        vec![
            ImageItemDto {
                path: r"C:\art\01.png".into(),
                name: "01.png".into(),
                mtime: 1,
                size: 10,
                width: 512,
                height: 512,
                batch_key: 0,
            },
            ImageItemDto {
                path: r"C:\art\02.png".into(),
                name: "02.png".into(),
                mtime: 2,
                size: 10,
                width: 512,
                height: 512,
                batch_key: 0,
            },
            ImageItemDto {
                path: r"C:\art\03.png".into(),
                name: "03.png".into(),
                mtime: 3,
                size: 10,
                width: 512,
                height: 512,
                batch_key: 0,
            },
        ]
    }

    #[test]
    fn view_context_menu_resolves_checked_vs_single_nas_target_and_compare_slot() {
        let images = sample_images();
        let mut checked = BTreeSet::new();
        checked.insert(0);
        checked.insert(2);

        // Right-clicking a checked image selects all checked paths (case/slash insensitive)
        let nas_checked = resolve_nas_move_paths("c:/art/01.png", &images, &checked);
        assert_eq!(nas_checked, vec![r"C:\art\01.png", r"C:\art\03.png"]);

        // Right-clicking an unchecked image selects only that single path
        let nas_single = resolve_nas_move_paths(r"C:\art\02.png", &images, &checked);
        assert_eq!(nas_single, vec![r"C:\art\02.png"]);

        // Compare target slot picks next empty slot or active slot when full
        assert_eq!(
            resolve_compare_target_slot(&[Some("a".into()), None, None, None], 2, 0),
            1
        );
        assert_eq!(
            resolve_compare_target_slot(&[Some("a".into()), Some("b".into()), None, None], 2, 1),
            1
        );
    }

    #[gpui_kit::test]
    fn view_context_menu_controller_tracks_open_and_dismiss_state(cx: &mut TestAppContext) {
        use gpui_kit::test::TestQueryExt as _;
        cx.update(gpui_kit::init);

        struct MenuHarness {
            menu: ImageContextMenuController,
            emitted: Rc<RefCell<Vec<ShellViewAction>>>,
        }

        impl Render for MenuHarness {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut GpuiContext<Self>,
            ) -> impl IntoElement {
                gpui_kit::div()
                    .size_full()
                    .children(self.menu.render())
            }
        }

        let emitted = Rc::new(RefCell::new(Vec::new()));
        let wh = cx.open_window(size(px(800.), px(600.)), {
            let emitted = emitted.clone();
            move |_window, _cx| MenuHarness {
                menu: ImageContextMenuController::new(),
                emitted,
            }
        });
        let harness = wh.root(cx).unwrap();
        let mut vcx = VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();

        assert!(!harness.read_with(&vcx, |h, _| h.menu.is_open()));

        vcx.update(|window, cx| {
            harness.update(cx, |h, cx| {
                let sink_log = h.emitted.clone();
                let sink: ActionSink = Rc::new(move |act, _, _| {
                    sink_log.borrow_mut().push(act);
                });
                h.menu.open(
                    ContextMenuOpenParams {
                        target: ContextMenuTarget::GridTile {
                            index: 0,
                            path: "C:/art/01.png".into(),
                        },
                        position: point(px(120.), px(140.)),
                        compare_target_slot: 1,
                        nas_move_paths: vec!["C:/art/01.png".into()],
                        is_trash_folder: false,
                    },
                    sink,
                    window,
                    cx,
                    |this, cx| this.menu.close(cx),
                );
                assert!(h.menu.is_open());
            });
        });
        vcx.run_until_parked();

        vcx.update(|window, _| {
            assert!(window.try_find_by_label("Move to Trash").is_some());
            assert!(window.try_find_by_label("Delete").is_none());
        });

        // Dismiss via Escape -> PopupMenu emits DismissEvent -> is_open() becomes false
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(!harness.read_with(&vcx, |h, _| h.menu.is_open()));

        // Re-open inside _Trash -> renders "Delete" instead of "Move to Trash"
        vcx.update(|window, cx| {
            harness.update(cx, |h, cx| {
                let sink_log = h.emitted.clone();
                let sink: ActionSink = Rc::new(move |act, _, _| {
                    sink_log.borrow_mut().push(act);
                });
                h.menu.open(
                    ContextMenuOpenParams {
                        target: ContextMenuTarget::GridTile {
                            index: 0,
                            path: "C:/art/_Trash/01.png".into(),
                        },
                        position: point(px(120.), px(140.)),
                        compare_target_slot: 1,
                        nas_move_paths: vec!["C:/art/_Trash/01.png".into()],
                        is_trash_folder: true,
                    },
                    sink,
                    window,
                    cx,
                    |this, cx| this.menu.close(cx),
                );
                assert!(h.menu.is_open());
            });
        });
        vcx.run_until_parked();

        vcx.update(|window, _| {
            assert!(window.try_find_by_label("Delete").is_some());
            assert!(window.try_find_by_label("Move to Trash").is_none());
        });
    }
}
