# ComfyView Deferred TODO (Low / Minor Tech Debt & Hygiene)

**Created**: 2026-11-30  
**Scope**: Phase 2 Tier 5 Iteration 7 gate sign-off (`sub_orch_final_gen3`)  
**Policy**: Per the Urgent User Directive (*Batch Discovery & Defer Low-Severity Issues to TODO*, `ORIGINAL_REQUEST.md`), all Critical, High, functional, build, test, and forensic integrity checks passed (`126/126` E2E, `741/741` workspace lib tests, `14/14` GPUI bin tests, `14/14` `nas-feed` tests, `299/299` Vitest, `0` TS/Rust warnings, `--poc-verify` `all_passed:true`, Forensic Integrity `CLEAN`). The verified **Low / Minor** non-blocking observations below are deferred here for post-Phase-2 cleanup so `M2.4` and the Final Quantitative Evaluation Report can proceed cleanly.

---

## Summary Index

**Backlog Status**: `7/7` Closed (`TODO-DEF-04` in `UX Guidelines Alignment`; `TODO-DEF-01`, `TODO-DEF-02`, `TODO-DEF-03`, `TODO-DEF-05`, `TODO-DEF-06`, and `TODO-DEF-07` in `Post-M2.4 Hygiene`).

| ID | Severity | File / Line | Source Agent(s) | Status | Short Summary |
|---|---|---|---|---|---|
| `TODO-DEF-01` | `Low` | `nas-feed/src/main.rs` (`bind_non_inheritable_listener`), `scripts/check_guardrails.py` | `reviewer_t5_r7`, `auditor_t5_r7`, `challenger_t5_r3` | Closed (`Post-M2.4 Hygiene`) | Aligned `nas-feed` HTTP listener with `std::net::TcpListener::bind` + `from_std` and expanded workspace guardrails |
| `TODO-DEF-02` | `Low` | `apps/comfyview-gpui/src/prompt_studio/ai_composer.rs`, `scripts/verify.ps1`, `.github/workflows/ci.yml` | `reviewer_t5_r7`, `auditor_t5_r7`, `challenger_t5_r3`, `reviewer_m2_4_r3`, `auditor_m2_4_r3` | Closed (`Post-M2.4 Hygiene`) | Drained initial `refresh_ml_status` in `init_ai_composer_test_app` and restored multi-threaded `comfyview-gpui` tests |
| `TODO-DEF-03` | `Low` | `crates/prompt-engine/src/comfy_http.rs`, `crates/prompt-engine/src/composer.rs`, `scripts/check_guardrails.py` | `reviewer_t5_r7`, `challenger_t5_r3` | Closed (`Post-M2.4 Hygiene`) | Aligned `#[cfg(test)]` mock HTTP listeners in `prompt-engine` with `std::net::TcpListener::bind` + `from_std` and guardrail checks |
| `TODO-DEF-04` | `Low` | `apps/comfyview-gpui/src/views/nas_move_dialog.rs:612-728` | `challenger_t5_r3` | Closed (`UX Guidelines Alignment`) | Reset `self.model.progress` and show an error toast if `tokio_rt.spawn_on_tokio(...)` returns `Err` |
| `TODO-DEF-05` | `Low` | `tests/e2e/lib/oracles.py`, `tests/e2e/tier1/test_fa9_desktop_harness.py`, `tests/e2e/tier2/test_fa9_desktop_harness_edge.py` | `reviewer_t5_r7`, `challenger_t5_r3` | Closed (`Post-M2.4 Hygiene`) | Replaced fixed sleeps / `is_file()` waits with shared `wait_for_gpui_ready` polling and capped `CARGO_BUILD_JOBS <= 4` in `test_t2_fa9_06` |
| `TODO-DEF-06` | `Low / Hygiene` | `experiments/multicast/components.json`, `tools/v3/test_v3_self_improve.py` | `auditor_t5_r7`, `challenger_t5_r3`, `worker_m2_4_archival`, `auditor_m2_4_r3` | Closed (`Post-M2.4 Hygiene`) | Retained and committed validated `"silver hair": "character"` entry in `experiments/multicast/components.json` alongside earlier atomic/read-only cache hardening |
| `TODO-DEF-07` | `Low / Hygiene` | `build.bat`/`run.bat`, `docs/benchmarks_phase2_gpui.md`, `docs/quantitative_evaluation_report.md`, `apps/comfyview-gpui/src/views/{dialogs,nas_move_dialog,open_folder_dialog,settings_modal}.rs` | `teamwork_explorer_m2_4_2`, `worker_m2_4_archival`, `worker_m2_4_docs`, `challenger_m2_4_r3`, `reviewer_m2_4_r3`, `auditor_m2_4_r3` | Closed (`Post-M2.4 Hygiene`) | Reconciled `1.71x` Private Bytes ratio + Section 2 note, trimmed `COMFYVIEW_NO_PAUSE` whitespace in `build.bat`/`run.bat`, and deleted all 4 unused `render_*_placeholder` helpers |

---

## Deferred Items

### `TODO-DEF-01` — `nas-feed` Socket Handle-Inheritance Consistency
- **ID**: `TODO-DEF-01`
- **Severity**: `Low`
- **Status**: `Closed (Post-M2.4 Hygiene)`
- **File / Line**: `nas-feed/src/main.rs` (`bind_non_inheritable_listener`), `scripts/check_guardrails.py`, `tests/e2e/test_harness_self.py`
- **Source Agent**: `reviewer_t5_r7` (#1), `auditor_t5_r7` (#1), `challenger_t5_r3` (#1)
- **Description**: Standalone `nas-feed` previously bound its HTTP listener via `tokio::net::TcpListener::bind(addr).await`, where `mio`'s socket creation on Windows does not atomically set `WSA_FLAG_NO_HANDLE_INHERIT`, unlike `std::net::TcpListener::bind`.
- **Resolution**:
  - Merged (`b0b9c2b`): Converted `nas-feed/src/main.rs` (`bind_non_inheritable_listener`) to `std::net::TcpListener::bind` -> `set_nonblocking(true)` -> `tokio::net::TcpListener::from_std`, matching `mobile-core` and `comfyview-gpui`.
  - Expanded `scripts/check_guardrails.py` to enforce the rule across `apps/`, `crates/`, and `nas-feed/` including `#[cfg(test)]` (both qualified and imported `TcpListener::bind`), covered by 3 new tests in `tests/e2e/test_harness_self.py` (`nas-feed` `15/15`, `--probe-only` `41/41` PASS).

### `TODO-DEF-02` — `ai_composer` Visual Test Startup `in_flight_count() == 1` Timing Sensitivity
- **ID**: `TODO-DEF-02`
- **Severity**: `Low`
- **Status**: `Closed (Post-M2.4 Hygiene)`
- **File / Line**:
  - `apps/comfyview-gpui/src/prompt_studio/ai_composer.rs` (`init_ai_composer_test_app`, `ai_composer_controller_produce_cancel_and_unload_vram_in_visual_test_context`, `ai_composer_controller_python_input_blur_cancels_active_run_in_visual_test_context`)
  - `scripts/verify.ps1`, `.github/workflows/ci.yml`
- **Source Agent**: `reviewer_t5_r7` (#2), `auditor_t5_r7` (#2), `challenger_t5_r3` (#2), `reviewer_m2_4_r3` (#1), `auditor_m2_4_r3` (#2)
- **Description**: `init_ai_composer_test_app` triggered an initial asynchronous `refresh_ml_status` (`status` RPC) before `run_produce` was invoked, allowing `ml_client.in_flight_count()` to transiently equal `2` instead of `1` under concurrent CPU load.
- **Resolution**:
  - Merged (`516f7d2`): Updated `init_ai_composer_test_app` (`apps/comfyview-gpui/src/prompt_studio/ai_composer.rs`) to drain the initial `refresh_ml_status` (`!ml_checking`) within a 10s bounded deadline before returning.
  - Removed `-- --test-threads=1` from `scripts/verify.ps1` and `.github/workflows/ci.yml`; verified multi-threaded `comfyview-gpui --lib` (`159/159` PASS) and `5/5` stress runs PASS on `ai_composer_controller_`.

### `TODO-DEF-03` — Test-Only Mock `TcpListener::bind` Calls in `prompt-engine`
- **ID**: `TODO-DEF-03`
- **Severity**: `Low`
- **Status**: `Closed (Post-M2.4 Hygiene)`
- **File / Line**: `crates/prompt-engine/src/comfy_http.rs` (`spawn_mock_http_server`), `crates/prompt-engine/src/composer.rs`, `scripts/check_guardrails.py`
- **Source Agent**: `reviewer_t5_r7` (#3), `challenger_t5_r3` (#3)
- **Description**: `#[cfg(test)]` mock HTTP servers in `crates/prompt-engine` previously bound via `tokio::net::TcpListener::bind("127.0.0.1:0").await` rather than `std::net::TcpListener::bind` + `set_nonblocking(true)` + `tokio::net::TcpListener::from_std`.
- **Resolution**:
  - Merged (`b0b9c2b`): Converted mock HTTP listeners in `crates/prompt-engine/src/comfy_http.rs` and `crates/prompt-engine/src/composer.rs` to `std::net::TcpListener::bind` -> `set_nonblocking(true)` -> `tokio::net::TcpListener::from_std`.
  - Enforced across `apps/`, `crates/`, and `nas-feed/` including `#[cfg(test)]` in `scripts/check_guardrails.py` with 3 new tests in `tests/e2e/test_harness_self.py` (`prompt-engine` `354/354`, `--probe-only` `41/41` PASS).

### `TODO-DEF-04` — `NasMoveDialog::execute_move` Progress Reset on `spawn_on_tokio` Failure
- **ID**: `TODO-DEF-04`
- **Severity**: `Low`
- **Status**: `Closed (UX Guidelines Alignment)`
- **File / Line**: `apps/comfyview-gpui/src/views/nas_move_dialog.rs:647-745`
- **Source Agent**: `challenger_t5_r3` (#4)
- **Resolution**: Handled `Err(err)` from `self.tokio_rt.spawn_on_tokio(...)` via `NasMoveModel::fail_start(err)`, clearing `progress = None`, recording `last_result_summary`, calling `cx.notify()`, and emitting an error toast.

### `TODO-DEF-05` — E2E Remaining Fixed-Sleep / File-Presence Waits & Optional Cold-Build `CARGO_BUILD_JOBS` Cap
- **ID**: `TODO-DEF-05`
- **Severity**: `Low`
- **Status**: `Closed (Post-M2.4 Hygiene)`
- **File / Line**:
  - `tests/e2e/lib/oracles.py` (`wait_for_gpui_ready`)
  - `tests/e2e/tier1/test_fa9_desktop_harness.py` (`test_t1_fa9_05`)
  - `tests/e2e/tier2/test_fa9_desktop_harness_edge.py` (`test_t2_fa9_01` parts a/b/c, `test_t2_fa9_03`, `test_t2_fa9_06`)
- **Source Agent**: `reviewer_t5_r7` (#4, #5), `challenger_t5_r3` (#5)
- **Description**: `test_t1_fa9_05` previously checked bare `is_file()` without verifying SQLite WAL/settings readiness, `test_t2_fa9_01` (parts b/c) and `test_t2_fa9_03` used fixed `time.sleep(...)` delays, and `test_t2_fa9_06` ran cold builds without a bounded `CARGO_BUILD_JOBS` cap.
- **Resolution**:
  - Merged (`e63b257`): Added shared bounded `wait_for_gpui_ready` helper in `tests/e2e/lib/oracles.py` (early crash check via `proc.poll()`, JSON settings validation, and SQLite v3 WAL verification) replacing fixed sleeps and bare `is_file()` checks in `test_t1_fa9_05`, `test_t2_fa9_01` (parts a/b/c with isolated `app_data_*` subdirs), and `test_t2_fa9_03`.
  - Updated `test_t2_fa9_06` to cap `CARGO_BUILD_JOBS <= 4` while respecting stricter caller-provided limits.

### `TODO-DEF-06` — Working-Tree Hygiene (`experiments/multicast/components.json`) & `M2.4` Script/Archival Transition
- **ID**: `TODO-DEF-06`
- **Severity**: `Low / Hygiene`
- **Status**: `Closed (Post-M2.4 Hygiene)`
- **File / Line**: `experiments/multicast/components.json`, `tools/v3/test_v3_self_improve.py`, `experiments/multicast/treegen.py` (`M2.4` completed `run.bat`, `build.bat`, `src-tauri/` -> `archive/src-tauri/`)
- **Source Agent**: `auditor_t5_r7` (#3, #4), `challenger_t5_r3` (#6), `worker_m2_4_archival`, `auditor_m2_4_r3` (#1.3.1)
- **Description**: Milestone `M2.4` switched `run.bat`/`build.bat` to GPUI-only and archived `src-tauri/`, and Post-M2.4 Cleanup moved `treegen.py` onto `comfyview-gpui --lexicon` with atomic writes and `COMFYVIEW_READONLY_CACHE=1` in `test_v3_self_improve.py` (eliminating `Errno 22`), leaving only the validated `"silver hair": "character"` cache append uncommitted in `experiments/multicast/components.json`.
- **Resolution**:
  - Merged (`306b3ba`): Retained and committed the validated `"silver hair": "character"` entry in `experiments/multicast/components.json`.
  - Verified `v3.test_v3_self_improve` `40/40` PASS with unchanged cache SHA-256.

### `TODO-DEF-07` — CI Release Workflow, Script/Doc Polish & Dead Helper Hygiene
- **ID**: `TODO-DEF-07`
- **Severity**: `Low / Hygiene`
- **Status**: `Closed (Post-M2.4 Hygiene)`
- **File / Line**:
  - `.github/workflows/ci.yml`, `.github/workflows/release.yml`
  - `nas-feed/README.md`, `docs/benchmarks_phase1_tauri.md`, `docs/benchmarks_phase2_gpui.md`, `docs/quantitative_evaluation_report.md`
  - `build.bat`, `run.bat` (`COMFYVIEW_NO_PAUSE`)
  - `apps/comfyview-gpui/src/views/{dialogs.rs, nas_move_dialog.rs, open_folder_dialog.rs, settings_modal.rs}`
- **Source Agent**: `teamwork_explorer_m2_4_2` (#1.2.6, #1.3.5), `worker_m2_4_archival` (#1.2.9), `worker_m2_4_docs`, `challenger_m2_4_r3` (#1–3), `reviewer_m2_4_r3` (#3–4), `auditor_m2_4_r3` (#1.3.3)
- **Closed in Post-M2.4 Retro**:
  - Replaced `.github/workflows/release.yml` with GPUI (`comfyview-gpui`) + `nas-feed` packaging and added `.github/workflows/ci.yml` + `scripts/check_guardrails.py`.
  - Updated `nas-feed/README.md` lines 3–6 to reference `crates/mobile-core`.
  - Fixed `docs/benchmarks_phase1_tauri.md:5` link to `../archive/src-tauri/examples/phase1_bench.rs`.
  - Archived 28 pre-GPUI docs (including `docs/moc.md`, `development_guide.md`, `testing_guide.md`, `features_and_ux.md`, `metadata_pipeline.md`) into `docs/archive/pre_gpui/`.
- **Resolution (Post-M2.4 Hygiene)**:
  - Merged (`306b3ba`): Reconciled active 1k Private Bytes ratio to `1.71x` in `docs/benchmarks_phase2_gpui.md` and `docs/quantitative_evaluation_report.md`, and added the Section 2 grouping/memory aggregation note.
  - Merged (`e63b257`): Normalized whitespace on `COMFYVIEW_NO_PAUSE` in `build.bat` and `run.bat` (verified by `test_t2_fa9_07_launcher_batch_scripts_trim_no_pause_trailing_whitespace`).
  - Merged (`306b3ba`): Deleted all 4 unused `render_*_placeholder` helpers (`dialogs.rs`, `nas_move_dialog.rs`, `open_folder_dialog.rs`, `settings_modal.rs`) with `0` warnings and zero `ADR-0001` changes.
