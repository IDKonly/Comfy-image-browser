# ComfyView Before-vs-After Quantitative Evaluation Report (R7 Final Deliverable)

**Date:** 2026-11-30  
**Scope:** Requirements `R1`–`R7` across Phase 0 (`M0`), Phase 1 (`M1.1`–`M1.4`), Phase 2 (`M2.0`–`M2.3`), Opaque-Box E2E Suite + Tier 5 Adversarial Hardening, and Milestone `M2.4` (Release Benchmarks, GPUI Script Switch, `src-tauri` Archival, Documentation Sync).  
**Primary Evidence Sources:**
- Before Baseline: [comfyview_audit_report.md](file:///C:/Users/kill9/.gemini/antigravity/brain/e40f7826-6150-4ede-90af-2c8c212dd243/comfyview_audit_report.md)
- Phase 1 Tauri Baseline: [docs/benchmarks_phase1_tauri.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/docs/benchmarks_phase1_tauri.md)
- Phase 2 GPUI Release Benchmarks: [docs/benchmarks_phase2_gpui.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/docs/benchmarks_phase2_gpui.md)
- Post-Archival Verification (`M2.4` Step 3): `worker_m2_4_archival/handoff.md`
- Deferred Low/Minor Tracker: [docs/deferred_todo.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/docs/deferred_todo.md)

---

## 1. Executive Summary

ComfyView has completed its two-phase hybrid modernization and native GPUI re-implementation from initial audit baseline through post-archival final verification:

- **Phase 0 (`M0`, `f1856fa`)**: Isolated experimental code (`Preference Lab`, `lab_cli`, 20 legacy `src-tauri/src/*.py` scripts, `autoloop`, `multicast`) into [experiments/](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/experiments), removed deprecated `Twitter (X)` and `Generator`, fixed `vite.config.ts` port/exclusion hangs, and established the root Cargo Workspace ([Cargo.toml](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/Cargo.toml)).
- **Phase 1 (`M1.1`–`M1.4`, `99f20d8`..`487762e`)**: Built shared domain crates ([crates/comfy-core](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/comfy-core), [crates/prompt-engine](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/prompt-engine), [crates/mobile-core](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/mobile-core)), SQLite `v3` + FTS5, single atomic `settings.json` + Keychain migration, resident `tools/v3/ml_worker.py` JSON-RPC daemon with Win32 Job Object cancellation and idle VRAM auto-unload, `nas-feed` security/server hardening, minimal React hotfixes (`86fa498`), and captured Phase 1 `--release` benchmarks (`487762e`).
- **Phase 2 (`M2.0`–`M2.3`, `44f70c9`..`da90622`)**: Validated all 5 GPUI Windows PoC gates (`--poc-verify` `5/5`) and implemented [apps/comfyview-gpui](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/apps/comfyview-gpui) (`gpui-kit 0.11.0`, Direct3D 11.1) with zero-copy `RenderImage` GPU texture LRU, 4 flattened top-level views (`Single`, `Batch`, `Triage`, `Compare`), `Prompt Studio`, `Image Tools`, confirmation-guarded `Folder Actions`, `smol`+`tokio` runtime bridge, and native dialogs.
- **E2E Suite & Tier 5 Hardening (`da69b12`, `3e95dc4`, `badf96e`)**: Passed `126/126` independent opaque-box E2E tests (Tiers 1–4) + `38/38` harness self-tests and closed `12` white-box Tier 5 adversarial concurrency/security/path findings.
- **Milestone `M2.4` (Release Benchmarks, Archival & Docs)**: Executed full `--release` Phase 2 GPUI vs Phase 1 Tauri benchmarks (`phase2_bench.rs` + live `EnumWindows`/`GetProcessMemoryInfo`), switched [run.bat](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/run.bat) and [build.bat](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/build.bat) to GPUI-only, archived `src-tauri/` (`8a733b4`, subsequently retired to git history alongside legacy React/Node in the pure Rust+Python cleanup), synchronized `Cargo.toml`/`Cargo.lock` and repository docs, and verified **`761/761` Rust tests (`0` warnings)** (`766/766` after migrating 4 UI edge-case tests + `--lexicon` CLI test to native `comfyview-gpui`), **`40/40` Python v3 tests**, **`5/5` `--poc-verify`**, and **`126/126` E2E**.

### Headline Before/Phase-1 vs Phase-2 GPUI Gains
| Dimension | Phase 1 Tauri Baseline | Phase 2 GPUI Native | Measured Improvement |
|---|---:|---:|---|
| **Cold Startup (Visible `HWND`)** | `1,459.29 ms` | **`263.11 ms`** (empty) / **`695.88 ms`** (w/ 1k scan) | **`5.55x` faster** (`-82.0%`) / **`2.10x` faster** |
| **Live Process Count** | `7` (`comfy-view.exe` + `6` `msedgewebview2.exe`) | **`1`** (`comfyview-gpui.exe`) | **`-85.7%` processes** |
| **Live Memory Working Set (RSS)** | `361.82 MiB` | **`78.39 MiB`** (empty) / **`101.34 MiB`** (w/ 1k scan) | **`4.62x` lower** (`-78.3%`) / **`3.57x` lower** |
| **Cold Thumbnail Batch (`200` imgs)** | `672.01 ms` (`297.61 thumbs/sec`) | **`245.74 ms`** (**`813.87 thumbs/sec`**) | **`2.73x` throughput** |
| **Warm Thumbnail Hit (`p50`)** | `178 µs` (`request_file` + `fs::read`) | **`18.5 ns`** (`TextureLruCache::get`) | **`~9,622x` faster** |
| **Disk Thumbnail Cache Writes** | `200` files (`~31,098` B avg) | **`0` files written** (`.jpg`/`.part`) | **`100%` disk I/O eliminated** |
| **IPC JSON Payload (10k Scan / Follow)** | `1,782,200` B / `1,128,241` B | **`0` bytes** (in-process `Arc` DTO) | **`100%` IPC serialization eliminated** |
| **Compare Auto-Pair (`500 vs 10k` `p50`)** | `137.140 ms` | **`106.932 ms`** | **`-22.0%` latency** |
| **Cold `suggest_tags` (`10k`)** | `181.133 ms` | **`73.692 ms`** | **`-59.3%` latency** |

---

## 2. Resolved Audit Issues Statistics

Rather than inflating counts by splitting compound sentences arbitrarily, this accounting reports the exact structure of [comfyview_audit_report.md](file:///C:/Users/kill9/.gemini/antigravity/brain/e40f7826-6150-4ede-90af-2c8c212dd243/comfyview_audit_report.md) alongside its Section 5 Transparency Log, Tier 1–5 hardening, and [docs/deferred_todo.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/docs/deferred_todo.md).

### 2.1 Audit Report Section 1 — Baseline & IPC Audit (`9` Items)
| # | Baseline Audit Item | Disposition | Resolution / Evidence |
|---|---|---|---|
| 1 | `vite.config.ts` ports `1420`/`1421` & missing `test.exclude` | **Resolved** | Fixed in `M0` (`f1856fa`), enforced by `test_t2_fa9_05` & `test_t4_08` |
| 2 | `ConverterPanel.tsx` direct `invoke` bypass | **Resolved** | Fixed in `M1.4-React` (`86fa498`); eliminated in GPUI `converter.rs` |
| 3 | 4-way split config (`localStorage` + `.settings.json` + Keychain + `.txt`) | **Resolved** | Unified `app_data_dir()/settings.json` + Keychain + 1-time migration (`99f20d8`, `487762e`) |
| 4 | JS/Rust tag rule duplication (`wildcardPipeline.ts`, `tagReach.ts`) | **Resolved** | Rust SSOT in `crates/prompt-engine` (`671cbd5`, `487762e`, `ce5c451`) |
| 5 | `tailwind.config.js` missing `tailwindcss-animate`/`scrollbar`/`scale-98` | **Superseded by GPUI** | Legacy React `src/` cosmetic only (`tailwind.config.js:46`); GPUI uses native `theme.rs` |
| 6 | CWD relative `"app.log"` (`lib.rs`) | **Resolved** | Moved to `app_data_dir()/app.log` (`99f20d8`, `logging.rs`) |
| 7 | `brute_force_search` 4KB truncation (`metadata.rs:1079`) | **Mitigated / Salvage Fallback Retained** | `read_metadata_verified` never calls `brute_force_search`; normal PNG/JPEG/WebP parsers bypass it (`crates/comfy-core/src/metadata.rs:119-122, 1079`) |
| 8 | `docs/architecture.md` stale `react-window` drift | **Resolved** | Updated in `M2.4` to Cargo workspace + GPUI native architecture |
| 9 | `tauriMock.ts` 51 `null` commands & 7 unused `src-tauri` commands | **Resolved / Archived** | `tauriMock.ts` fixed in `86fa498`; IPC removed in GPUI & `src-tauri` archived (`archive/src-tauri/`) |

### 2.2 Audit Report Sections 2.1–2.7 — Grouped Defect Breakdown (`48` Grouped Entries)
Every defect group in Sections 2.1–2.7 of `comfyview_audit_report.md` is resolved, removed (deprecated `Twitter`/`Generator`), or isolated (`Preference Lab` / legacy `.py` scripts) as follows:

| Audit Section | Critical Groups | High Groups | High/Medium Groups | Medium / Low Groups | Total Groups | Resolution Summary |
|---|---:|---:|---:|---:|---:|---|
| **2.1 App Shell / State / Sync / `tauriMock.ts`** | `1` | `6` | `0` | `1` | **`8`** | Resolved in `86fa498`, `c90fe9a`, `487762e`, `053df39`, `badf96e` (`scan_gen`, `UndoStack`, `EscapeLayerStack`, `ime.rs`) |
| **2.2 Viewer / Grid / Thumbnails** | `0` | `2` | `0` | `1` | **`3`** | Resolved in `86fa498`, `020b9ef`, `44f70c9`, `845817c` (`ThumbScheduler`, `MasonryGrid`, `ZoomPan`, GPU LRU) |
| **2.3 Compare / BatchCrop / Dialogs** | `1` | `5` | `0` | `1` | **`7`** | Resolved in `86fa498`, `487762e`, `845817c`, `053df39`, `ce5c451`, `badf96e` (`BatchCropCanvas`, `ComparePane`, `SettingsModal`, `OpenFolderDialog`, `NasMoveDialog`) |
| **2.4 Toolkit / WildcardTools / TagClassifier** | `3` | `5` | `0` | `1` | **`9`** | `GeneratorPanel` removed (`f1856fa`), `Pipeline` absorbed (`671cbd5`), remaining fixed in `86fa498`, `487762e`, `ce5c451` |
| **2.5 Core Rust Backend** | `0` | `4` | `2` | `0` | **`6`** | `twitter.rs` removed (`f1856fa`), async/blocking + SQLite `v3` + paths/watcher/metadata/thumbs/file_ops fixed in `99f20d8`, `020b9ef`, `c90fe9a`, `badf96e` |
| **2.6 Wildcard/Recombine · Mobile · PrefLab** | `0` | `6` | `1` | `2` | **`9`** | Wildcard (`671cbd5`), `mobile-core`/`nas-feed` (`7791df6`), `mobile_index.html` (`424372b`), `Preference Lab` isolated to `experiments/preference-lab/` (`f1856fa`) |
| **2.7 Python V3 Bridge & `.py` Scripts** | `2` | `3` | `0` | `1` | **`6`** | Non-ML migrated to `prompt-engine` (`671cbd5`), 20 `.py` isolated (`f1856fa`), `ml_worker.py` + `jobs.py` + Win32 Job Object fixed (`132f248`, `671cbd5`, `487762e`, `ce5c451`) |
| **Total Section 2 Groups** | **`7`** | **`31`** | **`3`** | **`7`** | **`48`** | **48 / 48 defect groups addressed** (0 Critical, 0 High, 0 Medium unaddressed) |

*(Note: Section 3.1 JS/Rust algorithmic bottlenecks and Section 3.2 ROI offload items — SQLite `image_raw` split, `image_tags` + FTS5, `select_nth_unstable`, Compare/Recombine $O(N^2)$ pruning, `fast_image_resize` SIMD + JPEG DCT, `refillAbove`, Rust `run_workshop_batch`/`compute_reach`/`comfy_http`, single `ThumbScheduler`, and resident `ml_worker.py` — were all implemented in `M1.1`–`M2.2`.)*

> **Grouping & Metric Aggregation Note:**
> - **Section 2.2 Sub-Bullet Grouping:** The `48` grouped entries across Sections 2.1–2.7 count leaf audit defect sub-bullets directly from `comfyview_audit_report.md`, expanding compound bullets in Sections `2.3`, `2.5`, and `2.7` whose underlying defects are all 100% addressed.
> - **Memory Sub-Bullet Process-Tree Aggregation:** Headline (Section 1) and Section 3.6 memory metrics (`WorkingSetSize` / `PrivateUsage`) aggregate the entire process tree—summing `comfy-view.exe` plus its `6` `msedgewebview2.exe` child processes for Phase 1 Tauri against single-process `comfyview-gpui.exe` for Phase 2 GPUI.

### 2.3 Audit Report Section 5 Transparency Log (`9` Items)
| # | Original Claim | Audit Verdict | Post-Completion Accounting |
|---|---|---|---|
| 1 | `tauriInvokeMock` missing `classifyRegistersCommand` (`#12`) | **Rejected** | Not called (`TagClassifier.tsx` checks `isTauri` first) |
| 2 | `v3gen.rs` `run_python_json` stdout/stderr deadlock (`#13`) | **Rejected → Corrected** | Real bug (non-UTF-8 `map_while` truncation & read errors) fixed in `ml_bridge.rs` (`from_utf8_lossy`) |
| 3 | `tools/v3/jobs.py` leaves `'running'` after retries (`#13`) | **Corrected** | Fixed in `132f248` (adds explicit `'failed'` terminal state instead of looping `'pending'`) |
| 4 | `ComparePane` missing `img.complete` causes `showOriginal` flicker (`#11`) | **Downgraded** | Valid sub-parts (`scale<=1` release & 1-frame reset) fixed in `86fa498` + GPUI `845817c` |
| 5 | Individual Pane `X` keeps `comparePairing` (`#11`) | **Scope-Limited** | Fixed for A/B slots in `86fa498` + GPUI `053df39` |
| 6 | `SettingsModal` always-mounted rerender cost (`#11`) | **Downgraded** | GPUI renders `SettingsModal` conditionally |
| 7 | `Thumbnail` prefetch failure spinner & `±2` double decode (`#14`) | **Downgraded / Corrected** | Defensive fix in `86fa498`; replaced by single GPU `TextureLruCache` in GPUI |
| 8 | `clear_database` lock blocks all reads (`#10`) | **Refined** | `DbState::read` connection pool + `auto_vacuum = INCREMENTAL` + `wal_checkpoint(TRUNCATE)` (`99f20d8`) |
| 9 | `mobile_server` allows `*.ts.net` & global auth lock (`#17`) | **Downgraded / Contextualized** | `*.ts.net` intentional for Tailscale Serve; per-IP rate buckets + `try_auth` fixed in `7791df6` |

### 2.4 Final E2E + Tier 5 Adversarial Hardening & Deferred Low/Minor Items
- **Tier 1–4 E2E Hardening (`3e95dc4`)**: Hardened `//?/UNC` normalization, trailing PNG chunks, WebP/JPEG EXIF bounds, atomic settings write lock, device-namespace path guards (`\??\`/`\Device\`/`\DosDevices\`), concurrent mobile server port bind race, Win32 clipboard retry/diagnostics, `ViewMode::Compare` persistence, and `splitPromptTags` adjacent `<lora:...>` + `<3` handling (`126/126` E2E PASS).
- **Tier 5 White-Box Adversarial Hardening (`badf96e`)**: Closed **12** targeted concurrency/security/functional defects (`auto_classify` / `plan_nsfw_moves` recursive `_Trash`/`_Keep` exclusion, offline UNC `canonicalize` mutex stall + `is_device_namespace_path` + `WSA_FLAG_NO_HANDLE_INHERIT`, `scan_gen` watcher race & `WATCHER_HOSTS` active slot swap, `ai_composer` unified busy guards & `python_input` blur cancel, `selectable_text` `seq_before` retry refresh, `normalize_path("//?/UNC")`, `nas_move_dialog` `root_select` listener, `nas-feed` sub-second `(mtime_secs, mtime_nanos, size)`, `tokio_bridge` `port_closed` shutdown race, `folder_browser` non-blocking timing, `tagReach.ts` content key/array guard, and E2E polling isolation).
- **Deferred Non-Blocking Low/Minor Items ([docs/deferred_todo.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/docs/deferred_todo.md))**: All **`7/7`** non-blocking Low / Hygiene items (`TODO-DEF-01`..`TODO-DEF-07`) are now **Closed** (`TODO-DEF-04` closed in UX Guidelines Alignment; remaining 6 items — `TODO-DEF-01`, `TODO-DEF-02`, `TODO-DEF-03`, `TODO-DEF-05`, `TODO-DEF-06`, and `TODO-DEF-07` — closed in Post-M2.4 Hygiene).

---

## 3. Three-Way Quantitative Comparison (`Before Baseline` vs `Phase 1 Tauri` vs `Phase 2 GPUI`)

### Test Environment & Deterministic Synthetic Dataset
- **Host**: Windows 11 Pro (`10.0.26300`), Intel Core i5-13600KF (6C / 12T), `31.84 GiB` RAM, NVIDIA GeForce RTX 4070 Ti (`12,282 MiB` VRAM, Driver `610.88`, Direct3D 11.1), `170 Hz` display (`5.88 ms/frame` DWM VSync).
- **Toolchains**: `rustc 1.99.1` / `cargo 1.99.1`, Node `v24.15.0` (Vite `5.4.21`, Vitest `2.0.0`), Python `3.12.3` + PyTorch `2.5.1+cu121`.
- **Dataset (`seed = 20261129`)**: Identical synthetic SDXL corpus (`35%` ComfyUI PNG, `35%` A1111 PNG, `20%` JPEG, `10%` lossless VP8L WebP across 10 subdirs including `한글_세트`): `dataset_1k` = `1,000` images (`2,042.39 MiB`), `dataset_10k` = `10,000` images (`20,311.12 MiB`).
- *(Note: `Before Baseline` had no synthetic `--release` runtime benchmark harness; those cells are marked `N/A (not benchmarked)` rather than extrapolated.)*

### 3.1 Directory Scan & Listing-to-Layout
| Metric (`1k` / `10k`) | Before Baseline | Phase 1 Tauri (`phase1_bench`) | Phase 2 GPUI (`phase2_bench`) | P2 vs P1 Delta |
|---|---:|---:|---:|---|
| **`1k` Cold Listing / Listing-to-Layout** | N/A | `61.18 ms` (Listing + JSON) | `10.85 ms` Listing / **`14.15 ms`** Layout¹ | **`-76.9%`** (to layout) |
| **`1k` Cold Scan IPC JSON Bytes** | N/A | `177,399` B | **`0` B** | **`-100%`** |
| **`1k` Cold Full Index / Throughput** | N/A | `1,189.77 ms` (`840.50 img/s`) | `2,039.78 ms` (`490.25 img/s`) | First-init SQLite FTS5 + `batch_key` |
| **`1k` Incremental `0%` (Listing / Total)** | N/A | `1.92 ms` / `2.02 ms` (`177,271` B) | `1.75 ms` Listing / `5.30 ms` Layout / `5.55 ms` Total (`0` B) | `0` IPC bytes |
| **`1k` Incremental `1%` (+10, Listing / Total)** | N/A | `3.40 ms` / `13.68 ms` | `2.58 ms` Listing / `5.76 ms` Layout / **`13.12 ms`** Total | **`-4.1%`** total |
| **`10k` Cold Listing / Listing-to-Layout** | N/A | `21.20 ms` (Listing + JSON) | `14.52 ms` Listing / `32.96 ms` Layout¹ | Includes `10k` DTO + batch + masonry |
| **`10k` Cold Scan IPC JSON Bytes** | N/A | `1,782,200` B | **`0` B** | **`-100%`** |
| **`10k` Cold Full Index / Throughput** | N/A | `9,926.30 ms` (`1,007.43 img/s`) | **`8,770.24 ms`** (**`1,140.22 img/s`**) | **`-11.6%` time** / **`+13.2%` img/s** |
| **`10k` Incremental `0%` (Listing / Total)** | N/A | `16.48 ms` / `17.76 ms` (`1,782,071` B) | `12.29 ms` Listing / `50.72 ms` Layout / `52.94 ms` Total (`0` B) | `0` IPC bytes |
| **`10k` Incremental `1%` (+100, Listing / Total)** | N/A | `20.84 ms` / `189.06 ms` | `13.62 ms` Listing / `53.45 ms` Layout / **`113.80 ms`** Total | **`-39.8%` total** |
| **GPUI `CoreServices::init_in_dir` & Runtime** | N/A | — | `355.12 ms` (`1k` cold) / `36.91 ms` (`10k` warm); `AppTokioRuntime::new` `0.49 ms`; `0` Python at boot | Lazy ML spawn |

> ¹ `Phase 2 Listing-to-Layout` includes `hydrate_image_dtos`, `compute_batch_map_from_items`, and `MasonryLayout::compute_for_items`, whereas Phase 1 covers only Rust listing + `serde_json::to_vec` (excluding WebView2 JS `JSON.parse` + Zustand + React DOM layout).

### 3.2 SQLite FTS5 Search & Autocomplete (`200` warm queries after `20` warmup)
| Query / API | Dataset | Before Baseline | Phase 1 Tauri (`p50`) | Phase 2 GPUI (`p50` / `p95`) | P2 vs P1 Delta |
|---|---|---:|---:|---:|---|
| `DB::search("1girl, smile")` (`75` hits) | `1k` | N/A | `0.243 ms` | `0.238 ms` / `0.448 ms` | `-2.1%` (`13,276` B IPC saved) |
| `DB::search("1girl, -monochrome")` (`0` hits) | `1k` | N/A | `0.059 ms` | `0.058 ms` / `0.124 ms` | `-1.7%` |
| `DB::search("1girl, classroom")` (`25` hits) | `1k` | N/A | `0.248 ms` | `0.248 ms` / `0.494 ms` | Parity |
| `DB::search("ab")` (`<3` `LIKE`, `28` hits) | `1k` | N/A | `0.082 ms` | `0.083 ms` / `0.159 ms` | Parity |
| `DB::search_advanced(...)` (`52` hits) | `1k` | N/A | `0.226 ms` | `0.229 ms` / `0.427 ms` | Parity |
| `suggest_tags("blon")` Cold / Warm | `1k` | N/A | `13.638 ms` / `0.0007 ms` | **`8.119 ms`** / **`0.0004 ms`** | **`-40.5%` cold** / **`-42.9%` warm** |
| `DB::search("1girl, smile")` (`750` hits) | `10k` | N/A | `2.777 ms` | **`2.214 ms`** / `2.968 ms` | **`-20.3%`** (`133,501` B IPC saved) |
| `DB::search("1girl, -monochrome")` (`0` hits) | `10k` | N/A | `0.131 ms` | **`0.121 ms`** / `0.258 ms` | **`-7.6%`** |
| `DB::search("1girl, classroom")` (`250` hits) | `10k` | N/A | `1.457 ms` | `1.499 ms` / `2.112 ms` | `+2.9%` |
| `DB::search("ab")` (`<3` `LIKE`, `257` hits) | `10k` | N/A | `0.991 ms` | `1.105 ms` / `1.761 ms` | `+11.5%` |
| `DB::search_advanced(...)` (`500` hits) | `10k` | N/A | `2.080 ms` | **`1.850 ms`** / `2.753 ms` | **`-11.1%`** |
| `suggest_tags("blon")` Cold / Warm | `10k` | N/A | `181.133 ms` / `0.0004 ms` | **`73.692 ms`** / `0.0005 ms` | **`-59.3%` cold** |
| **In-Process DTO vs `serde_json` (`750` hits)** | `10k` | N/A | `0.0591 ms` (`133,501` B JSON) | **`0.0224 ms`** (`0` B JSON) | **`-62.1%`**, `0` IPC bytes |

### 3.3 Zero-Copy Thumbnail -> `RenderImage` & DX11 10k Virtual Masonry (`200` SDXL Gradients, `size = 512`)
| Metric | Before Baseline | Phase 1 Tauri (Disk-JPEG + `asset://`) | Phase 2 GPUI (Zero-Copy `RenderImage`) | P2 vs P1 Delta |
|---|---:|---:|---:|---|
| **Cold Sequential (`200` imgs)** | N/A | `2,069.21 ms` (mean `10.345 ms`, `p50 9.800 ms`) | **`747.57 ms`** (mean **`3.738 ms`**, `p50 3.534 ms`) | **`2.77x` faster** (`-63.9%`) |
| **Cold Concurrent Batch (`8` callers / `4` workers)** | N/A | `672.01 ms` (`297.61 thumbs/sec`) | **`245.74 ms`** (**`813.87 thumbs/sec`**) | **`2.73x` throughput** |
| **`get_image_dimensions_batch(1,000)`** | N/A | `8.857 ms` | **`6.117 ms`** | **`-30.9%`** |
| **Warm Hit (`p50` / `p95`)** | N/A | `178 µs` (`0.115` + `0.063 ms`) / `p95 701 µs` | **`18.5 ns`** (`0.0185 µs`) / **`19.0 ns`** | **`~9,622x` faster** |
| **Disk Cache Writes (`.jpg`/`.part`)** | Unbounded `%TEMP%` | `200` files (`~31,098` B avg) | **`0` files written** (`0` seq, `0` par) | **`100%` disk I/O eliminated** |
| **Masonry CPU Layout & Binary Query** | N/A | — | `10k`: **`0.108 ms`** · `50k`: **`0.672 ms`** · Query: **`0.515 µs`** | Sub-ms `O(cols·log(N/cols))` |
| **Live DX11 10k Scroll (`--poc-verify`, `120` frames)** | N/A | — | `max_painted_tiles = 30` (`/ 10,000`), `dx11_frame_draw_ms` `p50 5.879` / `p95 6.397` / `max 6.691` (@ 170Hz VSync) | `all_passed: true` (`5/5`) |

### 3.4 Compare Auto-Pair & Interactive Compare Follow (`threshold = 0.5`)
| Operation | Before Baseline | Phase 1 Tauri (Warm `p50` / IPC) | Phase 2 GPUI (Warm `p50` / IPC) | P2 vs P1 Delta |
|---|---:|---:|---:|---|
| **`pair_images_by_prompt` (`500 vs 1k`)** | N/A | `25.235 ms` (`182,195` B JSON) | **`18.018 ms`** (`0` B JSON) | **`-28.6%`**, `0` IPC |
| **`pair_images_by_prompt` (`500 vs 10k`)** | N/A | `137.140 ms` (`1,197,947` B JSON) | **`106.932 ms`** (`0` B JSON) | **`-22.0%`**, `0` IPC |
| **Compare Follow (`1 vs 1k`, repeat / `50` steps)** | N/A | — | **`2.239 ms`** / **`2.246 ms`** (`112,042` B saved) | `0` IPC |
| **Compare Follow (`1 vs 10k`, repeat / `50` steps)** | N/A | — | **`26.230 ms`** / **`24.595 ms`** (`1,128,241` B saved) | `0` IPC |
| **`get_workflow_summary` (`200` ComfyUI PNGs)** | N/A | `0.042 ms` (`mean 0.052`, `p95 0.071`) | **`0.035 ms`** (`mean 0.039`, `p95 0.054`, `908` B/img saved) | **`-16.7%`**, `0` IPC |

### 3.5 `AI Composer` (`tools/v3/ml_worker.py` + `lm_lora_suite` on RTX 4070 Ti)
| Step / Metric | Before Baseline | Phase 1 Tauri (`AiComposerService`) | Phase 2 GPUI (`SharedAiComposerService`) | GPUI VRAM / Process Verification |
|---|---|---|---|---|
| **App Startup ML Footprint** | Per-CLI Python spawn | `0` at lazy boot | `0` at lazy boot (`current().is_none()`) | `1,605 MiB` baseline, `0` `python.exe` |
| **Cold Spawn + `ping()`** | N/A | `365.23 ms` | `445.14 ms` | `ok: true` |
| **Cold `status()` (`import torch`)** | N/A | `18,792.19 ms` | `25,942.49 ms` | `cuda.available: true` (`0.0 MiB` CUDA alloc) |
| **Cold `lora_produce(count=20)`** | N/A | `47,373.37 ms` (`4,899 MiB` sys) | `56,613.08 ms` (`3,425 MiB` sys) | `1,268.15 MiB` CUDA alloc (`cuda+qwen3`) |
| **Warm `lora_produce(count=20)` (3 runs)** | N/A | `mean 1,733.23 ms` (`p50 1,855.61`) | **`mean 1,723.51 ms`** (`p50 1,845.59`) | Peak **`3,518 MiB`** sys (`1,306.33 MiB` CUDA alloc) |
| **Explicit `unload_vram()`** | None | `1,550.98 ms` (`3,335 MiB` sys) | **`1,114.22 ms`** (**`1,860 MiB`** sys) | `-1,658 MiB` vs peak, `loaded: []` |
| **Idle VRAM Auto-Unload (`5.0s` timeout)** | None | Pass (`3,332 MiB` sys) | Pass (**`1,858 MiB`** sys) | `-1,660 MiB` vs peak, `loaded: []` |
| **Win32 Job Object `cancel_active_ml()`** | None (zombie GPU risk) | `1.33 ms` (`3,089 MiB`, `0` python) | **`0.40 ms`** (`0.3995 ms`, **`1,616 MiB`**) | `aborted: true`, **`0` lingering `python.exe`** |

### 3.6 Cold Startup, Live Memory Footprint & Binary / Bundle Size (`--release`)
| Metric | Before Baseline | Phase 1 Tauri (`comfy-view.exe` + WebView2) | Phase 2 GPUI (`comfyview-gpui.exe` Empty / Active 1k) | P2 vs P1 Delta |
|---|---|---|---|---|
| **Binary / Bundle Footprint** | Tauri + `dist/` + WebView2 | `40.37 MiB` exe (`42,330,112` B) + `679.56 KiB` `dist/` (`695,870` B, 6 files) + external WebView2 | **`71.94 MiB`** (`75,437,056` B) single exe (`0` `dist/`, `0` WebView2) | Single self-contained native binary |
| **Cold Startup (Visible `HWND`)** | N/A | `1,459.29 ms` | **`263.11 ms`** (empty) / **`695.88 ms`** (w/ 1k scan) | **`5.55x` faster** (`-82.0%`) / **`2.10x` faster** |
| **Live Process Count** | Multi-proc WebView2 | `7` (`1` app + `6` `msedgewebview2.exe`) | **`1`** (`comfyview-gpui.exe`) | **`-85.7%` processes** |
| **Live Working Set (RSS)** | N/A | `361.82 MiB` (`379,392,000` B) | **`78.39 MiB`** (empty) / **`101.34 MiB`** (active 1k) | **`4.62x` lower** (`-78.3%`) / **`3.57x` lower** |
| **Live Private Bytes** | N/A | `174.62 MiB` (`183,099,392` B) | **`76.11 MiB`** (empty) / **`102.31 MiB`** (active 1k) | **`2.29x` lower** (`-56.4%`) / **`1.71x` lower** |

### 3.7 Build Times, Test Counts & Compiler Warnings
| Metric | Before Baseline (`comfyview_audit_report.md`) | Phase 1 (`M1.4-Wire`) | Phase 2 Pre-Archival (`M2.4` Bench) | Phase 2 Post-Archival (`M2.4` Verified) |
|---|---|---|---|---|
| **Rust Lib Tests** | `440/442` (`2` ignored, `7.31s`) | `575` (`comfy-core` `178`, `comfy-view` `9`, `mobile-core` `35`, `prompt-engine` `353`; `31.817s`) | `741` (incl. `9` `comfy-view`) | **`733/733`** (`comfy-core` `188`, `comfyview-gpui` `150`, `mobile-core` `41`, `prompt-engine` `354`; `209.192s`) |
| **Rust Bin / Standalone Tests** | `0` | `11` (`nas-feed`, `2.277s`) | `28` (`14` GPUI bin + `14` `nas-feed`) | **`28/28`** (`14` GPUI bin `44.100s` + `14` `nas-feed` `81.303s`) |
| **Total Rust Tests** | `440/442` (`2` ignored) | `586/586` | `769/769` | **`761/761`** (`9` `comfy-view` tests moved to `archive/src-tauri/`; `+1` `ml_bridge` timeout regression test) |
| **Rust Compiler Warnings** | **`5`** (`3` lib + `2` test) | **`0`** | **`0`** | **`0`** |
| **Vitest Unit Tests** | `217` (`30` files, `80.33s`; CLI hung under `tauri dev`) | `291` (`45` files, `32.093s`; no hang) | `299` (`46` files) | **`299/299`** (`46` files, `64.74s` vitest / `119.933s` wall; no hang) |
| **TypeScript (`tsc --noEmit`)** | `0` errors | `0` errors (`11.215s`) | `0` errors | **`0` errors** (`26.823s`) |
| **Python v3 Unit Tests** | Not run in audit baseline | — | `40/40` | **`40/40`** (`64.008s` unittest / `71.928s` wall) |
| **GPUI `--poc-verify` Live** | N/A | N/A | `5/5` (`all_passed: true`) | **`5/5`** (`4.333s`, `p50 5.88 ms`, Tokio `32/32`) |
| **E2E Suite (Tiers 1–4 + Self)** | N/A | — | `126/126` + `38/38` | **`126/126`** (`543.595s`) + **`38/38`** (`13.547s`) |
| **Release Binary Build Time** | Not measured | `comfy-view` `468.986s` + `dist/` `14.563s` (`70.82%` sccache) | `comfyview-gpui` `456.784s` (`0.21%` cold sccache) | `comfyview-gpui` + `nas-feed` **`239.143s`** (`0` warnings) |

---

## 4. Architecture & Reliability Highlights

1. **Zero-IPC Single-Process Native Core**: Eliminating Tauri WebView2 IPC (`serde_json` roundtrips, `tauriMock.ts` drift, `LAST_LISTING` checksums, and 6 `msedgewebview2.exe` child processes) cut cold startup by **`5.55x`**, reduced live RSS by **`4.62x`**, and reduced `10k` scan/follow serialization payloads from **`1.78 MB` / `1.13 MB` to `0` bytes**.
2. **Zero-Copy 3-Step DX11 Media Pipeline**: Replacing disk-cached JPEGs and WebView re-decoding with `ThumbScheduler::request_rgba` (`fast_image_resize` SIMD + JPEG DCT scaled decode) -> BGRA `Arc<RenderImage>` -> `TextureLruCache` delivered **`2.73x`** higher concurrent thumbnail throughput (`813.87 thumbs/sec`), **`~9,622x`** faster warm hits (`18.5 ns`), and **`0`** disk cache writes while holding `10k` scroll at `5.879 ms` (`170 Hz` VSync) with at most `30` painted tiles.
3. **SQLite `v3` & Rust SSOT**: Separating `image_raw` and normalizing `image_tags` + `image_fts` (FTS5 trigram) alongside `DbState::read` WAL reader pools kept `10k` queries at `0.121`–`2.214 ms` `p50` and cut cold `suggest_tags` by `59.3%`. Moving all non-ML prompt rules, batch processing, and ComfyUI HTTP into `crates/prompt-engine` eliminated JS/Rust/Python rule drift.
4. **Safe Resident ML & Win32 Process Lifecycle**: Consolidating PyTorch CUDA operations into one resident `tools/v3/ml_worker.py` JSON-RPC 2.0 daemon kept startup GPU/Python overhead at `0`, reclaimed **`1,658`–`1,660 MiB`** VRAM automatically on explicit/idle unload, and guaranteed **`0.40 ms`** cancellation with **`0`** orphaned `python.exe` processes via Win32 Job Objects (`KILL_ON_JOB_CLOSE`).
5. **Security & Concurrency Hardening**: Unified `settings.json` atomic path-locked writes + OS Keychain secrets (`com.comfyview.app`), `behind_host_guard` + per-IP rate limiting + `ReaderStream` in `mobile-core`/`nas-feed`, Windows `//?/UNC` + device-namespace guards, `scan_gen` generation cancellation, and `MoveBatchResult` partial-failure tracking for `UndoStack`.

---

## 5. Deferred Tech Debt

All `7/7` originally deferred non-blocking Low / Hygiene observations in [docs/deferred_todo.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/docs/deferred_todo.md) are now **Closed** (`TODO-DEF-04` closed in UX Guidelines Alignment; remaining `6` closed in Post-M2.4 Hygiene):
- `TODO-DEF-01` (`Low`, **Closed — Post-M2.4 Hygiene**): `nas-feed/src/main.rs` binds via `bind_non_inheritable_listener` (`std::net::TcpListener::bind` -> `set_nonblocking(true)` -> `from_std`) and is enforced by `scripts/check_guardrails.py`.
- `TODO-DEF-02` (`Low`, **Closed — Post-M2.4 Hygiene**): `init_ai_composer_test_app` (`ai_composer.rs`) deterministically settles initial `refresh_ml_status`; `-- --test-threads=1` removed from `scripts/verify.ps1` and `.github/workflows/ci.yml`.
- `TODO-DEF-03` (`Low`, **Closed — Post-M2.4 Hygiene**): `crates/prompt-engine` mock HTTP listeners use shared `bind_test_loopback_listener` (`std::net::TcpListener::bind` -> `set_nonblocking(true)` -> `from_std`), enforced across `#[cfg(test)]` by `scripts/check_guardrails.py`.
- `TODO-DEF-04` (`Low`, **Closed — UX Guidelines Alignment**): `NasMoveModel::fail_start(err)` clears `model.progress` and emits an error toast on `spawn_on_tokio` failure in `nas_move_dialog.rs`.
- `TODO-DEF-05` (`Low`, **Closed — Post-M2.4 Hygiene**): Shared bounded `wait_for_gpui_ready` poller in `tests/e2e/lib/oracles.py` replaces fixed sleeps in `test_fa9_desktop_harness*.py`, and `test_t2_fa9_06` caps `CARGO_BUILD_JOBS <= 4`.
- `TODO-DEF-06` (`Low / Hygiene`, **Closed — Post-M2.4 Hygiene**): Validated `"silver hair": "character"` entry committed in `experiments/multicast/components.json` with `COMFYVIEW_READONLY_CACHE=1` preserving a clean working tree (`40/40` Python `v3` tests PASS).
- `TODO-DEF-07` (`Low / Hygiene`, **Closed — Post-M2.4 Hygiene**): `.github/workflows/ci.yml` + `release.yml`, `nas-feed/README.md`, `benchmarks_phase1_tauri.md`, `1.71x` Private Bytes rounding + Section 2 grouping note, whitespace-trimmed `COMFYVIEW_NO_PAUSE` in `build.bat`/`run.bat`, and removal of all 4 unused `render_*_placeholder()` helpers completed (`0` warnings).

---

## 6. Exact Reproducibility Commands & Verified Test Totals

Run inside `e:\GEMINI workspace\Comfy image browser` (isolated Cargo target directory):

```powershell
$env:COMFYVIEW_E2E_POST_M24 = "1"
$env:CARGO_TARGET_DIR = "e:\GEMINI workspace\Comfy image browser\target_m2_4"
$env:COMFYVIEW_E2E_CARGO_TARGET_DIR = "e:\GEMINI workspace\Comfy image browser\target_m2_4"
$env:SCCACHE_SERVER_PORT = "4232"
$env:CARGO_INCREMENTAL = "0"

cargo check --workspace --locked --tests -j 4
cargo test --workspace --locked --lib -j 4
cargo test -p comfyview-gpui --locked --bin comfyview-gpui -j 4
cargo test -p nas-feed --locked -j 4
cargo build --release -p comfyview-gpui -p nas-feed --locked -j 4
npx tsc --noEmit
npx vitest run
Push-Location tools; python -X utf8 -m unittest v3.test_v3_self_improve; Pop-Location
.\target_m2_4\release\comfyview-gpui.exe --poc-verify
python -X utf8 tests/e2e/run_e2e.py --probe-only -v
python -X utf8 tests/e2e/run_e2e.py -v
```

### Final Post-Archival Verification Totals (`M2.4` Verified)
- **Rust Workspace (`761/761` PASS, `0` warnings)**: `733` lib (`188` `comfy-core` + `150` `comfyview-gpui` + `41` `mobile-core` + `354` `prompt-engine`) + `14` `comfyview-gpui` bin + `14` `nas-feed`.
- **Frontend Legacy Toolchain**: `npx tsc --noEmit` (`0` errors) + `npx vitest run` (`46/46` files, **`299/299` PASS**, non-hanging).
- **Python ML Worker (`tools/v3`)**: **`40/40` PASS**.
- **GPUI Live PoC Gate (`--poc-verify`)**: **`5/5` PASS** (`all_passed: true`).
- **E2E Suite (`COMFYVIEW_E2E_POST_M24=1`)**: **`38/38` harness self-tests PASS** + **`126/126` Tiers 1–4 PASS** (`16 ready, 0 awaiting_build, 0 missing_toolchain, 2 archived`).
