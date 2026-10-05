//! Identity-attribute groups — the rules the booru dictionary *cannot* express.
//!
//! Danbooru files `blonde hair`, `blue eyes`, `cat ears` and `large breasts` under
//! category 0 (general), exactly like `outdoors` or `holding cup`. But for wildcard
//! building they are not the same kind of thing: they are the attributes that pin a
//! line to one specific character, so baking them into a shared wildcard makes every
//! draw of that wildcard reproduce the same girl.
//!
//! That distinction is a judgement about *use*, not a fact about the tag, so it lives
//! here as curated pattern groups rather than being read off the CSV. The groups were
//! derived from the hand-built `default_exact_exclusion.txt`: every category-0 entry the
//! user had already listed by hand falls into one of them.
//!
//! Each group is independently switchable — someone building hairstyle wildcards wants
//! `hair` off while still dropping `cat ears`.

/// One pattern in a group. Matching is over the normalized tag (lowercased, underscores
/// and escaped parens resolved — see [`super::tagdict::normalize_tag`]).
#[derive(Debug, Clone, Copy)]
pub enum Rule {
    /// Whole tag equals this.
    Exact(&'static str),
    /// Tag ends with this. Written with a leading space so it matches whole words:
    /// `Suffix(" hair")` claims `blonde hair` but not `mohair`.
    Suffix(&'static str),
    /// This appears anywhere in the tag.
    Contains(&'static str),
    /// `<n>girl(s)` / `<n>boy(s)` / `<n>other(s)` — the cast-size tags.
    HeadCount,
    /// `<species> girl` / `<species> boy` for any species in [`SPECIES`].
    SpeciesPerson,
}

pub struct IdentityGroup {
    pub id: &'static str,
    pub label: &'static str,
    /// One line on what the group claims, shown as the toggle's tooltip.
    pub hint: &'static str,
    pub rules: &'static [Rule],
    /// Tags a rule above would claim but that are not identity at all. Checked first.
    ///
    /// The pattern rules are deliberately broad — `Suffix(" eyes")` has to be, or half the
    /// eye-colour vocabulary escapes — and broad patterns collect their neighbours. On a
    /// real folder that showed up as `closed eyes`, `half-closed eyes`, `narrowed eyes`
    /// and `rubbing eyes` disappearing from every line: expressions and actions, not
    /// things that pin a line to one character.
    pub except: &'static [Rule],
}

/// Animal/creature words that form `<x> girl`, `<x> ears`, `<x> tail` families.
const SPECIES: &[&str] = &[
    "cat", "dog", "fox", "wolf", "rabbit", "bunny", "mouse", "rat", "bear", "bird", "deer",
    "goat", "horse", "sheep", "cow", "pig", "squirrel", "tiger", "lion", "panther", "leopard",
    "weasel", "raccoon", "ferret", "otter", "snake", "shark", "fish", "orca", "dolphin",
    "whale", "penguin", "owl", "crow", "bat", "moth", "butterfly", "bee", "spider", "frog",
    "crab", "dragon", "demon", "ghost", "oni", "angel", "succubus", "vampire", "mermaid",
    "harpy", "centaur", "slime", "plant", "robot", "android", "alien", "monkey", "elf",
    "dwarf", "orc", "goblin", "fairy", "lamia", "dinosaur", "insect", "monster",
];

pub const GROUPS: &[IdentityGroup] = &[
    IdentityGroup {
        id: "hair",
        label: "Hair",
        hint: "Colour, length and style — blonde hair, twintails, ahoge, blunt bangs, hair ornament",
        rules: &[
            Rule::Exact("hair"),
            Rule::Suffix(" hair"),
            Rule::Suffix(" bangs"),
            Rule::Suffix(" braid"),
            Rule::Suffix(" braids"),
            Rule::Suffix(" bun"),
            Rule::Suffix(" buns"),
            Rule::Suffix(" ponytail"),
            Rule::Suffix(" locks"),
            Rule::Contains("hair"),
            Rule::Contains("twintail"),
            Rule::Contains("ahoge"),
            Rule::Contains("sidelock"),
            Rule::Contains("bangs"),
            Rule::Contains("hime cut"),
            Rule::Contains("bob cut"),
            Rule::Contains("drill"),
            Rule::Contains("forelock"),
            Rule::Contains("longlocks"),
        ],
        except: &[],
    },
    IdentityGroup {
        id: "eyes",
        label: "Eyes",
        hint: "Eye colour, pupils, lashes and brows — blue eyes, heterochromia, star-shaped pupils",
        rules: &[
            Rule::Exact("pupils"),
            Rule::Exact("eyes"),
            Rule::Suffix(" eyes"),
            Rule::Suffix(" eye"),
            Rule::Suffix(" pupils"),
            Rule::Suffix(" pupil"),
            Rule::Suffix(" eyelashes"),
            Rule::Suffix(" eyebrows"),
            Rule::Suffix(" iris"),
            Rule::Suffix(" sclera"),
            Rule::Contains("heterochromia"),
            Rule::Contains("in eye"),
            Rule::Contains("under eye"),
            Rule::Contains("tareme"),
            Rule::Contains("tsurime"),
        ],
        // Expressions and actions that happen to be about eyes. `v-shaped eyebrows` and
        // `thick eyelashes` are NOT here: those are how a character is drawn.
        except: &[
            Rule::Contains("closed eye"),
            Rule::Contains("eye closed"),
            Rule::Contains("eyes closed"),
            Rule::Contains("narrowed eye"),
            Rule::Contains("rubbing eye"),
            Rule::Contains("rolling eye"),
            Rule::Contains("wide eye"),
            Rule::Contains("crossed eye"),
            Rule::Contains("covered eye"),
            Rule::Contains("squint"),
            Rule::Contains("raised"),
            Rule::Contains("furrowed"),
            Rule::Contains("wince"),
            Rule::Contains("teary"),
            Rule::Contains("tears"),
            Rule::Contains("blink"),
            Rule::Contains("looking"),
            Rule::Contains("eye contact"),
        ],
    },
    IdentityGroup {
        id: "kemonomimi",
        label: "Ears & tails",
        hint: "Non-human features — cat ears, fox tail, wolf girl, halo, pointy ears, wings",
        rules: &[
            Rule::SpeciesPerson,
            Rule::Exact("tail"),
            Rule::Exact("ears"),
            Rule::Exact("elf"),
            Rule::Exact("dark elf"),
            Rule::Exact("halo"),
            Rule::Exact("horns"),
            Rule::Exact("horn"),
            Rule::Suffix(" ears"),
            Rule::Suffix(" ear"),
            Rule::Suffix(" tail"),
            Rule::Suffix(" tails"),
            Rule::Suffix(" wings"),
            Rule::Suffix(" horns"),
            Rule::Suffix(" halo"),
            Rule::Contains("kemonomimi"),
            Rule::Contains("animal ear"),
            Rule::Contains("pointy ears"),
        ],
        // `visible ears` says the hair is not covering them — a framing detail, not a
        // feature the character has.
        except: &[Rule::Contains("visible ears"), Rule::Contains("through headwear")],
    },
    IdentityGroup {
        id: "body",
        label: "Body",
        hint: "Build and proportions — large breasts, flat chest, wide hips, petite, futanari",
        rules: &[
            Rule::Exact("breasts"),
            Rule::Exact("flat chest"),
            Rule::Exact("curvy"),
            Rule::Exact("petite"),
            Rule::Exact("skinny"),
            Rule::Exact("plump"),
            Rule::Exact("abs"),
            Rule::Exact("linea alba"),
            Rule::Exact("wide hips"),
            Rule::Exact("narrow waist"),
            Rule::Exact("thick thighs"),
            Rule::Exact("thick lips"),
            Rule::Suffix(" breasts"),
            Rule::Suffix(" breast"),
            Rule::Contains("futanari"),
            Rule::Contains("futa with"),
            Rule::Contains("muscular"),
            Rule::Contains("toned "),
        ],
        except: &[],
    },
    IdentityGroup {
        id: "skin",
        label: "Skin",
        hint: "Complexion — dark skin, dark-skinned female, pale skin",
        rules: &[
            Rule::Suffix(" skin"),
            Rule::Contains("-skinned"),
            Rule::Contains("colored skin"),
        ],
        except: &[],
    },
    IdentityGroup {
        id: "count",
        label: "Cast size",
        hint: "How many figures are in frame — 1girl, 2girls, multiple boys, solo",
        rules: &[
            Rule::HeadCount,
            Rule::Exact("solo"),
            Rule::Exact("solo focus"),
            Rule::Contains("multiple girls"),
            Rule::Contains("multiple boys"),
            Rule::Contains("multiple others"),
        ],
        except: &[],
    },
];

pub(super) fn head_count(tag: &str) -> bool {
    let digits = tag.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return false;
    }
    // `6+girls` is the open-ended form danbooru uses past five.
    let rest = tag[digits..].trim_start_matches('+');
    matches!(rest, "girl" | "girls" | "boy" | "boys" | "other" | "others")
}

pub(super) fn species_person(tag: &str) -> bool {
    for suffix in [" girl", " boy", " man", " woman"] {
        if let Some(head) = tag.strip_suffix(suffix) {
            if SPECIES.contains(&head) {
                return true;
            }
        }
    }
    false
}

fn matches(tag: &str, rule: &Rule) -> bool {
    match rule {
        Rule::Exact(s) => tag == *s,
        Rule::Suffix(s) => tag.ends_with(s),
        Rule::Contains(s) => tag.contains(s),
        Rule::HeadCount => head_count(tag),
        Rule::SpeciesPerson => species_person(tag),
    }
}

/// The id of the first enabled group claiming `tag`, or `None`.
///
/// `enabled` holds group ids; an empty slice disables the whole mechanism. Groups are
/// tried in [`GROUPS`] order, so a tag matching two groups reports the earlier one — it
/// is dropped either way, and the id only decides which badge the UI shows.
pub fn identity_group_of(tag: &str, enabled: &[String]) -> Option<&'static str> {
    if enabled.is_empty() {
        return None;
    }
    for group in GROUPS {
        if !enabled.iter().any(|e| e == group.id) {
            continue;
        }
        if group.except.iter().any(|r| matches(tag, r)) {
            continue;
        }
        if group.rules.iter().any(|r| matches(tag, r)) {
            return Some(group.id);
        }
    }
    None
}

/// Every group id, for "select all" in the UI and for the default filter state.
pub fn all_group_ids() -> Vec<String> {
    GROUPS.iter().map(|g| g.id.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> Vec<String> {
        all_group_ids()
    }

    #[test]
    fn claims_the_hand_listed_attribute_tags() {
        // Every one of these was in the user's hand-built exact list under danbooru
        // category 0 — the dictionary alone would have kept them.
        for tag in [
            "blonde hair", "very long hair", "twintails", "ahoge", "blunt bangs",
            "side ponytail", "crown braid", "double bun", "hair ornament",
            "blue eyes", "star-shaped pupils", "heterochromia", "colored eyelashes",
            "thick eyebrows", "mole under eye", "third eye",
            "cat ears", "fox tail", "wolf girl", "animal ear fluff", "halo",
            "pointy ears", "feathered wings",
            "large breasts", "flat chest", "wide hips", "petite", "futanari",
            "dark skin", "dark-skinned female",
            "1girl", "2girls", "multiple girls", "solo",
        ] {
            assert!(
                identity_group_of(tag, &all()).is_some(),
                "expected an identity group to claim {tag:?}"
            );
        }
    }

    #[test]
    fn leaves_scene_and_clothing_tags_alone() {
        for tag in [
            "outdoors", "sitting", "holding cup", "school uniform", "thighhighs",
            "white background", "cowboy shot", "smile", "cherry blossoms", "rain",
            "looking at viewer", "arms behind back", "sword", "night sky",
        ] {
            assert_eq!(
                identity_group_of(tag, &all()),
                None,
                "{tag:?} should survive the identity rules"
            );
        }
    }

    /// The pattern rules are broad by necessity; these are the neighbours they used to
    /// collect. Found on a real 7000-image folder, where `closed eyes` alone was being
    /// stripped from a third of the lines.
    #[test]
    fn expressions_and_actions_are_not_identity() {
        for tag in [
            "closed eyes", "half-closed eyes", "one eye closed", "narrowed eyes",
            "rubbing eyes", "rolling eyes", "wide eyes", "covered eyes", "squinting",
            "raised eyebrows", "raised inner eyebrows", "furrowed brow", "teary eyes",
            "looking at viewer", "eye contact",
            "visible ears", "ears through headwear",
        ] {
            assert_eq!(
                identity_group_of(tag, &all()),
                None,
                "{tag:?} is an expression or a framing detail, not an identity attribute"
            );
        }
    }

    /// ...and the exceptions must not swallow the design traits next to them.
    #[test]
    fn design_traits_around_the_eyes_are_still_identity() {
        for tag in [
            "blue eyes", "heterochromia", "star-shaped pupils", "thick eyelashes",
            "v-shaped eyebrows", "thick eyebrows", "mole under eye", "tsurime",
        ] {
            assert_eq!(
                identity_group_of(tag, &all()),
                Some("eyes"),
                "{tag:?} should still be claimed"
            );
        }
    }

    #[test]
    fn groups_switch_independently() {
        let hair_only = vec!["hair".to_string()];
        assert_eq!(identity_group_of("blonde hair", &hair_only), Some("hair"));
        assert_eq!(identity_group_of("cat ears", &hair_only), None);
        // No groups enabled means the mechanism is off entirely.
        assert_eq!(identity_group_of("blonde hair", &[]), None);
    }

    #[test]
    fn head_count_needs_a_person_word() {
        assert!(head_count("1girl"));
        assert!(head_count("2boys"));
        assert!(head_count("6+girls"));
        assert!(!head_count("4koma")); // a panel-layout tag, not a cast size
        assert!(!head_count("1st place"));
        assert!(!head_count("girls"));
    }

    #[test]
    fn species_person_is_not_a_blanket_girl_rule() {
        assert!(species_person("cat girl"));
        assert!(species_person("dragon boy"));
        // "magical girl" is a genre tag, not a species — it must survive.
        assert!(!species_person("magical girl"));
        assert!(!species_person("school girl"));
    }
}
