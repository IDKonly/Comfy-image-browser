# Features, Image Tools, Settings & Shortcuts

[← Back to README](../../../README.en.md) · [한국어 버전](../ko/features-and-shortcuts.md)

---

## 🧭 Workspace Layout

- **Header (Top)**: Open Folder · Recent Folders dropdown · Bidi-safe breadcrumb path · Recursive toggle · 4 View Mode tabs (`Single · Batch · Triage · Compare`) · **Prompt Studio** · **Image Tools** · **Folder Actions** menu (`Auto-Classify`, `Move NSFW`, `Move to NAS`) · Debug (`Ctrl+Alt+D`) · Settings (⚙️).
- **Sidebar (Left)**: FTS5 full-text prompt search, Model & Sampler filters, tag autocomplete, and resizable thumbnail library.
- **Main Stage (Center)**: Active image (`ZoomPan` GPU viewport), virtualized 10k+ Masonry grid, or synchronized 2-up / 4-up Compare panes.
- **Inspector (Right)**: Positive/Negative prompt, Model, Sampler, Seed, CFG, Steps, dimensions, raw metadata, and tag similarity search (auto-hidden in `Triage` and `Compare` to maximize canvas space).
- **Footer (Bottom)**: Current filename, file size, position index, and live indexing progress.

---

## 🖥️ Four Native View Modes

Switch via header tabs or hotkeys—your active image focus stays anchored across every mode.

| Mode | Hotkey | Purpose |
|---|---|---|
| **Single** | — | Full-size inspection with cursor-anchored GPU zoom/pan (`-25%`, `100%`, `Fit`, `200%`, `Lock Zoom`, `Batch Crop`) and metadata inspector. |
| **Batch** | `B` | Virtualized thumbnail grid with `Space` multi-select for rhythmic bulk Keep / Trash / Move workflows. |
| **Triage** | `P` | High-speed distraction-free culling view: hides the right inspector, expands a full-width Masonry grid, and exposes instant Keep/Trash tile actions. |
| **Compare** | `C` | Synchronized 2-up / 3-up / 4-up (`A`·`B`·`C`·`D`) comparison with live Prompt / Params / Workflow Diff (`Only in A`, `Only in B`, `Shared tags`), plus `Auto-pair` and `Follow`. |

---

## 📂 Browsing, Indexing & Search

- **Parallel Scanning**: Rust `Rayon` indexes images and PNG/JPEG/WebP metadata into SQLite `v3` (`.image_manager_v3.db`) across all CPU cores.
- **Spread Indexing**: Opens folders with tens of thousands of images without freezing—indexes **outward in both directions from your active image** in 50-item chunks so prompts and search results populate progressively.
- **Live Folder Watching (`notify`)**: Automatically reflects newly generated or deleted files while preserving your active Recursive, Sort, and Search states.
- **Advanced & Similarity Search**:
  - Press `/` to focus search and combine FTS5 prompt keywords with Model/Sampler filters. Toggle **Search Library Folders** to query across all authorized library roots.
  - Use Inspector similarity search (or right-click **Find Similar (5)**) to surface images sharing the top tags of your current selection.

---

## 🗂️ Non-Destructive Curation, Folder Actions & NSFW Filter

Default curation moves files into subfolders instead of permanently deleting them:

- **Keep (`K`)**: Moves to `_Keep/` inside the current folder.
- **Trash (`Delete`)**: Moves to `_Trash/`. Trashing again inside `_Trash/` prompts before permanent deletion.
- **Undo (`Ctrl+Z`)**: Reverts up to 50 recent move batches accurately (even on partial batch failures via `MoveBatchResult`).
- **Confirmation-Guarded Folder Actions**:
  - **Auto-Classify**: Previews and moves images whose filename or prompt matches existing subfolder names (`_Keep`/`_Trash` automatically excluded).
  - **Move NSFW**: Previews matching images and moves them into `nsfw/`.
  - **Move to NAS**: Uploads and moves selected images to a connected `nas-feed` server.

### NSFW Matching Rules
- **Word-Boundary + Plural Aware**: `sex` matches `sex`/`sexes` without false-positiving on `sexy` or `unisex`; `nipple` also matches `nipples`.
- **Negative Prompt Excluded**: Only positive prompts and filenames are checked, since `nude` in a negative prompt indicates SFW intent.
- Customize keywords in **Settings → Mobile & NSFW (Content Filter)**—shared automatically with Mobile **SFW Mode**.

---

## 🖱️ Image Context Menu

Right-click any image for:
- **Open file location** — Reveals the file in Windows Explorer.
- **Add to Compare** — Pins directly into Compare slot `A`–`D`.
- **Copy image** — Copies decoded pixels to the OS clipboard (`Ctrl+V` into other apps).
- **Move to NAS…** — Transfers selected images to your `nas-feed` server.
- **Copy file path** — Copies the full path to clipboard.
- **Keep / Trash / Delete Permanently…** — Immediate classification.
- **Find Similar (5)** — Searches by the image's top 5 tags.

---

## ✂️ Image Tools (Batch Crop · Converter · Shrink)

### Batch Crop
Multi-region crop canvas built for LoRA dataset prep and thumbnails: smart snap guides, multi-box move/resize, `1:1` / `3:2` / `16:9` aspect presets, `2×2` / `3×3` / `4×4` grid generators, rule-of-thirds overlay, live `W×H` dimension badges, and custom fill color.

| Shortcut | Action |
|---|---|
| `Mouse Drag` | Draw a new crop region |
| `Shift + Click` | Multi-select regions |
| `Shift + Drag` | Lock aspect ratio / axis |
| `Alt + Drag` | Temporarily ignore snap guides |
| `Ctrl + C` / `Ctrl + V` | Copy & paste region dimensions |
| `Delete` / `Backspace` | Delete selected region(s) |

### Converter & Shrink
- **Converter**: Batch PNG ↔ WebP (lossy quality or lossless) conversion while preserving prompt metadata/EXIF.
- **Shrink**: Recompresses oversized PNGs and strips bloated ComfyUI workflow JSON when desired.

---

## ⚙️ Settings

Accessible via the ⚙️ icon (`app_data_dir()/settings.json` atomic writes; secrets stored exclusively in OS Keychain):

- **General & Shortcuts**: Library Folders, Image Cache Range, Metadata Reading, customizable Keyboard Shortcuts (IME-safe), and Database Management (reset/rebuild index).
- **Mobile & NSFW**: Mobile server toggle, port, local-only restriction, access URL, authorized folder sharing, and NSFW Content Filter list.
- **NAS Server**: `nas-feed` server URL (`http://`/`https://` validation), password (OS Keychain), and connection test.

---

## ⌨️ Default Keyboard Shortcuts

Customizable under **Settings → General & Shortcuts** (automatically suppressed in modals, text inputs, and active IME composition):

| Key | Action |
|---|---|
| `→` / `←` | Next / Previous image |
| `K` | Keep (move to `_Keep`) |
| `Delete` | Trash (move to `_Trash`) |
| `Ctrl + Z` | Undo move (up to 50 steps) |
| `B` | Switch to Batch view |
| `P` | Switch to Triage view |
| `C` | Switch to Compare view |
| `Space` | Toggle selection in Batch / Triage |
| `Q` | Jump to random image |
| `/` | Focus search input |
| `R` | Refresh current folder |
| `Ctrl + Alt + D` | Toggle Debug Panel |
