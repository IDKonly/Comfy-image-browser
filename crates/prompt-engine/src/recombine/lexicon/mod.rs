//! What part of the picture a tag describes.
//!
//! The recombiner needs two different answers about every tag, and they are not the same
//! question:
//!
//! - **Component** — "which slot is this, when I swap one thing at a time?" A question about
//!   *substitutability*. `covered eyes` is an expression; `red eyes` is part of the character.
//! - **Region + role** — "what does this collide with?" A question about *the picture*.
//!   `covered eyes` and `red eyes` are the same region (eyes) with opposite roles (occluder
//!   vs detail), which is exactly why they must not appear together.
//!
//! Carrying both is what keeps the conflict engine small. *An occluder invalidates its
//! region's details* is one sentence in region language and N² rules in component language,
//! so growing conflict coverage means adding a word to a lexicon here, not writing a rule in
//! [`super::conflicts`].
//!
//! ## How a tag is matched
//!
//! Danbooru tags are overwhelmingly `[modifier…] <head noun>`, and the head noun usually
//! decides the component: `* shirt` is clothing, `* hair` is character, `* background` is
//! concept. That hypothesis carries the bulk of the vocabulary, and the ordered stages around
//! it exist to catch the places it fails:
//!
//! ```text
//! 0 syntax/quality  <lora:…>, masterpiece, score_9        — fires with no dictionary
//! 1 exact           covered eyes, bare shoulders           — heads that lie
//! 2 prefix          looking at viewer, hand on own head    — head-final assumption breaks
//! 3 head noun       two words first, then one              — the bulk
//! 4 morphology      1girl, standing, skirt lift
//! 5 facet/identity  reuse of facets.rs + identity.rs
//! 6 dictionary      character and copyright names
//! 7 unclassified    held verbatim, never recombined
//! ```

use serde::{Deserialize, Serialize};

use crate::tagdict::{self, TagCategory, TagDict};
use crate::workshop::{facets, identity, utils};

mod heads;
mod rules;

/// Which slot a tag occupies when the recombiner swaps one thing at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Component {
    /// How many figures are in frame. Survives a character swap unchanged.
    Cast,
    /// Hair, eyes, body, skin, species traits, and the character's own name. The pinnable block.
    Character,
    Expression,
    Pose,
    /// What the figure is *doing* — separate from `Pose`, which is how it is arranged.
    Action,
    Clothing,
    /// Hats, glasses, jewelry, bags. Where the occluders live, and an accent in a palette.
    Accessory,
    /// What is *not* covered. The state partner of `Clothing`.
    Exposure,
    /// Framing and the viewer's position.
    Composition,
    /// Setting, background, lighting, weather, effects, style.
    Concept,
    /// Booru meta, quality boosters, artists, generator syntax.
    Quality,
    /// Held verbatim. Never varied, never decoloured.
    Unclassified,
}

impl Component {
    pub fn id(self) -> &'static str {
        match self {
            Component::Cast => "cast",
            Component::Character => "character",
            Component::Expression => "expression",
            Component::Pose => "pose",
            Component::Action => "action",
            Component::Clothing => "clothing",
            Component::Accessory => "accessory",
            Component::Exposure => "exposure",
            Component::Composition => "composition",
            Component::Concept => "concept",
            Component::Quality => "quality",
            Component::Unclassified => "unclassified",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Component::Cast => "Cast",
            Component::Character => "Character",
            Component::Expression => "Expression",
            Component::Pose => "Pose",
            Component::Action => "Action",
            Component::Clothing => "Clothing",
            Component::Accessory => "Accessory",
            Component::Exposure => "Exposure",
            Component::Composition => "Composition",
            Component::Concept => "Concept",
            Component::Quality => "Quality",
            Component::Unclassified => "Unclassified",
        }
    }

    /// Every component, in the order a rebuilt prompt writes them out.
    pub const ORDER: &'static [Component] = &[
        Component::Quality,
        Component::Cast,
        Component::Character,
        Component::Expression,
        Component::Pose,
        Component::Action,
        Component::Clothing,
        Component::Accessory,
        Component::Exposure,
        Component::Composition,
        Component::Concept,
        Component::Unclassified,
    ];

    pub fn from_id(id: &str) -> Option<Component> {
        Component::ORDER.iter().copied().find(|c| c.id() == id)
    }
}

/// The part of the picture a tag is about. The conflict engine's primary key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Region {
    Eyes,
    Face,
    Mouth,
    Hair,
    Head,
    Neck,
    Chest,
    Torso,
    Arms,
    Hands,
    Legs,
    Feet,
    Groin,
    Back,
    /// The whole figure — `nude`, `wet`, a full-body outfit.
    Whole,
    None,
}

impl Region {
    pub fn id(self) -> &'static str {
        match self {
            Region::Eyes => "eyes",
            Region::Face => "face",
            Region::Mouth => "mouth",
            Region::Hair => "hair",
            Region::Head => "head",
            Region::Neck => "neck",
            Region::Chest => "chest",
            Region::Torso => "torso",
            Region::Arms => "arms",
            Region::Hands => "hands",
            Region::Legs => "legs",
            Region::Feet => "feet",
            Region::Groin => "groin",
            Region::Back => "back",
            Region::Whole => "whole",
            Region::None => "none",
        }
    }
}

/// What the tag *does* to its region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Describes the region. Invalidated when something hides it.
    Detail,
    /// Hides the region, so its details stop being renderable.
    Occluder,
    /// A state of the region rather than a description of it — `nude`, `topless`.
    State,
    None,
}

/// Which stage claimed the tag. Reported so the research harness can tell a healthy lexicon
/// from one decaying into a hand-maintained keyword list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Quality,
    Exact,
    Prefix,
    Head,
    Morphology,
    Facet,
    Identity,
    Dict,
    None,
}

/// One tag's full classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Assignment {
    pub component: Component,
    /// A second component the tag legitimately belongs to. `cat ears` is character *and*
    /// species flavour; `hair ornament` is an accessory *of* the hair.
    pub secondary: Option<Component>,
    pub region: Region,
    pub role: Role,
    pub source: Source,
}

impl Assignment {
    pub(super) const fn new(
        component: Component,
        region: Region,
        role: Role,
        source: Source,
    ) -> Self {
        Assignment {
            component,
            secondary: None,
            region,
            role,
            source,
        }
    }
}

/// Every literal tag the lexicon marks with this region and role.
pub fn tags_marked(region: Region, role: Role) -> Vec<&'static str> {
    let mut found: Vec<&'static str> = [rules::EXACT, rules::HEADS_2, rules::HEADS_1]
        .iter()
        .flat_map(|table| table.iter())
        .filter(|e| e.region == region && e.role == role)
        .map(|e| e.key)
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// The head nouns this lexicon assigns to a component.
pub fn heads_of(component: Component) -> Vec<&'static str> {
    let mut found: Vec<&'static str> = [rules::HEADS_2, rules::HEADS_1]
        .iter()
        .flat_map(|table| table.iter())
        .filter(|e| e.component == component)
        .map(|e| e.key)
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// Classify one tag.
///
/// `tag` must already have been through [`tagdict::normalize_tag`]. `dict` may be `None`;
/// only the last stage needs it.
pub fn assign(tag: &str, dict: Option<&TagDict>) -> Assignment {
    // 0 — generator syntax and quality boosters. Both are pure string tests, so they fire
    // whether or not a dictionary is installed.
    if utils::is_prompt_syntax_token(tag) || tagdict::QUALITY_TAGS.contains(&tag) {
        return Assignment::new(
            Component::Quality,
            Region::None,
            Role::None,
            Source::Quality,
        );
    }
    if tag.starts_with('@') {
        return Assignment::new(
            Component::Quality,
            Region::None,
            Role::None,
            Source::Quality,
        );
    }
    if tag.starts_with('(') && tag.ends_with(')') {
        return Assignment::new(
            Component::Quality,
            Region::None,
            Role::None,
            Source::Quality,
        );
    }

    // 1 — heads that lie.
    if let Some(found) = rules::EXACT_INDEX.get(tag) {
        return *found;
    }

    // 1b — a mark of the character, before any prefix can claim it.
    if rules::is_mark(tag) {
        return Assignment::new(
            Component::Character,
            Region::Whole,
            Role::Detail,
            Source::Morphology,
        );
    }

    // 2 — the head-final assumption breaks.
    for (prefix, found) in rules::PREFIXES.iter() {
        if tag.starts_with(prefix) {
            return *found;
        }
    }

    // 3 — the head noun, two words before one.
    let mut words = tag.rsplitn(3, ' ');
    let last = words.next();
    let penultimate = words.next();
    if let (Some(last), Some(penultimate)) = (last, penultimate) {
        let two = format!("{penultimate} {last}");
        if let Some(found) = rules::HEAD2_INDEX.get(two.as_str()) {
            return *found;
        }
    }
    if let Some(found) = last.and_then(|w| rules::HEAD1_INDEX.get(w)) {
        return *found;
    }

    // 4 — morphology.
    if rules::is_head_count(tag) {
        return Assignment::new(
            Component::Cast,
            Region::None,
            Role::None,
            Source::Morphology,
        );
    }
    if rules::is_species_person(tag) {
        return Assignment::new(
            Component::Character,
            Region::Whole,
            Role::Detail,
            Source::Morphology,
        );
    }
    let first = tag.split(' ').next().unwrap_or(tag);
    if let Some((_, region)) = rules::POSE_GERUNDS.iter().find(|(w, _)| *w == first) {
        return Assignment::new(Component::Pose, *region, Role::Detail, Source::Morphology);
    }
    if rules::ACTION_GERUNDS.contains(&first) {
        return Assignment::new(
            Component::Action,
            Region::Hands,
            Role::Detail,
            Source::Morphology,
        );
    }
    if let Some((_, component)) = rules::PAREN_QUALIFIERS
        .iter()
        .find(|(q, _)| tag.ends_with(q))
    {
        return Assignment::new(*component, Region::None, Role::None, Source::Morphology);
    }
    if rules::EXPOSURE_SUFFIXES.iter().any(|s| tag.ends_with(s)) {
        return Assignment::new(
            Component::Exposure,
            Region::Whole,
            Role::State,
            Source::Morphology,
        );
    }

    // 5 — what facets.rs and identity.rs already know.
    if let Some(found) = facets::facet_of(tag).and_then(rules::component_of_facet) {
        return found;
    }
    if let Some(found) = identity::identity_group_of(tag, &rules::ALL_IDENTITY_GROUPS)
        .and_then(rules::component_of_identity)
    {
        return found;
    }

    // 6 — the dictionary, for the names no rule can predict.
    if let Some(dict) = dict {
        let judgement = dict.classify(tag);
        match judgement.category {
            TagCategory::Character | TagCategory::Copyright => {
                return Assignment::new(
                    Component::Character,
                    Region::None,
                    Role::Detail,
                    Source::Dict,
                );
            }
            TagCategory::Artist
            | TagCategory::Meta
            | TagCategory::Quality
            | TagCategory::Syntax => {
                return Assignment::new(Component::Quality, Region::None, Role::None, Source::Dict);
            }
            _ => {}
        }
    }

    Assignment::new(
        Component::Unclassified,
        Region::None,
        Role::None,
        Source::None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(tag: &str) -> Assignment {
        assign(&tagdict::normalize_tag(tag), None)
    }

    #[test]
    fn the_head_noun_carries_the_bulk() {
        for (tag, component) in [
            ("white shirt", Component::Clothing),
            ("pleated skirt", Component::Clothing),
            ("black thighhighs", Component::Clothing),
            ("blonde hair", Component::Character),
            ("red eyes", Component::Character),
            ("large breasts", Component::Character),
            ("straw hat", Component::Accessory),
            ("red bowtie", Component::Accessory),
            ("cherry blossoms", Component::Concept),
        ] {
            assert_eq!(of(tag).component, component, "{tag}");
        }
    }

    #[test]
    fn misleading_head_nouns_are_overridden() {
        assert_eq!(of("bare shoulders").component, Component::Exposure);
        let ornament = of("hair ornament");
        assert_eq!(ornament.component, Component::Accessory);
        assert_eq!(ornament.secondary, Some(Component::Character));
        assert_eq!(ornament.region, Region::Hair);
        assert_eq!(of("cat ears").component, Component::Character);
        assert_eq!(of("white background").component, Component::Concept);
        let covered = of("covered eyes");
        assert_eq!(covered.component, Component::Expression);
        assert_eq!(covered.role, Role::Occluder);
    }

    #[test]
    fn marks_belong_to_the_character_wherever_they_sit() {
        for tag in [
            "scar on face",
            "scar on cheek",
            "scar across eye",
            "arm tattoo",
            "leg tattoo",
            "whisker markings",
            "body markings",
            "stitches",
            "bandaid on face",
            "scar",
            "tattoo",
            "prosthetic arm",
        ] {
            assert_eq!(of(tag).component, Component::Character, "{tag}");
        }
        assert_ne!(of("bandaid on pussy").component, Component::Character);
        assert_ne!(of("no tattoo").component, Component::Character);
        assert_eq!(of("arm up").component, Component::Pose);
        assert_eq!(of("hand on own face").component, Component::Pose);
    }

    #[test]
    fn prefix_rules_beat_the_head_noun() {
        assert_eq!(of("hand on own head").component, Component::Pose);
        assert_eq!(of("looking at viewer").component, Component::Expression);
        assert_eq!(of("from behind").component, Component::Composition);
        assert_eq!(of("holding umbrella").component, Component::Action);
        assert_eq!(of("hands on hips").component, Component::Pose);
    }

    #[test]
    fn exact_entries_beat_prefixes() {
        assert_eq!(of("open mouth").component, Component::Expression);
        assert_eq!(of("open shirt").component, Component::Exposure);
    }

    #[test]
    fn expression_vocabulary_is_positive_not_just_identitys_exceptions() {
        for tag in [
            "smile",
            "blush",
            "closed eyes",
            "narrowed eyes",
            "tears",
            "ahegao",
            "open mouth",
            "crying",
            "expressionless",
        ] {
            assert_eq!(of(tag).component, Component::Expression, "{tag}");
        }
    }

    #[test]
    fn occluders_and_the_details_they_hide_share_a_region() {
        let occluders = ["closed eyes", "covered eyes", "blindfold"];
        for tag in occluders {
            let a = of(tag);
            assert_eq!(a.region, Region::Eyes, "{tag}");
            assert_eq!(a.role, Role::Occluder, "{tag}");
        }
        for tag in ["red eyes", "green pupils", "heterochromia"] {
            let a = of(tag);
            assert_eq!(a.region, Region::Eyes, "{tag}");
            assert_eq!(a.role, Role::Detail, "{tag}");
        }
        assert_ne!(of("mask").role, Role::Occluder);
        assert_eq!(of("mouth mask").role, Role::Occluder);
        assert_eq!(of("covered mouth").role, Role::Occluder);

        for tag in ["eyepatch", "one eye closed", "wink", "sunglasses"] {
            assert_ne!(of(tag).role, Role::Occluder, "{tag}");
        }
    }

    #[test]
    fn morphology_catches_what_no_table_lists() {
        assert_eq!(of("1girl").component, Component::Cast);
        assert_eq!(of("6+girls").component, Component::Cast);
        assert_eq!(of("standing").component, Component::Pose);
        assert_eq!(of("kneeling").component, Component::Pose);
        assert_eq!(of("eating").component, Component::Action);
        assert_eq!(of("skirt lift").component, Component::Exposure);
        assert_eq!(of("wolf girl").component, Component::Character);
    }

    #[test]
    fn string_rules_still_fire_with_no_dictionary() {
        for tag in [
            "white shirt",
            "blonde hair",
            "1girl",
            "from above",
            "smile",
            "masterpiece",
        ] {
            assert_ne!(of(tag).component, Component::Unclassified, "{tag}");
        }
        assert_eq!(of("hatsune miku").component, Component::Unclassified);
    }

    #[test]
    fn quality_and_syntax_never_reach_the_tables() {
        assert_eq!(of("masterpiece").component, Component::Quality);
        assert_eq!(of("best quality").component, Component::Quality);
        assert_eq!(of("<lora:foo:1.0>").component, Component::Quality);
        assert_eq!(
            of("@shim 46").component,
            Component::Quality,
            "an Anima artist handle"
        );
        assert_eq!(of("masterpiece").source, Source::Quality);
    }

    #[test]
    fn every_component_id_round_trips() {
        for component in Component::ORDER {
            assert_eq!(Component::from_id(component.id()), Some(*component));
        }
        assert_eq!(Component::from_id("nonsense"), None);
    }

    #[test]
    fn character_traits_move_with_the_character() {
        for tag in [
            "crossed bangs",
            "bangs pinned back",
            "braid over shoulder",
            "bun with braided base",
            "jitome",
            "shiny-skin",
            "alternate skin color",
            "mole on collarbone",
            "mole under mouth",
            "mole beside eye",
            "blunt bangs",
            "very long hair",
            "tareme",
            "large breasts",
            "red eyes",
            "jimiko",
            "mojo",
        ] {
            assert_eq!(assign(tag, None).component, Component::Character, "{tag}");
        }
        assert_eq!(assign("crossed legs", None).component, Component::Pose);
        assert_eq!(assign("hair ribbon", None).component, Component::Accessory);
        assert_eq!(assign("kanzashi", None).component, Component::Accessory);
    }

    #[test]
    fn the_occluders_can_be_enumerated() {
        let eyes = tags_marked(Region::Eyes, Role::Occluder);
        for expected in ["closed eyes", "covered eyes", "blindfold", "hair over eyes"] {
            assert!(eyes.contains(&expected), "{expected} missing from {eyes:?}");
        }
        for excluded in [
            "eyepatch",
            "one eye closed",
            "wink",
            "sunglasses",
            "half-closed eyes",
            "hair over one eye",
        ] {
            assert!(
                !eyes.contains(&excluded),
                "{excluded} should not be an occluder"
            );
        }
        assert!(!tags_marked(Region::Mouth, Role::Occluder).is_empty());
        assert!(tags_marked(Region::Feet, Role::Occluder).is_empty());
    }

    #[test]
    fn no_table_lists_a_key_twice() {
        for (name, table) in [
            ("exact", rules::EXACT),
            ("heads2", rules::HEADS_2),
            ("heads1", rules::HEADS_1),
            ("prefix", rules::PREFIX),
        ] {
            let mut keys: Vec<&str> = table.iter().map(|e| e.key).collect();
            keys.sort_unstable();
            let before = keys.len();
            keys.dedup();
            assert_eq!(before, keys.len(), "duplicate key in the {name} table");
        }
    }
}
