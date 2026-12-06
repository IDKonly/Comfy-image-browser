# Phase 1 Tauri Baseline Benchmarks (`comfy-view`)

Captured at Milestone `M1.4-Wire` (post-`crates/comfy-core`, `crates/prompt-engine`, `crates/mobile-core` wiring and React `src/` M1.4 hotfixes) prior to Phase 2 GPUI comparison.

All runtime metrics were measured from genuine `--release` execution of `src-tauri/examples/phase1_bench.rs` (preserved in git commit `8a733b4` prior to Tier-3 archival retirement) calling the exact `comfy-core` and `prompt-engine` APIs wrapped by `src-tauri` IPC handlers, against deterministic synthetic datasets generated in `$TEMP` and cleanly deleted upon completion.

---

## 1. Environment & Hardware Specs

| Component | Verified Specification |
|---|---|
| **OS** | Microsoft Windows 11 Pro (`10.0.26300`) |
| **CPU** | 13th Gen Intel Core i5-13600KF (6 cores / 12 logical processors) |
| **RAM** | 31.84 GiB |
| **GPU / VRAM / Driver** | NVIDIA GeForce RTX 4070 Ti (12,282 MiB VRAM, Driver `610.88`) |
| **Rust Toolchain** | `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `cargo 1.99.1 (5f94df478 2026-08-27)` |
| **Node / Frontend** | Node `v24.15.0`, Vite `5.4.21`, Vitest `2.0.0` |
| **Python / CUDA** | Python `3.12.3`, PyTorch `2.5.1+cu121` (`torch.cuda.is_available() == True`) |
| **Build Env** | `CARGO_TARGET_DIR=target_test_m1_4`, `SCCACHE_SERVER_PORT=4233` |

---

## 2. Synthetic Dataset & Reproduction Commands

### Dataset Specification (`seed = 20261129`)
- **Format Split (exact 70 / 20 / 10)**:
  - `35%` ComfyUI PNG (`tEXt` `prompt` + `workflow` JSON chunks)
  - `35%` Automatic1111 PNG (`parameters` alternating pre-IDAT `tEXt` and trailing post-IDAT `iTXt`)
  - `20%` Baseline JPEG (`APP1` `Exif\0\0` TIFF `UserComment`)
  - `10%` Lossless VP8L WebP (`VP8X` + `VP8L` + `EXIF` TIFF `UserComment`)
- **Resolutions**: SDXL dimensions cycling `832x1216`, `1152x896`, `1024x1024`, `768x1344`, `1216x832` (first `200` images use smooth multi-channel gradients for realistic thumbnail decode/resize/JPEG cost; remaining images use solid SDXL pixel buffers).
- **Prompt Batches & Vocabulary**: `batch_size = 4` (`250` batches for `N=1,000`; `2,500` batches for `N=10,000`) built over `120` deterministic Danbooru theme cores (`25–35` tags/prompt), `5` checkpoints, and `4` samplers across `10` subdirectories (including Unicode `한글_세트`).
- **Measured Corpus Sizes**:
  - `dataset_1k` (`1,000` images): `2,042.39 MiB`
  - `dataset_10k` (`10,000` images): `20,311.12 MiB`
  - Combined deterministic generation wall time: `22,920.92 ms` (`22.92 s`)
- **Isolation & Cleanup**: All synthetic datasets, temp SQLite DBs, and temp thumbnail caches were created inside `%TEMP%\comfyview_bench_phase1_*` and **deleted cleanly** at the end of the run (`0` leftover temp directories). `AiComposerService` ran with `no_ledger: Some(true)` against `%APPDATA%\com.kill9.comfyview\preference-lab\v3\lm_lora_suite` read-only without modifying `%APPDATA%`.

### Reproduction Commands
```powershell
$env:CARGO_TARGET_DIR = "e:\GEMINI workspace\Comfy image browser\target_test_m1_4"
$env:SCCACHE_SERVER_PORT = "4233"

cargo run --release -p comfy-view --example phase1_bench -j 4
cargo check --workspace --tests -j 4
cargo check -p comfy-view --example phase1_bench -j 4
cargo test --workspace --lib -j 4
cargo test -p nas-feed -j 4
npx tsc --noEmit
npx vitest run
npm run build
```

---

## 3. Runtime Benchmark Results

### 3.1 Folder Scan (`comfy_core::scanner`, Cold vs Incremental DB v3)

| Dataset | Scenario | Listing + JSON (`ms`) | JSON Payload (`bytes`) | Full Index / Reconcile (`ms`) | Throughput (`images/sec`) |
|---|---|---|---|---|---|
| `N = 1,000` (`2,042.39 MiB`) | Cold Scan | `61.18` | `177,399` | `1,189.77` | `840.50` |
| `N = 1,000` | Incremental (`0%` changed) | `1.92` | `177,271` | `2.02` | — |
| `N = 1,000` | Incremental (`1%` = `10` added) | `3.40` | — | `13.68` | — |
| `N = 10,000` (`20,311.12 MiB`) | Cold Scan | `21.20` | `1,782,200` | `9,926.30` | `1,007.43` |
| `N = 10,000` | Incremental (`0%` changed) | `16.48` | `1,782,071` | `17.76` | — |
| `N = 10,000` | Incremental (`1%` = `100` added) | `20.84` | — | `189.06` | — |

### 3.2 Prompt Search (FTS5 + Tag Filter + Autocomplete)

Measured after `20` warmup queries across `200` iterations (`ms`).

| Dataset | Query / API | Hits | `p50` (`ms`) | `p95` (`ms`) | `p99` (`ms`) | `max` (`ms`) |
|---|---|---|---|---|---|---|
| `N = 1,000` | `DB::search("1girl, smile")` [single subdir] | `75` | `0.243` | `0.421` | `0.462` | `0.561` |
| `N = 1,000` | `DB::search("1girl, -monochrome")` [literal FTS5¹] | `0` | `0.059` | `0.109` | `0.133` | `0.199` |
| `N = 1,000` | `DB::search("1girl, classroom")` [single subdir] | `25` | `0.248` | `0.425` | `0.478` | `0.548` |
| `N = 1,000` | `DB::search("ab")` [`<3`-char `LIKE` fallback] | `28` | `0.082` | `0.109` | `0.143` | `0.148` |
| `N = 1,000` | `DB::search_advanced("classroom", model, sampler, recursive)` | `52` | `0.226` | `0.260` | `0.338` | `0.480` |
| `N = 1,000` | `suggest_tags("blon", recursive)` [warm cache²] | `3` | `0.0007` | `0.0009` | `0.0010` | `0.0094` |
| `N = 10,000` | `DB::search("1girl, smile")` [single subdir] | `750` | `2.777` | `4.246` | `4.770` | `5.483` |
| `N = 10,000` | `DB::search("1girl, -monochrome")` [literal FTS5¹] | `0` | `0.131` | `0.232` | `0.280` | `0.347` |
| `N = 10,000` | `DB::search("1girl, classroom")` [single subdir] | `250` | `1.457` | `2.551` | `2.975` | `3.126` |
| `N = 10,000` | `DB::search("ab")` [`<3`-char `LIKE` fallback] | `257` | `0.991` | `1.504` | `1.886` | `2.324` |
| `N = 10,000` | `DB::search_advanced("classroom", model, sampler, recursive)` | `500` | `2.080` | `3.277` | `3.658` | `4.048` |
| `N = 10,000` | `suggest_tags("blon", recursive)` [warm cache²] | `3` | `0.0004` | `0.0005` | `0.0005` | `0.0006` |

> ¹ `DB::search` quotes comma-separated terms as literal FTS5 trigram strings (`"-monochrome"`), so `-tag` exclusion returns `0` hits when `"-monochrome"` is absent from prompts.  
> ² Cold uncached `suggest_tags("blon", recursive)` latency: `13.638 ms` (`N=1,000`) and `181.133 ms` (`N=10,000`).

### 3.3 Thumbnail Decode / Serve (`ThumbScheduler` Disk-JPEG Pipeline)

Tested on `200` mixed SDXL gradient images (`140` PNG, `40` JPEG, `20` WebP) at `size = 512`, `ThumbPriority::Visible`, `max_concurrent_decodes = 4`. Average cached JPEG size: `31,098` bytes.

| Metric | Measured Result |
|---|---|
| **Cold Sequential (`200` images)** | Total `2,069.21 ms` · Mean `10.345 ms` · `p50 9.800 ms` · `p95 13.706 ms` · `p99 15.172 ms` |
| **Cold Concurrent Batch (`8` caller threads / `4` workers)** | Total `672.01 ms` · Throughput **`297.61 thumbs/sec`** |
| **`get_image_dimensions_batch(1,000)`** | `8.857 ms` |
| **Warm Cache Hit (`request_file`, `200` images)** | `p50 0.115 ms` · `p95 0.211 ms` · `p99 0.292 ms` |
| **Disk JPEG Readback (`asset://` IPC equivalent)** | `p50 0.063 ms` · `p95 0.490 ms` |

### 3.4 Compare Follow Lookup (`pair_images_by_prompt` & `get_workflow_summary`)

| Operation | Matched | Cold (`ms`) | Warm `p50` (`ms`) | Warm `p95` (`ms`) | Warm `p99` (`ms`) | Warm `max` (`ms`) |
|---|---|---|---|---|---|---|
| `pair_images_by_prompt` (`500 vs 1,000`, `threshold=0.5`, `50` warm runs) | `500` | `36.104` | `25.235` | `28.978` | `29.655` | `29.655` |
| `pair_images_by_prompt` (`500 vs 10,000`, `threshold=0.5`, `50` warm runs) | `500` | `194.518` | `137.140` | `162.079` | `169.673` | `169.673` |
| `get_workflow_summary` (`200` ComfyUI PNGs, `4` nodes/image) | `200` | — | `0.042` (`mean 0.052`) | `0.071` | `0.357` | — |

### 3.5 `AI Composer` (`ml_worker.py` via `AiComposerService`)

Configured with `no_ledger: Some(true)` and `idle_unload_secs: Some(5.0)` against real `lm_lora_suite` (`cuda+qwen3` active on RTX 4070 Ti).

| Step / Metric | Latency (`ms`) | System GPU VRAM (`nvidia-smi`) | PyTorch CUDA (`allocated` / `reserved`) | Loaded / Process Verification |
|---|---|---|---|---|
| **Baseline** | — | `3,087 MiB` | — | `0` `ml_worker` `python.exe` |
| **Cold Spawn + `ping()`** | `365.23` | — | — | `ok: true, pid: 39212` |
| **Cold `status()`** (imports `torch`, 60s timeout) | `18,792.19` | — | `0.0 MiB` / `0.0 MiB` | `cuda.available: true` |
| **Cold `lora_produce(count=20)`** | `47,373.37` | `4,899 MiB` (`+1,812 MiB`) | `1,268.15 MiB` / `1,588.0 MiB` | `["MultiLoRAArmProducer(cuda+qwen3)"]` |
| **Warm `lora_produce(count=20)` (3 runs)** | `1,855.61`, `1,458.21`, `1,885.88` (**`mean 1,733.23`**, **`p50 1,855.61`**) | Peak `4,989 MiB` (`+1,902 MiB`) | `1,306.33 MiB` / `1,680.0 MiB` (`max_alloc 1,617.44 MiB`) | `["MultiLoRAArmProducer(cuda+qwen3)"]` |
| **Explicit `unload_vram()`** | `1,550.98` | `3,335 MiB` (`-1,654 MiB` vs peak) | `9.13 MiB` / `22.0 MiB` | `loaded: []` |
| **Idle VRAM Unload** (`idle_unload_secs=5.0`, `sleep 7s`) | — | `3,332 MiB` | `9.13 MiB` / `22.0 MiB` | `pre: ["MultiLoRAArmProducer(cuda+qwen3)"]` -> `post: []` |
| **`cancel_active_ml()` during `count=200`** | **`1.33`** | Final `3,089 MiB` (baseline) | — | `aborted: true`, **`0` lingering `python.exe`** |

---

## 4. Build, Test Times & Compiler Warning Counts

| Command | Wall Time (`s`) | Exit Code | Warnings / Counts |
|---|---|---|---|
| `cargo check --workspace --tests -j 4` | `36.896` | `0` | **`0` warnings** |
| `cargo check -p comfy-view --example phase1_bench -j 4` | `3.435` | `0` | **`0` warnings** |
| `cargo test --workspace --lib -j 4` | `31.817` | `0` | **`575` passed, `0` failed, `0` ignored** (`comfy-core` `178`, `comfy-view` `9`, `mobile-core` `35`, `prompt-engine` `353`)¹ |
| `cargo test -p nas-feed -j 4` | `2.277` | `0` | **`11` passed, `0` failed, `0` ignored** |
| `npx tsc --noEmit` | `11.215` | `0` | `0` TypeScript errors |
| `npx vitest run` | `32.093` (Vitest `23.27`) | `0` | **`45` test files passed, `291` tests passed** |
| `npm run build` | `12.167` (Vite `6.48`) | `0` | `dist/`: `6` files, `695,705` bytes (`679.40 KiB`) |

> ¹ Note: In an initial combined run, `prompt_engine` exited `0xC0000374` (`STATUS_HEAP_CORRUPTION`) during test-harness teardown after printing `353` individual test results. Both a targeted `cargo test -p prompt-engine --lib -j 4` rerun (`353 passed` in `2.67 s`) and a full `cargo test --workspace --lib -j 4` rerun (`575 passed` in `31.817 s`) subsequently completed with exit code `0`.
