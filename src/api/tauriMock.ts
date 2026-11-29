import { mockIPC, mockWindows, mockConvertFileSrc } from "@tauri-apps/api/mocks";
import { computeReach } from "../components/ui/tagReach";
import {
  DEFAULT_NSFW_TAGS,
  DEFAULT_PIPELINE_SETTINGS,
  DEFAULT_RECOMBINER_SETTINGS,
  DEFAULT_SHORTCUTS,
} from "../store/types";
import { DEFAULT_WORKSHOP_FILTER } from "../store/slices/workshopSlice";
import type { AppSettings } from "./index";

const createDefaultMockSettings = (): AppSettings => ({
  version: 1,
  migratedSources: { backendLegacyV1: true, frontendLocalstorageV1: false },
  session: {
    folderPath: null,
    recentFolders: [],
    favoriteFolders: [],
    folderPositions: {},
    currentIndex: 0,
  },
  viewer: {
    shortcuts: { ...DEFAULT_SHORTCUTS },
    viewMode: "Single",
    batchMode: false,
    batchSubMode: "grid",
    compareFollow: false,
    recursive: false,
    sortMethod: "NameAsc",
    imageCacheSize: 5,
    sidebarWidth: 288,
    peakingColumns: 4,
    singleSidebarWidth: 288,
    singleColumns: 2,
    batchSidebarWidth: 288,
    batchColumns: 2,
    graphMetadataFallback: true,
  },
  mobileServer: {
    enabled: false,
    port: 4882,
    localOnly: true,
    authorizedFolders: [],
    nsfwTags: [...DEFAULT_NSFW_TAGS],
  },
  nas: { url: "", localRoot: "", remoteRoot: "", lastFolder: "", deleteLocal: false },
  workshop: {
    filter: structuredClone(DEFAULT_WORKSHOP_FILTER),
    filterSavedAt: 0,
    threshold: 0.5,
    recursive: false,
    similaritySearchNumTags: 2,
    searchAuthFolders: false,
  },
  classifier: {
    subsets: [],
    wordGroups: [],
    registers: [],
    lastPreset: "",
    tagFontSize: 12,
    presets: {},
  },
  pipeline: { ...DEFAULT_PIPELINE_SETTINGS },
  recombiner: { ...DEFAULT_RECOMBINER_SETTINGS },
  aiComposer: {
    count: 200,
    pairShare: 0.5,
    explore: 0.15,
    antiNear: true,
    character: "",
    must: "",
    ban: "",
    boost: "",
    python: "",
    useWorkshopFilter: false,
    comfyUrl: "http://127.0.0.1:8188",
    comfyTemplate: "",
    comfySubfolder: "auto screening/v3auto/{date}",
    comfySize: "template",
    autoSendComfy: false,
  },
  batchCrop: { recentGrids: [], recentRatios: [] },
});

const isPlainObj = (v: unknown): v is Record<string, any> =>
  Boolean(v) && typeof v === "object" && !Array.isArray(v);

const deepMergeMock = (dst: any, src: any): any => {
  if (!isPlainObj(dst) || !isPlainObj(src)) return src;
  const out: Record<string, any> = { ...dst };
  for (const [k, v] of Object.entries(src)) {
    out[k] = isPlainObj(out[k]) && isPlainObj(v) ? deepMergeMock(out[k], v) : structuredClone(v);
  }
  return out;
};

// Inject Tauri API mocks in browser environment (e.g. Playwright audit or standard web browser)
if (typeof window !== "undefined" && !(window as any).__TAURI_INTERNALS__) {
  console.log("[Mock] Injecting Tauri API Mocks for Browser Context...");
  mockWindows("main");
  mockConvertFileSrc("windows");

  // Large-folder mode, for measuring the library at scale in a browser: `?mockImages=30000`
  // makes scan_directory list that many images, with SDXL-shaped sizes, runs of shared prompts
  // (so Batch mode has batches), and thumbnails drawn as SVG in the image's own proportions.
  // The full-size image of each mock entry is one of the real renders in test/ (served by vite),
  // under a query unique to the entry, so the browser decodes and caches it as a separate image —
  // what memory over a long session depends on. Thumbnails stay SVG.
  const MOCK_N = parseInt(new URLSearchParams(window.location.search).get("mockImages") || "0", 10);
  const MOCK_FILES: [string, number, number][] = [
    ["2026-02-06_165524_00003.png", 1248, 1608],
    ["30628fdff2b4b4767f6b27927de6c9f0a52789468fd1fc5bcd07ab0fd7c09b28.png", 1536, 1536],
    ["9c31f0e4b46475d42d7012a7a7e975e8af6a968f68aedbbc9a809059f51425ac.jpg", 1024, 1536],
    ["zit__00095_.png", 1080, 1920],
  ];
  const mockIndexOf = (p: string) => { const m = /mock_(\d+)\.png/.exec(p || ""); return m ? parseInt(m[1], 10) : -1; };
  const mockDims = (i: number): [number, number] => { const f = MOCK_FILES[i % MOCK_FILES.length]; return [f[1], f[2]]; };
  if (MOCK_N) {
    const internals = (window as any).__TAURI_INTERNALS__;
    const assetUrl = internals.convertFileSrc;
    internals.convertFileSrc = (filePath: string, protocol?: string) => {
      const p = filePath.replace(/\\/g, "/");
      const i = mockIndexOf(p);
      if (i < 0) return assetUrl(filePath, protocol);
      if (!p.includes("/.thumbs/")) return `/test/${MOCK_FILES[i % MOCK_FILES.length][0]}?mock=${i}`;
      const [w, h] = mockDims(i);
      const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${w / 4}" height="${h / 4}"><rect width="100%" height="100%" fill="hsl(${(i * 47) % 360} 35% 30%)"/>`
        + `<text x="50%" y="50%" fill="white" font-size="28" font-family="sans-serif" text-anchor="middle">${i}</text></svg>`;
      return "data:image/svg+xml;utf8," + encodeURIComponent(svg);
    };
  }
  
  let mockSettings = createDefaultMockSettings();

  mockIPC((cmd, args: any) => {
    console.log(`[Mock IPC] Command: ${cmd}`, args);

    // Unified settings.json commands
    if (cmd === "get_settings") {
      return structuredClone(mockSettings);
    }
    if (cmd === "update_settings") {
      mockSettings = structuredClone(args?.settings ?? mockSettings);
      return structuredClone(mockSettings);
    }
    if (cmd === "patch_settings") {
      mockSettings = deepMergeMock(mockSettings, args?.patch ?? {});
      return structuredClone(mockSettings);
    }
    if (cmd === "migrate_frontend_settings") {
      mockSettings.migratedSources.frontendLocalstorageV1 = true;
      return structuredClone(mockSettings);
    }

    // Workshop batch & reach
    if (cmd === "run_workshop_batch") {
      return { totalLines: 0, cleanedLines: 0, savedFiles: [], laneCounts: null, registerCounts: null };
    }
    if (cmd === "compute_reach") {
      return Object.fromEntries(computeReach(args?.uniqueTags ?? []));
    }
    
    // Tauri File System Plugin Mocking
    // A browser has no native file picker, so the Toolkit's Files/Folder buttons would be
    // dead ends here. Hand back plausible paths instead, so those panels can be driven.
    if (cmd === "plugin:dialog|open") {
      const opts = args?.options ?? args ?? {};
      if (opts.directory) return "E:/output/2026-09-20";
      const picked = ["E:/output/2026-09-20/2026-09-20_142336.png"];
      return opts.multiple ? picked : picked[0];
    }
    if (cmd === "plugin:dialog|save") {
      const opts = args?.options ?? args ?? {};
      return opts.defaultPath || "export.txt";
    }
    if (cmd === "plugin:dialog|confirm") return true;

    if (cmd === "plugin:fs|exists") return false;
    if (cmd === "plugin:fs|mkdir") return null;
    if (cmd === "plugin:fs|read_dir") return [];
    if (cmd === "plugin:fs|read_text_file") return "";
    if (cmd === "plugin:fs|write_text_file") return null;
    
    // App Command Mocks
    if (cmd === "scan_directory") {
      if (MOCK_N) {
        const folder = String(args?.path || "E:/output/mock").replace(/\\/g, "/");
        const images = Array.from({ length: MOCK_N }, (_, i) => ({
          path: `${folder}/mock_${String(i).padStart(6, "0")}.png`,
          name: `mock_${String(i).padStart(6, "0")}.png`,
          mtime: 1789000000 + i,
          size: 1_500_000,
        }));
        return { folder, images, initial_index: 0 };
      }
      return { folder: "", images: [], initial_index: 0 };
    }
    if (cmd === "index_folder") return 0;

    // Open Folder's tree. Without this the dialog has no drives to show, so neither the
    // tree nor Favorites' jump-into-it could be exercised in a browser. A fixed two-drive
    // shape, deep enough that revealing a favourite has parents to open.
    if (cmd === "folder_tree") {
      const node = (path: string, images = -1, hasChildren = true) => ({
        path, name: path.replace(/\/+$/, "").split("/").pop() || path, images, hasChildren,
      });
      const path = args?.path ? String(args.path).replace(/\\/g, "/").replace(/\/+$/, "") : null;
      if (!path) return [node("C:/"), node("E:/")];
      const kids: Record<string, string[]> = {
        "C:": ["Users", "Program Files"],
        "E:": ["ComfyUI", "GEMINI workspace"],
        "E:/ComfyUI": ["output", "models"],
        "E:/ComfyUI/output": ["2026-10-17", "_Keep", "_Trash", "auto screening"],
        "E:/ComfyUI/output/auto screening": ["_Keep"],
      };
      return (kids[path] ?? []).map(name => {
        const child = `${path}/${name}`;
        return node(child, kids[child] ? -1 : 1719, !!kids[child]);
      });
    }
    if (cmd === "get_thumbnail") {
      const p = String(args?.path || "").replace(/\\/g, "/");
      if (MOCK_N) return p.replace(/\/(mock_\d+\.png)$/, "/.thumbs/$1");
      return p;
    }
    if (cmd === "get_image_dimensions") {
      return (args?.paths ?? []).map((p: string) => { const i = mockIndexOf(p); return i < 0 ? [0, 0] : mockDims(i); });
    }
    // Four-image batches, like a generator run with batch size 4. `get_batch_keys` answers in the
    // order asked (api.getBatchKeys reads it by index); a by-path object left every key unset, so
    // Batch mode showed every mock image as a batch of one.
    if (cmd === "get_batch_keys") {
      return (args?.paths ?? []).map((p: string) => {
        if (!MOCK_N) return 0;
        const i = mockIndexOf(p);
        return i < 0 ? 0 : Math.floor(i / 4) + 1;
      });
    }
    if (cmd === "get_prompts_map_by_paths") {
      const out: Record<string, string | null> = {};
      for (const p of args?.paths ?? []) {
        const i = mockIndexOf(p);
        out[p] = MOCK_N && i >= 0 ? `1girl, prompt number ${Math.floor(i / 4)}, `.repeat(12) : null;
      }
      return out;
    }
    if (cmd === "get_all_prompts") return [];

    // Toolkit → Shrink. Enough shape for the panel to render a realistic report in a browser:
    // some files shrink, some have no recorded prompt, one is already damaged.
    if (cmd === "scan_paths") {
      return Array.from({ length: 6 }, (_, i) => ({
        path: `E:/output/2026-09-20/2026-09-20_14${20 + i}36.png`,
        name: `2026-09-20_14${20 + i}36.png`,
        mtime: 1789881837 + i,
        size: 3_900_000 + i * 1000,
      }));
    }
    if (cmd === "shrink_metadata") {
      const paths: string[] = args?.paths ?? [];
      const shrunk = Math.max(0, paths.length - 2);
      return {
        scanned: paths.length,
        shrunk,
        origBytes: shrunk * 3_900_000,
        newBytes: shrunk * 1_000_000,
        skipped: { noParameters: Math.min(1, paths.length), noQueueNode: Math.min(1, paths.length) },
        errorCount: 0,
        errors: [],
        warnings: [],
        samples: paths.slice(0, shrunk).map(path => ({
          path, origSize: 3_900_000, newSize: 1_000_000,
        })),
      };
    }
    if (cmd === "generate_wildcards") return [];
    if (cmd === "classify_prompts_command") return [];
    if (cmd === "get_tag_suggestions") return [];
    if (cmd === "mobile_password_set") return false;
    if (cmd === "set_mobile_password") return null;
    if (cmd === "preview_auto_classify") return { total_moved: 0, folder_summary: {} };

    // Recombiner. The lexicon is pure Rust string work, so the browser can only report the
    // degraded shape — an empty catalog and no decompositions — which is the state the panel
    // must render without crashing.
    if (cmd === "recombine_lexicon_catalog") {
      return { components: [], dictInstalled: false };
    }
    if (cmd === "recombine_decompose") return [];
    if (cmd === "recombine_conflict_rules") return [];
    if (cmd === "recombine_detect_injections") return [];
    if (cmd === "recombine_workflow_injections") return [];
    if (cmd === "recombine_export_rules") {
      return { text: "", rulesWritten: 0, lines: 0, skipped: [], coloursPatch: null };
    }
    if (cmd === "recombine_run") {
      return {
        prompts: [],
        stats: {
          corpusLines: 0, distinctLines: 0, duplicateRate: 0, coverage: 0, coherence: 0,
          contradictions: 0, novelty: 0, novelOutfits: 0, avgTags: 0, conflictsResolved: 0, decoloured: 0, recoloured: 0, leftBare: 0, pinUnseen: 0,
          dictInstalled: false,
        },
      };
    }

    // Tag dictionary. The browser context has no app data folder, so the mock reports the
    // uninstalled state — which is also the state the rule UI must degrade to gracefully.
    if (cmd === "tag_dict_status") {
      return {
        installed: false,
        path: "(browser mock)",
        tagCount: 0,
        aliasCount: 0,
        updatedAt: null,
        sourceUrl: "https://raw.githubusercontent.com/DominikDoom/a1111-sd-webui-tagcomplete/main/tags/danbooru.csv",
      };
    }
    // Mirrors the backend's no-dictionary path: facts come back, but with no opinion on
    // category or identity, so every rule count reads zero exactly as a run would.
    if (cmd === "tag_dict_classify") {
      return (args?.tags ?? []).map((tag: string) => ({
        tag, category: "general", count: 0, identityGroup: null, facet: null,
      }));
    }
    if (cmd === "tag_rule_catalog") {
      return {
        categories: [
          { id: "character", label: "Character", hint: "Named characters" },
          { id: "copyright", label: "Series", hint: "Franchise names" },
          { id: "artist", label: "Artist", hint: "Artist and circle names" },
          { id: "meta", label: "Meta", hint: "highres, absurdres" },
          { id: "quality", label: "Quality", hint: "masterpiece, best quality" },
          { id: "syntax", label: "Syntax", hint: "<lora:x:1>" },
          { id: "unknown", label: "Unknown", hint: "Not in the dictionary" },
        ],
        identityGroups: [
          { id: "hair", label: "Hair", hint: "blonde hair, twintails" },
          { id: "eyes", label: "Eyes", hint: "blue eyes, heterochromia" },
          { id: "kemonomimi", label: "Ears & tails", hint: "cat ears, fox tail" },
          { id: "body", label: "Body", hint: "large breasts, petite" },
          { id: "skin", label: "Skin", hint: "dark skin" },
          { id: "count", label: "Cast size", hint: "1girl, 2girls" },
        ],
        facets: [
          { id: "color:hair", label: "Hair colour", hint: "blonde hair, black hair" },
          { id: "color:eyes", label: "Eye colour", hint: "blue eyes, red eyes" },
        ],
      };
    }

    // Remaining api/index.ts commands (non-crashing browser defaults)
    if (cmd === "update_scan_focus" || cmd === "set_graph_metadata_fallback" || cmd === "copy_image_to_clipboard"
        || cmd === "clear_database" || cmd === "write_filter_file" || cmd === "save_to_file"
        || cmd === "pipeline_save_file" || cmd === "nas_save_config") {
      return null;
    }
    if (cmd === "delete_to_trash" || cmd === "move_to_keep" || cmd === "move_files_to_folder") {
      return {
        moved: (args?.paths ?? []).map((p: string) => ({ from: p, to: p })),
        failed: [],
      };
    }
    if (cmd === "update_mobile_server") {
      const enabled = Boolean(args?.settings?.enabled);
      return {
        running: enabled,
        boundPort: enabled ? (args?.settings?.port ?? 4882) : null,
        localOnly: Boolean(args?.settings?.localOnly ?? true),
        url: null,
        lastError: null,
      };
    }
    if (cmd === "search_advanced_images") return [];
    if (cmd === "search_similar_images") return { images: [], matched_tags: [] };
    if (cmd === "get_metadata") {
      return {
        prompt: null, enhanced_prompt: null, negative_prompt: null,
        steps: null, sampler: null, cfg: null, seed: null, model: null, raw: "",
      };
    }
    if (cmd === "get_workflow_summary") return { available: false, source: "", nodes: [] };
    if (cmd === "pair_images_by_prompt") {
      return { pairs: [], unmatched_b: [], matched: 0, without_prompt: 0, excluded_overlap: 0, skipped_unindexed: 0 };
    }
    if (cmd === "undo_move") return args?.originalPath ?? null;
    if (cmd === "auto_classify") return { total_moved: 0, folder_summary: {} };
    if (cmd === "classify_nsfw") return { moved: 0, scanned: 0 };
    if (cmd === "get_filter_options") return { models: [], samplers: [] };
    if (cmd === "get_db_status") return { total_images: 0, folder_images: 0, samples: [], db_path: "(browser mock)" };
    if (cmd === "get_logs") return "";
    if (cmd === "process_batch_crop") return [];
    if (cmd === "read_filter_file") return "";
    if (cmd === "tag_dict_download") {
      return {
        installed: false,
        path: "(browser mock)",
        tagCount: 0,
        aliasCount: 0,
        updatedAt: null,
        sourceUrl: "https://raw.githubusercontent.com/DominikDoom/a1111-sd-webui-tagcomplete/main/tags/danbooru.csv",
      };
    }
    if (cmd === "get_tag_counts") return {};
    if (cmd === "compare_tags") return [];
    if (cmd === "classify_nsfw_lines") return (args?.lines ?? []).map(() => false);
    if (cmd === "classify_registers_command") return (args?.lines ?? []).map(() => 0);
    if (cmd === "convert_to_webp") {
      const paths: string[] = args?.paths ?? [];
      return { converted: paths.map(p => p.replace(/\.[^./\\]+$/, "") + ".webp"), skipped: [], errors: [] };
    }
    if (cmd === "convert_to_png") {
      const paths: string[] = args?.paths ?? [];
      return { converted: paths.map(p => p.replace(/\.[^./\\]+$/, "") + ".png"), skipped: [], errors: [] };
    }
    if (cmd === "get_local_ip") return "127.0.0.1";
    if (cmd === "nas_load_config") return { url: "", token: "", localRoot: "", remoteRoot: "" };
    if (cmd === "nas_roots") return [];
    if (cmd === "nas_subfolders") return [];
    if (cmd === "nas_move") return { moved: [], failed: [] };

    // api/v3.ts commands
    if (cmd === "v3_produce") return [];
    if (cmd === "v3_cancel") return null;
    if (cmd === "v3_unload_vram") return { unloaded: true };
    if (cmd === "v3_retrain_status") {
      return {
        active_model: { loras: [], corpus: "" },
        snapshots: [],
        policy: {
          exploit: { w_ts: 0.3, w_keep: 0.7, w_fail: 0.6, w_ml_step: 0.8, novel_bonus: 1.4 },
          explore_arms: {},
          arm_stats: {},
        },
        folders: [],
        history: [],
      };
    }
    if (cmd === "v3_mark_sorted_folder") return { path: String(args?.folder ?? ""), done: Boolean(args?.done) };
    if (cmd === "v3_retrain_run") {
      return { status: "rejected", reasons: ["Unavailable in browser mock"], snapshot_dir: null, metrics: {} };
    }
    if (cmd === "v3_retrain_rollback") {
      return { status: "rolled_back", restored: String(args?.snapshot ?? ""), backup: "" };
    }
    if (cmd === "v3_comfy_status") {
      return {
        reachable: false,
        url: String(args?.url ?? "http://127.0.0.1:8188"),
        running: 0,
        pending: 0,
        default_template_ready: false,
        error: "ComfyUI unavailable in browser mock",
      };
    }
    if (cmd === "v3_comfy_send") {
      return {
        queued: 0,
        failed: 0,
        total: Array.isArray(args?.prompts) ? args.prompts.length : 0,
        subfolder: String(args?.subfolder ?? ""),
        url: String(args?.url ?? "http://127.0.0.1:8188"),
        prompt_ids: [],
        errors: [],
      };
    }
    
    return null;
  }, { shouldMockEvents: true });
}
