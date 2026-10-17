import { describe, it, expect } from 'vitest';
import { planPrefetch, aheadFor, PrefetchInput } from '../useImagePrefetcher';
import { GRID_THUMB_SIZE, PREVIEW_THUMB_SIZE } from '../../components/Thumbnail';

const images = Array.from({ length: 200 }, (_, i) => ({ path: `C:/f/${i}.png` }));
const base: PrefetchInput = {
  images, currentIndex: 100, batchMode: false, batchRange: null, batchMap: {},
  comparePaths: [], isComparing: false, cacheSize: 2, ahead: 3, direction: 1,
};
const idx = (path: string) => Number(path.match(/(\d+)\.png$/)![1]);

describe('planPrefetch', () => {
  it('warms previews where the user is heading first, then a couple behind', () => {
    const plan = planPrefetch(base);
    const previews = plan.thumbs.filter(t => t.size === PREVIEW_THUMB_SIZE).map(t => idx(t.path));
    expect(previews).toEqual([101, 102, 103, 99, 98]);
    // Previews come before any grid thumbnail.
    const firstGrid = plan.thumbs.findIndex(t => t.size === GRID_THUMB_SIZE);
    expect(firstGrid).toBe(previews.length);
  });

  it('follows the direction of travel', () => {
    const plan = planPrefetch({ ...base, direction: -1, ahead: 1 });
    const previews = plan.thumbs.filter(t => t.size === PREVIEW_THUMB_SIZE).map(t => idx(t.path));
    expect(previews).toEqual([99, 101, 102]);
    expect(plan.originals.map(idx)).toEqual([99, 101, 98, 102]);
  });

  it('asks for each thumbnail once and stays inside the listing', () => {
    const plan = planPrefetch({ ...base, currentIndex: 1, ahead: 15 });
    const keys = plan.thumbs.map(t => `${t.path}|${t.size}`);
    expect(new Set(keys).size).toBe(keys.length);
    expect(plan.thumbs.every(t => idx(t.path) >= 0 && idx(t.path) < images.length)).toBe(true);
    expect(plan.thumbs.some(t => idx(t.path) === 1)).toBe(false);
  });

  it('in Batch warms the next batch first, then outwards, never the batch on show', () => {
    const batchMap: Record<number, [number, number]> = { 110: [110, 113] };
    const plan = planPrefetch({ ...base, batchMode: true, batchRange: [100, 109], batchMap });
    expect(plan.thumbs.slice(0, 4).map(t => idx(t.path))).toEqual([110, 111, 112, 113]);
    expect(plan.thumbs.every(t => t.size === GRID_THUMB_SIZE)).toBe(true);
    expect(plan.thumbs.some(t => idx(t.path) >= 100 && idx(t.path) <= 109)).toBe(false);
    expect(plan.originals.map(idx)).toEqual([100, 101, 102, 103]);
  });

  it('in Compare warms only the panes\' targets, at the sizes the panes ask for', () => {
    const plan = planPrefetch({ ...base, isComparing: true, comparePaths: ['C:/f/5.png', 'C:/f/9.png'] });
    expect(plan.thumbs).toEqual([
      { path: 'C:/f/5.png', size: GRID_THUMB_SIZE },
      { path: 'C:/f/5.png', size: PREVIEW_THUMB_SIZE },
      { path: 'C:/f/9.png', size: GRID_THUMB_SIZE },
      { path: 'C:/f/9.png', size: PREVIEW_THUMB_SIZE },
    ]);
    expect(plan.originals).toEqual([]);
  });

  it('plans nothing for an empty folder', () => {
    expect(planPrefetch({ ...base, images: [], currentIndex: 0 })).toEqual({ thumbs: [], originals: [] });
  });
});

describe('aheadFor', () => {
  it('reaches further the faster the user moves', () => {
    expect([aheadFor(50), aheadFor(200), aheadFor(400), aheadFor(1000)]).toEqual([15, 8, 3, 1]);
  });
});
