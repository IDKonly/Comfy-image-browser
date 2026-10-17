import { useEffect, useRef, useState } from "react";
import { FolderOpen, Layers, Wand2, Dices, Settings, Database, LayoutGrid, Columns, Square, ChevronDown, Clock, Check, ShieldAlert, Wrench, SplitSquareHorizontal } from "lucide-react";
import { BatchSubMode, ViewMode } from "../../store/useAppStore";
import { useEscapeLayer } from "../ui";

interface AppHeaderProps {
  viewMode: ViewMode;
  setViewMode: (v: ViewMode) => void;
  batchSubMode: BatchSubMode;
  setBatchSubMode: (v: BatchSubMode) => void;
  setShowWildcards: (v: boolean) => void;
  setShowTagClassifier: (v: boolean) => void;
  setShowToolkit: (v: boolean) => void;
  recursive: boolean;
  setRecursive: (v: boolean) => void;
  handleRandom: () => void;
  handleClassifyNsfw: () => void;
  images: any[];
  handleKeep: () => void;
  handleDelete: () => void;
  isTrashFolder: boolean;
  /** How many images Keep/Trash will move: the checked ones, else the batch, else 1. */
  actionCount: number;
  checkedCount: number;
  setShowSettings: (v: boolean) => void;
  handleOpenFolder: () => void;
  shortcuts: any;
  setWorkshopTargetPaths: (paths: string[]) => void;
  recentFolders: string[];
  folderPath: string | null;
  handleOpenRecent: (path: string) => void;
}

const folderName = (p: string) => p.split(/[\\/]/).filter(Boolean).pop() || p;

export const AppHeader = ({
  viewMode,
  setViewMode,
  batchSubMode,
  setBatchSubMode,
  setShowWildcards,
  setShowTagClassifier,
  setShowToolkit,
  recursive,
  setRecursive,
  handleRandom,
  handleClassifyNsfw,
  images,
  handleKeep,
  handleDelete,
  isTrashFolder,
  actionCount,
  checkedCount,
  setShowSettings,
  handleOpenFolder,
  shortcuts,
  setWorkshopTargetPaths,
  recentFolders,
  folderPath,
  handleOpenRecent
}: AppHeaderProps) => {
  const [recentOpen, setRecentOpen] = useState(false);
  const recentRef = useRef<HTMLDivElement>(null);

  // Say what Keep/Trash will touch before it moves: checked images win over the batch.
  const scope = checkedCount > 0
    ? `the ${checkedCount} checked image${checkedCount === 1 ? '' : 's'}`
    : actionCount > 1 ? `this batch of ${actionCount}` : 'this image';
  const countSuffix = actionCount > 1 || checkedCount > 0 ? ` · ${actionCount}` : '';

  useEscapeLayer(() => setRecentOpen(false), recentOpen);

  useEffect(() => {
    if (!recentOpen) return;
    const onClick = (e: MouseEvent) => {
      if (recentRef.current && !recentRef.current.contains(e.target as Node)) {
        setRecentOpen(false);
      }
    };
    document.addEventListener("mousedown", onClick);
    return () => document.removeEventListener("mousedown", onClick);
  }, [recentOpen]);

  return (
    <header className="relative flex flex-col bg-solid-panel border-b border-white/5 shrink-0 z-20 shadow-2xl">
      {/* Top Row: Identity & Global Data */}
      <div className="flex flex-wrap md:flex-nowrap items-center justify-between px-4 min-h-[3.5rem] h-auto py-2 md:py-0 border-b border-black/20 gap-3">
        <div className="flex items-center gap-3">
          <div className="flex items-center gap-2">
            <div className="w-6 h-6 bg-blue-600 rounded flex items-center justify-center text-white text-[10px] font-black italic shadow-[0_0_10px_rgba(37,99,235,0.4)]">CV</div>
            <h1 className="text-xs font-black tracking-widest uppercase italic text-neutral-200">ComfyView</h1>
          </div>
          
          <div className="w-px h-4 bg-white/10 mx-2" />
 
          <div className="flex items-center gap-2">
            <div ref={recentRef} className="relative flex items-center shrink-0">
              <button
                onClick={handleOpenFolder}
                className="flex items-center gap-2 px-4 py-2 min-h-[44px] bg-tint-info hover:bg-tint-info-hover border border-blue-500/20 rounded-l-lg text-[9px] font-black uppercase transition-all text-blue-400"
              >
                <FolderOpen className="w-3 h-3" /> Open Folder
              </button>
              <button
                onClick={() => setRecentOpen(o => !o)}
                disabled={recentFolders.length === 0}
                title="Recent folders"
                className="flex items-center justify-center px-2 min-h-[44px] bg-tint-info hover:bg-tint-info-hover border border-l-0 border-blue-500/20 rounded-r-lg text-blue-400 transition-all disabled:opacity-40 disabled:cursor-not-allowed disabled:hover:bg-tint-info"
              >
                <ChevronDown className={`w-3.5 h-3.5 transition-transform ${recentOpen ? 'rotate-180' : ''}`} />
              </button>

              {recentOpen && recentFolders.length > 0 && (
                <div className="absolute left-0 top-full mt-1.5 w-72 max-w-[80vw] bg-solid-panel border border-white/10 rounded-lg shadow-2xl z-50 overflow-hidden py-1">
                  <div className="flex items-center gap-1.5 px-3 py-1.5 text-[8px] font-black uppercase tracking-widest text-neutral-500">
                    <Clock className="w-2.5 h-2.5" /> Recent Folders
                  </div>
                  {recentFolders.map((path) => {
                    const active = path === folderPath;
                    return (
                      <button
                        key={path}
                        onClick={() => { setRecentOpen(false); if (!active) handleOpenRecent(path); }}
                        title={path}
                        className={`flex items-center gap-2 w-full text-left px-3 py-2 transition-colors ${active ? 'bg-blue-500/10' : 'hover:bg-white/5'}`}
                      >
                        <FolderOpen className={`w-3.5 h-3.5 shrink-0 ${active ? 'text-blue-400' : 'text-neutral-500'}`} />
                        <span className="flex flex-col min-w-0 flex-1">
                          <span className={`text-xs font-semibold truncate ${active ? 'text-blue-400' : 'text-neutral-200'}`}>{folderName(path)}</span>
                          <span className="text-[10px] text-neutral-500 truncate" dir="rtl">{path}</span>
                        </span>
                        {active && <Check className="w-3.5 h-3.5 text-blue-400 shrink-0" />}
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
            <button
              onClick={() => setRecursive(!recursive)}
              title="Recursive Scan"
              className={`flex items-center gap-1.5 px-4 py-2 min-h-[44px] rounded-lg border text-[9px] font-black uppercase transition-all shrink-0 ${recursive ? 'bg-tint-info border-blue-500/50 text-blue-400 shadow-[0_0_10px_rgba(37,99,235,0.1)]' : 'bg-solid-surface-elevated border-white/5 text-neutral-400 hover:text-neutral-200'}`}
            >
              <Layers className="w-3 h-3" /> Recursive
            </button>
          </div>
        </div>
 
        <button onClick={() => setShowSettings(true)} className="w-11 h-11 flex items-center justify-center hover:bg-white/5 rounded-lg transition-colors text-neutral-400 hover:text-white shrink-0" title="Settings">
          <Settings className="w-4 h-4" />
        </button>
      </div>
 
      {/* Bottom Row: how the library is shown | the tools that open over it | what acts on images */}
      <div className="flex flex-col md:flex-row items-center justify-between px-4 min-h-[3.5rem] h-auto py-2 md:py-0 bg-solid-base/30 gap-3 w-full overflow-hidden">
        <div className="flex items-center gap-3 max-w-full overflow-x-auto no-scrollbar shrink-0">
        {/* View switcher: only the ways of looking at the library. The tools used to sit inside
            this same control, so opening the Workshop read like switching to another view. */}
        <div role="group" aria-label="View" className="flex p-1 bg-solid-base border border-white/5 rounded-xl shadow-inner min-h-[54px] items-center shrink-0">
          <button 
            onClick={() => setViewMode('Single')}
            className={`flex items-center gap-1.5 px-4 py-2 min-h-[44px] h-11 rounded-lg text-[9px] font-bold uppercase transition-all shrink-0 ${viewMode === 'Single' ? 'bg-solid-active text-white shadow-sm border border-white/5' : 'text-neutral-400 hover:text-neutral-200 border border-transparent'}`}
          >
            <Square className="w-3.5 h-3.5" /> Single
          </button>
          <button 
            onClick={() => setViewMode('Batch')}
            className={`flex items-center gap-1.5 px-4 py-2 min-h-[44px] h-11 rounded-lg text-[9px] font-bold uppercase transition-all shrink-0 ${viewMode === 'Batch' ? 'bg-blue-600 text-white shadow-lg shadow-blue-600/20 border border-blue-500/30' : 'text-neutral-400 hover:text-neutral-200 border border-transparent'}`}
          >
            <LayoutGrid className="w-3.5 h-3.5" /> Batch
          </button>
          <button 
            onClick={() => setViewMode('Peaking')}
            className={`flex items-center gap-1.5 px-4 py-2 min-h-[44px] h-11 rounded-lg text-[9px] font-bold uppercase transition-all shrink-0 ${viewMode === 'Peaking' ? 'bg-blue-600 text-white shadow-lg shadow-blue-600/20 border border-blue-500/30' : 'text-neutral-400 hover:text-neutral-200 border border-transparent'}`}
          >
            <Columns className="w-3.5 h-3.5" /> Peaking
          </button>

          {/* Batch sub-modes: the classic grid, or the side-by-side compare workbench. */}
          {viewMode === 'Batch' && (
            <div className="flex items-center gap-1 ml-2 pl-2 border-l border-white/10 shrink-0 animate-in fade-in slide-in-from-left-2 duration-200">
              <button
                onClick={() => setBatchSubMode('grid')}
                className={`flex items-center gap-1.5 px-3 py-2 min-h-[44px] h-11 rounded-lg text-[9px] font-bold uppercase transition-all shrink-0 ${batchSubMode === 'grid' ? 'bg-solid-active text-white border border-white/5' : 'text-neutral-400 hover:text-neutral-200 border border-transparent'}`}
              >
                <LayoutGrid className="w-3.5 h-3.5" /> Grid
              </button>
              <button
                onClick={() => setBatchSubMode('compare')}
                title={`Compare images side by side (${shortcuts.compare})`}
                className={`flex items-center gap-1.5 px-3 py-2 min-h-[44px] h-11 rounded-lg text-[9px] font-bold uppercase transition-all shrink-0 ${batchSubMode === 'compare' ? 'bg-blue-600 text-white shadow-lg shadow-blue-600/20 border border-blue-500/30' : 'text-neutral-400 hover:text-neutral-200 border border-transparent'}`}
              >
                <SplitSquareHorizontal className="w-3.5 h-3.5" /> Compare
              </button>
            </div>
          )}

        </div>

        {/* Prompt tools: each opens over the library rather than changing how it is shown. */}
        <div role="group" aria-label="Prompt tools" className="flex items-center gap-1 p-1 rounded-xl border border-dashed border-white/10 min-h-[54px] shrink-0">
          <div className="flex items-center shrink-0">
            <button
              onClick={() => setShowWildcards(true)}
              title="Open the Wildcard Workshop"
              className={`flex items-center gap-1.5 px-4 py-2 min-h-[44px] h-11 ${images.length > 0 ? 'rounded-l-lg' : 'rounded-lg'} border border-transparent text-[9px] font-bold uppercase transition-all shrink-0 text-neutral-400 hover:bg-solid-active hover:border-white/5 hover:text-white`}
            >
              <Wand2 className="w-3.5 h-3.5 text-purple-400" /> Workshop
            </button>
            {images.length > 0 && (
              <button
                onClick={() => {
                  setWorkshopTargetPaths(images.map(i => i.path));
                  setShowWildcards(true);
                }}
                title={`Open the Workshop with all ${images.length} images shown here as its input (replaces its image list)`}
                className="flex items-center px-2.5 py-2 min-h-[44px] h-11 rounded-r-lg border-l border-white/10 text-[9px] font-bold uppercase transition-all shrink-0 text-purple-400 hover:bg-tint-violet hover:text-purple-300"
              >
                + All
              </button>
            )}
          </div>
          <button
            onClick={() => setShowTagClassifier(true)}
            title="Sort prompt tags into categories (edits text — no files are moved)"
            className="flex items-center gap-1.5 px-4 py-2 min-h-[44px] h-11 rounded-lg border border-transparent text-[9px] font-bold uppercase transition-all shrink-0 text-neutral-400 hover:bg-solid-active hover:border-white/5 hover:text-white"
          >
            <Database className="w-3.5 h-3.5 text-indigo-400" /> Classifier
          </button>
          <button
            onClick={() => setShowToolkit(true)}
            title="Pipeline · Generator · Recombiner · v3 · Converter · Shrink"
            className="flex items-center gap-1.5 px-4 py-2 min-h-[44px] h-11 rounded-lg border border-transparent text-[9px] font-bold uppercase transition-all shrink-0 text-neutral-400 hover:bg-solid-active hover:border-white/5 hover:text-white"
          >
            <Wrench className="w-3.5 h-3.5 text-emerald-400" /> Toolkit
          </button>
        </div>
        </div>

        {/* Contextual Actions */}
        <div className="flex items-center gap-3 shrink-0 flex-wrap justify-center">
          <button 
            onClick={handleRandom}
            title={`Random Image (${shortcuts.random})`}
            className="flex items-center gap-1.5 px-4 py-2 min-h-[44px] bg-solid-card border border-white/5 hover:bg-solid-active rounded-lg text-[9px] font-bold uppercase transition-all text-neutral-300 hover:text-white shadow-sm shrink-0"
          >
            <Dices className="w-3 h-3" /> Random
          </button>

          {folderPath && (
            <button
              onClick={handleClassifyNsfw}
              title="Move all NSFW-tagged images in this folder into an 'nsfw' subfolder"
              className="flex items-center gap-1.5 px-4 py-2 min-h-[44px] bg-tint-danger border border-white/5 hover:bg-tint-danger-hover hover:border-red-500/30 rounded-lg text-[9px] font-bold uppercase transition-all text-red-400 hover:text-red-300 shadow-sm shrink-0"
            >
              <ShieldAlert className="w-3 h-3" /> Move NSFW
            </button>
          )}

          {images.length > 0 && (
            <div className="flex items-center gap-1 bg-solid-base p-1.5 rounded-xl border border-white/5 shadow-inner min-h-[48px] shrink-0">
              <button
                onClick={handleKeep}
                title={`Move ${scope} to _Keep (${shortcuts.keep})`}
                className="flex items-center gap-1.5 px-4 py-2 min-h-[38px] bg-tint-success border border-transparent hover:border-green-500/30 hover:bg-tint-success-hover rounded-lg text-[9px] font-bold uppercase text-green-400 transition-all shadow-sm shrink-0"
              >
                Keep{countSuffix}
              </button>
              <button
                onClick={handleDelete}
                title={isTrashFolder
                  ? `Permanently delete ${scope} — this is the _Trash folder (${shortcuts.delete})`
                  : `Move ${scope} to _Trash (${shortcuts.delete})`}
                className={`flex items-center gap-1.5 px-4 py-2 min-h-[38px] rounded-lg text-[9px] border border-transparent font-bold uppercase transition-all shadow-sm shrink-0 ${isTrashFolder ? 'bg-red-900/40 text-red-400 border-red-500/30' : 'bg-tint-danger text-red-400 hover:bg-tint-danger-hover hover:border-red-500/30'}`}
              >
                {/* Inside _Trash the same button deletes for good; it should not read as a move. */}
                {isTrashFolder ? 'Delete' : 'Trash'}{countSuffix}
              </button>
            </div>
          )}
        </div>
      </div>
    </header>
  );
};
