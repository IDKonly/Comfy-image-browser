import { useEffect, useRef } from 'react';
import { api } from '../api';
import { useAppStore } from '../store/useAppStore';
import { sharedRecentFolders } from '../store/types';
import { startWorkshopFilterSync } from '../store/workshopFilterSync';

type ShowToast = (message: string, type?: 'success' | 'error' | 'info') => void;

/**
 * Settings the backend (or `.settings.json`) keeps a copy of, pushed down whenever they change:
 * the mobile server's, the Workshop filter, the metadata-graph preference, and the one-time move
 * of old Twitter/X keys into the keychain.
 */
export const useBackendSync = (showToast: ShowToast) => {
  const mobileServerSettings = useAppStore(s => s.mobileServerSettings);
  const recentFolders = useAppStore(s => s.recentFolders);
  const graphMetadataFallback = useAppStore(s => s.graphMetadataFallback);
  const setTwitterSettings = useAppStore(s => s.setTwitterSettings);

  // Mobile Server Sync — push settings + recent folders to the backend whenever
  // either changes. Only surface a success toast when the user actually changed the
  // server settings (object identity changes), not on every recentFolders update
  // (e.g. opening a folder), which would otherwise spam the toast on each folder open.
  const prevServerSettings = useRef(mobileServerSettings);
  useEffect(() => {
    const settingsChanged = prevServerSettings.current !== mobileServerSettings;
    prevServerSettings.current = mobileServerSettings;
    api.updateMobileServer(
      { ...mobileServerSettings, authorizedFolders: mobileServerSettings.authorizedFolders || [] },
      sharedRecentFolders(mobileServerSettings, recentFolders)
    )
    .then(() => {
      if (mobileServerSettings.enabled && settingsChanged) {
        showToast("Mobile server sync success", "info");
      }
    })
    .catch(e => {
      console.error("Failed to update mobile server:", e);
      showToast(`Server Sync Error: ${e}`, "error");
    });
  }, [mobileServerSettings, recentFolders]);

  // The Workshop filter is the store's; the copy in `.settings.json` follows it from here, whoever
  // changes it (the Workshop, or the viewer's Refine button).
  useEffect(() => {
    let stop: (() => void) | undefined;
    let unmounted = false;
    startWorkshopFilterSync().then(s => { if (unmounted) s(); else stop = s; });
    return () => { unmounted = true; stop?.(); };
  }, []);

  // The metadata parser runs in the backend, including on the background indexing thread,
  // so the graph-fallback preference is pushed down rather than passed per call.
  useEffect(() => {
    api.setGraphMetadataFallback(graphMetadataFallback).catch(e =>
      console.error("Failed to apply metadata fallback setting:", e)
    );
  }, [graphMetadataFallback]);

  // One-time migration: move any legacy plaintext Twitter/X keys that were persisted in
  // localStorage into the OS keychain, then clear them from the store.
  useEffect(() => {
    const s = useAppStore.getState().twitterSettings;
    if (s.apiKey || s.apiSecret || s.accessToken || s.accessSecret) {
      api.saveTwitterSecrets({
        apiKey: s.apiKey,
        apiSecret: s.apiSecret,
        accessToken: s.accessToken,
        accessSecret: s.accessSecret,
      })
        .then(() => {
          setTwitterSettings({ ...s, apiKey: '', apiSecret: '', accessToken: '', accessSecret: '' });
          console.info("Migrated Twitter/X keys to secure OS keychain storage.");
        })
        .catch(e => console.error("Twitter key migration failed:", e));
    }
  }, []);
};
