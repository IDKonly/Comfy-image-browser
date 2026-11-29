import { invoke } from "@tauri-apps/api/core";
import { open, save, confirm } from "@tauri-apps/plugin-dialog";
import { readTextFile, writeTextFile } from "@tauri-apps/plugin-fs";

// Browser/Tauri compatibility layer for Tag Taxonomy. When running inside the
// native Tauri container these wrappers delegate to the real plugins; in a plain browser
// (audit/testing) they fall back to DOM file input/download + mock data.
// NOTE: tauriInvokeMock intentionally calls raw `invoke` (rather than the typed api layer)
// because it is a generic command dispatcher with a browser mock branch.
export const isTauri = typeof window !== 'undefined' && (window as any).__TAURI_INTERNALS__ !== undefined;

// Safe wrapper around Tauri dialogs
export const dialogOpen = async (options?: any): Promise<string | string[] | null> => {
  if (isTauri) return await open(options);

  // Web fallback: trigger standard file upload
  return new Promise((resolve) => {
    const input = document.createElement("input");
    input.type = "file";
    input.accept = ".json";
    input.onchange = (e: any) => {
      const file = e.target.files?.[0];
      if (!file) {
        resolve(null);
        return;
      }
      const reader = new FileReader();
      reader.onload = (evt) => {
        const text = evt.target?.result as string;
        (window as any).__temp_imported_json__ = text;
        resolve("browser_imported.json");
      };
      reader.readAsText(file);
    };
    input.click();
  }) as Promise<string | string[] | null>;
};

export const dialogSave = async (options?: any) => {
  if (isTauri) return await save(options);
  return options?.defaultPath || "export.json";
};

export const dialogConfirm = async (message: string) => {
  if (isTauri) return await confirm(message);
  return window.confirm(message);
};

// Safe wrapper around Tauri filesystem operations for JSON/TXT import/export
export const fsReadTextFile = async (path: string, options?: any) => {
  if (isTauri) return await readTextFile(path, options);

  if (path === "browser_imported.json") {
    return (window as any).__temp_imported_json__ || "{}";
  }
  throw new Error("File not found in browser storage");
};

export const fsWriteTextFile = async (path: string, content: string, options?: any) => {
  if (isTauri) return await writeTextFile(path, content, options);

  // Standard file download fallback for browser export
  const blob = new Blob([content], { type: "application/json" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = path.split("/").pop() || "backup.json";
  a.click();
  URL.revokeObjectURL(url);
};

// Safe wrapper around Tauri commands
export const tauriInvokeMock = async (cmd: string, args?: Record<string, any>): Promise<any> => {
  if (isTauri) {
    return await invoke(cmd, args);
  }

  // Browser fallback mockup data — DEV-only.
  if (!import.meta.env.DEV) {
    throw new Error(`Not running inside Tauri — '${cmd}' is unavailable`);
  }

  if (cmd === "get_all_prompts") {
    return [
      "1girl, masterpiece, cinematic lighting, purple eyes, long hair, beautiful face, standing, outdoors, sunset, glowing light, high detail",
      "masterpiece, best quality, scenery, mountain, snow, forest, river, morning sun, hyperrealistic, detailed background, 8k resolution",
      "1boy, solo, short black hair, blue jacket, neon city lights, night scene, rain, puddles, reflection, cinematic shot, hyper detailed",
      "1girl, solo, holding umbrella, pink dress, cherry blossoms, falling leaves, spring breeze, watercolor style, soft colors, dreamlike",
      "masterpiece, cosmic nebula, stars, galaxies, floating rocks, astronauts, space station, neon blue light, deep space exploration, cinematic"
    ] as any;
  }
  if (cmd === "generate_wildcards") {
    return [
      "1girl, purple eyes, standing, outdoors, sunset, glowing light",
      "scenery, mountain, snow, forest, river, morning sun",
      "1boy, short black hair, blue jacket, neon city lights, night scene, rain",
      "1girl, pink dress, cherry blossoms, falling leaves, spring breeze, watercolor style",
      "cosmic nebula, stars, galaxies, floating rocks, astronauts"
    ] as any;
  }
  throw new Error(`Command ${cmd} not mocked in browser`);
};
