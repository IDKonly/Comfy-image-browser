import { useCallback, useEffect, useRef } from 'react';
import { api } from '../api';
import { useAppStore } from '../store/useAppStore';

/**
 * The batch map: for every image, the range of its batch (neighbours sharing its prompt). Kept up
 * to date as the listing changes; `updateBatchMap` rebuilds it now, `triggerBatchMapUpdate` at most
 * once a second (or now, when `immediate`).
 */
export const useBatchMap = (images: any[], batchMode: boolean) => {
  const setBatchMap = useAppStore(s => s.setBatchMap);

  // 배치 지도 업데이트 (프롬프트 기반 그룹화)
  //
  // Batches are runs of neighbours that share a prompt, so all this needs per image is which
  // prompt it has — a number from `get_batch_keys`, kept per path+mtime. Only images without one
  // are asked about: a new image costs one lookup instead of every prompt in the folder, which
  // for 30k images was ~18MB per change. `refreshUnknown` re-asks the ones still at 0 (no prompt
  // indexed yet), for when the indexer has written more.
  const batchKeys = useRef(new Map<string, number>());
  const BATCH_KEYS_MAX = 150_000;
  const batchMapSeq = useRef(0);
  const updateBatchMap = useCallback(async (currentImages: any[], refreshUnknown = false) => {
    const seq = ++batchMapSeq.current;
    if (currentImages.length === 0) {
        setBatchMap({});
        return;
    }
    try {
        const keys = batchKeys.current;
        const keyOf = (img: any) => `${img.path}|${img.mtime}`;
        const ask: any[] = [];
        for (const img of currentImages) {
            const k = keys.get(keyOf(img));
            if (k === undefined || (refreshUnknown && k === 0)) ask.push(img);
        }
        if (ask.length) {
            const got = await api.getBatchKeys(ask.map((img: any) => img.path));
            ask.forEach((img, i) => keys.set(keyOf(img), got[i] ?? 0));
            // Bounded: over the cap, only the current listing's keys are kept (other folders'
            // and superseded mtimes would otherwise stay for the whole session).
            if (keys.size > BATCH_KEYS_MAX) {
                const keep = new Set(currentImages.map(keyOf));
                for (const k of keys.keys()) if (!keep.has(k)) keys.delete(k);
            }
        }
        if (seq !== batchMapSeq.current) return;   // a newer listing is already on its way

        // 동일 프롬프트를 가진 '연속된' 이미지를 묶음 (프롬프트가 없는 이미지는 개별로 취급)
        const newMap: Record<number, [number, number]> = {};
        let i = 0;
        while (i < currentImages.length) {
            const start = i;
            const key = keys.get(keyOf(currentImages[i])) ?? 0;
            let end = i;
            if (key !== 0) {
                while (end + 1 < currentImages.length && (keys.get(keyOf(currentImages[end + 1])) ?? 0) === key) end++;
            }
            for (let k = start; k <= end; k++) newMap[k] = [start, end];
            i = end + 1;
        }
        setBatchMap(newMap);
    } catch (e) { console.error("Batch map failed", e); }
  }, [setBatchMap]);

  // 이미지 목록 변경 시 자동 배치 지도 갱신
  const lastMapUpdate = useRef(0);
  const mapUpdateTimer = useRef<number | null>(null);

  const triggerBatchMapUpdate = useCallback((currentImages: any[], immediate = false, refreshUnknown = false) => {
    if (immediate) {
        if (mapUpdateTimer.current) clearTimeout(mapUpdateTimer.current);
        updateBatchMap(currentImages, refreshUnknown);
        lastMapUpdate.current = Date.now();
        return;
    }

    const now = Date.now();
    if (now - lastMapUpdate.current > 1000) {
        if (mapUpdateTimer.current) clearTimeout(mapUpdateTimer.current);
        updateBatchMap(currentImages, refreshUnknown);
        lastMapUpdate.current = now;
    } else {
        if (mapUpdateTimer.current) clearTimeout(mapUpdateTimer.current);
        mapUpdateTimer.current = window.setTimeout(() => {
            updateBatchMap(currentImages, refreshUnknown);
            lastMapUpdate.current = Date.now();
        }, 500);
    }
  }, [updateBatchMap]);

  useEffect(() => {
    triggerBatchMapUpdate(images, true);
  }, [images, batchMode, triggerBatchMapUpdate]);

  return { updateBatchMap, triggerBatchMapUpdate };
};
