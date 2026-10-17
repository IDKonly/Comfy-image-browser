import React, { useState } from 'react';
import { Wrench, GitMerge, Sparkles, ArrowLeftRight, Shuffle, Minimize2, Wand2 } from 'lucide-react';
import { ToolShell } from '../ui';
import { PipelinePanel } from './PipelinePanel';
import { GeneratorPanel } from './GeneratorPanel';
import { ConverterPanel } from './ConverterPanel';
import { RecombinerPanel } from './RecombinerPanel';
import { ShrinkPanel } from './ShrinkPanel';
import { V3Panel } from './V3Panel';

export type ToolkitTab = 'pipeline' | 'generator' | 'recombiner' | 'v3' | 'converter' | 'shrink';

interface ToolkitPanelProps {
  onClose: () => void;
  /** Tab to open on mount. */
  initialTab?: ToolkitTab;
}

const TABS = [
  { key: 'pipeline' as const, label: 'Pipeline', icon: GitMerge, blurb: 'Extract → clean → classify → save' },
  { key: 'generator' as const, label: 'Generator', icon: Sparkles, blurb: 'Sample coherent prompts from your library' },
  { key: 'recombiner' as const, label: 'Recombiner', icon: Shuffle, blurb: 'Split a prompt into its parts, then change one at a time' },
  { key: 'v3' as const, label: 'v3', icon: Wand2, blurb: 'Scene-compiled prompts from the v3 generator (a Python process, CPU only)' },
  { key: 'converter' as const, label: 'Converter', icon: ArrowLeftRight, blurb: 'PNG ↔ WebP, ComfyUI metadata preserved' },
  { key: 'shrink' as const, label: 'Shrink', icon: Minimize2, blurb: 'Drop the duplicated batch queue from PNG metadata' },
];

/**
 * Home for the batch tools that each need only a handful of inputs.
 *
 * Pipeline and Generator used to be tabs inside Wildcard Workshop — which meant a modal
 * sized for the Workshop's image/text/results layout, and two thirds of its chrome unused.
 * Converter was its own `max-w-xl` modal. Grouping them here lets each keep a two-column
 * config/output layout at a size that matches how much they actually have to show.
 */
export const ToolkitPanel = ({ onClose, initialTab = 'pipeline' }: ToolkitPanelProps) => {
  const [tab, setTab] = useState(initialTab as ToolkitTab);
  const active = TABS.find(t => t.key === tab)!;

  // A tool stays mounted once opened and is only hidden while another tab is showing. Switching
  // tabs used to unmount it, throwing away generated prompts, a run report or picked files.
  const [visited, setVisited] = useState(() => new Set<ToolkitTab>([initialTab]));
  const openTab = (key: ToolkitTab) => {
    setTab(key);
    setVisited(prev => (prev.has(key) ? prev : new Set(prev).add(key)));
  };
  const panel = (key: ToolkitTab, node: React.ReactNode) =>
    visited.has(key) && <div key={key} className={tab === key ? 'contents' : 'hidden'}>{node}</div>;

  return (
    <ToolShell
      onClose={onClose}
      title="Toolkit"
      size="compact"
      icon={<Wrench className="w-3.5 h-3.5 text-blue-500" />}
      headerContent={
        <div role="tablist" aria-label="Toolkit tools" className="flex items-center gap-0.5 min-w-0">
          {TABS.map(t => {
            const Icon = t.icon;
            return (
              <button
                key={t.key}
                role="tab"
                aria-selected={tab === t.key}
                title={t.blurb}
                onClick={() => openTab(t.key)}
                className={`h-6 max-lg:h-11 px-2 rounded-md flex items-center gap-1.5 text-[9px] font-black uppercase tracking-wide transition-colors ${
                  tab === t.key ? 'bg-solid-element text-white' : 'text-neutral-500 hover:text-neutral-200'
                }`}
              >
                <Icon className="w-3 h-3" /> {t.label}
              </button>
            );
          })}
        </div>
      }
      status={<span className="truncate">{active.blurb}</span>}
    >
      {panel('pipeline', <PipelinePanel />)}
      {panel('generator', <GeneratorPanel />)}
      {panel('recombiner', <RecombinerPanel />)}
      {panel('v3', <V3Panel />)}
      {panel('converter', <ConverterPanel />)}
      {panel('shrink', <ShrinkPanel />)}
    </ToolShell>
  );
};
