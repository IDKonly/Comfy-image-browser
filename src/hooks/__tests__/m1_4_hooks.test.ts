import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ImageInfo, ImageMetadata } from '../../store/types';

const mockState = vi.hoisted(() => ({
  listeners: new Map<string, (event: { payload: any }) => void>(),
  scanDirectory: vi.fn(),
  getMetadata: vi.fn(),
  getSettings: vi.fn(),
  runWorkshopBatch: vi.fn(),
  updateMobileServer: vi.fn(),
  setGraphMetadataFallback: vi.fn(),
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, cb: (event: { payload: any }) => void) => {
    mockState.listeners.set(name, cb);
    return () => {
      mockState.listeners.delete(name);
    };
  }),
}));

vi.mock('../../api', () => ({
  toBackendPath: (p: string) => p.replace(/\\/g, '/'),
  api: {
    scanDirectory: (...args: any[]) => mockState.scanDirectory(...args),
    getMetadata: (...args: any[]) => mockState.getMetadata(...args),
    getSettings: (...args: any[]) => mockState.getSettings(...args),
    runWorkshopBatch: (...args: any[]) => mockState.runWorkshopBatch(...args),
    updateMobileServer: (...args: any[]) => mockState.updateMobileServer(...args),
    setGraphMetadataFallback: (...args: any[]) => mockState.setGraphMetadataFallback(...args),
  },
  listingChecksum: () => 'mismatch',
}));

import { useAppStore } from '../../store/useAppStore';
import { showMetadataOf, useFolderEvents } from '../useFolderEvents';
import { useCompareSync } from '../useCompareSync';
import { useSidebarResize } from '../useSidebarResize';

const img = (path: string, mtime = 1): ImageInfo => ({
  path,
  name: path.split(/[\\/]/).pop() || path,
  mtime,
  size: 10,
});

const meta = (prompt: string): ImageMetadata => ({
  prompt,
  enhanced_prompt: null,
  negative_prompt: null,
  steps: null,
  sampler: null,
  cfg: null,
  seed: null,
  model: null,
  raw: '',
});

describe('M1.4 hooks hotfixes', () => {
  beforeEach(() => {
    localStorage.clear();
    mockState.listeners.clear();
    mockState.scanDirectory.mockReset();
    mockState.getMetadata.mockReset();
    mockState.getSettings.mockReset();
    mockState.runWorkshopBatch.mockReset();
    useAppStore.setState(useAppStore.getInitialState(), true);
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('showMetadataOf matches normalized paths and logs warning on error', async () => {
    const m = meta('sunset');
    mockState.getMetadata.mockResolvedValueOnce(m);
    useAppStore.setState({ images: [img('C:\\Out\\a.png')], currentIndex: 0, currentMetadata: null });

    await showMetadataOf('c:/out/A.png');
    expect(useAppStore.getState().currentMetadata).toEqual(m);

    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
    mockState.getMetadata.mockRejectedValueOnce(new Error('disk err'));
    await showMetadataOf('c:/out/A.png');
    expect(warnSpy).toHaveBeenCalled();
  });

  it('useFolderEvents queues updates during isOperating, flushes on demand preserving metadata on index shift, and triggers Peaking batch updates', async () => {
    const isOperating = { current: true };
    const isSearchingRef = { current: false };
    const handleSearchRef = { current: vi.fn() };
    const triggerBatchMapUpdate = vi.fn();
    const showToast = vi.fn();

    const m = meta('keep metadata');
    useAppStore.setState({
      folderPath: 'C:\\Out\\',
      images: [img('C:/Out/1.png'), img('C:/Out/2.png')],
      currentIndex: 0,
      currentMetadata: m,
      viewMode: 'Peaking',
      batchMode: false,
    });

    const { result } = renderHook(() =>
      useFolderEvents({ isOperating, isSearchingRef, handleSearchRef, triggerBatchMapUpdate, showToast })
    );
    await act(async () => { await Promise.resolve(); });

    // Folder update while operating sets pending refresh instead of applying immediately
    await act(async () => {
      await mockState.listeners.get('folder-updated')?.({
        payload: {
          folder: 'c:/out',
          images: [img('C:/Out/0.png'), img('C:/Out/1.png'), img('C:/Out/2.png')],
          initial_index: 0,
        },
      });
    });
    expect(useAppStore.getState().images).toHaveLength(2);

    // Flush applies rescan and preserves currentMetadata when 1.png shifted from 0 -> 1
    mockState.scanDirectory.mockResolvedValueOnce({
      folder: 'C:/Out',
      images: [img('C:/Out/0.png'), img('c:\\out\\1.png'), img('C:/Out/2.png')],
      initial_index: 0,
    });
    isOperating.current = false;
    await act(async () => {
      await result.current();
    });
    expect(useAppStore.getState().images).toHaveLength(3);
    expect(useAppStore.getState().currentIndex).toBe(1);
    expect(useAppStore.getState().currentMetadata).toEqual(m);

    // metadata-chunk-updated triggers triggerBatchMapUpdate in Peaking viewMode
    await act(async () => {
      mockState.listeners.get('metadata-chunk-updated')?.({ payload: {} });
    });
    expect(triggerBatchMapUpdate).toHaveBeenCalledTimes(1);
  });

  it('useCompareSync skips redundant setCompareSlot when slot 0 already matches by normalized path', () => {
    const spy = vi.fn();
    useAppStore.setState({
      compareFollow: true,
      compareSlots: ['C:\\Out\\A.png', null],
      setCompareSlot: spy as any,
    });

    renderHook(() =>
      useCompareSync({
        isComparing: true,
        images: [img('c:/out/a.png')],
        currentIndex: 0,
        batchMap: {},
      })
    );

    expect(spy).not.toHaveBeenCalled();
  });

  it('useSidebarResize ignores non-left clicks, clamps Peaking width cleanly, and stops drag on window blur', () => {
    const origWidth = window.innerWidth;
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: 100 });
    useAppStore.setState({ viewMode: 'Peaking', sidebarWidth: 250 });

    const rafSpy = vi.spyOn(window, 'requestAnimationFrame').mockImplementation((cb: FrameRequestCallback) => {
      cb(0);
      return 1;
    });

    const { result } = renderHook(() => useSidebarResize());

    // Right click ignored
    act(() => {
      result.current.handleMouseDown({ button: 2, preventDefault: vi.fn() } as any);
    });
    act(() => {
      window.dispatchEvent(new MouseEvent('mousemove', { clientX: 400 }));
    });
    expect(result.current.dragWidth).toBeNull();

    // Left click starts drag; Peaking clamps with innerWidth*0.8 < 100 -> stays >= 100
    act(() => {
      result.current.handleMouseDown({ button: 0, preventDefault: vi.fn() } as any);
    });
    act(() => {
      window.dispatchEvent(new MouseEvent('mousemove', { clientX: 400 }));
    });
    expect(result.current.dragWidth).toBe(100);

    // Blur ends drag and persists width
    act(() => {
      window.dispatchEvent(new Event('blur'));
    });
    expect(result.current.dragWidth).toBeNull();
    expect(useAppStore.getState().sidebarWidth).toBe(100);

    rafSpy.mockRestore();
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: origWidth });
  });

  it('useFolderEvents triggers api.runWorkshopBatch on index completion when pipeline.autoRunOnScan is enabled', async () => {
    const isOperating = { current: false };
    const isSearchingRef = { current: false };
    const handleSearchRef = { current: vi.fn() };
    const triggerBatchMapUpdate = vi.fn();
    const showToast = vi.fn();

    mockState.getSettings.mockResolvedValueOnce({
      pipeline: {
        sourceFolder: 'C:\\src',
        outputFolder: 'C:\\out',
        recursive: true,
        presetName: 'default',
        workshopThreshold: 0.6,
        autoRunOnScan: true,
        removeDuplicates: true,
        separationMode: 'all',
        datePrefix: true,
        saveRaw: false,
      },
    });
    mockState.runWorkshopBatch.mockResolvedValueOnce({
      totalLines: 10,
      cleanedLines: 8,
      savedFiles: ['C:/out/261130_all_Tags.txt'],
    });

    renderHook(() =>
      useFolderEvents({ isOperating, isSearchingRef, handleSearchRef, triggerBatchMapUpdate, showToast })
    );
    await act(async () => { await Promise.resolve(); });

    await act(async () => {
      await mockState.listeners.get('index-progress')?.({ payload: { total: 10, current: 5, is_indexing: true } });
      await mockState.listeners.get('index-progress')?.({ payload: { total: 10, current: 10, is_indexing: false } });
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(mockState.runWorkshopBatch).toHaveBeenCalledWith(
      expect.objectContaining({
        sourceFolder: 'C:/src',
        outputFolder: 'C:/out',
        recursive: true,
        workshopThreshold: 0.6,
      }),
    );
  });
});
