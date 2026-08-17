import { describe, it, expect, beforeEach } from 'vitest';
import { useAppStore } from '../useAppStore';
import type { ComparePair, ComparePairing, ImageInfo } from '../types';

const img = (name: string): ImageInfo => ({ path: `C:/out/${name}.png`, name, mtime: 0, size: 1 });

const pairing = (pairs: ComparePair[], over: Partial<ComparePairing> = {}): ComparePairing => ({
  origin: { kind: 'folder', path: 'C:/runs/b' },
  label: 'b',
  pairs,
  unmatchedB: 0,
  withoutPrompt: 0,
  skippedUnindexed: 0,
  ...over,
});

describe('compare slots', () => {
  beforeEach(() => {
    localStorage.clear();
    useAppStore.setState(useAppStore.getInitialState(), true);
  });

  it('starts as an empty two-up comparison', () => {
    const state = useAppStore.getState();
    expect(state.batchSubMode).toBe('grid');
    expect(state.compareSlots).toEqual([null, null]);
    expect(state.compareActiveSlot).toBe(0);
  });

  it('fills the active slot and advances so two clicks pin A then B', () => {
    useAppStore.getState().toggleCompareTarget('C:/out/a.png');
    expect(useAppStore.getState().compareActiveSlot).toBe(1);
    useAppStore.getState().toggleCompareTarget('C:/out/b.png');

    expect(useAppStore.getState().compareSlots).toEqual(['C:/out/a.png', 'C:/out/b.png']);
    expect(useAppStore.getState().compareActiveSlot).toBe(0);
  });

  it('un-pins an image that is already in a slot, and targets the slot it freed', () => {
    const { toggleCompareTarget } = useAppStore.getState();
    toggleCompareTarget('C:/out/a.png');
    toggleCompareTarget('C:/out/b.png');
    useAppStore.getState().toggleCompareTarget('C:/out/a.png');

    expect(useAppStore.getState().compareSlots).toEqual([null, 'C:/out/b.png']);
    expect(useAppStore.getState().compareActiveSlot).toBe(0);
  });

  it('matches pinned paths regardless of slash direction or case', () => {
    useAppStore.getState().toggleCompareTarget('C:/out/A.png');
    useAppStore.getState().toggleCompareTarget('C:\\out\\a.png');
    expect(useAppStore.getState().compareSlots).toEqual([null, null]);
  });

  it('falls back to a free slot instead of overwriting the targeted one', () => {
    useAppStore.getState().setCompareSlot(1, 'C:/out/b.png');
    useAppStore.getState().setCompareActiveSlot(1);
    useAppStore.getState().toggleCompareTarget('C:/out/c.png');

    expect(useAppStore.getState().compareSlots).toEqual(['C:/out/c.png', 'C:/out/b.png']);
  });

  it('moves an image rather than pinning it twice', () => {
    useAppStore.getState().setCompareSlot(0, 'C:/out/a.png');
    useAppStore.getState().setCompareSlot(1, 'C:/out/a.png');
    expect(useAppStore.getState().compareSlots).toEqual([null, 'C:/out/a.png']);
  });

  it('keeps pinned images when growing and shrinking the slot count', () => {
    useAppStore.getState().setCompareSlot(0, 'C:/out/a.png');
    useAppStore.getState().setCompareSlot(1, 'C:/out/b.png');

    useAppStore.getState().setCompareSlotCount(4);
    expect(useAppStore.getState().compareSlots).toEqual(['C:/out/a.png', 'C:/out/b.png', null, null]);

    useAppStore.getState().setCompareActiveSlot(3);
    useAppStore.getState().setCompareSlotCount(2);
    expect(useAppStore.getState().compareSlots).toEqual(['C:/out/a.png', 'C:/out/b.png']);
    expect(useAppStore.getState().compareActiveSlot).toBe(1);
  });

  it('clamps the slot count to the available labels', () => {
    useAppStore.getState().setCompareSlotCount(99);
    expect(useAppStore.getState().compareSlots).toHaveLength(4);
    useAppStore.getState().setCompareSlotCount(1);
    expect(useAppStore.getState().compareSlots).toHaveLength(2);
  });

  it('un-pins an image that gets trashed or kept', () => {
    useAppStore.setState({ images: [img('a'), img('b'), img('c')] });
    useAppStore.getState().setCompareSlot(0, 'C:/out/a.png');
    useAppStore.getState().setCompareSlot(1, 'C:/out/c.png');

    useAppStore.getState().removeImages([0], 'trash');

    expect(useAppStore.getState().compareSlots).toEqual([null, 'C:/out/c.png']);
  });

  it('pins the first pair when a folder pairing is adopted', () => {
    useAppStore.getState().setComparePairing(pairing([
        { a: 'C:/runs/a/1.png', b: 'C:/runs/b/1.png', score: 1 },
        { a: 'C:/runs/a/2.png', b: 'C:/runs/b/2.png', score: 0.8 },
      ]));

    expect(useAppStore.getState().comparePairIndex).toBe(0);
    expect(useAppStore.getState().compareSlots).toEqual(['C:/runs/a/1.png', 'C:/runs/b/1.png']);
  });

  it('steps through pairs and wraps at both ends', () => {
    useAppStore.getState().setComparePairing(pairing([
        { a: 'C:/runs/a/1.png', b: 'C:/runs/b/1.png', score: 1 },
        { a: 'C:/runs/a/2.png', b: null, score: 0 },
      ], { unmatchedB: 1 }));

    useAppStore.getState().stepComparePair(1);
    expect(useAppStore.getState().comparePairIndex).toBe(1);
    // An unmatched pair empties the right-hand pane rather than leaving the previous image.
    expect(useAppStore.getState().compareSlots).toEqual(['C:/runs/a/2.png', null]);

    useAppStore.getState().stepComparePair(1);
    expect(useAppStore.getState().comparePairIndex).toBe(0);
    useAppStore.getState().stepComparePair(-1);
    expect(useAppStore.getState().comparePairIndex).toBe(1);
  });

  it('leaves slots C and D alone so they can hold a fixed reference', () => {
    useAppStore.getState().setCompareSlotCount(4);
    useAppStore.getState().setCompareSlot(2, 'C:/reference.png');
    useAppStore.getState().setComparePairing(pairing([{ a: 'C:/runs/a/1.png', b: 'C:/runs/b/1.png', score: 1 }]));

    expect(useAppStore.getState().compareSlots).toEqual(
      ['C:/runs/a/1.png', 'C:/runs/b/1.png', 'C:/reference.png', null]
    );
  });

  it('drops the pairing when the library moves to another folder', () => {
    useAppStore.getState().setFolderPath('C:/runs/a');
    useAppStore.getState().setComparePairing(pairing([{ a: 'C:/runs/a/1.png', b: 'C:/runs/b/1.png', score: 1 }]));

    // Re-scanning the same folder keeps it; opening a different one does not.
    useAppStore.getState().setFolderPath('C:/runs/a');
    expect(useAppStore.getState().comparePairing).not.toBeNull();

    useAppStore.getState().setFolderPath('C:/runs/other');
    expect(useAppStore.getState().comparePairing).toBeNull();
    expect(useAppStore.getState().comparePairIndex).toBe(0);
  });

  it('keeps follow mode and a pair walk from fighting over the same slots', () => {
    useAppStore.getState().setCompareFollow(true);
    expect(useAppStore.getState().compareFollow).toBe(true);

    useAppStore.getState().setComparePairing(pairing([
      { a: 'C:/runs/a/1.png', b: 'C:/runs/b/1.png', score: 1 },
    ]));
    expect(useAppStore.getState().compareFollow).toBe(false);

    useAppStore.getState().setCompareFollow(true);
    expect(useAppStore.getState().comparePairing).toBeNull();
  });

  it('drops the pairing when the slots are cleared', () => {
    useAppStore.getState().setComparePairing(pairing([{ a: 'C:/runs/a/1.png', b: 'C:/runs/b/1.png', score: 1 }]));
    useAppStore.getState().clearCompareSlots();
    expect(useAppStore.getState().comparePairing).toBeNull();
  });

  it('clears every slot at once', () => {
    useAppStore.getState().setCompareSlot(0, 'C:/out/a.png');
    useAppStore.getState().setCompareSlot(1, 'C:/out/b.png');
    useAppStore.getState().setCompareActiveSlot(1);

    useAppStore.getState().clearCompareSlots();
    expect(useAppStore.getState().compareSlots).toEqual([null, null]);
    expect(useAppStore.getState().compareActiveSlot).toBe(0);
  });
});
