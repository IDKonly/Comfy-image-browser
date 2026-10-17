import { useState, useRef, useEffect, useMemo, memo } from "react";
import { ZoomIn, ZoomOut, Maximize, Scan, Scissors } from "lucide-react";
import { assetSrc } from "../api";
import { Thumbnail, scheduleThumbnailGeneration, acquireThumbnail, notifyMainImageChange, PREVIEW_THUMB_SIZE } from "./Thumbnail";

interface ZoomPanViewerProps {
  images: any[];
  currentIndex: number;
  reloadTimestamp: number;
  batchMode?: boolean;
  batchRange?: [number, number] | null;
  batchMap?: Record<number, [number, number]>;
  className?: string;
  onBatchCrop?: () => void;
  setCurrentIndex?: (index: number) => void;
  onImageContextMenu?: (e: React.MouseEvent, path: string) => void;
}

/**
 * Instant-paint base layer for the main viewer. Shows the (cheap, cached) 1024px
 * thumbnail immediately so navigation never flashes a blank frame while the heavy
 * full-resolution original decodes behind it. Fades out once the original is ready.
 */
const PreviewThumb = ({ path, reloadTimestamp, hidden, style }: {
  path: string; reloadTimestamp: number; hidden: boolean; style?: React.CSSProperties;
}) => {
  const [src, setSrc] = useState<string | null>(null);
  useEffect(() => {
    let active = true;
    setSrc(null);
    // First in line: this is the image on screen. Let go once the viewer moves on, so stepping
    // quickly through a folder doesn't leave a preview queued for every image skipped.
    const request = acquireThumbnail(path, PREVIEW_THUMB_SIZE, 'main');
    request.promise
      .then(res => {
        if (!active) return;
        setSrc(assetSrc(res, reloadTimestamp));
      })
      .catch(() => {});
    return () => {
      active = false;
      request.release();
    };
  }, [path, reloadTimestamp]);

  if (!src) return null;
  return (
    <img
      src={src}
      alt=""
      draggable={false}
      decoding="async"
      className={`absolute max-w-full max-h-full object-contain z-10 pointer-events-none select-none transition-opacity duration-200 ${hidden ? 'opacity-0' : 'opacity-100'}`}
      style={style}
    />
  );
};

export const ZoomPanViewer = memo(({
  images, currentIndex, reloadTimestamp, batchMode, batchRange, batchMap, className, onBatchCrop, setCurrentIndex, onImageContextMenu
}: ZoomPanViewerProps) => {
  const containerRef = useRef<HTMLDivElement>(null);
  const lastChangeTime = useRef(Date.now());
  const lastIndex = useRef(currentIndex);
  const prefetchTimers = useRef<number[]>([]);
  const lastPath = useRef<string | undefined>(undefined);
  const shownPath = images[currentIndex]?.path as string | undefined;

  // --- [LCP 개선 핵심] 지능형 순차 프리페치 시스템 ---
  useEffect(() => {
    const now = Date.now();
    const diff = now - lastChangeTime.current;
    const direction = currentIndex >= lastIndex.current ? 1 : -1;

    // 1. A new image on screen: speculative loads wait, so its own preview goes first. Batch mode
    //    has no full-size image to wait for, so the hold is short there. A listing change that
    //    leaves the same image on screen (a new file arriving) is not a change of image.
    if (shownPath !== lastPath.current) {
      notifyMainImageChange(batchMode ? 50 : 400);
      lastPath.current = shownPath;
    }

    // 2. 예약된 모든 프리페치 타이머 취소
    prefetchTimers.current.forEach(t => clearTimeout(t));
    prefetchTimers.current = [];

    // 3. Previews for the images the user is likely to step to next — the faster they move, the
    //    further ahead — nearest first in the direction they are going, plus a couple behind. Batch
    //    mode shows grid-sized tiles, which the library's own pre-cache already warms.
    if (!batchMode) {
      let ahead = 1;
      if (diff < 100) ahead = 15;
      else if (diff < 250) ahead = 8;
      else if (diff < 500) ahead = 3;

      const mainTimer = window.setTimeout(() => {
        const order: number[] = [];
        for (let k = 1; k <= ahead; k++) order.push(currentIndex + direction * k);
        for (let k = 1; k <= 2; k++) order.push(currentIndex - direction * k);
        // Spread out, so a burst of guesses never crowds the queue at once.
        let delayOffset = 0;
        for (const i of order) {
          if (i < 0 || i >= images.length) continue;
          const path = images[i].path;
          const timer = window.setTimeout(() => {
            scheduleThumbnailGeneration(path, 'prefetch', PREVIEW_THUMB_SIZE).catch(() => {});
          }, delayOffset);
          prefetchTimers.current.push(timer);
          delayOffset += 100;
        }
      }, 500);
      prefetchTimers.current.push(mainTimer);
    }

    lastChangeTime.current = now;
    lastIndex.current = currentIndex;

    return () => {
        prefetchTimers.current.forEach(t => clearTimeout(t));
    };
  }, [currentIndex, shownPath, batchMode, images, reloadTimestamp]);

  // DOM 스테이지 제한 (총 5장)
  const stageImages = useMemo(() => {
    if (batchMode || !images || images.length === 0) return [];
    const range = [];
    const start = Math.max(0, currentIndex - 2);
    const end = Math.min(images.length - 1, currentIndex + 2);

    for (let i = start; i <= end; i++) {
        const img = images[i];
        if (!img) continue;
        range.push({
            idx: i,
            path: img.path,
            src: assetSrc(img.path, reloadTimestamp)
        });
    }
    return range;
  }, [currentIndex, images, reloadTimestamp, batchMode]);

  const [scale, setScale] = useState(1);
  const [position, setPosition] = useState({ x: 0, y: 0 });
  const [isDragging, setIsDragging] = useState(false);
  const [dragStart, setDragStart] = useState({ x: 0, y: 0 });

  // Progressive loading: track whether the current full-res original has decoded so we
  // can keep the thumbnail base layer visible until then (no blank flash / late pop-in).
  const currentPath = images[currentIndex]?.path as string | undefined;
  const [currentLoaded, setCurrentLoaded] = useState(false);
  const currentImgRef = useRef<HTMLImageElement>(null);

  useEffect(() => { setScale(1); setPosition({ x: 0, y: 0 }); }, [currentIndex, batchMode, images[currentIndex]?.path]);

  useEffect(() => {
    setCurrentLoaded(false);
    // If the <img> element was reused and is already decoded (e.g. it was a preloaded
    // neighbor), onLoad won't fire again — reveal it immediately.
    if (currentImgRef.current?.complete && currentImgRef.current.naturalWidth > 0) {
      setCurrentLoaded(true);
    }
  }, [currentPath, reloadTimestamp]);

  // Wheel zoom keeps the point under the cursor where it is, so zooming in on a face lands on
  // the face instead of the image centre. Bound natively: React registers wheel listeners as
  // passive, where preventDefault() is ignored.
  const view = useRef({ scale, position });
  view.current = { scale, position };
  useEffect(() => {
    const el = containerRef.current;
    if (!el || batchMode) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const { scale: s, position: p } = view.current;
      const next = Math.min(Math.max(0.1, s - Math.sign(e.deltaY) * 0.15), 10);
      if (next === s) return;
      // Cursor relative to the stage centre, which is where the untransformed image is centred.
      const r = el.getBoundingClientRect();
      const mx = e.clientX - (r.left + r.width / 2);
      const my = e.clientY - (r.top + r.height / 2);
      const k = next / s;
      setScale(next);
      setPosition({ x: mx - (mx - p.x) * k, y: my - (my - p.y) * k });
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, [batchMode]);

  const handleMouseDown = (e: React.MouseEvent) => {
    if (batchMode) return;
    e.preventDefault();
    setIsDragging(true);
    setDragStart({ x: e.clientX - position.x, y: e.clientY - position.y });
  };

  const handleMouseMove = (e: React.MouseEvent) => {
    if (!isDragging || batchMode) return;
    setPosition({ x: e.clientX - dragStart.x, y: e.clientY - dragStart.y });
  };

  const [displayBatch, setDisplayBatch] = useState<{current: any[], range: [number, number] | null}>({current: [], range: null});
  const [isTransitioning, setIsTransitioning] = useState(false);

  useEffect(() => {
    if (!batchMode) {
        if (displayBatch.current.length > 0 || displayBatch.range !== null) {
            setDisplayBatch({current: [], range: null});
        }
        return;
    }
    
    if (batchRange) {
        // 이미 표시 중인 범위와 이미지가 모두 같다면 업데이트 스킵
        const currentBatchPaths = displayBatch.current.map(img => img.path).join('|');
        const newBatchIdxs = [];
        for (let i = batchRange[0]; i <= batchRange[1]; i++) newBatchIdxs.push(i);
        const newBatchPaths = newBatchIdxs.map(idx => images[idx]?.path).filter(Boolean).join('|');

        if (displayBatch.range && 
            displayBatch.range[0] === batchRange[0] && 
            displayBatch.range[1] === batchRange[1] &&
            currentBatchPaths === newBatchPaths
        ) {
            return;
        }

        setIsTransitioning(true);
        // 짧은 지연 후 새로운 배치로 교체 (이미지 로딩 시간을 벌어줌)
        const timer = setTimeout(() => {
            const currentIdxs = [];
            for (let i = batchRange[0]; i <= batchRange[1]; i++) currentIdxs.push(i);
            setDisplayBatch({
                current: currentIdxs.map(idx => images[idx]).filter(Boolean),
                range: batchRange
            });
            setIsTransitioning(false);
        }, 50); 
        return () => clearTimeout(timer);
    }
  }, [batchMode, batchRange, images, displayBatch.range, displayBatch.current]);

  const batchSets = useMemo(() => {
    if (!batchMode || !batchRange || !batchMap) return { current: [], next: [] };
    
    let nextIdx = batchRange[1] + 1;
    const nextRange = nextIdx < images.length ? batchMap[nextIdx] : null;
    const nextIdxs = [];
    if (nextRange) for (let i = nextRange[0]; i <= nextRange[1]; i++) nextIdxs.push(i);
    
    return { 
        current: displayBatch.current, 
        next: nextIdxs.map(idx => images[idx]).filter(Boolean) 
    };
  }, [batchMode, batchRange, batchMap, images, displayBatch.current]);

  return (
    <div 
      ref={containerRef}
      className={`relative w-full h-full overflow-hidden flex items-center justify-center bg-transparent group ${className}`}
    >
      {!batchMode && (
        <div className="absolute top-6 left-1/2 -translate-x-1/2 flex items-center gap-1 p-1.5 bg-neutral-900/80 backdrop-blur-md rounded-full border border-white/10 opacity-0 group-hover:opacity-100 transition-all duration-300 z-50 shadow-2xl translate-y-2 group-hover:translate-y-0">
            {/* Equal steps both ways: −0.5 / +0.2 meant zooming out and back in never returned to 100%. */}
            <button onClick={() => setScale(s => Math.max(0.1, s - 0.25))} title="Zoom out" aria-label="Zoom out" className="p-2 hover:bg-white/10 rounded-full transition-colors"><ZoomOut className="w-4 h-4 text-white" /></button>
            <span className="text-[10px] font-mono text-neutral-400 w-10 text-center select-none">{Math.round(scale * 100)}%</span>
            <button onClick={() => setScale(s => Math.min(10, s + 0.25))} title="Zoom in" aria-label="Zoom in" className="p-2 hover:bg-white/10 rounded-full transition-colors"><ZoomIn className="w-4 h-4 text-white" /></button>
            <div className="w-px h-4 bg-white/10 mx-1" />
            <button onClick={() => { setScale(1); setPosition({x:0,y:0}); }} title="Fit to view (reset zoom and position)" aria-label="Fit to view" className="p-2 hover:bg-white/10 rounded-full transition-colors"><Maximize className="w-4 h-4 text-white" /></button>
            {/* A separate "reset" button used to sit here doing exactly what Fit does. */}
            <button onClick={() => { if (scale === 1) setScale(2); else { setScale(1); setPosition({x:0,y:0}); } }} title="Toggle 200% / fit" aria-label="Toggle 200% zoom" className="p-2 hover:bg-white/10 rounded-full transition-colors"><Scan className="w-4 h-4 text-white" /></button>
            <div className="w-px h-4 bg-white/10 mx-1" />
            <button onClick={onBatchCrop} title="Batch crop this image" aria-label="Batch crop" className="p-2 hover:bg-blue-600/50 hover:text-white rounded-full transition-all text-blue-400"><Scissors className="w-4 h-4" /></button>
        </div>
      )}

      {batchMode ? (
        <div className="w-full h-full relative">
            <div 
                key={`batch-${displayBatch.range?.[0]}`}
                className={`absolute inset-0 p-8 grid gap-4 content-center justify-items-center transition-all duration-300 ${isTransitioning ? 'opacity-50 scale-98 blur-[2px]' : 'opacity-100 scale-100 blur-0'} animate-in fade-in`}
                style={{ gridTemplateColumns: `repeat(${Math.ceil(Math.sqrt(Math.max(1, batchSets.current.length)))}, minmax(0, 1fr))` }}
            >
                {batchSets.current.map((img) => (
                    <Thumbnail
                        key={img.path}
                        path={img.path} mtime={img.mtime} reloadTimestamp={reloadTimestamp} fit="contain" delay={0}
                        priority="main"
                        onClick={() => setCurrentIndex?.(images.indexOf(img))}
                        onContextMenu={(e) => onImageContextMenu?.(e, img.path)}
                        className={`w-full h-full min-h-0 cursor-pointer rounded-2xl border-4 transition-all duration-200 hover:scale-[1.02] shadow-2xl ${images.indexOf(img) === currentIndex ? 'border-blue-500 ring-[4px] ring-blue-500/30' : 'border-white/5 hover:border-white/10'}`}
                    />
                ))}
            </div>
            <div className="hidden" aria-hidden="true">
                {/* 배치 모드 프리페치 지연 (400ms) */}
                {batchSets.next.map(img => (
                    <Thumbnail key={`next-${img.path}`} path={img.path} mtime={img.mtime} reloadTimestamp={reloadTimestamp} delay={400} priority="prefetch" />
                ))}
            </div>
        </div>
      ) : (
        <div
          className="relative w-full h-full flex items-center justify-center cursor-grab active:cursor-grabbing"
          onMouseDown={handleMouseDown} onMouseMove={handleMouseMove}
          onMouseUp={() => setIsDragging(false)} onMouseLeave={() => setIsDragging(false)}
          onContextMenu={(e) => currentPath && onImageContextMenu?.(e, currentPath)}
        >
          {currentPath && (
            <PreviewThumb
              path={currentPath}
              reloadTimestamp={reloadTimestamp}
              hidden={currentLoaded}
              style={{ transform: `translate(${position.x}px, ${position.y}px) scale(${scale})` }}
            />
          )}
          {stageImages.map((img) => {
            const isCurrent = img.idx === currentIndex;
            return (
              <img
                key={img.path}
                ref={isCurrent ? currentImgRef : undefined}
                src={img.src}
                alt=""
                draggable={false}
                // @ts-ignore
                fetchpriority={isCurrent ? "high" : "low"}
                onLoad={isCurrent ? () => setCurrentLoaded(true) : undefined}
                className={`absolute max-w-full max-h-full object-contain transition-all duration-150 will-change-transform shadow-[0_0_50px_rgba(0,0,0,0.5)] select-none
                  ${isCurrent ? `${currentLoaded ? 'opacity-100' : 'opacity-0'} z-20 scale-100` : 'opacity-0 z-0 scale-95 pointer-events-none'}
                `}
                style={isCurrent ? { transform: `translate(${position.x}px, ${position.y}px) scale(${scale})` } : undefined}
              />
            );
          })}
        </div>
      )}
    </div>
  );
});
