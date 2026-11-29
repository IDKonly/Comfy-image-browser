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

  it('tauriMock aligns Workshop defaults, un-gates MOCK_N === 0 commands, and mocks api/index & api/v3 commands', async () => {
    // Capture the mock IPC callback installed when __TAURI_INTERNALS__ is absent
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

      // Aligned Workshop defaults
      expect(call('plugin:store|get', { path: '.settings.json', key: 'workshop_max_words' })).toEqual([5, true]);
      expect(call('plugin:store|get', { path: '.settings.json', key: 'workshop_min_tags' })).toEqual([1, true]);
      expect(call('plugin:store|get', { path: '.settings.json', key: 'workshop_max_depth' })).toEqual([5, true]);

      // Un-gated when MOCK_N === 0
      expect(call('get_thumbnail', { path: 'E:\\a\\img.png' })).toBe('E:/a/img.png');
      expect(call('get_image_dimensions', { paths: ['E:/a/img.png'] })).toEqual([[0, 0]]);
      expect(call('get_batch_keys', { paths: ['E:/a/img.png'] })).toEqual([0]);
      expect(call('get_prompts_map_by_paths', { paths: ['E:/a/img.png'] })).toEqual({ 'E:/a/img.png': null });

      // Previously-null commands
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
