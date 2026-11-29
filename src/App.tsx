import { useState, useEffect, useCallback, useRef } from "react";
import { api, assetSrc, refreshNasMapping } from "./api";
import type { ImageInfo } from "./store/types";
import { DEFAULT_SIDEBAR_WIDTH } from "./store/types";
import { confirm, message } from "@tauri-apps/plugin-dialog";
import { listen } from "@tauri-apps/api/event";
import { Image as ImageIcon, ChevronLeft, ChevronRight, Filter } from "lucide-react";

import { useShallow } from "zustand/react/shallow";
import { useAppStore, SortMethod } from "./store/useAppStore";
import { positionIn, isInFolder, folderKey } from "./store/slices/sessionSlice";
import { useToast } from "./components/Toast";
import { ZoomPanViewer } from "./components/ZoomPanViewer";
import { WildcardTools } from "./components/WildcardTools";
import { DebugPanel } from "./components/DebugPanel";
import { TagRefiner } from "./components/TagRefiner";
import { splitPromptTags } from "./components/wildcardtools/utils";
import { BatchCropModule } from "./components/BatchCropModule";
import { CompareView } from "./components/compare/CompareView";
import { TagClassifier } from "./components/TagClassifier";
import { ToolkitPanel } from "./components/toolkit/ToolkitPanel";

// New Modular Components
import { useImagePrefetcher } from "./hooks/useImagePrefetcher";
import { useSidebarResize, SIDEBAR_MIN, VIEWER_RESERVED } from "./hooks/useSidebarResize";
import { useBackendSync } from "./hooks/useBackendSync";
import { useBatchMap } from "./hooks/useBatchMap";
import { useCompareSync } from "./hooks/useCompareSync";
import { useFolderEvents, showMetadataOf } from "./hooks/useFolderEvents";
import { SettingsModal } from "./components/SettingsModal";
import { AppHeader } from "./components/layout/AppHeader";
import { Sidebar, sanitizeSearchFolderName } from "./components/layout/Sidebar";
import { Inspector } from "./components/layout/Inspector";
import { ImageContextMenu, ImageMenuState } from "./components/ImageContextMenu";
import { NasMoveDialog } from "./components/NasMoveDialog";
import { OpenFolderDialog, openFolderDialog } from "./components/OpenFolderDialog";
import { AppFooter } from "./components/layout/AppFooter";
import { isTypingTarget, ErrorBoundary } from "./components/ui";

/** Index to open a scanned folder at: the file that was opened, else where the folder was left. */
const openingIndex = (opened: string, result: { folder: string; images: ImageInfo[]; initial_index: number }) =>
  folderKey(opened) !== folderKey(result.folder)
    ? result.initial_index
    : positionIn(useAppStore.getState().folderPositions, result.folder, result.images);

function App() {
  // Only what App reads, compared field by field: subscribing to the whole store re-rendered the
  // entire layout on every change anywhere in it — each indexing-progress tick included, a few
  // times a second for as long as a folder indexes. The footer reads the progress itself.
  const {
    folderPath, recentFolders, images, currentIndex, currentMetadata, shortcuts, viewMode, batchMode, mobileServerSettings, recursive, sortMethod, imageCacheSize,
    setFolderPath, setImages, setCurrentIndex, setCurrentMetadata, removeImages, setShortcuts, setViewMode, setRecursive,
    setWorkshopTargetPaths, workshopFilter, setWorkshopFilter, batchRange, setBatchRange, batchMap,
    batchSubMode, setBatchSubMode, comparePairing, stepComparePair,
    checkedIndices, clearChecks, sidebarWidth, singleSidebarWidth, setSingleSidebarWidth, batchSidebarWidth, setBatchSidebarWidth, toggleCheck,
    similaritySearchActive, setSimilaritySearchActive, setSimilaritySearchTags, searchAuthFolders,
  } = useAppStore(useShallow(s => ({
    folderPath: s.folderPath, recentFolders: s.recentFolders, images: s.images, currentIndex: s.currentIndex,
    currentMetadata: s.currentMetadata, shortcuts: s.shortcuts, viewMode: s.viewMode, batchMode: s.batchMode,
    mobileServerSettings: s.mobileServerSettings, recursive: s.recursive,
    sortMethod: s.sortMethod, imageCacheSize: s.imageCacheSize,
    setFolderPath: s.setFolderPath, setImages: s.setImages, setCurrentIndex: s.setCurrentIndex,
    setCurrentMetadata: s.setCurrentMetadata, removeImages: s.removeImages, setShortcuts: s.setShortcuts,
    setViewMode: s.setViewMode,
    setRecursive: s.setRecursive, setWorkshopTargetPaths: s.setWorkshopTargetPaths, workshopFilter: s.workshopFilter,
    setWorkshopFilter: s.setWorkshopFilter, batchRange: s.batchRange, setBatchRange: s.setBatchRange,
    batchMap: s.batchMap, batchSubMode: s.batchSubMode, setBatchSubMode: s.setBatchSubMode,
    comparePairing: s.comparePairing, stepComparePair: s.stepComparePair,
    checkedIndices: s.checkedIndices, clearChecks: s.clearChecks, sidebarWidth: s.sidebarWidth,
    singleSidebarWidth: s.singleSidebarWidth, setSingleSidebarWidth: s.setSingleSidebarWidth,
    batchSidebarWidth: s.batchSidebarWidth, setBatchSidebarWidth: s.setBatchSidebarWidth, toggleCheck: s.toggleCheck,
    similaritySearchActive: s.similaritySearchActive, setSimilaritySearchActive: s.setSimilaritySearchActive,
    setSimilaritySearchTags: s.setSimilaritySearchTags, searchAuthFolders: s.searchAuthFolders,
  })));

  const { showToast } = useToast();

  const { dragWidth, handleMouseDown } = useSidebarResize();

  useBackendSync(showToast);
  
  const { updateBatchMap, triggerBatchMapUpdate } = useBatchMap(images, batchMode);

  // Local UI States
  const [searchQuery, setSearchQuery] = useState("");
  const [executedSearchQuery, setExecutedSearchQuery] = useState("");
  const [isSearching, setIsSearching] = useState(false);
  // Live refs for the folder-updated listener (whose effect deps are stable setters and would
  // otherwise capture a stale isSearching/handleSearch from mount, clearing an active search).
  const isSearchingRef = useRef(isSearching);
  const handleSearchRef = useRef<(...args: any[]) => any>(() => {});
  // Right-click context menu for images (main viewer + grid thumbnails).
  const [imageMenu, setImageMenu] = useState<ImageMenuState | null>(null);
  const openImageMenu = useCallback((e: React.MouseEvent, path: string) => {
    e.preventDefault();
    setImageMenu({ x: e.clientX, y: e.clientY, path });
  }, []);
  const [showSettings, setShowSettings] = useState(false);
  const [showFilters, setShowFilters] = useState(false);
  const [showWildcards, setShowWildcards] = useState(false);
  const [showDebug, setShowDebug] = useState(false);
  const [showBatchCrop, setShowBatchCrop] = useState(false);
  const [showTagClassifier, setShowTagClassifier] = useState(false);
  const [showToolkit, setShowToolkit] = useState(false);
  const [activeFilters, setActiveFilters] = useState({ model: "", sampler: "" });
  const [reloadTimestamp, setReloadTimestamp] = useState<number>(0);
  const [showViewerRefiner, setShowViewerRefiner] = useState(false);
  const [viewerTagCounts, setViewerTagCounts] = useState<Record<string, number>>({});

  const showWildcardsRef = useRef(showWildcards);
  // Any window that sits over the library, for listeners registered once (drag-drop).
  const overlayOpenRef = useRef(false);
  overlayOpenRef.current = showSettings || showTagClassifier || showToolkit || showBatchCrop || showViewerRefiner;
  const isTrashFolder = folderPath?.replace(/[\\/]+$/, '').split(/[\\/]/).pop()?.toLowerCase() === '_trash';
  const isComparing = viewMode === 'Batch' && batchSubMode === 'compare';

  useEffect(() => { showWildcardsRef.current = showWildcards; }, [showWildcards]);

  const isOperating = useRef(false);
  const initialScanDone = useRef(false);
  const searchSeqRef = useRef(0);
  const reloadSeqRef = useRef(0);

  // The backend's news about the open folder: indexing progress, new listings, new metadata.
  const flushPendingFolderEvents = useFolderEvents({ isOperating, isSearchingRef, handleSearchRef, triggerBatchMapUpdate, showToast });

  useEffect(() => {
    setExecutedSearchQuery("");
  }, [folderPath]);

  // Handlers
  const loadFolder = useCallback(async (path: string) => {
    try {
      const result = await api.scanDirectory(path, sortMethod, recursive);
      initialScanDone.current = true;
      setFolderPath(result.folder);
      setImages(result.images);
      setCurrentIndex(openingIndex(path, result));
      setExecutedSearchQuery("");
      showToast(`Loaded ${ result.images.length } images`, 'success');
    } catch (e) {
      showToast(`Failed to open folder: ${ e }`, 'error');
    }
  }, [sortMethod, recursive, setFolderPath, setImages, setCurrentIndex, showToast]);

  // A tree of the NAS folder, drives and recent folders; the system picker is one button away in it.
  const handleOpenFolder = useCallback(() => openFolderDialog(), []);
  useEffect(() => { refreshNasMapping(); }, []);

  const handleReload = useCallback(async () => {
    if (!folderPath) return;
    const seq = ++reloadSeqRef.current;
    const ts = Date.now();
    setReloadTimestamp(ts);
    try {
      const result = await api.scanDirectory(folderPath, sortMethod, recursive, true);
      if (seq !== reloadSeqRef.current) return;
      const state = useAppStore.getState();
      const index = positionIn(state.folderPositions, result.folder, result.images, state.images[state.currentIndex]?.path);
      setFolderPath(result.folder);
      setImages(result.images);
      setCurrentIndex(index);
      if (result.images[index]) showMetadataOf(result.images[index].path);
      else setCurrentMetadata(null);
      showToast("Reloaded and Re-indexed", 'info');
    } catch (e) {
      if (seq === reloadSeqRef.current) showToast(`Reload failed: ${e}`, 'error');
    }
  }, [folderPath, sortMethod, recursive, setFolderPath, setImages, setCurrentIndex, setCurrentMetadata, showToast]);

  const [cropTarget, setCropTarget] = useState<ImageInfo | null>(null);
  const handleOpenBatchCrop = useCallback(() => {
    const img = useAppStore.getState().images[useAppStore.getState().currentIndex];
    if (!img) return;
    setCropTarget(img);
    setShowBatchCrop(true);
  }, []);

  const handleSearch = async (overrideFilters?: { model: string, sampler: string }, overrideSort?: SortMethod, overrideQuery?: string) => {
    if (!folderPath && !searchAuthFolders) return;
    const seq = ++searchSeqRef.current;
    // The query state set in the same event as this call has not landed yet, so a caller that
    // just changed it passes the new text along.
    const query = overrideQuery ?? searchQuery;
    
    // Clear similarity search when a regular search is performed
    if (similaritySearchActive) {
      setSimilaritySearchActive(false);
      setSimilaritySearchTags([]);
    }
    
    const progress = useAppStore.getState().indexProgress;
    if (progress?.is_indexing) {
        showToast(`Indexing in progress (${progress.current}/${progress.total}). Search results may be incomplete.`, "info");
    }
    const filters = overrideFilters || activeFilters;
    const currentSort = overrideSort || sortMethod;
    try {
      if (!query.trim() && !filters.model && !filters.sampler && !searchAuthFolders) {
        setIsSearching(false);
        setExecutedSearchQuery("");
        const result = await api.scanDirectory(folderPath!, currentSort, recursive);
        if (seq !== searchSeqRef.current) return;
        const state = useAppStore.getState();
        const index = positionIn(state.folderPositions, folderPath!, result.images, state.images[state.currentIndex]?.path);
        setImages(result.images);
        setCurrentIndex(index);
        if (result.images[index]) showMetadataOf(result.images[index].path);
        else setCurrentMetadata(null);
        return;
      }
      setIsSearching(true);
      
      const authFoldersList = searchAuthFolders ? mobileServerSettings.authorizedFolders : null;
      const results = await api.searchAdvancedImages({
          folder: folderPath || "", query, model: filters.model, sampler: filters.sampler, sortMethod: currentSort, recursive,
          authFolders: authFoldersList
      });
      if (seq !== searchSeqRef.current) return;
      setExecutedSearchQuery(query);
      setImages(results);
      setCurrentIndex(0);
      if (results[0]) showMetadataOf(results[0].path);
      else setCurrentMetadata(null);
      showToast(`Found ${results.length} matches`, 'info');
    } catch (e) {
      if (seq === searchSeqRef.current) showToast(`Search failed: ${e}`, 'error');
    }
  };

  // Keep refs in sync so the folder-updated listener always sees the live search state.
  isSearchingRef.current = isSearching;
  handleSearchRef.current = handleSearch;

  // Remember the image each folder is on, so opening it again comes back there. Settled moves
  // only (400ms), so stepping through a folder doesn't rewrite the saved settings per image; a
  // move still pending is written before another folder's takes its place. Search results and
  // similarity matches aren't the folder's own listing, and for a moment after a folder change
  // the old listing is still on screen, so only an image inside the folder counts.
  const viewedPath = images[currentIndex]?.path;
  const pendingPosition = useRef<{ folder: string; path: string; index: number } | null>(null);
  const flushPosition = useCallback(() => {
    const p = pendingPosition.current;
    pendingPosition.current = null;
    if (p) useAppStore.getState().rememberFolderPosition(p.folder, { path: p.path, index: p.index });
  }, []);
  useEffect(() => {
    if (pendingPosition.current && pendingPosition.current.folder !== folderPath) flushPosition();
    if (!folderPath || !viewedPath || isSearching || similaritySearchActive || !isInFolder(viewedPath, folderPath)) return;
    pendingPosition.current = { folder: folderPath, path: viewedPath, index: currentIndex };
    const t = setTimeout(flushPosition, 400);
    return () => clearTimeout(t);
  }, [folderPath, viewedPath, currentIndex, isSearching, similaritySearchActive, flushPosition]);
  useEffect(() => {
    window.addEventListener('pagehide', flushPosition);
    return () => window.removeEventListener('pagehide', flushPosition);
  }, [flushPosition]);

  /** Empty the search box and go back to the folder (or to whatever the filters still select). */
  const clearSearch = () => {
    setSearchQuery("");
    setExecutedSearchQuery("");
    if (isSearching) handleSearch(undefined, undefined, "");
  };

  const handleSimilaritySearch = useCallback(async (numTags: number) => {
    if (images.length === 0 || !images[currentIndex]) return;
    try {
      const currentImg = images[currentIndex];
      const authFolders = mobileServerSettings.authorizedFolders || [];
      if (authFolders.length === 0) {
        showToast("Add the folders to search in Settings → Library Folders.", "error");
        return;
      }

      showToast("Searching similar images...", "info");
      const result = await api.searchSimilarImages({
        authFolders,
        currentImagePath: currentImg.path,
        numTags,
        filter: workshopFilter,
        activeFolder: folderPath
      });

      setImages(result.images);
      setSimilaritySearchTags(result.matched_tags);
      setSimilaritySearchActive(true);
      setCurrentIndex(0);
      showToast(`Found ${result.images.length} similar images`, "success");
    } catch (e: any) {
      showToast(`Similarity search failed: ${e}`, "error");
    }
  }, [images, currentIndex, mobileServerSettings, workshopFilter, folderPath, showToast, setImages, setSimilaritySearchTags, setSimilaritySearchActive, setCurrentIndex]);

  const handleClearSimilaritySearch = useCallback(async () => {
    setSimilaritySearchActive(false);
    setSimilaritySearchTags([]);
    handleReload();
  }, [setSimilaritySearchActive, setSimilaritySearchTags, handleReload]);

  // Moves files on disk, possibly thousands, and Undo doesn't cover it: what would move is worked
  // out and shown first, and only then asked about. The question used to come with no count.
  const handleAutoClassify = async () => {
    if (!folderPath) return;
    try {
      const plan = await api.previewAutoClassify(folderPath, recursive);
      if (plan.total_moved === 0) {
        showToast("Auto-sort: no image mentions a subfolder's name — nothing to move", "info");
        return;
      }
      const lines = Object.entries(plan.folder_summary)
        .sort((a, b) => b[1] - a[1])
        .map(([folder, count]) => `• ${folder}: ${count}`)
        .join('\n');
      const scope = recursive ? "this folder and its subfolders" : "this folder";
      const ok = await confirm(
        `Move ${plan.total_moved} image file${plan.total_moved === 1 ? '' : 's'} from ${scope} into the subfolders their name or prompt mentions?\n\n${lines}\n\nThe files are moved on disk; Undo (Ctrl+Z) does not bring them back.`,
        { title: "Auto-sort into subfolders", kind: "warning" },
      );
      if (!ok) return;
      const result = await api.autoClassify(folderPath, recursive);
      if (result.total_moved > 0) {
        let summary = `Moved ${result.total_moved} images:\n\n`;
        for (const [folder, count] of Object.entries(result.folder_summary)) {
          summary += `• ${folder}: ${count} images\n`;
        }
        await message(summary, { title: "Auto-sort complete", kind: "info" });
        handleReload();
      } else { showToast("No images were moved", "info"); }
    } catch (e: any) { showToast(`Auto-sort failed: ${e}`, "error"); }
  };

  const handleClassifyNsfw = async () => {
    if (!folderPath) return;
    const tags = mobileServerSettings.nsfwTags || [];
    if (tags.length === 0) {
      showToast("No NSFW keywords configured (set them in Settings).", "info");
      return;
    }
    const scope = recursive ? "this folder and its subfolders" : "this folder";
    if (await confirm(`Move NSFW-tagged images in ${scope} into an "nsfw" subfolder?`)) {
      try {
        const result = await api.classifyNsfw(folderPath, recursive, tags);
        if (result.moved > 0) {
          showToast(`Moved ${result.moved} NSFW image(s) to /nsfw (scanned ${result.scanned}).`, "success");
          handleReload();
        } else {
          showToast(`No NSFW images found (scanned ${result.scanned}).`, "info");
        }
      } catch (e: any) { showToast(`Failed: ${e}`, "error"); }
    }
  };

  const resolveActionTargets = () => {
    const s = useAppStore.getState();
    if (s.images.length === 0) return { targets: [] as number[], paths: [] as string[], usedChecks: false };
    if (s.checkedIndices.length > 0) {
      const targets = s.checkedIndices.filter(i => i >= 0 && i < s.images.length);
      return { targets, paths: targets.map(i => s.images[i].path), usedChecks: true };
    }
    const isComp = s.viewMode === 'Batch' && s.batchSubMode === 'compare';
    if (s.batchMode && s.batchRange && !isComp) {
      const targets: number[] = [];
      const start = Math.max(0, s.batchRange[0]);
      const end = Math.min(s.images.length - 1, s.batchRange[1]);
      for (let i = start; i <= end; i++) targets.push(i);
      return { targets, paths: targets.map(i => s.images[i].path), usedChecks: false };
    }
    const idx = Math.max(0, Math.min(s.currentIndex, s.images.length - 1));
    return { targets: [idx], paths: [s.images[idx].path], usedChecks: false };
  };

  const handleDelete = useCallback(async () => {
    if (isOperating.current) return;
    const initial = resolveActionTargets();
    if (initial.targets.length === 0) return;

    isOperating.current = true;
    try {
      if (isTrashFolder) {
        const ok = await confirm(`Permanently delete ${initial.targets.length} image(s)?`);
        if (!ok) return;
      }

      const { targets, paths: pathsToDelete, usedChecks } = isTrashFolder ? resolveActionTargets() : initial;
      if (targets.length === 0) return;

      const normMovePath = (p: string) => p.replace(/\\/g, '/').toLowerCase();
      const res = await api.deleteToTrash(pathsToDelete);
      const moved = res?.moved ?? [];
      const failed = res?.failed ?? [];
      const movedSet = new Set(moved.map(m => normMovePath(m.from)));
      const currentImages = useAppStore.getState().images;
      const succeededTargets = targets.filter(i => {
        const p = currentImages[i]?.path;
        return p ? movedSet.has(normMovePath(p)) : false;
      });

      if (succeededTargets.length > 0) {
        removeImages(succeededTargets, isTrashFolder ? undefined : 'trash');
      }
      if (usedChecks && failed.length === 0) clearChecks();

      if (failed.length > 0) {
        showToast(
          `${succeededTargets.length}/${targets.length} moved — failed: ${failed[0].error}${failed.length > 1 ? ` (+${failed.length - 1} more)` : ''}`,
          'error',
        );
      } else if (succeededTargets.length > 0) {
        if (isTrashFolder) {
          showToast("Permanently Deleted", 'error');
        } else {
          showToast(succeededTargets.length > 1 ? `Moved ${succeededTargets.length} images to _Trash` : "Moved to _Trash", 'info');
        }
      }
    } catch (e) {
      showToast(`Failed: ${e}`, 'error');
    } finally {
      isOperating.current = false;
      void flushPendingFolderEvents();
    }
  }, [isTrashFolder, removeImages, showToast, clearChecks, flushPendingFolderEvents]);

  const handleKeep = useCallback(async () => {
    if (isOperating.current) return;
    const { targets, paths: pathsToKeep, usedChecks } = resolveActionTargets();
    if (targets.length === 0) return;

    isOperating.current = true;
    try {
      const normMovePath = (p: string) => p.replace(/\\/g, '/').toLowerCase();
      const res = await api.moveToKeep(pathsToKeep);
      const moved = res?.moved ?? [];
      const failed = res?.failed ?? [];
      const movedSet = new Set(moved.map(m => normMovePath(m.from)));
      const currentImages = useAppStore.getState().images;
      const succeededTargets = targets.filter(i => {
        const p = currentImages[i]?.path;
        return p ? movedSet.has(normMovePath(p)) : false;
      });

      if (succeededTargets.length > 0) {
        removeImages(succeededTargets, 'keep');
      }
      if (usedChecks && failed.length === 0) clearChecks();

      if (failed.length > 0) {
        showToast(
          `${succeededTargets.length}/${targets.length} moved — failed: ${failed[0].error}${failed.length > 1 ? ` (+${failed.length - 1} more)` : ''}`,
          'error',
        );
      } else if (succeededTargets.length > 0) {
        showToast(succeededTargets.length > 1 ? `Moved ${succeededTargets.length} images to _Keep` : "Moved to _Keep", 'success');
      }
    } catch (e) {
      showToast(`Failed: ${e}`, 'error');
    } finally {
      isOperating.current = false;
      void flushPendingFolderEvents();
    }
  }, [removeImages, showToast, clearChecks, flushPendingFolderEvents]);

  // Each file is restored on its own: one that cannot come back (deleted from _Trash by hand,
  // say) used to stop the loop, and the files after it stayed moved while the action was
  // already gone from the stack.
  const handleUndo = useCallback(async () => {
    const action = useAppStore.getState().popUndo();
    if (!action) { showToast("Nothing to undo", "info"); return; }
    const norm = (p: string) => {
      const slash = p.replace(/\\/g, '/');
      const stripped = slash.replace(/\/+$/, '').toLowerCase();
      return stripped || (slash.startsWith('/') ? '/' : '');
    };
    let restored = 0;
    const renamed: string[] = [];
    const failed: string[] = [];
    const failedItems: typeof action.originalImages = [];
    for (const item of action.originalImages) {
      const original = item.info.path;
      const cut = Math.max(original.lastIndexOf('/'), original.lastIndexOf('\\'));
      const dir = original.slice(0, cut);
      const fileName = original.slice(cut + 1);
      try {
        const currentPath = `${dir.replace(/[\\/]+$/, '')}/${action.targetFolder}/${fileName}`;
        const landed = (await api.undoMove(original, currentPath)) || original;
        restored++;
        // The backend never restores over a file that has taken the name since; it picks a
        // free one beside it, and the listing has to show that name.
        const landedName = landed.split(/[\\/]/).pop() || fileName;
        const info = landedName === fileName
          ? item.info
          : { ...item.info, path: `${dir}${original[cut] ?? '/'}${landedName}`, name: landedName };
        if (landedName !== fileName) renamed.push(landedName);
        // Only into the listing the image belongs to: an action recorded during a similarity
        // search can be undone after the folder listing is back, and its images may live in
        // other authorized folders.
        const { folderPath: folder, recursive: rec, similaritySearchActive: similar } = useAppStore.getState();
        const parent = cut === 0 && (original[0] === '/' || original[0] === '\\') ? '/' : norm(dir);
        const root = folder ? norm(folder) : null;
        if (similar || !root || parent === root || (rec && parent.startsWith((root === '/' ? '' : root) + '/'))) {
          useAppStore.getState().insertImage(info, item.index);
        }
      } catch (e: any) {
        failed.push(`${fileName}: ${e}`);
        failedItems.push(item);
      }
    }
    if (failedItems.length > 0) {
      useAppStore.getState().pushUndo({ ...action, originalImages: failedItems });
    }
    if (failed.length > 0) {
      showToast(`Undo restored ${restored} of ${action.originalImages.length} — ${failed.join('; ')}`, "error");
    } else if (renamed.length > 0) {
      showToast(`Undid ${action.type} — restored as ${renamed.join(', ')} (the original name is taken now)`, "info");
    } else {
      showToast(`Undid ${action.type} operation`, "success");
    }
  }, [showToast]);

  // With a folder pairing active, Compare's unit of navigation is the pair, not the image —
  // stepping through the two runs side by side is the whole point of the view.
  const pairedCompare = isComparing && (comparePairing?.pairs.length ?? 0) > 0;

  const nextImage = useCallback(() => {
    if (pairedCompare) { stepComparePair(1); return; }
    if (images.length === 0) return;
    setCurrentIndex(batchMode && batchRange ? (batchRange[1] + 1) % images.length : (currentIndex + 1) % images.length);
  }, [pairedCompare, stepComparePair, images, batchMode, batchRange, currentIndex, setCurrentIndex]);

  const prevImage = useCallback(() => {
    if (pairedCompare) { stepComparePair(-1); return; }
    if (images.length === 0) return;
    setCurrentIndex(batchMode && batchRange ? (batchRange[0] - 1 + images.length) % images.length : (currentIndex - 1 + images.length) % images.length);
  }, [pairedCompare, stepComparePair, images, batchMode, batchRange, currentIndex, setCurrentIndex]);

  const handleRandom = useCallback(() => {
    if (images.length === 0) return;
    setCurrentIndex(Math.floor(Math.random() * images.length));
  }, [images, setCurrentIndex]);

  // Events & Listeners
  useEffect(() => {
    const unlisten = listen('tauri://drag-drop', async (event: any) => {
      if (showWildcardsRef.current || document.querySelector('[data-wildcard-modal]')) return;
      const paths = (event.payload as any).paths as string[];
      if (!paths || paths.length === 0) return;
      // A drop onto Settings, the Classifier or the Toolkit used to swap the library behind
      // them for the dropped folder, out of sight. Say why nothing happened instead.
      if (overlayOpenRef.current) {
        showToast("Close the open window to load a dropped folder into the library", "info");
        return;
      }
      try {
        const result = await api.scanDirectory(paths[0], sortMethod, recursive);
        initialScanDone.current = true;
        setFolderPath(result.folder); setImages(result.images); setCurrentIndex(openingIndex(paths[0], result));
        setExecutedSearchQuery("");
        showToast(`Loaded ${result.images.length} images`, 'success');
      } catch (e) {
        showToast(`Could not open ${paths[0]}: ${e}`, 'error');
      }
    });
    return () => { unlisten.then(f => f()); };
  }, [sortMethod, recursive, setFolderPath, setImages, setCurrentIndex, showToast]);

  // Scans & Updates
  useEffect(() => {
    if (folderPath && !initialScanDone.current) {
      api.scanDirectory(folderPath, sortMethod, recursive)
        .then((result) => {
          setImages(result.images);
          updateBatchMap(result.images); // 배치 지도 생성
          // Back on the image the app was closed on, by path: the saved index alone pointed at
          // another image once files had arrived or gone while it was closed.
          const { folderPositions } = useAppStore.getState();
          const index = folderPositions[folderKey(folderPath)]
            ? positionIn(folderPositions, folderPath, result.images)
            : Math.min(currentIndex ?? 0, Math.max(0, result.images.length - 1));
          setCurrentIndex(index);
          initialScanDone.current = true;
        }).catch(() => {});
    }
  }, [folderPath, updateBatchMap]);

  useEffect(() => {
    if (!folderPath || !initialScanDone.current) return;
    let cancelled = false;
    const state = useAppStore.getState();
    if (state.similaritySearchActive) {
      setSimilaritySearchActive(false);
      setSimilaritySearchTags([]);
    }
    if (isSearching) {
      handleSearch(activeFilters, sortMethod);
    } else {
      const currentPath = state.images[state.currentIndex]?.path;
      api.scanDirectory(folderPath, sortMethod, recursive)
        .then((result) => {
          if (cancelled) return;
          setImages(result.images);
          updateBatchMap(result.images); // 이미지 목록 변경 시 지도 갱신
          if (result.images.length === 0) {
            setCurrentIndex(0);
            setCurrentMetadata(null);
            return;
          }
          const curKey = currentPath ? folderKey(currentPath) : null;
          const newIndex = curKey
            ? result.images.findIndex((img) => folderKey(img.path) === curKey)
            : -1;
          const clamped = newIndex !== -1
            ? newIndex
            : Math.min(useAppStore.getState().currentIndex, result.images.length - 1);
          setCurrentIndex(clamped);
          if (result.images[clamped]) showMetadataOf(result.images[clamped].path);
        })
        .catch((e) => {
          if (!cancelled) showToast(`Failed to rescan folder: ${e}`, 'error');
        });
    }
    return () => { cancelled = true; };
  }, [recursive, sortMethod, setSimilaritySearchActive, setSimilaritySearchTags]);

  // [핵심] 배치 범위 즉시 업데이트 (0ms 지연)
  useEffect(() => {
    if ((viewMode === 'Batch' || viewMode === 'Peaking') && images.length > 0) {
      const range = batchMap[currentIndex];
      if (range) {
        setBatchRange(range);
      } else {
        // 지도가 아직 없다면 (인덱싱 중 등) 싱글 이미지 범위로 폴백
        setBatchRange([currentIndex, currentIndex]);
      }
    } else if (viewMode === 'Single') setBatchRange(null);
  }, [currentIndex, images, viewMode, batchMap, setBatchRange]);

  const comparePreloadPaths = useCompareSync({ isComparing, images, currentIndex, batchMap });

  useEffect(() => {
    if (images.length > 0 && images[currentIndex]) {
      // 최우선 순위: 인덱싱 포커스 업데이트 및 메타데이터 조회
      api.updateScanFocus(currentIndex).catch(() => {});
      showMetadataOf(images[currentIndex].path);
    }
  }, [currentIndex, images, reloadTimestamp]);

  // Shortcuts. The handler is rebuilt every render and read through a ref, so it always sees the
  // current state. Its old dependency list left out `showToolkit`: the first key pressed after
  // opening the Toolkit still acted on the library behind it, and after closing it every key
  // stayed dead until something else re-ran the effect.
  const shortcutHandler = useRef<(e: KeyboardEvent) => void>(() => {});
  shortcutHandler.current = (e: KeyboardEvent) => {
    if (
      e.isComposing ||
      e.key === 'Process' ||
      isTypingTarget(document.activeElement) ||
      !!imageMenu ||
      !!document.querySelector('[role="dialog"][aria-modal="true"]') ||
      showSettings ||
      showWildcards ||
      showBatchCrop ||
      showViewerRefiner ||
      showTagClassifier ||
      showToolkit
    ) return;
    // The debugger is a floating panel, not a dialog: its shortcut toggles it both ways, and the
    // viewer's keys keep working while it is open (they used to be blocked, and Ctrl+Alt+D with
    // them, so the panel could only be closed with the mouse).
    if (e.ctrlKey && e.altKey && e.key.toLowerCase() === 'd') { setShowDebug(prev => !prev); return; }
    if (e.ctrlKey && e.key.toLowerCase() === 'z') { e.preventDefault(); handleUndo(); return; }
    // Everything below is a bare key. With Ctrl/Alt/Meta held the key belongs to the system:
    // Ctrl+C, copying a prompt out of the Inspector, used to switch the viewer to Compare.
    if (e.ctrlKey || e.altKey || e.metaKey) return;
    const key = e.key.toLowerCase();
    const s = shortcuts;
    let handled = true;
    if (images.length === 0) handled = false;
    else if (key === s.next.toLowerCase() || e.key === s.next) nextImage();
    else if (key === s.prev.toLowerCase() || e.key === s.prev) prevImage();
    else if (key === s.delete.toLowerCase() || e.key === s.delete) handleDelete();
    else if (key === s.keep.toLowerCase()) handleKeep();
    else if (key === s.batch.toLowerCase()) setViewMode(viewMode === 'Batch' ? 'Single' : 'Batch');
    else if (key === s.peaking.toLowerCase()) setViewMode(viewMode === 'Peaking' ? 'Single' : 'Peaking');
    else if (s.compare && key === s.compare.toLowerCase()) {
      if (isComparing) setBatchSubMode('grid');
      else { setViewMode('Batch'); setBatchSubMode('compare'); }
    }
    else if (key === s.check.toLowerCase()) { e.preventDefault(); toggleCheck(currentIndex); }
    else if (key === s.random.toLowerCase()) handleRandom();
    else if (key === s.search.toLowerCase()) { e.preventDefault(); document.getElementById('search-input')?.focus(); }
    else handled = false;
    // Reload comes last, so a shortcut the user assigned to R is not shadowed by it.
    if (!handled && key === 'r') handleReload();
  };
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => shortcutHandler.current(e);
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);



  // Warming what comes next: one plan per move, for whichever view is showing.
  useImagePrefetcher({
    images, currentIndex, batchMode, batchRange, batchMap, comparePaths: comparePreloadPaths,
    isComparing, cacheSize: imageCacheSize, reloadTimestamp,
  });

  // What Keep/Trash will act on — the checked images, else the batch, else the current one —
  // so the buttons can say so before anything is moved.
  const actionCount = checkedIndices.length > 0 ? checkedIndices.length
    : batchMode && batchRange && !isComparing ? batchRange[1] - batchRange[0] + 1 : 1;

  return (
    <div className="flex flex-col h-screen bg-solid-base text-neutral-100 font-sans overflow-hidden">
      <AppHeader
        viewMode={viewMode} setViewMode={setViewMode} setShowWildcards={setShowWildcards}
        batchSubMode={batchSubMode} setBatchSubMode={setBatchSubMode}
        recursive={recursive} setRecursive={setRecursive} 
        handleRandom={handleRandom} handleClassifyNsfw={handleClassifyNsfw} images={images}
        handleKeep={handleKeep} handleDelete={handleDelete} isTrashFolder={isTrashFolder}
        actionCount={actionCount} checkedCount={checkedIndices.length}
        setShowSettings={setShowSettings} handleOpenFolder={handleOpenFolder} shortcuts={shortcuts}
        setWorkshopTargetPaths={setWorkshopTargetPaths} setShowTagClassifier={setShowTagClassifier}
        setShowToolkit={setShowToolkit}
        recentFolders={recentFolders} folderPath={folderPath} handleOpenRecent={loadFolder}
      />

      <main className="flex-1 overflow-hidden flex relative z-0">
        <Sidebar 
          searchQuery={searchQuery} setSearchQuery={setSearchQuery} executedSearchQuery={executedSearchQuery} handleSearch={handleSearch} onClearSearch={clearSearch}
          handleAutoClassify={handleAutoClassify} showFilters={showFilters} setShowFilters={setShowFilters}
          activeFilters={activeFilters} folderPath={folderPath} handleFilterChange={(f: any) => { setActiveFilters(f); handleSearch(f); }}
          isSearching={isSearching} moveSearchResults={async () => {
             if (!folderPath) return;
             const folderName = sanitizeSearchFolderName(executedSearchQuery || searchQuery);
             try {
               if (await confirm(`Move ${images.length} files to "${folderName}"?`)) {
                 const res = await api.moveFilesToFolder(images.map(img => img.path), folderName);
                 const movedCount = res?.moved?.length ?? 0;
                 const failed = res?.failed ?? [];
                 if (failed.length > 0) {
                   showToast(
                     `Moved ${movedCount} of ${images.length} — ${failed[0].error}${failed.length > 1 ? ` (+${failed.length - 1} more)` : ''}`,
                     'error',
                   );
                 } else {
                   showToast(`Moved ${movedCount} files`, 'success');
                 }
                 if (failed.length === 0) {
                   setSearchQuery("");
                   setExecutedSearchQuery("");
                   setIsSearching(false);
                 }
                 if (movedCount > 0) {
                   const result = await api.scanDirectory(folderPath, sortMethod, recursive);
                   setImages(result.images);
                   const idx = positionIn(useAppStore.getState().folderPositions, folderPath, result.images);
                   setCurrentIndex(result.images.length === 0 ? 0 : Math.min(idx, result.images.length - 1));
                   if (result.images.length === 0) setCurrentMetadata(null);
                 }
               }
             } catch (e) {
               showToast(`Failed to move search results: ${e}`, 'error');
             }
          }}
          images={images} currentIndex={currentIndex} batchRange={batchRange}
          setCurrentIndex={setCurrentIndex} reloadTimestamp={reloadTimestamp}
          onImageContextMenu={openImageMenu}
          className="h-full"
          style={
            viewMode === 'Peaking' ? { width: `${dragWidth ?? sidebarWidth}px`, maxWidth: '80%' }
            // Capped by the window too, so a width saved on a wider screen can't squeeze the viewer out.
            : { width: `${dragWidth ?? (viewMode === 'Batch' ? batchSidebarWidth : singleSidebarWidth)}px`, maxWidth: `max(${SIDEBAR_MIN}px, calc(100% - ${VIEWER_RESERVED}px))` }
          }
        />

        {/* Resizable divider; each view keeps its own width */}
        <div
          onMouseDown={handleMouseDown}
          onDoubleClick={viewMode === 'Peaking' ? undefined
            : () => (viewMode === 'Batch' ? setBatchSidebarWidth : setSingleSidebarWidth)(DEFAULT_SIDEBAR_WIDTH)}
          role="separator"
          aria-orientation="vertical"
          aria-label="Resize sidebar"
          title={viewMode === 'Peaking' ? 'Drag to resize the grid' : 'Drag to resize the sidebar · double-click to reset'}
          className={`w-1.5 h-full cursor-col-resize hover:bg-blue-600/50 active:bg-blue-600 transition-colors z-50 shrink-0 border-x border-black/20 ${dragWidth != null ? 'bg-blue-600' : 'bg-transparent'}`}
        />

        <section className="flex-1 flex flex-col bg-solid-canvas overflow-hidden relative group">
          {isComparing ? (
            <ErrorBoundary name="Compare" inline onClose={() => setBatchSubMode('grid')}>
              <CompareView reloadTimestamp={reloadTimestamp} onImageContextMenu={openImageMenu} />
            </ErrorBoundary>
          ) : images.length > 0 && images[currentIndex] ? (
            <div className="relative w-full h-full flex items-center justify-center p-0 overflow-hidden group">
              <ZoomPanViewer 
                images={images} 
                currentIndex={currentIndex} 
                reloadTimestamp={reloadTimestamp}
                batchMode={batchMode}
                batchRange={batchRange}
                batchMap={batchMap}
                setCurrentIndex={setCurrentIndex}
                onBatchCrop={handleOpenBatchCrop}
                onImageContextMenu={openImageMenu}
                className="animate-image-change"
              />
              
              {viewMode !== 'Batch' && (
                <>
                    <div className="absolute top-6 right-6 flex flex-col gap-2 z-50 opacity-0 group-hover:opacity-100 transition-opacity duration-300">
                        <button onClick={() => {
                            if (!currentMetadata?.prompt) {
                                showToast("This image has no recorded prompt to refine", "info");
                                return;
                            }
                            const tags = splitPromptTags(currentMetadata.prompt);
                            const counts: Record<string, number> = {};
                            tags.forEach((t: string) => counts[t] = 1);
                            setViewerTagCounts(counts); setShowViewerRefiner(true);
                        }}
                        title="Refine tags — exclude this image's tags from Workshop runs"
                        aria-label="Refine tags"
                        className="p-3 bg-solid-panel/80 backdrop-blur-md border border-white/10 rounded-2xl hover:bg-blue-600/20 hover:border-blue-500/50 hover:text-blue-400 transition-all shadow-2xl"><Filter className="w-5 h-5" /></button>
                    </div>

                    <button onClick={prevImage} title={`Previous (${shortcuts.prev})`} aria-label="Previous image" className="absolute left-6 z-30 p-4 rounded-2xl bg-solid-panel/80 text-white opacity-0 group-hover:opacity-100 transition-all hover:bg-blue-600 shadow-2xl backdrop-blur-xl"><ChevronLeft className="w-8 h-8" /></button>
                    <button onClick={nextImage} title={`Next (${shortcuts.next})`} aria-label="Next image" className="absolute right-6 z-30 p-4 rounded-2xl bg-solid-panel/80 text-white opacity-0 group-hover:opacity-100 transition-all hover:bg-blue-600 shadow-2xl backdrop-blur-xl"><ChevronRight className="w-8 h-8" /></button>
                    <div className="absolute bottom-8 left-1/2 -translate-x-1/2 z-30 bg-solid-panel/90 px-6 py-2 rounded-full text-[11px] font-bold border border-white/10 backdrop-blur-2xl shadow-2xl flex items-center gap-4"><span className="opacity-50">{images[currentIndex].name}</span><div className="w-px h-3 bg-white/10" /><span className="text-blue-400">{(images[currentIndex].size / 1024 / 1024).toFixed(2)} MB</span></div>
                  </>
                )}
              </div>
          ) : (
            <div className="flex-1 flex flex-col items-center justify-center opacity-10">
              <ImageIcon className="w-48 h-48 animate-pulse" />
              <p className="text-sm font-black uppercase tracking-[0.5em]">System Ready</p>
            </div>
          )}
        </section>

        {viewMode !== 'Peaking' && (
          <ErrorBoundary name="Inspector" inline inlineClassName="w-80 shrink-0 border-l border-white/5 bg-solid-panel">
            <Inspector
              currentMetadata={currentMetadata} showToast={showToast}
              onSimilaritySearch={handleSimilaritySearch}
              onClearSimilaritySearch={handleClearSimilaritySearch}
            />
          </ErrorBoundary>
        )}
      </main>

      <ErrorBoundary name="Settings" onClose={() => setShowSettings(false)}>
        <SettingsModal
          show={showSettings} onClose={() => setShowSettings(false)}
          shortcuts={shortcuts} setShortcuts={setShortcuts}
          folderPath={folderPath} sortMethod={sortMethod} recursive={recursive}
          setImages={setImages} showToast={showToast}
        />
      </ErrorBoundary>

      <ImageContextMenu menu={imageMenu} onClose={() => setImageMenu(null)} showToast={showToast} />
      <NasMoveDialog showToast={showToast} />
      <OpenFolderDialog onOpen={loadFolder} />

      <AppFooter folderPath={folderPath} images={images} currentIndex={currentIndex} />


      {showWildcards && (
        <ErrorBoundary name="Workshop" onClose={() => setShowWildcards(false)}>
          <WildcardTools onClose={() => setShowWildcards(false)} images={images} currentIndex={currentIndex} batchRange={batchRange} />
        </ErrorBoundary>
      )}

      {showTagClassifier && (
        <ErrorBoundary name="Tag Taxonomy" onClose={() => setShowTagClassifier(false)}>
          <TagClassifier onClose={() => setShowTagClassifier(false)} initialData="" />
        </ErrorBoundary>
      )}
      {showToolkit && (
        <ErrorBoundary name="Toolkit" onClose={() => setShowToolkit(false)}>
          <ToolkitPanel onClose={() => setShowToolkit(false)} />
        </ErrorBoundary>
      )}

      {showViewerRefiner && (
        <ErrorBoundary name="Refine Tags" onClose={() => setShowViewerRefiner(false)}>
          <TagRefiner
              tagCounts={viewerTagCounts} filter={workshopFilter}
              onClose={() => setShowViewerRefiner(false)}
              onApply={async (excluded) => {
                  setWorkshopFilter({...workshopFilter, exact_match: excluded});
                  setShowViewerRefiner(false);
                  try {
                      await api.writeFilterFile('default_exact_exclusion.txt', excluded.join(', '));
                      showToast(`Saved ${excluded.length} exclusions`, 'success');
                  } catch (e: any) { showToast(`Save failed: ${e}`, 'error'); }
              }}
          />
        </ErrorBoundary>
      )}

      {showDebug && (
        <ErrorBoundary name="Debugger" onClose={() => setShowDebug(false)}>
          <DebugPanel folderPath={folderPath} onClose={() => setShowDebug(false)} />
        </ErrorBoundary>
      )}

      {/* The crop works on the image it was opened for: a folder update while it is open can
          move the cursor, and the boxes drawn for one image used to be cut out of another. */}
      {showBatchCrop && cropTarget && (
        <ErrorBoundary name="Batch Crop" onClose={() => setShowBatchCrop(false)}>
          <BatchCropModule
            src={assetSrc(cropTarget.path)}
            fileName={cropTarget.name}
            onClose={() => setShowBatchCrop(false)}
            onSave={async (rects, fillColor) => {
              try {
                showToast(`Processing ${rects.length} crops...`, 'info');
                const paths = await api.processBatchCrop(
                  cropTarget.path,
                  rects.map(r => ({ x: r.x, y: r.y, width: r.width, height: r.height })),
                  fillColor as [number, number, number] | null
                );
                setShowBatchCrop(false); showToast(`Saved ${paths.length} crops`, "success");
              } catch (e: any) { showToast(e.toString(), "error"); }
            }}
          />
        </ErrorBoundary>
      )}
    </div>
  );
}

export default App;
