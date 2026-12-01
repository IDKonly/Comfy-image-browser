# ComfyView Deferred TODO (Low / Minor Tech Debt & Hygiene)

**Created**: 2026-11-30  
**Scope**: Phase 2 Tier 5 Iteration 7 gate sign-off (`sub_orch_final_gen3`)  
**Policy**: Per the Urgent User Directive (*Batch Discovery & Defer Low-Severity Issues to TODO*, `ORIGINAL_REQUEST.md`), all Critical, High, functional, build, test, and forensic integrity checks passed (`126/126` E2E, `741/741` workspace lib tests, `14/14` GPUI bin tests, `14/14` `nas-feed` tests, `299/299` Vitest, `0` TS/Rust warnings, `--poc-verify` `all_passed:true`, Forensic Integrity `CLEAN`). The verified **Low / Minor** non-blocking observations below are deferred here for post-Phase-2 cleanup so `M2.4` and the Final Quantitative Evaluation Report can proceed cleanly.

---

## Summary Index

| ID | Severity | File / Line | Source Agent(s) | Status | Short Summary |
|---|---|---|---|---|---|
| `TODO-DEF-01` | `Low` | `nas-feed/src/main.rs:176` | `reviewer_t5_r7`, `auditor_t5_r7`, `challenger_t5_r3` | Open | Align `tokio::net::TcpListener::bind` with `std::net::TcpListener::bind` + `from_std` for `WSA_FLAG_NO_HANDLE_INHERIT` consistency |
| `TODO-DEF-02` | `Low` | `apps/comfyview-gpui/src/prompt_studio/ai_composer.rs:3983-4005, 4175-4192` | `reviewer_t5_r7`, `auditor_t5_r7`, `challenger_t5_r3`, `reviewer_m2_4_r3`, `auditor_m2_4_r3` | Open | Eliminate startup `in_flight_count() == 1` test timing sensitivity against initial async `refresh_ml_status` |
| `TODO-DEF-03` | `Low` | `crates/prompt-engine/src/comfy_http.rs:1137`, `crates/prompt-engine/src/composer.rs:997, 1251` | `reviewer_t5_r7`, `challenger_t5_r3` | Open | Align `#[cfg(test)]` mock HTTP `TcpListener::bind` calls with `std::net::TcpListener::bind` + `from_std` |
| `TODO-DEF-04` | `Low` | `apps/comfyview-gpui/src/views/nas_move_dialog.rs:612-728` | `challenger_t5_r3` | Open | Reset `self.model.progress` and show an error toast if `tokio_rt.spawn_on_tokio(...)` returns `Err` |
| `TODO-DEF-05` | `Low` | `tests/e2e/tier1/test_fa9_desktop_harness.py:365`, `tests/e2e/tier2/test_fa9_desktop_harness_edge.py:171, 183, 309, 464-475` | `reviewer_t5_r7`, `challenger_t5_r3` | Open | Replace remaining fixed `time.sleep`/file-presence waits with SQLite/settings polling; optional `CARGO_BUILD_JOBS` cap in `test_t2_fa9_06` |
| `TODO-DEF-06` | `Low / Hygiene` | `experiments/multicast/components.json`, `tools/v3/test_v3_self_improve.py` | `auditor_t5_r7`, `challenger_t5_r3`, `worker_m2_4_archival`, `auditor_m2_4_r3` | Partially Closed (`M2.4`) | `M2.4` switched `run.bat`/`build.bat` to GPUI-only and archived `src-tauri` -> `archive/src-tauri/`; pre-existing dirty `experiments/multicast/components.json` preserved untouched, and `TestLiveReadOnlyProducer` -> `treegen.py:108` writes `components.json` causing `Errno 22` on concurrent runs |
| `TODO-DEF-07` | `Low / Hygiene` | `.github/workflows/release.yml`, `nas-feed/README.md`, `build.bat`/`run.bat`, `docs/*.md`, `open_folder_dialog.rs:35`, `settings_modal.rs:51` | `teamwork_explorer_m2_4_2`, `worker_m2_4_archival`, `worker_m2_4_docs`, `challenger_m2_4_r3`, `reviewer_m2_4_r3`, `auditor_m2_4_r3` | Open | Update `.github/workflows/release.yml` & `nas-feed/README.md`, historical docs & `benchmarks_phase1_tauri.md:5` link, `quantitative_evaluation_report.md` rounding/grouping, `COMFYVIEW_NO_PAUSE` trailing-space handling, and unused `render_*_placeholder()` helpers |

---

## Deferred Items

### `TODO-DEF-01` — `nas-feed` Socket Handle-Inheritance Consistency
- **ID**: `TODO-DEF-01`
- **Severity**: `Low`
- **File / Line**: `nas-feed/src/main.rs:176`
- **Source Agent**: `reviewer_t5_r7` (#1), `auditor_t5_r7` (#1), `challenger_t5_r3` (#1)
- **Description**: Standalone `nas-feed` still binds its HTTP listener via `tokio::net::TcpListener::bind(addr).await` (line `176`). On Windows, `mio`'s socket creation does not set `WSA_FLAG_NO_HANDLE_INHERIT` atomically, whereas `std::net::TcpListener::bind` does. Runtime risk is low because standalone `nas-feed` does not spawn long-lived child processes while serving, unlike `mobile-core` or `comfyview-gpui`.
- **Recommended Future Action**: Replace `tokio::net::TcpListener::bind(addr).await` with `std::net::TcpListener::bind(addr)` -> `set_nonblocking(true)` -> `tokio::net::TcpListener::from_std(...)`, matching `crates/mobile-core/src/server.rs:537-543` and `apps/comfyview-gpui/src/tokio_bridge.rs:332-340`.

### `TODO-DEF-02` — `ai_composer` Visual Test Startup `in_flight_count() == 1` Timing Sensitivity
- **ID**: `TODO-DEF-02`
- **Severity**: `Low`
- **File / Line**:
  - `apps/comfyview-gpui/src/prompt_studio/ai_composer.rs:3983-4005` (`ai_composer_controller_produce_cancel_and_unload_vram_in_visual_test_context`)
  - `apps/comfyview-gpui/src/prompt_studio/ai_composer.rs:4175-4192` (`ai_composer_controller_python_input_blur_cancels_active_run_in_visual_test_context`)
- **Source Agent**: `reviewer_t5_r7` (#2), `auditor_t5_r7` (#2), `challenger_t5_r3` (#2), `reviewer_m2_4_r3` (#1), `auditor_m2_4_r3` (#2)
- **Description**: `init_ai_composer_test_app` (lines `3983`, `4175`) triggers an initial asynchronous `refresh_ml_status` (`status` RPC) before `run_produce` is invoked. If `lora_produce` writes `started_marker` while that initial `status` RPC is still in flight, `ml_client.in_flight_count()` at lines `4005` and `4192` can transiently equal `2` instead of `1` under concurrent CPU load (both pass `8/8` when run isolated).
- **Recommended Future Action**: Drain/await completion of the initial `refresh_ml_status` RPC in `init_ai_composer_test_app` before invoking `run_produce`, or assert on an explicit `lora_produce` in-flight counter/marker rather than global `ml_client.in_flight_count() == 1`.

### `TODO-DEF-03` — Test-Only Mock `TcpListener::bind` Calls in `prompt-engine`
- **ID**: `TODO-DEF-03`
- **Severity**: `Low`
- **File / Line**: `crates/prompt-engine/src/comfy_http.rs:1137` (`spawn_mock_http_server`) and `crates/prompt-engine/src/composer.rs:997, 1251`
- **Source Agent**: `reviewer_t5_r7` (#3), `challenger_t5_r3` (#3)
- **Description**: `#[cfg(test)]` mock HTTP servers in `crates/prompt-engine` still bind via `tokio::net::TcpListener::bind("127.0.0.1:0").await` rather than `std::net::TcpListener::bind` + `set_nonblocking(true)` + `tokio::net::TcpListener::from_std`. Non-blocking unless a parallel test spawns a child process that outlives the mock listener while holding inherited socket handles.
- **Recommended Future Action**: Extract or use a small test helper wrapping `std::net::TcpListener::bind` + `set_nonblocking(true)` + `tokio::net::TcpListener::from_std` for all `#[cfg(test)]` mock listeners in `crates/prompt-engine`.

### `TODO-DEF-04` — `NasMoveDialog::execute_move` Progress Reset on `spawn_on_tokio` Failure
- **ID**: `TODO-DEF-04`
- **Severity**: `Low`
- **File / Line**: `apps/comfyview-gpui/src/views/nas_move_dialog.rs:612-728`
- **Source Agent**: `challenger_t5_r3` (#4)
- **Description**: `execute_move` sets `self.model.progress = Some(NasMoveProgress { ... })` at line `612` before calling `if let Ok(join) = self.tokio_rt.spawn_on_tokio(...)` at line `647`. There is no `else` branch for `Err(_)` (which can occur if the Tokio runtime has already shut down), leaving `self.model.progress` stuck as `Some(...)` (keeping `self.model.is_busy()` true) without notifying the user.
- **Recommended Future Action**: Add an `else` branch at `nas_move_dialog.rs:728` that clears `self.model.progress = None`, records `self.model.last_result_summary`, calls `cx.notify()`, and emits a `ShellViewAction::ShowToast { level: ToastLevel::Error, ... }` error toast.

### `TODO-DEF-05` — E2E Remaining Fixed-Sleep / File-Presence Waits & Optional Cold-Build `CARGO_BUILD_JOBS` Cap
- **ID**: `TODO-DEF-05`
- **Severity**: `Low`
- **File / Line**:
  - `tests/e2e/tier1/test_fa9_desktop_harness.py:365` (`test_t1_fa9_05`)
  - `tests/e2e/tier2/test_fa9_desktop_harness_edge.py:171, 183, 309` (`test_t2_fa9_01` parts b/c, `test_t2_fa9_03`)
  - `tests/e2e/tier2/test_fa9_desktop_harness_edge.py:464-475` (`test_t2_fa9_06`)
- **Source Agent**: `reviewer_t5_r7` (#4, #5), `challenger_t5_r3` (#5)
- **Description**:
  - `test_t1_fa9_05` breaks once `settings_file.is_file() and db_file.is_file()` without verifying DB WAL/query readiness; `test_t2_fa9_01` parts (b)/(c) (`lines 171, 183`) and `test_t2_fa9_03` (`line 309`) still use fixed `time.sleep(0.8..1.2)` before `ws.tracker.terminate(...)`. All currently pass (`126/126`), but polling DB/settings state directly (matching `test_t1_fa9_04`, `test_t2_fa2_05`, and `test_t2_fa9_01` part a) would harden them further under heavy CPU load.
  - In `test_t2_fa9_06`, a cold build inside `custom_target_test` once encountered a transient Windows `rustc 1.99.1` compiler ICE (`0xc0000374, STATUS_HEAP_CORRUPTION` in `rustc_resolve` compiling `windows-sys-0.60.2`) while another Rust build ran concurrently; immediate retry and full `run_e2e.py -v` passed cleanly.
- **Recommended Future Action**:
  1. Replace the remaining `is_file()` / `time.sleep(...)` waits in `test_t1_fa9_05`, `test_t2_fa9_01` (b/c), and `test_t2_fa9_03` with bounded `SqliteV3Oracle` / settings readiness polling (and `proc.poll()` crash checks).
  2. Optionally set a bounded `CARGO_BUILD_JOBS` in `_cargo_env` for `test_t2_fa9_06` if cold-cache `rustc` memory pressure recurs under concurrent load.

### `TODO-DEF-06` — Working-Tree Hygiene (`experiments/multicast/components.json`) & `M2.4` Script/Archival Transition
- **ID**: `TODO-DEF-06`
- **Severity**: `Low / Hygiene`
- **File / Line**: `experiments/multicast/components.json`, `tools/v3/test_v3_self_improve.py` (`TestLiveReadOnlyProducer` -> `experiments/multicast/treegen.py:108`) (`M2.4` completed `run.bat`, `build.bat`, `src-tauri/` -> `archive/src-tauri/`)
- **Source Agent**: `auditor_t5_r7` (#3, #4), `challenger_t5_r3` (#6), `worker_m2_4_archival`, `auditor_m2_4_r3` (#1.3.1)
- **Status**: `Partially Closed (M2.4)`
- **Description**: In Milestone `M2.4`, `run.bat` and `build.bat` were switched to GPUI-only (`cargo run/build --release -p comfyview-gpui --locked`) and `src-tauri/` was cleanly moved to `archive/src-tauri/` (`Cargo.toml` + `Cargo.lock` synced, `760/760` Rust tests, `126/126` E2E PASS under `COMFYVIEW_E2E_POST_M24=1`). The pre-existing 1-tag working-tree append in `experiments/multicast/components.json` (`"silver hair": "character"`) remains intentionally preserved untouched outside Phase 2 / M2.4 commits. Additionally, `tools/v3/test_v3_self_improve.py` (`TestLiveReadOnlyProducer`) calls `experiments/multicast/treegen.py:108`, which writes directly to git-tracked `experiments/multicast/components.json`, causing `OSError: [Errno 22]` on concurrent runs (verified to pass when `treegen.COMPONENTS_CACHE` is isolated to a temp file).
- **Recommended Future Action**: Keep `experiments/multicast/components.json` excluded from commits or restore/handle separately per user hygiene preference, and isolate `treegen.COMPONENTS_CACHE` to a temporary copy inside `TestLiveReadOnlyProducer` (`tools/v3/test_v3_self_improve.py`).

### `TODO-DEF-07` — CI Release Workflow, Script/Doc Polish & Dead Helper Hygiene
- **ID**: `TODO-DEF-07`
- **Severity**: `Low / Hygiene`
- **File / Line**:
  - `.github/workflows/release.yml:52, 63, 78-134`
  - `nas-feed/README.md:3-6`
  - `docs/benchmarks_phase1_tauri.md:5`
  - `docs/quantitative_evaluation_report.md:56-68, 173` (also `docs/benchmarks_phase2_gpui.md:162`)
  - `build.bat:33`, `run.bat:33` (`COMFYVIEW_NO_PAUSE`)
  - `apps/comfyview-gpui/src/views/open_folder_dialog.rs:35`, `apps/comfyview-gpui/src/views/settings_modal.rs:51`
  - `docs/moc.md`, `docs/development_guide.md`, `docs/testing_guide.md`, `docs/features_and_ux.md`, `docs/metadata_pipeline.md`
- **Source Agent**: `teamwork_explorer_m2_4_2` (#1.2.6, #1.3.5), `worker_m2_4_archival` (#1.2.9), `worker_m2_4_docs`, `challenger_m2_4_r3` (#1–3), `reviewer_m2_4_r3` (#3–4), `auditor_m2_4_r3` (#1.3.3)
- **Status**: `Open`
- **Description**:
  - `.github/workflows/release.yml` still edits `./src-tauri/tauri.conf.json` and runs `tauri-apps/tauri-action@v0` instead of packaging `apps/comfyview-gpui` (`comfyview-gpui.exe`) and `nas-feed`.
  - `nas-feed/README.md` lines 3–6 still mention historical `src-tauri/src/mobile_index.html` and `mobile_server.rs` with `--cfg feed_standalone` instead of `crates/mobile-core`.
  - `docs/benchmarks_phase1_tauri.md:5` links to `../src-tauri/examples/phase1_bench.rs` (pre-archival path; moved to `../archive/src-tauri/examples/phase1_bench.rs`).
  - `docs/quantitative_evaluation_report.md:173` (and `docs/benchmarks_phase2_gpui.md:162`) writes `1.70x lower` for active 1k Private Bytes (`183,099,392 / 107,282,432 = 1.7067x`, which rounds to `1.71x`); and `docs/quantitative_evaluation_report.md:56-68` bullet vs sub-bullet grouping differs slightly in `comfyview_audit_report.md` Section 2 (`2.3`: `4` vs `5` High; `2.5`: `3 High + 1 High/Med` vs `4 + 2` across `10` sub-bullets; `2.7`: `2` vs `3` High), while all underlying defects are 100% addressed.
  - `build.bat:33` / `run.bat:33` `if /i "%COMFYVIEW_NO_PAUSE%"=="1"` is sensitive to a trailing space when invoked as `cmd /c "set COMFYVIEW_NO_PAUSE=1 && build.bat"` (`"1 "` falls through to `pause`).
  - `apps/comfyview-gpui/src/views/open_folder_dialog.rs:35` and `apps/comfyview-gpui/src/views/settings_modal.rs:51` retain unused `render_*_placeholder()` dead compatibility helpers (0 compiler warnings).
  - Secondary reference docs `docs/moc.md`, `docs/development_guide.md`, `docs/testing_guide.md`, `docs/features_and_ux.md`, and `docs/metadata_pipeline.md` (Mar–May 2026) predate Phase 0/1/2 and remain outside the primary `R7` doc sync set (`GEMINI.md`, `docs/architecture.md`, `README.md`, `progress.md`).
- **Recommended Future Action**: Update `.github/workflows/release.yml` for GPUI (`cargo build --release -p comfyview-gpui --locked`) when cutting the next tagged GitHub Release, update `nas-feed/README.md` lines 3–6 to reference `crates/mobile-core`, update `docs/benchmarks_phase1_tauri.md:5` to `../archive/src-tauri/examples/phase1_bench.rs`, polish the `1.71x` rounding / Section 2 sub-bullet notes in `docs/quantitative_evaluation_report.md`, strip spaces or handle `"1 "` in `COMFYVIEW_NO_PAUSE` in `build.bat`/`run.bat`, remove unused `render_*_placeholder()` helpers, and archive or refresh the historical Mar–May 2026 `docs/*.md` files.
