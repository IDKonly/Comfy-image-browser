import { useEffect, useMemo, useState } from "react";
import { api } from "../../api";

/**
 * How many tags in a dataset a keyword would claim if selected.
 *
 * Both tag-matching surfaces in the app match by substring — the classifier's rules
 * (`classify.ts` → `lower.includes(k)`) and the Workshop's partial-exclusion list — so
 * picking "hair" claims "long hair", "blue hair", … while picking "long hair" claims only
 * itself. Reach is exactly that count, and ordering by it descending mirrors how these
 * lists are meant to be built: broad terms first, then the narrow exact-match tags that
 * punch back through them.
 *
 * Tags are expected pre-lowercased by the caller, so no case folding happens here.
 *
 * Comparing every pair is O(n²) and blocks the main thread on real datasets. Runtime UI
 * callers use `useTagReach(uniqueTags)` to offload this to Rust `compute_reach`, while
 * synchronous `computeReach` remains available for unit tests and offline fallback.
 */
export const computeReach = (uniqueTags: string[]): Map<string, number> => {
  const byLength = [...uniqueTags].sort((a, b) => a.length - b.length);
  const total = byLength.length;
  const reach = new Map<string, number>();
  if (total === 0) return reach;

  // bigram -> ascending indices into byLength of every tag containing it
  const buckets = new Map<string, number[]>();
  for (let i = 0; i < total; i++) {
    const tag = byLength[i];
    const seen = new Set<string>();
    for (let k = 0; k + 1 < tag.length; k++) {
      const bigram = tag.slice(k, k + 2);
      if (seen.has(bigram)) continue;   // a repeated bigram must not push i twice
      seen.add(bigram);
      const bucket = buckets.get(bigram);
      if (bucket === undefined) buckets.set(bigram, [i]);
      else bucket.push(i);
    }
  }

  const scanAll = (candidate: string, from: number) => {
    let n = 0;
    for (let j = from; j < total; j++) if (byLength[j].includes(candidate)) n++;
    return n;
  };

  for (let i = 0; i < total; i++) {
    const candidate = byLength[i];
    if (candidate.length < 2) {
      reach.set(candidate, scanAll(candidate, i));
      continue;
    }

    let narrowest: number[] | undefined;
    for (let k = 0; k + 1 < candidate.length; k++) {
      const bucket = buckets.get(candidate.slice(k, k + 2));
      // Absent bigram is impossible — the candidate is itself indexed — but bail safely.
      if (bucket === undefined) { narrowest = []; break; }
      if (narrowest === undefined || bucket.length < narrowest.length) narrowest = bucket;
    }

    let n = 0;
    for (const j of narrowest!) {
      if (j >= i && byLength[j].includes(candidate)) n++;
    }
    reach.set(candidate, n);
  }
  return reach;
};

/**
 * React hook computing tag reach via Rust `compute_reach` IPC, falling back to
 * synchronous JS `computeReach` if the IPC command is unavailable or fails.
 */
export const useTagReach = (uniqueTags: string[]): Map<string, number> => {
  const tagsKey = JSON.stringify(uniqueTags);
  const stableTags = useMemo(() => uniqueTags, [tagsKey]);

  const [reach, setReach] = useState<Map<string, number>>(() =>
    stableTags.length === 0
      ? new Map()
      : typeof api?.computeReach === "function"
        ? new Map()
        : computeReach(stableTags)
  );

  useEffect(() => {
    if (stableTags.length === 0) {
      setReach((prev) => (prev.size === 0 ? prev : new Map()));
      return;
    }
    if (typeof api?.computeReach !== "function") {
      setReach(computeReach(stableTags));
      return;
    }
    let cancelled = false;
    let req: Promise<Record<string, number>> | undefined;
    try {
      req = api.computeReach(stableTags);
    } catch {
      req = undefined;
    }
    if (!req || typeof req.then !== "function") {
      setReach(computeReach(stableTags));
      return;
    }
    Promise.resolve(req)
      .then((rec) => {
        if (cancelled) return;
        if (rec && typeof rec === "object" && !Array.isArray(rec)) {
          setReach(new Map(Object.entries(rec)));
        } else {
          setReach(computeReach(stableTags));
        }
      })
      .catch(() => {
        if (!cancelled) setReach(computeReach(stableTags));
      });
    return () => {
      cancelled = true;
    };
  }, [stableTags]);

  return reach;
};

export type TagSortMode = 'reach' | 'alpha';

/**
 * The shared "search + sort" pipeline behind every tag grid.
 *
 * `tags` must already be sorted alphabetically (both callers derive them from a sorted
 * unique list), which is why 'alpha' needs no re-sort.
 */
export const filterAndSortTags = (
  tags: string[],
  query: string,
  sortMode: TagSortMode,
  reach: Map<string, number>,
): string[] => {
  const q = query.trim().toLowerCase();
  const list = q ? tags.filter(t => t.includes(q)) : tags;
  if (sortMode === 'alpha') return list;
  return [...list].sort((a, b) =>
    ((reach.get(b) ?? 1) - (reach.get(a) ?? 1)) ||  // widest net first
    (a.length - b.length) ||                        // then the more general-looking of a tie
    a.localeCompare(b)
  );
};
