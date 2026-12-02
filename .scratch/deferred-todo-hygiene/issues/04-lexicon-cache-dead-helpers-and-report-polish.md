# 04: Experimental lexicon cache commit, dead placeholder helper removal, and report reconciliation

**What to build:** Retain and commit the validated `"silver hair": "character"` entry in the experimental multicast lexicon cache (`TODO-DEF-06` remainder), remove all four unreferenced `render_*_placeholder` functions from **Overlay** and **Confirmation Dialog** UI modules without modifying any `ADR-0001` **Desktop Workspace** or **Mobile Feed** sizing/density rules, and reconcile the active 1,000-image Private Bytes ratio (`1.70x` -> `1.71x`) and Section 2 sub-bullet/memory grouping note across the Phase 2 benchmark and quantitative evaluation reports (`TODO-DEF-07` UI & Docs).

**Blocked by:** None (can start immediately)

**Status:** resolved

- [x] `experiments/multicast/components.json` contains the validated `"silver hair": "character"` addition (valid JSON, no unintended diffs) and `python -X utf8 -m unittest v3.test_v3_self_improve` passes without dirtying the cache.
- [x] `render_dialogs_placeholder`, `render_nas_move_dialog_placeholder`, `render_open_folder_dialog_placeholder`, and `render_settings_modal_placeholder` are removed with zero remaining references, zero compiler warnings (`cargo check --workspace --locked --all-targets`), and zero changes to live `ADR-0001` layout/density/units.
- [x] Both `docs/benchmarks_phase2_gpui.md` and `docs/quantitative_evaluation_report.md` report `1.71x` for active 1k Private Bytes, and Section 2 of `docs/quantitative_evaluation_report.md` includes the clarifying sub-bullet and memory process-tree grouping note.
- [x] `python -X utf8 scripts/check_guardrails.py` passes cleanly.

## Comments

- Merged via `306b3ba8` (`ticket/def-04-lexicon-ui-docs`). Verified exact 1-key JSON diff (`'silver hair': 'character'`), `40/40` Python `v3.test_v3_self_improve` PASS with unchanged cache SHA-256, `0` warnings across `--workspace --all-targets`, and guardrails PASS.
