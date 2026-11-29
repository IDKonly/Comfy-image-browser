import { AppSliceCreator, SessionSlice, FolderPosition, ImageInfo } from '../types';

/** Folders remembered at most; the least recently left are forgotten first. */
const MAX_FOLDER_POSITIONS = 300;

/** One spelling per folder: Windows paths arrive with either slash and in any case. */
export const folderKey = (folder: string) => folder.replace(/\\/g, '/').replace(/\/+$/, '').toLowerCase();

/** Whether `path` lies in `folder` (or below it, for recursive listings). */
export const isInFolder = (path: string, folder: string) => folderKey(path).startsWith(folderKey(folder) + '/');

/**
 * Where to stand in a fresh listing of `folder`: on `keepPath` if it is listed (the image already
 * on screen), else on the image this folder was left at — found by path, so images that arrived
 * since don't shift it, or near its old index if that file has gone — else on the first image.
 */
export const positionIn = (
  positions: Record<string, FolderPosition>, folder: string, images: ImageInfo[], keepPath?: string | null
): number => {
  const find = (p: string) => { const k = folderKey(p); return images.findIndex(img => folderKey(img.path) === k); };
  if (keepPath) {
    const i = find(keepPath);
    if (i >= 0) return i;
  }
  const left = positions[folderKey(folder)];
  if (!left || images.length === 0) return 0;
  const i = find(left.path);
  return i >= 0 ? i : Math.min(Math.max(0, left.index), images.length - 1);
};

export const createSessionSlice: AppSliceCreator<SessionSlice> = (set) => ({
  folderPath: null,
  recentFolders: [],
  favoriteFolders: [],
  folderPositions: {},

  setFolderPath: (path) => set((state) => {
    if (!path) return { folderPath: null, undoStack: [] };
    const key = folderKey(path);
    const recent = [path, ...state.recentFolders.filter(f => folderKey(f) !== key)].slice(0, 5);
    // A compare pairing is anchored to the folder it was built from; moving to a different
    // folder would leave the pair counter stepping through images that are no longer listed.
    const movedFolder = !state.folderPath || folderKey(state.folderPath) !== key;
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
  // Matched through `folderKey`, because the same folder reaches here as both a Windows
  // path and the forward-slash form the folder tree hands back.
  toggleFavoriteFolder: (path) => set((state) => {
    const k = folderKey(path);
    const without = state.favoriteFolders.filter(f => folderKey(f) !== k);
    return {
      favoriteFolders: without.length < state.favoriteFolders.length ? without : [path, ...without],
    };
  }),
  rememberFolderPosition: (folder, position) => set((state) => {
    const key = folderKey(folder);
    const prev = state.folderPositions[key];
    if (prev && prev.path === position.path && prev.index === position.index) return {};
    // Re-inserted at the end, so the object's order is least to most recently left.
    const { [key]: _, ...rest } = state.folderPositions;
    const keys = Object.keys(rest);
    for (const k of keys.slice(0, Math.max(0, keys.length + 1 - MAX_FOLDER_POSITIONS))) delete rest[k];
    return { folderPositions: { ...rest, [key]: position } };
  }),
});
