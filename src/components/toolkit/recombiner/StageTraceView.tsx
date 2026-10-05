import type { StageTrace } from '../../../store/types';
import { LABEL } from '../../ui/tokens';

/**
 * Why a prompt looks the way it does.
 *
 * The recombiner's whole claim is that it changes one thing at a time and cleans up after
 * itself. That claim is unfalsifiable unless the result can show its work, so every stage
 * records what it added and what it removed, and each removal names the rule responsible.
 *
 * Additions and removals are shown together rather than as a before/after pair: the
 * interesting fact is usually not that a tag is gone but *which* arriving tag pushed it out.
 */

/** How each kind of edit reads at a glance. */
const FALLBACK_MARK = { glyph: '·', tone: 'text-neutral-500' };

const MARK: Record<string, { glyph: string; tone: string }> = {
  drop: { glyph: '−', tone: 'text-red-400' },
  add: { glyph: '+', tone: 'text-emerald-400' },
  replace: { glyph: '→', tone: 'text-blue-400' },
  // Nothing changed, but the decision is worth showing: this garment had no colour the
  // dictionary would vouch for, so it was deliberately left bare rather than invented.
  keep: { glyph: '·', tone: 'text-neutral-500' },
};

const STAGE_LABELS: Record<string, string> = {
  swap: 'Swapped',
  conflict: 'Resolved',
  cap: 'Capped',
  decolour: 'Decoloured',
  recolour: 'Recoloured',
};

/** A backend that learns a new edit kind must not blank the trace. */
const mark = (op: string) => MARK[op] ?? FALLBACK_MARK;

/**
 * A conflict edit is best identified by the rule that made it — the id is the thing to look
 * up or switch off. A swap or a colour choice has no rule to name, so its sentence is what
 * carries the information.
 */
const caption = (ruleId: string, reason: string) =>
  ruleId === 'swap' || ruleId === 'colour' ? reason : ruleId;

export const StageTraceView = ({ stages }: { stages: StageTrace[] }) => {
  const shown = stages.filter(s => s.edits.length > 0);
  if (shown.length === 0) {
    return (
      <p className="px-2 pb-2 pl-12 text-[9px] text-neutral-600">
        Nothing to change — this prompt came through as it was.
      </p>
    );
  }
  return (
    <div className="px-2 pb-2 pl-12 space-y-1.5">
      {shown.map(stage => (
        <div key={stage.stage} className="space-y-0.5">
          <span className={LABEL}>{STAGE_LABELS[stage.stage] ?? stage.stage}</span>
          <div className="space-y-0.5">
            {stage.edits.map((edit, i) => (
              <div key={`${edit.tag}-${i}`} className="flex items-baseline gap-1.5">
                <span className={`text-[9px] font-mono shrink-0 w-3 ${mark(edit.op).tone}`}>
                  {mark(edit.op).glyph}
                </span>
                <span
                  className={`text-[9px] shrink-0 ${
                    edit.op === 'drop' ? 'text-neutral-500 line-through' : 'text-neutral-300'
                  }`}
                >
                  {edit.tag}
                  {edit.op === 'replace' && edit.to && (
                    <span className="text-neutral-500"> → <span className="text-emerald-300">{edit.to}</span></span>
                  )}
                </span>
                <span className="text-[9px] text-neutral-600 truncate" title={edit.reason}>
                  {caption(edit.ruleId, edit.reason)}
                </span>
              </div>
            ))}
          </div>
        </div>
      ))}
    </div>
  );
};
