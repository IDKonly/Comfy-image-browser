use serde::{Deserialize, Serialize};

pub mod app_state;
pub mod cli;
pub mod elements;
pub mod image_tools;
pub mod ime;
pub mod masonry;
pub mod mobile_host;
pub mod prompt_studio;
pub mod selectable_text;
pub mod startup;
pub mod theme;
pub mod tokio_bridge;
pub mod views;
pub mod win32_shell;

/// Outcome record for a single Milestone 2.0 GPUI PoC verification item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PocItemStatus {
    pub id: u8,
    pub name: String,
    pub passed: bool,
    pub summary: String,
    pub details: serde_json::Value,
}

impl PocItemStatus {
    pub fn pass(
        id: u8,
        name: impl Into<String>,
        summary: impl Into<String>,
        details: serde_json::Value,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            passed: true,
            summary: summary.into(),
            details,
        }
    }

    pub fn fail(
        id: u8,
        name: impl Into<String>,
        summary: impl Into<String>,
        details: serde_json::Value,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            passed: false,
            summary: summary.into(),
            details,
        }
    }
}

/// Aggregated report emitted by `--poc-verify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PocVerifyReport {
    pub crate_name: String,
    pub crate_version: String,
    pub all_passed: bool,
    pub items: Vec<PocItemStatus>,
}

impl PocVerifyReport {
    pub fn from_items(items: Vec<PocItemStatus>) -> Self {
        let all_passed = !items.is_empty() && items.iter().all(|item| item.passed);
        Self {
            crate_name: env!("CARGO_PKG_NAME").to_string(),
            crate_version: env!("CARGO_PKG_VERSION").to_string(),
            all_passed,
            items,
        }
    }
}

#[cfg(test)]
mod api_verify_tests {
    use super::*;
    use gpui_kit::{
        actions, div, point, px, size, App, Bounds, Context, Element, ElementId,
        ElementInputHandler, Entity, EntityInputHandler, ExternalPaths, Font, GlobalElementId,
        InspectorElementId, Interactivity, LayoutId, ParentElement, Pixels, Point, Render,
        RenderImage, ScrollHandle, SharedString, TestAppContext, TextRun, UTF16Selection,
        VisualTestContext, Window, WrappedLine,
    };
    use image::{Frame, RgbaImage};
    use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
    use smallvec::smallvec;
    use std::ops::Range;
    use std::sync::Arc;

    actions!(poc_api_verify, [VerifyAction]);

    struct StubInputView {
        text: String,
        marked: Option<Range<usize>>,
    }

    impl Render for StubInputView {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            div().child(self.text.clone())
        }
    }

    impl EntityInputHandler for StubInputView {
        fn text_for_range(
            &mut self,
            range: Range<usize>,
            adjusted_range: &mut Option<Range<usize>>,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<String> {
            let utf16: Vec<u16> = self.text.encode_utf16().collect();
            let start = range.start.min(utf16.len());
            let end = range.end.min(utf16.len()).max(start);
            *adjusted_range = Some(start..end);
            String::from_utf16(&utf16[start..end]).ok()
        }

        fn selected_text_range(
            &mut self,
            _ignore_disabled_input: bool,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<UTF16Selection> {
            let len = self.text.encode_utf16().count();
            Some(UTF16Selection {
                range: len..len,
                reversed: false,
            })
        }

        fn marked_text_range(
            &self,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<Range<usize>> {
            self.marked.clone()
        }

        fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
            self.marked = None;
        }

        fn replace_text_in_range(
            &mut self,
            _range: Option<Range<usize>>,
            text: &str,
            _window: &mut Window,
            cx: &mut Context<Self>,
        ) {
            self.text.push_str(text);
            self.marked = None;
            cx.notify();
        }

        fn replace_and_mark_text_in_range(
            &mut self,
            _range: Option<Range<usize>>,
            new_text: &str,
            _new_selected_range: Option<Range<usize>>,
            _window: &mut Window,
            cx: &mut Context<Self>,
        ) {
            let start = self.text.encode_utf16().count();
            self.text.push_str(new_text);
            let end = self.text.encode_utf16().count();
            self.marked = Some(start..end);
            cx.notify();
        }

        fn bounds_for_range(
            &mut self,
            _range_utf16: Range<usize>,
            element_bounds: Bounds<Pixels>,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<Bounds<Pixels>> {
            Some(element_bounds)
        }

        fn character_index_for_point(
            &mut self,
            _point: Point<Pixels>,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<usize> {
            Some(0)
        }

        fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
            true
        }
    }

    struct StubScrollElement {
        scroll_handle: ScrollHandle,
        interactivity: Interactivity,
        image: Arc<RenderImage>,
        focus_handle: gpui_kit::FocusHandle,
        input_entity: Entity<StubInputView>,
    }

    impl Element for StubScrollElement {
        type RequestLayoutState = ();
        type PrepaintState = ();

        fn id(&self) -> Option<ElementId> {
            self.interactivity.element_id.clone()
        }

        fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
            None
        }

        fn request_layout(
            &mut self,
            global_id: Option<&GlobalElementId>,
            inspector_id: Option<&InspectorElementId>,
            window: &mut Window,
            cx: &mut App,
        ) -> (LayoutId, Self::RequestLayoutState) {
            let layout_id = self.interactivity.request_layout(
                global_id,
                inspector_id,
                window,
                cx,
                |style, window, cx| window.request_layout(style, std::iter::empty(), cx),
            );
            (layout_id, ())
        }

        fn prepaint(
            &mut self,
            global_id: Option<&GlobalElementId>,
            inspector_id: Option<&InspectorElementId>,
            bounds: Bounds<Pixels>,
            _request_layout: &mut Self::RequestLayoutState,
            window: &mut Window,
            cx: &mut App,
        ) -> Self::PrepaintState {
            let _ = &self.scroll_handle;
            self.interactivity.prepaint(
                global_id,
                inspector_id,
                bounds,
                size(bounds.size.width, px(2000.0)),
                window,
                cx,
                |_style, _scroll_offset, _hitbox, _window, _cx| {},
            );
        }

        fn paint(
            &mut self,
            global_id: Option<&GlobalElementId>,
            inspector_id: Option<&InspectorElementId>,
            bounds: Bounds<Pixels>,
            _request_layout: &mut Self::RequestLayoutState,
            _prepaint: &mut Self::PrepaintState,
            window: &mut Window,
            cx: &mut App,
        ) {
            let image = self.image.clone();
            let focus_handle = self.focus_handle.clone();
            let input_entity = self.input_entity.clone();
            self.interactivity.paint(
                global_id,
                inspector_id,
                bounds,
                None,
                window,
                cx,
                |_style, window, cx| {
                    let rect = Bounds::new(point(px(0.), px(0.)), size(px(4.), px(4.)));
                    window
                        .paint_image(
                            rect,
                            rect,
                            gpui_kit::Corners::default(),
                            image,
                            0,
                            false,
                        )
                        .expect("paint_image during DrawPhase::Paint");
                    window.handle_input(
                        &focus_handle,
                        ElementInputHandler::new(bounds, input_entity),
                        cx,
                    );
                },
            );
        }
    }

    fn assert_rfd_parent_bound<W: HasWindowHandle + HasDisplayHandle + ?Sized>(_w: &W) {}

    #[gpui_kit::test]
    fn verify_gpui_kit_apis_compile_and_run(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let window_handle = cx.open_window(size(px(640.), px(480.)), |_window, _cx| StubInputView {
            text: String::new(),
            marked: None,
        });

        let input_entity: Entity<StubInputView> =
            window_handle.root(cx).expect("root view entity");

        let mut vcx = VisualTestContext::from_window(window_handle.into(), cx);

        // Verify RenderImage + Frame + paint_image + has_image_atlas_entry + cx.drop_image
        let bgra = RgbaImage::from_pixel(4, 4, image::Rgba([0, 128, 255, 255]));
        let render_img = Arc::new(RenderImage::new(smallvec![Frame::new(bgra)]));
        let scroll_handle = ScrollHandle::new();

        let mut shaped_lines_ok = false;

        vcx.draw(
            point(px(0.), px(0.)),
            size(px(320.), px(240.)),
            |window, cx| {
                // HasWindowHandle + HasDisplayHandle trait bounds (required by rfd::FileDialog::set_parent).
                // On headless TestWindow these return Err(Unavailable); on real WindowsWindow both return Ok.
                assert_rfd_parent_bound(window);
                let _ = window.window_handle();
                let _ = window.display_handle();

                // WindowTextSystem::shape_text & WrappedLine methods
                let sample: SharedString = "hello 한".into();
                let run = TextRun {
                    len: sample.len(),
                    font: Font::default(),
                    color: gpui_kit::black(),
                    ..Default::default()
                };
                let lines: smallvec::SmallVec<[WrappedLine; 1]> = window
                    .text_system()
                    .shape_text(sample, px(14.), &[run], Some(px(200.)), None)
                    .expect("shape_text");
                if let Some(line) = lines.first() {
                    let _ = line.len();
                    let _ = line.width();
                    let _ = line.size(px(18.));
                    let _ = line.closest_index_for_position(point(px(4.), px(4.)), px(18.));
                    let _ = line.position_for_index(0, px(18.));
                    shaped_lines_ok = true;
                }

                // ExternalPaths type check
                let _paths = ExternalPaths::default();

                // ScrollHandle + Interactivity element (paint_image & handle_input run in Element::paint)
                let mut interactivity = Interactivity::default();
                interactivity.element_id = Some(ElementId::Name("stub-scroll".into()));
                StubScrollElement {
                    scroll_handle: scroll_handle.clone(),
                    interactivity,
                    image: render_img.clone(),
                    focus_handle: cx.focus_handle(),
                    input_entity: input_entity.clone(),
                }
            },
        );

        assert!(shaped_lines_ok);

        // Verify RenderImage is in sprite atlas after paint, and cx.drop_image removes it
        vcx.update(|window, cx| {
            assert!(window.has_image_atlas_entry(&render_img));
            cx.drop_image(render_img.clone(), Some(window));
            assert!(!window.has_image_atlas_entry(&render_img));
        });

        // Verify EntityInputHandler accepts_text_input on view
        vcx.update(|window, cx| {
            input_entity.update(cx, |view, cx| {
                assert!(view.accepts_text_input(window, cx));
                view.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
                assert_eq!(view.marked_text_range(window, cx), Some(0..1));
            });
        });

        // Verify PocVerifyReport serialization
        let report = PocVerifyReport::from_items(vec![PocItemStatus::pass(
            0,
            "api_verify",
            "verified",
            serde_json::json!({ "ok": true }),
        )]);
        assert!(report.all_passed);
    }

    #[test]
    fn poc_verify_report_aggregates_all_items_and_json_roundtrip() {
        let empty = PocVerifyReport::from_items(Vec::new());
        assert!(!empty.all_passed);

        let partial_fail = PocVerifyReport::from_items(vec![
            PocItemStatus::pass(1, "ime", "ok", serde_json::json!({})),
            PocItemStatus::fail(2, "selectable_text", "failed", serde_json::json!({"reason": "test"})),
        ]);
        assert!(!partial_fail.all_passed);

        let all_ok = PocVerifyReport::from_items(vec![
            PocItemStatus::pass(1, "ime", "ok", serde_json::json!({})),
            PocItemStatus::pass(2, "selectable_text", "ok", serde_json::json!({})),
            PocItemStatus::pass(3, "masonry", "ok", serde_json::json!({})),
            PocItemStatus::pass(4, "tokio_bridge", "ok", serde_json::json!({})),
            PocItemStatus::pass(5, "win32_shell", "ok", serde_json::json!({})),
        ]);
        assert!(all_ok.all_passed);
        assert_eq!(all_ok.items.len(), 5);

        let json = serde_json::to_string(&all_ok).expect("serialize PocVerifyReport");
        let parsed: PocVerifyReport =
            serde_json::from_str(&json).expect("deserialize PocVerifyReport");
        assert_eq!(parsed, all_ok);
    }
}
