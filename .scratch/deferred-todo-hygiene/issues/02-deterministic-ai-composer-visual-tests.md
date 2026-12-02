# 02: Deterministic AI Composer visual tests and multi-threaded GPUI suite

**What to build:** Eliminate the startup `refresh_ml_status` timing race in `AI Composer` **Overlay** visual tests (`TODO-DEF-02`) by deterministically settling initial asynchronous ML status checks before generation cancellation assertions execute, then remove the single-thread test serialization workaround (`-- --test-threads=1`) from local verification and CI workflows so the **Desktop Workspace** library test suite runs multi-threaded by default.

**Blocked by:** None (can start immediately)

**Status:** ready-for-agent

- [ ] `init_ai_composer_test_app` deterministically drains initial `refresh_ml_status` completion (`!ml_checking`) within a bounded timeout before returning control to visual tests.
- [ ] `-- --test-threads=1` is removed from `scripts/verify.ps1` and `.github/workflows/ci.yml` for `comfyview-gpui --lib`.
- [ ] Full multi-threaded `cargo test -p comfyview-gpui --locked --lib` passes cleanly, and a 5-iteration multi-threaded stress pass of `ai_composer_controller_` tests achieves 5/5 passes with zero flakes.
- [ ] Production `AI Composer` cancellation, blur, and idle VRAM unload behavior remains unchanged.
