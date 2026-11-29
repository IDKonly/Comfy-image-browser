import { useMemo, useState } from "react";
import { ChevronDown, Download, RefreshCw, Scissors, BookOpen } from "lucide-react";
import { FilterState, RuleCatalog, RuleOption, TagDictStatus, TagFacts } from "../../store/types";
import { LABEL, BAR_BTN, BAR_BTN_GHOST, ICON_BTN } from "../ui/tokens";
import { tagExclusionReason } from "./filterState";

interface TagRulesSectionProps {
  open: boolean;
  onToggle: () => void;
  filter: FilterState;
  onFilterChange: (next: FilterState) => void;
  /** Tags present in the current Workshop input — what every count on screen is over. */
  uniqueTags: string[];
  /** `tag_dict_classify` output, keyed by tag. Empty until a dictionary is installed. */
  facts: Record<string, TagFacts>;
  catalog: RuleCatalog | null;
  status: TagDictStatus | null;
  onDownload: () => void;
  downloading: boolean;
  /** Drops entries the dictionary rules now cover from the exact list. */
  onPruneLists: () => void;
  pruning: boolean;
  /** Re-reads tags from the current images + text prompts. */
  onRescan?: () => void;
  scanning?: boolean;
}

/** One rule toggle with the number of input tags it currently claims. */
const RuleToggle = ({ rule, active, count, onToggle, colour }: {
  rule: RuleOption;
  active: boolean;
  count: number;
  onToggle: () => void;
  colour: 'red' | 'amber' | 'violet';
}) => {
  const on = {
    red: 'bg-red-600/25 border-red-500/50 text-red-300',
    amber: 'bg-amber-600/25 border-amber-500/50 text-amber-300',
    violet: 'bg-violet-600/25 border-violet-500/50 text-violet-300',
  }[colour];
  return (
    <button
      onClick={onToggle}
      title={`${rule.hint}\n\n${count} tag(s) in the current input`}
      aria-pressed={active}
      disabled={count === 0 && !active}
      className={`h-6 max-lg:h-10 px-2 rounded-md border text-[9px] font-black uppercase tracking-wide transition-colors shrink-0 disabled:opacity-35 ${
        active ? on : 'bg-solid-base border-white/10 text-neutral-400 hover:text-white hover:border-white/25'
      }`}
    >
      {rule.label}
      <span className="ml-1 font-mono tabular-nums opacity-60">{count}</span>
    </button>
  );
};

const toggleIn = (list: string[], id: string) =>
  list.includes(id) ? list.filter(x => x !== id) : [...list, id];

/**
 * The by-kind half of the Workshop filter.
 *
 * The exclusion lists next door answer "which spellings do I not want"; this answers
 * "which *kinds* of tag do I not want", which is the question a growing hand-list was
 * always failing to answer — a new character needs a new line there, and none here.
 *
 * Every toggle carries the number of tags in the current input it claims, so switching
 * one on is never a guess. The two rules that can take genuinely wanted tags — Unknown,
 * and the rarity floor — are off by default for that reason and show their cost up front.
 */
export const TagRulesSection = ({
  open, onToggle, filter, onFilterChange, uniqueTags, facts, catalog, status,
  onDownload, downloading, onPruneLists, pruning, onRescan, scanning,
}: TagRulesSectionProps) => {
  const [showFacets, setShowFacets] = useState(false);

  const counts = useMemo(() => {
    const byCategory: Record<string, number> = {};
    const byIdentity: Record<string, number> = {};
    const byFacet: Record<string, string[]> = {};
    for (const tag of uniqueTags) {
      const f = facts[tag];
      if (!f) continue;
      byCategory[f.category] = (byCategory[f.category] ?? 0) + 1;
      if (f.identityGroup) byIdentity[f.identityGroup] = (byIdentity[f.identityGroup] ?? 0) + 1;
      if (f.facet) (byFacet[f.facet] ??= []).push(tag);
    }
    return { byCategory, byIdentity, byFacet };
  }, [uniqueTags, facts]);

  const rareCount = useMemo(() => {
    const floor = filter.min_post_count ?? 0;
    if (floor <= 0) return 0;
    return uniqueTags.filter(t => {
      const f = facts[t];
      return f && f.count > 0 && f.count < floor;
    }).length;
  }, [uniqueTags, facts, filter.min_post_count]);

  /** What the whole filter does to the current input, recomputed as rules change. */
  const outcome = useMemo(() => {
    let kept = 0, dropped = 0, varied = 0;
    for (const tag of uniqueTags) {
      const reason = tagExclusionReason(tag, filter, facts[tag]);
      if (reason === 'facet') varied++;
      else if (reason === null || reason === 'exception') kept++;
      else dropped++;
    }
    return { kept, dropped, varied };
  }, [uniqueTags, facts, filter]);

  const installed = status?.installed ?? false;

  // A `workshopFilter` persisted before these rules existed has none of these keys, and
  // zustand's persist merges shallowly — so read every list through a default rather
  // than trusting the shape. The store migration backfills them; this makes a stale copy
  // from anywhere else render as "no rules" instead of taking the panel down.
  const dropCategories = filter.drop_categories ?? [];
  const identityGroups = filter.identity_groups ?? [];
  const activeFacets = filter.abstract_facets ?? [];
  const minPostCount = filter.min_post_count ?? 0;

  // Facets with nothing in the input are noise unless already switched on.
  const facetRows = (catalog?.facets ?? []).filter(
    f => (counts.byFacet[f.id]?.length ?? 0) > 0 || activeFacets.includes(f.id),
  );

  return (
    <div className="border border-white/5 rounded-lg overflow-hidden">
      <button
        onClick={onToggle}
        aria-expanded={open}
        className="w-full h-6 max-lg:h-11 px-1.5 flex items-center gap-1.5 bg-solid-panel hover:bg-solid-active text-[9px] font-black uppercase tracking-wide text-neutral-300 transition-colors"
      >
        <ChevronDown className={`w-3 h-3 transition-transform ${open ? '' : '-rotate-90'}`} />
        Tag rules
        {installed ? (
          <span className="text-neutral-600 font-mono tabular-nums">
            {outcome.kept} kept / {outcome.dropped} dropped
            {outcome.varied > 0 && ` / ${outcome.varied} varied`}
          </span>
        ) : (
          <span className="text-amber-500/80 normal-case tracking-normal font-bold">
            no dictionary installed
          </span>
        )}
      </button>

      {open && (
        <div className="p-1.5 space-y-1.5">
          {/* Dictionary status */}
          <div className="flex flex-wrap items-center gap-x-2 gap-y-1 bg-solid-base border border-white/5 rounded-md px-1.5 py-1">
            <BookOpen className="w-3 h-3 text-neutral-500 shrink-0" />
            <span className={LABEL}>Dictionary</span>
            <span className="text-[10px] font-mono text-neutral-400 tabular-nums min-w-0 truncate">
              {installed
                ? `${status!.tagCount.toLocaleString()} tags, ${status!.aliasCount.toLocaleString()} aliases`
                : 'not installed — every rule below is inert'}
            </span>
            {installed && status?.updatedAt != null && (
              <span className="text-[9px] font-mono text-neutral-600 tabular-nums">
                {new Date(status.updatedAt * 1000).toISOString().slice(0, 10)}
              </span>
            )}
            <div className="flex items-center gap-1 ml-auto">
              {onRescan && (
                <button
                  type="button"
                  onClick={onRescan}
                  disabled={scanning}
                  className={ICON_BTN}
                  title="Re-read tags from the current images and text prompts"
                  aria-label="Rescan input tags"
                >
                  <RefreshCw className={`w-3 h-3 ${scanning ? 'animate-spin' : ''}`} />
                </button>
              )}
              <button
                onClick={onDownload}
                disabled={downloading}
                className={`${BAR_BTN} ${BAR_BTN_GHOST}`}
                title={`Download danbooru.csv (~3.5 MB) from ${status?.sourceUrl ?? 'the tagcomplete repository'}`}
              >
                {downloading
                  ? <RefreshCw className="w-3 h-3 animate-spin" />
                  : <Download className="w-3 h-3" />}
                {installed ? 'Update' : 'Install'}
              </button>
            </div>
          </div>

          {!installed && (
            <p className="text-[10px] leading-snug text-neutral-500 px-1.5">
              The dictionary is danbooru's tag list — what each tag <em>is</em> (character,
              series, artist, meta) and how many posts carry it. With it installed the
              Workshop can drop a whole kind of tag in one rule instead of one line per
              name in the exclusion lists.
            </p>
          )}

          <fieldset disabled={!installed} className="space-y-1.5 disabled:opacity-40">
            {/* Categories */}
            <div className="flex flex-wrap items-center gap-1">
              <span className={`${LABEL} w-[4.5rem] shrink-0`}>Drop kind</span>
              {(catalog?.categories ?? []).map(rule => (
                <RuleToggle
                  key={rule.id}
                  rule={rule}
                  colour="red"
                  active={dropCategories.includes(rule.id)}
                  count={counts.byCategory[rule.id] ?? 0}
                  onToggle={() => onFilterChange({
                    ...filter,
                    drop_categories: toggleIn(dropCategories, rule.id),
                  })}
                />
              ))}
            </div>

            {/* Identity attributes */}
            <div className="flex flex-wrap items-center gap-1">
              <span
                className={`${LABEL} w-[4.5rem] shrink-0`}
                title="Attributes danbooru files as ordinary tags, but which pin a line to one character"
              >
                Attributes
              </span>
              {(catalog?.identityGroups ?? []).map(rule => (
                <RuleToggle
                  key={rule.id}
                  rule={rule}
                  colour="amber"
                  active={identityGroups.includes(rule.id)}
                  count={counts.byIdentity[rule.id] ?? 0}
                  onToggle={() => onFilterChange({
                    ...filter,
                    identity_groups: toggleIn(identityGroups, rule.id),
                  })}
                />
              ))}
            </div>

            {/* Rarity floor */}
            <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
              <span className={`${LABEL} w-[4.5rem] shrink-0`}>Min posts</span>
              <input
                type="range" min={0} max={2000} step={10}
                value={Math.min(minPostCount, 2000)}
                onChange={e => onFilterChange({ ...filter, min_post_count: parseInt(e.target.value) })}
                aria-label="Minimum danbooru post count"
                className="w-32 accent-red-600 h-1 cursor-pointer"
              />
              <span className="w-12 text-[10px] font-mono font-black text-red-400 tabular-nums">
                {minPostCount || 'off'}
              </span>
              <span className="text-[9px] font-mono text-neutral-500 tabular-nums">
                {minPostCount > 0
                  ? `${rareCount} tag(s) below the floor`
                  : 'drops long-tail tags and typos that have a dictionary row'}
              </span>
            </div>
          </fieldset>

          {/* Facets. Deliberately outside the fieldset above: matching a facet family is
              pure string work, so it applies with or without an installed dictionary. */}
          <div className="border border-white/5 rounded-md overflow-hidden">
            <button
              onClick={() => setShowFacets(!showFacets)}
              aria-expanded={showFacets}
              className="w-full h-6 max-lg:h-11 px-1.5 flex items-center gap-1.5 bg-solid-base hover:bg-solid-active text-[9px] font-black uppercase tracking-wide text-neutral-300 transition-colors"
            >
              <ChevronDown className={`w-3 h-3 transition-transform ${showFacets ? '' : '-rotate-90'}`} />
              Vary instead of drop
              <span className="text-neutral-600 font-mono tabular-nums">
                {activeFacets.length} of {facetRows.length}
              </span>
              <span className="ml-auto normal-case tracking-normal font-normal text-neutral-500 truncate">
                folds a family onto one slot → {'{blonde hair|black hair}'}
              </span>
            </button>

            {showFacets && (
              <div className="p-1.5 flex flex-wrap gap-1">
                {facetRows.length === 0 && (
                  <span className="text-[10px] text-neutral-600 px-1">
                    No facet families in the current input — rescan after adding images.
                  </span>
                )}
                {facetRows.map(rule => {
                  const members = counts.byFacet[rule.id] ?? [];
                  return (
                    <RuleToggle
                      key={rule.id}
                      rule={{ ...rule, hint: `${rule.hint}\n\nin this input: ${members.slice(0, 8).join(', ')}` }}
                      colour="violet"
                      active={activeFacets.includes(rule.id)}
                      count={members.length}
                      onToggle={() => onFilterChange({
                        ...filter,
                        abstract_facets: toggleIn(activeFacets, rule.id),
                      })}
                    />
                  );
                })}
              </div>
            )}
          </div>

        {/* List cleanup */}
          <div className="flex items-center gap-1.5">
            <span className={`${LABEL} w-[4.5rem] shrink-0`}>Lists</span>
            <button
              onClick={onPruneLists}
              disabled={pruning}
              className={`${BAR_BTN} ${BAR_BTN_GHOST}`}
              title="Remove entries from Exact and Partial that the rules above already cover, so the hand-maintained lists shrink to what is genuinely yours"
            >
              {pruning ? <RefreshCw className="w-3 h-3 animate-spin" /> : <Scissors className="w-3 h-3" />}
              Prune covered entries
            </button>
            <span className="text-[9px] font-mono text-neutral-500 tabular-nums">
              {(filter.exact_match ?? []).length} exact / {(filter.partial_match ?? []).length} partial
            </span>
          </div>
        </div>
      )}
    </div>
  );
};

