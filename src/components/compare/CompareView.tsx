import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ChevronDown, ChevronLeft, ChevronRight, ChevronUp, FolderSearch, Link2, Link2Off,
  Maximize, Radar, RefreshCw, Shuffle, Trash2, ArrowLeftRight, X,
} from "lucide-react";
import { open } from "@tauri-apps/plugin-dialog";
import { api } from "../../api";
import type { PairingResult, WorkflowSummary } from "../../api";
import { useAppStore } from "../../store/useAppStore";
import { useToast } from "../Toast";
import {
  COMPARE_SLOT_LABELS, DEFAULT_PAIR_THRESHOLD, MAX_COMPARE_SLOTS,
  type ComparePairingOrigin, type ImageMetadata,
} from "../../store/types";
import { notifyMainImageChange } from "../Thumbnail";
import { ComparePane, IDENTITY_TRANSFORM, type PaneTransform } from "./ComparePane";
import { CompareDiffPanel } from "./CompareDiffPanel";

interface CompareViewProps {
  reloadTimestamp: number;
  onImageContextMenu?: (e: React.MouseEvent, path: string) => void;
}

interface CompareEntry {
  loading: boolean;
  meta: ImageMetadata | null;
  workflow: WorkflowSummary | null;
}

const PENDING: CompareEntry = { loading: true, meta: null, workflow: null };
/** Metadata entries kept besides the pinned ones' (see the fetch effect). */
const COMPARE_ENTRY_CACHE = 64;

/** Grid template for the pane row: two abreast, four as a 2×2. */
const gridCols = (count: number) => (count >= 4 ? 2 : count);

const baseName = (p: string) => p.split(/[\\/]/).filter(Boolean).pop() || p;
const normKey = (p: string) => p.replace(/\\/g, "/").toLowerCase();

/** Picks one of the folders present in the current listing, with its image count. */
const FolderPicker = ({ value, groups, onChange }: {
  value: string;
  groups: { folder: string; paths: string[] }[];
  onChange: (folder: string) => void;
}) => (
  <select
    value={value}
    onChange={(e) => onChange(e.target.value)}
    title={value}
    className="h-6 max-w-[11rem] bg-solid-base border border-white/10 rounded-md px-1.5 text-[9px] font-bold text-neutral-200 outline-none focus:border-blue-500/50 transition-colors shrink-0"
  >
    {groups.map(g => (
      <option key={g.folder} value={g.folder}>
        {baseName(g.folder)} ({g.paths.length})
      </option>
    ))}
  </select>
);

/**
 * Batch → Compare. Pins two to four images side by side with a shared zoom/pan, and diffs
 * their prompts, generation parameters and embedded ComfyUI graphs underneath.
 *
 * It exists for the "is this workflow change actually better?" question: the same prompt run
 * through two pipelines produces images whose saved metadata often looks identical, because
 * what changed lives inside the graph (a TIPO prompt-enhancer, a different sampler chain).
 */
export const CompareView = ({ reloadTimestamp, onImageContextMenu }: CompareViewProps) => {
  const compareSlots = useAppStore(s => s.compareSlots);
  const compareActiveSlot = useAppStore(s => s.compareActiveSlot);
  const setCompareSlot = useAppStore(s => s.setCompareSlot);
  const setCompareActiveSlot = useAppStore(s => s.setCompareActiveSlot);
  const setCompareSlotCount = useAppStore(s => s.setCompareSlotCount);
  const clearCompareSlots = useAppStore(s => s.clearCompareSlots);

  const images = useAppStore(s => s.images);
  const comparePairing = useAppStore(s => s.comparePairing);
  const compareFollow = useAppStore(s => s.compareFollow);
  const compareFollowScope = useAppStore(s => s.compareFollowScope);
  const setCompareFollow = useAppStore(s => s.setCompareFollow);
  const setCompareFollowScope = useAppStore(s => s.setCompareFollowScope);
  const comparePairIndex = useAppStore(s => s.comparePairIndex);
  const setComparePairing = useAppStore(s => s.setComparePairing);
  const stepComparePair = useAppStore(s => s.stepComparePair);

  const { showToast } = useToast();

  const [entries, setEntries] = useState<Record<string, CompareEntry>>({});
  const [transforms, setTransforms] = useState<PaneTransform[]>(() => compareSlots.map(() => IDENTITY_TRANSFORM));
  const [syncView, setSyncView] = useState(true);
  const [showDiff, setShowDiff] = useState(true);
  const [threshold, setThreshold] = useState(DEFAULT_PAIR_THRESHOLD);
  const [pairing, setPairing] = useState(false);
  const entriesGenRef = useRef(0);
  const pairSeqRef = useRef(0);

  // A reload re-reads the files on disk, so the cached metadata may be stale.
  useEffect(() => {
    entriesGenRef.current += 1;
    setEntries({});
  }, [reloadTimestamp]);

  // Stepping to a new pair makes every queued background thumbnail stale work. Drop it and
  // hand the workers to the panes, the same way the single viewer claims priority.
  const slotKey = compareSlots.join('|');
  useEffect(() => { notifyMainImageChange(); }, [slotKey]);

  useEffect(() => {
    setTransforms(prev => compareSlots.map((_, i) => prev[i] ?? IDENTITY_TRANSFORM));
  }, [compareSlots.length]);

  // Metadata and graph for every pinned path, fetched once and cached by normalized path so
  // swapping slots (or re-pinning an image) is instant.
  const pinnedRef = useRef(compareSlots);
  pinnedRef.current = compareSlots;
  useEffect(() => {
    const gen = entriesGenRef.current;
    const paths = Array.from(new Set(compareSlots.filter(Boolean) as string[]));
    const missing = paths.filter(p => !entries[normKey(p)]);
    if (missing.length === 0) return;

    setEntries(prev => {
      const next = { ...prev };
      for (const p of missing) next[normKey(p)] = PENDING;
      return next;
    });

    for (const path of missing) {
      const key = normKey(path);
      Promise.all([
        api.getMetadata(path).catch(() => null),
        api.getWorkflowSummary(path).catch(() => null),
      ]).then(([meta, workflow]) => {
        if (entriesGenRef.current !== gen) return;
        setEntries(prev => {
          const next = { ...prev, [key]: { loading: false, meta, workflow } };
          const keys = Object.keys(next);   // insertion order: oldest first
          let excess = keys.length - COMPARE_ENTRY_CACHE;
          if (excess > 0) {
            const pinned = new Set(pinnedRef.current.filter(Boolean).map(p => normKey(p!)));
            for (const k of keys) {
              if (excess <= 0) break;
              if (!pinned.has(k)) { delete next[k]; excess--; }
            }
          }
          return next;
        });
      });
    }
  }, [compareSlots, entries]);

  const updateTransform = useCallback((slot: number, update: (prev: PaneTransform) => PaneTransform) => {
    setTransforms(prev => prev.map((t, i) => (syncView || i === slot ? update(t) : t)));
  }, [syncView]);

  const resetView = useCallback(() => {
    setTransforms(prev => prev.map(() => IDENTITY_TRANSFORM));
  }, []);

  /**
   * Rotate the pinned images one position left, so A ↔ B is a single click. Empty slots are
   * skipped rather than rotated through — pinning two images in a 4-up layout should still
   * swap them, not push one into slot D.
   */
  const rotateSlots = useCallback(() => {
    const slots = useAppStore.getState().compareSlots;
    const positions = slots.map((path, i) => (path ? i : -1)).filter(i => i >= 0);
    if (positions.length < 2) return;
    const values = positions.map(i => slots[i]);
    const rotated = [...values.slice(1), values[0]];
    positions.forEach((position, k) => setCompareSlot(position, rotated[k]));
  }, [setCompareSlot]);

  /**
   * The folders represented in the current listing, largest first. In recursive mode both
   * runs of an experiment are already here, which is what makes in-list pairing possible.
   */
  const folderGroups = useMemo(() => {
    const groups = new Map<string, string[]>();
    for (const img of images) {
      const path = img.path.replace(/\\/g, "/");
      const folder = path.slice(0, path.lastIndexOf("/")) || path;
      const bucket = groups.get(folder);
      if (bucket) bucket.push(path); else groups.set(folder, [path]);
    }
    return [...groups]
      .map(([folder, paths]) => ({ folder, paths }))
      .sort((x, y) => y.paths.length - x.paths.length);
  }, [images]);

  const [leftFolder, setLeftFolder] = useState<string | null>(null);
  const [rightFolder, setRightFolder] = useState<string | null>(null);

  // Default to the two biggest folders — with one folder, both sides are it, which pairs
  // near-duplicate prompts inside a single run.
  useEffect(() => {
    const fallbackLeft = folderGroups[0]?.folder ?? null;
    const fallbackRight = (folderGroups[1] ?? folderGroups[0])?.folder ?? null;
    setLeftFolder(prev => (prev && folderGroups.some(g => g.folder === prev) ? prev : fallbackLeft));
    setRightFolder(prev => (prev && folderGroups.some(g => g.folder === prev) ? prev : fallbackRight));
  }, [folderGroups]);

  const applyResult = useCallback((
    origin: ComparePairingOrigin,
    label: string,
    result: PairingResult
  ) => {
    setComparePairing({
      origin,
      label,
      pairs: result.pairs,
      unmatchedB: result.unmatched_b.length,
      withoutPrompt: result.without_prompt,
      skippedUnindexed: result.skipped_unindexed,
    });
    if (result.skipped_unindexed > 0) {
      showToast(`${result.skipped_unindexed} image(s) are still being indexed — re-pair to include them.`, "info");
    }
    showToast(
      result.matched > 0
        ? `Paired ${result.matched} of ${result.pairs.length} images`
        : "No prompts matched — try a lower threshold",
      result.matched > 0 ? "success" : "info"
    );
  }, [setComparePairing, showToast]);

  /**
   * Pair two folders that are already in the listing. No scan, no picker — in recursive mode
   * the images are all here, they just need splitting into a left and a right run.
   */
  const runGroupPairing = useCallback(async (left: string, right: string, overrideThreshold?: number) => {
    const groups = new Map(folderGroups.map(g => [g.folder, g.paths]));
    const pathsA = groups.get(left) ?? [];
    const pathsB = groups.get(right) ?? [];
    if (pathsA.length === 0 || pathsB.length === 0) {
      showToast("Those folders have no images in the current list.", "info");
      return;
    }

    const seq = ++pairSeqRef.current;
    const activeThreshold = overrideThreshold ?? threshold;
    setPairing(true);
    try {
      const result = await api.pairImagesByPrompt({ pathsA, pathsB, folderB: null, threshold: activeThreshold });
      if (seq !== pairSeqRef.current) return;
      applyResult(
        { kind: "groups", left, right },
        left === right ? `${baseName(left)} (self)` : `${baseName(left)} ↔ ${baseName(right)}`,
        result
      );
    } catch (e: any) {
      if (seq === pairSeqRef.current) showToast(`Pairing failed: ${e}`, "error");
    } finally {
      if (seq === pairSeqRef.current) setPairing(false);
    }
  }, [folderGroups, threshold, applyResult, showToast]);

  /**
   * Pair the library against an outside folder. The other run often lives somewhere the
   * current listing does not reach, so its images are scanned (and indexed) on the spot
   * rather than making the user open that folder and lose their view.
   */
  const runFolderPairing = useCallback(async (folder?: string, overrideThreshold?: number) => {
    const target = folder ?? await open({ directory: true, multiple: false });
    if (!target || typeof target !== "string") return;

    const { images: current, recursive } = useAppStore.getState();
    if (current.length === 0) {
      showToast("Open a folder to pair against first.", "info");
      return;
    }

    const seq = ++pairSeqRef.current;
    const activeThreshold = overrideThreshold ?? threshold;
    setPairing(true);
    try {
      const right = await api.scanPaths([target], recursive);
      if (seq !== pairSeqRef.current) return;
      if (right.length === 0) {
        showToast("No images found in that folder.", "info");
        return;
      }
      const result = await api.pairImagesByPrompt({
        pathsA: current.map(i => i.path),
        pathsB: right.map(i => i.path),
        folderB: target,
        threshold: activeThreshold,
      });
      if (seq !== pairSeqRef.current) return;
      applyResult({ kind: "folder", path: target }, baseName(target), result);
    } catch (e: any) {
      if (seq === pairSeqRef.current) showToast(`Pairing failed: ${e}`, "error");
    } finally {
      if (seq === pairSeqRef.current) setPairing(false);
    }
  }, [threshold, applyResult, showToast]);

  /**
   * Follow mode: resolve slot B every time the cursor moves slot A. The same matcher the
   * batch pairing uses, asked about one image — cheap enough to run per keystroke because
   * the candidates' prompts come from the index in a single query.
   */
  const slotA = compareSlots[0];
  const [followScore, setFollowScore] = useState<number | null>(null);
  const [followSearching, setFollowSearching] = useState(false);

  const cdPinnedKey = compareSlots.slice(2).map(p => (p ? normKey(p) : "")).join("|");
  const followCandidates = useMemo(() => {
    if (!compareFollow) return [];
    const raw = !compareFollowScope
      ? images.map(i => i.path)
      : folderGroups.find(g => g.folder === compareFollowScope)?.paths ?? [];
    if (!cdPinnedKey) return raw;
    const pinnedCD = new Set(cdPinnedKey.split("|").filter(Boolean));
    return raw.filter(p => !pinnedCD.has(normKey(p)));
  }, [compareFollow, compareFollowScope, folderGroups, images, cdPinnedKey]);

  useEffect(() => {
    if (!compareFollow || !slotA) { setFollowScore(null); return; }
    if (followCandidates.length === 0) { setCompareSlot(1, null); setFollowScore(null); return; }

    let cancelled = false;
    setFollowSearching(true);
    // Debounced: holding an arrow key walks the library faster than a lookup completes.
    const timer = setTimeout(() => {
      api.pairImagesByPrompt({ pathsA: [slotA], pathsB: followCandidates, folderB: null, threshold })
        .then(result => {
          if (cancelled) return;
          const match = result.pairs[0];
          setCompareSlot(1, match?.b ?? null);
          setFollowScore(match?.b ? match.score : null);
        })
        .catch(() => { if (!cancelled) { setCompareSlot(1, null); setFollowScore(null); } })
        .finally(() => { if (!cancelled) setFollowSearching(false); });
    }, 140);

    return () => { cancelled = true; clearTimeout(timer); setFollowSearching(false); };
  }, [compareFollow, slotA, followCandidates, threshold, setCompareSlot]);

  /** Re-run whichever pairing is active, e.g. after moving the match threshold. */
  const rerunPairing = useCallback((overrideThreshold?: number) => {
    const origin = comparePairing?.origin;
    if (!origin) return;
    if (origin.kind === "folder") runFolderPairing(origin.path, overrideThreshold);
    else runGroupPairing(origin.left, origin.right, overrideThreshold);
  }, [comparePairing, runFolderPairing, runGroupPairing]);

  const pairs = comparePairing?.pairs ?? [];
  const currentPair = pairs[comparePairIndex];

  const [slotHistory, setSlotHistory] = useState<number[]>([0, 1]);
  useEffect(() => {
    setSlotHistory(prev => (prev[0] === compareActiveSlot ? prev : [compareActiveSlot, ...prev.filter(s => s !== compareActiveSlot)]));
  }, [compareActiveSlot]);

  const filled = compareSlots.map((p, i) => ({ path: p, index: i })).filter(s => s.path);

  // Track the two most recent active non-empty slots so 4-up can diff any pair (e.g. C ↔ D).
  const [baseSlot, otherSlot] = useMemo(() => {
    if (filled.length < 2) return [filled[0]?.index ?? 0, undefined];
    const recentFilled: number[] = [];
    for (const idx of slotHistory) {
      if (idx >= 0 && idx < compareSlots.length && compareSlots[idx] && !recentFilled.includes(idx)) {
        recentFilled.push(idx);
        if (recentFilled.length === 2) break;
      }
    }
    for (const s of filled) {
      if (recentFilled.length >= 2) break;
      if (!recentFilled.includes(s.index)) recentFilled.push(s.index);
    }
    const [sA, sB] = recentFilled;
    return sA < sB ? [sA, sB] : [sB, sA];
  }, [compareSlots, slotHistory, filled]);

  const entryFor = (slot: number | undefined): CompareEntry | null => {
    const path = slot === undefined ? null : compareSlots[slot];
    return path ? entries[normKey(path)] ?? PENDING : null;
  };
  const entryA = entryFor(baseSlot);
  const entryB = entryFor(otherSlot);

  /** mtime by path, so a pane can reuse the thumbnail the grid already resolved. */
  const mtimeOf = useMemo(() => {
    const map = new Map<string, number>();
    const key = (p: string) => p.replace(/\\/g, "/").toLowerCase();
    for (const img of images) map.set(key(img.path), img.mtime);
    return (path: string | null) => (path ? map.get(key(path)) : undefined);
  }, [images]);

  const caption = (path: string | null) => {
    if (!path) return undefined;
    const meta = entries[normKey(path)]?.meta;
    if (!meta) return undefined;
    return [meta.model, meta.seed !== null && meta.seed !== undefined ? `#${meta.seed}` : null]
      .filter(Boolean)
      .join(" · ") || undefined;
  };

  return (
    <div className="flex flex-col w-full h-full min-h-0">
      <div className="flex items-center gap-2 px-4 h-11 shrink-0 border-b border-white/5 bg-solid-panel/60">
        <span className="text-[9px] font-black uppercase tracking-widest text-neutral-400 shrink-0">Compare</span>

        <div className="flex bg-solid-base border border-white/10 rounded-md p-0.5 shrink-0">
          {Array.from({ length: MAX_COMPARE_SLOTS - 1 }, (_, i) => i + 2).map(count => (
            <button
              key={count}
              onClick={() => setCompareSlotCount(count)}
              className={`h-6 px-2.5 rounded text-[9px] font-black uppercase transition-colors ${
                compareSlots.length === count ? "bg-blue-600 text-white" : "text-neutral-400 hover:text-white"
              }`}
            >
              {count}-up
            </button>
          ))}
        </div>

        <button
          onClick={() => setSyncView(s => !s)}
          title="Zoom and pan every pane together"
          className={`h-6 px-2 flex items-center gap-1.5 rounded-md border text-[9px] font-black uppercase transition-colors shrink-0 ${
            syncView ? "bg-blue-600/20 border-blue-500/40 text-blue-300" : "bg-solid-base border-white/10 text-neutral-400 hover:text-white"
          }`}
        >
          {syncView ? <Link2 className="w-3 h-3" /> : <Link2Off className="w-3 h-3" />} Sync
        </button>

        <button onClick={resetView} title="Reset zoom (or double-click a pane)"
          className="h-6 px-2 flex items-center gap-1.5 rounded-md border border-white/10 bg-solid-base text-[9px] font-black uppercase text-neutral-400 hover:text-white transition-colors shrink-0">
          <Maximize className="w-3 h-3" /> Fit
        </button>

        <button onClick={rotateSlots} title="Rotate the pinned images (swap A and B)"
          className="h-6 px-2 flex items-center gap-1.5 rounded-md border border-white/10 bg-solid-base text-[9px] font-black uppercase text-neutral-400 hover:text-white transition-colors shrink-0">
          <ArrowLeftRight className="w-3 h-3" /> Swap
        </button>

        <button onClick={() => { pairSeqRef.current += 1; setPairing(false); clearCompareSlots(); }} title="Clear every slot"
          className="h-6 px-2 flex items-center gap-1.5 rounded-md border border-white/10 bg-solid-base text-[9px] font-black uppercase text-neutral-400 hover:text-red-400 transition-colors shrink-0">
          <Trash2 className="w-3 h-3" /> Clear
        </button>

        <span className="text-[9px] text-neutral-600 uppercase tracking-widest truncate ml-2 hidden lg:block">
          Click a library thumbnail to fill slot {COMPARE_SLOT_LABELS[compareActiveSlot]}
        </span>

        <button
          onClick={() => setShowDiff(d => !d)}
          className="ml-auto h-6 px-2 flex items-center gap-1.5 rounded-md border border-white/10 bg-solid-base text-[9px] font-black uppercase text-neutral-400 hover:text-white transition-colors shrink-0"
        >
          {showDiff ? <ChevronDown className="w-3 h-3" /> : <ChevronUp className="w-3 h-3" />} Differences
        </button>
      </div>

      {/* Folder pairing: step through two isolated runs of the same prompt list. */}
      <div className="flex items-center gap-2 px-4 h-10 shrink-0 border-b border-white/5 bg-solid-base/40 overflow-x-auto no-scrollbar">
        {comparePairing ? (
          <>
            <FolderSearch className="w-3.5 h-3.5 text-blue-400 shrink-0" />
            <span
              className="text-[10px] font-bold text-neutral-200 truncate max-w-[16rem] shrink-0"
              title={comparePairing.origin.kind === "folder"
                ? comparePairing.origin.path
                : `${comparePairing.origin.left}\n${comparePairing.origin.right}`}
            >
              {comparePairing.label}
            </span>

            <div className="flex items-center gap-1 ml-1 shrink-0">
              <button onClick={() => stepComparePair(-1)} title="Previous pair (←)"
                className="w-6 h-6 flex items-center justify-center rounded-md border border-white/10 bg-solid-base text-neutral-400 hover:text-white transition-colors">
                <ChevronLeft className="w-3.5 h-3.5" />
              </button>
              <span className="text-[10px] font-mono text-neutral-300 min-w-[4.5rem] text-center">
                {pairs.length === 0 ? "0 / 0" : `${comparePairIndex + 1} / ${pairs.length}`}
              </span>
              <button onClick={() => stepComparePair(1)} title="Next pair (→)"
                className="w-6 h-6 flex items-center justify-center rounded-md border border-white/10 bg-solid-base text-neutral-400 hover:text-white transition-colors">
                <ChevronRight className="w-3.5 h-3.5" />
              </button>
            </div>

            {currentPair && (
              <span
                title="Prompt tag overlap for this pair"
                className={`text-[9px] font-black uppercase px-2 py-0.5 rounded-full border shrink-0 ${
                  !currentPair.b
                    ? "text-amber-400 border-amber-500/30 bg-amber-500/10"
                    : currentPair.score >= 0.999
                      ? "text-emerald-400 border-emerald-500/30 bg-emerald-500/10"
                      : "text-blue-300 border-blue-500/30 bg-blue-500/10"
                }`}
              >
                {currentPair.b ? `${Math.round(currentPair.score * 100)}% match` : "no match"}
              </span>
            )}

            {(() => {
              const notes = [
                comparePairing.unmatchedB > 0 && `${comparePairing.unmatchedB} unpaired on the right`,
                comparePairing.withoutPrompt > 0 && `${comparePairing.withoutPrompt} without a prompt`,
                comparePairing.skippedUnindexed > 0 && `${comparePairing.skippedUnindexed} not indexed yet`,
              ].filter(Boolean);
              return notes.length > 0 ? (
                <span className="text-[9px] text-neutral-500 uppercase tracking-widest shrink-0">{notes.join(" · ")}</span>
              ) : null;
            })()}

            <button onClick={() => rerunPairing()} disabled={pairing} title="Re-run pairing"
              className="w-6 h-6 flex items-center justify-center rounded-md border border-white/10 bg-solid-base text-neutral-400 hover:text-white transition-colors shrink-0 disabled:opacity-40">
              <RefreshCw className={`w-3 h-3 ${pairing ? "animate-spin" : ""}`} />
            </button>
            <button onClick={() => { pairSeqRef.current += 1; setPairing(false); setComparePairing(null); }} title="Drop the pairing"
              className="w-6 h-6 flex items-center justify-center rounded-md border border-white/10 bg-solid-base text-neutral-400 hover:text-red-400 transition-colors shrink-0">
              <X className="w-3 h-3" />
            </button>
          </>
        ) : compareFollow ? (
          <>
            <button
              onClick={() => setCompareFollow(false)}
              title="Stop tracking the library cursor"
              className="h-6 px-2.5 flex items-center gap-1.5 rounded-md border border-blue-500/40 bg-blue-600/20 text-[9px] font-black uppercase text-blue-300 hover:bg-blue-600/30 transition-colors shrink-0"
            >
              <Radar className={`w-3 h-3 ${followSearching ? "animate-pulse" : ""}`} /> Follow
            </button>

            <span className="text-[9px] font-black uppercase tracking-widest text-neutral-600 shrink-0">Match in</span>
            <select
              value={compareFollowScope ?? ""}
              onChange={(e) => { setCompareFollowScope(e.target.value || null); e.currentTarget.blur(); }}
              title={compareFollowScope ?? "Everything currently listed"}
              className="h-6 max-w-[12rem] bg-solid-base border border-white/10 rounded-md px-1.5 text-[9px] font-bold text-neutral-200 outline-none focus:border-blue-500/50 transition-colors shrink-0"
            >
              <option value="">Everything listed ({images.length})</option>
              {folderGroups.map(g => (
                <option key={g.folder} value={g.folder}>{baseName(g.folder)} ({g.paths.length})</option>
              ))}
            </select>

            <span
              title="Prompt tag overlap with the image under the cursor"
              className={`text-[9px] font-black uppercase px-2 py-0.5 rounded-full border shrink-0 ${
                followScore === null
                  ? "text-amber-400 border-amber-500/30 bg-amber-500/10"
                  : followScore >= 0.999
                    ? "text-emerald-400 border-emerald-500/30 bg-emerald-500/10"
                    : "text-blue-300 border-blue-500/30 bg-blue-500/10"
              }`}
            >
              {followScore === null ? "no match" : `${Math.round(followScore * 100)}% match`}
            </span>

            <span className="text-[9px] text-neutral-600 uppercase tracking-widest truncate hidden lg:block">
              Browse the library — B tracks the closest prompt
            </span>
          </>
        ) : (
          <>
            <button
              onClick={() => setCompareFollow(true)}
              title="Track the library cursor: A follows what you browse, B is matched automatically"
              className="h-6 px-2.5 flex items-center gap-1.5 rounded-md border border-white/10 bg-solid-base text-[9px] font-black uppercase text-neutral-300 hover:text-white transition-colors shrink-0"
            >
              <Radar className="w-3 h-3" /> Follow
            </button>
            <div className="w-px h-4 bg-white/10 shrink-0" />

            {/* In recursive mode both runs are already listed, so the usual case needs no
                picker at all — just say which two folders are the two sides. */}
            {folderGroups.length > 0 && leftFolder && rightFolder && (
              <>
                <button
                  onClick={() => runGroupPairing(leftFolder, rightFolder)}
                  disabled={pairing}
                  className="h-6 px-2.5 flex items-center gap-1.5 rounded-md border border-blue-500/40 bg-blue-600/20 text-[9px] font-black uppercase text-blue-300 hover:bg-blue-600/30 transition-colors shrink-0 disabled:opacity-50"
                >
                  <Shuffle className={`w-3 h-3 ${pairing ? "animate-pulse" : ""}`} />
                  {pairing ? "Pairing…" : "Auto-pair"}
                </button>
                <FolderPicker value={leftFolder} groups={folderGroups} onChange={setLeftFolder} />
                <span className="text-[10px] text-neutral-600 shrink-0">↔</span>
                <FolderPicker value={rightFolder} groups={folderGroups} onChange={setRightFolder} />
                {folderGroups.length === 1 && (
                  <span className="text-[9px] text-neutral-600 uppercase tracking-widest truncate hidden xl:block">
                    One folder listed — pairs near-duplicate prompts inside it
                  </span>
                )}
                <div className="w-px h-4 bg-white/10 shrink-0" />
              </>
            )}
            <button
              onClick={() => runFolderPairing()}
              disabled={pairing}
              className="h-6 px-2.5 flex items-center gap-1.5 rounded-md border border-white/10 bg-solid-base text-[9px] font-black uppercase text-neutral-300 hover:text-white transition-colors shrink-0 disabled:opacity-50"
            >
              <FolderSearch className="w-3 h-3" /> Pair with folder…
            </button>
          </>
        )}

        <div className="flex items-center gap-1.5 ml-auto shrink-0">
          <span className="text-[9px] font-black uppercase tracking-widest text-neutral-600">Match</span>
          <div className="flex bg-solid-base border border-white/10 rounded-md p-0.5">
            {[0.4, 0.6, 0.9].map(value => (
              <button
                key={value}
                onClick={() => {
                  setThreshold(value);
                  if (comparePairing) rerunPairing(value);
                }}
                title="Minimum prompt tag overlap for two images to be paired"
                className={`h-5 px-2 rounded text-[9px] font-mono transition-colors ${
                  threshold === value ? "bg-blue-600 text-white" : "text-neutral-400 hover:text-white"
                }`}
              >
                {Math.round(value * 100)}%
              </button>
            ))}
          </div>
        </div>
      </div>

      <div
        className="flex-1 min-h-0 grid gap-3 p-3"
        style={{ gridTemplateColumns: `repeat(${gridCols(compareSlots.length)}, minmax(0, 1fr))` }}
      >
        {compareSlots.map((path, i) => (
          <ComparePane
            key={i}
            label={COMPARE_SLOT_LABELS[i]}
            path={path}
            mtime={mtimeOf(path)}
            caption={caption(path)}
            active={i === compareActiveSlot}
            transform={transforms[i] ?? IDENTITY_TRANSFORM}
            reloadTimestamp={reloadTimestamp}
            onTransform={(update) => updateTransform(i, update)}
            onActivate={() => setCompareActiveSlot(i)}
            onClear={() => {
              setCompareSlot(i, null);
              if ((i === 0 || i === 1) && comparePairing) {
                pairSeqRef.current += 1;
                setPairing(false);
                setComparePairing(null);
              }
            }}
            onContextMenu={onImageContextMenu}
          />
        ))}
      </div>

      {showDiff && (
        <div className="h-[36%] min-h-[190px] shrink-0">
          {filled.length < 2 ? (
            <div className="h-full flex items-center justify-center bg-solid-panel border-t border-white/5 text-[10px] italic text-neutral-600 px-6 text-center">
              Pin two images to compare — click thumbnails in the library, or right-click any image and choose “Add to Compare”.
            </div>
          ) : (
            <CompareDiffPanel
              labelA={COMPARE_SLOT_LABELS[baseSlot]}
              labelB={COMPARE_SLOT_LABELS[otherSlot ?? baseSlot]}
              metaA={entryA?.meta ?? null}
              metaB={entryB?.meta ?? null}
              workflowA={entryA?.workflow ?? null}
              workflowB={entryB?.workflow ?? null}
              loading={!!entryA?.loading || !!entryB?.loading}
            />
          )}
        </div>
      )}
    </div>
  );
};
