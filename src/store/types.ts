import type { StateCreator } from 'zustand';

// --- Domain types ---------------------------------------------------------

export interface ImageInfo {
  path: string;
  name: string;
  mtime: number;
  size: number;
}

export interface ImageMetadata {
  prompt: string | null;
  /**
   * What the sampler was actually conditioned on, when a prompt enhancer rewrote the prompt
   * on the way there. `prompt` stays the user's own input, so the pair is what makes "show me
   * what the enhancer added" answerable.
   */
  enhanced_prompt: string | null;
  negative_prompt: string | null;
  steps: number | null;
  sampler: string | null;
  cfg: number | null;
  seed: number | null;
  model: string | null;
  raw: string;
}

export interface IndexProgress {
  total: number;
  current: number;
  is_indexing: boolean;
}

export interface UndoAction {
  type: 'keep' | 'trash' | 'move';
  originalImages: { info: ImageInfo, index: number }[];
  targetFolder: string;
}

export interface Shortcuts {
  next: string;
  prev: string;
  delete: string;
  keep: string;
  batch: string;
  peaking: string;
  compare: string;
  check: string;
  search: string;
  twitter: string;
  random: string;
}

export const DEFAULT_SHORTCUTS: Shortcuts = {
  next: 'ArrowRight',
  prev: 'ArrowLeft',
  delete: 'Delete',
  keep: 'k',
  batch: 'b',
  peaking: 'p',
  compare: 'c',
  check: ' ',
  search: '/',
  twitter: 't',
  random: 'q',
};

export interface TwitterSettings {
  template: string;
  phrasesToPick: string[];
  autoCopyImage: boolean;
  apiKey: string;
  apiSecret: string;
  accessToken: string;
  accessSecret: string;
}

export type SortMethod = 'Newest' | 'Oldest' | 'NameAsc' | 'NameDesc';
export type ViewMode = 'Single' | 'Batch' | 'Peaking';

/**
 * Sub-mode of the Batch viewer. `grid` is the classic "show the whole batch at once" view;
 * `compare` pins a handful of images side by side and diffs their generation settings —
 * for judging one workflow against another when the prompt is (nearly) unchanged.
 */
export type BatchSubMode = 'grid' | 'compare';

/** Slot labels shown on the compare panes and on assigned library thumbnails. */
export const COMPARE_SLOT_LABELS = ['A', 'B', 'C', 'D'] as const;
export const MAX_COMPARE_SLOTS = COMPARE_SLOT_LABELS.length;

/**
 * A left-hand image and the right-hand image whose prompt matched it, produced by pairing
 * the current library against another folder. Workflow experiments are usually run as two
 * isolated output folders, so this is what turns Compare from a manual picker into a
 * "step through the whole run" view.
 */
export interface ComparePair {
  a: string;
  b: string | null;
  /** Tag overlap of the pair, 0–1. */
  score: number;
}

/**
 * How a pairing was built, so it can be re-run after a threshold change or a re-scan.
 * `folder` scans an outside folder on demand; `groups` splits the images already listed
 * (the usual case in recursive mode, where both runs are in the same tree).
 */
export type ComparePairingOrigin =
  | { kind: 'folder'; path: string }
  | { kind: 'groups'; left: string; right: string };

export interface ComparePairing {
  origin: ComparePairingOrigin;
  /** Short description of the two sides, shown in the pair bar. */
  label: string;
  pairs: ComparePair[];
  /** Right-hand images that no left-hand prompt claimed. */
  unmatchedB: number;
  /** Images skipped on either side because no prompt could be read. */
  withoutPrompt: number;
  /** Images left out because indexing has not reached them yet. */
  skippedUnindexed: number;
}

/** Minimum tag overlap for two prompts to be treated as the same generation. */
export const DEFAULT_PAIR_THRESHOLD = 0.6;

export interface FilterState {
  partial_match: string[];
  exact_match: string[];
  exceptions: string[];
  max_words: number;
  min_tags: number;
  max_depth: number;
  simple_mode: boolean;
  simple_exclusions: string[];
  mix_mode: boolean;
  mix_depth: number;
  mix_tandem_min_branches: number;
  mix_tandem_ratio: number;
  preserve_order: boolean;
}

export interface MobileServerSettings {
  enabled: boolean;
  port: number;
  localOnly: boolean;
  authorizedFolders: string[];
  // NSFW keywords: drive both the viewer's "Move NSFW" action and the mobile feed's SFW mode.
  // Kept here so the existing persist + backend-sync plumbing carries them automatically.
  nsfwTags: string[];
}

// Base-form NSFW keywords. The Rust matcher handles plural/`-es` variants, so "nipple"
// already covers "nipples". Keep in sync with `nsfw::default_nsfw_tags()` in the backend.
export const DEFAULT_NSFW_TAGS: string[] = [
  "sex", "nsfw", "nude", "nudity", "naked", "topless", "bottomless",
  "nipple", "areola", "penis", "pussy", "vagina", "vaginal", "anus",
  "clitoris", "testicle", "cum", "ejaculation", "penetration",
  "fellatio", "cunnilingus", "masturbation", "pubic", "ahegao", "cameltoe",
];

// How the pipeline splits cleaned prompts before classifying/saving:
//  - 'all'      : no split — one set of <subset>.txt files (legacy behaviour)
//  - 'sfwOnly'  : keep only SFW lines
//  - 'nsfwOnly' : keep only NSFW lines
//  - 'split'    : run both lanes, distinguished by a sfw_/nsfw_ filename token
// NSFW judgement reuses mobileServerSettings.nsfwTags via the classify_nsfw_lines
// command, so it matches the mobile SFW feed and the "Move NSFW" action.
export type PipelineSeparationMode = 'all' | 'sfwOnly' | 'nsfwOnly' | 'split';

export interface WildcardPipelineSettings {
  sourceFolder: string;
  outputFolder: string;
  recursive: boolean;
  presetName: string;
  workshopThreshold: number;
  autoRunOnScan: boolean;
  removeDuplicates: boolean;
  separationMode: PipelineSeparationMode;
  /** Prepend a "YYMMDD_" date token to output filenames (versions each run). */
  datePrefix: boolean;
  /** Also save the cleaned, pre-classification prompt list as "<prefix>raw.txt". */
  saveRaw: boolean;
}

export const DEFAULT_PIPELINE_SETTINGS: WildcardPipelineSettings = {
  sourceFolder: '',
  outputFolder: '',
  recursive: false,
  presetName: 'default',
  workshopThreshold: 0.5,
  autoRunOnScan: false,
  removeDuplicates: true,
  separationMode: 'all',
  datePrefix: true,
  saveRaw: false,
};

// Prompt Generator: sample N whole prompts from the classified fragment pools of
// the current preset + DB, weighting each pick by tag co-occurrence (PMI) so the
// combinations stay coherent. Bounded to `count` outputs (no combinatorial blowup).
export interface GeneratorSettings {
  sourceFolder: string;
  recursive: boolean;
  presetName: string;
  /** Register to draw fragments from ('' = all registers / no register axis). */
  register: string;
  /** Number of prompts to generate. */
  count: number;
  /** Tags forced into every generated prompt (the user's desired base). */
  mustInclude: string;
  /** Minimum compatibility (PMI) for a fragment to be eligible given the context. */
  minScore: number;
}

export const DEFAULT_GENERATOR_SETTINGS: GeneratorSettings = {
  sourceFolder: '',
  recursive: false,
  presetName: 'default',
  register: '',
  count: 20,
  mustInclude: '',
  minScore: 0,
};

// --- Store slices ---------------------------------------------------------
// The store is composed from these slices via a single create()/persist call,
// so a slice's actions may freely read/write fields owned by other slices
// (set/get operate over the full AppState).

/** Where a folder was left: the image's path, and its index in case that file has gone since. */
export interface FolderPosition { path: string; index: number }

export interface SessionSlice {
  folderPath: string | null;
  recentFolders: string[];
  /** Last image viewed in each folder, keyed by `folderKey`, oldest first. */
  folderPositions: Record<string, FolderPosition>;
  setFolderPath: (path: string | null) => void;
  setRecentFolders: (folders: string[]) => void;
  rememberFolderPosition: (folder: string, position: FolderPosition) => void;
}

export interface NavigationSlice {
  images: ImageInfo[];
  currentIndex: number;
  currentMetadata: ImageMetadata | null;
  viewMode: ViewMode;
  batchMode: boolean; // Kept for backward compatibility / quick checks
  batchSubMode: BatchSubMode;
  /**
   * Compare targets, held as paths rather than indices: the compared images are picked
   * from different batches and often survive a re-scan, a sort change, or a search that
   * renumbers (or drops) everything in `images`.
   */
  compareSlots: (string | null)[];
  /** Slot that the next library click fills. */
  compareActiveSlot: number;
  /** Result of pairing the library against another folder, or null when unpaired. */
  comparePairing: ComparePairing | null;
  comparePairIndex: number;
  /**
   * Follow mode: slot A tracks whatever the library cursor is on and slot B is resolved to
   * the closest prompt in scope, so browsing the sidebar is itself the comparison. The
   * alternative — pinning both sides by hand — only suits a comparison you already know you
   * want to make.
   */
  compareFollow: boolean;
  /** Folder the follow match is drawn from; null searches everything currently listed. */
  compareFollowScope: string | null;
  undoStack: UndoAction[];
  indexProgress: IndexProgress | null;
  batchRange: [number, number] | null;
  batchMap: Record<number, [number, number]>;
  checkedIndices: number[];
  setImages: (images: ImageInfo[]) => void;
  setCurrentIndex: (index: number) => void;
  setCurrentMetadata: (metadata: ImageMetadata | null) => void;
  setIndexProgress: (progress: IndexProgress | null) => void;
  removeImages: (indices: number[], undoType?: 'keep' | 'trash' | 'move') => void;
  insertImage: (info: ImageInfo, index: number) => void;
  setViewMode: (mode: ViewMode) => void;
  setBatchMode: (mode: boolean) => void;
  setBatchSubMode: (mode: BatchSubMode) => void;
  setCompareSlot: (slot: number, path: string | null) => void;
  /** Toggle a path into compare: fills the active slot and advances, or clears it if already pinned. */
  toggleCompareTarget: (path: string) => void;
  setCompareActiveSlot: (slot: number) => void;
  setCompareSlotCount: (count: number) => void;
  clearCompareSlots: () => void;
  /** Adopt a pairing and pin its first pair, or pass null to drop the pairing. */
  setComparePairing: (pairing: ComparePairing | null) => void;
  /** Jump to a pair (clamped) and pin it into slots A and B. */
  goToComparePair: (index: number) => void;
  /** Step by ±1 through the pairs, wrapping at the ends. */
  stepComparePair: (delta: number) => void;
  setCompareFollow: (follow: boolean) => void;
  setCompareFollowScope: (folder: string | null) => void;
  pushUndo: (action: UndoAction) => void;
  popUndo: () => UndoAction | undefined;
  setBatchRange: (range: [number, number] | null) => void;
  setBatchMap: (map: Record<number, [number, number]>) => void;
  toggleCheck: (index: number) => void;
  clearChecks: () => void;
  setCheckedIndices: (indices: number[]) => void;
}

/** The Single and Batch views' sidebar before it could be resized: wide enough for two columns. */
export const DEFAULT_SIDEBAR_WIDTH = 288;

export interface SettingsSlice {
  shortcuts: Shortcuts;
  twitterSettings: TwitterSettings;
  mobileServerSettings: MobileServerSettings;
  recursive: boolean;
  sortMethod: SortMethod;
  imageCacheSize: number;
  sidebarWidth: number;
  peakingColumns: number;
  /** Single view's library sidebar: its width in px (dragged at its edge) and column count. */
  singleSidebarWidth: number;
  singleColumns: number;
  /** The same for the Batch view, kept separately. */
  batchSidebarWidth: number;
  batchColumns: number;
  /**
   * Fill metadata the Image Saver block did not record from the embedded ComfyUI graph.
   * On by default: it is the only source for images saved by a plain `SaveImage` node.
   */
  graphMetadataFallback: boolean;
  setShortcuts: (shortcuts: Shortcuts) => void;
  setTwitterSettings: (settings: TwitterSettings) => void;
  setMobileServerSettings: (settings: MobileServerSettings) => void;
  setRecursive: (recursive: boolean) => void;
  setSortMethod: (method: SortMethod) => void;
  setImageCacheSize: (size: number) => void;
  setSidebarWidth: (width: number) => void;
  setPeakingColumns: (columns: number) => void;
  setSingleSidebarWidth: (width: number) => void;
  setSingleColumns: (columns: number) => void;
  setBatchSidebarWidth: (width: number) => void;
  setBatchColumns: (columns: number) => void;
  setGraphMetadataFallback: (enabled: boolean) => void;
}

export interface WorkshopSlice {
  workshopFilter: FilterState;
  workshopTargetPaths: string[];
  similaritySearchActive: boolean;
  similaritySearchNumTags: number;
  similaritySearchTags: string[];
  searchAuthFolders: boolean;
  setWorkshopFilter: (filter: FilterState) => void;
  setWorkshopTargetPaths: (paths: string[]) => void;
  setSimilaritySearchActive: (active: boolean) => void;
  setSimilaritySearchNumTags: (num: number) => void;
  setSimilaritySearchTags: (tags: string[]) => void;
  setSearchAuthFolders: (v: boolean) => void;
}

export type AppState = SessionSlice & NavigationSlice & SettingsSlice & WorkshopSlice;

/** StateCreator for a slice of AppState under the persist middleware. */
export type AppSliceCreator<T> = StateCreator<AppState, [['zustand/persist', unknown]], [], T>;
