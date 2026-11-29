import { Rect } from "./types";
import { api } from "../../api";

/** "#RRGGBB" -> [r, g, b]. */
export const hexToRgb = (hex: string): [number, number, number] => [
  parseInt(hex.slice(1, 3), 16),
  parseInt(hex.slice(3, 5), 16),
  parseInt(hex.slice(5, 7), 16),
];

/** Round a rect's geometry to integer pixels (for final crop output). */
export const roundRect = (r: Rect): Rect => ({
  ...r,
  x: Math.round(r.x),
  y: Math.round(r.y),
  width: Math.round(r.width),
  height: Math.round(r.height),
});

/** Snap a value to the nearest target within `sensitivity`, else return it unchanged. */
export const snapValue = (v: number, targets: number[], sensitivity: number): number => {
  for (const t of targets) if (Math.abs(v - t) <= sensitivity) return t;
  return v;
};

/** Prepend a pair to a recent list (dedup, max 3). Pure — persistence is handled separately. */
export const prependRecentPair = (
  list: [number, number][],
  a: number,
  b: number
): [number, number][] =>
  [[a, b], ...list.filter(g => g[0] !== a || g[1] !== b)].slice(0, 3) as [number, number][];

/** Load a recent "[a,b]" list from unified `settings.json`. */
export const loadRecents = async (key: string, fallback: [number, number][]): Promise<[number, number][]> => {
  try {
    const s = await api.getSettings();
    const list = key === "recent_crop_grids" ? s?.batchCrop?.recentGrids : s?.batchCrop?.recentRatios;
    if (Array.isArray(list) && list.length > 0) return list;
  } catch { /* fall through to default */ }
  return fallback;
};

/** Persist a recent "[a,b]" list to unified `settings.json`. */
export const saveRecents = async (key: string, list: [number, number][]): Promise<void> => {
  try {
    if (typeof api?.patchSettings !== "function") return;
    await api.patchSettings({
      batchCrop: key === "recent_crop_grids" ? { recentGrids: list } : { recentRatios: list },
    });
  } catch (e) {
    console.error("[batchcrop] failed to save recents", e);
  }
};
