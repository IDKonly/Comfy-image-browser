import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { FolderOpen, Copy, Image as ImageIcon, SplitSquareHorizontal, HardDrive } from "lucide-react";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { api } from "../api";
import { useAppStore } from "../store/useAppStore";
import { COMPARE_SLOT_LABELS } from "../store/types";
import { useEscapeLayer } from "./ui";
import { openNasMove } from "./NasMoveDialog";

export interface ImageMenuState {
  x: number;
  y: number;
  path: string;
}

interface ImageContextMenuProps {
  menu: ImageMenuState | null;
  onClose: () => void;
  showToast: (msg: string, type: "success" | "error" | "info") => void;
}

/**
 * Right-click context menu for images (main viewer + grid thumbnails). Rendered once at the
 * app root; App holds the open state and the target path. Closes on outside-click, Escape,
 * scroll, or after an action runs.
 */
export const ImageContextMenu = ({ menu, onClose, showToast }: ImageContextMenuProps) => {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState({ x: 0, y: 0 });

  // Clamp the menu inside the viewport once its size is known.
  useLayoutEffect(() => {
    if (!menu) return;
    const el = ref.current;
    const w = el?.offsetWidth ?? 200;
    const h = el?.offsetHeight ?? 100;
    const margin = 8;
    const x = Math.min(menu.x, window.innerWidth - w - margin);
    const y = Math.min(menu.y, window.innerHeight - h - margin);
    setPos({ x: Math.max(margin, x), y: Math.max(margin, y) });
  }, [menu]);

  useEscapeLayer(() => onClose(), !!menu);

  useEffect(() => {
    if (!menu) return;
    window.addEventListener("scroll", onClose, true);
    return () => window.removeEventListener("scroll", onClose, true);
  }, [menu, onClose]);

  if (!menu) return null;

  const handleReveal = async () => {
    onClose();
    try {
      await revealItemInDir(menu.path);
    } catch (e: any) {
      showToast(`Failed to open location: ${e}`, "error");
    }
  };

  const handleCopyImage = async () => {
    onClose();
    try {
      await api.copyImageToClipboard(menu.path);
      showToast("Image copied to clipboard", "success");
    } catch (e: any) {
      showToast(`Failed to copy image: ${e}`, "error");
    }
  };

  /** Pin into Compare from anywhere, switching the viewer over so the result is visible. */
  const handleAddToCompare = () => {
    const path = menu.path;
    onClose();
    const state = useAppStore.getState();
    if (state.compareFollow) state.setCompareFollow(false);
    const norm = (p: string) => p.replace(/\\/g, "/").toLowerCase();
    const slot = state.compareSlots.findIndex(p => p && norm(p) === norm(path));
    if (slot >= 0) {
      showToast(`Already pinned as ${COMPARE_SLOT_LABELS[slot]}`, "info");
    } else {
      const target = state.compareActiveSlot;
      state.toggleCompareTarget(path);
      const landed = useAppStore.getState().compareSlots.findIndex(p => p && norm(p) === norm(path));
      showToast(`Pinned as ${COMPARE_SLOT_LABELS[landed >= 0 ? landed : target]}`, "success");
    }
    state.setViewMode("Batch");
    state.setBatchSubMode("compare");
  };

  /** The checked images when this one is among them, else just this one. */
  const handleMoveToNas = () => {
    const path = menu.path;
    onClose();
    const { images, checkedIndices } = useAppStore.getState();
    const norm = (p: string) => p.replace(/\\/g, "/").toLowerCase();
    const checked = checkedIndices.map(i => images[i]?.path).filter((p): p is string => !!p);
    openNasMove(checked.some(p => norm(p) === norm(path)) ? checked : [path]);
  };

  const handleCopyPath = async () => {
    onClose();
    try {
      await navigator.clipboard.writeText(menu.path);
      showToast("Path copied", "success");
    } catch {
      showToast("Failed to copy path", "error");
    }
  };

  return (
    // Full-screen backdrop captures the outside click that dismisses the menu.
    <div className="fixed inset-0 z-[100]" onClick={onClose} onContextMenu={(e) => { e.preventDefault(); onClose(); }}>
      <div
        ref={ref}
        className="absolute min-w-[200px] bg-solid-panel border border-white/10 rounded-xl shadow-2xl py-1.5 animate-in fade-in zoom-in-95 duration-100"
        style={{ left: pos.x, top: pos.y }}
        onClick={(e) => e.stopPropagation()}
      >
        <button
          onClick={handleReveal}
          className="flex items-center gap-2.5 w-full text-left px-4 py-2 text-[11px] font-bold text-neutral-200 hover:bg-blue-600/20 hover:text-blue-300 transition-colors"
        >
          <FolderOpen className="w-3.5 h-3.5 shrink-0" /> Open file location
        </button>
        <button
          onClick={handleAddToCompare}
          className="flex items-center gap-2.5 w-full text-left px-4 py-2 text-[11px] font-bold text-neutral-200 hover:bg-blue-600/20 hover:text-blue-300 transition-colors"
        >
          <SplitSquareHorizontal className="w-3.5 h-3.5 shrink-0" /> Add to Compare
        </button>
        <button
          onClick={handleCopyImage}
          className="flex items-center gap-2.5 w-full text-left px-4 py-2 text-[11px] font-bold text-neutral-200 hover:bg-blue-600/20 hover:text-blue-300 transition-colors"
        >
          <ImageIcon className="w-3.5 h-3.5 shrink-0" /> Copy image
        </button>
        <button
          onClick={handleMoveToNas}
          className="flex items-center gap-2.5 w-full text-left px-4 py-2 text-[11px] font-bold text-neutral-200 hover:bg-blue-600/20 hover:text-blue-300 transition-colors"
        >
          <HardDrive className="w-3.5 h-3.5 shrink-0" /> Move to NAS…
        </button>
        <button
          onClick={handleCopyPath}
          className="flex items-center gap-2.5 w-full text-left px-4 py-2 text-[11px] font-bold text-neutral-200 hover:bg-white/5 hover:text-white transition-colors"
        >
          <Copy className="w-3.5 h-3.5 shrink-0" /> Copy file path
        </button>
      </div>
    </div>
  );
};
