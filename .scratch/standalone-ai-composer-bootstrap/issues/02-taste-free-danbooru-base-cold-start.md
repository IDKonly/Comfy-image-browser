# 02: Taste-free Danbooru Base Model cold-start generation and Base Suite sanitizer

**What to build:** Enable immediate out-of-the-box prompt generation on a fresh installation with an empty `%APPDATA%` using an immutable, taste-free current-generation (`MultiLoRAGPT`) Danbooru Base Suite and bundled offline `danbooru.csv` tag dictionary fallback—retaining objective drawing-defect and anatomical scene-compiler protections while removing all author personal taste splits, personal tag-dislike bans, and pre-baked preference critic weights—paired with a reproducible Base Suite sanitizer build command and `Danbooru Base (Taste-Free)` status display in the **Desktop Workspace** `Prompt Studio` **Overlay**.

**Blocked by:** 01: Prefactor read-only install isolation, executable-anchored paths, and pure-NumPy ML worker runtime

**Status:** resolved

- [x] A reproducible Base Suite builder/sanitizer produces an immutable `base_suite` (`best.pt`, `corpus.json`, `policy.json`, `active_meta.json`) from the filtered Danbooru tag pool and enforces automated assertions that `corpus.json` has zero personal `ts`, `keep`, or `fail` rows, all LoRA adapter tensors (`ts`, `keep`, `fail`) in `best.pt` are exact zeros, and `policy.json` sets `w_ts = 0.0`, `w_keep = 0.0`, `w_fail = 0.0`, `w_ml_step = 0.0`, and `novel_bonus = 0.0` with `mode = "base"`.
- [x] When `%APPDATA%` has no user-promoted `lm_lora_suite` or `tags/danbooru.csv`, both the Rust `AI Composer` service/store and the resident ML worker transparently fall back read-only to the bundled `base_suite` and bundled `danbooru.csv` so offline character, copyright, artist, and meta tag categories work immediately on first boot.
- [x] When user `keep` and `ts` corpus rows are absent (or below minimum cast diversity for `solo` or `pair`), the Multi-LoRA draft planner samples structural scene skeletons (`rating`, `stage`, target length) from neutral `danbooru_plan` rows and strips named character identity tags (`category == 4`) from step-0 prefixes whenever no explicit user `Character` lock is set.
- [x] In Base Mode, objective drawing-defect/anomaly filters and physical body/wardrobe scene-compiler constraints remain active, while hardcoded author-personal tag dislikes (such as facial or body hair rules) and pre-baked author preference critic/reranker weights are disabled (`w_ml_step = 0.0`), leaving subjective tag bans exclusively to the user's `AI Composer` ban field and synchronized `Workshop` filter rules.
- [x] Opening the `Prompt Studio` **Overlay** (`AI Composer` -> `Self-Improve` tab) on a fresh workspace displays a clear `Danbooru Base (Taste-Free)` active model badge instead of `Not loaded`.
- [x] Opaque-box `FA7` E2E tests and GPUI `VisualTestContext` tests in an isolated empty `%APPDATA%` with a read-only `base_suite` verify `Danbooru Base (Taste-Free)` status reporting, immediate offline `solo` and `pair` prompt generation, zero unrequested character leakage, absence of hardcoded author dislike bans, and zero filesystem mutations in `base_suite`.

## Comments

- Resolved in commit `0317b4b` (merged into `feat/standalone-ai-composer-bootstrap` at `e5246da`).
- Verified by `tools/v3/test_v3_self_improve.py` unit tests, `crates/prompt-engine` and GPUI `VisualTestContext` tests, `tests/e2e/tier1/test_fa7_ai_composer_ml.py` opaque-box `FA7` E2E coverage, `scripts/check_guardrails.py`, and `cargo fmt --all -- --check`.
