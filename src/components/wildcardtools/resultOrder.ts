import type { ResultOrder } from "../../store/types";

/**
 * Presentation order for the Workshop's result list.
 *
 * The backend always hands the lines back in source order — image order, i.e.
 * chronological for a ComfyUI output folder, with a merged line sitting where its
 * earliest source image sat. Reordering therefore costs nothing but a re-render, so
 * changing the setting reorders what is already on screen instead of regenerating.
 */

/** Tag separators inside a finished wildcard line: commas plus the branch syntax. */
const SEPARATORS = /[,{}|]/;

/**
 * The tags a line covers — for a merged line that is the union of its base and every
 * branch, which is exactly what the similarity chain compares.
 */
const lineTags = (line: string): string[] =>
  line.split(SEPARATORS).map(t => t.trim()).filter(Boolean);

/** mulberry32 — small, fast, and seedable, so a seed names one permutation. */
const rng = (seed: number) => {
  let a = (seed + 0x6d2b79f5) >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
};

const shuffled = <T,>(items: T[], seed: number): T[] => {
  const out = items.slice();
  const next = rng(seed);
  for (let i = out.length - 1; i > 0; i--) {
    const j = Math.floor(next() * (i + 1));
    [out[i], out[j]] = [out[j], out[i]];
  }
  return out;
};

/** How far ahead the greedy walk looks; bounds an otherwise O(n²) chain. */
const WINDOW = 100;

/**
 * Chain the lines by greedy nearest-neighbour Jaccard, starting from the one covering
 * the most tags. This groups related lines together — it does *not* produce a
 * step-by-step sequence, because two lines only stayed separate when they fell below
 * the merge threshold in the first place.
 */
const bySimilarity = (lines: string[]): string[] => {
  if (lines.length < 3) return lines.slice();

  // Intern tags so the inner loop compares numbers, not strings.
  const ids = new Map<string, number>();
  const sets = lines.map(line => {
    const s = new Set<number>();
    for (const tag of lineTags(line)) {
      let id = ids.get(tag);
      if (id === undefined) { id = ids.size; ids.set(tag, id); }
      s.add(id);
    }
    return s;
  });

  const remaining = lines.map((_, i) => i)
    .sort((a, b) => sets[b].size - sets[a].size || a - b);

  const jaccard = (a: Set<number>, b: Set<number>) => {
    const [small, large] = a.size <= b.size ? [a, b] : [b, a];
    let shared = 0;
    for (const id of small) if (large.has(id)) shared++;
    const union = a.size + b.size - shared;
    return union === 0 ? 1 : shared / union;
  };

  const out: string[] = [];
  let current = remaining.shift()!;
  out.push(lines[current]);

  while (remaining.length > 0) {
    let bestAt = 0;
    let bestSim = -1;
    const window = Math.min(WINDOW, remaining.length);
    for (let i = 0; i < window; i++) {
      const sim = jaccard(sets[current], sets[remaining[i]]);
      if (sim > bestSim) { bestSim = sim; bestAt = i; }
      if (sim > 0.95) break;
    }
    current = remaining.splice(bestAt, 1)[0];
    out.push(lines[current]);
  }
  return out;
};

/**
 * Reorder finished result lines. Never adds, drops or edits a line — the three modes
 * are permutations of the same list.
 */
export const orderResults = (lines: string[], order: ResultOrder, seed: number): string[] => {
  switch (order) {
    case 'source': return lines;
    case 'random': return shuffled(lines, seed);
    case 'similarity': return bySimilarity(lines);
  }
};
