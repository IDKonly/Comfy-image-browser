//! Tags that cannot coexist, and what to do about it.
//!
//! Swapping a character in is what creates most conflicts. A character block carries every
//! canonical appearance tag — `1girl, black hair, white hair, multicolored hair, red eyes,
//! medium breasts, absurdly long hair, ahoge` — and dropping that into a scene that already
//! says `covered eyes` gives the model two instructions it cannot both follow. It renders the
//! covering *and* tries to render red eyes: eyes showing through the object, or a second face
//! painted over the first.
//!
//! ## Why this is a region problem, not a tag problem
//!
//! Written tag-by-tag, occlusion is N² rules. Written in terms of [`Region`] and [`Role`] it
//! is one: *an occluder invalidates its region's details*. So the vocabulary in
//! [`super::lexicon`] declares which tags occlude, and adding coverage means adding a word
//! there rather than a rule here.
//!
//! ## Where the evidence comes from, and where it stops
//!
//! Some of these rules are measurable. `crate::wildcard::tests::conflict_evidence` compares
//! each one against two corpora, split by whether the prompt names a character. The result is
//! that **the two families of rule rest on completely different footing**, and the
//! [`Evidence`] on each rule records which:
//!
//! - **Exclusivity, cast and state** rules measure cleanly and agree across both corpora.
//!   `standing` vs `sitting` is 0.02–0.04, `indoors` vs `outdoors` is 0.00, `solo` vs
//!   `hetero` is 0.00–0.01. These are as close to proven as this gets.
//! - **Occlusion** rules do not measure. 82% of the raw corpus names a character, and a
//!   prompt that names a character does not spell out that character's appearance — so the
//!   appearance tag is missing for a reason that has nothing to do with the occluder.
//!   `closed eyes` vs eye colour reads 0.20 on that stratum but 0.39 on prompts that do
//!   describe, and 0.78 on the curated corpus whose prompts are complete. The arithmetic was
//!   mostly measuring the bias.
//!
//! So occlusion is **curated**: established from how the model behaves, not from how the
//! corpus is written. That is not a weakness to apologise for — it is the only sound way to
//! encode "these two tags fight inside the model", which is a fact about the model and was
//! never going to be visible in tag statistics. What the measurement is good for is catching
//! a curated rule that is actively *wrong*: `sunglasses` sits at 0.94–1.14 across both
//! corpora and both strata, which is why it ships off.
//!
//! ## What the renders said
//!
//! The curated rules have since been checked the only way they can be — by rendering real
//! prompts with the victim left in and with the rule applied (`super::benchmark`). Closed and
//! covered eyes, masked mouths and gloved nails all failed far more often with the victim in,
//! and those rules carry [`Evidence::Rendered`]. `from behind`, `hood up` and
//! `half-closed eyes` made no difference at all, so the rule ships off or the lexicon stopped
//! calling the tag a covering.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::super::facets;
use super::decompose::{decompose_line, PlacedTag};
use super::lexicon::{Component, Region, Role};
use super::outfits;

/// When a rule fires, relative to the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Something hides a region, so the region's details are unrenderable. Runs first: it
    /// removes tags the later families would otherwise have to reason about.
    Occlusion,
    /// A state that contradicts the presence of something — `nude` beside a dress.
    State,
    /// One slot, several incompatible fillers — two shirt colours, two hair lengths.
    Exclusivity,
    Cast,
    Framing,
}

/// What the rule rests on. Shown in the UI and written into any export, because a rule
/// derived from measurement and a rule derived from judgement should not look alike.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum Evidence {
    /// Established by hand. Either the corpus cannot speak to it, or the fact is about the
    /// model rather than about how prompts are written.
    Curated,
    /// Agreed across both corpora. The ratios are observed co-occurrence over what
    /// independence predicts, so smaller is stronger.
    Measured { raw: f32, keep: f32 },
    /// Rendered and scored blind in the conflict benchmark: the share of renders that failed
    /// with both tags in the prompt, and with the rule applied, over `pairs` real prompts. The
    /// only kind of evidence that speaks about the model rather than about how prompts are
    /// written.
    Rendered { conflict: f32, resolved: f32, pairs: u16 },
    /// Measured and *rejected*. Kept in the table with its numbers so nobody re-adds it, and
    /// shipped off by default.
    Contradicted { raw: f32, keep: f32 },
}

impl Evidence {
    /// Whether the evidence argues against the rule. Such a rule stays listed, off.
    ///
    /// For a benchmark result that means the rule removed less than 15 points of failures —
    /// the same bar the benchmark page applies before calling a rule supported.
    pub fn rejects(&self) -> bool {
        match self {
            Evidence::Contradicted { .. } => true,
            Evidence::Rendered { conflict, resolved, .. } => conflict - resolved < 0.15,
            Evidence::Curated | Evidence::Measured { .. } => false,
        }
    }
}

/// Which tags to keep, when several fill one slot.
#[derive(Debug, Clone, Copy)]
pub enum Cond {
    Tag(&'static str),
    AnyTag(&'static [&'static str]),
    /// Any tag whose **head noun** is in this list. `black thighhighs` answers to
    /// `thighhighs`, which is what a garment rule almost always means — a rule written
    /// against whole tags would need every colour of every garment spelled out.
    AnyHead(&'static [&'static str]),
    /// Any tag the lexicon gave this region and role.
    Marked { region: Region, role: Role },
    Component(Component),
    /// At least `n` distinct *hues* on one head noun. `multicolored hair` is not a hue, so a
    /// two-tone character trips this at three colours rather than two.
    HueCount { head: &'static str, at_least: u8 },
    All(&'static [Cond]),
    // `Any` and `Not` are part of the vocabulary — `holds` evaluates them and the extended
    // export writes them — but no curated rule needs one yet: an exception is written as the
    // rule's `except`, which exports as a single `unless` rather than a `not` repeated on
    // every alternative.
    #[cfg_attr(not(test), allow(dead_code))]
    Any(&'static [Cond]),
    Not(&'static Cond),
    /// Anyone besides the girl: a second count, a partner, part of someone else (see
    /// [`super::solo`]). What keeps `solo` from being written into a prompt that has company.
    SomeoneElse,
}

#[derive(Debug, Clone, Copy)]
pub enum Act {
    /// Drop every `Detail` tag in this region. The generative one: adding an occluder to the
    /// lexicon extends this rule for free.
    ///
    /// No curated rule uses it today. The renders settled each occlusion rule on an explicit
    /// list — `smile` has to survive a mask, `half-closed eyes` turned out harmless — and a
    /// whole region's details is wider than any of those lists. It stays for a rule that is
    /// genuinely about the whole region, and the resolver, the UI and the export all handle it.
    #[cfg_attr(not(test), allow(dead_code))]
    DropRegionDetails(Region),
    DropTags(&'static [&'static str]),
    /// Drop every `<colour> <head>` for this head noun.
    DropColoursOf(&'static str),
    /// Keep the first of these present, drop the rest. **Ordered most specific first**, so
    /// `wariza` survives and the `sitting` beside it does not.
    KeepFirstOf(&'static [&'static str]),
    /// Keep at most `max` hues on one head noun, `max + 1` when a multicolour marker
    /// (`two-tone`, `gradient`) licenses another.
    KeepHues { head: &'static str, max: u8 },
    /// Keep one of these present, chosen at random, and drop the rest. For tags that exclude
    /// each other with no reason to prefer either: the renders showed the model drawing one and
    /// silently losing the other, and which one it lost was not the prompt's to say.
    ///
    /// Random per prompt, not per call: the choice is seeded by the rule and the prompt's tags,
    /// so resolving the same prompt twice gives the same answer and a batch of prompts splits
    /// between the options.
    PickOne(&'static [&'static str]),
    /// When tags from both sides are present, keep one side whole, chosen at random as
    /// `PickOne` chooses, and drop what is present of the other. For a tag against a group whose
    /// members agree with each other — `straight-on` against `profile` / `from side` /
    /// `looking back`, any of which may stand together.
    PickSide(&'static [&'static str], &'static [&'static str]),
    /// One value of a single-valued attribute, chosen among *clusters*: each cluster is one value
    /// together with the tags that refine it (`sitting` with `wariza`, `outdoors` with `beach`).
    /// Tags from two or more clusters exclude each other, and one cluster is kept at random as
    /// `PickOne` chooses; tags inside one cluster agree. With `specific`, the kept cluster keeps
    /// only its most specific tag present (each cluster is listed specific-first); without, it keeps
    /// them all. A tag belongs to a cluster when it names a kind of one of its tags, so
    /// `black thighhighs` is in the `thighhighs` cluster. See `docs/tag-exclusivity.md`.
    PickCluster { clusters: &'static [&'static [&'static str]], specific: bool },
    /// Keep one outfit, chosen at random, and drop the tags of the others (see [`super::outfits`]):
    /// a figure wears a whole garment, a set of separates or one ensemble, never two.
    KeepOneOutfit,
    /// Write `tag` right after `anchor`, unless it is there already. One of the two acts that add
    /// rather than remove: [`resolve`] leaves them alone and [`supplement`] applies them.
    InsertAfter { tag: &'static str, anchor: &'static str },
    /// Add one of these at the end, chosen at random as `PickOne` chooses, unless one is there.
    AddOneOf(&'static [&'static str]),
}

impl Act {
    /// Whether the act writes a tag in. Those rules cure rather than resolve, so they stay out
    /// of [`resolve`], whose callers count what resolution takes away.
    pub fn adds(&self) -> bool {
        matches!(self, Act::InsertAfter { .. } | Act::AddOneOf(_))
    }
}

pub struct ConflictRule {
    /// Stable — user overrides and exports refer to rules by this.
    pub id: &'static str,
    pub kind: Kind,
    pub evidence: Evidence,
    pub when: Cond,
    pub then: Act,
    /// The rule does not fire when any of these hold.
    pub except: &'static [Cond],
    pub note: &'static str,
    /// Shipped off. Only for `Contradicted` rules, which stay listed so the finding is not
    /// lost.
    pub off_by_default: bool,
}

const fn rule(
    id: &'static str,
    kind: Kind,
    evidence: Evidence,
    when: Cond,
    then: Act,
    note: &'static str,
) -> ConflictRule {
    ConflictRule { id, kind, evidence, when, then, except: &[], note, off_by_default: false }
}

const fn with_except(r: ConflictRule, except: &'static [Cond]) -> ConflictRule {
    ConflictRule { except, ..r }
}

const fn shipped_off(r: ConflictRule) -> ConflictRule {
    ConflictRule { off_by_default: true, ..r }
}

/// Shot sizes: how much of the figure the frame takes. Two in one prompt is one too many.
const SHOTS: &[&str] = &[
    "close-up", "portrait", "upper body", "cowboy shot", "lower body", "full body", "wide shot", "cropped legs",
    "cropped torso",
];

/// Details of the eyes that an occluder makes unrenderable.
const EYE_DETAILS: &[&str] = &[
    "heterochromia", "empty eyes", "ringed eyes", "glowing eyes", "sparkling eyes",
    "star-shaped pupils", "heart-shaped pupils", "slit pupils", "symbol-shaped pupils",
];

const MOUTH_DETAILS: &[&str] = &[
    "open mouth", "parted lips", "teeth", "upper teeth only", "tongue", "tongue out", "fang",
    "fangs", "lips",
];

const NAIL_DETAILS: &[&str] = &["nail polish", "fingernails", "long fingernails", "sharp fingernails"];

/// Postures, each with its refinements, specific first.
const POSTURES: &[&[&str]] = &[
    &["wariza", "seiza", "yokozuwari", "indian style", "butterfly sitting", "sitting"],
    &["on back", "on stomach", "on side", "lying"],
    &["all fours", "kneeling"],
    &["squatting"],
    &["standing on one leg", "standing"],
];

/// What a face shows that a figure facing away cannot: eye and mouth details and expressions.
const FACE_DETAILS: &[&str] = &[
    "heterochromia", "empty eyes", "ringed eyes", "glowing eyes", "sparkling eyes", "star-shaped pupils",
    "heart-shaped pupils", "slit pupils", "symbol-shaped pupils", "open mouth", "parted lips", "teeth",
    "upper teeth only", "tongue", "tongue out", "fang", "fangs", "smile", "grin", "light smile", "smirk", "smug",
    "blush", "light blush", "frown", "pout", "closed eyes", "half-closed eyes", "one eye closed", "wink", "crying",
    "tears", "sad", "angry", "surprised", "embarrassed", ":d", ":o", ":p", ";d", "naughty face", "ahegao",
];

/// What a camera behind the figure cannot see. Bared skin a back view can show from below or
/// beside — `pussy`, `nipples` — is not here: the factor screen found no conflict with those.
const FRONT_ONLY: &[&str] = &["cleavage", "collarbone", "navel", "stomach", "midriff"];

/// Kinds of footwear, one per pair of feet. `shoes` is Danbooru's word for any shoe that is not a
/// boot, sandal or slipper, so it sits with `sneakers` and `loafers` (in the library 8-9 times
/// as often together as chance) and against `boots` (0.67) and `slippers` (0.23). Slippers go
/// with sandals: the library writes them together 10 times as often as chance. What a shoe is
/// made like — `high heels`, `platform footwear`, `black footwear` — is in no cluster, because
/// boots and sandals have heels too (`boots` with `high heels`: 4.7 times chance).
const FOOTWEAR: &[&[&str]] = &[
    &["boots"],
    &["shoes", "sneakers", "loafers", "mary janes", "pumps", "uwabaki"],
    &["sandals", "flip-flops", "geta", "zouri", "slippers"],
];

/// What puts a picture somewhere: a place, the sky, the time of day, things only a place has. A
/// prompt with none of these and no backdrop is the factor screen's "no background", the one
/// that failed most.
const SETTINGS: &[&str] = &[
    "outdoors", "indoors", "scenery", "sky", "night sky", "cloud", "day", "night", "sunset", "city", "cityscape",
    "street", "alley", "building", "rooftop", "beach", "ocean", "water", "pool", "onsen", "forest", "tree", "park",
    "field", "grass", "snow", "rain", "mountain", "desert", "snowfield", "shrine", "school", "classroom", "hallway",
    "library", "gym", "locker room", "changing room", "infirmary", "office", "cafe", "stage", "room", "bedroom",
    "living room", "kitchen", "bathroom", "dressing room", "bed", "window", "train", "train interior",
    "car interior",
];

/// Where a scene is: indoors or out, with the places that settle which. Only places that are
/// one or the other — a pool, a cafe, a school or an onsen can be either and are left out.
const LOCATIONS: &[&[&str]] = &[
    &["indoors", "bedroom", "classroom", "bathroom", "kitchen", "office", "library", "gym", "locker room",
      "hallway", "living room", "train interior", "car interior", "changing room", "infirmary", "dressing room"],
    &["outdoors", "beach", "street", "park", "forest", "field", "rooftop", "alley", "shrine", "city", "mountain",
      "desert", "snowfield"],
];

/// A backdrop that is a flat colour rather than a place.
const PLAIN_BACKDROPS: &[&str] = &[
    "simple background", "white background", "grey background", "gray background", "black background",
    "transparent background", "gradient background", "two-tone background", "multicolored background",
    "pink background", "blue background", "red background", "yellow background", "green background",
    "purple background", "orange background", "brown background", "aqua background", "light blue background",
    "beige background",
];
/// Everything [`LOCATIONS`] names, for the side a plain backdrop cannot share the picture with.
const PLACES: &[&str] = &[
    "indoors", "bedroom", "classroom", "bathroom", "kitchen", "office", "library", "gym", "locker room", "hallway",
    "living room", "train interior", "car interior", "changing room", "infirmary", "dressing room", "outdoors",
    "beach", "street", "park", "forest", "field", "rooftop", "alley", "shrine", "city", "mountain", "desert",
    "snowfield",
];

const BARE_FEET: &[&str] = &["barefoot", "toes", "soles", "toenail polish", "toenails"];

/// Tags that are canonically worn *with* nothing else — "nude except for…" is a real look,
/// so these must not cancel `nude`.
/// Head nouns, so `black thighhighs` and `elbow gloves` are both covered.
const NUDE_COMPATIBLE: &[&str] = &[
    "thighhighs", "socks", "gloves", "mittens", "jewelry", "necklace", "choker", "hat",
    "glasses", "headphones", "ribbon", "ornament", "earrings", "bracelet", "anklet",
    "pantyhose", "shoes", "boots", "heels", "apron", "scarf", "leash", "collar", "halo",
];

pub const CURATED: &[ConflictRule] = &[
    // ---------------------------------------------------------------- occlusion (curated)
    with_except(
        rule(
            "occlusion.eyes",
            Kind::Occlusion,
            Evidence::Rendered { conflict: 0.36, resolved: 0.0, pairs: 39 },
            Cond::Marked { region: Region::Eyes, role: Role::Occluder },
            Act::DropColoursOf("eyes"),
            "Eyes that are shut or covered cannot also be a colour. Benchmarked on real \
             prompts: with an eye colour left in, 6 of 20 `closed eyes` renders and 8 of 19 \
             covered-eye renders came out with the eyes open or showing through; with the rule, \
             none did. `half-closed eyes` made no difference and is no longer an occluder. The \
             conflict screen found the same from the other side, on 26 matched blocks \
             (`red eyes`, `black eyes`): adding the colour opened the eyes in 9 of 26, against 1 \
             of 26 with `closed eyes` alone — 35% against 4%, the benchmark's 36% against 0%. \
             A colour with a word in front (`deep red eyes`, `big blue eyes`) is a colour too: \
             in the solo screen, 189 closed-eye prompts that came out as a sheet of views were \
             cured in 82 by the rule as it was and in 90 with those dropped as well, the eyes \
             still shut in the cured pictures.",
        ),
        // A wink, an eyepatch or hair over one eye leaves the other eye visible, so the
        // colour is still renderable. The lexicon already declines to mark these as
        // occluders; this is the belt to that pair of braces.
        &[Cond::AnyTag(&["one eye closed", "wink", "eyepatch", "one eye covered"])],
    ),
    with_except(
        rule(
            "occlusion.eyes.details",
            Kind::Occlusion,
            Evidence::Rendered { conflict: 0.58, resolved: 0.31, pairs: 26 },
            Cond::Marked { region: Region::Eyes, role: Role::Occluder },
            Act::DropTags(EYE_DETAILS),
            "The same reasoning as `occlusion.eyes`, for the eye tags that are not a colour: an \
             eye drawn with heart-shaped pupils or rings is an open eye. Rendered in the conflict \
             screen on 26 matched blocks (`heart-shaped pupils`, `ringed eyes`, each with \
             `closed eyes`, one seed per block): the eyes stayed shut in 11 of 26 with the detail \
             left in and 18 of 26 without it. The tagger cannot see `ringed eyes` at all, so its \
             half of the count rests on the eyes, not on the rings.",
        ),
        &[Cond::AnyTag(&["one eye closed", "wink", "eyepatch", "one eye covered"])],
    ),
    rule(
        "occlusion.pupils",
        Kind::Occlusion,
        Evidence::Curated,
        Cond::Marked { region: Region::Eyes, role: Role::Occluder },
        Act::DropColoursOf("pupils"),
        "Pupils are a detail of the eye and go with it.",
    ),
    rule(
        "occlusion.mouth",
        Kind::Occlusion,
        Evidence::Rendered { conflict: 0.75, resolved: 0.10, pairs: 20 },
        Cond::Marked { region: Region::Mouth, role: Role::Occluder },
        Act::DropTags(MOUTH_DETAILS),
        "Something over the mouth hides it. The strongest benchmark result: with a mouth \
         detail left in, 15 of 20 renders pulled the mask down or drew the mouth through it; \
         with the rule, 2. `smile` deliberately survives — it reads on the          eyes. Note what is *not* here: a plain `mask` co-occurs with `open mouth` at 0.93x          the independent rate, because half of them are worn on the side of the head —          `fox mask` measures 1.89x. Only the unambiguous forms occlude.",
    ),
    rule(
        "occlusion.hair",
        Kind::Occlusion,
        Evidence::Curated,
        Cond::AnyTag(&["helmet", "full-face helmet"]),
        Act::DropColoursOf("hair"),
        "A helmet hides the hair, so its colour has nothing to colour. Still curated: the \
         benchmark found only three helmet prompts. `hood up` used to be here and was tested on \
         seventeen — 2 failed renders with a hair colour, 1 without — so it was dropped; a \
         raised hood leaves the fringe in view anyway.",
    ),
    with_except(
        rule(
            "occlusion.nails",
            Kind::Occlusion,
            Evidence::Rendered { conflict: 0.60, resolved: 0.10, pairs: 20 },
            Cond::AnyHead(&["gloves", "mittens"]),
            Act::DropTags(NAIL_DETAILS),
            "Gloves cover the nails. Benchmarked: with nail polish left in, 12 of 20 renders \
             painted nails over the gloves or bared the hands; with the rule, 2. The corpus had \
             already pointed this way, at 0.23 on prompts that describe and 0.54 on the curated \
             corpus.",
        ),
        // Head-noun matching reads `fingerless gloves` as gloves, but the whole point of the
        // garment is that the fingertips — and the nails — stay out.
        &[Cond::AnyTag(&["fingerless gloves", "partially fingerless gloves"])],
    ),
    rule(
        "occlusion.feet",
        Kind::Occlusion,
        Evidence::Measured { raw: 0.69, keep: 0.49 },
        Cond::AnyHead(&["boots", "shoes", "heels", "sneakers", "loafers", "sandals"]),
        Act::DropTags(BARE_FEET),
        "Shoes cover the feet. The weakest of the measured rules — sandals and shoe removal \
         are common enough to blunt it — but it agrees in direction across both corpora.",
    ),
    shipped_off(rule(
        "occlusion.sunglasses",
        Kind::Occlusion,
        Evidence::Contradicted { raw: 1.14, keep: 0.94 },
        Cond::Tag("sunglasses"),
        Act::DropColoursOf("eyes"),
        "Off by default, and kept here so it is not re-added. Reasoning says sunglasses hide \
         the eyes; both corpora say otherwise at every stratum, presumably because they are \
         usually drawn tinted or pushed up onto the head. `opaque sunglasses` is a separate \
         tag and the lexicon still marks that one as an occluder. The benchmark gave no reason \
         to turn it on: 16 of 20 renders failed with the eye colour and 16 of 20 without. That \
         rate says sunglasses are hard for the model either way, which also makes it a weak \
         test.",
    )),
    // ---------------------------------------------------------------- state
    with_except(
        rule(
            "state.nude",
            Kind::State,
            Evidence::Curated,
            Cond::All(&[
                Cond::AnyTag(&["nude", "completely nude"]),
                Cond::Component(Component::Clothing),
            ]),
            Act::DropTags(&["nude", "completely nude"]),
            "Nude and a garment cannot both be true. The garment wins because it is the more \
             specific instruction. Measured 0.32-0.59, which is not exclusion — and the \
             exception below is why.",
        ),
        // "Nude except for thighhighs" is a canonical look, not a mistake, so the presence of
        // these garments does not cancel `nude`.
        &[Cond::AnyHead(NUDE_COMPATIBLE)],
    ),
    rule(
        "state.topless",
        Kind::State,
        Evidence::Curated,
        Cond::All(&[Cond::Tag("topless"), Cond::AnyHead(&["shirt", "bra", "dress", "blouse", "sweater", "top"])]),
        Act::DropTags(&["topless"]),
        "Same shape as `state.nude`, for the upper half.",
    ),
    rule(
        "state.no-panties",
        Kind::State,
        Evidence::Curated,
        Cond::All(&[Cond::Tag("no panties"), Cond::Component(Component::Clothing)]),
        Act::DropTags(&["no panties"]),
        "Measured 0.00 on prompts that describe but 0.92 on the curated corpus — the corpora \
         disagree, so this is a judgement call. It stands because the contradiction is plain \
         in language even where generators emit both.",
    ),
    rule(
        "state.barefoot",
        Kind::State,
        Evidence::Measured { raw: 0.69, keep: 0.49 },
        Cond::All(&[Cond::Tag("barefoot"), Cond::AnyHead(&["boots", "shoes", "heels", "socks", "sneakers"])]),
        Act::DropTags(&["barefoot"]),
        "Barefoot beside footwear. The footwear is the more specific instruction.",
    ),
    rule(
        "state.nipples-cleavage",
        Kind::State,
        Evidence::Rendered { conflict: 0.62, resolved: 0.06, pairs: 16 },
        Cond::Tag("nipples"),
        Act::DropTags(&["cleavage"]),
        "Cleavage is the gap a garment leaves; bared nipples mean the garment is not there. \
         The picture follows the exposure: in the conflict screen, on 16 matched blocks, \
         `cleavage` came out in 14 without `nipples` and 6 with it, and the rating moved from \
         `sensitive` to `questionable` — the breasts were bared, not framed. With `cleavage` \
         dropped the prompt asks for nothing the render does not give: `nipples` alone came out \
         in 15 of 16.",
    ),
    // ---------------------------------------------------------------- exclusivity
    rule(
        "exclusivity.tongue-smile",
        Kind::Exclusivity,
        Evidence::Rendered { conflict: 0.31, resolved: 0.0, pairs: 13 },
        Cond::Tag("tongue out"),
        Act::DropTags(&["smile"]),
        "One mouth, one expression. With the tongue out the face becomes `:p` and the smile goes: \
         in the conflict screen, on 13 matched blocks, `smile` came out in all 13 alone and in 9 \
         beside `tongue out`, while the tongue came out every time. The tongue is kept because \
         it is the more specific instruction and the one the model obeys.",
    ),
    rule(
        "exclusivity.hair-hue",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::HueCount { head: "hair", at_least: 2 },
        Act::KeepHues { head: "hair", max: 1 },
        "The rule that rescues a character block like `black hair, white hair, multicolored \
         hair, split-color hair, two-tone hair`. One hue, unless a multicolour marker \
         licenses a second.",
    ),
    rule(
        "exclusivity.eye-hue",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::HueCount { head: "eyes", at_least: 2 },
        Act::KeepHues { head: "eyes", max: 1 },
        "As above. `heterochromia` is the marker that licenses the second hue.",
    ),
    rule(
        "exclusivity.hair-length",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::AnyTag(&["long hair", "short hair", "very long hair", "absurdly long hair"]),
        Act::KeepFirstOf(&["absurdly long hair", "very long hair", "long hair", "short hair"]),
        "Longest wins, because the longer tag subsumes the shorter one.",
    ),
    rule(
        "exclusivity.breast-size",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::AnyTag(&["flat chest", "small breasts", "medium breasts", "large breasts", "huge breasts", "gigantic breasts"]),
        Act::KeepFirstOf(&["gigantic breasts", "huge breasts", "large breasts", "medium breasts", "small breasts", "flat chest"]),
        "One size. Ordered largest first so a merge of two blocks keeps the more emphatic tag.",
    ),
    rule(
        "exclusivity.skin-tone",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::AnyTag(&["dark skin", "pale skin", "very dark skin", "tanned skin"]),
        Act::KeepFirstOf(&["very dark skin", "dark skin", "tanned skin", "pale skin"]),
        "One tone. `dark skin` beside `dark-skinned female` is canonical and untouched — only \
         opposing tones are resolved.",
    ),
    rule(
        "exclusivity.pose",
        Kind::Exclusivity,
        Evidence::Measured { raw: 0.02, keep: 0.04 },
        Cond::AnyTag(&["standing", "sitting", "lying", "kneeling", "squatting", "wariza", "seiza", "yokozuwari", "all fours"]),
        Act::PickCluster { clusters: POSTURES, specific: true },
        "A figure is in one posture. Postures are clusters — sitting with `wariza` and `seiza`, \
         kneeling with `all fours` — and two of them exclude each other: one is kept at random \
         (user, 2026-10-02: exclusive tags, one at random). Inside a cluster the specific tag \
         stays and the general one beside it goes, so `wariza` survives and `sitting` does not. \
         The cleanest measurement in the set.",
    ),
    rule(
        "exclusivity.lying",
        Kind::Exclusivity,
        Evidence::Measured { raw: 0.17, keep: 0.06 },
        Cond::AnyTag(&["on back", "on stomach", "on side"]),
        Act::KeepFirstOf(&["on back", "on stomach", "on side"]),
        "One way up.",
    ),
    rule(
        "exclusivity.mouth",
        Kind::Exclusivity,
        Evidence::Measured { raw: 0.05, keep: 0.11 },
        Cond::AnyTag(&["open mouth", "closed mouth"]),
        Act::KeepFirstOf(&["open mouth", "closed mouth"]),
        "Open or closed.",
    ),
    rule(
        "exclusivity.gaze-vertical",
        Kind::Exclusivity,
        Evidence::Rendered { conflict: 1.0, resolved: 0.0, pairs: 4 },
        Cond::All(&[Cond::Tag("looking up"), Cond::Tag("looking down")]),
        Act::PickOne(&["looking up", "looking down"]),
        "One way to look, up or down, chosen at random. Rendered on 4 bases: one of the two was \
         lost every time, and which one changed from base to base. `looking up` with `looking at \
         viewer` is not a conflict — the model draws her looking up at the camera.",
    ),
    // ---------------------------------------------------------------- cast
    rule(
        "cast.solo-vs-count",
        Kind::Cast,
        Evidence::Measured { raw: 0.00, keep: 0.00 },
        Cond::All(&[
            Cond::Tag("solo"),
            Cond::AnyTag(&["2girls", "3girls", "4girls", "5girls", "6+girls", "multiple girls", "multiple boys", "2boys", "3boys"]),
        ]),
        Act::DropTags(&["solo"]),
        "`solo` and a count of two. The count is the more specific instruction.",
    ),
    rule(
        "cast.solo-vs-partner",
        Kind::Cast,
        Evidence::Measured { raw: 0.01, keep: 0.00 },
        Cond::All(&[Cond::Tag("solo"), Cond::AnyTag(&["hetero", "yuri", "yaoi", "couple", "group"])]),
        Act::DropTags(&["solo"]),
        "An act that needs two people is not solo.",
    ),
    rule(
        "cast.count",
        Kind::Cast,
        Evidence::Curated,
        Cond::AnyTag(&["1girl", "2girls", "3girls", "4girls", "5girls", "6+girls"]),
        Act::KeepFirstOf(&["6+girls", "5girls", "4girls", "3girls", "2girls", "1girl"]),
        "Two different counts of the same cast. Largest wins, because the smaller number is          usually the one a pinned character brought with it. `multiple girls` is deliberately          not in the list — danbooru tags it *alongside* a count, so it is not a conflict.",
    ),
    rule(
        "cast.count-boys",
        Kind::Cast,
        Evidence::Curated,
        Cond::AnyTag(&["1boy", "2boys", "3boys", "4boys"]),
        Act::KeepFirstOf(&["4boys", "3boys", "2boys", "1boy"]),
        "As above, for the other half of the cast.",
    ),
    rule(
        "cast.solo-focus",
        Kind::Cast,
        Evidence::Curated,
        Cond::All(&[Cond::Tag("solo"), Cond::Tag("solo focus")]),
        Act::DropTags(&["solo focus"]),
        "`solo focus` means others are present but out of focus, which `solo` denies.",
    ),
    with_except(
        rule(
            "cast.write-solo",
            Kind::Cast,
            Evidence::Rendered { conflict: 0.62, resolved: 0.24, pairs: 672 },
            Cond::All(&[Cond::Tag("1girl"), Cond::Not(&Cond::Tag("solo"))]),
            Act::InsertAfter { tag: "solo", anchor: "1girl" },
            "One girl and nobody else, written `1girl` alone: `solo` goes in right after it (user, \
             2026-10-04). The strongest cure the screens found: redrawn with it on the same seeds, \
             672 such prompts went from 62% failed to 24%, and 1 of 256 passes broke. Where it goes \
             matters — in the factor screen `solo` at the end of the prompt did half as well \
             (odds 1.9 times higher than right after `1girl`). Not where anyone else is in the \
             picture: a partner, a second count, a hand from outside the frame.",
        ),
        &[Cond::SomeoneElse],
    ),
    // ---------------------------------------------------------------- framing
    rule(
        "framing.shot",
        Kind::Framing,
        Evidence::Rendered { conflict: 0.64, resolved: 0.04, pairs: 39 },
        Cond::AnyTag(SHOTS),
        Act::PickOne(SHOTS),
        "One framing, chosen at random. Rendered in the composition screen (every pair of shot \
         sizes on the same seed, four bases): with two shot sizes asked, one came out and the \
         other was lost in 25 of 39 renders — `full body` beside any tighter shot lost 3 or 4 \
         times in 4, `cowboy shot` beside `upper body` and `cropped legs` beside `cropped \
         torso` went either way. The model settles it, unpredictably; the rule settles it before \
         the model has to, and at random rather than tightest-first because the renders gave \
         neither side a claim to win.",
    ),
    rule(
        "framing.angle",
        Kind::Framing,
        Evidence::Curated,
        Cond::All(&[Cond::Tag("from above"), Cond::Tag("from below")]),
        Act::PickOne(&["from above", "from below"]),
        "The camera is in one place, above or below, chosen at random. The composition screen \
         drew the pair on four bases and, looked at, gave one or neither — never both; the \
         tagger reads `from above` too weakly to put a number on it.",
    ),
    rule(
        "framing.front-view",
        Kind::Framing,
        Evidence::Rendered { conflict: 1.0, resolved: 0.19, pairs: 12 },
        Cond::Tag("straight-on"),
        Act::PickSide(&["straight-on"], &["profile", "from side", "looking back"]),
        "A camera square in front of the figure, or one that sees her side or her turning back — \
         one or the other, chosen at random. Rendered: beside `straight-on`, `profile`, \
         `from side` and `looking back` were each lost in all 4 bases (looked at: a frontal \
         picture every time). The three on the other side agree with each other and stay together.",
    ),
    rule(
        "framing.upper-body-legs",
        Kind::Framing,
        Evidence::Rendered { conflict: 0.56, resolved: 0.0, pairs: 16 },
        Cond::Tag("upper body"),
        Act::PickSide(&["upper body"], &["thighhighs", "pantyhose", "sitting", "squatting"]),
        "An upper-body frame, or legwear and leg poses it leaves out — one or the other, chosen \
         at random. Rendered: in 9 of 16 the frame widened to show the legs or the legwear was \
         silently lost, either way (looked at: `thighhighs` and `squatting` split 2 and 2). \
         Footwear under `upper body` is simply not drawn, so it is left to the prompt.",
    ),
    rule(
        "framing.cropped-feet",
        Kind::Framing,
        Evidence::Rendered { conflict: 0.53, resolved: 0.08, pairs: 32 },
        Cond::AnyTag(&["cropped legs", "feet out of frame"]),
        Act::PickSide(&["cropped legs", "feet out of frame"], &["barefoot", "high heels", "toes", "shoes"]),
        "A frame that cuts the feet off, or the feet and what is on them — one or the other, \
         chosen at random. Rendered: in 17 of 32 one side was lost; `cropped legs` beside \
         `barefoot` widened to show the feet in all 4 bases.",
    ),
    rule(
        "framing.back-front",
        Kind::Framing,
        Evidence::Rendered { conflict: 0.75, resolved: 0.12, pairs: 4 },
        Cond::All(&[Cond::Tag("from behind"), Cond::AnyHead(FRONT_ONLY)]),
        Act::DropTags(&["from behind"]),
        "A back view beside what only a front view shows — cleavage, collarbone, navel, stomach, \
         midriff: the back view goes (user, 2026-10-04). Rendered on 4 bases with `cleavage`: the \
         picture turned to the front every time (looked at). The factor screen (2026-10-03) \
         settled which side: on 29 prompts with one of these, 8 pictures each, the user's sorting \
         failed 35% with both in, 24% with `from behind` dropped (odds ratio 0.22) and 31% with \
         the front tags dropped (0.63) — what the sheet of views lost there, twisted bodies took \
         back (12% against 3%). Nudity is not on the list: beside `pussy` or `nipples` the back \
         view failed no more often than alone.",
    ),
    shipped_off(with_except(
        rule(
            "framing.from-behind",
            Kind::Framing,
            Evidence::Rendered { conflict: 0.05, resolved: 0.05, pairs: 20 },
            Cond::Tag("from behind"),
            Act::DropColoursOf("eyes"),
            "Off by default. Facing away, the eyes are not in frame — but leaving the colour in \
             does no harm: 1 of 20 renders failed with it and 1 of 20 without, and no second \
             face appeared. The corpus had already measured 0.50-1.02. Kept listed, with the \
             `looking back` exception intact, for whoever turns it on.",
        ),
        &[Cond::AnyTag(&["looking back", "looking at viewer", "turning head", "looking to the side"])],
    )),
    rule(
        "framing.scene",
        Kind::Framing,
        Evidence::Measured { raw: 0.00, keep: 0.00 },
        Cond::AnyTag(PLACES),
        Act::PickCluster { clusters: LOCATIONS, specific: false },
        "Indoors or outdoors, one or the other, chosen at random — and a place settles which, so \
         `bedroom` stands with `indoors` and against `beach` or `outdoors`. The pair itself never \
         co-occurs in either corpus.",
    ),
    rule(
        "setting.backdrop",
        Kind::Framing,
        Evidence::Curated,
        Cond::All(&[Cond::AnyTag(PLAIN_BACKDROPS), Cond::AnyTag(PLACES)]),
        Act::DropTags(PLAIN_BACKDROPS),
        "A flat-colour backdrop beside a place: `white background` says there is no place, and \
         the place stays (user, 2026-10-04). The factor screen measured the two directions on the \
         same prompts and seeds: a plain backdrop swapped for a place cut failures from 46% to \
         18% (odds ratio 0.08), a place swapped for a white backdrop raised them (2.8; the tagger \
         alone, 7.8).",
    ),
    with_except(
        rule(
            "setting.add-place",
            Kind::Framing,
            Evidence::Rendered { conflict: 0.29, resolved: 0.11, pairs: 139 },
            Cond::Not(&Cond::AnyHead(&["background"])),
            Act::AddOneOf(&["indoors", "outdoors"]),
            "A scene with nowhere to be gets `indoors` or `outdoors`, chosen at random (user, \
             2026-10-04). The factor screen added one to prompts with no backdrop and no place, \
             on the same seeds: failures went from 29% to 11% (odds ratio 0.10), and with `solo` \
             written too the gain held (0.11). A plain backdrop is a choice and is left alone.",
        ),
        &[Cond::AnyTag(SETTINGS)],
    ),
    rule(
        "framing.time",
        Kind::Framing,
        Evidence::Curated,
        Cond::AnyTag(&["day", "daytime", "night", "midnight", "sunset", "evening", "dusk", "twilight", "sunrise", "dawn"]),
        Act::PickCluster {
            clusters: &[&["day", "daytime"], &["night", "midnight"], &["sunset", "evening", "dusk", "twilight"], &["sunrise", "dawn"]],
            specific: false,
        },
        "One time of day, chosen at random. Never observed together, so this is prevention \
         rather than a measured exclusion.",
    ),
    // ---------------------------------------------------------------- attire
    rule(
        "attire.one-outfit",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::Component(Component::Clothing),
        Act::KeepOneOutfit,
        "One figure wears one outfit: a whole garment, a set of separates or an ensemble — a bikini \
         and a playboy bunny cannot both be worn (user, 2026-10-04). One is kept at random, with \
         everything that belongs to it. On the modifier round two or more outfits failed 25.7% \
         against 11.6% for one, OR 3.3 where the clothing had been swapped in at random.",
    ),
    rule(
        "attire.legwear",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::AnyHead(&["thighhighs", "pantyhose", "tights", "kneehighs"]),
        Act::PickCluster { clusters: &[&["thighhighs"], &["pantyhose", "tights"], &["kneehighs"]], specific: false },
        "One pair of legs wears one kind of legwear; `black thighhighs` and `thighhighs` are one \
         kind and agree. Kept at random.",
    ),
    rule(
        "attire.footwear",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::AnyHead(&["boots", "shoes", "sneakers", "loafers", "pumps", "uwabaki", "sandals", "flip-flops", "geta", "zouri", "slippers"]),
        Act::PickCluster { clusters: FOOTWEAR, specific: false },
        "One pair of feet wears one kind of footwear — boots, shoes or sandals — kept at random \
         (user, 2026-10-04). `black boots` and `boots` are one kind and agree, and so are `shoes` \
         and `sneakers`, which the library writes together 8.7 times as often as chance. Boots \
         beside shoes come up at 0.67 of chance, beside sandals 0.45, beside slippers never. \
         Heels and platforms say how a shoe is made, not which, and are left out.",
    ),
    // ---------------------------------------------------------------- gaze and visibility
    rule(
        "exclusivity.gaze",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::AnyTag(&["looking at viewer", "eye contact", "looking away", "looking to the side", "looking ahead", "looking afar"]),
        Act::PickCluster {
            clusters: &[&["looking at viewer", "eye contact"], &["looking away"], &["looking to the side"], &["looking ahead"], &["looking afar"]],
            specific: false,
        },
        "The eyes look one way, kept at random. Up and down are their own axis \
         (`exclusivity.gaze-vertical`), and `looking up` beside `looking at viewer` rendered as one \
         picture, so they are not in these clusters.",
    ),
    rule(
        "occlusion.gaze",
        Kind::Occlusion,
        Evidence::Curated,
        Cond::AnyTag(&["closed eyes", "eyes closed"]),
        Act::DropTags(&["looking at viewer", "eye contact"]),
        "Shut eyes make no eye contact. The occluder wins, as with the eye colour beside it.",
    ),
    with_except(
        rule(
            "visibility.facing-away.eyes",
            Kind::Occlusion,
            Evidence::Curated,
            Cond::Tag("facing away"),
            Act::DropColoursOf("eyes"),
            "Facing away, the face is not in the picture: the eye colour goes, as under shut eyes \
             (user, 2026-10-04). Unless the head turns back to the camera.",
        ),
        &[Cond::AnyTag(&["looking back", "looking at viewer", "turning head", "looking to the side", "profile", "from side", "looking over shoulder"])],
    ),
    with_except(
        rule(
            "visibility.facing-away.face",
            Kind::Occlusion,
            Evidence::Curated,
            Cond::Tag("facing away"),
            Act::DropTags(FACE_DETAILS),
            "Facing away, the face is not in the picture: what it shows — eye and mouth details, \
             expressions — goes (user, 2026-10-04). Unless the head turns back to the camera. Not a \
             cure for failures: from behind, a kept eye colour failed 1 of 20 against 1 of 20 \
             without. It keeps the prompt saying one thing.",
        ),
        &[Cond::AnyTag(&["looking back", "looking at viewer", "turning head", "looking to the side", "profile", "from side", "looking over shoulder"])],
    ),
];

/// One change a rule made, for the trace.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Edit {
    /// `drop`, `add`, `replace`, or `keep` — the last for a decision worth recording even
    /// though nothing changed, like a garment deliberately left without a colour.
    pub op: &'static str,
    pub tag: String,
    /// What the tag became, for `replace`.
    pub to: Option<String>,
    pub rule_id: &'static str,
    pub reason: String,
}

/// Whether a rule may remove a tag the user pinned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PinPolicy {
    /// The default. What the scene hides goes, even from the pinned character: under `closed
    /// eyes` her eye colour cannot be drawn, and asking for it anyway splits the picture into
    /// views (user, 2026-10-04: with `closed eyes` it is the character's tags that go). Against
    /// every rule that is not about hiding — an exclusivity, a framing choice, a state — the pin
    /// wins and the scene side goes instead (see [`spare_the_pinned`]).
    OccluderWins,
    /// A pinned tag is never removed, not even by an occluder; the occluder goes instead.
    PinWins,
}

impl PinPolicy {
    /// Whether this rule must spare the pinned tags it would remove.
    fn spares_pins_of(self, rule: &ConflictRule) -> bool {
        match self {
            PinPolicy::PinWins => true,
            PinPolicy::OccluderWins => rule.kind != Kind::Occlusion,
        }
    }
}

pub struct ResolveOptions<'a> {
    pub disabled: &'a HashSet<String>,
    /// Rules the user turned on that ship off.
    pub enabled_extra: &'a HashSet<String>,
    /// Normalized tags the user pinned.
    pub pinned: &'a HashSet<String>,
    pub pin_policy: PinPolicy,
}

impl Default for ResolveOptions<'static> {
    fn default() -> Self {
        static EMPTY: std::sync::OnceLock<HashSet<String>> = std::sync::OnceLock::new();
        let empty = EMPTY.get_or_init(HashSet::new);
        ResolveOptions {
            disabled: empty,
            enabled_extra: empty,
            pinned: empty,
            pin_policy: PinPolicy::OccluderWins,
        }
    }
}

fn hue_count(tags: &[PlacedTag], head: &str) -> u8 {
    let mut hues: HashSet<&str> = HashSet::new();
    for tag in tags {
        if let Some((colour, h)) = facets::split_colour(&tag.normalized) {
            if h == head && facets::is_hue_word(colour) {
                hues.insert(colour);
            }
        }
    }
    hues.len().min(u8::MAX as usize) as u8
}

fn has_multicolour_marker(tags: &[PlacedTag], head: &str) -> bool {
    tags.iter().any(|t| {
        facets::split_colour(&t.normalized)
            .is_some_and(|(colour, h)| h == head && facets::is_multicolour_marker(colour))
    }) || (head == "eyes" && tags.iter().any(|t| t.normalized == "heterochromia"))
}

fn holds(cond: &Cond, tags: &[PlacedTag]) -> bool {
    match cond {
        Cond::Tag(t) => tags.iter().any(|x| x.normalized == *t),
        Cond::AnyTag(list) => tags.iter().any(|x| list.contains(&x.normalized.as_str())),
        Cond::AnyHead(list) => tags.iter().any(|x| {
            let head = x.normalized.rsplit(' ').next().unwrap_or(&x.normalized);
            list.contains(&head)
        }),
        Cond::Marked { region, role } => tags
            .iter()
            .any(|x| x.assignment.region == *region && x.assignment.role == *role),
        Cond::Component(c) => tags.iter().any(|x| x.assignment.component == *c),
        Cond::HueCount { head, at_least } => hue_count(tags, head) >= *at_least,
        Cond::All(list) => list.iter().all(|c| holds(c, tags)),
        Cond::Any(list) => list.iter().any(|c| holds(c, tags)),
        Cond::Not(inner) => !holds(inner, tags),
        Cond::SomeoneElse => !someone_else(tags).is_empty(),
    }
}

/// The tags that put somebody besides the girl in the picture.
fn someone_else(tags: &[PlacedTag]) -> Vec<String> {
    let names: std::collections::BTreeSet<String> = tags.iter().map(|t| t.normalized.clone()).collect();
    super::solo::others(&names).into_iter().map(str::to_string).collect()
}

/// Whether a tag gives `head` a colour, for a rule that hides the head. Wider than
/// [`facets::split_colour`], which only reads `<colour> <head>`: a colour that carries a word of
/// its own in front — `deep red eyes`, `big blue eyes`, `glowing red eyes` — is still a colour on
/// an eye that is shut. Left out of the facets on purpose, where such a tag is a character's
/// wording, not a slot to recolour. The conflict screen rendered it: dropping these beside the
/// colours the rule already caught cured 8 more of 189 closed-eye failures.
fn names_colour_of(tag: &str, head: &str) -> bool {
    if facets::split_colour(tag).is_some_and(|(_, h)| h == head) {
        return true;
    }
    let Some(modifier) = tag.strip_suffix(head).and_then(|m| m.strip_suffix(' ')) else {
        return false;
    };
    let words: Vec<&str> = modifier.split(' ').collect();
    let last_two = words.len() >= 2 && facets::is_colour_word(&words[words.len() - 2..].join(" "));
    last_two || words.last().is_some_and(|w| facets::is_colour_word(w))
}

/// Whether `tag` is `key` or a kind of it named with words in front: `white pantyhose` and
/// `torn pantyhose` are pantyhose, `black shoes` are shoes. A side of a `PickSide` names the
/// thing, and the prompt often names it with a colour; matched exactly, `upper body` beside
/// `white pantyhose` never fired, and when it did fire on `pantyhose` the coloured pair stayed.
/// `no shoes` and `without pantyhose` say the opposite and are not kinds of it.
fn names_kind_of(tag: &str, key: &str) -> bool {
    if tag == key {
        return true;
    }
    let Some(front) = tag.strip_suffix(key).and_then(|m| m.strip_suffix(' ')) else {
        return false;
    };
    !front.is_empty() && !matches!(front.split(' ').next(), Some("no" | "without"))
}

/// A coin for `PickOne` / `PickSide`: the same for the same rule on the same prompt, different
/// across prompts. `DefaultHasher::new` is keyed with constants, so it is stable from run to run.
fn coin(rule: &ConflictRule, tags: &[PlacedTag], sides: usize) -> usize {
    use std::hash::{Hash, Hasher};
    let mut names: Vec<&str> = tags.iter().map(|t| t.normalized.as_str()).collect();
    names.sort_unstable();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    rule.id.hash(&mut h);
    names.hash(&mut h);
    (h.finish() % sides.max(1) as u64) as usize
}

/// Which tags this rule wants gone, given the current tag list.
fn victims(rule: &ConflictRule, tags: &[PlacedTag]) -> Vec<String> {
    let present = |list: &[&str]| -> Vec<String> {
        list.iter().filter(|k| tags.iter().any(|t| t.normalized == **k)).map(|k| k.to_string()).collect()
    };
    match &rule.then {
        Act::PickOne(list) => {
            let here = present(list);
            if here.len() < 2 {
                return Vec::new();
            }
            let keep = coin(rule, tags, here.len());
            here.into_iter().enumerate().filter(|(i, _)| *i != keep).map(|(_, t)| t).collect()
        }
        Act::PickSide(a, b) => {
            let kinds = |list: &[&str]| -> Vec<String> {
                tags.iter()
                    .filter(|t| list.iter().any(|k| names_kind_of(&t.normalized, k)))
                    .map(|t| t.normalized.clone())
                    .collect()
            };
            let (here_a, here_b) = (kinds(a), kinds(b));
            if here_a.is_empty() || here_b.is_empty() {
                return Vec::new();
            }
            if coin(rule, tags, 2) == 0 { here_b } else { here_a }
        }
        Act::PickCluster { clusters, specific } => {
            let placed: Vec<(usize, &PlacedTag)> = tags.iter().filter_map(|t| cluster_of(clusters, t).map(|c| (c, t))).collect();
            let mut present: Vec<usize> = placed.iter().map(|(c, _)| *c).collect();
            present.sort_unstable();
            present.dedup();
            let Some(&first) = present.first() else {
                return Vec::new();
            };
            let chosen = if present.len() > 1 { present[coin(rule, tags, present.len())] } else { first };
            let mut out: Vec<String> = placed.iter().filter(|(c, _)| *c != chosen).map(|(_, t)| t.normalized.clone()).collect();
            if *specific {
                let rank = |t: &PlacedTag| clusters[chosen].iter().position(|k| names_kind_of(&t.normalized, k)).unwrap_or(usize::MAX);
                let inside: Vec<&PlacedTag> = placed.iter().filter(|(c, _)| *c == chosen).map(|(_, t)| *t).collect();
                if let Some(best) = inside.iter().map(|t| rank(t)).min() {
                    out.extend(inside.iter().filter(|t| rank(t) != best).map(|t| t.normalized.clone()));
                }
            }
            out
        }
        Act::KeepOneOutfit => {
            let names: Vec<&str> = tags.iter().map(|t| t.normalized.as_str()).collect();
            let outfits = outfits::split(&names);
            if outfits.len() < 2 {
                return Vec::new();
            }
            let keep = coin(rule, tags, outfits.len());
            let kept: HashSet<&str> = outfits[keep].tags.iter().map(String::as_str).collect();
            let mut out: Vec<String> = Vec::new();
            for t in outfits.iter().enumerate().filter(|(i, _)| *i != keep).flat_map(|(_, o)| o.tags.iter()) {
                if !kept.contains(t.as_str()) && !out.contains(t) {
                    out.push(t.clone());
                }
            }
            out
        }
        Act::DropRegionDetails(region) => tags
            .iter()
            .filter(|t| t.assignment.region == *region && t.assignment.role == Role::Detail)
            .map(|t| t.normalized.clone())
            .collect(),
        Act::DropTags(list) => tags
            .iter()
            .filter(|t| list.contains(&t.normalized.as_str()))
            .map(|t| t.normalized.clone())
            .collect(),
        Act::DropColoursOf(head) => tags
            .iter()
            .filter(|t| names_colour_of(&t.normalized, head))
            .map(|t| t.normalized.clone())
            .collect(),
        Act::KeepFirstOf(ordered) => {
            let present: Vec<&str> = ordered
                .iter()
                .copied()
                .filter(|k| tags.iter().any(|t| t.normalized == *k))
                .collect();
            present.into_iter().skip(1).map(str::to_string).collect()
        }
        // These add, and take nothing away.
        Act::InsertAfter { .. } | Act::AddOneOf(_) => Vec::new(),
        Act::KeepHues { head, max } => {
            let allowance = if has_multicolour_marker(tags, head) { max + 1 } else { *max };
            let mut seen: Vec<&str> = Vec::new();
            let mut drop = Vec::new();
            for tag in tags {
                let Some((colour, h)) = facets::split_colour(&tag.normalized) else { continue };
                if h != *head || !facets::is_hue_word(colour) {
                    continue;
                }
                if seen.contains(&colour) {
                    continue;
                }
                if seen.len() as u8 >= allowance {
                    drop.push(tag.normalized.clone());
                } else {
                    seen.push(colour);
                }
            }
            drop
        }
    }
}

fn active(rule: &ConflictRule, options: &ResolveOptions<'_>) -> bool {
    if options.disabled.contains(rule.id) {
        return false;
    }
    !rule.off_by_default || options.enabled_extra.contains(rule.id)
}

/// Apply every active rule until nothing more changes.
///
/// Ordered by [`Kind`] so occlusion runs first — it removes tags the later families would
/// otherwise have to reason about. Bounded at three passes: a rule set that has not settled
/// by then is oscillating, and stopping beats looping.
pub fn resolve(
    mut tags: Vec<PlacedTag>,
    options: &ResolveOptions<'_>,
) -> (Vec<PlacedTag>, Vec<Edit>) {
    let mut order: Vec<&ConflictRule> = CURATED.iter().filter(|r| !r.then.adds() && active(r, options)).collect();
    order.sort_by_key(|r| r.kind);

    let mut edits = Vec::new();
    for _ in 0..3 {
        let before = tags.len();
        for rule in &order {
            if !holds(&rule.when, &tags) || rule.except.iter().any(|c| holds(c, &tags)) {
                continue;
            }
            let mut chosen = victims(rule, &tags);
            let mut spared = Vec::new();
            if options.pin_policy.spares_pins_of(rule) && chosen.iter().any(|v| options.pinned.contains(v)) {
                spared = chosen.iter().filter(|v| options.pinned.contains(*v)).cloned().collect();
                chosen = spare_the_pinned(rule, &tags, chosen, options.pinned);
            }
            for victim in chosen {
                let pinned = options.pinned.contains(&victim);
                let Some(position) = tags.iter().position(|t| t.normalized == victim) else {
                    continue;
                };
                let removed = tags.remove(position);
                edits.push(Edit {
                    op: "drop",
                    tag: removed.tag,
                    to: None,
                    rule_id: rule.id,
                    reason: if pinned {
                        format!("{} (pinned, but an occluder outranks it)", rule.note)
                    } else if !spared.is_empty() {
                        format!("{} (dropped instead of the pinned {})", rule.note, spared.join(", "))
                    } else {
                        rule.note.to_string()
                    },
                });
            }
        }
        if tags.len() == before {
            break;
        }
    }
    (tags, edits)
}

/// Apply the rules that write a tag in: `solo` after `1girl`, a place for a scene with none.
///
/// Separate from [`resolve`], and run after it on what resolution kept: these do not settle a
/// contradiction, they cure what the screens found failing, and the benchmark and the preference
/// lab call `resolve` to measure what the conflict rules remove. Adding a tag is never undone by
/// another rule here, so one pass is enough.
pub fn supplement(mut tags: Vec<PlacedTag>, options: &ResolveOptions<'_>) -> (Vec<PlacedTag>, Vec<Edit>) {
    let mut edits = Vec::new();
    for rule in CURATED.iter().filter(|r| r.then.adds() && active(r, options)) {
        if !holds(&rule.when, &tags) || rule.except.iter().any(|c| holds(c, &tags)) {
            continue;
        }
        let present = |t: &str| tags.iter().any(|x| x.normalized == t);
        let (tag, at) = match &rule.then {
            Act::InsertAfter { tag, anchor } if !present(tag) => {
                let at = tags.iter().position(|t| t.normalized == *anchor).map_or(tags.len(), |i| i + 1);
                (*tag, at)
            }
            Act::AddOneOf(list) if !list.iter().any(|t| present(t)) => (list[coin(rule, &tags, list.len())], tags.len()),
            _ => continue,
        };
        let Some(placed) = decompose_line(tag, None).placed().next().cloned() else {
            continue;
        };
        tags.insert(at, placed);
        edits.push(Edit { op: "add", tag: tag.to_string(), to: None, rule_id: rule.id, reason: rule.note.to_string() });
    }
    (tags, edits)
}

/// What a rule removes when one of its victims is a pinned tag and the pin must win.
///
/// The character is the given and the scene the variable (user, 2026-10-03). A rule that keeps
/// one side keeps the side holding the pinned tag; one that keeps one of a list keeps a pinned
/// one. Anything else drops its unpinned victims as usual and, in place of the pinned ones, what
/// triggered it — under [`PinPolicy::PinWins`] that is `closed eyes` itself, a cure the renders
/// rate as good as the other (dropping `closed eyes` rescued 86 of 189 closed-eye failures,
/// dropping the eye colours 82 to 99). Where the trigger is pinned too, the character contradicts
/// itself and nothing is dropped.
fn spare_the_pinned(
    rule: &ConflictRule,
    tags: &[PlacedTag],
    victims: Vec<String>,
    pinned: &HashSet<String>,
) -> Vec<String> {
    let free = |list: Vec<String>| -> Vec<String> { list.into_iter().filter(|t| !pinned.contains(t)).collect() };
    match &rule.then {
        Act::PickSide(a, b) => {
            let side = |list: &[&str]| -> Vec<String> {
                tags.iter()
                    .filter(|t| list.iter().any(|k| names_kind_of(&t.normalized, k)))
                    .map(|t| t.normalized.clone())
                    .collect()
            };
            let (here_a, here_b) = (side(a), side(b));
            let pins = |side: &[String]| side.iter().any(|t| pinned.contains(t));
            match (pins(&here_a), pins(&here_b)) {
                (true, false) => here_b,
                (false, true) => here_a,
                _ => Vec::new(),
            }
        }
        Act::PickOne(list) => {
            let here: Vec<String> = list
                .iter()
                .filter(|k| tags.iter().any(|t| t.normalized == **k))
                .map(|k| k.to_string())
                .collect();
            free(here)
        }
        Act::PickCluster { clusters, .. } => {
            let groups: Vec<Vec<String>> = (0..clusters.len())
                .map(|c| tags.iter().filter(|t| cluster_of(clusters, t) == Some(c)).map(|t| t.normalized.clone()).collect())
                .collect();
            keep_the_pinned_group(&groups, victims, pinned)
        }
        Act::KeepOneOutfit => {
            let names: Vec<&str> = tags.iter().map(|t| t.normalized.as_str()).collect();
            let groups: Vec<Vec<String>> = outfits::split(&names).into_iter().map(|o| o.tags).collect();
            keep_the_pinned_group(&groups, victims, pinned)
        }
        _ => {
            let mut out = free(victims);
            for t in free(triggers(&rule.when, tags)) {
                if !out.contains(&t) {
                    out.push(t);
                }
            }
            out
        }
    }
}

/// The group holding the pinned tags stays and the others go; if pins sit in several groups, or in
/// none, only the unpinned victims go.
fn keep_the_pinned_group(groups: &[Vec<String>], victims: Vec<String>, pinned: &HashSet<String>) -> Vec<String> {
    let holding: Vec<&Vec<String>> = groups.iter().filter(|g| g.iter().any(|t| pinned.contains(t))).collect();
    if let [kept] = holding.as_slice() {
        let mut out = Vec::new();
        for t in groups.iter().flatten() {
            if !kept.contains(t) && !pinned.contains(t) && !out.contains(t) {
                out.push(t.clone());
            }
        }
        out
    } else {
        victims.into_iter().filter(|t| !pinned.contains(t)).collect()
    }
}

/// Which cluster a tag belongs to, if any: the first whose tags it names a kind of.
fn cluster_of(clusters: &[&[&str]], t: &PlacedTag) -> Option<usize> {
    clusters.iter().position(|c| c.iter().any(|k| names_kind_of(&t.normalized, k)))
}

/// The tags that make `cond` hold — what a rule fired on.
///
/// A whole component is never a trigger: `Component(Clothing)` holding means some garment is
/// there, not that every garment is to blame.
fn triggers(cond: &Cond, tags: &[PlacedTag]) -> Vec<String> {
    let pick = |f: &dyn Fn(&PlacedTag) -> bool| -> Vec<String> {
        tags.iter().filter(|t| f(t)).map(|t| t.normalized.clone()).collect()
    };
    match cond {
        Cond::Tag(k) => pick(&|t| t.normalized == *k),
        Cond::AnyTag(list) => pick(&|t| list.contains(&t.normalized.as_str())),
        Cond::AnyHead(list) => pick(&|t| {
            let head = t.normalized.rsplit(' ').next().unwrap_or(&t.normalized);
            list.contains(&head)
        }),
        Cond::Marked { region, role } => pick(&|t| t.assignment.region == *region && t.assignment.role == *role),
        Cond::Component(_) | Cond::Not(_) => Vec::new(),
        Cond::SomeoneElse => someone_else(tags),
        Cond::HueCount { head, .. } => pick(&|t| names_colour_of(&t.normalized, head)),
        Cond::All(list) | Cond::Any(list) => {
            let mut out = Vec::new();
            for c in list.iter().filter(|c| holds(c, tags)) {
                for t in triggers(c, tags) {
                    if !out.contains(&t) {
                        out.push(t);
                    }
                }
            }
            out
        }
    }
}

/// Every rule, for the UI's rule list.
pub fn catalog() -> &'static [ConflictRule] {
    CURATED
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wildcard::recombine::decompose::decompose_line;

    #[test]
    fn bared_nipples_take_the_cleavage_and_a_tongue_out_takes_the_smile() {
        let (kept, edits) = run("1girl, solo, nipples, cleavage, smile, tongue out, open jacket");
        assert!(!kept.contains(&"cleavage".to_string()), "{kept:?}");
        assert!(!kept.contains(&"smile".to_string()), "{kept:?}");
        assert!(kept.contains(&"nipples".to_string()) && kept.contains(&"tongue out".to_string()));
        let rules: Vec<&str> = edits.iter().map(|e| e.rule_id).collect();
        assert!(rules.contains(&"state.nipples-cleavage") && rules.contains(&"exclusivity.tongue-smile"), "{rules:?}");
        // Neither fires without its trigger.
        let (kept, _) = run("1girl, solo, cleavage, smile, open jacket");
        assert!(kept.contains(&"cleavage".to_string()) && kept.contains(&"smile".to_string()));
    }

    #[test]
    fn exclusive_composition_tags_keep_one_chosen_at_random() {
        let scenes = ["white shirt", "maid", "sweater", "school uniform", "dress", "hoodie", "bikini", "jacket",
                      "kimono", "pajamas", "apron", "coat"];
        let mut outcome = std::collections::HashSet::new();
        for scene in scenes {
            let line = format!("1girl, solo, full body, upper body, {scene}");
            let (kept, _) = run(&line);
            let shots: Vec<&String> = kept.iter().filter(|t| *t == "full body" || *t == "upper body").collect();
            assert_eq!(shots.len(), 1, "exactly one shot size must survive: {kept:?}");
            outcome.insert(shots[0].clone());
            // The same prompt resolves the same way every time.
            assert_eq!(run(&line).0, kept);
        }
        assert_eq!(outcome.len(), 2, "over a dozen prompts the choice should go both ways: {outcome:?}");

        // One gaze, up or down — but up at the viewer is one gaze, not two.
        let (kept, _) = run("1girl, solo, looking up, looking down, smile");
        assert_eq!(kept.iter().filter(|t| t.starts_with("looking ")).count(), 1, "{kept:?}");
        let (kept, edits) = run("1girl, solo, looking up, looking at viewer, smile");
        assert!(edits.is_empty() && kept.contains(&"looking up".to_string()), "{kept:?}");
    }

    #[test]
    fn a_side_is_kept_or_dropped_whole() {
        let mut sides = std::collections::HashSet::new();
        for scene in ["white shirt", "maid", "sweater", "school uniform", "dress", "hoodie", "bikini", "jacket"] {
            let (kept, _) = run(&format!("1girl, solo, straight-on, profile, from side, {scene}"));
            let front = kept.contains(&"straight-on".to_string());
            let side = kept.contains(&"profile".to_string()) && kept.contains(&"from side".to_string());
            let partial = kept.contains(&"profile".to_string()) != kept.contains(&"from side".to_string());
            assert!(front != side && !partial, "one whole side must survive: {kept:?}");
            sides.insert(front);
        }
        assert_eq!(sides.len(), 2, "the choice should go both ways");
        // Nothing on the other side, nothing to choose.
        let (kept, edits) = run("1girl, solo, straight-on, smile");
        assert!(edits.is_empty() && kept.contains(&"straight-on".to_string()));
    }

    #[test]
    fn a_side_takes_the_coloured_kinds_of_what_it_names() {
        let mut sides = std::collections::HashSet::new();
        for scene in ["smile", "maid", "dress", "hoodie", "bikini", "jacket", "school uniform", "sweater"] {
            // (Two kinds of legwear would now fight each other first — `attire.legwear` — so the
            // second tag on the legs' side is a leg pose.)
            let (kept, _) = run(&format!("1girl, solo, upper body, white pantyhose, squatting, {scene}"));
            let frame = kept.contains(&"upper body".to_string());
            let legs = ["white pantyhose", "squatting"].map(|t| kept.contains(&t.to_string()));
            assert!(legs[0] == legs[1] && frame != legs[0], "one whole side must survive: {kept:?}");
            sides.insert(frame);
        }
        assert_eq!(sides.len(), 2, "the choice should go both ways");
        // Saying the thing is absent is not a kind of it.
        let (kept, edits) = run("1girl, solo, cropped legs, no shoes, smile");
        assert!(edits.is_empty() && kept.contains(&"no shoes".to_string()), "{kept:?}");
        assert!(names_kind_of("black shoes", "shoes") && !names_kind_of("without shoes", "shoes"));
        assert!(!names_kind_of("pantyhose pull", "pantyhose") && !names_kind_of("shoes", "high heels"));
    }

    /// Runs `line` with each scene word, so the per-prompt coin lands both ways.
    fn across_scenes(line: &str) -> Vec<Vec<String>> {
        ["smile", "maid cafe", "hoodie", "jacket", "sweater", "earrings", "choker", "blush", "wind", "sparkle"]
            .iter()
            .map(|scene| run(&format!("{line}, {scene}")).0)
            .collect()
    }

    #[test]
    fn one_figure_wears_one_outfit() {
        // A bikini and a bunny suit cannot both be worn: one goes, whole, and either may stay.
        let mut kept_bikini = std::collections::HashSet::new();
        for kept in across_scenes("1girl, solo, bikini, playboy bunny, leotard, detached collar") {
            let bikini = kept.contains(&"bikini".to_string());
            let bunny = kept.contains(&"playboy bunny".to_string()) && kept.contains(&"leotard".to_string());
            assert!(bikini != bunny, "{kept:?}");
            assert!(kept.contains(&"detached collar".to_string()), "an accessory is not an outfit: {kept:?}");
            kept_bikini.insert(bikini);
        }
        assert_eq!(kept_bikini.len(), 2, "the choice should go both ways");
        // The user's example: a swimsuit, a dress and a shirt with a skirt — one survives whole.
        for kept in across_scenes("1girl, solo, bikini, dress, grey skirt, shirt, swimsuit, white dress") {
            let outfits = [
                kept.contains(&"bikini".to_string()) && kept.contains(&"swimsuit".to_string()),
                kept.contains(&"dress".to_string()) && kept.contains(&"white dress".to_string()),
                kept.contains(&"shirt".to_string()) && kept.contains(&"grey skirt".to_string()),
            ];
            assert_eq!(outfits.iter().filter(|o| **o).count(), 1, "{kept:?}");
        }
        // A uniform and its pieces are one outfit, and nothing goes.
        let (kept, _) = run("1girl, solo, serafuku, school uniform, pleated skirt, white shirt, smile");
        assert_eq!(kept.len(), 7, "{kept:?}");
    }

    #[test]
    fn a_figure_facing_away_shows_no_face_unless_she_turns_it() {
        let (kept, _) = run("1girl, solo, facing away, red eyes, smile, open mouth, blush, black hair");
        for gone in ["red eyes", "smile", "open mouth", "blush"] {
            assert!(!kept.contains(&gone.to_string()), "{gone}: {kept:?}");
        }
        assert!(kept.contains(&"black hair".to_string()) && kept.contains(&"facing away".to_string()));
        let (kept, _) = run("1girl, solo, facing away, looking back, red eyes, smile");
        assert!(kept.contains(&"red eyes".to_string()) && kept.contains(&"smile".to_string()), "{kept:?}");
        // Shut eyes make no eye contact.
        let (kept, _) = run("1girl, solo, closed eyes, looking at viewer, smile");
        assert!(!kept.contains(&"looking at viewer".to_string()) && kept.contains(&"closed eyes".to_string()), "{kept:?}");
    }

    #[test]
    fn single_valued_attributes_keep_one_cluster_and_its_refinements() {
        let one_of = |kept: &[String], a: &[&str], b: &[&str]| {
            let has = |list: &[&str]| list.iter().all(|t| kept.contains(&t.to_string()));
            let none = |list: &[&str]| list.iter().all(|t| !kept.contains(&t.to_string()));
            (has(a) && none(b)) || (has(b) && none(a))
        };
        let mut seen = std::collections::HashSet::new();
        for kept in across_scenes("1girl, solo, standing, sitting, wariza") {
            // a posture, at random; inside the sitting cluster the specific tag
            assert!(one_of(&kept, &["standing"], &["wariza"]) && !kept.contains(&"sitting".to_string()), "{kept:?}");
            seen.insert(kept.contains(&"standing".to_string()));
        }
        assert_eq!(seen.len(), 2, "the posture choice should go both ways");
        for kept in across_scenes("1girl, solo, bedroom, indoors, beach") {
            assert!(one_of(&kept, &["bedroom", "indoors"], &["beach"]), "{kept:?}");
        }
        for kept in across_scenes("1girl, solo, white background, outdoors") {
            assert!(one_of(&kept, &["white background"], &["outdoors"]), "{kept:?}");
        }
        for kept in across_scenes("1girl, solo, night, sunset, evening") {
            assert!(one_of(&kept, &["night"], &["sunset", "evening"]), "{kept:?}");
        }
        for kept in across_scenes("1girl, solo, looking at viewer, looking to the side") {
            assert!(one_of(&kept, &["looking at viewer"], &["looking to the side"]), "{kept:?}");
        }
        for kept in across_scenes("1girl, solo, thighhighs, black thighhighs, pantyhose") {
            assert!(one_of(&kept, &["thighhighs", "black thighhighs"], &["pantyhose"]), "{kept:?}");
        }
        // Agreeing tags are left alone.
        let (kept, edits) = run("1girl, solo, outdoors, beach, day, looking at viewer, looking up, black thighhighs");
        assert!(edits.is_empty(), "{edits:?} {kept:?}");
    }

    #[test]
    fn a_pinned_outfit_is_the_one_that_stays() {
        let pinned: HashSet<String> = ["maid".to_string(), "maid headdress".to_string()].into_iter().collect();
        let options = ResolveOptions { pinned: &pinned, ..Default::default() };
        for scene in ["smile", "hoodie", "jacket", "sweater", "earrings", "choker"] {
            let d = decompose_line(&format!("1girl, solo, maid, maid headdress, bikini, beach, {scene}"), None);
            let kept: Vec<String> = resolve(d.placed().cloned().collect(), &options).0.into_iter().map(|t| t.normalized).collect();
            assert!(kept.contains(&"maid".to_string()) && !kept.contains(&"bikini".to_string()), "{kept:?}");
        }
    }

    #[test]
    fn a_colour_with_a_word_in_front_is_still_a_colour_on_a_shut_eye() {
        let (kept, _) = run("1girl, solo, closed eyes, deep red eyes, big blue eyes, glowing red eyes, smile");
        for gone in ["deep red eyes", "big blue eyes", "glowing red eyes"] {
            assert!(!kept.contains(&gone.to_string()), "{gone}: {kept:?}");
        }
        // Eye tags that are not a colour stay, and so do the closed eyes themselves.
        let (kept, _) = run("1girl, solo, closed eyes, half closed eyes, bags under eyes, smile");
        for stays in ["closed eyes", "bags under eyes", "smile"] {
            assert!(kept.contains(&stays.to_string()), "{stays}: {kept:?}");
        }
        // Nothing shut, nothing dropped.
        let (kept, _) = run("1girl, solo, deep red eyes, smile");
        assert!(kept.contains(&"deep red eyes".to_string()));
    }

    #[test]
    fn a_closed_eye_takes_its_pupils_and_rings_with_it() {
        let (kept, _) = run("1girl, solo, closed eyes, heart-shaped pupils, ringed eyes, red eyes, smile");
        for gone in ["heart-shaped pupils", "ringed eyes", "red eyes"] {
            assert!(!kept.contains(&gone.to_string()), "{gone}: {kept:?}");
        }
        assert!(kept.contains(&"closed eyes".to_string()));
    }

    fn run(line: &str) -> (Vec<String>, Vec<Edit>) {
        let d = decompose_line(line, None);
        let tags: Vec<PlacedTag> = d.placed().cloned().collect();
        let (kept, edits) = resolve(tags, &ResolveOptions::default());
        (kept.into_iter().map(|t| t.normalized).collect(), edits)
    }

    fn dropped(edits: &[Edit]) -> Vec<&str> {
        edits.iter().map(|e| e.tag.as_str()).collect()
    }

    #[test]
    fn a_position_that_ends_in_top_is_not_a_garment() {
        // `girl on top` used to be read as a garment, because the head-noun stage sees
        // `top`. Nude beside it then looked like a contradiction, and the library holds a
        // thousand prompts that carry both.
        let (kept, edits) = run("1girl, completely nude, girl on top");
        assert!(kept.contains(&"completely nude".to_string()), "{kept:?}");
        assert!(edits.is_empty(), "{edits:?}");
        let (kept, _) = run("1girl, no panties, boy on top");
        assert!(kept.contains(&"no panties".to_string()), "{kept:?}");
        // A tank top is still a garment.
        let (kept, _) = run("1girl, completely nude, tank top");
        assert!(!kept.contains(&"completely nude".to_string()), "{kept:?}");
        // Same shape, same cause: `hood` is a garment, `clitoral hood` is anatomy.
        let (kept, _) = run("1girl, completely nude, clitoral hood");
        assert!(kept.contains(&"completely nude".to_string()), "{kept:?}");
        let (kept, _) = run("1girl, completely nude, hood");
        assert!(!kept.contains(&"completely nude".to_string()), "{kept:?}");
    }

    #[test]
    fn covered_eyes_drops_eye_colour_but_an_eyepatch_does_not() {
        // The case the whole module exists for.
        let (kept, edits) = run("1girl, covered eyes, red eyes, heterochromia, white shirt");
        assert!(!kept.contains(&"red eyes".to_string()));
        assert!(!kept.contains(&"heterochromia".to_string()));
        assert!(kept.contains(&"covered eyes".to_string()));
        assert!(kept.contains(&"white shirt".to_string()));
        assert!(edits.iter().all(|e| e.rule_id.starts_with("occlusion.eyes")));

        // One eye still visible: the colour survives.
        let (kept, _) = run("1girl, one eye closed, red eyes");
        assert!(kept.contains(&"red eyes".to_string()));
        let (kept, _) = run("1girl, eyepatch, red eyes");
        assert!(kept.contains(&"red eyes".to_string()));
    }

    #[test]
    fn a_rule_the_corpus_contradicts_ships_off_but_stays_available() {
        let (kept, _) = run("1girl, sunglasses, red eyes");
        assert!(kept.contains(&"red eyes".to_string()), "sunglasses must not occlude by default");

        // ...and turning it on works, so the finding is reversible rather than deleted.
        let on: HashSet<String> = ["occlusion.sunglasses".to_string()].into_iter().collect();
        let d = decompose_line("1girl, sunglasses, red eyes", None);
        let (kept, _) = resolve(
            d.placed().cloned().collect(),
            &ResolveOptions { enabled_extra: &on, ..Default::default() },
        );
        assert!(!kept.iter().any(|t| t.normalized == "red eyes"));
    }

    #[test]
    fn two_tone_hair_may_carry_two_hues_but_not_three() {
        // The user's own character block: five hair tags, three of them hues.
        let (kept, _) = run(
            "1girl, black hair, white hair, multicolored hair, split-color hair, two-tone hair, red eyes",
        );
        let hues = kept
            .iter()
            .filter(|t| {
                facets::split_colour(t).is_some_and(|(c, h)| h == "hair" && facets::is_hue_word(c))
            })
            .count();
        assert_eq!(hues, 2, "a multicolour marker licenses a second hue, not a third");
        // The markers themselves are not hues and all survive.
        assert!(kept.contains(&"multicolored hair".to_string()));
        assert!(kept.contains(&"two-tone hair".to_string()));

        // With no marker, one hue only.
        let (kept, _) = run("1girl, black hair, white hair, blue hair");
        let hues = kept.iter().filter(|t| t.ends_with(" hair")).count();
        assert_eq!(hues, 1);
    }

    #[test]
    fn heterochromia_licenses_the_second_eye_colour() {
        let (kept, _) = run("1girl, heterochromia, red eyes, blue eyes");
        assert_eq!(kept.iter().filter(|t| t.ends_with(" eyes")).count(), 2);
        let (kept, _) = run("1girl, red eyes, blue eyes");
        assert_eq!(kept.iter().filter(|t| t.ends_with(" eyes")).count(), 1);
    }

    #[test]
    fn nude_survives_thighhighs_but_not_a_dress() {
        // "Nude except for thighhighs" is a real look, not a contradiction.
        let (kept, _) = run("1girl, nude, black thighhighs");
        assert!(kept.contains(&"nude".to_string()));
        // A dress is a contradiction, and the garment is the more specific instruction.
        let (kept, edits) = run("1girl, nude, white dress");
        assert!(!kept.contains(&"nude".to_string()));
        assert!(kept.contains(&"white dress".to_string()));
        assert!(dropped(&edits).contains(&"nude"));
    }

    #[test]
    fn pose_exclusivity_prefers_the_specific_tag() {
        let (kept, _) = run("1girl, sitting, wariza");
        assert!(kept.contains(&"wariza".to_string()));
        assert!(!kept.contains(&"sitting".to_string()));
        // Order in the prompt does not decide it — the rule's own order does.
        let (kept, _) = run("1girl, wariza, sitting");
        assert!(kept.contains(&"wariza".to_string()));
        assert!(!kept.contains(&"sitting".to_string()));
    }

    #[test]
    fn solo_yields_to_a_cast_count() {
        let (kept, _) = run("solo, 2girls, blonde hair");
        assert!(!kept.contains(&"solo".to_string()));
        assert!(kept.contains(&"2girls".to_string()));
        let (kept, _) = run("solo, hetero");
        assert!(!kept.contains(&"solo".to_string()));
        // A genuine solo prompt is left alone.
        let (kept, edits) = run("1girl, solo, blonde hair");
        assert!(kept.contains(&"solo".to_string()));
        assert!(edits.is_empty());
    }

    #[test]
    fn hair_length_keeps_the_longest() {
        let (kept, _) = run("1girl, long hair, absurdly long hair");
        assert!(kept.contains(&"absurdly long hair".to_string()));
        assert!(!kept.contains(&"long hair".to_string()));
    }

    #[test]
    fn from_behind_ships_off_but_keeps_its_exception_for_whoever_turns_it_on() {
        // The benchmark found no effect, so by default the eye colour stays.
        let (kept, _) = run("1girl, from behind, red eyes");
        assert!(kept.contains(&"red eyes".to_string()));

        let on: HashSet<String> = ["framing.from-behind".to_string()].into_iter().collect();
        let resolve_on = |line: &str| -> Vec<String> {
            let d = decompose_line(line, None);
            let (kept, _) = resolve(
                d.placed().cloned().collect(),
                &ResolveOptions { enabled_extra: &on, ..Default::default() },
            );
            kept.into_iter().map(|t| t.normalized).collect()
        };
        assert!(!resolve_on("1girl, from behind, red eyes").contains(&"red eyes".to_string()));
        assert!(resolve_on("1girl, from behind, looking back, red eyes").contains(&"red eyes".to_string()));
    }

    #[test]
    fn a_back_view_gives_way_to_what_only_the_front_shows() {
        for scene in ["smile", "maid", "dress", "hoodie", "bikini", "jacket", "skirt", "sweater", "wind", "choker"] {
            let (kept, _) = run(&format!("1girl, solo, from behind, navel, collarbone, stomach, midriff, {scene}"));
            assert!(!kept.contains(&"from behind".to_string()), "{kept:?}");
            for front in ["navel", "collarbone", "stomach", "midriff", scene] {
                assert!(kept.contains(&front.to_string()), "{front}: {kept:?}");
            }
        }
        // A kind of a front tag counts too.
        let (kept, _) = run("1girl, solo, from behind, covered navel");
        assert!(!kept.contains(&"from behind".to_string()) && kept.contains(&"covered navel".to_string()), "{kept:?}");
        // A back view shows these well enough: nothing to resolve.
        let (kept, edits) = run("1girl, solo, from behind, pussy, nipples, ass");
        assert!(kept.contains(&"from behind".to_string()) && kept.contains(&"pussy".to_string()), "{kept:?}");
        assert!(!edits.iter().any(|e| e.rule_id == "framing.back-front"), "{edits:?}");
    }

    #[test]
    fn a_plain_backdrop_gives_way_to_a_place() {
        let (kept, edits) = run("1girl, solo, white background, simple background, classroom, smile");
        assert!(kept.contains(&"classroom".to_string()) && kept.contains(&"smile".to_string()), "{kept:?}");
        assert!(!kept.iter().any(|t| t.ends_with("background")), "{kept:?}");
        assert!(edits.iter().all(|e| e.rule_id == "setting.backdrop"), "{edits:?}");
        // On its own a plain backdrop is a choice.
        let (kept, edits) = run("1girl, solo, white background, smile");
        assert!(kept.contains(&"white background".to_string()) && edits.is_empty(), "{kept:?}");
    }

    #[test]
    fn one_pair_of_feet_wears_one_kind_of_footwear() {
        let mut kinds = HashSet::new();
        for scene in ["smile", "maid", "dress", "hoodie", "bikini", "jacket", "skirt", "sweater", "wind", "choker"] {
            let (kept, _) = run(&format!("1girl, solo, black boots, sneakers, shoes, sandals, high heels, {scene}"));
            let boots = kept.contains(&"black boots".to_string());
            let shoes = kept.contains(&"sneakers".to_string()) && kept.contains(&"shoes".to_string());
            let sandals = kept.contains(&"sandals".to_string());
            assert_eq!([boots, shoes, sandals].iter().filter(|k| **k).count(), 1, "{kept:?}");
            // How a shoe is made is not a kind of shoe.
            assert!(kept.contains(&"high heels".to_string()) && kept.contains(&scene.to_string()), "{kept:?}");
            kinds.insert((boots, shoes, sandals));
        }
        assert!(kinds.len() >= 2, "{kinds:?}");
        // One kind, said twice, is no conflict.
        for line in ["1girl, solo, boots, black boots, high heels", "1girl, solo, shoes, black shoes, loafers", "1girl, solo, sandals, flip-flops"] {
            let (_, edits) = run(line);
            assert!(!edits.iter().any(|e| e.rule_id == "attire.footwear"), "{line}: {edits:?}");
        }
    }

    fn supplemented(line: &str) -> (Vec<String>, Vec<Edit>) {
        let d = decompose_line(line, None);
        let (kept, _) = resolve(d.placed().cloned().collect(), &ResolveOptions::default());
        let (out, edits) = supplement(kept, &ResolveOptions::default());
        (out.into_iter().map(|t| t.normalized).collect(), edits)
    }

    #[test]
    fn solo_is_written_right_after_1girl_when_she_is_alone() {
        let (out, edits) = supplemented("1girl, long hair, smile, white shirt, classroom");
        assert_eq!(&out[..2], ["1girl", "solo"], "{out:?}");
        assert!(edits.iter().any(|e| e.op == "add" && e.rule_id == "cast.write-solo"));
        // Already there, or someone else in the picture: left alone.
        for line in [
            "1girl, solo, smile, classroom",
            "1girl, 1boy, hetero, smile, classroom",
            "1girl, disembodied hand, smile, classroom",
            "1girl, grabbing another's breast, classroom",
            "1girl, sex from behind, classroom",
            "2girls, smile, classroom",
        ] {
            let (out, _) = supplemented(line);
            assert!(out.iter().filter(|t| *t == "solo").count() <= 1, "{line}: {out:?}");
            assert_eq!(out.contains(&"solo".to_string()), line.contains("solo"), "{line}: {out:?}");
        }
        // And never by the resolver, whose callers count what it changes.
        let d = decompose_line("1girl, smile", None);
        let (kept, edits) = resolve(d.placed().cloned().collect(), &ResolveOptions::default());
        assert_eq!(kept.len(), 2);
        assert!(edits.is_empty());
    }

    #[test]
    fn a_scene_with_nowhere_to_be_gets_a_place() {
        let mut places = HashSet::new();
        for scene in ["smile", "maid", "dress", "hoodie", "bikini", "jacket", "skirt", "sweater", "wind", "choker"] {
            let (out, _) = supplemented(&format!("1girl, solo, {scene}"));
            let added: Vec<&String> = out.iter().filter(|t| *t == "indoors" || *t == "outdoors").collect();
            assert_eq!(added.len(), 1, "{out:?}");
            assert_eq!(out.last(), added.last().copied(), "added at the end: {out:?}");
            places.insert(added[0].clone());
        }
        assert_eq!(places.len(), 2, "both places are chosen somewhere");
        // A backdrop or anything that sets the scene: left alone.
        for line in ["1girl, solo, white background", "1girl, solo, blurry background", "1girl, solo, beach", "1girl, solo, sky", "1girl, solo, night"] {
            let (out, edits) = supplemented(line);
            assert!(!out.contains(&"indoors".to_string()) && !out.contains(&"outdoors".to_string()), "{line}: {out:?}");
            assert!(!edits.iter().any(|e| e.rule_id == "setting.add-place"), "{line}");
        }
        // Turned off, it does nothing.
        let off: HashSet<String> = ["setting.add-place".to_string(), "cast.write-solo".to_string()].into_iter().collect();
        let d = decompose_line("1girl, smile", None);
        let (out, edits) = supplement(d.placed().cloned().collect(), &ResolveOptions { disabled: &off, ..Default::default() });
        assert_eq!(out.len(), 2);
        assert!(edits.is_empty());
    }

    #[test]
    fn only_what_the_renders_showed_covering_drops_a_colour() {
        // Tested and harmless — the colour stays visible, so nothing is dropped. `hair over one
        // eye` was not rendered; it follows the wink, whose control was.
        for line in [
            "1girl, half-closed eyes, red eyes",
            "1girl, hair over one eye, red eyes",
            "1girl, hood up, blonde hair",
        ] {
            let (_, edits) = run(line);
            assert!(edits.is_empty(), "{line}: {edits:?}");
        }
        let (kept, _) = run("1girl, helmet, blonde hair");
        assert!(!kept.contains(&"blonde hair".to_string()));
    }

    #[test]
    fn a_pinned_tag_is_only_dropped_by_an_occluder_when_the_policy_says_so() {
        let pinned: HashSet<String> = ["red eyes".to_string()].into_iter().collect();
        let d = decompose_line("1girl, covered eyes, red eyes", None);

        let (kept, edits) = resolve(
            d.placed().cloned().collect(),
            &ResolveOptions { pinned: &pinned, pin_policy: PinPolicy::OccluderWins, ..Default::default() },
        );
        assert!(!kept.iter().any(|t| t.normalized == "red eyes"));
        assert!(edits[0].reason.contains("pinned"), "the trace must say the pin was overruled");

        // The pin wins: the colour stays and the occluder that could not show it goes instead.
        let (kept, edits) = resolve(
            d.placed().cloned().collect(),
            &ResolveOptions { pinned: &pinned, pin_policy: PinPolicy::PinWins, ..Default::default() },
        );
        assert!(kept.iter().any(|t| t.normalized == "red eyes"));
        assert!(!kept.iter().any(|t| t.normalized == "covered eyes"), "{kept:?}");
        assert!(edits.iter().any(|e| e.reason.contains("instead of the pinned red eyes")), "{edits:?}");
    }

    #[test]
    fn a_pinned_character_loses_only_what_the_scene_hides() {
        // The user's preset, pinned, under the default policy.
        let pinned: HashSet<String> = ["black hair", "black eyes", "empty eyes", "ringed eyes", "long hair", "glasses"]
            .iter().map(|t| t.to_string()).collect();
        let options = ResolveOptions { pinned: &pinned, ..Default::default() };
        let run_pinned = |line: &str| -> Vec<String> {
            let d = decompose_line(line, None);
            resolve(d.placed().cloned().collect(), &options).0.into_iter().map(|t| t.normalized).collect()
        };
        // Shut eyes hide the eyes: the character's eye tags go, the shut eyes stay (user,
        // 2026-10-04). What the eyes do not hide stays.
        let kept = run_pinned("1girl, solo, black hair, long hair, black eyes, empty eyes, ringed eyes, glasses, closed eyes, smile");
        for t in ["closed eyes", "black hair", "long hair", "glasses", "smile"] {
            assert!(kept.contains(&t.to_string()), "{t}: {kept:?}");
        }
        for t in ["black eyes", "empty eyes", "ringed eyes"] {
            assert!(!kept.contains(&t.to_string()), "{t}: {kept:?}");
        }
        // A rule that is not about hiding spares the pin: a second hair length from the scene
        // goes, the character's own stays.
        let kept = run_pinned("1girl, solo, black hair, long hair, very long hair, smile");
        assert!(kept.contains(&"long hair".to_string()) && !kept.contains(&"very long hair".to_string()), "{kept:?}");
        // Unpinned, the length rule keeps whichever it ranks first.
        let (kept, _) = run("1girl, solo, black hair, long hair, very long hair, smile");
        assert_eq!(kept.iter().filter(|t| t.ends_with(" hair") && t.contains("long")).count(), 1, "{kept:?}");
    }

    #[test]
    fn a_side_holding_a_pinned_tag_is_the_side_that_stays() {
        // `framing.front-view` keeps one side at random; a pinned tag decides it instead.
        let pinned: HashSet<String> = ["profile".to_string()].into_iter().collect();
        let options = ResolveOptions { pinned: &pinned, pin_policy: PinPolicy::PinWins, ..Default::default() };
        for scene in ["smile", "maid", "dress", "hoodie", "bikini", "jacket", "school uniform", "sweater"] {
            let d = decompose_line(&format!("1girl, solo, straight-on, profile, from side, {scene}"), None);
            let kept: Vec<String> = resolve(d.placed().cloned().collect(), &options).0.into_iter().map(|t| t.normalized).collect();
            assert!(kept.contains(&"profile".to_string()) && !kept.contains(&"straight-on".to_string()), "{kept:?}");
        }
    }

    #[test]
    fn resolution_reaches_a_fixed_point() {
        // Everything at once: occlusion, two hue conflicts, a cast conflict and a pose one.
        let (kept, edits) = run(
            "solo, 2girls, covered eyes, red eyes, blue eyes, black hair, white hair, \
             standing, sitting, nude, white dress, open mouth, closed mouth",
        );
        assert!(!edits.is_empty());
        // Idempotent: running the result again changes nothing.
        let again = decompose_line(&kept.join(", "), None);
        let (_, second) = resolve(again.placed().cloned().collect(), &ResolveOptions::default());
        assert!(second.is_empty(), "a resolved prompt must be stable: {second:?}");
    }

    #[test]
    fn a_clean_prompt_is_left_completely_alone() {
        let (kept, edits) = run(
            "masterpiece, 1girl, solo, blonde hair, blue eyes, large breasts, smile, sitting, \
             white shirt, pleated skirt, black thighhighs, cowboy shot, classroom",
        );
        assert!(edits.is_empty(), "unexpected edits: {edits:?}");
        assert_eq!(kept.len(), 13);
    }

    #[test]
    fn fingerless_gloves_leave_the_nails_alone() {
        let (kept, _) = run("1girl, elbow gloves, nail polish");
        assert!(!kept.contains(&"nail polish".to_string()));
        // The garment exists to leave the fingertips out.
        let (kept, _) = run("1girl, fingerless gloves, nail polish");
        assert!(kept.contains(&"nail polish".to_string()));
    }

    #[test]
    fn the_vocabulary_no_curated_rule_uses_yet_still_works() {
        let d = decompose_line("1girl, closed eyes, red eyes, heterochromia, white shirt", None);
        let tags: Vec<PlacedTag> = d.placed().cloned().collect();

        assert!(holds(&Cond::Any(&[Cond::Tag("wink"), Cond::Tag("closed eyes")]), &tags));
        assert!(!holds(&Cond::Any(&[Cond::Tag("wink"), Cond::AnyTag(&["eyepatch"])]), &tags));
        assert!(holds(&Cond::Not(&Cond::Tag("wink")), &tags));
        assert!(!holds(&Cond::Not(&Cond::Tag("closed eyes")), &tags));

        // A whole region's details go; the occluder and every other region stay.
        let whole = rule(
            "test.region",
            Kind::Occlusion,
            Evidence::Curated,
            Cond::Marked { region: Region::Eyes, role: Role::Occluder },
            Act::DropRegionDetails(Region::Eyes),
            "test",
        );
        let gone = victims(&whole, &tags);
        assert!(gone.contains(&"red eyes".to_string()), "{gone:?}");
        assert!(gone.contains(&"heterochromia".to_string()), "{gone:?}");
        assert!(!gone.contains(&"closed eyes".to_string()), "{gone:?}");
        assert!(!gone.contains(&"white shirt".to_string()), "{gone:?}");
    }

    #[test]
    fn every_colour_rule_names_a_head_that_takes_a_colour() {
        // `split_colour` only answers for heads `facets` lists, so a rule about any other noun
        // would sit in the table and never fire.
        for rule in CURATED {
            if let Act::DropColoursOf(head) | Act::KeepHues { head, .. } = rule.then {
                assert!(facets::is_colour_head(head), "{}: `{head}` takes no colour", rule.id);
            }
            if let Cond::HueCount { head, .. } = rule.when {
                assert!(facets::is_colour_head(head), "{}: `{head}` takes no colour", rule.id);
            }
        }
    }

    #[test]
    fn every_rule_id_is_unique_and_only_rejected_rules_ship_off() {
        let mut ids: Vec<&str> = CURATED.iter().map(|r| r.id).collect();
        ids.sort_unstable();
        let before = ids.len();
        ids.dedup();
        assert_eq!(before, ids.len(), "duplicate rule id");

        for rule in CURATED {
            assert!(!rule.note.is_empty(), "{} needs a note", rule.id);
            // Both directions: nothing ships off on a hunch, and nothing the evidence rejected
            // is left quietly on.
            assert_eq!(
                rule.off_by_default,
                rule.evidence.rejects(),
                "{}: a rule ships off exactly when its evidence argues against it",
                rule.id
            );
        }
    }
}
