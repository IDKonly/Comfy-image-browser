//! Co-occurrence scoring and contradiction counting for recombined prompts.

use std::collections::HashSet;

use super::super::cooc::CoocIndex;

/// Tags must be this common before a never-co-occurring pair counts as a contradiction.
/// Same threshold the bundle sampler uses, so the two samplers' numbers compare.
pub const CONTRADICTION_MIN_DF: u32 = 20;

/// Score one finished tag list against the corpus co-occurrence index.
///
/// Returns `(coherence, contradictions, pin_unseen)`.
pub(super) fn score_prompt(
    cooc: &CoocIndex,
    normalized: &[String],
    pinned_ids: &HashSet<u32>,
) -> (f64, u32, u32) {
    let ids = cooc.ids_of(normalized);
    let coherence = cooc.coherence(&ids);
    let (contradictions, pin_unseen) =
        cooc.never_together_split(&ids, CONTRADICTION_MIN_DF, pinned_ids);
    (coherence, contradictions, pin_unseen)
}

/// Mean contradictions over a set of already-written prompts.
pub fn corpus_contradictions(corpus_lines: &[String], prompts: &[Vec<String>]) -> f32 {
    if prompts.is_empty() {
        return 0.0;
    }
    let cooc = CoocIndex::build(corpus_lines);
    let total: u32 = prompts
        .iter()
        .map(|tags| cooc.never_together(&cooc.ids_of(tags), CONTRADICTION_MIN_DF))
        .sum();
    total as f32 / prompts.len() as f32
}
