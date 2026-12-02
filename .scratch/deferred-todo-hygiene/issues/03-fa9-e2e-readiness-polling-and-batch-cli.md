# 03: Event-driven FA9 E2E readiness polling, bounded cold build, and batch CLI whitespace tolerance

**What to build:** Replace fixed wall-clock sleeps and bare file-presence waits in FA9 Tier 1 and Tier 2 **Desktop Workspace** launch tests with a shared bounded readiness poller verifying early crash detection, valid `settings.json` content, and SQLite `v3` WAL readiness; cap `CARGO_BUILD_JOBS` in the cold-compile FA9 E2E check (`TODO-DEF-05`); and normalize whitespace around `COMFYVIEW_NO_PAUSE` in `build.bat` and `run.bat` so `"1 "` reliably suppresses interactive pauses (`TODO-DEF-07` Batch CLI).

**Blocked by:** None (can start immediately)

**Status:** resolved

- [x] Shared `wait_for_gpui_ready` helper in `tests/e2e/lib/oracles.py` checks premature process exit (`proc.poll()`), valid JSON settings + predicate, SQLite `v3` WAL mode / image count, and emits actionable timeout diagnostics.
- [x] `test_t1_fa9_05`, `test_t2_fa9_01` (parts a/b/c with isolated `COMFYVIEW_APP_DATA_DIR` for b/c), and `test_t2_fa9_03` use `wait_for_gpui_ready` with zero fixed `time.sleep` or bare `is_file()` readiness waits.
- [x] `test_t2_fa9_06` caps `CARGO_BUILD_JOBS` at `<= 4` while respecting any stricter caller-provided positive limit.
- [x] `build.bat` and `run.bat` suppress `pause` when `COMFYVIEW_NO_PAUSE` is `"1 "` (trailing whitespace) while preserving interactive pause for unset or non-`"1"` values, verified by a non-interactive FA9 E2E test.
- [x] `python -X utf8 tests/e2e/run_e2e.py --area FA9 -v` and `python -X utf8 scripts/check_guardrails.py` pass 100%.

## Comments

- Merged via `e63b257e` (`ticket/def-03-fa9-polling-batch-cli`) and refined via `1208d636` (`ticket/def-review-fix`: fail-fast on premature `rc==0` exit + `TestOracles.test_wait_for_gpui_ready_handles_zero_exit` + deduplicated batch pause cases). Verified Red -> Green on `build.bat`/`run.bat` and FA9 suite.
