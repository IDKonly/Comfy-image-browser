import { api, type AppSettings, type DeepPartial } from "./index";
import {
  useAppStore,
  DEFAULT_NSFW_TAGS,
  DEFAULT_SHORTCUTS,
  type AppState,
  type BatchSubMode,
  type FolderPosition,
  type SortMethod,
  type ViewMode,
} from "../store/useAppStore";
import { withFilterDefaults } from "../store/slices/workshopSlice";

const WRITE_DELAY_MS = 300;

const LEGACY_KEYS = [
  "comfy-image-browser-storage",
  "cv_nas_folder",
  "cv_nas_delete_local",
  ".settings.json:subsets",
  ".settings.json:wordGroups",
  ".settings.json:registers",
  ".settings.json:last_preset",
  "recent_crop_grids",
  "recent_crop_ratios",
] as const;

export const isTauriEnv = (): boolean =>
  typeof window !== "undefined" && Boolean((window as any).__TAURI_INTERNALS__);

/**
 * Gather legacy WebView2 `localStorage` entries once for Rust's `migrate_frontend_settings`
 * command. Reads non-destructively and ignores storage access errors.
 */
export function collectLegacyFrontendPayload(): Record<string, unknown> {
  const payload: Record<string, unknown> = {};
  if (typeof localStorage === "undefined") return payload;
  try {
    for (const key of LEGACY_KEYS) {
      const val = localStorage.getItem(key);
      if (val !== null) payload[key] = val;
    }
    for (let i = 0; i < localStorage.length; i++) {
      const key = localStorage.key(i);
      if (key && key.startsWith("browser_preset:")) {
        const val = localStorage.getItem(key);
        if (val !== null) payload[key] = val;
      }
    }
  } catch {
    // Storage access blocked (e.g., restricted context) — fall back to empty payload.
  }
  return payload;
}

type PersistedSnapshot = {
  folderPath: string | null;
  recentFolders: string[];
  favoriteFolders: string[];
  folderPositions: Record<string, FolderPosition>;
  currentIndex: number;
  shortcuts: AppState["shortcuts"];
  viewMode: ViewMode;
  batchMode: boolean;
  batchSubMode: BatchSubMode;
  compareFollow: boolean;
  recursive: boolean;
  sortMethod: SortMethod;
  imageCacheSize: number;
  sidebarWidth: number;
  peakingColumns: number;
  singleSidebarWidth: number;
  singleColumns: number;
  batchSidebarWidth: number;
  batchColumns: number;
  graphMetadataFallback: boolean;
  mobileServerSettings: AppState["mobileServerSettings"];
  workshopFilter: AppState["workshopFilter"];
  workshopFilterSavedAt: number;
  similaritySearchNumTags: number;
  searchAuthFolders: boolean;
};

const snapshotFromState = (s: AppState): PersistedSnapshot => ({
  folderPath: s.folderPath,
  recentFolders: s.recentFolders,
  favoriteFolders: s.favoriteFolders,
  folderPositions: s.folderPositions,
  currentIndex: s.currentIndex,
  shortcuts: s.shortcuts,
  viewMode: s.viewMode,
  batchMode: s.batchMode,
  batchSubMode: s.batchSubMode,
  compareFollow: s.compareFollow,
  recursive: s.recursive,
  sortMethod: s.sortMethod,
  imageCacheSize: s.imageCacheSize,
  sidebarWidth: s.sidebarWidth,
  peakingColumns: s.peakingColumns,
  singleSidebarWidth: s.singleSidebarWidth,
  singleColumns: s.singleColumns,
  batchSidebarWidth: s.batchSidebarWidth,
  batchColumns: s.batchColumns,
  graphMetadataFallback: s.graphMetadataFallback,
  mobileServerSettings: s.mobileServerSettings,
  workshopFilter: s.workshopFilter,
  workshopFilterSavedAt: s.workshopFilterSavedAt,
  similaritySearchNumTags: s.similaritySearchNumTags,
  searchAuthFolders: s.searchAuthFolders,
});

const PERSISTED_KEYS = [
  "folderPath",
  "recentFolders",
  "favoriteFolders",
  "folderPositions",
  "currentIndex",
  "shortcuts",
  "viewMode",
  "batchMode",
  "batchSubMode",
  "compareFollow",
  "recursive",
  "sortMethod",
  "imageCacheSize",
  "sidebarWidth",
  "peakingColumns",
  "singleSidebarWidth",
  "singleColumns",
  "batchSidebarWidth",
  "batchColumns",
  "graphMetadataFallback",
  "mobileServerSettings",
  "workshopFilter",
  "workshopFilterSavedAt",
  "similaritySearchNumTags",
  "searchAuthFolders",
] as const satisfies readonly (keyof PersistedSnapshot)[];

function hydrateStoreFromSettings(s: AppSettings): void {
  const vm = s.viewer?.viewMode;
  const viewMode: ViewMode = vm === "Batch" || vm === "Peaking" ? vm : "Single";
  const batchSubMode: BatchSubMode = s.viewer?.batchSubMode === "compare" ? "compare" : "grid";
  const sm = s.viewer?.sortMethod;
  const sortMethod: SortMethod =
    sm === "Newest" || sm === "Oldest" || sm === "NameDesc" ? sm : "NameAsc";

  const ms = s.mobileServer;
  const wf = s.workshop?.filter ? withFilterDefaults(s.workshop.filter) : withFilterDefaults(undefined);

  useAppStore.setState({
    folderPath: s.session?.folderPath ?? null,
    recentFolders: s.session?.recentFolders ?? [],
    favoriteFolders: s.session?.favoriteFolders ?? [],
    folderPositions: s.session?.folderPositions ?? {},
    currentIndex: s.session?.currentIndex ?? 0,
    shortcuts: { ...DEFAULT_SHORTCUTS, ...(s.viewer?.shortcuts ?? {}) },
    viewMode,
    batchMode: viewMode === "Batch" || Boolean(s.viewer?.batchMode),
    batchSubMode,
    compareFollow: Boolean(s.viewer?.compareFollow),
    recursive: Boolean(s.viewer?.recursive),
    sortMethod,
    imageCacheSize: s.viewer?.imageCacheSize ?? 5,
    sidebarWidth: s.viewer?.sidebarWidth ?? 288,
    peakingColumns: s.viewer?.peakingColumns ?? 4,
    singleSidebarWidth: s.viewer?.singleSidebarWidth ?? 288,
    singleColumns: s.viewer?.singleColumns ?? 2,
    batchSidebarWidth: s.viewer?.batchSidebarWidth ?? 288,
    batchColumns: s.viewer?.batchColumns ?? 2,
    graphMetadataFallback: s.viewer?.graphMetadataFallback ?? true,
    mobileServerSettings: {
      enabled: Boolean(ms?.enabled),
      port: ms?.port ?? 4882,
      localOnly: ms?.localOnly ?? true,
      authorizedFolders: ms?.authorizedFolders ?? [],
      nsfwTags: ms?.nsfwTags ?? DEFAULT_NSFW_TAGS,
      ...(ms?.shareRecentFolders !== undefined ? { shareRecentFolders: ms.shareRecentFolders } : {}),
    },
    workshopFilter: wf,
    workshopFilterSavedAt: s.workshop?.filterSavedAt ?? 0,
    similaritySearchNumTags: s.workshop?.similaritySearchNumTags ?? 2,
    searchAuthFolders: Boolean(s.workshop?.searchAuthFolders),
  });
}

let initPromise: Promise<AppSettings | null> | null = null;
let hydrated = false;
let stopSyncFn: (() => void) | null = null;
let flushSyncFn: (() => Promise<void>) | null = null;

export const isUnifiedSettingsHydrated = (): boolean => hydrated;

const setHydratedFlag = (val: boolean) => {
  hydrated = val;
  if (typeof window !== "undefined") {
    (window as any).__COMFYVIEW_SETTINGS_HYDRATED__ = val;
  }
};

function startSettingsSync(): () => void {
  let lastSynced = snapshotFromState(useAppStore.getState());
  let timer: ReturnType<typeof setTimeout> | undefined;
  let pending = false;

  const commitDiff = async () => {
    const cur = snapshotFromState(useAppStore.getState());
    const prev = lastSynced;
    lastSynced = cur;

    const sessionPatch: NonNullable<DeepPartial<AppSettings>["session"]> = {};
    if (cur.folderPath !== prev.folderPath) sessionPatch.folderPath = cur.folderPath;
    if (cur.recentFolders !== prev.recentFolders) sessionPatch.recentFolders = cur.recentFolders;
    if (cur.favoriteFolders !== prev.favoriteFolders) sessionPatch.favoriteFolders = cur.favoriteFolders;
    if (cur.folderPositions !== prev.folderPositions) sessionPatch.folderPositions = cur.folderPositions;
    if (cur.currentIndex !== prev.currentIndex) sessionPatch.currentIndex = cur.currentIndex;

    const viewerPatch: NonNullable<DeepPartial<AppSettings>["viewer"]> = {};
    if (cur.shortcuts !== prev.shortcuts) viewerPatch.shortcuts = cur.shortcuts;
    if (cur.viewMode !== prev.viewMode) viewerPatch.viewMode = cur.viewMode;
    if (cur.batchMode !== prev.batchMode) viewerPatch.batchMode = cur.batchMode;
    if (cur.batchSubMode !== prev.batchSubMode) viewerPatch.batchSubMode = cur.batchSubMode;
    if (cur.compareFollow !== prev.compareFollow) viewerPatch.compareFollow = cur.compareFollow;
    if (cur.recursive !== prev.recursive) viewerPatch.recursive = cur.recursive;
    if (cur.sortMethod !== prev.sortMethod) viewerPatch.sortMethod = cur.sortMethod;
    if (cur.imageCacheSize !== prev.imageCacheSize) viewerPatch.imageCacheSize = cur.imageCacheSize;
    if (cur.sidebarWidth !== prev.sidebarWidth) viewerPatch.sidebarWidth = cur.sidebarWidth;
    if (cur.peakingColumns !== prev.peakingColumns) viewerPatch.peakingColumns = cur.peakingColumns;
    if (cur.singleSidebarWidth !== prev.singleSidebarWidth) viewerPatch.singleSidebarWidth = cur.singleSidebarWidth;
    if (cur.singleColumns !== prev.singleColumns) viewerPatch.singleColumns = cur.singleColumns;
    if (cur.batchSidebarWidth !== prev.batchSidebarWidth) viewerPatch.batchSidebarWidth = cur.batchSidebarWidth;
    if (cur.batchColumns !== prev.batchColumns) viewerPatch.batchColumns = cur.batchColumns;
    if (cur.graphMetadataFallback !== prev.graphMetadataFallback) {
      viewerPatch.graphMetadataFallback = cur.graphMetadataFallback;
    }

    const workshopPatch: NonNullable<DeepPartial<AppSettings>["workshop"]> = {};
    if (cur.workshopFilter !== prev.workshopFilter) workshopPatch.filter = cur.workshopFilter;
    if (cur.workshopFilterSavedAt !== prev.workshopFilterSavedAt) {
      workshopPatch.filterSavedAt = cur.workshopFilterSavedAt;
    }
    if (cur.similaritySearchNumTags !== prev.similaritySearchNumTags) {
      workshopPatch.similaritySearchNumTags = cur.similaritySearchNumTags;
    }
    if (cur.searchAuthFolders !== prev.searchAuthFolders) {
      workshopPatch.searchAuthFolders = cur.searchAuthFolders;
    }

    const patch: DeepPartial<AppSettings> = {};
    if (Object.keys(sessionPatch).length > 0) patch.session = sessionPatch;
    if (Object.keys(viewerPatch).length > 0) patch.viewer = viewerPatch;
    if (cur.mobileServerSettings !== prev.mobileServerSettings) {
      patch.mobileServer = cur.mobileServerSettings;
    }
    if (Object.keys(workshopPatch).length > 0) patch.workshop = workshopPatch;

    if (Object.keys(patch).length === 0) return;

    const folderPositionsDeleted =
      cur.folderPositions !== prev.folderPositions &&
      Object.keys(prev.folderPositions).some(k => !(k in cur.folderPositions));

    try {
      if (folderPositionsDeleted && typeof api?.updateSettings === "function" && typeof api?.getSettings === "function") {
        const current = await api.getSettings();
        if (current) {
          const updated: AppSettings = {
            ...current,
            session: {
              ...current.session,
              ...sessionPatch,
              folderPositions: cur.folderPositions,
            },
            viewer: {
              ...current.viewer,
              ...viewerPatch,
              shortcuts: cur.shortcuts,
            },
            mobileServer: patch.mobileServer ? cur.mobileServerSettings : current.mobileServer,
            workshop: {
              ...current.workshop,
              ...workshopPatch,
              filter: cur.workshopFilter,
            },
          };
          await api.updateSettings(updated);
          return;
        }
      }
      if (typeof api?.patchSettings === "function") {
        await api.patchSettings(patch);
      }
    } catch (e) {
      console.warn("[settings] failed to persist unified settings:", e);
    }
  };

  const flush = async () => {
    if (!pending) return;
    if (timer !== undefined) {
      clearTimeout(timer);
      timer = undefined;
    }
    pending = false;
    await commitDiff();
  };
  flushSyncFn = flush;

  const unsubscribe = useAppStore.subscribe((state, prev) => {
    const changed = PERSISTED_KEYS.some(k => state[k] !== prev[k]);
    if (!changed) return;
    if (timer !== undefined) clearTimeout(timer);
    pending = true;
    timer = setTimeout(() => {
      timer = undefined;
      pending = false;
      void commitDiff();
    }, WRITE_DELAY_MS);
  });

  const onPageHide = () => {
    void flush();
  };
  if (typeof window !== "undefined") {
    window.addEventListener("pagehide", onPageHide);
  }

  return () => {
    if (typeof window !== "undefined") {
      window.removeEventListener("pagehide", onPageHide);
    }
    void flush();
    unsubscribe();
    flushSyncFn = null;
  };
}

/**
 * Hydrate the Zustand store from Rust-owned `settings.json`, running the 1-time
 * `localStorage` auto-migration if `migratedSources.frontendLocalstorageV1` is false,
 * and start debounced store -> `settings.json` persistence.
 */
export function initUnifiedSettings(): Promise<AppSettings | null> {
  if (initPromise) return initPromise;
  initPromise = (async () => {
    if (typeof api?.getSettings !== "function") {
      setHydratedFlag(true);
      return null;
    }
    try {
      let s = await api.getSettings();
      if (!s) {
        setHydratedFlag(true);
        return null;
      }
      if (!s.migratedSources?.frontendLocalstorageV1 && typeof api?.migrateFrontendSettings === "function") {
        const payload = collectLegacyFrontendPayload();
        s = await api.migrateFrontendSettings(payload);
      }
      hydrateStoreFromSettings(s);
      setHydratedFlag(true);
      if (!stopSyncFn) {
        stopSyncFn = startSettingsSync();
      }
      return s;
    } catch (e) {
      console.warn("[settings] failed to initialize unified settings:", e);
      setHydratedFlag(true);
      return null;
    }
  })();
  return initPromise;
}

export async function flushUnifiedSettingsSync(): Promise<void> {
  if (flushSyncFn) await flushSyncFn();
}

export function resetUnifiedSettingsForTests(): void {
  stopSyncFn?.();
  stopSyncFn = null;
  flushSyncFn = null;
  initPromise = null;
  setHydratedFlag(false);
}
