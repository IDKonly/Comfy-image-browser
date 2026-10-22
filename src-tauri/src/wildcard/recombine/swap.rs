//! Changing one component at a time.
//!
//! Every output starts as a **real corpus line**. That is the whole coherence argument: the
//! parts nobody asked to change came from one picture that actually worked together, so they
//! still work together. Only the named components move.
//!
//! ```text
//! base    1girl, blonde hair, blue eyes, smile, white shirt, classroom
//! donor   1girl, black hair, red eyes, covered eyes, nun, church
//! vary    character
//! ---------------------------------------------------------------------
//! swap    1girl, black hair, red eyes, smile, white shirt, classroom
//! ```
//!
//! Contrast [`super::super::bundles`], which draws every slot from a neighbourhood and has no
//! way to be asked for one specific change. The cost is the mirror image: this cannot invent
//! a combination the corpus never contained unless several components vary at once, and once
//! they do it faces the same incoherence problem. Two things keep that in check.
//!
//! - **One donor by default.** When several components vary they come from the *same* other
//!   line, so an outfit and its accessories stay a set. `independent_donors` opts out for
//!   more variety, and the statistics say what it cost.
//! - **Conflict resolution afterwards.** A swapped-in character block is exactly where
//!   `covered eyes` meets `red eyes`, so [`super::conflicts`] runs over every result.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::super::generator::CoocIndex;
use super::super::tagdict::TagDict;
use super::super::utils::Rng;
use super::colour::{self, ColourStats, DecolourOptions, RecolourOptions};
use super::conflicts::{self, Edit, PinPolicy, ResolveOptions};
use super::decompose::{decompose_line, PlacedTag};
use super::bindings::Bindings;
use super::lexicon::{Component, Region, Role};
use super::wardrobe::{self, Wardrobe};

/// Tags must be this common before a never-co-occurring pair counts as a contradiction.
/// Same threshold the bundle sampler uses, so the two samplers' numbers compare.
const CONTRADICTION_MIN_DF: u32 = 20;

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecombineOptions {
    pub count: u32,
    pub seed: u64,
    /// Component ids to replace. Everything else is kept from the base line.
    #[serde(default)]
    pub vary: Vec<String>,
    /// A character block to force into every prompt, as tags. Replaces the base line's
    /// character component entirely.
    #[serde(default)]
    pub pinned_character: Vec<String>,
    #[serde(default)]
    pub pin_policy: PinPolicy,
    /// Draw each varying component from a different line. More variety, less coherence.
    #[serde(default)]
    pub independent_donors: bool,
    /// When clothing varies, use the donor's outfit as a template and fill each of its slots
    /// (one-piece, top, bottom, legwear…) from another line (see [`super::wardrobe`]). Off, the
    /// donor's clothing comes whole, so only outfits the library already wrote come out.
    #[serde(default)]
    pub outfit_pieces: bool,
    #[serde(default = "default_true")]
    pub conflicts_enabled: bool,
    #[serde(default)]
    pub disabled_rules: Vec<String>,
    /// Rules that ship off and the user turned on.
    #[serde(default)]
    pub enabled_extra_rules: Vec<String>,
    #[serde(default = "default_true")]
    pub dedupe_corpus: bool,
    /// With a character pinned, also drop the source line's unclassified tags.
    ///
    /// A character the dictionary has never heard of — newer than the last download, or a
    /// LoRA trigger word — lands in `unclassified`, so pinning replaces the character the
    /// lexicon *recognised* and leaves a second one standing beside it. Off by default,
    /// because unclassified also holds perfectly good scene tags.
    #[serde(default)]
    pub replace_unclassified: bool,
    /// Keep the quality block — booster words, artists, LoRA syntax, style triggers.
    ///
    /// Off, because these are injected by the workflow for image quality and have nothing to
    /// do with what is in the picture. A recombined prompt is *content*; the workflow adds
    /// its own boosters back on the way to the sampler, and carrying them through would both
    /// duplicate them and let a style trigger from one image follow a scene from another.
    #[serde(default)]
    pub keep_quality: bool,
    /// Tags to strip on the way in, whatever the lexicon makes of them.
    ///
    /// For the injections no dictionary can recognise as such: a tag that is ordinary content
    /// in general but is glued onto every prompt in *this* workflow. `simple background` is
    /// the example — a real compositional choice for most people, and a fixed injection here.
    #[serde(default)]
    pub exclude_tags: Vec<String>,
    /// Words and phrases the user does not want in any picture, matched as whole words:
    /// `inset` takes `request inset` and `inset border`, `text` takes `english text` but leaves
    /// `textured blazer`, `fat` leaves `(fate)`. A pattern with no letter or digit (`|`)
    /// matches anywhere in the tag. Never applied to a pinned character's own tags.
    #[serde(default)]
    pub exclude_contains: Vec<String>,
    /// Tags kept whatever the two exclusion lists say.
    #[serde(default)]
    pub exclude_exceptions: Vec<String>,
    /// At most this many minor tags — accessories, exposure, expressions — per prompt; 0 leaves
    /// them alone. Over the cap, the extra ones go at random. A long prompt fails more: in the
    /// factor screen taking out 40% of these cut the odds of a failed picture to 0.67, and to
    /// 0.57 in the deformity screen. The pinned character, the eyes and gaze, and what covers a
    /// part of her are never counted or dropped.
    #[serde(default)]
    pub minor_tag_cap: u32,
    #[serde(default)]
    pub decolour: DecolourOptions,
    #[serde(default)]
    pub recolour: RecolourOptions,
    /// Which characters take which hair ornaments and eyewear along (see [`super::bindings`]).
    /// Not part of a request: the caller loads the table beside the tag dictionary.
    #[serde(skip)]
    pub bindings: Option<std::sync::Arc<Bindings>>,
}

impl Default for PinPolicy {
    fn default() -> Self {
        PinPolicy::OccluderWins
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StageTrace {
    pub stage: &'static str,
    pub edits: Vec<Edit>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecombinedPrompt {
    pub text: String,
    /// Mean pairwise PMI over the corpus — how much this reads like something the corpus
    /// would contain.
    pub score: f32,
    /// Pairs of individually-common tags that never co-occur. The control on `score`.
    pub contradictions: u32,
    pub stages: Vec<StageTrace>,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecombineStats {
    pub corpus_lines: usize,
    pub distinct_lines: usize,
    pub duplicate_rate: f32,
    /// Share of corpus tags the lexicon could place.
    pub coverage: f32,
    pub coherence: f32,
    pub contradictions: f32,
    /// Share of results that are not a verbatim corpus line.
    pub novelty: f32,
    /// Share of dressed results whose garments, together, no corpus line wears.
    pub novel_outfits: f32,
    pub avg_tags: f32,
    /// Tags removed by conflict rules, per prompt.
    pub conflicts_resolved: f32,
    /// Garments stripped back to a bare noun, per prompt.
    pub decoloured: f32,
    /// Garments given a new colour, per prompt.
    pub recoloured: f32,
    /// Garments the dictionary had no valid colour for, left bare. Not a failure — a bare
    /// garment renders fine — but a high number means the post-count floor is too strict.
    pub left_bare: f32,
    /// Pairs joining the pinned character to its scene that the corpus has never shown
    /// together, per prompt. High is not a fault — it is how unfamiliar the pinned character
    /// is to this library, and therefore how much of the output is genuinely new.
    pub pin_unseen: f32,
    pub dict_installed: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecombineRunResult {
    pub prompts: Vec<RecombinedPrompt>,
    pub stats: RecombineStats,
}

/// One corpus line, already split into components.
struct Source {
    blocks: HashMap<Component, Vec<PlacedTag>>,
    sorted: String,
}

/// What never reaches the output, applied before anything else looks at the prompt.
///
/// Filtering here rather than at the end means the excluded tags are absent from the blocks,
/// from the novelty comparison and from the statistics alike — so "this prompt is a verbatim
/// copy" compares the *content*, which is the only part this tool decides.
struct Strip<'a> {
    keep_quality: bool,
    exclude: &'a HashSet<String>,
    /// Whole words or phrases (see [`RecombineOptions::exclude_contains`]).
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

    /// What a pinned character loses: only the boosters. The user wrote the pin; a word on the
    /// exclusion lists that is in it was put there on purpose.
    fn drops_from_pin(&self, placed: &PlacedTag) -> bool {
        !self.keep_quality && placed.assignment.component == Component::Quality
    }
}

/// Whether `phrase` occurs in `tag` as whole words. A phrase with no letter or digit in it
/// (`|`, `<lora:`) is syntax, and matches anywhere.
fn has_phrase(tag: &str, phrase: &str) -> bool {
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

/// Misspellings in the library that change the picture, and what they meant. `vary long hair`
/// came from one of the user's character presets into 1,539 library prompts; spelled right on the
/// same seeds in the factor screen, those prompts went from 43% failed to 13% (odds ratio 0.02).
const RESPELL: &[(&str, &str)] = &[("vary long hair", "very long hair")];

/// The tag as it should have been written, if it is a known misspelling.
fn respelled(placed: &PlacedTag, dict: Option<&TagDict>) -> Option<PlacedTag> {
    let (_, right) = RESPELL.iter().find(|(wrong, _)| placed.normalized == *wrong)?;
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
    // A hair ornament or eyewear this line's character binds is hers, not the scene's: it moves
    // when she is swapped, and stays behind with her when a pinned character takes the scene.
    let bound = bindings
        .map(|b| b.bound_in(&kept.iter().map(|t| t.normalized.as_str()).collect()))
        .unwrap_or_default();
    let mut blocks: HashMap<Component, Vec<PlacedTag>> = HashMap::new();
    for placed in &kept {
        let mut placed = placed.clone();
        if bound.contains(&placed.normalized) {
            placed.assignment.component = Component::Character;
        }
        blocks.entry(placed.assignment.component).or_default().push(placed);
    }
    let mut tags: Vec<&str> = kept.iter().map(|t| t.normalized.as_str()).collect();
    tags.sort_unstable();
    let sorted = tags.join(",");
    Some(Source { blocks, sorted })
}

/// `1girl`, `2boys`, `multiple girls`, `6+others` — how many, as opposed to `solo`.
fn is_head_count(tag: &str) -> bool {
    let tag = tag.strip_prefix("multiple ").unwrap_or(tag.trim_start_matches(|c: char| c.is_ascii_digit() || c == '+'));
    matches!(tag, "girl" | "girls" | "boy" | "boys" | "other" | "others")
}

/// Eyewear a figure wears: the lexicon's accessories on the eyes that do not hide them.
fn is_eyewear(t: &PlacedTag) -> bool {
    t.assignment.component == Component::Accessory
        && t.assignment.region == Region::Eyes
        && t.assignment.role != Role::Occluder
}

/// Why a tag from a scene line may not join a pinned character, if it may not.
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
        "alternate costume" | "official alternate costume" | "official alternate design" | "alternate hairstyle"
            | "alternate hair length" | "alternate hair color" | "alternate eye color" | "alternate breast size"
            | "alternate body size" | "alternate color" | "cosplay" | "costume switch" | "genderswap"
    ) || n.ends_with(" (cosplay)")
        || n.ends_with(" cosplay");
    costume.then_some("names someone else's costume or look")
}

/// Whether a tag is detail the cap may thin out: an accessory, a bit of exposure or an
/// expression, that is not the pinned character's, not about the eyes or the gaze (`closed eyes`
/// decides what else may be drawn) and not covering something.
fn is_minor(t: &PlacedTag, pinned: &HashSet<String>) -> bool {
    matches!(t.assignment.component, Component::Accessory | Component::Exposure | Component::Expression)
        && t.assignment.role != Role::Occluder
        && !pinned.contains(&t.normalized)
        && !t.normalized.contains("eye")
        && !t.normalized.starts_with("looking")
}

/// Thin the minor tags down to `cap`, dropping the extra ones at random.
fn cap_minor_tags(mut tags: Vec<PlacedTag>, cap: u32, pinned: &HashSet<String>, rng: &mut Rng) -> (Vec<PlacedTag>, Vec<Edit>) {
    if cap == 0 {
        return (tags, Vec::new());
    }
    let mut minor: Vec<String> = tags.iter().filter(|t| is_minor(t, pinned)).map(|t| t.normalized.clone()).collect();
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

pub fn recombine(
    corpus_lines: Vec<String>,
    options: RecombineOptions,
    dict: Option<&TagDict>,
) -> RecombineRunResult {
    let raw_count = corpus_lines.len();

    // Deduplicate before decomposing: a corpus generated in batches repeats whole prompts,
    // and a repeated line is a repeated donor.
    let lines: Vec<&String> = if options.dedupe_corpus {
        let mut seen = HashSet::new();
        corpus_lines.iter().filter(|l| seen.insert(l.trim().to_string())).collect()
    } else {
        corpus_lines.iter().collect()
    };

    let exclude: HashSet<String> = options
        .exclude_tags
        .iter()
        .map(|t| super::super::tagdict::normalize_tag(t))
        .filter(|t| !t.is_empty())
        .collect();
    let contains: Vec<String> = options
        .exclude_contains
        .iter()
        .map(|t| super::super::tagdict::normalize_tag(t))
        .filter(|t| !t.is_empty())
        .collect();
    let exceptions: HashSet<String> = options
        .exclude_exceptions
        .iter()
        .map(|t| super::super::tagdict::normalize_tag(t))
        .filter(|t| !t.is_empty())
        .collect();
    let strip = Strip { keep_quality: options.keep_quality, exclude: &exclude, contains: &contains, exceptions: &exceptions };

    let sources: Vec<Source> = lines
        .iter()
        .filter_map(|l| to_source(l, dict, &strip, options.bindings.as_deref()))
        .collect();
    if sources.is_empty() {
        return RecombineRunResult {
            prompts: Vec::new(),
            stats: RecombineStats {
                corpus_lines: raw_count,
                dict_installed: dict.is_some(),
                ..Default::default()
            },
        };
    }

    let coverage = {
        let placed: usize = sources
            .iter()
            .map(|s| s.blocks.iter().filter(|(c, _)| **c != Component::Unclassified).map(|(_, v)| v.len()).sum::<usize>())
            .sum();
        let total: usize = sources.iter().map(|s| s.blocks.values().map(Vec::len).sum::<usize>()).sum();
        if total == 0 { 1.0 } else { placed as f32 / total as f32 }
    };

    let cooc = CoocIndex::build(&corpus_lines);
    // What this library dresses people in. Measured across the two available corpora, the raw
    // folder and the curated one agree on the favourite colour of 18 of 21 garments, and the
    // raw folder has ten times the sample — so the corpus being recombined is simply the
    // right source, and there is no second one to blend in.
    let colour_stats = if options.recolour.enabled {
        ColourStats::build(&corpus_lines)
    } else {
        ColourStats::default()
    };
    let source_keys: HashSet<&str> = sources.iter().map(|s| s.sorted.as_str()).collect();

    let vary: HashSet<Component> =
        options.vary.iter().filter_map(|id| Component::from_id(id)).collect();
    // The library's clothing by slot: the fills for `outfit_pieces`, and the outfits already
    // written, which the novelty of the results' outfits is measured against either way.
    let wardrobe = Wardrobe::build(
        sources.iter().map(|s| s.blocks.get(&Component::Clothing).map_or(&[][..], Vec::as_slice)),
        &cooc,
    );
    let pinned_block: Vec<PlacedTag> = if options.pinned_character.is_empty() {
        Vec::new()
    } else {
        decompose_line(&options.pinned_character.join(", "), dict)
            .placed()
            .filter(|p| !strip.drops_from_pin(p))
            .map(|p| respelled(p, dict).unwrap_or_else(|| p.clone()))
            .collect()
    };
    // In the order the user wrote it: the decomposition hands tags back grouped by component,
    // which put `glasses` after every hair and eye tag.
    let pinned_block = {
        let order: HashMap<String, usize> = options
            .pinned_character
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let n = super::super::tagdict::normalize_tag(t);
                let n = RESPELL.iter().find(|(wrong, _)| *wrong == n).map_or(n, |(_, right)| right.to_string());
                (n, i)
            })
            .collect();
        let mut block = pinned_block;
        block.sort_by_key(|p| order.get(&p.normalized).copied().unwrap_or(usize::MAX));
        block
    };
    let pinned_names: HashSet<String> =
        pinned_block.iter().map(|t| t.normalized.clone()).collect();
    let pin_wears_eyewear = pinned_block.iter().any(is_eyewear);
    // The pinned block is a given, so pairs inside it are not the recombiner's doing and are
    // left out of the contradiction count.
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
            // The pinned block owns the character slot, and the cast slot with it: a pin
            // saying `1girl` dropped into a scene that says `2girls` would otherwise produce
            // a prompt claiming both.
            if !pinned_block.is_empty()
                && matches!(component, Component::Character | Component::Cast)
            {
                // Every pinned tag goes in, whatever the lexicon files it under: the user's list
                // is the character. `glasses` is an accessory to the lexicon, and taking only the
                // pin's character-component tags dropped it from 205 of 300 prompts.
                let from_pin: Vec<&PlacedTag> = pinned_block
                    .iter()
                    .filter(|p| (p.assignment.component == Component::Cast) == (*component == Component::Cast))
                    .collect();
                // A pin with no cast tags leaves the source line's cast alone rather than
                // emptying it. One with a head count replaces the line's head count, and only
                // that: the line's `solo` is not a count, and losing it cost more than any other
                // tag in the screens (a prompt without it failed 62% against 15%).
                if *component == Component::Cast {
                    let pin_counts = from_pin.iter().any(|p| is_head_count(&p.normalized));
                    tags.extend(from_pin.into_iter().cloned());
                    for placed in base.blocks.get(component).into_iter().flatten() {
                        if !(pin_counts && is_head_count(&placed.normalized)) && !pinned_names.contains(&placed.normalized) {
                            tags.push(placed.clone());
                        }
                    }
                } else {
                    tags.extend(from_pin.into_iter().cloned());
                }
                continue;
            }
            if !pinned_block.is_empty()
                && options.replace_unclassified
                && *component == Component::Unclassified
            {
                // Where an unrecognised character name would otherwise survive the swap.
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
                // The scene came from someone else's line. What says who *that* girl was stays
                // behind: her eyewear, and the words naming her costume or her look.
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

        // A pinned block can duplicate a tag the base already had.
        let mut seen = HashSet::new();
        tags.retain(|t| seen.insert(t.normalized.clone()));

        // The swapped-in outfit as a template, its slots refilled from other lines. After the
        // swap, so the whole prompt is there to fit and to say which garment something acts on.
        // A pinned character's own clothing is her design and stays; a pin that wears an outfit
        // leaves the template alone.
        let mut outfit_edits = Vec::new();
        let pin_dressed = pinned_block.iter().any(|p| p.assignment.component == Component::Clothing);
        if options.outfit_pieces && vary.contains(&Component::Clothing) && !pin_dressed {
            let is_outfit = |t: &PlacedTag| t.assignment.component == Component::Clothing;
            let template: Vec<PlacedTag> = tags.iter().filter(|t| is_outfit(t)).cloned().collect();
            let context: Vec<PlacedTag> = tags.iter().filter(|t| !is_outfit(t)).cloned().collect();
            if let Some((outfit, edits)) = wardrobe.dress(&template, &context, &cooc, &mut rng) {
                let at = tags.iter().position(|t| is_outfit(t)).unwrap_or(tags.len());
                tags.retain(|t| !is_outfit(t));
                let at = at.min(tags.len());
                tags.splice(at..at, outfit);
                let mut seen = HashSet::new();
                tags.retain(|t| seen.insert(t.normalized.clone()));
                outfit_edits = edits;
            }
        }

        // Resolution first, then the cures that write a tag in (`solo`, a place) on what is left.
        let (tags, conflict_edits) = if options.conflicts_enabled {
            let (tags, mut edits) = conflicts::resolve(tags, &resolve_options);
            let (tags, added) = conflicts::supplement(tags, &resolve_options);
            edits.extend(added);
            (tags, edits)
        } else {
            (tags, Vec::new())
        };

        // The cap after the rules, so it counts only what they kept.
        let (tags, cap_edits) = cap_minor_tags(tags, options.minor_tag_cap, &pinned_names, &mut rng);

        // Colour last, and after resolution: the rules may remove a garment, and recolouring
        // one that is about to be dropped would put a choice in the trace that never
        // reached the output.
        let (tags, decolour_edits) = if options.decolour.enabled {
            colour::decolour(tags, &options.decolour, dict)
        } else {
            (tags, Vec::new())
        };
        let (tags, recolour_edits) = if options.recolour.enabled && options.decolour.enabled {
            colour::recolour(tags, &options.recolour, &colour_stats, dict, &mut rng)
        } else {
            (tags, Vec::new())
        };

        if tags.len() < 2 {
            continue;
        }

        let text = tags.iter().map(|t| t.tag.as_str()).collect::<Vec<_>>().join(", ");
        if !emitted.insert(text.clone()) {
            continue;
        }

        let worn: Vec<PlacedTag> =
            tags.iter().filter(|t| t.assignment.component == Component::Clothing).cloned().collect();
        if let Some(key) = wardrobe::outfit_key(&worn) {
            dressed += 1;
            if !wardrobe.is_known(&key) {
                new_outfits += 1;
            }
        }

        let normalized: Vec<String> = tags.iter().map(|t| t.normalized.clone()).collect();
        let mut key: Vec<&str> = normalized.iter().map(String::as_str).collect();
        key.sort_unstable();
        if source_keys.contains(key.join(",").as_str()) {
            copies += 1;
        }

        let ids = cooc.ids_of(&normalized);
        let coherence = cooc.coherence(&ids);
        let (contradictions, pin_unseen) =
            cooc.never_together_split(&ids, CONTRADICTION_MIN_DF, &pinned_ids);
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
                StageTrace { stage: "swap", edits: swap_edits },
                StageTrace { stage: "outfit", edits: outfit_edits },
                StageTrace { stage: "conflict", edits: conflict_edits },
                StageTrace { stage: "cap", edits: cap_edits },
                StageTrace { stage: "decolour", edits: decolour_edits },
                StageTrace { stage: "recolour", edits: recolour_edits },
            ],
        });
    }

    let n = prompts.len().max(1) as f32;
    RecombineRunResult {
        stats: RecombineStats {
            corpus_lines: raw_count,
            distinct_lines: sources.len(),
            duplicate_rate: (raw_count - sources.len().min(raw_count)) as f32
                / raw_count.max(1) as f32,
            coverage,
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

/// Mean contradictions over a set of already-written prompts.
///
/// Exposed so a harness can measure the corpus's own contradiction rate as the control on
/// the recombiner's. The count grows with the square of the prompt length, so a raw figure
/// is meaningless without one.
#[cfg(test)]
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

#[cfg(test)]
mod tests {
    use super::*;

    fn corpus() -> Vec<String> {
        vec![
            "1girl, solo, blonde hair, blue eyes, smile, white shirt, pleated skirt, classroom".into(),
            "1girl, solo, black hair, red eyes, covered eyes, blush, nun, church".into(),
            "1girl, solo, brown hair, green eyes, frown, black dress, gloves, night".into(),
            "1girl, solo, silver hair, purple eyes, grin, bikini, beach, day".into(),
            "1girl, solo, pink hair, yellow eyes, pout, hoodie, shorts, street".into(),
        ]
    }

    fn opts(count: u32) -> RecombineOptions {
        RecombineOptions {
            count,
            seed: 42,
            vary: Vec::new(),
            pinned_character: Vec::new(),
            pin_policy: PinPolicy::OccluderWins,
            independent_donors: false,
            outfit_pieces: false,
            conflicts_enabled: true,
            disabled_rules: Vec::new(),
            enabled_extra_rules: Vec::new(),
            dedupe_corpus: true,
            replace_unclassified: false,
            keep_quality: false,
            exclude_tags: Vec::new(),
            exclude_contains: Vec::new(),
            exclude_exceptions: Vec::new(),
            minor_tag_cap: 0,
            decolour: DecolourOptions::default(),
            recolour: RecolourOptions::default(),
            bindings: None,
        }
    }

    #[test]
    fn the_workflow_boosters_never_reach_the_output() {
        // Quality words and LoRA syntax ride along in a real prompt. Neither describes the
        // picture, and the workflow injects its own on the way to the sampler.
        let noisy = vec![
            "masterpiece, best quality, newest, <lora:Foo:0.8>,              1girl, solo, blonde hair, smile, white shirt, classroom"
                .to_string(),
        ];
        let result = recombine(noisy, opts(5), None);
        assert!(!result.prompts.is_empty());
        for prompt in &result.prompts {
            for booster in ["masterpiece", "best quality", "newest", "<lora:Foo:0.8>"] {
                assert!(!prompt.text.contains(booster), "{booster} survived: {}", prompt.text);
            }
            assert!(prompt.text.contains("blonde hair"), "the content must survive");
            assert!(prompt.text.contains("classroom"));
        }
    }

    #[test]
    fn an_emphasised_tag_is_excluded_by_its_plain_name() {
        // `(quasarcake)` is a style name at x1.1 emphasis — the parentheses are weight
        // syntax, not part of the tag. Nothing can tell it is an injection except the person
        // whose workflow glues it on, so it goes in the exclusion list like any other; the
        // point is that they need not guess how it was punctuated.
        let lines = vec!["(quasarcake), 1girl, solo, blonde hair, classroom".to_string()];
        assert!(recombine(lines.clone(), opts(5), None).prompts[0].text.contains("quasarcake"));

        for spelling in ["quasarcake", "(quasarcake)", "((quasarcake))"] {
            let stripped = recombine(
                lines.clone(),
                RecombineOptions { exclude_tags: vec![spelling.into()], ..opts(5) },
                None,
            );
            assert!(
                !stripped.prompts[0].text.contains("quasarcake"),
                "listing `{spelling}` did not reach it: {}",
                stripped.prompts[0].text
            );
        }
    }

    #[test]
    fn an_excluded_tag_is_gone_even_though_it_is_ordinary_content() {
        // `simple background` is a real compositional choice in general and a fixed injection
        // in some workflows, so only the user can say which it is here.
        // No place beside it: `setting.backdrop` would take a plain backdrop out of a classroom.
        let lines = vec!["1girl, solo, blonde hair, simple background, smile".to_string()];
        let kept = recombine(lines.clone(), opts(5), None);
        assert!(kept.prompts[0].text.contains("simple background"));

        let stripped = recombine(
            lines,
            RecombineOptions { exclude_tags: vec!["simple background".into()], ..opts(5) },
            None,
        );
        assert!(!stripped.prompts[0].text.contains("simple background"));
        assert!(stripped.prompts[0].text.contains("smile"));
    }

    #[test]
    fn keeping_quality_is_available_for_whoever_wants_it() {
        let noisy = vec!["masterpiece, 1girl, solo, blonde hair, classroom".to_string()];
        let result = recombine(
            noisy,
            RecombineOptions { keep_quality: true, ..opts(5) },
            None,
        );
        assert!(result.prompts[0].text.contains("masterpiece"));
    }

    #[test]
    fn varying_nothing_reproduces_the_corpus() {
        // The identity case: with nothing varying and the rules off, every result is a
        // verbatim corpus line.
        let result = recombine(
            corpus(),
            RecombineOptions { conflicts_enabled: false, ..opts(20) },
            None,
        );
        assert!(!result.prompts.is_empty());
        assert_eq!(result.stats.novelty, 0.0, "nothing varied, so nothing is new");
    }

    #[test]
    fn the_rules_fix_a_corpus_line_that_contradicts_itself() {
        // Line 2 of the corpus carries `covered eyes` *and* `red eyes` — real prompts do
        // this, which is why resolution runs even when nothing is swapped.
        let result = recombine(corpus(), opts(20), None);
        let fixed: Vec<&RecombinedPrompt> = result
            .prompts
            .iter()
            .filter(|p| p.text.split(", ").any(|t| t == "covered eyes"))
            .collect();
        assert!(!fixed.is_empty(), "the conflicting line should still be reachable");
        for prompt in fixed {
            // Whole tags, not substrings: "covered eyes" contains "red eyes".
            let tags: Vec<&str> = prompt.text.split(", ").collect();
            assert!(!tags.contains(&"red eyes"), "{}", prompt.text);
            assert!(
                prompt.stages.iter().any(|s| s.stage == "conflict" && !s.edits.is_empty()),
                "the fix must show up in the trace"
            );
        }
        // Everything else came through untouched, so novelty stays near zero.
        assert!(result.stats.novelty < 0.5);
    }

    #[test]
    fn varying_one_component_leaves_the_others_alone() {
        let result = recombine(
            corpus(),
            RecombineOptions { vary: vec!["character".into()], ..opts(20) },
            None,
        );
        assert!(!result.prompts.is_empty());
        for prompt in &result.prompts {
            // Each result still has exactly one scene, drawn intact from its base line.
            let scenes = ["classroom", "church", "night", "beach", "street"]
                .iter()
                .filter(|s| prompt.text.contains(**s))
                .count();
            assert!(scenes <= 1, "the scene should not have been mixed: {}", prompt.text);
        }
    }

    #[test]
    fn a_swapped_character_has_its_conflicts_resolved() {
        // `covered eyes` lives on line 2 and travels with that character block. Wherever it
        // lands, no eye colour may come with it.
        let result = recombine(
            corpus(),
            RecombineOptions { vary: vec!["character".into(), "expression".into()], ..opts(60) },
            None,
        );
        let mut seen_occluded = false;
        for prompt in &result.prompts {
            let tags: Vec<&str> = prompt.text.split(", ").collect();
            if !tags.contains(&"covered eyes") {
                continue;
            }
            seen_occluded = true;
            let coloured_eyes = tags
                .iter()
                .filter(|t| {
                    crate::wildcard::facets::split_colour(t).is_some_and(|(_, h)| h == "eyes")
                })
                .collect::<Vec<_>>();
            assert!(
                coloured_eyes.is_empty(),
                "eye colour survived an occluder: {:?} in {}",
                coloured_eyes,
                prompt.text
            );
        }
        assert!(seen_occluded, "the occluder never appeared, so nothing was tested");
    }

    #[test]
    fn a_pinned_cast_replaces_the_source_lines_cast() {
        // Pinning `1girl` into a scene tagged `2girls` must not claim both.
        let mut corpus = corpus();
        corpus.push("2girls, multiple girls, red hair, kissing, bedroom".into());
        let result = recombine(
            corpus,
            RecombineOptions {
                vary: vec!["concept".into()],
                pinned_character: vec!["1girl".into(), "black hair".into()],
                ..opts(30)
            },
            None,
        );
        assert!(!result.prompts.is_empty());
        for prompt in &result.prompts {
            let tags: Vec<&str> = prompt.text.split(", ").collect();
            assert!(tags.contains(&"1girl"), "{}", prompt.text);
            assert!(!tags.contains(&"2girls"), "{}", prompt.text);
        }
    }

    #[test]
    fn a_pin_can_clear_the_names_the_dictionary_never_learned() {
        // `nun` is unclassified here, standing in for a character name too new for the
        // dictionary. By default it survives; `replace_unclassified` removes it.
        let pinned = vec!["1girl".to_string(), "black hair".to_string()];
        let kept = recombine(
            corpus(),
            RecombineOptions { pinned_character: pinned.clone(), ..opts(30) },
            None,
        );
        assert!(kept.prompts.iter().any(|p| p.text.contains("nun")));

        let cleared = recombine(
            corpus(),
            RecombineOptions {
                pinned_character: pinned,
                replace_unclassified: true,
                ..opts(30)
            },
            None,
        );
        assert!(cleared.prompts.iter().all(|p| !p.text.contains("nun")));
    }

    #[test]
    fn a_pinned_character_leads_every_prompt() {
        let pinned = vec![
            "1girl".to_string(),
            "black hair".to_string(),
            "red eyes".to_string(),
            "absurdly long hair".to_string(),
        ];
        let result = recombine(
            corpus(),
            RecombineOptions {
                vary: vec!["concept".into(), "clothing".into()],
                pinned_character: pinned,
                ..opts(20)
            },
            None,
        );
        assert!(!result.prompts.is_empty());
        for prompt in &result.prompts {
            assert!(prompt.text.contains("black hair"), "{}", prompt.text);
            assert!(prompt.text.contains("absurdly long hair"), "{}", prompt.text);
            // The base line's own hair colour must not have survived beside it.
            for other in ["blonde hair", "brown hair", "silver hair", "pink hair"] {
                assert!(!prompt.text.contains(other), "{} in {}", other, prompt.text);
            }
        }
    }

    #[test]
    fn the_same_seed_gives_the_same_batch() {
        let a = recombine(corpus(), RecombineOptions { vary: vec!["character".into()], ..opts(15) }, None);
        let b = recombine(corpus(), RecombineOptions { vary: vec!["character".into()], ..opts(15) }, None);
        let c = recombine(
            corpus(),
            RecombineOptions { seed: 7, vary: vec!["character".into()], ..opts(15) },
            None,
        );
        let texts = |r: &RecombineRunResult| r.prompts.iter().map(|p| p.text.clone()).collect::<Vec<_>>();
        assert_eq!(texts(&a), texts(&b));
        assert_ne!(texts(&a), texts(&c));
    }

    #[test]
    fn output_is_bounded_and_free_of_duplicates() {
        let result = recombine(
            corpus(),
            RecombineOptions { vary: vec!["character".into()], ..opts(500) },
            None,
        );
        assert!(result.prompts.len() <= 500);
        let texts: HashSet<&str> = result.prompts.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(texts.len(), result.prompts.len());
    }

    #[test]
    fn one_donor_keeps_a_swapped_outfit_together() {
        // Clothing and accessory both vary. With a single donor they come from one line, so
        // `black dress` never arrives with another line's `bikini`.
        let result = recombine(
            corpus(),
            RecombineOptions {
                vary: vec!["clothing".into(), "accessory".into()],
                ..opts(40)
            },
            None,
        );
        for prompt in &result.prompts {
            let garments = ["white shirt", "black dress", "bikini", "hoodie"]
                .iter()
                .filter(|g| prompt.text.contains(**g))
                .count();
            assert!(garments <= 1, "two outfits at once: {}", prompt.text);
        }
    }

    #[test]
    fn outfit_pieces_dress_one_figure_in_outfits_the_corpus_never_wrote() {
        let lines: Vec<String> = vec![
            "1girl, solo, white shirt, pleated skirt, black thighhighs, classroom",
            "1girl, solo, hoodie, crop top, denim shorts, white socks, street",
            "1girl, solo, blue shirt, jeans, sneakers, park",
            "1girl, solo, t-shirt, red skirt, loafers, school",
            "1girl, solo, sweater, black pants, boots, snow",
            "1girl, solo, black dress, sleeveless, high heels, night",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let run = |pieces: bool| {
            recombine(
                lines.clone(),
                RecombineOptions { vary: vec!["clothing".into()], outfit_pieces: pieces, ..opts(40) },
                None,
            )
        };
        let whole = run(false);
        let pieces = run(true);
        assert_eq!(whole.stats.novel_outfits, 0.0, "a whole swap only hands back written outfits");
        assert!(pieces.stats.novel_outfits > 0.3, "novel outfits {}", pieces.stats.novel_outfits);
        for prompt in &pieces.prompts {
            let tags: Vec<&str> = prompt.text.split(", ").collect();
            assert!(super::super::outfits::split(&tags).len() <= 1, "two outfits: {}", prompt.text);
            let bottoms = ["skirt", "shorts", "jeans", "pants"].iter().filter(|b| tags.iter().any(|t| t.ends_with(**b))).count();
            assert!(bottoms <= 1, "two bottoms: {}", prompt.text);
        }
    }

    #[test]
    fn the_trace_explains_every_change() {
        let result = recombine(
            corpus(),
            RecombineOptions { vary: vec!["character".into()], ..opts(10) },
            None,
        );
        for prompt in &result.prompts {
            let stages: Vec<&str> = prompt.stages.iter().map(|s| s.stage).collect();
            assert_eq!(stages, vec!["swap", "outfit", "conflict", "cap", "decolour", "recolour"]);
            for edit in prompt.stages.iter().flat_map(|s| &s.edits) {
                assert!(!edit.reason.is_empty(), "an edit with no explanation");
                assert!(matches!(edit.op, "add" | "drop" | "replace" | "keep"));
            }
        }
    }

    #[test]
    fn stats_describe_the_batch_that_was_returned() {
        let result = recombine(
            corpus(),
            RecombineOptions { vary: vec!["character".into()], ..opts(20) },
            None,
        );
        let stats = &result.stats;
        assert_eq!(stats.corpus_lines, 5);
        assert_eq!(stats.distinct_lines, 5);
        assert!(stats.avg_tags > 0.0);
        assert!((0.0..=1.0).contains(&stats.novelty));
        assert!((0.0..=1.0).contains(&stats.coverage));
        assert!(!stats.dict_installed);
    }

    #[test]
    fn an_empty_corpus_returns_nothing_rather_than_panicking() {
        let result = recombine(Vec::new(), opts(10), None);
        assert!(result.prompts.is_empty());
        assert_eq!(result.stats.corpus_lines, 0);
    }

    /// Scenes worn by other characters: eyewear, an ornament, costume words, a shut-eye scene.
    fn scenes() -> Vec<String> {
        vec![
            "1girl, solo, blonde hair, blue eyes, round eyewear, smile, white shirt, classroom".into(),
            "1girl, solo, pink hair, red eyes, hairclip, adjusting eyewear, grin, hoodie, street".into(),
            "1girl, solo, silver hair, purple eyes, alternate costume, maid, closed eyes, kitchen".into(),
            "1girl, solo, brown hair, green eyes, sunglasses, bikini, beach, day".into(),
            "1girl, solo, red hair, yellow eyes, hatsune miku (cosplay), pout, black dress, night".into(),
        ]
    }

    #[test]
    fn a_pinned_character_arrives_whole_and_the_scene_keeps_nothing_of_whoever_wore_it() {
        let pinned: Vec<String> = ["1girl", "black hair", "black eyes", "empty eyes", "long hair", "blunt bangs",
                                   "glasses", "large breasts", "bags under eyes", "ringed eyes"]
            .iter().map(|t| t.to_string()).collect();
        let result = recombine(
            scenes(),
            RecombineOptions { pinned_character: pinned, vary: vec!["concept".into()], conflicts_enabled: false, ..opts(40) },
            None,
        );
        assert!(!result.prompts.is_empty());
        for p in &result.prompts {
            let tags: Vec<&str> = p.text.split(", ").collect();
            // Every pinned tag, the accessory among them, and in the pin's order right after the cast.
            assert!(p.text.starts_with("1girl, solo, black hair, black eyes, empty eyes, long hair, blunt bangs, glasses"), "{}", p.text);
            for foreign in ["round eyewear", "sunglasses", "alternate costume", "hatsune miku (cosplay)"] {
                assert!(!tags.contains(&foreign), "{foreign} in {}", p.text);
            }
        }
        // An ornament nobody binds is the scene's, and stays with it.
        assert!(result.prompts.iter().any(|p| p.text.contains("hairclip")));
        // The trace says why a scene tag was left behind.
        assert!(result.prompts.iter().any(|p| p.stages[0].edits.iter().any(|e| e.rule_id == "pin")));
    }

    #[test]
    fn a_pin_without_eyewear_takes_no_handling_of_eyewear_either() {
        let pinned = vec!["1girl".to_string(), "black hair".to_string(), "red eyes".to_string()];
        let result = recombine(scenes(), RecombineOptions { pinned_character: pinned, ..opts(40) }, None);
        for p in &result.prompts {
            assert!(!p.text.contains("eyewear") && !p.text.contains("glasses"), "{}", p.text);
        }
    }

    #[test]
    fn a_bound_ornament_goes_with_its_character_and_an_unbound_one_stays_with_the_scene() {
        let table = Bindings::parse(r#"{"characters": [
            {"name": "pink", "match": ["pink hair", "red eyes"], "bound": ["hairclip"]}
        ]}"#).unwrap();
        let corpus: Vec<String> = vec![
            "1girl, solo, pink hair, red eyes, hairclip, grin, hoodie, street".into(),
            "1girl, solo, blonde hair, blue eyes, hair ribbon, smile, white shirt, classroom".into(),
        ];
        let result = recombine(
            corpus,
            RecombineOptions { vary: vec!["character".into()], bindings: Some(std::sync::Arc::new(table)), ..opts(20) },
            None,
        );
        assert!(!result.prompts.is_empty());
        for p in &result.prompts {
            // The pink-haired girl's clip is hers: wherever she goes it goes, and no one else wears it.
            assert_eq!(p.text.contains("pink hair"), p.text.contains("hairclip"), "{}", p.text);
            // The ribbon belongs to the classroom scene, not to the blonde girl.
            assert_eq!(p.text.contains("classroom"), p.text.contains("hair ribbon"), "{}", p.text);
        }
    }

    #[test]
    fn unwanted_words_match_whole_words_and_never_touch_the_pin() {
        assert!(has_phrase("request inset", "inset") && has_phrase("inset border", "inset"));
        assert!(has_phrase("english text", "text") && !has_phrase("textured blazer", "text"));
        assert!(has_phrase("fat", "fat") && !has_phrase("artoria pendragon (fate)", "fat"));
        assert!(has_phrase("art program in frame", "program"));
        assert!(has_phrase("{a|b}", "|") && !has_phrase("anything", ""));
        let corpus: Vec<String> = vec![
            "1girl, solo, blonde hair, request inset, english text, textured blazer, smile, classroom".into(),
            "1girl, solo, pink hair, chibi inset, makeup, lipstick, grin, hoodie, street".into(),
        ];
        let result = recombine(
            corpus,
            RecombineOptions {
                exclude_contains: vec!["inset".into(), "text".into(), "makeup".into(), "lipstick".into()],
                exclude_exceptions: vec!["chibi inset".into()],
                pinned_character: vec!["1girl".into(), "black hair".into(), "lipstick".into()],
                vary: vec!["concept".into()],
                ..opts(20)
            },
            None,
        );
        assert!(!result.prompts.is_empty());
        for p in &result.prompts {
            for gone in ["request inset", "english text", "makeup"] {
                assert!(!p.text.contains(gone), "{gone} in {}", p.text);
            }
            // A word that is not the phrase stays; an exception stays; the pin's own word stays.
            assert!(p.text.contains("lipstick"), "{}", p.text);
        }
        assert!(result.prompts.iter().any(|p| p.text.contains("textured blazer")));
        assert!(result.prompts.iter().any(|p| p.text.contains("chibi inset")));
    }

    #[test]
    fn the_minor_tag_cap_thins_detail_and_never_the_pin() {
        let line = "1girl, solo, smile, blush, earrings, choker, hat, bracelet, necklace, navel, \
                    closed eyes, mouth mask, white shirt, classroom";
        let minor = ["smile", "blush", "earrings", "choker", "hat", "bracelet", "necklace", "navel"];
        let off = recombine(vec![line.into()], opts(1), None).prompts[0].text.clone();
        assert!(minor.iter().all(|t| off.contains(t)), "off by default: {off}");
        let pinned = RecombineOptions { minor_tag_cap: 3, pinned_character: vec!["1girl".into(), "black hair".into(), "choker".into()], ..opts(1) };
        let p = recombine(vec![line.into()], pinned, None).prompts.remove(0);
        let left: Vec<&str> = minor.iter().copied().filter(|t| p.text.split(", ").any(|x| x == *t)).collect();
        // The pin's choker is not counted and stays; three others are left.
        assert!(p.text.contains("choker"), "{}", p.text);
        assert_eq!(left.iter().filter(|t| **t != "choker").count(), 3, "{}", p.text);
        // Eyes and what covers them are not detail to thin.
        assert!(p.text.contains("closed eyes") && p.text.contains("mouth mask") && p.text.contains("white shirt"), "{}", p.text);
        let cap = p.stages.iter().find(|s| s.stage == "cap").unwrap();
        // Seven counted (the pinned choker is not), three kept.
        assert_eq!(cap.edits.len(), 4, "{:?}", cap.edits);
    }

    #[test]
    fn a_girl_alone_is_written_solo_and_a_known_misspelling_is_put_right() {
        let lines = vec!["1girl, vary long hair, smile, white shirt, classroom".to_string()];
        let text = recombine(lines.clone(), opts(3), None).prompts[0].text.clone();
        assert!(text.starts_with("1girl, solo, "), "{text}");
        assert!(text.contains("very long hair") && !text.contains("vary"), "{text}");
        // The pin is the user's own text, and gets the same.
        let pinned = RecombineOptions {
            pinned_character: vec!["1girl".into(), "black hair".into(), "vary long hair".into()],
            ..opts(3)
        };
        let text = recombine(lines.clone(), pinned, None).prompts[0].text.clone();
        assert!(text.starts_with("1girl, solo, black hair, very long hair"), "{text}");
        // With the rules off nothing is written in.
        let raw = recombine(lines, RecombineOptions { conflicts_enabled: false, ..opts(3) }, None);
        assert!(!raw.prompts[0].text.contains("solo"), "{}", raw.prompts[0].text);
    }
}
