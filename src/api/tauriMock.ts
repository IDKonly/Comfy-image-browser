import { mockIPC, mockWindows, mockConvertFileSrc } from "@tauri-apps/api/mocks";

// Inject Tauri API mocks in browser environment (e.g. Playwright audit or standard web browser)
if (typeof window !== "undefined" && !(window as any).__TAURI_INTERNALS__) {
  console.log("[Mock] Injecting Tauri API Mocks for Browser Context...");
  mockWindows("main");
  mockConvertFileSrc("windows");

  // Large-folder mode, for measuring the library at scale in a browser: `?mockImages=30000`
  // makes scan_directory list that many images, with SDXL-shaped sizes, runs of shared prompts
  // (so Batch mode has batches), and thumbnails drawn as SVG in the image's own proportions.
  const MOCK_N = parseInt(new URLSearchParams(window.location.search).get("mockImages") || "0", 10);
  const MOCK_DIMS: [number, number][] = [[832, 1216], [1152, 896], [1024, 1024], [768, 1344], [832, 1216], [1216, 832]];
  const mockIndexOf = (p: string) => { const m = /mock_(\d+)\.png/.exec(p || ""); return m ? parseInt(m[1], 10) : -1; };
  const mockDims = (i: number) => MOCK_DIMS[i % MOCK_DIMS.length];
  if (MOCK_N) {
    const internals = (window as any).__TAURI_INTERNALS__;
    const assetUrl = internals.convertFileSrc;
    internals.convertFileSrc = (filePath: string, protocol?: string) => {
      const i = mockIndexOf(filePath.replace(/\\/g, "/"));
      if (i < 0) return assetUrl(filePath, protocol);
      const [w, h] = mockDims(i);
      const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${w / 4}" height="${h / 4}"><rect width="100%" height="100%" fill="hsl(${(i * 47) % 360} 35% 30%)"/>`
        + `<text x="50%" y="50%" fill="white" font-size="28" font-family="sans-serif" text-anchor="middle">${i}</text></svg>`;
      return "data:image/svg+xml;utf8," + encodeURIComponent(svg);
    };
  }
  
  mockIPC((cmd, args: any) => {
    console.log(`[Mock IPC] Command: ${cmd}`, args);
    
    // Tauri Store Plugin Mocking (v2 uses array [value, exists] for internal IPC returns)
    if (cmd === "plugin:store|get") {
      const key = args?.key;
      const storePath = args?.path;
      
      if (storePath?.includes(".settings.json")) {
        if (key === "workshop_threshold") return [0.5, true];
        if (key === "workshop_max_words") return [3, true];
        if (key === "workshop_min_tags") return [2, true];
        if (key === "workshop_max_depth") return [4, true];
        if (key === "workshop_recursive") return [false, true];
        if (key === "workshop_simple_mode") return [false, true];
        if (key === "workshop_filter") return [null, true];
      }
      
      if (storePath?.includes(".tag_classifier.json")) {
        if (key === "last_preset") return ["default", true];
        if (key === "subsets") return [[{ id: 1, name: "Characters", keywords: [], excludeKeywords: [] }], true];
        if (key === "wordGroups") return [[], true];
      }

      return [undefined, false];
    }
    
    if (cmd === "plugin:store|load") return 1;
    if (cmd === "plugin:store|get_store") return null;
    if (cmd === "plugin:store|set") return null;
    if (cmd === "plugin:store|save") return null;
    
    // Tauri File System Plugin Mocking
    if (cmd === "plugin:fs|exists") return false;
    if (cmd === "plugin:fs|mkdir") return null;
    if (cmd === "plugin:fs|read_dir") return [];
    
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
    if (MOCK_N && cmd === "get_thumbnail") return String(args?.path || "");
    if (MOCK_N && cmd === "get_image_dimensions") {
      return (args?.paths ?? []).map((p: string) => { const i = mockIndexOf(p); return i < 0 ? [0, 0] : mockDims(i); });
    }
    if (MOCK_N && (cmd === "get_prompts_map_by_paths" || cmd === "get_batch_keys")) {
      // Four-image batches, like a generator run with batch size 4.
      const out: Record<string, any> = {};
      for (const p of args?.paths ?? []) {
        const i = mockIndexOf(p);
        out[p] = cmd === "get_batch_keys" ? Math.floor(i / 4) + 1 : `1girl, prompt number ${Math.floor(i / 4)}, `.repeat(12);
      }
      return out;
    }
    if (cmd === "get_all_prompts") return [];
    if (cmd === "generate_wildcards") return [];
    if (cmd === "classify_prompts_command") return [];
    if (cmd === "get_tag_suggestions") return [];
    
    return null;
  }, { shouldMockEvents: true });
}
