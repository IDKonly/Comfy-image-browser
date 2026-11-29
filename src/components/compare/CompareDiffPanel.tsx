import { useMemo, useState } from "react";
import { ArrowRight, Minus, Plus, Sparkles, Workflow as WorkflowIcon } from "lucide-react";
import type { ImageMetadata } from "../../store/types";
import type { WorkflowNode, WorkflowSummary } from "../../api";
import {
  countWorkflowDiffs, diffEnhancedPrompts, diffEnhancement, diffParams, diffPrompts,
  diffWorkflows, type EnhancementDiff,
} from "./utils";

interface CompareDiffPanelProps {
  labelA: string;
  labelB: string;
  metaA: ImageMetadata | null;
  metaB: ImageMetadata | null;
  workflowA: WorkflowSummary | null;
  workflowB: WorkflowSummary | null;
  loading: boolean;
}

type Tab = "prompt" | "enhanced" | "params" | "workflow";

const TAB_LABELS: Record<Tab, string> = {
  prompt: "Prompt", enhanced: "Enhanced", params: "Params", workflow: "Workflow",
};

const SectionTitle = ({ children }: { children: React.ReactNode }) => (
  <div className="text-[9px] font-black uppercase tracking-widest text-neutral-500 mb-2">{children}</div>
);

const Empty = ({ children }: { children: React.ReactNode }) => (
  <div className="text-[10px] italic text-neutral-600 py-6 text-center">{children}</div>
);

/** Tag chips in one of the diff's two colours. */
const Chips = ({ tags, tone }: { tags: string[]; tone: "a" | "b" }) => (
  <div className="flex flex-wrap gap-1.5">
    {tags.map(tag => (
      <span
        key={tag}
        className={`text-[10px] font-mono px-2 py-0.5 rounded-md border break-all ${
          tone === "a"
            ? "bg-amber-500/10 text-amber-300 border-amber-500/20"
            : "bg-emerald-500/10 text-emerald-300 border-emerald-500/20"
        }`}
      >
        {tag}
      </span>
    ))}
  </div>
);

/** What one image's prompt enhancer did, relative to that same image's own input. */
const EnhancementCard = ({ label, diff }: { label: string; diff: EnhancementDiff }) => {
  if (!diff.available) {
    return (
      <div className="rounded-lg border border-white/5 bg-white/[0.02] p-3">
        <div className="text-[10px] font-black text-neutral-400 mb-1">{label}</div>
        <p className="text-[10px] italic text-neutral-600">No enhancer output recorded.</p>
      </div>
    );
  }
  return (
    <div className="rounded-lg border border-white/5 bg-white/[0.02] p-3 space-y-2.5">
      <div className="flex items-baseline gap-2">
        <span className="text-[10px] font-black text-neutral-200">{label}</span>
        <span className="text-[9px] font-mono text-neutral-500">
          {diff.inputCount} → {diff.enhancedCount} tags
        </span>
      </div>

      <div>
        <SectionTitle><span className="text-emerald-400">+ Added by the enhancer</span> ({diff.added.length})</SectionTitle>
        {diff.added.length > 0
          ? <Chips tags={diff.added} tone="b" />
          : <span className="text-[10px] italic text-neutral-600">nothing added</span>}
      </div>

      {diff.removed.length > 0 && (
        <div>
          <SectionTitle><span className="text-amber-400">− Dropped</span> ({diff.removed.length})</SectionTitle>
          <Chips tags={diff.removed} tone="a" />
        </div>
      )}

      {diff.prose.length > 0 && (
        <div>
          <SectionTitle>Written description</SectionTitle>
          <p className="text-[10px] leading-relaxed text-neutral-400 select-text">{diff.prose.join(", ")}</p>
        </div>
      )}
    </div>
  );
};

/** A node's widget values, shown when the node exists on only one side. */
const NodeCard = ({ node, tone }: { node: WorkflowNode; tone: "a" | "b" }) => {
  const entries = Object.entries(node.values);
  return (
    <div className={`rounded-lg border p-2.5 ${tone === "a" ? "border-amber-500/20 bg-amber-500/5" : "border-emerald-500/20 bg-emerald-500/5"}`}>
      <div className="flex items-baseline gap-2">
        <span className={`text-[10px] font-black ${tone === "a" ? "text-amber-400" : "text-emerald-400"}`}>{node.class_type}</span>
        {node.title !== node.class_type && <span className="text-[9px] text-neutral-500 truncate">{node.title}</span>}
      </div>
      {entries.length > 0 && (
        <dl className="mt-1.5 space-y-0.5">
          {entries.map(([field, value]) => (
            <div key={field} className="flex gap-2 text-[9px] font-mono">
              <dt className="text-neutral-500 shrink-0">{field}</dt>
              <dd className="text-neutral-300 break-all line-clamp-2" title={value}>{value}</dd>
            </div>
          ))}
        </dl>
      )}
    </div>
  );
};

/**
 * The reason the Compare view exists: two images from "the same prompt" usually differ in
 * ways the Inspector cannot show — a prompt-enhancer node in the middle of the graph, a
 * retuned sampler, a swapped LoRA. This panel lays those differences out per category.
 */
export const CompareDiffPanel = ({
  labelA, labelB, metaA, metaB, workflowA, workflowB, loading,
}: CompareDiffPanelProps) => {
  const [tab, setTab] = useState<Tab>("prompt");
  const [showShared, setShowShared] = useState(false);

  const prompt = useMemo(() => diffPrompts(metaA?.prompt, metaB?.prompt), [metaA, metaB]);
  const hasPromptA = !!metaA?.prompt?.trim();
  const hasPromptB = !!metaB?.prompt?.trim();
  const params = useMemo(() => diffParams(metaA, metaB), [metaA, metaB]);
  const workflow = useMemo(() => diffWorkflows(workflowA, workflowB), [workflowA, workflowB]);
  const enhancedA = useMemo(() => diffEnhancement(metaA?.prompt, metaA?.enhanced_prompt), [metaA]);
  const enhancedB = useMemo(() => diffEnhancement(metaB?.prompt, metaB?.enhanced_prompt), [metaB]);
  // Both sides ran an enhancer, so the two results are worth holding against each other.
  const enhancedPair = useMemo(
    () => diffEnhancedPrompts(metaA?.enhanced_prompt, metaB?.enhanced_prompt),
    [metaA, metaB]
  );

  const counts: Record<Tab, number> = {
    prompt: prompt.onlyA.length + prompt.onlyB.length,
    enhanced: enhancedA.added.length + enhancedA.removed.length
      + enhancedB.added.length + enhancedB.removed.length
      + (enhancedA.available && enhancedB.available
        ? enhancedPair.onlyA.length + enhancedPair.onlyB.length
        : 0),
    params: params.filter(p => !p.same).length,
    workflow: countWorkflowDiffs(workflow),
  };

  return (
    <div className="flex flex-col h-full min-h-0 bg-solid-panel border-t border-white/5">
      <div role="tablist" aria-label="Comparison categories" className="flex items-center gap-1 px-3 h-10 shrink-0 border-b border-white/5">
        {(Object.keys(TAB_LABELS) as Tab[]).map(key => (
          <button
            key={key}
            id={`compare-tab-${key}`}
            role="tab"
            aria-selected={tab === key}
            aria-controls={`compare-tabpanel-${key}`}
            onClick={() => setTab(key)}
            className={`h-7 px-3 rounded-md text-[9px] font-black uppercase tracking-wide transition-colors flex items-center gap-1.5 ${
              tab === key ? "bg-blue-600 text-white" : "text-neutral-400 hover:text-white hover:bg-white/5"
            }`}
          >
            {TAB_LABELS[key]}
            {counts[key] > 0 && (
              <span className={`px-1.5 rounded-full text-[8px] font-mono ${tab === key ? "bg-black/30" : "bg-white/10"}`}>
                {counts[key]}
              </span>
            )}
          </button>
        ))}
        <div className="ml-auto flex items-center gap-2 text-[9px] font-black uppercase tracking-widest">
          <span className="text-amber-400">{labelA}</span>
          <ArrowRight className="w-3 h-3 text-neutral-600" />
          <span className="text-emerald-400">{labelB}</span>
        </div>
      </div>

      <div
        id={`compare-tabpanel-${tab}`}
        role="tabpanel"
        aria-labelledby={`compare-tab-${tab}`}
        className="flex-1 min-h-0 overflow-y-auto scrollbar-thin p-4"
      >
        {loading ? (
          <Empty>Reading metadata…</Empty>
        ) : tab === "prompt" ? (
          // Two missing prompts compare as "identical", which read as a confident verdict about
          // images the index knows nothing about yet.
          !hasPromptA && !hasPromptB ? (
            <Empty>Neither image has a recorded prompt — it may not be indexed yet, or was saved without one.</Empty>
          ) : prompt.identical ? (
            <Empty>Both prompts carry the same tags — check the Workflow tab for what actually changed.</Empty>
          ) : (
            <div className="grid grid-cols-2 gap-4">
              {(!hasPromptA || !hasPromptB) && (
                <p className="col-span-2 text-[10px] italic text-amber-500/80">
                  {hasPromptA ? labelB : labelA} has no recorded prompt, so every tag of the other shows up as a difference.
                </p>
              )}
              <div>
                <SectionTitle>
                  <span className="text-amber-400">− Only in {labelA}</span> ({prompt.onlyA.length})
                </SectionTitle>
                <div className="flex flex-wrap gap-1.5">
                  {prompt.onlyA.map(tag => (
                    <span key={tag} className="text-[10px] font-mono px-2 py-0.5 rounded-md bg-amber-500/10 text-amber-300 border border-amber-500/20 break-all">{tag}</span>
                  ))}
                  {prompt.onlyA.length === 0 && <span className="text-[10px] italic text-neutral-600">nothing removed</span>}
                </div>
              </div>
              <div>
                <SectionTitle>
                  <span className="text-emerald-400">+ Only in {labelB}</span> ({prompt.onlyB.length})
                </SectionTitle>
                <div className="flex flex-wrap gap-1.5">
                  {prompt.onlyB.map(tag => (
                    <span key={tag} className="text-[10px] font-mono px-2 py-0.5 rounded-md bg-emerald-500/10 text-emerald-300 border border-emerald-500/20 break-all">{tag}</span>
                  ))}
                  {prompt.onlyB.length === 0 && <span className="text-[10px] italic text-neutral-600">nothing added</span>}
                </div>
              </div>
              <div className="col-span-2">
                <button
                  onClick={() => setShowShared(s => !s)}
                  className="text-[9px] font-black uppercase tracking-widest text-neutral-500 hover:text-neutral-300 transition-colors flex items-center gap-1"
                >
                  {showShared ? <Minus className="w-3 h-3" /> : <Plus className="w-3 h-3" />}
                  Shared tags ({prompt.shared.length})
                </button>
                {showShared && (
                  <div className="flex flex-wrap gap-1.5 mt-2">
                    {prompt.shared.map(tag => (
                      <span key={tag} className="text-[10px] font-mono px-2 py-0.5 rounded-md bg-white/5 text-neutral-400 break-all">{tag}</span>
                    ))}
                  </div>
                )}
              </div>
            </div>
          )
        ) : tab === "enhanced" ? (
          !enhancedA.available && !enhancedB.available ? (
            <Empty>
              <Sparkles className="w-6 h-6 mx-auto mb-2 opacity-30" />
              Neither image records what its prompt enhancer produced. A workflow can save it by
              writing the enhanced prompt into the parameters block between Size and Model.
            </Empty>
          ) : (
            <div className="space-y-4">
              <div className="grid grid-cols-2 gap-4">
                <EnhancementCard label={labelA} diff={enhancedA} />
                <EnhancementCard label={labelB} diff={enhancedB} />
              </div>

              {enhancedA.available && enhancedB.available && (
                <div className="pt-4 border-t border-white/5">
                  <SectionTitle>
                    What the sampler saw — {labelA} <ArrowRight className="w-2.5 h-2.5 inline mx-0.5" /> {labelB}
                  </SectionTitle>
                  {enhancedPair.identical ? (
                    <p className="text-[10px] italic text-neutral-600">
                      Both enhancers produced the same tags.
                    </p>
                  ) : (
                    <div className="grid grid-cols-2 gap-4">
                      <div>
                        <SectionTitle><span className="text-amber-400">− Only in {labelA}</span> ({enhancedPair.onlyA.length})</SectionTitle>
                        {enhancedPair.onlyA.length > 0
                          ? <Chips tags={enhancedPair.onlyA} tone="a" />
                          : <span className="text-[10px] italic text-neutral-600">nothing</span>}
                      </div>
                      <div>
                        <SectionTitle><span className="text-emerald-400">+ Only in {labelB}</span> ({enhancedPair.onlyB.length})</SectionTitle>
                        {enhancedPair.onlyB.length > 0
                          ? <Chips tags={enhancedPair.onlyB} tone="b" />
                          : <span className="text-[10px] italic text-neutral-600">nothing</span>}
                      </div>
                    </div>
                  )}
                </div>
              )}
            </div>
          )
        ) : tab === "params" ? (
          params.length === 0 ? (
            <Empty>No generation parameters were recorded for either image.</Empty>
          ) : (
            <div className="space-y-1.5">
              {params.map(row => (
                <div
                  key={row.label}
                  className={`grid grid-cols-[6rem_1fr_1fr] gap-3 items-baseline rounded-lg px-3 py-2 border ${
                    row.same ? "border-transparent bg-white/[0.02]" : "border-blue-500/20 bg-blue-500/5"
                  }`}
                >
                  <span className="text-[9px] font-black uppercase tracking-widest text-neutral-500">{row.label}</span>
                  <span className={`text-[10px] font-mono break-all ${row.same ? "text-neutral-400" : "text-amber-300"}`}>{row.a}</span>
                  <span className={`text-[10px] font-mono break-all ${row.same ? "text-neutral-400" : "text-emerald-300"}`}>{row.b}</span>
                </div>
              ))}
            </div>
          )
        ) : !workflow.comparable ? (
          <Empty>
            <WorkflowIcon className="w-6 h-6 mx-auto mb-2 opacity-30" />
            No embedded workflow on {workflowA?.available ? labelB : labelA}. Only images saved with their
            ComfyUI graph can be compared at the node level.
          </Empty>
        ) : countWorkflowDiffs(workflow) === 0 ? (
          <Empty>Both images ran the same {workflow.matched} nodes with identical settings.</Empty>
        ) : (
          <div className="space-y-5">
            {(workflow.onlyA.length > 0 || workflow.onlyB.length > 0) && (
              <div className="grid grid-cols-2 gap-4">
                <div>
                  <SectionTitle>
                    <span className="text-amber-400">Nodes only in {labelA}</span> ({workflow.onlyA.length})
                  </SectionTitle>
                  <div className="space-y-1.5">
                    {workflow.onlyA.map(n => <NodeCard key={`${n.class_type}-${n.id}`} node={n} tone="a" />)}
                    {workflow.onlyA.length === 0 && <span className="text-[10px] italic text-neutral-600">none</span>}
                  </div>
                </div>
                <div>
                  <SectionTitle>
                    <span className="text-emerald-400">Nodes only in {labelB}</span> ({workflow.onlyB.length})
                  </SectionTitle>
                  <div className="space-y-1.5">
                    {workflow.onlyB.map(n => <NodeCard key={`${n.class_type}-${n.id}`} node={n} tone="b" />)}
                    {workflow.onlyB.length === 0 && <span className="text-[10px] italic text-neutral-600">none</span>}
                  </div>
                </div>
              </div>
            )}

            {workflow.changed.length > 0 && (
              <div>
                <SectionTitle>Changed settings ({workflow.changed.length})</SectionTitle>
                <div className="space-y-1.5">
                  {workflow.changed.map((d, i) => (
                    <div key={`${d.classType}-${d.title}-${d.field}-${i}`} className="rounded-lg border border-white/5 bg-white/[0.02] px-3 py-2">
                      <div className="flex items-baseline gap-2 mb-1">
                        <span className="text-[10px] font-black text-neutral-200">{d.classType}</span>
                        {d.title !== d.classType && <span className="text-[9px] text-neutral-500 truncate">{d.title}</span>}
                        <span className="text-[9px] font-mono text-blue-400">· {d.field}</span>
                      </div>
                      <div className="grid grid-cols-2 gap-3">
                        <div className="text-[10px] font-mono text-amber-300 whitespace-pre-wrap break-all line-clamp-4" title={d.a ?? ""}>
                          {d.a ?? <span className="italic text-neutral-600">not set</span>}
                        </div>
                        <div className="text-[10px] font-mono text-emerald-300 whitespace-pre-wrap break-all line-clamp-4" title={d.b ?? ""}>
                          {d.b ?? <span className="italic text-neutral-600">not set</span>}
                        </div>
                      </div>
                    </div>
                  ))}
                </div>
              </div>
            )}

            <p className="text-[9px] text-neutral-600 uppercase tracking-widest">
              {workflow.matched} matched node{workflow.matched === 1 ? "" : "s"} · source: {workflowA?.source || "—"} / {workflowB?.source || "—"}
            </p>
          </div>
        )}
      </div>
    </div>
  );
};
