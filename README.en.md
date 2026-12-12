<div align="center">

# 🖼️ ComfyView

**Blazing-Fast Native Rust + GPUI AI Image Browser & Prompt Studio**
All-in-one desktop curation, wildcard engineering, and mobile Reels feed for ComfyUI & Automatic1111 creators

<p>
  <a href="./README.md">한국어</a> · <strong>English</strong>
</p>

<p>
  <a href="https://github.com/IDKonly/Comfy-image-browser/releases"><img src="https://img.shields.io/github/v/release/IDKonly/Comfy-image-browser?style=flat-square&color=4F46E5" alt="Latest Release" /></a>
  <a href="https://github.com/IDKonly/Comfy-image-browser/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/IDKonly/Comfy-image-browser/ci.yml?style=flat-square&label=CI" alt="CI Status" /></a>
  <img src="https://img.shields.io/badge/Rust-GPUI%20Direct3D%2011.1-0D9488?style=flat-square&logo=rust&logoColor=white" alt="Rust GPUI" />
  <img src="https://img.shields.io/badge/Platform-Windows%20%7C%20Linux%20NAS-334155?style=flat-square" alt="Platform" />
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MIT-D97706?style=flat-square" alt="MIT License" /></a>
</p>

<p>
  <a href="#-installation">Download &amp; Install</a> ·
  <a href="#-workflow-at-a-glance">Workflow</a> ·
  <a href="#-key-features">Features</a> ·
  <a href="#-measured-performance">Performance</a> ·
  <a href="#-detailed-guides">Guides</a>
</p>

<br />

<img src="./docs/assets/screenshots/single-view.png" alt="ComfyView Single View — FTS5 Search, GPU ZoomPan Viewport, and Metadata Inspector" width="100%" />

</div>

---

## Why ComfyView?

Browsing tens of thousands of AI-generated images in WebView or browser-based tools often means sluggish startup, heavy RAM usage, and sprawling disk thumbnail caches.
**ComfyView** is a **single-process Rust + GPUI (Direct3D 11.1) native desktop app** with zero WebView and zero Node.js runtime.

- **Instant Large-Folder Browsing**: Bidirectional **spread indexing** radiating outward from your active image, backed by SQLite `v3` FTS5 and a zero-disk GPU texture LRU cache.
- **Safe Non-Destructive Curation**: `_Keep` / `_Trash` moves, 50-step `Undo`, and confirmation-guarded `Auto-Classify`, `Move NSFW`, and `Move to NAS`.
- **End-to-End Prompt Engineering**: Distill thousands of prompts into structured `{a|b|c}` wildcards, organize tags via waterfall Taxonomy & Recombiner, and synthesize new prompts with the resident CUDA `AI Composer`.
- **Desktop-to-Mobile Continuity**: Continue curating from your phone with the built-in **Comfy Reels** server (or standalone Linux/Docker **`nas-feed`**) featuring swipe curation, SFW filtering, and real-time ComfyUI `LIVE` tracking.

---

## 🔄 Workflow at a Glance

ComfyView connects generation, high-speed culling, prompt engineering, post-processing, and direct ComfyUI dispatch into one closed feedback loop.

<p align="center">
  <img src="./docs/assets/workflow-diagram.png" alt="The ComfyView Creator Loop — Generate, Curate, Engineer Prompts, Polish and Loop Back" width="100%" />
</p>

---

## ✨ Key Features

### 1. Four Native Views & Prompt Diff (`Single · Batch · Triage · Compare`)
Your active image stays anchored as you switch modes. Jump effortlessly between cursor-anchored GPU zoom/pan (`Single`), distraction-free full-width Masonry culling (`Triage`), bulk multi-select (`Batch`), and synchronized 2-up/4-up comparison with live tag diffing (`Compare`).

<table>
  <tr>
    <td width="50%">
      <img src="./docs/assets/screenshots/batch-triage-grid.png" alt="Triage Masonry Grid" />
      <p align="center"><sub><b>Triage (`P`)</b> — Inspector-free full-width virtualized Masonry culling</sub></p>
    </td>
    <td width="50%">
      <img src="./docs/assets/screenshots/compare-diff.png" alt="Compare 2-up with Prompt Diff" />
      <p align="center"><sub><b>Compare (`C`)</b> — Synchronized 2-up/4-up comparison + live Prompt/Params Diff</sub></p>
    </td>
  </tr>
</table>

👉 [Full Guide: Views, Search, Folder Actions, NSFW Filter & Shortcuts](./docs/guides/en/features-and-shortcuts.md)

---

### 2. Prompt Studio (`Workshop · Tag Taxonomy · Recombiner · AI Composer`)
Powered by a single Rust SSOT engine (`crates/prompt-engine`), Prompt Studio combines Jaccard similarity clustering, Danbooru dictionary rules (`danbooru.csv`), waterfall Tag Taxonomy with Rust-computed `Reach`, Recombiner, and a resident PyTorch CUDA `AI Composer` (with idle VRAM auto-unload and Win32 Job Object instant cancellation).

<p align="center">
  <img src="./docs/assets/screenshots/prompt-studio.png" alt="Prompt Studio Workshop" width="96%" />
</p>

👉 [Prompt Studio Guide (Workshop · Taxonomy · Recombiner · AI Composer)](./docs/guides/en/prompt-studio.md)

---

### 3. Image Tools (`Batch Crop · Converter · Shrink`)
Prepare LoRA datasets and optimize archives without leaving the app: **Batch Crop** with smart snap guides, `2×2`/`3×3`/`4×4` grid presets, and live `W×H` badges; **Converter** for metadata-preserving PNG ↔ WebP batch conversion; and **Shrink** for PNG compression and workflow JSON cleanup.

<p align="center">
  <img src="./docs/assets/screenshots/image-tools-crop.png" alt="Image Tools Batch Crop Canvas" width="96%" />
</p>

---

### 4. Mobile Comfy Reels & Standalone NAS Server (`nas-feed`)
Step away from your desk and curate on your phone in a vertical Reels-style PWA. Swipe left/right to Trash/Keep, enable SFW filtering, and watch new ComfyUI generations stream in live via SSE **`LIVE`** mode.

<p align="center">
  <img src="./docs/assets/screenshots/mobile-reels.png" alt="Mobile Comfy Reels Browse and Feed UI" width="76%" />
</p>

👉 [Mobile Comfy Reels Guide (LIVE · SFW Mode · Resume)](./docs/guides/en/mobile-reels.md) · [Standalone Linux/NAS Server (`nas-feed`)](./nas-feed/README.md)

---

## ⚡ Measured Performance

Release-build (`--release`) measurements from the native GPUI desktop client on Windows. See the full [Quantitative Evaluation Report](./docs/quantitative_evaluation_report.md) for methodology and Phase 1 (Tauri) comparisons.

| Metric | Measured Result | Notes |
|---|---:|---|
| **Cold Startup (Visible Window)** | **`263 ms`** | Empty launch (`696 ms` with 1,000-image folder scan) |
| **Live Process Count** | **`1`** | Single `comfyview-gpui.exe` (no WebView child processes) |
| **Memory Working Set (RSS)** | **`78.4 MiB`** | Empty launch (`101.3 MiB` after 1,000-image scan) |
| **Cold Thumbnail Throughput** | **`813.9 thumbs/s`** | SIMD resize + JPEG DCT scale decode |
| **Warm Thumbnail Hit (`p50`)** | **`18.5 ns`** | Direct GPU VRAM `TextureLruCache` lookup |
| **Disk Thumbnail Cache Writes** | **`0 files`** | Zero `.jpg`/`.part` disk cache churn |
| **IPC JSON Serialization** | **`0 B`** | In-process `Arc` DTO passing |
| **Cold Tag Autocomplete (10k)** | **`73.7 ms`** | SQLite `v3` WAL read pool + FTS5 trigram |

---

## 📦 Installation

### 1) Download Release Binaries (Recommended)

Grab the build that fits your setup from [GitHub Releases](https://github.com/IDKonly/Comfy-image-browser/releases):

| Package | Target | Highlights |
|---|---|---|
| **`ComfyView-Setup.exe`** *(Recommended)* | Windows x64 | Lightweight installer with built-in one-click, SHA-256-verified **AI Composer on-demand packs (Base / CPU / CUDA)** |
| **`ComfyView-Full-Offline-Setup.exe`** (+ `.bin`) | Windows x64 (Offline) | Self-contained offline installer bundling the CUDA runtime and AI Composer base suite |
| **`comfyview-gpui-windows-x64.zip`** | Windows x64 (Portable) | Unzip and run `comfyview-gpui.exe` directly with no installer |
| **`nas-feed-linux-x64.tar.gz`** | Linux / NAS / Docker | Standalone 24/7 Comfy Reels server for headless Linux & NAS ([setup guide](./nas-feed/README.md)) |

### 2) Build from Source

Prerequisites: [Rust (`rustup`)](https://rustup.rs/) (pure Rust + Python repository — no Node.js required; Python 3.10+ & PyTorch CUDA are only needed if running `AI Composer` directly from source).

```powershell
# Run GPUI native release build (or double-click run.bat)
cargo run --release -p comfyview-gpui --locked

# Build GPUI release binary (or double-click build.bat)
cargo build --release -p comfyview-gpui --locked
```

### 3) Headless CLI

Launch directly into a folder via `comfyview-gpui.exe [<folder_path>]`, or run headless batch subcommands (`auto-classify`, `move-nsfw`, `batch-crop`, `convert`, `shrink`, `lexicon` — see `--help`) in automation scripts.

---

## 🚀 Quick Start

1. **Open a Folder**: Click **Open Folder** in the top-left header (toggle **Recursive** to include subfolders).
2. **Cull Fast**: Browse with `←`/`→`, press `K` to Keep (`_Keep`), `Delete` to Trash (`_Trash`), and `Ctrl+Z` to Undo.
3. **Switch Views**: Press `B` (Batch), `P` (Triage), or `C` (Compare) without losing your place.
4. **Go Further**: Open **Prompt Studio** to extract wildcards, or enable **Settings → Mobile & NSFW** to keep curating from your phone.

---

## 🏗️ Architecture Overview

The native GPUI desktop app and standalone Linux/NAS server share the same Rust domain crates, while GPU-heavy `AI Composer` tasks run inside an isolated resident PyTorch worker.

<p align="center">
  <img src="./docs/assets/architecture-diagram.png" alt="ComfyView Pure Rust Native Architecture + Resident CUDA Worker" width="100%" />
</p>

| Layer | Components |
|---|---|
| **Desktop UI** | `apps/comfyview-gpui` — Rust, GPUI (`gpui-kit 0.11.0`, Direct3D 11.1), `smol`+`tokio` bridge |
| **Core & Prompt Engine** | `crates/comfy-core` (scanner, metadata, SIMD+DCT thumbs, file ops, NAS, keychain), `crates/prompt-engine` (wildcards, taxonomy, recombiner, ComfyUI HTTP, ML bridge) |
| **Mobile & NAS** | `crates/mobile-core` + `nas-feed` (Axum HTTP + SSE live feed + standalone Linux binary) |
| **Database & ML** | SQLite `v3` WAL + FTS5 trigram (`.image_manager_v3.db`), `tools/v3/ml_worker.py` (resident PyTorch CUDA JSON-RPC 2.0) |

---

## 📚 Detailed Guides

- [Features, Image Tools, Settings & Shortcuts](./docs/guides/en/features-and-shortcuts.md)
- [Prompt Studio Guide (Workshop · Tag Taxonomy · Recombiner · AI Composer)](./docs/guides/en/prompt-studio.md)
- [Mobile Guide (Comfy Reels · LIVE · SFW Mode)](./docs/guides/en/mobile-reels.md)
- [Standalone NAS Feed Server (`nas-feed`)](./nas-feed/README.md)
- [Architecture Docs](./docs/architecture.md) · [Quantitative Evaluation Report](./docs/quantitative_evaluation_report.md)

---

## ⚠️ Notice & Limitations

> [!WARNING]
> - This project was developed and verified using an AI-assisted workflow combined with the author's architectural design.
> - Unintended vulnerabilities may exist and users assume responsibility for usage; reported issues are maintained on an irregular basis.
> - Metadata (prompt) extraction is tailored to the author's ComfyUI / Automatic1111 workflows and is not guaranteed to support every custom node or workflow format.

## 📄 License

Distributed under the [MIT License](./LICENSE).
