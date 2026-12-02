# ComfyView Coding Standards (Review Reference)

Consult this document during code review or when modifying concurrency, SQLite, Win32, file operations, or GPUI rendering boundaries. Deterministic checks (compiler warnings, active doc links, Python AST, Rust stubs, runtime `tokio::net::TcpListener::bind` bans) are enforced mechanically by `[workspace.lints.rust]` and `scripts/check_guardrails.py`.

## 1. Concurrency & Runtime Boundaries
- **Non-Blocking GPUI Foreground (`smol`)**: Keep UI event handlers and `render()` free of blocking disk I/O, metadata parsing, HTTP requests, and ML RPC calls. Offload CPU-bound work via `Rayon` (`crates/comfy-core`, `crates/prompt-engine`) and async I/O or Axum servers via `AppTokioRuntime` (`apps/comfyview-gpui/src/tokio_bridge.rs`).
- **SQLite `v3` Lock Discipline**: Run read queries through `DbState::read(|db| ...)` (dedicated WAL reader pool). Acquire the writer lock only for mutations, and release all DB locks before calling filesystem operations (`exists`, `rename`, `canonicalize`, or network UNC checks).
- **Generation Cancellation**: Guard async folder scans and watcher refreshes with monotonic generation tokens (`scan_gen`) so stale results from a previous directory never overwrite current view state.

## 2. Windows Process, Socket & Temp Hygiene
- **Socket Handle Inheritance (`WSA_FLAG_NO_HANDLE_INHERIT`)**: Bind local TCP listeners via `std::net::TcpListener::bind` -> `set_nonblocking(true)` -> `tokio::net::TcpListener::from_std` (matching `crates/mobile-core/src/server.rs` and `apps/comfyview-gpui/src/tokio_bridge.rs`) so child processes do not inherit listening sockets on Windows.
- **Resident ML Lifecycle**: Keep PyTorch CUDA operations inside the single resident `tools/v3/ml_worker.py` JSON-RPC 2.0 daemon managed by `crates/prompt-engine/src/ml_bridge.rs` with idle VRAM auto-unload, `from_utf8_lossy` stderr streaming, and Win32 Job Object (`KILL_ON_JOB_CLOSE`) instant cancellation. Never hard-clamp cold `status()` below the configured request timeout.
- **Panic-Safe Temp Cleanup**: Wrap temporary directories created by benchmarks, harnesses, or integration helpers in RAII `Drop` guards (`TempDirGuard` / `tempfile::TempDir`) so panics leave zero temp directories behind.

## 3. File Operations, Paths & Secrets
- **Partial-Failure-Safe Undo**: Route every `Keep` / `Trash` / `Undo` batch move through `crates/comfy-core/src/file_ops.rs` returning `MoveBatchResult { moved, failed }`, and record only `moved` entries on `UndoStack` (`apps/comfyview-gpui/src/app_state.rs`, max 50 entries). Move into relative `_Keep`/`_Trash` directories after `validate_path`; require explicit confirmation before permanent deletion.
- **UTF-8 & Windows Path Normalization**: Normalize all stored paths with `normalize_path` (`\` -> `/`, preserving `C:/` and UNC `//server/share` roots) and reject Windows device-namespace paths (`\??\`, `\Device\`, `\DosDevices\`). Exclude `_Trash` and `_Keep` from recursive automated moves (`auto_classify`, `plan_nsfw_moves`).
- **Unified Storage & Secrets**: Persist user settings and filter presets atomically in `app_data_dir()/settings.json` (`SettingsStore`), write logs to `app_data_dir()/app.log`, and store credentials exclusively in OS Keychain (`SecretStore`, `com.comfyview.app`).

## 4. GPUI UI & Virtualization
- **Virtualization Without Arbitrary Truncation**: Render image grids with `MasonryLayout` + `MasonryGrid` (`apps/comfyview-gpui/src/elements/masonry_grid.rs`) and long tag lists with `TagPickerGrid` (`apps/comfyview-gpui/src/elements/tag_picker_grid.rs`). Decode thumbnails through `ThumbScheduler::request_rgba` straight into zero-copy BGRA `Arc<RenderImage>` cached in bounded `TextureLruCache`.
- **Design Tokens & Dual-Surface UX**: Use shared WCAG AA-checked tokens from `apps/comfyview-gpui/src/theme.rs` (`SOLID_*`, `TINT_*`, `TEXT_*`, `ACCENT_*`) and `gpui-kit` primitives for standard panels, controls, and dialogs; follow [docs/ux_guidelines.md](./docs/ux_guidelines.md) and [ADR-0001](./docs/adr/0001-dual-surface-density-and-units.md) for hit-target hierarchy, button variants, contextual empty states, and undo toasts. Reserve raw `rgb`/`rgba` quads for custom canvas overlays (`batch_crop_canvas.rs`, `compare_pane.rs`).

## 5. Metadata & Media Compatibility
- Support ComfyUI JSON chunks, A1111 text chunks (pre- and post-IDAT), JPEG EXIF, and WebP EXIF (`UserComment` + bounds-checked fallback) with valid UTF-8 handling across Windows Unicode paths.
