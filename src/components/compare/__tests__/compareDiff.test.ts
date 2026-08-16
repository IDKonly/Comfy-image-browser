import { describe, it, expect } from "vitest";
import { diffPrompts, diffParams, diffWorkflows, countWorkflowDiffs } from "../utils";
import type { WorkflowNode, WorkflowSummary } from "../../../api";
import type { ImageMetadata } from "../../../store/types";

const meta = (over: Partial<ImageMetadata> = {}): ImageMetadata => ({
  prompt: null, negative_prompt: null, steps: null, sampler: null,
  cfg: null, seed: null, model: null, raw: "", ...over,
});

const node = (over: Partial<WorkflowNode> = {}): WorkflowNode => ({
  id: "1", class_type: "Node", title: "Node", values: {}, ...over,
});

const summary = (nodes: WorkflowNode[]): WorkflowSummary => ({ available: true, source: "prompt", nodes });

describe("diffPrompts", () => {
  it("separates added, removed and shared tags", () => {
    const d = diffPrompts("1girl, blue eyes, halo", "1girl, blue eyes, smile");
    expect(d.onlyA).toEqual(["halo"]);
    expect(d.onlyB).toEqual(["smile"]);
    expect(d.shared).toEqual(["1girl", "blue eyes"]);
    expect(d.identical).toBe(false);
  });

  it("ignores tag order, case and inner spacing", () => {
    const d = diffPrompts("halo, 1girl,  blue   eyes", "Blue Eyes, 1girl, halo");
    expect(d.identical).toBe(true);
    expect(d.onlyA).toEqual([]);
    expect(d.onlyB).toEqual([]);
  });

  it("isolates LoRA tokens that are not comma-separated", () => {
    const d = diffPrompts("1girl, halo<lora:a:0.5>", "1girl, halo<lora:b:0.5>");
    expect(d.onlyA).toEqual(["<lora:a:0.5>"]);
    expect(d.onlyB).toEqual(["<lora:b:0.5>"]);
    expect(d.shared).toEqual(["1girl", "halo"]);
  });

  it("treats a missing prompt as no tags", () => {
    const d = diffPrompts(null, "1girl");
    expect(d.onlyA).toEqual([]);
    expect(d.onlyB).toEqual(["1girl"]);
    expect(d.identical).toBe(false);
  });

  it("reports two empty prompts as identical", () => {
    expect(diffPrompts(null, null).identical).toBe(true);
  });
});

describe("diffParams", () => {
  it("marks rows that differ and keeps rows that match", () => {
    const rows = diffParams(
      meta({ model: "anima", steps: 30, seed: 1 }),
      meta({ model: "anima", steps: 20, seed: 2 })
    );
    const byLabel = Object.fromEntries(rows.map(r => [r.label, r]));
    expect(byLabel.Model.same).toBe(true);
    expect(byLabel.Steps).toMatchObject({ a: "30", b: "20", same: false });
    expect(byLabel.Seed).toMatchObject({ a: "1", b: "2", same: false });
  });

  it("drops rows that are empty on both sides", () => {
    const labels = diffParams(meta({ steps: 30 }), meta({ steps: 30 })).map(r => r.label);
    expect(labels).toEqual(["Steps"]);
  });

  it("shows a one-sided value against a placeholder", () => {
    const [row] = diffParams(meta({ sampler: "er_sde" }), null);
    expect(row).toMatchObject({ label: "Sampler", a: "er_sde", b: "—", same: false });
  });
});

describe("diffWorkflows", () => {
  it("is not comparable when either side has no embedded graph", () => {
    const d = diffWorkflows(summary([node()]), { available: false, source: "", nodes: [] });
    expect(d.comparable).toBe(false);
    expect(countWorkflowDiffs(d)).toBe(0);
  });

  it("reports a node that only one workflow ran", () => {
    // The motivating case: same prompt, but the second run pipes it through TIPO.
    const plain = summary([node({ id: "6", class_type: "CLIPTextEncode", title: "positive" })]);
    const tipo = summary([
      node({ id: "9", class_type: "CLIPTextEncode", title: "positive" }),
      node({ id: "89", class_type: "TIPO", title: "TIPO", values: { temperature: "0.5" } }),
    ]);

    const d = diffWorkflows(plain, tipo);
    expect(d.comparable).toBe(true);
    expect(d.onlyA).toEqual([]);
    expect(d.onlyB.map(n => n.class_type)).toEqual(["TIPO"]);
    // The CLIPTextEncode pair matched despite carrying different node ids.
    expect(d.matched).toBe(1);
    expect(countWorkflowDiffs(d)).toBe(1);
  });

  it("reports changed widget values on matched nodes", () => {
    const d = diffWorkflows(
      summary([node({ class_type: "KSampler", title: "main", values: { steps: "30", cfg: "4.5" } })]),
      summary([node({ id: "44", class_type: "KSampler", title: "main", values: { steps: "20", cfg: "4.5" } })])
    );
    expect(d.changed).toEqual([
      { classType: "KSampler", title: "main", field: "steps", a: "30", b: "20" },
    ]);
  });

  it("reports a field present on only one side of a matched node", () => {
    const d = diffWorkflows(
      summary([node({ class_type: "TIPO", title: "TIPO", values: { ban_tags: "censored" } })]),
      summary([node({ class_type: "TIPO", title: "TIPO", values: {} })])
    );
    expect(d.changed).toEqual([
      { classType: "TIPO", title: "TIPO", field: "ban_tags", a: "censored", b: null },
    ]);
  });

  it("pairs repeated nodes of the same class and title in order", () => {
    const two = (v1: string, v2: string) => summary([
      node({ id: "1", class_type: "LoraLoader", title: "LoraLoader", values: { name: v1 } }),
      node({ id: "2", class_type: "LoraLoader", title: "LoraLoader", values: { name: v2 } }),
    ]);
    const d = diffWorkflows(two("a", "b"), two("a", "c"));
    expect(d.matched).toBe(2);
    expect(d.onlyA).toEqual([]);
    expect(d.onlyB).toEqual([]);
    expect(d.changed).toEqual([
      { classType: "LoraLoader", title: "LoraLoader", field: "name", a: "b", b: "c" },
    ]);
  });

  it("finds nothing to report for two runs of the same workflow", () => {
    const graph = () => summary([
      node({ class_type: "KSampler", title: "main", values: { steps: "30" } }),
      node({ id: "2", class_type: "TIPO", title: "TIPO", values: { temperature: "0.5" } }),
    ]);
    expect(countWorkflowDiffs(diffWorkflows(graph(), graph()))).toBe(0);
  });
});
