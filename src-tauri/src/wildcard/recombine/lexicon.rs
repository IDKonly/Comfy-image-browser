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
//!
//! Stage 2 must precede stage 3: `hand on own head` ends in `head` and `looking at viewer`
//! ends in `viewer`, and both would be classified by their last word alone.
//!
//! Stages 0–5 are pure string work, so **the lexicon works with no dictionary installed.**
//! Only stage 6 is lost, which sends character names to `unclassified` — and unclassified
//! tags are held verbatim, never varied and never decoloured, so the degradation is safe
//! rather than silent.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::super::facets;
use super::super::identity;
use super::super::tagdict::{self, TagCategory, TagDict};
use super::super::utils;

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
    ///
    /// Cast first and quality last mirrors how the corpus is written, which matters: a
    /// recombined prompt that reads in an unfamiliar order looks wrong even when its tags
    /// are right.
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
    /// species flavour; `hair ornament` is an accessory *of* the hair. The recombiner varies
    /// by `component`, the conflict engine reads `region`, and neither is forced to pick.
    pub secondary: Option<Component>,
    pub region: Region,
    pub role: Role,
    pub source: Source,
}

impl Assignment {
    const fn new(component: Component, region: Region, role: Role, source: Source) -> Self {
        Assignment { component, secondary: None, region, role, source }
    }
}

/// A row in one of the three lookup tables.
struct Entry {
    key: &'static str,
    component: Component,
    region: Region,
    role: Role,
    secondary: Option<Component>,
}

const fn detail(key: &'static str, component: Component, region: Region) -> Entry {
    Entry { key, component, region, role: Role::Detail, secondary: None }
}

/// A tag that hides its region, so the region's details stop being renderable.
const fn occluder(key: &'static str, component: Component, region: Region) -> Entry {
    Entry { key, component, region, role: Role::Occluder, secondary: None }
}

/// A state of the region rather than a description of it.
const fn state(key: &'static str, component: Component, region: Region) -> Entry {
    Entry { key, component, region, role: Role::State, secondary: None }
}

/// A tag with no region — framing, setting, quality.
const fn plain(key: &'static str, component: Component) -> Entry {
    Entry { key, component, region: Region::None, role: Role::None, secondary: None }
}

const fn also(entry: Entry, secondary: Component) -> Entry {
    Entry { secondary: Some(secondary), ..entry }
}

// ---------------------------------------------------------------------------------------
// Stage 1 — exact overrides
// ---------------------------------------------------------------------------------------

/// Tags whose head noun lies about them.
///
/// This table is grown from the evidence the research harness prints, never from guesswork,
/// and **its size is a health metric rather than a goal**: a large exact table means the
/// lexicon is decaying into the hand-maintained keyword list this design exists to replace.
/// The harness reports the share of tag instances resolved here for exactly that reason.
const EXACT: &[Entry] = &[
    // --- character traits a general rule files elsewhere -------------------------------
    // These define who the girl is and must move with her when the character is swapped.
    // Found by listing the library's hair, eye, skin and body-mark tags whose component was
    // not `character`: `crossed bangs` read as a leg pose by the `crossed ` prefix,
    // `bangs pinned back` as exposure, the rest unclassified.
    detail("crossed bangs", Component::Character, Region::Hair),
    detail("bangs pinned back", Component::Character, Region::Hair),
    detail("braid over shoulder", Component::Character, Region::Hair),
    detail("bun with braided base", Component::Character, Region::Hair),
    detail("jitome", Component::Character, Region::Eyes),
    detail("shiny-skin", Component::Character, Region::Whole),
    detail("alternate skin color", Component::Character, Region::Whole),
    // Archetypes rather than anything she does: `jimiko` (地味子, the plain girl) and `mojo`
    // (喪女, the gloomy one) are danbooru general tags that describe who the girl is. Left
    // unclassified they never moved, so a swapped-in character kept the old line's archetype
    // and a pinned one inherited it from the scene (user, 2026-10-04: part of the character).
    detail("jimiko", Component::Character, Region::Whole),
    detail("mojo", Component::Character, Region::Whole),
    // --- eyes: occluders that would otherwise read as eye detail -----------------------
    occluder("closed eyes", Component::Expression, Region::Eyes),
    occluder("eyes closed", Component::Expression, Region::Eyes),
    // The iris still shows. Rendered with and without an eye colour, 0 of 20 failed either
    // way, so the colour stays.
    detail("half-closed eyes", Component::Expression, Region::Eyes),
    occluder("covered eyes", Component::Expression, Region::Eyes),
    occluder("eyes covered", Component::Expression, Region::Eyes),
    occluder("bar over eyes", Component::Accessory, Region::Eyes),
    occluder("hair over eyes", Component::Character, Region::Eyes),
    // One eye stays visible, as with a wink — and the wink's benchmark control rendered the
    // colour without trouble.
    detail("hair over one eye", Component::Character, Region::Eyes),
    // A wink shows the other eye, so eye colour still renders. Deliberately not an occluder;
    // see the matching non-rule in `conflicts`.
    detail("one eye closed", Component::Expression, Region::Eyes),
    detail("wink", Component::Expression, Region::Eyes),
    // Covers one eye only — same reasoning as a wink.
    detail("eyewear on head", Component::Accessory, Region::Head),
    // Expression, not eye colour — the whole of `identity.rs`'s negative eye vocabulary,
    // stated positively so this lexicon can *assign* rather than only decline to.
    detail("narrowed eyes", Component::Expression, Region::Eyes),
    detail("rolling eyes", Component::Expression, Region::Eyes),
    detail("wide-eyed", Component::Expression, Region::Eyes),
    detail("crossed eyes", Component::Expression, Region::Eyes),
    detail("teary eyes", Component::Expression, Region::Eyes),
    detail("crying with eyes open", Component::Expression, Region::Face),
    detail("eye contact", Component::Expression, Region::Eyes),
    detail("rubbing eyes", Component::Action, Region::Eyes),
    detail("eyes visible through hair", Component::Character, Region::Eyes),
    // --- mouth --------------------------------------------------------------------------
    detail("open mouth", Component::Expression, Region::Mouth),
    detail("closed mouth", Component::Expression, Region::Mouth),
    detail("parted lips", Component::Expression, Region::Mouth),
    occluder("covered mouth", Component::Expression, Region::Mouth),
    // Measured, not assumed. A plain `mask` co-occurs with mouth detail at 0.93x the
    // independent rate over 19,871 prompts — half of them are worn on the side of the head,
    // and `fox mask` measures 1.89x. `covered mouth` measures 0.00x, which is what an
    // occluder looks like. So only the unambiguous forms are marked.
    occluder("mouth mask", Component::Accessory, Region::Mouth),
    occluder("surgical mask", Component::Accessory, Region::Mouth),
    occluder("ball gag", Component::Accessory, Region::Mouth),
    occluder("hand over mouth", Component::Pose, Region::Mouth),
    // --- head and face ------------------------------------------------------------------
    occluder("covered face", Component::Expression, Region::Face),
    // A raised hood frames the face and leaves the fringe in view. Rendered with and without
    // a hair colour, it made no difference (2 of 20 failed with, 1 without).
    detail("hood up", Component::Clothing, Region::Hair),
    detail("hood down", Component::Clothing, Region::Hair),
    // --- exposure that reads as anatomy --------------------------------------------------
    state("bare shoulders", Component::Exposure, Region::Chest),
    state("bare arms", Component::Exposure, Region::Arms),
    state("bare legs", Component::Exposure, Region::Legs),
    state("bare back", Component::Exposure, Region::Back),
    state("thigh gap", Component::Exposure, Region::Legs),
    occluder("covered navel", Component::Clothing, Region::Torso),
    occluder("covered nipples", Component::Clothing, Region::Chest),
    // --- cast ----------------------------------------------------------------------------
    plain("solo", Component::Cast),
    plain("solo focus", Component::Cast),
    plain("multiple girls", Component::Cast),
    plain("multiple boys", Component::Cast),
    plain("multiple others", Component::Cast),
    plain("male focus", Component::Cast),
    plain("female focus", Component::Cast),
    // --- composition ----------------------------------------------------------------------
    plain("close-up", Component::Composition),
    plain("upper body", Component::Composition),
    plain("lower body", Component::Composition),
    plain("cowboy shot", Component::Composition),
    plain("full body", Component::Composition),
    plain("wide shot", Component::Composition),
    plain("dutch angle", Component::Composition),
    plain("straight-on", Component::Composition),
    plain("out of frame", Component::Composition),
    plain("feet out of frame", Component::Composition),
    plain("head out of frame", Component::Composition),
    plain("upside-down", Component::Composition),
    plain("facing viewer", Component::Composition),
    plain("facing away", Component::Composition),
    plain("facing to the side", Component::Composition),
    // --- concept ---------------------------------------------------------------------------
    plain("mosaic censoring", Component::Concept),
    plain("bar censor", Component::Concept),
    // --- pose that would parse as something else ---------------------------------------------
    // Ends in `top`, which the head-noun stage reads as a garment: `girl on top` beside
    // `completely nude` then trips `state.nude`, and the library holds a thousand prompts
    // that carry both.
    detail("girl on top", Component::Pose, Region::Whole),
    // Same shape: `hood` is a garment, so anatomy that ends in it would be filed under
    // clothing and put in the way of every rule that fires on nude beside clothes.
    state("clitoral hood", Component::Exposure, Region::Groin),
    detail("boy on top", Component::Pose, Region::Whole),
    detail("all fours", Component::Pose, Region::Whole),
    detail("on back", Component::Pose, Region::Whole),
    detail("on stomach", Component::Pose, Region::Whole),
    detail("on side", Component::Pose, Region::Whole),
    detail("top-down bottom-up", Component::Pose, Region::Whole),
    detail("head tilt", Component::Pose, Region::Head),
    detail("bent over", Component::Pose, Region::Whole),
    detail("arched back", Component::Pose, Region::Back),
    detail("indian style", Component::Pose, Region::Legs),
    detail("m legs", Component::Pose, Region::Legs),
    detail("w arms", Component::Pose, Region::Arms),
    detail("standing split", Component::Pose, Region::Legs),
    // --- character traits whose head is generic ------------------------------------------------
    also(detail("cat ears", Component::Character, Region::Head), Component::Accessory),
    detail("flat chest", Component::Character, Region::Chest),
    detail("wide hips", Component::Character, Region::Torso),
    detail("narrow waist", Component::Character, Region::Torso),
    detail("thick thighs", Component::Character, Region::Legs),
    detail("muscular female", Component::Character, Region::Whole),
    detail("toned female", Component::Character, Region::Whole),
    detail("toned male", Component::Character, Region::Whole),
    // --- accessories worn on the hair ---------------------------------------------------------
    also(detail("hair ornament", Component::Accessory, Region::Hair), Component::Character),
    also(detail("hair bow", Component::Accessory, Region::Hair), Component::Character),
    also(detail("hair ribbon", Component::Accessory, Region::Hair), Component::Character),
    also(detail("hair flower", Component::Accessory, Region::Hair), Component::Character),
    also(detail("hairclip", Component::Accessory, Region::Hair), Component::Character),
    also(detail("hairpin", Component::Accessory, Region::Hair), Component::Character),
    also(detail("hairband", Component::Accessory, Region::Hair), Component::Character),
    // Anything worn *in* the hair reaches `identity`'s hair group before the accessory
    // tables, because that group claims any tag containing "hair". Without these, a
    // `black hairband` came back as part of the character and travelled with a swap.
    also(detail("hair tie", Component::Accessory, Region::Hair), Component::Character),
    // No head noun to give it away; it came back unclassified from the tag screening prompts.
    also(detail("kanzashi", Component::Accessory, Region::Hair), Component::Character),
    also(detail("hair bobbles", Component::Accessory, Region::Hair), Component::Character),
    also(detail("hair tubes", Component::Accessory, Region::Hair), Component::Character),
    also(detail("hair stick", Component::Accessory, Region::Hair), Component::Character),
    also(detail("hair rings", Component::Accessory, Region::Hair), Component::Character),
    also(detail("hair scrunchie", Component::Accessory, Region::Hair), Component::Character),
    // --- expression, the positive vocabulary ---------------------------------------------------
    detail("light blush", Component::Expression, Region::Face),
    detail("nose blush", Component::Expression, Region::Face),
    detail("seductive smile", Component::Expression, Region::Face),
    detail("heavy breathing", Component::Expression, Region::Mouth),
    // --- state ---------------------------------------------------------------------------------
    state("completely nude", Component::Exposure, Region::Whole),
    state("partially undressed", Component::Exposure, Region::Whole),
    state("see-through", Component::Exposure, Region::Whole),
    detail("tongue out", Component::Expression, Region::Mouth),
    detail("upper teeth only", Component::Expression, Region::Mouth),
    state("bikini top only", Component::Exposure, Region::Chest),
    detail("prone bone", Component::Action, Region::Groin),
    // One eye only, so the other still renders its colour — the same reasoning as `wink`.
    detail("one eye covered", Component::Expression, Region::Eyes),
    // --- acts ----------------------------------------------------------------------------
    // Assigned rather than merely tolerated: on a real corpus these are the single largest
    // block of unplaced tags, and a recombiner that cannot place them cannot vary them.
    detail("cowgirl position", Component::Action, Region::Groin),
    detail("reverse cowgirl position", Component::Action, Region::Groin),
    detail("mating press", Component::Action, Region::Groin),
    detail("breast press", Component::Action, Region::Chest),
    detail("full nelson", Component::Action, Region::Whole),
    detail("suspended congress", Component::Action, Region::Groin),
    detail("nipple stimulation", Component::Action, Region::Chest),
    detail("nipple tweak", Component::Action, Region::Chest),
    detail("torso grab", Component::Action, Region::Torso),
    detail("sheet grab", Component::Action, Region::Hands),
    detail("pillow grab", Component::Action, Region::Hands),
    detail("just the tip", Component::Action, Region::Groin),
    detail("fucked silly", Component::Expression, Region::Face),
    // --- anatomy, tagged because it is visible ----------------------------------------------
    state("cleft of venus", Component::Exposure, Region::Groin),
    state("median furrow", Component::Exposure, Region::Back),
    state("shoulder blades", Component::Exposure, Region::Back),
    state("hip bones", Component::Exposure, Region::Torso),
    state("armpit crease", Component::Exposure, Region::Arms),
    state("underwear only", Component::Exposure, Region::Whole),
    state("single bare shoulder", Component::Exposure, Region::Chest),
    state("breasts out", Component::Exposure, Region::Chest),
    state("one breast out", Component::Exposure, Region::Chest),
    detail("off shoulder", Component::Clothing, Region::Chest),
    detail("single off shoulder", Component::Clothing, Region::Chest),
    // The skin-tone facet spells these `<tone>-skinned <sex>`, so they must be claimed before
    // the `male` / `female` head noun sends them to the cast.
    detail("dark-skinned male", Component::Character, Region::Whole),
    detail("dark-skinned female", Component::Character, Region::Whole),
    detail("light-skinned male", Component::Character, Region::Whole),
    detail("light-skinned female", Component::Character, Region::Whole),
    // --- body state ---------------------------------------------------------------------------
    // Fluids and heat are effects on the image rather than facts about the character, so they
    // stay with the scene when a character block is swapped in.
    plain("very sweaty", Component::Concept),
    plain("steaming body", Component::Concept),
    plain("pussy juice", Component::Concept),
    detail("female orgasm", Component::Expression, Region::Face),
    detail("tearing up", Component::Expression, Region::Eyes),
    detail("furrowed brow", Component::Expression, Region::Face),
    detail("naughty face", Component::Expression, Region::Face),
    detail("penis awe", Component::Expression, Region::Face),
    // Emoticon tags — a closed set no morphological rule can reach.
    detail(":d", Component::Expression, Region::Mouth),
    detail(":o", Component::Expression, Region::Mouth),
    detail(":3", Component::Expression, Region::Mouth),
    detail(":p", Component::Expression, Region::Mouth),
    detail("^^^", Component::Expression, Region::Face),
    detail("@ @", Component::Expression, Region::Eyes),
    detail("^ ^", Component::Expression, Region::Face),
    detail("> <", Component::Expression, Region::Face),
    detail("= =", Component::Expression, Region::Face),
    detail("+ +", Component::Expression, Region::Eyes),
    detail(";d", Component::Expression, Region::Mouth),
    detail(";)", Component::Expression, Region::Face),
    detail(":<", Component::Expression, Region::Mouth),
    detail(":>", Component::Expression, Region::Mouth),
    detail(":q", Component::Expression, Region::Mouth),
    detail(":t", Component::Expression, Region::Mouth),
    detail(":i", Component::Expression, Region::Mouth),
    detail("!?", Component::Concept, Region::None),
    // `v` is the peace sign, not a letter.
    detail("v", Component::Pose, Region::Hands),
    plain("?", Component::Concept),
    plain("!", Component::Concept),
    plain("...", Component::Concept),
    plain("spoken heart", Component::Concept),
    plain("anger vein", Component::Concept),
    plain("x-ray", Component::Composition),
    plain("cross-section", Component::Composition),
    plain("size difference", Component::Composition),
    plain("virtual youtuber", Component::Concept),
    plain("duel monster", Component::Concept),
    // --- garment shapes and trims ---------------------------------------------------------------
    detail("clothes writing", Component::Clothing, Region::Torso),
    detail("sleeves past wrists", Component::Clothing, Region::Arms),
    detail("sleeves rolled up", Component::Clothing, Region::Arms),
    detail("shirt tucked in", Component::Clothing, Region::Torso),
    detail("single thighhigh", Component::Clothing, Region::Legs),
    detail("playboy bunny", Component::Clothing, Region::Whole),
    // --- pose ------------------------------------------------------------------------------------
    detail("hips in air", Component::Pose, Region::Whole),
    detail("breasts apart", Component::Pose, Region::Chest),
];

// ---------------------------------------------------------------------------------------
// Stage 2 — prefixes
// ---------------------------------------------------------------------------------------

/// Tags where the *first* word decides, because the head-final assumption breaks.
///
/// Checked before the head table: `hand on own head` ends in `head`, `looking at viewer` ends
/// in `viewer`, and `from behind` ends in a preposition. Longest prefix wins, so `hands on `
/// is tried before `hand`.
const PREFIX: &[Entry] = &[
    // A mole is a mark of the character wherever it sits; the head-noun rule would file
    // `mole on collarbone` under the collarbone and `mole under mouth` under the mouth.
    detail("mole on ", Component::Character, Region::Whole),
    detail("mole under ", Component::Character, Region::Face),
    detail("mole beside ", Component::Character, Region::Face),
    detail("hand on ", Component::Pose, Region::Hands),
    detail("hands on ", Component::Pose, Region::Hands),
    detail("hand in ", Component::Pose, Region::Hands),
    detail("hands in ", Component::Pose, Region::Hands),
    detail("hand up", Component::Pose, Region::Arms),
    detail("hands up", Component::Pose, Region::Arms),
    detail("arm ", Component::Pose, Region::Arms),
    detail("arms ", Component::Pose, Region::Arms),
    detail("leg ", Component::Pose, Region::Legs),
    detail("legs ", Component::Pose, Region::Legs),
    detail("knee ", Component::Pose, Region::Legs),
    detail("knees ", Component::Pose, Region::Legs),
    detail("spread ", Component::Pose, Region::Legs),
    detail("crossed ", Component::Pose, Region::Legs),
    detail("looking ", Component::Expression, Region::Eyes),
    detail("holding ", Component::Action, Region::Hands),
    detail("carrying ", Component::Action, Region::Hands),
    detail("grabbing ", Component::Action, Region::Hands),
    detail("hugging ", Component::Action, Region::Arms),
    detail("touching ", Component::Action, Region::Hands),
    detail("reaching ", Component::Action, Region::Arms),
    detail("pointing ", Component::Action, Region::Hands),
    plain("from above", Component::Composition),
    plain("from below", Component::Composition),
    plain("from behind", Component::Composition),
    plain("from side", Component::Composition),
    plain("from front", Component::Composition),
    plain("first-person", Component::Composition),
    plain("cum ", Component::Concept),
    detail("sex ", Component::Action, Region::Groin),
    detail("bound ", Component::Action, Region::Arms),
    detail("disembodied ", Component::Action, Region::Hands),
    detail("sleeves ", Component::Clothing, Region::Arms),
    plain("spoken ", Component::Concept),
    detail("hug ", Component::Action, Region::Arms),
    detail("after ", Component::Action, Region::Whole),
    detail("imminent ", Component::Action, Region::Whole),
    detail("implied ", Component::Action, Region::Whole),
    detail("spreading ", Component::Action, Region::Hands),
    // `on back`, `on stomach` and `on side` are exact entries and answer the same; this
    // catches `on couch`, `on bed`, `on floor` and the rest of the surface the figure is on.
    detail("on ", Component::Pose, Region::Whole),
    detail("head on ", Component::Pose, Region::Head),
    detail("face in ", Component::Pose, Region::Face),
    plain("pov ", Component::Composition),
    plain("cropped ", Component::Composition),
    state("partially ", Component::Exposure, Region::Whole),
    state("no ", Component::Exposure, Region::Whole),
    state("open ", Component::Exposure, Region::Torso),
    state("torn ", Component::Exposure, Region::Whole),
    state("unbuttoned", Component::Exposure, Region::Torso),
    state("unzipped", Component::Exposure, Region::Torso),
];

// ---------------------------------------------------------------------------------------
// Stage 3 — head nouns
// ---------------------------------------------------------------------------------------

/// Two-word heads, tried before single words.
///
/// A two-word head is how an ambiguous last word is disambiguated without an exact entry per
/// tag: `hair ornament` and `upper body` mean something the words `ornament` and `body` do
/// not, and `blue hair ornament` needs the same answer as `hair ornament`.
const HEADS_2: &[Entry] = &[
    also(detail("hair ornament", Component::Accessory, Region::Hair), Component::Character),
    also(detail("hair ribbon", Component::Accessory, Region::Hair), Component::Character),
    also(detail("hair bow", Component::Accessory, Region::Hair), Component::Character),
    also(detail("hair flower", Component::Accessory, Region::Hair), Component::Character),
    detail("hair bun", Component::Character, Region::Hair),
    detail("hair intakes", Component::Character, Region::Hair),
    detail("body hair", Component::Character, Region::Whole),
    detail("pubic hair", Component::Character, Region::Groin),
    detail("facial hair", Component::Character, Region::Face),
    plain("upper body", Component::Composition),
    plain("lower body", Component::Composition),
    plain("point of view", Component::Composition),
    detail("tank top", Component::Clothing, Region::Torso),
    detail("crop top", Component::Clothing, Region::Torso),
    detail("bikini top", Component::Clothing, Region::Chest),
    detail("bikini bottom", Component::Clothing, Region::Groin),
    detail("garter belt", Component::Clothing, Region::Legs),
    detail("garter straps", Component::Clothing, Region::Legs),
    detail("high heels", Component::Clothing, Region::Feet),
    detail("school uniform", Component::Clothing, Region::Whole),
    detail("hair down", Component::Character, Region::Hair),
    detail("hair up", Component::Character, Region::Hair),
    detail("eye contact", Component::Expression, Region::Eyes),
    detail("speech bubble", Component::Concept, Region::None),
];

/// Single-word head nouns — the bulk of the lexicon, and the hypothesis it rests on.
const HEADS_1: &[Entry] = &[
    // --- character: hair --------------------------------------------------------------
    detail("hair", Component::Character, Region::Hair),
    detail("bangs", Component::Character, Region::Hair),
    detail("braid", Component::Character, Region::Hair),
    detail("braids", Component::Character, Region::Hair),
    detail("bun", Component::Character, Region::Hair),
    detail("buns", Component::Character, Region::Hair),
    detail("ponytail", Component::Character, Region::Hair),
    detail("twintails", Component::Character, Region::Hair),
    detail("sidelocks", Component::Character, Region::Hair),
    detail("ahoge", Component::Character, Region::Hair),
    detail("locks", Component::Character, Region::Hair),
    detail("forelock", Component::Character, Region::Hair),
    detail("drills", Component::Character, Region::Hair),
    // --- character: face and eyes -----------------------------------------------------
    detail("eyes", Component::Character, Region::Eyes),
    detail("eye", Component::Character, Region::Eyes),
    detail("pupils", Component::Character, Region::Eyes),
    detail("pupil", Component::Character, Region::Eyes),
    detail("iris", Component::Character, Region::Eyes),
    detail("sclera", Component::Character, Region::Eyes),
    detail("eyelashes", Component::Character, Region::Eyes),
    detail("eyebrows", Component::Character, Region::Face),
    detail("heterochromia", Component::Character, Region::Eyes),
    detail("freckles", Component::Character, Region::Face),
    detail("mole", Component::Character, Region::Face),
    detail("beard", Component::Character, Region::Face),
    detail("mustache", Component::Character, Region::Face),
    // --- character: build and species --------------------------------------------------
    detail("breasts", Component::Character, Region::Chest),
    detail("breast", Component::Character, Region::Chest),
    detail("hips", Component::Character, Region::Torso),
    detail("waist", Component::Character, Region::Torso),
    detail("thighs", Component::Character, Region::Legs),
    detail("skin", Component::Character, Region::Whole),
    detail("ears", Component::Character, Region::Head),
    detail("ear", Component::Character, Region::Head),
    detail("tail", Component::Character, Region::Back),
    detail("tails", Component::Character, Region::Back),
    detail("horns", Component::Character, Region::Head),
    detail("horn", Component::Character, Region::Head),
    detail("wings", Component::Character, Region::Back),
    detail("halo", Component::Character, Region::Head),
    detail("fangs", Component::Character, Region::Mouth),
    detail("fang", Component::Character, Region::Mouth),
    detail("scar", Component::Character, Region::Whole),
    detail("tattoo", Component::Character, Region::Whole),
    // --- expression ---------------------------------------------------------------------
    detail("expression", Component::Expression, Region::Face),
    detail("smile", Component::Expression, Region::Face),
    detail("mouth", Component::Expression, Region::Mouth),
    detail("lips", Component::Expression, Region::Mouth),
    detail("tongue", Component::Expression, Region::Mouth),
    detail("teeth", Component::Expression, Region::Mouth),
    detail("blush", Component::Expression, Region::Face),
    detail("tears", Component::Expression, Region::Face),
    // --- clothing -------------------------------------------------------------------------
    detail("shirt", Component::Clothing, Region::Torso),
    detail("blouse", Component::Clothing, Region::Torso),
    detail("t-shirt", Component::Clothing, Region::Torso),
    detail("camisole", Component::Clothing, Region::Torso),
    detail("top", Component::Clothing, Region::Torso),
    detail("dress", Component::Clothing, Region::Whole),
    detail("sundress", Component::Clothing, Region::Whole),
    detail("gown", Component::Clothing, Region::Whole),
    detail("skirt", Component::Clothing, Region::Legs),
    detail("miniskirt", Component::Clothing, Region::Legs),
    detail("shorts", Component::Clothing, Region::Legs),
    detail("pants", Component::Clothing, Region::Legs),
    detail("trousers", Component::Clothing, Region::Legs),
    detail("jeans", Component::Clothing, Region::Legs),
    detail("leggings", Component::Clothing, Region::Legs),
    detail("bloomers", Component::Clothing, Region::Groin),
    detail("buruma", Component::Clothing, Region::Groin),
    detail("jacket", Component::Clothing, Region::Torso),
    detail("blazer", Component::Clothing, Region::Torso),
    detail("coat", Component::Clothing, Region::Torso),
    detail("cardigan", Component::Clothing, Region::Torso),
    detail("sweater", Component::Clothing, Region::Torso),
    detail("hoodie", Component::Clothing, Region::Torso),
    detail("vest", Component::Clothing, Region::Torso),
    detail("uniform", Component::Clothing, Region::Whole),
    detail("serafuku", Component::Clothing, Region::Torso),
    detail("kimono", Component::Clothing, Region::Whole),
    detail("yukata", Component::Clothing, Region::Whole),
    detail("hakama", Component::Clothing, Region::Legs),
    detail("apron", Component::Clothing, Region::Torso),
    detail("robe", Component::Clothing, Region::Whole),
    detail("cloak", Component::Clothing, Region::Back),
    detail("cape", Component::Clothing, Region::Back),
    detail("overalls", Component::Clothing, Region::Whole),
    detail("jumpsuit", Component::Clothing, Region::Whole),
    detail("bodysuit", Component::Clothing, Region::Whole),
    detail("leotard", Component::Clothing, Region::Whole),
    detail("swimsuit", Component::Clothing, Region::Whole),
    detail("bikini", Component::Clothing, Region::Whole),
    detail("panties", Component::Clothing, Region::Groin),
    detail("thong", Component::Clothing, Region::Groin),
    detail("briefs", Component::Clothing, Region::Groin),
    detail("bra", Component::Clothing, Region::Chest),
    detail("underwear", Component::Clothing, Region::Whole),
    detail("lingerie", Component::Clothing, Region::Whole),
    detail("corset", Component::Clothing, Region::Torso),
    detail("thighhighs", Component::Clothing, Region::Legs),
    detail("pantyhose", Component::Clothing, Region::Legs),
    detail("stockings", Component::Clothing, Region::Legs),
    detail("socks", Component::Clothing, Region::Feet),
    detail("kneehighs", Component::Clothing, Region::Legs),
    detail("legwear", Component::Clothing, Region::Legs),
    detail("shoes", Component::Clothing, Region::Feet),
    detail("boots", Component::Clothing, Region::Feet),
    detail("sneakers", Component::Clothing, Region::Feet),
    detail("sandals", Component::Clothing, Region::Feet),
    detail("heels", Component::Clothing, Region::Feet),
    detail("loafers", Component::Clothing, Region::Feet),
    detail("slippers", Component::Clothing, Region::Feet),
    detail("footwear", Component::Clothing, Region::Feet),
    detail("gloves", Component::Clothing, Region::Hands),
    detail("mittens", Component::Clothing, Region::Hands),
    detail("armor", Component::Clothing, Region::Whole),
    detail("clothes", Component::Clothing, Region::Whole),
    detail("costume", Component::Clothing, Region::Whole),
    detail("outfit", Component::Clothing, Region::Whole),
    detail("sleeves", Component::Clothing, Region::Arms),
    detail("collar", Component::Clothing, Region::Neck),
    // --- accessories -------------------------------------------------------------------------
    detail("hat", Component::Accessory, Region::Head),
    detail("cap", Component::Accessory, Region::Head),
    detail("beret", Component::Accessory, Region::Head),
    detail("beanie", Component::Accessory, Region::Head),
    detail("hood", Component::Clothing, Region::Head),
    detail("headband", Component::Accessory, Region::Hair),
    detail("headdress", Component::Accessory, Region::Head),
    detail("headwear", Component::Accessory, Region::Head),
    detail("tiara", Component::Accessory, Region::Head),
    detail("crown", Component::Accessory, Region::Head),
    detail("veil", Component::Accessory, Region::Head),
    detail("ribbon", Component::Accessory, Region::None),
    detail("bow", Component::Accessory, Region::None),
    detail("bowtie", Component::Accessory, Region::Neck),
    detail("necktie", Component::Accessory, Region::Neck),
    detail("scarf", Component::Accessory, Region::Neck),
    detail("muffler", Component::Accessory, Region::Neck),
    detail("choker", Component::Accessory, Region::Neck),
    detail("necklace", Component::Accessory, Region::Neck),
    detail("pendant", Component::Accessory, Region::Neck),
    detail("earrings", Component::Accessory, Region::Head),
    detail("piercing", Component::Accessory, Region::Whole),
    detail("bracelet", Component::Accessory, Region::Arms),
    detail("wristband", Component::Accessory, Region::Arms),
    detail("armband", Component::Accessory, Region::Arms),
    detail("anklet", Component::Accessory, Region::Feet),
    detail("ring", Component::Accessory, Region::Hands),
    detail("jewelry", Component::Accessory, Region::Whole),
    detail("goggles", Component::Accessory, Region::Eyes),
    detail("eyewear", Component::Accessory, Region::Eyes),
    detail("monocle", Component::Accessory, Region::Eyes),
    detail("visor", Component::Accessory, Region::Eyes),
    detail("mask", Component::Accessory, Region::Face),
    detail("bag", Component::Accessory, Region::None),
    detail("backpack", Component::Accessory, Region::Back),
    detail("belt", Component::Accessory, Region::Torso),
    detail("ornament", Component::Accessory, Region::None),
    detail("headphones", Component::Accessory, Region::Head),
    detail("nails", Component::Accessory, Region::Hands),
    detail("umbrella", Component::Accessory, Region::Hands),
    // --- pose ---------------------------------------------------------------------------------
    detail("pose", Component::Pose, Region::Whole),
    detail("stance", Component::Pose, Region::Whole),
    detail("squat", Component::Pose, Region::Legs),
    // --- composition ----------------------------------------------------------------------------
    plain("shot", Component::Composition),
    plain("view", Component::Composition),
    plain("angle", Component::Composition),
    // --- concept ---------------------------------------------------------------------------------
    plain("background", Component::Concept),
    plain("wall", Component::Concept),
    plain("floor", Component::Concept),
    plain("ceiling", Component::Concept),
    plain("room", Component::Concept),
    plain("sky", Component::Concept),
    plain("cloud", Component::Concept),
    plain("clouds", Component::Concept),
    plain("tree", Component::Concept),
    plain("trees", Component::Concept),
    plain("flower", Component::Concept),
    plain("flowers", Component::Concept),
    plain("petals", Component::Concept),
    plain("grass", Component::Concept),
    plain("water", Component::Concept),
    plain("ocean", Component::Concept),
    plain("sea", Component::Concept),
    plain("beach", Component::Concept),
    plain("forest", Component::Concept),
    plain("mountain", Component::Concept),
    plain("city", Component::Concept),
    plain("street", Component::Concept),
    plain("building", Component::Concept),
    plain("window", Component::Concept),
    plain("door", Component::Concept),
    plain("bed", Component::Concept),
    plain("chair", Component::Concept),
    plain("table", Component::Concept),
    plain("sofa", Component::Concept),
    plain("curtain", Component::Concept),
    plain("curtains", Component::Concept),
    plain("lighting", Component::Concept),
    plain("light", Component::Concept),
    plain("shadow", Component::Concept),
    plain("glow", Component::Concept),
    plain("sparkle", Component::Concept),
    plain("theme", Component::Concept),
    plain("border", Component::Concept),
    plain("frame", Component::Concept),
    plain("blur", Component::Concept),
    plain("bokeh", Component::Concept),
    plain("aura", Component::Concept),
    plain("steam", Component::Concept),
    plain("smoke", Component::Concept),
    plain("fire", Component::Concept),
    plain("text", Component::Concept),
    plain("censoring", Component::Concept),
    // --- acts and anatomy ------------------------------------------------------------------
    detail("sex", Component::Action, Region::Groin),
    detail("penetration", Component::Action, Region::Groin),
    detail("fellatio", Component::Action, Region::Mouth),
    detail("cunnilingus", Component::Action, Region::Mouth),
    detail("irrumatio", Component::Action, Region::Mouth),
    detail("deepthroat", Component::Action, Region::Mouth),
    detail("paizuri", Component::Action, Region::Chest),
    detail("handjob", Component::Action, Region::Hands),
    detail("footjob", Component::Action, Region::Feet),
    detail("masturbation", Component::Action, Region::Groin),
    detail("ejaculation", Component::Action, Region::Groin),
    detail("cumshot", Component::Action, Region::Groin),
    detail("insertion", Component::Action, Region::Groin),
    detail("threesome", Component::Action, Region::Whole),
    detail("gangbang", Component::Action, Region::Whole),
    detail("straddle", Component::Action, Region::Legs),
    detail("kiss", Component::Action, Region::Mouth),
    detail("hug", Component::Action, Region::Arms),
    detail("grab", Component::Action, Region::Hands),
    detail("beads", Component::Accessory, Region::None),
    detail("dildo", Component::Accessory, Region::Groin),
    detail("condom", Component::Accessory, Region::Groin),
    detail("leash", Component::Accessory, Region::Neck),
    detail("o-ring", Component::Accessory, Region::None),
    detail("cumdrip", Component::Concept, Region::Groin),
    // --- body, tagged because it shows -------------------------------------------------------
    state("ass", Component::Exposure, Region::Back),
    state("back", Component::Exposure, Region::Back),
    state("stomach", Component::Exposure, Region::Torso),
    state("groin", Component::Exposure, Region::Groin),
    state("feet", Component::Exposure, Region::Feet),
    state("toes", Component::Exposure, Region::Feet),
    state("soles", Component::Exposure, Region::Feet),
    state("legs", Component::Exposure, Region::Legs),
    state("arms", Component::Exposure, Region::Arms),
    state("hands", Component::Exposure, Region::Hands),
    state("veins", Component::Exposure, Region::Whole),
    // --- character ----------------------------------------------------------------------------
    detail("nose", Component::Character, Region::Face),
    detail("streaks", Component::Character, Region::Hair),
    detail("mark", Component::Character, Region::Face),
    detail("fingernails", Component::Accessory, Region::Hands),
    detail("toenails", Component::Accessory, Region::Feet),
    detail("polish", Component::Accessory, Region::Hands),
    // --- cast -----------------------------------------------------------------------------------
    // `dark-skinned female` and friends are exact entries, so they never reach this.
    plain("male", Component::Cast),
    plain("female", Component::Cast),
    plain("man", Component::Cast),
    plain("woman", Component::Cast),
    plain("faceless", Component::Cast),
    // --- clothing detail ---------------------------------------------------------------------------
    detail("thighhigh", Component::Clothing, Region::Legs),
    detail("print", Component::Clothing, Region::Whole),
    detail("trim", Component::Clothing, Region::Whole),
    detail("cutout", Component::Clothing, Region::Whole),
    detail("neckerchief", Component::Accessory, Region::Neck),
    detail("shrug", Component::Clothing, Region::Arms),
    detail("bunny", Component::Clothing, Region::Whole),
    detail("pom", Component::Clothing, Region::Whole),
    // --- scene objects --------------------------------------------------------------------------------
    plain("pillow", Component::Concept),
    plain("sheet", Component::Concept),
    plain("couch", Component::Concept),
    plain("desk", Component::Concept),
    plain("cup", Component::Concept),
    plain("phone", Component::Concept),
    plain("cellphone", Component::Concept),
    plain("smartphone", Component::Concept),
    plain("food", Component::Concept),
    plain("bell", Component::Concept),
    plain("cross", Component::Concept),
    plain("handbag", Component::Accessory),
    plain("card", Component::Concept),
    plain("wrapper", Component::Concept),
    plain("toy", Component::Concept),
    plain("lines", Component::Concept),
    plain("effects", Component::Concept),
    plain("trail", Component::Concept),
    plain("note", Component::Concept),
    plain("symbol", Component::Concept),
    // --- the long tail, taken from the harness's frequency report ---------------------------
    plain("cum", Component::Concept),
    detail("facial", Component::Action, Region::Face),
    detail("hold", Component::Action, Region::Hands),
    detail("hand", Component::Action, Region::Hands),
    detail("riding", Component::Action, Region::Groin),
    detail("congress", Component::Action, Region::Groin),
    detail("spitroast", Component::Action, Region::Groin),
    state("bulge", Component::Exposure, Region::Groin),
    state("ribs", Component::Exposure, Region::Torso),
    state("urethra", Component::Exposure, Region::Groin),
    state("gaping", Component::Exposure, Region::Groin),
    state("crotchless", Component::Exposure, Region::Groin),
    state("downblouse", Component::Exposure, Region::Chest),
    state("removed", Component::Exposure, Region::Whole),
    state("leg", Component::Exposure, Region::Legs),
    detail("forehead", Component::Character, Region::Face),
    detail("tanlines", Component::Character, Region::Whole),
    detail("gyaru", Component::Character, Region::Whole),
    detail("wing", Component::Character, Region::Back),
    detail("feathers", Component::Character, Region::Back),
    detail("face", Component::Expression, Region::Face),
    detail("glance", Component::Expression, Region::Eyes),
    detail("sweatdrops", Component::Expression, Region::Face),
    detail("together", Component::Pose, Region::Whole),
    detail("slit", Component::Clothing, Region::Legs),
    detail("casual", Component::Clothing, Region::Whole),
    detail("streetwear", Component::Clothing, Region::Whole),
    detail("cosplay", Component::Clothing, Region::Whole),
    detail("ryouiki", Component::Clothing, Region::Legs),
    detail("overhang", Component::Clothing, Region::Torso),
    detail("gap", Component::Clothing, Region::Torso),
    detail("headgear", Component::Accessory, Region::Head),
    detail("lanyard", Component::Accessory, Region::Neck),
    detail("sash", Component::Accessory, Region::Torso),
    detail("vibrator", Component::Accessory, Region::Groin),
    occluder("gagged", Component::Accessory, Region::Mouth),
    plain("lady", Component::Cast),
    plain("candy", Component::Concept),
    plain("lollipop", Component::Concept),
    plain("rose", Component::Concept),
    plain("book", Component::Concept),
    plain("bottle", Component::Concept),
    plain("can", Component::Concept),
    plain("gem", Component::Concept),
    plain("weapon", Component::Concept),
    plain("rope", Component::Concept),
    plain("tiles", Component::Concept),
    plain("sheets", Component::Concept),
    plain("ripple", Component::Concept),
    plain("aberration", Component::Concept),
    plain("layer", Component::Concept),
    plain("afterimage", Component::Concept),
    plain("silhouette", Component::Concept),
    plain("pattern", Component::Concept),
    plain("ellipsis", Component::Concept),
    plain("control", Component::Concept),
    plain("hypnosis", Component::Concept),
    plain("dated", Component::Concept),
    plain("difference", Component::Composition),
    plain("selfie", Component::Composition),
    // --- vocabulary an independently built taxonomy listed and this lexicon lacked ---------
    // Held objects and props.
    plain("sword", Component::Concept),
    plain("gun", Component::Concept),
    plain("knife", Component::Concept),
    plain("katana", Component::Concept),
    plain("staff", Component::Concept),
    plain("polearm", Component::Concept),
    plain("dagger", Component::Concept),
    plain("shield", Component::Concept),
    plain("instrument", Component::Concept),
    plain("guitar", Component::Concept),
    plain("microphone", Component::Concept),
    plain("box", Component::Concept),
    plain("basket", Component::Concept),
    plain("fruit", Component::Concept),
    plain("apple", Component::Concept),
    plain("cake", Component::Concept),
    plain("blood", Component::Concept),
    plain("animal", Component::Concept),
    plain("doll", Component::Concept),
    plain("balloon", Component::Concept),
    plain("fan", Component::Concept),
    plain("broom", Component::Concept),
    plain("camera", Component::Concept),
    plain("mirror", Component::Concept),
    plain("clock", Component::Concept),
    plain("key", Component::Concept),
    plain("coin", Component::Concept),
    plain("paper", Component::Concept),
    plain("pen", Component::Concept),
    plain("pencil", Component::Concept),
    plain("cigarette", Component::Concept),
    plain("glass", Component::Concept),
    plain("plate", Component::Concept),
    plain("bowl", Component::Concept),
    plain("spoon", Component::Concept),
    plain("fork", Component::Concept),
    plain("straw", Component::Concept),
    // Scenery and fittings.
    plain("railing", Component::Concept),
    plain("fence", Component::Concept),
    plain("horizon", Component::Concept),
    plain("bookshelf", Component::Concept),
    plain("shelf", Component::Concept),
    plain("onsen", Component::Concept),
    plain("tatami", Component::Concept),
    plain("ice", Component::Concept),
    plain("rays", Component::Concept),
    plain("space", Component::Concept),
    plain("crescent", Component::Concept),
    plain("bridge", Component::Concept),
    plain("stairs", Component::Concept),
    plain("pool", Component::Concept),
    plain("counter", Component::Concept),
    plain("cushion", Component::Concept),
    plain("blanket", Component::Concept),
    plain("towel", Component::Concept),
    // Garments and worn things.
    detail("ascot", Component::Accessory, Region::Neck),
    detail("capelet", Component::Clothing, Region::Back),
    detail("obi", Component::Clothing, Region::Torso),
    detail("suit", Component::Clothing, Region::Whole),
    detail("tassel", Component::Accessory, Region::None),
    detail("brooch", Component::Accessory, Region::Torso),
    detail("gauntlets", Component::Clothing, Region::Arms),
    detail("bracer", Component::Clothing, Region::Arms),
    detail("pauldrons", Component::Clothing, Region::Arms),
    detail("cuffs", Component::Clothing, Region::Arms),
    detail("garter", Component::Clothing, Region::Legs),
    detail("tunic", Component::Clothing, Region::Torso),
    detail("bodystocking", Component::Clothing, Region::Whole),
    detail("legwarmers", Component::Clothing, Region::Legs),
    // Body and species.
    detail("pectorals", Component::Character, Region::Chest),
    detail("claws", Component::Character, Region::Hands),
    detail("whiskers", Component::Character, Region::Face),
    detail("paws", Component::Character, Region::Hands),
    detail("hooves", Component::Character, Region::Feet),
    detail("antlers", Component::Character, Region::Head),
    detail("antennae", Component::Character, Region::Head),
    // places
    plain("classroom", Component::Concept),
    plain("school", Component::Concept),
    plain("office", Component::Concept),
    plain("kitchen", Component::Concept),
    plain("bathroom", Component::Concept),
    plain("bedroom", Component::Concept),
    plain("library", Component::Concept),
    plain("hallway", Component::Concept),
    plain("corridor", Component::Concept),
    plain("station", Component::Concept),
    plain("park", Component::Concept),
    plain("garden", Component::Concept),
    plain("shrine", Component::Concept),
    plain("temple", Component::Concept),
    plain("church", Component::Concept),
    plain("cafe", Component::Concept),
    plain("restaurant", Component::Concept),
    plain("shop", Component::Concept),
    plain("gym", Component::Concept),
    plain("rooftop", Component::Concept),
    plain("balcony", Component::Concept),
    plain("road", Component::Concept),
    plain("field", Component::Concept),
    plain("hill", Component::Concept),
    plain("river", Component::Concept),
    plain("lake", Component::Concept),
    plain("island", Component::Concept),
    plain("desert", Component::Concept),
    plain("cave", Component::Concept),
    plain("ruins", Component::Concept),
    plain("castle", Component::Concept),
    plain("tower", Component::Concept),
    plain("train", Component::Concept),
    plain("car", Component::Concept),
    plain("interior", Component::Concept),
    // plants, weather, light
    plain("blossoms", Component::Concept),
    plain("blossom", Component::Concept),
    plain("leaf", Component::Concept),
    plain("leaves", Component::Concept),
    plain("plant", Component::Concept),
    plain("plants", Component::Concept),
    plain("bush", Component::Concept),
    plain("vines", Component::Concept),
    plain("rock", Component::Concept),
    plain("rocks", Component::Concept),
    plain("sand", Component::Concept),
    plain("moon", Component::Concept),
    plain("sun", Component::Concept),
    plain("star", Component::Concept),
    plain("stars", Component::Concept),
    plain("fog", Component::Concept),
    plain("mist", Component::Concept),
    plain("puddle", Component::Concept),
    plain("reflection", Component::Concept),
    plain("sunlight", Component::Concept),
    plain("moonlight", Component::Concept),
    plain("backlighting", Component::Concept),
    plain("spotlight", Component::Concept),
    plain("candle", Component::Concept),
    plain("lamp", Component::Concept),
    plain("lantern", Component::Concept),
    plain("bubbles", Component::Concept),
    plain("waves", Component::Concept),
    plain("snowflakes", Component::Concept),
    plain("confetti", Component::Concept),
    plain("focus", Component::Composition),
    // more garments and things worn
    detail("bandages", Component::Clothing, Region::Whole),
    detail("bandaid", Component::Clothing, Region::Whole),
    detail("strap", Component::Clothing, Region::Torso),
    detail("straps", Component::Clothing, Region::Torso),
    detail("suspenders", Component::Clothing, Region::Torso),
    detail("tights", Component::Clothing, Region::Legs),
    detail("shawl", Component::Clothing, Region::Back),
    detail("poncho", Component::Clothing, Region::Whole),
    detail("sarong", Component::Clothing, Region::Legs),
    detail("pareo", Component::Clothing, Region::Legs),
    detail("romper", Component::Clothing, Region::Whole),
    detail("nightgown", Component::Clothing, Region::Whole),
    detail("pajamas", Component::Clothing, Region::Whole),
    detail("wetsuit", Component::Clothing, Region::Whole),
    detail("kilt", Component::Clothing, Region::Legs),
    detail("scrunchie", Component::Accessory, Region::Hair),
    detail("barrette", Component::Accessory, Region::Hair),
    detail("bandana", Component::Accessory, Region::Head),
    detail("bonnet", Component::Accessory, Region::Head),
    detail("earmuffs", Component::Accessory, Region::Head),
    detail("chain", Component::Accessory, Region::None),
    detail("chains", Component::Accessory, Region::None),
    detail("harness", Component::Accessory, Region::Torso),
    detail("handcuffs", Component::Accessory, Region::Arms),
    detail("bangle", Component::Accessory, Region::Arms),
    detail("makeup", Component::Accessory, Region::Face),
    detail("lipstick", Component::Accessory, Region::Mouth),
    detail("eyeshadow", Component::Accessory, Region::Eyes),
    detail("eyeliner", Component::Accessory, Region::Eyes),
    detail("abs", Component::Character, Region::Torso),
    // Single-word tags relocated from the exact table: for a tag of one word the
    // "exact override" and "head noun" lookups are the same test, and as a head it
    // also claims the compounds built on it (`puffy nipples`, `large areolae`).
    occluder("blindfold", Component::Accessory, Region::Eyes),
    detail("eyepatch", Component::Accessory, Region::Eyes),
    // Measured, not assumed. Over 19,871 real prompts, `sunglasses` co-occurs with a
    // `<colour> eyes` tag at 1.10x the independent rate — the corpus does not treat it as
    // hiding the eyes, presumably because most are worn pushed up or drawn see-through. Only
    // the explicitly opaque form occludes. (`closed eyes` measures 0.23x, `covered eyes`
    // 0.27x and `blindfold` 0.14x, which is what an occluder actually looks like.)
    detail("sunglasses", Component::Accessory, Region::Eyes),
    detail("glasses", Component::Accessory, Region::Eyes),
    detail("squinting", Component::Expression, Region::Eyes),
    detail("crying", Component::Expression, Region::Face),
    occluder("gag", Component::Accessory, Region::Mouth),
    occluder("helmet", Component::Accessory, Region::Hair),
    state("collarbone", Component::Exposure, Region::Chest),
    state("navel", Component::Exposure, Region::Torso),
    state("midriff", Component::Exposure, Region::Torso),
    state("armpits", Component::Exposure, Region::Arms),
    state("cleavage", Component::Exposure, Region::Chest),
    state("underboob", Component::Exposure, Region::Chest),
    state("sideboob", Component::Exposure, Region::Chest),
    state("cameltoe", Component::Exposure, Region::Groin),
    state("barefoot", Component::Exposure, Region::Feet),
    plain("couple", Component::Cast),
    plain("group", Component::Cast),
    plain("portrait", Component::Composition),
    plain("profile", Component::Composition),
    plain("pov", Component::Composition),
    plain("foreshortening", Component::Composition),
    plain("perspective", Component::Composition),
    plain("cropped", Component::Composition),
    plain("sideways", Component::Composition),
    plain("fisheye", Component::Composition),
    plain("indoors", Component::Concept),
    plain("outdoors", Component::Concept),
    plain("scenery", Component::Concept),
    plain("nature", Component::Concept),
    plain("cityscape", Component::Concept),
    plain("landscape", Component::Concept),
    plain("day", Component::Concept),
    plain("night", Component::Concept),
    plain("sunset", Component::Concept),
    plain("sunrise", Component::Concept),
    plain("dusk", Component::Concept),
    plain("dawn", Component::Concept),
    plain("rain", Component::Concept),
    plain("snow", Component::Concept),
    plain("snowing", Component::Concept),
    plain("wind", Component::Concept),
    plain("underwater", Component::Concept),
    plain("monochrome", Component::Concept),
    plain("greyscale", Component::Concept),
    plain("grayscale", Component::Concept),
    plain("censored", Component::Concept),
    plain("uncensored", Component::Concept),
    detail("wariza", Component::Pose, Region::Legs),
    detail("seiza", Component::Pose, Region::Legs),
    detail("yokozuwari", Component::Pose, Region::Legs),
    detail("contrapposto", Component::Pose, Region::Whole),
    detail("curvy", Component::Character, Region::Whole),
    detail("petite", Component::Character, Region::Whole),
    detail("futanari", Component::Character, Region::Groin),
    detail("grin", Component::Expression, Region::Face),
    detail("smirk", Component::Expression, Region::Face),
    detail("frown", Component::Expression, Region::Face),
    detail("pout", Component::Expression, Region::Face),
    detail("angry", Component::Expression, Region::Face),
    detail("sad", Component::Expression, Region::Face),
    detail("happy", Component::Expression, Region::Face),
    detail("surprised", Component::Expression, Region::Face),
    detail("scared", Component::Expression, Region::Face),
    detail("worried", Component::Expression, Region::Face),
    detail("serious", Component::Expression, Region::Face),
    detail("nervous", Component::Expression, Region::Face),
    detail("confused", Component::Expression, Region::Face),
    detail("annoyed", Component::Expression, Region::Face),
    detail("embarrassed", Component::Expression, Region::Face),
    detail("expressionless", Component::Expression, Region::Face),
    detail("smug", Component::Expression, Region::Face),
    detail("ahegao", Component::Expression, Region::Face),
    detail("drooling", Component::Expression, Region::Mouth),
    detail("sweatdrop", Component::Expression, Region::Face),
    detail("sleepy", Component::Expression, Region::Face),
    detail("laughing", Component::Expression, Region::Face),
    detail("sleeping", Component::Expression, Region::Whole),
    state("nude", Component::Exposure, Region::Whole),
    state("topless", Component::Exposure, Region::Chest),
    state("bottomless", Component::Exposure, Region::Groin),
    state("undressing", Component::Exposure, Region::Whole),
    detail("hetero", Component::Action, Region::Groin),
    detail("yuri", Component::Action, Region::Groin),
    detail("yaoi", Component::Action, Region::Groin),
    detail("vaginal", Component::Action, Region::Groin),
    detail("anal", Component::Action, Region::Groin),
    detail("oral", Component::Action, Region::Mouth),
    detail("rape", Component::Action, Region::Groin),
    detail("interracial", Component::Action, Region::Whole),
    detail("holding", Component::Action, Region::Hands),
    detail("groping", Component::Action, Region::Hands),
    detail("fingering", Component::Action, Region::Hands),
    detail("bondage", Component::Action, Region::Whole),
    detail("bdsm", Component::Action, Region::Whole),
    detail("bound", Component::Action, Region::Arms),
    detail("restrained", Component::Action, Region::Whole),
    detail("spanked", Component::Action, Region::Back),
    detail("presenting", Component::Action, Region::Whole),
    detail("doggystyle", Component::Action, Region::Groin),
    detail("missionary", Component::Action, Region::Groin),
    detail("spooning", Component::Action, Region::Groin),
    detail("plap", Component::Action, Region::Groin),
    detail("strangling", Component::Action, Region::Neck),
    state("nipples", Component::Exposure, Region::Chest),
    state("areolae", Component::Exposure, Region::Chest),
    state("penis", Component::Exposure, Region::Groin),
    state("pussy", Component::Exposure, Region::Groin),
    state("anus", Component::Exposure, Region::Groin),
    state("testicles", Component::Exposure, Region::Groin),
    state("clitoris", Component::Exposure, Region::Groin),
    state("vulva", Component::Exposure, Region::Groin),
    state("uterus", Component::Exposure, Region::Groin),
    state("cervix", Component::Exposure, Region::Groin),
    state("perineum", Component::Exposure, Region::Groin),
    state("erection", Component::Exposure, Region::Groin),
    state("backboob", Component::Exposure, Region::Chest),
    state("skindentation", Component::Exposure, Region::Whole),
    state("kneepits", Component::Exposure, Region::Legs),
    plain("sweat", Component::Concept),
    plain("saliva", Component::Concept),
    plain("breath", Component::Concept),
    plain("precum", Component::Concept),
    detail("trembling", Component::Expression, Region::Whole),
    detail("twitching", Component::Expression, Region::Whole),
    detail("moaning", Component::Expression, Region::Mouth),
    detail("torogao", Component::Expression, Region::Face),
    detail("orgasm", Component::Expression, Region::Face),
    plain("heart", Component::Concept),
    plain("blurry", Component::Concept),
    plain("signature", Component::Concept),
    plain("sketch", Component::Concept),
    plain("comic", Component::Concept),
    detail("sleeveless", Component::Clothing, Region::Arms),
    detail("strapless", Component::Clothing, Region::Chest),
    detail("turtleneck", Component::Clothing, Region::Neck),
    detail("halterneck", Component::Clothing, Region::Neck),
    detail("highleg", Component::Clothing, Region::Groin),
    detail("frills", Component::Clothing, Region::Whole),
    detail("fishnets", Component::Clothing, Region::Legs),
    detail("denim", Component::Clothing, Region::Legs),
    detail("buttons", Component::Clothing, Region::Torso),
    detail("drawstring", Component::Clothing, Region::Torso),
    detail("maid", Component::Clothing, Region::Whole),
    detail("bald", Component::Character, Region::Hair),
    detail("fat", Component::Character, Region::Whole),
    detail("toned", Component::Character, Region::Whole),
    detail("fins", Component::Character, Region::Head),
    detail("tiptoes", Component::Pose, Region::Feet),
    detail("split", Component::Pose, Region::Legs),
    detail("folded", Component::Pose, Region::Legs),
    state("wet", Component::Concept, Region::Whole),
];

lazy_static::lazy_static! {
    static ref EXACT_INDEX: HashMap<&'static str, Assignment> = index(EXACT, Source::Exact);
    static ref HEAD2_INDEX: HashMap<&'static str, Assignment> = index(HEADS_2, Source::Head);
    static ref HEAD1_INDEX: HashMap<&'static str, Assignment> = index(HEADS_1, Source::Head);

    /// Prefixes, longest first, so `hands on ` is tried before `hand`.
    static ref PREFIXES: Vec<(&'static str, Assignment)> = {
        let mut rows: Vec<(&'static str, Assignment)> = PREFIX
            .iter()
            .map(|e| (e.key, to_assignment(e, Source::Prefix)))
            .collect();
        rows.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.0.cmp(b.0)));
        rows
    };
}

fn to_assignment(entry: &Entry, source: Source) -> Assignment {
    Assignment {
        component: entry.component,
        secondary: entry.secondary,
        region: entry.region,
        role: entry.role,
        source,
    }
}

fn index(entries: &'static [Entry], source: Source) -> HashMap<&'static str, Assignment> {
    entries.iter().map(|e| (e.key, to_assignment(e, source))).collect()
}

/// The component a facet id belongs to.
///
/// Reuse rather than restatement: `facets.rs` already knows that `blonde hair` and `white
/// dress` are different families, and this only says which slot each family fills.
fn component_of_facet(facet_id: &str) -> Option<Assignment> {
    let assignment = |c, r| Some(Assignment::new(c, r, Role::Detail, Source::Facet));
    match facet_id {
        "color:hair" | "style:hair" | "length:hair" => assignment(Component::Character, Region::Hair),
        "color:eyes" | "color:pupils" => assignment(Component::Character, Region::Eyes),
        "size:breasts" => assignment(Component::Character, Region::Chest),
        "tone:skin" => assignment(Component::Character, Region::Whole),
        "species:ears" => assignment(Component::Character, Region::Head),
        "species:tail" => assignment(Component::Character, Region::Back),
        "species:girl" => assignment(Component::Character, Region::Whole),
        "color:wings" | "color:horns" | "color:feathers" | "color:nails" => {
            assignment(Component::Character, Region::Whole)
        }
        "count:cast" => Some(Assignment::new(
            Component::Cast,
            Region::None,
            Role::None,
            Source::Facet,
        )),
        "color:background" | "color:theme" => {
            Some(Assignment::new(Component::Concept, Region::None, Role::None, Source::Facet))
        }
        // Everything else in the colour families is a garment or an accessory, and
        // `facets::COLOURED` is where that list is maintained.
        other if facets::head_of(other).is_some() => {
            assignment(Component::Clothing, Region::Whole)
        }
        _ => None,
    }
}

/// The component an [`identity`] group stands for.
///
/// `count` is handled before this is ever consulted — `identity_group_of` answers "should a
/// wildcard drop this", which lumps cast size in with appearance, and the recombiner needs
/// them apart.
fn component_of_identity(group: &str) -> Option<Assignment> {
    let assignment = |r| Some(Assignment::new(Component::Character, r, Role::Detail, Source::Identity));
    match group {
        "hair" => assignment(Region::Hair),
        "eyes" => assignment(Region::Eyes),
        "kemonomimi" => assignment(Region::Head),
        "body" => assignment(Region::Whole),
        "skin" => assignment(Region::Whole),
        _ => None,
    }
}

lazy_static::lazy_static! {
    static ref ALL_IDENTITY_GROUPS: Vec<String> = identity::all_group_ids();
}

/// Bare gerunds that are a pose on their own, with no object.
///
/// `standing` is a pose; `standing on one leg` is caught by the same rule because the head
/// test runs on the first word. `holding` never appears bare, so it lives in the prefix
/// table instead.
const POSE_GERUNDS: &[(&str, Region)] = &[
    ("standing", Region::Whole),
    ("sitting", Region::Whole),
    ("lying", Region::Whole),
    ("kneeling", Region::Legs),
    ("squatting", Region::Legs),
    ("crouching", Region::Legs),
    ("leaning", Region::Whole),
    ("bending", Region::Whole),
    ("straddling", Region::Legs),
    ("jumping", Region::Whole),
    ("running", Region::Whole),
    ("walking", Region::Whole),
    ("dancing", Region::Whole),
    ("stretching", Region::Whole),
    ("floating", Region::Whole),
    ("kneepit", Region::Legs),
];

/// Verbs that make a tag an action rather than a pose.
const ACTION_GERUNDS: &[&str] = &[
    "eating", "drinking", "reading", "writing", "playing", "cooking", "smoking", "waving",
    "kissing", "licking", "biting", "sucking", "riding", "fighting", "shooting", "swimming",
    "bathing", "cleaning", "opening", "closing", "throwing", "catching", "pulling", "lifting",
    "adjusting", "removing", "wearing", "brushing", "petting", "feeding", "singing",
    // The prefix table ends every entry with a space so `holding cup` matches, which left the
    // bare verb unclaimed. An outside taxonomy listed all of these as actions and this
    // lexicon had none of them.
    "pointing", "carrying", "reaching", "flying", "wading", "waving", "grabbing", "hugging",
    "touching", "covering", "aiming", "pouring", "typing", "texting", "sleeping", "resting",
];

/// Trailing `(qualifier)` groups danbooru uses to disambiguate a name.
///
/// `pom pom (clothes)` and `star (symbol)` say what kind of thing they are in the
/// qualifier, which is more reliable than the noun in front of it.
const PAREN_QUALIFIERS: &[(&str, Component)] = &[
    ("(clothes)", Component::Clothing),
    ("(clothing)", Component::Clothing),
    ("(cosplay)", Component::Clothing),
    ("(symbol)", Component::Concept),
    ("(larger)", Component::Character),
    ("(smaller)", Component::Character),
    ("(object)", Component::Concept),
    ("(pose)", Component::Pose),
    ("(gesture)", Component::Pose),
];

/// Garment states that read as exposure: `skirt lift`, `panty pull`, `clothes aside`.
const EXPOSURE_SUFFIXES: &[&str] = &[" lift", " pull", " aside", " tug", " slip"];

/// Marks a character carries for good, wherever on the body they sit. Without these the
/// head-noun rule files `scar on face` under the face (an expression), the `arm ` prefix makes
/// `arm tattoo` a pose, and `scar on cheek`, `whisker markings` and `stitches` stay unplaced;
/// recombined, such a mark then leaves its character and lands on another (user, 2026-10-09).
/// Checked before the prefixes, which they must beat.
const MARK_PREFIXES: &[&str] = &["scar on ", "scar across ", "scar over ", "scar under ", "scars on "];
const MARK_SUFFIXES: &[&str] = &[
    " tattoo", " tattoos", " scar", " scars", " markings", " marking", " birthmark", " stitches",
];
const MARK_WORDS: &[&str] = &["scars", "stitches", "markings", "birthmark", "prosthesis", "facial mark"];
/// A bandaid is a mark where it patches a scrape (face, knee, arm); over the nipples or the crotch it
/// stands in for clothing, and stays with the head noun.
const BANDAID_COVERS: &[&str] = &["pussy", "nipple", "nipples", "crotch", "ass", "breast", "breasts", "penis", "anus"];

fn is_mark(tag: &str) -> bool {
    if tag.starts_with("no ") {
        return false;
    }
    if let Some(spot) = tag.strip_prefix("bandaid on ").or_else(|| tag.strip_prefix("bandaids on ")) {
        return !BANDAID_COVERS.contains(&spot);
    }
    MARK_WORDS.contains(&tag)
        || MARK_PREFIXES.iter().any(|p| tag.starts_with(p))
        || MARK_SUFFIXES.iter().any(|s| tag.ends_with(s))
        || tag.starts_with("prosthetic ")
}

/// Every literal tag the lexicon marks with this region and role.
///
/// The conflict rules say "any eyes occluder"; the ComfyUI node only understands literal tag
/// names. Exporting a rule therefore means enumerating what the shorthand stands for, and
/// these tables are the only place that knows.
///
/// Head-noun entries are included because each key is also a valid tag on its own — `gagged`
/// is both the suffix that claims `ball-gagged` and a tag people write.
pub fn tags_marked(region: Region, role: Role) -> Vec<&'static str> {
    let mut found: Vec<&'static str> = [EXACT, HEADS_2, HEADS_1]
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
///
/// A rule that says "any clothing" has to become a list of nouns for the ComfyUI node, which
/// knows nothing about components. Only the head tables are consulted: an exact entry is one
/// specific tag, not a noun that other tags are built from.
pub fn heads_of(component: Component) -> Vec<&'static str> {
    let mut found: Vec<&'static str> = [HEADS_2, HEADS_1]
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
        return Assignment::new(Component::Quality, Region::None, Role::None, Source::Quality);
    }
    // `@name` is how Anima is told an artist. No dictionary lists those handles, and nothing
    // in a picture is spelled with an `@`.
    if tag.starts_with('@') {
        return Assignment::new(Component::Quality, Region::None, Role::None, Source::Quality);
    }
    // A tag that is nothing but a parenthesised group is a style or artist trigger rather
    // than anything in the picture — `(quasarcake)` appeared on every prompt of the corpus
    // this lexicon was measured against.
    if tag.starts_with('(') && tag.ends_with(')') {
        return Assignment::new(Component::Quality, Region::None, Role::None, Source::Quality);
    }

    // 1 — heads that lie.
    if let Some(found) = EXACT_INDEX.get(tag) {
        return *found;
    }

    // 1b — a mark of the character, before any prefix can claim it.
    if is_mark(tag) {
        return Assignment::new(Component::Character, Region::Whole, Role::Detail, Source::Morphology);
    }

    // 2 — the head-final assumption breaks.
    for (prefix, found) in PREFIXES.iter() {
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
        if let Some(found) = HEAD2_INDEX.get(two.as_str()) {
            return *found;
        }
    }
    if let Some(found) = last.and_then(|w| HEAD1_INDEX.get(w)) {
        return *found;
    }

    // 4 — morphology.
    if identity::head_count(tag) {
        return Assignment::new(Component::Cast, Region::None, Role::None, Source::Morphology);
    }
    if identity::species_person(tag) {
        return Assignment::new(Component::Character, Region::Whole, Role::Detail, Source::Morphology);
    }
    let first = tag.split(' ').next().unwrap_or(tag);
    if let Some((_, region)) = POSE_GERUNDS.iter().find(|(w, _)| *w == first) {
        return Assignment::new(Component::Pose, *region, Role::Detail, Source::Morphology);
    }
    if ACTION_GERUNDS.contains(&first) {
        return Assignment::new(Component::Action, Region::Hands, Role::Detail, Source::Morphology);
    }
    if let Some((_, component)) = PAREN_QUALIFIERS.iter().find(|(q, _)| tag.ends_with(q)) {
        return Assignment::new(*component, Region::None, Role::None, Source::Morphology);
    }
    if EXPOSURE_SUFFIXES.iter().any(|s| tag.ends_with(s)) {
        return Assignment::new(Component::Exposure, Region::Whole, Role::State, Source::Morphology);
    }

    // 5 — what facets.rs and identity.rs already know.
    if let Some(found) = facets::facet_of(tag).and_then(component_of_facet) {
        return found;
    }
    if let Some(found) = identity::identity_group_of(tag, &ALL_IDENTITY_GROUPS)
        .and_then(component_of_identity)
    {
        return found;
    }

    // 6 — the dictionary, for the names no rule can predict.
    if let Some(dict) = dict {
        let judgement = dict.classify(tag);
        match judgement.category {
            TagCategory::Character | TagCategory::Copyright => {
                return Assignment::new(Component::Character, Region::None, Role::Detail, Source::Dict);
            }
            TagCategory::Artist | TagCategory::Meta | TagCategory::Quality | TagCategory::Syntax => {
                return Assignment::new(Component::Quality, Region::None, Role::None, Source::Dict);
            }
            _ => {}
        }
    }

    Assignment::new(Component::Unclassified, Region::None, Role::None, Source::None)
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
        // Ends in `shoulders`, but it says what is *not* covered.
        assert_eq!(of("bare shoulders").component, Component::Exposure);
        // Ends in `ornament`, but it is worn on the hair — and belongs to both.
        let ornament = of("hair ornament");
        assert_eq!(ornament.component, Component::Accessory);
        assert_eq!(ornament.secondary, Some(Component::Character));
        assert_eq!(ornament.region, Region::Hair);
        // Ends in `ears`, and is genuinely character rather than something worn.
        assert_eq!(of("cat ears").component, Component::Character);
        // Ends in `background`, and is scene rather than a colour of anything.
        assert_eq!(of("white background").component, Component::Concept);
        // Ends in `eyes`, but it is an expression that *hides* them.
        let covered = of("covered eyes");
        assert_eq!(covered.component, Component::Expression);
        assert_eq!(covered.role, Role::Occluder);
    }

    #[test]
    fn marks_belong_to_the_character_wherever_they_sit() {
        for tag in [
            "scar on face", "scar on cheek", "scar across eye", "arm tattoo", "leg tattoo", "whisker markings",
            "body markings", "stitches", "bandaid on face", "scar", "tattoo", "prosthetic arm",
        ] {
            assert_eq!(of(tag).component, Component::Character, "{tag}");
        }
        // a bandaid over the nipples covers, it is no scrape; a tag saying there is none is no mark
        assert_ne!(of("bandaid on pussy").component, Component::Character);
        assert_ne!(of("no tattoo").component, Component::Character);
        // what is done to a body part is not a mark of it
        assert_eq!(of("arm up").component, Component::Pose);
        assert_eq!(of("hand on own face").component, Component::Pose);
    }

    #[test]
    fn prefix_rules_beat_the_head_noun() {
        // Would otherwise be classified by `head`, `viewer` and `behind`.
        assert_eq!(of("hand on own head").component, Component::Pose);
        assert_eq!(of("looking at viewer").component, Component::Expression);
        assert_eq!(of("from behind").component, Component::Composition);
        assert_eq!(of("holding umbrella").component, Component::Action);
        // ...and the longest prefix wins.
        assert_eq!(of("hands on hips").component, Component::Pose);
    }

    #[test]
    fn exact_entries_beat_prefixes() {
        // `open ` would make this exposure; it is an expression.
        assert_eq!(of("open mouth").component, Component::Expression);
        assert_eq!(of("open shirt").component, Component::Exposure);
    }

    #[test]
    fn expression_vocabulary_is_positive_not_just_identitys_exceptions() {
        // `identity.rs` can only decline to call these eye colour. Here they are assigned.
        for tag in [
            "smile", "blush", "closed eyes", "narrowed eyes", "tears", "ahegao",
            "open mouth", "crying", "expressionless",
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
        // The details that a rule will drop, reached from the same region.
        for tag in ["red eyes", "green pupils", "heterochromia"] {
            let a = of(tag);
            assert_eq!(a.region, Region::Eyes, "{tag}");
            assert_eq!(a.role, Role::Detail, "{tag}");
        }
        // A plain `mask` is not one: see the note on its lexicon entry.
        assert_ne!(of("mask").role, Role::Occluder);
        assert_eq!(of("mouth mask").role, Role::Occluder);
        assert_eq!(of("covered mouth").role, Role::Occluder);

        // Deliberate non-occluders. `eyepatch`, `one eye closed` and `wink` leave the other
        // eye visible; `sunglasses` is here on the evidence rather than the reasoning — the
        // corpus pairs it with eye colour at the independent rate (see the note on its entry).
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
        // Every stage but the last is pure string work, so `dict: None` changes nothing here.
        for tag in ["white shirt", "blonde hair", "1girl", "from above", "smile", "masterpiece"] {
            assert_ne!(of(tag).component, Component::Unclassified, "{tag}");
        }
        // Only the names fall through, and they fall through to a bucket that is held
        // verbatim rather than mangled.
        assert_eq!(of("hatsune miku").component, Component::Unclassified);
    }

    #[test]
    fn quality_and_syntax_never_reach_the_tables() {
        assert_eq!(of("masterpiece").component, Component::Quality);
        assert_eq!(of("best quality").component, Component::Quality);
        assert_eq!(of("<lora:foo:1.0>").component, Component::Quality);
        assert_eq!(of("@shim 46").component, Component::Quality, "an Anima artist handle");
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
        // Hair style, eye shape, skin and body marks define the girl; a swapped character must
        // take them along, so none may land in pose, exposure or unclassified.
        for tag in ["crossed bangs", "bangs pinned back", "braid over shoulder", "bun with braided base", "jitome",
                    "shiny-skin", "alternate skin color", "mole on collarbone", "mole under mouth", "mole beside eye",
                    "blunt bangs", "very long hair", "tareme", "large breasts", "red eyes", "jimiko", "mojo"] {
            assert_eq!(assign(tag, None).component, Component::Character, "{tag}");
        }
        // The general prefix rules still hold for what they were written for.
        assert_eq!(assign("crossed legs", None).component, Component::Pose);
        // An ornament stays an accessory; only a character that binds it takes it along
        // (see `bindings`).
        assert_eq!(assign("hair ribbon", None).component, Component::Accessory);
        assert_eq!(assign("kanzashi", None).component, Component::Accessory);
    }

    #[test]
    fn the_occluders_can_be_enumerated() {
        // What an exported rule has to spell out, since the node knows only literal tags.
        let eyes = tags_marked(Region::Eyes, Role::Occluder);
        for expected in ["closed eyes", "covered eyes", "blindfold", "hair over eyes"] {
            assert!(eyes.contains(&expected), "{expected} missing from {eyes:?}");
        }
        // The deliberate non-occluders stay out.
        for excluded in [
            "eyepatch", "one eye closed", "wink", "sunglasses", "half-closed eyes",
            "hair over one eye",
        ] {
            assert!(!eyes.contains(&excluded), "{excluded} should not be an occluder");
        }
        assert!(!tags_marked(Region::Mouth, Role::Occluder).is_empty());
        assert!(tags_marked(Region::Feet, Role::Occluder).is_empty());
    }

    #[test]
    fn no_table_lists_a_key_twice() {
        for (name, table) in [("exact", EXACT), ("heads2", HEADS_2), ("heads1", HEADS_1), ("prefix", PREFIX)] {
            let mut keys: Vec<&str> = table.iter().map(|e| e.key).collect();
            keys.sort_unstable();
            let before = keys.len();
            keys.dedup();
            assert_eq!(before, keys.len(), "duplicate key in the {name} table");
        }
    }
}
