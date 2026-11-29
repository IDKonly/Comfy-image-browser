import { useEffect, useMemo, useState } from 'react';
import { Scan, Shuffle, Dices, Pin, Search, FileDown } from 'lucide-react';
import { open, save } from '@tauri-apps/plugin-dialog';
import { api } from '../../api';
import {
  DEFAULT_RECOMBINER_SETTINGS,
  type ConflictRuleInfo,
  type DecomposeResult,
  type LexiconCatalog,
  type RecombineRunResult,
  type RecombinerSettings,
  type InjectionNode,
  type RuleExportResult,
} from '../../store/types';
import { splitCommaOrNewline } from '../wildcardtools/utils';
import { useToast } from '../Toast';
import {
  FolderField, SliderField, SelectField, ToggleField, SegmentField, Row, RunButton, StatusBox,
  GroupLabel,
} from './fields';
import { LABEL, FIELD, BAR_BTN, BAR_BTN_GHOST } from '../ui/tokens';
import { ComponentBlocks } from './recombiner/ComponentBlocks';
import { RulesList } from './recombiner/RulesList';
import { StageTraceView } from './recombiner/StageTraceView';
import { summarise, type LexiconSummary } from './recombiner/coverage';
import { rank, addTags, type RankedInjection } from './recombiner/injections';
import { ExportView } from './recombiner/ExportView';
import { WorkshopFilterToggle, useWorkshopExclusions, withExtraTags } from './WorkshopFilterLink';

type Mode = 'recombine' | 'inspect' | 'rules' | 'export';

const Stat = ({ label, value, hint }: { label: string; value: string; hint?: string }) => (
  <div className="min-w-0" title={hint}>
    <div className="text-[11px] font-mono font-black tabular-nums text-neutral-200 truncate">{value}</div>
    <div className="text-[8.5px] font-black uppercase tracking-wide text-neutral-600">{label}</div>
  </div>
);

const pct = (n: number) => `${(n * 100).toFixed(1)}%`;

/**
 * What the batch actually is.
 *
 * Coherence and novelty only mean anything as a pair. A recombiner can score perfectly on
 * coherence by handing back the corpus unchanged, so novelty is the control on it: the share
 * of results that are not a verbatim source line. Varying nothing gives coherence with no
 * novelty; varying everything gives novelty with falling coherence, and the contradiction
 * count says when that trade has gone too far.
 */
const RunStats = ({ stats }: { stats: RecombineRunResult['stats'] }) => (
  <div className="px-2 py-2 border-b border-white/5 grid grid-cols-4 gap-2">
    <Stat
      label="Coherence"
      value={`${stats.coherence >= 0 ? '+' : ''}${stats.coherence.toFixed(3)}`}
      hint="Mean pairwise co-occurrence strength (PMI) over your corpus — how much these read like something your library would contain."
    />
    <Stat
      label="Novelty"
      value={pct(stats.novelty)}
      hint="Share of results that are not a verbatim corpus line. The control on coherence: without it, handing back the corpus unchanged would look perfect."
    />
    <Stat
      label="New outfits"
      value={pct(stats.novelOutfits ?? 0)}
      hint="Share of dressed results whose garments, together, no line in your corpus wears."
    />
    <Stat
      label="Conflicts"
      value={stats.conflictsResolved.toFixed(2)}
      hint="Tags removed per prompt by the conflict rules. Rises as you vary more components — that is the cost of mixing, made visible."
    />
    <Stat
      label="Contradictions"
      value={stats.contradictions.toFixed(2)}
      hint="Pairs of individually-common tags that never co-occur in your corpus. What the rules did not catch."
    />
    <Stat
      label="Corpus"
      value={stats.distinctLines.toLocaleString()}
      hint={`${stats.corpusLines.toLocaleString()} lines read, ${pct(stats.duplicateRate)} of them repeats`}
    />
    <Stat label="Coverage" value={pct(stats.coverage)} hint="Share of corpus tags the lexicon could place into a component." />
    <Stat
      label="Pin is new"
      value={stats.pinUnseen > 0 ? stats.pinUnseen.toFixed(0) : '—'}
      hint="Pairs joining the pinned character to its scene that your library has never shown together. Counted apart from contradictions because it is not a fault — it is how much of the output is genuinely new."
    />
    <Stat
      label="Decoloured"
      value={stats.decoloured > 0 ? stats.decoloured.toFixed(1) : '—'}
      hint="Garments stripped back to a bare noun, per prompt."
    />
    <Stat
      label="Recoloured"
      value={stats.recoloured > 0 ? `${stats.recoloured.toFixed(1)}${stats.leftBare > 0 ? ` (${stats.leftBare.toFixed(1)} bare)` : ''}` : '—'}
      hint="Garments given a new colour, per prompt. `bare` counts the ones the dictionary had no valid colour for — those are left uncoloured rather than given an invented tag."
    />
    <Stat label="Avg tags" value={stats.avgTags.toFixed(1)} />
    <Stat
      label="Dictionary"
      value={stats.dictInstalled ? 'yes' : 'no'}
      hint="Without one, character names land in Unclassified and are carried through untouched."
    />
  </div>
);

const CoveragePanel = ({ summary }: { summary: LexiconSummary }) => (
  <div className="px-2 py-2 border-b border-white/5 space-y-2">
    <div className="grid grid-cols-4 gap-2">
      <Stat label="Coverage" value={pct(summary.coverage)} hint="Share of tags the lexicon placed into a component." />
      <Stat label="Prompts" value={summary.prompts.toLocaleString()} />
      <Stat
        label="Tags"
        value={summary.totalTags.toLocaleString()}
        hint={`${summary.distinctUnclassified.toLocaleString()} distinct tags could not be placed`}
      />
      <Stat
        label="By exact"
        value={pct(summary.exactShare)}
        hint="Share resolved by the table of literal tag overrides. A health metric: high means the lexicon is decaying into a keyword list rather than a set of rules."
      />
    </div>
    <div className="flex flex-wrap gap-x-3 gap-y-0.5">
      {summary.sources.map(s => (
        <span key={s.name} className="text-[9px] text-neutral-600">
          {s.name} <span className="font-mono tabular-nums text-neutral-400">{pct(s.share)}</span>
        </span>
      ))}
    </div>
    {summary.unclassified.length > 0 && (
      <div className="space-y-1">
        <span className={LABEL}>Unclassified, most frequent first</span>
        <div className="flex flex-wrap gap-1">
          {summary.unclassified.slice(0, 60).map(u => (
            <span
              key={u.tag}
              title={`${u.count} occurrence(s) · last word "${u.lastWord}"`}
              className="px-1.5 py-0.5 rounded bg-solid-panel border border-white/10 text-[9px] text-neutral-400"
            >
              {u.tag}
              <span className="ml-1 font-mono tabular-nums text-neutral-600">{u.count}</span>
            </span>
          ))}
        </div>
      </div>
    )}
  </div>
);

/**
 * The fixed blocks the workflow itself injects.
 *
 * This is evidence rather than inference. A node whose text is identical in every image is a
 * fixed block by definition, and its title is what the person who built the graph called it —
 * "Quality prompt", "Global prompt", or one real case titled "background features" that
 * actually holds `narrow waist, wide hips, toned female`. No amount of tag counting separates
 * that from the body description beside it.
 */
const NodeList = ({ nodes, onAdd }: { nodes: InjectionNode[]; onAdd: (tags: string[]) => void }) => (
  <div className="pl-[7.5rem] space-y-1">
    <span className={LABEL}>Fixed in the workflow</span>
    {nodes.map(node => (
      <div key={node.id} className="flex items-start gap-1.5">
        <button
          onClick={() => onAdd(node.tags)}
          title={`Node ${node.id} · ${node.classType} · identical in all ${node.images} sampled images`}
          className="shrink-0 px-1.5 h-5 rounded border border-red-500/40 bg-solid-base text-[9px] text-red-300 hover:bg-white/5"
        >
          Add {node.tags.length}
        </button>
        <div className="min-w-0">
          <div className="text-[9px] font-black uppercase tracking-wide text-neutral-400">
            {node.title || node.classType}
          </div>
          <div className="text-[9px] text-neutral-600 leading-snug">{node.text}</div>
        </div>
      </div>
    ))}
  </div>
);

/**
 * What a frequency scan found, grouped by how sure it is.
 *
 * Frequency alone cannot tell an injected block from what a library is about: in one real
 * folder `masterpiece`, `(quasarcake)`, `narrow waist` and `1girl` all sat at 100%, and only
 * the first three were injected. So the reader decides, and the grouping tells them where to
 * look hardest — the ambiguous group is the one that will cost content if taken on trust.
 */
const InjectionList = ({ found, onAdd }: { found: RankedInjection[]; onAdd: (tags: string[]) => void }) => {
  if (found.length === 0) {
    return null;
  }
  const groups = [
    { key: 'certain' as const, label: 'Injected', tone: 'border-red-500/40 text-red-300' },
    { key: 'likely' as const, label: 'Probably injected', tone: 'border-amber-500/40 text-amber-300' },
    { key: 'ambiguous' as const, label: 'Could be your subject', tone: 'border-neutral-600 text-neutral-400' },
  ];
  return (
    <div className="pl-[7.5rem] space-y-1.5 pt-1">
      <span className={LABEL}>Also on nearly every prompt</span>
      {groups.map(group => {
        const rows = found.filter(f => f.confidence === group.key);
        if (rows.length === 0) return null;
        return (
          <div key={group.key} className="space-y-0.5">
            <div className="flex items-center gap-1.5">
              <span className={LABEL}>{group.label}</span>
              <button onClick={() => onAdd(rows.map(r => r.tag))} className={BAR_BTN_GHOST}>
                Add all {rows.length}
              </button>
            </div>
            <div className="flex flex-wrap gap-1">
              {rows.map(row => (
                <button
                  key={row.tag}
                  onClick={() => onAdd([row.tag])}
                  title={`${(row.share * 100).toFixed(1)}% of prompts · ${row.component} · ${row.why}`}
                  className={`px-1.5 py-0.5 rounded border bg-solid-base text-[9px] hover:bg-white/5 ${group.tone}`}
                >
                  {row.tag}
                  <span className="ml-1 font-mono tabular-nums opacity-60">
                    {(row.share * 100).toFixed(0)}%
                  </span>
                </button>
              ))}
            </div>
          </div>
        );
      })}
    </div>
  );
};

/**
 * Mechanical recombination — change one component and leave the rest alone.
 *
 * The Generator samples whole prompts statistically and cannot be asked for one specific
 * change. Here every result starts as a real corpus line, only the named components are
 * replaced, and whatever no longer fits afterwards is removed by rule. Three views share one
 * corpus: **Recombine** produces prompts, **Inspect** shows how a prompt splits, and
 * **Rules** lists what may be removed and what each rule rests on.
 */
export const RecombinerPanel = () => {
  const [cfg, setCfg] = useState<RecombinerSettings>(DEFAULT_RECOMBINER_SETTINGS);
  const [loaded, setLoaded] = useState(false);
  const [mode, setMode] = useState<Mode>('recombine');
  const [catalog, setCatalog] = useState<LexiconCatalog | null>(null);
  const [rules, setRules] = useState<ConflictRuleInfo[]>([]);
  const [decomposed, setDecomposed] = useState<DecomposeResult[]>([]);
  const [run, setRun] = useState<RecombineRunResult | null>(null);
  const [expanded, setExpanded] = useState<number | null>(0);
  const [running, setRunning] = useState(false);
  const [step, setStep] = useState('');
  const [lastSeed, setLastSeed] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [injections, setInjections] = useState<RankedInjection[] | null>(null);
  const [nodes, setNodes] = useState<InjectionNode[] | null>(null);
  const [exported, setExported] = useState<RuleExportResult | null>(null);
  const { showToast } = useToast();
  const workshop = useWorkshopExclusions();

  useEffect(() => {
    (async () => {
      try {
        if (typeof api?.getSettings === 'function') {
          const s = await api.getSettings();
          if (s?.recombiner) setCfg({ ...DEFAULT_RECOMBINER_SETTINGS, ...s.recombiner });
        }
      } catch {
        /* fallback to defaults */
      }
      try {
        const [cat, ruleList] = await Promise.all([
          api.recombineLexiconCatalog(),
          api.recombineConflictRules(),
        ]);
        setCatalog(cat);
        setRules(ruleList);
      } catch {
        /* browser mock, or no backend — the panel renders without them. */
      }
      setLoaded(true);
    })();
  }, []);

  useEffect(() => {
    if (!loaded || typeof api?.patchSettings !== 'function') return;
    const timer = setTimeout(() => {
      void api.patchSettings({ recombiner: cfg }).catch(() => {});
    }, 300);
    return () => clearTimeout(timer);
  }, [cfg, loaded]);

  const update = (patch: Partial<RecombinerSettings>) => setCfg(prev => ({ ...prev, ...patch }));

  const summary = useMemo(
    () => (decomposed.length > 0 ? summarise(decomposed) : null),
    [decomposed]
  );

  const pasted = cfg.pastedPrompts.split('\n').map(l => l.trim()).filter(Boolean);
  const canRun = pasted.length > 0 || cfg.sourceFolder !== '';
  const varying = catalog?.components.filter(c => c.varies) ?? [];

  const pickFolder = async () => {
    const picked = await open({ directory: true });
    if (typeof picked === 'string') update({ sourceFolder: picked });
  };

  const corpus = async (): Promise<string[]> => {
    if (pasted.length > 0) return pasted;
    setStep('Extracting prompts from DB...');
    const lines = await api.getAllPrompts(cfg.sourceFolder, cfg.recursive);
    if (lines.length === 0) {
      throw new Error('No prompts found. Run a scan on the source folder first.');
    }
    return lines.slice(0, cfg.sampleSize);
  };

  const guard = async (work: () => Promise<void>, needsCorpus = true) => {
    if (needsCorpus && !canRun) {
      setError('Pick a source folder, or paste prompts.');
      return;
    }
    setRunning(true);
    setError(null);
    setExpanded(0);
    try {
      await work();
    } catch (e) {
      const message = e instanceof Error ? e.message : String(e);
      setError(message);
      showToast(message, 'error');
    } finally {
      setRunning(false);
      setStep('');
    }
  };

  const doInspect = () =>
    guard(async () => {
      setRun(null);
      const lines = await corpus();
      setStep(`Decomposing ${lines.length} prompts...`);
      const result = await api.recombineDecompose(lines);
      setDecomposed(result);
      showToast(`Decomposed ${result.length} prompt(s)`, 'success');
    });

  const doRecombine = () =>
    guard(async () => {
      setDecomposed([]);
      const lines = await corpus();
      // Seed 0 means "surprise me", resolved here so the batch can still be reproduced from
      // the number the results header shows.
      const seed = cfg.seed === 0 ? Math.floor(Math.random() * 2 ** 31) : cfg.seed;
      setLastSeed(seed);
      setStep(`Recombining ${cfg.count} prompts from ${lines.length} sources...`);
      const result = await api.recombineRun({
        corpusLines: lines,
        options: {
          count: cfg.count,
          seed,
          vary: cfg.vary,
          pinnedCharacter: splitCommaOrNewline(cfg.pinnedCharacter),
          pinPolicy: cfg.pinPolicy,
          independentDonors: cfg.independentDonors,
          outfitPieces: cfg.outfitPieces ?? false,
          conflictsEnabled: cfg.conflictsEnabled,
          disabledRules: cfg.disabledRules,
          enabledExtraRules: cfg.enabledExtraRules,
          dedupeCorpus: true,
          replaceUnclassified: cfg.replaceUnclassified,
          keepQuality: cfg.keepQuality,
          excludeTags: withExtraTags(
            [...splitCommaOrNewline(cfg.excludeTags), ...splitCommaOrNewline(cfg.dislikeTags)],
            cfg.useWorkshopFilter ? workshop.tags : [],
          ),
          excludeContains: withExtraTags(splitCommaOrNewline(cfg.dislikeWords), cfg.useWorkshopFilter ? workshop.words : []),
          excludeExceptions: withExtraTags(splitCommaOrNewline(cfg.dislikeExceptions), cfg.useWorkshopFilter ? workshop.exceptions : []),
          minorTagCap: cfg.minorTagCap ?? 0,
          decolour: {
            enabled: cfg.decolourEnabled,
            stripPatterns: cfg.stripPatterns,
            stripMaterials: cfg.stripMaterials,
          },
          recolour: {
            enabled: cfg.recolourEnabled,
            donorRatio: cfg.donorRatio,
            minTagCount: cfg.minTagCount,
          },
        },
      });
      setRun(result);
      showToast(`Recombined ${result.prompts.length} prompt(s)`, 'success');
    });

  const toggleVary = (id: string) =>
    update({
      vary: cfg.vary.includes(id) ? cfg.vary.filter(v => v !== id) : [...cfg.vary, id],
    });

  const toggleRule = (rule: ConflictRuleInfo, on: boolean) => {
    if (rule.offByDefault) {
      update({
        enabledExtraRules: on
          ? [...cfg.enabledExtraRules, rule.id]
          : cfg.enabledExtraRules.filter(r => r !== rule.id),
      });
    } else {
      update({
        disabledRules: on
          ? cfg.disabledRules.filter(r => r !== rule.id)
          : [...cfg.disabledRules, rule.id],
      });
    }
  };

  const pinFrom = async (text: string) => {
    const [result] = await api.recombineDecompose([text]);
    const block = result?.blocks.find(b => b.component === 'character');
    if (!block || block.tags.length === 0) {
      showToast('No character tags found in that prompt', 'error');
      return;
    }
    update({ pinnedCharacter: block.tags.map(t => t.tag).join(', ') });
    showToast(`Pinned ${block.tags.length} character tag(s)`, 'success');
  };

  /**
   * Two sources, in order of authority.
   *
   * The images carry the ComfyUI graph that made them, and a node whose text never changes
   * across images *is* a fixed injection — no inference needed. Frequency runs second and
   * catches what the graph cannot: a wildcard that happens to always resolve the same way, or
   * a folder whose images have no graph at all.
   */
  const detectInjections = () =>
    guard(async () => {
      setNodes(null);
      if (cfg.sourceFolder) {
        setStep('Reading the workflow the images were made with...');
        try {
          const found = await api.recombineWorkflowInjections(cfg.sourceFolder, cfg.recursive, 12);
          setNodes(found.filter(n => n.constant && !n.negative && n.tags.length > 0));
        } catch {
          /* No graph in these images; frequency alone will have to do. */
        }
      }
      const lines = await corpus();
      setStep(`Looking for tags on nearly every one of ${lines.length} prompts...`);
      setInjections(rank(await api.recombineDetectInjections(lines, 0.85)));
    });

  const buildExport = () =>
    guard(async () => {
      setStep('Writing the rules the node can express...');
      setExported(
        await api.recombineExportRules({
          dialect: cfg.exportDialect,
          mode: cfg.exportMode,
          colours: cfg.exportColours,
          onUnexportable: cfg.exportOnUnexportable,
          minTagCount: cfg.minTagCount,
          includeDisabled: false,
          includeComments: true,
          disabledRules: cfg.disabledRules,
          enabledExtraRules: cfg.enabledExtraRules,
        })
      );
    }, false);

  const saveExport = async () => {
    if (!exported) return;
    const path = await save({
      filters: [{ name: 'Text', extensions: ['txt'] }],
      defaultPath: 'conflict_rules.txt',
    });
    if (typeof path === 'string') {
      await api.saveToFile(path, exported.text);
      showToast('Saved', 'success');
    }
  };

  const exportAll = async () => {
    if (!run) return;
    const path = await save({
      filters: [{ name: 'Text', extensions: ['txt'] }],
      defaultPath: 'recombined_prompts.txt',
    });
    if (typeof path === 'string') {
      await api.saveToFile(path, run.prompts.map(p => p.text).join('\n'));
      showToast('Exported', 'success');
    }
  };

  return (
    <div className="flex-1 min-h-0 flex max-lg:flex-col max-lg:overflow-y-auto max-lg:scrollbar-thin">
      <div className="w-[26rem] max-lg:w-full shrink-0 lg:border-r max-lg:border-b border-white/5 p-2 space-y-1.5 overflow-y-auto max-lg:overflow-visible">
        <SegmentField<Mode>
          label="View"
          value={mode}
          onChange={setMode}
          options={[
            { value: 'recombine', label: 'Recombine' },
            { value: 'inspect', label: 'Inspect' },
            { value: 'rules', label: 'Rules' },
            { value: 'export', label: 'Export' },
          ]}
        />

        {mode !== 'rules' && mode !== 'export' && (
          <>
            <GroupLabel>Source</GroupLabel>
            <FolderField label="Folder" value={cfg.sourceFolder} onPick={pickFolder} />
            <ToggleField
              label="Recursive"
              value={cfg.recursive}
              onToggle={() => update({ recursive: !cfg.recursive })}
            />
            <SliderField
              label="Sample"
              value={cfg.sampleSize}
              min={10}
              max={2000}
              step={10}
              onChange={n => update({ sampleSize: n })}
              hint="How many of the folder's prompts to read as source material."
            />
            <Row label="Or paste" hint="One prompt per line. Takes precedence over the folder.">
              <textarea
                value={cfg.pastedPrompts}
                onChange={e => update({ pastedPrompts: e.target.value })}
                aria-label="Prompts to decompose, one per line"
                placeholder="1girl, solo, blonde hair, white shirt, ..."
                className="w-full h-14 bg-solid-base border border-white/10 rounded-md px-1.5 py-1 text-[10px] text-neutral-200 placeholder:text-neutral-700 resize-none"
              />
            </Row>
            {pasted.length > 0 && cfg.sourceFolder !== '' && (
              <p className="pl-[7.5rem] text-[9.5px] font-medium text-amber-300/90 leading-snug">
                Using the {pasted.length} pasted prompt{pasted.length === 1 ? '' : 's'} — the source folder is ignored while this box is non-empty.
              </p>
            )}
          </>
        )}

        {mode === 'recombine' && (
          <>
            <GroupLabel>Change</GroupLabel>
            <Row
              label="Components"
              hint="What may be replaced. Everything else is kept from the source line, which is why the rest of the prompt stays coherent."
            >
              <div className="flex flex-wrap gap-1">
                {varying.map(c => (
                  <button
                    key={c.id}
                    onClick={() => toggleVary(c.id)}
                    aria-pressed={cfg.vary.includes(c.id)}
                    title={c.hint}
                    className={`px-1.5 h-5 rounded border text-[9px] font-black uppercase tracking-wide transition-colors ${
                      cfg.vary.includes(c.id)
                        ? 'bg-blue-600/20 border-blue-500/40 text-blue-300'
                        : 'bg-solid-base border-white/10 text-neutral-600 hover:text-neutral-300'
                    }`}
                  >
                    {c.label}
                  </button>
                ))}
              </div>
            </Row>
            <ToggleField
              label="Mix donors"
              value={cfg.independentDonors}
              onToggle={() => update({ independentDonors: !cfg.independentDonors })}
              hint={
                cfg.independentDonors
                  ? 'Each component comes from a different line. More variety, and an outfit can arrive in pieces.'
                  : 'All changed components come from one other line, so an outfit and its accessories stay a set.'
              }
            />
            {cfg.vary.includes('clothing') && (
              <ToggleField
                label="Outfit by slot"
                value={cfg.outfitPieces ?? false}
                onToggle={() => update({ outfitPieces: !(cfg.outfitPieces ?? false) })}
                hint={
                  cfg.outfitPieces
                    ? "The donor's outfit is a template: each slot (one-piece, top, bottom, legwear, shoes…) is filled from another line, keeping how many garments it held. A skirt lift keeps a skirt; never two outfits."
                    : "The donor's clothing comes whole, so only outfits your library already wrote come out."
                }
              />
            )}

            <GroupLabel>Pin a character</GroupLabel>
            <Row
              label="Tags"
              hint="Forced into every prompt in place of the source line's character. Leave empty to draw characters from the corpus."
            >
              <textarea
                value={cfg.pinnedCharacter}
                onChange={e => update({ pinnedCharacter: e.target.value })}
                aria-label="Pinned character tags"
                placeholder="1girl, black hair, red eyes, absurdly long hair, ahoge"
                className="w-full h-14 bg-solid-base border border-white/10 rounded-md px-1.5 py-1 text-[10px] text-neutral-200 placeholder:text-neutral-700 resize-none"
              />
            </Row>
            {cfg.pinnedCharacter !== '' && (
              <ToggleField
                label="Clear names"
                value={cfg.replaceUnclassified}
                onToggle={() => update({ replaceUnclassified: !cfg.replaceUnclassified })}
                hint="Also drop the source line's unclassified tags. A character newer than your dictionary lands there, so without this the pinned character can end up standing beside one the lexicon never recognised."
              />
            )}
            {cfg.pinnedCharacter !== '' && (
              <SelectField
                label="If it clashes"
                value={cfg.pinPolicy}
                onChange={v => update({ pinPolicy: v as RecombinerSettings['pinPolicy'] })}
                options={[
                  { value: 'occluderWins', label: 'Hidden goes, the rest stays' },
                  { value: 'pinWins', label: 'Never drop the pin' },
                ]}
                hint={
                  cfg.pinPolicy === 'occluderWins'
                    ? 'What the scene hides goes: under `closed eyes` the eye colour cannot be drawn, and asking for it splits the picture. Against every other rule the character stays and the scene gives way.'
                    : 'The pinned tags always stay; a scene tag that hides them (`closed eyes`) is dropped instead.'
                }
              />
            )}

            <GroupLabel>Leave out</GroupLabel>
            <ToggleField
              label="Boosters"
              value={cfg.keepQuality}
              onToggle={() => update({ keepQuality: !cfg.keepQuality })}
              hint={
                cfg.keepQuality
                  ? 'Quality words, artists, style triggers and LoRA syntax are kept.'
                  : 'Quality words, artists, style triggers and LoRA syntax are dropped — your workflow injects its own, and a style trigger from one image should not follow a scene from another.'
              }
            />
            <Row
              label="Never include"
              hint="Tags your workflow glues onto every prompt. There is no useful default — two folders on one machine can have completely different injection blocks — so Detect finds this folder's."
            >
              <textarea
                value={cfg.excludeTags}
                onChange={e => update({ excludeTags: e.target.value })}
                aria-label="Tags to never include"
                placeholder="simple background, quasarcake"
                className="w-full h-10 bg-solid-base border border-white/10 rounded-md px-1.5 py-1 text-[10px] text-neutral-200 placeholder:text-neutral-700 resize-none"
              />
            </Row>
            <Row label="">
              <button onClick={detectInjections} disabled={running || !canRun} className={BAR_BTN}>
                <Search className="w-3 h-3" /> Detect
              </button>
              {(injections || nodes) && (
                <button
                  onClick={() => { setInjections(null); setNodes(null); }}
                  className={BAR_BTN_GHOST}
                >
                  Hide
                </button>
              )}
            </Row>
            {nodes && nodes.length > 0 && (
              <NodeList nodes={nodes} onAdd={tags =>
                update({ excludeTags: addTags(cfg.excludeTags, tags) })} />
            )}
            {injections && (
              <InjectionList
                found={injections.filter(i =>
                  !(nodes ?? []).some(n =>
                    n.tags.some(t => t.trim().toLowerCase() === i.tag.toLowerCase())))}
                onAdd={tags => update({ excludeTags: addTags(cfg.excludeTags, tags) })}
              />
            )}
            <Row
              label="Unwanted words"
              hint="Never in a picture, matched as whole words: `inset` takes `request inset` and `inset border`, `text` takes `english text` but not `textured blazer`. A pinned character is never filtered."
            >
              <textarea
                value={cfg.dislikeWords}
                onChange={e => update({ dislikeWords: e.target.value })}
                aria-label="Unwanted words"
                className="w-full h-14 bg-solid-base border border-white/10 rounded-md px-1.5 py-1 text-[10px] text-neutral-200 placeholder:text-neutral-700 resize-none"
              />
            </Row>
            <Row label="Unwanted tags" hint="Never in a picture, matched as the whole tag.">
              <textarea
                value={cfg.dislikeTags}
                onChange={e => update({ dislikeTags: e.target.value })}
                aria-label="Unwanted tags"
                className="w-full h-14 bg-solid-base border border-white/10 rounded-md px-1.5 py-1 text-[10px] text-neutral-200 placeholder:text-neutral-700 resize-none"
              />
            </Row>
            <Row label="Keep anyway" hint="Kept whatever the two lists above say.">
              <textarea
                value={cfg.dislikeExceptions}
                onChange={e => update({ dislikeExceptions: e.target.value })}
                aria-label="Tags to keep anyway"
                className="w-full h-8 bg-solid-base border border-white/10 rounded-md px-1.5 py-1 text-[10px] text-neutral-200 placeholder:text-neutral-700 resize-none"
              />
            </Row>
            <WorkshopFilterToggle
              value={cfg.useWorkshopFilter ?? false}
              onToggle={() => update({ useWorkshopFilter: !cfg.useWorkshopFilter })}
              hint="Also leave out what the Workshop's exclusion filter does: its tags join Unwanted tags, its words join Unwanted words (matched as whole words here), its exceptions join Keep anyway."
            />
            <Row label="">
              <button
                onClick={() => update({
                  dislikeWords: DEFAULT_RECOMBINER_SETTINGS.dislikeWords,
                  dislikeTags: DEFAULT_RECOMBINER_SETTINGS.dislikeTags,
                  dislikeExceptions: DEFAULT_RECOMBINER_SETTINGS.dislikeExceptions,
                })}
                className={`${BAR_BTN} ${BAR_BTN_GHOST}`}
              >
                Reset to defaults
              </button>
            </Row>

            <GroupLabel>Colour</GroupLabel>
            <ToggleField
              label="Decolour"
              value={cfg.decolourEnabled}
              onToggle={() => update({ decolourEnabled: !cfg.decolourEnabled })}
              hint="Strip hardcoded colours off the outfit — `white shirt` becomes `shirt` — so the model chooses. A proven prompt wears the same clothes every time; this is what gives that back."
            />
            {cfg.decolourEnabled && (
              <>
                <ToggleField
                  label="Patterns too"
                  value={cfg.stripPatterns}
                  onToggle={() => update({ stripPatterns: !cfg.stripPatterns })}
                  hint="`striped`, `plaid`, `floral print` pin a design down as hard as a colour does."
                />
                <ToggleField
                  label="Materials too"
                  value={cfg.stripMaterials}
                  onToggle={() => update({ stripMaterials: !cfg.stripMaterials })}
                  hint="Off by default: a leather jacket is a different garment, not a jacket that happens to be leather-coloured."
                />
                <ToggleField
                  label="Recolour"
                  value={cfg.recolourEnabled}
                  onToggle={() => update({ recolourEnabled: !cfg.recolourEnabled })}
                  hint="Put a new colour back. Stripping alone loses the surprise as well as the sameness; this restores it from a palette rather than at random."
                />
              </>
            )}
            {cfg.decolourEnabled && cfg.recolourEnabled && (
              <>
                <SliderField
                  label="Palette"
                  value={cfg.donorRatio}
                  min={0}
                  max={1}
                  step={0.1}
                  onChange={n => update({ donorRatio: n })}
                  format={n => (n >= 0.99 ? 'copy' : n <= 0.01 ? 'wheel' : `${(n * 100).toFixed(0)}%`)}
                  hint="Left: build a palette on the colour wheel from what each garment is for. Right: copy the colours of a real outfit from your library. Anywhere between mixes the two per prompt."
                />
                <SliderField
                  label="Rarity floor"
                  value={cfg.minTagCount}
                  min={0}
                  max={5000}
                  step={100}
                  onChange={n => update({ minTagCount: n })}
                  format={n => (n >= 1000 ? `${(n / 1000).toFixed(1)}k` : `${n}`)}
                  hint="Danbooru posts a `<colour> <garment>` tag needs before it may be emitted. Higher keeps to combinations the model has clearly seen; lower allows rarer ones. A garment with nothing valid is left bare rather than given an invented tag."
                />
              </>
            )}

            <GroupLabel>Output</GroupLabel>
            <ToggleField
              label="Rules"
              value={cfg.conflictsEnabled}
              onToggle={() => update({ conflictsEnabled: !cfg.conflictsEnabled })}
              hint="Remove tags that cannot coexist after a swap. Turn off to see the raw mix."
            />
            <Row
              label="Detail cap"
              hint={(cfg.minorTagCap ?? 0) === 0
                ? 'Off. A number keeps at most that many accessory, exposure and expression tags per prompt and drops the rest at random — long prompts fail more (two screens: odds x0.67 and x0.57 with 40% of these taken out). The pinned character, eyes and gaze, and coverings are never counted.'
                : `At most ${cfg.minorTagCap} accessory, exposure and expression tags per prompt; the rest go at random. The pinned character, eyes and gaze, and coverings are never counted.`}
            >
              <input
                type="number"
                min={0}
                max={40}
                value={cfg.minorTagCap ?? 0}
                onChange={e => update({ minorTagCap: Math.max(0, parseInt(e.target.value, 10) || 0) })}
                aria-label="Detail cap"
                className={`${FIELD} font-mono tabular-nums`}
              />
            </Row>
            <SliderField
              label="Count"
              value={cfg.count}
              min={1}
              max={2000}
              step={1}
              onChange={n => update({ count: n })}
            />
            <Row label="Seed" hint={cfg.seed === 0 ? 'A fresh batch every run.' : 'Reproduces one exact batch.'}>
              <input
                type="number"
                value={cfg.seed}
                onChange={e => update({ seed: parseInt(e.target.value, 10) || 0 })}
                aria-label="Seed"
                className={`${FIELD} font-mono tabular-nums`}
              />
              <button
                onClick={() => update({ seed: lastSeed || Math.floor(Math.random() * 2 ** 31) })}
                className={BAR_BTN_GHOST}
                title="Lock the last batch's seed"
              >
                <Dices className="w-3 h-3" />
              </button>
              {cfg.seed !== 0 && (
                <button onClick={() => update({ seed: 0 })} className={BAR_BTN_GHOST} title="Back to a fresh batch each run">
                  Auto
                </button>
              )}
            </Row>
          </>
        )}

        {mode === 'export' && (
          <>
            <GroupLabel>For the ComfyUI node</GroupLabel>
            <SegmentField<RecombinerSettings['exportDialect']>
              label="Node"
              value={cfg.exportDialect}
              onChange={v => update({ exportDialect: v })}
              options={[
                { value: 'extended', label: 'Updated' },
                { value: 'legacy', label: 'Original' },
              ]}
              hint={
                cfg.exportDialect === 'extended'
                  ? 'The updated node understands `unless`, `any <noun>`, `contains`/`word`, the keep-one choices (`keep first of`, `keep random side of`, `keep one outfit`…) and the two that add (`insert solo after 1girl`, `append random of`) — so every rule here exports.'
                  : 'The node as originally written. Only delete/replace/append/prepend and whole-tag conditions, so roughly two thirds of the rules cannot be written at all.'
              }
            />
            <SegmentField<RecombinerSettings['exportMode']>
              label="Colours"
              value={cfg.exportMode}
              onChange={v => update({ exportMode: v })}
              options={[
                { value: 'explicit', label: 'One per line' },
                { value: 'compact', label: 'Use {color}' },
              ]}
              hint={
                cfg.exportMode === 'explicit'
                  ? 'A delete line per colour, longest first. Works against the node exactly as it ships — and that ordering is what stops `light blue eyes` losing its `light`.'
                  : 'Shorter, but the node expands {color} over its own list of 17 colours and would miss the other 35. Only after patching it; the patch is printed with the output.'
              }
            />
            <SegmentField<RecombinerSettings['exportColours']>
              label="Which"
              value={cfg.exportColours}
              onChange={v => update({ exportColours: v })}
              options={[
                { value: 'dictValidated', label: 'Real tags' },
                { value: 'all', label: 'All 52' },
              ]}
              hint="Real tags writes only colours the dictionary vouches for on that garment — the same test the recolourer uses, so the export covers exactly what can be generated."
            />
            {cfg.exportColours === 'dictValidated' && (
              <SliderField
                label="Rarity floor"
                value={cfg.minTagCount}
                min={0}
                max={5000}
                step={100}
                onChange={n => update({ minTagCount: n })}
                format={n => (n >= 1000 ? `${(n / 1000).toFixed(1)}k` : `${n}`)}
                hint="Danbooru posts a `<colour> <garment>` tag needs before it may be emitted. Matches the recolourer's threshold."
              />
            )}
            <SegmentField<RecombinerSettings['exportOnUnexportable']>
              label="Exceptions"
              value={cfg.exportOnUnexportable}
              onChange={v => update({ exportOnUnexportable: v })}
              options={[
                { value: 'degrade', label: 'Export anyway' },
                { value: 'skip', label: 'Leave out' },
              ]}
              hint="The DSL has no `unless`. Export anyway writes the rule with a warning comment naming what was lost; Leave out omits it — which for the eye-occlusion rule means omitting the one your hand-written file existed to express."
            />
            <div className="pt-1">
              <RunButton
                onClick={buildExport}
                disabled={running}
                running={running}
                runningLabel="Writing…"
                label="Build rules file"
                icon={<FileDown className="w-3.5 h-3.5" />}
              />
            </div>
          </>
        )}

        {mode === 'rules' && (
          <div className="pt-1">
            {rules.length === 0 ? (
              <p className="text-[10px] text-neutral-600">No rules available.</p>
            ) : (
              <RulesList
                rules={rules}
                disabled={cfg.disabledRules}
                enabledExtra={cfg.enabledExtraRules}
                onToggle={toggleRule}
              />
            )}
          </div>
        )}

        {catalog && !catalog.dictInstalled && mode !== 'rules' && mode !== 'export' && (
          <StatusBox tone="info">
            No tag dictionary installed. The lexicon still runs — every rule but the last is
            plain string matching — but character names have nowhere to go and land in
            Unclassified. Install it from Wildcard Workshop.
          </StatusBox>
        )}

        {mode !== 'rules' && mode !== 'export' && (
          <div className="pt-1">
            <RunButton
              onClick={mode === 'recombine' ? doRecombine : doInspect}
              disabled={running || !canRun}
              running={running}
              runningLabel={mode === 'recombine' ? 'Recombining…' : 'Decomposing…'}
              label={mode === 'recombine' ? 'Recombine' : 'Decompose'}
              icon={mode === 'recombine' ? <Shuffle className="w-3.5 h-3.5" /> : <Scan className="w-3.5 h-3.5" />}
            />
          </div>
        )}
      </div>

      <div className="flex-1 min-w-0 min-h-0 max-lg:min-h-[24rem] flex flex-col">
        {mode === 'export' && exported ? (
          <ExportView
            result={exported}
            onCopy={() => {
              navigator.clipboard.writeText(exported.text)
                .then(() => showToast('Copied', 'success'))
                .catch(e => showToast(`Copy failed: ${e}`, 'error'));
            }}
            onSave={saveExport}
          />
        ) : (
        <>
        <div className="h-7 shrink-0 px-2 flex items-center gap-2 border-b border-white/5">
          <span className={LABEL}>
            {run ? `${run.prompts.length} prompts` : `${decomposed.length} decomposed`}
          </span>
          {run && lastSeed > 0 && (
            <span className="text-[9px] font-mono text-neutral-600">seed {lastSeed}</span>
          )}
          <span className="flex-1" />
          {run && run.prompts.length > 0 && (
            <>
              <button
                onClick={() => {
                  navigator.clipboard.writeText(run.prompts.map(p => p.text).join('\n'))
                    .then(() => showToast(`Copied ${run.prompts.length} prompt(s)`, 'success'))
                    .catch(e => showToast(`Copy failed: ${e}`, 'error'));
                }}
                className={BAR_BTN}
              >
                Copy
              </button>
              <button onClick={exportAll} className={BAR_BTN}>Export</button>
            </>
          )}
        </div>

        <div className="flex-1 min-h-0 overflow-y-auto">
          {running && <div className="p-2"><StatusBox tone="info">{step}</StatusBox></div>}
          {error && <div className="p-2"><StatusBox tone="error">{error}</StatusBox></div>}
          {!running && run && <RunStats stats={run.stats} />}
          {!running && summary && <CoveragePanel summary={summary} />}

          {!running && !run && decomposed.length === 0 && !error && (
            <p className="p-3 text-[10px] text-neutral-600 leading-relaxed">
              Every result starts as one of your own prompts. Choose which components may be
              replaced and the rest is kept exactly as that prompt had it — so the parts nobody
              asked to change still work together. Whatever no longer fits afterwards, like a
              character&apos;s eye colour arriving into a scene that covers the eyes, is removed
              by rule, and each result can show you what it removed and why.
            </p>
          )}

          {run?.prompts.map((prompt, i) => (
            <div key={i} className="border-b border-white/5">
              <button
                onClick={() => setExpanded(expanded === i ? null : i)}
                aria-expanded={expanded === i}
                className="w-full px-2 py-1.5 flex items-start gap-2 text-left hover:bg-white/[0.02]"
              >
                <span className="w-8 shrink-0 text-[9px] font-mono tabular-nums text-neutral-600 pt-px">
                  {prompt.score.toFixed(2)}
                </span>
                <span className="flex-1 min-w-0 text-[10px] text-neutral-300 leading-snug">
                  {prompt.text}
                </span>
                <span
                  className="shrink-0 text-[9px] text-neutral-700 tabular-nums"
                  title="Tags removed by the rules · pairs that never co-occur in your corpus"
                >
                  {prompt.stages.reduce((n, s) => n + s.edits.filter(e => e.op === 'drop').length, 0)}
                  {'▾ '}
                  {prompt.contradictions}
                  {'✕'}
                </span>
              </button>
              {expanded === i && (
                <>
                  <StageTraceView stages={prompt.stages} />
                  <div className="px-2 pb-2 pl-12">
                    <button onClick={() => pinFrom(prompt.text)} className={BAR_BTN_GHOST}>
                      <Pin className="w-3 h-3" /> Pin this character
                    </button>
                  </div>
                </>
              )}
            </div>
          ))}

          {decomposed.map((result, i) => (
            <div key={i} className="border-b border-white/5">
              <button
                onClick={() => setExpanded(expanded === i ? null : i)}
                aria-expanded={expanded === i}
                className="w-full px-2 py-1.5 flex items-start gap-2 text-left hover:bg-white/[0.02]"
              >
                <span className="w-10 shrink-0 text-[9px] font-mono tabular-nums text-neutral-600 pt-px">
                  {(result.coverage * 100).toFixed(0)}%
                </span>
                <span className="flex-1 min-w-0 text-[10px] text-neutral-400 leading-snug line-clamp-2">
                  {result.line}
                </span>
              </button>
              {expanded === i && (
                <>
                  <ComponentBlocks blocks={result.blocks} />
                  <div className="px-2 pb-2 pl-[6.5rem]">
                    <button onClick={() => pinFrom(result.line)} className={BAR_BTN_GHOST}>
                      <Pin className="w-3 h-3" /> Pin this character
                    </button>
                  </div>
                </>
              )}
            </div>
          ))}
        </div>
        </>
        )}
      </div>
    </div>
  );
};
