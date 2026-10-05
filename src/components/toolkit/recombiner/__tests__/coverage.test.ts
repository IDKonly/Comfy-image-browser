import { describe, it, expect } from 'vitest';
import { summarise } from '../coverage';
import type { DecomposeResult, PlacedTag, SourceCounts } from '../../../../store/types';

/**
 * Pins the numbers the Recombiner panel reports, against the Rust side in
 * src-tauri/src/wildcard/recombine/decompose.rs. The one that matters is coverage: it is a
 * ratio of tag totals, not a mean of the per-prompt ratios, so a long prompt counts for more
 * than a short one.
 */

const placed = (tag: string, component: string): PlacedTag => ({
  tag,
  normalized: tag,
  component,
  secondary: null,
  region: 'none',
  role: 'none',
  source: component === 'unclassified' ? 'none' : 'head',
});

const sources = (over: Partial<SourceCounts> = {}): SourceCounts => ({
  quality: 0, exact: 0, prefix: 0, head: 0, morphology: 0, facet: 0, identity: 0, dict: 0, none: 0,
  ...over,
});

const result = (
  placedTags: [string, string][],
  over: Partial<DecomposeResult> = {}
): DecomposeResult => {
  const byComponent = new Map<string, PlacedTag[]>();
  for (const [tag, component] of placedTags) {
    if (!byComponent.has(component)) byComponent.set(component, []);
    byComponent.get(component)!.push(placed(tag, component));
  }
  const unclassified = byComponent.get('unclassified')?.length ?? 0;
  return {
    line: placedTags.map(([t]) => t).join(', '),
    blocks: [...byComponent].map(([component, tags]) => ({ component, label: component, tags })),
    coverage: (placedTags.length - unclassified) / Math.max(placedTags.length, 1),
    totalTags: placedTags.length,
    unclassified,
    sources: sources({ head: placedTags.length - unclassified, none: unclassified }),
    ...over,
  };
};

describe('summarise', () => {
  it('weights coverage by tags rather than by prompt', () => {
    // A ten-tag prompt that is fully placed and a two-tag prompt that is not: averaging the
    // per-prompt ratios gives 0.75, but 10 of 12 tags were placed.
    const batch = [
      result(Array.from({ length: 10 }, (_, i) => [`tag${i}`, 'clothing'] as [string, string])),
      result([['aaa', 'unclassified'], ['bbb', 'unclassified']]),
    ];
    const summary = summarise(batch);
    expect(summary.totalTags).toBe(12);
    expect(summary.coverage).toBeCloseTo(10 / 12);
  });

  it('ranks the tags it could not place by how often they appeared', () => {
    const summary = summarise([
      result([['zzz', 'unclassified'], ['common', 'unclassified']]),
      result([['common', 'unclassified']]),
      result([['common', 'unclassified'], ['aaa', 'unclassified']]),
    ]);
    expect(summary.unclassified.map(u => u.tag)).toEqual(['common', 'aaa', 'zzz']);
    expect(summary.unclassified[0].count).toBe(3);
    // Ties break alphabetically, so a rerun lists them the same way.
    expect(summary.unclassified[1].count).toBe(summary.unclassified[2].count);
  });

  it('reports the last word, because a shared one is a single fix', () => {
    const summary = summarise([result([['cherry blossoms', 'unclassified']])]);
    expect(summary.unclassified[0].lastWord).toBe('blossoms');
  });

  it('reports the exact-table share as its own health metric', () => {
    const summary = summarise([
      result([['a', 'clothing'], ['b', 'clothing'], ['c', 'clothing'], ['d', 'clothing']], {
        sources: sources({ head: 3, exact: 1 }),
      }),
    ]);
    expect(summary.exactShare).toBeCloseTo(0.25);
    // Only the stages that fired are listed, most-used first is not required but presence is.
    expect(summary.sources.map(s => s.name).sort()).toEqual(['exact', 'head']);
  });

  it('calls an empty batch covered rather than dividing by zero', () => {
    const summary = summarise([]);
    expect(summary.coverage).toBe(1);
    expect(summary.exactShare).toBe(0);
    expect(summary.totalTags).toBe(0);
    expect(summary.unclassified).toEqual([]);
  });

  it('survives a result whose source counts are missing', () => {
    // An older backend, or the browser mock, may not send them.
    const bare = result([['a', 'clothing']]);
    delete (bare as Partial<DecomposeResult>).sources;
    expect(() => summarise([bare])).not.toThrow();
    expect(summarise([bare]).coverage).toBe(1);
  });
});
