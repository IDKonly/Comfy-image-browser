import { AppSliceCreator, DEFAULT_TAG_RULES, FilterState, WorkshopSlice } from '../types';

export const DEFAULT_WORKSHOP_FILTER: FilterState = {
  partial_match: [],
  exact_match: [],
  exceptions: [],
  max_words: 5,
  min_tags: 1,
  max_depth: 5,
  simple_mode: false,
  simple_exclusions: [],
  mix_mode: false,
  mix_depth: 2,
  mix_tandem_min_branches: 2,
  mix_tandem_ratio: 0.51,
  preserve_order: false,
  use_enhanced: false,
  ...DEFAULT_TAG_RULES,
  result_order: 'source',
  order_seed: 0,
};

/**
 * A filter with every field present. One stored before a field existed arrives without it — the
 * persist middleware merges shallowly, so a stored filter replaces the default outright — and the
 * Workshop's controls read the newer fields as arrays.
 */
export const withFilterDefaults = (filter: Partial<FilterState> | null | undefined): FilterState => ({
  ...DEFAULT_WORKSHOP_FILTER,
  ...(filter ?? {}),
});

export const createWorkshopSlice: AppSliceCreator<WorkshopSlice> = (set) => ({
  workshopTargetPaths: [],
  similaritySearchActive: false,
  similaritySearchNumTags: 2,
  similaritySearchTags: [],
  searchAuthFolders: false,
  workshopFilter: DEFAULT_WORKSHOP_FILTER,
  workshopFilterSavedAt: 0,

  setWorkshopFilter: (workshopFilter) => set({ workshopFilter, workshopFilterSavedAt: Date.now() }),
  setWorkshopTargetPaths: (workshopTargetPaths) => set({ workshopTargetPaths }),
  setSimilaritySearchActive: (similaritySearchActive) => set({ similaritySearchActive }),
  setSimilaritySearchNumTags: (similaritySearchNumTags) => set({ similaritySearchNumTags }),
  setSimilaritySearchTags: (similaritySearchTags) => set({ similaritySearchTags }),
  setSearchAuthFolders: (searchAuthFolders) => set({ searchAuthFolders }),
});
