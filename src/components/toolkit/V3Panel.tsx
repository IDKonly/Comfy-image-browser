import { useCallback, useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { open, save, confirm } from '@tauri-apps/plugin-dialog';
import { Copy, FileDown, FolderOpen, RefreshCw, RotateCcw, Send, Sparkles, Wand2 } from 'lucide-react';
import { api } from '../../api';
import {
  v3Produce,
  v3Cancel,
  v3RetrainStatus,
  v3MarkSortedFolder,
  v3RetrainRun,
  v3RetrainRollback,
  v3ComfyStatus,
  v3ComfySend,
  V3ComfyProgress,
  V3ComfyStatus,
  V3RetrainProgress,
  V3RetrainReport,
  V3RetrainStatus,
} from '../../api/v3';
import { useToast } from '../Toast';
import {
  SliderField,
  ToggleField,
  SelectField,
  RunButton,
  StatusBox,
  GroupLabel,
  Row,
  LIST_RENDER_CAP,
  MoreRows,
} from './fields';
import { WorkshopFilterToggle, useWorkshopExclusions, withExtraTags } from './WorkshopFilterLink';
import { splitCommaOrNewline } from '../wildcardtools/utils';
import {
  LABEL,
  FIELD,
  BAR_BTN,
  BAR_BTN_GHOST,
  BAR_BTN_PRIMARY,
  LIST_CARD,
  SEGMENT,
  SEGMENT_BTN,
} from '../ui/tokens';

interface V3Settings {
  count: number;
  pairShare: number;
  explore: number;
  antiNear: boolean;
  character: string;
  must: string;
  ban: string;
  boost: string;
  /** Interpreter with the generator's packages; empty = let the backend find one. */
  python: string;
  /** Also ban the Workshop filter's whole tags. */
  useWorkshopFilter: boolean;
  /** Direct ComfyUI submission settings. */
  comfyUrl: string;
  comfyTemplate: string;
  comfySubfolder: string;
  comfySize: string;
  autoSendComfy: boolean;
}

const DEFAULTS: V3Settings = {
  count: 200,
  pairShare: 0.5,
  explore: 0.15,
  antiNear: true,
  character: '',
  must: '',
  ban: '',
  boost: '',
  python: '',
  useWorkshopFilter: false,
  comfyUrl: 'http://127.0.0.1:8188',
  comfyTemplate: '',
  comfySubfolder: 'auto screening/v3auto/{date}',
  comfySize: 'template',
  autoSendComfy: false,
};

const parseComfySize = (size: string): { width: number | null; height: number | null } => {
  const m = /^(\d+)x(\d+)$/.exec(size);
  return m ? { width: Number(m[1]), height: Number(m[2]) } : { width: null, height: null };
};

/** A comma-separated tag list, one row. */
const TagsField = ({
  label,
  value,
  onChange,
  placeholder,
  hint,
}: {
  label: string;
  value: string;
  onChange: (v: string) => void;
  placeholder: string;
  hint?: string;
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

const fmtPct = (k: number, n: number) => (n > 0 ? `${((k / n) * 100).toFixed(1)}% (${k}/${n})` : '—');

/**
 * Prompts from the v3 Multi-LoRA generator (`LoRA_ts` + `LoRA_keep` - `LoRA_fail`) steered by the
 * `FailurePreferenceCritic`, plus a self-improvement workflow (`Self-Improve` tab) that syncs
 * Keep/Pass/Trash outcomes, runs `Keep > Pass` DPO, checks the offline safety gate, and supports
 * 1-click snapshot rollback.
 */
export const V3Panel = () => {
  const [cfg, setCfg] = useState<V3Settings>(DEFAULTS);
  const [loaded, setLoaded] = useState(false);
  const [running, setRunning] = useState(false);
  const [progress, setProgress] = useState(0);
  const [activeDevice, setActiveDevice] = useState<string | null>(null);
  const [lines, setLines] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);

  const [rightTab, setRightTab] = useState<'prompts' | 'improve'>('prompts');
  const [retrainStatus, setRetrainStatus] = useState<V3RetrainStatus | null>(null);
  const [statusLoading, setStatusLoading] = useState(false);
  const [statusError, setStatusError] = useState<string | null>(null);
  const [retrainDevice, setRetrainDevice] = useState<'auto' | 'cpu' | 'cuda'>('auto');
  const [retraining, setRetraining] = useState(false);
  const [retrainProgress, setRetrainProgress] = useState<V3RetrainProgress>({ pct: 0, stage: '' });
  const [retrainReport, setRetrainReport] = useState<V3RetrainReport | null>(null);

  const [comfyStatus, setComfyStatus] = useState<V3ComfyStatus | null>(null);
  const [comfyChecking, setComfyChecking] = useState(false);
  const [sending, setSending] = useState(false);
  const [comfyProgress, setComfyProgress] = useState<V3ComfyProgress>({ pct: 0, stage: '' });
  const [promptLimit, setPromptLimit] = useState(LIST_RENDER_CAP);

  const runTokenRef = useRef(0);
  const sendTokenRef = useRef(0);
  const retrainTokenRef = useRef(0);

  const { showToast } = useToast();
  const workshop = useWorkshopExclusions();

  useEffect(() => {
    (async () => {
      try {
        if (typeof api?.getSettings === 'function') {
          const s = await api.getSettings();
          if (s?.aiComposer) setCfg({ ...DEFAULTS, ...s.aiComposer });
        }
      } catch {
        /* fallback to defaults */
      }
      setLoaded(true);
    })();
    const unlistenProduce = listen<number>('v3-produce-progress', event => {
      if (typeof event.payload === 'number') setProgress(event.payload);
    });
    const unlistenDevice = listen<string>('v3-produce-device', event => {
      if (typeof event.payload === 'string' && event.payload.trim()) {
        setActiveDevice(event.payload.trim());
      }
    });
    const unlistenRetrain = listen<V3RetrainProgress>('v3-retrain-progress', event => {
      if (event.payload && typeof event.payload.pct === 'number') {
        setRetrainProgress(event.payload);
      }
    });
    const unlistenComfy = listen<V3ComfyProgress>('v3-comfy-progress', event => {
      if (event.payload && typeof event.payload.pct === 'number') {
        setComfyProgress(event.payload);
      }
    });
    return () => {
      unlistenProduce.then(f => f());
      unlistenDevice.then(f => f());
      unlistenRetrain.then(f => f());
      unlistenComfy.then(f => f());
    };
  }, []);

  useEffect(() => {
    if (!loaded || typeof api?.patchSettings !== 'function') return;
    const timer = setTimeout(() => {
      void api.patchSettings({ aiComposer: cfg }).catch(() => {});
    }, 300);
    return () => clearTimeout(timer);
  }, [cfg, loaded]);

  const update = (patch: Partial<V3Settings>) => setCfg(prev => ({ ...prev, ...patch }));

  const checkComfyStatus = useCallback(async () => {
    setComfyChecking(true);
    try {
      const st = await v3ComfyStatus(cfg.comfyUrl, cfg.python);
      setComfyStatus(st);
    } catch (e: any) {
      setComfyStatus({
        reachable: false,
        url: cfg.comfyUrl,
        running: 0,
        pending: 0,
        default_template_ready: false,
        error: e?.message ?? String(e),
      });
    } finally {
      setComfyChecking(false);
    }
  }, [cfg.comfyUrl, cfg.python]);

  useEffect(() => {
    if (loaded) {
      checkComfyStatus();
    }
    // Check ComfyUI connectivity once after saved settings load.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [loaded]);

  const sendToComfy = useCallback(
    async (targetLines: string[]) => {
      if (!targetLines.length) return;
      const token = ++sendTokenRef.current;
      setSending(true);
      setComfyProgress({ pct: 1, stage: 'Connecting…' });
      setError(null);
      try {
        const { width, height } = parseComfySize(cfg.comfySize);
        const res = await v3ComfySend(
          targetLines,
          {
            url: cfg.comfyUrl,
            template: cfg.comfyTemplate,
            subfolder: cfg.comfySubfolder,
            width,
            height,
          },
          cfg.python,
        );
        if (token !== sendTokenRef.current) return;
        if (res.failed > 0) {
          const msg = `Queued ${res.queued}/${res.total} in ComfyUI (${res.failed} failed: ${res.errors[0] ?? ''})`;
          setError(msg);
          showToast(msg, 'error');
        } else {
          showToast(`Queued ${res.queued}/${res.total} image(s) in ComfyUI (${res.subfolder})`, 'success');
        }
        checkComfyStatus();
      } catch (e: any) {
        if (token !== sendTokenRef.current) return;
        const msg = e?.message ?? String(e);
        setError(msg);
        showToast(msg.split('\n')[0], 'error');
      } finally {
        if (token === sendTokenRef.current) {
          setSending(false);
          setComfyProgress({ pct: 0, stage: '' });
        }
      }
    },
    [cfg.comfySize, cfg.comfyUrl, cfg.comfyTemplate, cfg.comfySubfolder, cfg.python, showToast, checkComfyStatus],
  );

  const pickTemplate = async () => {
    const chosen = await open({
      multiple: false,
      filters: [{ name: 'ComfyUI PNG / API JSON', extensions: ['png', 'json'] }],
    });
    if (typeof chosen === 'string' && chosen) {
      update({ comfyTemplate: chosen });
    }
  };

  const refreshStatus = useCallback(async () => {
    setStatusLoading(true);
    setStatusError(null);
    try {
      const data = await v3RetrainStatus(cfg.python);
      setRetrainStatus(data);
    } catch (e: any) {
      setStatusError(e?.message ?? String(e));
    } finally {
      setStatusLoading(false);
    }
  }, [cfg.python]);

  useEffect(() => {
    if (rightTab === 'improve' && retrainStatus === null && !statusLoading && !statusError) {
      refreshStatus();
    }
  }, [rightTab, retrainStatus, statusLoading, statusError, refreshStatus]);

  const cancelActiveRun = () => {
    if (typeof v3Cancel === 'function') {
      void v3Cancel().catch(() => {});
    }
    runTokenRef.current += 1;
    sendTokenRef.current += 1;
    retrainTokenRef.current += 1;
    setRunning(false);
    setSending(false);
    setRetraining(false);
    setProgress(0);
    setComfyProgress({ pct: 0, stage: '' });
    setRetrainProgress({ pct: 0, stage: '' });
    showToast('Cancelled', 'info');
  };

  const run = async () => {
    const token = ++runTokenRef.current;
    setRunning(true);
    setProgress(0);
    setActiveDevice(null);
    setError(null);
    try {
      const ban = cfg.useWorkshopFilter
        ? (() => {
            const exc = new Set((workshop.exceptions ?? []).map(t => t.toLowerCase()));
            const workshopTags = (workshop.tags ?? []).filter(t => !exc.has(t.toLowerCase()));
            return withExtraTags(splitCommaOrNewline(cfg.ban), workshopTags).join(', ');
          })()
        : cfg.ban;
      const out = await v3Produce(
        cfg.count,
        cfg.pairShare,
        cfg.explore,
        cfg.antiNear,
        { character: cfg.character, must: cfg.must, ban, boost: cfg.boost },
        cfg.python,
      );
      if (token !== runTokenRef.current) return;
      setLines(out);
      setPromptLimit(LIST_RENDER_CAP);
      setRightTab('prompts');
      showToast(`Generated ${out.length} prompt(s)`, 'success');
      if (cfg.autoSendComfy && out.length > 0) {
        await sendToComfy(out);
      }
    } catch (e: any) {
      if (token !== runTokenRef.current) return;
      const message = e?.message ?? String(e);
      setError(message);
      showToast(message.split('\n')[0], 'error');
    } finally {
      if (token === runTokenRef.current) {
        setRunning(false);
        setProgress(0);
      }
    }
  };

  const toggleFolder = async (folderPath: string, nextDone: boolean) => {
    try {
      await v3MarkSortedFolder(folderPath, nextDone, cfg.python);
      setRetrainStatus(prev =>
        prev
          ? {
              ...prev,
              folders: prev.folders.map(f => (f.path === folderPath ? { ...f, done: nextDone } : f)),
            }
          : prev,
      );
    } catch (e: any) {
      showToast((e?.message ?? String(e)).split('\n')[0], 'error');
    }
  };

  const runRetrain = async () => {
    const token = ++retrainTokenRef.current;
    setRetraining(true);
    setRetrainProgress({ pct: 1, stage: 'Starting…' });
    setStatusError(null);
    try {
      const report = await v3RetrainRun(retrainDevice, cfg.python);
      if (token !== retrainTokenRef.current) return;
      setRetrainReport(report);
      showToast(
        report.status === 'promoted'
          ? 'Retrain passed safety gate and promoted'
          : 'Retrain rejected by safety gate',
        report.status === 'promoted' ? 'success' : 'error',
      );
      await refreshStatus();
    } catch (e: any) {
      if (token !== retrainTokenRef.current) return;
      const msg = e?.message ?? String(e);
      setStatusError(msg);
      showToast(msg.split('\n')[0], 'error');
    } finally {
      if (token === retrainTokenRef.current) {
        setRetraining(false);
      }
    }
  };

  const handleRollback = async (snapshot: string) => {
    if (!(await confirm(
      `Roll back active models to snapshot "${snapshot}"? The current suite will be backed up first.`,
      { title: 'Rollback model snapshot', kind: 'warning' },
    ))) return;
    try {
      const res = await v3RetrainRollback(snapshot, cfg.python);
      showToast(`Rolled back to ${res.restored}`, 'success');
      await refreshStatus();
    } catch (e: any) {
      const msg = e?.message ?? String(e);
      setStatusError(msg);
      showToast(msg.split('\n')[0], 'error');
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

  const estSec = Math.max(5, Math.round(cfg.count * 0.09 + 6));
  const estLabel = estSec < 60 ? `${estSec}s` : `${(estSec / 60).toFixed(1)} min`;
  const fmtDevice = (d: string) => (d === 'cuda+qwen3' ? 'GPU + Qwen3' : d === 'cuda' ? 'GPU' : d.toUpperCase());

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
            hint={`About ${estLabel} on GPU (falls back to CPU while ComfyUI renders) — recorded to the prompt ledger.`}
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
          <SliderField
            label="Explore"
            value={cfg.explore}
            min={0}
            max={0.4}
            step={0.05}
            onChange={n => update({ explore: n })}
            format={n => `${Math.round(n * 100)}%`}
            hint="Share drawn via Thompson Sampling across exploration arms (`explore_ts`, `explore_novel`)."
          />
          <ToggleField
            label="Avoid near-copies"
            value={cfg.antiNear}
            onToggle={() => update({ antiNear: !cfg.antiNear })}
            hint="Penalize drafts closely copying past lines (Jaccard >= 0.55) or repeating recent scenes."
          />

          <GroupLabel>Steer</GroupLabel>
          <TagsField
            label="Character"
            value={cfg.character}
            onChange={v => update({ character: v })}
            placeholder="hatsune miku, aqua hair, twintails"
            hint="Fixed step-0 character/appearance (custom names & LoRA triggers preserved). Varies only outfit, pose and scene."
          />
          <TagsField
            label="Include"
            value={cfg.must}
            onChange={v => update({ must: v })}
            placeholder="classroom, school uniform"
            hint="In every prompt, placed where the model writes it. Conflicting tags are reported."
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
            hint="Also never choose the Workshop filter's whole tags."
          />
          <TagsField
            label="Favour"
            value={cfg.boost}
            onChange={v => update({ boost: v })}
            placeholder="smile, outdoors"
            hint="Made likelier, not forced."
          />

          <GroupLabel>ComfyUI</GroupLabel>
          <div className="flex items-center justify-between gap-2 px-1">
            <span
              title={!comfyStatus?.reachable && comfyStatus?.error ? comfyStatus.error : undefined}
              className={`px-1.5 py-0.5 rounded text-[9px] font-mono ${
                comfyStatus?.reachable
                  ? comfyStatus.running > 0 || comfyStatus.pending > 0
                    ? 'bg-tint-warn text-amber-300'
                    : 'bg-tint-success text-emerald-300'
                  : 'bg-solid-base text-neutral-400 border border-white/5'
              }`}
            >
              {comfyStatus === null
                ? 'ComfyUI: Checking…'
                : comfyStatus.reachable
                  ? comfyStatus.running > 0 || comfyStatus.pending > 0
                    ? `Busy (${comfyStatus.running} run, ${comfyStatus.pending} queue)`
                    : 'ComfyUI: Ready (idle)'
                  : 'ComfyUI: Offline'}
            </span>
            <button
              onClick={checkComfyStatus}
              disabled={comfyChecking}
              title="Refresh ComfyUI status"
              aria-label="Refresh ComfyUI status"
              className={`${BAR_BTN} ${BAR_BTN_GHOST} disabled:opacity-40`}
            >
              <RefreshCw className={`w-3 h-3 ${comfyChecking ? 'animate-spin' : ''}`} />
            </button>
          </div>
          {comfyStatus && !comfyStatus.reachable && comfyStatus.error && (
            <p className="px-1 text-[9px] font-mono text-red-400/90 break-words">
              {comfyStatus.error}
            </p>
          )}
          <TagsField
            label="ComfyUI URL"
            value={cfg.comfyUrl}
            onChange={v => update({ comfyUrl: v })}
            placeholder="http://127.0.0.1:8188"
          />
          <Row
            label="Template PNG"
            hint="Empty uses saved default workflow. Pick any ComfyUI PNG to reuse its workflow."
          >
            <div className="flex items-center gap-1">
              <input
                value={cfg.comfyTemplate}
                onChange={e => update({ comfyTemplate: e.target.value })}
                placeholder="default: week1 workflow"
                aria-label="Template PNG"
                spellCheck={false}
                className={`${FIELD} font-mono flex-1 min-w-0`}
              />
              <button
                type="button"
                onClick={pickTemplate}
                aria-label="Browse Template PNG"
                title="Browse ComfyUI PNG or API JSON"
                className={`${BAR_BTN} ${BAR_BTN_GHOST} shrink-0`}
              >
                <FolderOpen className="w-3 h-3" />
              </button>
            </div>
          </Row>
          <TagsField
            label="Output folder"
            value={cfg.comfySubfolder}
            onChange={v => update({ comfySubfolder: v })}
            placeholder="auto screening/v3auto/{date}"
            hint="Subfolder under ComfyUI/output (supports {date})."
          />
          <SelectField
            label="Image size"
            value={cfg.comfySize}
            onChange={v => update({ comfySize: v })}
            options={[
              { value: 'template', label: 'Template default' },
              { value: '896x1152', label: '896×1152 (Portrait)' },
              { value: '1152x896', label: '1152×896 (Landscape)' },
              { value: '1024x1024', label: '1024×1024 (Square)' },
            ]}
          />
          <ToggleField
            label="Auto-send after generate"
            value={cfg.autoSendComfy}
            onToggle={() => update({ autoSendComfy: !cfg.autoSendComfy })}
            hint="Queue all generated prompts into ComfyUI automatically when generation finishes."
          />

          <GroupLabel>Setup</GroupLabel>
          <TagsField
            label="Python"
            value={cfg.python}
            onChange={v => update({ python: v })}
            placeholder="auto: .venv beside tools/, then python"
            hint="The interpreter (or its environment's folder) with torch & numpy."
          />

          <GroupLabel>How a prompt is chosen</GroupLabel>
          <p className="text-[10px] text-neutral-500 leading-snug px-1">
            Pure Danbooru base + Multi-LoRA (`LoRA_ts`, `LoRA_keep`, `LoRA_fail`) generates eight
            drafts guided step-by-step by `FailurePreferenceCritic`. When ComfyUI is idle, Anima's
            `Qwen3-0.6B` reranker automatically scores the eight candidates for contextual keep affinity
            and falls back cleanly to CPU-only scoring while rendering.
          </p>
        </div>

        <div className="shrink-0 p-2 border-t border-white/5 bg-solid-panel space-y-1.5">
          {(running || sending) && (
            <div className="h-0.5 bg-solid-base rounded-full overflow-hidden">
              <div
                className="h-full bg-blue-600 transition-all duration-300 ease-out"
                style={{ width: `${sending ? comfyProgress.pct : progress}%` }}
              />
            </div>
          )}
          {error && !running && !sending && (
            <StatusBox tone="error">
              <p className="whitespace-pre-wrap break-all">{error}</p>
            </StatusBox>
          )}
          <div className="flex items-center gap-1.5">
            <div className="flex-1 min-w-0">
              <RunButton
                onClick={run}
                disabled={running || sending}
                running={running}
                runningLabel={
                  activeDevice
                    ? `Generating (${fmtDevice(activeDevice)})… ${Math.round(progress)}%`
                    : `Generating (Initializing…) ${Math.round(progress)}%`
                }
                label={cfg.autoSendComfy ? `Generate & Send ${cfg.count}` : `Generate ${cfg.count} prompts`}
                icon={<Wand2 className="w-3.5 h-3.5" />}
              />
            </div>
            {(running || sending) && (
              <button
                type="button"
                onClick={cancelActiveRun}
                className={`${BAR_BTN} h-8 max-lg:h-12 px-2.5 bg-tint-danger hover:bg-tint-danger-hover border border-red-500/30 text-red-300`}
              >
                Cancel
              </button>
            )}
          </div>
        </div>
      </div>

      <div className="flex-1 min-h-0 min-w-0 flex flex-col bg-solid-nested">
        <div className="h-7 max-lg:h-14 shrink-0 flex items-center gap-1.5 px-2 border-b border-white/5 bg-solid-panel">
          <div className={SEGMENT} role="tablist" aria-label="V3 views">
            <button
              role="tab"
              aria-selected={rightTab === 'prompts'}
              onClick={() => setRightTab('prompts')}
              className={`${SEGMENT_BTN} ${
                rightTab === 'prompts' ? 'bg-blue-600 text-white' : 'text-neutral-400 hover:text-white'
              }`}
            >
              Prompts ({lines.length})
            </button>
            <button
              role="tab"
              aria-selected={rightTab === 'improve'}
              onClick={() => setRightTab('improve')}
              className={`${SEGMENT_BTN} ${
                rightTab === 'improve' ? 'bg-blue-600 text-white' : 'text-neutral-400 hover:text-white'
              }`}
            >
              Self-Improve
            </button>
          </div>
          <div className="flex-1" />
          {activeDevice && (
            <span
              className={`px-1.5 py-0.5 rounded text-[9px] font-mono ${
                activeDevice.startsWith('cuda')
                  ? 'bg-tint-success text-emerald-300'
                  : 'bg-solid-base text-neutral-400 border border-white/5'
              }`}
            >
              {fmtDevice(activeDevice)}
            </span>
          )}
          {rightTab === 'prompts' ? (
            <>
              <button
                onClick={() => sendToComfy(lines)}
                disabled={lines.length === 0 || sending || running}
                className={`${BAR_BTN} ${BAR_BTN_PRIMARY} disabled:opacity-40`}
              >
                <Send className="w-3 h-3" />
                {sending ? `Sending… ${Math.round(comfyProgress.pct)}%` : 'Send to ComfyUI'}
              </button>
              <button
                onClick={copyAll}
                disabled={lines.length === 0}
                className={`${BAR_BTN} ${BAR_BTN_GHOST} disabled:opacity-40`}
              >
                <Copy className="w-3 h-3" /> Copy
              </button>
              <button
                onClick={saveAll}
                disabled={lines.length === 0}
                className={`${BAR_BTN} ${BAR_BTN_GHOST} disabled:opacity-40`}
              >
                <FileDown className="w-3 h-3" /> Save
              </button>
            </>
          ) : (
            <button
              onClick={refreshStatus}
              disabled={statusLoading || retraining}
              className={`${BAR_BTN} ${BAR_BTN_GHOST} disabled:opacity-40`}
            >
              <RefreshCw className={`w-3 h-3 ${statusLoading ? 'animate-spin' : ''}`} /> Refresh
            </button>
          )}
        </div>

        {rightTab === 'prompts' ? (
          <div className="flex-1 min-h-0 overflow-y-auto scrollbar-thin p-1">
            {lines.length === 0 ? (
              <p className={`${LABEL} p-1`}>No prompts yet — Generate makes a batch</p>
            ) : (
              <>
                {lines.slice(0, promptLimit).map((l, i) => (
                  <div
                    key={i}
                    className="group flex items-start gap-1.5 px-1.5 py-0.5 hover:bg-white/5 rounded"
                  >
                    <p className="flex-1 min-w-0 text-[10px] font-mono text-neutral-400 break-words">
                      {l}
                    </p>
                    <button
                      type="button"
                      onClick={() => sendToComfy([l])}
                      disabled={sending || running}
                      aria-label="Send prompt to ComfyUI"
                      title="Send this prompt to ComfyUI"
                      className="opacity-0 group-hover:opacity-100 focus:opacity-100 shrink-0 p-0.5 text-neutral-400 hover:text-white disabled:opacity-30 transition-opacity"
                    >
                      <Send className="w-3 h-3" />
                    </button>
                  </div>
                ))}
                <MoreRows
                  total={lines.length}
                  shown={promptLimit}
                  onShowMore={() => setPromptLimit(l => l + LIST_RENDER_CAP)}
                />
              </>
            )}
          </div>
        ) : (
          <div className="flex-1 min-h-0 overflow-y-auto scrollbar-thin p-2.5 space-y-3">
            {statusError && (
              <StatusBox tone="error">
                <p className="whitespace-pre-wrap break-all">{statusError}</p>
              </StatusBox>
            )}

            {/* 1. Active Model & Arm Policy */}
            <div className={`${LIST_CARD} space-y-1.5`}>
              <div className="flex items-center justify-between gap-2">
                <span className={LABEL}>Active Multi-LoRA Suite</span>
                <span className="text-[10px] font-mono text-neutral-400">
                  {retrainStatus?.active_model?.at ? `Trained ${retrainStatus.active_model.at}` : 'Not loaded'}
                </span>
              </div>
              {retrainStatus?.policy && (
                <div className="flex flex-wrap gap-1.5 text-[10px] font-mono text-neutral-300">
                  <span className="px-1.5 py-0.5 rounded bg-solid-base border border-white/5">
                    exploit (TS {retrainStatus.policy.exploit.w_ts} / Keep {retrainStatus.policy.exploit.w_keep}):{' '}
                    {fmtPct(
                      retrainStatus.policy.arm_stats.exploit?.k ?? 0,
                      retrainStatus.policy.arm_stats.exploit?.n ?? 0,
                    )}
                  </span>
                  {Object.entries(retrainStatus.policy.arm_stats)
                    .filter(([name]) => name !== 'exploit')
                    .map(([name, st]) => (
                      <span key={name} className="px-1.5 py-0.5 rounded bg-solid-base border border-white/5">
                        {name}: {fmtPct(st.k, st.n)}
                      </span>
                    ))}
                </div>
              )}
            </div>

            {/* 2. Sorted Folders Checklist */}
            <div className="space-y-1.5">
              <div className="flex items-center justify-between gap-2 px-0.5">
                <span className={LABEL}>Sorted Folders (Keep / Pass / Trash)</span>
                <span className="text-[9px] text-neutral-500">
                  Central `_Keep` & `tag screening` always auto-included
                </span>
              </div>
              <div className="max-h-56 overflow-y-auto scrollbar-thin space-y-1 pr-0.5">
                {retrainStatus?.folders.length ? (
                  retrainStatus.folders.map(f => (
                    <label
                      key={f.path}
                      className={`${LIST_CARD} flex items-center gap-2 cursor-pointer hover:bg-solid-active`}
                    >
                      <input
                        type="checkbox"
                        checked={f.done}
                        onChange={() => toggleFolder(f.path, !f.done)}
                        aria-label={`Mark ${f.label} sorted`}
                        className="accent-blue-600 shrink-0"
                      />
                      <span className="flex-1 min-w-0 truncate text-[10px] font-mono text-neutral-200">{f.label}</span>
                      <span className="text-[9px] font-mono text-neutral-400 shrink-0 tabular-nums">
                        K:{f.n_keep} | T:{f.n_trash} | Pass:{f.n_root}
                      </span>
                    </label>
                  ))
                ) : (
                  <p className="text-[10px] text-neutral-500 px-1">
                    {statusLoading ? 'Scanning output folders…' : 'No sorted candidate folders found.'}
                  </p>
                )}
              </div>
            </div>

            {/* 3. Retrain Trigger & Live Progress */}
            <div className={`${LIST_CARD} space-y-2`}>
              <div className="flex items-center gap-2">
                <div className="flex-1 min-w-0">
                  <SelectField
                    label="Device"
                    value={retrainDevice}
                    onChange={v => setRetrainDevice(v as 'auto' | 'cpu' | 'cuda')}
                    options={[
                      { value: 'auto', label: 'auto (GPU when ComfyUI idle)' },
                      { value: 'cpu', label: 'cpu (safe alongside ComfyUI)' },
                      { value: 'cuda', label: 'cuda (requires idle GPU)' },
                    ]}
                  />
                </div>
                <button
                  onClick={runRetrain}
                  disabled={retraining}
                  className={`${BAR_BTN} ${BAR_BTN_PRIMARY} disabled:opacity-40`}
                >
                  <Sparkles className="w-3 h-3" />
                  {retraining ? `Retraining ${Math.round(retrainProgress.pct)}%` : 'Retrain & Verify'}
                </button>
                {retraining && (
                  <button
                    type="button"
                    onClick={cancelActiveRun}
                    className={`${BAR_BTN} bg-tint-danger hover:bg-tint-danger-hover border border-red-500/30 text-red-300`}
                  >
                    Cancel
                  </button>
                )}
              </div>
              {retraining && (
                <div className="space-y-1">
                  <div className="h-1 bg-solid-base rounded-full overflow-hidden">
                    <div
                      className="h-full bg-blue-600 transition-all duration-300 ease-out"
                      style={{ width: `${retrainProgress.pct}%` }}
                    />
                  </div>
                  <p className="text-[9px] font-mono text-neutral-400">{retrainProgress.stage}</p>
                </div>
              )}
            </div>

            {/* 4. Gate Report Card */}
            {retrainReport && (
              <div className={`${LIST_CARD} space-y-1.5`}>
                <div className="flex items-center justify-between">
                  <span className={LABEL}>Offline Safety Gate</span>
                  <span
                    className={`px-1.5 py-0.5 rounded text-[9px] font-black uppercase ${
                      retrainReport.status === 'promoted'
                        ? 'bg-tint-success text-emerald-300'
                        : 'bg-tint-danger text-red-300'
                    }`}
                  >
                    {retrainReport.status}
                  </span>
                </div>
                {retrainReport.reasons.length > 0 && (
                  <p className="text-[10px] font-mono text-red-300">
                    Blocked: {retrainReport.reasons.join('; ')}
                  </p>
                )}
                <div className="grid grid-cols-2 gap-1 text-[10px] font-mono text-neutral-300">
                  <span>
                    DPO pref acc:{' '}
                    {retrainReport.metrics.dpo?.skipped
                      ? `skipped (${retrainReport.metrics.dpo.reason ?? ''})`
                      : retrainReport.metrics.dpo?.pref_acc ?? '—'}
                  </span>
                  <span>
                    Critic Trash AUC: {retrainReport.metrics.critic?.old_trash_auc ?? '—'} →{' '}
                    {retrainReport.metrics.critic?.new_trash_auc ?? '—'}
                  </span>
                  <span>
                    Sim diversity: {retrainReport.metrics.gate?.base_sim?.unique_tag_ratio ?? '—'} →{' '}
                    {retrainReport.metrics.gate?.staged_sim?.unique_tag_ratio ?? '—'}
                  </span>
                  <span>
                    Near-copy rate: {retrainReport.metrics.gate?.base_sim?.near_copy_rate ?? '—'} →{' '}
                    {retrainReport.metrics.gate?.staged_sim?.near_copy_rate ?? '—'}
                  </span>
                  {retrainReport.metrics.qwen_reranker && (
                    <span>
                      Qwen3 Keep AUC: {retrainReport.metrics.qwen_reranker.old_keep_auc ?? '—'} →{' '}
                      {retrainReport.metrics.qwen_reranker.new_keep_auc ?? '—'}
                    </span>
                  )}
                </div>
              </div>
            )}

            {/* 5. Snapshots & 1-Click Rollback */}
            <div className="space-y-1.5">
              <span className={LABEL}>Snapshots & Rollback</span>
              <div className="space-y-1">
                {retrainStatus?.snapshots.length ? (
                  retrainStatus.snapshots.map(s => (
                    <div key={s.name} className={`${LIST_CARD} flex items-center justify-between gap-2`}>
                      <span className="text-[10px] font-mono text-neutral-300 truncate">
                        {s.name}{' '}
                        {s.has_reranker
                          ? '(suite + critic + qwen3)'
                          : s.has_critic
                            ? '(suite + critic)'
                            : '(suite)'}
                      </span>
                      <button
                        onClick={() => handleRollback(s.name)}
                        disabled={retraining}
                        className={`${BAR_BTN} ${BAR_BTN_GHOST} disabled:opacity-40`}
                      >
                        <RotateCcw className="w-3 h-3" /> Rollback
                      </button>
                    </div>
                  ))
                ) : (
                  <p className="text-[10px] text-neutral-500 px-1">No backup snapshots yet.</p>
                )}
              </div>
            </div>
          </div>
        )}
      </div>
    </div>
  );
};
