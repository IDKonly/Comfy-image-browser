import { invoke } from "@tauri-apps/api/core";
import { convertFileSrc } from "@tauri-apps/api/core";
import type {
  ImageInfo,
  ImageMetadata,
  SortMethod,
  ViewMode,
  BatchSubMode,
  Shortcuts,
  FolderPosition,
  FilterState,
  MobileServerSettings,
  WildcardPipelineSettings,
  PipelineSeparationMode,
  RecombinerSettings,
  RuleCatalog,
  TagDictStatus,
  TagFacts,
  LexiconCatalog,
  DecomposeResult,
  ConflictRuleInfo,
  RecombineRunResult,
  InjectionCandidate,
  InjectionNode,
  RuleExportResult,
} from "../store/useAppStore";
import type { Subset, WordGroup, Register, ClassificationResult } from "../components/tagclassifier/types";

/**
 * Central API service layer for ComfyView.
 *
 * Every Tauri command is wrapped here exactly once, so that:
 *  - command names and argument shapes live in a single typed place;
 *  - invoke arguments are always camelCase (Tauri maps them to snake_case Rust params —
 *    passing snake_case keys silently fails, which previously broke force-reindex);
 *  - path arguments are normalized to forward slashes (the backend's storage convention)
 *    explicitly per-argument, instead of a fragile heuristic that could corrupt booru
 *    tags containing escaped parentheses (e.g. "seia \\(blue archive\\)").
 *
 * Migrate call sites to `api.*` incrementally; do not call `invoke` directly in new code.
 */

// --- path helpers ---------------------------------------------------------

/** Normalize a path to the backend convention (forward slashes). */
export const toBackendPath = (p: string): string => p.replace(/\\/g, "/");

const toBackendPaths = (paths: string[]): string[] => paths.map(toBackendPath);

/**
 * The folder of this PC that is the NAS feed server's folder through a network drive (lowercase,
 * forward slashes), or null. Originals below it are loaded from the server (`nasimg:`) instead of
 * being read through the drive. Set from the saved NAS settings by `refreshNasMapping`.
 */
let nasLocalKey: string | null = null;

const underNas = (path: string): boolean => {
  if (!nasLocalKey) return false;
  const key = toBackendPath(path).toLowerCase();
  return key === nasLocalKey || key.startsWith(nasLocalKey + "/");
};

/**
 * Build a webview-loadable URL for a local image path. On Windows the asset
 * protocol expects backslashes; an optional cache-busting timestamp can be appended.
 * Images of a NAS folder come through the `nasimg` protocol, which fetches them from the server.
 */
export const assetSrc = (path: string, reloadTimestamp?: number): string => {
  const url = underNas(path)
    ? convertFileSrc(toBackendPath(path), "nasimg")
    : convertFileSrc(path.replace(/\//g, "\\"));
  return reloadTimestamp ? `${url}${url.includes("?") ? "&" : "?"}t=${reloadTimestamp}` : url;
};

// --- result types not declared in the store -------------------------------

/** One file `shrink_metadata` rewrote, biggest saving first. */
export interface ShrinkSample {
  path: string;
  origSize: number;
  newSize: number;
}

/** What one `shrink_metadata` run did. Sizes are bytes, and cover the rewritten files only. */
export interface ShrinkReport {
  scanned: number;
  shrunk: number;
  origBytes: number;
  newBytes: number;
  /**
   * Skip reason id → count. `noQueueNode` means there was no duplicated queue to remove;
   * `noParameters` means the prompt this image used could not be read, and the file was left
   * alone rather than filled in with a guess.
   */
  skipped: Record<string, number>;
  errorCount: number;
  /** Capped server-side; `errorCount` carries the real total. */
  errors: string[];
  warnings: string[];
  /** Capped server-side at 200 rows. */
  samples: ShrinkSample[];
}

export interface ScanResult {
  images: ImageInfo[];
  initial_index: number;
  folder: string;
}

/**
 * What changed in the open folder since the listing the page was last sent (`folder-delta`).
 * Drop `removed`, then insert each of `added` at its index, in order; `total` and `checksum`
 * (see `listingChecksum`) describe the whole resulting list, so a page whose list had drifted
 * can tell and rescan instead.
 */
export interface FolderDelta {
  folder: string;
  removed: string[];
  added: [number, ImageInfo][];
  total: number;
  checksum: number;
}

/** Order-independent digest of a listing's paths — the same as `listing_checksum` in scanner.rs. */
export const listingChecksum = (images: { path: string }[]): number => {
  let acc = 0;
  for (const img of images) {
    const p = img.path;
    let h = 0x811c9dc5;
    for (let i = 0; i < p.length; i++) {
      h ^= p.charCodeAt(i);
      h = Math.imul(h, 0x01000193);
    }
    acc ^= h;
  }
  return acc >>> 0;
};

export interface SimilarityResult {
  images: ImageInfo[];
  matched_tags: string[];
}

export interface AutoClassifyResult {
  total_moved: number;
  folder_summary: Record<string, number>;
}

export interface NsfwClassifyResult {
  moved: number;
  scanned: number;
}

export interface CropRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface ConvertResult {
  converted: string[];
  skipped: string[];
  errors: string[];
}

/** One node of an embedded generation graph, reduced to what is worth diffing. */
export interface WorkflowNode {
  id: string;
  class_type: string;
  title: string;
  /** Literal widget values by input name; linked inputs are omitted. */
  values: Record<string, string>;
}

export interface WorkflowSummary {
  available: boolean;
  /** `prompt` (the executed graph), `workflow` (the UI graph), or `''` when absent. */
  source: string;
  nodes: WorkflowNode[];
}

/** One left-hand image and the right-hand image whose prompt matched it best. */
export interface PromptPair {
  a: string;
  b: string | null;
  /** Tag overlap, 0–1. */
  score: number;
}

export interface PairingResult {
  pairs: PromptPair[];
  unmatched_b: string[];
  matched: number;
  without_prompt: number;
  /** Left-hand images dropped because they live inside the folder being paired against. */
  excluded_overlap: number;
  /** Images left out because they are not indexed yet; re-pair once the scan finishes. */
  skipped_unindexed: number;
}

export interface FilterOptions {
  models: string[];
  samplers: string[];
}

export interface DbStatus {
  total_images: number;
  folder_images: number;
  samples: string[];
  db_path?: string;
}

export interface MoveBatchResult {
  moved: { from: string; to: string }[];
  failed: { path: string; error: string }[];
}

export interface MobileServerStatus {
  running: boolean;
  boundPort: number | null;
  localOnly: boolean;
  url: string | null;
  lastError: string | null;
}

export interface WorkshopBatchRequest {
  sourceFolder: string;
  outputFolder: string;
  recursive: boolean;
  presetName: string;
  preset?: ClassifierPreset | null;
  prompts?: string[] | null;
  workshopThreshold: number;
  workshopFilter: FilterState;
  removeDuplicates: boolean;
  separationMode: PipelineSeparationMode;
  nsfwTags: string[];
  saveRaw: boolean;
  datePrefix: boolean;
  dateStampOverride?: string | null;
}

export interface WorkshopBatchResult {
  totalLines: number;
  cleanedLines: number;
  savedFiles: string[];
  laneCounts?: { sfw: number; nsfw: number } | null;
  registerCounts?: Record<string, number> | null;
}

export interface MigratedSources {
  backendLegacyV1: boolean;
  frontendLocalstorageV1: boolean;
}

export interface SessionSettings {
  folderPath: string | null;
  recentFolders: string[];
  favoriteFolders: string[];
  folderPositions: Record<string, FolderPosition>;
  currentIndex: number;
}

export interface ViewerSettings {
  shortcuts: Shortcuts;
  viewMode: ViewMode | string;
  batchMode: boolean;
  batchSubMode: BatchSubMode | string;
  compareFollow: boolean;
  recursive: boolean;
  sortMethod: SortMethod | string;
  imageCacheSize: number;
  sidebarWidth: number;
  peakingColumns: number;
  singleSidebarWidth: number;
  singleColumns: number;
  batchSidebarWidth: number;
  batchColumns: number;
  graphMetadataFallback: boolean;
}

export interface NasSettings {
  url: string;
  localRoot: string;
  remoteRoot: string;
  lastFolder: string;
  deleteLocal: boolean;
}

export interface WorkshopSettings {
  filter: FilterState;
  filterSavedAt: number;
  threshold: number;
  recursive: boolean;
  similaritySearchNumTags: number;
  searchAuthFolders: boolean;
}

export interface ClassifierPreset {
  subsets: Subset[];
  wordGroups: WordGroup[];
  registers: Register[];
}

export interface ClassifierSettings {
  subsets: Subset[];
  wordGroups: WordGroup[];
  registers: Register[];
  lastPreset: string;
  tagFontSize: number;
  presets: Record<string, ClassifierPreset>;
}

export interface AiComposerSettings {
  count: number;
  pairShare: number;
  explore: number;
  antiNear: boolean;
  character: string;
  must: string;
  ban: string;
  boost: string;
  python: string;
  useWorkshopFilter: boolean;
  comfyUrl: string;
  comfyTemplate: string;
  comfySubfolder: string;
  comfySize: string;
  autoSendComfy: boolean;
}

export interface BatchCropSettings {
  recentGrids: [number, number][];
  recentRatios: [number, number][];
}

export interface AppSettings {
  version: number;
  migratedSources: MigratedSources;
  session: SessionSettings;
  viewer: ViewerSettings;
  mobileServer: MobileServerSettings;
  nas: NasSettings;
  workshop: WorkshopSettings;
  classifier: ClassifierSettings;
  pipeline: WildcardPipelineSettings;
  recombiner: RecombinerSettings;
  aiComposer: AiComposerSettings;
  batchCrop: BatchCropSettings;
}

export type DeepPartial<T> = {
  [K in keyof T]?: T[K] extends Array<infer U>
    ? Array<U>
    : T[K] extends object
      ? DeepPartial<T[K]>
      : T[K];
};

// --- commands -------------------------------------------------------------

export const api = {
  // Scanning / search
  scanDirectory: (path: string, sortMethod?: SortMethod, recursive?: boolean, forceReindex?: boolean) =>
    invoke<ScanResult>("scan_directory", { path: toBackendPath(path), sortMethod, recursive, forceReindex }),

  /** Index a folder for search without opening it (scanDirectory would move the folder watcher). */
  indexFolder: (path: string, recursive = true) =>
    invoke<number>("index_folder", { path: toBackendPath(path), recursive }),

  updateScanFocus: (index: number) =>
    invoke<void>("update_scan_focus", { index }),

  searchAdvancedImages: (args: {
    folder: string; query: string; model: string; sampler: string;
    sortMethod: SortMethod; recursive: boolean; authFolders?: string[] | null;
  }) =>
    invoke<ImageInfo[]>("search_advanced_images", {
      folder: toBackendPath(args.folder),
      query: args.query,
      model: args.model,
      sampler: args.sampler,
      sortMethod: args.sortMethod,
      recursive: args.recursive,
      authFolders: args.authFolders ?? null,
    }),

  searchSimilarImages: (args: {
    authFolders: string[]; currentImagePath: string; numTags: number;
    filter: FilterState; activeFolder?: string | null;
    /** Drop `<lora:…>` / `<embedding:…>` tokens before ranking tags (Danbooru search). */
    excludeSyntaxTokens?: boolean;
  }) =>
    invoke<SimilarityResult>("search_similar_images", {
      authFolders: toBackendPaths(args.authFolders),
      currentImagePath: toBackendPath(args.currentImagePath),
      numTags: args.numTags,
      filter: args.filter,
      activeFolder: args.activeFolder ? toBackendPath(args.activeFolder) : null,
      excludeSyntaxTokens: args.excludeSyntaxTokens ?? null,
    }),

  getTagSuggestions: (folder: string, currentInput: string, recursive: boolean) =>
    invoke<[string, number][]>("get_tag_suggestions", { folder: toBackendPath(folder), currentInput, recursive }),

  getAllPrompts: (folder: string, recursive: boolean) =>
    invoke<string[]>("get_all_prompts", { folder: toBackendPath(folder), recursive }),

  // Metadata
  getMetadata: (path: string) =>
    invoke<ImageMetadata>("get_metadata", { path: toBackendPath(path) }),

  /** Allow gaps in Image Saver metadata to be filled from the embedded ComfyUI graph. */
  setGraphMetadataFallback: (enabled: boolean) =>
    invoke<void>("set_graph_metadata_fallback", { enabled }),

  getWorkflowSummary: (path: string) =>
    invoke<WorkflowSummary>("get_workflow_summary", { path: toBackendPath(path) }),

  pairImagesByPrompt: (args: {
    pathsA: string[]; pathsB: string[]; folderB: string | null; threshold: number;
  }) =>
    invoke<PairingResult>("pair_images_by_prompt", {
      pathsA: toBackendPaths(args.pathsA),
      pathsB: toBackendPaths(args.pathsB),
      folderB: args.folderB ? toBackendPath(args.folderB) : null,
      threshold: args.threshold,
    }),

  getPromptsMapByPaths: (paths: string[]) =>
    invoke<Record<string, string | null>>("get_prompts_map_by_paths", { paths: toBackendPaths(paths) }),

  /** One number per path, in order: equal numbers share a prompt, 0 = no prompt known yet. */
  getBatchKeys: (paths: string[]) =>
    invoke<number[]>("get_batch_keys", { paths: toBackendPaths(paths) }),

  /** Pixel [width, height] per path, in order; [0, 0] where the header can't be read. */
  getImageDimensions: (paths: string[]) =>
    invoke<[number, number][]>("get_image_dimensions", { paths: toBackendPaths(paths) }),

  // File operations
  deleteToTrash: (paths: string[]) =>
    invoke<MoveBatchResult>("delete_to_trash", { paths: toBackendPaths(paths) }),

  moveToKeep: (paths: string[]) =>
    invoke<MoveBatchResult>("move_to_keep", { paths: toBackendPaths(paths) }),

  moveFilesToFolder: (paths: string[], folderName: string) =>
    invoke<MoveBatchResult>("move_files_to_folder", { paths: toBackendPaths(paths), folderName }),

  /** Resolves to where the file was restored: `originalPath`, or a free name beside it when
   *  another file has taken that name since (the backend never restores over a file). */
  undoMove: (originalPath: string, currentPath: string) =>
    invoke<string | null>("undo_move", { originalPath: toBackendPath(originalPath), currentPath: toBackendPath(currentPath) }),

  autoClassify: (root: string, recursive: boolean) =>
    invoke<AutoClassifyResult>("auto_classify", { root: toBackendPath(root), recursive }),

  /** What `autoClassify` would move, per subfolder, without touching a file. */
  previewAutoClassify: (root: string, recursive: boolean) =>
    invoke<AutoClassifyResult>("preview_auto_classify", { root: toBackendPath(root), recursive }),

  classifyNsfw: (root: string, recursive: boolean, tags: string[]) =>
    invoke<NsfwClassifyResult>("classify_nsfw", { root: toBackendPath(root), recursive, tags }),

  copyImageToClipboard: (path: string) =>
    invoke<void>("copy_image_to_clipboard", { path: toBackendPath(path) }),

  // Thumbnails
  getThumbnail: (path: string, size?: number) =>
    invoke<string>("get_thumbnail", { path: toBackendPath(path), size }),

  getFilterOptions: (folder: string) =>
    invoke<FilterOptions>("get_filter_options", { folder: toBackendPath(folder) }),

  // Database / diagnostics
  clearDatabase: () =>
    invoke<void>("clear_database"),

  getDbStatus: (folder: string) =>
    invoke<DbStatus>("get_db_status", { folder: toBackendPath(folder) }),

  getLogs: () =>
    invoke<string>("get_logs"),

  // Crop
  processBatchCrop: (imagePath: string, rects: CropRect[], fillColor: [number, number, number] | null) =>
    invoke<string[]>("process_batch_crop", { imagePath: toBackendPath(imagePath), rects, fillColor }),

  // Wildcard / tag tools
  writeFilterFile: (name: string, content: string) =>
    invoke<void>("write_filter_file", { name, content }),

  readFilterFile: (name: string) =>
    invoke<string>("read_filter_file", { name }),

  // Tag dictionary — the booru snapshot behind the Workshop's by-kind filter rules.
  tagDictStatus: () =>
    invoke<TagDictStatus>("tag_dict_status"),

  /** Fetches danbooru.csv (~3.5 MB) into the app data folder, replacing any existing copy. */
  tagDictDownload: () =>
    invoke<TagDictStatus>("tag_dict_download"),

  /** Category, post count, identity group and facet per tag. Empty when nothing is installed. */
  tagDictClassify: (tags: string[]) =>
    invoke<TagFacts[]>("tag_dict_classify", { tags }),

  tagRuleCatalog: () =>
    invoke<RuleCatalog>("tag_rule_catalog"),

  saveToFile: (path: string, content: string) =>
    invoke<void>("save_to_file", { path: toBackendPath(path), content }),

  pipelineSaveFile: (path: string, content: string) =>
    invoke<void>("pipeline_save_file", { path: toBackendPath(path), content }),

  scanPaths: (paths: string[], recursive: boolean) =>
    invoke<ImageInfo[]>("scan_paths", { paths: toBackendPaths(paths), recursive }),

  /**
   * Replace a batch node's whole text queue in each PNG's metadata with the single prompt
   * that image used. Pixels are copied byte for byte and timestamps are preserved; a file
   * whose `parameters` chunk cannot be read is skipped rather than guessed at.
   */
  shrinkMetadata: (paths: string[], dryRun: boolean) =>
    invoke<ShrinkReport>("shrink_metadata", { paths: toBackendPaths(paths), dryRun }),

  convertToWebp: (paths: string[], quality: number, lossless: boolean, deleteOriginal: boolean) =>
    invoke<ConvertResult>("convert_to_webp", {
      paths: toBackendPaths(paths),
      quality,
      lossless,
      deleteOriginal,
    }),

  convertToPng: (paths: string[], deleteOriginal: boolean) =>
    invoke<ConvertResult>("convert_to_png", {
      paths: toBackendPaths(paths),
      deleteOriginal,
    }),

  getTagCounts: (paths: string[]) =>
    invoke<Record<string, number>>("get_tag_counts", { paths: toBackendPaths(paths) }),

  generateWildcards: (args: { paths: string[]; prompts: string[]; threshold: number; filter: FilterState }) =>
    invoke<string[]>("generate_wildcards", {
      paths: toBackendPaths(args.paths),
      prompts: args.prompts,
      threshold: args.threshold,
      filter: args.filter,
    }),

  compareTags: (args: {
    targetPaths: string[]; targetPrompts: string[];
    comparisonPaths: string[]; comparisonPrompts: string[];
    threshold: number; filter: FilterState;
  }) =>
    invoke<string[]>("compare_tags", {
      targetPaths: toBackendPaths(args.targetPaths),
      targetPrompts: args.targetPrompts,
      comparisonPaths: toBackendPaths(args.comparisonPaths),
      comparisonPrompts: args.comparisonPrompts,
      threshold: args.threshold,
      filter: args.filter,
    }),

  classifyPromptsCommand: (lines: string[], subsets: Subset[], wordGroups: WordGroup[]) =>
    invoke<ClassificationResult[]>("classify_prompts_command", { lines, subsets, wordGroups }),

  classifyNsfwLines: (lines: string[], tags: string[]) =>
    invoke<boolean[]>("classify_nsfw_lines", { lines, tags }),

  classifyRegistersCommand: (lines: string[], registers: Register[]) =>
    invoke<number[]>("classify_registers_command", { lines, registers }),

  /** What the component lexicon can classify, plus whether a dictionary is installed. */
  recombineLexiconCatalog: () => invoke<LexiconCatalog>("recombine_lexicon_catalog"),

  /** Split prompts into their components — the Recombiner's inspector. */
  recombineDecompose: (prompts: string[]) =>
    invoke<DecomposeResult[]>("recombine_decompose", { prompts }),

  /**
   * The fixed text blocks a folder's ComfyUI workflow injects, read from the images' own
   * embedded graph. Authoritative where frequency can only infer.
   */
  recombineWorkflowInjections: (folder: string, recursive: boolean, sample: number) =>
    invoke<InjectionNode[]>("recombine_workflow_injections", {
      folder: toBackendPath(folder), recursive, sample,
    }),

  /** Tags on nearly every prompt — the shape a workflow's fixed injection block takes. */
  recombineDetectInjections: (corpusLines: string[], minShare: number) =>
    invoke<InjectionCandidate[]>("recombine_detect_injections", { corpusLines, minShare }),

  /** Render the conflict rules as a rules file for the ComfyUI conditional-prompt node. */
  recombineExportRules: (options: {
    dialect: string; mode: string; colours: string; onUnexportable: string;
    minTagCount: number; includeDisabled: boolean; includeComments: boolean;
    disabledRules: string[]; enabledExtraRules: string[];
  }) => invoke<RuleExportResult>("recombine_export_rules", { options }),

  /** The conflict rules, each with what it rests on. */
  recombineConflictRules: () => invoke<ConflictRuleInfo[]>("recombine_conflict_rules"),

  /** Swap the named components across a corpus, then resolve what no longer fits. */
  recombineRun: (args: {
    corpusLines: string[];
    options: {
      count: number; seed: number; vary: string[]; pinnedCharacter: string[];
      pinPolicy: string; independentDonors: boolean; outfitPieces: boolean; conflictsEnabled: boolean;
      disabledRules: string[]; enabledExtraRules: string[]; dedupeCorpus: boolean;
      replaceUnclassified: boolean;
      keepQuality: boolean; excludeTags: string[];
      excludeContains: string[]; excludeExceptions: string[]; minorTagCap: number;
      decolour: { enabled: boolean; stripPatterns: boolean; stripMaterials: boolean };
      recolour: { enabled: boolean; donorRatio: number; minTagCount: number };
    };
  }) => invoke<RecombineRunResult>("recombine_run", args),

  // Unified settings & 1-time migration
  getSettings: () =>
    invoke<AppSettings>("get_settings"),

  updateSettings: (settings: AppSettings) =>
    invoke<AppSettings>("update_settings", { settings }),

  patchSettings: (patch: DeepPartial<AppSettings>) =>
    invoke<AppSettings>("patch_settings", { patch }),

  migrateFrontendSettings: (payload: Record<string, unknown>) =>
    invoke<AppSettings>("migrate_frontend_settings", { payload }),

  // Workshop batch & reach
  runWorkshopBatch: (request: WorkshopBatchRequest) =>
    invoke<WorkshopBatchResult>("run_workshop_batch", { request }),

  computeReach: (uniqueTags: string[]) =>
    invoke<Record<string, number>>("compute_reach", { uniqueTags }),

  // Mobile server
  updateMobileServer: (settings: MobileServerSettings, recentFolders: string[]) =>
    invoke<MobileServerStatus>("update_mobile_server", { settings, recentFolders }),

  getLocalIp: () =>
    invoke<string>("get_local_ip"),

  /** Whether the mobile server asks for a password (kept in the OS keychain). */
  mobilePasswordSet: () =>
    invoke<boolean>("mobile_password_set"),

  /** Set the mobile server's password; "" removes it. Applies to the running server at once. */
  setMobilePassword: (password: string) =>
    invoke<void>("set_mobile_password", { password }),

  // NAS feed server (nas-feed/): address + token in the OS keychain, "Move to NAS" uploads
  nasLoadConfig: () =>
    invoke<NasConfig>("nas_load_config"),

  nasSaveConfig: (config: NasConfig) =>
    invoke<void>("nas_save_config", { config }),

  /** The server's top folders; also the connection test. */
  nasRoots: () =>
    invoke<string[]>("nas_roots"),

  nasSubfolders: (path: string) =>
    invoke<{ path: string; name: string }[]>("nas_subfolders", { path }),

  /** Subfolders of `path` with their image counts; the drives when `path` is omitted. */
  folderTree: (path?: string) =>
    invoke<FolderNode[]>("folder_tree", { path: path ? toBackendPath(path) : null }),

  /** `folder` is a folder on the server (its own path spelling, created if missing). */
  nasMove: (paths: string[], folder: string, deleteLocal: boolean) =>
    invoke<NasMoveResult>("nas_move", { paths: toBackendPaths(paths), folder, deleteLocal }),
};

/** One subfolder in the Open Folder tree. */
export interface FolderNode {
  path: string;
  name: string;
  /** Images directly inside. */
  images: number;
  hasChildren: boolean;
}

/** Re-read the NAS mapping (after the settings change, and at start). */
export const refreshNasMapping = async (): Promise<void> => {
  try {
    const c = await api.nasLoadConfig();
    nasLocalKey = c?.localRoot && c?.remoteRoot ? toBackendPath(c.localRoot).replace(/\/+$/, "").toLowerCase() : null;
  } catch {
    nasLocalKey = null;
  }
};

/** The NAS mapping's folder on this PC, or null. */
export const nasLocalRoot = async (): Promise<string | null> => {
  try {
    const c = await api.nasLoadConfig();
    return c?.localRoot && c?.remoteRoot ? toBackendPath(c.localRoot).replace(/\/+$/, "") : null;
  } catch {
    return null;
  }
};

export interface NasConfig {
  url: string;
  token: string;
  /** A server folder as this PC sees it through a network drive, e.g. `Z:/home/Photos/comfy`. */
  localRoot: string;
  /** The same folder on the server, e.g. `/images`. Folders opened below `localRoot` are read through the server. */
  remoteRoot: string;
}

export interface NasMoveResult {
  moved: { from: string; to: string }[];
  failed: { path: string; error: string }[];
}

export type Api = typeof api;
