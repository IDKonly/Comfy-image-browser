# Prompt Studio Guide

[← Back to README](../../../README.en.md) · [한국어 버전](../ko/prompt-studio.md)

The **Prompt Studio** overlay unifies prompt analysis, tag refinement, taxonomy classification, recombination, and GPU-accelerated prompt synthesis inside a single Rust SSOT engine (`crates/prompt-engine`).

---

## 1. Workshop (Wildcards & Batch Mode)

Distills thousands of image prompts into compact wildcard syntax (`{tagA|tagB|tagC}`) and exports grouped `.txt` bundles via **Batch Mode**.

- **Input Sources**: Pull images directly from the active `Viewer`, add `+ Files` / `+ Folder`, or paste raw prompt lines (`Text`).
- **Jaccard Similarity Clustering**: Measures tag distance across prompts to group visually/thematically related outputs automatically.
- **Merge Modes**:
  - **Simple Mode**: Extracts shared high-frequency base tags and combines variations into inline wildcard choices.
  - **Mix Mode**: Builds recursive hierarchical wildcards.
  - **Tag Order / Preserve Order**: Keeps original tag ordering intact during merges.
  - **Cleaning Base**: Subtracts a reference image or boilerplate tags (`masterpiece, best quality...`) from every output.
- **Tag Refinement (`TagRefiner`)**: Max word-count limits, min-tag thresholds, exact/partial/exception rules, deduplication, and `AUTO:PARTIAL` / `AUTO:LENGTH` / `EXCEPTION` badges.
- **Danbooru Dictionary Rules (Tag Rules)**: Powered by [tagcomplete](https://github.com/DominikDoom/a1111-sd-webui-tagcomplete) `danbooru.csv` — supports `Drop kind`, `Attributes`, `Min posts`, `Vary instead of drop` (facet abstraction), and `Prune covered entries`.
  - Priority order: `Exceptions → exact/partial/word count → facet abstraction → dictionary rules`
- **Expansion Preview & Batch Export**: Exports `<date>_<category>_<group>.txt` via Rust `run_workshop_batch` with `All / SFW / NSFW / Split` separation and **Scene Registers** grouping.

> [!TIP]
> LoRA and embedding tokens such as `<lora:...>` are automatically separated from adjacent tags even when commas are missing, preventing accidental removal of the trailing tag.

---

## 2. Tag Taxonomy

A text-level workstation for classifying and normalizing prompt tags (without moving image files):

- **Header**: Preset selector, Save/Delete, JSON import/export, and collapsible output pane.
- **Left Rail (3 Axes)**:
  - **Groups (Subset)**: Waterfall-priority (`↑ ↓`) tag classification buckets.
  - **Vars (Word Group)**: Merge and normalize synonyms into `{var}` tokens.
  - **Regs (Scene Registers)**: Scene-level classification axes.
- **Workspace**: Switch between `Editor`, `Source`, and `Library`; import directly from Workshop (`Send to Taxonomy`); `Compile`; adjust chip typography with `Aa − 10px +`.
- **Live Feedback**: Real-time **Flow Result** preview, **Library** sorted by Rust-computed `Reach` (`compute_reach`) with upstream group preemption markers, and virtualized editing for large rule sets.

---

## 3. Recombiner

Combines classified prompt groups, Scene Registers, `enabledExtraRules`, and `minTagCount` thresholds to synthesize and export clean recombined prompt sets.

---

## 4. AI Composer (Resident PyTorch CUDA Worker)

Runs `tools/v3/ml_worker.py` as a resident JSON-RPC 2.0 daemon for LoRA prompt synthesis (`lora_produce`), retraining (`lora_retrain`), rollback, and direct ComfyUI HTTP queue dispatch.

- **On-Demand Pack Installer**: With `ComfyView-Setup.exe`, download SHA-256-verified Base / CPU / CUDA runtime packs in one click right inside the app (or use `ComfyView-Full-Offline-Setup.exe` for air-gapped machines).
- **Idle VRAM Auto-Unload**: Automatically releases GPU VRAM after an idle timeout (`unload_vram`) so it never starves ComfyUI generations.
- **Instant Cancellation (Win32 Job Object)**: Uses `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` to terminate child Python processes cleanly with zero orphaned workers.
