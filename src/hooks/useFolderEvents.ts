import { useCallback, useEffect, useRef } from 'react';
import type { MutableRefObject } from 'react';
import { listen } from '@tauri-apps/api/event';
import { useShallow } from 'zustand/react/shallow';
import { api, listingChecksum, toBackendPath } from '../api';
import type { FolderDelta } from '../api';
import { useAppStore } from '../store/useAppStore';
import { folderKey } from '../store/slices/sessionSlice';
import type { ImageInfo } from '../store/types';

const normPath = (p: string) => p.replace(/\\/g, '/').toLowerCase();

/**
 * Show `path`'s metadata in the Inspector, if it is still the image on screen when it arrives.
 *
 * The lookup runs off the main thread now, so answers can come back out of order while the user
 * steps quickly through a folder; a late one must not put another image's prompt on this one.
 */
export const showMetadataOf = (path: string) =>
  api.getMetadata(path)
    .then(m => {
      const s = useAppStore.getState();
      const cur = s.images[s.currentIndex]?.path;
      if (cur && normPath(cur) === normPath(path)) s.setCurrentMetadata(m);
    })
    .catch((e) => {
      console.warn('Failed to fetch metadata for', path, e);
    });

type ShowToast = (message: string, type?: 'success' | 'error' | 'info') => void;

/**
 * The backend's events about the open folder: indexing progress (and the auto pipeline when a scan
 * finishes), a new listing or a delta to the current one, and metadata newly written to the index.
 * Listeners are registered once and read the store and the refs live.
 */
export const useFolderEvents = ({ isOperating, isSearchingRef, handleSearchRef, triggerBatchMapUpdate, showToast }: {
  /** A file operation is running: its own moves arrive as events and must not reload the list. */
  isOperating: MutableRefObject<boolean>;
  /** A search is showing: a change re-runs the search instead of showing the folder. */
  isSearchingRef: MutableRefObject<boolean>;
  handleSearchRef: MutableRefObject<(...args: any[]) => any>;
  triggerBatchMapUpdate: (images: any[], immediate?: boolean, refreshUnknown?: boolean) => void;
  showToast: ShowToast;
}) => {
  const { setIndexProgress, setImages, setCurrentIndex } = useAppStore(useShallow(s => ({
    setIndexProgress: s.setIndexProgress, setImages: s.setImages, setCurrentIndex: s.setCurrentIndex,
  })));

  const prevIsIndexing = useRef(false);
  const pendingRefreshRef = useRef(false);

  /** Show a new listing of the open folder, staying on the image being viewed if it is still there. */
  const applyFolderListing = useCallback((newImages: ImageInfo[], initialIndex: number) => {
    const state = useAppStore.getState();
    const currentImages = state.images;
    const currentIdx = state.currentIndex;

    let targetIndex = initialIndex;
    if (currentImages.length > 0 && currentIdx !== undefined && currentImages[currentIdx]) {
      const currentKey = normPath(currentImages[currentIdx].path);
      const newIndex = newImages.findIndex((img: any) => normPath(img.path) === currentKey);
      if (newIndex !== -1) {
        targetIndex = newIndex;
        const prevMeta = state.currentMetadata;

        // 현재 이미지가 유지된다면 metadata를 초기화하지 않고 목록만 업데이트
        setImages(newImages);
        if (targetIndex !== currentIdx) {
          useAppStore.setState({ currentIndex: targetIndex, currentMetadata: prevMeta });
        }
        return;
      }
    }

    // 이미지가 바뀌었거나 찾을 수 없는 경우에만 전체 갱신
    setImages(newImages);
    setCurrentIndex(targetIndex);
  }, [setImages, setCurrentIndex]);

  const flushPendingFolderEvents = useCallback(async () => {
    if (!pendingRefreshRef.current) return;
    pendingRefreshRef.current = false;
    const state = useAppStore.getState();
    if (state.similaritySearchActive) return;
    if (isSearchingRef.current) {
      try {
        await handleSearchRef.current();
      } catch (e) {
        console.warn('[flushPendingFolderEvents] search refresh failed', e);
      }
      return;
    }
    if (!state.folderPath) return;
    try {
      const result = await api.scanDirectory(state.folderPath, state.sortMethod, state.recursive);
      applyFolderListing(result.images, result.initial_index);
    } catch (e) {
      console.warn('[flushPendingFolderEvents] rescan failed', e);
    }
  }, [applyFolderListing, isSearchingRef, handleSearchRef]);

  useEffect(() => {
    const unlistenProgress = listen('index-progress', async (event: any) => {
      const payload = event.payload;
      const wasIndexing = prevIsIndexing.current;
      prevIsIndexing.current = payload.is_indexing;
      setIndexProgress(payload);

      // Mode B: auto-run batch pipeline when scan transitions from running → complete
      if (wasIndexing && !payload.is_indexing) {
        try {
          const settings = typeof api?.getSettings === 'function' ? await api.getSettings() : null;
          const pipelineCfg = settings?.pipeline;
          if (pipelineCfg?.autoRunOnScan && pipelineCfg.sourceFolder && pipelineCfg.outputFolder) {
            const state = useAppStore.getState();
            showToast('Auto Pipeline: starting...', 'info');
            api.runWorkshopBatch({
              sourceFolder: toBackendPath(pipelineCfg.sourceFolder),
              outputFolder: toBackendPath(pipelineCfg.outputFolder),
              recursive: pipelineCfg.recursive,
              presetName: pipelineCfg.presetName,
              preset: null,
              prompts: null,
              workshopThreshold: pipelineCfg.workshopThreshold,
              workshopFilter: state.workshopFilter,
              removeDuplicates: pipelineCfg.removeDuplicates,
              separationMode: pipelineCfg.separationMode,
              nsfwTags: state.mobileServerSettings.nsfwTags,
              saveRaw: pipelineCfg.saveRaw,
              datePrefix: pipelineCfg.datePrefix,
            })
              .then(r => showToast(`Auto Pipeline: ${r.savedFiles.length} file(s) saved`, 'success'))
              .catch(e => showToast(`Auto Pipeline failed: ${e?.message ?? e}`, 'error'));
          }
        } catch {}
      }
    });

    const unlistenUpdate = listen('folder-updated', async (event: any) => {
      if (isOperating.current) {
        pendingRefreshRef.current = true;
        return;
      }

      const payload = event.payload as any;
      const state = useAppStore.getState();
      if (state.similaritySearchActive) return; // Do not overwrite similarity search results

      const sameFolder = !!state.folderPath && !!payload.folder && folderKey(payload.folder) === folderKey(state.folderPath);
      if (sameFolder || state.recursive) {
        // [Differential Update] 이미지 목록이 실제로 변경되었는지 확인
        const isSameCount = payload.images.length === state.images.length;
        // Size matters as much as mtime here: mtime has second resolution, so a file the
        // generator finishes writing within the same second it created looks unchanged, and
        // dropping that update would leave the viewer on the half-written version.
        const isSameContent = isSameCount && payload.images.every((img: any, idx: number) =>
          img.path === state.images[idx].path
          && img.mtime === state.images[idx].mtime
          && img.size === state.images[idx].size
        );

        if (isSameContent) return;

        if (isSearchingRef.current) {
          await handleSearchRef.current();
        } else {
          applyFolderListing(payload.images, payload.initial_index !== undefined ? payload.initial_index : 0);
        }
      }
    });

    // Most watcher events arrive as a delta (scanner.rs `FolderDelta`): applied to the list the
    // page already has and checked against the listing it should produce. A list that has drifted
    // from the watcher's — it was mid-operation, say — comes out different, and the folder is
    // rescanned instead.
    const unlistenDelta = listen('folder-delta', async (event: any) => {
      if (isOperating.current) {
        pendingRefreshRef.current = true;
        return;
      }
      const d = event.payload as FolderDelta;
      const state = useAppStore.getState();
      if (state.similaritySearchActive) return;
      const sameFolder = !!state.folderPath && !!d.folder && folderKey(d.folder) === folderKey(state.folderPath);
      if (!(sameFolder || state.recursive)) return;
      if (isSearchingRef.current) {
        await handleSearchRef.current();
        return;
      }
      const gone = new Set(d.removed.map(normPath));
      const next = gone.size ? state.images.filter(img => !gone.has(normPath(img.path))) : state.images.slice();
      for (const [idx, info] of d.added) next.splice(Math.min(idx, next.length), 0, info);
      if (next.length === d.total && listingChecksum(next) === d.checksum) {
        applyFolderListing(next, 0);
        return;
      }
      console.warn("[folder-delta] listing out of step with the watcher; rescanning");
      if (!state.folderPath) return;
      try {
        const result = await api.scanDirectory(state.folderPath, state.sortMethod, state.recursive);
        applyFolderListing(result.images, result.initial_index);
      } catch (e) {
        console.warn('[folder-delta] rescan failed', e);
      }
    });

    const unlistenChunk = listen('metadata-chunk-updated', () => {
      // When a chunk of metadata is saved to DB, re-fetch metadata for the CURRENT image
      // just in case it was part of that chunk and is currently missing details.
      const state = useAppStore.getState();
      if (state.images.length > 0 && state.currentIndex !== undefined) {
        const currentImg = state.images[state.currentIndex];
        if (currentImg && !state.currentMetadata?.prompt) showMetadataOf(currentImg.path);
      }

      // [Batch Mode Fix] Re-calculate batch map as more prompts become available in DB
      if (state.batchMode || state.viewMode === 'Peaking') {
        triggerBatchMapUpdate(state.images, false, true);
      }
    });

    return () => {
      unlistenProgress.then(f => f());
      unlistenUpdate.then(f => f());
      unlistenDelta.then(f => f());
      unlistenChunk.then(f => f());
    };
  }, [setIndexProgress, applyFolderListing, triggerBatchMapUpdate, showToast, isOperating, isSearchingRef, handleSearchRef]);

  return flushPendingFolderEvents;
};
