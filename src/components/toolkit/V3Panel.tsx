import { useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { save } from '@tauri-apps/plugin-dialog';
import { Copy, FileDown, Wand2 } from 'lucide-react';
import { api } from '../../api';
import { v3Produce } from '../../api/v3';
import { settingsStore } from '../../api/settings';
import { useToast } from '../Toast';
import { SliderField, ToggleField, RunButton, StatusBox, GroupLabel, Row, LIST_RENDER_CAP, MoreRows } from './fields';
import { WorkshopFilterToggle, useWorkshopExclusions, withExtraTags } from './WorkshopFilterLink';
import { splitCommaOrNewline } from '../wildcardtools/utils';
import { LABEL, FIELD, BAR_BTN, BAR_BTN_GHOST } from '../ui/tokens';

interface V3Settings {
  count: number;
  pairShare: number;
  cards: boolean;
  must: string;
  ban: string;
  boost: string;
  /** Interpreter with the generator's packages; empty = let the backend find one. */
  python: string;
  /** Also ban the Workshop filter's whole tags. */
  useWorkshopFilter: boolean;
}

const DEFAULTS: V3Settings = {
  count: 200, pairShare: 0.5, cards: false, must: '', ban: '', boost: '', python: '', useWorkshopFilter: false,
};

/** A comma-separated tag list, one row. */
const TagsField = ({ label, value, onChange, placeholder, hint }: {
  label: string; value: string; onChange: (v: string) => void; placeholder: string; hint?: string;
}) => (
  <Row label={label} hint={hint}>
    <input
      value={value}
      onChange={e => onChange(e.target.value)}
      placeholder={placeholder}
      aria-label={label}
      spellCheck={false}
      className={`${FIELD} font-mono`}
    />
  </Row>
);

/**
 * Prompts from the v3 generator, the one the user's blind rounds chose (r3, 2026-10-15).
 *
 * Each prompt is the safest of eight drafts by the risk models, with a price on drifting from
 * the generator's own mix of hand load, garments and places (and, for one girl, the rating), so
 * choosing safe drafts does not slowly turn every scene plain. Measured: one girl 2.7-4% thrown
 * out, girl and boy 4.7%. The output is the content only — the workflow adds its quality block —
 * one prompt a line, ready for the workflow's queue node.
 */
export const V3Panel = () => {
  const [cfg, setCfg] = useState(DEFAULTS);
  const [loaded, setLoaded] = useState(false);
  const [running, setRunning] = useState(false);
  const [progress, setProgress] = useState(0);
  const [lines, setLines] = useState([] as string[]);
  const [error, setError] = useState(null as string | null);
  const { showToast } = useToast();
  const workshop = useWorkshopExclusions();

  useEffect(() => {
    (async () => {
      const saved = await settingsStore.get<V3Settings>('v3_producer');
      if (saved) setCfg({ ...DEFAULTS, ...saved });
      setLoaded(true);
    })();
    const unlisten = listen('v3-produce-progress', (event: any) => {
      if (typeof event.payload === 'number') setProgress(event.payload);
    });
    return () => { unlisten.then(f => f()); };
  }, []);

  useEffect(() => {
    if (!loaded) return;
    settingsStore.set('v3_producer', cfg);
    settingsStore.save();
  }, [cfg, loaded]);

  const update = (patch: Partial<V3Settings>) => setCfg(prev => ({ ...prev, ...patch }));

  const run = async () => {
    setRunning(true);
    setProgress(0);
    setError(null);
    try {
      const ban = cfg.useWorkshopFilter
        ? withExtraTags(splitCommaOrNewline(cfg.ban), workshop.tags).join(', ')
        : cfg.ban;
      const out = await v3Produce(cfg.count, cfg.pairShare, cfg.cards, { must: cfg.must, ban, boost: cfg.boost }, cfg.python);
      setLines(out);
      showToast(`Generated ${out.length} prompt(s)`, 'success');
    } catch (e: any) {
      const message = e?.message ?? String(e);
      setError(message);
      showToast(message.split('\n')[0], 'error');
    } finally {
      setRunning(false);
      setProgress(0);
    }
  };

  const copyAll = async () => {
    await navigator.clipboard.writeText(lines.join('\n'));
    showToast(`Copied ${lines.length} prompt(s)`, 'success');
  };

  const saveAll = async () => {
    const path = await save({ filters: [{ name: 'Text', extensions: ['txt'] }], defaultPath: 'v3_prompts.txt' });
    if (typeof path === 'string') {
      await api.saveToFile(path, lines.join('\n'));
      showToast('Saved', 'success');
    }
  };

  // ~0.7 s a prompt on the CPU, plus loading the model once.
  const minutes = Math.max(1, Math.round((cfg.count * 0.7 + 15) / 60));

  return (
    <div className="flex-1 min-h-0 flex max-lg:flex-col">
      <div className="w-[26rem] max-lg:w-full shrink-0 lg:border-r border-white/5 flex flex-col min-h-0">
        <div className="flex-1 min-h-0 overflow-y-auto scrollbar-thin p-2 space-y-1.5">
          <GroupLabel>Batch</GroupLabel>
          <SliderField
            label="Prompts"
            value={cfg.count}
            min={10}
            max={2000}
            step={10}
            onChange={n => update({ count: n })}
            hint={`About ${minutes} min on the CPU — fine while ComfyUI draws.`}
          />
          <SliderField
            label="Girl + boy"
            value={cfg.pairShare}
            min={0}
            max={1}
            step={0.05}
            onChange={n => update({ pairShare: n })}
            format={n => `${Math.round(n * 100)}%`}
            hint="The rest are one girl alone."
          />
          <ToggleField
            label="Character cards"
            value={cfg.cards}
            onToggle={() => update({ cards: !cfg.cards })}
            hint="Keep a character's glasses, ribbons and other trademarks. Not yet tested on its own in a blind round."
          />

          <GroupLabel>Steer</GroupLabel>
          <TagsField
            label="Include"
            value={cfg.must}
            onChange={v => update({ must: v })}
            placeholder="classroom, school uniform"
            hint="In every prompt, each put where the model would write it, so the rest is written around it. One the body rules cannot fit is left out and reported."
          />
          <TagsField
            label="Exclude"
            value={cfg.ban}
            onChange={v => update({ ban: v })}
            placeholder="glasses"
            hint="Never chosen."
          />
          <WorkshopFilterToggle
            value={cfg.useWorkshopFilter}
            onToggle={() => update({ useWorkshopFilter: !cfg.useWorkshopFilter })}
            hint="Also never choose the Workshop filter's whole tags. Its partial words and exceptions do not apply here — the generator bans tags, not words."
          />
          <TagsField
            label="Favour"
            value={cfg.boost}
            onChange={v => update({ boost: v })}
            placeholder="smile, outdoors"
            hint="Made likelier, not forced."
          />

          <GroupLabel>Setup</GroupLabel>
          <TagsField
            label="Python"
            value={cfg.python}
            onChange={v => update({ python: v })}
            placeholder="auto: .venv beside tools/, then python"
            hint="The interpreter (or its environment's folder) that has torch and numpy. Empty: COMFYVIEW_PYTHON, a .venv or venv in tools/v3, tools or the folder above, then python on the PATH."
          />

          <GroupLabel>How a prompt is chosen</GroupLabel>
          <p className="text-[10px] text-neutral-500 leading-snug px-1">
            Eight drafts are written for every prompt and the safest is kept, read by the risk
            models trained on your sorting. A price on drifting from the generator's own mix keeps
            hand poses, outfits and places from thinning out as only safe drafts win. Measured in
            the blind rounds: one girl 2.7–4% thrown out, girl and boy 4.7%.
          </p>
        </div>

        <div className="shrink-0 p-2 border-t border-white/5 bg-solid-panel space-y-1.5">
          {running && (
            <div className="h-0.5 bg-solid-base rounded-full overflow-hidden">
              <div className="h-full bg-blue-600 transition-all duration-300 ease-out" style={{ width: `${progress}%` }} />
            </div>
          )}
          {error && !running && (
            <StatusBox tone="error">
              <p className="whitespace-pre-wrap break-all">{error}</p>
            </StatusBox>
          )}
          <RunButton
            onClick={run}
            disabled={running}
            running={running}
            runningLabel={`Generating… ${Math.round(progress)}%`}
            label={`Generate ${cfg.count} prompts`}
            icon={<Wand2 className="w-3.5 h-3.5" />}
          />
        </div>
      </div>

      <div className="flex-1 min-h-0 min-w-0 flex flex-col bg-solid-nested">
        <div className="h-7 max-lg:h-14 shrink-0 flex items-center gap-1.5 px-2 border-b border-white/5 bg-solid-panel">
          <span className={LABEL}>{lines.length} prompts</span>
          <div className="flex-1" />
          <button onClick={copyAll} disabled={lines.length === 0} className={`${BAR_BTN} ${BAR_BTN_GHOST} disabled:opacity-40`}>
            <Copy className="w-3 h-3" /> Copy
          </button>
          <button onClick={saveAll} disabled={lines.length === 0} className={`${BAR_BTN} ${BAR_BTN_GHOST} disabled:opacity-40`}>
            <FileDown className="w-3 h-3" /> Save
          </button>
        </div>
        <div className="flex-1 min-h-0 overflow-y-auto scrollbar-thin p-1">
          {lines.length === 0 ? (
            <p className={`${LABEL} p-1`}>No prompts yet — Generate makes a batch</p>
          ) : (
            <>
              {lines.slice(0, LIST_RENDER_CAP).map((l, i) => (
                <p key={i} className="px-1.5 py-0.5 text-[10px] font-mono text-neutral-400 break-words hover:bg-white/5 rounded">
                  {l}
                </p>
              ))}
              <MoreRows total={lines.length} />
            </>
          )}
        </div>
      </div>
    </div>
  );
};
