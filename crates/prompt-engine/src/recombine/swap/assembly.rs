//! Prompt assembly, donor swapping, pinning, wardrobe dressing, and colour passes.

use std::collections::{HashMap, HashSet};

use super::scoring::score_prompt;
use super::{
    PreparedCorpus, RecombineOptions, RecombineRunResult, RecombineStats, RecombinedPrompt,
    StageTrace,
};
use crate::recombine::bindings::Bindings;
use crate::recombine::colour::{self, ColourStats};
use crate::recombine::conflicts::{self, Edit, ResolveOptions};
use crate::recombine::cooc::CoocIndex;
use crate::recombine::decompose::{decompose_line, PlacedTag};
use crate::recombine::lexicon::{Component, Region, Role};
use crate::recombine::wardrobe::{self, Wardrobe};
use crate::tagdict::{normalize_tag, TagDict};
use crate::workshop::utils::Rng;

/// One corpus line, already split into components.
pub(super) struct Source {
    pub(super) blocks: HashMap<Component, Vec<PlacedTag>>,
    pub(super) sorted: String,
}

struct Strip<'a> {
    keep_quality: bool,
    exclude: &'a HashSet<String>,
    contains: &'a [String],
    exceptions: &'a HashSet<String>,
}

impl Strip<'_> {
    fn drops(&self, placed: &PlacedTag) -> bool {
        if !self.keep_quality && placed.assignment.component == Component::Quality {
            return true;
        }
        let tag = placed.normalized.as_str();
        !self.exceptions.contains(tag)
            && (self.exclude.contains(tag) || self.contains.iter().any(|p| has_phrase(tag, p)))
    }
}

/// Whether `phrase` occurs in `tag` as whole words.
pub(super) fn has_phrase(tag: &str, phrase: &str) -> bool {
    if phrase.is_empty() {
        return false;
    }
    if !phrase.chars().any(char::is_alphanumeric) {
        return tag.contains(phrase);
    }
    let boundary = |c: Option<char>| c.map_or(true, |c| !c.is_alphanumeric());
    tag.match_indices(phrase).any(|(at, _)| {
        boundary(tag[..at].chars().next_back()) && boundary(tag[at + phrase.len()..].chars().next())
    })
}

const RESPELL: &[(&str, &str)] = &[("vary long hair", "very long hair")];

fn respelled(placed: &PlacedTag, dict: Option<&TagDict>) -> Option<PlacedTag> {
    let (_, right) = RESPELL
        .iter()
        .find(|(wrong, _)| placed.normalized == *wrong)?;
    decompose_line(right, dict).placed().next().cloned()
}

fn to_source(
    line: &str,
    dict: Option<&TagDict>,
    strip: &Strip<'_>,
    bindings: Option<&Bindings>,
) -> Option<Source> {
    let decomposition = decompose_line(line, dict);
    let kept: Vec<PlacedTag> = decomposition
        .placed()
        .filter(|p| !strip.drops(p))
        .map(|p| respelled(p, dict).unwrap_or_else(|| p.clone()))
        .collect();
    if kept.len() < 2 {
        return None;
    }
    let bound = bindings
        .map(|b| b.bound_in(&kept.iter().map(|t| t.normalized.as_str()).collect()))
        .unwrap_or_default();
    let mut blocks: HashMap<Component, Vec<PlacedTag>> = HashMap::new();
    for placed in &kept {
        let mut placed = placed.clone();
        if bound.contains(&placed.normalized) {
            placed.assignment.component = Component::Character;
        }
        blocks
            .entry(placed.assignment.component)
            .or_default()
            .push(placed);
    }
    let mut tags: Vec<&str> = kept.iter().map(|t| t.normalized.as_str()).collect();
    tags.sort_unstable();
    let sorted = tags.join(",");
    Some(Source { blocks, sorted })
}

fn is_head_count(tag: &str) -> bool {
    let tag = tag
        .strip_prefix("multiple ")
        .unwrap_or(tag.trim_start_matches(|c: char| c.is_ascii_digit() || c == '+'));
    matches!(tag, "girl" | "girls" | "boy" | "boys" | "other" | "others")
}

fn is_eyewear(t: &PlacedTag) -> bool {
    t.assignment.component == Component::Accessory
        && t.assignment.region == Region::Eyes
        && t.assignment.role != Role::Occluder
}

fn foreign_to_pin(t: &PlacedTag, pin_wears_eyewear: bool) -> Option<&'static str> {
    let n = t.normalized.as_str();
    if is_eyewear(t) {
        return Some("another character's eyewear; the pinned character's own is in the pin");
    }
    if !pin_wears_eyewear && (n.contains("eyewear") || n.contains("glasses")) {
        return Some("handles eyewear the pinned character does not wear");
    }
    let costume = matches!(
        n,
        "alternate costume"
            | "official alternate costume"
            | "official alternate design"
            | "alternate hairstyle"
            | "alternate hair length"
            | "alternate hair color"
            | "alternate eye color"
            | "alternate breast size"
            | "alternate body size"
            | "alternate color"
            | "cosplay"
            | "costume switch"
            | "genderswap"
    ) || n.ends_with(" (cosplay)")
        || n.ends_with(" cosplay");
    costume.then_some("names someone else's costume or look")
}

fn is_minor(t: &PlacedTag, pinned: &HashSet<String>) -> bool {
    matches!(
        t.assignment.component,
        Component::Accessory | Component::Exposure | Component::Expression
    ) && t.assignment.role != Role::Occluder
        && !pinned.contains(&t.normalized)
        && !t.normalized.contains("eye")
        && !t.normalized.starts_with("looking")
}

fn cap_minor_tags(
    mut tags: Vec<PlacedTag>,
    cap: u32,
    pinned: &HashSet<String>,
    rng: &mut Rng,
) -> (Vec<PlacedTag>, Vec<Edit>) {
    if cap == 0 {
        return (tags, Vec::new());
    }
    let mut minor: Vec<String> = tags
        .iter()
        .filter(|t| is_minor(t, pinned))
        .map(|t| t.normalized.clone())
        .collect();
    let mut edits = Vec::new();
    while minor.len() > cap as usize {
        let victim = minor.swap_remove(pick(rng, minor.len()));
        if let Some(at) = tags.iter().position(|t| t.normalized == victim) {
            let removed = tags.remove(at);
            edits.push(Edit {
                op: "drop",
                tag: removed.tag,
                to: None,
                rule_id: "cap",
                reason: format!("more than {cap} accessory, exposure and expression tags"),
            });
        }
    }
    (tags, edits)
}

fn pick(rng: &mut Rng, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    ((rng.next_f64() * len as f64) as usize).min(len - 1)
}

impl PreparedCorpus {
    /// Precompute sources, co-occurrence index, wardrobe, and optional colour stats once so
    /// multi-round callers (such as `benchmark::recombined`) do not rebuild them per round.
    pub fn build(
        corpus_lines: &[String],
        options: &RecombineOptions,
        dict: Option<&TagDict>,
    ) -> Self {
        let raw_count = corpus_lines.len();
        let lines: Vec<&String> = if options.dedupe_corpus {
            let mut seen = HashSet::new();
            corpus_lines
                .iter()
                .filter(|l| seen.insert(l.trim().to_string()))
                .collect()
        } else {
            corpus_lines.iter().collect()
        };

        let exclude: HashSet<String> = options
            .exclude_tags
            .iter()
            .map(|t| normalize_tag(t))
            .filter(|t| !t.is_empty())
            .collect();
        let contains: Vec<String> = options
            .exclude_contains
            .iter()
            .map(|t| normalize_tag(t))
            .filter(|t| !t.is_empty())
            .collect();
        let exceptions: HashSet<String> = options
            .exclude_exceptions
            .iter()
            .map(|t| normalize_tag(t))
            .filter(|t| !t.is_empty())
            .collect();
        let strip = Strip {
            keep_quality: options.keep_quality,
            exclude: &exclude,
            contains: &contains,
            exceptions: &exceptions,
        };

        let sources: Vec<Source> = lines
            .iter()
            .filter_map(|l| to_source(l, dict, &strip, options.bindings.as_deref()))
            .collect();

        let coverage = {
            let placed: usize = sources
                .iter()
                .map(|s| {
                    s.blocks
                        .iter()
                        .filter(|(c, _)| **c != Component::Unclassified)
                        .map(|(_, v)| v.len())
                        .sum::<usize>()
                })
                .sum();
            let total: usize = sources
                .iter()
                .map(|s| s.blocks.values().map(Vec::len).sum::<usize>())
                .sum();
            if total == 0 {
                1.0
            } else {
                placed as f32 / total as f32
            }
        };

        let cooc = CoocIndex::build(corpus_lines);
        let colour_stats = options
            .recolour
            .enabled
            .then(|| ColourStats::build(corpus_lines));
        let source_keys: HashSet<String> = sources.iter().map(|s| s.sorted.clone()).collect();
        let wardrobe = Wardrobe::build(
            sources
                .iter()
                .map(|s| s.blocks.get(&Component::Clothing).map_or(&[][..], Vec::as_slice)),
            &cooc,
        );

        PreparedCorpus {
            raw_count,
            sources,
            coverage,
            cooc,
            wardrobe,
            colour_stats,
            source_keys,
        }
    }
}

/// Recombine prompts using a pre-built [`PreparedCorpus`].
pub fn recombine_with_corpus(
    corpus: &PreparedCorpus,
    options: &RecombineOptions,
    dict: Option<&TagDict>,
) -> RecombineRunResult {
    if corpus.sources.is_empty() {
        return RecombineRunResult {
            prompts: Vec::new(),
            stats: RecombineStats {
                corpus_lines: corpus.raw_count,
                dict_installed: dict.is_some(),
                ..Default::default()
            },
        };
    }

    let sources = &corpus.sources;
    let cooc = &corpus.cooc;
    let wardrobe = &corpus.wardrobe;
    let default_colour_stats = ColourStats::default();
    let colour_stats = corpus.colour_stats.as_ref().unwrap_or(&default_colour_stats);

    let vary: HashSet<Component> = options
        .vary
        .iter()
        .filter_map(|id| Component::from_id(id))
        .collect();

    let pinned_block: Vec<PlacedTag> = if options.pinned_character.is_empty() {
        Vec::new()
    } else {
        decompose_line(&options.pinned_character.join(", "), dict)
            .placed()
            .filter(|p| options.keep_quality || p.assignment.component != Component::Quality)
            .map(|p| respelled(p, dict).unwrap_or_else(|| p.clone()))
            .collect()
    };
    let pinned_block = {
        let order: HashMap<String, usize> = options
            .pinned_character
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let n = normalize_tag(t);
                let n = RESPELL
                    .iter()
                    .find(|(wrong, _)| *wrong == n)
                    .map_or(n, |(_, right)| right.to_string());
                (n, i)
            })
            .collect();
        let mut block = pinned_block;
        block.sort_by_key(|p| order.get(&p.normalized).copied().unwrap_or(usize::MAX));
        block
    };
    let pinned_names: HashSet<String> = pinned_block
        .iter()
        .map(|t| t.normalized.clone())
        .collect();
    let pin_wears_eyewear = pinned_block.iter().any(is_eyewear);
    let pin_dressed = pinned_block
        .iter()
        .any(|p| p.assignment.component == Component::Clothing);
    let pinned_ids: HashSet<u32> = cooc
        .ids_of(&pinned_names.iter().cloned().collect::<Vec<_>>())
        .into_iter()
        .collect();

    let disabled: HashSet<String> = options.disabled_rules.iter().cloned().collect();
    let enabled_extra: HashSet<String> = options.enabled_extra_rules.iter().cloned().collect();
    let resolve_options = ResolveOptions {
        disabled: &disabled,
        enabled_extra: &enabled_extra,
        pinned: &pinned_names,
        pin_policy: options.pin_policy,
    };

    let mut rng = Rng(options.seed);
    let want = options.count.max(1) as usize;
    let max_attempts = want.saturating_mul(20).max(200);
    let mut emitted: HashSet<String> = HashSet::new();
    let mut prompts: Vec<RecombinedPrompt> = Vec::new();
    let (mut copies, mut coherence_sum, mut contradiction_sum, mut tag_sum, mut edit_sum) =
        (0usize, 0.0f64, 0u32, 0usize, 0usize);
    let mut pin_unseen_sum = 0u32;
    let (mut decolour_sum, mut recolour_sum, mut bare_sum) = (0usize, 0usize, 0usize);
    let (mut dressed, mut new_outfits) = (0usize, 0usize);

    for _ in 0..max_attempts {
        if prompts.len() >= want {
            break;
        }
        let base = &sources[pick(&mut rng, sources.len())];
        let single_donor = &sources[pick(&mut rng, sources.len())];

        let mut swap_edits = Vec::new();
        let mut tags: Vec<PlacedTag> = Vec::new();
        for component in Component::ORDER {
            if !pinned_block.is_empty()
                && matches!(component, Component::Character | Component::Cast)
            {
                let from_pin: Vec<&PlacedTag> = pinned_block
                    .iter()
                    .filter(|p| {
                        (p.assignment.component == Component::Cast)
                            == (*component == Component::Cast)
                    })
                    .collect();
                if *component == Component::Cast {
                    let pin_counts = from_pin.iter().any(|p| is_head_count(&p.normalized));
                    tags.extend(from_pin.into_iter().cloned());
                    for placed in base.blocks.get(component).into_iter().flatten() {
                        if !(pin_counts && is_head_count(&placed.normalized))
                            && !pinned_names.contains(&placed.normalized)
                        {
                            tags.push(placed.clone());
                        }
                    }
                } else {
                    tags.extend(from_pin.into_iter().cloned());
                }
                continue;
            }
            // Pinned clothing tags were already emitted during pinned Character assembly;
            // guard `Component::Clothing` so `take_from` does not double-emit a second outfit.
            if pin_dressed && *component == Component::Clothing {
                continue;
            }
            if !pinned_block.is_empty()
                && options.replace_unclassified
                && *component == Component::Unclassified
            {
                continue;
            }
            let take_from = if vary.contains(component) {
                if options.independent_donors {
                    &sources[pick(&mut rng, sources.len())]
                } else {
                    single_donor
                }
            } else {
                base
            };
            let mut block = take_from.blocks.get(component).cloned().unwrap_or_default();
            if !pinned_block.is_empty() {
                block.retain(|placed| match foreign_to_pin(placed, pin_wears_eyewear) {
                    None => true,
                    Some(why) => {
                        swap_edits.push(Edit {
                            op: "drop",
                            tag: placed.tag.clone(),
                            to: None,
                            rule_id: "pin",
                            reason: why.to_string(),
                        });
                        false
                    }
                });
            }
            if vary.contains(component) {
                for placed in &block {
                    swap_edits.push(Edit {
                        op: "add",
                        tag: placed.tag.clone(),
                        to: None,
                        rule_id: "swap",
                        reason: format!("drawn into the {} slot", component.id()),
                    });
                }
                for placed in base.blocks.get(component).into_iter().flatten() {
                    swap_edits.push(Edit {
                        op: "drop",
                        tag: placed.tag.clone(),
                        to: None,
                        rule_id: "swap",
                        reason: format!("replaced in the {} slot", component.id()),
                    });
                }
            }
            tags.extend(block);
        }

        let mut seen = HashSet::new();
        tags.retain(|t| seen.insert(t.normalized.clone()));

        let mut outfit_edits = Vec::new();
        if options.outfit_pieces && vary.contains(&Component::Clothing) && !pin_dressed {
            let is_outfit = |t: &PlacedTag| t.assignment.component == Component::Clothing;
            let template: Vec<PlacedTag> = tags.iter().filter(|t| is_outfit(t)).cloned().collect();
            let context: Vec<PlacedTag> = tags.iter().filter(|t| !is_outfit(t)).cloned().collect();
            if let Some((outfit, edits)) = wardrobe.dress(&template, &context, cooc, &mut rng) {
                let at = tags
                    .iter()
                    .position(|t| is_outfit(t))
                    .unwrap_or(tags.len());
                tags.retain(|t| !is_outfit(t));
                let at = at.min(tags.len());
                tags.splice(at..at, outfit);
                let mut seen = HashSet::new();
                tags.retain(|t| seen.insert(t.normalized.clone()));
                outfit_edits = edits;
            }
        }

        let (tags, conflict_edits) = if options.conflicts_enabled {
            let (tags, mut edits) = conflicts::resolve(tags, &resolve_options);
            let (tags, added) = conflicts::supplement(tags, &resolve_options);
            edits.extend(added);
            (tags, edits)
        } else {
            (tags, Vec::new())
        };

        let (tags, cap_edits) =
            cap_minor_tags(tags, options.minor_tag_cap, &pinned_names, &mut rng);

        let (tags, decolour_edits) = if options.decolour.enabled {
            colour::decolour(tags, &options.decolour, dict)
        } else {
            (tags, Vec::new())
        };
        // Standalone `recolour` runs whenever `options.recolour.enabled` is true, even if
        // `options.decolour.enabled` is false.
        let (tags, recolour_edits) = if options.recolour.enabled {
            colour::recolour(tags, &options.recolour, colour_stats, dict, &mut rng)
        } else {
            (tags, Vec::new())
        };

        if tags.len() < 2 {
            continue;
        }

        let text = tags
            .iter()
            .map(|t| t.tag.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        if !emitted.insert(text.clone()) {
            continue;
        }

        let worn: Vec<PlacedTag> = tags
            .iter()
            .filter(|t| t.assignment.component == Component::Clothing)
            .cloned()
            .collect();
        if let Some(key) = wardrobe::outfit_key(&worn) {
            dressed += 1;
            if !wardrobe.is_known(&key) {
                new_outfits += 1;
            }
        }

        let normalized: Vec<String> = tags.iter().map(|t| t.normalized.clone()).collect();
        let mut key: Vec<&str> = normalized.iter().map(String::as_str).collect();
        key.sort_unstable();
        if corpus.source_keys.contains(key.join(",").as_str()) {
            copies += 1;
        }

        let (coherence, contradictions, pin_unseen) = score_prompt(cooc, &normalized, &pinned_ids);
        coherence_sum += coherence;
        contradiction_sum += contradictions;
        pin_unseen_sum += pin_unseen;
        tag_sum += tags.len();
        edit_sum += conflict_edits.iter().filter(|e| e.op == "drop").count();
        decolour_sum += decolour_edits.iter().filter(|e| e.op == "replace").count();
        recolour_sum += recolour_edits.iter().filter(|e| e.op == "replace").count();
        bare_sum += recolour_edits.iter().filter(|e| e.op == "keep").count();

        prompts.push(RecombinedPrompt {
            text,
            score: coherence as f32,
            contradictions,
            stages: vec![
                StageTrace {
                    stage: "swap",
                    edits: swap_edits,
                },
                StageTrace {
                    stage: "outfit",
                    edits: outfit_edits,
                },
                StageTrace {
                    stage: "conflict",
                    edits: conflict_edits,
                },
                StageTrace {
                    stage: "cap",
                    edits: cap_edits,
                },
                StageTrace {
                    stage: "decolour",
                    edits: decolour_edits,
                },
                StageTrace {
                    stage: "recolour",
                    edits: recolour_edits,
                },
            ],
        });
    }

    let n = prompts.len().max(1) as f32;
    RecombineRunResult {
        stats: RecombineStats {
            corpus_lines: corpus.raw_count,
            distinct_lines: sources.len(),
            duplicate_rate: (corpus.raw_count - sources.len().min(corpus.raw_count)) as f32
                / corpus.raw_count.max(1) as f32,
            coverage: corpus.coverage,
            coherence: (coherence_sum / prompts.len().max(1) as f64) as f32,
            contradictions: contradiction_sum as f32 / n,
            novelty: 1.0 - copies as f32 / n,
            novel_outfits: new_outfits as f32 / dressed.max(1) as f32,
            avg_tags: tag_sum as f32 / n,
            conflicts_resolved: edit_sum as f32 / n,
            decoloured: decolour_sum as f32 / n,
            recoloured: recolour_sum as f32 / n,
            left_bare: bare_sum as f32 / n,
            pin_unseen: pin_unseen_sum as f32 / n,
            dict_installed: dict.is_some(),
        },
        prompts,
    }
}

pub fn recombine(
    corpus_lines: Vec<String>,
    options: RecombineOptions,
    dict: Option<&TagDict>,
) -> RecombineRunResult {
    let corpus = PreparedCorpus::build(&corpus_lines, &options, dict);
    recombine_with_corpus(&corpus, &options, dict)
}
