import { useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { open, confirm } from '@tauri-apps/plugin-dialog';
import { FileImage, FolderOpen, FolderTree, Minimize2, X } from 'lucide-react';
import { useToast } from '../Toast';
import { api, ShrinkReport } from '../../api';
import { LABEL, BAR_BTN, BAR_BTN_GHOST, BAR_BTN_PRIMARY, ICON_BTN_DANGER, HOVER_TOOLS } from '../ui/tokens';
import { SegmentField, RunButton, StatusBox, GroupLabel, LIST_RENDER_CAP, MoreRows } from './fields';

/** One spelling per file, so the Files and Folder routes dedupe against each other. */
const normalize = (p: string) => p.replace(/\\/g, '/');

const mb = (bytes: number) =>
  bytes >= 1024 ** 3 ? `${(bytes / 1024 ** 3).toFixed(2)} GB` : `${(bytes / 1024 ** 2).toFixed(1)} MB`;

/** What each backend skip id means to someone reading the report. */
const SKIP_LABEL: Record<string, string> = {
  noQueueNode: 'no batch queue to remove',
  noParameters: 'prompt not recorded — left alone',
  nothingToRewrite: 'queue node present, nothing to replace',
  noSaving: 'already shrunk',
};

type Mode = 'dry' | 'apply';

/**
 * Strip the duplicated batch queue out of ComfyUI PNG metadata.
 *
 * A `TextQueueLine`-style node writes its entire queue — thousands of lines — into every image
 * it produces, twice over, so a 900KB picture ships inside a 4MB file. Replacing the queue with
 * the one prompt that image actually used takes about 75% off and leaves the workflow loadable.
 *
 * The panel defaults to a dry run because the edit is in place and cannot be undone. The two
 * numbers worth reading before applying are the saving and the `prompt not recorded` skip
 * count: those files have no record of which prompt made them, so the tool refuses to guess.
 */
export const ShrinkPanel = () => {
  const [files, setFiles] = useState([] as string[]);
  const [recursive, setRecursive] = useState(true);
  const [mode, setMode] = useState('dry' as Mode);
  const [running, setRunning] = useState(false);
  const [progress, setProgress] = useState(0);
  const [report, setReport] = useState(null as ShrinkReport | null);
  const [reportMode, setReportMode] = useState('dry' as Mode);
  const [queueLimit, setQueueLimit] = useState(LIST_RENDER_CAP);
  const { showToast } = useToast();

  useEffect(() => {
    const unlisten = listen('shrink-progress', (event: any) => {
      if (typeof event.payload === 'number') setProgress(event.payload);
    });
    return () => { unlisten.then(f => f()); };
  }, []);

  const addFiles = async () => {
    const selected = await open({ multiple: true, filters: [{ name: 'PNG', extensions: ['png'] }] });
    if (!selected) return;
    const arr = (Array.isArray(selected) ? selected : [selected]).map(normalize);
    setFiles(prev => Array.from(new Set([...prev, ...arr])));
    setReport(null);
  };

  const addFolder = async () => {
    const selected = await open({ directory: true, multiple: false });
    if (!selected || typeof selected !== 'string') return;
    try {
      const imgs = await api.scanPaths([selected], recursive) as any[];
      const pngs = imgs
        .map(img => normalize(img.path as string))
        .filter(p => p.toLowerCase().endsWith('.png'));
      const next = Array.from(new Set([...files, ...pngs]));
      const added = next.length - files.length;
      setFiles(next);
      setReport(null);
      showToast(
        added === pngs.length
          ? `Added ${added} PNG file(s)`
          : `Added ${added} PNG file(s) — ${pngs.length - added} already queued`,
        'success',
      );
    } catch (e: any) {
      showToast(String(e), 'error');
    }
  };

  const run = async () => {
    if (files.length === 0) { showToast('No files selected', 'error'); return; }
    // Apply rewrites files in place with no way back; one confirmation before it does.
    if (mode === 'apply' && !(await confirm(
      `Rewrite the metadata of ${files.length} PNG file${files.length !== 1 ? 's' : ''} in place? The removed batch queue cannot be restored.`,
      { title: 'Shrink metadata', kind: 'warning' },
    ))) return;
    setRunning(true);
    setProgress(0);
    setReport(null);
    try {
      const res = await api.shrinkMetadata(files, mode === 'dry');
      setReport(res);
      setReportMode(mode);
      const saved = res.origBytes - res.newBytes;
      showToast(
        mode === 'dry'
          ? `${res.shrunk} file(s) would shrink — ${mb(saved)} to reclaim`
          : `${res.shrunk} file(s) shrunk — ${mb(saved)} reclaimed`,
        res.errorCount > 0 ? 'error' : 'success',
      );
      // Only clear the queue when at least one file shrank and zero errors occurred.
      if (mode === 'apply' && res.shrunk > 0 && res.errorCount === 0) setFiles([]);
    } catch (e: any) {
      showToast(e?.message ?? String(e), 'error');
    } finally {
      setRunning(false);
      setProgress(0);
    }
  };

  const saved = report ? report.origBytes - report.newBytes : 0;
  const pct = report && report.origBytes > 0 ? (saved / report.origBytes) * 100 : 0;
  const unreadable = report?.skipped?.noParameters ?? 0;

  return (
    <div className="flex-1 min-h-0 flex max-lg:flex-col">
      {/* Config column */}
      <div className="w-[26rem] max-lg:w-full shrink-0 lg:border-r border-white/5 flex flex-col min-h-0">
        <div className="flex-1 min-h-0 overflow-y-auto scrollbar-thin p-2 space-y-1.5">
          <GroupLabel>What this does</GroupLabel>
          <p className="text-[10px] text-neutral-500 leading-snug px-1">
            A batch prompt node stores its whole queue inside every image it makes — twice, in{' '}
            <span className="font-mono text-neutral-400">workflow</span> and{' '}
            <span className="font-mono text-neutral-400">prompt</span>. Replacing it with the one
            prompt the image used takes roughly 75% off the file. Pixels are copied byte for
            byte, and the file keeps its original timestamp.
          </p>

          <GroupLabel>Run</GroupLabel>
          <SegmentField<Mode>
            label="Mode"
            value={mode}
            onChange={setMode}
            options={[{ value: 'dry', label: 'Dry run' }, { value: 'apply', label: 'Apply' }]}
            hint={mode === 'apply'
              ? 'Rewrites each file in place. The removed queue is not recoverable — dry-run first.'
              : 'Reports what would be saved without touching anything.'}
          />

          <GroupLabel>Left alone</GroupLabel>
          <p className="text-[10px] text-neutral-500 leading-snug px-1">
            A file whose <span className="font-mono text-neutral-400">parameters</span> chunk
            cannot be read is skipped. The queue itself cannot say which line produced the image
            — the index it records is the same for every image in a batch — so there is nothing
            to substitute that would not be a guess.
          </p>
        </div>

        <div className="shrink-0 p-2 border-t border-white/5 bg-solid-panel space-y-1.5">
          {running && (
            <div className="h-0.5 bg-solid-base rounded-full overflow-hidden">
              <div className="h-full bg-blue-600 transition-all duration-300 ease-out" style={{ width: `${progress}%` }} />
            </div>
          )}

          {report && !running && (
            <StatusBox tone={report.errorCount > 0 ? 'error' : 'ok'}>
              <p className="font-black uppercase tracking-wide">
                {reportMode === 'dry' ? `${report.shrunk} would shrink` : `${report.shrunk} shrunk`}
                {report.shrunk > 0 && ` · ${mb(report.origBytes)} → ${mb(report.newBytes)} (−${pct.toFixed(1)}%)`}
              </p>
              {Object.entries(report.skipped).map(([id, n]) => (
                <p key={id} className={`mt-0.5 ${id === 'noParameters' ? 'text-amber-300' : 'text-neutral-400'}`}>
                  {n} skipped — {SKIP_LABEL[id] ?? id}
                </p>
              ))}
              {report.errorCount > 0 && (
                <p className="mt-0.5 text-neutral-400">{report.errorCount} error(s):</p>
              )}
              {report.errors.slice(0, 3).map((e, i) => (
                <p key={i} className="text-neutral-400 break-all">{e}</p>
              ))}
              {report.warnings.slice(0, 2).map((w, i) => (
                <p key={`w${i}`} className="text-neutral-500 break-all">{w}</p>
              ))}
            </StatusBox>
          )}

          {report && reportMode === 'dry' && report.shrunk > 0 && !running && (
            <p className="text-[9px] text-neutral-600 leading-snug px-1">
              {unreadable > 0
                ? `${unreadable} file(s) have no recorded prompt and will stay as they are.`
                : 'Every queued file has a recorded prompt.'}
              {' '}Switch Mode to Apply to write these changes.
            </p>
          )}

          <RunButton
            onClick={run}
            disabled={running || files.length === 0}
            running={running}
            runningLabel={mode === 'dry' ? 'Analysing…' : 'Shrinking…'}
            label={`${mode === 'dry' ? 'Analyse' : 'Shrink'} ${files.length} file${files.length !== 1 ? 's' : ''}`}
            icon={<Minimize2 className="w-3.5 h-3.5" />}
          />
        </div>
      </div>

      {/* File queue */}
      <div className="flex-1 min-h-0 min-w-0 flex flex-col bg-solid-nested">
        <div className="h-7 max-lg:h-14 shrink-0 flex items-center gap-1.5 px-2 border-b border-white/5 bg-solid-panel">
          <span className={LABEL}>{files.length} PNG files</span>
          <div className="flex-1" />
          <button onClick={addFiles} className={`${BAR_BTN} ${BAR_BTN_GHOST}`}><FileImage className="w-3 h-3" /> Files</button>
          <button onClick={addFolder} className={`${BAR_BTN} ${BAR_BTN_GHOST}`}><FolderOpen className="w-3 h-3" /> Folder</button>
          <button
            onClick={() => setRecursive(v => !v)}
            aria-pressed={recursive}
            title="Include subfolders when adding a folder"
            className={`${BAR_BTN} ${recursive ? BAR_BTN_PRIMARY : BAR_BTN_GHOST}`}
          >
            <FolderTree className="w-3 h-3" /> Sub
          </button>
          {files.length > 0 && (
            <button onClick={() => { setFiles([]); setReport(null); setQueueLimit(LIST_RENDER_CAP); }} className={`${BAR_BTN} ${BAR_BTN_GHOST}`}>Clear</button>
          )}
        </div>

        <div className="flex-1 min-h-0 overflow-y-auto scrollbar-thin p-1">
          {files.length === 0 ? (
            <p className={`${LABEL} p-1`}>No PNG files — add them with Files or Folder</p>
          ) : files.slice(0, queueLimit).map(f => (
            <div key={f} className="group flex items-center gap-1.5 px-1.5 h-[20px] max-lg:h-10 rounded hover:bg-white/5">
              <span className="flex-1 min-w-0 text-[10px] font-mono text-neutral-400 truncate" title={f}>
                {f.split(/[\\/]/).pop()}
              </span>
              <div className={HOVER_TOOLS}>
                <button onClick={() => setFiles(prev => prev.filter(p => p !== f))} className={ICON_BTN_DANGER} aria-label={`Remove ${f}`}>
                  <X className="w-3 h-3" />
                </button>
              </div>
            </div>
          ))}
          <MoreRows
            total={files.length}
            shown={queueLimit}
            onShowMore={() => setQueueLimit(l => l + LIST_RENDER_CAP)}
          />
        </div>

        {report && report.samples.length > 0 && !running && (
          <div className="shrink-0 max-h-40 overflow-y-auto scrollbar-thin border-t border-white/5 p-2">
            <GroupLabel>
              Biggest savings ({report.samples.length}
              {report.shrunk > report.samples.length ? ` of ${report.shrunk}` : ''})
            </GroupLabel>
            {report.samples.map(s => (
              <p key={s.path} className="flex items-center gap-2 text-[10px] font-mono px-1" title={s.path}>
                <span className="flex-1 min-w-0 truncate text-neutral-400">{s.path.split(/[\\/]/).pop()}</span>
                <span className="shrink-0 tabular-nums text-green-300/70">
                  {mb(s.origSize)} → {mb(s.newSize)}
                </span>
              </p>
            ))}
          </div>
        )}
      </div>
    </div>
  );
};
