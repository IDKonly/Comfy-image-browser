import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { DEFAULT_NSFW_TAGS, DEFAULT_SHORTCUTS } from '../../store/types';
import { DEFAULT_WORKSHOP_FILTER } from '../../store/slices/workshopSlice';
import type { AppSettings } from '../index';

const mocks = vi.hoisted(() => ({
  getSettings: vi.fn(),
  updateSettings: vi.fn(),
  patchSettings: vi.fn(),
  migrateFrontendSettings: vi.fn(),
}));

vi.mock('../index', async (importOriginal) => {
  const actual = await importOriginal<any>();
  return {
    ...actual,
    api: {
      ...actual.api,
      getSettings: (...args: any[]) => mocks.getSettings(...args),
      updateSettings: (...args: any[]) => mocks.updateSettings(...args),
      patchSettings: (...args: any[]) => mocks.patchSettings(...args),
      migrateFrontendSettings: (...args: any[]) => mocks.migrateFrontendSettings(...args),
    },
  };
});

const makeSettings = (overrides: Partial<AppSettings> = {}): AppSettings => ({
  version: 1,
  migratedSources: { backendLegacyV1: true, frontendLocalstorageV1: false },
  session: {
    folderPath: null,
    recentFolders: [],
    favoriteFolders: [],
    folderPositions: {},
    currentIndex: 0,
  },
  viewer: {
    shortcuts: { ...DEFAULT_SHORTCUTS },
    viewMode: 'Single',
    batchMode: false,
    batchSubMode: 'grid',
    compareFollow: false,
    recursive: false,
    sortMethod: 'NameAsc',
    imageCacheSize: 5,
    sidebarWidth: 288,
    peakingColumns: 4,
    singleSidebarWidth: 288,
    singleColumns: 2,
    batchSidebarWidth: 288,
    batchColumns: 2,
    graphMetadataFallback: true,
  },
  mobileServer: {
    enabled: false,
    port: 4882,
    localOnly: true,
    authorizedFolders: [],
    nsfwTags: [...DEFAULT_NSFW_TAGS],
  },
  nas: { url: '', localRoot: '', remoteRoot: '', lastFolder: '', deleteLocal: false },
  workshop: {
    filter: { ...DEFAULT_WORKSHOP_FILTER },
    filterSavedAt: 0,
    threshold: 0.5,
    recursive: false,
    similaritySearchNumTags: 2,
    searchAuthFolders: false,
  },
  classifier: { subsets: [], wordGroups: [], registers: [], lastPreset: '', tagFontSize: 12, presets: {} },
  pipeline: {
    sourceFolder: '',
    outputFolder: '',
    recursive: false,
    presetName: 'default',
    workshopThreshold: 0.5,
    autoRunOnScan: false,
    removeDuplicates: true,
    separationMode: 'all',
    datePrefix: true,
    saveRaw: false,
  },
  recombiner: {} as any,
  aiComposer: {} as any,
  batchCrop: { recentGrids: [], recentRatios: [] },
  ...overrides,
});

describe('Unified settings.json + 1-time localStorage auto-migration', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
  });

  afterEach(async () => {
    vi.useRealTimers();
    const { resetUnifiedSettingsForTests } = await import('../settings');
    resetUnifiedSettingsForTests();
  });

  it('collects legacy localStorage keys and runs migrateFrontendSettings once when frontendLocalstorageV1 is false', async () => {
    localStorage.setItem('comfy-image-browser-storage', JSON.stringify({ state: { folderPath: 'E:/art' }, version: 10 }));
    localStorage.setItem('cv_nas_folder', 'D:/nas/sub');
    localStorage.setItem('cv_nas_delete_local', '1');
    localStorage.setItem('.settings.json:subsets', JSON.stringify([{ id: 1, name: 'Chars', keywords: [], excludeKeywords: [] }]));
    localStorage.setItem('browser_preset:nsfw', '{"subsets":[]}');
    localStorage.setItem('recent_crop_grids', '[[2,2]]');

    const migrated = makeSettings({
      migratedSources: { backendLegacyV1: true, frontendLocalstorageV1: true },
      session: { folderPath: 'E:/art', recentFolders: ['E:/art'], favoriteFolders: [], folderPositions: {}, currentIndex: 0 },
    });
    mocks.getSettings.mockResolvedValueOnce(makeSettings({ migratedSources: { backendLegacyV1: true, frontendLocalstorageV1: false } }));
    mocks.migrateFrontendSettings.mockResolvedValueOnce(migrated);

    const { initUnifiedSettings, collectLegacyFrontendPayload, resetUnifiedSettingsForTests } = await import('../settings');
    resetUnifiedSettingsForTests();

    const payload = collectLegacyFrontendPayload();
    expect(payload['cv_nas_folder']).toBe('D:/nas/sub');
    expect(payload['browser_preset:nsfw']).toBe('{"subsets":[]}');
    expect(payload['recent_crop_grids']).toBe('[[2,2]]');

    const result = await initUnifiedSettings();
    expect(mocks.migrateFrontendSettings).toHaveBeenCalledTimes(1);
    expect(mocks.migrateFrontendSettings).toHaveBeenCalledWith(expect.objectContaining({
      cv_nas_folder: 'D:/nas/sub',
      'browser_preset:nsfw': '{"subsets":[]}',
    }));
    expect(result?.session.folderPath).toBe('E:/art');

    const { useAppStore } = await import('../../store/useAppStore');
    expect(useAppStore.getState().folderPath).toBe('E:/art');
  });

  it('skips migrateFrontendSettings when frontendLocalstorageV1 is already true (idempotent)', async () => {
    localStorage.setItem('cv_nas_folder', 'D:/stale');
    mocks.getSettings.mockResolvedValueOnce(makeSettings({
      migratedSources: { backendLegacyV1: true, frontendLocalstorageV1: true },
      session: { folderPath: 'E:/current', recentFolders: [], favoriteFolders: [], folderPositions: {}, currentIndex: 0 },
    }));

    const { initUnifiedSettings, resetUnifiedSettingsForTests } = await import('../settings');
    resetUnifiedSettingsForTests();

    await initUnifiedSettings();
    expect(mocks.migrateFrontendSettings).not.toHaveBeenCalled();

    const { useAppStore } = await import('../../store/useAppStore');
    expect(useAppStore.getState().folderPath).toBe('E:/current');
  });

  it('debounces patchSettings on store updates and calls updateSettings when folderPositions keys are evicted', async () => {
    vi.useFakeTimers();
    const initialPositions: Record<string, { path: string; index: number }> = {};
    for (let i = 0; i < 300; i++) {
      initialPositions[`e:/f${i}`] = { path: `e:/f${i}/a.png`, index: 0 };
    }
    const base = makeSettings({
      migratedSources: { backendLegacyV1: true, frontendLocalstorageV1: true },
      session: {
        folderPath: 'E:/f0',
        recentFolders: [],
        favoriteFolders: [],
        folderPositions: initialPositions,
        currentIndex: 0,
      },
    });
    mocks.getSettings.mockResolvedValue(base);
    mocks.patchSettings.mockResolvedValue(base);
    mocks.updateSettings.mockResolvedValue(base);

    const { initUnifiedSettings, resetUnifiedSettingsForTests } = await import('../settings');
    const { useAppStore } = await import('../../store/useAppStore');
    resetUnifiedSettingsForTests();
    await initUnifiedSettings();

    // Non-evicting change -> debounced patchSettings
    useAppStore.getState().setRecursive(true);
    await vi.advanceTimersByTimeAsync(350);
    expect(mocks.patchSettings).toHaveBeenCalledWith(expect.objectContaining({
      viewer: expect.objectContaining({ recursive: true }),
    }));

    // Evicting folderPositions (301st folder evicts oldest key e:/f0) -> updateSettings
    useAppStore.getState().rememberFolderPosition('E:/f300', { path: 'E:/f300/x.png', index: 1 });
    await vi.advanceTimersByTimeAsync(350);
    expect(mocks.updateSettings).toHaveBeenCalledWith(
      expect.objectContaining({
        session: expect.objectContaining({
          folderPositions: expect.not.objectContaining({ 'e:/f0': expect.anything() }),
        }),
      }),
    );
  });
});
