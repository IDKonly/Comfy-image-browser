import { useEffect, useRef, useState } from 'react';
import { api } from '../api';
import { initUnifiedSettings } from '../api/settings';
import { useAppStore } from '../store/useAppStore';
import { sharedRecentFolders } from '../store/types';

type ShowToast = (message: string, type?: 'success' | 'error' | 'info') => void;

/**
 * Hydrates the store from Rust-owned `settings.json` (running the 1-time `localStorage`
 * migration when needed), then pushes backend-owned runtime preferences (mobile server &
 * graph-metadata fallback) only after hydration completes.
 */
export const useBackendSync = (showToast: ShowToast) => {
  const mobileServerSettings = useAppStore(s => s.mobileServerSettings);
  const recentFolders = useAppStore(s => s.recentFolders);
  const graphMetadataFallback = useAppStore(s => s.graphMetadataFallback);
  const setMobileServerError = useAppStore(s => s.setMobileServerError);

  const [settingsReady, setSettingsReady] = useState(false);

  useEffect(() => {
    let cancelled = false;
    initUnifiedSettings()
      .catch(e => {
        console.warn('Unified settings init failed:', e);
      })
      .finally(() => {
        if (!cancelled) setSettingsReady(true);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  // Mobile Server Sync — push settings + recent folders to the backend whenever
  // either changes, gated on unified settings hydration. Only surface a success toast
  // when the user changed server settings after initial startup sync.
  const didInitialServerSync = useRef(false);
  const prevServerSettings = useRef(mobileServerSettings);
  useEffect(() => {
    if (!settingsReady) return;
    const isInitial = !didInitialServerSync.current;
    didInitialServerSync.current = true;
    const settingsChanged = !isInitial && prevServerSettings.current !== mobileServerSettings;
    prevServerSettings.current = mobileServerSettings;

    api.updateMobileServer(
      { ...mobileServerSettings, authorizedFolders: mobileServerSettings.authorizedFolders || [] },
      sharedRecentFolders(mobileServerSettings, recentFolders)
    )
    .then((status) => {
      const err = status?.lastError ?? null;
      setMobileServerError(err);
      if (err) {
        showToast(`Server Sync Error: ${err}`, "error");
      } else if (mobileServerSettings.enabled && settingsChanged) {
        showToast("Mobile server sync success", "info");
      }
    })
    .catch(e => {
      console.error("Failed to update mobile server:", e);
      setMobileServerError(String(e));
      showToast(`Server Sync Error: ${e}`, "error");
    });
  }, [settingsReady, mobileServerSettings, recentFolders, setMobileServerError, showToast]);

  // The metadata parser runs in the backend, including on the background indexing thread,
  // so the graph-fallback preference is pushed down after settings hydration.
  useEffect(() => {
    if (!settingsReady) return;
    api.setGraphMetadataFallback(graphMetadataFallback).catch(e =>
      console.error("Failed to apply metadata fallback setting:", e)
    );
  }, [settingsReady, graphMetadataFallback]);
};
