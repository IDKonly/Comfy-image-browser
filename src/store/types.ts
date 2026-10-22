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
  /**
   * Also serve the folders recently opened in the viewer, besides the library folders. Unset
   * (every setting saved before it existed) means yes, which is how it always behaved.
   */
  shareRecentFolders?: boolean;
}

/** The recent folders the mobile server gets: none when sharing them is switched off. */
export const sharedRecentFolders = (settings: MobileServerSettings, recentFolders: string[]): string[] =>
  settings.shareRecentFolders === false ? [] : recentFolders;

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

// --- Recombiner -----------------------------------------------------------
// The mechanical counterpart to the Generator: decompose a prompt into components, then
// change them one at a time. Mirrors src-tauri/src/wildcard/recombine/.

/** One component the lexicon can assign, as the backend describes it. */
export interface ComponentInfo {
  id: string;
  label: string;
  hint: string;
  /** False for `quality` and `unclassified`, which are carried through untouched. */
  varies: boolean;
}

export interface LexiconCatalog {
  components: ComponentInfo[];
  /** Without a dictionary the lexicon still runs; character names fall to `unclassified`. */
  dictInstalled: boolean;
}

/** A tag plus what the lexicon made of it. Flattened from the Rust `Assignment`. */
export interface PlacedTag {
  tag: string;
  normalized: string;
  component: string;
  secondary: string | null;
  region: string;
  role: string;
  /** Which stage claimed it — `exact`, `prefix`, `head`, `morphology`, `facet`, … */
  source: string;
}

export interface DecomposeBlock {
  component: string;
  label: string;
  tags: PlacedTag[];
}

/** How many tags each stage of the lexicon claimed. */
export interface SourceCounts {
  quality: number;
  exact: number;
  prefix: number;
  head: number;
  morphology: number;
  facet: number;
  identity: number;
  dict: number;
  none: number;
}

export interface DecomposeResult {
  line: string;
  blocks: DecomposeBlock[];
  coverage: number;
  totalTags: number;
  unclassified: number;
  sources: SourceCounts;
}

/** What a conflict rule rests on — measurement, or judgement. */
export type Evidence =
  | { kind: 'curated' }
  | { kind: 'measured'; raw: number; keep: number }
  /** Share of renders that failed with both tags, and with the rule applied. */
  | { kind: 'rendered'; conflict: number; resolved: number; pairs: number }
  | { kind: 'contradicted'; raw: number; keep: number };

export interface ConflictRuleInfo {
  id: string;
  kind: 'occlusion' | 'state' | 'exclusivity' | 'cast' | 'framing';
  evidence: Evidence;
  note: string;
  action: string;
  /** Contradicted by the corpus. Listed so the finding is not lost, but shipped off. */
  offByDefault: boolean;
}

/** One change a stage made, for the per-prompt trace. */
export interface RecombineEdit {
  /** `keep` records a decision worth showing even though nothing changed. */
  op: 'add' | 'drop' | 'replace' | 'keep';
  /** What the tag became, for `replace`. */
  to?: string | null;
  tag: string;
  ruleId: string;
  reason: string;
}

export interface StageTrace {
  stage: string;
  edits: RecombineEdit[];
}

export interface RecombinedPrompt {
  text: string;
  score: number;
  contradictions: number;
  stages: StageTrace[];
}

export interface RecombineStats {
  corpusLines: number;
  distinctLines: number;
  duplicateRate: number;
  coverage: number;
  coherence: number;
  contradictions: number;
  novelty: number;
  /** Share of dressed results whose garments, together, no corpus line wears. */
  novelOutfits: number;
  avgTags: number;
  conflictsResolved: number;
  /** Garments stripped back to a bare noun, per prompt. */
  decoloured: number;
  /** Garments given a new colour, per prompt. */
  recoloured: number;
  /** Garments the dictionary had no valid colour for. Not a failure — a bare garment
   * renders fine — but a high number means the post-count floor is too strict. */
  leftBare: number;
  /** Unseen pin-to-scene pairs per prompt. How new the pinned character is here. */
  pinUnseen: number;
  dictInstalled: boolean;
}

export interface RecombineRunResult {
  prompts: RecombinedPrompt[];
  stats: RecombineStats;
}

/** A tag on nearly every prompt — probably injected by the workflow, but only you can say. */
export interface InjectionCandidate {
  tag: string;
  count: number;
  /** Share of prompts carrying it, 0..1. */
  share: number;
  component: string;
  /** Danbooru post count, 0 when the dictionary has no row for it. */
  posts: number;
}

/** A fixed text block a ComfyUI workflow injects into every prompt. */
export interface InjectionNode {
  id: string;
  /** The node's title in the graph — whoever built the workflow wrote it, so it states intent. */
  title: string;
  classType: string;
  text: string;
  tags: string[];
  images: number;
  /** True when the text was identical across every sampled image. */
  constant: boolean;
  /** A negative-prompt node: fixed, but never part of the positive prompt. */
  negative: boolean;
}

export interface ExportSkipped {
  id: string;
  reason: string;
}

export interface RuleExportResult {
  /** The file to paste into the node's `rules` box. */
  text: string;
  rulesWritten: number;
  lines: number;
  /** Rules the DSL cannot express, each with why. Never silently dropped. */
  skipped: ExportSkipped[];
  /** Compact mode only: the Python line that extends the node's 17-colour list. */
  coloursPatch: string | null;
}

export interface RecombinerSettings {
  sourceFolder: string;
  recursive: boolean;
  /** Cap on prompts read per run — decomposition is cheap, rendering thousands is not. */
  sampleSize: number;
  /** Prompts typed in directly, used instead of the folder when non-empty. */
  pastedPrompts: string;
  /** Component ids to replace. Everything else is kept from the base line. */
  vary: string[];
  /** A character block forced into every prompt. Empty means "use the base line's". */
  pinnedCharacter: string;
  /** Whether a pinned tag may be removed by an occluder that arrived from elsewhere. */
  pinPolicy: 'occluderWins' | 'pinWins';
  /** Draw each varying component from a different line. More variety, less coherence. */
  independentDonors: boolean;
  /** When clothing varies: the donor's outfit as a template, each slot filled from another line. */
  outfitPieces?: boolean;
  conflictsEnabled: boolean;
  /** With a character pinned, also drop the source line's unclassified tags. */
  replaceUnclassified: boolean;
  /** Rule ids the user turned off, and rules that ship off but were turned on. */
  disabledRules: string[];
  enabledExtraRules: string[];
  /** Keep boosters, artists, LoRA syntax and style triggers. Off: the workflow injects
   * its own, and they say nothing about what is in the picture. */
  keepQuality: boolean;
  /** Tags to strip on the way in, whatever the lexicon makes of them — the workflow
   * injections no dictionary can recognise as such. */
  excludeTags: string;
  /** Words and phrases never wanted in a picture, matched as whole words: `inset` takes
   * `request inset`, `text` takes `english text` but not `textured blazer`. A pinned
   * character's own tags are never touched. */
  dislikeWords: string;
  /** Whole tags never wanted in a picture. */
  dislikeTags: string;
  /** Kept whatever the two dislike lists say. */
  dislikeExceptions: string;
  /** Also leave out what the Workshop's exclusion filter does (its tags, words and exceptions). */
  useWorkshopFilter?: boolean;
  /** At most this many accessory, exposure and expression tags per prompt; 0 is off. */
  minorTagCap: number;
  /** Strip hardcoded colours and patterns off the outfit. */
  decolourEnabled: boolean;
  /** Patterns pin a design down as hard as colour does, so they go by default. */
  stripPatterns: boolean;
  /** Off: a leather jacket is a different garment, not a jacket in leather colour. */
  stripMaterials: boolean;
  /** Put colour back. Needs decolour, since it only fills bare garments. */
  recolourEnabled: boolean;
  /** 1 = always copy a real outfit's palette, 0 = always build one on the colour wheel. */
  donorRatio: number;
  /** Danbooru posts a `<colour> <garment>` tag needs before it may be emitted. */
  minTagCount: number;
  count: number;
  seed: number;
  /** Which node version to write for. Extended needs the updated node installed. */
  exportDialect: 'extended' | 'legacy';
  /** Export: one line per colour vs `{color}` (needs the node's colour list extended). */
  exportMode: 'explicit' | 'compact';
  /** Every colour facets knows, or only those the dictionary vouches for on that garment. */
  exportColours: 'all' | 'dictValidated';
  /** What to do with a rule whose exception the DSL cannot express. */
  exportOnUnexportable: 'degrade' | 'skip';
}

export const DEFAULT_RECOMBINER_SETTINGS: RecombinerSettings = {
  sourceFolder: '',
  recursive: true,
  // Enough for the coverage number to settle without making the result list unscrollable.
  sampleSize: 200,
  pastedPrompts: '',
  // Character only, because that is the change this tool exists for and the one whose
  // conflicts the rules were written against. Everything else stays as the base line had it.
  vary: ['character'],
  pinnedCharacter: '',
  pinPolicy: 'occluderWins',
  independentDonors: false,
  outfitPieces: false,
  conflictsEnabled: true,
  // Off: unclassified holds good scene tags as well as the character names too new for the
  // dictionary, so clearing it is a choice the user makes when a stray name shows up.
  replaceUnclassified: false,
  disabledRules: [],
  enabledExtraRules: [],
  keepQuality: false,
  // Empty on purpose. Two folders from the same machine can have entirely different
  // injection sets, so there is no useful default — the Detect button finds this folder's.
  excludeTags: '',
  // The Workshop's exclusion lists hold two different things: what keeps a character out of a
  // shared wildcard (hair, eyes, names, `breast`, `tail`, `halo`…) and what the user does not
  // want to see at all. Recombination needs only the second — the first would strip the very
  // character a prompt is for — so these start from the Workshop's dislikes, made whole-word
  // (its substring `fat` also hit `(fate)`, `text` hit `textured blazer`), plus makeup (user,
  // 2026-10-04) and the sheet-making tags the solo screens convicted.
  dislikeWords: [
    'inset', 'program', 'software', 'text', 'censor', 'censored', 'watermark', 'speech bubble', 'logo',
    'web address', 'username', 'signature', 'artist name', 'character name', 'copyright name', 'happy birthday',
    'greyscale', 'multiple views', 'reference sheet', 'character sheet', 'color guide', 'zoom layer', 'pubic hair',
    'condom', 'futa', 'futanari', 'fat', 'makeup', 'lipstick', 'eyeshadow', 'eyeliner', 'mascara', 'lip gloss',
    'mandarin', '|', '<lora:',
  ].join(', '),
  dislikeTags: [
    'furry', 'furry female', 'furry male', 'furry with furry', 'furry with non-furry', 'body fur', 'yaoi',
    'alien', 'creature', 'mutation', 'tentacles', 'tentacle girl', 'arthropod girl', 'amputee', 'quadruple amputee',
    'hole in chest', 'hole on body', 'horse penis', 'dark anus', 'dark labia', 'long labia', 'pee', 'peeing',
    'peeing self', 'meme', 'qr code', 'pixelated', 'cover', 'cover page', 'doujin cover', 'copyright notice',
    'gameplay mechanics', 'twitter strip game', 'milestone celebration', 'thank you', 'one-hour drawing challenge',
    'dated', 'chibi', 'chibi only', 'alternate art style', 'anime coloring', 'artist self-insert',
    'red lips', 'pink lips', 'black lips', 'aqua lips', 'blue lips', 'purple lips',
  ].join(', '),
  // `:|` is a face, not wildcard syntax.
  dislikeExceptions: ':|',
  // Off until the user picks a number: a cap drops detail the scene came with. Two rounds measured
  // the gain (failure odds x0.67 and x0.57 with 40% of these tags taken out).
  minorTagCap: 0,
  decolourEnabled: false,
  stripPatterns: true,
  stripMaterials: false,
  recolourEnabled: false,
  // Half and half: the donor is safe and inherits your taste, the wheel is where the
  // surprise comes from.
  donorRatio: 0.5,
  minTagCount: 500,
  count: 40,
  // 0 = a fresh batch every run; any other value reproduces one.
  seed: 0,
  exportDialect: 'extended',
  // Compact is safe on the extended node, which knows all 52 colours.
  exportMode: 'compact',
  exportColours: 'dictValidated',
  // Degrade rather than skip: the one rule with an exception is the rule the hand-written
  // file existed to express, and its condition already excludes the excepted cases.
  exportOnUnexportable: 'degrade',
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
  /**
   * Folders pinned in the Open Folder dialog, newest first.
   *
   * Unlike `recentFolders` these are chosen, never evicted, and they are a shortcut into
   * the tree rather than a list to open from: picking one expands the drive (or the NAS
   * root) down to that folder and selects it, so browsing continues from there.
   */
  favoriteFolders: string[];
  /** Last image viewed in each folder, keyed by `folderKey`, oldest first. */
  folderPositions: Record<string, FolderPosition>;
  setFolderPath: (path: string | null) => void;
  setRecentFolders: (folders: string[]) => void;
  /** Pin the folder, or unpin it when it is already pinned. */
  toggleFavoriteFolder: (path: string) => void;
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
  /**
   * When `workshopFilter` last changed (epoch ms); 0 for a filter never set on this machine.
   * Lets the copy in `.settings.json` be told apart as older or newer — see workshopFilterSync.
   */
  workshopFilterSavedAt: number;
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
