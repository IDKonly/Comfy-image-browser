import { useState } from 'react';
import { open, confirm } from '@tauri-apps/plugin-dialog';
import { ArrowLeftRight, FileImage, FolderOpen, FolderTree, X } from 'lucide-react';
import { useToast } from '../Toast';
import { api, type ConvertResult } from '../../api';
import { LABEL, BAR_BTN, BAR_BTN_GHOST, BAR_BTN_PRIMARY, ICON_BTN_DANGER, HOVER_TOOLS, SEGMENT, SEGMENT_BTN } from '../ui/tokens';
import { SliderField, ToggleField, RunButton, StatusBox, GroupLabel, LIST_RENDER_CAP, MoreRows } from './fields';

type Mode = 'to_webp' | 'to_png';

/**
 * One spelling per file.
 *
 * The two add routes disagree about separators on Windows: the file dialog hands back
 * `E:\a\b.png`, while the folder route goes through `api.scanPaths`, which normalises the
 * root to `/` and lets `WalkDir` join the rest with `\` — so the same file arrives as
 * `E:/a\b.png`. Both reach the backend fine, but they are different strings, so the queue's
 * `Set` never deduped across the two and the post-run cleanup only ever matched one of them.
 */
const normalize = (p: string) => p.replace(/\\/g, '/');

/** Where the backend will write this file — mirrors Rust's `Path::with_extension`. */
const destOf = (path: string, mode: Mode) =>
  path.replace(/\.[^./]+$/, '') + (mode === 'to_webp' ? '.webp' : '.png');

/** PNG ↔ WebP batch converter (ComfyUI metadata preserved). Config left, file queue right. */
export const ConverterPanel = () => {
  const [mode, setMode] = useState('to_webp' as Mode);
  const [files, setFiles] = useState([] as string[]);
  const [quality, setQuality] = useState(85);
  const [lossless, setLossless] = useState(false);
  const [deleteOriginal, setDeleteOriginal] = useState(false);
  const [recursive, setRecursive] = useState(false);
  const [running, setRunning] = useState(false);
  const [result, setResult] = useState(null as ConvertResult | null);
  const [queueLimit, setQueueLimit] = useState(LIST_RENDER_CAP);
  const [convertedLimit, setConvertedLimit] = useState(LIST_RENDER_CAP);
  const { showToast } = useToast();

  const srcExt = mode === 'to_webp' ? '.png' : '.webp';

  const switchMode = (next: Mode) => {
    setMode(next);
    setFiles([]);
    setResult(null);
    setQueueLimit(LIST_RENDER_CAP);
    setConvertedLimit(LIST_RENDER_CAP);
  };

  const addFiles = async () => {
    const ext = mode === 'to_webp' ? ['png'] : ['webp'];
    const selected = await open({ multiple: true, filters: [{ name: 'Images', extensions: ext }] });
    if (!selected) return;
    const arr = (Array.isArray(selected) ? selected : [selected]).map(normalize);
    setFiles(prev => Array.from(new Set([...prev, ...arr])));
  };

  const addFolder = async () => {
    const selected = await open({ directory: true, multiple: false });
    if (!selected || typeof selected !== 'string') return;
    try {
      const imgs = await api.scanPaths([selected], recursive) as any[];
      const filtered = imgs
        .map(img => normalize(img.path as string))
        .filter(p => p.toLowerCase().endsWith(srcExt));
      const next = Array.from(new Set([...files, ...filtered]));
      const added = next.length - files.length;
      setFiles(next);
      showToast(
        added === filtered.length
          ? `Added ${added} ${srcExt} file(s)`
          : `Added ${added} ${srcExt} file(s) — ${filtered.length - added} already queued`,
        'success',
      );
    } catch (e: any) {
      showToast(String(e), 'error');
    }
  };

  const run = async () => {
    if (files.length === 0) { showToast('No files selected', 'error'); return; }
    // The only step in the Toolkit that destroys files outright gets the same confirmation as
    // every other permanent delete in the app, not just a hint under a switch.
    if (deleteOriginal && !(await confirm(
      `Convert ${files.length} file${files.length !== 1 ? 's' : ''} and permanently delete the original${files.length !== 1 ? 's' : ''}? This cannot be undone.`,
      { title: 'Delete source files', kind: 'warning' },
    ))) return;
    setRunning(true);
    setResult(null);
    setConvertedLimit(LIST_RENDER_CAP);
    try {
      const res = mode === 'to_webp'
        ? await api.convertToWebp(files, quality, lossless, deleteOriginal)
        : await api.convertToPng(files, deleteOriginal);

      setResult(res);
      showToast(
        `${res.converted.length} converted · ${res.skipped.length} skipped · ${res.errors.length} errors`,
        res.errors.length > 0 ? 'error' : 'success'
      );

      // Drop converted files from the queue. `converted` holds the *destination* paths, so
      // each queue entry is matched by the destination it would produce rather than by
      // stripping extensions off both sides and hoping the spellings line up.
      if (res.converted.length > 0) {
        const done = new Set(res.converted.map(normalize));
        setFiles(prev => prev.filter(p => !done.has(destOf(p, mode))));
      }
    } catch (e: any) {
      showToast(e?.message ?? String(e), 'error');
    } finally {
      setRunning(false);
    }
  };

  return (
    <div className="flex-1 min-h-0 flex max-lg:flex-col">
      {/* Config column */}
      <div className="w-[26rem] max-lg:w-full shrink-0 lg:border-r border-white/5 flex flex-col min-h-0">
        <div className="flex-1 min-h-0 overflow-y-auto scrollbar-thin p-2 space-y-1.5">
          <GroupLabel>Direction</GroupLabel>
          <div className={`${SEGMENT} w-full`}>
            <button
              onClick={() => switchMode('to_webp')}
              aria-pressed={mode === 'to_webp'}
              className={`${SEGMENT_BTN} flex-1 ${mode === 'to_webp' ? 'bg-blue-600 text-white' : 'text-neutral-500 hover:text-white'}`}
            >
              PNG → WebP
            </button>
            <button
              onClick={() => switchMode('to_png')}
              aria-pressed={mode === 'to_png'}
              className={`${SEGMENT_BTN} flex-1 ${mode === 'to_png' ? 'bg-blue-600 text-white' : 'text-neutral-500 hover:text-white'}`}
            >
              WebP → PNG
            </button>
          </div>
          <p className="text-[9px] text-neutral-600 leading-snug">
            Switching direction clears the queue — the two modes take different source types.
          </p>

          {mode === 'to_webp' && (
            <>
              <GroupLabel>Encoding</GroupLabel>
              <ToggleField label="Lossless" value={lossless} onToggle={() => setLossless(v => !v)} />
              <SliderField
                label="Quality" min={1} max={100} step={1}
                value={quality} onChange={setQuality} disabled={lossless}
                format={n => (lossless ? '—' : String(n))}
              />
            </>
          )}

          <GroupLabel>After convert</GroupLabel>
          <ToggleField
            label="Delete source" value={deleteOriginal} onToggle={() => setDeleteOriginal(v => !v)} danger
            hint={deleteOriginal ? 'Originals are permanently removed — this cannot be undone.' : undefined}
          />
        </div>

        <div className="shrink-0 p-2 border-t border-white/5 bg-solid-panel space-y-1.5">
          {result && !running && (
            <StatusBox tone={result.errors.length > 0 ? 'error' : 'ok'}>
              <p className="font-black uppercase tracking-wide">
                {result.converted.length} converted · {result.skipped.length} skipped · {result.errors.length} errors
              </p>
              {result.errors.slice(0, 3).map((e, i) => (
                <p key={i} className="text-neutral-400 break-all mt-0.5">{e}</p>
              ))}
            </StatusBox>
          )}
          <RunButton
            onClick={run}
            disabled={running || files.length === 0}
            running={running}
            runningLabel="Converting…"
            label={`Convert ${files.length} file${files.length !== 1 ? 's' : ''}`}
            icon={<ArrowLeftRight className="w-3.5 h-3.5" />}
          />
        </div>
      </div>

      {/* File queue */}
      <div className="flex-1 min-h-0 min-w-0 flex flex-col bg-solid-nested">
        <div className="h-7 max-lg:h-14 shrink-0 flex items-center gap-1.5 px-2 border-b border-white/5 bg-solid-panel">
          <span className={LABEL}>{files.length} {srcExt} files</span>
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
            <button onClick={() => { setFiles([]); setQueueLimit(LIST_RENDER_CAP); }} className={`${BAR_BTN} ${BAR_BTN_GHOST}`}>Clear</button>
          )}
        </div>

        <div className="flex-1 min-h-0 overflow-y-auto scrollbar-thin p-1">
          {files.length === 0 ? (
            <p className={`${LABEL} p-1`}>No {srcExt} files — add them with Files or Folder</p>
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

        {result && result.converted.length > 0 && !running && (
          <div className="shrink-0 max-h-40 overflow-y-auto scrollbar-thin border-t border-white/5 p-2">
            <GroupLabel>Converted ({result.converted.length})</GroupLabel>
            {result.converted.slice(0, convertedLimit).map(f => (
              <p key={f} className="text-[10px] font-mono text-green-300/70 truncate px-1" title={f}>
                {f.split(/[\\/]/).pop()}
              </p>
            ))}
            <MoreRows
              total={result.converted.length}
              shown={convertedLimit}
              onShowMore={() => setConvertedLimit(l => l + LIST_RENDER_CAP)}
            />
          </div>
        )}
      </div>
    </div>
  );
};
