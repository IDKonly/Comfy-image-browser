//! Facets — families of interchangeable tags, collapsed into one slot.
//!
//! Dropping `blonde hair` removes the identity but also removes the *hair*. A facet
//! keeps the slot and varies what fills it: every `<colour> hair` tag in the run folds
//! onto one token, the lines that differed only by hair colour now merge, and at the end
//! the token expands to the alternation of the colours actually seen:
//!
//! ```text
//! 1girl, blonde hair, outdoors     ─┐
//! 1girl, black hair, outdoors      ─┼─►  1girl, {blonde hair|black hair|brown hair}, outdoors
//! 1girl, brown hair, outdoors      ─┘
//! ```
//!
//! The alternation is the same `{a|b}` syntax the merger already emits and
//! `expansion.rs` already expands, so a facet-built line is an ordinary wildcard line.
//!
//! A facet is `<modifier> <head>` over a closed vocabulary — a *colour* of hair, a
//! *length* of hair, a *species* of ears — plus any irregular members that belong to the
//! same family but do not fit the pattern (`flat chest` alongside `<size> breasts`).
//! Closed vocabularies are the point: matching every tag that merely ends in ` hair`
//! would swallow `hair ornament` and `pubic hair` too.

use std::collections::{HashMap, HashSet};

/// The modifier vocabularies a facet can draw from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vocab {
    Colour,
    Length,
    Size,
    Species,
}

const COLOURS: &[&str] = &[
    "aqua", "beige", "black", "blonde", "blue", "brown", "cyan", "green", "grey", "gray",
    "orange", "pink", "purple", "red", "silver", "white", "yellow", "teal", "violet",
    "magenta", "lavender", "crimson", "scarlet", "navy", "mint", "peach", "cream",
    "ivory", "gold", "golden", "platinum", "tan", "pale",
    "light blue", "light brown", "light green", "light purple", "light pink",
    "dark blue", "dark brown", "dark green", "dark red", "dark purple", "dark grey",
    // Not colours as such, but they occupy the same slot: a tag says *what colour*, and
    // these are the answers that are not a single colour.
    "multicolored", "two-tone", "gradient", "rainbow", "streaked", "split-color",
    "colored inner", "alternate",
];

const LENGTHS: &[&str] = &[
    "long", "short", "very long", "absurdly long", "medium", "shoulder-length",
    "chin-length", "ear length", "neck length", "waist length", "hip length",
    "floor length", "big", "huge",
];

const SIZES: &[&str] = &[
    "small", "medium", "large", "huge", "gigantic", "giant", "massive", "modest",
];

/// Species words that form `<x> ears` / `<x> tail` / `<x> girl`. Kept beside
/// [`super::identity`]'s list because the two rules answer different questions and are
/// free to diverge.
const SPECIES: &[&str] = &[
    "cat", "dog", "fox", "wolf", "rabbit", "bunny", "mouse", "rat", "bear", "bird",
    "deer", "goat", "horse", "sheep", "cow", "pig", "squirrel", "tiger", "lion",
    "panther", "leopard", "weasel", "raccoon", "ferret", "otter", "snake", "shark",
    "fish", "orca", "dolphin", "whale", "penguin", "owl", "crow", "bat", "moth",
    "butterfly", "bee", "spider", "frog", "crab", "dragon", "demon", "ghost", "oni",
    "angel", "succubus", "vampire", "mermaid", "harpy", "centaur", "slime", "plant",
    "robot", "android", "alien", "monkey", "elf", "fairy", "lamia", "animal", "fake",
    "pointy", "long", "floppy", "droopy", "extra",
];

fn vocab_words(v: Vocab) -> &'static [&'static str] {
    match v {
        Vocab::Colour => COLOURS,
        Vocab::Length => LENGTHS,
        Vocab::Size => SIZES,
        Vocab::Species => SPECIES,
    }
}

pub struct FacetDef {
    /// Stable id, also the basis of the slot token. Never change one in place — a saved
    /// filter refers to facets by id.
    pub id: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    /// `<modifier> <head>` pattern, when the family has one.
    pub pattern: Option<(Vocab, &'static str)>,
    /// Members that belong to the family but do not fit the pattern.
    pub extra: &'static [&'static str],
}

/// Head nouns that take a colour. One entry per facet, so the UI can switch the colour
/// of hair independently from the colour of a dress.
const COLOURED: &[(&str, &str, &str)] = &[
    ("hair", "Hair colour", "blonde hair, black hair, two-tone hair"),
    ("eyes", "Eye colour", "blue eyes, red eyes, heterochromia"),
    ("pupils", "Pupil colour", "green pupils, orange pupils"),
    ("dress", "Dress colour", "white dress, black dress"),
    ("shirt", "Shirt colour", "white shirt, blue shirt"),
    ("skirt", "Skirt colour", "black skirt, pleated skirt colours"),
    ("jacket", "Jacket colour", "black jacket, red jacket"),
    ("gloves", "Glove colour", "black gloves, white gloves"),
    ("thighhighs", "Thighhigh colour", "black thighhighs, white thighhighs"),
    ("socks", "Sock colour", "white socks, black socks"),
    ("footwear", "Footwear colour", "black footwear, brown footwear"),
    ("shoes", "Shoe colour", "black shoes, brown shoes"),
    ("boots", "Boot colour", "black boots, knee boots colours"),
    ("bow", "Bow colour", "red bow, black bow"),
    ("ribbon", "Ribbon colour", "red ribbon, white ribbon"),
    ("necktie", "Necktie colour", "red necktie, black necktie"),
    ("bowtie", "Bowtie colour", "red bowtie, black bowtie"),
    ("scarf", "Scarf colour", "red scarf, white scarf"),
    ("apron", "Apron colour", "white apron, black apron"),
    ("vest", "Vest colour", "black vest, brown vest"),
    ("cardigan", "Cardigan colour", "grey cardigan, white cardigan"),
    ("pants", "Trouser colour", "black pants, white pants"),
    ("hat", "Hat colour", "black hat, white hat"),
    ("choker", "Choker colour", "black choker, blue choker"),
    ("bikini", "Bikini colour", "white bikini, black bikini"),
    ("swimsuit", "Swimsuit colour", "black swimsuit, blue swimsuit"),
    ("panties", "Panty colour", "white panties, black panties"),
    ("bra", "Bra colour", "white bra, black bra"),
    ("leotard", "Leotard colour", "black leotard, white leotard"),
    ("coat", "Coat colour", "black coat, white coat"),
    ("sweater", "Sweater colour", "white sweater, brown sweater"),
    ("hoodie", "Hoodie colour", "black hoodie, grey hoodie"),
    ("shorts", "Shorts colour", "black shorts, denim shorts colours"),
    ("pantyhose", "Pantyhose colour", "black pantyhose, white pantyhose"),
    ("nails", "Nail colour", "black nails, red nails"),
    ("wings", "Wing colour", "black wings, white wings"),
    ("horns", "Horn colour", "black horns, white horns"),
    ("feathers", "Feather colour", "blue feathers, gradient feathers"),
    ("background", "Background colour", "white background, blue background"),
    ("theme", "Colour theme", "monochrome themes — blue theme, pink theme"),
];

/// Facets that are not `<colour> <noun>`.
const OTHERS: &[FacetDef] = &[
    FacetDef {
        id: "length:hair",
        label: "Hair length",
        hint: "long hair, short hair, very long hair",
        pattern: Some((Vocab::Length, "hair")),
        extra: &["absurdly long hair", "big hair"],
    },
    FacetDef {
        id: "size:breasts",
        label: "Breast size",
        hint: "small / medium / large / huge breasts, flat chest",
        pattern: Some((Vocab::Size, "breasts")),
        extra: &["flat chest", "gigantic breasts", "breasts"],
    },
    FacetDef {
        id: "species:ears",
        label: "Ears",
        hint: "cat ears, fox ears, pointy ears",
        pattern: Some((Vocab::Species, "ears")),
        extra: &["ears"],
    },
    FacetDef {
        id: "species:tail",
        label: "Tail",
        hint: "cat tail, fox tail, wolf tail",
        pattern: Some((Vocab::Species, "tail")),
        extra: &["tail"],
    },
    FacetDef {
        id: "species:girl",
        label: "Species",
        hint: "cat girl, fox girl, demon girl",
        pattern: Some((Vocab::Species, "girl")),
        extra: &[],
    },
    FacetDef {
        id: "tone:skin",
        label: "Skin tone",
        hint: "dark skin, pale skin, dark-skinned female",
        pattern: None,
        extra: &[
            "dark skin", "very dark skin", "pale skin", "tan", "tanned skin",
            "dark-skinned female", "dark-skinned male", "light-skinned female",
            "light-skinned male", "shiny skin",
        ],
    },
    FacetDef {
        id: "count:cast",
        label: "Cast size",
        hint: "1girl, 2girls, multiple girls, solo",
        pattern: None,
        extra: &[
            "solo", "1girl", "2girls", "3girls", "4girls", "5girls", "6+girls",
            "multiple girls", "1boy", "2boys", "3boys", "multiple boys",
        ],
    },
    FacetDef {
        id: "style:hair",
        label: "Hairstyle",
        hint: "twintails, ponytail, braid, bun, bob cut",
        pattern: None,
        extra: &[
            "twintails", "short twintails", "low twintails", "high ponytail",
            "ponytail", "side ponytail", "twin braids", "single braid", "braid",
            "braided ponytail", "crown braid", "side braid", "french braid",
            "hair bun", "double bun", "single hair bun", "braided bun", "cone hair bun",
            "bob cut", "hime cut", "drill hair", "twin drills", "wavy hair",
            "curly hair", "straight hair", "messy hair", "hair down", "hair up",
            "one side up", "two side up", "half updo", "ahoge", "sidelocks",
        ],
    },
];

lazy_static::lazy_static! {
    /// The colour families and the irregular ones, as one list. Built once: the
    /// `color:<head>` ids are synthesised from [`COLOURED`] and leaked deliberately so
    /// every facet id is `&'static str`, cheap to compare and store.
    static ref ALL: Vec<FacetDef> = {
        let mut facets: Vec<FacetDef> = COLOURED
            .iter()
            .map(|(head, label, hint)| FacetDef {
                id: Box::leak(format!("color:{head}").into_boxed_str()),
                label,
                hint,
                pattern: Some((Vocab::Colour, head)),
                extra: &[],
            })
            .collect();
        facets.extend(OTHERS.iter().map(|f| FacetDef {
            id: f.id,
            label: f.label,
            hint: f.hint,
            pattern: f.pattern,
            extra: f.extra,
        }));
        facets
    };

    /// tag → facet id, built once. Pattern facets are expanded eagerly: a vocabulary of
    /// 40 colours over 34 head nouns is ~1400 entries, so a plain lookup table beats
    /// re-splitting every tag at match time — and it makes "longest head wins" a
    /// non-issue, since `black hair ribbon` and `black hair` are simply different keys.
    static ref INDEX: HashMap<String, &'static str> = {
        let mut index = HashMap::new();
        for facet in all() {
            if let Some((vocab, head)) = facet.pattern {
                for word in vocab_words(vocab) {
                    index.insert(format!("{word} {head}"), facet.id);
                }
            }
            for member in facet.extra {
                index.insert((*member).to_string(), facet.id);
            }
        }
        index
    };
}

/// Every facet, colour families first.
pub fn all() -> &'static [FacetDef] {
    &ALL
}

/// The facet claiming `normalized`, if any. Input must already be normalized by
/// [`super::tagdict::normalize_tag`].
pub fn facet_of(normalized: &str) -> Option<&'static str> {
    INDEX.get(normalized).copied()
}

/// The slot token a facet's members collapse onto.
///
/// `__color_hair__` — the dynamic-prompts spelling, chosen because it survives the
/// `{a|b}` expansion pass untouched (unlike anything brace-delimited) and because no
/// booru tag looks like this, so it cannot collide with real input.
pub fn slot_token(facet_id: &str) -> String {
    format!("__{}__", facet_id.replace(':', "_"))
}

/// Colour words that name several hues at once.
///
/// A subset of [`COLOURS`]: these answer "what colour" without naming one. A palette must
/// not draw them as if they were interchangeable with `blue`, and a tag carrying one is a
/// licence for a second hue on the same head noun rather than a hue of its own.
const MULTICOLOUR_MARKERS: &[&str] = &[
    "multicolored", "two-tone", "gradient", "rainbow", "streaked", "split-color",
    "colored inner",
];

lazy_static::lazy_static! {
    /// The head nouns that take a colour — [`split_colour`]'s guard.
    static ref COLOUR_HEADS: HashSet<&'static str> =
        COLOURED.iter().map(|(head, _, _)| *head).collect();

    static ref COLOUR_SET: HashSet<&'static str> = COLOURS.iter().copied().collect();
}

/// Every word that can fill a colour slot, longest first.
///
/// Length order matters wherever these become a regex alternation: a leftmost-first matcher
/// handed `blue|light blue` never reaches the compound, so `light blue eyes` matches on its
/// `blue eyes` and leaves the `light` behind.
pub fn colour_words() -> Vec<&'static str> {
    let mut words: Vec<&'static str> = COLOURS.to_vec();
    words.sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
    words
}

pub fn is_colour_word(word: &str) -> bool {
    COLOUR_SET.contains(word)
}

/// Whether a colour word names several hues at once — see [`MULTICOLOUR_MARKERS`].
pub fn is_multicolour_marker(word: &str) -> bool {
    MULTICOLOUR_MARKERS.contains(&word)
}

/// Whether a colour word names exactly one hue, i.e. whether a palette may draw it.
///
/// `alternate` is excluded alongside the multicolour markers: `alternate costume` says the
/// colour differs from canon, not which colour it is.
pub fn is_hue_word(word: &str) -> bool {
    is_colour_word(word) && !is_multicolour_marker(word) && word != "alternate"
}

/// The head noun behind a `color:<head>` facet id.
pub fn head_of(facet_id: &str) -> Option<&str> {
    facet_id.strip_prefix("color:")
}

/// Whether a head noun takes a colour, i.e. whether `<colour> <head>` is a facet.
pub fn is_colour_head(head: &str) -> bool {
    COLOUR_HEADS.contains(head)
}

/// Split `<colour> <head>` into its parts, or `None` when the tag is not one.
///
/// Head-first, never modifier-first, because a colour may be two words (`light blue shirt`).
/// The head must be a *known* colour-taking noun, which is what stops `tan lines` from
/// reading as tan-coloured lines — `tan` is a colour word, but `lines` does not take one.
pub fn split_colour(normalized: &str) -> Option<(&str, &str)> {
    let (modifier, head) = normalized.rsplit_once(' ')?;
    if !COLOUR_HEADS.contains(head) || !is_colour_word(modifier) {
        return None;
    }
    Some((modifier, head))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_families_are_indexed_per_head_noun() {
        assert_eq!(facet_of("blonde hair"), Some("color:hair"));
        assert_eq!(facet_of("light brown hair"), Some("color:hair"));
        assert_eq!(facet_of("blue eyes"), Some("color:eyes"));
        assert_eq!(facet_of("white dress"), Some("color:dress"));
        assert_eq!(facet_of("black thighhighs"), Some("color:thighhighs"));
        // Different heads are different facets, so hair colour and dress colour vary
        // independently.
        assert_ne!(facet_of("blonde hair"), facet_of("white dress"));
    }

    #[test]
    fn a_closed_vocabulary_keeps_neighbours_out() {
        // These end in " hair" but are not a hair *colour*.
        assert_eq!(facet_of("hair ornament"), None);
        assert_eq!(facet_of("pubic hair"), None);
        assert_eq!(facet_of("facial hair"), None);
        // ...and `long hair` belongs to the length facet, not the colour one.
        assert_eq!(facet_of("long hair"), Some("length:hair"));
    }

    #[test]
    fn irregular_members_join_their_family() {
        assert_eq!(facet_of("flat chest"), Some("size:breasts"));
        assert_eq!(facet_of("large breasts"), Some("size:breasts"));
        assert_eq!(facet_of("dark-skinned female"), Some("tone:skin"));
        assert_eq!(facet_of("twintails"), Some("style:hair"));
        assert_eq!(facet_of("1girl"), Some("count:cast"));
    }

    #[test]
    fn species_families() {
        assert_eq!(facet_of("cat ears"), Some("species:ears"));
        assert_eq!(facet_of("fox tail"), Some("species:tail"));
        assert_eq!(facet_of("wolf girl"), Some("species:girl"));
        assert_eq!(facet_of("magical girl"), None);
    }

    #[test]
    fn ordinary_tags_belong_to_no_facet() {
        for tag in ["outdoors", "sitting", "school uniform", "smile", "holding cup"] {
            assert_eq!(facet_of(tag), None, "{tag}");
        }
    }

    #[test]
    fn slot_tokens_are_unmistakable() {
        assert_eq!(slot_token("color:hair"), "__color_hair__");
        assert_eq!(slot_token("size:breasts"), "__size_breasts__");
    }

    #[test]
    fn every_facet_id_is_unique() {
        let facets = all();
        let mut ids: Vec<&str> = facets.iter().map(|f| f.id).collect();
        ids.sort_unstable();
        let before = ids.len();
        ids.dedup();
        assert_eq!(before, ids.len(), "duplicate facet id");
    }

    #[test]
    fn a_colour_splits_off_its_head_noun() {
        assert_eq!(split_colour("blonde hair"), Some(("blonde", "hair")));
        // Two-word colours survive, because the split is head-first.
        assert_eq!(split_colour("light blue eyes"), Some(("light blue", "eyes")));
        assert_eq!(split_colour("dark grey thighhighs"), Some(("dark grey", "thighhighs")));
    }

    #[test]
    fn a_colour_word_alone_does_not_make_a_colour_tag() {
        // `tan` is a colour word, but `lines` is not a head that takes one.
        assert_eq!(split_colour("tan lines"), None);
        assert_eq!(split_colour("light music club"), None);
        // ...and a head that does take one still needs a colour in front.
        assert_eq!(split_colour("pleated skirt"), None);
        assert_eq!(split_colour("hair"), None);
    }

    #[test]
    fn hues_are_told_apart_from_the_words_that_only_occupy_the_slot() {
        assert!(is_hue_word("blue"));
        assert!(is_hue_word("light brown"));
        for marker in ["multicolored", "two-tone", "gradient", "rainbow", "split-color"] {
            assert!(is_multicolour_marker(marker), "{marker}");
            assert!(!is_hue_word(marker), "{marker}");
        }
        // `alternate` says "not the canon colour", not which colour.
        assert!(is_colour_word("alternate"));
        assert!(!is_hue_word("alternate"));
        assert!(!is_colour_word("striped"));
    }

    #[test]
    fn colour_words_come_back_longest_first() {
        let words = colour_words();
        assert_eq!(words.len(), COLOURS.len());
        for pair in words.windows(2) {
            assert!(pair[0].len() >= pair[1].len(), "{:?} before {:?}", pair[0], pair[1]);
        }
        // The property that matters: every compound precedes the word it contains.
        let pos = |w: &str| words.iter().position(|x| *x == w).unwrap();
        assert!(pos("light blue") < pos("blue"));
        assert!(pos("dark green") < pos("green"));
    }

    #[test]
    fn a_facet_id_gives_back_its_head() {
        assert_eq!(head_of("color:thighhighs"), Some("thighhighs"));
        assert_eq!(head_of("length:hair"), None);
        assert!(is_colour_head("shirt"));
        assert!(!is_colour_head("shoulders"));
    }
}
