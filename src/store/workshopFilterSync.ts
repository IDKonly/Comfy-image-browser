import { api } from '../api';
import { useAppStore } from './useAppStore';
import { withFilterDefaults } from './slices/workshopSlice';

const WRITE_DELAY_MS = 300;

/**
 * The Workshop filter has one owner: the app store's `workshopFilter`, which every tool and the
 * similarity search read, and which is in place as soon as the app starts. Rust `settings.json`
 * (`workshop.filter` / `workshop.filterSavedAt`) keeps the persisted copy, updated whenever it
 * changes.
 */
export const startWorkshopFilterSync = async (): Promise<() => void> => {
  try {
    const s = await api.getSettings();
    const stored = s?.workshop?.filter;
    const storedAt = s?.workshop?.filterSavedAt ?? 0;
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
    await api.patchSettings({
      workshop: {
        filter: workshopFilter,
        filterSavedAt: workshopFilterSavedAt,
      },
    });
  } catch (e) {
    console.warn('Workshop filter: could not save its copy', e);
  }
};

/** Whether a filter has ever been set here — in the store or in `settings.json`. */
export const hasSavedWorkshopFilter = async (): Promise<boolean> => {
  if (useAppStore.getState().workshopFilterSavedAt > 0) return true;
  try {
    const s = await api.getSettings();
    if (!s?.workshop) return false;
    if (s.workshop.filterSavedAt > 0) return true;
    const f = s.workshop.filter;
    return Boolean(
      f &&
      (f.exact_match?.length || f.partial_match?.length || f.exceptions?.length || f.simple_exclusions?.length)
    );
  } catch {
    return false;
  }
};
