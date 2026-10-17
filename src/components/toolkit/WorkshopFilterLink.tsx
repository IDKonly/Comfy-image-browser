import { useState } from 'react';
import { Filter } from 'lucide-react';
import { useAppStore } from '../../store/useAppStore';
import type { FilterState } from '../../store/types';
import { Row } from './fields';
import { LABEL } from '../ui/tokens';

/**
 * The Workshop's exclusion filter, as the other prompt tools can use it.
 *
 * The Workshop is where exclusions are kept (the viewer's Refine edits the same filter). Pipeline
 * and Generator always applied it but never said so; Recombiner and v3 kept lists of their own.
 * This shows what the filter holds wherever it is applied, and lets the tools with their own
 * lists add it to them.
 */
export interface WorkshopExclusions {
  /** Whole tags (`exact_match`). */
  tags: string[];
  /** Words a tag must not contain (`partial_match`). */
  words: string[];
  /** Kept whatever the two lists say (`exceptions`). */
  exceptions: string[];
}

const clean = (list: string[] | undefined) =>
  [...new Set((list ?? []).map(t => t.trim()).filter(Boolean))];

export const workshopExclusions = (filter: FilterState): WorkshopExclusions => ({
  tags: clean(filter.exact_match),
  words: clean(filter.partial_match),
  exceptions: clean(filter.exceptions),
});

export const useWorkshopExclusions = () => workshopExclusions(useAppStore(s => s.workshopFilter));

const count = (n: number, one: string) => `${n} ${one}${n === 1 ? '' : 's'}`;

const describe = (ex: WorkshopExclusions) =>
  ex.tags.length + ex.words.length + ex.exceptions.length === 0
    ? 'empty'
    : [count(ex.tags.length, 'tag'), count(ex.words.length, 'word'), count(ex.exceptions.length, 'exception')].join(' · ');

/** The lists themselves, folded away until asked for. */
const Lists = ({ ex }: { ex: WorkshopExclusions }) => {
  const [open, setOpen] = useState(false);
  if (ex.tags.length + ex.words.length + ex.exceptions.length === 0) return null;
  return (
    <div className="space-y-1">
      <button
        onClick={() => setOpen(o => !o)}
        aria-expanded={open}
        className="text-[9px] font-bold uppercase tracking-wide text-neutral-500 hover:text-neutral-300"
      >
        {open ? 'Hide list' : 'Show list'}
      </button>
      {open && (
        <div className="max-h-28 overflow-y-auto scrollbar-thin rounded-md border border-white/5 bg-solid-base p-1.5 space-y-1 text-[9.5px] font-mono">
          {([['Tags', ex.tags], ['Words', ex.words], ['Exceptions', ex.exceptions]] as const)
            .filter(([, list]) => list.length > 0)
            .map(([label, list]) => (
              <p key={label} className="text-neutral-400 break-words">
                <span className={`${LABEL} mr-1`}>{label}</span>{list.join(', ')}
              </p>
            ))}
        </div>
      )}
    </div>
  );
};

/** For tools that always apply the filter: says so, and what it holds. */
export const WorkshopFilterApplied = () => {
  const ex = useWorkshopExclusions();
  return (
    <Row label="Workshop filter" hint="Applied as the Workshop has it — edit it there (or with Refine in the viewer).">
      <div className="space-y-1 min-w-0">
        <span className="flex items-center gap-1 text-[10px] text-neutral-300">
          <Filter className="w-3 h-3 text-purple-400 shrink-0" /> {describe(ex)}
        </span>
        <Lists ex={ex} />
      </div>
    </Row>
  );
};

/** For tools with their own lists: a switch that adds the filter to them. */
export const WorkshopFilterToggle = ({ value, onToggle, hint }: {
  value: boolean; onToggle: () => void; hint: string;
}) => {
  const ex = useWorkshopExclusions();
  return (
    <Row label="Workshop filter" hint={hint}>
      <div className="space-y-1 min-w-0">
        <div className="flex items-center gap-1.5">
          <button
            onClick={onToggle}
            role="switch"
            aria-checked={value}
            aria-label="Also apply the Workshop filter"
            className={`h-6 max-lg:h-11 px-2 rounded-md border text-[9px] font-black uppercase tracking-wide transition-colors ${
              value ? 'bg-blue-600/20 border-blue-500/40 text-blue-400' : 'bg-solid-base border-white/10 text-neutral-500 hover:text-neutral-300'
            }`}
          >
            {value ? 'On' : 'Off'}
          </button>
          <span className="text-[10px] text-neutral-400 truncate">{describe(ex)}</span>
        </div>
        <Lists ex={ex} />
      </div>
    </Row>
  );
};

/** `extra` added to a comma/newline list held as text, without repeating what is there. */
export const withExtraTags = (list: string[], extra: string[]) => {
  const seen = new Set(list.map(t => t.toLowerCase()));
  return [...list, ...extra.filter(t => !seen.has(t.toLowerCase()) && seen.add(t.toLowerCase()))];
};
