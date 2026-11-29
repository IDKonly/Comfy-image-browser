import { useEffect, useRef, useState } from "react";
import { ImagePlus, X } from "lucide-react";
import { assetSrc } from "../../api";
import { cachedThumbUrl, requestThumbUrl, GRID_THUMB_SIZE, PREVIEW_THUMB_SIZE } from "../Thumbnail";

export interface PaneTransform {
  scale: number;
  x: number;
  y: number;
}

export const IDENTITY_TRANSFORM: PaneTransform = { scale: 1, x: 0, y: 0 };

interface ComparePaneProps {
  label: string;
  path: string | null;
  /** The listed image's mtime, when it is in the library — the grid keys its already-resolved
   *  thumbnails by it, and matching that key is what lets a pane paint from them instantly. */
  mtime?: number;
  /** Short caption under the label — model, seed, whatever identifies the run. */
  caption?: string;
  active: boolean;
  transform: PaneTransform;
  reloadTimestamp: number;
  onTransform: (update: (prev: PaneTransform) => PaneTransform) => void;
  onActivate: () => void;
  onClear: () => void;
  onContextMenu?: (e: React.MouseEvent, path: string) => void;
}

const clampScale = (s: number) => Math.min(Math.max(0.1, s), 10);

const fileName = (p: string) => p.split(/[\\/]/).pop() || p;

/** Size the pane renders by default; shared with the single viewer so the cache is too. */
export const PANE_PREVIEW_SIZE = PREVIEW_THUMB_SIZE;

/**
 * The best image a pane can show for `path` right now, upgrading as better ones arrive.
 *
 * Generating a preview costs a decode, a resize and a re-encode per image — around 55ms for a
 * 1MP source — which is why a pane that waits for one feels slow. The grid has almost always
 * produced the 512px version of whatever is on screen already, so that paints first and the
 * larger preview replaces it once ready.
 */
const useProgressiveImage = (
  path: string, mtime: number | undefined, reloadTimestamp: number, wantOriginal: boolean
) => {
  const [src, setSrc] = useState<string | null>(() =>
    cachedThumbUrl(path, PANE_PREVIEW_SIZE, mtime, reloadTimestamp)
    ?? cachedThumbUrl(path, GRID_THUMB_SIZE, mtime, reloadTimestamp)
  );
  // Tracks how good the current source is, so a late-arriving smaller one cannot replace a
  // larger one that already painted.
  const rank = useRef(0);

  useEffect(() => {
    let active = true;
    rank.current = 0;

    const preview = cachedThumbUrl(path, PANE_PREVIEW_SIZE, mtime, reloadTimestamp);
    const grid = cachedThumbUrl(path, GRID_THUMB_SIZE, mtime, reloadTimestamp);
    if (preview) { setSrc(preview); rank.current = 2; }
    else if (grid) { setSrc(grid); rank.current = 1; }
    else setSrc(null);

    const offer = (url: string, level: number) => {
      if (!active || rank.current >= level) return;
      rank.current = level;
      setSrc(url);
    };

    // An empty slot has nothing to fetch.
    if (!path) return () => { active = false; };

    // Both let go when the pane moves on, so stepping through pairs doesn't leave the panes'
    // previews queued for every pair already passed.
    const requests: (() => void)[] = [];
    if (!grid && !preview) {
      const r = requestThumbUrl(path, GRID_THUMB_SIZE, 'main', mtime, reloadTimestamp);
      r.url.then(url => offer(url, 1)).catch(() => {});
      requests.push(r.release);
    }
    if (!preview) {
      const r = requestThumbUrl(path, PANE_PREVIEW_SIZE, 'main', mtime, reloadTimestamp);
      r.url.then(url => offer(url, 2)).catch(() => {});
      requests.push(r.release);
    }
    return () => {
      active = false;
      requests.forEach(release => release());
    };
  }, [path, mtime, reloadTimestamp]);

  // The original is several times the bytes of the preview and no sharper than the pane can
  // show, so it is fetched only while zoomed past 1:1 and released when zooming back out.
  const [original, setOriginal] = useState(false);
  useEffect(() => { setOriginal(false); }, [path, reloadTimestamp]);
  useEffect(() => { setOriginal(wantOriginal); }, [wantOriginal]);

  return { src, showOriginal: original };
};

export const ComparePane = ({
  label, path, mtime, caption, active, transform, reloadTimestamp,
  onTransform, onActivate, onClear, onContextMenu,
}: ComparePaneProps) => {
  const lastPos = useRef<{ x: number; y: number } | null>(null);
  const stageRef = useRef<HTMLDivElement>(null);

  const { src, showOriginal } = useProgressiveImage(path ?? "", mtime, reloadTimestamp, transform.scale > 1);
  const [originalLoaded, setOriginalLoaded] = useState(false);
  const [originalError, setOriginalError] = useState(false);
  useEffect(() => { setOriginalLoaded(false); setOriginalError(false); }, [path, reloadTimestamp]);
  useEffect(() => {
    if (!showOriginal) {
      setOriginalLoaded(false);
      setOriginalError(false);
    }
  }, [showOriginal]);

  // Drag-to-pan is tracked on the window so the gesture survives the cursor leaving the
  // pane — which it constantly does when panning a zoomed-in image inside a narrow column.
  useEffect(() => {
    const onMove = (e: MouseEvent) => {
      if (!lastPos.current) return;
      const dx = e.clientX - lastPos.current.x;
      const dy = e.clientY - lastPos.current.y;
      lastPos.current = { x: e.clientX, y: e.clientY };
      if (dx === 0 && dy === 0) return;
      onTransform(prev => ({ ...prev, x: prev.x + dx, y: prev.y + dy }));
    };
    const onUp = () => { lastPos.current = null; };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
    window.addEventListener("blur", onUp);
    return () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
      window.removeEventListener("blur", onUp);
    };
  }, [onTransform]);

  // React registers its wheel handler passively, so an onWheel prop cannot preventDefault
  // and the gesture would scroll an ancestor as well as zoom. Bind it explicitly instead.
  useEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const rect = stage.getBoundingClientRect();
      const mx = e.clientX - (rect.left + rect.width / 2);
      const my = e.clientY - (rect.top + rect.height / 2);
      const factor = e.deltaY < 0 ? 1.15 : 1 / 1.15;
      onTransform(prev => {
        const nextScale = clampScale(prev.scale * factor);
        if (nextScale === prev.scale) return prev;
        const k = nextScale / prev.scale;
        return {
          scale: nextScale,
          x: mx - (mx - prev.x) * k,
          y: my - (my - prev.y) * k,
        };
      });
    };
    stage.addEventListener("wheel", onWheel, { passive: false });
    return () => stage.removeEventListener("wheel", onWheel);
  }, [onTransform, path]);

  const style = { transform: `translate(${transform.x}px, ${transform.y}px) scale(${transform.scale})` };

  return (
    <div
      onMouseDown={onActivate}
      className={`relative flex flex-col min-w-0 min-h-0 rounded-2xl overflow-hidden border transition-colors ${
        active ? "border-blue-500/60 bg-black/40" : "border-white/5 bg-black/20"
      }`}
    >
      <div className="flex items-center gap-2 px-3 h-9 shrink-0 border-b border-white/5 bg-solid-panel/60">
        <span className={`w-5 h-5 rounded-md flex items-center justify-center text-[10px] font-black shrink-0 ${
          active ? "bg-blue-600 text-white" : "bg-white/10 text-neutral-300"
        }`}>
          {label}
        </span>
        <span className="text-[10px] font-bold text-neutral-200 truncate" title={path || undefined}>
          {path ? fileName(path) : "Empty"}
        </span>
        {caption && <span className="text-[9px] font-mono text-neutral-500 truncate shrink-0 ml-auto">{caption}</span>}
        {path && (
          <button
            onClick={(e) => { e.stopPropagation(); onClear(); }}
            title={`Clear slot ${label}`}
            className={`w-6 h-6 flex items-center justify-center rounded-md text-neutral-500 hover:text-white hover:bg-white/10 transition-colors shrink-0 ${caption ? "" : "ml-auto"}`}
          >
            <X className="w-3.5 h-3.5" />
          </button>
        )}
      </div>

      {path ? (
        <div
          ref={stageRef}
          className="relative flex-1 min-h-0 flex items-center justify-center overflow-hidden cursor-grab active:cursor-grabbing"
          onMouseDown={(e) => {
            const activeEl = document.activeElement as HTMLElement | null;
            if (activeEl && activeEl.tagName === "SELECT") activeEl.blur();
            e.preventDefault();
            lastPos.current = { x: e.clientX, y: e.clientY };
          }}
          onContextMenu={(e) => onContextMenu?.(e, path)}
          onDoubleClick={() => onTransform(() => IDENTITY_TRANSFORM)}
        >
          {src && (
            <img
              src={src}
              alt=""
              draggable={false}
              decoding="async"
              className={`absolute max-w-full max-h-full object-contain select-none transition-opacity duration-150 ${originalLoaded ? "opacity-0" : "opacity-100"}`}
              style={style}
            />
          )}
          {showOriginal && !originalError && (
            <img
              key={`${path}-${reloadTimestamp}`}
              src={assetSrc(path, reloadTimestamp)}
              alt=""
              draggable={false}
              onLoad={() => setOriginalLoaded(true)}
              onError={() => { setOriginalLoaded(false); setOriginalError(true); }}
              className={`absolute max-w-full max-h-full object-contain select-none transition-opacity duration-150 ${originalLoaded ? "opacity-100" : "opacity-0"}`}
              style={style}
            />
          )}
          {!src && (
            <div className="w-5 h-5 border-2 border-white/10 border-t-blue-500 rounded-full animate-spin" />
          )}
        </div>
      ) : (
        <button
          onClick={onActivate}
          className={`flex-1 min-h-0 flex flex-col items-center justify-center gap-2 text-neutral-600 hover:text-neutral-400 transition-colors ${
            active ? "bg-blue-500/5" : ""
          }`}
        >
          <ImagePlus className="w-8 h-8 opacity-40" />
          <span className="text-[10px] font-black uppercase tracking-widest">
            {active ? "Pick from the library" : `Click to target slot ${label}`}
          </span>
        </button>
      )}
    </div>
  );
};
