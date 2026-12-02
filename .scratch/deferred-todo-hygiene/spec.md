# Post-M2.4 Deferred Technical Debt & Hygiene Resolution

Status: ready-for-agent

## Problem Statement

Following the Phase 2 native GPUI Desktop Workspace rewrite, repository cleanup, and initial guardrail rollout, six deferred technical debt and hygiene items remain open or partially open in the deferred backlog (`TODO-DEF-01`, `TODO-DEF-02`, `TODO-DEF-03`, `TODO-DEF-05`, `TODO-DEF-06` remainder, and `TODO-DEF-07` remainder). While none of these items block core Desktop Workspace browsing or Mobile Feed serving, leaving them unresolved erodes test determinism, Windows process hygiene, documentation accuracy, and working-tree cleanliness:

1. **Inconsistent Windows socket handle hygiene (`TODO-DEF-01`, `TODO-DEF-03`)**: Production Desktop Workspace services already prevent child-process socket inheritance on Windows by binding synchronous standard-library TCP listeners before converting them to asynchronous listeners, but the standalone Mobile Feed binary and prompt-engine mock HTTP test servers still bind asynchronous listeners directly. Direct asynchronous binding risks handle inheritance across spawned subprocesses on Windows and leaves a loophole in repository guardrails.
2. **Flaky concurrent visual tests in the AI Composer Overlay (`TODO-DEF-02`)**: Two AI Composer Overlay visual tests assume that exactly one ML worker request is in flight immediately after starting a generation run. Under high concurrent CPU load during multi-threaded test execution, the asynchronous startup status refresh request can overlap with the generation request, causing intermittent assertion failures and forcing verification scripts and CI to serialize the Desktop Workspace crate tests on a single thread.
3. **Timing-fragile and resource-heavy Desktop Workspace E2E launch checks (`TODO-DEF-05`)**: Four opaque-box launch and persistence tests in the FA9 Desktop Workspace suite rely on fixed wall-clock sleeps or bare file-existence checks rather than polling for observable readiness conditions, making them prone to flakiness under slow disk or CPU load. In addition, the cold-compile E2E check allows unbounded parallel compiler jobs, risking excessive memory pressure on developer machines and CI runners.
4. **Uncommitted experimental lexicon cache entry (`TODO-DEF-06` remainder)**: Although atomic cache writes, read-only test guards, and the native lexicon CLI subcommand are already in place, one valid character-category lexicon cache entry (`"silver hair"` mapped to `"character"`) remains uncommitted in the isolated experimental multicast lexicon cache, leaving the repository working tree dirty.
5. **Minor documentation, launcher script, and dead-code hygiene gaps (`TODO-DEF-07` remainder)**:
   - The Phase 2 benchmark report and quantitative evaluation report still contain a minor rounding discrepancy (`1.70x` instead of `1.71x`) for the active 1,000-image Private Bytes ratio and lack an explicit grouping note explaining the Section 2 memory sub-bullets.
   - Windows developer launcher batch scripts suppress interactive pause prompts only when the `COMFYVIEW_NO_PAUSE` environment variable matches `"1"` exactly, failing when trailing whitespace (such as `"1 "`) is present in shell assignments.
   - Four unused placeholder rendering helper functions remain in Overlay and Confirmation Dialog UI modules with zero callers anywhere in the workspace, adding dead code and maintenance confusion.

## Solution

Deliver a single, tightly scoped post-M2.4 hygiene pass that resolves all six remaining deferred backlog items and locks in deterministic enforcement through the existing repository guardrail and verification entrypoints:

1. **Enforce non-inheritable Windows TCP socket binding workspace-wide (`TODO-DEF-01`, `TODO-DEF-03`)**: Convert the standalone Mobile Feed listener and all prompt-engine mock HTTP test listeners to bind via the standard library TCP listener, configure non-blocking mode, and convert into the asynchronous runtime listener. Extend the repository guardrail checker so that direct asynchronous TCP listener binding is prohibited across the entire Rust workspace, including standalone binaries and test modules.
2. **Eliminate the AI Composer Overlay visual test race and restore multi-threaded testing (`TODO-DEF-02`)**: Synchronize the AI Composer Overlay visual test harness so startup ML status refresh completes deterministically before generation cancellation assertions run (or scope in-flight tracking to deterministic generation operations), then remove the single-thread test serialization workaround from local verification and CI workflows so the Desktop Workspace test suite runs reliably under default multi-threaded execution.
3. **Replace fixed sleeps and unbounded builds in FA9 E2E launch tests (`TODO-DEF-05`)**: Refactor the FA9 Tier 1 and Tier 2 Desktop Workspace launch tests to poll bounded readiness probes—verifying SQLite v3 WAL database readiness, persisted settings serialization, and early child-process crash detection—instead of fixed wall-clock sleeps or bare file-presence checks. Cap compiler parallelism via `CARGO_BUILD_JOBS` during the cold-compile E2E check.
4. **Commit the valid experimental lexicon cache update (`TODO-DEF-06` remainder)**: Retain and commit the validated `"silver hair"` to `"character"` entry in the experimental multicast lexicon cache so the working tree is clean and reproducible.
5. **Close remaining documentation, batch CLI, and dead-code polish items (`TODO-DEF-07` remainder)**:
   - Reconcile the active 1,000-image Private Bytes ratio to `1.71x` across the Phase 2 benchmark and quantitative evaluation reports and add the clarifying Section 2 sub-bullet grouping note.
   - Trim or normalize whitespace around `COMFYVIEW_NO_PAUSE` in the Windows launcher batch scripts so `"1"` with trailing spaces reliably exits without hanging on a pause prompt when standard input is closed.
   - Remove all four dead placeholder rendering helpers from the Overlay and Confirmation Dialog modules without altering any rendered Desktop Workspace or Mobile Feed layout, density, or units.
6. **Close resolved entries in the deferred backlog**: Mark `TODO-DEF-01`, `TODO-DEF-02`, `TODO-DEF-03`, `TODO-DEF-05`, `TODO-DEF-06`, and `TODO-DEF-07` as closed with verification evidence once all checks pass.

## User Stories

1. As a Windows operator running the standalone Mobile Feed server alongside helper processes, I want the server's listening socket to be created without handle inheritance, so that child processes cannot accidentally hold open the Mobile Feed TCP port.
2. As a Rust maintainer working on prompt-engine HTTP integration tests, I want mock test servers to follow the same non-inheritable TCP binding pattern as production services, so that test subprocesses do not leak socket handles or trigger platform-specific port conflicts.
3. As a repository maintainer, I want the automated guardrail checker to reject direct asynchronous TCP listener binding across the entire workspace including standalone binaries and test modules, so that Windows socket inheritance regressions are caught before merge.
4. As a developer running the Desktop Workspace test suite locally, I want the AI Composer Overlay cancellation and blur visual tests to pass deterministically regardless of CPU load, so that I do not encounter flaky failures from background status refresh races.
5. As a CI maintainer, I want the Desktop Workspace Rust test suite to run with default multi-threaded test execution instead of a single-thread workaround, so that verification completes faster and accurately exposes real concurrency bugs.
6. As a QA engineer running the FA9 Tier 1 Desktop Workspace launch E2E test, I want the test to poll for genuine application and SQLite v3 WAL readiness while detecting premature process exit, so that the check fails fast on crashes and never flakes on slower machines.
7. As a QA engineer running the FA9 Tier 2 settings persistence and folder-launch E2E tests, I want the tests to verify that persisted settings and database state are readable and valid before asserting outcomes, so that tests do not race against partially written files.
8. As a developer running the cold-compile FA9 E2E test on a workstation or CI runner, I want the test to bound parallel Cargo compiler jobs via `CARGO_BUILD_JOBS`, so that the build does not exhaust system memory or stall concurrent tasks.
9. As a repository maintainer checking Git status after verification, I want the valid `"silver hair"` to `"character"` entry in the experimental multicast lexicon cache to be retained and committed, so that the working tree stays clean while preserving curated taxonomy data.
10. As a reader reviewing the Phase 2 benchmark report and quantitative evaluation report, I want the active 1,000-image Private Bytes ratio to be consistently reported as `1.71x`, so that numbers match the underlying measured data without rounding discrepancies.
11. As a reader inspecting Section 2 of the quantitative evaluation report, I want an explicit grouping note explaining how the memory sub-bullets relate to the summary table, so that the benchmark methodology is unambiguous.
12. As an automation user invoking the Windows build or run batch scripts in a non-interactive shell, I want `COMFYVIEW_NO_PAUSE` set to `"1 "` with trailing whitespace to suppress the pause prompt cleanly, so that automated scripts and E2E harnesses never hang waiting for keypresses.
13. As a Desktop Workspace maintainer auditing Overlay and Confirmation Dialog UI code, I want the four unreferenced placeholder rendering helpers removed, so that dead code does not clutter modules or mislead future contributors.
14. As a Desktop Workspace and Mobile Feed user, I want the removal of unused placeholder helpers to leave all live Overlay, Confirmation Dialog, Desktop Workspace logical pixel sizing, and Mobile Feed touch targets completely unchanged, so that visual density and ergonomics remain consistent with ADR-0001.
15. As a developer running the unified verification entrypoint, I want all guardrail checks, zero-warning builds, multi-threaded Rust tests, Python ML worker tests, and E2E launch checks to execute cleanly through the existing verification workflow, so that one command proves complete hygiene compliance.
16. As a maintainer triaging future work, I want all resolved items in the deferred backlog document updated to closed status with verification context, so that the backlog accurately reflects remaining open engineering work.

## Implementation Decisions

1. **Workspace-wide non-inheritable TCP listener convention (`TODO-DEF-01`, `TODO-DEF-03`)**:
   - Standardize every TCP listener bind in the workspace—including the standalone Mobile Feed binary and all prompt-engine mock HTTP test servers—on creating a standard-library synchronous TCP listener first, enabling non-blocking mode, and converting it into an asynchronous runtime listener.
   - Expand the existing repository guardrail script so its forbidden-pattern check covers the entire Rust workspace (including standalone binaries and test modules) for direct asynchronous TCP listener binding, rather than exempting test code or non-default binaries.
   - Keep the network interface, bind address configuration, and HTTP handler contracts of the standalone Mobile Feed server and prompt-engine tests completely unchanged.

2. **Deterministic synchronization in AI Composer Overlay visual tests (`TODO-DEF-02`)**:
   - Update the AI Composer Overlay visual test helper so that initial asynchronous ML worker status refresh settles before the test starts a generation run and asserts active in-flight counts, or track generation-run in-flight state distinctly from startup status polling so the assertion verifies intended cancellation behavior rather than incidental startup timing.
   - Remove the single-thread test serialization flag from the unified verification script and CI workflow for the Desktop Workspace crate once repeated multi-threaded runs pass cleanly.
   - Preserve all production AI Composer Overlay UX, cancellation semantics, blur behavior, and idle VRAM unloading behavior.

3. **Event-driven readiness polling and bounded builds in FA9 E2E launch tests (`TODO-DEF-05`)**:
   - Replace fixed wall-clock sleep delays and bare file-presence waits in the affected FA9 Tier 1 and Tier 2 Desktop Workspace launch tests with a shared bounded polling helper.
   - Each readiness poll must: (a) check whether the launched Desktop Workspace process has exited early and fail immediately with captured diagnostics if it crashed, (b) verify that SQLite v3 WAL metadata or serialized settings JSON is actually readable and satisfies expected schema/content invariants rather than merely existing on disk, and (c) enforce a clear maximum timeout with actionable timeout diagnostics.
   - Set a bounded `CARGO_BUILD_JOBS` environment variable in the cold-compile FA9 E2E test subprocess environment while respecting any stricter caller-provided limit.

4. **Experimental multicast lexicon cache disposition (`TODO-DEF-06` remainder)**:
   - Keep the validated `"silver hair"` mapped to `"character"` entry in the isolated experimental multicast lexicon cache and include it in the hygiene commit rather than reverting it.
   - Preserve the already-completed atomic cache writer, read-only test mode (`COMFYVIEW_READONLY_CACHE`), and native lexicon CLI integration without further refactoring of the isolated experimental scripts.

5. **Benchmark & quantitative report reconciliation (`TODO-DEF-07` remainder — Docs)**:
   - Update the active 1,000-image Private Bytes comparison ratio from `1.70x` to `1.71x` consistently across both the Phase 2 benchmark summary and the quantitative evaluation report.
   - Add a brief clarifying grouping note to Section 2 of the quantitative evaluation report explaining how the memory sub-bullets aggregate and map to the headline metrics.

6. **Whitespace-tolerant batch pause suppression (`TODO-DEF-07` remainder — Batch CLI)**:
   - Normalize `COMFYVIEW_NO_PAUSE` in the Windows build and run batch scripts before comparing against `"1"` so trailing whitespace (such as `"1 "` produced by Windows shell command chaining) reliably suppresses the interactive pause.
   - Preserve interactive pause behavior when `COMFYVIEW_NO_PAUSE` is unset or set to a value other than `"1"`.

7. **Dead placeholder helper removal with ADR-0001 compliance (`TODO-DEF-07` remainder — UI Hygiene)**:
   - Delete the four unreferenced placeholder rendering helper functions across the Confirmation Dialog, Move to NAS Confirmation Dialog, Open Folder Overlay, and Settings Overlay modules.
   - Confirm zero remaining callers and zero compiler warnings under the workspace's deny-warnings lint policy.
   - Strictly adhere to ADR-0001: make no changes to active Desktop Workspace logical pixel sizing or tiered Compact density, and make no changes to Mobile Feed `rem` typography or 40–48px touch targets.

8. **Backlog closure**:
   - Update the deferred backlog document so `TODO-DEF-01`, `TODO-DEF-02`, `TODO-DEF-03`, `TODO-DEF-05`, `TODO-DEF-06`, and `TODO-DEF-07` record their closure status and verification summary, leaving the deferred backlog clean.

## Testing Decisions

A good test verifies observable external behavior—process exit codes, socket reachability, persisted database/settings invariants, UI controller state transitions, and deterministic CLI/guardrail outcomes—without coupling assertions to internal timing delays or private implementation details.

Verification will run through two existing top-level testing seams unified under the repository's single verification entrypoint:

1. **Seam 1 — Repository Guardrail & Multi-Threaded Workspace Crate Seam**:
   - **What it exercises**:
     - The extended repository guardrail script confirming zero direct asynchronous TCP listener binds across all workspace crates, standalone binaries (including the standalone Mobile Feed binary), and test modules, alongside all existing formatting/hygiene invariants.
     - Zero-warning workspace compilation under the workspace's deny-warnings policy, confirming the removal of all four dead Overlay and Confirmation Dialog placeholder helpers leaves no broken references or dead-code warnings.
     - Default multi-threaded Rust unit and integration test execution across all workspace crates (explicitly without single-thread serialization), plus a repeated multi-iteration stress pass of the AI Composer Overlay cancellation and blur visual tests to prove the startup status-refresh race is eliminated under concurrent CPU load.
     - Existing Python ML worker unit tests confirming zero regression in the resident worker or lexicon cache behavior.
   - **Prior art**: Existing repository guardrail checks, workspace crate test suites, and prompt-engine / Desktop Workspace visual test harness conventions already orchestrated by the unified verification script.

2. **Seam 2 — Opaque-Box E2E & Windows Batch CLI Seam**:
   - **What it exercises**:
     - The FA9 Tier 1 and Tier 2 Desktop Workspace launch tests in the opaque-box E2E harness, verifying bounded SQLite v3 WAL and persisted settings readiness polling, immediate early-exit crash detection, and bounded `CARGO_BUILD_JOBS` execution on the cold-compile test.
     - A non-interactive Windows batch CLI check invoking the build/run launcher scripts with `COMFYVIEW_NO_PAUSE` containing trailing whitespace (`"1 "`) and standard input closed, verifying that the process terminates cleanly without blocking on an interactive pause prompt.
   - **Prior art**: Existing FA9 opaque-box E2E launch and persistence tests and existing E2E harness self-tests, unified under the full verification mode of the verification script.

3. **Documentation & Working-Tree Check**:
   - Verify the Phase 2 benchmark and quantitative evaluation reports agree on `1.71x` for the active 1,000-image Private Bytes ratio and include the Section 2 grouping note.
   - Verify the deferred backlog marks all addressed items closed and that the repository working tree is clean after committing the validated experimental multicast lexicon cache entry alongside the hygiene changes.

## Out of Scope

- **`TODO-DEF-04` (`Move to NAS` Confirmation Dialog Tokio spawn recovery)**: Already closed independently via explicit spawn-failure error state handling; do not re-open or modify this behavior.
- **Dual-surface layout, density, or unit changes (`ADR-0001`)**: No changes to Desktop Workspace logical pixel sizing, tiered Compact density, Mobile Feed CSS `rem` typography, or 40–48px touch targets.
- **Core image-management workflows**: No behavioral changes to Triage, Keep, Trash, Permanent Delete, Prompt Studio generation logic, Image Tools, or Mobile Feed HTTP/API endpoints.
- **Isolated experimental script refactoring**: No structural refactoring or feature work inside the isolated experimental directory beyond retaining and committing the single validated `"silver hair"` lexicon cache entry.
- **New testing frameworks or custom standalone verification runners**: All checks must plug into the two existing seams and the existing unified verification entrypoint.

## Further Notes

- All item identifiers (`TODO-DEF-01` through `TODO-DEF-07`) correspond directly to the repository's deferred technical debt backlog and use the canonical domain vocabulary defined in the project glossary (Desktop Workspace, Mobile Feed, Triage, Keep, Trash, Permanent Delete, Overlay, Confirmation Dialog).
- Because the six remaining items are largely independent across modules (networking/guardrails, AI Composer Overlay visual tests, FA9 E2E harness, batch launchers, dead UI helpers, and report/backlog docs), this specification is ready to be decomposed into discrete implementation tickets via `/spec-to-issues` or executed directly in small TDD increments.
- Note that the standalone Mobile Feed binary is excluded from default workspace builds on some targets or compiled as a separate package; ensure verification explicitly compiles and tests the standalone Mobile Feed binary in addition to default workspace members.
