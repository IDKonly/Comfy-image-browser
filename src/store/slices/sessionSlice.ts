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
      undoStack: [],
      checkedIndices: [],
      similaritySearchActive: false,
      similaritySearchTags: [],
      ...(movedFolder ? { comparePairing: null, comparePairIndex: 0 } : {}),
    };
  }),
  setRecentFolders: (recentFolders) => set({ recentFolders }),
});
