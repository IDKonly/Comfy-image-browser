import { AppSliceCreator, SessionSlice } from '../types';

export const createSessionSlice: AppSliceCreator<SessionSlice> = (set) => ({
  folderPath: null,
  recentFolders: [],

  setFolderPath: (path) => set((state) => {
    if (!path) return { folderPath: null, undoStack: [] };
    const recent = [path, ...state.recentFolders.filter(f => f !== path)].slice(0, 5);
    // A compare pairing is anchored to the folder it was built from; moving to a different
    // folder would leave the pair counter stepping through images that are no longer listed.
    const movedFolder = state.folderPath !== path;
    return {
      folderPath: path,
      recentFolders: recent,
      similaritySearchActive: false,
      similaritySearchTags: [],
      // Undo and checks belong to a folder. Reloading the same one (R) used to wipe them too,
      // so a Trash followed by a reload could no longer be undone; the listing that follows a
      // reload re-maps checks by path (setImages).
      ...(movedFolder ? { undoStack: [], checkedIndices: [], comparePairing: null, comparePairIndex: 0 } : {}),
    };
  }),
  setRecentFolders: (recentFolders) => set({ recentFolders }),
});
