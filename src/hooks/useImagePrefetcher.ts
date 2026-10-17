import { useEffect, useRef } from 'react';
import { assetSrc } from '../api';
import { scheduleThumbnailGeneration, GRID_THUMB_SIZE, PREVIEW_THUMB_SIZE } from '../components/Thumbnail';

/**
 * The one place that guesses what the user will look at next and warms it.
 *
 * There used to be three: a hidden `ImageCache` in App (originals and grid thumbnails, 150 ms
 * after a move), App's pre-cache effect (grid thumbnails ±40–60, after 300 ms) and the viewer's
 * own (1024 px previews ahead, after 500 ms plus 100 ms a guess). Each kept its own timer and
 * pushed into the same thumbnail queue without knowing about the others. Now one plan is made
 * per move, in the order it should be served, with a budget for each view.
 *
 * Every thumbnail asked for here is `prefetch`: it waits while the image on screen loads and is
 * dropped by the next image change if no tile came to want it meanwhile. Originals go through the
 * browser instead (they are what the viewer swaps to at full size) and the ones no longer wanted
 * are cancelled.
 */
export interface PrefetchInput {
  images: { path: string }[];
  currentIndex: number;
  batchMode: boolean;
  batchRange: [number, number] | null;
  batchMap: Record<number, [number, number]>;
  /** Compare's own targets: the pinned pair and the pairs either side. Empty when not comparing. */
  comparePaths: string[];
  isComparing: boolean;
  /** "Image Cache Range" in Settings: originals either side in Single, thumbnails either side in Batch. */
  cacheSize: number;
  /** How far, in images, the last moves have gone ahead each time — set by the caller from speed. */
  ahead: number;
  /** +1 when the user is moving forward, −1 backward. */
  direction: 1 | -1;
}

export interface PrefetchPlan {
  /** Thumbnails to warm, most wanted first. */
  thumbs: { path: string; size: number }[];
  /** Originals for the browser to hold. */
  originals: string[];
}

/** Grid thumbnails either side of the cursor (Single) or the batch (Batch). */
const SINGLE_REACH = 40;
const BATCH_REACH = 60;
/** Previews kept warm behind the cursor, for stepping back. */
const BEHIND = 2;
/** Originals of the batch's first tiles, for opening one in Single. */
const BATCH_ORIGINALS = 4;

export const planPrefetch = (p: PrefetchInput): PrefetchPlan => {
  const thumbs: PrefetchPlan['thumbs'] = [];
  const seen = new Set<string>();
  const want = (path: string | undefined, size: number) => {
    if (!path) return;
    const key = `${path}|${size}`;
    if (seen.has(key)) return;
    seen.add(key);
    thumbs.push({ path, size });
  };
  const at = (i: number) => (i >= 0 && i < p.images.length ? p.images[i].path : undefined);

  // Compare pins a few images; a batch-sized window would put 100+ jobs in front of its panes.
  // Exactly the sizes a pane asks for, or the warm-up lands in the wrong cache entry.
  if (p.isComparing) {
    for (const path of p.comparePaths) {
      want(path, GRID_THUMB_SIZE);
      want(path, PREVIEW_THUMB_SIZE);
    }
    return { thumbs, originals: [] };
  }
  if (p.images.length === 0) return { thumbs, originals: [] };

  if (p.batchMode && p.batchRange) {
    const [lo, hi] = p.batchRange;
    // The next batch first: it is the one a step shows.
    const next = p.batchMap[hi + 1];
    if (next) for (let i = next[0]; i <= next[1]; i++) want(at(i), GRID_THUMB_SIZE);
    // Then outwards from the batch, nearest first. Its own tiles the batch view asks for itself.
    const reach = Math.max(BATCH_REACH, p.cacheSize);
    for (let k = 1; k <= reach; k++) {
      want(at(hi + k), GRID_THUMB_SIZE);
      want(at(lo - k), GRID_THUMB_SIZE);
    }
    const originals: string[] = [];
    for (let i = lo; i <= Math.min(hi, lo + BATCH_ORIGINALS - 1); i++) {
      const path = at(i);
      if (path) originals.push(path);
    }
    return { thumbs, originals };
  }

  const c = p.currentIndex;
  // Previews where the user is heading — further the faster they go — then a couple behind.
  for (let k = 1; k <= p.ahead; k++) want(at(c + p.direction * k), PREVIEW_THUMB_SIZE);
  for (let k = 1; k <= BEHIND; k++) want(at(c - p.direction * k), PREVIEW_THUMB_SIZE);
  // Grid thumbnails for the sidebar, nearest first, the way the user is going first.
  for (let k = 1; k <= SINGLE_REACH; k++) {
    want(at(c + p.direction * k), GRID_THUMB_SIZE);
    want(at(c - p.direction * k), GRID_THUMB_SIZE);
  }
  const originals: string[] = [];
  for (let k = 1; k <= p.cacheSize; k++) {
    for (const i of [c + p.direction * k, c - p.direction * k]) {
      const path = at(i);
      if (path) originals.push(path);
    }
  }
  return { thumbs, originals };
};

/** How far ahead to warm previews, from the time since the previous move. */
export const aheadFor = (msSinceLastMove: number) =>
  msSinceLastMove < 100 ? 15 : msSinceLastMove < 250 ? 8 : msSinceLastMove < 500 ? 3 : 1;

/**
 * Wait this long after a move before guessing: long enough that holding an arrow key does not
 * queue a plan per image, short enough that the next image is usually ready when it is reached.
 */
const SETTLE_MS = 200;

type HookInput = Omit<PrefetchInput, 'ahead' | 'direction'> & { reloadTimestamp: number };

export const useImagePrefetcher = (input: HookInput) => {
  const { images, currentIndex, batchMode, batchRange, batchMap, comparePaths, isComparing, cacheSize, reloadTimestamp } = input;

  // Speed and direction of travel, updated once per move.
  const travel = useRef({ at: Date.now(), index: currentIndex, ahead: 1, direction: 1 as 1 | -1 });
  if (travel.current.index !== currentIndex) {
    const now = Date.now();
    travel.current = {
      at: now,
      index: currentIndex,
      ahead: aheadFor(now - travel.current.at),
      direction: currentIndex >= travel.current.index ? 1 : -1,
    };
  }

  // Originals being held, by URL, so a new plan cancels the ones it no longer wants.
  const held = useRef(new Map<string, HTMLImageElement>());

  useEffect(() => {
    const timer = window.setTimeout(() => {
      const { ahead, direction } = travel.current;
      const plan = planPrefetch({
        images, currentIndex, batchMode, batchRange, batchMap, comparePaths, isComparing, cacheSize, ahead, direction,
      });
      for (const { path, size } of plan.thumbs) {
        scheduleThumbnailGeneration(path, 'prefetch', size).catch(() => {});
      }
      const wanted = new Set(plan.originals.map(path => assetSrc(path, reloadTimestamp)));
      for (const [url, img] of held.current) {
        if (wanted.has(url)) continue;
        img.src = '';
        held.current.delete(url);
      }
      for (const url of wanted) {
        if (held.current.has(url)) continue;
        const img = new Image();
        img.decoding = 'async';
        img.src = url;
        held.current.set(url, img);
      }
    }, SETTLE_MS);
    return () => clearTimeout(timer);
  }, [images, currentIndex, batchMode, batchRange, batchMap, comparePaths, isComparing, cacheSize, reloadTimestamp]);

  useEffect(() => () => {
    for (const img of held.current.values()) img.src = '';
    held.current.clear();
  }, []);
};
