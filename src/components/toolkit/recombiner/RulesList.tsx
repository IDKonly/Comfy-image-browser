import type { ConflictRuleInfo, Evidence } from '../../../store/types';
import { LABEL } from '../../ui/tokens';

/**
 * The conflict rules, each showing what it rests on.
 *
 * Evidence is displayed as prominently as the rule itself, because the two families here are
 * not equally certain and pretending otherwise would be the dishonest choice. A rule marked
 * *measured* was checked against two corpora and agreed on both. A rule marked *curated* is a
 * judgement about how the model behaves — the corpus has nothing to say about it, usually
 * because 82% of raw danbooru prompts name a character and a named character's appearance is
 * left implicit, so the appearance tag is missing for reasons unrelated to the rule.
 *
 * A *rendered* rule was checked in the conflict benchmark: real prompts generated with the
 * victim tag left in and with the rule applied, scored blind. That is the only evidence about
 * the model itself, so it outranks both of the above.
 *
 * A *contradicted* rule is one the measurement rejected. It stays in the list, off, with its
 * numbers attached, so the finding is not quietly lost and can be reversed by whoever
 * disagrees.
 */

/** The benchmark's own bar: a rule has to remove at least this much of the failure rate. */
const MIN_RENDERED_EFFECT = 0.15;

const percent = (share: number) => `${Math.round(share * 100)}%`;

const evidenceChip = (evidence: Evidence): { label: string; tone: string; hint: string } => {
  switch (evidence.kind) {
    case 'rendered': {
      const label = `rendered ${percent(evidence.conflict)} → ${percent(evidence.resolved)}`;
      const rates =
        `Benchmarked on ${evidence.pairs} real prompts, scored blind: ${percent(evidence.conflict)} ` +
        `of renders failed with both tags, ${percent(evidence.resolved)} with the rule applied.`;
      return evidence.conflict - evidence.resolved >= MIN_RENDERED_EFFECT
        ? { label, tone: 'border-sky-500/40 text-sky-300', hint: rates }
        : {
            label,
            tone: 'border-red-500/40 text-red-300',
            hint: `${rates} No measurable difference, so the rule is off. Kept here with its numbers.`,
          };
    }
    case 'measured':
      return {
        label: `measured ${evidence.raw.toFixed(2)} / ${evidence.keep.toFixed(2)}`,
        tone: 'border-emerald-500/40 text-emerald-300',
        hint:
          'Observed co-occurrence over what independence predicts, on the raw corpus and the ' +
          'curated one. Below ~0.35 on both means the two tags genuinely exclude each other.',
      };
    case 'contradicted':
      return {
        label: `rejected ${evidence.raw.toFixed(2)} / ${evidence.keep.toFixed(2)}`,
        tone: 'border-red-500/40 text-red-300',
        hint:
          'Measured and rejected: the tags co-occur at roughly the rate chance predicts, so ' +
          'the rule is off. Kept here with its numbers rather than deleted.',
      };
    default:
      return {
        label: 'curated',
        tone: 'border-amber-500/40 text-amber-300',
        hint:
          'Established by hand. Either the corpus cannot speak to it, or the fact is about ' +
          'how the model behaves rather than how prompts are written — which tag statistics ' +
          'were never going to show.',
      };
  }
};

const KIND_ORDER = ['occlusion', 'state', 'exclusivity', 'cast', 'framing'];

export const RulesList = ({
  rules,
  disabled,
  enabledExtra,
  onToggle,
}: {
  rules: ConflictRuleInfo[];
  disabled: string[];
  enabledExtra: string[];
  onToggle: (rule: ConflictRuleInfo, on: boolean) => void;
}) => {
  const isOn = (rule: ConflictRuleInfo) =>
    rule.offByDefault ? enabledExtra.includes(rule.id) : !disabled.includes(rule.id);

  return (
    <div className="space-y-1.5">
      {KIND_ORDER.map(kind => {
        const group = rules.filter(r => r.kind === kind);
        if (group.length === 0) return null;
        return (
          <div key={kind} className="space-y-0.5">
            <span className={LABEL}>{kind}</span>
            {group.map(rule => {
              const on = isOn(rule);
              const chip = evidenceChip(rule.evidence);
              return (
                <div key={rule.id} className="flex items-start gap-1.5">
                  <button
                    role="switch"
                    aria-checked={on}
                    aria-label={rule.id}
                    onClick={() => onToggle(rule, !on)}
                    className={`mt-px h-4 w-7 shrink-0 rounded-full border transition-colors ${
                      on
                        ? 'bg-blue-600/30 border-blue-500/50'
                        : 'bg-neutral-950 border-white/10'
                    }`}
                  >
                    <span
                      className={`block w-2.5 h-2.5 rounded-full transition-transform ${
                        on ? 'translate-x-3.5 bg-blue-400' : 'translate-x-0.5 bg-neutral-600'
                      }`}
                    />
                  </button>
                  <div className="min-w-0 flex-1">
                    <div className="flex items-baseline gap-1.5 flex-wrap">
                      <span
                        className={`text-[10px] font-mono ${on ? 'text-neutral-300' : 'text-neutral-600'}`}
                      >
                        {rule.id}
                      </span>
                      <span
                        title={chip.hint}
                        className={`px-1 rounded border text-[8.5px] font-black uppercase tracking-wide ${chip.tone}`}
                      >
                        {chip.label}
                      </span>
                    </div>
                    <p className="text-[9px] text-neutral-600 leading-snug">{rule.action}</p>
                    <p className="text-[9px] text-neutral-700 leading-snug">{rule.note}</p>
                  </div>
                </div>
              );
            })}
          </div>
        );
      })}
    </div>
  );
};
