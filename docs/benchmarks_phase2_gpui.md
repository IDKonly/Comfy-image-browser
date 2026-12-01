# Phase 2 GPUI Benchmarks (`comfyview-gpui` vs Phase 1 Tauri)

Captured at Milestone `M2.4` (post-Tier 5 hardening, pre-`src-tauri` archival) via genuine `--release` execution of [`apps/comfyview-gpui/examples/phase2_bench.rs`](../apps/comfyview-gpui/examples/phase2_bench.rs), live `comfyview-gpui.exe --poc-verify` (DX11 10k masonry scroll), and live Win32 `EnumWindows` + `GetProcessMemoryInfo` process-tree measurements comparing `comfyview-gpui.exe` against the freshly built Phase 1 `comfy-view.exe` + `msedgewebview2.exe` baseline.

---

## 1. Environment & Hardware Specs

| Component | Verified Specification |
|---|---|
| **OS** | Microsoft Windows 11 Pro (`10.0.26300`) |
| **CPU** | 13th Gen Intel Core i5-13600KF (6 cores / 12 logical processors) |
| **RAM** | 31.84 GiB |
| **GPU / VRAM / Driver** | NVIDIA GeForce RTX 4070 Ti (12,282 MiB VRAM, Driver `610.88`) · Direct3D 11.1 |
| **Display Refresh Rate** | `170 Hz` (`EnumDisplaySettingsW`, `5.88 ms/frame` DWM VSync interval) |
| **Rust Toolchain** | `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `cargo 1.99.1 (5f94df478 2026-08-27)` |
| **Node / Frontend** | Node `v24.15.0`, Vite `5.4.21`, Vitest `2.0.0` |
| **Python / CUDA** | Python `3.12.3`, PyTorch `2.5.1+cu121` (`torch.cuda.is_available() == True`) |
| **Build Env** | `CARGO_TARGET_DIR=target_m2_4`, `SCCACHE_SERVER_PORT=4232`, `CARGO_INCREMENTAL=0` |

---

## 2. Synthetic Dataset & Reproduction Commands

### Dataset Specification (`seed = 20261129`, Identical to Phase 1)
- **Format Split (exact 70 / 20 / 10)**:
  - `35%` ComfyUI PNG (`tEXt` `prompt` + `workflow` JSON chunks)
  - `35%` Automatic1111 PNG (`parameters` alternating pre-IDAT `tEXt` and trailing post-IDAT `iTXt`)
  - `20%` Baseline JPEG (`APP1` `Exif\0\0` TIFF `UserComment`)
  - `10%` Lossless VP8L WebP (`VP8X` + `VP8L` + `EXIF` TIFF `UserComment`)
- **Resolutions**: SDXL dimensions cycling `832x1216`, `1152x896`, `1024x1024`, `768x1344`, `1216x832` (first `200` images use smooth multi-channel gradients for realistic decode/resize/swizzle cost; remaining images use solid SDXL pixel buffers).
- **Prompt Batches & Vocabulary**: `batch_size = 4` (`250` batches for `N=1,000`; `2,500` batches for `N=10,000`) built over `120` deterministic Danbooru theme cores (`25–35` tags/prompt), `5` checkpoints, and `4` samplers across `10` subdirectories (including Unicode `한글_세트`).
- **Measured Corpus Sizes**:
  - `dataset_1k` (`1,000` images): `2,042.39 MiB`
  - `dataset_10k` (`10,000` images): `20,311.12 MiB`
  - Combined deterministic generation wall time: `18,899.30 ms` (`18.90 s`)
- **Isolation & Cleanup**: All synthetic datasets, temp SQLite DBs, and temp caches ran strictly inside `%TEMP%\comfyview_bench_phase2_*` (`COMFYVIEW_APP_DATA_DIR` for live GPUI launches; `WEBVIEW2_USER_DATA_FOLDER` for Phase 1 WebView2 isolation) and were cleanly deleted upon completion (`0` leftover temp directories, `0` lingering `python.exe` / `comfyview-gpui.exe` / `comfy-view.exe` processes). `AiComposerService` ran with `no_ledger: Some(true)` and `data_dir: None` against `%APPDATA%\com.kill9.comfyview\preference-lab\v3\lm_lora_suite` read-only (`%APPDATA%` unmodified).

### Reproduction Commands
Pin `$env:COMFYVIEW_PYTHON` to reproduce the `Python 3.12.3, PyTorch 2.5.1+cu121` interpreter timings recorded below; `phase2_bench` also completes cleanly under default `find_python` / `eg2-venv` auto-discovery when `COMFYVIEW_PYTHON` is unset (respecting `MlWorkerConfig::request_timeout`).

```powershell
$env:CARGO_TARGET_DIR = "e:\GEMINI workspace\Comfy image browser\target_m2_4"
$env:SCCACHE_SERVER_PORT = "4232"
$env:CARGO_INCREMENTAL = "0"
# Optional: pin Python 3.12.3 + PyTorch 2.5.1+cu121 (matches Section 1 & Section 3.5 timings; omit to use default find_python / eg2-venv auto-discovery)
# $env:COMFYVIEW_PYTHON = "$env:LOCALAPPDATA\Programs\Python\Python312\python.exe"

# Phase 1 pre-archival release build
npm run build
cargo build --release -p comfy-view -j 4

# Phase 2 GPUI release build, live DX11 10k verification, and headless bench suite
cargo build --release -p comfyview-gpui -j 4
.\target_m2_4\release\comfyview-gpui.exe --poc-verify
cargo check -p comfyview-gpui --example phase2_bench -j 4
cargo run --release -p comfyview-gpui --example phase2_bench --locked -j 4
```

---

## 3. Runtime Benchmark Results (Phase 1 vs Phase 2 GPUI)

### 3.1 Startup Init, Folder Scan & Listing-to-Layout (`DirectScannerHost` + `MasonryLayout`)

Phase 2 replaces Tauri's `ScanResult` JSON IPC serialization (`177 KiB` @ 1k / `1.70 MiB` @ 10k) with direct in-process `DirectScannerHost` + `hydrate_image_dtos` + `compute_batch_map_from_items` + `MasonryLayout::compute_for_items`.
- **`CoreServices::init_in_dir`**: `355.12 ms` (`N=1,000` first init) / `36.91 ms` (`N=10,000` warm SQLite page cache).
- **Lazy ML Startup**: `SharedAiComposerService::new(...)` leaves `current().is_none()` and spawns `0` `python.exe` processes; `AppTokioRuntime::new()` builds in `0.49 ms`.

| Dataset | Scenario | Phase 1 Listing + JSON (`ms`) | Phase 2 Listing (`ms`) | Phase 2 Listing-to-Layout¹ (`ms`) | IPC JSON Bytes (P1 -> P2) | Phase 1 Index Total (`ms`) | Phase 2 Index Total (`ms`) | Throughput (`images/sec`) |
|---|---|---|---|---|---|---|---|---|
| `N = 1,000` (`2,042.39 MiB`) | Cold Scan | `61.18` | `10.85` | **`14.15`** (`-76.9%`) | `177,399` -> **`0`** | `1,189.77` | `2,039.78` | `490.25` |
| `N = 1,000` | Incremental (`0%` changed) | `1.92` | `1.75` | `5.30` | `177,271` -> **`0`** | `2.02` | `5.55` | — |
| `N = 1,000` | Incremental (`1%` = `10` added) | `3.40` | `2.58` | `5.76` | — -> **`0`** | `13.68` | `13.12` | — |
| `N = 10,000` (`20,311.12 MiB`) | Cold Scan | `21.20` | `14.52` | `32.96` (`+18.44` hydrate/layout) | `1,782,200` -> **`0`** | `9,926.30` | **`8,770.24`** (`-11.6%`) | **`1,140.22`** (`+13.2%`) |
| `N = 10,000` | Incremental (`0%` changed) | `16.48` | `12.29` | `50.72` (`+38.43` hydrate/layout) | `1,782,071` -> **`0`** | `17.76` | `52.94` | — |
| `N = 10,000` | Incremental (`1%` = `100` added) | `20.84` | `13.62` | `53.45` | — -> **`0`** | `189.06` | **`113.80`** (`-39.8%`) | — |

> ¹ `Phase 2 Listing-to-Layout` includes `prepare_scan_directory` + `walk_complete_images` + `finalize_scan_directory` + `hydrate_image_dtos` (`DB::get_batch_keys`) + `compute_batch_map_from_items` + `MasonryLayout::compute_for_items(..., 1280.0, 5, GAP)`, whereas Phase 1 `Listing + JSON` covers only Rust listing + `serde_json::to_vec` (excluding WebView2 JS `JSON.parse` + Zustand + React DOM layout).

### 3.2 Prompt Search (FTS5 + Tag Filter + Autocomplete)

Measured after `20` warmup queries across `200` iterations (`ms`).

| Dataset | Query / API | Hits | P1 `p50` (`ms`) | P2 `p50` (`ms`) | P2 `p95` (`ms`) | P2 `p99` (`ms`) | P2 `max` (`ms`) |
|---|---|---|---|---|---|---|---|
| `N = 1,000` | `DB::search("1girl, smile")` [single subdir] | `75` | `0.243` | `0.238` | `0.448` | `0.542` | `0.717` |
| `N = 1,000` | `DB::search("1girl, -monochrome")` [literal FTS5¹] | `0` | `0.059` | `0.058` | `0.124` | `0.194` | `0.211` |
| `N = 1,000` | `DB::search("1girl, classroom")` [single subdir] | `25` | `0.248` | `0.248` | `0.494` | `0.567` | `0.860` |
| `N = 1,000` | `DB::search("ab")` [`<3`-char `LIKE` fallback] | `28` | `0.082` | `0.083` | `0.159` | `0.207` | `0.331` |
| `N = 1,000` | `DB::search_advanced("classroom", model, sampler, recursive)` | `52` | `0.226` | `0.229` | `0.427` | `0.480` | `0.513` |
| `N = 1,000` | `suggest_tags("blon", recursive)` [warm cache²] | `3` | `0.0007` | **`0.0004`** | `0.0004` | `0.0005` | `0.0005` |
| `N = 10,000` | `DB::search("1girl, smile")` [single subdir] | `750` | `2.777` | **`2.214`** (`-20.3%`) | **`2.968`** | `3.679` | `5.315` |
| `N = 10,000` | `DB::search("1girl, -monochrome")` [literal FTS5¹] | `0` | `0.131` | **`0.121`** | `0.258` | `0.385` | `0.470` |
| `N = 10,000` | `DB::search("1girl, classroom")` [single subdir] | `250` | `1.457` | `1.499` | `2.112` | `2.483` | `2.620` |
| `N = 10,000` | `DB::search("ab")` [`<3`-char `LIKE` fallback] | `257` | `0.991` | `1.105` | `1.761` | `1.945` | `2.122` |
| `N = 10,000` | `DB::search_advanced("classroom", model, sampler, recursive)` | `500` | `2.080` | **`1.850`** (`-11.1%`) | `2.753` | `3.113` | `4.096` |
| `N = 10,000` | `suggest_tags("blon", recursive)` [warm cache²] | `3` | `0.0004` | `0.0005` | `0.0006` | `0.0069` | `0.0148` |

> ¹ `DB::search` quotes comma-separated terms as literal FTS5 trigram strings (`"-monochrome"`).  
> ² Cold uncached `suggest_tags("blon", recursive)`: **`8.119 ms`** at `N=1,000` (vs Phase 1 `13.638 ms`, `-40.5%`) and **`73.692 ms`** at `N=10,000` (vs Phase 1 `181.133 ms`, `-59.3%`).  
> **In-Process DTO Conversion vs JSON IPC**: Converting `ImageInfo -> ImageItemDto` took `p50 0.0023 ms` (`75` hits @ 1k, saving `13,276` JSON bytes; `serde_json::to_vec` alone `0.0068 ms`) and `p50 0.0224 ms` (`750` hits @ 10k, saving `133,501` JSON bytes; `serde_json::to_vec` alone `0.0591 ms`).

### 3.3 Zero-Copy Thumbnail -> `RenderImage` Pipeline, Masonry CPU & Live DX11 Scroll

Tested on the exact `200` mixed SDXL gradient images (`140` PNG, `40` JPEG, `20` WebP) at `size = 512`, `ThumbPriority::Visible`, `max_concurrent_decodes = 4`. Phase 2 (`ThumbScheduler::request_rgba` -> `masonry::rgba_thumbnail_to_render_image` -> `TextureLruCache`) skips JPEG encoding, `.part` disk writes, disk readback, and WebView2 decode (`0` files written in `seq_cache` and `par_cache`; average `RenderImage` size `779,468` bytes).

| Metric | Phase 1 (Disk-JPEG + `asset://`) | Phase 2 GPUI (Zero-Copy `RenderImage`) | Delta |
|---|---|---|---|
| **Cold Sequential (`200` images)** | Total `2,069.21 ms` · Mean `10.345 ms` (`p50 9.800` / `p95 13.706` / `p99 15.172`) | Total **`747.57 ms`** · Mean **`3.738 ms`** (`p50 3.534` / `p95 4.748` / `p99 5.408`)¹ | **`2.77x` faster** (`-63.9%`) |
| **Cold Concurrent Batch (`8` callers / `4` workers)** | Total `672.01 ms` · `297.61 thumbs/sec` | Total **`245.74 ms`** · **`813.87 thumbs/sec`** | **`2.73x` throughput** |
| **`get_image_dimensions_batch(1,000)`** | `8.857 ms` | **`6.117 ms`** | `-30.9%` |
| **Warm Hit (`request_file` + `fs::read` vs `TextureLruCache::get`)** | `p50 0.115 ms` + `0.063 ms` = `0.178 ms` (`178 µs`) | **`p50 0.0185 µs` (`18.5 ns`)** · `p95 0.0190 µs` (`19.0 ns`)² | **`~9,622x` faster** |
| **Disk Thumbnail Cache Writes (`.jpg`/`.part`)** | `200` files (`~31,098` B avg) | **`0` files written** (`0` seq, `0` par) | `100%` disk I/O eliminated |
| **Masonry CPU (`10k` / `50k` layout + `1,000` binary queries)** | — | `10k`: **`0.108 ms`** · `50k`: **`0.672 ms`** · Query: **`0.515 µs`** | Sub-ms O(cols·log(N/cols)) |
| **Live DX11 10k Scroll (`--poc-verify`, `120` frames, `48`-cap LRU)** | — | `max_painted_tiles = 30` (`<100` / `10,000`), `lru_evictions = 284`, `hits = 2,779`, `misses = 350`, `dx11_frame_draw_ms` `p50 5.879` / `p95 6.397` / `p99 6.594` / `max 6.691`³ | `all_passed: true` (`5/5` PoC) |

> ¹ Cold sequential Phase 2 split: `request_rgba` decode+SIMD resize `mean 3.684 ms` (`p50 3.458`, `p95 4.702`); `rgba_thumbnail_to_render_image` BGRA swizzle + `TextureLruCache::insert` `mean 0.053 ms` (`p50 0.048`, `p95 0.087`).  
> ² Warm `TextureLruCache::get` measured across `200` images × `200` loops = `40,000` lookups (`0.7557 ms` total, `40,200` hits, `0` misses).  
> ³ `--poc-verify` measures `prev.elapsed()` between `on_next_frame` callbacks, which paces to the `170 Hz` Windows DWM VSync interval (`5.88 ms/frame`). Process memory during `--poc-verify`: Working Set `68.38 MiB` (`71,700,480` B) -> `90.70 MiB` (`95,105,024` B), Private Bytes `81.22 MiB` (`85,164,032` B) -> `110.64 MiB` (`116,015,104` B).

### 3.4 Compare Auto-Pair (`500 vs N`) & Interactive Compare Follow (`1 vs N`)

Measured with `Arc<CompareCache>` at `threshold = 0.5` (`50` warm iterations).

| Operation | Matched | IPC JSON Saved (`bytes`) | Cold (`ms`) | Warm `p50` (`ms`) | Warm `p95` (`ms`) | Warm `p99` (`ms`) | Warm `max` (`ms`) |
|---|---|---|---|---|---|---|---|
| **P1** `pair_images_by_prompt` (`500 vs 1,000`) | `500` | `0` saved (`182,195` serialized) | `36.104` | `25.235` | `28.978` | `29.655` | `29.655` |
| **P2** `pair_images_by_prompt` (`500 vs 1,000`) | `500` | **`182,195`** (`0` IPC) | **`28.617`** | **`18.018`** (`-28.6%`) | **`23.639`** | `35.308` | `35.308` |
| **P1** `pair_images_by_prompt` (`500 vs 10,000`) | `500` | `0` saved (`1,197,947` serialized) | `194.518` | `137.140` | `162.079` | `169.673` | `169.673` |
| **P2** `pair_images_by_prompt` (`500 vs 10,000`) | `500` | **`1,197,947`** (`0` IPC) | **`152.491`** | **`106.932`** (`-22.0%`) | **`115.714`** | **`122.175`** | **`122.175`** |
| **P2** Compare Follow (`1 vs 1,000`, repeat `slot_a`) | `1` | **`112,042`** (`0` IPC) | `7.096` | **`2.239`** | `2.592` | `2.808` | `2.808` |
| **P2** Compare Follow (`1 vs 1,000`, `50` cursor steps) | `50/50` | **`112,042`** (`0` IPC) | — | **`2.246`** | `2.772` | `3.466` | `3.466` |
| **P2** Compare Follow (`1 vs 10,000`, repeat `slot_a`) | `1` | **`1,128,241`** (`0` IPC) | `73.834` | **`26.230`** | `30.683` | `32.899` | `32.899` |
| **P2** Compare Follow (`1 vs 10,000`, `50` cursor steps) | `50/50` | **`1,128,241`** (`0` IPC) | — | **`24.595`** | `27.732` | `44.589` | `44.589` |
| **P1** `get_workflow_summary` (`200` ComfyUI PNGs, `4` nodes) | `200` | `0` saved | — | `0.042` (`mean 0.052`) | `0.071` | `0.357` | — |
| **P2** `get_workflow_summary` + `CompareWorkflowSummary::from_core` | `200` | **`908`/img** (`0` IPC) | — | **`0.035`** (`mean 0.039`) | **`0.054`** | **`0.098`** | — |

### 3.5 `AI Composer` (`SharedAiComposerService` + `AppTokioRuntime` + `ml_worker.py`)

Configured with `no_ledger: Some(true)`, `data_dir: None`, and `idle_unload_secs: Some(5.0)` against real `lm_lora_suite` (`cuda+qwen3` active on RTX 4070 Ti).

| Step / Metric | Phase 1 (`ms`) | Phase 2 GPUI (`ms`) | System GPU VRAM (`nvidia-smi`) | PyTorch CUDA (`allocated` / `reserved`) | Loaded / Process Verification |
|---|---|---|---|---|---|
| **Lazy Startup Check** | — | — | `1,605 MiB` (baseline) | — | `SharedAiComposerService::current().is_none()`, **`0` `ml_worker` `python.exe`** |
| **Cold Spawn + `ping()`** | `365.23` | `445.14` | — | — | `ok: true, pid: 14008` |
| **Cold `status()`** (imports `torch`) | `18,792.19` | `25,942.49` | — | `0.0 MiB` / `0.0 MiB` | `cuda.available: true` |
| **Cold `lora_produce(count=20)`** | `47,373.37` | `56,613.08` | `3,425 MiB` (`+1,820 MiB`) | `1,268.15 MiB` / `1,588.0 MiB` | `["MultiLoRAArmProducer(cuda+qwen3)"]` (`cuda+qwen3`) |
| **Warm `lora_produce(count=20)` (3 runs)** | `mean 1,733.23` (`p50 1,855.61`) | `1,847.42`, `1,477.52`, `1,845.59` (**`mean 1,723.51`**, **`p50 1,845.59`**) | Peak `3,518 MiB` (`+1,913 MiB`) | `1,306.33 MiB` / `1,680.0 MiB` (`max_alloc 1,617.44 MiB`) | `["MultiLoRAArmProducer(cuda+qwen3)"]` |
| **Explicit `unload_vram()`** | `1,550.98` | **`1,114.22`** | `1,860 MiB` (`-1,658 MiB` vs peak) | `9.13 MiB` / `22.0 MiB` | `loaded: []` |
| **Idle VRAM Unload** (`5.0s` timeout, `7s` sleep) | Pass | Pass | `1,858 MiB` (`-1,660 MiB` vs peak) | `9.13 MiB` / `22.0 MiB` | `pre: ["MultiLoRAArmProducer(cuda+qwen3)"]` -> `post: []` |
| **`cancel_active_ml()` during `count=200`** | `1.33` | **`0.40`** (`0.3995 ms`) | Final `1,616 MiB` (baseline) | — | `aborted: true`, **`0` lingering `python.exe`** |

---

## 4. Cold Startup, Live Memory Footprint & Binary Size

Measured on `--release` binaries via Win32 `EnumWindows` (spawn -> visible `HWND`) and `GetProcessMemoryInfo` (`WorkingSetSize` + `PrivateUsage` summed across the entire process tree).

| Metric | Phase 1 Tauri (`comfy-view.exe` + WebView2¹) | Phase 2 GPUI (`comfyview-gpui.exe` Empty) | Phase 2 GPUI (`comfyview-gpui.exe` Active 1k Scan²) | Phase 2 vs Phase 1 |
|---|---|---|---|---|
| **Binary / Bundle Footprint** | `42,330,112` B (`40.37 MiB`) exe + `695,870` B (`6` `dist/` files) + external WebView2 | **`75,437,056` B (`71.94 MiB`)** single exe (`0` `dist/`, `0` WebView2) | `75,437,056` B (`71.94 MiB`) single exe | Single self-contained binary |
| **Cold Startup (Visible `HWND`)** | `1,459.29 ms` | **`263.11 ms`** | **`695.88 ms`** (while indexing 1k PNGs) | **`5.55x` faster** empty (`-82.0%`), **`2.10x` faster** w/ 1k scan |
| **Live Process Count** | `7` (`comfy-view.exe` + `6` `msedgewebview2.exe`) | **`1`** (`comfyview-gpui.exe`) | **`1`** (`comfyview-gpui.exe`) | **`-85.7%` processes** |
| **Working Set (RSS)** | `379,392,000` B (**`361.82 MiB`**) | `82,194,432` B (**`78.39 MiB`**) | `106,258,432` B (**`101.34 MiB`**) | **`4.62x` lower** empty (`-78.3%`), **`3.57x` lower** w/ 1k scan |
| **Private Bytes** | `183,099,392` B (**`174.62 MiB`**) | `79,806,464` B (**`76.11 MiB`**) | `107,282,432` B (**`102.31 MiB`**) | **`2.29x` lower** empty (`-56.4%`), **`1.70x` lower** w/ 1k scan |

> ¹ Phase 1 live probe ran with `WEBVIEW2_USER_DATA_FOLDER` isolated to `$TEMP` and settled for `2.5 s`; `comfy-view.exe` (`40.21 MiB` WS) + `6` `msedgewebview2.exe` (`321.61 MiB` WS). Any AppData files created by the launch were cleaned afterward.  
> ² Phase 2 active 1k probe launched `comfyview-gpui.exe <temp_1k_dir>` with `COMFYVIEW_APP_DATA_DIR` isolated to `$TEMP` and settled `3.5 s`, indexing all `1,000` PNGs into `.image_manager_v3.db` (`626,688` B + `-wal` `4,198,312` B).

---

## 5. Build Times & Compiler Warning Counts (`target_m2_4`, `sccache`)

| Command | Wall Time (`s`) | Exit Code | Warnings / Artifacts | `sccache` Notes |
|---|---|---|---|---|
| `npm run build` (Phase 1 frontend) | `14.563` (Vite `9.10`) | `0` | `0` TS errors · `dist/`: `6` files, `695,870` B | — |
| `cargo build --release -p comfy-view -j 4` | `468.986` (`7m 48s`) | `0` | **`0` warnings** · `42,330,112` B exe | `70.82%` Rust cache hit rate |
| `cargo build --release -p comfyview-gpui -j 4` | `456.784` (`7m 36s`) | `0` | **`0` warnings** · `75,437,056` B exe | `0.21%` hit rate (cold GPUI release in `target_m2_4`) |
| `cargo check -p comfyview-gpui --example phase2_bench -j 4` | `109.217` (cold) / `22.369` (warm) | `0` | **`0` warnings** | — |
| `cargo run --release -p comfyview-gpui --example phase2_bench -j 4` | `348.336` (compile `3m 15s` + run) | `0` | **`0` warnings** · full JSON suite pass | — |
