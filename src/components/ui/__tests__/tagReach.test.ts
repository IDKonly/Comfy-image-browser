import { describe, it, expect, vi, afterEach } from "vitest";
import { renderHook, waitFor } from "@testing-library/react";
import { api } from "../../../api";
import { useTagReach } from "../tagReach";

describe("useTagReach", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("falls back to synchronous computeReach when api.computeReach returns undefined", async () => {
    // setup.ts mocks @tauri-apps/api/core invoke as vi.fn() returning undefined.
    const tags = ["hair", "long hair", "blue hair", "smile"];
    const { result } = renderHook(() => useTagReach(tags));

    await waitFor(() => {
      expect(result.current.get("hair")).toBe(3);
    });
    expect(result.current.get("long hair")).toBe(1);
    expect(result.current.get("smile")).toBe(1);
  });

  it("falls back to synchronous computeReach when api.computeReach throws synchronously", async () => {
    vi.spyOn(api, "computeReach").mockImplementation(() => {
      throw new Error("sync ipc failure");
    });

    const tags = ["eyes", "blue eyes", "smile"];
    const { result } = renderHook(() => useTagReach(tags));

    await waitFor(() => {
      expect(result.current.get("eyes")).toBe(2);
    });
    expect(result.current.get("blue eyes")).toBe(1);
    expect(result.current.get("smile")).toBe(1);
  });

  it("falls back to synchronous computeReach when api.computeReach rejects", async () => {
    vi.spyOn(api, "computeReach").mockRejectedValue(new Error("async ipc failure"));

    const tags = ["dress", "red dress"];
    const { result } = renderHook(() => useTagReach(tags));

    await waitFor(() => {
      expect(result.current.get("dress")).toBe(2);
    });
    expect(result.current.get("red dress")).toBe(1);
  });

  it("uses IPC results when api.computeReach resolves with a valid map", async () => {
    vi.spyOn(api, "computeReach").mockResolvedValue({
      hair: 42,
      smile: 7,
    });

    const tags = ["hair", "smile"];
    const { result } = renderHook(() => useTagReach(tags));

    await waitFor(() => {
      expect(result.current.get("hair")).toBe(42);
    });
    expect(result.current.get("smile")).toBe(7);
  });

  it("returns an empty map for empty uniqueTags without calling api.computeReach", () => {
    const spy = vi.spyOn(api, "computeReach");
    const { result } = renderHook(() => useTagReach([]));

    expect(result.current.size).toBe(0);
    expect(spy).not.toHaveBeenCalled();
  });
});
