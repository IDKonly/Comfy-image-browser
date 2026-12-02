# 01: Unleased Prompt Studio tab-bar navigation and drop-guard sync

**What to build:** Allow creators to switch freely and repeatedly across `Workshop`, `Tag Taxonomy`, `Recombiner`, and `AI Composer` (plus re-clicking the active tab and closing/reopening the `Prompt Studio` **Overlay**) via real `Prompt Studio` segmented `TabBar` clicks without triggering a re-entrant entity lease panic (`cannot update PromptStudioController while it is already being updated`). Clicking any tab must dispatch `OpenOverlay(PromptStudio(tab))` through an unleased `ActionSink` so `ComfyShellApp` leases `PromptStudioController` top-down, updates `ActiveOverlay::PromptStudio(tab)` in lockstep, refreshes the shared `Workshop` prompt cache on `Tag Taxonomy`, syncs `Workshop` filters on `AI Composer`, and enforces **Desktop Workspace** drag-and-drop blocking guards whenever the active tab is not `Workshop`.

**Blocked by:** None (can start immediately)

**Status:** ready-for-agent

- [ ] Clicking `Tag Taxonomy`, `Recombiner`, `AI Composer`, and `Workshop` (and repeat-clicking the already active tab) via simulated mouse events in `ComfyShellApp` `VisualTestContext` succeeds with zero panics and exact lockstep agreement between `ComfyShellApp::active_overlay` and `PromptStudioController::active_tab`.
- [ ] Switching to `Tag Taxonomy` refreshes the shared `Workshop` prompt cache and switching to `AI Composer` syncs the active `Workshop` filter configuration.
- [ ] Dropping a folder onto `ComfyShellApp` after clicking into `Tag Taxonomy` emits the blocking informational toast without mutating library or `Workshop` targets; clicking back to `Workshop` routes a dropped image file into `Workshop`.
- [ ] Clicking `Close (Esc)` closes the **Overlay** (`ActiveOverlay::None`) and reopening `Prompt Studio` preserves prior `Tag Taxonomy` state without crashing, while keeping all `ADR-0001` **Desktop Workspace** logical `px()` dimensions unchanged.
