# 02: Non-reentrant Workshop Send to Taxonomy handoff

**What to build:** Allow creators to click the `Send to Taxonomy` button inside `Workshop` to transfer generated prompts into `Tag Taxonomy` and switch the `Prompt Studio` **Overlay** to `Tag Taxonomy` without triggering a re-entrant entity lease panic on `PromptStudioController` or a conflicting read of a mutably leased `WorkshopController`. When no prompts have been generated yet, clicking `Send to Taxonomy` must still show the `"Generate prompts first"` informational toast and remain on `Workshop`.

**Blocked by:** 01: Unleased Prompt Studio tab-bar navigation and drop-guard sync

**Status:** resolved

- [x] Clicking `Send to Taxonomy` with no generated prompts shows the `"Generate prompts first"` informational toast, stays on `Workshop`, and does not panic.
- [x] Clicking the rendered `Send to Taxonomy` button in `ComfyShellApp` `VisualTestContext` with generated `Workshop` results updates the shared `Workshop` prompt cache directly from the handoff payload, imports the prompts into `TaxonomyController`, and defers `OpenOverlay(PromptStudio(TagTaxonomy))` outside the `WorkshopController` / `PromptStudioController` leases.
- [x] After the click settles, `ComfyShellApp::active_overlay == ActiveOverlay::PromptStudio(PromptStudioTab::TagTaxonomy)`, `PromptStudioController::active_tab == PromptStudioTab::TagTaxonomy`, and the transferred prompt lines are present in `TaxonomyController`.
- [x] All `comfyview-gpui` `--bin` and `--lib` `prompt_studio` tests and workspace `cargo check --all-targets` pass with zero warnings.

## Comments

- Merged via `801d472a` (`ticket/ps-02-send-to-taxonomy`, `1f1de5d3`) and refined via `45c196cb` (`ticket/ps-review-fix`). Verified Red -> Green in `ComfyShellApp` `VisualTestContext` (`gpui_test_workshop_send_to_taxonomy_button_click_handoff_without_lease_panic`, `16/16` `--bin` tests, `0` warnings).
