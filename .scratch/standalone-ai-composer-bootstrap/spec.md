# Standalone Taste-Free AI Composer, On-Demand Bootstrap & User LoRA Personalization Workflow

Status: ready-for-agent

## Problem Statement

When a new user downloads ComfyView via a portable `.exe`/`.zip` or Windows installer onto a clean PC, `AI Composer` inside the `Prompt Studio` **Overlay** cannot generate prompts or train personalized adapters out of the box for four reasons:

1. **Missing Python & PyTorch Environment on Clean PCs**: A fresh Windows machine has no Python interpreter, no PyTorch runtime, and potentially no Visual C++ Redistributable installed, causing the resident ML worker to fail on launch unless the user manually provisions a compatible Python virtual environment.
2. **Distribution Size vs Single-File Portability Trade-Off**: Embedding a multi-gigabyte PyTorch CUDA runtime directly inside every core download inflates the base application from `~75 MB` to nearly `2 GB` (and hits Windows PE single-file `.exe` loader limits), yet portable users still need a one-click way to enable `AI Composer` on a bare PC, while air-gapped/offline users need a turnkey offline installer.
3. **No Shipped Taste-Free Base Generator**: Current-generation `MultiLoRAGPT` weights and vocabulary corpus are not distributed with releases, previous local checkpoints coupled the base Danbooru transformer with the original author's personal **Keep**, **Trash**, `tag screening`, preference critic weights, and personal tag-dislike rules, and the draft planner crashes when `keep`/`ts` corpus rows are empty.
4. **Author-Coupled Retraining Workflow**: The self-improvement retraining pipeline assumes hardcoded drive paths, legacy external JSONL prompt exports, a retired CLI binary, and pre-existing rows across all three adapter splits (`ts`, `keep`, `fail`) plus historical render ledgers. A new user curating their own images into **Keep** (`_Keep`) and **Trash** (`_Trash`) folders inside the **Desktop Workspace** cannot bootstrap their first personal LoRA adapters or reset back to a clean base model.

## Solution

Deliver a zero-configuration `AI Composer` experience across **two complementary release tracks** backed by a taste-free current-generation Danbooru Base Model and a self-contained user LoRA training workflow:

1. **Unified Lightweight Releases (`~75 MB` Portable `.exe`/`.zip` & Standard `Setup.exe`) with User-Consented On-Demand GitHub Bootstrap**: Keep the default portable executable and standard installer fast and lightweight (`~75 MB`). When the user activates `AI Composer` and no local ML runtime/base model pack is installed yet, present a **Confirmation Dialog** requesting explicit permission—showing exact download sizes, GPU-detected runtime tier options (`CUDA GPU` vs `Lightweight CPU`), target storage location, and an `Import Offline Pack (.zip)` option—then automatically download the version-pinned packs from GitHub Releases, verify SHA-256 checksums, extract atomically, and start `AI Composer`.
2. **Separate Full Offline Windows Installer (`Full-Offline-Setup.exe`)**: Publish a dedicated all-in-one offline installer asset on every GitHub Release that pre-bundles the application, worker scripts, offline Danbooru tag dictionary, Taste-Free Base Suite, and isolated portable Python/PyTorch runtime (including Visual C++ runtime DLLs) so air-gapped or zero-internet Windows PCs work immediately after installation with zero network requests.
3. **Taste-Free Current-Generation Danbooru Base Model**: Distribute an immutable `base_suite` trained exclusively on clean Danbooru tag distributions (`MultiLoRAGPT` with zeroed LoRA weights `0.0`, neutral scene-skeleton templates, and bundled offline `danbooru.csv`), retaining objective anatomical/scene grammar and drawing-defect protection while removing all author taste bias.
4. **End-to-End User LoRA Personalization & Reset Workflow**: Enable users to curate folders anywhere in their configured output root or ComfyView Authorized Library Folders using **Keep** (`_Keep`), **Trash** (`_Trash`), and root `Pass` images, run `Retrain & Verify` to train modular LoRA adapters (`LoRA_keep` + `Keep > Pass` DPO, `LoRA_fail`, optional `LoRA_ts`) on top of the frozen Danbooru Base Model, store all mutable user state in `%APPDATA%`, and roll back snapshots or **Reset to Base Model** via a **Confirmation Dialog**.

## User Stories

1. As a user downloading the lightweight portable `comfyview-gpui.exe` (or standard `~75 MB` `Setup.exe`), I want core image browsing, **Triage** (**Keep** / **Trash**), **Compare**, **Image Tools**, **Mobile Feed**, and pure-Rust `Prompt Studio` tabs (`Workshop`, `Tag Taxonomy`, `Recombiner`) to run immediately with a small download footprint, so that I do not have to download gigabytes unless I use `AI Composer`.
2. As a user on a clean Windows PC with nothing pre-installed who opens `AI Composer` in a lightweight portable or standard build, I want ComfyView to ask my permission via a clear **Confirmation Dialog** before downloading anything, showing exact download sizes and destination folder, so that multi-hundred-megabyte or gigabyte downloads never happen without my explicit consent.
3. As a user approving the on-demand `AI Composer` setup dialog on an NVIDIA GPU PC, I want the dialog to automatically recommend the `CUDA GPU Runtime` pack while still allowing me to choose the smaller `CPU Runtime` pack, so that I get hardware acceleration by default or can save disk space if I prefer.
4. As a user approving the on-demand `AI Composer` setup dialog on a PC without an NVIDIA GPU (CPU-only, AMD, or Intel graphics), I want the dialog to automatically recommend the `Lightweight CPU Runtime` pack (`~150 MB`), so that I do not waste bandwidth or disk space downloading unused CUDA libraries.
5. As a user downloading the `AI Composer` runtime and base model packs from GitHub Releases inside the app, I want to see live download and extraction progress with an instant `Cancel` button, and have SHA-256 checksums verified before activation, so that interrupted or corrupted downloads never leave a broken installation.
6. As a portable user running `comfyview-gpui.exe` from a writable external SSD or portable folder, I want the option in the setup dialog to install the downloaded `AI Composer` runtime/model pack either into `%APPDATA%` or beside `comfyview-gpui.exe`, so that I can carry a self-contained portable folder across PCs if desired.
7. As a user on an air-gapped or offline Windows PC, I want a separate `Full-Offline-Setup.exe` release installer that pre-bundles the application, Visual C++ runtime DLLs, portable Python/PyTorch runtime, and Taste-Free Danbooru Base Model, so that `AI Composer` works immediately offline with zero downloads.
8. As an offline user who already has the lightweight portable `comfyview-gpui.exe` and transferred the GitHub Release pack `.zip` files via USB drive, I want an `Import Offline Pack (.zip)` action inside the `AI Composer` setup dialog that verifies SHA-256 integrity and installs from local disk, so that even lightweight builds can be provisioned offline.
9. As a user with an older NVIDIA GPU driver that is incompatible with the bundled PyTorch CUDA version, I want `device="auto"` to catch CUDA initialization or allocation failures at runtime and fall back seamlessly to CPU execution with a clear status notice, so that `AI Composer` never crashes on outdated drivers.
10. As a user whose PC already has a broken global Python installation or conflicting `PYTHONPATH` environment variables, I want the portable Python runtime to execute in strict site isolation with bytecode writing suppressed on read-only directories, so that host Python settings never break `AI Composer`.
11. As a user launching ComfyView from a Start Menu shortcut, desktop icon, or arbitrary command-line working directory, I want all bundled or portable runtime, script, dictionary, and base-suite paths resolved strictly relative to the executable location (`current_exe`) and `%APPDATA%` rather than the current working directory, so that `AI Composer` works reliably regardless of how the app was launched.
12. As a **Desktop Workspace** user who does not open or run `AI Composer`, I want the Python ML worker to remain lazily unspawned at startup even after the runtime pack is installed, so that cold startup stays instant and uses zero extra RAM or GPU VRAM.
13. As a new creator clicking `Produce` in `AI Composer` for the first time after setup, I want prompts generated purely from the current-generation Danbooru Base Model with zero pre-baked personal taste from the software author, so that initial prompts reflect neutral Danbooru tag grammar rather than someone else's preferences.
14. As a new creator generating prompts from the taste-free Base Model, I still want objective drawing-error tags (such as broken anatomy or extra limbs) and physically impossible body/wardrobe collisions filtered out automatically, so that base prompts produce coherent images without imposing subjective taste bans.
15. As a creator who dislikes specific content tags, I want subjective tag bans to come exclusively from my own `AI Composer` ban input and synchronized `Workshop` filter rules rather than hardcoded author dislike lists, so that I control all content preferences.
16. As an offline creator on a fresh setup, I want character, copyright, and artist tag categories recognized immediately via the bundled `danbooru.csv` dictionary fallback, so that unrequested copyrighted character names do not leak into generic prompts.
17. As a user who installed ComfyView under a protected OS directory such as `C:\Program Files`, I want all mutable caches, lexicon updates, generated-prompt ledgers, SQLite databases, on-demand packs (when install root is read-only), and retrained LoRA checkpoints written strictly under `%APPDATA%`, so that `AI Composer` never fails with permission errors.
18. As a creator viewing the `AI Composer` `Self-Improve` tab, I want to see clear status badges showing active model state (`Danbooru Base (Taste-Free)` vs `Personalized Multi-LoRA`), runtime source (`Portable Runtime` vs `Custom Python`), and active compute device (`CUDA` vs `CPU`), so that I always know the exact state of the generator.
19. As a creator curating images in **Triage**, **Single**, **Batch**, or **Compare** views, I want my **Keep** moves (`_Keep`), **Trash** moves (`_Trash`), and remaining root images (`Pass`) across PNG, JPEG, and WebP files to serve directly as training inputs without any external export tool, so that everyday curation prepares my LoRA dataset automatically.
20. As a creator storing images in custom drives or folders, I want `AI Composer` to discover candidate sorted folders from both a configurable training scan root in the UI and my registered ComfyView Authorized Library Folders, so that no hardcoded drive paths are ever required.
21. As a creator training my first personal LoRA after curating only **Keep** images (with zero `tag screening` folder and zero **Trash** images), I want `Retrain & Verify` to train `LoRA_keep` cleanly while skipping empty splits (`LoRA_ts`, `LoRA_fail`) at `0.0` weight, so that partial curation never crashes.
22. As a creator who curates both **Keep** (`_Keep`) and root `Pass` images in checked folders, I want `LoRA_keep` to run `Keep > Pass` Direct Preference Optimization (DPO) automatically when sufficient pairs exist and skip DPO cleanly below threshold, so that fine-grained preference ranking is learned safely.
23. As a creator who moves failed renders into **Trash** (`_Trash`), I want `LoRA_fail` to learn negative repulsion weights once enough **Trash** examples exist, so that future prompts avoid tag combinations that fail in my workflow.
24. As a creator accumulating larger curation history across batches, I want the Failure/Preference Critic to remain taste-neutral below minimum sample thresholds and train a personalized critic checkpoint in `%APPDATA%` once enough **Keep** and **Trash** samples exist, so that early small batches do not overfit.
25. As a creator running `Retrain & Verify` for the first time from the taste-free Base Model, I want the offline safety gate to validate finite loss, held-out user NLL improvement over pure Base (`w = 0`), diversity bounds, and near-copy limits while activating calibrated policy weights for my newly trained LoRAs, so that valid cold-start personalization promotes reliably.
26. As a creator who retrains iteratively over time, I want atomic backup snapshots created before every promotion and one-click rollback that unloads GPU VRAM before restoring checkpoints, so that I can safely revert any unwanted training round.
27. As a creator who wants to discard learned taste and return to neutral Danbooru generation, I want a `Reset to Base Model` button guarded by a **Confirmation Dialog** that archives my current user suite into a recoverable backup snapshot and restores pure Taste-Free Base Mode, so that resetting is safe and reversible.
28. As a power user or release maintainer, I want custom Python path overrides to remain supported in settings, and I want automated release tooling that builds and verifies a zero-personal-data Base Suite alongside version-pinned GitHub Release packs and the Full Offline Installer within GitHub's `< 2.0 GiB` per-asset limit.

## Implementation Decisions

### 1. Two-Track Release Distribution & User-Consented On-Demand Bootstrap
- **Track 1 — Unified Lightweight Releases (`~75 MB`)**:
  - Both the portable distribution (single `comfyview-gpui.exe` or lightweight `.zip`) and the standard `ComfyView-Setup.exe` installer ship only the native Rust application without pre-bundling the gigabyte PyTorch runtime.
  - Pure-Rust features (all 4 library views, **Triage**, **Keep**/**Trash**, **Image Tools**, **Mobile Feed**, `Workshop`, `Tag Taxonomy`, `Recombiner`, and ComfyUI HTTP status/submission) work immediately with zero downloads.
- **Track 2 — Full Offline Installer (`ComfyView-Full-Offline-Setup.exe`)**:
  - Every GitHub Release also publishes a dedicated full offline installer that pre-bundles the native executable, worker scripts, offline `danbooru.csv`, immutable Taste-Free `base_suite`, and the isolated portable Python 3.12 + PyTorch CUDA/CPU runtime (including Visual C++ Redistributable DLLs).
  - Unused heavyweight CUDA libraries never invoked by 1D Transformer operations (such as vision convolution, FFT, sparse matrix, and solver DLLs) are pruned during packaging and compressed with Inno Setup `LZMA2` solid compression (using multi-part `< 2.0 GiB` `.bin` slices only if total compressed payload approaches GitHub Releases' `2.0 GiB` per-asset ceiling).
- **On-Demand GitHub Releases Bootstrap Engine (Pure Rust)**:
  - When `AI Composer` ML features (`Produce` or `Retrain & Verify`, or explicit `Install AI Composer Pack` CTA in the `AI Composer` empty/uninstalled state) are invoked and either the Python runtime or `base_suite` + worker scripts are absent, the UI opens a blocking **Confirmation Dialog** (`ADR-0001` compliant) rather than downloading silently.
  - The dialog displays:
    1. Required components and exact download byte sizes from the version-pinned release manifest (`Base Model + Tag Dictionary + Worker Scripts Pack` ~45–55 MB, plus runtime pack if no custom Python override is configured).
    2. Hardware-detected runtime tier choice: `CUDA GPU + CPU Fallback Runtime` (pre-selected when an NVIDIA GPU adapter/driver is detected on Windows) vs `Lightweight CPU-Only Runtime` (~150 MB, pre-selected when no NVIDIA GPU is present).
    3. Writable install target: `%APPDATA%\com.kill9.comfyview\ai-composer` by default (mandatory when the executable resides in a non-writable directory like `C:\Program Files`), with an optional `<exe_dir>\ai-composer` portable target enabled when the executable's parent directory is writable.
    4. Secondary action: `Import Offline Pack (.zip)` allowing selection of locally downloaded GitHub Release pack archives on air-gapped PCs.
  - Upon confirmation, an async Rust bootstrapper streams the version-pinned GitHub Release assets (`v<CARGO_PKG_VERSION>`, supporting multi-part shard concatenation if split) to `.part` files with live progress percentage, byte throughput, and instant `CancellationToken` abort/cleanup; verifies **SHA-256 cryptographic hashes** against embedded manifest digests; extracts into a temporary staging folder; runs a fast `ml_worker` `ping` health check; and atomically renames the pack into place.

### 2. Portable Python Runtime Isolation & Windows Hardening
- **Self-Contained Runtime**: The portable Python 3.12 runtime includes Microsoft Visual C++ Redistributable DLLs (`vcruntime140.dll`, `vcruntime140_1.dll`, `msvcp140.dll`, `concrt140.dll`), `torch`, `numpy`, and lightweight `safetensors` + `tokenizers` wheels. Binary ROC-AUC calculation in the critic trainer uses pure NumPy rank-sum statistics so zero `scikit-learn` or `scipy` dependencies exist anywhere on the runtime path.
- **Site & Bytecode Isolation**: Spawning the portable Python runtime enforces `PYTHONNOUSERSITE=1`, `-B` (`PYTHONDONTWRITEBYTECODE=1`), `-X utf8`, `._pth` site isolation, and a clean `PYTHONPATH` containing only the resolved ComfyView worker script roots so broken system Python installations or read-only `Program Files` folders never cause import or `.pyc` write errors.
- **`current_exe()`-Anchored Path Resolution**: All lookups for pre-bundled or portable-adjacent resources (`python`, worker scripts, `base_suite`, `danbooru.csv`, and `--lexicon` binary self-invocation via injected executable path environment variable) anchor strictly to `std::env::current_exe()` and `%APPDATA%`, never `std::env::current_dir()`.
- **Python & Pack Discovery Precedence**:
  1. Explicit user Python override in `AI Composer` settings (validates immediately and surfaces an actionable error if invalid).
  2. `COMFYVIEW_PYTHON` / `COMFYVIEW_TOOLS_DIR` environment overrides (for automated test harnesses and development).
  3. Pre-bundled or portable pack beside `current_exe()`.
  4. On-demand installed pack under `%APPDATA%\com.kill9.comfyview\ai-composer`.
  5. Local development workspace virtualenvs and `PATH` fallback (only when development script tree is present; otherwise prompts the On-Demand Setup **Confirmation Dialog**).
- **Resilient GPU-to-CPU Runtime Fallback**: In `device="auto"` mode, if `torch.cuda.is_available()` is false **or** CUDA kernel/tensor initialization fails at runtime due to an outdated NVIDIA driver, the resident worker catches the CUDA initialization error, logs a warning, unloads partial CUDA context, and transparently retries on `"cpu"`, reporting `cpu (CUDA driver fallback)` in status metadata.

### 3. Taste-Free Current-Generation Base Suite & Layered Read-Only Storage
- **Immutable Base Suite Contents**: `base_suite` ships:
  - `best.pt`: Current-generation `MultiLoRAGPT` (6 layers, 384d, 6 heads, compositional head/modifier/facet embeddings, plus `ts`, `keep`, and `fail` LoRA adapter slots initialized to exact zeros) trained exclusively on the filtered Danbooru tag pool (`danbooru` split).
  - `corpus.json`: Unified Danbooru vocabulary, compositional factor tables, canonical step metadata, and neutral Danbooru scene-skeleton rows (`split = "danbooru_plan"`) for `solo` and `pair` casts with **zero** personal `ts`, `keep`, or `fail` rows.
  - `policy.json`: Neutral base weights (`w_ts = 0.0`, `w_keep = 0.0`, `w_fail = 0.0`, `w_ml_step = 0.0`, `novel_bonus = 0.0`, explore arms inactive).
  - `active_meta.json`: Metadata marking `mode = "base"` and base model schema version.
- **Bundled Offline `danbooru.csv` Fallback**: Included in the Base Model Pack (and Full Offline Installer) as a read-only fallback whenever `%APPDATA%\com.kill9.comfyview\tags\danbooru.csv` is absent, enabling offline character/copyright/artist category detection and `Workshop` tag rules immediately.
- **Objective Quality vs Subjective Taste Separation**:
  - Objective drawing-defect/anomaly suppression and physical body/wardrobe scene-compiler rules remain active in Base Mode.
  - Hardcoded author-personal tag dislikes are removed from unconditional generator masks and delegated strictly to user `AI Composer` ban inputs and `Workshop` filter rules.
  - Pre-baked author preference critic and reranker weights are not applied in Base Mode (`w_ml_step = 0.0` until the user trains a personalized critic checkpoint in `%APPDATA%`).
- **Strict Read-Only Seed + `%APPDATA%` Mutable Overlay**: Active suite lookup checks `%APPDATA%\com.kill9.comfyview\preference-lab\v3\lm_lora_suite` first and falls back read-only to `base_suite`. All mutable lexicon caches, producer diversity states, SQLite ledgers, and user-trained `lm_lora_suite` / `kb` checkpoints write exclusively under `%APPDATA%`.

### 4. Cold-Start Scene Skeleton Planning in the Generator
- **Fallback Plan Pool**: Per-cast draft planning (`solo`, `pair`) draws from user-curated `keep`/`ts` corpus rows when populated and automatically falls back to neutral `danbooru_plan` skeletons when user rows for that cast are empty or below minimum diversity floor.
- **Character-Neutral Base Sampling**: When sampling a `danbooru_plan` skeleton without an explicit user `Character` lock, named character tags (`category == 4`) are stripped from step-0 prefixes so Base Mode produces varied generic character/scene prompts rather than unrequested copyrighted characters.

### 5. Self-Contained User Curation & Cold-Start LoRA Retraining Pipeline
- **Configurable Folder Discovery & Direct DB/Metadata Prompt Lookup**:
  - `AiComposerSettings` persists an optional user-configurable `training_output_dir` (no hardcoded author drive paths) and discovers candidate folders across both `training_output_dir` and ComfyView's Authorized Library Folders containing curated `_Keep` or `_Trash` subdirectories.
  - Prompt extraction queries ComfyView's SQLite `v3` library database across `.png`, `.webp`, `.jpg`, and `.jpeg` files with direct on-disk image metadata parsing fallback—requiring zero legacy `requests_*.jsonl` exports or `preference-lab.exe`.
- **Graceful Partial-Split LoRA Training**:
  - Loads frozen Danbooru Base weights and evaluates each split (`ts`, `keep`, `fail`) against a minimum viable row threshold (with `>= 1` held-out validation floor to prevent zero-division on small datasets).
  - Trains populated rank-24 LoRA adapters, cleanly skips empty/sub-threshold splits at `0.0` weight, runs `Keep > Pass` DPO on `LoRA_keep` when sufficient `Pass` pairs exist (skipping gracefully otherwise), and returns a clear user guidance error if `Retrain & Verify` is clicked with zero curated samples checked.
- **Thresholded User Critic & Cold-Start Safety Gate**:
  - Trains a user-specific `failure_ml.pt` (and optional `qwen_reranker.pt` when local ComfyUI Qwen3 encoder files exist on CUDA) inside `%APPDATA%\...\v3\kb\` once minimum **Keep** and **Trash** sample thresholds are met; stays neutral (`w_ml_step = 0.0`) below threshold.
  - On cold-start transition from Base Mode, activates calibrated non-zero policy weights for whichever adapters were trained, verifies finite losses, held-out user NLL gain over pure Base (`w = 0`), healthy tag diversity, and bounded near-copy rate across `100` simulated prompts, and promotes atomically into `%APPDATA%\...\lm_lora_suite`.

### 6. Reset to Base Model & `Prompt Studio` Overlay Controls
- **Atomic `reset_to_base` Operation**: Unloads resident ML worker VRAM, archives the active user suite and user critic checkpoints into a timestamped `prev_before_reset_*` snapshot in `%APPDATA%`, removes active user overrides so resolution immediately reverts to `base_suite`, and logs `reset_to_base` in `retrain_history`.
- **UI Controls (`ADR-0001` Compliant)**:
  - When ML packs are uninstalled in a lightweight build, `AI Composer` shows a clear `Set Up AI Composer` empty-state card (and triggers the setup **Confirmation Dialog** if `Produce`/`Retrain` is clicked).
  - Displays active model state (`Danbooru Base (Taste-Free)` vs `Personalized Multi-LoRA`), runtime tier/device badge, training root folder picker + Authorized Folders integration, and a `Reset to Base` button gated by a blocking **Confirmation Dialog**.

### 7. Release Automation & Base Suite Sanitizer
- **Base Suite Sanitizer**: Automated build step compiles `base_suite` from the Danbooru tag pool and asserts zero personal `ts`/`keep`/`fail` corpus rows, exact-zero LoRA tensors in `best.pt`, and zeroed taste weights in `policy.json`.
- **Release Asset Matrix**: CI/Release automation publishes:
  1. Lightweight portable archive / executable (`~75 MB`) and lightweight `ComfyView-Setup.exe`.
  2. Version-pinned on-demand GitHub Release packs (`ai-composer-base-pack`, `ai-composer-runtime-cpu`, `ai-composer-runtime-cuda` + signed/pinned SHA-256 `ai-composer-manifest.json`, every asset `< 2.0 GiB`).
  3. Separate `ComfyView-Full-Offline-Setup.exe` pre-bundling everything for offline machines, smoke-tested in CI with system Python removed from `PATH` and `CWD` set outside the install directory.

## Testing Decisions

### Principles for Good Tests
- Tests must verify **observable external behavior and invariants** across public boundaries—consent gating (zero network activity before user confirmation), SHA-256 mismatch rejection, CWD-independent execution with `PATH` stripped of system Python, immutability of read-only `base_suite` directories, absence of hardcoded author taste bans, tag-distribution shifts after user LoRA promotion, and VRAM unload before rollback/reset—never internal tensor layouts or private helpers.

### Primary Seam 1: End-to-End `AiComposerService` & Bootstrapper ↔ Resident ML Worker Seam (Isolated Clean Workspace)
- Tested inside an isolated temporary `%APPDATA%` and read-only install directory with system `PATH` stripped of Python and `CWD` set to an unrelated temp folder:
  1. **On-Demand Bootstrap & Offline Pack Import**: Serves versioned model/runtime pack archives from a local loopback HTTP server (simulating GitHub Releases) and via local offline `.zip` import; verifies SHA-256 verification rejects tampered archives and cleans up `.part` files, cancelled downloads leave zero partial state, valid bootstrap provisions the runtime + `base_suite` cleanly, and Full-Offline pre-bundled layouts bypass network calls completely.
  2. **Taste-Free Cold-Start Generation**: Verifies `retrain_status` reports `Danbooru Base`, `produce` immediately generates valid `solo` and `pair` Danbooru prompts offline without character leakage or author dislike bans, and a read-only install directory triggers zero write attempts (including zero `.pyc` or lexicon cache writes).
  3. **First-Time Partial-Split User LoRA Retraining**: Curates synthetic images (PNG/WebP/JPEG) into `_Keep`, `_Trash`, and root `Pass` folders (covering Keep-only cold start with zero `tag screening`/`_Trash` as well as Keep + Trash + Pass), marks the folder done, runs `retrain_run` without legacy `requests_*.jsonl`, verifies empty splits are skipped safely, promotes a personalized user suite to `%APPDATA%`, activates non-zero policy weights, and shifts `produce` outputs toward kept tags and away from trashed tags.
  4. **Snapshot Rollback & Reset to Base**: Verifies `reset_to_base` unloads resident VRAM, creates a recoverable `prev_before_reset_*` snapshot, restores Taste-Free Base Mode, and supports subsequent rollback to that snapshot.

### Secondary Seam 2: Desktop Workspace `Prompt Studio` Overlay Visual Controller Seam
- Tested via GPUI `VisualTestContext`:
  1. Rendering the uninstalled pack prompt and opening the on-demand setup **Confirmation Dialog** (verifying zero download starts when dismissed, tier selection between CUDA/CPU, live progress + cancel, and offline `.zip` import trigger).
  2. Displaying `Danbooru Base (Taste-Free)` vs `Personalized Multi-LoRA` badges, runtime/device provenance, and training root folder picker updates.
  3. Opening the **Confirmation Dialog** on `Reset to Base`, verifying cancel leaves state untouched and confirm invokes `reset_to_base`.

### Prior Art in the Repository
- **Tier 1 & Tier 2 `FA7` AI Composer End-to-End Suite**: Existing opaque-box JSON-RPC + `AiComposerService` + loopback HTTP mock tests in isolated temporary workspaces.
- **Python Self-Improvement Unit/Integration Suite**: Existing isolated `tempfile` tests for DPO updates, offline safety gate rules, and atomic snapshot rollback.
- **GPUI `Prompt Studio` Visual Controller Tests**: Existing `VisualTestContext` tests covering `AI Composer` async progress pumping, cancellation, and overlay/dialog state transitions.

## Out of Scope

- Cloud-hosted LLM inference APIs (all prompt generation and LoRA retraining execute locally on the user's CPU or GPU once provisioned).
- Silent background downloads of Python/PyTorch or model weights without explicit user approval through a **Confirmation Dialog**.
- Bundling ComfyUI itself, Stable Diffusion / SDXL / Anima image checkpoints, or the optional `~1.2 GB` `qwen_3_06b_base.safetensors` text-encoder backbone inside ComfyView installers.
- Fine-tuning or mutating the frozen Stage-1 Danbooru Base transformer weights on end-user machines (end-user training strictly updates modular rank-24 LoRAs and the lightweight critic on top of the frozen base).
- macOS or Linux desktop installer packaging for `AI Composer` (scope targets Windows x64 portable, lightweight installer, and full offline installer).

## Further Notes

- **Download Footprint Comparison**: Core lightweight app download remains `~75 MB`; on-demand Base Model + Tag Dictionary + Scripts pack is `~45–55 MB`; optional on-demand CPU runtime pack is `~150 MB`; on-demand pruned CUDA runtime pack or separate `Full-Offline-Setup.exe` is `~1.1–1.8 GB` (strictly `< 2.0 GiB` per GitHub Release asset).
- **Glossary & Spatial Density Alignment**: `Prompt Studio` (`AI Composer`) is an **Overlay** on the **Desktop Workspace**, while both the On-Demand Pack Installation consent prompt and `Reset to Base Model` prompt are blocking **Confirmation Dialogs** following `GLOSSARY.md` and `ADR-0001`.
