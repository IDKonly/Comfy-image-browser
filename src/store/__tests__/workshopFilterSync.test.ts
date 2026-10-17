import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

// `.settings.json`, in memory.
const file = vi.hoisted(() => ({ data: {} as Record<string, unknown> }));
vi.mock('../../api/settings', () => ({
  settingsStore: {
    get: async (key: string) => file.data[key],
    set: async (key: string, value: unknown) => { file.data[key] = value; },
    save: async () => {},
  },
}));

const STORAGE_KEY = 'comfy-image-browser-storage';

/** A fresh store (and sync module) over whatever localStorage holds now. */
const load = async () => {
  vi.resetModules();
  const { useAppStore } = await import('../useAppStore');
  const sync = await import('../workshopFilterSync');
  return { useAppStore, ...sync };
};

beforeEach(() => {
  localStorage.clear();
  file.data = {};
});

afterEach(() => {
  vi.useRealTimers();
});

describe('workshop filter sync', () => {
  /** The reported bug: Refine in the viewer, then open the Workshop — the exclusions were gone. */
  it('keeps what the viewer changed over an older copy in the settings file', async () => {
    const { useAppStore, startWorkshopFilterSync } = await load();
    const s = useAppStore.getState();
    s.setWorkshopFilter({ ...s.workshopFilter, exact_match: ['old'] });
    file.data.workshop_filter = { ...s.workshopFilter, exact_match: ['old'] };
    file.data.workshop_filter_saved_at = useAppStore.getState().workshopFilterSavedAt;
    // The viewer's Refine writes only the store.
    useAppStore.getState().setWorkshopFilter({ ...useAppStore.getState().workshopFilter, exact_match: ['old', 'from viewer'] });

    const stop = await startWorkshopFilterSync();
    expect(useAppStore.getState().workshopFilter.exact_match).toEqual(['old', 'from viewer']);
    expect((file.data.workshop_filter as any).exact_match).toEqual(['old', 'from viewer']);
    stop();
  });

  it('copies every later change to the settings file, whoever makes it', async () => {
    vi.useFakeTimers();
    const { useAppStore, startWorkshopFilterSync } = await load();
    const stop = await startWorkshopFilterSync();
    useAppStore.getState().setWorkshopFilter({ ...useAppStore.getState().workshopFilter, exact_match: ['a'] });
    useAppStore.getState().setWorkshopFilter({ ...useAppStore.getState().workshopFilter, exact_match: ['a', 'b'] });
    await vi.advanceTimersByTimeAsync(400);
    expect((file.data.workshop_filter as any).exact_match).toEqual(['a', 'b']);
    expect(file.data.workshop_filter_saved_at).toBe(useAppStore.getState().workshopFilterSavedAt);
    stop();
  });

  it('restores the filter from the settings file when the store lost it', async () => {
    const { useAppStore, startWorkshopFilterSync, hasSavedWorkshopFilter } = await load();
    expect(useAppStore.getState().workshopFilterSavedAt).toBe(0);
    file.data.workshop_filter = { exact_match: ['kept in the file'], max_words: 7 };
    expect(await hasSavedWorkshopFilter()).toBe(true);

    const stop = await startWorkshopFilterSync();
    const f = useAppStore.getState().workshopFilter;
    expect(f.exact_match).toEqual(['kept in the file']);
    expect(f.max_words).toBe(7);
    // Fields the stored copy predates are filled in, not left undefined.
    expect(f.drop_categories).toBeInstanceOf(Array);
    expect(useAppStore.getState().workshopFilterSavedAt).toBeGreaterThan(0);
    stop();
  });

  it('takes the settings file when it is the newer copy', async () => {
    const { useAppStore, startWorkshopFilterSync } = await load();
    useAppStore.getState().setWorkshopFilter({ ...useAppStore.getState().workshopFilter, exact_match: ['store'] });
    file.data.workshop_filter = { ...useAppStore.getState().workshopFilter, exact_match: ['file'] };
    file.data.workshop_filter_saved_at = useAppStore.getState().workshopFilterSavedAt + 1000;

    const stop = await startWorkshopFilterSync();
    expect(useAppStore.getState().workshopFilter.exact_match).toEqual(['file']);
    stop();
  });

  it('a fresh install has no saved filter, so the Workshop starts from the default lists', async () => {
    const { hasSavedWorkshopFilter } = await load();
    expect(await hasSavedWorkshopFilter()).toBe(false);
  });
});

describe('store migration v9', () => {
  it('marks a filter kept before the change time existed as set, and fills its new fields', async () => {
    localStorage.setItem(STORAGE_KEY, JSON.stringify({
      state: { workshopFilter: { exact_match: ['x'], partial_match: [], exceptions: [], max_words: 3 } },
      version: 8,
    }));
    const { useAppStore } = await load();
    const s = useAppStore.getState();
    expect(s.workshopFilter.exact_match).toEqual(['x']);
    expect(s.workshopFilter.max_words).toBe(3);
    expect(s.workshopFilter.mix_depth).toBe(2);
    expect(s.workshopFilterSavedAt).toBe(1);
  });
});
