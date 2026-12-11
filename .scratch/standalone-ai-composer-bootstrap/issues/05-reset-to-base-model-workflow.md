# 05: Reset to Base Model workflow with VRAM-safe backup snapshot and Confirmation Dialog

**What to build:** Allow creators who have promoted a personalized Multi-LoRA suite to reset `AI Composer` back to the pure taste-free Danbooru Base Model at any time via a `Reset to Base` action in the `Prompt Studio` **Overlay** guarded by an `ADR-0001`-compliant blocking **Confirmation Dialog**—unloading resident GPU VRAM first, archiving the user's active personalized suite and user critic checkpoints into a recoverable `prev_before_reset_*` snapshot in `%APPDATA%`, and immediately restoring Base Mode generation while preserving 1-click snapshot rollback.

**Blocked by:** 04: Self-contained user curation (Keep / Trash / Pass) to cold-start LoRA retraining

**Status:** resolved

- [x] `AI Composer` exposes a `reset_to_base` service operation that unloads active resident ML worker VRAM (`unload_vram`) before touching any checkpoint files on disk.
- [x] `reset_to_base` atomically backs up all active user suite artifacts (`best.pt`, `corpus.json`, `lora_*.pt`, `policy.json`, `active_meta.json`) and any user-promoted `kb` critic/reranker checkpoints into a unique `prev_before_reset_*` snapshot directory inside `%APPDATA%`, removes the active user override files so suite resolution reverts immediately to the immutable `base_suite`, and records a `reset_to_base` entry in `retrain_history`.
- [x] In the **Desktop Workspace** `Prompt Studio` **Overlay** (`AI Composer` -> `Self-Improve` tab), a `Reset to Base` button is enabled whenever a personalized user suite is active (and disabled in pure Base Mode or while GPU inference/retraining is in flight) and opens a blocking **Confirmation Dialog** adhering to `ADR-0001` (`>= 28–32px` footer button height and `>= 8px` gap around destructive controls).
- [x] Dismissing or cancelling the **Confirmation Dialog** leaves the active personalized suite, resident worker state, and history untouched; confirming executes `reset_to_base`, transitions the active model badge back to `Danbooru Base (Taste-Free)`, and lists the newly created `prev_before_reset_*` backup in the Snapshots selector so an accidental reset can still be rolled back in one click.
- [x] Opaque-box `FA7` E2E tests and GPUI `VisualTestContext` tests verify VRAM unload ordering prior to file removal, cancel no-op safety, restoration of taste-free Base Mode status and generation after reset, and successful 1-click rollback from `prev_before_reset_*` back to the personalized suite.

## Comments

- **2026-12-11 (Resolved):** Implemented on branch `feat/standalone-ai-composer-bootstrap-05` (`7944583`, including `prompt-engine` / GPUI `VisualTestContext` tests, `tools/v3/test_v3_self_improve.py`, and opaque-box `FA7` E2E tests in `tests/e2e/tier1/test_fa7_ai_composer_ml.py`) and merged cleanly with `--no-ff` into `feat/standalone-ai-composer-bootstrap` (`196fb19`, 0 conflicts). Verified on the integration branch with `python -X utf8 scripts/check_guardrails.py` (all 5 guardrails passed: `markdown-links`, `rust-stubs-and-sockets`, `gpui-lease-hazards`, `python-ast`, `entry-configs`) and `cargo fmt --all -- --check` (0 diffs).
