import { useState, useEffect } from "react";
import { useShallow } from "zustand/react/shallow";
import { api } from "../../api";
import { Search, Zap, Filter, FolderPlus, X, Minus, Plus } from "lucide-react";
import { ImageInfo, SortMethod, useAppStore } from "../../store/useAppStore";
import { ImageGrid } from "../ImageGrid";
import { FilterPanel } from "../FilterPanel";

const SORT_LABELS: Record<SortMethod, string> = {
  Newest: 'Newest first',
  Oldest: 'Oldest first',
  NameAsc: 'Name A→Z',
  NameDesc: 'Name Z→A',
};

const MAX_COLUMNS = 12;

export const sanitizeSearchFolderName = (raw: string): string => {
  const cleaned = raw
    .replace(/[<>:"/\\|?*\x00-\x1f]/g, "")
    .replace(/[\s_]+/g, "_")
    .replace(/^[.\s_]+|[.\s_]+$/g, "")
    .toLowerCase();
  if (!cleaned || cleaned === "." || cleaned === "..") return "filtered_results";
  return cleaned;
};

/** − n + for how many columns the library grid shows (each view keeps its own). */
const ColumnStepper = ({ value, onChange }: { value: number; onChange: (columns: number) => void }) => (
  <div role="group" aria-label="Columns" className="flex items-center gap-1 bg-white/5 rounded px-1.5 py-1 shrink-0">
    <button
      onClick={() => onChange(Math.max(1, value - 1))}
      disabled={value <= 1}
      className="w-5 h-5 flex items-center justify-center text-neutral-400 hover:text-white transition-colors disabled:opacity-30 disabled:hover:text-neutral-400"
      title="Fewer columns"
    >
      <Minus className="w-3 h-3" />
    </button>
    <span className="text-[9px] font-black text-neutral-300 w-4 text-center" title={`${value} column${value === 1 ? '' : 's'}`}>{value}</span>
    <button
      onClick={() => onChange(Math.min(MAX_COLUMNS, value + 1))}
      disabled={value >= MAX_COLUMNS}
      className="w-5 h-5 flex items-center justify-center text-neutral-400 hover:text-white transition-colors disabled:opacity-30 disabled:hover:text-neutral-400"
      title="More columns"
    >
      <Plus className="w-3 h-3" />
    </button>
  </div>
);

interface SidebarProps {
  searchQuery: string;
  executedSearchQuery?: string;
  setSearchQuery: (v: string) => void;
  handleSearch: (overrideFilters?: { model: string, sampler: string }, overrideSort?: any) => Promise<void>;
  /** Empty the search box and show the folder again. */
  onClearSearch: () => void;
  handleAutoClassify: () => void;
  showFilters: boolean;
  setShowFilters: (v: boolean) => void;
  folderPath: string | null;
  isSearching: boolean;
  moveSearchResults: () => void;
  images: ImageInfo[];
  currentIndex: number;
  batchRange: [number, number] | null;
  setCurrentIndex: (i: number) => void;
  reloadTimestamp: number;
  activeFilters: { model: string, sampler: string };
  handleFilterChange: (f: any) => void;
  onImageContextMenu?: (e: React.MouseEvent, path: string) => void;
  className?: string;
  style?: React.CSSProperties;
}

export const Sidebar = ({
  searchQuery,
  executedSearchQuery,
  setSearchQuery,
  handleSearch,
  onClearSearch,
  handleAutoClassify,
  showFilters,
  setShowFilters,
  folderPath,
  isSearching,
  moveSearchResults,
  images,
  currentIndex,
  batchRange,
  setCurrentIndex,
  reloadTimestamp,
  activeFilters,
  handleFilterChange,
  onImageContextMenu,
  className,
  style
}: SidebarProps) => {
  // Only these fields: the whole store re-rendered the sidebar (and its search box) on every
  // change anywhere, indexing progress included.
  const {
    sortMethod, setSortMethod, recursive, checkedIndices, clearChecks, setCheckedIndices, viewMode,
    searchAuthFolders, setSearchAuthFolders, similaritySearchActive, setSimilaritySearchActive,
    peakingColumns, setPeakingColumns, singleColumns, setSingleColumns, batchColumns, setBatchColumns,
  } = useAppStore(useShallow(s => ({
    sortMethod: s.sortMethod, setSortMethod: s.setSortMethod, recursive: s.recursive,
    checkedIndices: s.checkedIndices, clearChecks: s.clearChecks, setCheckedIndices: s.setCheckedIndices,
    viewMode: s.viewMode, searchAuthFolders: s.searchAuthFolders, setSearchAuthFolders: s.setSearchAuthFolders,
    similaritySearchActive: s.similaritySearchActive, setSimilaritySearchActive: s.setSimilaritySearchActive,
    peakingColumns: s.peakingColumns, setPeakingColumns: s.setPeakingColumns, singleColumns: s.singleColumns,
    setSingleColumns: s.setSingleColumns, batchColumns: s.batchColumns, setBatchColumns: s.setBatchColumns,
  })));
  const [suggestions, setSuggestions] = useState<[string, number][]>([]);
  const [showSuggestions, setShowSuggestions] = useState(false);
  const [activeSuggestion, setActiveSuggestion] = useState(-1);

  useEffect(() => {
    setActiveSuggestion(-1);
  }, [suggestions]);

  useEffect(() => {
    if (!folderPath || !searchQuery) {
      setSuggestions([]);
      return;
    }
    const words = searchQuery.split(',');
    const currentWord = words[words.length - 1].trim();
    if (currentWord.length < 2) {
      setSuggestions([]);
      return;
    }
    // Answers can arrive out of order; only the one for what the box says now is shown.
    let current = true;
    const fetchSuggestions = async () => {
      try {
        const res = await api.getTagSuggestions(folderPath, currentWord, recursive);
        if (current) setSuggestions(res);
      } catch (e) {
        console.error("Failed to fetch suggestions", e);
      }
    };
    const timer = setTimeout(fetchSuggestions, 300);
    return () => { current = false; clearTimeout(timer); };
  }, [searchQuery, folderPath, recursive]);

  const applySuggestion = (sug: string) => {
    const words = searchQuery.split(',');
    words[words.length - 1] = (words.length > 1 ? ' ' : '') + sug;
    setSearchQuery(words.join(',').trimStart() + ', ');
    setShowSuggestions(false);
    setActiveSuggestion(-1);
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (e.nativeEvent.isComposing || e.key === 'Process') return;
    const hasSuggestions = showSuggestions && suggestions.length > 0;
    if (e.key === 'ArrowDown' && hasSuggestions) {
      e.preventDefault();
      setActiveSuggestion(i => (i + 1) % suggestions.length);
    } else if (e.key === 'ArrowUp' && hasSuggestions) {
      e.preventDefault();
      setActiveSuggestion(i => (i <= 0 ? suggestions.length - 1 : i - 1));
    } else if (e.key === 'Enter') {
      if (hasSuggestions && activeSuggestion >= 0 && activeSuggestion < suggestions.length) {
        e.preventDefault();
        applySuggestion(suggestions[activeSuggestion][0]);
        return;
      }
      setShowSuggestions(false);
      handleSearch();
    } else if (e.key === 'Escape') {
      e.stopPropagation();
      // Close the suggestions first, then clear, then hand the keyboard back to the viewer.
      if (hasSuggestions) setShowSuggestions(false);
      else if (searchQuery || isSearching) onClearSearch();
      else e.currentTarget.blur();
    } else if (e.key === 'Tab' && hasSuggestions) {
      e.preventDefault();
      const idx = activeSuggestion >= 0 && activeSuggestion < suggestions.length ? activeSuggestion : 0;
      applySuggestion(suggestions[idx][0]);
    }
  };

  return (
    <aside 
      className={`flex flex-col bg-solid-panel border-r border-white/5 h-full shrink-0 transition-none text-white ${className || ''}`}
      style={style}
    >
      <div className="p-4 border-b border-white/5 flex flex-col gap-4">
        <div className="flex items-center justify-between">
            <span className="text-[10px] font-black uppercase text-neutral-400 tracking-widest hidden md:block">Search & Discovery</span>
            {checkedIndices.length > 0 && (
                <div className="flex items-center gap-2 animate-in fade-in slide-in-from-right-2 duration-300">
                    <span className="text-[9px] font-black text-blue-500 bg-blue-500/10 px-2 py-0.5 rounded-full">{checkedIndices.length} Selected</span>
                    <button onClick={clearChecks} className="w-11 h-11 flex items-center justify-center hover:bg-white/5 rounded-md text-neutral-500 hover:text-white transition-colors" title="Clear Selection"><X className="w-4 h-4" /></button>
                </div>
            )}
        </div>
        
        <div className="relative group">
          <Search className="absolute left-3 top-1/2 -translate-y-1/2 w-4 h-4 text-neutral-600 group-focus-within:text-blue-500 transition-colors" />
          <input
            id="search-input"
            className="w-full bg-black/40 border border-white/5 rounded-xl pl-10 pr-10 py-2.5 min-h-[44px] text-xs text-white placeholder:text-neutral-600 outline-none focus:border-blue-500/50 transition-all shadow-inner"
            placeholder="Filter prompt..."
            value={searchQuery}
            onChange={(e) => {
              // An emptied box means "no search": the results used to stay filtered until
              // Enter was pressed on the empty field.
              if (e.target.value === '' && isSearching) onClearSearch();
              else setSearchQuery(e.target.value);
              setShowSuggestions(true);
              if (similaritySearchActive) setSimilaritySearchActive(false);
            }}
            onKeyDown={handleKeyDown}
            onBlur={() => setTimeout(() => setShowSuggestions(false), 200)}
            onFocus={() => { if (suggestions.length > 0) setShowSuggestions(true); }}
            autoComplete="off"
          />
          {(searchQuery || isSearching) && (
            <button
              onClick={onClearSearch}
              title="Clear search (Esc)"
              aria-label="Clear search"
              className="absolute right-1.5 top-1/2 -translate-y-1/2 w-8 h-8 flex items-center justify-center rounded-lg text-neutral-500 hover:text-white hover:bg-white/5 transition-colors"
            >
              <X className="w-3.5 h-3.5" />
            </button>
          )}
          {showSuggestions && suggestions.length > 0 && (
            <div role="listbox" className="absolute top-full left-0 right-0 mt-1 bg-solid-active border border-white/10 rounded-xl overflow-hidden z-50 shadow-2xl">
              {suggestions.map(([sug, count], idx) => (
                <div 
                  key={idx} 
                  role="option"
                  aria-selected={idx === activeSuggestion}
                  className={`group px-3 py-2 text-[10px] cursor-pointer transition-colors flex items-center justify-between ${idx === activeSuggestion ? 'bg-blue-600/30 text-white' : 'text-neutral-300 hover:bg-blue-600/30 hover:text-white'}`}
                  onMouseDown={(e) => {
                    e.preventDefault();
                    applySuggestion(sug);
                    document.getElementById('search-input')?.focus();
                  }}
                >
                  <span>{sug}</span>
                  <span className="text-[9px] text-neutral-500 px-1.5 py-0.5 bg-solid-panel/50 rounded-full font-mono group-hover:text-blue-200 group-hover:bg-blue-900/30 transition-all">{count}</span>
                </div>
              ))}
            </div>
          )}
        </div>
        
        <label className="flex items-center gap-2 px-1 cursor-pointer select-none group/lbl">
          <input 
            type="checkbox" 
            checked={searchAuthFolders} 
            onChange={(e) => {
              setSearchAuthFolders(e.target.checked);
              if (similaritySearchActive) setSimilaritySearchActive(false);
            }} 
            className="w-3.5 h-3.5 accent-blue-600 rounded bg-solid-base border-white/5 cursor-pointer"
          />
          <span className="text-[10px] font-bold text-neutral-400 uppercase tracking-wider group-hover/lbl:text-neutral-200 transition-colors">
            Search Library Folders
          </span>
        </label>
        
        <div className="flex gap-2 items-center">
          <button 
            onClick={() => setShowFilters(!showFilters)}
            className={`flex-1 flex items-center justify-center gap-2 py-3 min-h-[44px] rounded-xl text-[10px] font-black uppercase transition-all border ${showFilters || activeFilters.model || activeFilters.sampler ? 'bg-blue-600 border-blue-400 text-white shadow-lg' : 'bg-solid-element border-white/5 text-neutral-300 hover:text-white hover:bg-solid-active'}`}
          >
            <Filter className="w-3 h-3" /> Filters
          </button>
          {/* Moves files, so it says so and looks unlike the search controls around it: an
              unlabelled bolt beside Filters read like a search option. It shows what would move
              and asks before anything does. */}
          <button
            onClick={handleAutoClassify}
            disabled={!folderPath}
            className="h-11 px-3 flex items-center justify-center gap-1.5 bg-amber-500/5 hover:bg-amber-500/15 border border-amber-500/25 hover:border-amber-500/50 rounded-xl text-[9px] font-black uppercase text-amber-500/80 hover:text-amber-400 transition-all shrink-0 disabled:opacity-40 disabled:pointer-events-none"
            title="Auto-sort: move each image into the subfolder whose name its file name or prompt mentions. Shows what would move first."
          >
            <Zap className="w-3.5 h-3.5" /> Sort
          </button>
        </div>
      </div>

      <div className="flex-1 overflow-hidden flex flex-col">
        {/* A size container: in a narrow sidebar the label gives way to the controls. */}
        <div className="p-4 flex items-center justify-between gap-2 border-b border-white/5 bg-solid-panel h-14 shrink-0 [container-type:inline-size]">
          <div className="flex items-center gap-2 min-w-0">
            <span className={`text-[10px] font-black uppercase text-neutral-200 tracking-tighter truncate ${viewMode === 'Peaking' ? '[@container(max-width:325px)]:hidden' : '[@container(max-width:250px)]:hidden'}`}>Library View</span>
            {viewMode === 'Peaking' && images.length > 0 && (
                <div className="flex items-center gap-1.5">
                    <button
                        onClick={() => {
                            if (checkedIndices.length === images.length) clearChecks();
                            else setCheckedIndices(images.map((_, i) => i));
                        }}
                        className={`text-[8px] font-black uppercase px-3 py-1.5 min-h-[32px] rounded transition-all ${checkedIndices.length === images.length ? 'bg-blue-600 text-white' : 'bg-white/5 text-neutral-400 hover:text-neutral-200'}`}
                    >
                        {checkedIndices.length === images.length ? 'Unselect All' : 'Select All'}
                    </button>
                    <ColumnStepper value={peakingColumns} onChange={setPeakingColumns} />
                </div>
            )}
            {viewMode === 'Single' && images.length > 0 && (
                <ColumnStepper value={singleColumns} onChange={setSingleColumns} />
            )}
            {viewMode === 'Batch' && images.length > 0 && (
                <ColumnStepper value={batchColumns} onChange={setBatchColumns} />
            )}
          </div>
          <button
            onClick={() => setSortMethod(sortMethod === 'Newest' ? 'Oldest' : sortMethod === 'Oldest' ? 'NameAsc' : sortMethod === 'NameAsc' ? 'NameDesc' : 'Newest')}
            title="Sort order — click to cycle: newest, oldest, name A→Z, name Z→A"
            className="text-[9px] font-black uppercase text-blue-400 hover:text-blue-300 min-h-[44px] h-11 px-2 flex items-center shrink-0 whitespace-nowrap"
          >
            {SORT_LABELS[sortMethod] ?? sortMethod}
          </button>
        </div>
        <div className="flex-1 min-h-0 relative">
          {showFilters && (
            <div className="absolute inset-0 z-20 bg-solid-panel/95 backdrop-blur-sm animate-in fade-in duration-200">
              <FilterPanel folderPath={folderPath} active={activeFilters} onFilterChange={handleFilterChange} onClose={() => setShowFilters(false)} />
            </div>
          )}
          <ImageGrid
            images={images}
            currentIndex={currentIndex}
            setCurrentIndex={setCurrentIndex}
            batchRange={batchRange}
            reloadTimestamp={reloadTimestamp}
            onImageContextMenu={onImageContextMenu}
          />
        </div>
      </div>

      {(() => {
        const effectiveQuery = (executedSearchQuery ?? searchQuery).trim();
        if (!isSearching || images.length === 0 || !folderPath || !effectiveQuery) return null;
        return (
          <div className="p-4 border-t border-white/5 bg-blue-600/10 backdrop-blur-md">
            <button 
              onClick={moveSearchResults}
              className="w-full py-3 bg-blue-600 hover:bg-blue-500 text-white rounded-xl text-[10px] font-black uppercase shadow-[0_0_20px_rgba(37,99,235,0.3)] transition-all active:scale-95 flex flex-col items-center gap-1"
            >
              <div className="flex items-center gap-2">
                <FolderPlus className="w-3.5 h-3.5" />
                <span>Save {images.length} Results</span>
              </div>
              <span className="text-[8px] opacity-70 normal-case font-medium">to /{sanitizeSearchFolderName(effectiveQuery)}</span>
            </button>
          </div>
        );
      })()}
    </aside>
  );
};