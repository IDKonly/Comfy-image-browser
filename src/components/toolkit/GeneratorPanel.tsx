import { useState, useEffect } from 'react';
import { open, save } from '@tauri-apps/plugin-dialog';
import { Sparkles, Copy, Download, Dices } from 'lucide-react';
import { useToast } from '../Toast';
import { useAppStore } from '../../store/useAppStore';
import { settingsStore } from '../../api/settings';
import { api } from '../../api';
import { loadClassifierPreset, listClassifierPresets } from '../tagclassifier/presets';
import { runPromptGenerator, type GeneratedPrompt } from '../../api/promptGenerator';
import type { BundleStats, GeneratorSettings } from '../../store/types';
import { DEFAULT_GENERATOR_SETTINGS, DEFAULT_REGISTER_WEIGHT } from '../../store/types';
import { LABEL, BAR_BTN, BAR_BTN_GHOST } from '../ui/tokens';
import {
  FolderField, SliderField, SelectField, ToggleField, Row,
  RunButton, StatusBox, GroupLabel, LIST_RENDER_CAP, MoreRows,
} from './fields';
import { WorkshopFilterApplied } from './WorkshopFilterLink';
import { FIELD } from '../ui/tokens';

/** One number from a finished run, with the label under it. */
const Stat = ({ label, value, hint }: { label: string; value: string; hint?: string }) => (
  <div className="min-w-0" title={hint}>
    <div className="text-[11px] font-mono font-black text-neutral-200 tabular-nums truncate">{value}</div>
    <div className="text-[8.5px] font-black uppercase tracking-wide text-neutral-600 truncate">{label}</div>
  </div>
);

/**
 * What the batch actually is, rather than just how many lines came back.
 *
 * `coherence` and `contradictions` are measured against the source corpus itself:
 * coherence is the mean co-occurrence strength of every tag pair in a prompt, and a
 * contradiction is a pair of individually-common tags this corpus has never once put
 * together. `novelty` is the control on both — a sampler could score perfectly by
 * replaying source lines verbatim, and this says how often it did.
 */
const StatsPanel = ({ stats }: { stats: BundleStats }) => (
  <div className="bg-solid-card border border-white/5 rounded-md p-1.5 space-y-1.5">
    <div className="grid grid-cols-3 gap-x-2 gap-y-1.5">
      <Stat label="Coherence" value={stats.coherence >= 0 ? `+${stats.coherence.toFixed(3)}` : stats.coherence.toFixed(3)}
        hint="Mean co-occurrence (PMI) over every tag pair in a prompt. Higher means the result looks more like something this corpus would contain." />
      <Stat label="Contradictions" value={stats.contradictions.toFixed(2)}
        hint="Pairs per prompt of individually-common tags this corpus has NEVER put together. Lower is better." />
      <Stat label="Novelty" value={`${(stats.novelty * 100).toFixed(1)}%`}
        hint="Share of prompts that are not a verbatim repeat of a source line." />
      <Stat label="Corpus" value={stats.distinctLines.toLocaleString()}
        hint={`${stats.corpusLines.toLocaleString()} lines read, ${stats.distinctLines.toLocaleString()} distinct`} />
      <Stat label="Duplicates" value={`${(stats.duplicateRate * 100).toFixed(0)}%`}
        hint="Share of the source corpus that repeated an earlier line. Batch-generated folders repeat a lot, and a bundle of copies has nothing to vary." />
      <Stat label="Avg tags" value={stats.avgTags.toFixed(1)} />
    </div>
    {stats.registers.length > 0 && (
      <div className="pt-1 border-t border-white/5 space-y-0.5">
        {stats.registers.map(r => (
          <div key={r.name} className="flex items-center gap-2 text-[9px] font-mono tabular-nums">
            <span className="w-20 shrink-0 truncate text-neutral-400">{r.name}</span>
            <span className="w-14 shrink-0 text-right text-neutral-500">{r.lines.toLocaleString()} src</span>
            <span className="w-16 shrink-0 text-right text-blue-400 font-black">{r.prompts} drawn</span>
            <span className="flex-1 min-w-0 text-right text-neutral-600 truncate">
              {r.reachable >= 1e6 ? `${(r.reachable / 1e6).toFixed(1)}M` : Math.round(r.reachable).toLocaleString()} combos
            </span>
          </div>
        ))}
      </div>
    )}
  </div>
);

/** Samples N coherent prompts from the library. Config left, generated prompts right. */
export const GeneratorPanel = () => {
  const [cfg, setCfg] = useState(DEFAULT_GENERATOR_SETTINGS as GeneratorSettings);
  const [presets, setPresets] = useState([] as string[]);
  const [presetRegisters, setPresetRegisters] = useState([] as string[]);
  const [running, setRunning] = useState(false);
  const [step, setStep] = useState('');
  const [prompts, setPrompts] = useState([] as GeneratedPrompt[]);
  const [stats, setStats] = useState(null as BundleStats | null);
  /** The seed the last batch actually used, so an auto-seeded run stays recoverable. */
  const [lastSeed, setLastSeed] = useState(0);
  const [error, setError] = useState(null as string | null);
  const [loaded, setLoaded] = useState(false);

  const workshopFilter = useAppStore(s => s.workshopFilter);
  const { showToast } = useToast();

  useEffect(() => {
    const init = async () => {
      const saved = await settingsStore.get<GeneratorSettings>('generator_settings');
      if (saved) setCfg({ ...DEFAULT_GENERATOR_SETTINGS, ...saved });
      try { setPresets(await listClassifierPresets()); } catch {}
      setLoaded(true);
    };
    init();
  }, []);

  useEffect(() => {
    if (!loaded) return;
    settingsStore.set('generator_settings', cfg);
    settingsStore.save();
  }, [cfg, loaded]);

  // Detect registers of the selected preset (for the register filter dropdown).
  useEffect(() => {
    let active = true;
    loadClassifierPreset(cfg.presetName)
      .then(p => {
        if (!active) return;
        const names = p.registers.map(r => r.name);
        setPresetRegisters(names);
        // Drop a stale register filter that no longer exists in this preset.
        if (cfg.register && !names.includes(cfg.register)) setCfg(prev => ({ ...prev, register: '' }));
      })
      .catch(() => { if (active) setPresetRegisters([]); });
    return () => { active = false; };
  }, [cfg.presetName]);

  const update = (patch: Partial<GeneratorSettings>) => setCfg(prev => ({ ...prev, ...patch }));

  // Scene mix is all-or-nothing: as soon as one slider is touched the weights define the
  // whole mix, so every register is shown on the same scale and as its resulting share.
  const steering = presetRegisters.some(n => cfg.registerWeights[n] != null);
  const weightTotal = steering
    ? presetRegisters.reduce((sum, n) => sum + (cfg.registerWeights[n] ?? DEFAULT_REGISTER_WEIGHT), 0)
    : 0;

  const pickFolder = async () => {
    const selected = await open({ directory: true, multiple: false });
    if (selected && typeof selected === 'string') update({ sourceFolder: selected });
  };

  const run = async () => {
    if (!cfg.sourceFolder) {
      showToast('Set a source folder first', 'error');
      return;
    }
    setRunning(true);
    setError(null);
    setPrompts([]);
    setStats(null);
    setStep('');
    // Seed 0 means "surprise me": a fresh one every run. Any other value reproduces its
    // batch exactly, which is what makes a good batch recoverable.
    const seed = cfg.seed === 0 ? Math.floor(Math.random() * 2 ** 31) : cfg.seed;
    try {
      const result = await runPromptGenerator({ ...cfg, workshopFilter, seed }, s => setStep(s));
      setPrompts(result.prompts);
      setStats(result.stats ?? null);
      setLastSeed(seed);
      showToast(`Generated ${result.prompts.length} prompt(s) from ${result.corpusSize} sources`, 'success');
    } catch (e: any) {
      const msg = e?.message ?? String(e);
      setError(msg);
      showToast(msg, 'error');
    } finally {
      setRunning(false);
      setStep('');
    }
  };

  const copyAll = () => {
    navigator.clipboard.writeText(prompts.map(p => p.text).join('\n'))
      .then(() => showToast(`Copied ${prompts.length} prompt(s)`, 'success'))
      .catch(e => showToast(`Copy failed: ${e}`, 'error'));
  };

  const exportAll = async () => {
    if (prompts.length === 0) return;
    try {
      const path = await save({ filters: [{ name: 'Text', extensions: ['txt'] }], defaultPath: 'generated_prompts.txt' });
      if (path) {
        await api.saveToFile(path, prompts.map(p => p.text).join('\n'));
        showToast('Exported', 'success');
      }
    } catch (e: any) {
      showToast(e?.message ?? String(e), 'error');
    }
  };

  return (
    <div className="flex-1 min-h-0 flex max-lg:flex-col">
      {/* Config column */}
      <div className="w-[26rem] max-lg:w-full shrink-0 lg:border-r border-white/5 flex flex-col min-h-0">
        <div className="flex-1 min-h-0 overflow-y-auto scrollbar-thin p-2 space-y-1.5">
          <GroupLabel>Corpus</GroupLabel>
          <FolderField label="Source" value={cfg.sourceFolder} onPick={pickFolder} />
          <ToggleField label="Recursive" value={cfg.recursive} onToggle={() => update({ recursive: !cfg.recursive })} />
          <SelectField
            label="Preset"
            value={cfg.presetName}
            onChange={v => update({ presetName: v })}
            options={[{ value: 'default', label: 'default (current)' }, ...presets.map(p => ({ value: p, label: p }))]}
          />
          {presetRegisters.length > 0 && cfg.mode === 'pmi' && (
            <SelectField
              label="Register"
              value={cfg.register}
              onChange={v => update({ register: v })}
              options={[{ value: '', label: 'All registers' }, ...presetRegisters.map(r => ({ value: r, label: r }))]}
              hint="Draw fragments only from this scene, keeping combinations coherent."
            />
          )}

          <WorkshopFilterApplied />

          <GroupLabel>Generation</GroupLabel>
          <SelectField
            label="Sampler"
            value={cfg.mode}
            onChange={v => update({ mode: v as GeneratorSettings['mode'] })}
            options={[
              { value: 'bundle', label: 'Bundle — one look per prompt' },
              { value: 'pmi', label: 'PMI — independent, maximum variety' },
            ]}
            hint={cfg.mode === 'bundle'
              ? 'Draws one neighbourhood of the corpus, then a fragment per group from inside it, so the clothes and the pose come from lines that already resembled each other.'
              : 'Draws each group independently and scores fragments by co-occurrence. More varied, and more likely to combine things the corpus never combined.'}
          />
          <Row
            label="Must include"
            hint="Anchors every prompt — remaining groups are filled with compatible fragments."
          >
            <textarea
              value={cfg.mustInclude}
              onChange={e => update({ mustInclude: e.target.value })}
              placeholder="1girl, masterpiece, … (leave empty for pure random)"
              aria-label="Must-include tags"
              className="w-full h-14 bg-solid-base border border-white/10 focus:border-blue-500/50 rounded-md px-1.5 py-1 text-[10px] font-mono text-neutral-100 placeholder-neutral-600 outline-none resize-none scrollbar-thin transition-colors"
            />
          </Row>
          <SliderField label="Count" min={1} max={2000} step={1} value={cfg.count} onChange={n => update({ count: n })}
            hint="Upper bound. Fewer come back when the corpus cannot fill it with distinct prompts." />

          {cfg.mode === 'bundle' ? (
            <>
              <SliderField
                label="Bundle width" min={1} max={30} step={1} value={cfg.k}
                onChange={n => update({ k: n })}
                format={n => `k=${n}`}
                hint="How many neighbouring lines each prompt may borrow from. Low is conservative — more coherent, more repetition of the source. High is adventurous. Around 8 was the elbow on a 19,871-image corpus."
              />
              <ToggleField
                label="De-duplicate" value={cfg.dedupeCorpus}
                onToggle={() => update({ dedupeCorpus: !cfg.dedupeCorpus })}
                hint="Drop identical source lines before bundling. Batch-generated folders repeat heavily (44% in one real folder), and a bundle of copies has nothing left to vary."
              />
            </>
          ) : (
            <SliderField
              label="Min score" min={-2} max={4} step={0.1}
              value={cfg.minScore} onChange={n => update({ minScore: n })}
              format={n => n.toFixed(1)}
              hint="PMI threshold; higher = stricter and more coherent but less varied. 0 keeps positive co-occurrence."
            />
          )}

          <Row label="Seed" hint="0 draws a fresh batch every run. Set a number — or press the dice to keep the one you just got — to reproduce a batch exactly.">
            <input
              type="number" value={cfg.seed}
              onChange={e => update({ seed: parseInt(e.target.value) || 0 })}
              aria-label="Sampling seed"
              className={`${FIELD} flex-1 min-w-0`}
            />
            <button
              onClick={() => update({ seed: lastSeed || Math.floor(Math.random() * 2 ** 31) })}
              title={lastSeed ? `Lock the seed of the batch on screen (${lastSeed})` : 'Pick a random seed'}
              aria-label="Lock or randomise the seed"
              className="h-6 max-lg:h-11 px-2 shrink-0 rounded-md border border-white/10 bg-solid-base text-neutral-400 hover:text-white hover:border-white/25 transition-colors"
            >
              <Dices className="w-3.5 h-3.5" />
            </button>
            {cfg.seed !== 0 && (
              <button
                onClick={() => update({ seed: 0 })}
                title="Back to a fresh batch every run"
                className="h-6 max-lg:h-11 px-2 shrink-0 rounded-md border border-white/10 bg-solid-base text-[9px] font-black uppercase tracking-wide text-neutral-400 hover:text-white transition-colors"
              >
                Auto
              </button>
            )}
          </Row>

          {cfg.mode === 'bundle' && presetRegisters.length > 0 && (
            <>
              <GroupLabel>Scene mix</GroupLabel>
              <p className="text-[9px] text-neutral-600 leading-snug pl-[7.5rem]">
                {steering
                  ? 'Relative weights — the number beside each slider is its share of the batch. Zero leaves that scene out entirely.'
                  : 'Untouched, every scene appears in proportion to its share of the corpus. Move any slider to take over the mix.'}
              </p>
              {presetRegisters.map(name => {
                // Once any slider is touched the weights govern the whole mix, so an
                // untouched one sits at the shared default rather than at a corpus share
                // it cannot be compared against.
                const value = steering
                  ? cfg.registerWeights[name] ?? DEFAULT_REGISTER_WEIGHT
                  : DEFAULT_REGISTER_WEIGHT;
                const share = steering && weightTotal > 0 ? (value / weightTotal) * 100 : null;
                return (
                  <SliderField
                    key={name} label={name} min={0} max={100} step={1}
                    value={value}
                    onChange={n => update({ registerWeights: { ...cfg.registerWeights, [name]: n } })}
                    format={() => (share == null ? 'corpus' : `${share.toFixed(0)}%`)}
                  />
                );
              })}
              {Object.keys(cfg.registerWeights).length > 0 && (
                <Row label="">
                  <button
                    onClick={() => update({ registerWeights: {} })}
                    className="h-6 max-lg:h-11 px-2 rounded-md border border-white/10 bg-solid-base text-[9px] font-black uppercase tracking-wide text-neutral-400 hover:text-white transition-colors"
                  >
                    Follow the corpus
                  </button>
                </Row>
              )}
            </>
          )}
        </div>

        <div className="shrink-0 p-2 border-t border-white/5 bg-solid-panel">
          <RunButton
            onClick={run}
            disabled={running || !cfg.sourceFolder}
            running={running}
            runningLabel="Generating…"
            label="Generate prompts"
            icon={<Sparkles className="w-3.5 h-3.5" />}
          />
        </div>
      </div>

      {/* Results */}
      <div className="flex-1 min-h-0 min-w-0 flex flex-col bg-solid-nested">
        <div className="h-7 max-lg:h-14 shrink-0 flex items-center gap-1.5 px-2 border-b border-white/5 bg-solid-panel">
          <span className={LABEL}>{prompts.length} prompts</span>
          {lastSeed > 0 && (
            <span className="text-[9px] font-mono text-neutral-600 tabular-nums" title="Seed of the batch on screen — put it in the Seed field to get this batch back">
              seed {lastSeed}
            </span>
          )}
          <div className="flex-1" />
          {prompts.length > 0 && (
            <>
              <button onClick={copyAll} className={`${BAR_BTN} ${BAR_BTN_GHOST}`}><Copy className="w-3 h-3" /> Copy</button>
              <button onClick={exportAll} className={`${BAR_BTN} ${BAR_BTN_GHOST}`}><Download className="w-3 h-3" /> Export</button>
            </>
          )}
        </div>

        <div className="flex-1 min-h-0 overflow-y-auto scrollbar-thin p-2 space-y-1">
          {running && step && <StatusBox tone="info">{step}</StatusBox>}
          {error && !running && <StatusBox tone="error">{error}</StatusBox>}
          {!running && stats && <StatsPanel stats={stats} />}
          {!running && !error && prompts.length === 0 && (
            <p className={`${LABEL} p-1`}>Generated prompts appear here</p>
          )}
          {/* Copy and Save still take every prompt; only the drawing stops at the cap. */}
          {prompts.slice(0, LIST_RENDER_CAP).map((p, i) => (
            <div key={i} className="flex items-start gap-1.5 px-1.5 py-1 bg-solid-card border border-white/5 rounded-md">
              <span className="w-8 shrink-0 text-right text-[9px] font-mono font-black text-neutral-600 tabular-nums leading-4">
                {p.score.toFixed(2)}
              </span>
              <span className="flex-1 min-w-0 text-[10.5px] font-mono text-neutral-300 leading-4 break-words">{p.text}</span>
            </div>
          ))}
          <MoreRows total={prompts.length} />
        </div>
      </div>
    </div>
  );
};
