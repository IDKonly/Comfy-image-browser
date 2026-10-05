import type { DecomposeResult, SourceCounts } from '../../../store/types';

/**
 * Folding a batch of decompositions into the numbers the panel shows.
 *
 * Extracted from the panel so it can be tested without rendering — the same reason
 * `wildcardtools/filterState.ts` and `resultOrder.ts` are separate modules. It also keeps
 * one genuinely easy mistake out of the UI: averaging each prompt's `coverage` would weight
 * a four-tag prompt the same as a forty-tag one, so coverage is recomputed from the tag
 * totals instead.
 */

export interface UnclassifiedTag {
  tag: string;
  count: number;
  /** The head noun the lexicon tried. A column of shared last words is a one-line fix. */
  lastWord: string;
}

export interface SourceShare {
  name: string;
  count: number;
  share: number;
}

export interface LexiconSummary {
  prompts: number;
  totalTags: number;
  /** Share of tag *instances* placed into a component. */
  coverage: number;
  /** Share resolved by the exact-override table — the health metric. */
  exactShare: number;
  distinctUnclassified: number;
  sources: SourceShare[];
  /** Most frequent first, then alphabetical so the order is stable across runs. */
  unclassified: UnclassifiedTag[];
}

const SOURCE_NAMES: (keyof SourceCounts)[] = [
  'head', 'exact', 'prefix', 'facet', 'identity', 'morphology', 'dict', 'quality', 'none',
];

export function summarise(results: DecomposeResult[]): LexiconSummary {
  const sources: SourceCounts = {
    quality: 0, exact: 0, prefix: 0, head: 0, morphology: 0, facet: 0, identity: 0, dict: 0, none: 0,
  };
  const counts = new Map<string, UnclassifiedTag>();
  let totalTags = 0;
  let unplaced = 0;

  for (const result of results) {
    totalTags += result.totalTags;
    unplaced += result.unclassified;
    for (const name of SOURCE_NAMES) sources[name] += result.sources?.[name] ?? 0;

    for (const block of result.blocks) {
      if (block.component !== 'unclassified') continue;
      for (const placed of block.tags) {
        const existing = counts.get(placed.normalized);
        if (existing) {
          existing.count += 1;
        } else {
          const words = placed.normalized.split(' ');
          counts.set(placed.normalized, {
            tag: placed.normalized,
            count: 1,
            lastWord: words[words.length - 1] ?? '',
          });
        }
      }
    }
  }

  const denominator = Math.max(totalTags, 1);
  return {
    prompts: results.length,
    totalTags,
    // An empty batch is fully covered rather than a division by zero — the same choice the
    // Rust side makes for an empty prompt.
    coverage: totalTags === 0 ? 1 : (totalTags - unplaced) / totalTags,
    exactShare: sources.exact / denominator,
    distinctUnclassified: counts.size,
    sources: SOURCE_NAMES
      .map(name => ({ name, count: sources[name], share: sources[name] / denominator }))
      .filter(s => s.count > 0),
    unclassified: [...counts.values()].sort(
      (a, b) => b.count - a.count || a.tag.localeCompare(b.tag)
    ),
  };
}
