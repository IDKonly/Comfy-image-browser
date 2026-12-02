# 02: Non-reentrant Workshop Send to Taxonomy handoff

**What to build:** Allow creators to click the `Send to Taxonomy` button inside `Workshop` to transfer generated prompts into `Tag Taxonomy` and switch the `Prompt Studio` **Overlay** to `Tag Taxonomy` without triggering a re-entrant entity lease panic on `PromptStudioController` or a conflicting read of a mutably leased `WorkshopController`. When no prompts have been generated yet, clicking `Send to Taxonomy` must still show the `"Generate prompts first"` informational toast and remain on `Workshop`.

**Blocked by:** 01: Unleased Prompt Studio tab-bar navigation and drop-guard sync

**Status:** ready-for-agent

- [ ] Clicking `Send to Taxonomy` with no generated prompts shows the `"Generate prompts first"` informational toast, stays on `Workshop`, and does not panic.
- [ ] Clicking the rendered `Send to Taxonomy` button in `ComfyShellApp` `VisualTestContext` with generated `Workshop` results updates the shared `Workshop` prompt cache directly from the handoff payload, imports the prompts into `TaxonomyController`, and defers `OpenOverlay(PromptStudio(TagTaxonomy))` outside the `WorkshopController` / `PromptStudioController` leases.
- [ ] After the click settles, `ComfyShellApp::active_overlay == ActiveOverlay::PromptStudio(PromptStudioTab::TagTaxonomy)`, `PromptStudioController::active_tab == PromptStudioTab::TagTaxonomy`, and the transferred prompt lines are present in `TaxonomyController`.
- [ ] All `comfyview-gpui` `--bin` and `--lib` `prompt_studio` tests and workspace `cargo check --all-targets` pass with zero warnings.
