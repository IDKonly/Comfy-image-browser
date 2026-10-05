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

/**
 * Result-list ordering, applied in the UI over the finished list — the backend always
 * returns source order, so switching modes reorders what is on screen instead of
 * regenerating.
 * - `source` keeps the input order — image order, i.e. chronological for a ComfyUI
 *   output folder. A merged line sits where its earliest source image was.
 * - `similarity` groups related lines together (widest line first, then greedy
 *   nearest-neighbour). It cannot produce a step-by-step sequence: two lines only
 *   stay separate because they were *below* the merge threshold.
 * - `random` is a seeded shuffle.
 */
export type ResultOrder = 'similarity' | 'source' | 'random';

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
  /**
   * Read each image's enhancer output instead of the prompt the user typed. Images
   * with no recorded enhancer output are skipped, so the run yields exactly the
   * prompts that went through one.
   */
  use_enhanced: boolean;

  /**
   * Dictionary rules — see `src-tauri/src/wildcard/tagdict.rs`. They describe tags by
   * kind rather than by spelling, so they keep working on characters and franchises no
   * exclusion list has ever seen. All inert until a tag dictionary is installed.
   */
  /** Categories to drop: `character`, `copyright`, `artist`, `meta`, `quality`, `syntax`, `unknown`. */
  drop_categories: string[];
  /**
   * Identity-attribute groups to drop (`hair`, `eyes`, `kemonomimi`, `body`, `skin`,
   * `count`). Danbooru files these as ordinary general tags, but they pin a line to one
   * character.
   */
  identity_groups: string[];
  /**
   * Facets to abstract instead of drop. Members of an enabled facet fold onto one slot,
   * which lets otherwise-identical lines merge, and the slot expands back to the
   * alternation of values the run saw: `{blonde hair|black hair}`. Abstraction wins over
   * the drop rules.
   */
  abstract_facets: string[];
  /** Drop dictionary tags with fewer danbooru posts than this. 0 disables the rule. */
  min_post_count: number;

  /** How the generated lines are ordered. Applied in the UI, not by the backend. */
  result_order: ResultOrder;
  /** Seed for `result_order: 'random'`; bump it to reroll the shuffle. */
  order_seed: number;
}

/**
 * Default state of the tag-dictionary rules.
 *
 * Lives here because two places need the same answer: the initial `workshopFilter` in
 * `workshopSlice`, and the persist migration that backfills a `workshopFilter` stored
 * before these fields existed. The persist middleware merges shallowly, so a stored
 * filter replaces the slice default outright — without the migration the rule UI reads
 * `undefined.includes` and the Workshop panel crashes.
 *
 * The five identity/junk rules are on because they are what a hand-built exclusion list
 * is already trying to say. `unknown` and `min_post_count` are off: those two are the
 * ones that can quietly take a tag you wanted — anything newer than the dictionary
 * snapshot, or rare but real — and the picker shows a live count for both before you
 * switch them on.
 */
export const DEFAULT_TAG_RULES = {
  drop_categories: ['character', 'copyright', 'artist', 'meta', 'quality', 'syntax'],
  identity_groups: ['hair', 'eyes', 'kemonomimi', 'body', 'skin', 'count'],
  abstract_facets: [] as string[],
  min_post_count: 0,
};

/** One switchable dictionary rule, as `tag_rule_catalog` describes it. */
export interface RuleOption {
  id: string;
  label: string;
  hint: string;
}

/** Everything the Workshop can switch on, named by the backend so ids never drift. */
export interface RuleCatalog {
  categories: RuleOption[];
  identityGroups: RuleOption[];
  facets: RuleOption[];
}

/** What the dictionary knows about one tag. */
export interface TagFacts {
  tag: string;
  category: 'general' | 'artist' | 'copyright' | 'character' | 'meta' | 'quality' | 'syntax' | 'unknown';
  /** Danbooru post count; 0 when the tag has no row. */
  count: number;
  /** Identity group claiming it with every group enabled, or null. */
  identityGroup: string | null;
  /** Facet family it belongs to, whether or not that facet is switched on. */
  facet: string | null;
}

export interface TagDictStatus {
  installed: boolean;
  path: string;
  tagCount: number;
  aliasCount: number;
  /** Unix seconds of the installed file's mtime. */
  updatedAt: number | null;
  sourceUrl: string;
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

  /**
   * Which sampler builds the prompts.
   *
   * - `pmi`    — picks each subset's fragment independently and leans on tag
   *              co-occurrence to keep the result plausible.
   * - `bundle` — picks ONE neighbourhood of the corpus first, then a fragment per subset
   *              from inside it. Measured on a 19,871-image folder it cut
   *              never-co-occurring tag pairs by about two thirds against `pmi`'s scheme.
   */
  mode: 'pmi' | 'bundle';
  /** Bundle width: each source line plus its `k` nearest neighbours. Bundle mode only. */
  k: number;
  /** Drop byte-identical corpus lines before bundling. Bundle mode only. */
  dedupeCorpus: boolean;
  /**
   * Relative weight per register name, 0-100. With the default explicit/exposure/daily
   * registers this is the intensity control. Empty (or all zero) follows the corpus.
   */
  registerWeights: Record<string, number>;
  /** Sampling seed. 0 draws a fresh one every run; anything else reproduces that batch. */
  seed: number;
}

/**
 * Where an untouched Scene-mix slider sits once any of them is touched.
 *
 * The weights are relative, so what matters is only that every register starts equal:
 * moving one slider then reads as "more/less than the others" rather than against a
 * fallback on a different scale.
 */
export const DEFAULT_REGISTER_WEIGHT = 50;

/** Per-register accounting from a bundle run. */
export interface RegisterStat {
  name: string;
  /** Distinct corpus lines in this register. */
  lines: number;
  /** How many of the returned prompts came from it. */
  prompts: number;
  /** Distinct fragment combinations its bundles can reach. */
  reachable: number;
}

/** What a bundle run did, reported alongside the prompts. */
export interface BundleStats {
  corpusLines: number;
  distinctLines: number;
  /** Share of the corpus that repeated an earlier line. */
  duplicateRate: number;
  registers: RegisterStat[];
  /** Mean pairwise PMI across the batch. Higher = more like the corpus. */
  coherence: number;
  /** Mean never-co-occurring common-tag pairs per prompt. Lower is better. */
  contradictions: number;
  /** Share of prompts that are not a verbatim repeat of a source line. */
  novelty: number;
  avgTags: number;
  reachable: number;
}

export const DEFAULT_GENERATOR_SETTINGS: GeneratorSettings = {
  sourceFolder: '',
  recursive: false,
  presetName: 'default',
  register: '',
  count: 20,
  mustInclude: '',
  minScore: 0,
  // Bundle is the default because it measured better on every register of a real corpus;
  // `pmi` stays available for the case where maximum variety beats coherence.
  mode: 'bundle',
  // The elbow on real data: k=3 repeats the source too often, k=12 loosens coherence for
  // novelty that k=8 already has.
  k: 8,
  dedupeCorpus: true,
  registerWeights: {},
  seed: 0,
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
