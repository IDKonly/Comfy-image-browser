import { create } from 'zustand';
import { persist, createJSONStorage } from 'zustand/middleware';
import { AppState, DEFAULT_SHORTCUTS, DEFAULT_NSFW_TAGS, DEFAULT_TAG_RULES } from './types';
import { createSessionSlice } from './slices/sessionSlice';
import { createNavigationSlice } from './slices/navigationSlice';
import { createSettingsSlice } from './slices/settingsSlice';
import { createWorkshopSlice, withFilterDefaults } from './slices/workshopSlice';

// Re-export domain/slice types so existing `import { ... } from "../store/useAppStore"`
// call sites keep working after the slice split.
export * from './types';

export const useAppStore = create<AppState>()(
  persist(
    (...a) => ({
      ...createSessionSlice(...a),
      ...createNavigationSlice(...a),
      ...createSettingsSlice(...a),
      ...createWorkshopSlice(...a),
    }),
    {
      name: 'comfy-image-browser-storage',
      version: 10,
      storage: createJSONStorage(() => ({
        getItem: (name) => localStorage.getItem(name),
        setItem: (name, value) => {
          if (
            typeof window !== 'undefined' &&
            (window as any).__TAURI_INTERNALS__ &&
            (window as any).__COMFYVIEW_SETTINGS_HYDRATED__
          ) {
            return;
          }
          localStorage.setItem(name, value);
        },
        removeItem: (name) => localStorage.removeItem(name),
      })),
      migrate: (persistedState: any, version: number) => {
        if (version < 1) {
          if (persistedState && persistedState.shortcuts) {
            persistedState.shortcuts = {
              ...DEFAULT_SHORTCUTS,
              ...persistedState.shortcuts
            };
          }
        }
        // Ensure mobileServerSettings has authorizedFolders
        if (persistedState && persistedState.mobileServerSettings) {
            if (!persistedState.mobileServerSettings.authorizedFolders) {
                persistedState.mobileServerSettings.authorizedFolders = [];
            }
        } else if (persistedState) {
            persistedState.mobileServerSettings = {
                enabled: false,
                port: 4882,
                localOnly: true,
                authorizedFolders: [],
            };
        }

        if (version < 2) {
          if (persistedState) {
            persistedState.viewMode = persistedState.batchMode ? 'Batch' : 'Single';
          }
        }

        if (version < 3 || version < 5) {
          if (persistedState && persistedState.shortcuts) {
            persistedState.shortcuts = {
              ...DEFAULT_SHORTCUTS,
              ...persistedState.shortcuts
            };
          }
        }

        if (version < 4) {
          if (persistedState) {
            persistedState.checkedIndices = [];
            persistedState.sidebarWidth = 288;
          }
        }

        // v6: seed NSFW keyword list for the new classify/SFW feature.
        if (version < 6) {
          if (persistedState && persistedState.mobileServerSettings && !persistedState.mobileServerSettings.nsfwTags) {
            persistedState.mobileServerSettings.nsfwTags = DEFAULT_NSFW_TAGS;
          }
        }

        // v7: the Batch → Compare sub-view and its `compare` shortcut.
        if (version < 7) {
          if (persistedState) {
            persistedState.shortcuts = { ...DEFAULT_SHORTCUTS, ...persistedState.shortcuts };
            persistedState.batchSubMode = 'grid';
          }
        }

        // v8: the tag-dictionary rules. `workshopFilter` is persisted whole and merged
        // shallowly, so a filter stored before these fields existed arrives without them
        // and every `filter.drop_categories.includes(...)` in the rule UI throws.
        if (version < 8) {
          if (persistedState) {
            const stored = persistedState.workshopFilter ?? {};
            persistedState.workshopFilter = {
              ...stored,
              drop_categories: stored.drop_categories ?? DEFAULT_TAG_RULES.drop_categories,
              identity_groups: stored.identity_groups ?? DEFAULT_TAG_RULES.identity_groups,
              abstract_facets: stored.abstract_facets ?? DEFAULT_TAG_RULES.abstract_facets,
              min_post_count: stored.min_post_count ?? DEFAULT_TAG_RULES.min_post_count,
            };
          }
        }

        // v9: the filter's change time, which decides between this copy and the one in
        // `.settings.json` (workshopFilterSync). A filter kept here before is at least as new as
        // that copy — the Workshop only ever wrote the file from this one, and the viewer's Refine
        // wrote only here — so it is marked as set, just not when.
        if (version < 9) {
          if (persistedState && persistedState.workshopFilter) {
            persistedState.workshopFilter = withFilterDefaults(persistedState.workshopFilter);
            persistedState.workshopFilterSavedAt = persistedState.workshopFilterSavedAt ?? 1;
          }
        }

        // v10: Twitter (X) integration removed; strip dead twitterSettings and shortcuts.twitter
        // from existing persisted stores so SettingsModal doesn't render a dead shortcut row.
        if (version < 10) {
          if (persistedState) {
            delete persistedState.twitterSettings;
            if (persistedState.shortcuts) {
              delete persistedState.shortcuts.twitter;
            }
          }
        }

        return persistedState;
      },
      partialize: (state) => ({
        folderPath: state.folderPath,
        recentFolders: state.recentFolders,
        favoriteFolders: state.favoriteFolders,
        folderPositions: state.folderPositions,
        currentIndex: state.currentIndex,
        shortcuts: state.shortcuts,
        viewMode: state.viewMode,
        batchMode: state.batchMode,
        batchSubMode: state.batchSubMode,
        mobileServerSettings: state.mobileServerSettings,
        recursive: state.recursive,
        sortMethod: state.sortMethod,
        workshopFilter: state.workshopFilter,
        workshopFilterSavedAt: state.workshopFilterSavedAt,
        imageCacheSize: state.imageCacheSize,
        sidebarWidth: state.sidebarWidth,
        peakingColumns: state.peakingColumns,
        singleSidebarWidth: state.singleSidebarWidth,
        singleColumns: state.singleColumns,
        batchSidebarWidth: state.batchSidebarWidth,
        batchColumns: state.batchColumns,
        graphMetadataFallback: state.graphMetadataFallback,
        compareFollow: state.compareFollow,
        similaritySearchNumTags: state.similaritySearchNumTags,
        searchAuthFolders: state.searchAuthFolders,
      }),
    }
  )
);
