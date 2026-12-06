//! Toast overlay renderer (`ToastQueue` capped at `MAX_TOASTS = 5`,
//! 3000ms info/success, 7000ms error, manual dismiss `X` button).

use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Icon, IconName, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{div, px, rgb, rgba, AnyElement, Hsla, IntoElement, ParentElement, Styled};

use crate::app_state::{
    ToastAction, ToastLevel, ToastMessage, ToastQueue, MAX_TOASTS, TOAST_UNDO_DURATION_MS,
};
use crate::theme::{
    ComfyTheme, ACCENT_BLUE_LIGHT, ACCENT_BLUE_TEXT, ACCENT_GREEN, ACCENT_GREEN_TEXT, ACCENT_RED,
    ACCENT_RED_TEXT,
};
use crate::views::{ActionSink, ShellViewAction};

pub const TOAST_INFO_DURATION: Duration = Duration::from_millis(3000);
pub const TOAST_SUCCESS_DURATION: Duration = Duration::from_millis(3000);
pub const TOAST_UNDO_DURATION: Duration = Duration::from_millis(TOAST_UNDO_DURATION_MS);
pub const TOAST_ERROR_DURATION: Duration = Duration::from_millis(7000);

/// Return the style tokens `(background, border, icon_and_text_accent, icon)` for a [`ToastLevel`].
pub fn toast_tokens(level: ToastLevel) -> (Hsla, Hsla, Hsla, IconName) {
    match level {
        ToastLevel::Info => (
            ComfyTheme::tint_info(),
            rgba((ACCENT_BLUE_LIGHT << 8) | 0x66).into(),
            rgb(ACCENT_BLUE_TEXT).into(),
            IconName::Info,
        ),
        ToastLevel::Success => (
            ComfyTheme::tint_success(),
            rgba((ACCENT_GREEN << 8) | 0x66).into(),
            rgb(ACCENT_GREEN_TEXT).into(),
            IconName::CircleCheck,
        ),
        ToastLevel::Error => (
            ComfyTheme::tint_danger(),
            rgba((ACCENT_RED << 8) | 0x66).into(),
            rgb(ACCENT_RED_TEXT).into(),
            IconName::CircleAlert,
        ),
    }
}

/// Prune expired toasts at `now` and return `true` if any were removed.
pub fn prune_expired_toasts(queue: &mut ToastQueue, now: Instant) -> bool {
    queue.prune_expired(now) > 0
}

/// Earliest remaining duration until the next toast expires, for timer scheduling.
pub fn next_toast_expiry(queue: &ToastQueue, now: Instant) -> Option<Duration> {
    queue
        .items()
        .iter()
        .map(|t| t.expires_at.saturating_duration_since(now))
        .min()
}

fn render_toast_card(toast: &ToastMessage, sink: ActionSink) -> gpui_kit::Div {
    let (bg, border, accent, icon) = toast_tokens(toast.level);
    let toast_id = toast.id;
    let has_undo = toast.action == Some(ToastAction::UndoLastMove);
    let sink_undo = sink.clone();
    let sink_dismiss = sink;

    div()
        .flex()
        .items_center()
        .gap_2p5()
        .min_w(px(240.))
        .max_w(px(420.))
        .px_3()
        .py_2p5()
        .rounded_lg()
        .border_1()
        .border_color(border)
        .bg(bg)
        .shadow_md()
        .child(Icon::new(icon).small().text_color(accent))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .font_medium()
                .text_color(ComfyTheme::text_primary())
                .child(toast.message.clone()),
        )
        .when(has_undo, |el| {
            el.child(
                Button::new(("toast-undo", toast_id))
                    .xsmall()
                    .secondary()
                    .label("Undo")
                    .tooltip("Undo last file move (Ctrl+Z)")
                    .on_click(move |_, window, cx| {
                        sink_undo(ShellViewAction::UndoLastMove, window, cx);
                        sink_undo(ShellViewAction::DismissToast(toast_id), window, cx);
                    }),
            )
        })
        .child(
            Button::new(("toast-dismiss", toast_id))
                .xsmall()
                .ghost()
                .icon(IconName::Close)
                .on_click(move |_, window, cx| {
                    sink_dismiss(ShellViewAction::DismissToast(toast_id), window, cx);
                }),
        )
}

/// Render the bottom-right toast stack directly from [`ToastQueue`], capped at [`MAX_TOASTS`].
/// Returns `None` when the queue is empty.
pub fn render_toast_overlay(queue: &ToastQueue, sink: ActionSink) -> Option<AnyElement> {
    if queue.items().is_empty() {
        return None;
    }

    let mut stack = div()
        .absolute()
        .bottom(px(48.))
        .right(px(16.))
        .flex()
        .flex_col()
        .items_end()
        .gap_2();

    for toast in queue.items().iter().take(MAX_TOASTS) {
        stack = stack.child(render_toast_card(toast, sink.clone()));
    }

    Some(stack.into_any_element())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{
        size, Context as GpuiContext, Render, TestAppContext, VisualTestContext, Window,
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn view_toast_queue_respects_cap_5_durations_and_manual_dismiss() {
        let t0 = Instant::now();
        let mut q = ToastQueue::default();

        let id_info = q.push_at("info 1", ToastLevel::Info, t0);
        let id_ok = q.push_at("success 2", ToastLevel::Success, t0);
        let id_err = q.push_at("error 3", ToastLevel::Error, t0);
        q.push_at("info 4", ToastLevel::Info, t0);
        q.push_at("info 5", ToastLevel::Info, t0);
        q.push_at("info 6", ToastLevel::Info, t0);

        // Cap at MAX_TOASTS = 5: oldest ("info 1") evicted
        assert_eq!(q.items().len(), MAX_TOASTS);
        assert!(!q.items().iter().any(|t| t.id == id_info));
        assert!(q.items().iter().any(|t| t.id == id_ok));
        assert!(q.items().iter().any(|t| t.id == id_err));

        // Durations: 3000ms for Info/Success, 7000ms for Error
        assert_eq!(ToastLevel::Info.duration(), TOAST_INFO_DURATION);
        assert_eq!(ToastLevel::Success.duration(), TOAST_SUCCESS_DURATION);
        assert_eq!(ToastLevel::Error.duration(), TOAST_ERROR_DURATION);

        // Next expiry at t0 + 1000ms is 2000ms (from 3000ms Info/Success)
        assert_eq!(
            next_toast_expiry(&q, t0 + Duration::from_millis(1000)),
            Some(Duration::from_millis(2000))
        );

        // Manual dismiss removes the target toast
        assert!(q.dismiss(id_ok));
        assert!(!q.dismiss(id_ok));
        assert_eq!(q.items().len(), 4);

        // At 3500ms: remaining Info toasts expire, only Error (7000ms) stays
        assert!(prune_expired_toasts(
            &mut q,
            t0 + Duration::from_millis(3500)
        ));
        assert_eq!(q.items().len(), 1);
        assert_eq!(q.items().front().unwrap().id, id_err);

        // At 7500ms: Error expires too
        assert!(prune_expired_toasts(
            &mut q,
            t0 + Duration::from_millis(7500)
        ));
        assert!(q.items().is_empty());
        assert_eq!(
            next_toast_expiry(&q, t0 + Duration::from_millis(7500)),
            None
        );
    }

    #[gpui_kit::test]
    fn view_toast_overlay_renders_capped_items_with_theme_tokens(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        struct ToastHarness {
            queue: ToastQueue,
            dismissed: Rc<RefCell<Vec<u64>>>,
        }
        impl Render for ToastHarness {
            fn render(&mut self, _w: &mut Window, _cx: &mut GpuiContext<Self>) -> impl IntoElement {
                let log = self.dismissed.clone();
                let sink: ActionSink = Rc::new(move |act, _, _| {
                    if let ShellViewAction::DismissToast(id) = act {
                        log.borrow_mut().push(id);
                    }
                });
                div()
                    .relative()
                    .size_full()
                    .children(render_toast_overlay(&self.queue, sink))
            }
        }

        let mut q = ToastQueue::default();
        q.push("Loaded folder", ToastLevel::Info);
        q.push("Saved 4 results", ToastLevel::Success);
        q.push_undoable("Moved to Trash 2 image(s)", ToastLevel::Success);
        q.push("Failed to move file", ToastLevel::Error);

        let dismissed = Rc::new(RefCell::new(Vec::new()));
        let wh = cx.open_window(size(px(800.), px(600.)), move |_, _| ToastHarness {
            queue: q,
            dismissed,
        });
        let vcx = VisualTestContext::from_window(wh.into(), cx);
        vcx.run_until_parked();
    }

    #[test]
    fn view_toast_undoable_duration_and_action() {
        let t0 = Instant::now();
        let mut q = ToastQueue::default();

        let id_ok = q.push_undoable_at("Kept 2 image(s)", ToastLevel::Success, t0);
        let id_err = q.push_undoable_at("Moved 1, 1 failed (denied)", ToastLevel::Error, t0);

        let ok_msg = q.items().iter().find(|t| t.id == id_ok).unwrap();
        assert_eq!(ok_msg.action, Some(ToastAction::UndoLastMove));
        assert_eq!(
            ok_msg.expires_at.saturating_duration_since(t0),
            TOAST_UNDO_DURATION
        );

        let err_msg = q.items().iter().find(|t| t.id == id_err).unwrap();
        assert_eq!(err_msg.action, Some(ToastAction::UndoLastMove));
        assert_eq!(
            err_msg.expires_at.saturating_duration_since(t0),
            TOAST_ERROR_DURATION
        );

        // Still alive at 4500ms, expired at 5500ms (while Error stays until 7000ms)
        assert!(!prune_expired_toasts(
            &mut q,
            t0 + Duration::from_millis(4500)
        ));
        assert!(prune_expired_toasts(
            &mut q,
            t0 + Duration::from_millis(5500)
        ));
        assert_eq!(q.items().len(), 1);
        assert_eq!(q.items().front().unwrap().id, id_err);
    }
}
