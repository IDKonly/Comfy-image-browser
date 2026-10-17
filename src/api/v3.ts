import { invoke } from "@tauri-apps/api/core";

/**
 * The v3 prompt generator (tools/v3/produce.py), run by the backend as a CPU-only Python process.
 * Progress arrives as `v3-produce-progress` events (0-100).
 */
export interface V3Control {
  /** Comma-separated tags every prompt carries. */
  must: string;
  /** Comma-separated tags no prompt carries. */
  ban: string;
  /** Comma-separated tags made likelier. */
  boost: string;
}

/**
 * `python` is the interpreter (or its environment's folder) with torch and numpy; empty lets the
 * backend look for one (COMFYVIEW_PYTHON, a .venv beside tools/, then `python` on the PATH).
 */
export const v3Produce = (count: number, pairShare: number, cards: boolean, control: V3Control, python = "") =>
  invoke<string[]>("v3_produce", { count, pairShare, cards, ...control, python: python.trim() || null });
