import React from "react";
import { render, screen, fireEvent, act } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { splitTagsFromProse, diffWorkflows } from "../utils";
import { CompareDiffPanel } from "../CompareDiffPanel";
import { ComparePane, IDENTITY_TRANSFORM } from "../ComparePane";
import { CompareView } from "../CompareView";
import { useAppStore } from "../../../store/useAppStore";
import { api } from "../../../api";
import type { WorkflowNode, WorkflowSummary } from "../../../api";

vi.mock("../../../api", () => ({
  assetSrc: (p: string, t?: number) => `asset://${p}${t ? `?t=${t}` : ""}`,
  api: {
    getMetadata: vi.fn().mockResolvedValue(null),
    getWorkflowSummary: vi.fn().mockResolvedValue(null),
    pairImagesByPrompt: vi.fn().mockResolvedValue({ pairs: [], matched: 0, unmatched_b: [], without_prompt: 0, skipped_unindexed: 0 }),
    scanPaths: vi.fn().mockResolvedValue([]),
  },
}));

vi.mock("../../Thumbnail", () => ({
  GRID_THUMB_SIZE: 512,
  PREVIEW_THUMB_SIZE: 1024,
  cachedThumbUrl: vi.fn(() => "thumb://cached"),
  requestThumbUrl: vi.fn(() => ({ url: Promise.resolve("thumb://req"), release: vi.fn() })),
  notifyMainImageChange: vi.fn(),
}));

vi.mock("../../Toast", () => ({
  useToast: () => ({ showToast: vi.fn() }),
}));

const node = (over: Partial<WorkflowNode> = {}): WorkflowNode => ({
  id: "1", class_type: "Node", title: "Node", values: {}, ...over,
});
const summary = (nodes: WorkflowNode[]): WorkflowSummary => ({ available: true, source: "prompt", nodes });

describe("M1.4 Compare utils regressions", () => {
  it("does not truncate plain lowercase long booru tags lacking sentence cues", () => {
    const res = splitTagsFromProse("1girl, standing on one leg with hands behind back, blue eyes");
    expect(res.prose).toEqual([]);
    expect(res.tags).toEqual([
      "1girl",
      "standing on one leg with hands behind back",
      "blue eyes",
    ]);
  });

  it("still separates single-paragraph prose carrying sentence cues", () => {
    const res = splitTagsFromProse(
      "1girl, blue eyes, The scene features a character with long, flowing hair, rendered in a monochrome style."
    );
    expect(res.tags).toEqual(["1girl", "blue eyes"]);
    expect(res.prose).toEqual([
      "The scene features a character with long",
      "flowing hair",
      "rendered in a monochrome style.",
    ]);
  });

  it("matches nodes with the same (class_type, title) by exact node.id before positional fallback", () => {
    const a = summary([
      node({ id: "10", class_type: "LoraLoader", title: "Lora", values: { name: "a" } }),
      node({ id: "11", class_type: "LoraLoader", title: "Lora", values: { name: "b" } }),
    ]);
    const b = summary([
      node({ id: "99", class_type: "LoraLoader", title: "Lora", values: { name: "inserted" } }),
      node({ id: "10", class_type: "LoraLoader", title: "Lora", values: { name: "a" } }),
      node({ id: "11", class_type: "LoraLoader", title: "Lora", values: { name: "b" } }),
    ]);
    const d = diffWorkflows(a, b);
    expect(d.matched).toBe(2);
    expect(d.onlyA).toEqual([]);
    expect(d.onlyB.map(n => n.id)).toEqual(["99"]);
    expect(d.changed).toEqual([]);
  });
});

describe("M1.4 CompareDiffPanel regressions", () => {
  it("includes enhancedPair differences in the Enhanced tab badge count and exposes ARIA tab roles", () => {
    render(React.createElement(CompareDiffPanel, {
      labelA: "A",
      labelB: "B",
      metaA: {
        prompt: "1girl",
        enhanced_prompt: "1girl, smile",
        negative_prompt: null, steps: null, sampler: null, cfg: null, seed: null, model: null, raw: "",
      },
      metaB: {
        prompt: "1girl",
        enhanced_prompt: "1girl, grin",
        negative_prompt: null, steps: null, sampler: null, cfg: null, seed: null, model: null, raw: "",
      },
      workflowA: null,
      workflowB: null,
      loading: false,
    }));

    expect(screen.getByRole("tablist")).toBeInTheDocument();
    const enhancedTab = screen.getByRole("tab", { name: /Enhanced/i });
    // enhancedA added=1 (smile), enhancedB added=1 (grin), enhancedPair onlyA=1 (smile) + onlyB=1 (grin) -> 4
    expect(enhancedTab).toHaveTextContent("4");
    expect(enhancedTab).toHaveAttribute("aria-selected", "false");

    fireEvent.click(enhancedTab);
    expect(enhancedTab).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("tabpanel")).toBeInTheDocument();
  });
});

describe("M1.4 ComparePane regressions", () => {
  it("clears original image when zoomed back <= 1, applies delta pan, and blurs focused select on mousedown", () => {
    let transform = { scale: 2, x: 10, y: 20 };
    const onTransform = vi.fn((updater: (p: typeof IDENTITY_TRANSFORM) => typeof IDENTITY_TRANSFORM) => {
      transform = updater(transform);
    });

    const select = document.createElement("select");
    const opt = document.createElement("option");
    opt.value = "x";
    select.appendChild(opt);
    document.body.appendChild(select);
    select.focus();
    expect(document.activeElement).toBe(select);

    const { container, rerender } = render(React.createElement(ComparePane, {
      label: "A",
      path: "C:/img/a.png",
      active: true,
      transform,
      reloadTimestamp: 0,
      onTransform,
      onActivate: vi.fn(),
      onClear: vi.fn(),
    }));

    // At scale > 1, original <img> is rendered alongside preview <img>
    expect(container.querySelectorAll("img").length).toBe(2);

    const stage = container.querySelector(".cursor-grab") as HTMLElement;
    fireEvent.mouseDown(stage, { clientX: 100, clientY: 100 });
    expect(document.activeElement).not.toBe(select);

    // Delta move (+15, -5) must add to existing (10, 20) -> (25, 15)
    fireEvent.mouseMove(window, { clientX: 115, clientY: 95 });
    expect(transform).toEqual({ scale: 2, x: 25, y: 15 });
    fireEvent.mouseUp(window);

    // Zooming back to scale <= 1 clears the original <img>
    rerender(React.createElement(ComparePane, {
      label: "A",
      path: "C:/img/a.png",
      active: true,
      transform: { scale: 1, x: 0, y: 0 },
      reloadTimestamp: 0,
      onTransform,
      onActivate: vi.fn(),
      onClear: vi.fn(),
    }));
    expect(container.querySelectorAll("img").length).toBe(1);

    select.remove();
  });
});

describe("M1.4 CompareView regressions", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useAppStore.setState({
      images: [
        { path: "C:\\a.png", name: "a.png", mtime: 1, size: 10 },
        { path: "C:\\b.png", name: "b.png", mtime: 2, size: 10 },
        { path: "C:\\c.png", name: "c.png", mtime: 3, size: 10 },
        { path: "C:\\d.png", name: "d.png", mtime: 4, size: 10 },
      ],
      compareSlots: ["C:\\a.png", "C:\\b.png", "C:\\c.png", "C:\\d.png"],
      compareActiveSlot: 0,
      comparePairing: null,
      comparePairIndex: 0,
      compareFollow: false,
      compareFollowScope: null,
    });
  });

  it("tracks two most recent active slots so 4-up can diff C <-> D and clears pairing on A/B clear", async () => {
    render(React.createElement(CompareView, { reloadTimestamp: 0 }));

    // Activate slot C (2), then slot D (3) -> Diff header should show C -> D
    await act(async () => {
      useAppStore.getState().setCompareActiveSlot(2);
    });
    await act(async () => {
      useAppStore.getState().setCompareActiveSlot(3);
    });
    // Diff header shows labelA (C) and labelB (D) next to ArrowRight
    const diffPanel = screen.getByRole("tablist").parentElement!;
    expect(diffPanel).toHaveTextContent("C");
    expect(diffPanel).toHaveTextContent("D");

    // With an active pairing, clearing slot A must clear comparePairing
    await act(async () => {
      useAppStore.getState().setComparePairing({
        origin: { kind: "folder", path: "C:\\other" },
        label: "other",
        pairs: [{ a: "C:\\a.png", b: "C:\\b.png", score: 0.8 }],
        unmatchedB: 0,
        withoutPrompt: 0,
        skippedUnindexed: 0,
      });
    });
    expect(useAppStore.getState().comparePairing).not.toBeNull();

    fireEvent.click(screen.getByTitle("Clear slot A"));
    expect(useAppStore.getState().comparePairing).toBeNull();
  });

  it("auto-reruns active comparePairing on threshold change and excludes C/D from followCandidates", async () => {
    vi.useFakeTimers();
    try {
      await act(async () => {
        useAppStore.getState().setComparePairing({
          origin: { kind: "groups", left: "C:", right: "C:" },
          label: "C: (self)",
          pairs: [{ a: "C:\\a.png", b: "C:\\b.png", score: 0.8 }],
          unmatchedB: 0,
          withoutPrompt: 0,
          skippedUnindexed: 0,
        });
      });

      render(React.createElement(CompareView, { reloadTimestamp: 0 }));

      await act(async () => {
        fireEvent.click(screen.getByText("90%"));
      });
      expect(api.pairImagesByPrompt).toHaveBeenCalledWith(expect.objectContaining({ threshold: 0.9 }));

      // Switch to Follow mode: C and D are pinned in slots 2 & 3, so followCandidates excludes them.
      await act(async () => {
        useAppStore.getState().setCompareFollow(true);
      });
      vi.mocked(api.pairImagesByPrompt).mockClear();
      await act(async () => {
        vi.advanceTimersByTime(200);
      });
      expect(api.pairImagesByPrompt).toHaveBeenCalledWith(expect.objectContaining({
        pathsB: ["C:\\a.png", "C:\\b.png"],
      }));
    } finally {
      vi.useRealTimers();
    }
  });
});
