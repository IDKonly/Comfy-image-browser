//! Facets — families of interchangeable tags, collapsed into one slot.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// The modifier vocabularies a facet can draw from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vocab {
    Colour,
    Length,
    Size,
    Species,
}

/// Shared colour vocabulary (also used by `recombine::outfits`).
pub const COLOURS: &[&str] = &[
    "aqua",
    "beige",
    "black",
    "blonde",
    "blue",
    "brown",
    "cyan",
    "green",
    "grey",
    "gray",
    "orange",
    "pink",
    "purple",
    "red",
    "silver",
    "white",
    "yellow",
    "teal",
    "violet",
    "magenta",
    "lavender",
    "crimson",
    "scarlet",
    "navy",
    "mint",
    "peach",
    "cream",
    "ivory",
    "gold",
    "golden",
    "platinum",
    "tan",
    "pale",
    "light blue",
    "light brown",
    "light green",
    "light purple",
    "light pink",
    "dark blue",
    "dark brown",
    "dark green",
    "dark red",
    "dark purple",
    "dark grey",
    "multicolored",
    "two-tone",
    "gradient",
    "rainbow",
    "streaked",
    "split-color",
    "colored inner",
    "alternate",
];

const LENGTHS: &[&str] = &[
    "long",
    "short",
    "very long",
    "absurdly long",
    "medium",
    "shoulder-length",
    "chin-length",
    "ear length",
    "neck length",
    "waist length",
    "hip length",
    "floor length",
    "big",
    "huge",
];

const SIZES: &[&str] = &[
    "small", "medium", "large", "huge", "gigantic", "giant", "massive", "modest",
];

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
    "fairy",
    "lamia",
    "animal",
    "fake",
    "pointy",
    "long",
    "floppy",
    "droopy",
    "extra",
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
    pub id: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    pub pattern: Option<(Vocab, &'static str)>,
    pub extra: &'static [&'static str],
}

const COLOURED: &[(&str, &str, &str)] = &[
    (
        "hair",
        "Hair colour",
        "blonde hair, black hair, two-tone hair",
    ),
    ("eyes", "Eye colour", "blue eyes, red eyes, heterochromia"),
    ("pupils", "Pupil colour", "green pupils, orange pupils"),
    ("dress", "Dress colour", "white dress, black dress"),
    ("shirt", "Shirt colour", "white shirt, blue shirt"),
    (
        "skirt",
        "Skirt colour",
        "black skirt, pleated skirt colours",
    ),
    ("jacket", "Jacket colour", "black jacket, red jacket"),
    ("gloves", "Glove colour", "black gloves, white gloves"),
    (
        "thighhighs",
        "Thighhigh colour",
        "black thighhighs, white thighhighs",
    ),
    ("socks", "Sock colour", "white socks, black socks"),
    (
        "footwear",
        "Footwear colour",
        "black footwear, brown footwear",
    ),
    ("shoes", "Shoe colour", "black shoes, brown shoes"),
    ("boots", "Boot colour", "black boots, knee boots colours"),
    ("bow", "Bow colour", "red bow, black bow"),
    ("ribbon", "Ribbon colour", "red ribbon, white ribbon"),
    ("necktie", "Necktie colour", "red necktie, black necktie"),
    ("bowtie", "Bowtie colour", "red bowtie, black bowtie"),
    ("scarf", "Scarf colour", "red scarf, white scarf"),
    ("apron", "Apron colour", "white apron, black apron"),
    ("vest", "Vest colour", "black vest, brown vest"),
    (
        "cardigan",
        "Cardigan colour",
        "grey cardigan, white cardigan",
    ),
    ("pants", "Trouser colour", "black pants, white pants"),
    ("hat", "Hat colour", "black hat, white hat"),
    ("choker", "Choker colour", "black choker, blue choker"),
    ("bikini", "Bikini colour", "white bikini, black bikini"),
    (
        "swimsuit",
        "Swimsuit colour",
        "black swimsuit, blue swimsuit",
    ),
    ("panties", "Panty colour", "white panties, black panties"),
    ("bra", "Bra colour", "white bra, black bra"),
    ("leotard", "Leotard colour", "black leotard, white leotard"),
    ("coat", "Coat colour", "black coat, white coat"),
    ("sweater", "Sweater colour", "white sweater, brown sweater"),
    ("hoodie", "Hoodie colour", "black hoodie, grey hoodie"),
    (
        "shorts",
        "Shorts colour",
        "black shorts, denim shorts colours",
    ),
    (
        "pantyhose",
        "Pantyhose colour",
        "black pantyhose, white pantyhose",
    ),
    ("nails", "Nail colour", "black nails, red nails"),
    ("wings", "Wing colour", "black wings, white wings"),
    ("horns", "Horn colour", "black horns, white horns"),
    (
        "feathers",
        "Feather colour",
        "blue feathers, gradient feathers",
    ),
    (
        "background",
        "Background colour",
        "white background, blue background",
    ),
    (
        "theme",
        "Colour theme",
        "monochrome themes — blue theme, pink theme",
    ),
];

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
            "dark skin",
            "very dark skin",
            "pale skin",
            "tan",
            "tanned skin",
            "dark-skinned female",
            "dark-skinned male",
            "light-skinned female",
            "light-skinned male",
            "shiny skin",
        ],
    },
    FacetDef {
        id: "count:cast",
        label: "Cast size",
        hint: "1girl, 2girls, multiple girls, solo",
        pattern: None,
        extra: &[
            "solo",
            "1girl",
            "2girls",
            "3girls",
            "4girls",
            "5girls",
            "6+girls",
            "multiple girls",
            "1boy",
            "2boys",
            "3boys",
            "multiple boys",
        ],
    },
    FacetDef {
        id: "style:hair",
        label: "Hairstyle",
        hint: "twintails, ponytail, braid, bun, bob cut",
        pattern: None,
        extra: &[
            "twintails",
            "short twintails",
            "low twintails",
            "high ponytail",
            "ponytail",
            "side ponytail",
            "twin braids",
            "single braid",
            "braid",
            "braided ponytail",
            "crown braid",
            "side braid",
            "french braid",
            "hair bun",
            "double bun",
            "single hair bun",
            "braided bun",
            "cone hair bun",
            "bob cut",
            "hime cut",
            "drill hair",
            "twin drills",
            "wavy hair",
            "curly hair",
            "straight hair",
            "messy hair",
            "hair down",
            "hair up",
            "one side up",
            "two side up",
            "half updo",
            "ahoge",
            "sidelocks",
        ],
    },
];

static ALL: LazyLock<Vec<FacetDef>> = LazyLock::new(|| {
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
});

static INDEX: LazyLock<HashMap<String, &'static str>> = LazyLock::new(|| {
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
});

static COLOUR_HEADS: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| COLOURED.iter().map(|(head, _, _)| *head).collect());

static COLOUR_SET: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| COLOURS.iter().copied().collect());

pub fn all() -> &'static [FacetDef] {
    &ALL
}

pub fn facet_of(normalized: &str) -> Option<&'static str> {
    INDEX.get(normalized).copied()
}

pub fn slot_token(facet_id: &str) -> String {
    format!("__{}__", facet_id.replace(':', "_"))
}

const MULTICOLOUR_MARKERS: &[&str] = &[
    "multicolored",
    "two-tone",
    "gradient",
    "rainbow",
    "streaked",
    "split-color",
    "colored inner",
];

pub fn colour_words() -> Vec<&'static str> {
    let mut words: Vec<&'static str> = COLOURS.to_vec();
    words.sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
    words
}

pub fn is_colour_word(word: &str) -> bool {
    COLOUR_SET.contains(word)
}

pub fn is_multicolour_marker(word: &str) -> bool {
    MULTICOLOUR_MARKERS.contains(&word)
}

pub fn is_hue_word(word: &str) -> bool {
    is_colour_word(word) && !is_multicolour_marker(word) && word != "alternate"
}

pub fn head_of(facet_id: &str) -> Option<&str> {
    facet_id.strip_prefix("color:")
}

pub fn is_colour_head(head: &str) -> bool {
    COLOUR_HEADS.contains(head)
}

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
        assert_ne!(facet_of("blonde hair"), facet_of("white dress"));
    }

    #[test]
    fn a_closed_vocabulary_keeps_neighbours_out() {
        assert_eq!(facet_of("hair ornament"), None);
        assert_eq!(facet_of("pubic hair"), None);
        assert_eq!(facet_of("facial hair"), None);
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
        for tag in [
            "outdoors",
            "sitting",
            "school uniform",
            "smile",
            "holding cup",
        ] {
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
        assert_eq!(
            split_colour("light blue eyes"),
            Some(("light blue", "eyes"))
        );
        assert_eq!(
            split_colour("dark grey thighhighs"),
            Some(("dark grey", "thighhighs"))
        );
    }

    #[test]
    fn a_colour_word_alone_does_not_make_a_colour_tag() {
        assert_eq!(split_colour("tan lines"), None);
        assert_eq!(split_colour("light music club"), None);
        assert_eq!(split_colour("pleated skirt"), None);
        assert_eq!(split_colour("hair"), None);
    }

    #[test]
    fn hues_are_told_apart_from_the_words_that_only_occupy_the_slot() {
        assert!(is_hue_word("blue"));
        assert!(is_hue_word("light brown"));
        for marker in [
            "multicolored",
            "two-tone",
            "gradient",
            "rainbow",
            "split-color",
        ] {
            assert!(is_multicolour_marker(marker), "{marker}");
            assert!(!is_hue_word(marker), "{marker}");
        }
        assert!(is_colour_word("alternate"));
        assert!(!is_hue_word("alternate"));
        assert!(!is_colour_word("striped"));
    }

    #[test]
    fn colour_words_come_back_longest_first() {
        let words = colour_words();
        assert_eq!(words.len(), COLOURS.len());
        for pair in words.windows(2) {
            assert!(
                pair[0].len() >= pair[1].len(),
                "{:?} before {:?}",
                pair[0],
                pair[1]
            );
        }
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
