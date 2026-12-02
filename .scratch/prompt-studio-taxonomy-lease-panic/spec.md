# Fix Re-Entrant Entity Lease Crash When Navigating Prompt Studio Tabs

Status: ready-for-agent

## Problem Statement

When a creator opens the `Prompt Studio` **Overlay** in the **Desktop Workspace** (which opens on `Workshop` by default) and clicks `Tag Taxonomy`—or any other tab in the `Prompt Studio` tab bar, or clicks `Send to Taxonomy` inside `Workshop`—the application immediately crashes and terminates with a fatal non-unwinding panic (`cannot update PromptStudioController while it is already being updated`, Win32 exit code `0xc0000409`). Any in-progress prompt curation or unsaved session workflow is abruptly lost, and `Tag Taxonomy` is unreachable through normal UI navigation.

## Solution

Decouple `Prompt Studio` **Overlay** tab-switching and cross-tab handoff events from re-entrant GPUI entity leases so creators can freely switch among `Workshop`, `Tag Taxonomy`, `Recombiner`, and `AI Composer`—both from the `Prompt Studio` tab bar and via `Workshop`'s `Send to Taxonomy` action—without crashing, while keeping **Desktop Workspace** **Overlay** state, drag-and-drop guards, cross-tab data handoff, and `Esc` dismissal completely synchronized.

## User Stories

1. As an AI art creator, I want to open the `Prompt Studio` **Overlay** from the **Desktop Workspace** header and click the `Tag Taxonomy` tab without crashing the application, so that I can classify and organize prompt tags.
2. As an AI art creator, I want to switch freely and repeatedly across `Workshop`, `Tag Taxonomy`, `Recombiner`, and `AI Composer` in any order via the `Prompt Studio` tab bar, so that I can iterate across all four prompt curation tools in one session.
3. As an AI art creator, I want re-clicking the already active tab in the `Prompt Studio` tab bar to behave as a safe no-op, so that accidental clicks never destabilize the **Overlay** or reset my work.
4. As an AI art creator, I want clicking `Send to Taxonomy` in `Workshop` after generating prompts to import those prompts into `Tag Taxonomy` and switch the active **Overlay** tab to `Tag Taxonomy` without panicking, so that I can immediately refine generated prompts with waterfall rules.
5. As an AI art creator, I want clicking `Send to Taxonomy` in `Workshop` when no prompts have been generated yet to display an informational toast without switching tabs or crashing, so that I understand why nothing was transferred.
6. As an AI art creator, I want `Tag Taxonomy`'s `Workshop` import action to read the latest generated prompts from `Workshop` after switching tabs via the tab bar, so that both push (`Send to Taxonomy`) and pull (`Workshop` import) workflows stay consistent.
7. As an AI art creator, I want switching to `AI Composer` via the `Prompt Studio` tab bar to synchronize the latest `Workshop` tag-filter configuration, so that `AI Composer` reflects my active filtering rules.
8. As an AI art creator, I want dragging and dropping image files or folders onto the window while `Prompt Studio` is on `Workshop` (with no nested modal open) to route those paths into `Workshop`, so that I can extract prompts directly from dropped media.
9. As an AI art creator, I want dragging and dropping files or folders onto the window after clicking into `Tag Taxonomy`, `Recombiner`, or `AI Composer` via the tab bar to be blocked with an informational toast rather than overwriting my **Desktop Workspace** library or routing silently into a hidden `Workshop` tab, so that background state never mutates unexpectedly.
10. As an AI art creator, I want dragging and dropping files while `Workshop`'s nested `Tag Refiner` **Overlay** modal is open to remain blocked with an informational toast, so that modal editing stays isolated.
11. As an AI art creator, I want pressing `Esc` inside `Tag Taxonomy` or `AI Composer` while a dropdown or text input is active to dismiss the dropdown or blur the input first before a subsequent `Esc` closes the `Prompt Studio` **Overlay**, so that keyboard navigation never closes my workspace prematurely.
12. As an AI art creator, I want pressing `Esc` while `Workshop`'s nested `Tag Refiner` is open to close `Tag Refiner` first while keeping `Prompt Studio` open, so that layered **Overlay** dismissal remains predictable.
13. As an AI art creator, I want closing `Prompt Studio` via `Close (Esc)` after working in `Tag Taxonomy` and later reopening `Prompt Studio` from the **Desktop Workspace** header to preserve my `Tag Taxonomy` rules and lines without crashing, so that `Prompt Studio` acts as a non-destructive persistent **Overlay**.
14. As an AI art creator, I want folder context updates from the **Desktop Workspace** library to continue propagating to `Workshop`, `Tag Taxonomy`, and `Recombiner` across tab switches, so that folder-scoped imports always target the current library folder.

## Implementation Decisions

- **Strict Top-Down Entity Lease Direction**: Enforce a unidirectional lease hierarchy (`ComfyShellApp` -> `PromptStudioController` -> child tab controller). Neither `PromptStudioController` nor any child tab controller (`WorkshopController`, `TaxonomyController`, `RecombinerController`, `AiComposerController`) may synchronously invoke a `ComfyShellApp` action that re-leases an already leased ancestor or sibling entity on the same call stack.
- **Unleased Tab-Bar Dispatch**: Wire the `Prompt Studio` segmented `TabBar` click callback using a cloned `ActionSink` handle (matching the `Close (Esc)` button pattern) rather than a `PromptStudioController` entity listener lease. Clicking a tab dispatches `OpenOverlay(PromptStudio(tab))` directly to `ComfyShellApp`, which then leases `PromptStudioController` once from the top down via `ensure_prompt_studio` and updates `ActiveOverlay::PromptStudio(tab)` in lockstep.
- **Non-Re-Entrant `Workshop` -> `Tag Taxonomy` Handoff**: Refactor the `Send to Taxonomy` handoff callback wired between `WorkshopController` and `PromptStudioController` to eliminate both entity lease hazards:
  - Update the shared `Workshop` prompt cache directly from the prompt vector already passed into the handoff callback (or before/after the `WorkshopController` lease) instead of calling `.read()` on `WorkshopController` while `WorkshopController` is mutably leased by its button click listener.
  - Import the prompts into `TaxonomyController` and defer or route the `OpenOverlay(PromptStudio(TagTaxonomy))` shell transition through GPUI's deferred window/app effect queue (or invoke `ActionSink` outside any `PromptStudioController` / `WorkshopController` lease) so `ComfyShellApp` never attempts to re-lease `PromptStudioController` or read a mutably leased `WorkshopController`.
- **Safe Cache Refresh in `set_active_tab`**: Keep `PromptStudioController`'s `set_active_tab` method responsible for refreshing the shared `Workshop` prompt cache when entering `Tag Taxonomy` during top-down activation (when `WorkshopController` is unleased) and synchronizing `Workshop` filters into `AiComposerController` when entering `AI Composer`.
- **Lockstep `ActiveOverlay` Synchronization**: Ensure every user-reachable tab change (`Desktop Workspace` header button, `Prompt Studio` segmented `TabBar`, and `Send to Taxonomy` handoff) updates both `PromptStudioController`'s active tab and `ComfyShellApp`'s `ActiveOverlay::PromptStudio(tab)` variant so **Desktop Workspace** drop-guard checks and `Esc` handling never drift out of sync.
- **Spatial Density Invariant (`ADR-0001`)**: Keep all existing **Desktop Workspace** logical `px()` DIP dimensions, segmented `TabBar` sizing, and header layout unchanged.

## Testing Decisions

- **Definition of a Good Test**: Tests must assert observable external behavior—survival and state transitions under real GPUI mouse input events dispatched through the live window element tree, prompt arrival in `Tag Taxonomy`, drop-guard acceptance/rejection toasts, and `Esc` dismissal—rather than calling internal controller setters directly. Calling top-level action handlers directly in tests previously masked this crash because `PromptStudioController` and `WorkshopController` were not holding listener leases when the action ran.
- **Single Testing Seam**: Use the existing in-process GPUI full-window visual test harness (`VisualTestContext` mounting `ComfyShellApp`) as the sole testing seam. This seam exercises GPUI's real hit-testing, `Window::dispatch_event`, `EntityMap` lease borrow-checking, `PromptStudioController`, child tab controllers, and `ComfyShellApp` **Overlay** coordination deterministically in headless `cargo test` runs without OS desktop unlock or external window focus fragility.
- **Modules Tested Through This Seam**: `ComfyShellApp` **Desktop Workspace** shell, `PromptStudioController` **Overlay** container, `WorkshopController`, `TaxonomyController`, `RecombinerController`, `AiComposerController`, and **Overlay** drop-guard / `Esc`-stack integration.
- **Prior Art**: Existing `ComfyShellApp` `VisualTestContext` integration tests for `Prompt Studio` drop-guard routing, nested `Tag Refiner` `Esc` ordering, `Tag Taxonomy` / `AI Composer` `Select` dropdown `Esc` handling, and simulated mouse click sequences (`simulate_mouse_down` / `simulate_mouse_up`) in GPUI canvas and virtualized tag-grid tests.
- **Required Regression Scenarios**:
  1. **Interactive Tab-Bar Cycling**: Open `Prompt Studio` (`Workshop`) in `ComfyShellApp`, locate/click the rendered `Tag Taxonomy`, `Recombiner`, `AI Composer`, and `Workshop` tabs (plus a repeat click on the active tab) via real simulated mouse events, and assert zero panics and exact agreement between `ComfyShellApp`'s active **Overlay** tab and `PromptStudioController`'s active tab at every step.
  2. **Interactive `Send to Taxonomy` Handoff**: Populate/generate results in `Workshop`, trigger the rendered `Send to Taxonomy` button via real simulated mouse events (or listener dispatch matching the live button), and assert crash-free transition to `Tag Taxonomy`, transferred prompt lines in `Tag Taxonomy`, and synchronized `ActiveOverlay::PromptStudio(TagTaxonomy)` state.
  3. **Post-Click Drop-Guard Integrity**: After switching from `Workshop` to `Tag Taxonomy` via a simulated tab-bar click, verify dropping a folder onto `ComfyShellApp` emits the open-window blocking toast without mutating `Workshop` targets or the library folder; then click back to `Workshop` via the tab bar and verify dropping an image routes into `Workshop`.

## Out of Scope

- Changes to `Tag Taxonomy` waterfall subset matching, `{var}` word-group regex merging, preset serialization, or scene register classification logic.
- Refactoring `Image Tools` **Overlay** (`Batch Crop`, `Converter`, `Shrink`) tab-bar synchronization (`Image Tools` switches tabs locally without calling `OpenOverlay` and does not suffer from a double-lease panic).
- Adding external Python Win32 UIA E2E scripts for an in-process GPUI entity-lease invariant already fully covered at the `ComfyShellApp` window seam.
- Visual redesign or spacing/typography modifications to `Prompt Studio` (`ADR-0001`).

## Further Notes

- **Why the crash reported `0xc0000409` (`STATUS_STACK_BUFFER_OVERRUN`)**: On Windows, GPUI dispatches mouse and keyboard events from inside `extern "system"` Win32 window procedure / subclass callbacks (`WndProc` / `DefSubclassProc`) marked non-unwinding (`nounwind`). When `EntityMap` panicked on the re-entrant mutable lease of `PromptStudioController`, Rust's unwinder hit the `nounwind` FFI boundary and aborted immediately via `__fastfail` (`0xc0000409`).
- **Adjacent Tech Debt Note**: `Image Tools` **Overlay** currently updates its local `active_tab` without updating `ComfyShellApp`'s `ActiveOverlay::ImageTools(tab)` payload on tab-bar clicks. That causes no crash today because `ComfyShellApp` treats all `ActiveOverlay::ImageTools(_)` tabs identically for drop blocking and `Esc` handling, but if tab-specific shell rules are introduced for `Image Tools` in the future, it should adopt the same unleased `ActionSink` top-down tab-switch pattern.
