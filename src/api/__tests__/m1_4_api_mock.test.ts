import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { invoke, convertFileSrc } from '@tauri-apps/api/core';
import { api, assetSrc } from '../index';

describe('M1.4 api/index.ts & tauriMock.ts fixes', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(invoke).mockResolvedValue({ converted: [], skipped: [], errors: [] } as any);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('assetSrc uses & when url already contains ? and ? otherwise', () => {
    expect(assetSrc('C:/imgs/a.png', 42)).toBe('asset://C:\\imgs\\a.png?t=42');

    vi.mocked(convertFileSrc).mockReturnValueOnce('/test/sample.png?mock=1');
    expect(assetSrc('C:/imgs/mock_1.png', 99)).toBe('/test/sample.png?mock=1&t=99');
  });

  it('api.convertToWebp and api.convertToPng normalize paths and send camelCase arguments', async () => {
    await api.convertToWebp(['E:\\a\\1.png', 'E:/a/2.png'], 90, true, false);
    expect(invoke).toHaveBeenCalledWith('convert_to_webp', {
      paths: ['E:/a/1.png', 'E:/a/2.png'],
      quality: 90,
      lossless: true,
      deleteOriginal: false,
    });

    await api.convertToPng(['E:\\a\\1.webp'], true);
    expect(invoke).toHaveBeenCalledWith('convert_to_png', {
      paths: ['E:/a/1.webp'],
      deleteOriginal: true,
    });
  });

  it('tauriMock aligns unified settings, WorkshopBatch, computeReach, MoveBatchResult, MobileServerStatus & v3 commands', async () => {
    vi.resetModules();
    const origInternals = (window as any).__TAURI_INTERNALS__;
    delete (window as any).__TAURI_INTERNALS__;
    let handler: ((cmd: string, args?: any) => any) | null = null;
    vi.doMock('@tauri-apps/api/mocks', () => ({
      mockIPC: (fn: any) => { handler = fn; },
      mockWindows: vi.fn(),
      mockConvertFileSrc: vi.fn(),
    }));

    try {
      await import('../tauriMock');
      expect(handler).not.toBeNull();
      const call = (cmd: string, args: any = {}) => handler!(cmd, args);

      // Unified settings.json mocks
      const initialSettings = call('get_settings');
      expect(initialSettings.version).toBe(1);
      expect(initialSettings.workshop.filter.max_words).toBe(5);
      expect(initialSettings.workshop.filter.min_tags).toBe(1);
      expect(initialSettings.workshop.filter.max_depth).toBe(5);
      expect(initialSettings.migratedSources.frontendLocalstorageV1).toBe(false);

      const patched = call('patch_settings', { patch: { workshop: { threshold: 0.75 } } });
      expect(patched.workshop.threshold).toBe(0.75);
      expect(call('get_settings').workshop.threshold).toBe(0.75);

      const migrated = call('migrate_frontend_settings', { payload: {} });
      expect(migrated.migratedSources.frontendLocalstorageV1).toBe(true);

      // Workshop batch & computeReach
      expect(call('run_workshop_batch')).toEqual({
        totalLines: 0, cleanedLines: 0, savedFiles: [], laneCounts: null, registerCounts: null,
      });
      expect(call('compute_reach', { uniqueTags: ['hair', 'long hair', 'smile'] })).toEqual({
        hair: 2,
        'long hair': 1,
        smile: 1,
      });

      // MoveBatchResult & MobileServerStatus
      expect(call('delete_to_trash', { paths: ['E:/a/1.png'] })).toEqual({
        moved: [{ from: 'E:/a/1.png', to: 'E:/a/1.png' }],
        failed: [],
      });
      expect(call('move_to_keep', { paths: ['E:/a/2.png'] })).toEqual({
        moved: [{ from: 'E:/a/2.png', to: 'E:/a/2.png' }],
        failed: [],
      });
      expect(call('move_files_to_folder', { paths: ['E:/a/3.png'], folderName: 'sub' })).toEqual({
        moved: [{ from: 'E:/a/3.png', to: 'E:/a/3.png' }],
        failed: [],
      });
      expect(call('update_mobile_server', { settings: { enabled: true, port: 4882, localOnly: true } })).toEqual({
        running: true,
        boundPort: 4882,
        localOnly: true,
        url: null,
        lastError: null,
      });

      // Un-gated when MOCK_N === 0
      expect(call('get_thumbnail', { path: 'E:\\a\\img.png' })).toBe('E:/a/img.png');
      expect(call('get_image_dimensions', { paths: ['E:/a/img.png'] })).toEqual([[0, 0]]);
      expect(call('get_batch_keys', { paths: ['E:/a/img.png'] })).toEqual([0]);
      expect(call('get_prompts_map_by_paths', { paths: ['E:/a/img.png'] })).toEqual({ 'E:/a/img.png': null });

      // Existing commands
      expect(call('convert_to_webp', { paths: ['E:/a/1.png'] })).toEqual({
        converted: ['E:/a/1.webp'], skipped: [], errors: [],
      });
      expect(call('convert_to_png', { paths: ['E:/a/1.webp'] })).toEqual({
        converted: ['E:/a/1.png'], skipped: [], errors: [],
      });
      expect(call('search_advanced_images')).toEqual([]);
      expect(call('search_similar_images')).toEqual({ images: [], matched_tags: [] });
      expect(call('get_metadata')).toMatchObject({ prompt: null, raw: '' });
      expect(call('get_workflow_summary')).toEqual({ available: false, source: '', nodes: [] });
      expect(call('pair_images_by_prompt')).toMatchObject({ pairs: [], matched: 0 });
      expect(call('get_filter_options')).toEqual({ models: [], samplers: [] });
      expect(call('get_db_status')).toMatchObject({ total_images: 0, folder_images: 0 });
      expect(call('get_logs')).toBe('');
      expect(call('process_batch_crop')).toEqual([]);
      expect(call('read_filter_file')).toBe('');
      expect(call('get_tag_counts')).toEqual({});
      expect(call('compare_tags')).toEqual([]);
      expect(call('classify_nsfw_lines', { lines: ['a'] })).toEqual([false]);
      expect(call('classify_registers_command', { lines: ['a'] })).toEqual([0]);
      expect(call('auto_classify')).toEqual({ total_moved: 0, folder_summary: {} });
      expect(call('classify_nsfw')).toEqual({ moved: 0, scanned: 0 });
      expect(call('nas_load_config')).toEqual({ url: '', token: '', localRoot: '', remoteRoot: '' });
      expect(call('nas_roots')).toEqual([]);
      expect(call('nas_subfolders')).toEqual([]);
      expect(call('nas_move')).toEqual({ moved: [], failed: [] });
      expect(call('get_local_ip')).toBe('127.0.0.1');

      // v3 commands
      expect(call('v3_produce')).toEqual([]);
      expect(call('v3_cancel')).toBeNull();
      expect(call('v3_unload_vram')).toEqual({ unloaded: true });
      expect(call('v3_retrain_status')).toMatchObject({ folders: [], snapshots: [] });
      expect(call('v3_mark_sorted_folder', { folder: 'E:/a', done: true })).toEqual({ path: 'E:/a', done: true });
      expect(call('v3_retrain_run')).toMatchObject({ status: 'rejected' });
      expect(call('v3_retrain_rollback', { snapshot: 's1' })).toMatchObject({ restored: 's1' });
      expect(call('v3_comfy_status')).toMatchObject({ reachable: false });
      expect(call('v3_comfy_send', { prompts: ['1girl'] })).toMatchObject({ queued: 0, total: 1 });
    } finally {
      vi.doUnmock('@tauri-apps/api/mocks');
      (window as any).__TAURI_INTERNALS__ = origInternals;
    }
  });
});
