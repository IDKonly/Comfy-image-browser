import React, { useRef, useEffect, useLayoutEffect, useMemo, useState, useCallback, memo } from "react";
import { Check } from "lucide-react";
import { Thumbnail } from "./Thumbnail";
import { useAppStore } from "../store/useAppStore";
import { COMPARE_SLOT_LABELS } from "../store/types";
import type { ImageInfo } from "../store/types";
import { api } from "../api";

const normalizePath = (p: string) => p.replace(/\\/g, '/').toLowerCase();

/*
 * The library sidebar as a masonry grid: every thumbnail at its image's own proportions, each in
 * the shortest column. Layout is arithmetic over the whole list (a few ms for 30k images) and only
 * the tiles within about a screen of the viewport are rendered, so the page holds the same few
 * dozen elements whether the folder has a hundred images or a hundred thousand.
 */
const GAP = 6;
// Rendered beyond the viewport, in rows (one column width ≈ one row): about as much as the old
// list's one-row overscan. Every tile is a thumbnail with its own spinner and transitions, so a
// generous margin costs more in rendering than it saves in pop-in — a screen either side made
// Peaking (small tiles, many per screen) drop to ~8fps while scrolling.
const OVERSCAN_ROWS_ABOVE = 0.5;
const OVERSCAN_ROWS_BELOW = 1.5;
const FALLBACK_RATIO = 1;        // height/width until an image's size is known

// Pixel sizes by path+mtime, shared so switching folders and back is instant. Bounded: keyed by
// mtime, every regenerated file adds an entry, and every folder visited stays otherwise.
const dimsCache = new Map<string, [number, number]>();
const DIMS_CACHE_MAX = 150_000;
/** Over the cap, forget every size but the current folder's. */
const pruneDims = (images: ImageInfo[]) => {
  if (dimsCache.size <= DIMS_CACHE_MAX) return;
  const keep = new Set(images.map(dimsKey));
  for (const k of dimsCache.keys()) if (!keep.has(k)) dimsCache.delete(k);
};
const dimsKey = (img: ImageInfo) => `${img.path}|${img.mtime}`;
const ratioOf = (img: ImageInfo) => {
  const d = dimsCache.get(dimsKey(img));
  return d && d[0] > 0 ? d[1] / d[0] : FALLBACK_RATIO;
};

/**
 * Fetch the sizes `images` still lacks — those nearest `focus` first, so the part on screen
 * settles before the rest — and return a counter that moves as they land.
 */
function useImageSizes(images: ImageInfo[], focus: number): number {
  const [version, setVersion] = useState(0);
  const focusRef = useRef(focus);
  focusRef.current = focus;

  useEffect(() => {
    pruneDims(images);
    const missing: number[] = [];
    images.forEach((img, i) => { if (!dimsCache.has(dimsKey(img))) missing.push(i); });
    if (!missing.length) return;
    const f = focusRef.current;
    missing.sort((a, b) => Math.abs(a - f) - Math.abs(b - f));

    let cancelled = false;
    (async () => {
      let pos = 0;
      while (pos < missing.length && !cancelled) {
        const size = pos === 0 ? 400 : 4000;   // a quick first screenful, then big chunks
        const chunk = missing.slice(pos, pos + size);
        pos += size;
        let dims: [number, number][];
        try {
          dims = await api.getImageDimensions(chunk.map(i => images[i].path));
        } catch (e) {
          console.error("Image sizes failed", e);
          return;
        }
        chunk.forEach((i, k) => {
          const d = dims[k];
          if (d && d[0] > 0 && d[1] > 0) dimsCache.set(dimsKey(images[i]), d);
        });
        if (!cancelled) setVersion(v => v + 1);
      }
    })();
    return () => { cancelled = true; };
  }, [images]);

  return version;
}

interface Layout {
  x: Float64Array;
  y: Float64Array;
  h: Float64Array;
  colWidth: number;
  columns: number[][];   // image indices per column, top to bottom
  height: number;
}

function computeLayout(images: ImageInfo[], width: number, columnCount: number): Layout {
  const n = images.length;
  const colWidth = Math.max(1, (width - GAP * (columnCount + 1)) / columnCount);
  const colY = new Array(columnCount).fill(GAP);
  const columns: number[][] = Array.from({ length: columnCount }, () => []);
  const x = new Float64Array(n), y = new Float64Array(n), h = new Float64Array(n);
  for (let i = 0; i < n; i++) {
    let k = 0;
    for (let c = 1; c < columnCount; c++) if (colY[c] < colY[k] - 0.5) k = c;
    const height = colWidth * ratioOf(images[i]);
    x[i] = GAP + k * (colWidth + GAP);
    y[i] = colY[k];
    h[i] = height;
    colY[k] += height + GAP;
    columns[k].push(i);
  }
  return { x, y, h, colWidth, columns, height: Math.max(GAP, ...colY) };
}

/** Indices whose box overlaps [top, bottom], in index order. */
function visibleIndices(layout: Layout, top: number, bottom: number): number[] {
  const out: number[] = [];
  for (const col of layout.columns) {
    let lo = 0, hi = col.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      const i = col[mid];
      if (layout.y[i] + layout.h[i] < top) lo = mid + 1; else hi = mid;
    }
    for (let j = lo; j < col.length && layout.y[col[j]] <= bottom; j++) out.push(col[j]);
  }
  return out.sort((a, b) => a - b);
}

/** The first image whose box reaches below `top`: what the user is looking at the top of. */
function anchorAt(layout: Layout, top: number): number {
  let best = -1;
  for (const col of layout.columns) {
    let lo = 0, hi = col.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      const i = col[mid];
      if (layout.y[i] + layout.h[i] <= top) lo = mid + 1; else hi = mid;
    }
    const i = col[lo];
    if (i !== undefined && (best < 0 || layout.y[i] < layout.y[best])) best = i;
  }
  return best;
}

interface TileProps {
  img: ImageInfo;
  idx: number;
  left: number;
  top: number;
  width: number;
  height: number;
  isCurrent: boolean;
  inBatch: boolean;
  isChecked: boolean;
  compareLabel: string | null;
  isPeaking: boolean;
  reloadTimestamp: number;
  onActivate: (idx: number) => void;
  onContext?: (e: React.MouseEvent, path: string) => void;
}

const Tile = memo(function Tile({ img, idx, left, top, width, height, isCurrent, inBatch, isChecked, compareLabel, isPeaking, reloadTimestamp, onActivate, onContext }: TileProps) {
  const border = isPeaking
    ? (isChecked ? 'border-blue-500 scale-[0.96]' : 'border-transparent hover:border-white/20')
    : compareLabel ? 'border-blue-400 ring-2 ring-blue-500/40'
    : isCurrent ? 'border-blue-500 scale-[0.98]'
    : inBatch ? 'border-blue-500/30'
    : 'border-transparent';
  return (
    <div className="absolute cursor-pointer" data-index={idx} style={{ left, top, width, height }} onClick={() => onActivate(idx)}>
      <Thumbnail
        path={img.path}
        mtime={img.mtime}
        reloadTimestamp={reloadTimestamp}
        fit="cover"
        minHeight={0}
        onContextMenu={(e) => onContext?.(e, img.path)}
        className={`w-full h-full rounded-lg border-2 transition-all duration-150 ${border}`}
      />
      {/* Checks are drawn in every view, not only Peaking: Space checks in any view, and Keep/Trash
          act on the checked images first — an invisible check used to send a different image to
          _Trash than the one on screen. */}
      {isChecked && <div className="absolute inset-0 rounded-lg bg-blue-500/20 pointer-events-none" />}
      {isChecked && (
        <div className={`absolute top-2 ${compareLabel ? 'right-2' : 'left-2'} w-5 h-5 rounded-full flex items-center justify-center shadow-lg pointer-events-none bg-blue-600 animate-in zoom-in-75 duration-150`}>
          <Check className="w-3 h-3 text-white" />
        </div>
      )}
      {isPeaking && isCurrent && <div className="absolute inset-0 rounded-lg ring-2 ring-white/50 pointer-events-none" />}
      {compareLabel && (
        <div className="absolute top-1 left-1 w-5 h-5 rounded-md bg-blue-600 text-white text-[10px] font-black flex items-center justify-center shadow-lg pointer-events-none">
          {compareLabel}
        </div>
      )}
    </div>
  );
});

interface ImageGridProps {
  images: ImageInfo[];
  currentIndex: number;
  batchRange: [number, number] | null;
  setCurrentIndex: (index: number) => void;
  reloadTimestamp: number;
  onImageContextMenu?: (e: React.MouseEvent, path: string) => void;
}

export const ImageGrid = ({ images, currentIndex, batchRange, setCurrentIndex, reloadTimestamp, onImageContextMenu }: ImageGridProps) => {
  // Only what the grid draws: subscribing to the whole store re-rendered it on every change.
  const checkedIndices = useAppStore(s => s.checkedIndices);
  const toggleCheck = useAppStore(s => s.toggleCheck);
  const viewMode = useAppStore(s => s.viewMode);
  const peakingColumns = useAppStore(s => s.peakingColumns);
  const singleColumns = useAppStore(s => s.singleColumns);
  const batchColumns = useAppStore(s => s.batchColumns);
  const batchSubMode = useAppStore(s => s.batchSubMode);
  const compareSlots = useAppStore(s => s.compareSlots);
  const toggleCompareTarget = useAppStore(s => s.toggleCompareTarget);
  const compareFollow = useAppStore(s => s.compareFollow);

  const isPeaking = viewMode === 'Peaking';
  const isComparing = viewMode === 'Batch' && batchSubMode === 'compare';
  // In follow mode the cursor drives the comparison, so a click only needs to move it —
  // pinning on top of that would fight the slot the follow effect is about to set.
  const pinOnClick = isComparing && !compareFollow;

  const scrollRef = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState({ width: 0, height: 0 });
  const [scrollTop, setScrollTop] = useState(0);
  const [isLocked, setIsLocked] = useState(true);
  const programmatic = useRef(false);
  const progFrame = useRef(0);

  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const measure = () => setSize({ width: el.clientWidth, height: el.clientHeight });
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const sizesVersion = useImageSizes(images, currentIndex);
  // Each view keeps its own column count, set from the sidebar header.
  const columnCount = Math.max(1, isPeaking ? peakingColumns : viewMode === 'Batch' ? batchColumns : singleColumns);
  const layout = useMemo(
    () => computeLayout(images, size.width, columnCount),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [images, size.width, columnCount, sizesVersion]
  );

  const scrollToY = useCallback((y: number) => {
    const el = scrollRef.current;
    if (!el) return;
    const target = Math.max(0, Math.min(y, Math.max(0, layout.height - el.clientHeight)));
    if (Math.abs(el.scrollTop - target) < 1) return;
    programmatic.current = true;
    if (progFrame.current) cancelAnimationFrame(progFrame.current);
    progFrame.current = requestAnimationFrame(() => {
      progFrame.current = 0;
      programmatic.current = false;
    });
    el.scrollTop = target;
    setScrollTop(target);
  }, [layout.height]);

  const centerOn = useCallback((idx: number) => {
    if (idx < 0 || idx >= images.length || !scrollRef.current) return;
    scrollToY(layout.y[idx] + layout.h[idx] / 2 - scrollRef.current.clientHeight / 2);
  }, [images.length, layout, scrollToY]);

  // Re-lock (auto-scroll to the focused item) whenever navigation changes currentIndex.
  // Peaking 모드에서는 사용자가 스크롤 위치를 직접 제어하므로 비활성화.
  useEffect(() => {
    if (!isPeaking) setIsLocked(true);
  }, [currentIndex, isPeaking]);

  // Keep the view steady when the layout changes under it (sizes arriving, width, columns):
  // locked, it follows the current image; otherwise the image at the top stays where it was.
  // The anchor is followed by path, so images arriving above it (a new one at the top of a
  // newest-first folder) don't push the view along.
  const prevLayout = useRef<{ layout: Layout; images: ImageInfo[] } | null>(null);
  useLayoutEffect(() => {
    const prev = prevLayout.current;
    prevLayout.current = { layout, images };
    if (!images.length) {
      if (scrollRef.current && scrollRef.current.scrollTop !== 0) scrollToY(0);
      if (!isPeaking) setIsLocked(true);
      return;
    }
    if (!size.width) return;
    if (isLocked && !isPeaking) { centerOn(currentIndex); return; }
    const el = scrollRef.current;
    if (!prev || !el || prev.layout === layout || !prev.layout.y.length) return;
    const a = anchorAt(prev.layout, el.scrollTop);
    if (a < 0) {
      if (prev.images !== images) {
        scrollToY(0);
        if (!isPeaking) setIsLocked(true);
      }
      return;
    }
    const b = prev.images === images ? a : images.findIndex(img => normalizePath(img.path) === normalizePath(prev.images[a].path));
    if (b >= 0) {
      scrollToY(layout.y[b] - (prev.layout.y[a] - el.scrollTop));
    } else {
      scrollToY(0);
      if (!isPeaking) setIsLocked(true);
    }
  }, [layout, images, isLocked, isPeaking, currentIndex, size.width, centerOn, scrollToY]);

  const frame = useRef(0);
  const onScroll = useCallback(() => {
    if (programmatic.current) return;
    setIsLocked(false);
    if (frame.current) return;
    frame.current = requestAnimationFrame(() => {
      frame.current = 0;
      if (scrollRef.current) setScrollTop(scrollRef.current.scrollTop);
    });
  }, []);
  useEffect(() => () => {
    if (frame.current) cancelAnimationFrame(frame.current);
    if (progFrame.current) cancelAnimationFrame(progFrame.current);
  }, []);

  // Latest props for the tiles' click handler, so the handler itself never changes identity and
  // the memoised tiles don't all re-render with each navigation.
  const live = useRef({ images, setCurrentIndex, toggleCheck, isPeaking, pinOnClick, toggleCompareTarget });
  live.current = { images, setCurrentIndex, toggleCheck, isPeaking, pinOnClick, toggleCompareTarget };
  const onActivate = useCallback((idx: number) => {
    const l = live.current;
    l.setCurrentIndex(idx);
    if (l.isPeaking) l.toggleCheck(idx);
    else if (l.pinOnClick && l.images[idx]) l.toggleCompareTarget(l.images[idx].path);
  }, []);

  const checked = useMemo(() => new Set(checkedIndices), [checkedIndices]);
  const compareLabels = useMemo(() => {
    const m = new Map<string, string>();
    if (isComparing) compareSlots.forEach((p, slot) => { if (p) m.set(normalizePath(p), COMPARE_SLOT_LABELS[slot]); });
    return m;
  }, [isComparing, compareSlots]);

  const view = size.height || 800;
  const shown = size.width ? visibleIndices(layout, scrollTop - layout.colWidth * OVERSCAN_ROWS_ABOVE, scrollTop + view + layout.colWidth * OVERSCAN_ROWS_BELOW) : [];

  return (
    <div ref={scrollRef} className="scrollbar-thin absolute inset-0 overflow-y-auto overflow-x-hidden" onScroll={onScroll}>
      {images.length === 0 && (
        <div className="flex items-center justify-center h-full opacity-20 italic text-[10px]">No Images</div>
      )}
      <div className="relative" style={{ height: images.length ? layout.height : 0 }}>
        {shown.map(idx => {
          const img = images[idx];
          return (
            <Tile
              key={`${img.path}-${reloadTimestamp}`}
              img={img}
              idx={idx}
              left={layout.x[idx]}
              top={layout.y[idx]}
              width={layout.colWidth}
              height={layout.h[idx]}
              isCurrent={idx === currentIndex}
              inBatch={!!batchRange && idx >= batchRange[0] && idx <= batchRange[1]}
              isChecked={checked.has(idx)}
              compareLabel={compareLabels.size ? compareLabels.get(normalizePath(img.path)) ?? null : null}
              isPeaking={isPeaking}
              reloadTimestamp={reloadTimestamp}
              onActivate={onActivate}
              onContext={onImageContextMenu}
            />
          );
        })}
      </div>
    </div>
  );
};
