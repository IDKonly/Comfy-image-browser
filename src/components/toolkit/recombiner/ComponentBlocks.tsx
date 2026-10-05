import type { DecomposeBlock } from '../../../store/types';
import { LABEL } from '../../ui/tokens';

/**
 * One prompt, split into its components.
 *
 * Tags carry two marks beyond their block. An **occluder** is outlined in amber because it
 * is the tag that will delete others — `covered eyes` is why a character's `red eyes`
 * disappears, and seeing that before the conflict stage exists makes the later stage
 * legible. A tag with a **secondary** component (`hair ornament` is an accessory *of* the
 * hair) shows it in the tooltip rather than the chip, since it changes nothing about which
 * block the tag lives in.
 */

const TONES: Record<string, string> = {
  cast: 'border-neutral-500/30 text-neutral-300',
  character: 'border-violet-500/40 text-violet-300',
  expression: 'border-pink-500/40 text-pink-300',
  pose: 'border-sky-500/40 text-sky-300',
  action: 'border-cyan-500/40 text-cyan-300',
  clothing: 'border-emerald-500/40 text-emerald-300',
  accessory: 'border-teal-500/40 text-teal-300',
  exposure: 'border-rose-500/40 text-rose-300',
  composition: 'border-indigo-500/40 text-indigo-300',
  concept: 'border-blue-500/40 text-blue-300',
  quality: 'border-white/10 text-neutral-600',
  unclassified: 'border-amber-500/30 text-amber-400/70',
};

export const ComponentBlocks = ({ blocks }: { blocks: DecomposeBlock[] }) => (
  <div className="px-2 pb-2 space-y-1">
    {blocks.map(block => (
      <div key={block.component} className="flex items-start gap-2">
        <span className={`${LABEL} w-[5.5rem] shrink-0 text-right pt-0.5`}>{block.label}</span>
        <div className="flex-1 min-w-0 flex flex-wrap gap-1">
          {block.tags.map(placed => (
            <span
              key={placed.normalized}
              title={[
                `region: ${placed.region}`,
                `role: ${placed.role}`,
                `matched by: ${placed.source}`,
                placed.secondary ? `also: ${placed.secondary}` : null,
              ].filter(Boolean).join(' · ')}
              className={`px-1.5 py-0.5 rounded border bg-neutral-950 text-[9px] ${
                TONES[block.component] ?? TONES.unclassified
              } ${placed.role === 'occluder' ? 'ring-1 ring-amber-500/50' : ''}`}
            >
              {placed.tag}
            </span>
          ))}
        </div>
      </div>
    ))}
  </div>
);
