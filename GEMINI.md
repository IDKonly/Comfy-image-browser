# ComfyView — Project Context

ComfyView is a pure Rust + Python native Windows desktop image browser and prompt analysis tool for AI art creators (ComfyUI, Automatic1111) built with GPUI (`gpui-kit 0.11.0`, Direct3D 11.1), SQLite `v3` + FTS5, and a resident PyTorch CUDA JSON-RPC worker.

## Workspace Map
- **[apps/comfyview-gpui](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/apps/comfyview-gpui)**: Primary native GPUI desktop application (4 views: `Single`, `Batch`, `Triage`, `Compare`; `Prompt Studio`; `Image Tools`; `Folder Actions`; `MasonryGrid` + `TextureLruCache`; `smol`+`tokio` bridge).
- **[crates/comfy-core](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/comfy-core)**: Shared backend (`settings.json`, OS Keychain secrets, SQLite `v3` WAL pool, scanner/watcher, PNG/JPEG/WebP metadata, SIMD+DCT `ThumbScheduler`, `file_ops`, NAS client).
- **[crates/prompt-engine](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/prompt-engine)**: Rust SSOT prompt/wildcard/taxonomy/recombine/workshop engine, ComfyUI HTTP client, and `ml_bridge.rs` (Python discovery: UI field -> `COMFYVIEW_PYTHON` -> `.venv`/`venv`/`eg2-venv` -> `python`; scripts: `COMFYVIEW_TOOLS_DIR` -> `tools/` beside exe -> source tree).
- **[crates/mobile-core](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/mobile-core)** & **[nas-feed](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/nas-feed)**: Shared Axum mobile feed server and standalone Linux/NAS binary.
- **[tools/v3](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/tools/v3)**: Resident `ml_worker.py` PyTorch JSON-RPC 2.0 daemon (idle VRAM auto-unload, Win32 Job Object cancellation); `treegen.py` and `autoloop_real.py` invoke `comfyview-gpui.exe --lexicon` (`COMFYVIEW_LEXICON_BIN` override; `COMFYVIEW_READONLY_CACHE=1` in tests).
- **Isolated**: [experiments/](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/experiments) is excluded from the default Cargo workspace.

## Key Commands
- **Run / Build (GPUI Release)**: [run.bat](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/run.bat) / [build.bat](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/build.bat) (`cargo run/build --release -p comfyview-gpui --locked`)
- **Unified Verification (`-Full` adds release build, `--poc-verify`, and full E2E suite)**: `powershell -NoProfile -ExecutionPolicy Bypass -File scripts/verify.ps1`
- **Deterministic Repo Guardrails**: `python -X utf8 scripts/check_guardrails.py`
- **Python ML Worker Tests** (from `tools/`): `python -X utf8 -m unittest v3.test_v3_self_improve`
- **Opaque-Box E2E Suite**: `python -X utf8 tests/e2e/run_e2e.py --probe-only -v` / `python -X utf8 tests/e2e/run_e2e.py -v` (subset via `--tier 1 --area FA9 --failfast`, no `--filter` flag; single test via `python -X utf8 -m unittest tests.e2e.tier1.<mod>.<Class>.<test>`)
- **Live GPUI Screenshot Capture (Win32 Direct3D 11.1)**: `python -X utf8 scripts/gpui_live_capture.py --folder <dir> --out-dir <out> --step capture:home.png`

## Windows Environment Gotchas
- **Text Search**: `rg` is not on the host PATH; use `git grep -n` rather than recursive PowerShell `Get-ChildItem -Recurse` (which stalls on build/asset trees).
- **Parallel Cargo Isolation & Ephemeral `target_*` Cleanup**: Set `CARGO_TARGET_DIR=target_<name>` when running builds alongside another app or build (`sccache` shares compilation cache via [.cargo/config.toml](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/.cargo/config.toml)); workspace Rust warnings are denied via [Cargo.toml](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/Cargo.toml). Keep only the primary `target/` directory at rest and **delete secondary test/verification directories (`target_verify/`, `target_test_e2e/`, `target_test/`, linked-worktree `target*/`) once testing completes** to avoid tens of GB of duplicate build artifacts ([scripts/verify.ps1](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/scripts/verify.ps1) and [tests/e2e/run_e2e.py](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/tests/e2e/run_e2e.py) auto-clean their own ephemeral targets on exit unless `-KeepTarget` / `--keep-target` or an explicit `CARGO_TARGET_DIR` override is passed).
- **Git Hooks & Long Paths**: Pre-commit guardrails live in [.githooks/pre-commit](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/.githooks/pre-commit) (`git config core.hooksPath .githooks`); [scripts/verify.ps1](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/scripts/verify.ps1) idempotently sets `git config core.longpaths true` to avoid Windows `MAX_PATH` failures during linked worktree cleanup.
- **Worktree Shared Target Fallback**: Inside linked git worktrees (`.git` file), [tests/e2e/lib/targets.py](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/tests/e2e/lib/targets.py) automatically falls back to built binaries under the main repository's `target_test_e2e` / `target_verify` / `target` directories when local binaries are absent.
- **Win32 Clipboard Gate**: `--poc-verify` and clipboard E2E tests (`t3_08`, `t4_06`, `t4_07`) require an unlocked Windows desktop session (checked up front by `run_e2e.py --probe-only`).
- **PowerShell 5.1 Shell**: Default command shell is Windows PowerShell 5.1 (`powershell.exe`); chain commands with `;` and `$LASTEXITCODE` checks rather than `&&` or `||`.
- **Single File-Edit per Turn**: Issue at most one `edit_file` call per target file per turn on Windows to avoid memory-mapped file lock errors (`user-mapped section open`).

## Reference Pointers
- **Code Review & Architectural Invariants**: [CODING_STANDARDS.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/CODING_STANDARDS.md), [docs/ux_guidelines.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/docs/ux_guidelines.md), [GLOSSARY.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/GLOSSARY.md)
- **Architecture, Benchmarks & Reports**: [docs/architecture.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/docs/architecture.md), [docs/quantitative_evaluation_report.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/docs/quantitative_evaluation_report.md)
- **Milestone History & Open Backlog**: [progress.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/progress.md), [docs/deferred_todo.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/docs/deferred_todo.md)
- **Agent Skills Setup**: [AGENTS.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/AGENTS.md) and [docs/agents/](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/docs/agents)
