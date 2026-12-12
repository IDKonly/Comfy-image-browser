#![cfg(test)]

use super::*;
use comfy_core::paths::normalize_path;
use comfy_core::scanner::FolderDelta;
use comfyview_gpui::app_state::FolderActionKind;
use comfyview_gpui::views::ShellViewAction;
use gpui_kit::{point, EntityInputHandler as _, TestAppContext, VisualTestContext};

#[gpui_kit::test]
fn comfy_shell_ime_guard_custom_text_focus_and_escape_stack_sync(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().expect("temp app dir");
    let core = Arc::new(
        CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).expect("init core"),
    );
    let tokio_rt = Arc::new(AppTokioRuntime::new().expect("tokio rt"));
    let (_drop_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(8);
    let ime_flag = Arc::new(AtomicBool::new(false));
    let core_clone = Arc::clone(&core);
    let rt_clone = Arc::clone(&tokio_rt);
    let ai_clone = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1280.), px(800.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let ent = cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core_clone),
                            Arc::clone(&rt_clone),
                            Arc::clone(&ai_clone),
                            None,
                            None,
                            ime_flag.clone(),
                            false,
                            false,
                            drop_rx,
                            window,
                            cx,
                        )
                    });
                    let weak = ent.downgrade();
                    cx.intercept_keystrokes(move |event, window, cx| {
                        if let Some(e) = weak.upgrade() {
                            handle_comfy_keystroke(&e, event, window, cx);
                        }
                    })
                    .detach();
                    ent
                },
            )
        })
        .expect("open ComfyShellApp test window");

    let mut vcx = VisualTestContext::from_window(wh, cx);
    vcx.run_until_parked();

    // 1. Sync escape_stack across open/close helpers (header/close click equivalents)
    shell_ent.update(&mut vcx, |s, cx| {
        s.set_debug_panel_open(true, cx);
        s.open_overlay(ActiveOverlay::PromptStudio(PromptStudioTab::Workshop), cx);
        s.set_folder_menu_open(true, cx);
        assert_eq!(
            s.escape_stack.top().map(|e| e.id.as_str()),
            Some("folder-menu")
        );

        s.set_folder_menu_open(false, cx);
        assert_eq!(
            s.escape_stack.top().map(|e| e.id.as_str()),
            Some("prompt-studio")
        );

        s.close_overlay(cx);
        assert_eq!(
            s.escape_stack.top().map(|e| e.id.as_str()),
            Some("debug-panel")
        );

        s.set_debug_panel_open(false, cx);
        assert!(s.escape_stack.is_empty());

        // Open Prompt Studio overlay for IME escape leak check
        s.open_overlay(ActiveOverlay::PromptStudio(PromptStudioTab::Workshop), cx);
    });
    vcx.run_until_parked();

    // 2. Focus FilterPanel's search_input with active marked_text_range -> Escape must NOT close Prompt Studio
    let search_input = shell_ent.read_with(&vcx, |s, cx| {
        s.sidebar
            .read(cx)
            .filter_panel
            .read(cx)
            .search_input
            .clone()
    });
    vcx.update(|window, cx| {
        search_input.update(cx, |s, cx| {
            s.focus_handle(cx).focus(window, cx);
            s.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
            assert!(s.marked_text_range(window, cx).is_some());
        });
    });
    vcx.run_until_parked();

    vcx.simulate_keystrokes("escape");
    shell_ent.read_with(&vcx, |s, _| {
        assert_ne!(
            s.active_overlay,
            ActiveOverlay::None,
            "Escape during search_input IME composition must not close overlay"
        );
    });

    // After composition was unmarked, first Escape blurs focused input; second Escape closes overlay.
    vcx.simulate_keystrokes("escape");
    vcx.update(|window, cx| {
        assert!(!window.has_focused_input(cx));
        assert_ne!(
            shell_ent.read(cx).active_overlay,
            ActiveOverlay::None,
            "First non-IME Escape must blur focused input before closing overlay"
        );
    });
    vcx.simulate_keystrokes("escape");
    shell_ent.read_with(&vcx, |s, _| {
        assert_eq!(s.active_overlay, ActiveOverlay::None);
        assert!(s.escape_stack.is_empty());
    });

    // 3. Focused InspectorPanel SelectableTextStates (all 3: positive, negative, raw) set
    // custom_text_input_focused = true so single-key shortcuts ('c' -> ToggleCompareView) do NOT fire.
    let inspector_selectables = shell_ent.read_with(&vcx, |s, cx| {
        let ins = s.inspector.read(cx);
        ins.selectable_states().map(|e| e.clone())
    });
    for sel_ent in inspector_selectables {
        vcx.update(|window, cx| {
            sel_ent.read(cx).focus_handle(cx).focus(window, cx);
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let (_, focused) = shell_ent.read(cx).custom_input_focus_and_ime(window, cx);
            assert!(
                focused,
                "Inspector SelectableTextState focus must be reported"
            );
        });
        vcx.simulate_keystrokes("c");
        shell_ent.read_with(&vcx, |s, _| {
            assert_eq!(
                s.library.view_mode,
                ViewMode::Single,
                "single-key shortcut 'c' must be suppressed while Inspector SelectableText is focused"
            );
        });
    }

    // 4. Focused CompareDiffPanel SelectableTextState sets custom_text_input_focused = true
    // so single-key shortcuts ('b' -> ToggleBatchView) do NOT fire while selecting diff text.
    shell_ent.update(&mut vcx, |s, cx| {
        s.set_view_mode(ViewMode::Compare, cx);
    });
    vcx.run_until_parked();

    let diff_a = shell_ent.read_with(&vcx, |s, cx| s.compare_state.read(cx).diff_text_a.clone());
    vcx.update(|window, cx| {
        diff_a.read(cx).focus_handle(cx).focus(window, cx);
    });
    vcx.run_until_parked();

    vcx.simulate_keystrokes("b");
    shell_ent.read_with(&vcx, |s, _| {
        assert_eq!(
            s.library.view_mode,
            ViewMode::Compare,
            "single-key shortcut 'b' must be suppressed while CompareDiffPanel SelectableText is focused"
        );
    });

    // 5. Drop guard blocks external drops while a non-Workshop overlay is open (leaving a toast)
    shell_ent.update(&mut vcx, |s, cx| {
        s.open_overlay(
            ActiveOverlay::PromptStudio(PromptStudioTab::TagTaxonomy),
            cx,
        );
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.accept_dropped_paths(vec![app_dir.path().to_path_buf()], window, cx);
        });
    });
    shell_ent.read_with(&vcx, |s, _| {
        assert!(s.last_dropped_paths.is_empty());
        assert!(s
            .toasts
            .items()
            .back()
            .is_some_and(|t| t.message.contains("Close the open window")));
    });
}

#[gpui_kit::test]
fn comfy_shell_mobile_server_syncs_positional_and_folder_updated_recents(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let lib_dir = tempfile::tempdir().unwrap();
    let folder_a = lib_dir.path().join("한글_set_a");
    let folder_b = lib_dir.path().join("set_b");
    std::fs::create_dir_all(&folder_a).unwrap();
    std::fs::create_dir_all(&folder_b).unwrap();

    let core = Arc::new(
        startup::CoreServices::init_in_dir_with_secrets(
            app_dir.path().to_path_buf(),
            false,
            comfy_core::secrets::SecretStore::with_backend(Arc::new(
                comfy_core::secrets::MemoryKeyringBackend::new(),
            )),
        )
        .unwrap(),
    );
    core.settings
        .patch(serde_json::json!({
            "mobileServer": {
                "enabled": true,
                "port": 0,
                "localOnly": true,
                "shareRecentFolders": true
            }
        }))
        .unwrap();
    let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());

    let wh = cx.open_window(size(px(1000.), px(700.)), {
        let core = Arc::clone(&core);
        let tokio_rt = Arc::clone(&tokio_rt);
        let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));
        let open_a = folder_a.clone();
        move |window, cx| {
            let (_tx, rx) = async_channel::bounded(4);
            ComfyShellApp::new(
                core,
                tokio_rt,
                ai,
                Some(open_a),
                None,
                Arc::new(AtomicBool::new(false)),
                false,
                false,
                rx,
                window,
                cx,
            )
        }
    });
    let shell_ent = wh.root(cx).unwrap();
    let mut vcx = VisualTestContext::from_window(wh.into(), cx);

    // Wait for BOTH initial mobile server startup AND initial positional folder scan completion
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut bound_port = None;
    let mut initial_scan_done = false;
    while std::time::Instant::now() < deadline {
        vcx.run_until_parked();
        let st = core.mobile_controller.status();
        let scans_done = shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 1);
        if st.running && scans_done {
            bound_port = st.bound_port;
            initial_scan_done = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        initial_scan_done,
        "initial positional folder scan should complete before injecting FolderUpdated"
    );
    let port = bound_port.expect("mobile server should bind and run");

    let fetch_recents = |port: u16| -> Vec<String> {
        let url = format!("http://127.0.0.1:{port}/api/state");
        let json: serde_json::Value = tokio_rt.runtime_handle().unwrap().block_on(async move {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(3))
                .no_proxy()
                .build()
                .unwrap();
            client
                .get(url)
                .send()
                .await
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap()
        });
        json["recentFolders"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    };

    let norm_a = normalize_folder_scope(&folder_a.to_string_lossy());
    let norm_b = normalize_folder_scope(&folder_b.to_string_lossy());

    let initial_recents = fetch_recents(port);
    assert_eq!(initial_recents, vec![norm_a.clone()]);

    // Simulate opening/scanning folder_b via ScanEvent::FolderUpdated
    vcx.update(|_window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.session.folder_path = Some(norm_b.clone());
            app.handle_scan_event(
                ScanEvent::FolderUpdated(comfy_core::scanner::ScanResult {
                    folder: norm_b.clone(),
                    images: Vec::new(),
                    initial_index: 0,
                }),
                cx,
            );
        });
    });

    let deadline2 = std::time::Instant::now() + Duration::from_secs(3);
    let mut updated_recents = Vec::new();
    while std::time::Instant::now() < deadline2 {
        vcx.run_until_parked();
        updated_recents = fetch_recents(port);
        if updated_recents.first() == Some(&norm_b) {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(updated_recents, vec![norm_b, norm_a]);
    // Same endpoint must NOT rebind to a different port
    assert_eq!(core.mobile_controller.status().bound_port, Some(port));

    let _ = tokio_rt
        .runtime_handle()
        .unwrap()
        .block_on(core.mobile_controller.stop());
}

#[gpui_kit::test]
fn gpui_test_drop_policy_allows_workshop_overlay_only(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    assert!(views::dialogs::should_accept_drop_for_overlay(
        false,
        &ActiveOverlay::None
    ));
    assert!(views::dialogs::should_accept_drop_for_overlay(
        false,
        &ActiveOverlay::PromptStudio(PromptStudioTab::Workshop)
    ));
    assert!(!views::dialogs::should_accept_drop_for_overlay(
        true,
        &ActiveOverlay::PromptStudio(PromptStudioTab::Workshop)
    ));
    assert!(!views::dialogs::should_accept_drop_for_overlay(
        false,
        &ActiveOverlay::PromptStudio(PromptStudioTab::TagTaxonomy)
    ));
    assert!(!views::dialogs::should_accept_drop_for_overlay(
        false,
        &ActiveOverlay::ImageTools(ImageToolTab::Converter)
    ));

    let app_dir = tempfile::tempdir().unwrap();
    let img_dir = tempfile::tempdir().unwrap();
    let img_path = img_dir.path().join("drop_sample.png");
    image::RgbaImage::from_pixel(16, 16, image::Rgba([10, 20, 30, 255]))
        .save(&img_path)
        .unwrap();

    let core = Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
    let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
    let (_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(4);
    let ime_flag = Arc::new(AtomicBool::new(false));
    let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1200.), px(780.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let ent = cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core),
                            Arc::clone(&tokio_rt),
                            Arc::clone(&ai),
                            None,
                            None,
                            ime_flag.clone(),
                            false,
                            false,
                            drop_rx,
                            window,
                            cx,
                        )
                    });
                    let weak = ent.downgrade();
                    cx.intercept_keystrokes(move |event, window, cx| {
                        if let Some(e) = weak.upgrade() {
                            handle_comfy_keystroke(&e, event, window, cx);
                        }
                    })
                    .detach();
                    ent
                },
            )
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(wh, cx);
    vcx.run_until_parked();

    // Open PromptStudio(Workshop) and drop an image file -> routes to Workshop, not library
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(
                ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                    PromptStudioTab::Workshop,
                )),
                window,
                cx,
            );
            s.accept_dropped_paths(vec![img_path.clone()], window, cx);
        });
    });
    vcx.run_until_parked();

    shell_ent.read_with(&vcx, |s, cx| {
        assert!(s.last_dropped_paths.is_empty());
        assert!(s.session.folder_path.is_none());
        let ps = s.prompt_studio.as_ref().expect("prompt_studio initialized");
        let ws_targets = ps.read(cx).workshop.read(cx).target_paths().to_vec();
        assert_eq!(ws_targets.len(), 1);
        assert_eq!(ws_targets[0], normalize_path(&img_path.to_string_lossy()));
    });

    // Switch to TagTaxonomy and drop -> blocked with toast
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(
                ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                    PromptStudioTab::TagTaxonomy,
                )),
                window,
                cx,
            );
            s.accept_dropped_paths(vec![img_dir.path().to_path_buf()], window, cx);
        });
    });
    vcx.run_until_parked();

    shell_ent.read_with(&vcx, |s, _| {
        assert!(s
            .toasts
            .items()
            .back()
            .is_some_and(|t| t.message.contains("Close the open window")));
    });
}

#[gpui_kit::test]
fn gpui_test_escape_stack_closes_tag_refiner_before_prompt_studio(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let core = Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
    let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
    let (_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(4);
    let ime_flag = Arc::new(AtomicBool::new(false));
    let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1200.), px(780.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let ent = cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core),
                            Arc::clone(&tokio_rt),
                            Arc::clone(&ai),
                            None,
                            None,
                            ime_flag.clone(),
                            false,
                            false,
                            drop_rx,
                            window,
                            cx,
                        )
                    });
                    let weak = ent.downgrade();
                    cx.intercept_keystrokes(move |event, window, cx| {
                        if let Some(e) = weak.upgrade() {
                            handle_comfy_keystroke(&e, event, window, cx);
                        }
                    })
                    .detach();
                    ent
                },
            )
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(wh, cx);
    vcx.run_until_parked();

    // Open Prompt Studio -> Workshop and open Workshop's nested TagRefiner
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(
                ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                    PromptStudioTab::Workshop,
                )),
                window,
                cx,
            );
        });
        let ws = shell_ent
            .read(cx)
            .prompt_studio
            .as_ref()
            .unwrap()
            .read(cx)
            .workshop
            .clone();
        ws.update(cx, |w, cx| {
            w.open_tag_refiner_for_prompt("1girl, blonde hair, smile".to_string(), window, cx);
        });
    });
    vcx.run_until_parked();

    shell_ent.read_with(&vcx, |s, cx| {
        assert_eq!(
            s.active_overlay,
            ActiveOverlay::PromptStudio(PromptStudioTab::Workshop)
        );
        let ps = s.prompt_studio.as_ref().unwrap().read(cx);
        assert!(ps.workshop.read(cx).has_open_tag_refiner());
    });

    // First Escape closes TagRefiner while keeping Prompt Studio open
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    shell_ent.read_with(&vcx, |s, cx| {
        assert_eq!(
            s.active_overlay,
            ActiveOverlay::PromptStudio(PromptStudioTab::Workshop)
        );
        let ps = s.prompt_studio.as_ref().unwrap().read(cx);
        assert!(!ps.workshop.read(cx).has_open_tag_refiner());
    });

    // Second Escape closes Prompt Studio
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    shell_ent.read_with(&vcx, |s, _| {
        assert_eq!(s.active_overlay, ActiveOverlay::None);
    });
}

#[gpui_kit::test]
fn gpui_test_open_batch_crop_from_single_vs_header_and_tag_refiner_sync(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let img_dir = tempfile::tempdir().unwrap();
    let img_path = img_dir.path().join("single_img.png");
    image::RgbaImage::from_pixel(32, 32, image::Rgba([40, 80, 120, 255]))
        .save(&img_path)
        .unwrap();
    let norm_img = normalize_path(&img_path.to_string_lossy());
    let norm_dir = normalize_folder_scope(&img_dir.path().to_string_lossy());

    let core = Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
    let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
    let (_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(4);
    let ime_flag = Arc::new(AtomicBool::new(false));
    let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1200.), px(780.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let ent = cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core),
                            Arc::clone(&tokio_rt),
                            Arc::clone(&ai),
                            None,
                            None,
                            ime_flag.clone(),
                            false,
                            false,
                            drop_rx,
                            window,
                            cx,
                        )
                    });
                    let weak = ent.downgrade();
                    cx.intercept_keystrokes(move |event, window, cx| {
                        if let Some(e) = weak.upgrade() {
                            handle_comfy_keystroke(&e, event, window, cx);
                        }
                    })
                    .detach();
                    ent
                },
            )
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(wh, cx);
    vcx.run_until_parked();

    // Populate viewer with one image
    vcx.update(|_window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.session.folder_path = Some(norm_dir.clone());
            s.library.images = vec![ImageItemDto {
                path: norm_img.clone(),
                name: "single_img.png".to_string(),
                mtime: 1,
                size: 100,
                width: 32,
                height: 32,
                batch_key: 1,
            }];
            s.library.current_index = 0;
            s.library.current_metadata = Some(ImageMetadataDto {
                prompt: Some("1girl, silver hair, starry sky".to_string()),
                ..Default::default()
            });
            cx.notify();
        });
    });

    // 1. Header Image Tools -> opened_from_single = false, target_path = None
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(
                ShellViewAction::OpenOverlay(ActiveOverlay::ImageTools(ImageToolTab::BatchCrop)),
                window,
                cx,
            );
        });
    });
    vcx.run_until_parked();

    shell_ent.read_with(&vcx, |s, cx| {
        let it = s.image_tools.as_ref().unwrap().read(cx);
        let bc = it.batch_crop.read(cx);
        assert!(!bc.opened_from_single);
        assert!(bc.target_path.is_none());
        assert_eq!(bc.viewer_current_image.as_deref(), Some(norm_img.as_str()));
    });

    // 2. Single Batch Crop -> opened_from_single = true, target_path = Some(norm_img)
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(ShellViewAction::OpenBatchCropFromSingle, window, cx);
        });
    });
    vcx.run_until_parked();

    shell_ent.read_with(&vcx, |s, cx| {
        let it = s.image_tools.as_ref().unwrap().read(cx);
        let bc = it.batch_crop.read(cx);
        assert!(bc.opened_from_single);
        assert_eq!(bc.target_path.as_deref(), Some(norm_img.as_str()));
    });

    // Pressing Esc closes ImageTools cleanly via handle_escape -> CloseOverlay without re-entrancy panic
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    shell_ent.read_with(&vcx, |s, _| {
        assert_eq!(s.active_overlay, ActiveOverlay::None);
    });

    // 3. TagRefiner on_saved syncs Workshop filter -> PromptStudio
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(
                ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                    PromptStudioTab::Workshop,
                )),
                window,
                cx,
            );
            s.handle_action(
                ShellViewAction::OpenOverlay(ActiveOverlay::TagRefiner),
                window,
                cx,
            );
        });
        let tr = shell_ent.read(cx).tag_refiner.clone().unwrap();
        tr.update(cx, |r, cx| {
            r.assign_tag_bucket(
                "silver hair",
                prompt_studio::workshop::TagRefinerBucket::Exact,
                None,
                Some(window),
                cx,
            );
        });
    });
    vcx.run_until_parked();

    shell_ent.read_with(&vcx, |s, cx| {
        let ps = s.prompt_studio.as_ref().unwrap().read(cx);
        assert!(ps
            .workshop
            .read(cx)
            .filter()
            .exact_match
            .contains(&"silver hair".to_string()));
        assert!(core
            .settings
            .get()
            .workshop
            .filter
            .exact_match
            .contains(&"silver hair".to_string()));
    });
}

#[gpui_kit::test]
fn gpui_test_batch_crop_canvas_click_and_esc_input_blur_shortcuts(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, MouseButton};

    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let img_dir = tempfile::tempdir().unwrap();
    let img_path = img_dir.path().join("crop_focus_test.png");
    image::RgbaImage::from_pixel(400, 400, image::Rgba([30, 60, 90, 255]))
        .save(&img_path)
        .unwrap();
    let norm_img = normalize_path(&img_path.to_string_lossy());
    let norm_dir = normalize_folder_scope(&img_dir.path().to_string_lossy());

    let core = Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
    let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
    let (_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(4);
    let ime_flag = Arc::new(AtomicBool::new(false));
    let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1200.), px(780.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let ent = cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core),
                            Arc::clone(&tokio_rt),
                            Arc::clone(&ai),
                            None,
                            None,
                            ime_flag.clone(),
                            false,
                            false,
                            drop_rx,
                            window,
                            cx,
                        )
                    });
                    let weak = ent.downgrade();
                    cx.intercept_keystrokes(move |event, window, cx| {
                        if let Some(e) = weak.upgrade() {
                            handle_comfy_keystroke(&e, event, window, cx);
                        }
                    })
                    .detach();
                    ent
                },
            )
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(wh, cx);
    vcx.run_until_parked();

    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.session.folder_path = Some(norm_dir.clone());
            s.library.images = vec![ImageItemDto {
                path: norm_img.clone(),
                name: "crop_focus_test.png".to_string(),
                mtime: 1,
                size: 100,
                width: 400,
                height: 400,
                batch_key: 1,
            }];
            s.library.current_index = 0;
            s.handle_action(ShellViewAction::OpenBatchCropFromSingle, window, cx);
        });
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        vcx.run_until_parked();
        let done = shell_ent.read_with(&vcx, |s, cx| {
            !s.image_tools
                .as_ref()
                .unwrap()
                .read(cx)
                .batch_crop
                .read(cx)
                .loading
        });
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    vcx.update(|_window, cx| {
        let bc = shell_ent
            .read(cx)
            .image_tools
            .as_ref()
            .unwrap()
            .read(cx)
            .batch_crop
            .clone();
        bc.update(cx, |p, cx| {
            p.crop_state.update(cx, |cs, cx| {
                assert!(
                    cs.image.is_some(),
                    "OpenBatchCropFromSingle must decode image"
                );
                assert!(cs.add_grid(2, 2, cx));
            });
        });
    });
    vcx.run_until_parked();

    // Scenario 1: Clicking BatchCropCanvasElement focuses BatchCropState::focus_handle,
    // and ctrl-c / ctrl-v / delete mutate rects (4 -> 5 -> 4).
    let rect0_center = shell_ent.read_with(&vcx, |s, cx| {
        let bc = s.image_tools.as_ref().unwrap().read(cx).batch_crop.read(cx);
        let cs = bc.crop_state.read(cx);
        assert_eq!(cs.rects.len(), 4);
        cs.natural_rect_to_screen(cs.rects[0]).center()
    });
    vcx.simulate_mouse_down(rect0_center, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(rect0_center, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();

    vcx.update(|window, cx| {
        let cs_fh = shell_ent
            .read(cx)
            .image_tools
            .as_ref()
            .unwrap()
            .read(cx)
            .batch_crop
            .read(cx)
            .crop_state
            .read(cx)
            .focus_handle
            .clone();
        assert!(cs_fh.is_focused(window));
    });

    vcx.simulate_keystrokes("ctrl-c ctrl-v");
    vcx.run_until_parked();
    shell_ent.read_with(&vcx, |s, cx| {
        let cs = s
            .image_tools
            .as_ref()
            .unwrap()
            .read(cx)
            .batch_crop
            .read(cx)
            .crop_state
            .read(cx);
        assert_eq!(cs.rects.len(), 5);
    });

    vcx.simulate_keystrokes("delete");
    vcx.run_until_parked();
    shell_ent.read_with(&vcx, |s, cx| {
        let cs = s
            .image_tools
            .as_ref()
            .unwrap()
            .read(cx)
            .batch_crop
            .read(cx)
            .crop_state
            .read(cx);
        assert_eq!(cs.rects.len(), 4);
    });

    // Scenario 2: Focusing R x C InputState inside ComfyShellApp blocks shortcuts while
    // focused, pressing Esc blurs input without closing overlay, and then ctrl-c / ctrl-v /
    // delete immediately work (4 -> 5 -> 4).
    vcx.update(|window, cx| {
        let bc = shell_ent
            .read(cx)
            .image_tools
            .as_ref()
            .unwrap()
            .read(cx)
            .batch_crop
            .clone();
        let input_fh = bc.read(cx).grid_rows_input().read(cx).focus_handle(cx);
        input_fh.focus(window, cx);
        bc.update(cx, |p, cx| {
            p.crop_state.update(cx, |cs, cx| {
                cs.selected_ids = vec![cs.rects[0].id];
                cx.notify();
            });
        });
    });
    vcx.run_until_parked();
    assert!(vcx.update(|window, cx| window.has_focused_input(cx)));

    vcx.simulate_keystrokes("ctrl-c ctrl-v delete");
    vcx.run_until_parked();
    shell_ent.read_with(&vcx, |s, cx| {
        let cs = s
            .image_tools
            .as_ref()
            .unwrap()
            .read(cx)
            .batch_crop
            .read(cx)
            .crop_state
            .read(cx);
        assert_eq!(cs.rects.len(), 4);
    });

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        assert!(
            !window.has_focused_input(cx),
            "Esc must blur focused R x C input"
        );
        let s = shell_ent.read(cx);
        assert_eq!(
            s.active_overlay,
            ActiveOverlay::ImageTools(ImageToolTab::BatchCrop),
            "Esc while input is focused must NOT close ImageTools overlay"
        );
        let cs_fh = s
            .image_tools
            .as_ref()
            .unwrap()
            .read(cx)
            .batch_crop
            .read(cx)
            .crop_state
            .read(cx)
            .focus_handle
            .clone();
        assert!(
            cs_fh.is_focused(window),
            "Esc blur must land focus on BatchCrop canvas focus_handle"
        );
    });

    vcx.simulate_keystrokes("ctrl-c ctrl-v");
    vcx.run_until_parked();
    shell_ent.read_with(&vcx, |s, cx| {
        let cs = s
            .image_tools
            .as_ref()
            .unwrap()
            .read(cx)
            .batch_crop
            .read(cx)
            .crop_state
            .read(cx);
        assert_eq!(cs.rects.len(), 5);
    });

    vcx.simulate_keystrokes("delete");
    vcx.run_until_parked();
    shell_ent.read_with(&vcx, |s, cx| {
        let cs = s
            .image_tools
            .as_ref()
            .unwrap()
            .read(cx)
            .batch_crop
            .read(cx)
            .crop_state
            .read(cx);
        assert_eq!(cs.rects.len(), 4);
    });
}

#[gpui_kit::test]
fn gpui_test_workshop_submodal_blocks_external_drop(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let img_dir = tempfile::tempdir().unwrap();
    let img_path = img_dir.path().join("modal_guard.png");
    image::RgbaImage::from_pixel(16, 16, image::Rgba([10, 20, 30, 255]))
        .save(&img_path)
        .unwrap();

    let core = Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
    let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
    let (_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(4);
    let ime_flag = Arc::new(AtomicBool::new(false));
    let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1200.), px(780.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core),
                            Arc::clone(&tokio_rt),
                            Arc::clone(&ai),
                            None,
                            None,
                            ime_flag.clone(),
                            false,
                            false,
                            drop_rx,
                            window,
                            cx,
                        )
                    })
                },
            )
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(wh, cx);
    vcx.run_until_parked();

    // Open Workshop + MergeFilterModal -> external drop rejected with toast
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(
                ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                    PromptStudioTab::Workshop,
                )),
                window,
                cx,
            );
            let ps = s.prompt_studio.as_ref().unwrap().clone();
            ps.update(cx, |p, cx| {
                p.workshop
                    .update(cx, |ws, cx| ws.open_merge_filter_modal(cx));
                assert!(p.is_workshop_modal_open(cx));
            });
            s.accept_dropped_paths(vec![img_path.clone()], window, cx);
        });
    });
    vcx.run_until_parked();

    shell_ent.read_with(&vcx, |s, cx| {
        let ps = s.prompt_studio.as_ref().unwrap().read(cx);
        assert!(ps.workshop.read(cx).target_paths().is_empty());
        assert!(s
            .toasts
            .items()
            .back()
            .is_some_and(|t| t.message.contains("Close the open window")));
    });

    // Switch from MergeFilterModal to TagRefiner inside Workshop -> external drop still blocked
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            let ps = s.prompt_studio.as_ref().unwrap().clone();
            ps.update(cx, |p, cx| {
                p.workshop.update(cx, |ws, cx| {
                    assert!(ws.handle_escape(window, cx)); // close MergeFilterModal
                    ws.open_tag_refiner_for_prompt("1girl, smile".to_string(), window, cx);
                });
            });
        });
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            let ps = s.prompt_studio.as_ref().unwrap().clone();
            assert!(ps.read(cx).is_workshop_modal_open(cx));
            s.accept_dropped_paths(vec![img_path.clone()], window, cx);
        });
    });
    vcx.run_until_parked();

    shell_ent.read_with(&vcx, |s, cx| {
        let ps = s.prompt_studio.as_ref().unwrap().read(cx);
        assert!(ps.workshop.read(cx).target_paths().is_empty());
    });
}

#[gpui_kit::test]
fn gpui_test_batch_crop_color_picker_escape_dismisses_popover_without_closing_overlay(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let img_dir = tempfile::tempdir().unwrap();
    let img_path = img_dir.path().join("cp_esc_test.png");
    image::RgbaImage::from_pixel(256, 256, image::Rgba([20, 40, 60, 255]))
        .save(&img_path)
        .unwrap();
    let norm_img = normalize_path(&img_path.to_string_lossy());
    let norm_dir = normalize_folder_scope(&img_dir.path().to_string_lossy());

    let core = Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
    let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
    let (_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(4);
    let ime_flag = Arc::new(AtomicBool::new(false));
    let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1200.), px(780.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let ent = cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core),
                            Arc::clone(&tokio_rt),
                            Arc::clone(&ai),
                            None,
                            None,
                            ime_flag.clone(),
                            false,
                            false,
                            drop_rx,
                            window,
                            cx,
                        )
                    });
                    let weak = ent.downgrade();
                    cx.intercept_keystrokes(move |event, window, cx| {
                        if let Some(e) = weak.upgrade() {
                            handle_comfy_keystroke(&e, event, window, cx);
                        }
                    })
                    .detach();
                    ent
                },
            )
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(wh, cx);
    vcx.run_until_parked();

    // Open BatchCrop and wait for image decode, then add a 2x2 grid with 1 selected box
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.session.folder_path = Some(norm_dir.clone());
            s.library.images = vec![ImageItemDto {
                path: norm_img.clone(),
                name: "cp_esc_test.png".to_string(),
                mtime: 1,
                size: 100,
                width: 256,
                height: 256,
                batch_key: 1,
            }];
            s.library.current_index = 0;
            s.handle_action(ShellViewAction::OpenBatchCropFromSingle, window, cx);
        });
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        vcx.run_until_parked();
        let done = shell_ent.read_with(&vcx, |s, cx| {
            !s.image_tools
                .as_ref()
                .unwrap()
                .read(cx)
                .batch_crop
                .read(cx)
                .loading
        });
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let (bc_ent, cp_ent) = vcx.update(|_window, cx| {
        let bc = shell_ent
            .read(cx)
            .image_tools
            .as_ref()
            .unwrap()
            .read(cx)
            .batch_crop
            .clone();
        let cp = bc.read(cx).color_picker(cx);
        bc.update(cx, |p, cx| {
            p.crop_state.update(cx, |cs, cx| {
                assert!(cs.image.is_some());
                assert!(cs.add_grid(2, 2, cx));
                cs.selected_ids = vec![cs.rects[0].id];
                cx.notify();
            });
        });
        (bc, cp)
    });
    vcx.run_until_parked();

    // 1. With 1 selected box + open ColorPicker popover: Esc dismisses popover only,
    // preserving the selected box and keeping BatchCrop overlay open.
    vcx.update(|_window, cx| {
        cp_ent.update(cx, |cp, cx| cp.set_open(true, cx));
    });
    vcx.run_until_parked();
    shell_ent.read_with(&vcx, |s, cx| {
        assert!(cp_ent.read(cx).is_open());
        assert!(s
            .image_tools
            .as_ref()
            .unwrap()
            .read(cx)
            .has_open_popover(cx));
    });

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    shell_ent.read_with(&vcx, |s, cx| {
        assert!(
            !cp_ent.read(cx).is_open(),
            "Esc must close ColorPicker popover"
        );
        assert_eq!(
            s.active_overlay,
            ActiveOverlay::ImageTools(ImageToolTab::BatchCrop),
            "Esc must NOT close ImageTools overlay when dismissing ColorPicker"
        );
        assert_eq!(
            bc_ent.read(cx).crop_state.read(cx).selected_ids.len(),
            1,
            "Esc dismissing ColorPicker must NOT deselect crop boxes"
        );
    });

    // 2. With 0 selected boxes + open ColorPicker popover: first Esc dismisses popover only,
    // second Esc closes ImageTools overlay.
    vcx.update(|_window, cx| {
        bc_ent.update(cx, |p, cx| {
            p.crop_state.update(cx, |cs, cx| {
                cs.selected_ids.clear();
                cx.notify();
            });
        });
        cp_ent.update(cx, |cp, cx| cp.set_open(true, cx));
    });
    vcx.run_until_parked();
    assert!(vcx.read(|cx| cp_ent.read(cx).is_open()));

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    shell_ent.read_with(&vcx, |s, cx| {
        assert!(
            !cp_ent.read(cx).is_open(),
            "Esc with 0 selected boxes must close ColorPicker popover"
        );
        assert_eq!(
            s.active_overlay,
            ActiveOverlay::ImageTools(ImageToolTab::BatchCrop),
            "Esc with 0 selected boxes must keep ImageTools overlay open when ColorPicker was open"
        );
    });

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    shell_ent.read_with(&vcx, |s, _| {
        assert_eq!(
            s.active_overlay,
            ActiveOverlay::None,
            "Second Esc after ColorPicker closed and 0 boxes selected closes ImageTools"
        );
    });

    // 3. With ColorPicker popover open AND hex InputState focused inside it: Esc dismisses
    // ColorPicker popover cleanly without stealing focus or closing ImageTools.
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(
                ShellViewAction::OpenOverlay(ActiveOverlay::ImageTools(ImageToolTab::BatchCrop)),
                window,
                cx,
            );
        });
    });
    vcx.run_until_parked();
    vcx.update(|_window, cx| {
        cp_ent.update(cx, |cp, cx| cp.set_open(true, cx));
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        let hex_fh = cp_ent.read(cx).hex_input().read(cx).focus_handle(cx);
        hex_fh.focus(window, cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        assert!(window.has_focused_input(cx));
        assert!(cp_ent.read(cx).is_open());
    });

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    shell_ent.read_with(&vcx, |s, cx| {
        assert!(
            !cp_ent.read(cx).is_open(),
            "Esc while hex InputState is focused inside ColorPicker must dismiss popover"
        );
        assert_eq!(
            s.active_overlay,
            ActiveOverlay::ImageTools(ImageToolTab::BatchCrop),
            "Esc while hex InputState is focused must keep ImageTools overlay open"
        );
    });
}

#[gpui_kit::test]
fn gpui_test_prompt_studio_select_dropdown_escape_closes_dropdown_without_closing_overlay(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let core = Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
    let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
    let (_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(4);
    let ime_flag = Arc::new(AtomicBool::new(false));
    let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1280.), px(860.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let ent = cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core),
                            Arc::clone(&tokio_rt),
                            Arc::clone(&ai),
                            None,
                            None,
                            ime_flag.clone(),
                            false,
                            false,
                            drop_rx,
                            window,
                            cx,
                        )
                    });
                    let weak = ent.downgrade();
                    cx.intercept_keystrokes(move |event, window, cx| {
                        if let Some(e) = weak.upgrade() {
                            handle_comfy_keystroke(&e, event, window, cx);
                        }
                    })
                    .detach();
                    ent
                },
            )
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(wh, cx);
    vcx.run_until_parked();

    let open_first_select_in_prompt_studio = |vcx: &mut VisualTestContext, max_steps: usize| {
        vcx.update(|window, cx| {
            let ps = shell_ent.read(cx).prompt_studio.as_ref().unwrap().clone();
            ps.read(cx).focus_handle(cx).focus(window, cx);
        });
        vcx.run_until_parked();
        for _ in 0..max_steps {
            vcx.update(|window, cx| {
                window.focus_next(cx);
            });
            vcx.run_until_parked();
            vcx.simulate_keystrokes("down");
            vcx.run_until_parked();
            let open = vcx.read(gpui_kit::base::GlobalState::is_in_deferred_context);
            if open {
                return true;
            }
        }
        false
    };

    // 1. PromptStudio -> TagTaxonomy (`preset_select`):
    // Esc #1 closes the open Select dropdown without closing the PromptStudio overlay;
    // Esc #2 closes the PromptStudio overlay.
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(
                ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                    PromptStudioTab::TagTaxonomy,
                )),
                window,
                cx,
            );
        });
    });
    vcx.run_until_parked();
    assert!(
        open_first_select_in_prompt_studio(&mut vcx, 25),
        "TagTaxonomy preset_select dropdown should open via keyboard focus + down"
    );
    vcx.read(|cx| {
        assert!(gpui_kit::base::GlobalState::is_in_deferred_context(cx));
        assert_eq!(
            shell_ent.read(cx).active_overlay,
            ActiveOverlay::PromptStudio(PromptStudioTab::TagTaxonomy)
        );
    });

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    vcx.read(|cx| {
        assert!(
            !gpui_kit::base::GlobalState::is_in_deferred_context(cx),
            "First Esc must dismiss TagTaxonomy Select dropdown"
        );
        assert_eq!(
            shell_ent.read(cx).active_overlay,
            ActiveOverlay::PromptStudio(PromptStudioTab::TagTaxonomy),
            "First Esc dismissing Select dropdown must NOT close PromptStudio overlay"
        );
    });

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    shell_ent.read_with(&vcx, |s, _| {
        assert_eq!(
            s.active_overlay,
            ActiveOverlay::None,
            "Second Esc after Select closed must close PromptStudio overlay"
        );
    });

    // 2. PromptStudio -> AiComposer (`comfy_size_select`):
    // Esc #1 closes the open Select dropdown without closing the PromptStudio overlay;
    // Esc #2 closes the PromptStudio overlay.
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(
                ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                    PromptStudioTab::AiComposer,
                )),
                window,
                cx,
            );
        });
    });
    vcx.run_until_parked();
    assert!(
        open_first_select_in_prompt_studio(&mut vcx, 40),
        "AiComposer Select dropdown should open via keyboard focus + down"
    );
    vcx.read(|cx| {
        assert!(gpui_kit::base::GlobalState::is_in_deferred_context(cx));
        assert_eq!(
            shell_ent.read(cx).active_overlay,
            ActiveOverlay::PromptStudio(PromptStudioTab::AiComposer)
        );
    });

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    vcx.read(|cx| {
        assert!(
            !gpui_kit::base::GlobalState::is_in_deferred_context(cx),
            "First Esc must dismiss AiComposer Select dropdown"
        );
        assert_eq!(
            shell_ent.read(cx).active_overlay,
            ActiveOverlay::PromptStudio(PromptStudioTab::AiComposer),
            "First Esc dismissing AiComposer Select must NOT close PromptStudio overlay"
        );
    });

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    shell_ent.read_with(&vcx, |s, _| {
        assert_eq!(
            s.active_overlay,
            ActiveOverlay::None,
            "Second Esc after AiComposer Select closed must close PromptStudio overlay"
        );
    });

    // 3. FilterPanel searchable `model_select`:
    // Esc must dismiss the Select dropdown (and not get intercepted by blur-to-shell
    // while the Select's internal search query input is focused).
    let model_select = shell_ent.read_with(&vcx, |s, cx| {
        s.sidebar
            .read(cx)
            .filter_panel
            .read(cx)
            .model_select
            .clone()
    });
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.sidebar.update(cx, |sb, cx| {
                sb.filter_panel.update(cx, |fp, cx| {
                    fp.filters_expanded = true;
                    cx.notify();
                });
            });
            cx.notify();
        });
        let ms_fh = model_select.read(cx).focus_handle(cx);
        ms_fh.focus(window, cx);
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("down");
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        assert!(
            gpui_kit::base::GlobalState::is_in_deferred_context(cx),
            "FilterPanel model_select dropdown should open on down"
        );
        assert!(
            window.has_focused_input(cx),
            "Searchable FilterPanel model_select focuses its internal query input when open"
        );
    });

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        assert!(
            !gpui_kit::base::GlobalState::is_in_deferred_context(cx),
            "Esc must dismiss FilterPanel searchable Select instead of leaving it stuck open"
        );
        assert!(
            !window.has_focused_input(cx),
            "Esc dismissing FilterPanel model_select must restore focus to Select trigger"
        );
    });
}

#[gpui_kit::test]
fn comfy_shell_view_modes_switch_cleanly_and_inspector_auto_hides_in_triage_and_compare(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let lib_dir = tempfile::tempdir().unwrap();
    image::RgbaImage::from_pixel(16, 16, image::Rgba([20, 40, 80, 255]))
        .save(lib_dir.path().join("one.png"))
        .unwrap();
    image::RgbaImage::from_pixel(16, 16, image::Rgba([80, 40, 20, 255]))
        .save(lib_dir.path().join("two.png"))
        .unwrap();

    let core = Arc::new(
        startup::CoreServices::init_in_dir_with_secrets(
            app_dir.path().to_path_buf(),
            false,
            comfy_core::secrets::SecretStore::with_backend(Arc::new(
                comfy_core::secrets::MemoryKeyringBackend::new(),
            )),
        )
        .unwrap(),
    );
    let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1280.), px(800.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let (_tx, rx) = async_channel::bounded(4);
                    let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));
                    let open = lib_dir.path().to_path_buf();
                    cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core),
                            Arc::clone(&tokio_rt),
                            ai,
                            Some(open),
                            None,
                            Arc::new(AtomicBool::new(false)),
                            false,
                            false,
                            rx,
                            window,
                            cx,
                        )
                    })
                },
            )
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(wh, cx);

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        vcx.run_until_parked();
        if shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 1) {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 1));

    for (mode, expect_inspector) in [
        (ViewMode::Single, true),
        (ViewMode::Batch, true),
        (ViewMode::Triage, false),
        (ViewMode::Compare, false),
    ] {
        vcx.update(|window, cx| {
            shell_ent.update(cx, |app, cx| {
                app.handle_action(ShellViewAction::SetViewMode(mode), window, cx);
            });
        });
        vcx.run_until_parked();
        shell_ent.read_with(&vcx, |app, _| {
            assert_eq!(app.library.view_mode, mode);
            assert_eq!(
                views::inspector::is_inspector_visible(app.library.view_mode),
                expect_inspector
            );
            assert_eq!(
                app.masonry_state.borrow().is_triage_mode,
                mode == ViewMode::Triage
            );
        });
        let (vm_str, _) = mode.to_legacy_viewer();
        assert_eq!(core.settings.get().viewer.view_mode, vm_str);
    }
}

#[gpui_kit::test]
fn comfy_shell_folder_actions_dialogs_cancel_without_mutating_files(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt as _;

    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let lib_dir = tempfile::tempdir().unwrap();
    let sunset_dir = lib_dir.path().join("sunset");
    std::fs::create_dir_all(&sunset_dir).unwrap();
    let img_path = lib_dir.path().join("sunset_nude.png");
    image::RgbaImage::from_pixel(16, 16, image::Rgba([255, 120, 40, 255]))
        .save(&img_path)
        .unwrap();

    let core = Arc::new(
        startup::CoreServices::init_in_dir_with_secrets(
            app_dir.path().to_path_buf(),
            false,
            comfy_core::secrets::SecretStore::with_backend(Arc::new(
                comfy_core::secrets::MemoryKeyringBackend::new(),
            )),
        )
        .unwrap(),
    );
    core.settings
        .patch(serde_json::json!({
            "mobileServer": {
                "nsfwTags": ["nude"]
            }
        }))
        .unwrap();
    let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1280.), px(800.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let (_tx, rx) = async_channel::bounded(4);
                    let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));
                    let open = lib_dir.path().to_path_buf();
                    cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core),
                            Arc::clone(&tokio_rt),
                            ai,
                            Some(open),
                            None,
                            Arc::new(AtomicBool::new(false)),
                            false,
                            false,
                            rx,
                            window,
                            cx,
                        )
                    })
                },
            )
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(wh, cx);

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        vcx.run_until_parked();
        if shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 1) {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 1));

    // Ensure DB row carries prompt tags so both Auto-Classify and Move NSFW open confirmation dialogs
    let norm_img = normalize_path(&img_path.to_string_lossy());
    let info = comfy_core::types::ImageInfo {
        path: norm_img,
        name: "sunset_nude.png".into(),
        mtime: 1,
        size: std::fs::metadata(&img_path).unwrap().len(),
    };
    let meta = comfy_core::types::ImageMetadata {
        prompt: Some("1girl, sunset, nude".into()),
        ..Default::default()
    };
    core.db
        .write(|c| {
            c.insert_images_batch(vec![(&info, meta)])
                .map_err(|e| e.to_string())
        })
        .unwrap();

    for kind in [
        FolderActionKind::AutoClassify,
        FolderActionKind::MoveNsfw,
        FolderActionKind::MoveToNas,
    ] {
        vcx.update(|window, cx| {
            shell_ent.update(cx, |app, cx| {
                app.handle_action(ShellViewAction::TriggerFolderAction(kind), window, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert!(
                window.has_active_dialog(cx),
                "{kind:?} must open a confirmation dialog before mutating files"
            );
            window.close_dialog(cx);
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert!(
                !window.has_active_dialog(cx),
                "Cancel/close must dismiss {kind:?} dialog cleanly"
            );
        });
        assert!(
            img_path.exists(),
            "Cancelling {kind:?} dialog must NOT move or delete {img_path:?}"
        );
        assert!(!sunset_dir.join("sunset_nude.png").exists());
        assert!(!lib_dir.path().join("nsfw/sunset_nude.png").exists());
    }
}

#[gpui_kit::test]
fn comfy_shell_active_folder_b_scan_survives_stale_folder_a_updates(cx: &mut TestAppContext) {
    use comfy_core::scanner::ScannerHost as _;

    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let lib_dir = tempfile::tempdir().unwrap();
    let folder_a = lib_dir.path().join("folder_a");
    let folder_b = lib_dir.path().join("folder_b");
    std::fs::create_dir_all(&folder_a).unwrap();
    std::fs::create_dir_all(&folder_b).unwrap();
    let img_a = folder_a.join("a1.png");
    let img_b1 = folder_b.join("b1.png");
    let img_b2 = folder_b.join("b2.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255]))
        .save(&img_a)
        .unwrap();
    image::RgbaImage::from_pixel(8, 8, image::Rgba([40, 50, 60, 255]))
        .save(&img_b1)
        .unwrap();
    image::RgbaImage::from_pixel(8, 8, image::Rgba([70, 80, 90, 255]))
        .save(&img_b2)
        .unwrap();

    let norm_a = normalize_folder_scope(&folder_a.to_string_lossy());
    let norm_b = normalize_folder_scope(&folder_b.to_string_lossy());

    let core = Arc::new(
        startup::CoreServices::init_in_dir_with_secrets(
            app_dir.path().to_path_buf(),
            false,
            comfy_core::secrets::SecretStore::with_backend(Arc::new(
                comfy_core::secrets::MemoryKeyringBackend::new(),
            )),
        )
        .unwrap(),
    );
    let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1200.), px(780.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let (_tx, rx) = async_channel::bounded(4);
                    let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));
                    let open = folder_a.clone();
                    cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core),
                            Arc::clone(&tokio_rt),
                            ai,
                            Some(open),
                            None,
                            Arc::new(AtomicBool::new(false)),
                            false,
                            false,
                            rx,
                            window,
                            cx,
                        )
                    })
                },
            )
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(wh, cx);

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        vcx.run_until_parked();
        if shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 1) {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans == 1));

    let (gen_a, stale_host_a) = shell_ent.read_with(&vcx, |app, _| {
        let g = app.scan_gen.load(Ordering::Acquire);
        let h = app.make_scan_host(g, norm_a.clone());
        (g, h)
    });
    assert_eq!(gen_a, 1);

    // Switch to folder_b and immediately inject stale folder_a FolderUpdated events across all 3 paths:
    // 1) stale watcher host_a.emit(...), 2) already-queued (gen_a, FolderUpdated(folder_a)) on scan_tx,
    // 3) direct handle_scan_event(FolderUpdated(folder_a)).
    let stale_res_a = comfy_core::scanner::ScanResult {
        folder: norm_a.clone(),
        images: vec![ImageInfo {
            path: normalize_path(&img_a.to_string_lossy()),
            name: "a1.png".to_string(),
            mtime: 1,
            size: 10,
        }],
        initial_index: 0,
    };
    let gen_b = vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.handle_action(
                ShellViewAction::OpenFolder {
                    path: norm_b.clone(),
                    recursive: false,
                },
                window,
                cx,
            );
            let g_b = app.scan_gen.load(Ordering::Acquire);
            assert!(g_b > gen_a);

            // Path 1: stale watcher sink from folder_a
            stale_host_a.emit(ScanEvent::FolderUpdated(stale_res_a.clone()));
            // Path 2: pre-queued event stamped with gen_a
            let _ = app
                .scan_tx
                .try_send((gen_a, ScanEvent::FolderUpdated(stale_res_a.clone())));
            // Path 3: direct FolderUpdated for folder_a while active folder is folder_b
            app.handle_scan_event(ScanEvent::FolderUpdated(stale_res_a), cx);
            g_b
        })
    });

    let deadline2 = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline2 {
        vcx.run_until_parked();
        if shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 2) {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    shell_ent.read_with(&vcx, |app, _| {
        assert_eq!(
            app.session.folder_path.as_deref(),
            Some(norm_b.as_str()),
            "stale folder_a FolderUpdated must NOT revert session.folder_path"
        );
        assert_eq!(
            app.scan_gen.load(Ordering::Acquire),
            gen_b,
            "FolderUpdated must NOT increment scan_gen or invalidate folder_b's active scan"
        );
        assert_eq!(app.completed_folder_scans, 2);
        let names: Vec<&str> = app.library.images.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["b1.png", "b2.png"]);
    });
}

fn write_settled_test_png(path: &Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    image::RgbaImage::from_pixel(16, 16, image::Rgba([30, 120, 210, 255]))
        .save(path)
        .unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(10);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(old))
        .unwrap();
}

#[gpui_kit::test]
fn comfy_shell_same_scope_rescan_preserves_live_watcher_events(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let lib_dir = tempfile::tempdir().unwrap();
    let first_path = lib_dir.path().join("01_first.png");
    write_settled_test_png(&first_path);

    let core = Arc::new(
        startup::CoreServices::init_in_dir_with_secrets(
            app_dir.path().to_path_buf(),
            false,
            comfy_core::secrets::SecretStore::with_backend(Arc::new(
                comfy_core::secrets::MemoryKeyringBackend::new(),
            )),
        )
        .unwrap(),
    );
    let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1200.), px(780.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let (_tx, rx) = async_channel::bounded(4);
                    let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));
                    let open = lib_dir.path().to_path_buf();
                    cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core),
                            Arc::clone(&tokio_rt),
                            ai,
                            Some(open),
                            None,
                            Arc::new(AtomicBool::new(false)),
                            false,
                            false,
                            rx,
                            window,
                            cx,
                        )
                    })
                },
            )
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(wh, cx);

    let wait_scans = |vcx: &mut VisualTestContext, target: u64| {
        let deadline = std::time::Instant::now() + Duration::from_secs(6);
        while std::time::Instant::now() < deadline {
            vcx.run_until_parked();
            if shell_ent.read_with(vcx, |app, _| app.completed_folder_scans >= target) {
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!(
            "timed out waiting for completed_folder_scans >= {target} (got {})",
            shell_ent.read_with(vcx, |app, _| app.completed_folder_scans)
        );
    };

    wait_scans(&mut vcx, 1);
    shell_ent.read_with(&vcx, |app, _| {
        assert_eq!(app.scan_gen.load(Ordering::Acquire), 1);
        assert_eq!(app.library.images.len(), 1);
    });

    // Re-scan same folder & recursive=false via SortMethod change (NameAsc -> Newest)
    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.handle_action(
                ShellViewAction::ApplySearch {
                    query: String::new(),
                    model: String::new(),
                    sampler: String::new(),
                    sort_method: app_state::SortMethod::Newest,
                    recursive: false,
                    search_library_folders: false,
                },
                window,
                cx,
            );
        });
    });
    wait_scans(&mut vcx, 2);

    // Re-scan again via ReloadFolder (same folder, same recursive, same SortMethod)
    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.handle_action(ShellViewAction::ReloadFolder, window, cx);
        });
    });
    wait_scans(&mut vcx, 3);
    shell_ent.read_with(&vcx, |app, _| {
        assert_eq!(app.scan_gen.load(Ordering::Acquire), 3);
    });

    // Write a new image on disk and verify live watcher FolderDelta + DB indexing arrive
    std::thread::sleep(Duration::from_millis(80));
    let added_path = lib_dir.path().join("02_live_added.png");
    write_settled_test_png(&added_path);
    let added_norm = normalize_path(&added_path.to_string_lossy());

    let deadline_add = std::time::Instant::now() + Duration::from_secs(6);
    let mut saw_added = false;
    while std::time::Instant::now() < deadline_add {
        vcx.run_until_parked();
        let in_ui = shell_ent.read_with(&vcx, |app, _| {
            app.library
                .images
                .iter()
                .any(|i| i.name == "02_live_added.png")
        });
        let in_db = core
            .db
            .read(|conn| {
                conn.conn
                    .query_row(
                        "SELECT width, height FROM images WHERE path = ?1 COLLATE NOCASE",
                        [&added_norm],
                        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                    )
                    .map_err(|e| e.to_string())
            })
            .is_ok_and(|(w, h)| w == 16 && h == 16);
        if in_ui && in_db {
            saw_added = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        saw_added,
        "same-scope rescans must NOT silence live watcher FolderDelta/MetadataChunkUpdated (images={:?})",
        shell_ent.read_with(&vcx, |app, _| {
            app.library
                .images
                .iter()
                .map(|i| i.name.clone())
                .collect::<Vec<_>>()
        })
    );

    // Delete 01_first.png and verify live removal delta updates library.images
    std::fs::remove_file(&first_path).unwrap();
    let deadline_del = std::time::Instant::now() + Duration::from_secs(6);
    let mut saw_removed = false;
    while std::time::Instant::now() < deadline_del {
        vcx.run_until_parked();
        let names = shell_ent.read_with(&vcx, |app, _| {
            app.library
                .images
                .iter()
                .map(|i| i.name.clone())
                .collect::<Vec<_>>()
        });
        if names == vec!["02_live_added.png".to_string()] {
            saw_removed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        saw_removed,
        "live watcher deletion delta should remove 01_first.png after same-scope rescans"
    );
}

#[gpui_kit::test]
fn comfy_shell_recursive_toggle_resets_watcher_scope_and_drops_stale_events(
    cx: &mut TestAppContext,
) {
    use comfy_core::scanner::ScannerHost as _;

    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let lib_dir = tempfile::tempdir().unwrap();
    write_settled_test_png(&lib_dir.path().join("top.png"));
    write_settled_test_png(&lib_dir.path().join("sub/nested_init.png"));
    let norm_lib = normalize_folder_scope(&lib_dir.path().to_string_lossy());

    let core = Arc::new(
        startup::CoreServices::init_in_dir_with_secrets(
            app_dir.path().to_path_buf(),
            false,
            comfy_core::secrets::SecretStore::with_backend(Arc::new(
                comfy_core::secrets::MemoryKeyringBackend::new(),
            )),
        )
        .unwrap(),
    );
    let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1200.), px(780.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let (_tx, rx) = async_channel::bounded(4);
                    let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));
                    let open = lib_dir.path().to_path_buf();
                    cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core),
                            Arc::clone(&tokio_rt),
                            ai,
                            Some(open),
                            None,
                            Arc::new(AtomicBool::new(false)),
                            false,
                            false,
                            rx,
                            window,
                            cx,
                        )
                    })
                },
            )
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(wh, cx);

    let deadline1 = std::time::Instant::now() + Duration::from_secs(6);
    while std::time::Instant::now() < deadline1 {
        vcx.run_until_parked();
        if shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 1) {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(
        shell_ent.read_with(&vcx, |app, _| app.library.images.len()),
        1
    );

    let (stale_gen, stale_host) = shell_ent.read_with(&vcx, |app, _| {
        let g = app.scan_gen.load(Ordering::Acquire);
        let h = app.make_scan_host(g, norm_lib.clone());
        (g, h)
    });

    // Toggle recursive=true and immediately inject stale non-recursive FolderDelta
    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.handle_action(
                ShellViewAction::ApplySearch {
                    query: String::new(),
                    model: String::new(),
                    sampler: String::new(),
                    sort_method: app_state::SortMethod::NameAsc,
                    recursive: true,
                    search_library_folders: false,
                },
                window,
                cx,
            );
            let stale_delta = FolderDelta {
                folder: norm_lib.clone(),
                removed: vec![normalize_path(
                    &lib_dir.path().join("top.png").to_string_lossy(),
                )],
                added: Vec::new(),
                total: 0,
                checksum: 0,
            };
            stale_host.emit(ScanEvent::FolderDelta(stale_delta.clone()));
            let _ = app
                .scan_tx
                .try_send((stale_gen, ScanEvent::FolderDelta(stale_delta)));
        });
    });

    let deadline2 = std::time::Instant::now() + Duration::from_secs(6);
    while std::time::Instant::now() < deadline2 {
        vcx.run_until_parked();
        if shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans >= 2) {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(
        shell_ent.read_with(&vcx, |app, _| app.library.images.len()),
        2,
        "recursive=true scan must find both top.png and sub/nested_init.png and drop stale non-recursive deltas"
    );

    // Live nested write must be observed by the new recursive watcher
    std::thread::sleep(Duration::from_millis(80));
    write_settled_test_png(&lib_dir.path().join("sub/03_live_nested.png"));
    let deadline3 = std::time::Instant::now() + Duration::from_secs(6);
    let mut saw_nested = false;
    while std::time::Instant::now() < deadline3 {
        vcx.run_until_parked();
        if shell_ent.read_with(&vcx, |app, _| {
            app.library
                .images
                .iter()
                .any(|i| i.name == "03_live_nested.png")
        }) {
            saw_nested = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        saw_nested,
        "toggling recursive=true must install recursive watcher delivering nested FolderDelta"
    );
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&[0, 0, 0, 0]);
    out
}

fn write_png_with_prompt(path: &Path, parameters: &str) {
    let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&16u32.to_be_bytes());
    ihdr[4..8].copy_from_slice(&16u32.to_be_bytes());
    png.extend(png_chunk(b"IHDR", &ihdr));
    let mut text = b"parameters\0".to_vec();
    text.extend_from_slice(parameters.as_bytes());
    png.extend(png_chunk(b"tEXt", &text));
    png.extend(png_chunk(b"IDAT", &[0u8; 4]));
    png.extend(png_chunk(b"IEND", &[]));
    std::fs::write(path, png).unwrap();
}

fn click_selector(vcx: &mut VisualTestContext, selector: &'static str) {
    vcx.run_until_parked();
    let viewport = vcx.update(|window, cx| {
        let _ = window.draw(cx);
        window.viewport_size()
    });
    let bounds = vcx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("expected debug_bounds for `{selector}`"));
    let center = bounds.center();
    assert!(
        center.x >= px(0.0)
            && center.y >= px(0.0)
            && center.x <= viewport.width
            && center.y <= viewport.height,
        "selector `{selector}` center {center:?} (bounds {bounds:?}) lies outside window viewport {viewport:?}; enlarge test window or scroll container before clicking"
    );
    vcx.simulate_click(center, gpui_kit::Modifiers::none());
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();
}

struct PromptStudioShellHarness {
    _app_dir: tempfile::TempDir,
    _drop_tx: async_channel::Sender<Vec<PathBuf>>,
    core: Arc<CoreServices>,
    shell_ent: Entity<ComfyShellApp>,
    vcx: VisualTestContext,
}

fn open_prompt_studio_shell_harness(cx: &mut TestAppContext) -> PromptStudioShellHarness {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let core = Arc::new(CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap());
    let tokio_rt = Arc::new(AppTokioRuntime::new().unwrap());
    let (drop_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(4);
    let ime_flag = Arc::new(AtomicBool::new(false));
    let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1280.), px(860.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let ent = cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core),
                            Arc::clone(&tokio_rt),
                            Arc::clone(&ai),
                            None,
                            None,
                            ime_flag.clone(),
                            false,
                            false,
                            drop_rx,
                            window,
                            cx,
                        )
                    });
                    let weak = ent.downgrade();
                    cx.intercept_keystrokes(move |event, window, cx| {
                        if let Some(e) = weak.upgrade() {
                            handle_comfy_keystroke(&e, event, window, cx);
                        }
                    })
                    .detach();
                    ent
                },
            )
        })
        .unwrap();
    let vcx = VisualTestContext::from_window(wh, cx);
    vcx.run_until_parked();

    PromptStudioShellHarness {
        _app_dir: app_dir,
        _drop_tx: drop_tx,
        core,
        shell_ent,
        vcx,
    }
}

fn prompt_studio_entity(
    shell_ent: &Entity<ComfyShellApp>,
    cx: &App,
) -> Entity<PromptStudioController> {
    shell_ent
        .read(cx)
        .prompt_studio
        .clone()
        .expect("prompt_studio initialized")
}

fn read_prompt_studio<R>(
    shell_ent: &Entity<ComfyShellApp>,
    vcx: &VisualTestContext,
    f: impl FnOnce(&ComfyShellApp, &PromptStudioController, &App) -> R,
) -> R {
    shell_ent.read_with(vcx, |s, cx| {
        let ps = s.prompt_studio.as_ref().expect("prompt_studio initialized");
        f(s, ps.read(cx), cx)
    })
}

fn run_workshop_generate_and_wait(
    shell_ent: &Entity<ComfyShellApp>,
    vcx: &mut VisualTestContext,
    failure_msg: &str,
) -> Vec<String> {
    click_selector(vcx, "ws-run-generate");
    let gen_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < gen_deadline {
        vcx.run_until_parked();
        let ready = read_prompt_studio(shell_ent, vcx, |_, ps, cx| {
            !ps.workshop.read(cx).generated_prompts().is_empty()
        });
        if ready {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let generated_prompts = read_prompt_studio(shell_ent, vcx, |_, ps, cx| {
        ps.workshop.read(cx).generated_prompts()
    });
    assert!(!generated_prompts.is_empty(), "{failure_msg}");
    generated_prompts
}

#[gpui_kit::test]
fn gpui_test_prompt_studio_tab_bar_clicks_and_drop_guard_sync_without_lease_panic(
    cx: &mut TestAppContext,
) {
    let media_dir = tempfile::tempdir().unwrap();
    let drop_dir = tempfile::tempdir().unwrap();
    let first_img = media_dir.path().join("workshop_source_1.png");
    let second_img = media_dir.path().join("workshop_source_2.png");
    write_png_with_prompt(
        &first_img,
        "1girl, silver hair, cathedral\nNegative prompt: blurry\nSteps: 20, Sampler: Euler a",
    );
    write_png_with_prompt(
        &second_img,
        "1girl, blue eyes, starry sky\nSteps: 20, Sampler: Euler a",
    );

    let PromptStudioShellHarness {
        _app_dir,
        _drop_tx,
        core,
        shell_ent,
        mut vcx,
    } = open_prompt_studio_shell_harness(cx);

    let assert_prompt_studio_tab = |vcx: &VisualTestContext, expected: PromptStudioTab| {
        read_prompt_studio(&shell_ent, vcx, |s, ps, _| {
            assert_eq!(
                s.active_overlay,
                ActiveOverlay::PromptStudio(expected),
                "ComfyShellApp::active_overlay must match clicked tab {expected:?}"
            );
            assert_eq!(
                ps.active_tab, expected,
                "PromptStudioController::active_tab must match clicked tab {expected:?}"
            );
        });
    };

    // 1. Open Prompt Studio (Workshop), drop a prompted PNG, and generate Workshop output.
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(
                ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                    PromptStudioTab::Workshop,
                )),
                window,
                cx,
            );
            s.accept_dropped_paths(vec![first_img.clone()], window, cx);
        });
    });
    vcx.run_until_parked();
    assert_prompt_studio_tab(&vcx, PromptStudioTab::Workshop);

    let generated_prompts = run_workshop_generate_and_wait(
        &shell_ent,
        &mut vcx,
        "Workshop must generate prompt results from dropped PNG metadata",
    );

    // 2. Click Tag Taxonomy via segmented TabBar: no lease panic, lockstep overlay/tab sync,
    //    and Workshop prompt cache is refreshed & importable inside Tag Taxonomy.
    click_selector(&mut vcx, "prompt-studio-tab-taxonomy");
    assert_prompt_studio_tab(&vcx, PromptStudioTab::TagTaxonomy);
    read_prompt_studio(&shell_ent, &vcx, |_, ps, _| {
        assert_eq!(
            ps.cached_workshop_prompts(),
            generated_prompts,
            "Switching to Tag Taxonomy must keep shared Workshop prompt cache synced"
        );
    });

    click_selector(&mut vcx, "tax-import-workshop");
    let import_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < import_deadline {
        vcx.run_until_parked();
        let imported = read_prompt_studio(&shell_ent, &vcx, |_, ps, cx| {
            !ps.taxonomy.read(cx).lines().is_empty()
        });
        if imported {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let imported_lines = read_prompt_studio(&shell_ent, &vcx, |_, ps, cx| {
        ps.taxonomy.read(cx).lines().to_vec()
    });
    assert_eq!(
        imported_lines, generated_prompts,
        "Tag Taxonomy Workshop import must read the latest Workshop prompt cache"
    );

    // 3. Post-click drop-guard integrity: dropping a folder while on Tag Taxonomy must emit
    //    the blocking toast without mutating library folder or Workshop target paths.
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.accept_dropped_paths(vec![drop_dir.path().to_path_buf()], window, cx);
        });
    });
    vcx.run_until_parked();
    read_prompt_studio(&shell_ent, &vcx, |s, ps, cx| {
        assert!(
            s.toasts
                .items()
                .back()
                .is_some_and(|t| t.message.contains("Close the open window")),
            "Dropping a folder while on Tag Taxonomy must emit blocking informational toast"
        );
        assert!(
            s.session.folder_path.is_none(),
            "Blocked drop must not mutate Desktop Workspace library folder"
        );
        let ws_targets = ps.workshop.read(cx).target_paths().to_vec();
        assert_eq!(
            ws_targets,
            vec![normalize_path(&first_img.to_string_lossy())],
            "Blocked drop on Tag Taxonomy must not mutate hidden Workshop target paths"
        );
    });

    // 4. Click Recombiner via segmented TabBar.
    click_selector(&mut vcx, "prompt-studio-tab-recombiner");
    assert_prompt_studio_tab(&vcx, PromptStudioTab::Recombiner);

    // 5. Update Workshop filter in settings and click AI Composer via segmented TabBar ->
    //    assert AI Composer synchronizes the updated Workshop filter.
    let synced_tag = "tab_bar_sync_excluded_tag".to_string();
    let mut next_settings = core.settings.get();
    next_settings
        .workshop
        .filter
        .exact_match
        .push(synced_tag.clone());
    core.settings.update(next_settings).unwrap();
    read_prompt_studio(&shell_ent, &vcx, |_, ps, cx| {
        assert!(
            !ps.ai_composer
                .read(cx)
                .workshop_filter()
                .exact_match
                .contains(&synced_tag),
            "AI Composer should not hold the newly saved Workshop filter before switching"
        );
    });

    click_selector(&mut vcx, "prompt-studio-tab-ai-composer");
    assert_prompt_studio_tab(&vcx, PromptStudioTab::AiComposer);
    read_prompt_studio(&shell_ent, &vcx, |_, ps, cx| {
        assert!(
            ps.ai_composer
                .read(cx)
                .workshop_filter()
                .exact_match
                .contains(&synced_tag),
            "Clicking AI Composer tab must sync active Workshop filter rules"
        );
    });

    // 6. Click Workshop via segmented TabBar, then repeat-click Workshop (safe no-op).
    click_selector(&mut vcx, "prompt-studio-tab-workshop");
    assert_prompt_studio_tab(&vcx, PromptStudioTab::Workshop);

    click_selector(&mut vcx, "prompt-studio-tab-workshop");
    assert_prompt_studio_tab(&vcx, PromptStudioTab::Workshop);

    // 7. Dropping a second image while back on Workshop routes into Workshop.
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.accept_dropped_paths(vec![second_img.clone()], window, cx);
        });
    });
    vcx.run_until_parked();
    read_prompt_studio(&shell_ent, &vcx, |s, ps, cx| {
        assert!(s.session.folder_path.is_none());
        let ws_targets = ps.workshop.read(cx).target_paths().to_vec();
        assert_eq!(ws_targets.len(), 2);
        assert!(ws_targets.contains(&normalize_path(&second_img.to_string_lossy())));
    });

    // 8. Click Close (Esc) button via simulated click -> Overlay closes cleanly,
    //    and reopening Prompt Studio + clicking Tag Taxonomy preserves prior Taxonomy lines.
    click_selector(&mut vcx, "close-prompt-studio");
    shell_ent.read_with(&vcx, |s, _| {
        assert_eq!(
            s.active_overlay,
            ActiveOverlay::None,
            "Clicking close-prompt-studio must close the Prompt Studio overlay"
        );
    });

    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(
                ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                    PromptStudioTab::Workshop,
                )),
                window,
                cx,
            );
        });
    });
    vcx.run_until_parked();
    assert_prompt_studio_tab(&vcx, PromptStudioTab::Workshop);

    click_selector(&mut vcx, "prompt-studio-tab-taxonomy");
    assert_prompt_studio_tab(&vcx, PromptStudioTab::TagTaxonomy);
    read_prompt_studio(&shell_ent, &vcx, |_, ps, cx| {
        assert_eq!(
            ps.taxonomy.read(cx).lines(),
            imported_lines.as_slice(),
            "Reopening Prompt Studio must preserve prior Tag Taxonomy lines without crashing"
        );
    });
}

#[gpui_kit::test]
fn gpui_test_workshop_send_to_taxonomy_button_click_handoff_without_lease_panic(
    cx: &mut TestAppContext,
) {
    let media_dir = tempfile::tempdir().unwrap();
    let first_img = media_dir.path().join("handoff_source_1.png");
    let second_img = media_dir.path().join("handoff_source_2.png");
    write_png_with_prompt(
        &first_img,
        "1girl, silver hair, cathedral, stained glass\nNegative prompt: blurry\nSteps: 20, Sampler: Euler a",
    );
    write_png_with_prompt(
        &second_img,
        "1girl, golden eyes, moonlight garden\nSteps: 20, Sampler: Euler a",
    );

    let PromptStudioShellHarness {
        _app_dir,
        _drop_tx,
        core: _,
        shell_ent,
        mut vcx,
    } = open_prompt_studio_shell_harness(cx);

    // 1. Open Prompt Studio on Workshop with no generated results yet.
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(
                ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                    PromptStudioTab::Workshop,
                )),
                window,
                cx,
            );
        });
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    assert!(
        vcx.debug_bounds("ws-send-taxonomy").is_none(),
        "ws-send-taxonomy button is only rendered once Workshop has generated results"
    );

    // Trigger empty-results Send to Taxonomy path -> informational toast, stay on Workshop, no panic.
    vcx.update(|window, cx| {
        let ws = prompt_studio_entity(&shell_ent, cx)
            .read(cx)
            .workshop
            .clone();
        ws.update(cx, |ws, cx| {
            ws.send_results_to_taxonomy(window, cx);
        });
    });
    vcx.run_until_parked();

    read_prompt_studio(&shell_ent, &vcx, |s, ps, cx| {
        let toast = s
            .toasts
            .items()
            .back()
            .expect("empty Send to Taxonomy must emit an informational toast");
        assert_eq!(toast.level, ToastLevel::Info);
        assert_eq!(toast.message, "Generate prompts first");
        assert_eq!(
            s.active_overlay,
            ActiveOverlay::PromptStudio(PromptStudioTab::Workshop),
            "empty Send to Taxonomy must stay on Workshop"
        );
        assert_eq!(ps.active_tab, PromptStudioTab::Workshop);
        assert!(
            ps.taxonomy.read(cx).lines().is_empty(),
            "empty Send to Taxonomy must not modify Tag Taxonomy lines"
        );
    });

    // 2. Drop prompted PNGs into Workshop and generate results via live ws-run-generate click.
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.accept_dropped_paths(vec![first_img.clone(), second_img.clone()], window, cx);
        });
    });
    vcx.run_until_parked();

    let generated_prompts = run_workshop_generate_and_wait(
        &shell_ent,
        &mut vcx,
        "Workshop must generate prompt results before clicking Send to Taxonomy",
    );

    // 3. Click the rendered Send to Taxonomy button through GPUI's live mouse hit-test path.
    click_selector(&mut vcx, "ws-send-taxonomy");

    // 4. Verify zero lease panic, synchronized overlay/tab transition, cache update, and import.
    read_prompt_studio(&shell_ent, &vcx, |s, ps, cx| {
        assert_eq!(
            s.active_overlay,
            ActiveOverlay::PromptStudio(PromptStudioTab::TagTaxonomy),
            "ComfyShellApp::active_overlay must transition to TagTaxonomy after Send to Taxonomy"
        );
        assert_eq!(
            ps.active_tab,
            PromptStudioTab::TagTaxonomy,
            "PromptStudioController::active_tab must transition to TagTaxonomy"
        );
        assert_eq!(
            ps.cached_workshop_prompts(),
            generated_prompts,
            "shared Workshop prompt cache must contain the transferred prompts"
        );
        assert_eq!(
            ps.taxonomy.read(cx).lines(),
            generated_prompts.as_slice(),
            "TaxonomyController must hold the transferred prompt lines"
        );
        assert!(
            s.toasts.items().back().is_some_and(
                |t| t.level == ToastLevel::Success && t.message.contains("from Workshop")
            ),
            "Send to Taxonomy must emit the Workshop import success toast"
        );
    });
}

#[gpui_kit::test]
fn gpui_test_image_tools_tab_bar_clicks_sync_active_overlay_and_preserve_single_origin(
    cx: &mut TestAppContext,
) {
    let media_dir = tempfile::tempdir().unwrap();
    let img_path = media_dir.path().join("crop_source.png");
    write_png_with_prompt(&img_path, "1girl, test crop source\nSteps: 20");
    let norm_folder =
        comfy_core::paths::normalize_folder_scope(&media_dir.path().to_string_lossy());
    let norm_img = comfy_core::paths::normalize_path(&img_path.to_string_lossy());

    let PromptStudioShellHarness {
        _app_dir,
        _drop_tx,
        core: _,
        shell_ent,
        mut vcx,
    } = open_prompt_studio_shell_harness(cx);

    // Seed library with one image and open Image Tools from Single view (`opened_from_single = true`).
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.session.folder_path = Some(norm_folder.clone());
            s.library.images = vec![ImageItemDto {
                path: norm_img.clone(),
                name: "crop_source.png".to_string(),
                size: 128,
                mtime: 1,
                width: 1,
                height: 1,
                batch_key: 0,
            }];
            s.library.current_index = 0;
            s.handle_action(ShellViewAction::OpenBatchCropFromSingle, window, cx);
        });
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    let assert_image_tools_tab = |vcx: &VisualTestContext, expected: ImageToolTab| {
        shell_ent.read_with(vcx, |s, cx| {
            assert_eq!(
                s.active_overlay,
                ActiveOverlay::ImageTools(expected),
                "ComfyShellApp::active_overlay must match ImageTools({expected:?})"
            );
            let it = s
                .image_tools
                .as_ref()
                .expect("image_tools initialized")
                .read(cx);
            assert_eq!(
                it.active_tab, expected,
                "ImageToolsPanel::active_tab must match {expected:?}"
            );
        });
    };

    assert_image_tools_tab(&vcx, ImageToolTab::BatchCrop);
    shell_ent.read_with(&vcx, |s, cx| {
        let bc = s.image_tools.as_ref().unwrap().read(cx).batch_crop.read(cx);
        assert!(
            bc.opened_from_single,
            "OpenBatchCropFromSingle must set opened_from_single"
        );
    });

    // Cycle Converter -> Shrink -> BatchCrop -> repeat BatchCrop via live simulated clicks.
    click_selector(&mut vcx, "image-tools-tab-converter");
    assert_image_tools_tab(&vcx, ImageToolTab::Converter);

    click_selector(&mut vcx, "image-tools-tab-shrink");
    assert_image_tools_tab(&vcx, ImageToolTab::Shrink);

    click_selector(&mut vcx, "image-tools-tab-batch-crop");
    assert_image_tools_tab(&vcx, ImageToolTab::BatchCrop);

    click_selector(&mut vcx, "image-tools-tab-batch-crop");
    assert_image_tools_tab(&vcx, ImageToolTab::BatchCrop);

    // Switching tabs inside an already-open Image Tools overlay must preserve `opened_from_single`
    // and restore BatchCrop canvas focus when returning to BatchCrop.
    vcx.update(|window, cx| {
        let bc = shell_ent
            .read(cx)
            .image_tools
            .as_ref()
            .unwrap()
            .read(cx)
            .batch_crop
            .read(cx);
        assert!(
            bc.opened_from_single,
            "In-overlay tab switching must preserve opened_from_single"
        );
        assert!(
            bc.canvas_focus_handle(cx).is_focused(window),
            "Returning to BatchCrop via tab bar must focus the crop canvas"
        );
    });

    // Closing and reopening via header (not Single) must reset `opened_from_single = false`.
    click_selector(&mut vcx, "close-image-tools");
    shell_ent.read_with(&vcx, |s, _| {
        assert_eq!(s.active_overlay, ActiveOverlay::None);
    });

    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(
                ShellViewAction::OpenOverlay(ActiveOverlay::ImageTools(ImageToolTab::BatchCrop)),
                window,
                cx,
            );
        });
    });
    vcx.run_until_parked();
    assert_image_tools_tab(&vcx, ImageToolTab::BatchCrop);
    shell_ent.read_with(&vcx, |s, cx| {
        let bc = s.image_tools.as_ref().unwrap().read(cx).batch_crop.read(cx);
        assert!(
            !bc.opened_from_single,
            "Fresh header launch into BatchCrop must reset opened_from_single"
        );
    });
}

struct SizedShellHarness {
    app_dir: tempfile::TempDir,
    _drop_tx: async_channel::Sender<Vec<PathBuf>>,
    tokio_rt: Arc<AppTokioRuntime>,
    shell_ent: Entity<ComfyShellApp>,
    vcx: VisualTestContext,
}

fn open_sized_shell_for_test(win_w: f32, win_h: f32, cx: &mut TestAppContext) -> SizedShellHarness {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().expect("temp app dir");
    let core = Arc::new(
        CoreServices::init_in_dir_with_secrets(
            app_dir.path().to_path_buf(),
            false,
            comfy_core::secrets::SecretStore::with_backend(Arc::new(
                comfy_core::secrets::MemoryKeyringBackend::new(),
            )),
        )
        .expect("init core"),
    );
    let tokio_rt = Arc::new(AppTokioRuntime::new().expect("tokio rt"));
    let (drop_tx, drop_rx) = async_channel::bounded::<Vec<PathBuf>>(8);
    let ime_flag = Arc::new(AtomicBool::new(false));
    let ai = Arc::new(SharedAiComposerService::new(core.app_data_dir.clone()));

    let core_c = Arc::clone(&core);
    let rt_c = Arc::clone(&tokio_rt);
    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(win_w), px(win_h)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let ent = cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core_c),
                            Arc::clone(&rt_c),
                            Arc::clone(&ai),
                            None,
                            None,
                            ime_flag.clone(),
                            false,
                            false,
                            drop_rx,
                            window,
                            cx,
                        )
                    });
                    let weak = ent.downgrade();
                    cx.intercept_keystrokes(move |event, window, cx| {
                        if let Some(e) = weak.upgrade() {
                            handle_comfy_keystroke(&e, event, window, cx);
                        }
                    })
                    .detach();
                    ent
                },
            )
        })
        .expect("open ComfyShellApp test window");

    let vcx = VisualTestContext::from_window(wh, cx);
    vcx.run_until_parked();
    SizedShellHarness {
        app_dir,
        _drop_tx: drop_tx,
        tokio_rt,
        shell_ent,
        vcx,
    }
}

fn synthetic_library_dtos(count: usize) -> Vec<ImageItemDto> {
    (0..count)
        .map(|i| ImageItemDto {
            path: format!("C:/synthetic/img_{i:03}.png"),
            name: format!("img_{i:03}.png"),
            size: 1024,
            mtime: 1_700_000_000 + i as u64,
            width: 896,
            height: 1152,
            batch_key: 0,
        })
        .collect()
}

#[gpui_kit::test]
fn gpui_test_thumbnail_scrollbar_and_prev_next_navigation_auto_follow(cx: &mut TestAppContext) {
    let SizedShellHarness {
        app_dir: _app_dir,
        _drop_tx,
        tokio_rt: _tokio_rt,
        shell_ent,
        mut vcx,
    } = open_sized_shell_for_test(1280.0, 800.0, cx);

    let seed_items = |vcx: &mut VisualTestContext, count: usize| {
        vcx.update(|_window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.folder_epoch = s.folder_epoch.wrapping_add(1);
                s.session.folder_path = Some("C:/synthetic".to_string());
                s.library.images = synthetic_library_dtos(count);
                s.library.current_index = 0;
                s.needs_view_sync = true;
                s.on_current_image_changed(cx);
                cx.notify();
            });
        });
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
    };

    // 1. Seed 36 overflowing images in Single mode -> verify sidebar scrollbar overlay & drag scrubbing.
    seed_items(&mut vcx, 36);
    let sb_bounds = vcx
        .debug_bounds("sidebar-masonry-scrollbar")
        .expect("sidebar vertical scrollbar overlay must be mounted");
    assert!(sb_bounds.size.width > px(0.0) && sb_bounds.size.height > px(0.0));

    let max_off_y = shell_ent.read_with(&vcx, |s, _| {
        s.masonry_state.borrow().scroll_handle.max_offset().y
    });
    assert!(
        max_off_y > px(100.0),
        "36 tiles in 520px window must overflow sidebar vertically (max_offset.y={max_off_y:?})"
    );

    let thumb_start = point(sb_bounds.right() - px(6.0), sb_bounds.top() + px(16.0));
    let thumb_end = point(thumb_start.x, thumb_start.y + px(120.0));
    vcx.simulate_mouse_down(
        thumb_start,
        gpui_kit::MouseButton::Left,
        gpui_kit::Modifiers::none(),
    );
    vcx.run_until_parked();
    vcx.simulate_mouse_move(
        thumb_end,
        Some(gpui_kit::MouseButton::Left),
        gpui_kit::Modifiers::none(),
    );
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();
    vcx.simulate_mouse_up(
        thumb_end,
        gpui_kit::MouseButton::Left,
        gpui_kit::Modifiers::none(),
    );
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    let after_drag_y = shell_ent.read_with(&vcx, |s, _| {
        s.masonry_state.borrow().scroll_handle.offset().y
    });
    assert!(
        after_drag_y < px(-10.0),
        "dragging always-visible sidebar scrollbar thumb must scroll MasonryGrid (offset.y={after_drag_y:?})"
    );

    // Reset scroll back to top for navigation auto-follow assertions.
    shell_ent.read_with(&vcx, |s, _| {
        s.masonry_state
            .borrow()
            .scroll_handle
            .set_offset(point(px(0.0), px(0.0)));
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    // 2. NextImage within row 0 (already visible) keeps scroll steady at 0.
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(ShellViewAction::NextImage, window, cx);
        });
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();
    let off_after_first_next = shell_ent.read_with(&vcx, |s, _| {
        s.masonry_state.borrow().scroll_handle.offset().y
    });
    assert_eq!(
        off_after_first_next,
        px(0.0),
        "stepping to an already-visible tile must not jump scroll position"
    );

    // 3. Stepping NextImage down to index 30 reveals tile 30 inside viewport.
    for _ in 1..30 {
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.handle_action(ShellViewAction::NextImage, window, cx);
            });
        });
    }
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    shell_ent.read_with(&vcx, |s, _| {
        let ms = s.masonry_state.borrow();
        let scroll_top = (-ms.scroll_handle.offset().y.to_f64()) as f32;
        let vh = ms.last_viewport_height;
        assert!(
            scroll_top > 0.0,
            "NextImage past viewport bottom must scroll thumbnail view downward"
        );
        assert!(
            ms.layout.y[30] >= scroll_top - 0.5
                && ms.layout.y[30] + ms.layout.h[30] <= scroll_top + vh + 0.5,
            "tile 30 ([{}, {}]) must be fully visible inside [{}, {}]",
            ms.layout.y[30],
            ms.layout.y[30] + ms.layout.h[30],
            scroll_top,
            scroll_top + vh
        );
    });

    // 4. Stepping PrevImage back to index 0 scrolls thumbnail view back up to top.
    for _ in 0..30 {
        vcx.update(|window, cx| {
            shell_ent.update(cx, |s, cx| {
                s.handle_action(ShellViewAction::PrevImage, window, cx);
            });
        });
    }
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();
    let off_after_prev_home = shell_ent.read_with(&vcx, |s, _| {
        s.masonry_state.borrow().scroll_handle.offset().y
    });
    assert_eq!(
        off_after_prev_home,
        px(0.0),
        "PrevImage back to index 0 must scroll thumbnail view back to top"
    );

    // 5. Manual scroll away from index 0 must NOT snap back when async dims arrive.
    shell_ent.read_with(&vcx, |s, _| {
        s.masonry_state
            .borrow()
            .scroll_handle
            .set_offset(point(px(0.0), px(-240.0)));
        s.masonry_state.borrow_mut().set_item_dims(0, 768, 1344);
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();
    let manual_scroll_after_dims = shell_ent.read_with(&vcx, |s, _| {
        (-s.masonry_state.borrow().scroll_handle.offset().y.to_f64()) as f32
    });
    assert!(
        manual_scroll_after_dims > 180.0,
        "async set_item_dims must preserve manual scroll anchor instead of snapping to index 0 (got {manual_scroll_after_dims})"
    );

    // 6. Switch to Triage -> verify triage scrollbar overlay, then OpenSingleAt(32) reveals tile 32 in Single.
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(ShellViewAction::SetViewMode(ViewMode::Triage), window, cx);
        });
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();
    let triage_sb = vcx
        .debug_bounds("triage-masonry-scrollbar")
        .expect("Triage vertical scrollbar overlay must be mounted");
    assert!(triage_sb.size.width > px(0.0) && triage_sb.size.height > px(0.0));

    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(ShellViewAction::OpenSingleAt(32), window, cx);
        });
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();
    shell_ent.read_with(&vcx, |s, _| {
        let ms = s.masonry_state.borrow();
        let scroll_top = (-ms.scroll_handle.offset().y.to_f64()) as f32;
        let vh = ms.last_viewport_height;
        assert!(
            scroll_top > 0.0,
            "OpenSingleAt(32) from Triage must reveal tile 32 in Single sidebar"
        );
        assert!(
            ms.layout.y[32] >= scroll_top - 0.5
                && ms.layout.y[32] + ms.layout.h[32] <= scroll_top + vh + 0.5
        );
    });

    // 7. Small non-overflowing folder (2 items) has max_offset.y == 0 and dragging edge leaves offset at 0.
    seed_items(&mut vcx, 2);
    let small_max_y = shell_ent.read_with(&vcx, |s, _| {
        s.masonry_state.borrow().scroll_handle.max_offset().y
    });
    assert_eq!(small_max_y, px(0.0));
    vcx.simulate_mouse_down(
        thumb_start,
        gpui_kit::MouseButton::Left,
        gpui_kit::Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        thumb_end,
        Some(gpui_kit::MouseButton::Left),
        gpui_kit::Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        thumb_end,
        gpui_kit::MouseButton::Left,
        gpui_kit::Modifiers::none(),
    );
    vcx.run_until_parked();
    let small_off_y = shell_ent.read_with(&vcx, |s, _| {
        s.masonry_state.borrow().scroll_handle.offset().y
    });
    assert_eq!(small_off_y, px(0.0));
}

#[gpui_kit::test]
fn gpui_test_ai_composer_custom_resolutions_rotated_prompt_escape_and_random_comfy_send(
    cx: &mut TestAppContext,
) {
    let SizedShellHarness {
        app_dir,
        _drop_tx,
        tokio_rt,
        shell_ent,
        mut vcx,
    } = open_sized_shell_for_test(1440.0, 1900.0, cx);

    // Spawn a non-inheritable loopback mock ComfyUI HTTP server capturing queued (width, height).
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock comfy");
    let addr = std_listener.local_addr().unwrap();
    std_listener.set_nonblocking(true).unwrap();

    let received_dims = Arc::new(std::sync::Mutex::new(Vec::<(u32, u32)>::new()));
    let received_c = Arc::clone(&received_dims);
    let _mock_server_task = tokio_rt
        .spawn_on_tokio(async move {
            let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
            let app = axum::Router::new()
                .route(
                    "/system_stats",
                    axum::routing::get(|| async {
                        axum::Json(serde_json::json!({"system": {"os": "windows"}}))
                    }),
                )
                .route(
                    "/queue",
                    axum::routing::get(|| async {
                        axum::Json(serde_json::json!({"queue_running": [], "queue_pending": []}))
                    }),
                )
                .route(
                    "/prompt",
                    axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                        let received = Arc::clone(&received_c);
                        async move {
                            let w =
                                body["prompt"]["5"]["inputs"]["width"].as_u64().unwrap_or(0) as u32;
                            let h = body["prompt"]["5"]["inputs"]["height"]
                                .as_u64()
                                .unwrap_or(0) as u32;
                            let mut guard = received.lock().unwrap();
                            guard.push((w, h));
                            let id = format!("pid-{}", guard.len());
                            axum::Json(serde_json::json!({"prompt_id": id, "node_errors": {}}))
                        }
                    }),
                );
            let _ = axum::serve(listener, app).await;
        })
        .expect("spawn mock ComfyUI server");

    let tpl_path = app_dir.path().join("mock_tpl.json");
    std::fs::write(
        &tpl_path,
        serde_json::json!({
            "4": {"class_type": "CLIPTextEncode", "inputs": {"text": ""}},
            "5": {"class_type": "EmptyLatentImage", "inputs": {"width": 896, "height": 1152}},
            "6": {"class_type": "KSampler", "inputs": {"positive": ["4", 0], "seed": 1}},
            "7": {"class_type": "SaveImage", "inputs": {"filename_prefix": "init"}}
        })
        .to_string(),
    )
    .unwrap();

    // Point ComfyUI status probes at the local mock server before opening AI Composer so
    // `refresh_comfy_status` resolves in <5ms instead of timing out against 127.0.0.1:8188
    // and reflowing the left panel mid-click (~2s into the test).
    let mock_url = format!("http://{addr}");
    let tpl_str = tpl_path.to_string_lossy().into_owned();
    shell_ent
        .read_with(&vcx, |s, _| {
            let mut next = s.core.settings.get();
            next.ai_composer.comfy_url = mock_url.clone();
            next.ai_composer.comfy_template = tpl_str.clone();
            s.core.settings.update(next)
        })
        .expect("seed mock ComfyUI URL in settings");

    // Open Prompt Studio -> AI Composer overlay.
    vcx.update(|window, cx| {
        shell_ent.update(cx, |s, cx| {
            s.handle_action(
                ShellViewAction::OpenOverlay(ActiveOverlay::PromptStudio(
                    PromptStudioTab::AiComposer,
                )),
                window,
                cx,
            );
        });
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    let ai_ent = shell_ent.read_with(&vcx, |s, cx| {
        s.prompt_studio
            .as_ref()
            .expect("prompt_studio initialized")
            .read(cx)
            .ai_composer
            .clone()
    });

    // Wait for initial off-thread Tokio probes (`refresh_env_status` + `refresh_comfy_status`)
    // to settle so status cards cannot reflow the panel mid-click during steps 1-7 below.
    let mut prev_add_bounds = None;
    let mut stable_ticks = 0u32;
    for _ in 0..500 {
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let env_ready = ai_ent.read_with(&vcx, |ac, _| ac.env_status().is_some());
        let cur_bounds = vcx.debug_bounds("ai-composer-size-add-btn");
        if env_ready && cur_bounds.is_some() && cur_bounds == prev_add_bounds {
            stable_ticks += 1;
            if stable_ticks >= 3 {
                break;
            }
        } else {
            stable_ticks = 0;
        }
        prev_add_bounds = cur_bounds;
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // 1. Validation error on out-of-range dimensions + Esc cancels inline tray without closing Prompt Studio.
    click_selector(&mut vcx, "ai-composer-size-add-btn");
    assert!(ai_ent.read_with(&vcx, |ac, _| ac.is_adding_size_preset()));

    vcx.update(|window, cx| {
        ai_ent.update(cx, |ac, cx| {
            ac.set_size_preset_inputs("10", "99999", window, cx);
        });
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    click_selector(&mut vcx, "ai-composer-size-submit-btn");
    assert!(
        vcx.debug_bounds("ai-composer-size-error").is_some(),
        "out-of-range size must display inline Cause + Remedy error"
    );

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(
        !ai_ent.read_with(&vcx, |ac, _| ac.is_adding_size_preset()),
        "Esc must cancel transient size-add tray"
    );
    shell_ent.read_with(&vcx, |s, _| {
        assert_eq!(
            s.active_overlay,
            ActiveOverlay::PromptStudio(PromptStudioTab::AiComposer),
            "Esc cancelling size-add tray must keep Prompt Studio overlay open"
        );
    });

    // 2. Non-square new pair (832x1216) prompts for rotated 1216x832; Esc cancels prompt without closing overlay.
    click_selector(&mut vcx, "ai-composer-size-add-btn");
    vcx.update(|window, cx| {
        ai_ent.update(cx, |ac, cx| {
            ac.set_size_preset_inputs("832", "1216", window, cx);
        });
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    click_selector(&mut vcx, "ai-composer-size-submit-btn");
    assert!(ai_ent.read_with(&vcx, |ac, _| ac.is_confirming_rotated_size()));
    assert!(vcx.debug_bounds("ai-composer-size-rotate-prompt").is_some());

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(!ai_ent.read_with(&vcx, |ac, _| ac.is_adding_size_preset()));
    assert!(ai_ent.read_with(&vcx, |ac, _| ac.custom_comfy_sizes().is_empty()));
    shell_ent.read_with(&vcx, |s, _| {
        assert_eq!(
            s.active_overlay,
            ActiveOverlay::PromptStudio(PromptStudioTab::AiComposer)
        );
    });

    // 3. Combined "832x1216" paste -> rotated prompt -> Add Both.
    click_selector(&mut vcx, "ai-composer-size-add-btn");
    vcx.update(|window, cx| {
        ai_ent.update(cx, |ac, cx| {
            ac.set_size_preset_inputs("832x1216", "", window, cx);
        });
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    click_selector(&mut vcx, "ai-composer-size-submit-btn");
    assert!(vcx.debug_bounds("ai-composer-size-rotate-prompt").is_some());
    click_selector(&mut vcx, "ai-composer-size-add-both-btn");

    ai_ent.read_with(&vcx, |ac, _| {
        assert_eq!(ac.custom_comfy_sizes(), &["832x1216", "1216x832"]);
        assert_eq!(ac.comfy_size(), "832x1216");
    });

    // 4. Another non-square pair (768x1344) -> Add Only.
    click_selector(&mut vcx, "ai-composer-size-add-btn");
    vcx.update(|window, cx| {
        ai_ent.update(cx, |ac, cx| {
            ac.set_size_preset_inputs("768", "1344", window, cx);
        });
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    click_selector(&mut vcx, "ai-composer-size-submit-btn");
    click_selector(&mut vcx, "ai-composer-size-add-only-btn");
    ai_ent.read_with(&vcx, |ac, _| {
        assert_eq!(
            ac.custom_comfy_sizes(),
            &["832x1216", "1216x832", "768x1344"]
        );
        assert_eq!(ac.comfy_size(), "768x1344");
    });

    // 5. Adding 1344x768 (rotated counterpart 768x1344 already exists) skips rotation prompt.
    click_selector(&mut vcx, "ai-composer-size-add-btn");
    vcx.update(|window, cx| {
        ai_ent.update(cx, |ac, cx| {
            ac.set_size_preset_inputs("1344", "768", window, cx);
        });
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    click_selector(&mut vcx, "ai-composer-size-submit-btn");
    assert!(
        vcx.debug_bounds("ai-composer-size-rotate-prompt").is_none(),
        "must skip rotation prompt when rotated counterpart already exists"
    );
    ai_ent.read_with(&vcx, |ac, _| {
        assert_eq!(
            ac.custom_comfy_sizes(),
            &["832x1216", "1216x832", "768x1344", "1344x768"]
        );
        assert_eq!(ac.comfy_size(), "1344x768");
    });

    // 6. Square resolution (1536x1536) skips rotation prompt and can be removed cleanly.
    click_selector(&mut vcx, "ai-composer-size-add-btn");
    vcx.update(|window, cx| {
        ai_ent.update(cx, |ac, cx| {
            ac.set_size_preset_inputs("1536", "1536", window, cx);
        });
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    click_selector(&mut vcx, "ai-composer-size-submit-btn");
    assert!(
        vcx.debug_bounds("ai-composer-size-rotate-prompt").is_none(),
        "square resolution must skip rotation prompt"
    );
    ai_ent.read_with(&vcx, |ac, _| {
        assert_eq!(ac.comfy_size(), "1536x1536");
    });

    click_selector(&mut vcx, "ai-composer-size-remove-btn");
    ai_ent.read_with(&vcx, |ac, _| {
        assert_eq!(ac.comfy_size(), "template");
        assert_eq!(
            ac.custom_comfy_sizes(),
            &["832x1216", "1216x832", "768x1344", "1344x768"]
        );
    });

    // Verify atomic persistence in settings.json across fresh reload.
    let reloaded_secrets = comfy_core::secrets::SecretStore::with_backend(Arc::new(
        comfy_core::secrets::MemoryKeyringBackend::new(),
    ));
    let reloaded =
        comfy_core::settings::SettingsStore::load_or_init(app_dir.path(), &[], &reloaded_secrets)
            .unwrap();
    assert_eq!(
        reloaded.get().ai_composer.custom_comfy_sizes,
        vec![
            "832x1216".to_string(),
            "1216x832".to_string(),
            "768x1344".to_string(),
            "1344x768".to_string()
        ]
    );

    // 7. Quick Random preset button picks concrete sizes without consecutive repeats.
    click_selector(&mut vcx, "ai-composer-size-random-btn");
    let first_pick = ai_ent.read_with(&vcx, |ac, _| ac.comfy_size().to_string());
    assert!(
        comfyview_gpui::prompt_studio::ai_composer::parse_comfy_size(&first_pick)
            .0
            .is_some(),
        "Random button must select a concrete WxH preset, got {first_pick}"
    );
    click_selector(&mut vcx, "ai-composer-size-random-btn");
    let second_pick = ai_ent.read_with(&vcx, |ac, _| ac.comfy_size().to_string());
    assert_ne!(
        first_pick, second_pick,
        "consecutive Random clicks with >1 presets must avoid immediate repeat"
    );

    // 8. Select "random" (per-prompt) mode and click Send to ComfyUI -> verify mock /prompt receives
    //    varied (width, height) pairs sampled from built-in + custom preset pool.
    vcx.update(|window, cx| {
        ai_ent.update(cx, |ac, cx| {
            ac.set_comfy_target(mock_url, tpl_str, window, cx);
            ac.set_comfy_size_value("random", window, cx);
            ac.set_generated_lines(
                (0..12)
                    .map(|i| format!("1girl, solo, test_prompt_{i}"))
                    .collect(),
                cx,
            );
        });
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    click_selector(&mut vcx, "ai-composer-send-all-btn");

    let send_deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < send_deadline {
        vcx.run_until_parked();
        let done = !ai_ent.read_with(&vcx, |ac, _| ac.is_sending())
            && received_dims.lock().unwrap().len() == 12;
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    let expected_pool = [
        (896u32, 1152u32),
        (1152, 896),
        (1024, 1024),
        (832, 1216),
        (1216, 832),
        (768, 1344),
        (1344, 768),
    ];
    let dims = received_dims.lock().unwrap().clone();
    assert_eq!(
        dims.len(),
        12,
        "mock ComfyUI server must receive all 12 prompts"
    );
    assert!(
        dims.iter().all(|d| expected_pool.contains(d)),
        "all queued dimensions must belong to built-in + custom preset pool, got {dims:?}"
    );
    let distinct: std::collections::HashSet<(u32, u32)> = dims.into_iter().collect();
    assert!(
        distinct.len() >= 2,
        "Random (per prompt) across 12 prompts must sample multiple distinct presets, got {distinct:?}"
    );
}

#[gpui_kit::test]
fn comfy_shell_session_restart_restores_last_opened_image_and_folder_positions(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let lib_dir = tempfile::tempdir().unwrap();
    let folder_a = lib_dir.path().join("folder_a");
    let folder_b = lib_dir.path().join("folder_b");
    std::fs::create_dir_all(&folder_a).unwrap();
    std::fs::create_dir_all(&folder_b).unwrap();

    for (name, rgb) in [
        ("01_first.png", [10, 20, 30, 255]),
        ("02_second.png", [40, 50, 60, 255]),
        ("03_target.png", [70, 80, 90, 255]),
        ("04_fourth.png", [100, 110, 120, 255]),
    ] {
        image::RgbaImage::from_pixel(8, 8, image::Rgba(rgb))
            .save(folder_a.join(name))
            .unwrap();
    }
    for (name, rgb) in [
        ("b1.png", [130, 140, 150, 255]),
        ("b2.png", [160, 170, 180, 255]),
    ] {
        image::RgbaImage::from_pixel(8, 8, image::Rgba(rgb))
            .save(folder_b.join(name))
            .unwrap();
    }

    let norm_a = normalize_folder_scope(&folder_a.to_string_lossy());
    let norm_b = normalize_folder_scope(&folder_b.to_string_lossy());

    let open_session = |open_path: Option<PathBuf>, cx: &mut TestAppContext| {
        let core = Arc::new(
            startup::CoreServices::init_in_dir_with_secrets(
                app_dir.path().to_path_buf(),
                false,
                comfy_core::secrets::SecretStore::with_backend(Arc::new(
                    comfy_core::secrets::MemoryKeyringBackend::new(),
                )),
            )
            .unwrap(),
        );
        let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());
        let core_w = Arc::clone(&core);
        let rt_w = Arc::clone(&tokio_rt);
        let (wh, shell_ent) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.), px(0.)),
                            size(px(1200.), px(780.)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let (_tx, rx) = async_channel::bounded(4);
                        let ai =
                            Arc::new(SharedAiComposerService::new(core_w.app_data_dir.clone()));
                        cx.new(|cx| {
                            ComfyShellApp::new(
                                Arc::clone(&core_w),
                                Arc::clone(&rt_w),
                                ai,
                                open_path.clone(),
                                None,
                                Arc::new(AtomicBool::new(false)),
                                false,
                                false,
                                rx,
                                window,
                                cx,
                            )
                        })
                    },
                )
            })
            .unwrap();
        let vcx = VisualTestContext::from_window(wh, cx);
        (core, tokio_rt, shell_ent, vcx)
    };

    let wait_scans =
        |vcx: &mut VisualTestContext, shell_ent: &Entity<ComfyShellApp>, target: u64| {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                vcx.run_until_parked();
                if shell_ent.read_with(vcx, |app, _| app.completed_folder_scans >= target) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            panic!(
                "timed out waiting for completed_folder_scans >= {target} (got {})",
                shell_ent.read_with(vcx, |app, _| app.completed_folder_scans)
            );
        };

    // Session 1: open folder_a, navigate, switch folder_a -> folder_b -> folder_a, then close.
    {
        let (_core, _tokio_rt, shell_ent, mut vcx) = open_session(Some(folder_a.clone()), cx);
        wait_scans(&mut vcx, &shell_ent, 1);

        let epoch_after_a1 = shell_ent.read_with(&vcx, |app, _| {
            assert_eq!(app.library.current_index, 0);
            assert_eq!(app.library.images[0].name, "01_first.png");
            app.folder_epoch
        });

        // Navigate to index 2 ("03_target.png").
        for _ in 0..2 {
            vcx.update(|window, cx| {
                shell_ent.update(cx, |app, cx| {
                    app.handle_action(ShellViewAction::NextImage, window, cx);
                });
            });
        }
        shell_ent.read_with(&vcx, |app, _| {
            assert_eq!(app.library.current_index, 2);
            assert_eq!(app.library.images[2].name, "03_target.png");
        });

        // Switch to unvisited folder_b: must start at 0 ("b1.png") and bump folder_epoch.
        vcx.update(|window, cx| {
            shell_ent.update(cx, |app, cx| {
                app.handle_action(
                    ShellViewAction::OpenFolder {
                        path: norm_b.clone(),
                        recursive: false,
                    },
                    window,
                    cx,
                );
            });
        });
        wait_scans(&mut vcx, &shell_ent, 2);
        shell_ent.read_with(&vcx, |app, _| {
            assert!(
                app.folder_epoch > epoch_after_a1,
                "switching folders must increment folder_epoch"
            );
            assert_eq!(
                app.library.current_index, 0,
                "unvisited folder_b must open at index 0, not inherit folder_a index"
            );
            assert_eq!(app.library.images[0].name, "b1.png");
        });

        // Select b2.png (index 1) in folder_b, then return to folder_a.
        vcx.update(|window, cx| {
            shell_ent.update(cx, |app, cx| {
                app.handle_action(ShellViewAction::SelectImage(1), window, cx);
            });
        });
        vcx.update(|window, cx| {
            shell_ent.update(cx, |app, cx| {
                app.handle_action(
                    ShellViewAction::OpenFolder {
                        path: norm_a.clone(),
                        recursive: false,
                    },
                    window,
                    cx,
                );
            });
        });
        wait_scans(&mut vcx, &shell_ent, 3);
        shell_ent.read_with(&vcx, |app, _| {
            assert_eq!(
                app.library.current_index, 2,
                "re-opening folder_a must restore saved image index 2"
            );
            assert_eq!(app.library.images[2].name, "03_target.png");
        });

        // Advance to index 3 ("04_fourth.png") and immediately close window before debounce finishes.
        vcx.update(|window, cx| {
            shell_ent.update(cx, |app, cx| {
                app.handle_action(ShellViewAction::NextImage, window, cx);
            });
        });
        vcx.update(|window, _| {
            window.remove_window();
        });
        drop(shell_ent);
        drop(vcx);
    }
    cx.run_until_parked();

    // Verify settings.json persisted folder_a at index 3 ("04_fourth.png").
    {
        let secrets = comfy_core::secrets::SecretStore::with_backend(Arc::new(
            comfy_core::secrets::MemoryKeyringBackend::new(),
        ));
        let reloaded =
            comfy_core::settings::SettingsStore::load_or_init(app_dir.path(), &[], &secrets)
                .unwrap();
        let snap = reloaded.get();
        assert_eq!(snap.session.folder_path.as_deref(), Some(norm_a.as_str()));
        assert_eq!(
            snap.session.current_index, 3,
            "closing session must persist current_index=3 to settings.json"
        );
        let pos_a = snap
            .session
            .folder_positions
            .get(&norm_a.to_lowercase())
            .expect("folder_a position must be persisted");
        assert!(
            pos_a.path.ends_with("04_fourth.png"),
            "folder_a persisted path must end with 04_fourth.png, got {}",
            pos_a.path
        );
        assert_eq!(pos_a.index, 3);
    }

    // Session 2: insert a new file before target, restart with open_path=None -> restores "04_fourth.png" at index 4.
    image::RgbaImage::from_pixel(8, 8, image::Rgba([5, 5, 5, 255]))
        .save(folder_a.join("00_inserted.png"))
        .unwrap();
    {
        let (_core, _tokio_rt, shell_ent, mut vcx) = open_session(None, cx);
        wait_scans(&mut vcx, &shell_ent, 1);
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();

        shell_ent.read_with(&vcx, |app, cx| {
            assert_eq!(
                app.library.current_index, 4,
                "session restart must restore 04_fourth.png by path at shifted index 4"
            );
            assert_eq!(app.library.images[4].name, "04_fourth.png");
            let zoom_src = app.zoom_state.read(cx).image_id().to_string();
            assert!(
                zoom_src.ends_with("04_fourth.png"),
                "Single view ZoomPanState must load restored image 04_fourth.png, got {zoom_src}"
            );
        });

        vcx.update(|window, _| {
            window.remove_window();
        });
        drop(shell_ent);
        drop(vcx);
    }
    cx.run_until_parked();

    // Session 3: externally delete 04_fourth.png -> restart falls back to clamped index 3 ("03_target.png"), not 0.
    std::fs::remove_file(folder_a.join("04_fourth.png")).unwrap();
    {
        let (_core, _tokio_rt, shell_ent, mut vcx) = open_session(None, cx);
        wait_scans(&mut vcx, &shell_ent, 1);
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();

        shell_ent.read_with(&vcx, |app, _| {
            assert_eq!(app.library.images.len(), 4);
            assert_eq!(
                app.library.current_index, 3,
                "when last opened file was deleted externally, restart must clamp to saved index (3) instead of 0"
            );
            assert_eq!(app.library.images[3].name, "03_target.png");
        });

        vcx.update(|window, _| {
            window.remove_window();
        });
        drop(shell_ent);
        drop(vcx);
    }
    cx.run_until_parked();
}

#[gpui_kit::test]
fn gpui_test_recent_folders_dropdown_compacts_labels_clips_inside_popup_and_opens_folder(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let lib_dir = tempfile::tempdir().unwrap();
    let other_dir = lib_dir.path().join("other_set");
    let long_parent = lib_dir
        .path()
        .join("ComfyUI_windows_portable_nvidia")
        .join("output")
        .join("auto_screening_very_long_parent_segment_alpha_beta_gamma_delta");
    let long_leaf =
        long_parent.join("2026_12_07_extremely_long_leaf_directory_name_epsilon_zeta_eta_theta");
    std::fs::create_dir_all(&other_dir).unwrap();
    std::fs::create_dir_all(&long_leaf).unwrap();

    image::RgbaImage::from_pixel(8, 8, image::Rgba([20, 40, 60, 255]))
        .save(other_dir.join("other.png"))
        .unwrap();
    image::RgbaImage::from_pixel(8, 8, image::Rgba([80, 100, 120, 255]))
        .save(long_leaf.join("target.png"))
        .unwrap();

    let norm_long_leaf = normalize_folder_scope(&long_leaf.to_string_lossy());

    let core = Arc::new(
        startup::CoreServices::init_in_dir_with_secrets(
            app_dir.path().to_path_buf(),
            false,
            comfy_core::secrets::SecretStore::with_backend(Arc::new(
                comfy_core::secrets::MemoryKeyringBackend::new(),
            )),
        )
        .unwrap(),
    );
    let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());
    let core_w = Arc::clone(&core);
    let rt_w = Arc::clone(&tokio_rt);

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1280.), px(800.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let (_tx, rx) = async_channel::bounded(4);
                    let ai = Arc::new(SharedAiComposerService::new(core_w.app_data_dir.clone()));
                    let open = other_dir.clone();
                    cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core_w),
                            Arc::clone(&rt_w),
                            ai,
                            Some(open),
                            None,
                            Arc::new(AtomicBool::new(false)),
                            false,
                            false,
                            rx,
                            window,
                            cx,
                        )
                    })
                },
            )
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(wh, cx);

    let wait_scans = |vcx: &mut VisualTestContext, target: u64| {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            vcx.run_until_parked();
            if shell_ent.read_with(vcx, |app, _| app.completed_folder_scans >= target) {
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!(
            "timed out waiting for completed_folder_scans >= {target} (got {})",
            shell_ent.read_with(vcx, |app, _| app.completed_folder_scans)
        );
    };

    wait_scans(&mut vcx, 1);

    // Seed the deeply nested, very long folder path as the first recent folder entry.
    vcx.update(|_window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.session.push_recent_folder(norm_long_leaf.clone());
            cx.notify();
        });
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    // Open the Recent Folders dropdown via its chevron trigger.
    let trigger_bounds = vcx
        .debug_bounds("header-recent-folders-btn")
        .expect("Recent Folders dropdown trigger must render");
    vcx.simulate_click(trigger_bounds.center(), gpui_kit::Modifiers::default());
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    let item0_bounds = vcx
        .debug_bounds("header-recent-folder-item-0")
        .expect("Recent Folders item 0 must render");

    assert!(
        item0_bounds.size.width > px(0.0),
        "recent folder item must have positive rendered width"
    );
    assert!(
        item0_bounds.size.width <= px(views::header::RECENT_FOLDER_LABEL_MAX_W + 1.0),
        "long recent folder label width ({:?}) must stay within RECENT_FOLDER_LABEL_MAX_W ({}px) so it never overflows the popup border",
        item0_bounds.size.width,
        views::header::RECENT_FOLDER_LABEL_MAX_W
    );

    // Clicking the custom truncated+tooltip item must still open that folder.
    vcx.simulate_click(item0_bounds.center(), gpui_kit::Modifiers::default());
    wait_scans(&mut vcx, 2);

    shell_ent.read_with(&vcx, |app, _| {
        assert_eq!(
            app.session.folder_path.as_deref(),
            Some(norm_long_leaf.as_str()),
            "clicking recent folder menu item must open the target folder"
        );
    });
}

#[gpui_kit::test]
fn gpui_test_move_preserves_current_image_with_busy_guard_undo_redo_and_search_undo(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let lib_dir = tempfile::tempdir().unwrap();
    let folder = lib_dir.path().join("set_move");
    std::fs::create_dir_all(&folder).unwrap();

    for (ix, name) in [
        "01_alpha.png",
        "02_beta.png",
        "03_gamma.png",
        "04_delta.png",
        "05_epsilon.png",
    ]
    .iter()
    .enumerate()
    {
        image::RgbaImage::from_pixel(
            32 + (ix as u32) * 8,
            48,
            image::Rgba([20 + (ix as u8) * 30, 80, 140, 255]),
        )
        .save(folder.join(name))
        .unwrap();
    }

    let core = Arc::new(
        startup::CoreServices::init_in_dir_with_secrets(
            app_dir.path().to_path_buf(),
            false,
            comfy_core::secrets::SecretStore::with_backend(Arc::new(
                comfy_core::secrets::MemoryKeyringBackend::new(),
            )),
        )
        .unwrap(),
    );
    let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());
    let core_w = Arc::clone(&core);
    let rt_w = Arc::clone(&tokio_rt);

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1280.), px(800.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let (_tx, rx) = async_channel::bounded(4);
                    let ai = Arc::new(SharedAiComposerService::new(core_w.app_data_dir.clone()));
                    let open = folder.clone();
                    cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core_w),
                            Arc::clone(&rt_w),
                            ai,
                            Some(open),
                            None,
                            Arc::new(AtomicBool::new(false)),
                            false,
                            false,
                            rx,
                            window,
                            cx,
                        )
                    })
                },
            )
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(wh, cx);

    let wait_until =
        |vcx: &mut VisualTestContext, label: &str, pred: &dyn Fn(&ComfyShellApp) -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(6);
            while std::time::Instant::now() < deadline {
                vcx.run_until_parked();
                if shell_ent.read_with(vcx, |app, _| pred(app)) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            panic!("timed out waiting for {label}");
        };

    wait_until(&mut vcx, "initial folder scan", &|app| {
        app.completed_folder_scans >= 1 && app.library.images.len() == 5
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    // 1. Check images #0 and #1 while viewing #3 (04_delta.png), then Trash checked targets.
    // Firing Trash twice back-to-back must be ignored by `file_op_in_flight` (no error toast),
    // and current_index must remain on 04_delta.png (now shifted to index 1).
    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.handle_action(ShellViewAction::SelectImage(0), window, cx);
            app.handle_action(ShellViewAction::SelectCheckRange(1), window, cx);
            assert_eq!(app.library.checked_indices.len(), 2);
            app.handle_action(ShellViewAction::SelectImage(3), window, cx);
            assert_eq!(app.library.images[3].name, "04_delta.png");

            app.handle_action(ShellViewAction::TrashActiveTargets(None), window, cx);
            assert!(
                app.file_op_in_flight,
                "file_op_in_flight must guard concurrent Keep/Trash"
            );
            // Second immediate Trash call while in flight must be ignored cleanly.
            app.handle_action(ShellViewAction::TrashActiveTargets(None), window, cx);
        });
    });

    wait_until(&mut vcx, "trash completion", &|app| {
        !app.file_op_in_flight && app.library.images.len() == 3
    });
    shell_ent.read_with(&vcx, |app, _| {
        assert_eq!(
            app.library.images[app.library.current_index].name, "04_delta.png",
            "deleting checked images before current_index must preserve the viewed image by path"
        );
        assert!(
            app.toasts
                .items()
                .iter()
                .all(|t| t.level != ToastLevel::Error),
            "busy guard must prevent duplicate move failure toast: {:?}",
            app.toasts.items()
        );
    });

    // 2. Undo restores both images; Redo re-moves them cleanly.
    let scans_before_undo = shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans);
    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.handle_action(ShellViewAction::UndoLastMove, window, cx);
        });
    });
    wait_until(&mut vcx, "undo rescan", &|app| {
        !app.file_op_in_flight
            && app.completed_folder_scans > scans_before_undo
            && app.library.images.len() == 5
    });

    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.handle_action(ShellViewAction::RedoLastMove, window, cx);
        });
    });
    wait_until(&mut vcx, "redo completion", &|app| {
        !app.file_op_in_flight && app.library.images.len() == 3
    });

    // 3. Restore back to 5 images, enter search mode (`"delta"`), Trash 04_delta.png, then Undo:
    // search-mode Undo MUST re-run the active search so 04_delta.png reappears in search results!
    let scans_before_restore = shell_ent.read_with(&vcx, |app, _| app.completed_folder_scans);
    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.handle_action(ShellViewAction::UndoLastMove, window, cx);
        });
    });
    wait_until(&mut vcx, "restore all 5 before search", &|app| {
        !app.file_op_in_flight
            && app.completed_folder_scans > scans_before_restore
            && app.library.images.len() == 5
    });

    // Wait until background indexer finishes writing rows to SQLite so FTS/LIKE search finds `delta`.
    let norm_folder = normalize_folder_scope(&folder.to_string_lossy());
    let idx_deadline = std::time::Instant::now() + Duration::from_secs(6);
    while std::time::Instant::now() < idx_deadline {
        let count = core
            .db
            .read(|db| {
                db.get_images_in_folder_fast(&norm_folder, false)
                    .map(|v| v.len())
                    .map_err(|e| e.to_string())
            })
            .unwrap_or(0);
        if count >= 5 {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.handle_action(
                ShellViewAction::ApplySearch {
                    query: "delta".to_string(),
                    model: String::new(),
                    sampler: String::new(),
                    sort_method: app_state::SortMethod::NameAsc,
                    recursive: false,
                    search_library_folders: false,
                },
                window,
                cx,
            );
        });
    });
    wait_until(&mut vcx, "search delta result", &|app| {
        app.is_searching
            && app.library.images.len() == 1
            && app.library.images[0].name == "04_delta.png"
    });

    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.handle_action(ShellViewAction::TrashActiveTargets(None), window, cx);
        });
    });
    wait_until(&mut vcx, "trash inside search", &|app| {
        !app.file_op_in_flight && app.library.images.is_empty()
    });

    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.handle_action(ShellViewAction::UndoLastMove, window, cx);
        });
    });
    wait_until(&mut vcx, "undo inside search re-populates result", &|app| {
        !app.file_op_in_flight
            && app.is_searching
            && app.library.images.len() == 1
            && app.library.images[0].name == "04_delta.png"
    });

    // 4. Stale search generation check: ClearSearchFilters bumps `search_gen` so any prior in-flight
    // search is discarded and FolderDelta.removed prunes deleted items even while searching.
    let delta_path = shell_ent.read_with(&vcx, |app, _| app.library.images[0].path.clone());
    vcx.update(|_window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.apply_folder_delta(
                comfy_core::scanner::FolderDelta {
                    folder: norm_folder.clone(),
                    removed: vec![delta_path.clone()],
                    added: Vec::new(),
                    total: 4,
                    checksum: 0,
                },
                cx,
            );
        });
    });
    shell_ent.read_with(&vcx, |app, _| {
        assert!(
            app.library.images.is_empty(),
            "FolderDelta.removed while searching must prune deleted entries"
        );
    });
}

#[gpui_kit::test]
fn gpui_test_partial_navigation_db_dims_hydration_and_view_mode_full_res_guard(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let lib_dir = tempfile::tempdir().unwrap();
    let folder = lib_dir.path().join("set_perf");
    std::fs::create_dir_all(&folder).unwrap();

    for (ix, (w, h)) in [(64u32, 96u32), (96, 64), (80, 120), (120, 80)]
        .iter()
        .enumerate()
    {
        image::RgbaImage::from_pixel(*w, *h, image::Rgba([40 + ix as u8 * 40, 100, 160, 255]))
            .save(folder.join(format!("img_{ix:02}.png")))
            .unwrap();
    }

    let core = Arc::new(
        startup::CoreServices::init_in_dir_with_secrets(
            app_dir.path().to_path_buf(),
            false,
            comfy_core::secrets::SecretStore::with_backend(Arc::new(
                comfy_core::secrets::MemoryKeyringBackend::new(),
            )),
        )
        .unwrap(),
    );

    // Pre-populate SQLite with exact (width, height) so FolderUpdated hydrates non-zero dims immediately.
    let norm_folder = normalize_folder_scope(&folder.to_string_lossy());
    core.db
        .write(|db| {
            let mut infos = Vec::new();
            for (ix, (w, h)) in [(64u32, 96u32), (96, 64), (80, 120), (120, 80)]
                .iter()
                .enumerate()
            {
                let p = normalize_path(&folder.join(format!("img_{ix:02}.png")).to_string_lossy());
                let meta = std::fs::metadata(&p).unwrap();
                let mtime = meta
                    .modified()
                    .unwrap()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs();
                infos.push((
                    ImageInfo {
                        path: p,
                        name: format!("img_{ix:02}.png"),
                        mtime,
                        size: meta.len(),
                    },
                    *w,
                    *h,
                ));
            }
            let batch: Vec<(&ImageInfo, comfy_core::types::ImageMetadata, u32, u32)> = infos
                .iter()
                .map(|(info, w, h)| (info, comfy_core::types::ImageMetadata::default(), *w, *h))
                .collect();
            db.insert_images_batch_with_dims(batch)
                .map_err(|e| e.to_string())
        })
        .unwrap();

    let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());
    let core_w = Arc::clone(&core);
    let rt_w = Arc::clone(&tokio_rt);

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1280.), px(800.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let (_tx, rx) = async_channel::bounded(4);
                    let ai = Arc::new(SharedAiComposerService::new(core_w.app_data_dir.clone()));
                    let open = folder.clone();
                    cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core_w),
                            Arc::clone(&rt_w),
                            ai,
                            Some(open),
                            None,
                            Arc::new(AtomicBool::new(false)),
                            false,
                            false,
                            rx,
                            window,
                            cx,
                        )
                    })
                },
            )
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(wh, cx);

    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    while std::time::Instant::now() < deadline {
        vcx.run_until_parked();
        if shell_ent.read_with(&vcx, |app, _| {
            app.completed_folder_scans >= 1 && app.library.images.len() == 4
        }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    // 1. DB (width, height) hydration populated non-zero dimensions immediately without square fallback.
    shell_ent.read_with(&vcx, |app, _| {
        assert_eq!(
            (app.library.images[0].width, app.library.images[0].height),
            (64, 96)
        );
        assert_eq!(
            (app.library.images[1].width, app.library.images[1].height),
            (96, 64)
        );
        assert_eq!(
            app.session.folder_path.as_deref(),
            Some(norm_folder.as_str())
        );
    });

    // 2. NextImage / PrevImage / ToggleCheck / SelectCheckRange must NOT bump MasonryState items_version!
    let version_before =
        shell_ent.read_with(&vcx, |app, _| app.masonry_state.borrow().items_version());
    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.handle_action(ShellViewAction::NextImage, window, cx);
            app.handle_action(ShellViewAction::ToggleCheck(1), window, cx);
            app.handle_action(ShellViewAction::SelectCheckRange(3), window, cx);
            app.handle_action(ShellViewAction::PrevImage, window, cx);
        });
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    shell_ent.read_with(&vcx, |app, _| {
        assert_eq!(
            app.masonry_state.borrow().items_version(),
            version_before,
            "navigation and check toggles must use partial MasonryState updates without rebuilding items"
        );
        assert_eq!(app.library.checked_indices.len(), 3);
    });

    // 3. Triage mode navigation must NOT spawn hidden Single-view full-res decode tasks.
    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.handle_action(ShellViewAction::SetViewMode(ViewMode::Triage), window, cx);
        });
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.handle_action(ShellViewAction::SelectImage(2), window, cx);
            assert!(
                app._full_res_task.is_none(),
                "Triage view must not spawn Single-view full-res decode task"
            );
        });
    });

    // Switching back to Single view must immediately trigger full-res load for current image (index 2).
    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.handle_action(ShellViewAction::SetViewMode(ViewMode::Single), window, cx);
        });
    });
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    shell_ent.read_with(&vcx, |app, cx| {
        let zoom_id = app.zoom_state.read(cx).image_id().to_string();
        assert!(
            zoom_id.ends_with("img_02.png"),
            "switching back to Single view must load current image img_02.png, got {zoom_id}"
        );
    });
}

#[gpui_kit::test]
fn gpui_test_current_location_folder_navigation_breadcrumb_parent_and_dialog(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let app_dir = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let v3auto = root.path().join("v3auto");
    let day7 = v3auto.join("2026-12-07");
    let day7_keep = day7.join("_Keep");
    let day8 = v3auto.join("2026-12-08");
    std::fs::create_dir_all(&day7_keep).unwrap();
    std::fs::create_dir_all(&day8).unwrap();

    for (dir, name) in [
        (&v3auto, "parent.png"),
        (&day7, "a1.png"),
        (&day7_keep, "k1.png"),
        (&day8, "b1.png"),
    ] {
        image::RgbaImage::from_pixel(8, 8, image::Rgba([40, 80, 120, 255]))
            .save(dir.join(name))
            .unwrap();
    }

    let norm_root = normalize_folder_scope(&root.path().to_string_lossy());
    let norm_v3auto = normalize_folder_scope(&v3auto.to_string_lossy());
    let norm_day8 = normalize_folder_scope(&day8.to_string_lossy());

    let secrets = comfy_core::secrets::SecretStore::with_backend(Arc::new(
        comfy_core::secrets::MemoryKeyringBackend::new(),
    ));
    let core = Arc::new(
        CoreServices::init_in_dir_with_secrets(app_dir.path().to_path_buf(), false, secrets)
            .unwrap(),
    );
    let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());
    let core_w = Arc::clone(&core);
    let rt_w = Arc::clone(&tokio_rt);

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1280.), px(820.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let (_tx, rx) = async_channel::bounded(4);
                    let ai = Arc::new(SharedAiComposerService::new(core_w.app_data_dir.clone()));
                    cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core_w),
                            Arc::clone(&rt_w),
                            ai,
                            Some(day7.clone()),
                            None,
                            Arc::new(AtomicBool::new(false)),
                            false,
                            false,
                            rx,
                            window,
                            cx,
                        )
                    })
                },
            )
        })
        .unwrap();

    let mut vcx = VisualTestContext::from_window(wh, cx);
    let wait_scans = |vcx: &mut VisualTestContext, target: u64| {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            vcx.run_until_parked();
            if shell_ent.read_with(vcx, |app, _| app.completed_folder_scans >= target) {
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!(
            "timed out waiting for completed_folder_scans >= {target} (got {})",
            shell_ent.read_with(vcx, |app, _| app.completed_folder_scans)
        );
    };
    let wait_selector = |vcx: &mut VisualTestContext, sel: &'static str| {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            vcx.run_until_parked();
            if vcx.debug_bounds(sel).is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!("timed out waiting for debug selector '{sel}'");
    };

    wait_scans(&mut vcx, 1);

    // 1. Open OpenFolderDialog via Ctrl+O command: must start at current folder (2026-12-07)
    //    and immediately list its child `_Keep` (`open-cur-row-0`).
    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            assert!(app.dispatch_command(ViewerCommand::OpenFolderDialog, window, cx));
        });
    });
    wait_selector(&mut vcx, "open-cur-row-0");
    wait_selector(&mut vcx, "open-nav-up-btn");

    // 2. Click "Up" inside OpenFolderDialog -> lists siblings 2026-12-07 (row 0) & 2026-12-08 (row 1).
    click_selector(&mut vcx, "open-nav-up-btn");
    wait_selector(&mut vcx, "open-cur-row-1");

    // Select sibling 2026-12-08 (row 1) and click Open.
    click_selector(&mut vcx, "open-cur-row-1");
    click_selector(&mut vcx, "open-folder-submit-btn");
    wait_scans(&mut vcx, 2);

    shell_ent.read_with(&vcx, |app, _| {
        assert_eq!(
            app.session.folder_path.as_deref(),
            Some(norm_day8.as_str()),
            "selecting sibling folder from OpenFolderDialog must open 2026-12-08"
        );
        assert_eq!(app.library.images[0].name, "b1.png");
    });

    // 3. Click main header parent button (`↑`) -> navigates 2026-12-08 -> v3auto without any modal.
    wait_selector(&mut vcx, "header-parent-folder-btn");
    click_selector(&mut vcx, "header-parent-folder-btn");
    wait_scans(&mut vcx, 3);

    shell_ent.read_with(&vcx, |app, _| {
        assert_eq!(
            app.session.folder_path.as_deref(),
            Some(norm_v3auto.as_str()),
            "header parent button must navigate to v3auto"
        );
        assert_eq!(app.library.images[0].name, "parent.png");
    });

    // 4. Dispatch Alt+Up (ViewerCommand::OpenParentFolder) -> navigates v3auto -> root.
    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            assert!(app.dispatch_command(ViewerCommand::OpenParentFolder, window, cx));
        });
    });
    wait_scans(&mut vcx, 4);

    shell_ent.read_with(&vcx, |app, _| {
        assert_eq!(
            app.session.folder_path.as_deref(),
            Some(norm_root.as_str()),
            "Alt+Up must navigate up to temp root folder"
        );
    });
}

#[gpui_kit::test]
fn gpui_test_ux_proposals_a_b_d_e_end_to_end(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    cx.update(theme::init_theme);
    cx.update(ime::bind_ime_text_input_keys);
    cx.update(selectable_text::ensure_key_bindings);
    cx.update(app_state::bind_viewer_fixed_keys);

    let tmp_root = tempfile::tempdir().unwrap();
    let app_dir = tempfile::tempdir().unwrap();
    let parent_dir = tmp_root.path().join("v3auto");
    let day_a = parent_dir.join("day_a");
    let day_b = parent_dir.join("day_b");
    let keep_dir = day_a.join("_Keep");
    std::fs::create_dir_all(&keep_dir).unwrap();
    std::fs::create_dir_all(&day_b).unwrap();

    let img_blue = day_a.join("a_blue.png");
    let img_mono = day_a.join("b_mono.png");
    let img_other = day_b.join("other.png");
    for p in [&img_blue, &img_mono, &img_other] {
        image::RgbaImage::from_pixel(8, 8, image::Rgba([40, 80, 120, 255]))
            .save(p)
            .unwrap();
    }

    let secrets = comfy_core::secrets::SecretStore::with_backend(Arc::new(
        comfy_core::secrets::MemoryKeyringBackend::new(),
    ));
    let core = Arc::new(
        CoreServices::init_in_dir_with_secrets(app_dir.path().to_path_buf(), false, secrets)
            .unwrap(),
    );
    let file_mtime = |p: &Path| {
        std::fs::metadata(p)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    let meta_blue = comfy_core::ImageMetadata {
        prompt: Some("1girl, blue eyes, solo".to_string()),
        negative_prompt: Some("monochrome, nsfw".to_string()),
        raw: "raw-blue".to_string(),
        ..Default::default()
    };
    let meta_mono = comfy_core::ImageMetadata {
        prompt: Some("1girl, monochrome, portrait".to_string()),
        negative_prompt: Some("lowres".to_string()),
        raw: "raw-mono".to_string(),
        ..Default::default()
    };
    let info_blue = comfy_core::ImageInfo {
        path: normalize_path(&img_blue.to_string_lossy()),
        name: "a_blue.png".to_string(),
        mtime: file_mtime(&img_blue),
        size: std::fs::metadata(&img_blue).unwrap().len(),
    };
    let info_mono = comfy_core::ImageInfo {
        path: normalize_path(&img_mono.to_string_lossy()),
        name: "b_mono.png".to_string(),
        mtime: file_mtime(&img_mono),
        size: std::fs::metadata(&img_mono).unwrap().len(),
    };
    core.db
        .write(|db| {
            db.insert_images_batch(vec![(&info_blue, meta_blue), (&info_mono, meta_mono)])
                .map_err(|e| e.to_string())
        })
        .unwrap();

    let tokio_rt = Arc::new(tokio_bridge::AppTokioRuntime::new().unwrap());
    let core_w = Arc::clone(&core);
    let rt_w = Arc::clone(&tokio_rt);

    let (wh, shell_ent) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1280.), px(820.)),
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let (_tx, rx) = async_channel::bounded(4);
                    let ai = Arc::new(SharedAiComposerService::new(core_w.app_data_dir.clone()));
                    cx.new(|cx| {
                        ComfyShellApp::new(
                            Arc::clone(&core_w),
                            Arc::clone(&rt_w),
                            ai,
                            Some(day_a.clone()),
                            None,
                            Arc::new(AtomicBool::new(false)),
                            false,
                            false,
                            rx,
                            window,
                            cx,
                        )
                    })
                },
            )
        })
        .unwrap();

    let mut vcx = VisualTestContext::from_window(wh, cx);
    let wait_until =
        |vcx: &mut VisualTestContext,
         label: &str,
         mut pred: Box<dyn FnMut(&mut VisualTestContext) -> bool>| {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                vcx.update(|window, cx| {
                    let _ = window.draw(cx);
                });
                vcx.run_until_parked();
                if pred(vcx) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            panic!("timed out waiting for condition: {label}");
        };

    // Wait for scan + Proposal A header breadcrumb neighbors + metadata load.
    wait_until(
        &mut vcx,
        "initial scan, header neighbors, and metadata",
        Box::new(|vcx| {
            shell_ent.read_with(vcx, |app, _| {
                app.completed_folder_scans >= 1
                    && !app.header_subfolders.is_empty()
                    && app.header_sibling_folders.len() >= 2
                    && app.library.current_metadata.is_some()
            })
        }),
    );

    // Proposal A: Header breadcrumb subfolder & sibling popover triggers render and populate off-thread.
    wait_until(
        &mut vcx,
        "header breadcrumb subfolder and sibling buttons",
        Box::new(|vcx| {
            vcx.debug_bounds("header-breadcrumb-subfolders-btn")
                .is_some()
                && vcx.debug_bounds("header-breadcrumb-siblings-btn").is_some()
        }),
    );
    shell_ent.read_with(&vcx, |app, _| {
        assert!(app.header_subfolders.iter().any(|n| n.name == "_Keep"));
        assert!(app.header_sibling_folders.iter().any(|n| n.name == "day_a"));
        assert!(app.header_sibling_folders.iter().any(|n| n.name == "day_b"));
    });

    // Proposal B: Toggle Inspector Chips mode and exclude `-monochrome` without excluding `a_blue.png`
    // (even though `a_blue.png` mentions `monochrome` in its negative_prompt).
    wait_until(
        &mut vcx,
        "inspector prompt chips toggle",
        Box::new(|vcx| vcx.debug_bounds("inspector-prompt-chips-toggle").is_some()),
    );
    click_selector(&mut vcx, "inspector-prompt-chips-toggle");
    wait_until(
        &mut vcx,
        "inspector prompt chip 0 rendered",
        Box::new(|vcx| vcx.debug_bounds("inspector-prompt-chip-0").is_some()),
    );

    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.handle_action(
                ShellViewAction::ToggleSearchTag {
                    tag: "monochrome".to_string(),
                    exclude: true,
                },
                window,
                cx,
            );
        });
    });
    wait_until(
        &mut vcx,
        "filtered library to 1 image after -monochrome",
        Box::new(|vcx| shell_ent.read_with(vcx, |app, _| app.library.images.len() == 1)),
    );
    shell_ent.read_with(&vcx, |app, cx| {
        assert_eq!(app.library.images[0].name, "a_blue.png");
        let fp = app.sidebar.read(cx).filter_panel.read(cx);
        assert_eq!(fp.search_input.read(cx).value().as_ref(), "-monochrome");
        assert_eq!(app.inspector.read(cx).active_search_query, "-monochrome");
    });

    // Toggling `-monochrome` again removes the last tag and restores all 2 images.
    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            app.handle_action(
                ShellViewAction::ToggleSearchTag {
                    tag: "monochrome".to_string(),
                    exclude: true,
                },
                window,
                cx,
            );
        });
    });
    wait_until(
        &mut vcx,
        "restored 2 images after toggling off -monochrome",
        Box::new(|vcx| shell_ent.read_with(vcx, |app, _| app.library.images.len() == 2)),
    );

    // Proposal D: Ctrl+I collapses Inspector, persists to settings, and header button re-expands it.
    wait_until(
        &mut vcx,
        "inspector collapse and header toggle buttons",
        Box::new(|vcx| {
            vcx.debug_bounds("inspector-collapse-btn").is_some()
                && vcx.debug_bounds("header-inspector-toggle-btn").is_some()
        }),
    );
    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            assert!(app.dispatch_command(ViewerCommand::ToggleInspector, window, cx));
        });
    });
    wait_until(
        &mut vcx,
        "inspector collapsed",
        Box::new(|vcx| {
            vcx.debug_bounds("inspector-collapse-btn").is_none()
                && vcx.debug_bounds("header-inspector-toggle-btn").is_some()
        }),
    );
    assert!(core.settings.get().viewer.inspector_collapsed);

    click_selector(&mut vcx, "header-inspector-toggle-btn");
    wait_until(
        &mut vcx,
        "inspector expanded via header button",
        Box::new(|vcx| vcx.debug_bounds("inspector-collapse-btn").is_some()),
    );
    assert!(!core.settings.get().viewer.inspector_collapsed);

    // Proposal E: OpenFolderDialog inline New Folder creation & Reveal in Explorer button.
    vcx.update(|window, cx| {
        shell_ent.update(cx, |app, cx| {
            assert!(app.dispatch_command(ViewerCommand::OpenFolderDialog, window, cx));
        });
    });
    wait_until(
        &mut vcx,
        "open folder dialog new-folder and reveal buttons",
        Box::new(|vcx| {
            vcx.debug_bounds("open-nav-new-folder-btn").is_some()
                && vcx.debug_bounds("open-folder-reveal-btn").is_some()
        }),
    );
    click_selector(&mut vcx, "open-nav-new-folder-btn");
    wait_until(
        &mut vcx,
        "open new-folder create button",
        Box::new(|vcx| vcx.debug_bounds("open-new-folder-create-btn").is_some()),
    );
    vcx.simulate_keystrokes("_Selected");
    vcx.run_until_parked();
    click_selector(&mut vcx, "open-new-folder-create-btn");
    wait_until(
        &mut vcx,
        "new subfolder created on disk",
        Box::new(|_| day_a.join("_Selected").is_dir()),
    );
    assert!(day_a.join("_Selected").is_dir());
}
