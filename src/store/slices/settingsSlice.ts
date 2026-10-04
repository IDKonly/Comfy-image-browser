import { AppSliceCreator, SettingsSlice, DEFAULT_SHORTCUTS, DEFAULT_NSFW_TAGS, DEFAULT_SIDEBAR_WIDTH } from '../types';

const clampColumns = (columns: number) => Math.min(12, Math.max(1, Math.round(columns)));

export const createSettingsSlice: AppSliceCreator<SettingsSlice> = (set) => ({
  shortcuts: DEFAULT_SHORTCUTS,
  recursive: false,
  sortMethod: 'NameAsc',
  imageCacheSize: 5,
  sidebarWidth: 288,
  peakingColumns: 4,
  // What the Single and Batch views showed before either could be changed.
  singleSidebarWidth: DEFAULT_SIDEBAR_WIDTH,
  singleColumns: 2,
  batchSidebarWidth: DEFAULT_SIDEBAR_WIDTH,
  batchColumns: 2,
  graphMetadataFallback: true,
  twitterSettings: {
    template: "{hashtags}\n\n{phrases}\n\n#AIArt #StableDiffusion #ComfyUI",
    phrasesToPick: ["1girl", "masterpiece", "solo", "ultra detailed"],
    autoCopyImage: true,
    apiKey: "",
    apiSecret: "",
    accessToken: "",
    accessSecret: "",
  },
  mobileServerSettings: {
    enabled: false,
    port: 4882,
    localOnly: true,
    authorizedFolders: [],
    nsfwTags: DEFAULT_NSFW_TAGS,
  },

  setShortcuts: (shortcuts) => set({ shortcuts }),
  setTwitterSettings: (twitterSettings) => set({ twitterSettings }),
  setMobileServerSettings: (mobileServerSettings) => set({
    mobileServerSettings: {
      ...mobileServerSettings,
      authorizedFolders: mobileServerSettings.authorizedFolders || [],
      nsfwTags: mobileServerSettings.nsfwTags || DEFAULT_NSFW_TAGS,
    }
  }),
  setRecursive: (recursive) => set({ recursive }),
  setSortMethod: (sortMethod) => set({ sortMethod }),
  setImageCacheSize: (imageCacheSize) => set({ imageCacheSize }),
  setSidebarWidth: (sidebarWidth) => set({ sidebarWidth }),
  setPeakingColumns: (peakingColumns) => set({ peakingColumns }),
  setSingleSidebarWidth: (width) => set({ singleSidebarWidth: Math.round(width) }),
  setSingleColumns: (columns) => set({ singleColumns: clampColumns(columns) }),
  setBatchSidebarWidth: (width) => set({ batchSidebarWidth: Math.round(width) }),
  setBatchColumns: (columns) => set({ batchColumns: clampColumns(columns) }),
  setGraphMetadataFallback: (graphMetadataFallback) => set({ graphMetadataFallback }),
});
