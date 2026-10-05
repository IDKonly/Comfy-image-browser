import { Copy, Download, Wand2, Dices } from "lucide-react";
import type { ResultOrder } from "../../store/types";
import { LABEL, BAR_BTN, BAR_BTN_GHOST } from "../ui/tokens";

interface WorkshopResultsProps {
  results: string[];
  order: ResultOrder;
  orderSeed: number;
  onOrderChange: (order: ResultOrder) => void;
  onReroll: () => void;
  onCopy: () => void;
  onExport: () => void;
}

const SORT_MODES: { id: ResultOrder; label: string; title: string }[] = [
  {
    id: 'source',
    label: 'Source',
    title: 'Input order — image order, so chronological for a ComfyUI output folder. A merged line sits where its earliest source image was.',
  },
  {
    id: 'similarity',
    label: 'Similar',
    title: 'Group related lines together — widest line first, then nearest neighbour by shared tags. Groups by theme; it cannot make a step-by-step sequence, because two lines are only separate when they fell below the merge threshold.',
  },
  {
    id: 'random',
    label: 'Random',
    title: 'Shuffle. The seed makes it repeatable; press the dice to reroll.',
  },
];

/** Sort picker for the result list — reorders on the spot, no regenerate needed. */
const SortPicker = ({ order, orderSeed, onOrderChange, onReroll }: {
  order: ResultOrder; orderSeed: number;
  onOrderChange: (order: ResultOrder) => void; onReroll: () => void;
}) => (
  <div className="flex items-center gap-1 shrink-0">
    <span className={`${LABEL} shrink-0 whitespace-nowrap max-lg:hidden`}>Sort</span>
    <div className="flex items-center rounded-md border border-white/10 overflow-hidden">
      {SORT_MODES.map(m => (
        <button
          key={m.id}
          onClick={() => onOrderChange(m.id)}
          title={m.title}
          aria-pressed={order === m.id}
          className={`h-6 max-lg:h-11 px-2 text-[9px] font-black uppercase tracking-wide transition-colors ${
            order === m.id
              ? 'bg-blue-600/25 text-blue-300'
              : 'bg-neutral-950 text-neutral-500 hover:text-neutral-300'
          }`}
        >
          {m.label}
        </button>
      ))}
    </div>
    {order === 'random' && (
      <button
        onClick={onReroll}
        title={`Reroll the shuffle (seed ${orderSeed})`}
        aria-label="Reroll shuffle seed"
        className="h-6 w-6 max-lg:h-11 max-lg:w-11 flex items-center justify-center rounded-md border border-white/10 bg-neutral-950 text-neutral-400 hover:text-white transition-colors shrink-0"
      >
        <Dices className="w-3 h-3" />
      </button>
    )}
  </div>
);

/** Right rail: generated wildcard lines with sort / copy / export actions. */
export const WorkshopResults = ({
  results, order, orderSeed, onOrderChange, onReroll, onCopy, onExport,
}: WorkshopResultsProps) => (
  <>
    <div className="shrink-0 flex items-center gap-1.5 flex-wrap px-1.5 py-1 bg-solid-panel border-b border-white/5">
      <span className={LABEL}>{results.length} results</span>
      <SortPicker order={order} orderSeed={orderSeed} onOrderChange={onOrderChange} onReroll={onReroll} />
      <div className="flex-1" />
      {results.length > 0 && (
        <>
          <button onClick={onCopy} className={`${BAR_BTN} ${BAR_BTN_GHOST}`}><Copy className="w-3 h-3" /> Copy</button>
          <button onClick={onExport} className={`${BAR_BTN} ${BAR_BTN_GHOST}`}><Download className="w-3 h-3" /> Export</button>
        </>
      )}
    </div>

    <div className="flex-1 min-h-0 overflow-y-auto scrollbar-thin p-1.5 space-y-1">
      {results.length === 0 ? (
        <div className="flex flex-col items-center justify-center h-full text-center p-3">
          <Wand2 className="w-7 h-7 mb-2 text-blue-500/60" />
          <p className={LABEL}>Generate wildcards to see them here</p>
        </div>
      ) : results.map((res, i) => (
        <div key={`${i}-${res}`} className="flex items-start gap-1.5 px-1.5 py-1 bg-solid-card border border-white/5 hover:border-blue-500/30 rounded-md transition-colors">
          <span className="w-6 shrink-0 text-right text-[9px] font-mono font-black text-neutral-600 tabular-nums leading-4">{i + 1}</span>
          <code className="flex-1 min-w-0 text-[10.5px] font-mono text-neutral-300 break-all select-all leading-4">{res}</code>
        </div>
      ))}
    </div>
  </>
);
