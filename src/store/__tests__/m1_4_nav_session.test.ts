import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ComparePairing, ImageInfo } from '../types';

const settingsFile = vi.hoisted(() => ({
  workshop: {
    filter: undefined as any,
    filterSavedAt: 0,
  },
  saveCalls: 0,
}));

vi.mock('../../api', () => ({
  api: {
    getSettings: async () => ({ workshop: settingsFile.workshop }),
    patchSettings: async (patch: any) => {
      if (patch?.workshop) {
        if (patch.workshop.filter !== undefined) settingsFile.workshop.filter = patch.workshop.filter;
        if (patch.workshop.filterSavedAt !== undefined) {
          settingsFile.workshop.filterSavedAt = patch.workshop.filterSavedAt;
        }
      }
      settingsFile.saveCalls += 1;
      return { workshop: settingsFile.workshop };
    },
  },
}));

import { useAppStore } from '../useAppStore';

const makeImg = (path: string, mtime = 1): ImageInfo => ({
  path,
  name: path.split(/[\\/]/).pop() || path,
  mtime,
  size: 100,
});

const makePairing = (pairs: { a: string; b: string | null; score: number }[]): ComparePairing => ({
  origin: { kind: 'folder', path: 'C:/runs/b' },
  label: 'b',
  pairs,
  unmatchedB: 0,
  withoutPrompt: 0,
  skippedUnindexed: 0,
});

describe('M1.4 navigationSlice & sessionSlice hotfixes', () => {
  beforeEach(() => {
    localStorage.clear();
    settingsFile.workshop = { filter: undefined, filterSavedAt: 0 };
    settingsFile.saveCalls = 0;
    useAppStore.setState(useAppStore.getInitialState(), true);
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('setImages clamps currentIndex, clears stale metadata when current image changes or empties, and remaps checkedIndices case/slash-insensitively', () => {
    useAppStore.setState({
      images: [makeImg('C:\\out\\a.png'), makeImg('C:\\out\\b.png'), makeImg('C:\\out\\c.png')],
      currentIndex: 2,
      checkedIndices: [1, 2],
      currentMetadata: {
        prompt: 'old prompt',
        enhanced_prompt: null,
        negative_prompt: null,
        steps: 20,
        sampler: 'euler',
        cfg: 7,
        seed: 1,
        model: 'sd',
        raw: '',
      },
    });

    // Shrink list so currentIndex (2) is out of bounds -> clamps to 1; checked index 1 matches with normalized path
    useAppStore.getState().setImages([makeImg('c:/out/x.png'), makeImg('c:/out/B.png')]);
    let s = useAppStore.getState();
    expect(s.currentIndex).toBe(1);
    expect(s.currentMetadata).toBeNull();
    expect(s.checkedIndices).toEqual([1]);

    // Keeping same image at currentIndex preserves metadata
    useAppStore.setState({
      currentMetadata: {
        prompt: 'keep me',
        enhanced_prompt: null,
        negative_prompt: null,
        steps: null,
        sampler: null,
        cfg: null,
        seed: null,
        model: null,
        raw: '',
      },
    });
    useAppStore.getState().setImages([makeImg('c:/out/x.png'), makeImg('C:\\Out\\b.png'), makeImg('c:/out/z.png')]);
    expect(useAppStore.getState().currentMetadata?.prompt).toBe('keep me');

    // Emptying list clamps to 0 and clears metadata
    useAppStore.getState().setImages([]);
    s = useAppStore.getState();
    expect(s.currentIndex).toBe(0);
    expect(s.currentMetadata).toBeNull();
    expect(s.checkedIndices).toEqual([]);
  });

  it('insertImage prevents normalized duplicates, clamps index, shifts currentIndex and checkedIndices, and resets batchMap', () => {
    useAppStore.setState({
      images: [makeImg('C:/out/1.png'), makeImg('C:/out/2.png')],
      currentIndex: 1,
      checkedIndices: [0, 1],
      batchMap: { 0: [0, 1], 1: [0, 1] },
      batchRange: [0, 1],
    });

    // Duplicate with different slash/case is ignored
    useAppStore.getState().insertImage(makeImg('c:\\out\\1.png'), 0);
    expect(useAppStore.getState().images).toHaveLength(2);

    // Insert at clamped negative index (0) shifts currentIndex (1 -> 2) and checkedIndices ([0, 1] -> [1, 2])
    useAppStore.getState().insertImage(makeImg('C:/out/0.png'), -5);
    let s = useAppStore.getState();
    expect(s.images.map(i => i.name)).toEqual(['0.png', '1.png', '2.png']);
    expect(s.currentIndex).toBe(2);
    expect(s.checkedIndices).toEqual([1, 2]);
    expect(s.batchMap).toEqual({});
    expect(s.batchRange).toBeNull();

    // Insert past end clamps to length without shifting earlier currentIndex
    useAppStore.getState().insertImage(makeImg('C:/out/3.png'), 999);
    s = useAppStore.getState();
    expect(s.images.map(i => i.name)).toEqual(['0.png', '1.png', '2.png', '3.png']);
    expect(s.currentIndex).toBe(2);
  });

  it('removeImages prunes comparePairing pairs and clamps comparePairIndex or resets when empty', () => {
    useAppStore.setState({
      images: [makeImg('C:/runs/a/1.png'), makeImg('C:/runs/a/2.png'), makeImg('C:/runs/b/2.png')],
      comparePairing: makePairing([
        { a: 'C:/runs/a/1.png', b: 'C:/runs/b/1.png', score: 1 },
        { a: 'C:/runs/a/2.png', b: 'C:/runs/b/2.png', score: 0.9 },
      ]),
      comparePairIndex: 1,
    });

    // Remove a/1.png (drops pair 0) and b/2.png (nulls pair 1's b); index 1 clamps to 0
    useAppStore.getState().removeImages([0, 2], 'trash');
    let s = useAppStore.getState();
    expect(s.comparePairing?.pairs).toEqual([{ a: 'C:/runs/a/2.png', b: null, score: 0.9 }]);
    expect(s.comparePairIndex).toBe(0);

    // Remove remaining a/2.png -> pairing becomes null
    useAppStore.getState().removeImages([0], 'trash');
    s = useAppStore.getState();
    expect(s.comparePairing).toBeNull();
    expect(s.comparePairIndex).toBe(0);
  });

  it('sessionSlice setFolderPath normalizes folderKey for recentFolders and movedFolder check', () => {
    useAppStore.getState().setFolderPath('C:\\Out\\Sub\\');
    useAppStore.setState({
      images: [makeImg('C:/Out/Sub/1.png'), makeImg('C:/Out/Sub/2.png')],
      checkedIndices: [0],
    });
    useAppStore.getState().removeImages([1], 'trash');
    expect(useAppStore.getState().undoStack).toHaveLength(1);

    // Same folder with different slash/case should not duplicate recentFolders or clear undoStack/checkedIndices
    useAppStore.getState().setFolderPath('c:/out/sub');
    const s = useAppStore.getState();
    expect(s.recentFolders).toHaveLength(1);
    expect(s.undoStack).toHaveLength(1);
    expect(s.checkedIndices).toEqual([0]);
  });

  it('workshopFilterSync flushes pending write on unmount cleanup and pagehide', async () => {
    vi.useFakeTimers();
    vi.resetModules();
    const { useAppStore: freshStore } = await import('../useAppStore');
    const { startWorkshopFilterSync } = await import('../workshopFilterSync');

    const stop = await startWorkshopFilterSync();

    // Pending write flushed on pagehide before 300ms timer fires
    freshStore.getState().setWorkshopFilter({
      ...freshStore.getState().workshopFilter,
      exact_match: ['pagehide-flush'],
    });
    window.dispatchEvent(new Event('pagehide'));
    await Promise.resolve();
    await Promise.resolve();
    expect(settingsFile.workshop.filter.exact_match).toEqual(['pagehide-flush']);

    // Pending write flushed on unmount cleanup stop()
    freshStore.getState().setWorkshopFilter({
      ...freshStore.getState().workshopFilter,
      exact_match: ['unmount-flush'],
    });
    stop();
    await Promise.resolve();
    await Promise.resolve();
    expect(settingsFile.workshop.filter.exact_match).toEqual(['unmount-flush']);
  });
});
