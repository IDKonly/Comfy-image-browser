import { useCallback, useEffect, useRef, useState } from 'react';
import { useAppStore } from '../store/useAppStore';

// In Single and Batch the sidebar can be dragged wider, but keeps room beside it for the
// Inspector (w-80) and a viewer still worth looking at.
export const SIDEBAR_MIN = 200;
export const VIEWER_RESERVED = 320 + 360;
const clampSidebar = (x: number) =>
  Math.max(SIDEBAR_MIN, Math.min(x, window.innerWidth - VIEWER_RESERVED));

/**
 * Sidebar resizing. Each view keeps its own width. While dragging, the width lives here (one
 * update per frame) and is stored on release, instead of rewriting the saved settings on every
 * mouse move. `dragWidth` is the width mid-drag, null otherwise.
 */
export const useSidebarResize = () => {
  const isResizing = useRef(false);
  const dragX = useRef<number | null>(null);
  const [dragWidth, setDragWidth] = useState<number | null>(null);
  const handleMouseDown = useCallback((e: React.MouseEvent) => {
    if (e.button !== 0) return;
    e.preventDefault();
    isResizing.current = true;
    dragX.current = null;
    document.body.style.cursor = 'col-resize';
  }, []);

  useEffect(() => {
    const widthAt = (x: number) => useAppStore.getState().viewMode === 'Peaking'
      ? Math.max(100, Math.min(x, Math.max(100, window.innerWidth * 0.8)))
      : clampSidebar(x);
    let frame = 0;
    const handleMouseMove = (e: MouseEvent) => {
      if (!isResizing.current) return;
      dragX.current = e.clientX;
      if (frame) return;
      frame = requestAnimationFrame(() => {
        frame = 0;
        if (dragX.current != null) setDragWidth(widthAt(dragX.current));
      });
    };
    const handleMouseUp = () => {
      if (!isResizing.current) return;
      isResizing.current = false;
      document.body.style.cursor = 'default';
      if (frame) { cancelAnimationFrame(frame); frame = 0; }
      setDragWidth(null);
      // A click, or the first half of a double-click, moved nothing.
      if (dragX.current == null) return;
      const width = widthAt(dragX.current);
      const s = useAppStore.getState();
      if (s.viewMode === 'Single') s.setSingleSidebarWidth(width);
      else if (s.viewMode === 'Batch') s.setBatchSidebarWidth(width);
      else s.setSidebarWidth(width);
    };
    window.addEventListener('mousemove', handleMouseMove);
    window.addEventListener('mouseup', handleMouseUp);
    window.addEventListener('blur', handleMouseUp);
    return () => {
      if (frame) cancelAnimationFrame(frame);
      window.removeEventListener('mousemove', handleMouseMove);
      window.removeEventListener('mouseup', handleMouseUp);
      window.removeEventListener('blur', handleMouseUp);
    };
  }, []);

  return { dragWidth, handleMouseDown };
};
