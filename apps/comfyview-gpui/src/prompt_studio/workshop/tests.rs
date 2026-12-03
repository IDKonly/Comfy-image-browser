#![cfg(test)]

use super::*;
use comfy_core::settings::{AppSettings, ClassifierSettings, Register, Subset, WordGroup};
use gpui_kit::{
    div, px, size, IntoElement, ParentElement, Render, Styled, TestAppContext, VisualTestContext,
};
use prompt_engine::tagdict;
use tempfile::tempdir;

fn test_sink() -> ActionSink {
    std::rc::Rc::new(|_, _, _| {})
}

#[gpui_kit::test]
fn preserve_order_locks_similarity_threshold_to_one(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let dir = tempdir().unwrap();
    let core = Arc::new(CoreServices::init_in_dir(dir.path().to_path_buf(), false).unwrap());
    let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());

    struct Harness {
        ws: Entity<WorkshopController>,
    }
    impl Render for Harness {
        fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.ws.clone())
        }
    }

    let core_clone = Arc::clone(&core);
    let rt_clone = Arc::clone(&tokio_rt);
    let wh = cx.open_window(size(px(1100.), px(760.)), move |window, cx| {
        let ws =
            cx.new(|cx| WorkshopController::new(core_clone, rt_clone, test_sink(), window, cx));
        Harness { ws }
    });
    let mut vcx = VisualTestContext::from_window(wh.into(), cx);
    vcx.run_until_parked();

    let ws = wh
        .root(&mut vcx)
        .unwrap()
        .read_with(&vcx, |h, _| h.ws.clone());
    ws.update(&mut vcx, |ctrl, cx| {
        ctrl.threshold = 0.65;
        assert!(!ctrl.filter.preserve_order);
        assert!((ctrl.effective_similarity_threshold() - 0.65).abs() < 1e-5);
        ctrl.set_preserve_order(true, None, cx);
        assert!(ctrl.filter.preserve_order);
        assert_eq!(ctrl.effective_similarity_threshold(), 1.0);
    });

    // Verify window-backed slider sync also locks to 1.00 when preserve_order = true
    vcx.update(|window, cx| {
        ws.update(cx, |ctrl, cx| {
            ctrl.set_preserve_order(false, Some(window), cx);
            assert!((ctrl.similarity_slider.read(cx).value().start() - 0.65).abs() < 1e-5);
            ctrl.set_preserve_order(true, Some(window), cx);
            assert!((ctrl.similarity_slider.read(cx).value().start() - 1.0).abs() < 1e-5);
        });
    });
}

#[gpui_kit::test]
fn drop_routing_distinguishes_cleaning_base_vs_targets(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let app_dir = tempdir().unwrap();
    let img_dir = tempdir().unwrap();
    let base_img = img_dir.path().join("base_clean.png");
    let target_a = img_dir.path().join("target_a.png");
    let target_b = img_dir.path().join("target_b.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255]))
        .save(&base_img)
        .unwrap();
    image::RgbaImage::from_pixel(8, 8, image::Rgba([40, 50, 60, 255]))
        .save(&target_a)
        .unwrap();
    image::RgbaImage::from_pixel(8, 8, image::Rgba([70, 80, 90, 255]))
        .save(&target_b)
        .unwrap();

    let core = Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
    let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());

    struct Harness {
        ws: Entity<WorkshopController>,
    }
    impl Render for Harness {
        fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.ws.clone())
        }
    }

    let wh = cx.open_window(size(px(1100.), px(760.)), move |window, cx| {
        let ws = cx.new(|cx| WorkshopController::new(core, tokio_rt, test_sink(), window, cx));
        Harness { ws }
    });
    let mut vcx = VisualTestContext::from_window(wh.into(), cx);
    vcx.run_until_parked();

    let ws = wh
        .root(&mut vcx)
        .unwrap()
        .read_with(&vcx, |h, _| h.ws.clone());

    // Drop onto CleaningBase: sets comparison_path, leaves target_paths empty
    vcx.update(|window, cx| {
        ws.update(cx, |ctrl, cx| {
            ctrl.accept_dropped_paths(vec![base_img.clone()], true, window, cx);
        });
    });
    vcx.run_until_parked();
    ws.read_with(&vcx, |ctrl, _| {
        assert_eq!(
            ctrl.comparison_path(),
            Some(normalize_path(&base_img.to_string_lossy()).as_str())
        );
        assert!(ctrl.target_paths().is_empty());
    });

    // Drop onto target list (with duplicate): merges deduplicated image paths without touching comparison_path
    vcx.update(|window, cx| {
        ws.update(cx, |ctrl, cx| {
            ctrl.accept_dropped_paths(
                vec![target_a.clone(), target_b.clone(), target_a.clone()],
                false,
                window,
                cx,
            );
        });
    });
    vcx.run_until_parked();
    ws.read_with(&vcx, |ctrl, _| {
        assert_eq!(
            ctrl.comparison_path(),
            Some(normalize_path(&base_img.to_string_lossy()).as_str())
        );
        assert_eq!(ctrl.target_paths().len(), 2);
    });
}

#[gpui_kit::test]
fn tag_refiner_assigns_cycles_and_persists_with_timestamp(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let dir = tempdir().unwrap();
    let core = Arc::new(CoreServices::init_in_dir(dir.path().to_path_buf(), false).unwrap());
    let saved_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let saved_count_cb = Arc::clone(&saved_count);
    let on_saved: TagRefinerCallback = Arc::new(move |_, _| {
        saved_count_cb.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    });

    struct Harness {
        refiner: Entity<TagRefinerController>,
    }
    impl Render for Harness {
        fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.refiner.clone())
        }
    }

    let core_clone = Arc::clone(&core);
    let wh = cx.open_window(size(px(800.), px(700.)), move |window, cx| {
        let refiner = cx.new(|cx| {
            TagRefinerController::new(
                core_clone,
                test_sink(),
                None,
                "1girl, blonde hair, blue dress".to_string(),
                Some(on_saved),
                window,
                cx,
            )
        });
        Harness { refiner }
    });
    let mut vcx = VisualTestContext::from_window(wh.into(), cx);
    vcx.run_until_parked();

    let refiner = wh
        .root(&mut vcx)
        .unwrap()
        .read_with(&vcx, |h, _| h.refiner.clone());
    let mut timestamps = Vec::new();

    // Cycle "blonde hair": Unassigned -> Exact -> Partial -> Exceptions -> Unassigned
    vcx.update(|window, cx| {
        refiner.update(cx, |r, cx| {
            assert_eq!(
                r.bucket_for_tag("blonde hair").0,
                TagRefinerBucket::Unassigned
            );
            r.cycle_tag_bucket("blonde hair", Some(window), cx);
            assert_eq!(r.bucket_for_tag("blonde hair").0, TagRefinerBucket::Exact);
            timestamps.push(core.settings.get().workshop.filter_saved_at);

            r.cycle_tag_bucket("blonde hair", Some(window), cx);
            assert_eq!(r.bucket_for_tag("blonde hair").0, TagRefinerBucket::Partial);
            timestamps.push(core.settings.get().workshop.filter_saved_at);

            // Edit partial stem
            r.editing_partial_tag = Some(("blonde hair".to_string(), "blonde hair".to_string()));
            r.commit_partial_stem_edit("blonde_", Some(window), cx);
            assert!(core
                .settings
                .get()
                .workshop
                .filter
                .partial_match
                .contains(&"blonde_".to_string()));
            timestamps.push(core.settings.get().workshop.filter_saved_at);

            r.cycle_tag_bucket("blonde hair", Some(window), cx);
            assert_eq!(
                r.bucket_for_tag("blonde hair").0,
                TagRefinerBucket::Exceptions
            );
            timestamps.push(core.settings.get().workshop.filter_saved_at);
        });
    });

    assert_eq!(saved_count.load(std::sync::atomic::Ordering::SeqCst), 4);
    assert!(timestamps[0] > 0);
    for w in timestamps.windows(2) {
        assert!(
            w[1] > w[0],
            "filterSavedAt must strictly advance: {timestamps:?}"
        );
    }
}

#[test]
fn merge_filter_modal_parses_newlines_and_commas_dedup() {
    let existing = vec!["masterpiece".to_string(), "best quality".to_string()];
    let raw = "best quality, solo\n1girl, MASTERPIECE\nsolo, smile\r\n";
    let preview = merge_filter_preview(&existing, raw);

    assert_eq!(
        preview.incoming,
        vec!["best quality", "solo", "1girl", "MASTERPIECE", "smile"]
    );
    assert_eq!(preview.already_present, vec!["best quality", "MASTERPIECE"]);
    assert_eq!(preview.added, vec!["solo", "1girl", "smile"]);

    let merged = unique_merge(&existing, &preview.added);
    assert_eq!(
        merged,
        vec!["masterpiece", "best quality", "solo", "1girl", "smile"]
    );
}

#[test]
fn result_order_and_auto_run_batch_request_behave_deterministically() {
    let lines = vec![
        "1girl, blue dress, smile".to_string(),
        "1boy, suit".to_string(),
        "1girl, blue dress, outdoors".to_string(),
    ];
    assert_eq!(order_results(&lines, "source", 0), lines);
    let sim = order_results(&lines, "similarity", 0);
    assert_eq!(sim.len(), 3);
    let r1 = order_results(&lines, "random", 42);
    let r2 = order_results(&lines, "random", 42);
    assert_eq!(r1, r2);

    let mut settings = AppSettings::default();
    assert!(build_auto_run_batch_request(&settings, "D:/scanned").is_none());
    settings.pipeline.auto_run_on_scan = true;
    assert!(build_auto_run_batch_request(&settings, "D:/scanned").is_none());
    settings.pipeline.output_folder = r"D:\out".to_string();
    let req = build_auto_run_batch_request(&settings, r"D:\scanned").unwrap();
    assert_eq!(req.source_folder, "D:/scanned");
    assert_eq!(req.output_folder, "D:/out");
}

#[test]
fn batch_separation_mode_and_register_precedence_roundtrip() {
    let dir = tempdir().unwrap();
    let mut classifier = ClassifierSettings::default();
    classifier.presets.insert(
        "with_regs".to_string(),
        comfy_core::settings::ClassifierPreset {
            subsets: vec![Subset {
                id: 1,
                name: "Subject".to_string(),
                keywords: vec!["1girl".to_string()],
                exclude_keywords: vec![],
            }],
            word_groups: vec![WordGroup::default()],
            registers: vec![
                Register {
                    id: 1,
                    name: "explicit".to_string(),
                    keywords: vec!["nude".to_string()],
                    exclude_keywords: vec![],
                    is_fallback: Some(false),
                },
                Register {
                    id: 2,
                    name: "daily".to_string(),
                    keywords: vec![],
                    exclude_keywords: vec![],
                    is_fallback: Some(true),
                },
            ],
        },
    );
    classifier.presets.insert(
        "no_regs".to_string(),
        comfy_core::settings::ClassifierPreset {
            subsets: vec![Subset {
                id: 1,
                name: "Subject".to_string(),
                keywords: vec!["1girl".to_string()],
                exclude_keywords: vec![],
            }],
            word_groups: vec![],
            registers: vec![],
        },
    );

    assert_eq!(
        resolve_preset_registers(dir.path(), &classifier, "with_regs"),
        Some(vec!["explicit".to_string(), "daily".to_string()])
    );
    assert_eq!(
        resolve_preset_registers(dir.path(), &classifier, "no_regs"),
        None
    );

    for mode in [
        SeparationMode::All,
        SeparationMode::Split,
        SeparationMode::SfwOnly,
        SeparationMode::NsfwOnly,
    ] {
        let s = separation_mode_to_str(mode);
        assert_eq!(parse_separation_mode(s), mode);

        let pipeline = PipelineSettings {
            source_folder: r"D:\images\raw".to_string(),
            output_folder: r"D:\images\out".to_string(),
            recursive: true,
            preset_name: "no_regs".to_string(),
            workshop_threshold: 0.72,
            auto_run_on_scan: true,
            remove_duplicates: true,
            separation_mode: s.to_string(),
            date_prefix: false,
            save_raw: true,
        };
        let req = build_workshop_batch_request(
            &pipeline,
            &WorkshopFilter::default(),
            &["nsfw".to_string()],
        );
        assert_eq!(req.source_folder, "D:/images/raw");
        assert_eq!(req.output_folder, "D:/images/out");
        assert_eq!(req.separation_mode, mode);
        assert!(req.recursive);
        assert!(req.save_raw);
        assert!(!req.date_prefix);
    }
}

#[gpui_kit::test]
fn workshop_submodals_block_drops_via_has_open_modal(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let app_dir = tempdir().unwrap();
    let img_dir = tempdir().unwrap();
    let img_path = img_dir.path().join("drop_modal_guard.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255]))
        .save(&img_path)
        .unwrap();

    let core = Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
    let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());

    struct Harness {
        ws: Entity<WorkshopController>,
    }
    impl Render for Harness {
        fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.ws.clone())
        }
    }

    let wh = cx.open_window(size(px(1100.), px(760.)), move |window, cx| {
        let ws = cx.new(|cx| WorkshopController::new(core, tokio_rt, test_sink(), window, cx));
        Harness { ws }
    });
    let mut vcx = VisualTestContext::from_window(wh.into(), cx);
    vcx.run_until_parked();

    let ws = wh
        .root(&mut vcx)
        .unwrap()
        .read_with(&vcx, |h, _| h.ws.clone());
    ws.read_with(&vcx, |ctrl, _| assert!(!ctrl.has_open_modal()));

    // 1. MergeFilterModal open -> has_open_modal() is true and drop is ignored
    vcx.update(|window, cx| {
        ws.update(cx, |ctrl, cx| {
            ctrl.open_merge_filter_modal(cx);
            assert!(ctrl.has_open_modal());
            ctrl.accept_dropped_paths(vec![img_path.clone()], false, window, cx);
        });
    });
    vcx.run_until_parked();
    ws.read_with(&vcx, |ctrl, _| {
        assert!(ctrl.target_paths().is_empty());
    });

    // 2. TagRefiner open -> has_open_modal() is true and drop is ignored
    vcx.update(|window, cx| {
        ws.update(cx, |ctrl, cx| {
            ctrl.merge_modal.open = false;
            ctrl.open_tag_refiner_for_prompt("1girl, smile".to_string(), window, cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        ws.update(cx, |ctrl, cx| {
            assert!(ctrl.has_open_modal());
            ctrl.accept_dropped_paths(vec![img_path.clone()], false, window, cx);
        });
    });
    vcx.run_until_parked();
    ws.read_with(&vcx, |ctrl, _| {
        assert!(ctrl.target_paths().is_empty());
    });

    // 3. ExpandPreviewModal open -> has_open_modal() is true and drop is ignored
    vcx.update(|window, cx| {
        ws.update(cx, |ctrl, cx| {
            ctrl.tag_refiner = None;
            ctrl.expand_modal.open = true;
            assert!(ctrl.has_open_modal());
            ctrl.accept_dropped_paths(vec![img_path.clone()], false, window, cx);
            ctrl.expand_modal.open = false;
            assert!(!ctrl.has_open_modal());
        });
    });
    vcx.run_until_parked();
    ws.read_with(&vcx, |ctrl, _| {
        assert!(ctrl.target_paths().is_empty());
    });
}

#[gpui_kit::test]
fn workshop_numeric_inputs_reject_invalid_and_revert_on_blur(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let app_dir = tempdir().unwrap();
    let core = Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
    let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());

    struct Harness {
        ws: Entity<WorkshopController>,
    }
    impl Render for Harness {
        fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.ws.clone())
        }
    }

    let wh = cx.open_window(size(px(1100.), px(760.)), move |window, cx| {
        let ws = cx.new(|cx| WorkshopController::new(core, tokio_rt, test_sink(), window, cx));
        Harness { ws }
    });
    let mut vcx = VisualTestContext::from_window(wh.into(), cx);
    vcx.run_until_parked();

    let ws = wh
        .root(&mut vcx)
        .unwrap()
        .read_with(&vcx, |h, _| h.ws.clone());
    let (orig_words, orig_min, orig_depth, mw_in, mt_in, md_in) = ws.read_with(&vcx, |ctrl, _| {
        (
            ctrl.filter.max_words,
            ctrl.filter.min_tags,
            ctrl.filter.max_depth,
            ctrl.max_words_input.clone(),
            ctrl.min_tags_input.clone(),
            ctrl.max_depth_input.clone(),
        )
    });

    // 1. Invalid strings ("", "-3", "abc", "1.5") must not mutate filter and must revert on blur
    for bad in ["", "-3", "abc", "1.5"] {
        vcx.update(|window, cx| {
            mw_in.update(cx, |s, cx| {
                s.set_value(bad, window, cx);
                cx.emit(InputEvent::Change);
            });
            mt_in.update(cx, |s, cx| {
                s.set_value(bad, window, cx);
                cx.emit(InputEvent::Change);
            });
            md_in.update(cx, |s, cx| {
                s.set_value(bad, window, cx);
                cx.emit(InputEvent::Change);
            });
            mw_in.update(cx, |_, cx| cx.emit(InputEvent::Blur));
            mt_in.update(cx, |_, cx| cx.emit(InputEvent::Blur));
            md_in.update(cx, |_, cx| cx.emit(InputEvent::Blur));
        });
        vcx.run_until_parked();
        ws.read_with(&vcx, |ctrl, cx| {
            assert_eq!(ctrl.filter.max_words, orig_words);
            assert_eq!(ctrl.filter.min_tags, orig_min);
            assert_eq!(ctrl.filter.max_depth, orig_depth);
            assert_eq!(
                ctrl.max_words_input.read(cx).value().as_ref(),
                orig_words.to_string()
            );
            assert_eq!(
                ctrl.min_tags_input.read(cx).value().as_ref(),
                orig_min.to_string()
            );
            assert_eq!(
                ctrl.max_depth_input.read(cx).value().as_ref(),
                orig_depth.to_string()
            );
        });
    }

    // 2. Valid integers update and out-of-range integers clamp safely on blur
    vcx.update(|window, cx| {
        mw_in.update(cx, |s, cx| {
            s.set_value("6", window, cx);
            cx.emit(InputEvent::Change);
        });
        mt_in.update(cx, |s, cx| {
            s.set_value("3", window, cx);
            cx.emit(InputEvent::Change);
        });
        md_in.update(cx, |s, cx| {
            s.set_value("5", window, cx);
            cx.emit(InputEvent::Change);
        });
    });
    vcx.run_until_parked();
    ws.read_with(&vcx, |ctrl, _| {
        assert_eq!(ctrl.filter.max_words, 6);
        assert_eq!(ctrl.filter.min_tags, 3);
        assert_eq!(ctrl.filter.max_depth, 5);
    });

    vcx.update(|window, cx| {
        mw_in.update(cx, |s, cx| {
            s.set_value("99", window, cx);
            cx.emit(InputEvent::Change);
        });
        md_in.update(cx, |s, cx| {
            s.set_value("99", window, cx);
            cx.emit(InputEvent::Change);
        });
        mw_in.update(cx, |_, cx| cx.emit(InputEvent::Blur));
        md_in.update(cx, |_, cx| cx.emit(InputEvent::Blur));
    });
    vcx.run_until_parked();
    ws.read_with(&vcx, |ctrl, cx| {
        assert_eq!(ctrl.filter.max_words, 20);
        assert_eq!(ctrl.filter.max_depth, 10);
        assert_eq!(ctrl.max_words_input.read(cx).value().as_ref(), "20");
        assert_eq!(ctrl.max_depth_input.read(cx).value().as_ref(), "10");
    });
}

#[gpui_kit::test]
fn prune_covered_entries_preserves_exceptions_and_partial_match(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let app_dir = tempdir().unwrap();
    let tags_dir = app_dir.path().join("tags");
    std::fs::create_dir_all(&tags_dir).unwrap();
    let csv = [
        "aris_(blue_archive),4,15000,\"\"",
        "hoshino_(blue_archive),4,12000,\"\"",
        "blonde_hair,0,500000,\"\"",
        "watermark,0,200000,\"\"",
        "custom_keep_exact,0,10000,\"\"",
    ]
    .join("\n");
    std::fs::write(tags_dir.join("danbooru.csv"), csv).unwrap();
    tagdict::clear_cache();

    let core = Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
    let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());

    struct Harness {
        ws: Entity<WorkshopController>,
    }
    impl Render for Harness {
        fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.ws.clone())
        }
    }

    let wh = cx.open_window(size(px(1100.), px(760.)), move |window, cx| {
        let ws = cx.new(|cx| WorkshopController::new(core, tokio_rt, test_sink(), window, cx));
        Harness { ws }
    });
    let mut vcx = VisualTestContext::from_window(wh.into(), cx);
    vcx.run_until_parked();

    let ws = wh
        .root(&mut vcx)
        .unwrap()
        .read_with(&vcx, |h, _| h.ws.clone());
    vcx.update(|window, cx| {
        ws.update(cx, |ctrl, cx| {
            ctrl.filter.drop_categories = vec!["character".to_string()];
            ctrl.filter.identity_groups = vec!["hair".to_string()];
            ctrl.filter.exact_match = vec![
                "aris (blue archive)".to_string(),
                "hoshino (blue archive)".to_string(),
                "custom_keep_exact".to_string(),
            ];
            ctrl.filter.exceptions = vec!["hoshino (blue archive)".to_string()];
            ctrl.filter.partial_match = vec!["blonde hair".to_string(), "watermark".to_string()];
            ctrl.prune_covered_entries(window, cx);
        });
    });
    vcx.run_until_parked();

    ws.read_with(&vcx, |ctrl, _| {
        assert!(
            !ctrl
                .filter
                .exact_match
                .contains(&"aris (blue archive)".to_string()),
            "rule-covered exact_match entry should be pruned"
        );
        assert!(
            ctrl.filter
                .exact_match
                .contains(&"hoshino (blue archive)".to_string()),
            "exception-protected entry must not be pruned"
        );
        assert!(
            ctrl.filter
                .exact_match
                .contains(&"custom_keep_exact".to_string()),
            "uncovered exact_match entry must be preserved"
        );
        assert!(ctrl
            .filter
            .partial_match
            .contains(&"blonde hair".to_string()));
        assert!(ctrl.filter.partial_match.contains(&"watermark".to_string()));
    });
    tagdict::clear_cache();
}
