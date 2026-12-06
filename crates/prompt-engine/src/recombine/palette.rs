//! Colour vocabulary beyond `<colour> <head>` — patterns, materials, the hue wheel, and what
//! each garment is *for* in an outfit.
//!
//! [`crate::workshop::facets`] already knows which `<colour> <head>` pairs exist. What it does not
//! know is anything about the colours themselves: that `teal` sits beside `cyan` on the wheel,
//! that `black` is a neutral, that legwear is usually neutral while a bowtie is the accent.
//! Recolouring at random needs all of that, because independent draws per garment is exactly
//! the incoherence the bundle sampler was built to avoid — a lime jacket over a magenta skirt
//! is *valid* and still wrong.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use crate::workshop::facets;

/// Patterns and prints. Stripped with the colour, because they fix the design just as firmly.
///
/// Longest first at match time — `vertical-striped` must be tried before `striped`.
pub const PATTERNS: &[&str] = &[
    "vertical-striped",
    "horizontal-striped",
    "diagonal-striped",
    "striped",
    "plaid",
    "tartan",
    "checkered",
    "gingham",
    "polka dot",
    "argyle",
    "houndstooth",
    "camouflage",
    "paisley",
    "tie-dye",
    "floral print",
    "animal print",
    "leopard print",
    "tiger print",
    "zebra print",
    "cow print",
    "star print",
    "heart print",
    "dragon print",
    "pinstripe",
    "lace",
    "lace-trimmed",
    "frilled",
    "ribbed",
    "fur-trimmed",
    "print",
];

/// Materials, kept by default.
///
/// A material is part of what the garment *is*. Stripping `leather` from `leather jacket`
/// does not free the model to choose — it deletes the garment the user picked.
pub const MATERIALS: &[&str] = &[
    "denim",
    "leather",
    "latex",
    "velvet",
    "silk",
    "satin",
    "knit",
    "wool",
    "mesh",
    "fishnet",
    "sheer",
    "see-through",
    "metallic",
    "chiffon",
    "corduroy",
    "tweed",
];

/// Head nouns that must be **deleted** rather than stripped back to the bare word.
pub const BARE_FORBIDDEN: &[&str] = &[
    "background",
    "theme",
    "eyes",
    "pupils",
    "hair",
    "skin",
    "wings",
    "horns",
    "feathers",
    "lighting",
    "border",
    "aura",
    "nails",
];

/// What a garment does in an outfit. Decides which hue of a scheme it gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// The largest area — takes the scheme's main hue.
    Dominant,
    /// Below the waist, usually a shade of the dominant or its neighbour.
    Secondary,
    /// Small and saturated: a bow, a tie, a choker.
    Accent,
    /// Legwear and footwear, which the corpus keeps overwhelmingly neutral.
    Legwear,
    Underlayer,
    Glove,
    Headwear,
}

const ROLES: &[(&str, Role)] = &[
    ("dress", Role::Dominant),
    ("shirt", Role::Dominant),
    ("jacket", Role::Dominant),
    ("coat", Role::Dominant),
    ("sweater", Role::Dominant),
    ("hoodie", Role::Dominant),
    ("leotard", Role::Dominant),
    ("swimsuit", Role::Dominant),
    ("bikini", Role::Dominant),
    ("skirt", Role::Secondary),
    ("shorts", Role::Secondary),
    ("bow", Role::Accent),
    ("ribbon", Role::Accent),
    ("necktie", Role::Accent),
    ("bowtie", Role::Accent),
    ("scarf", Role::Accent),
    ("vest", Role::Dominant),
    ("cardigan", Role::Dominant),
    ("apron", Role::Dominant),
    ("pants", Role::Secondary),
    ("choker", Role::Accent),
    ("thighhighs", Role::Legwear),
    ("socks", Role::Legwear),
    ("pantyhose", Role::Legwear),
    ("boots", Role::Legwear),
    ("shoes", Role::Legwear),
    ("footwear", Role::Legwear),
    ("bra", Role::Underlayer),
    ("panties", Role::Underlayer),
    ("gloves", Role::Glove),
    ("hat", Role::Headwear),
];

/// Where a colour word sits, so a scheme can reason about it.
#[derive(Debug, Clone, Copy)]
pub struct Swatch {
    pub word: &'static str,
    /// Degrees on the wheel. Meaningless for a neutral.
    pub hue: f32,
    /// 0 = black, 1 = white.
    pub lightness: f32,
    pub neutral: bool,
}

const fn hue(word: &'static str, hue: f32, lightness: f32) -> Swatch {
    Swatch {
        word,
        hue,
        lightness,
        neutral: false,
    }
}

const fn neutral(word: &'static str, lightness: f32) -> Swatch {
    Swatch {
        word,
        hue: 0.0,
        lightness,
        neutral: true,
    }
}

/// Every hue-bearing word in `facets::COLOURS`, placed.
pub const SWATCHES: &[Swatch] = &[
    hue("red", 0.0, 0.5),
    hue("scarlet", 10.0, 0.5),
    hue("crimson", 350.0, 0.4),
    hue("dark red", 0.0, 0.3),
    hue("pink", 330.0, 0.7),
    hue("light pink", 330.0, 0.85),
    hue("magenta", 300.0, 0.5),
    hue("purple", 285.0, 0.45),
    hue("dark purple", 285.0, 0.28),
    hue("light purple", 285.0, 0.75),
    hue("violet", 275.0, 0.5),
    hue("lavender", 270.0, 0.82),
    hue("navy", 225.0, 0.25),
    hue("blue", 220.0, 0.5),
    hue("dark blue", 220.0, 0.3),
    hue("light blue", 205.0, 0.78),
    hue("cyan", 190.0, 0.6),
    hue("aqua", 185.0, 0.65),
    hue("teal", 180.0, 0.4),
    hue("mint", 160.0, 0.8),
    hue("green", 120.0, 0.45),
    hue("dark green", 120.0, 0.27),
    hue("light green", 120.0, 0.75),
    hue("yellow", 55.0, 0.75),
    hue("blonde", 48.0, 0.78),
    hue("gold", 45.0, 0.6),
    hue("golden", 45.0, 0.6),
    hue("orange", 30.0, 0.6),
    hue("peach", 25.0, 0.82),
    hue("light brown", 30.0, 0.62),
    hue("brown", 25.0, 0.35),
    hue("dark brown", 25.0, 0.22),
    neutral("dark grey", 0.3),
    neutral("black", 0.05),
    neutral("white", 0.97),
    neutral("grey", 0.5),
    neutral("gray", 0.5),
    neutral("silver", 0.75),
    neutral("ivory", 0.94),
    neutral("cream", 0.92),
    neutral("beige", 0.85),
    neutral("tan", 0.7),
    neutral("platinum", 0.88),
    neutral("pale", 0.88),
];

/// How the hues of one outfit relate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    /// One hue throughout, varied by lightness.
    Monochrome,
    /// Neighbours on the wheel, within about 30°.
    Analogous,
    /// The accent sits opposite the dominant.
    Complementary,
    /// Three hues evenly spaced.
    Triadic,
    /// A neutral dominant with one saturated accent. Weighted highest, because it is what
    /// the corpus overwhelmingly does — a white shirt with a red bowtie.
    NeutralAccent,
}

impl Scheme {
    pub const ALL: &'static [Scheme] = &[
        Scheme::NeutralAccent,
        Scheme::Analogous,
        Scheme::Monochrome,
        Scheme::Complementary,
        Scheme::Triadic,
    ];

    pub fn weight(self) -> f64 {
        match self {
            Scheme::NeutralAccent => 4.0,
            Scheme::Analogous => 3.0,
            Scheme::Monochrome => 2.0,
            Scheme::Complementary => 1.5,
            Scheme::Triadic => 1.0,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Scheme::Monochrome => "monochrome",
            Scheme::Analogous => "analogous",
            Scheme::Complementary => "complementary",
            Scheme::Triadic => "triadic",
            Scheme::NeutralAccent => "neutral+accent",
        }
    }
}

static ROLE_INDEX: LazyLock<HashMap<&'static str, Role>> =
    LazyLock::new(|| ROLES.iter().copied().collect());
static SWATCH_INDEX: LazyLock<HashMap<&'static str, &'static Swatch>> =
    LazyLock::new(|| SWATCHES.iter().map(|s| (s.word, s)).collect());
static BARE_FORBIDDEN_SET: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| BARE_FORBIDDEN.iter().copied().collect());

static MODIFIERS: LazyLock<Vec<(&'static str, Modifier)>> = LazyLock::new(|| {
    let mut all: Vec<(&'static str, Modifier)> = PATTERNS
        .iter()
        .map(|p| (*p, Modifier::Pattern))
        .chain(MATERIALS.iter().map(|m| (*m, Modifier::Material)))
        .collect();
    all.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.0.cmp(b.0)));
    all
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modifier {
    Colour,
    Pattern,
    Material,
}

/// The role a head noun plays in an outfit, if it is a garment at all.
pub fn role_of(head: &str) -> Option<Role> {
    ROLE_INDEX.get(head).copied()
}

/// Where a colour word sits on the wheel. `None` for a word with no single hue.
pub fn swatch(word: &str) -> Option<&'static Swatch> {
    SWATCH_INDEX.get(word).copied()
}

/// Whether stripping a head noun back to its bare form would leave a meaningless tag.
pub fn bare_is_forbidden(head: &str) -> bool {
    BARE_FORBIDDEN_SET.contains(head)
}

/// Split `<modifier> <head>` where the modifier may be a colour, a pattern or a material.
pub fn split_modifier(normalized: &str) -> Option<(&str, &str, Modifier)> {
    if let Some((colour, head)) = facets::split_colour(normalized) {
        return Some((colour, head, Modifier::Colour));
    }
    for (word, kind) in MODIFIERS.iter() {
        if let Some(rest) = normalized.strip_prefix(*word) {
            if let Some(head) = rest.strip_prefix(' ') {
                if !head.is_empty() {
                    return Some((word, head, *kind));
                }
            }
        }
    }
    None
}

/// Shortest way round the wheel between two hues, in degrees.
pub fn hue_distance(a: f32, b: f32) -> f32 {
    let d = (a - b).abs() % 360.0;
    if d > 180.0 {
        360.0 - d
    } else {
        d
    }
}

/// Hue-bearing swatches sorted by how far they sit from `target`, nearest first.
pub fn nearest_hues(target: f32) -> Vec<&'static Swatch> {
    let mut hues: Vec<&'static Swatch> = SWATCHES.iter().filter(|s| !s.neutral).collect();
    hues.sort_by(|a, b| {
        hue_distance(a.hue, target)
            .partial_cmp(&hue_distance(b.hue, target))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.word.cmp(b.word))
    });
    hues
}

/// The neutrals, light to dark. The second rung of the fallback ladder.
pub fn neutrals() -> Vec<&'static Swatch> {
    let mut n: Vec<&'static Swatch> = SWATCHES.iter().filter(|s| s.neutral).collect();
    n.sort_by(|a, b| {
        b.lightness
            .partial_cmp(&a.lightness)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_swatch_is_a_colour_facets_knows() {
        for swatch in SWATCHES {
            assert!(
                facets::is_colour_word(swatch.word),
                "{} is not in facets",
                swatch.word
            );
            assert!(
                facets::is_hue_word(swatch.word),
                "{} is not a hue word",
                swatch.word
            );
        }
    }

    #[test]
    fn every_hue_word_has_a_swatch() {
        for word in facets::colour_words() {
            if facets::is_hue_word(word) {
                assert!(swatch(word).is_some(), "{word} has no swatch");
            }
        }
    }

    #[test]
    fn patterns_and_colours_never_claim_the_same_word() {
        for pattern in PATTERNS {
            assert!(
                !facets::is_colour_word(pattern),
                "{pattern} is already a colour word"
            );
        }
        for material in MATERIALS {
            assert!(
                !facets::is_colour_word(material),
                "{material} is already a colour word"
            );
        }
    }

    #[test]
    fn a_modifier_splits_off_whatever_kind_it_is() {
        assert_eq!(
            split_modifier("blue shirt"),
            Some(("blue", "shirt", Modifier::Colour))
        );
        assert_eq!(
            split_modifier("striped shirt"),
            Some(("striped", "shirt", Modifier::Pattern))
        );
        assert_eq!(
            split_modifier("denim shorts"),
            Some(("denim", "shorts", Modifier::Material))
        );
        assert_eq!(
            split_modifier("vertical-striped thighhighs"),
            Some(("vertical-striped", "thighhighs", Modifier::Pattern))
        );
        assert_eq!(
            split_modifier("light blue dress"),
            Some(("light blue", "dress", Modifier::Colour))
        );
        assert_eq!(split_modifier("pleated skirt"), None);
    }

    #[test]
    fn the_wheel_knows_which_colours_are_neighbours() {
        let near = nearest_hues(180.0);
        assert_eq!(near[0].word, "teal");
        let top: Vec<&str> = near.iter().take(4).map(|s| s.word).collect();
        assert!(top.contains(&"aqua") && top.contains(&"cyan"), "{top:?}");
        assert!(hue_distance(0.0, 180.0) > 179.0);
        assert!(hue_distance(350.0, 10.0) < 21.0, "the wheel must wrap");
    }

    #[test]
    fn legwear_is_a_different_job_from_a_bowtie() {
        assert_eq!(role_of("thighhighs"), Some(Role::Legwear));
        assert_eq!(role_of("bow"), Some(Role::Accent));
        assert_eq!(role_of("dress"), Some(Role::Dominant));
        assert_eq!(role_of("hair"), None);
        assert_eq!(role_of("background"), None);
    }

    #[test]
    fn the_heads_that_must_not_go_bare_are_the_non_garments() {
        for head in BARE_FORBIDDEN {
            assert!(
                role_of(head).is_none(),
                "{head} is a garment and should be strippable"
            );
        }
        assert!(bare_is_forbidden("background"));
        assert!(!bare_is_forbidden("shirt"));
    }

    #[test]
    fn neutrals_come_back_light_first() {
        let n = neutrals();
        assert_eq!(n[0].word, "white");
        assert_eq!(n[n.len() - 1].word, "black");
    }

    #[test]
    fn dark_grey_is_neutral_not_red_hue() {
        let dg = swatch("dark grey").expect("dark grey swatch exists");
        assert!(dg.neutral, "dark grey must be achromatic/neutral");
        assert!(
            !nearest_hues(0.0).iter().any(|s| s.word == "dark grey"),
            "dark grey must not appear as a red hue"
        );
        assert!(
            neutrals().iter().any(|s| s.word == "dark grey"),
            "dark grey must appear in neutrals()"
        );
    }
}
