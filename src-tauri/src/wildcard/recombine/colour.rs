//! Taking the colour out of an outfit, and putting a different one back.
//!
//! ## Why strip at all
//!
//! A proven prompt hardcodes its outfit — `diagonal-striped bow, white shirt, yellow bowtie`.
//! That is stable and it is also the end of the randomness: every image wears the same
//! clothes. Removing the colour hands the choice back to the model, which picks something
//! plausible for the garment on its own.
//!
//! ## Strip, or delete?
//!
//! `white shirt` → `shirt` is right; `white background` → `background` is not, because a bare
//! `background` asks for nothing. Two tests decide, and the *list* does the real work:
//!
//! 1. The head must not be in [`palette::BARE_FORBIDDEN`] — the non-garment half of
//!    `facets::COLOURED`, where the bare word is meaningless however common it is.
//! 2. The dictionary must know the bare word with a reasonable post count, which only catches
//!    long-tail junk. Do not oversell this one: `background` has an enormous count and is
//!    still wrong bare.
//!
//! ## Putting colour back
//!
//! Pure randomness looks bad, so there are two sources and they mix:
//!
//! - **Donor** — copy the palette of a real outfit from the corpus, matched by which garments
//!   it has. Safest, and it inherits the user's taste for free.
//! - **Scheme** — build one on the colour wheel from the garment roles, weighted towards
//!   `neutral + accent` because that is what the corpus overwhelmingly wears.
//!
//! Whichever produced it, **every emitted tag is validated**: the pair must exist in
//! `facets`, and the dictionary must know it above a post-count floor. When nothing
//! validates, the head is left bare. A decoloured tag is a working output; an invented tag is
//! not.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;

use super::super::facets;
use super::super::tagdict::{normalize_tag, TagCategory, TagDict};
use super::super::utils::{split_prompt_tags, Rng};
use super::conflicts::Edit;
use super::decompose::PlacedTag;
use super::lexicon::Component;
use super::palette::{self, Modifier, Role, Scheme};

fn default_true() -> bool {
    true
}

fn default_bare_min() -> u32 {
    5_000
}

fn default_tag_min() -> u32 {
    500
}

fn default_corpus_weight() -> f32 {
    0.5
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecolourOptions {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub strip_patterns: bool,
    /// Off: a leather jacket is a different garment, not a jacket in leather colour.
    #[serde(default)]
    pub strip_materials: bool,
    /// Which components to strip. Empty means clothing and accessories.
    #[serde(default)]
    pub components: Vec<String>,
    #[serde(default = "default_bare_min")]
    pub bare_head_min_count: u32,
}

impl Default for DecolourOptions {
    fn default() -> Self {
        DecolourOptions {
            enabled: false,
            strip_patterns: true,
            strip_materials: false,
            components: Vec::new(),
            bare_head_min_count: default_bare_min(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecolourOptions {
    #[serde(default)]
    pub enabled: bool,
    /// 1.0 = always copy a real outfit's palette, 0.0 = always build one on the wheel.
    #[serde(default = "default_corpus_weight")]
    pub donor_ratio: f32,
    /// How much the user's own corpus outweighs the scheme when picking among valid colours.
    #[serde(default = "default_corpus_weight")]
    pub corpus_weight: f32,
    /// A `<colour> <head>` tag needs at least this many danbooru posts to be emitted.
    #[serde(default = "default_tag_min")]
    pub min_tag_count: u32,
}

impl Default for RecolourOptions {
    fn default() -> Self {
        RecolourOptions {
            enabled: false,
            donor_ratio: default_corpus_weight(),
            corpus_weight: default_corpus_weight(),
            min_tag_count: default_tag_min(),
        }
    }
}

/// Which colours the user's own corpus puts on which garment.
///
/// Falls out of running the decolourer over the whole corpus, so it costs one extra pass and
/// encodes the user's taste and danbooru validity at the same time: a colour that appears
/// here appeared on a real image the user generated.
#[derive(Debug, Default)]
pub struct ColourStats {
    by_head: HashMap<String, HashMap<String, u32>>,
    /// Every corpus outfit as head → colour, for the donor path.
    outfits: Vec<HashMap<String, String>>,
}

impl ColourStats {
    pub fn build(corpus_lines: &[String]) -> Self {
        let mut by_head: HashMap<String, HashMap<String, u32>> = HashMap::new();
        let mut outfits = Vec::new();
        for line in corpus_lines {
            let mut outfit: HashMap<String, String> = HashMap::new();
            for tag in split_prompt_tags(line) {
                let normalized = normalize_tag(&tag);
                let Some((colour, head)) = facets::split_colour(&normalized) else { continue };
                if !facets::is_hue_word(colour) || palette::role_of(head).is_none() {
                    continue;
                }
                *by_head
                    .entry(head.to_string())
                    .or_default()
                    .entry(colour.to_string())
                    .or_default() += 1;
                outfit.insert(head.to_string(), colour.to_string());
            }
            if outfit.len() >= 2 {
                outfits.push(outfit);
            }
        }
        ColourStats { by_head, outfits }
    }

    /// P(colour | head) in this corpus. Zero when the head was never coloured.
    pub fn probability(&self, head: &str, colour: &str) -> f32 {
        let Some(counts) = self.by_head.get(head) else { return 0.0 };
        let total: u32 = counts.values().sum();
        if total == 0 {
            return 0.0;
        }
        counts.get(colour).copied().unwrap_or(0) as f32 / total as f32
    }

    /// The colour this corpus puts on this garment most often.
    pub fn favourite(&self, head: &str) -> Option<&str> {
        self.by_head
            .get(head)?
            .iter()
            .max_by_key(|(colour, count)| (**count, std::cmp::Reverse(colour.as_str())))
            .map(|(colour, _)| colour.as_str())
    }

    /// Heads seen, most coloured first — what the harness prints.
    #[cfg(test)]
    pub fn heads(&self) -> Vec<(&str, Vec<(&str, u32)>)> {
        let mut heads: Vec<(&str, Vec<(&str, u32)>)> = self
            .by_head
            .iter()
            .map(|(head, counts)| {
                let mut list: Vec<(&str, u32)> =
                    counts.iter().map(|(c, n)| (c.as_str(), *n)).collect();
                list.sort_by_key(|(c, n)| (std::cmp::Reverse(*n), *c));
                (head.as_str(), list)
            })
            .collect();
        heads.sort_by_key(|(head, list)| {
            (std::cmp::Reverse(list.iter().map(|(_, n)| *n).sum::<u32>()), *head)
        });
        heads
    }

    fn donor_for(&self, wanted: &HashSet<String>, rng: &mut Rng) -> Option<&HashMap<String, String>> {
        if self.outfits.is_empty() || wanted.is_empty() {
            return None;
        }
        // Overlap on *which garments*, not on the whole tag set: the point is to find an
        // outfit built from the same pieces, so its colour choices transfer.
        let mut best: Vec<&HashMap<String, String>> = Vec::new();
        let mut best_score = 0usize;
        for outfit in &self.outfits {
            let score = wanted.iter().filter(|h| outfit.contains_key(*h)).count();
            if score > best_score {
                best_score = score;
                best.clear();
                best.push(outfit);
            } else if score == best_score && score > 0 && best.len() < 64 {
                best.push(outfit);
            }
        }
        if best.is_empty() {
            return None;
        }
        let i = ((rng.next_f64() * best.len() as f64) as usize).min(best.len() - 1);
        Some(best[i])
    }
}

/// Whether `<colour> <head>` is a tag worth emitting.
fn is_valid(colour: &str, head: &str, dict: Option<&TagDict>, min_count: u32) -> bool {
    let tag = format!("{colour} {head}");
    // Structural: facets must recognise the pair, which is the only guarantee that the
    // *expression* is well formed.
    if facets::facet_of(&tag).is_none() {
        return false;
    }
    // Real: somebody has tagged it. With no dictionary this cannot be checked, and the
    // caller has already restricted itself to the donor path.
    match dict {
        Some(dict) => {
            let judgement = dict.classify(&tag);
            judgement.in_dict
                && judgement.count >= min_count
                && judgement.category == TagCategory::General
        }
        None => true,
    }
}

/// What happened to one tag, for the trace.
fn replaced(from: &str, to: &str, reason: String) -> Edit {
    Edit { op: "replace", tag: from.to_string(), to: Some(to.to_string()), rule_id: "colour", reason }
}

fn dropped(tag: &str, reason: String) -> Edit {
    Edit { op: "drop", tag: tag.to_string(), to: None, rule_id: "colour", reason }
}

/// Strip colour and pattern from the outfit.
///
/// Returns the surviving tags and a trace. Tags outside the targeted components, and tags
/// with no modifier to strip, are returned untouched.
pub fn decolour(
    tags: Vec<PlacedTag>,
    options: &DecolourOptions,
    dict: Option<&TagDict>,
) -> (Vec<PlacedTag>, Vec<Edit>) {
    let targets: HashSet<Component> = if options.components.is_empty() {
        [Component::Clothing, Component::Accessory].into_iter().collect()
    } else {
        options.components.iter().filter_map(|c| Component::from_id(c)).collect()
    };

    let mut out: Vec<PlacedTag> = Vec::with_capacity(tags.len());
    let mut edits = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for placed in tags {
        if !targets.contains(&placed.assignment.component) {
            if seen.insert(placed.normalized.clone()) {
                out.push(placed);
            }
            continue;
        }
        let Some((modifier, head, kind)) = palette::split_modifier(&placed.normalized) else {
            if seen.insert(placed.normalized.clone()) {
                out.push(placed);
            }
            continue;
        };
        let strip = match kind {
            Modifier::Colour => true,
            Modifier::Pattern => options.strip_patterns,
            Modifier::Material => options.strip_materials,
        };
        if !strip {
            if seen.insert(placed.normalized.clone()) {
                out.push(placed);
            }
            continue;
        }

        let head = head.to_string();
        let bare_ok = !palette::bare_is_forbidden(&head)
            && match dict {
                Some(dict) => {
                    let j = dict.classify(&head);
                    j.in_dict && j.count >= options.bare_head_min_count
                }
                // With no dictionary, trust the garment table instead: a head with a role is
                // a garment, and a bare garment is a real tag.
                None => palette::role_of(&head).is_some(),
            };

        if !bare_ok {
            edits.push(dropped(
                &placed.tag,
                format!("`{head}` alone would not describe anything, so the whole tag goes"),
            ));
            continue;
        }
        if !seen.insert(head.clone()) {
            // Two garments of the same kind collapse onto one bare head.
            edits.push(dropped(&placed.tag, format!("already have `{head}`")));
            continue;
        }
        edits.push(replaced(
            &placed.tag,
            &head,
            format!("`{modifier}` removed so the model can choose"),
        ));
        out.push(PlacedTag { tag: head.clone(), normalized: head, ..placed });
    }
    (out, edits)
}

/// The colour a scheme wants on a given role, as a hue angle. `None` asks for a neutral.
///
/// Legwear and underwear are neutral in every scheme but monochrome, because that is
/// overwhelmingly what the corpus wears: of 1,969 coloured `thighhighs` tags, 91% are black
/// or white, and `panties` is 78%. Giving legwear the dominant hue produced outfits like
/// `purple jacket, red pantyhose, pink thighhighs` — every tag valid, the whole thing wrong.
fn target_hue(scheme: Scheme, base: f32, role: Role) -> Option<f32> {
    if matches!(role, Role::Legwear | Role::Underlayer | Role::Glove)
        && scheme != Scheme::Monochrome
    {
        return None;
    }
    match (scheme, role) {
        // A neutral dominant, so only the accent gets a hue.
        (Scheme::NeutralAccent, Role::Accent) => Some(base),
        (Scheme::NeutralAccent, _) => None,
        (Scheme::Monochrome, _) => Some(base),
        (Scheme::Analogous, Role::Secondary) => Some(base + 30.0),
        (Scheme::Analogous, Role::Accent) => Some(base - 30.0),
        (Scheme::Analogous, _) => Some(base),
        (Scheme::Complementary, Role::Accent) => Some(base + 180.0),
        (Scheme::Complementary, _) => Some(base),
        (Scheme::Triadic, Role::Secondary) => Some(base + 120.0),
        (Scheme::Triadic, Role::Accent) => Some(base + 240.0),
        (Scheme::Triadic, _) => Some(base),
    }
}

/// Pick a colour for one garment, walking the fallback ladder until something validates.
///
/// Returns `None` only when nothing at all is valid, in which case the head stays bare —
/// which is a working prompt, unlike an invented tag.
fn choose_colour(
    head: &str,
    want: Option<f32>,
    stats: &ColourStats,
    options: &RecolourOptions,
    dict: Option<&TagDict>,
    rng: &mut Rng,
) -> Option<(String, &'static str)> {
    // 1. Walk out from the target hue. `teal` unavailable becomes cyan, then aqua, then blue.
    if let Some(target) = want {
        let candidates: Vec<(&'static str, f32)> = palette::nearest_hues(target)
            .into_iter()
            .filter(|s| palette::hue_distance(s.hue, target) <= 90.0)
            .filter(|s| is_valid(s.word, head, dict, options.min_tag_count))
            .map(|s| {
                let proximity = 1.0 - palette::hue_distance(s.hue, target) / 90.0;
                let corpus = stats.probability(head, s.word);
                let alpha = options.corpus_weight.clamp(0.0, 1.0);
                (s.word, alpha * corpus + (1.0 - alpha) * proximity + 1e-4)
            })
            .collect();
        if let Some(word) = pick_weighted(rng, &candidates) {
            return Some((word.to_string(), "scheme"));
        }
    }

    // 2. Neutrals, which almost always have a tag.
    let neutrals: Vec<(&'static str, f32)> = palette::neutrals()
        .into_iter()
        .filter(|s| is_valid(s.word, head, dict, options.min_tag_count))
        .map(|s| (s.word, stats.probability(head, s.word) + 0.1))
        .collect();
    if let Some(word) = pick_weighted(rng, &neutrals) {
        return Some((word.to_string(), "neutral"));
    }

    // 3. Whatever this corpus actually puts on this garment.
    if let Some(favourite) = stats.favourite(head) {
        if is_valid(favourite, head, dict, options.min_tag_count) {
            return Some((favourite.to_string(), "corpus"));
        }
    }

    // 4. Leave it bare. Never invent.
    None
}

fn pick_weighted<'a>(rng: &mut Rng, weighted: &[(&'a str, f32)]) -> Option<&'a str> {
    let total: f32 = weighted.iter().map(|(_, w)| w.max(0.0)).sum();
    if total <= 0.0 {
        return None;
    }
    let mut point = rng.next_f64() as f32 * total;
    for (word, weight) in weighted {
        point -= weight.max(0.0);
        if point <= 0.0 {
            return Some(word);
        }
    }
    weighted.last().map(|(word, _)| *word)
}

/// Put colour back onto the bare garment heads of one prompt.
pub fn recolour(
    tags: Vec<PlacedTag>,
    options: &RecolourOptions,
    stats: &ColourStats,
    dict: Option<&TagDict>,
    rng: &mut Rng,
) -> (Vec<PlacedTag>, Vec<Edit>) {
    let bare: HashSet<String> = tags
        .iter()
        .filter(|t| palette::role_of(&t.normalized).is_some())
        .map(|t| t.normalized.clone())
        .collect();
    if bare.is_empty() {
        return (tags, Vec::new());
    }

    // One decision per prompt, so the whole outfit shares a palette rather than each garment
    // choosing alone — independent draws per garment is exactly the incoherence this exists
    // to avoid.
    let use_donor = (rng.next_f64() as f32) < options.donor_ratio.clamp(0.0, 1.0);
    let donor = if use_donor { stats.donor_for(&bare, rng) } else { None };

    let schemes: Vec<(&'static str, f32)> =
        Scheme::ALL.iter().map(|s| (s.id(), s.weight() as f32)).collect();
    let scheme = pick_weighted(rng, &schemes)
        .and_then(|id| Scheme::ALL.iter().find(|s| s.id() == id).copied())
        .unwrap_or(Scheme::NeutralAccent);
    let hues: Vec<&palette::Swatch> = palette::nearest_hues(0.0);
    let base = hues[((rng.next_f64() * hues.len() as f64) as usize).min(hues.len() - 1)].hue;

    // One colour per *role*, not per garment. Two accents on one outfit are a bow and a
    // bowtie, and drawing them separately gave `green bow` beside `aqua bowtie` — each valid,
    // together incoherent. The cache is only a preference: a colour the dictionary has no tag
    // for on this particular garment still falls through to the ladder.
    let mut by_role: HashMap<Role, String> = HashMap::new();

    let mut out = Vec::with_capacity(tags.len());
    let mut edits = Vec::new();
    for placed in tags {
        let Some(role) = palette::role_of(&placed.normalized) else {
            out.push(placed);
            continue;
        };
        let head = placed.normalized.clone();

        // The donor speaks first, and only for garments it actually has.
        let from_donor = donor
            .and_then(|d| d.get(&head))
            .filter(|colour| is_valid(colour, &head, dict, options.min_tag_count))
            .cloned();

        let from_role = by_role
            .get(&role)
            .filter(|colour| is_valid(colour, &head, dict, options.min_tag_count))
            .cloned();

        // When the role already has a colour this garment has no tag for, the ladder walks out
        // from *that* colour rather than from the scheme. They differ when the colour came from
        // a donor, and walking from the scheme then put an unrelated hue beside it — the
        // `green bow, aqua bowtie` the role cache exists to prevent. A role the scheme keeps
        // neutral stays neutral.
        let want = target_hue(scheme, base, role).map(|scheme_hue| {
            by_role
                .get(&role)
                .and_then(|colour| palette::swatch(colour))
                .filter(|s| !s.neutral)
                .map_or(scheme_hue, |s| s.hue)
        });
        let chosen = match (from_donor, from_role) {
            (Some(colour), _) => Some((colour, "donor")),
            (None, Some(colour)) => Some((colour, "role")),
            (None, None) => choose_colour(&head, want, stats, options, dict, rng),
        };
        if let Some((colour, _)) = &chosen {
            by_role.entry(role).or_insert_with(|| colour.clone());
        }

        match chosen {
            Some((colour, source)) => {
                let tag = format!("{colour} {head}");
                edits.push(replaced(
                    &head,
                    &tag,
                    match source {
                        "donor" => "copied from a real outfit in your library".to_string(),
                        "scheme" => format!("{} palette", scheme.id()),
                        "role" => "matched to the rest of the outfit".to_string(),
                        "neutral" => "neutral, as this corpus almost always wears here".to_string(),
                        _ => "the colour your library puts on this most often".to_string(),
                    },
                ));
                out.push(PlacedTag { tag: tag.clone(), normalized: tag, ..placed });
            }
            None => {
                // Left bare on purpose, and said out loud.
                edits.push(Edit {
                    op: "keep",
                    tag: head,
                    to: None,
                    rule_id: "colour",
                    reason: "no colour the dictionary knows for this garment — left bare"
                        .to_string(),
                });
                out.push(placed);
            }
        }
    }
    (out, edits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::decompose::decompose_line;

    fn placed(line: &str) -> Vec<PlacedTag> {
        decompose_line(line, None).placed().cloned().collect()
    }

    fn tags_of(v: &[PlacedTag]) -> Vec<String> {
        v.iter().map(|t| t.normalized.clone()).collect()
    }

    fn opts() -> DecolourOptions {
        DecolourOptions { enabled: true, ..Default::default() }
    }

    #[test]
    fn colour_comes_off_the_outfit_and_nothing_else() {
        let (kept, _) = decolour(
            placed("1girl, blonde hair, blue eyes, white shirt, black thighhighs, red bowtie, classroom"),
            &opts(),
            None,
        );
        let tags = tags_of(&kept);
        assert!(tags.contains(&"shirt".to_string()));
        assert!(tags.contains(&"thighhighs".to_string()));
        assert!(tags.contains(&"bowtie".to_string()) || tags.contains(&"red bowtie".to_string()));
        // The character keeps its colours — those are identity, not wardrobe.
        assert!(tags.contains(&"blonde hair".to_string()));
        assert!(tags.contains(&"blue eyes".to_string()));
        assert!(tags.contains(&"classroom".to_string()));
    }

    #[test]
    fn white_background_is_deleted_not_stripped() {
        // Its component is `concept`, so it is out of scope entirely...
        let (kept, _) = decolour(placed("1girl, white background"), &opts(), None);
        assert!(tags_of(&kept).contains(&"white background".to_string()));

        // ...and even when named explicitly, a bare `background` is not a tag worth having.
        let options = DecolourOptions {
            components: vec!["concept".into()],
            ..opts()
        };
        let (kept, edits) = decolour(placed("1girl, white background"), &options, None);
        assert!(!tags_of(&kept).contains(&"background".to_string()));
        assert_eq!(edits[0].op, "drop");
    }

    #[test]
    fn patterns_strip_but_materials_are_kept() {
        let (kept, _) = decolour(
            placed("1girl, striped shirt, denim shorts, plaid skirt"),
            &opts(),
            None,
        );
        let tags = tags_of(&kept);
        assert!(tags.contains(&"shirt".to_string()));
        assert!(tags.contains(&"skirt".to_string()));
        // A leather or denim garment is a different garment, not a colour choice.
        assert!(tags.contains(&"denim shorts".to_string()));
    }

    #[test]
    fn two_garments_of_one_kind_collapse_onto_one() {
        let (kept, edits) = decolour(placed("1girl, white shirt, blue shirt"), &opts(), None);
        assert_eq!(tags_of(&kept).iter().filter(|t| *t == "shirt").count(), 1);
        assert!(edits.iter().any(|e| e.op == "drop"));
    }

    #[test]
    fn bare_head_survives_only_when_something_backs_it() {
        // No dictionary: the garment table decides, and `shirt` is a garment.
        let (kept, _) = decolour(placed("1girl, white shirt"), &opts(), None);
        assert!(tags_of(&kept).contains(&"shirt".to_string()));
    }

    #[test]
    fn every_recoloured_tag_is_one_facets_recognises() {
        let stats = ColourStats::build(&[
            "1girl, white shirt, black skirt, red bowtie".to_string(),
            "1girl, blue shirt, blue skirt, white bowtie".to_string(),
        ]);
        let mut rng = Rng(7);
        let (bare, _) = decolour(placed("1girl, white shirt, black skirt, black thighhighs"), &opts(), None);
        let (coloured, edits) = recolour(bare, &RecolourOptions { enabled: true, ..Default::default() }, &stats, None, &mut rng);

        let mut recoloured = 0;
        for tag in tags_of(&coloured) {
            if let Some((colour, head)) = facets::split_colour(&tag) {
                if palette::role_of(head).is_some() {
                    recoloured += 1;
                    assert!(facets::is_hue_word(colour) || facets::is_colour_word(colour), "{tag}");
                    assert!(facets::facet_of(&tag).is_some(), "{tag} is not a facet member");
                }
            }
        }
        assert!(recoloured > 0, "nothing was recoloured");
        assert!(edits.iter().all(|e| matches!(e.op, "replace" | "keep")));
    }

    #[test]
    fn one_colour_per_role_keeps_an_outfit_together() {
        // A bow and a bowtie are both accents, so they must not be drawn separately.
        let stats = ColourStats::default();
        for seed in 0..12 {
            let (kept, _) = recolour(
                placed("1girl, bow, bowtie, ribbon"),
                &RecolourOptions { enabled: true, donor_ratio: 0.0, ..Default::default() },
                &stats,
                None,
                &mut Rng(seed),
            );
            let accents: Vec<String> = tags_of(&kept)
                .iter()
                .filter_map(|t| facets::split_colour(t).map(|(c, _)| c.to_string()))
                .collect();
            assert!(!accents.is_empty());
            assert!(
                accents.windows(2).all(|w| w[0] == w[1]),
                "accents disagreed on seed {seed}: {accents:?}"
            );
        }
    }

    #[test]
    fn legwear_stays_neutral_unless_the_whole_outfit_is_one_hue() {
        // The corpus keeps 91% of thighhighs black or white. A scheme that put the dominant
        // hue on legwear produced `purple jacket, red pantyhose, pink thighhighs`.
        for role in [Role::Legwear, Role::Underlayer, Role::Glove] {
            for scheme in Scheme::ALL {
                let want = target_hue(*scheme, 200.0, role);
                if *scheme == Scheme::Monochrome {
                    assert!(want.is_some(), "monochrome should reach everything");
                } else {
                    assert!(want.is_none(), "{:?} gave {role:?} a hue", scheme.id());
                }
            }
        }
        // The dominant garment still gets one.
        assert!(target_hue(Scheme::Analogous, 200.0, Role::Dominant).is_some());
    }

    #[test]
    fn the_hue_walk_finds_a_neighbour_when_the_first_choice_is_invalid() {
        // A dictionary that only knows `blue thighhighs` forces the walk away from any other
        // target hue and onto the one real tag.
        let dict = TagDict::parse("blue_thighhighs,0,9000,\nthighhighs,0,90000,\n");
        let stats = ColourStats::default();
        let mut rng = Rng(1);
        let chosen = choose_colour(
            "thighhighs",
            Some(190.0), // cyan-ish; `blue` is the nearest thing that exists
            &stats,
            &RecolourOptions { enabled: true, min_tag_count: 100, ..Default::default() },
            Some(&dict),
            &mut rng,
        );
        assert_eq!(chosen.map(|(c, _)| c), Some("blue".to_string()));
    }

    #[test]
    fn nothing_valid_leaves_the_head_bare_rather_than_inventing() {
        // A dictionary that knows no coloured garment at all.
        let dict = TagDict::parse("thighhighs,0,90000,\n");
        let stats = ColourStats::default();
        let mut rng = Rng(1);
        assert_eq!(
            choose_colour("thighhighs", Some(0.0), &stats, &RecolourOptions::default(), Some(&dict), &mut rng),
            None
        );

        let (kept, edits) = recolour(
            placed("1girl, thighhighs"),
            &RecolourOptions { enabled: true, ..Default::default() },
            &stats,
            Some(&dict),
            &mut Rng(1),
        );
        assert!(tags_of(&kept).contains(&"thighhighs".to_string()));
        assert!(edits.iter().any(|e| e.op == "keep" && e.reason.contains("left bare")));
    }

    #[test]
    fn a_donor_hands_over_a_real_outfits_palette() {
        let stats = ColourStats::build(&[
            "1girl, purple shirt, purple skirt, purple thighhighs".to_string(),
        ]);
        let mut rng = Rng(3);
        let (kept, edits) = recolour(
            placed("1girl, shirt, skirt, thighhighs"),
            &RecolourOptions { enabled: true, donor_ratio: 1.0, ..Default::default() },
            &stats,
            None,
            &mut rng,
        );
        let tags = tags_of(&kept);
        assert!(tags.contains(&"purple shirt".to_string()), "{tags:?}");
        assert!(tags.contains(&"purple skirt".to_string()), "{tags:?}");
        assert!(edits.iter().any(|e| e.reason.contains("real outfit")));
    }

    #[test]
    fn a_role_colour_with_no_tag_on_this_garment_is_replaced_by_a_neighbour() {
        // The donor's bow is teal, and nobody tags a teal bowtie. The bowtie should come out
        // near teal, not wherever the drawn scheme happened to point.
        let dict = TagDict::parse(
            "teal_bow,0,9000,\nwhite_shirt,0,9000,\ncyan_bowtie,0,9000,\nblue_bowtie,0,9000,\n\
             red_bowtie,0,9000,\norange_bowtie,0,9000,\nyellow_bowtie,0,9000,\n",
        );
        let stats = ColourStats::build(&["1girl, teal bow, white shirt".to_string()]);
        let teal = palette::swatch("teal").expect("teal is on the wheel").hue;
        for seed in 0..24 {
            let (kept, _) = recolour(
                placed("1girl, bow, bowtie, shirt"),
                &RecolourOptions { enabled: true, donor_ratio: 1.0, min_tag_count: 100, ..Default::default() },
                &stats,
                Some(&dict),
                &mut Rng(seed),
            );
            let tags = tags_of(&kept);
            assert!(tags.contains(&"teal bow".to_string()), "seed {seed}: {tags:?}");
            let bowtie = tags
                .iter()
                .find_map(|t| facets::split_colour(t).filter(|(_, h)| *h == "bowtie").map(|(c, _)| c))
                .unwrap_or_else(|| panic!("seed {seed}: the bowtie was left bare: {tags:?}"));
            let hue = palette::swatch(bowtie).expect("a hue").hue;
            assert!(palette::hue_distance(hue, teal) <= 90.0, "seed {seed}: {bowtie} bowtie beside a teal bow");
        }
    }

    #[test]
    fn corpus_statistics_describe_what_the_library_wears() {
        let stats = ColourStats::build(&[
            "1girl, white shirt, black skirt".to_string(),
            "1girl, white shirt, blue skirt".to_string(),
            "1girl, black shirt, black skirt".to_string(),
        ]);
        assert_eq!(stats.favourite("shirt"), Some("white"));
        assert_eq!(stats.favourite("skirt"), Some("black"));
        assert!((stats.probability("shirt", "white") - 2.0 / 3.0).abs() < 1e-5);
        assert_eq!(stats.probability("shirt", "green"), 0.0);
        // Heads nobody coloured are simply absent.
        assert_eq!(stats.probability("hoodie", "red"), 0.0);
    }

    #[test]
    fn the_same_seed_recolours_the_same_way() {
        let stats = ColourStats::build(&["1girl, red shirt, blue skirt".to_string()]);
        let run = |seed: u64| {
            let (kept, _) = recolour(
                placed("1girl, shirt, skirt, thighhighs"),
                &RecolourOptions { enabled: true, ..Default::default() },
                &stats,
                None,
                &mut Rng(seed),
            );
            tags_of(&kept)
        };
        assert_eq!(run(11), run(11));
        assert_ne!(run(11), run(4242));
    }
}
