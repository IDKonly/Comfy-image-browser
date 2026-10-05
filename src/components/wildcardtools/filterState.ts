import { FilterState, TagFacts } from "../../store/types";

/**
 * What the Workshop filter does with a tag, and why.
 *
 * Two outcomes keep the tag: `exception` (listed verbatim, untouched) and `facet`
 * (abstracted onto a slot, so it comes back as one option in `{a|b|c}`). Everything
 * else drops it.
 *
 * - `exception` — listed in `exceptions`, so no rule may touch it. KEPT
 * - `exact`     — listed verbatim in `exact_match`
 * - `partial`   — contains one of the `partial_match` substrings
 * - `max-words` — more whitespace-separated words than `max_words` allows
 * - `facet`     — belongs to an enabled facet; folded onto a slot. KEPT
 * - `category`  — the dictionary calls it a character/series/artist/meta/quality/…
 * - `identity`  — claimed by an enabled identity-attribute group
 * - `rarity`    — has fewer danbooru posts than `min_post_count`
 * - `simple`    — simple mode: equals or contains one of `simple_exclusions`
 * - `null`      — no rule touched it
 */
export type TagExclusionReason =
  | 'exact' | 'partial' | 'max-words' | 'simple'
  | 'category' | 'identity' | 'rarity'
  | 'facet' | 'exception' | null;

/** Reasons that leave the tag in the output. */
const KEEPS: TagExclusionReason[] = ['exception', 'facet', null];

/**
 * Mirrors `TagRules::judge` in `src-tauri/src/wildcard/filter.rs`.
 *
 * The order is the contract, and it is the same on both sides: the hand-maintained
 * lists, then facet abstraction, then the dictionary rules, with `exceptions` applied
 * last and overriding whatever matched. Abstraction deliberately outranks the drop
 * rules — switching on "Hair colour" means you want the hair varied, not deleted.
 *
 * `facts` is what `tag_dict_classify` returned for this tag. Without it (no dictionary
 * installed, or the tag not yet classified) the dictionary rules are skipped here
 * exactly as the backend skips them.
 */
export const tagExclusionReason = (
  tag: string,
  filter: FilterState,
  facts?: TagFacts,
): TagExclusionReason => {
  if (filter.simple_mode) {
    const low = tag.toLowerCase();
    const hit = (filter.simple_exclusions ?? []).some(ex => ex && low.includes(ex.toLowerCase()));
    return hit ? 'simple' : null;
  }

  let reason: TagExclusionReason = null;

  if ((filter.exact_match ?? []).includes(tag)) reason = 'exact';

  if (reason === null) {
    for (const p of filter.partial_match ?? []) {
      if (p && tag.includes(p)) { reason = 'partial'; break; }
    }
  }

  if (reason === null && filter.max_words > 0
      && tag.split(/\s+/).filter(Boolean).length > filter.max_words) {
    reason = 'max-words';
  }

  if (reason === null && facts?.facet && (filter.abstract_facets ?? []).includes(facts.facet)) {
    reason = 'facet';
  }

  if (reason === null && facts) {
    if ((filter.drop_categories ?? []).includes(facts.category)) {
      reason = 'category';
    } else if (facts.identityGroup && (filter.identity_groups ?? []).includes(facts.identityGroup)) {
      reason = 'identity';
    } else if (filter.min_post_count > 0 && facts.count > 0 && facts.count < filter.min_post_count) {
      // Rarity only judges tags that actually have a post count — a tag with no
      // dictionary row has no count to be rare by, and is the `unknown` rule's business.
      reason = 'rarity';
    }
  }

  // Rescue is last and unconditional, exactly as the backend applies it — including over
  // abstraction, so an exception keeps the tag verbatim rather than folding it into a slot.
  if (reason !== null && (filter.exceptions ?? []).includes(tag)) return 'exception';

  return reason;
};

/** True when the filter actually removes this tag from Workshop output. */
export const isTagExcluded = (tag: string, filter: FilterState, facts?: TagFacts): boolean =>
  !KEEPS.includes(tagExclusionReason(tag, filter, facts));

/** Short badge label for a reason the user did not set by hand on this tag. */
export const REASON_LABEL: Record<Exclude<TagExclusionReason, null | 'exact'>, string> = {
  partial: 'partial',
  'max-words': 'length',
  simple: 'simple',
  category: 'category',
  identity: 'attribute',
  rarity: 'rare',
  facet: 'varied',
  exception: 'kept',
};
