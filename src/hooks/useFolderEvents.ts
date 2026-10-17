import { useEffect, useRef } from 'react';
import type { MutableRefObject } from 'react';
import { listen } from '@tauri-apps/api/event';
import { useShallow } from 'zustand/react/shallow';
import { api, listingChecksum } from '../api';
import type { FolderDelta } from '../api';
import { settingsStore } from '../api/settings';
import { runWildcardPipeline } from '../api/wildcardPipeline';
import { useAppStore } from '../store/useAppStore';
import { DEFAULT_PIPELINE_SETTINGS } from '../store/types';
import type { ImageInfo, WildcardPipelineSettings } from '../store/types';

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
      if (s.images[s.currentIndex]?.path === path) s.setCurrentMetadata(m);
    })
    .catch(() => {});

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

  useEffect(() => {
    const unlistenProgress = listen('index-progress', async (event: any) => {
      const payload = event.payload;
      const wasIndexing = prevIsIndexing.current;
      prevIsIndexing.current = payload.is_indexing;
      setIndexProgress(payload);

      // Mode B: auto-run pipeline when scan transitions from running → complete
      if (wasIndexing && !payload.is_indexing) {
        try {
          const pipelineCfg = await settingsStore.get<WildcardPipelineSettings>('pipeline_settings');
          if (pipelineCfg?.autoRunOnScan && pipelineCfg.sourceFolder && pipelineCfg.outputFolder) {
            const state = useAppStore.getState();
            showToast('Auto Pipeline: starting...', 'info');
            runWildcardPipeline(
              {
                ...DEFAULT_PIPELINE_SETTINGS,
                ...pipelineCfg,
                workshopFilter: state.workshopFilter,
                nsfwTags: state.mobileServerSettings.nsfwTags,
              },
              () => {}
            )
              .then(r => showToast(`Auto Pipeline: ${r.savedFiles.length} file(s) saved`, 'success'))
              .catch(e => showToast(`Auto Pipeline failed: ${e?.message ?? e}`, 'error'));
          }
        } catch {}
      }
    });
    /** Show a new listing of the open folder, staying on the image being viewed if it is still there. */
    const applyFolderListing = (newImages: ImageInfo[], initialIndex: number) => {
      const state = useAppStore.getState();
      const currentImages = state.images;
      const currentIdx = state.currentIndex;

      let targetIndex = initialIndex;
      if (currentImages.length > 0 && currentIdx !== undefined && currentImages[currentIdx]) {
          const currentPath = currentImages[currentIdx].path;
          const newIndex = newImages.findIndex((img: any) => img.path === currentPath);
          if (newIndex !== -1) {
              targetIndex = newIndex;

              // 현재 이미지가 유지된다면 metadata를 초기화하지 않고 목록만 업데이트
              setImages(newImages);
              // store의 setCurrentIndex 호출 시 currentMetadata가 null로 초기화되는 것을 방지하기 위해
              // 직접 currentIndex 상태만 업데이트하거나, 혹은 path가 같으면 인덱스만 조용히 갱신
              if (targetIndex !== currentIdx) {
                  setCurrentIndex(targetIndex);
              }
              return;
          }
      }

      // 이미지가 바뀌었거나 찾을 수 없는 경우에만 전체 갱신
      setImages(newImages);
      setCurrentIndex(targetIndex);
    };

    const unlistenUpdate = listen('folder-updated', async (event: any) => {
      if (isOperating.current) return;
      
      const payload = event.payload as any;
      const state = useAppStore.getState();
      if (state.similaritySearchActive) return; // Do not overwrite similarity search results
      
      if (payload.folder === state.folderPath || state.recursive) {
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
      if (isOperating.current) return;
      const d = event.payload as FolderDelta;
      const state = useAppStore.getState();
      if (state.similaritySearchActive) return;
      if (!(d.folder === state.folderPath || state.recursive)) return;
      if (isSearchingRef.current) {
          await handleSearchRef.current();
          return;
      }
      const gone = new Set(d.removed);
      const next = gone.size ? state.images.filter(img => !gone.has(img.path)) : state.images.slice();
      for (const [idx, info] of d.added) next.splice(Math.min(idx, next.length), 0, info);
      if (next.length === d.total && listingChecksum(next) === d.checksum) {
          applyFolderListing(next, 0);
          return;
      }
      console.warn("[folder-delta] listing out of step with the watcher; rescanning");
      if (!state.folderPath) return;
      const result = await api.scanDirectory(state.folderPath, state.sortMethod, state.recursive);
      applyFolderListing(result.images, result.initial_index);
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
        if (state.batchMode) {
            triggerBatchMapUpdate(state.images, false, true);
        }
    });

    return () => { 
        unlistenProgress.then(f => f()); 
        unlistenUpdate.then(f => f());
        unlistenDelta.then(f => f());
        unlistenChunk.then(f => f());
    };
  }, [setIndexProgress, setImages, setCurrentIndex, triggerBatchMapUpdate, showToast]);
};
