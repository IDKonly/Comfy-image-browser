//! Curated conflict and resolution ruleset.

use super::{Act, Cond, ConflictRule, Evidence, Kind};
use crate::recombine::lexicon::{Component, Region, Role};

const fn rule(
    id: &'static str,
    kind: Kind,
    evidence: Evidence,
    when: Cond,
    then: Act,
    note: &'static str,
) -> ConflictRule {
    ConflictRule {
        id,
        kind,
        evidence,
        when,
        then,
        except: &[],
        note,
        off_by_default: false,
    }
}

const fn with_except(r: ConflictRule, except: &'static [Cond]) -> ConflictRule {
    ConflictRule { except, ..r }
}

const fn shipped_off(r: ConflictRule) -> ConflictRule {
    ConflictRule {
        off_by_default: true,
        ..r
    }
}

/// Shot sizes: how much of the figure the frame takes. Two in one prompt is one too many.
const SHOTS: &[&str] = &[
    "close-up",
    "portrait",
    "upper body",
    "cowboy shot",
    "lower body",
    "full body",
    "wide shot",
    "cropped legs",
    "cropped torso",
];

/// Details of the eyes that an occluder makes unrenderable.
const EYE_DETAILS: &[&str] = &[
    "heterochromia",
    "empty eyes",
    "ringed eyes",
    "glowing eyes",
    "sparkling eyes",
    "star-shaped pupils",
    "heart-shaped pupils",
    "slit pupils",
    "symbol-shaped pupils",
];

const MOUTH_DETAILS: &[&str] = &[
    "open mouth",
    "parted lips",
    "teeth",
    "upper teeth only",
    "tongue",
    "tongue out",
    "fang",
    "fangs",
    "lips",
];

const NAIL_DETAILS: &[&str] = &[
    "nail polish",
    "fingernails",
    "long fingernails",
    "sharp fingernails",
];

/// Postures, each with its refinements, specific first.
const POSTURES: &[&[&str]] = &[
    &[
        "wariza",
        "seiza",
        "yokozuwari",
        "indian style",
        "butterfly sitting",
        "sitting",
    ],
    &["on back", "on stomach", "on side", "lying"],
    &["all fours", "kneeling"],
    &["squatting"],
    &["standing on one leg", "standing"],
];

/// What a face shows that a figure facing away cannot: eye and mouth details and expressions.
const FACE_DETAILS: &[&str] = &[
    "heterochromia",
    "empty eyes",
    "ringed eyes",
    "glowing eyes",
    "sparkling eyes",
    "star-shaped pupils",
    "heart-shaped pupils",
    "slit pupils",
    "symbol-shaped pupils",
    "open mouth",
    "parted lips",
    "teeth",
    "upper teeth only",
    "tongue",
    "tongue out",
    "fang",
    "fangs",
    "smile",
    "grin",
    "light smile",
    "smirk",
    "smug",
    "blush",
    "light blush",
    "frown",
    "pout",
    "closed eyes",
    "half-closed eyes",
    "one eye closed",
    "wink",
    "crying",
    "tears",
    "sad",
    "angry",
    "surprised",
    "embarrassed",
    ":d",
    ":o",
    ":p",
    ";d",
    "naughty face",
    "ahegao",
];

/// What a camera behind the figure cannot see.
const FRONT_ONLY: &[&str] = &["cleavage", "collarbone", "navel", "stomach", "midriff"];

/// Kinds of footwear, one per pair of feet.
const FOOTWEAR: &[&[&str]] = &[
    &["boots"],
    &[
        "shoes",
        "sneakers",
        "loafers",
        "mary janes",
        "pumps",
        "uwabaki",
    ],
    &["sandals", "flip-flops", "geta", "zouri", "slippers"],
];

/// What puts a picture somewhere: a place, the sky, the time of day, things only a place has.
const SETTINGS: &[&str] = &[
    "outdoors",
    "indoors",
    "scenery",
    "sky",
    "night sky",
    "cloud",
    "day",
    "night",
    "sunset",
    "city",
    "cityscape",
    "street",
    "alley",
    "building",
    "rooftop",
    "beach",
    "ocean",
    "water",
    "pool",
    "onsen",
    "forest",
    "tree",
    "park",
    "field",
    "grass",
    "snow",
    "rain",
    "mountain",
    "desert",
    "snowfield",
    "shrine",
    "school",
    "classroom",
    "hallway",
    "library",
    "gym",
    "locker room",
    "changing room",
    "infirmary",
    "office",
    "cafe",
    "stage",
    "room",
    "bedroom",
    "living room",
    "kitchen",
    "bathroom",
    "dressing room",
    "bed",
    "window",
    "train",
    "train interior",
    "car interior",
];

/// Where a scene is: indoors or out, with the places that settle which.
const LOCATIONS: &[&[&str]] = &[
    &[
        "indoors",
        "bedroom",
        "classroom",
        "bathroom",
        "kitchen",
        "office",
        "library",
        "gym",
        "locker room",
        "hallway",
        "living room",
        "train interior",
        "car interior",
        "changing room",
        "infirmary",
        "dressing room",
    ],
    &[
        "outdoors",
        "beach",
        "street",
        "park",
        "forest",
        "field",
        "rooftop",
        "alley",
        "shrine",
        "city",
        "mountain",
        "desert",
        "snowfield",
    ],
];

/// A backdrop that is a flat colour rather than a place.
const PLAIN_BACKDROPS: &[&str] = &[
    "simple background",
    "white background",
    "grey background",
    "gray background",
    "black background",
    "transparent background",
    "gradient background",
    "two-tone background",
    "multicolored background",
    "pink background",
    "blue background",
    "red background",
    "yellow background",
    "green background",
    "purple background",
    "orange background",
    "brown background",
    "aqua background",
    "light blue background",
    "beige background",
];
/// Everything [`LOCATIONS`] names, for the side a plain backdrop cannot share the picture with.
const PLACES: &[&str] = &[
    "indoors",
    "bedroom",
    "classroom",
    "bathroom",
    "kitchen",
    "office",
    "library",
    "gym",
    "locker room",
    "hallway",
    "living room",
    "train interior",
    "car interior",
    "changing room",
    "infirmary",
    "dressing room",
    "outdoors",
    "beach",
    "street",
    "park",
    "forest",
    "field",
    "rooftop",
    "alley",
    "shrine",
    "city",
    "mountain",
    "desert",
    "snowfield",
];

const BARE_FEET: &[&str] = &["barefoot", "toes", "soles", "toenail polish", "toenails"];

/// Tags that are canonically worn *with* nothing else — "nude except for…" is a real look.
const NUDE_COMPATIBLE: &[&str] = &[
    "thighhighs",
    "socks",
    "gloves",
    "mittens",
    "jewelry",
    "necklace",
    "choker",
    "hat",
    "glasses",
    "headphones",
    "ribbon",
    "ornament",
    "earrings",
    "bracelet",
    "anklet",
    "pantyhose",
    "shoes",
    "boots",
    "heels",
    "apron",
    "scarf",
    "leash",
    "collar",
    "halo",
];

pub const CURATED: &[ConflictRule] = &[
    // ---------------------------------------------------------------- occlusion (curated)
    with_except(
        rule(
            "occlusion.eyes",
            Kind::Occlusion,
            Evidence::Rendered {
                conflict: 0.36,
                resolved: 0.0,
                pairs: 39,
            },
            Cond::Marked {
                region: Region::Eyes,
                role: Role::Occluder,
            },
            Act::DropColoursOf("eyes"),
            "Eyes that are shut or covered cannot also be a colour. Benchmarked on real \
             prompts: with an eye colour left in, 6 of 20 `closed eyes` renders and 8 of 19 \
             covered-eye renders came out with the eyes open or showing through; with the rule, \
             none did. `half-closed eyes` made no difference and is no longer an occluder.",
        ),
        &[Cond::AnyTag(&[
            "one eye closed",
            "wink",
            "eyepatch",
            "one eye covered",
        ])],
    ),
    with_except(
        rule(
            "occlusion.eyes.details",
            Kind::Occlusion,
            Evidence::Rendered {
                conflict: 0.58,
                resolved: 0.31,
                pairs: 26,
            },
            Cond::Marked {
                region: Region::Eyes,
                role: Role::Occluder,
            },
            Act::DropTags(EYE_DETAILS),
            "The same reasoning as `occlusion.eyes`, for the eye tags that are not a colour: an \
             eye drawn with heart-shaped pupils or rings is an open eye.",
        ),
        &[Cond::AnyTag(&[
            "one eye closed",
            "wink",
            "eyepatch",
            "one eye covered",
        ])],
    ),
    rule(
        "occlusion.pupils",
        Kind::Occlusion,
        Evidence::Curated,
        Cond::Marked {
            region: Region::Eyes,
            role: Role::Occluder,
        },
        Act::DropColoursOf("pupils"),
        "Pupils are a detail of the eye and go with it.",
    ),
    rule(
        "occlusion.mouth",
        Kind::Occlusion,
        Evidence::Rendered {
            conflict: 0.75,
            resolved: 0.10,
            pairs: 20,
        },
        Cond::Marked {
            region: Region::Mouth,
            role: Role::Occluder,
        },
        Act::DropTags(MOUTH_DETAILS),
        "Something over the mouth hides it. `smile` deliberately survives — it reads on the eyes.",
    ),
    rule(
        "occlusion.hair",
        Kind::Occlusion,
        Evidence::Curated,
        Cond::AnyTag(&["helmet", "full-face helmet"]),
        Act::DropColoursOf("hair"),
        "A helmet hides the hair, so its colour has nothing to colour.",
    ),
    with_except(
        rule(
            "occlusion.nails",
            Kind::Occlusion,
            Evidence::Rendered {
                conflict: 0.60,
                resolved: 0.10,
                pairs: 20,
            },
            Cond::AnyHead(&["gloves", "mittens"]),
            Act::DropTags(NAIL_DETAILS),
            "Gloves cover the nails.",
        ),
        &[Cond::AnyTag(&[
            "fingerless gloves",
            "partially fingerless gloves",
        ])],
    ),
    rule(
        "occlusion.feet",
        Kind::Occlusion,
        Evidence::Measured {
            raw: 0.69,
            keep: 0.49,
        },
        Cond::AnyHead(&["boots", "shoes", "heels", "sneakers", "loafers", "sandals"]),
        Act::DropTags(BARE_FEET),
        "Shoes cover the feet.",
    ),
    shipped_off(rule(
        "occlusion.sunglasses",
        Kind::Occlusion,
        Evidence::Contradicted {
            raw: 1.14,
            keep: 0.94,
        },
        Cond::Tag("sunglasses"),
        Act::DropColoursOf("eyes"),
        "Off by default, and kept here so it is not re-added. Both corpora say sunglasses do not \
         consistently occlude eyes.",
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
             specific instruction.",
        ),
        &[Cond::AnyHead(NUDE_COMPATIBLE)],
    ),
    rule(
        "state.topless",
        Kind::State,
        Evidence::Curated,
        Cond::All(&[
            Cond::Tag("topless"),
            Cond::AnyHead(&["shirt", "bra", "dress", "blouse", "sweater", "top"]),
        ]),
        Act::DropTags(&["topless"]),
        "Same shape as `state.nude`, for the upper half.",
    ),
    rule(
        "state.no-panties",
        Kind::State,
        Evidence::Curated,
        Cond::All(&[
            Cond::Tag("no panties"),
            Cond::Component(Component::Clothing),
        ]),
        Act::DropTags(&["no panties"]),
        "Judgement call: no panties alongside clothing contradictions.",
    ),
    rule(
        "state.barefoot",
        Kind::State,
        Evidence::Measured {
            raw: 0.69,
            keep: 0.49,
        },
        Cond::All(&[
            Cond::Tag("barefoot"),
            Cond::AnyHead(&["boots", "shoes", "heels", "socks", "sneakers"]),
        ]),
        Act::DropTags(&["barefoot"]),
        "Barefoot beside footwear. The footwear is the more specific instruction.",
    ),
    rule(
        "state.nipples-cleavage",
        Kind::State,
        Evidence::Rendered {
            conflict: 0.62,
            resolved: 0.06,
            pairs: 16,
        },
        Cond::Tag("nipples"),
        Act::DropTags(&["cleavage"]),
        "Cleavage is the gap a garment leaves; bared nipples mean the garment is not there.",
    ),
    // ---------------------------------------------------------------- exclusivity
    rule(
        "exclusivity.tongue-smile",
        Kind::Exclusivity,
        Evidence::Rendered {
            conflict: 0.31,
            resolved: 0.0,
            pairs: 13,
        },
        Cond::Tag("tongue out"),
        Act::DropTags(&["smile"]),
        "One mouth, one expression. With the tongue out the face becomes `:p` and the smile goes.",
    ),
    rule(
        "exclusivity.hair-hue",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::HueCount {
            head: "hair",
            at_least: 2,
        },
        Act::KeepHues {
            head: "hair",
            max: 1,
        },
        "One hair hue, unless a multicolour marker licenses a second.",
    ),
    rule(
        "exclusivity.eye-hue",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::HueCount {
            head: "eyes",
            at_least: 2,
        },
        Act::KeepHues {
            head: "eyes",
            max: 1,
        },
        "One eye hue, unless `heterochromia` licenses a second.",
    ),
    rule(
        "exclusivity.hair-length",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::AnyTag(&[
            "long hair",
            "short hair",
            "very long hair",
            "absurdly long hair",
        ]),
        Act::KeepFirstOf(&[
            "absurdly long hair",
            "very long hair",
            "long hair",
            "short hair",
        ]),
        "Longest wins, because the longer tag subsumes the shorter one.",
    ),
    rule(
        "exclusivity.breast-size",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::AnyTag(&[
            "flat chest",
            "small breasts",
            "medium breasts",
            "large breasts",
            "huge breasts",
            "gigantic breasts",
        ]),
        Act::KeepFirstOf(&[
            "gigantic breasts",
            "huge breasts",
            "large breasts",
            "medium breasts",
            "small breasts",
            "flat chest",
        ]),
        "One size. Ordered largest first so a merge of two blocks keeps the more emphatic tag.",
    ),
    rule(
        "exclusivity.skin-tone",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::AnyTag(&["dark skin", "pale skin", "very dark skin", "tanned skin"]),
        Act::KeepFirstOf(&["very dark skin", "dark skin", "tanned skin", "pale skin"]),
        "One tone.",
    ),
    rule(
        "exclusivity.pose",
        Kind::Exclusivity,
        Evidence::Measured {
            raw: 0.02,
            keep: 0.04,
        },
        Cond::AnyTag(&[
            "standing",
            "sitting",
            "lying",
            "kneeling",
            "squatting",
            "wariza",
            "seiza",
            "yokozuwari",
            "all fours",
        ]),
        Act::PickCluster {
            clusters: POSTURES,
            specific: true,
        },
        "A figure is in one posture.",
    ),
    rule(
        "exclusivity.lying",
        Kind::Exclusivity,
        Evidence::Measured {
            raw: 0.17,
            keep: 0.06,
        },
        Cond::AnyTag(&["on back", "on stomach", "on side"]),
        Act::KeepFirstOf(&["on back", "on stomach", "on side"]),
        "One way up.",
    ),
    rule(
        "exclusivity.mouth",
        Kind::Exclusivity,
        Evidence::Measured {
            raw: 0.05,
            keep: 0.11,
        },
        Cond::AnyTag(&["open mouth", "closed mouth"]),
        Act::KeepFirstOf(&["open mouth", "closed mouth"]),
        "Open or closed.",
    ),
    rule(
        "exclusivity.gaze-vertical",
        Kind::Exclusivity,
        Evidence::Rendered {
            conflict: 1.0,
            resolved: 0.0,
            pairs: 4,
        },
        Cond::All(&[Cond::Tag("looking up"), Cond::Tag("looking down")]),
        Act::PickOne(&["looking up", "looking down"]),
        "One way to look, up or down, chosen at random.",
    ),
    // ---------------------------------------------------------------- cast
    rule(
        "cast.solo-vs-count",
        Kind::Cast,
        Evidence::Measured {
            raw: 0.00,
            keep: 0.00,
        },
        Cond::All(&[
            Cond::Tag("solo"),
            Cond::AnyTag(&[
                "2girls",
                "3girls",
                "4girls",
                "5girls",
                "6+girls",
                "multiple girls",
                "multiple boys",
                "2boys",
                "3boys",
            ]),
        ]),
        Act::DropTags(&["solo"]),
        "`solo` and a count of two. The count is the more specific instruction.",
    ),
    rule(
        "cast.solo-vs-partner",
        Kind::Cast,
        Evidence::Measured {
            raw: 0.01,
            keep: 0.00,
        },
        Cond::All(&[
            Cond::Tag("solo"),
            Cond::AnyTag(&["hetero", "yuri", "yaoi", "couple", "group"]),
        ]),
        Act::DropTags(&["solo"]),
        "An act that needs two people is not solo.",
    ),
    rule(
        "cast.count",
        Kind::Cast,
        Evidence::Curated,
        Cond::AnyTag(&["1girl", "2girls", "3girls", "4girls", "5girls", "6+girls"]),
        Act::KeepFirstOf(&["6+girls", "5girls", "4girls", "3girls", "2girls", "1girl"]),
        "Two different counts of the same cast. Largest wins.",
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
            Evidence::Rendered {
                conflict: 0.62,
                resolved: 0.24,
                pairs: 672,
            },
            Cond::All(&[Cond::Tag("1girl"), Cond::Not(&Cond::Tag("solo"))]),
            Act::InsertAfter {
                tag: "solo",
                anchor: "1girl",
            },
            "One girl and nobody else, written `1girl` alone: `solo` goes in right after it.",
        ),
        &[Cond::SomeoneElse],
    ),
    // ---------------------------------------------------------------- framing
    rule(
        "framing.shot",
        Kind::Framing,
        Evidence::Rendered {
            conflict: 0.64,
            resolved: 0.04,
            pairs: 39,
        },
        Cond::AnyTag(SHOTS),
        Act::PickOne(SHOTS),
        "One framing, chosen at random.",
    ),
    rule(
        "framing.angle",
        Kind::Framing,
        Evidence::Curated,
        Cond::All(&[Cond::Tag("from above"), Cond::Tag("from below")]),
        Act::PickOne(&["from above", "from below"]),
        "The camera is in one place, above or below, chosen at random.",
    ),
    rule(
        "framing.front-view",
        Kind::Framing,
        Evidence::Rendered {
            conflict: 1.0,
            resolved: 0.19,
            pairs: 12,
        },
        Cond::Tag("straight-on"),
        Act::PickSide(&["straight-on"], &["profile", "from side", "looking back"]),
        "A camera square in front of the figure, or one that sees her side or her turning back.",
    ),
    rule(
        "framing.upper-body-legs",
        Kind::Framing,
        Evidence::Rendered {
            conflict: 0.56,
            resolved: 0.0,
            pairs: 16,
        },
        Cond::Tag("upper body"),
        Act::PickSide(
            &["upper body"],
            &["thighhighs", "pantyhose", "sitting", "squatting"],
        ),
        "An upper-body frame, or legwear and leg poses it leaves out — one or the other.",
    ),
    rule(
        "framing.cropped-feet",
        Kind::Framing,
        Evidence::Rendered {
            conflict: 0.53,
            resolved: 0.08,
            pairs: 32,
        },
        Cond::AnyTag(&["cropped legs", "feet out of frame"]),
        Act::PickSide(
            &["cropped legs", "feet out of frame"],
            &["barefoot", "high heels", "toes", "shoes"],
        ),
        "A frame that cuts the feet off, or the feet and what is on them — one or the other.",
    ),
    rule(
        "framing.back-front",
        Kind::Framing,
        Evidence::Rendered {
            conflict: 0.75,
            resolved: 0.12,
            pairs: 4,
        },
        Cond::All(&[Cond::Tag("from behind"), Cond::AnyHead(FRONT_ONLY)]),
        Act::DropTags(&["from behind"]),
        "A back view beside what only a front view shows: the back view goes.",
    ),
    shipped_off(with_except(
        rule(
            "framing.from-behind",
            Kind::Framing,
            Evidence::Rendered {
                conflict: 0.05,
                resolved: 0.05,
                pairs: 20,
            },
            Cond::Tag("from behind"),
            Act::DropColoursOf("eyes"),
            "Off by default. Facing away, leaving eye colour in made no difference in renders.",
        ),
        &[Cond::AnyTag(&[
            "looking back",
            "looking at viewer",
            "turning head",
            "looking to the side",
        ])],
    )),
    rule(
        "framing.scene",
        Kind::Framing,
        Evidence::Measured {
            raw: 0.00,
            keep: 0.00,
        },
        Cond::AnyTag(PLACES),
        Act::PickCluster {
            clusters: LOCATIONS,
            specific: false,
        },
        "Indoors or outdoors, one or the other, chosen at random.",
    ),
    rule(
        "setting.backdrop",
        Kind::Framing,
        Evidence::Curated,
        Cond::All(&[Cond::AnyTag(PLAIN_BACKDROPS), Cond::AnyTag(PLACES)]),
        Act::DropTags(PLAIN_BACKDROPS),
        "A flat-colour backdrop beside a place: the place stays.",
    ),
    with_except(
        rule(
            "setting.add-place",
            Kind::Framing,
            Evidence::Rendered {
                conflict: 0.29,
                resolved: 0.11,
                pairs: 139,
            },
            Cond::Not(&Cond::AnyHead(&["background"])),
            Act::AddOneOf(&["indoors", "outdoors"]),
            "A scene with nowhere to be gets `indoors` or `outdoors`, chosen at random.",
        ),
        &[Cond::AnyTag(SETTINGS)],
    ),
    rule(
        "framing.time",
        Kind::Framing,
        Evidence::Curated,
        Cond::AnyTag(&[
            "day", "daytime", "night", "midnight", "sunset", "evening", "dusk", "twilight",
            "sunrise", "dawn",
        ]),
        Act::PickCluster {
            clusters: &[
                &["day", "daytime"],
                &["night", "midnight"],
                &["sunset", "evening", "dusk", "twilight"],
                &["sunrise", "dawn"],
            ],
            specific: false,
        },
        "One time of day, chosen at random.",
    ),
    // ---------------------------------------------------------------- attire
    rule(
        "attire.one-outfit",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::Component(Component::Clothing),
        Act::KeepOneOutfit,
        "One figure wears one outfit: a whole garment, a set of separates or an ensemble.",
    ),
    rule(
        "attire.legwear",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::AnyHead(&["thighhighs", "pantyhose", "tights", "kneehighs"]),
        Act::PickCluster {
            clusters: &[&["thighhighs"], &["pantyhose", "tights"], &["kneehighs"]],
            specific: false,
        },
        "One pair of legs wears one kind of legwear.",
    ),
    rule(
        "attire.footwear",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::AnyHead(&[
            "boots",
            "shoes",
            "sneakers",
            "loafers",
            "pumps",
            "uwabaki",
            "sandals",
            "flip-flops",
            "geta",
            "zouri",
            "slippers",
        ]),
        Act::PickCluster {
            clusters: FOOTWEAR,
            specific: false,
        },
        "One pair of feet wears one kind of footwear — boots, shoes or sandals.",
    ),
    // ---------------------------------------------------------------- gaze and visibility
    rule(
        "exclusivity.gaze",
        Kind::Exclusivity,
        Evidence::Curated,
        Cond::AnyTag(&[
            "looking at viewer",
            "eye contact",
            "looking away",
            "looking to the side",
            "looking ahead",
            "looking afar",
        ]),
        Act::PickCluster {
            clusters: &[
                &["looking at viewer", "eye contact"],
                &["looking away"],
                &["looking to the side"],
                &["looking ahead"],
                &["looking afar"],
            ],
            specific: false,
        },
        "The eyes look one way, kept at random.",
    ),
    rule(
        "occlusion.gaze",
        Kind::Occlusion,
        Evidence::Curated,
        Cond::AnyTag(&["closed eyes", "eyes closed"]),
        Act::DropTags(&["looking at viewer", "eye contact"]),
        "Shut eyes make no eye contact.",
    ),
    with_except(
        rule(
            "visibility.facing-away.eyes",
            Kind::Occlusion,
            Evidence::Curated,
            Cond::Tag("facing away"),
            Act::DropColoursOf("eyes"),
            "Facing away, the eye colour goes unless the head turns back to the camera.",
        ),
        &[Cond::AnyTag(&[
            "looking back",
            "looking at viewer",
            "turning head",
            "looking to the side",
            "profile",
            "from side",
            "looking over shoulder",
        ])],
    ),
    with_except(
        rule(
            "visibility.facing-away.face",
            Kind::Occlusion,
            Evidence::Curated,
            Cond::Tag("facing away"),
            Act::DropTags(FACE_DETAILS),
            "Facing away, face details and expressions go unless the head turns back.",
        ),
        &[Cond::AnyTag(&[
            "looking back",
            "looking at viewer",
            "turning head",
            "looking to the side",
            "profile",
            "from side",
            "looking over shoulder",
        ])],
    ),
];
