import { describe, it, expect } from 'vitest';
import { orderResults } from '../resultOrder';

const LINES = [
  'alpha, beta',
  'gamma, delta, epsilon, zeta',
  'eta, theta',
  'iota, kappa, lambda',
  'alpha, beta, gamma',
];

const sorted = (xs: string[]) => xs.slice().sort();

describe('orderResults', () => {
  it('leaves the backend order alone in source mode', () => {
    expect(orderResults(LINES, 'source', 0)).toEqual(LINES);
  });

  it.each(['source', 'random', 'similarity'] as const)('%s only permutes the list', mode => {
    const out = orderResults(LINES, mode, 3);
    expect(out).toHaveLength(LINES.length);
    expect(sorted(out)).toEqual(sorted(LINES));
  });

  it('reproduces the same shuffle for the same seed and rerolls for another', () => {
    const many = Array.from({ length: 40 }, (_, i) => `tag${i}`);
    expect(orderResults(many, 'random', 7)).toEqual(orderResults(many, 'random', 7));
    expect(orderResults(many, 'random', 7)).not.toEqual(orderResults(many, 'random', 8));
  });

  it('starts the similarity chain at the line covering the most tags', () => {
    expect(orderResults(LINES, 'similarity', 0)[0]).toBe('gamma, delta, epsilon, zeta');
  });

  it('puts lines that share tags next to each other', () => {
    const out = orderResults(LINES, 'similarity', 0);
    const at = (l: string) => out.indexOf(l);
    // 'alpha, beta' and 'alpha, beta, gamma' overlap heavily; nothing else touches them.
    expect(Math.abs(at('alpha, beta') - at('alpha, beta, gamma'))).toBe(1);
  });

  it('reads a merged line as the union of its base and every branch', () => {
    // The base+branch line shares 'shared' with the plain line, so they chain together;
    // the unrelated line must not slot between them.
    const merged = ['zzz, unrelated', 'shared, base, {, one|, two}', 'shared, base, other'];
    const out = orderResults(merged, 'similarity', 0);
    expect(Math.abs(out.indexOf(merged[1]) - out.indexOf(merged[2]))).toBe(1);
  });

  it('handles empty and single-line lists', () => {
    for (const mode of ['source', 'random', 'similarity'] as const) {
      expect(orderResults([], mode, 1)).toEqual([]);
      expect(orderResults(['solo'], mode, 1)).toEqual(['solo']);
    }
  });
});
