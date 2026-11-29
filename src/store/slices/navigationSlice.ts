import { AppSliceCreator, NavigationSlice, UndoAction, ImageInfo, MAX_COMPARE_SLOTS } from '../types';

/** Same file, written either way by the backend and the webview asset layer. */
const pathKey = (p: string) => p.replace(/\\/g, '/').toLowerCase();
const samePath = (a: string | null, b: string | null) =>
  !!a && !!b && pathKey(a) === pathKey(b);

export const createNavigationSlice: AppSliceCreator<NavigationSlice> = (set, get) => ({
  images: [],
  currentIndex: 0,
  currentMetadata: null,
  viewMode: 'Single',
  batchMode: false,
  batchSubMode: 'grid',
  compareSlots: [null, null],
  compareActiveSlot: 0,
  comparePairing: null,
  comparePairIndex: 0,
  compareFollow: false,
  compareFollowScope: null,
  undoStack: [],
  indexProgress: null,
  batchRange: null,
  batchMap: {},
  checkedIndices: [],

  // Checks follow their images by path through any new listing (a watcher update, a re-sort),
  // in every view: they are shown and acted on in every view, so dropping them outside Peaking
  // made a selection vanish whenever a new render landed in the folder.
  setImages: (images) => {
    const { checkedIndices, images: prevImages, currentIndex } = get();
    let newChecked: number[] = [];
    if (checkedIndices.length > 0) {
      const checkedPaths = new Set(
        checkedIndices.map(i => prevImages[i]?.path).filter((p): p is string => !!p).map(pathKey)
      );
      newChecked = images.map((img, i) => checkedPaths.has(pathKey(img.path)) ? i : -1).filter(i => i >= 0);
    }
    const nextIndex = images.length === 0 ? 0 : Math.max(0, Math.min(currentIndex, images.length - 1));
    const prevCurrentPath = prevImages[currentIndex]?.path ?? null;
    const nextCurrentPath = images[nextIndex]?.path ?? null;
    const sameCurrent = images.length > 0 && samePath(prevCurrentPath, nextCurrentPath);
    set({
      images,
      checkedIndices: newChecked,
      currentIndex: nextIndex,
      ...(sameCurrent ? {} : { currentMetadata: null }),
    });
  },
  // Zustand notifies every subscriber on every `set`, even one that changes nothing — and the
  // big components subscribe to the whole store, so a redundant write costs a render of the
  // sidebar and its grid. These are written from effects that re-run on unrelated state
  // changes and often land on the value already held, so they skip the write entirely.
  setCurrentIndex: (index) => {
    if (get().currentIndex === index) return;
    set({ currentIndex: index, currentMetadata: null });
  },
  setCurrentMetadata: (metadata) => {
    if (get().currentMetadata === metadata) return;
    set({ currentMetadata: metadata });
  },
  setIndexProgress: (progress) => {
    const prev = get().indexProgress;
    if (prev && progress
      && prev.total === progress.total
      && prev.current === progress.current
      && prev.is_indexing === progress.is_indexing) return;
    set({ indexProgress: progress });
  },
  setViewMode: (mode) => set({ viewMode: mode, batchMode: mode === 'Batch' }),
  setBatchMode: (mode) => set({ batchMode: mode, viewMode: mode ? 'Batch' : 'Single' }),
  setBatchSubMode: (batchSubMode) => set({ batchSubMode }),

  setCompareSlot: (slot, path) => set((state) => {
    if (slot < 0 || slot >= state.compareSlots.length) return {};
    const compareSlots = [...state.compareSlots];
    // A given image occupies at most one slot, so re-pinning it moves it rather than
    // producing a pane compared against itself.
    if (path) {
      for (let i = 0; i < compareSlots.length; i++) {
        if (i !== slot && samePath(compareSlots[i], path)) compareSlots[i] = null;
      }
    }
    compareSlots[slot] = path;
    return { compareSlots };
  }),

  toggleCompareTarget: (path) => set((state) => {
    const compareSlots = [...state.compareSlots];
    const pinned = compareSlots.findIndex(p => samePath(p, path));
    if (pinned >= 0) {
      compareSlots[pinned] = null;
      return { compareSlots, compareActiveSlot: pinned };
    }
    // Prefer the slot the user selected; if it is already taken, fall back to the first
    // empty one so a second click never silently overwrites the image being looked at.
    const slot = compareSlots[state.compareActiveSlot] === null
      ? state.compareActiveSlot
      : compareSlots.findIndex(p => p === null);
    const target = slot >= 0 ? slot : state.compareActiveSlot;
    compareSlots[target] = path;
    return {
      compareSlots,
      compareActiveSlot: (target + 1) % compareSlots.length,
    };
  }),

  setCompareActiveSlot: (compareActiveSlot) => set((state) => (
    compareActiveSlot >= 0 && compareActiveSlot < state.compareSlots.length ? { compareActiveSlot } : {}
  )),

  setCompareSlotCount: (count) => set((state) => {
    const next = Math.max(2, Math.min(MAX_COMPARE_SLOTS, count));
    const compareSlots = Array.from({ length: next }, (_, i) => state.compareSlots[i] ?? null);
    return { compareSlots, compareActiveSlot: Math.min(state.compareActiveSlot, next - 1) };
  }),

  clearCompareSlots: () => set((state) => ({
    compareSlots: state.compareSlots.map(() => null),
    compareActiveSlot: 0,
    // The slots now contradict the pairing, so the pair counter would be lying.
    comparePairing: null,
    comparePairIndex: 0,
  })),

  setComparePairing: (comparePairing) => {
    set({ comparePairing, comparePairIndex: 0, ...(comparePairing ? { compareFollow: false } : {}) });
    if (comparePairing && comparePairing.pairs.length > 0) get().goToComparePair(0);
  },

  goToComparePair: (index) => set((state) => {
    const pairs = state.comparePairing?.pairs ?? [];
    if (pairs.length === 0) return {};
    const clamped = Math.max(0, Math.min(pairs.length - 1, index));
    const pair = pairs[clamped];
    const compareSlots = [...state.compareSlots];
    compareSlots[0] = pair.a;
    if (compareSlots.length > 1) compareSlots[1] = pair.b;
    // Slots C/D stay as the user left them: they are useful as a fixed reference to hold
    // a pair up against while stepping through the run.
    return { comparePairIndex: clamped, compareSlots };
  }),

  // Follow mode drives both slots off the cursor, so a precomputed pair walk would be
  // fighting it for the same two slots.
  setCompareFollow: (compareFollow) => set(compareFollow
    ? { compareFollow, comparePairing: null, comparePairIndex: 0 }
    : { compareFollow }),

  setCompareFollowScope: (compareFollowScope) => set({ compareFollowScope }),

  stepComparePair: (delta) => {
    const { comparePairing, comparePairIndex } = get();
    const total = comparePairing?.pairs.length ?? 0;
    if (total === 0) return;
    get().goToComparePair((((comparePairIndex + delta) % total) + total) % total);
  },
  setBatchRange: (batchRange) => {
    const prev = get().batchRange;
    if (prev === batchRange) return;
    if (prev && batchRange && prev[0] === batchRange[0] && prev[1] === batchRange[1]) return;
    set({ batchRange });
  },

  // Recomputed from scratch whenever the image list or the prompt index changes, which during
  // a scan is once a second — and lands on the identical grouping nearly every time.
  setBatchMap: (batchMap) => {
    const prev = get().batchMap;
    const keys = Object.keys(batchMap);
    const unchanged = keys.length === Object.keys(prev).length && keys.every(k => {
      const a = prev[k as unknown as number];
      const b = batchMap[k as unknown as number];
      return a && b && a[0] === b[0] && a[1] === b[1];
    });
    if (unchanged) return;
    set({ batchMap });
  },

  toggleCheck: (index) => set((state) => {
    const checked = state.checkedIndices.includes(index)
      ? state.checkedIndices.filter(i => i !== index)
      : [...state.checkedIndices, index];
    return { checkedIndices: checked };
  }),
  clearChecks: () => set({ checkedIndices: [] }),
  setCheckedIndices: (checkedIndices) => set({ checkedIndices }),

  pushUndo: (action) => set((state) => ({
    undoStack: [action, ...state.undoStack].slice(0, 50)
  })),

  popUndo: () => {
    const { undoStack } = get();
    if (undoStack.length === 0) return undefined;
    const action = undoStack[0];
    set({ undoStack: undoStack.slice(1) });
    return action;
  },

  insertImage: (info, index) => set((state) => {
    // Undo moves the file back before re-inserting it, and the folder watcher can list it again
    // first (or a reload already did): inserting again would show the image twice.
    if (state.images.some(img => samePath(img.path, info.path))) return {};
    const insertAt = Math.max(0, Math.min(index, state.images.length));
    const newImages = [...state.images];
    newImages.splice(insertAt, 0, info);
    const currentIndex = state.images.length > 0 && insertAt <= state.currentIndex
      ? state.currentIndex + 1
      : state.currentIndex;
    const checkedIndices = state.checkedIndices.map(i => (i >= insertAt ? i + 1 : i));
    return {
      images: newImages,
      currentIndex,
      checkedIndices,
      batchMap: {},
      batchRange: null,
    };
  }),

  removeImages: (indices, undoType) => set((state) => {
    // One pass over the list, whatever the number removed: splicing each index out and asking
    // `indices.includes` per image was O(removed × images) — seconds for a few thousand
    // classified out of a folder of tens of thousands.
    const gone = new Set(indices);
    const ascending = [...gone].sort((a, b) => a - b);
    /** How many removed indices lie below `i`. */
    const removedBelow = (i: number) => {
      let lo = 0, hi = ascending.length;
      while (lo < hi) { const mid = (lo + hi) >> 1; if (ascending[mid] < i) lo = mid + 1; else hi = mid; }
      return lo;
    };

    // In original order, which is the order Undo restores them in.
    const removedImages: { info: ImageInfo, index: number }[] =
      ascending.map(index => ({ info: state.images[index], index }));
    const newImages = state.images.filter((_, i) => !gone.has(i));

    let newUndoStack = state.undoStack;
    if (undoType) {
        const targetFolder = undoType === 'keep' ? '_Keep' : undoType === 'trash' ? '_Trash' : '';
        const undoAction: UndoAction = {
            type: undoType,
            originalImages: removedImages, // Restore in original order
            targetFolder
        };
        // Push synchronously within the same state update to avoid the prior
        // setTimeout(0) ordering race against subsequent store updates.
        newUndoStack = [undoAction, ...state.undoStack].slice(0, 50);
    }

    let nextIndex = state.currentIndex;
    if (gone.has(state.currentIndex)) {
        nextIndex = Math.min(ascending[0], newImages.length - 1);
    } else {
        nextIndex = Math.max(0, state.currentIndex - removedBelow(state.currentIndex));
    }

    const newCheckedIndices = state.checkedIndices
        .filter(i => !gone.has(i))
        .map(i => i - removedBelow(i));

    // A trashed/kept image no longer lives at the pinned path, so drop it from compare
    // rather than leaving a pane pointing at a file that is gone.
    const removedPaths = removedImages.map(r => r.info?.path).filter(Boolean) as string[];
    const isRemoved = (p: string | null | undefined) => !!p && removedPaths.some(removed => samePath(removed, p));
    const compareSlots = state.compareSlots.map(p =>
      isRemoved(p) ? null : p
    );

    let comparePairing = state.comparePairing;
    let comparePairIndex = state.comparePairIndex;
    if (comparePairing) {
      const nextPairs = comparePairing.pairs
        .filter(pair => !isRemoved(pair.a))
        .map(pair => (pair.b && isRemoved(pair.b) ? { ...pair, b: null } : pair));
      if (nextPairs.length === 0) {
        comparePairing = null;
        comparePairIndex = 0;
      } else {
        comparePairing = { ...comparePairing, pairs: nextPairs };
        comparePairIndex = Math.max(0, Math.min(state.comparePairIndex, nextPairs.length - 1));
      }
    }

    return {
      images: newImages,
      currentIndex: Math.max(0, nextIndex),
      currentMetadata: null,
      batchRange: null,
      batchMap: {}, // [Fix] Force re-calculation of batches after removal
      checkedIndices: newCheckedIndices,
      undoStack: newUndoStack,
      compareSlots,
      comparePairing,
      comparePairIndex,
    };
  }),
});
