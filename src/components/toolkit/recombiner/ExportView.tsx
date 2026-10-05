import type { RuleExportResult } from '../../../store/types';
import { LABEL, BAR_BTN } from '../../ui/tokens';

/**
 * The rules, written out for the ComfyUI node that already runs them.
 *
 * The point of exporting is that the rules stop being maintained twice — the app's table
 * becomes the source, and the workflow gets whatever of it the node's DSL can express.
 *
 * What it *cannot* express is shown as prominently as what it can. The exclusivity family
 * ("one hair colour", "one pose", "one framing") has no equivalent primitive there, and a
 * reader who assumed the export was complete would ship a workflow missing the rules that
 * fire most often. So every omission comes back with its reason attached.
 */
export const ExportView = ({
  result,
  onCopy,
  onSave,
}: {
  result: RuleExportResult;
  onCopy: () => void;
  onSave: () => void;
}) => (
  <div className="flex-1 min-h-0 flex flex-col">
    <div className="px-2 py-2 border-b border-white/5 flex items-center gap-2 flex-wrap">
      <span className={LABEL}>
        {result.rulesWritten} rules · {result.lines} lines
      </span>
      <span className="flex-1" />
      <button onClick={onCopy} className={BAR_BTN}>Copy</button>
      <button onClick={onSave} className={BAR_BTN}>Save .txt</button>
    </div>

    {result.skipped.length > 0 && (
      <div className="px-2 py-2 border-b border-white/5 space-y-1">
        <span className={LABEL}>
          {result.skipped.length} rules the node&apos;s DSL cannot express
        </span>
        <div className="space-y-0.5">
          {result.skipped.map(s => (
            <div key={s.id} className="flex items-baseline gap-1.5">
              <span className="shrink-0 text-[9px] font-mono text-amber-400/70 w-[9rem] truncate">
                {s.id}
              </span>
              <span className="text-[9px] text-neutral-600 leading-snug">{s.reason}</span>
            </div>
          ))}
        </div>
        <p className="text-[9px] text-neutral-700 leading-snug pt-0.5">
          These keep working inside the app. They are missing from the workflow because the
          node has only delete, replace, append and prepend — there is no way to say
          &ldquo;keep one of these&rdquo;, and no way to say &ldquo;unless&rdquo;.
        </p>
      </div>
    )}

    {result.coloursPatch && (
      <div className="px-2 py-2 border-b border-white/5 space-y-1">
        <span className={LABEL}>Patch the node first</span>
        <p className="text-[9px] text-neutral-600 leading-snug">
          Compact mode writes <code className="text-neutral-400">{'{color}'}</code>, which the
          node expands over its own list of 17 colours — so it would silently miss{' '}
          <code className="text-neutral-400">aqua eyes</code>,{' '}
          <code className="text-neutral-400">light blue eyes</code> and the rest. Replace the{' '}
          <code className="text-neutral-400">COLORS</code> list in{' '}
          <code className="text-neutral-400">rule_based_prompt_modifier.py</code> with this:
        </p>
        <pre className="px-1.5 py-1 rounded bg-neutral-950 border border-white/10 text-[9px] text-neutral-400 overflow-x-auto whitespace-pre-wrap break-all">
          {result.coloursPatch}
        </pre>
      </div>
    )}

    <div className="flex-1 min-h-0 overflow-auto">
      <pre className="p-2 text-[10px] leading-relaxed text-neutral-300 font-mono whitespace-pre">
        {result.text}
      </pre>
    </div>
  </div>
);
