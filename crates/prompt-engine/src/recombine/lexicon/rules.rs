//! Static lexicon lookup tables and morphological classification helpers.

use std::collections::HashMap;
use std::sync::LazyLock;

use super::{Assignment, Component, Region, Role, Source};
use crate::workshop::identity;

/// A row in one of the three lookup tables.
pub(super) struct Entry {
    pub key: &'static str,
    pub component: Component,
    pub region: Region,
    pub role: Role,
    pub secondary: Option<Component>,
}

pub(super) const fn detail(key: &'static str, component: Component, region: Region) -> Entry {
    Entry {
        key,
        component,
        region,
        role: Role::Detail,
        secondary: None,
    }
}

/// A tag that hides its region, so the region's details stop being renderable.
pub(super) const fn occluder(key: &'static str, component: Component, region: Region) -> Entry {
    Entry {
        key,
        component,
        region,
        role: Role::Occluder,
        secondary: None,
    }
}

/// A state of the region rather than a description of it.
pub(super) const fn state(key: &'static str, component: Component, region: Region) -> Entry {
    Entry {
        key,
        component,
        region,
        role: Role::State,
        secondary: None,
    }
}

/// A tag with no region — framing, setting, quality.
pub(super) const fn plain(key: &'static str, component: Component) -> Entry {
    Entry {
        key,
        component,
        region: Region::None,
        role: Role::None,
        secondary: None,
    }
}

const fn also(entry: Entry, secondary: Component) -> Entry {
    Entry {
        secondary: Some(secondary),
        ..entry
    }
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
pub(super) const EXACT: &[Entry] = &[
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
    detail(
        "eyes visible through hair",
        Component::Character,
        Region::Eyes,
    ),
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
    also(
        detail("cat ears", Component::Character, Region::Head),
        Component::Accessory,
    ),
    detail("flat chest", Component::Character, Region::Chest),
    detail("wide hips", Component::Character, Region::Torso),
    detail("narrow waist", Component::Character, Region::Torso),
    detail("thick thighs", Component::Character, Region::Legs),
    detail("muscular female", Component::Character, Region::Whole),
    detail("toned female", Component::Character, Region::Whole),
    detail("toned male", Component::Character, Region::Whole),
    // --- accessories worn on the hair ---------------------------------------------------------
    also(
        detail("hair ornament", Component::Accessory, Region::Hair),
        Component::Character,
    ),
    also(
        detail("hair bow", Component::Accessory, Region::Hair),
        Component::Character,
    ),
    also(
        detail("hair ribbon", Component::Accessory, Region::Hair),
        Component::Character,
    ),
    also(
        detail("hair flower", Component::Accessory, Region::Hair),
        Component::Character,
    ),
    also(
        detail("hairclip", Component::Accessory, Region::Hair),
        Component::Character,
    ),
    also(
        detail("hairpin", Component::Accessory, Region::Hair),
        Component::Character,
    ),
    also(
        detail("hairband", Component::Accessory, Region::Hair),
        Component::Character,
    ),
    // Anything worn *in* the hair reaches `identity`'s hair group before the accessory
    // tables, because that group claims any tag containing "hair". Without these, a
    // `black hairband` came back as part of the character and travelled with a swap.
    also(
        detail("hair tie", Component::Accessory, Region::Hair),
        Component::Character,
    ),
    // No head noun to give it away; it came back unclassified from the tag screening prompts.
    also(
        detail("kanzashi", Component::Accessory, Region::Hair),
        Component::Character,
    ),
    also(
        detail("hair bobbles", Component::Accessory, Region::Hair),
        Component::Character,
    ),
    also(
        detail("hair tubes", Component::Accessory, Region::Hair),
        Component::Character,
    ),
    also(
        detail("hair stick", Component::Accessory, Region::Hair),
        Component::Character,
    ),
    also(
        detail("hair rings", Component::Accessory, Region::Hair),
        Component::Character,
    ),
    also(
        detail("hair scrunchie", Component::Accessory, Region::Hair),
        Component::Character,
    ),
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
pub(super) const PREFIX: &[Entry] = &[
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
pub(super) const HEADS_2: &[Entry] = &[
    also(
        detail("hair ornament", Component::Accessory, Region::Hair),
        Component::Character,
    ),
    also(
        detail("hair ribbon", Component::Accessory, Region::Hair),
        Component::Character,
    ),
    also(
        detail("hair bow", Component::Accessory, Region::Hair),
        Component::Character,
    ),
    also(
        detail("hair flower", Component::Accessory, Region::Hair),
        Component::Character,
    ),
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
pub(super) use super::heads::HEADS_1;

pub(super) static EXACT_INDEX: LazyLock<HashMap<&'static str, Assignment>> =
    LazyLock::new(|| index(EXACT, Source::Exact));
pub(super) static HEAD2_INDEX: LazyLock<HashMap<&'static str, Assignment>> =
    LazyLock::new(|| index(HEADS_2, Source::Head));
pub(super) static HEAD1_INDEX: LazyLock<HashMap<&'static str, Assignment>> =
    LazyLock::new(|| index(HEADS_1, Source::Head));

/// Prefixes, longest first, so `hands on ` is tried before `hand`.
pub(super) static PREFIXES: LazyLock<Vec<(&'static str, Assignment)>> = LazyLock::new(|| {
    let mut rows: Vec<(&'static str, Assignment)> = PREFIX
        .iter()
        .map(|e| (e.key, to_assignment(e, Source::Prefix)))
        .collect();
    rows.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.0.cmp(b.0)));
    rows
});

pub(super) static ALL_IDENTITY_GROUPS: LazyLock<Vec<String>> =
    LazyLock::new(identity::all_group_ids);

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
    entries
        .iter()
        .map(|e| (e.key, to_assignment(e, source)))
        .collect()
}

/// The component a facet id belongs to.
pub(super) fn component_of_facet(facet_id: &str) -> Option<Assignment> {
    let assignment = |c, r| Some(Assignment::new(c, r, Role::Detail, Source::Facet));
    match facet_id {
        "color:hair" | "style:hair" | "length:hair" => {
            assignment(Component::Character, Region::Hair)
        }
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
        "color:background" | "color:theme" => Some(Assignment::new(
            Component::Concept,
            Region::None,
            Role::None,
            Source::Facet,
        )),
        other if crate::workshop::facets::head_of(other).is_some() => {
            assignment(Component::Clothing, Region::Whole)
        }
        _ => None,
    }
}

/// The component an `identity` group stands for.
pub(super) fn component_of_identity(group: &str) -> Option<Assignment> {
    let assignment = |r| {
        Some(Assignment::new(
            Component::Character,
            r,
            Role::Detail,
            Source::Identity,
        ))
    };
    match group {
        "hair" => assignment(Region::Hair),
        "eyes" => assignment(Region::Eyes),
        "kemonomimi" => assignment(Region::Head),
        "body" => assignment(Region::Whole),
        "skin" => assignment(Region::Whole),
        _ => None,
    }
}

/// Bare gerunds that are a pose on their own, with no object.
pub(super) const POSE_GERUNDS: &[(&str, Region)] = &[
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
pub(super) const ACTION_GERUNDS: &[&str] = &[
    "eating",
    "drinking",
    "reading",
    "writing",
    "playing",
    "cooking",
    "smoking",
    "waving",
    "kissing",
    "licking",
    "biting",
    "sucking",
    "riding",
    "fighting",
    "shooting",
    "swimming",
    "bathing",
    "cleaning",
    "opening",
    "closing",
    "throwing",
    "catching",
    "pulling",
    "lifting",
    "adjusting",
    "removing",
    "wearing",
    "brushing",
    "petting",
    "feeding",
    "singing",
    "pointing",
    "carrying",
    "reaching",
    "flying",
    "wading",
    "waving",
    "grabbing",
    "hugging",
    "touching",
    "covering",
    "aiming",
    "pouring",
    "typing",
    "texting",
    "sleeping",
    "resting",
];

/// Trailing `(qualifier)` groups danbooru uses to disambiguate a name.
pub(super) const PAREN_QUALIFIERS: &[(&str, Component)] = &[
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
pub(super) const EXPOSURE_SUFFIXES: &[&str] = &[" lift", " pull", " aside", " tug", " slip"];

const MARK_PREFIXES: &[&str] = &[
    "scar on ",
    "scar across ",
    "scar over ",
    "scar under ",
    "scars on ",
];
const MARK_SUFFIXES: &[&str] = &[
    " tattoo",
    " tattoos",
    " scar",
    " scars",
    " markings",
    " marking",
    " birthmark",
    " stitches",
];
const MARK_WORDS: &[&str] = &[
    "scars",
    "stitches",
    "markings",
    "birthmark",
    "prosthesis",
    "facial mark",
];
const BANDAID_COVERS: &[&str] = &[
    "pussy", "nipple", "nipples", "crotch", "ass", "breast", "breasts", "penis", "anus",
];

pub(super) fn is_head_count(tag: &str) -> bool {
    let digits = tag.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return false;
    }
    let rest = tag[digits..].trim_start_matches('+');
    matches!(rest, "girl" | "girls" | "boy" | "boys" | "other" | "others")
}

const SPECIES: &[&str] = &[
    "cat",
    "dog",
    "fox",
    "wolf",
    "rabbit",
    "bunny",
    "mouse",
    "rat",
    "bear",
    "bird",
    "deer",
    "goat",
    "horse",
    "sheep",
    "cow",
    "pig",
    "squirrel",
    "tiger",
    "lion",
    "panther",
    "leopard",
    "weasel",
    "raccoon",
    "ferret",
    "otter",
    "snake",
    "shark",
    "fish",
    "orca",
    "dolphin",
    "whale",
    "penguin",
    "owl",
    "crow",
    "bat",
    "moth",
    "butterfly",
    "bee",
    "spider",
    "frog",
    "crab",
    "dragon",
    "demon",
    "ghost",
    "oni",
    "angel",
    "succubus",
    "vampire",
    "mermaid",
    "harpy",
    "centaur",
    "slime",
    "plant",
    "robot",
    "android",
    "alien",
    "monkey",
    "elf",
    "dwarf",
    "orc",
    "goblin",
    "fairy",
    "lamia",
    "dinosaur",
    "insect",
    "monster",
];

pub(super) fn is_species_person(tag: &str) -> bool {
    for suffix in [" girl", " boy", " man", " woman"] {
        if let Some(head) = tag.strip_suffix(suffix) {
            if SPECIES.contains(&head) {
                return true;
            }
        }
    }
    false
}

pub(super) fn is_mark(tag: &str) -> bool {
    if tag.starts_with("no ") {
        return false;
    }
    if let Some(spot) = tag
        .strip_prefix("bandaid on ")
        .or_else(|| tag.strip_prefix("bandaids on "))
    {
        return !BANDAID_COVERS.contains(&spot);
    }
    MARK_WORDS.contains(&tag)
        || MARK_PREFIXES.iter().any(|p| tag.starts_with(p))
        || MARK_SUFFIXES.iter().any(|s| tag.ends_with(s))
        || tag.starts_with("prosthetic ")
}
