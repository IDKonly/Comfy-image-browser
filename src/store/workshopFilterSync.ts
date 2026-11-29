import { settingsStore } from '../api/settings';
import { useAppStore } from './useAppStore';
import { withFilterDefaults } from './slices/workshopSlice';
import type { FilterState } from './types';

const FILTER_KEY = 'workshop_filter';
const SAVED_AT_KEY = 'workshop_filter_saved_at';
const WRITE_DELAY_MS = 300;

/**
 * The Workshop filter has one owner: the app store's `workshopFilter`, which every tool and the
 * similarity search read, and which is in place as soon as the app starts. `.settings.json` keeps
 * a copy of it, written here whenever it changes, by whoever changed it.
 *
 * There used to be two owners. The Workshop loaded the file's copy over the store each time it
 * opened, and only the Workshop wrote the file — so exclusions added from the viewer's Refine
 * button (store only) were silently put back the next time the Workshop opened.
 *
 * The file's copy is taken only when it is newer than the store's: a store emptied by a cleared
 * WebView profile comes back from it, instead of the file being overwritten with defaults.
 *
 * Returns a function that stops the copying.
 */
export const startWorkshopFilterSync = async (): Promise<() => void> => {
  try {
    const stored = await settingsStore.get<FilterState>(FILTER_KEY);
    const storedAt = (await settingsStore.get<number>(SAVED_AT_KEY)) ?? 0;
    const { workshopFilterSavedAt } = useAppStore.getState();
    if (stored && (workshopFilterSavedAt === 0 || storedAt > workshopFilterSavedAt)) {
      useAppStore.setState({
        workshopFilter: withFilterDefaults({ ...useAppStore.getState().workshopFilter, ...stored }),
        workshopFilterSavedAt: storedAt || Date.now(),
      });
    } else if (workshopFilterSavedAt > 0) {
      await writeCopy();
    }
  } catch (e) {
    console.warn('Workshop filter: could not read its saved copy', e);
  }

  let timer: ReturnType<typeof setTimeout> | undefined;
  let hasPendingWrite = false;
  const flush = () => {
    if (!hasPendingWrite) return;
    clearTimeout(timer);
    timer = undefined;
    hasPendingWrite = false;
    void writeCopy();
  };
  const unsubscribe = useAppStore.subscribe((state, prev) => {
    if (state.workshopFilter === prev.workshopFilter) return;
    clearTimeout(timer);
    hasPendingWrite = true;
    timer = setTimeout(() => {
      timer = undefined;
      hasPendingWrite = false;
      void writeCopy();
    }, WRITE_DELAY_MS);
  });
  const onPageHide = () => { flush(); };
  if (typeof window !== 'undefined') window.addEventListener('pagehide', onPageHide);
  return () => {
    if (typeof window !== 'undefined') window.removeEventListener('pagehide', onPageHide);
    flush();
    unsubscribe();
  };
};

const writeCopy = async () => {
  const { workshopFilter, workshopFilterSavedAt } = useAppStore.getState();
  try {
    await settingsStore.set(FILTER_KEY, workshopFilter);
    await settingsStore.set(SAVED_AT_KEY, workshopFilterSavedAt);
    await settingsStore.save();
  } catch (e) {
    console.warn('Workshop filter: could not save its copy', e);
  }
};

/** Whether a filter has ever been set here — in the store or in the file. */
export const hasSavedWorkshopFilter = async (): Promise<boolean> => {
  if (useAppStore.getState().workshopFilterSavedAt > 0) return true;
  try {
    return (await settingsStore.get<FilterState>(FILTER_KEY)) != null;
  } catch {
    return false;
  }
};
