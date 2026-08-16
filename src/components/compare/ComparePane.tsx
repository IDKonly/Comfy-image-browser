import { useEffect, useRef, useState } from "react";
import { ImagePlus, X } from "lucide-react";
import { assetSrc } from "../../api";
import { scheduleThumbnailGeneration } from "../Thumbnail";

export interface PaneTransform {
  scale: number;
  x: number;
  y: number;
}

export const IDENTITY_TRANSFORM: PaneTransform = { scale: 1, x: 0, y: 0 };

interface ComparePaneProps {
  label: string;
  path: string | null;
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

/**
 * Resolved 1024px previews, kept across pane re-mounts so stepping back to a pair already
 * seen paints from memory instead of re-queuing behind whatever else is loading.
 */
const previewCache = new Map<string, string>();
const PREVIEW_CACHE_MAX = 200;

/**
 * Thumbnail base layer, so a pane paints immediately when a slot is filled instead of
 * holding an empty frame while the full-resolution original decodes.
 */
const BaseThumb = ({ path, reloadTimestamp, hidden, style }: {
  path: string; reloadTimestamp: number; hidden: boolean; style: React.CSSProperties;
}) => {
  const cacheKey = `${path}|${reloadTimestamp}`;
  const [src, setSrc] = useState<string | null>(() => previewCache.get(cacheKey) ?? null);

  useEffect(() => {
    const hit = previewCache.get(cacheKey);
    if (hit) { setSrc(hit); return; }

    let active = true;
    setSrc(null);
    scheduleThumbnailGeneration(path, true, 1024)
      .then(res => {
        const url = assetSrc(res, reloadTimestamp);
        if (previewCache.size >= PREVIEW_CACHE_MAX) {
          previewCache.delete(previewCache.keys().next().value as string);
        }
        previewCache.set(cacheKey, url);
        if (active) setSrc(url);
      })
      .catch(() => {});
    return () => { active = false; };
  }, [cacheKey, path, reloadTimestamp]);

  if (!src) return null;
  return (
    <img
      src={src}
      alt=""
      draggable={false}
      decoding="async"
      className={`absolute max-w-full max-h-full object-contain pointer-events-none select-none transition-opacity duration-200 ${hidden ? "opacity-0" : "opacity-100"}`}
      style={style}
    />
  );
};

export const ComparePane = ({
  label, path, caption, active, transform, reloadTimestamp,
  onTransform, onActivate, onClear, onContextMenu,
}: ComparePaneProps) => {
  const [loaded, setLoaded] = useState(false);
  const dragStart = useRef<{ x: number; y: number } | null>(null);
  const imgRef = useRef<HTMLImageElement>(null);
  const stageRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    setLoaded(false);
    // The element may be reused for a path that is already decoded, in which case onLoad
    // never fires again — reveal it right away.
    if (imgRef.current?.complete && imgRef.current.naturalWidth > 0) setLoaded(true);
  }, [path, reloadTimestamp]);

  // Drag-to-pan is tracked on the window so the gesture survives the cursor leaving the
  // pane — which it constantly does when panning a zoomed-in image inside a narrow column.
  useEffect(() => {
    const onMove = (e: MouseEvent) => {
      if (!dragStart.current) return;
      const start = dragStart.current;
      onTransform(prev => ({ ...prev, x: e.clientX - start.x, y: e.clientY - start.y }));
    };
    const onUp = () => { dragStart.current = null; };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
    return () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };
  }, [onTransform]);

  // React registers its wheel handler passively, so an onWheel prop cannot preventDefault
  // and the gesture would scroll an ancestor as well as zoom. Bind it explicitly instead.
  useEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const delta = -Math.sign(e.deltaY) * 0.15;
      onTransform(prev => ({ ...prev, scale: clampScale(prev.scale + delta) }));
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
      <div className="flex items-center gap-2 px-3 h-9 shrink-0 border-b border-white/5 bg-neutral-900/60">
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
            e.preventDefault();
            dragStart.current = { x: e.clientX - transform.x, y: e.clientY - transform.y };
          }}
          onContextMenu={(e) => onContextMenu?.(e, path)}
          onDoubleClick={() => onTransform(() => IDENTITY_TRANSFORM)}
        >
          <BaseThumb path={path} reloadTimestamp={reloadTimestamp} hidden={loaded} style={style} />
          <img
            ref={imgRef}
            key={`${path}-${reloadTimestamp}`}
            src={assetSrc(path, reloadTimestamp)}
            alt=""
            draggable={false}
            onLoad={() => setLoaded(true)}
            className={`absolute max-w-full max-h-full object-contain select-none transition-opacity duration-150 ${loaded ? "opacity-100" : "opacity-0"}`}
            style={style}
          />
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
