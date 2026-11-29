import { invoke } from "@tauri-apps/api/core";

/**
 * The v3 prompt generator (`tools/v3/produce.py`) and self-improvement loop (`tools/v3/lora_retrain.py`),
 * run by the backend as an isolated Python process.
 * Progress arrives as `v3-produce-progress` (0–100) and `v3-retrain-progress` ({ pct, stage }).
 */
export interface V3Control {
  /** Comma-separated character/appearance tags locked into step 0 (all prompts). */
  character: string;
  /** Comma-separated tags every prompt carries. */
  must: string;
  /** Comma-separated tags no prompt carries. */
  ban: string;
  /** Comma-separated tags made likelier. */
  boost: string;
}

export interface V3FolderInfo {
  path: string;
  label: string;
  n_root: number;
  n_keep: number;
  n_trash: number;
  done: boolean;
  marked_at: number | null;
  modified: number;
}

export interface V3SnapshotInfo {
  name: string;
  created_at: number;
  has_critic: boolean;
  has_reranker?: boolean;
}

export interface V3ArmWeights {
  w_ts: number;
  w_keep: number;
  w_fail: number;
  w_ml_step: number;
  novel_bonus: number;
}

export interface V3ArmStat {
  n: number;
  k: number;
}

export interface V3Policy {
  exploit: V3ArmWeights;
  explore_arms: Record<string, V3ArmWeights>;
  arm_stats: Record<string, V3ArmStat>;
}

export interface V3RetrainHistoryItem {
  id: string;
  created_at: number;
  status: string;
  metrics: Record<string, unknown>;
  snapshot_dir: string | null;
}

export interface V3RetrainStatus {
  active_model: { at?: string; loras?: string[]; corpus?: string };
  snapshots: V3SnapshotInfo[];
  policy: V3Policy;
  folders: V3FolderInfo[];
  history: V3RetrainHistoryItem[];
}

export interface V3RetrainProgress {
  pct: number;
  stage: string;
}

export interface V3ComfyStatus {
  reachable: boolean;
  url: string;
  running: number;
  pending: number;
  default_template_ready: boolean;
  error?: string;
}

export interface V3ComfySendOptions {
  url?: string;
  template?: string;
  subfolder?: string;
  width?: number | null;
  height?: number | null;
}

export interface V3ComfySendResult {
  queued: number;
  failed: number;
  total: number;
  subfolder: string;
  url: string;
  prompt_ids: string[];
  errors: string[];
}

export interface V3ComfyProgress {
  pct: number;
  stage: string;
}

export interface V3RetrainReport {
  status: "promoted" | "rejected";
  reasons: string[];
  snapshot_dir: string | null;
  metrics: {
    device?: string;
    comfy?: string;
    checked_folders?: number;
    keep_nll?: { old?: number | null; new?: number | null };
    dpo?: { skipped?: boolean; reason?: string; n_pairs?: number; pref_acc?: number; val_nll?: number };
    critic?: {
      n_rows?: number;
      n_holdout?: number;
      old_trash_auc?: number | null;
      new_trash_auc?: number | null;
      old_keep_auc?: number | null;
      new_keep_auc?: number | null;
    };
    qwen_reranker?: {
      n_rows?: number;
      n_holdout?: number;
      new_encoded?: number;
      old_keep_auc?: number | null;
      new_keep_auc?: number | null;
      old_trash_auc?: number | null;
      new_trash_auc?: number | null;
    };
    gate?: {
      base_sim?: { unique_tag_ratio: number; near_copy_rate: number; mean_pred_trash: number };
      staged_sim?: { unique_tag_ratio: number; near_copy_rate: number; mean_pred_trash: number };
    };
  };
}

/**
 * `python` is the interpreter (or its environment's folder) with torch and numpy; empty lets the
 * backend look for one (COMFYVIEW_PYTHON, a .venv beside tools/, then `python` on the PATH).
 */
export const v3Produce = (
  count: number,
  pairShare: number,
  explore: number,
  antiNear: boolean,
  control: V3Control,
  python = "",
) =>
  invoke<string[]>("v3_produce", {
    count,
    pairShare,
    explore,
    antiNear,
    character: control.character,
    must: control.must,
    ban: control.ban,
    boost: control.boost,
    python: python.trim() || null,
  });

export const v3RetrainStatus = (python = "") =>
  invoke<V3RetrainStatus>("v3_retrain_status", { python: python.trim() || null });

export const v3MarkSortedFolder = (folder: string, done: boolean, python = "") =>
  invoke<{ path: string; done: boolean }>("v3_mark_sorted_folder", {
    folder,
    done,
    python: python.trim() || null,
  });

export const v3RetrainRun = (device: "auto" | "cpu" | "cuda" = "auto", python = "") =>
  invoke<V3RetrainReport>("v3_retrain_run", {
    device,
    python: python.trim() || null,
  });

export const v3RetrainRollback = (snapshot: string, python = "") =>
  invoke<{ status: string; restored: string; backup: string }>("v3_retrain_rollback", {
    snapshot,
    python: python.trim() || null,
  });

export const v3ComfyStatus = (url = "", python = "") =>
  invoke<V3ComfyStatus>("v3_comfy_status", {
    url: url.trim() || null,
    python: python.trim() || null,
  });

export const v3ComfySend = (
  prompts: string[],
  opts: V3ComfySendOptions = {},
  python = "",
) =>
  invoke<V3ComfySendResult>("v3_comfy_send", {
    prompts,
    url: opts.url?.trim() || null,
    template: opts.template?.trim() || null,
    subfolder: opts.subfolder?.trim() || null,
    width: opts.width ?? null,
    height: opts.height ?? null,
    python: python.trim() || null,
  });

export const v3Cancel = () => invoke<void>("v3_cancel");

export const v3UnloadVram = () => invoke<{ unloaded: boolean }>("v3_unload_vram");
