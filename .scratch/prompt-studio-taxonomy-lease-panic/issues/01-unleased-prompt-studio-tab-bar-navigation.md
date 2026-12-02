# 01: Unleased Prompt Studio tab-bar navigation and drop-guard sync

**What to build:** Allow creators to switch freely and repeatedly across `Workshop`, `Tag Taxonomy`, `Recombiner`, and `AI Composer` (plus re-clicking the active tab and closing/reopening the `Prompt Studio` **Overlay**) via real `Prompt Studio` segmented `TabBar` clicks without triggering a re-entrant entity lease panic (`cannot update PromptStudioController while it is already being updated`). Clicking any tab must dispatch `OpenOverlay(PromptStudio(tab))` through an unleased `ActionSink` so `ComfyShellApp` leases `PromptStudioController` top-down, updates `ActiveOverlay::PromptStudio(tab)` in lockstep, refreshes the shared `Workshop` prompt cache on `Tag Taxonomy`, syncs `Workshop` filters on `AI Composer`, and enforces **Desktop Workspace** drag-and-drop blocking guards whenever the active tab is not `Workshop`.

**Blocked by:** None (can start immediately)

**Status:** resolved

- [x] Clicking `Tag Taxonomy`, `Recombiner`, `AI Composer`, and `Workshop` (and repeat-clicking the already active tab) via simulated mouse events in `ComfyShellApp` `VisualTestContext` succeeds with zero panics and exact lockstep agreement between `ComfyShellApp::active_overlay` and `PromptStudioController::active_tab`.
- [x] Switching to `Tag Taxonomy` refreshes the shared `Workshop` prompt cache and switching to `AI Composer` syncs the active `Workshop` filter configuration.
- [x] Dropping a folder onto `ComfyShellApp` after clicking into `Tag Taxonomy` emits the blocking informational toast without mutating library or `Workshop` targets; clicking back to `Workshop` routes a dropped image file into `Workshop`.
- [x] Clicking `Close (Esc)` closes the **Overlay** (`ActiveOverlay::None`) and reopening `Prompt Studio` preserves prior `Tag Taxonomy` state without crashing, while keeping all `ADR-0001` **Desktop Workspace** logical `px()` dimensions unchanged.

## Comments

- Merged via `64c49b39` (`ticket/ps-01-tab-bar`, `9e8e524c`) and refined via `45c196cb` (`ticket/ps-review-fix`). Verified Red -> Green in `ComfyShellApp` `VisualTestContext` (`gpui_test_prompt_studio_tab_bar_clicks_and_drop_guard_sync_without_lease_panic`) plus deferred empty-editor `TaxonomyController::confirm_replace_if_non_empty` fix (`16/16` `--bin` tests, `0` warnings).
