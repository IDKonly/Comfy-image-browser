import { useEffect, useMemo, useRef } from 'react';
import { useShallow } from 'zustand/react/shallow';
import { useAppStore } from '../store/useAppStore';
import type { ImageInfo } from '../store/types';

/**
 * Compare mode's ties to the library: seeding the slots on entry, Follow, keeping the cursor on
 * the pair being looked at. Answers the images Compare will want next, for the prefetcher.
 */
export const useCompareSync = ({ isComparing, images, currentIndex, batchMap }: {
  isComparing: boolean;
  images: ImageInfo[];
  currentIndex: number;
  batchMap: Record<number, [number, number]>;
}) => {
  const { compareFollow, comparePairing, comparePairIndex, compareSlots, setCompareSlot, setCurrentIndex } = useAppStore(
    useShallow(s => ({
      compareFollow: s.compareFollow, comparePairing: s.comparePairing, comparePairIndex: s.comparePairIndex,
      compareSlots: s.compareSlots, setCompareSlot: s.setCompareSlot, setCurrentIndex: s.setCurrentIndex,
    })),
  );
  const compareSlotsKey = compareSlots.join('|');

  // Entering Compare with nothing pinned seeds A with the current image and B with the
  // start of the next batch — the "two consecutive runs of the same prompt" case that
  // motivates the view, ready to read without any setup. Seeding happens once per entry:
  // emptying the slots again is a deliberate act, and re-filling them would undo it.
  const compareSeeded = useRef(false);
  useEffect(() => {
    if (!isComparing) { compareSeeded.current = false; return; }
    // Follow mode fills both slots off the cursor; seeding would only flash a stale pair.
    if (compareSeeded.current || compareFollow || images.length === 0) return;
    compareSeeded.current = true;

    if (useAppStore.getState().compareSlots.some(Boolean)) return;
    const first = images[currentIndex];
    if (!first) return;
    setCompareSlot(0, first.path);
    const range = batchMap[currentIndex];
    const next = images[range ? range[1] + 1 : currentIndex + 1];
    if (next) setCompareSlot(1, next.path);
  }, [isComparing, compareFollow, images, currentIndex, batchMap, setCompareSlot]);

  // Follow mode is the mirror of the pair walk below: instead of the cursor chasing the
  // comparison, the comparison chases the cursor, so browsing the library *is* the compare.
  useEffect(() => {
    if (!isComparing || !compareFollow) return;
    const current = images[currentIndex];
    if (!current) return;
    const norm = (p: string) => p.replace(/\\/g, '/').toLowerCase();
    const slot0 = useAppStore.getState().compareSlots[0];
    if (slot0 && norm(slot0) === norm(current.path)) return;
    setCompareSlot(0, current.path);
  }, [isComparing, compareFollow, images, currentIndex, setCompareSlot]);

  // Keep the library cursor on the pair's left-hand image, so the Inspector, the grid
  // highlight and any Keep/Trash action follow along as the user steps through the run.
  useEffect(() => {
    if (!isComparing) return;
    const pair = comparePairing?.pairs[comparePairIndex];
    if (!pair) return;
    const target = pair.a.replace(/\\/g, '/').toLowerCase();
    const index = images.findIndex(img => img.path.replace(/\\/g, '/').toLowerCase() === target);
    if (index >= 0 && index !== useAppStore.getState().currentIndex) setCurrentIndex(index);
  }, [isComparing, comparePairing, comparePairIndex, images, setCurrentIndex]);

  /**
   * The images Compare will want next: the pinned pair plus its immediate neighbours in the
   * pairing. Kept as a joined key so the pre-cache effect only re-runs when it really changes.
   */
  const comparePreloadPaths = useMemo(() => {
    if (!isComparing) return [];
    const targets = new Set<string>();
    for (const path of useAppStore.getState().compareSlots) if (path) targets.add(path);
    const pairs = comparePairing?.pairs ?? [];
    for (let offset = -1; offset <= 2; offset++) {
      const pair = pairs[comparePairIndex + offset];
      if (!pair) continue;
      targets.add(pair.a);
      if (pair.b) targets.add(pair.b);
    }
    return [...targets];
  }, [isComparing, comparePairing, comparePairIndex, compareSlotsKey]);

  return comparePreloadPaths;
};
