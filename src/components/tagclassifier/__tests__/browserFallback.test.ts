import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";

const fsMocks = vi.hoisted(() => ({
  writeTextFile: vi.fn(),
  readTextFile: vi.fn(),
}));

vi.mock("@tauri-apps/plugin-fs", () => ({
  ...fsMocks,
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn(), save: vi.fn(), confirm: vi.fn(), message: vi.fn(),
}));

/** Load a fresh copy of the module with the given Tauri globals in place. */
const loadWithGlobals = async (globals: Record<string, unknown>) => {
  vi.resetModules();
  clearTauriGlobals();
  for (const [k, v] of Object.entries(globals)) (window as any)[k] = v;
  return await import("../browserFallback");
};

const clearTauriGlobals = () => {
  delete (window as any).__TAURI__;
  delete (window as any).__TAURI_INTERNALS__;
};

describe("browserFallback / isTauri probe", () => {
  beforeEach(() => { clearTauriGlobals(); localStorage.clear(); vi.clearAllMocks(); });
  afterEach(() => { clearTauriGlobals(); });

  it("is false in a plain browser with no Tauri globals", async () => {
    const { isTauri } = await loadWithGlobals({});
    expect(isTauri).toBe(false);
  });

  it("is true when __TAURI_INTERNALS__ is present", async () => {
    const { isTauri } = await loadWithGlobals({ __TAURI_INTERNALS__: { invoke: () => {} } });
    expect(isTauri).toBe(true);
  });

  it("does not depend on __TAURI__, which withGlobalTauri gates", async () => {
    const { isTauri } = await loadWithGlobals({ __TAURI_INTERNALS__: { invoke: () => {} } });
    expect(isTauri).toBe(true);
    expect((window as any).__TAURI__).toBeUndefined();
  });

  it("delegates fsReadTextFile/fsWriteTextFile in Tauri and handles browser fallback", async () => {
    const tauriMod = await loadWithGlobals({ __TAURI_INTERNALS__: {} });
    fsMocks.readTextFile.mockResolvedValueOnce('{"subsets":[]}');
    await expect(tauriMod.fsReadTextFile("preset.json")).resolves.toBe('{"subsets":[]}');
    await tauriMod.fsWriteTextFile("out.json", "{}");
    expect(fsMocks.writeTextFile).toHaveBeenCalledWith("out.json", "{}", undefined);

    const browserMod = await loadWithGlobals({});
    (window as any).__temp_imported_json__ = '{"ok":true}';
    await expect(browserMod.fsReadTextFile("browser_imported.json")).resolves.toBe('{"ok":true}');
    await expect(browserMod.fsReadTextFile("missing.json")).rejects.toThrow("File not found");
  });
});
