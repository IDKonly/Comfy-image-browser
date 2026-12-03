//! Tags that cannot coexist, and what to do about it.
//!
//! Swapping a character in is what creates most conflicts. A character block carries every
//! canonical appearance tag — `1girl, black hair, white hair, multicolored hair, red eyes,
//! medium breasts, absurdly long hair, ahoge` — and dropping that into a scene that already
//! says `covered eyes` gives the model two instructions it cannot both follow. It renders the
//! covering *and* tries to render red eyes: eyes showing through the object, or a second face
//! painted over the first.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::lexicon::{Component, Region, Role};

mod catalog;
mod resolve;

pub use catalog::CURATED;
pub use resolve::{resolve, resolve_and_supplement_line, supplement};

/// When a rule fires, relative to the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Something hides a region, so the region's details are unrenderable. Runs first.
    Occlusion,
    /// A state that contradicts the presence of something — `nude` beside a dress.
    State,
    /// One slot, several incompatible fillers — two shirt colours, two hair lengths.
    Exclusivity,
    Cast,
    Framing,
}

/// What the rule rests on.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum Evidence {
    Curated,
    Measured {
        raw: f32,
        keep: f32,
    },
    Rendered {
        conflict: f32,
        resolved: f32,
        pairs: u16,
    },
    Contradicted {
        raw: f32,
        keep: f32,
    },
}

impl Evidence {
    /// Whether the evidence argues against the rule. Such a rule stays listed, off.
    pub fn rejects(&self) -> bool {
        match self {
            Evidence::Contradicted { .. } => true,
            Evidence::Rendered {
                conflict, resolved, ..
            } => conflict - resolved < 0.15,
            Evidence::Curated | Evidence::Measured { .. } => false,
        }
    }
}

/// Condition predicate for a conflict rule.
#[derive(Debug, Clone, Copy)]
pub enum Cond {
    Tag(&'static str),
    AnyTag(&'static [&'static str]),
    AnyHead(&'static [&'static str]),
    Marked { region: Region, role: Role },
    Component(Component),
    HueCount { head: &'static str, at_least: u8 },
    All(&'static [Cond]),
    Any(&'static [Cond]),
    Not(&'static Cond),
    SomeoneElse,
}

/// Resolution action for a conflict rule.
#[derive(Debug, Clone, Copy)]
pub enum Act {
    DropRegionDetails(Region),
    DropTags(&'static [&'static str]),
    DropColoursOf(&'static str),
    KeepFirstOf(&'static [&'static str]),
    KeepHues {
        head: &'static str,
        max: u8,
    },
    PickOne(&'static [&'static str]),
    PickSide(&'static [&'static str], &'static [&'static str]),
    PickCluster {
        clusters: &'static [&'static [&'static str]],
        specific: bool,
    },
    KeepOneOutfit,
    InsertAfter {
        tag: &'static str,
        anchor: &'static str,
    },
    AddOneOf(&'static [&'static str]),
}

impl Act {
    /// Whether the act writes a tag in rather than removing one.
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
    /// Shipped off. Only for `Contradicted` rules, which stay listed so the finding is not lost.
    pub off_by_default: bool,
}

/// One change a rule made, for the trace.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Edit {
    /// `drop`, `add`, `replace`, or `keep`.
    pub op: &'static str,
    pub tag: String,
    /// What the tag became, for `replace`.
    pub to: Option<String>,
    pub rule_id: &'static str,
    pub reason: String,
}

/// Whether a rule may remove a tag the user pinned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PinPolicy {
    #[default]
    OccluderWins,
    PinWins,
}

impl PinPolicy {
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

/// Every rule, for the UI's rule list.
pub fn catalog() -> &'static [ConflictRule] {
    CURATED
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recombine::decompose::{decompose_line, PlacedTag};
    use crate::workshop::facets;

    fn run(line: &str) -> (Vec<String>, Vec<Edit>) {
        let d = decompose_line(line, None);
        let tags: Vec<PlacedTag> = d.placed().cloned().collect();
        let (kept, edits) = resolve(tags, &ResolveOptions::default());
        (kept.into_iter().map(|t| t.normalized).collect(), edits)
    }

    fn dropped(edits: &[Edit]) -> Vec<&str> {
        edits.iter().map(|e| e.tag.as_str()).collect()
    }

    fn across_scenes(line: &str) -> Vec<Vec<String>> {
        [
            "smile",
            "maid cafe",
            "hoodie",
            "jacket",
            "sweater",
            "earrings",
            "choker",
            "blush",
            "wind",
            "sparkle",
        ]
        .iter()
        .map(|scene| run(&format!("{line}, {scene}")).0)
        .collect()
    }

    fn supplemented(line: &str) -> (Vec<String>, Vec<Edit>) {
        let d = decompose_line(line, None);
        let (kept, _) = resolve(d.placed().cloned().collect(), &ResolveOptions::default());
        let (out, edits) = supplement(kept, &ResolveOptions::default());
        (out.into_iter().map(|t| t.normalized).collect(), edits)
    }

    #[test]
    fn bared_nipples_take_the_cleavage_and_a_tongue_out_takes_the_smile() {
        let (kept, edits) = run("1girl, solo, nipples, cleavage, smile, tongue out, open jacket");
        assert!(!kept.contains(&"cleavage".to_string()), "{kept:?}");
        assert!(!kept.contains(&"smile".to_string()), "{kept:?}");
        assert!(kept.contains(&"nipples".to_string()) && kept.contains(&"tongue out".to_string()));
        let rules: Vec<&str> = edits.iter().map(|e| e.rule_id).collect();
        assert!(
            rules.contains(&"state.nipples-cleavage")
                && rules.contains(&"exclusivity.tongue-smile"),
            "{rules:?}"
        );
        let (kept, _) = run("1girl, solo, cleavage, smile, open jacket");
        assert!(kept.contains(&"cleavage".to_string()) && kept.contains(&"smile".to_string()));
    }

    #[test]
    fn exclusive_composition_tags_keep_one_chosen_at_random() {
        let scenes = [
            "white shirt",
            "maid",
            "sweater",
            "school uniform",
            "dress",
            "hoodie",
            "bikini",
            "jacket",
            "kimono",
            "pajamas",
            "apron",
            "coat",
        ];
        let mut outcome = std::collections::HashSet::new();
        for scene in scenes {
            let line = format!("1girl, solo, full body, upper body, {scene}");
            let (kept, _) = run(&line);
            let shots: Vec<&String> = kept
                .iter()
                .filter(|t| *t == "full body" || *t == "upper body")
                .collect();
            assert_eq!(
                shots.len(),
                1,
                "exactly one shot size must survive: {kept:?}"
            );
            outcome.insert(shots[0].clone());
            assert_eq!(run(&line).0, kept);
        }
        assert_eq!(
            outcome.len(),
            2,
            "over a dozen prompts the choice should go both ways: {outcome:?}"
        );

        let (kept, _) = run("1girl, solo, looking up, looking down, smile");
        assert_eq!(
            kept.iter().filter(|t| t.starts_with("looking ")).count(),
            1,
            "{kept:?}"
        );
        let (kept, edits) = run("1girl, solo, looking up, looking at viewer, smile");
        assert!(
            edits.is_empty() && kept.contains(&"looking up".to_string()),
            "{kept:?}"
        );
    }

    #[test]
    fn a_side_is_kept_or_dropped_whole() {
        let mut sides = std::collections::HashSet::new();
        for scene in [
            "white shirt",
            "maid",
            "sweater",
            "school uniform",
            "dress",
            "hoodie",
            "bikini",
            "jacket",
        ] {
            let (kept, _) = run(&format!(
                "1girl, solo, straight-on, profile, from side, {scene}"
            ));
            let front = kept.contains(&"straight-on".to_string());
            let side =
                kept.contains(&"profile".to_string()) && kept.contains(&"from side".to_string());
            let partial =
                kept.contains(&"profile".to_string()) != kept.contains(&"from side".to_string());
            assert!(
                front != side && !partial,
                "one whole side must survive: {kept:?}"
            );
            sides.insert(front);
        }
        assert_eq!(sides.len(), 2, "the choice should go both ways");
        let (kept, edits) = run("1girl, solo, straight-on, smile");
        assert!(edits.is_empty() && kept.contains(&"straight-on".to_string()));
    }

    #[test]
    fn a_side_takes_the_coloured_kinds_of_what_it_names() {
        let mut sides = std::collections::HashSet::new();
        for scene in [
            "smile",
            "maid",
            "dress",
            "hoodie",
            "bikini",
            "jacket",
            "school uniform",
            "sweater",
        ] {
            let (kept, _) = run(&format!(
                "1girl, solo, upper body, white pantyhose, squatting, {scene}"
            ));
            let frame = kept.contains(&"upper body".to_string());
            let legs = ["white pantyhose", "squatting"].map(|t| kept.contains(&t.to_string()));
            assert!(
                legs[0] == legs[1] && frame != legs[0],
                "one whole side must survive: {kept:?}"
            );
            sides.insert(frame);
        }
        assert_eq!(sides.len(), 2, "the choice should go both ways");
        let (kept, edits) = run("1girl, solo, cropped legs, no shoes, smile");
        assert!(
            edits.is_empty() && kept.contains(&"no shoes".to_string()),
            "{kept:?}"
        );
        assert!(
            resolve::names_kind_of("black shoes", "shoes")
                && !resolve::names_kind_of("without shoes", "shoes")
        );
        assert!(
            !resolve::names_kind_of("pantyhose pull", "pantyhose")
                && !resolve::names_kind_of("shoes", "high heels")
        );
    }

    #[test]
    fn one_figure_wears_one_outfit() {
        let mut kept_bikini = std::collections::HashSet::new();
        for kept in across_scenes("1girl, solo, bikini, playboy bunny, leotard, detached collar") {
            let bikini = kept.contains(&"bikini".to_string());
            let bunny = kept.contains(&"playboy bunny".to_string())
                && kept.contains(&"leotard".to_string());
            assert!(bikini != bunny, "{kept:?}");
            assert!(
                kept.contains(&"detached collar".to_string()),
                "an accessory is not an outfit: {kept:?}"
            );
            kept_bikini.insert(bikini);
        }
        assert_eq!(kept_bikini.len(), 2, "the choice should go both ways");
        for kept in
            across_scenes("1girl, solo, bikini, dress, grey skirt, shirt, swimsuit, white dress")
        {
            let outfits = [
                kept.contains(&"bikini".to_string()) && kept.contains(&"swimsuit".to_string()),
                kept.contains(&"dress".to_string()) && kept.contains(&"white dress".to_string()),
                kept.contains(&"shirt".to_string()) && kept.contains(&"grey skirt".to_string()),
            ];
            assert_eq!(outfits.iter().filter(|o| **o).count(), 1, "{kept:?}");
        }
        let (kept, _) =
            run("1girl, solo, serafuku, school uniform, pleated skirt, white shirt, smile");
        assert_eq!(kept.len(), 7, "{kept:?}");
    }

    #[test]
    fn a_figure_facing_away_shows_no_face_unless_she_turns_it() {
        let (kept, _) =
            run("1girl, solo, facing away, red eyes, smile, open mouth, blush, black hair");
        for gone in ["red eyes", "smile", "open mouth", "blush"] {
            assert!(!kept.contains(&gone.to_string()), "{gone}: {kept:?}");
        }
        assert!(
            kept.contains(&"black hair".to_string()) && kept.contains(&"facing away".to_string())
        );
        let (kept, _) = run("1girl, solo, facing away, looking back, red eyes, smile");
        assert!(
            kept.contains(&"red eyes".to_string()) && kept.contains(&"smile".to_string()),
            "{kept:?}"
        );
        let (kept, _) = run("1girl, solo, closed eyes, looking at viewer, smile");
        assert!(
            !kept.contains(&"looking at viewer".to_string())
                && kept.contains(&"closed eyes".to_string()),
            "{kept:?}"
        );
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
            assert!(
                one_of(&kept, &["standing"], &["wariza"]) && !kept.contains(&"sitting".to_string()),
                "{kept:?}"
            );
            seen.insert(kept.contains(&"standing".to_string()));
        }
        assert_eq!(seen.len(), 2, "the posture choice should go both ways");
        for kept in across_scenes("1girl, solo, bedroom, indoors, beach") {
            assert!(
                one_of(&kept, &["bedroom", "indoors"], &["beach"]),
                "{kept:?}"
            );
        }
        for kept in across_scenes("1girl, solo, white background, outdoors") {
            assert!(
                one_of(&kept, &["white background"], &["outdoors"]),
                "{kept:?}"
            );
        }
        for kept in across_scenes("1girl, solo, night, sunset, evening") {
            assert!(
                one_of(&kept, &["night"], &["sunset", "evening"]),
                "{kept:?}"
            );
        }
        for kept in across_scenes("1girl, solo, looking at viewer, looking to the side") {
            assert!(
                one_of(&kept, &["looking at viewer"], &["looking to the side"]),
                "{kept:?}"
            );
        }
        for kept in across_scenes("1girl, solo, thighhighs, black thighhighs, pantyhose") {
            assert!(
                one_of(&kept, &["thighhighs", "black thighhighs"], &["pantyhose"]),
                "{kept:?}"
            );
        }
        let (kept, edits) = run(
            "1girl, solo, outdoors, beach, day, looking at viewer, looking up, black thighhighs",
        );
        assert!(edits.is_empty(), "{edits:?} {kept:?}");
    }

    #[test]
    fn a_pinned_outfit_is_the_one_that_stays() {
        let pinned: HashSet<String> = ["maid".to_string(), "maid headdress".to_string()]
            .into_iter()
            .collect();
        let options = ResolveOptions {
            pinned: &pinned,
            ..Default::default()
        };
        for scene in ["smile", "hoodie", "jacket", "sweater", "earrings", "choker"] {
            let d = decompose_line(
                &format!("1girl, solo, maid, maid headdress, bikini, beach, {scene}"),
                None,
            );
            let kept: Vec<String> = resolve(d.placed().cloned().collect(), &options)
                .0
                .into_iter()
                .map(|t| t.normalized)
                .collect();
            assert!(
                kept.contains(&"maid".to_string()) && !kept.contains(&"bikini".to_string()),
                "{kept:?}"
            );
        }
    }

    #[test]
    fn a_colour_with_a_word_in_front_is_still_a_colour_on_a_shut_eye() {
        let (kept, _) =
            run("1girl, solo, closed eyes, deep red eyes, big blue eyes, glowing red eyes, smile");
        for gone in ["deep red eyes", "big blue eyes", "glowing red eyes"] {
            assert!(!kept.contains(&gone.to_string()), "{gone}: {kept:?}");
        }
        let (kept, _) = run("1girl, solo, closed eyes, half closed eyes, bags under eyes, smile");
        for stays in ["closed eyes", "bags under eyes", "smile"] {
            assert!(kept.contains(&stays.to_string()), "{stays}: {kept:?}");
        }
        let (kept, _) = run("1girl, solo, deep red eyes, smile");
        assert!(kept.contains(&"deep red eyes".to_string()));
    }

    #[test]
    fn a_closed_eye_takes_its_pupils_and_rings_with_it() {
        let (kept, _) =
            run("1girl, solo, closed eyes, heart-shaped pupils, ringed eyes, red eyes, smile");
        for gone in ["heart-shaped pupils", "ringed eyes", "red eyes"] {
            assert!(!kept.contains(&gone.to_string()), "{gone}: {kept:?}");
        }
        assert!(kept.contains(&"closed eyes".to_string()));
    }

    #[test]
    fn a_position_that_ends_in_top_is_not_a_garment() {
        let (kept, edits) = run("1girl, completely nude, girl on top");
        assert!(kept.contains(&"completely nude".to_string()), "{kept:?}");
        assert!(edits.is_empty(), "{edits:?}");
        let (kept, _) = run("1girl, no panties, boy on top");
        assert!(kept.contains(&"no panties".to_string()), "{kept:?}");
        let (kept, _) = run("1girl, completely nude, tank top");
        assert!(!kept.contains(&"completely nude".to_string()), "{kept:?}");
        let (kept, _) = run("1girl, completely nude, clitoral hood");
        assert!(kept.contains(&"completely nude".to_string()), "{kept:?}");
        let (kept, _) = run("1girl, completely nude, hood");
        assert!(!kept.contains(&"completely nude".to_string()), "{kept:?}");
    }

    #[test]
    fn covered_eyes_drops_eye_colour_but_an_eyepatch_does_not() {
        let (kept, edits) = run("1girl, covered eyes, red eyes, heterochromia, white shirt");
        assert!(!kept.contains(&"red eyes".to_string()));
        assert!(!kept.contains(&"heterochromia".to_string()));
        assert!(kept.contains(&"covered eyes".to_string()));
        assert!(kept.contains(&"white shirt".to_string()));
        assert!(edits
            .iter()
            .all(|e| e.rule_id.starts_with("occlusion.eyes")));

        let (kept, _) = run("1girl, one eye closed, red eyes");
        assert!(kept.contains(&"red eyes".to_string()));
        let (kept, _) = run("1girl, eyepatch, red eyes");
        assert!(kept.contains(&"red eyes".to_string()));
    }

    #[test]
    fn a_rule_the_corpus_contradicts_ships_off_but_stays_available() {
        let (kept, _) = run("1girl, sunglasses, red eyes");
        assert!(kept.contains(&"red eyes".to_string()));

        let on: HashSet<String> = ["occlusion.sunglasses".to_string()].into_iter().collect();
        let d = decompose_line("1girl, sunglasses, red eyes", None);
        let (kept, _) = resolve(
            d.placed().cloned().collect(),
            &ResolveOptions {
                enabled_extra: &on,
                ..Default::default()
            },
        );
        assert!(!kept.iter().any(|t| t.normalized == "red eyes"));
    }

    #[test]
    fn two_tone_hair_may_carry_two_hues_but_not_three() {
        let (kept, _) = run(
            "1girl, black hair, white hair, multicolored hair, split-color hair, two-tone hair, red eyes",
        );
        let hues = kept
            .iter()
            .filter(|t| {
                facets::split_colour(t).is_some_and(|(c, h)| h == "hair" && facets::is_hue_word(c))
            })
            .count();
        assert_eq!(hues, 2);
        assert!(kept.contains(&"multicolored hair".to_string()));
        assert!(kept.contains(&"two-tone hair".to_string()));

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
        let (kept, _) = run("1girl, nude, black thighhighs");
        assert!(kept.contains(&"nude".to_string()));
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
        let (kept, _) = run("1girl, from behind, red eyes");
        assert!(kept.contains(&"red eyes".to_string()));

        let on: HashSet<String> = ["framing.from-behind".to_string()].into_iter().collect();
        let resolve_on = |line: &str| -> Vec<String> {
            let d = decompose_line(line, None);
            let (kept, _) = resolve(
                d.placed().cloned().collect(),
                &ResolveOptions {
                    enabled_extra: &on,
                    ..Default::default()
                },
            );
            kept.into_iter().map(|t| t.normalized).collect()
        };
        assert!(!resolve_on("1girl, from behind, red eyes").contains(&"red eyes".to_string()));
        assert!(resolve_on("1girl, from behind, looking back, red eyes")
            .contains(&"red eyes".to_string()));
    }

    #[test]
    fn a_back_view_gives_way_to_what_only_the_front_shows() {
        for scene in [
            "smile", "maid", "dress", "hoodie", "bikini", "jacket", "skirt", "sweater", "wind",
            "choker",
        ] {
            let (kept, _) = run(&format!(
                "1girl, solo, from behind, navel, collarbone, stomach, midriff, {scene}"
            ));
            assert!(!kept.contains(&"from behind".to_string()), "{kept:?}");
            for front in ["navel", "collarbone", "stomach", "midriff", scene] {
                assert!(kept.contains(&front.to_string()), "{front}: {kept:?}");
            }
        }
        let (kept, _) = run("1girl, solo, from behind, covered navel");
        assert!(
            !kept.contains(&"from behind".to_string())
                && kept.contains(&"covered navel".to_string()),
            "{kept:?}"
        );
        let (kept, edits) = run("1girl, solo, from behind, pussy, nipples, ass");
        assert!(
            kept.contains(&"from behind".to_string()) && kept.contains(&"pussy".to_string()),
            "{kept:?}"
        );
        assert!(
            !edits.iter().any(|e| e.rule_id == "framing.back-front"),
            "{edits:?}"
        );
    }

    #[test]
    fn a_plain_backdrop_gives_way_to_a_place() {
        let (kept, edits) =
            run("1girl, solo, white background, simple background, classroom, smile");
        assert!(
            kept.contains(&"classroom".to_string()) && kept.contains(&"smile".to_string()),
            "{kept:?}"
        );
        assert!(!kept.iter().any(|t| t.ends_with("background")), "{kept:?}");
        assert!(
            edits.iter().all(|e| e.rule_id == "setting.backdrop"),
            "{edits:?}"
        );
        let (kept, edits) = run("1girl, solo, white background, smile");
        assert!(
            kept.contains(&"white background".to_string()) && edits.is_empty(),
            "{kept:?}"
        );
    }

    #[test]
    fn one_pair_of_feet_wears_one_kind_of_footwear() {
        let mut kinds = HashSet::new();
        for scene in [
            "smile", "maid", "dress", "hoodie", "bikini", "jacket", "skirt", "sweater", "wind",
            "choker",
        ] {
            let (kept, _) = run(&format!(
                "1girl, solo, black boots, sneakers, shoes, sandals, high heels, {scene}"
            ));
            let boots = kept.contains(&"black boots".to_string());
            let shoes =
                kept.contains(&"sneakers".to_string()) && kept.contains(&"shoes".to_string());
            let sandals = kept.contains(&"sandals".to_string());
            assert_eq!(
                [boots, shoes, sandals].iter().filter(|k| **k).count(),
                1,
                "{kept:?}"
            );
            assert!(
                kept.contains(&"high heels".to_string()) && kept.contains(&scene.to_string()),
                "{kept:?}"
            );
            kinds.insert((boots, shoes, sandals));
        }
        assert!(kinds.len() >= 2, "{kinds:?}");
        for line in [
            "1girl, solo, boots, black boots, high heels",
            "1girl, solo, shoes, black shoes, loafers",
            "1girl, solo, sandals, flip-flops",
        ] {
            let (_, edits) = run(line);
            assert!(
                !edits.iter().any(|e| e.rule_id == "attire.footwear"),
                "{line}: {edits:?}"
            );
        }
    }

    #[test]
    fn solo_is_written_right_after_1girl_when_she_is_alone() {
        let (out, edits) = supplemented("1girl, long hair, smile, white shirt, classroom");
        assert_eq!(&out[..2], ["1girl", "solo"], "{out:?}");
        assert!(edits
            .iter()
            .any(|e| e.op == "add" && e.rule_id == "cast.write-solo"));
        for line in [
            "1girl, solo, smile, classroom",
            "1girl, 1boy, hetero, smile, classroom",
            "1girl, disembodied hand, smile, classroom",
            "1girl, grabbing another's breast, classroom",
            "1girl, sex from behind, classroom",
            "2girls, smile, classroom",
        ] {
            let (out, _) = supplemented(line);
            assert!(
                out.iter().filter(|t| *t == "solo").count() <= 1,
                "{line}: {out:?}"
            );
            assert_eq!(
                out.contains(&"solo".to_string()),
                line.contains("solo"),
                "{line}: {out:?}"
            );
        }
        let d = decompose_line("1girl, smile", None);
        let (kept, edits) = resolve(d.placed().cloned().collect(), &ResolveOptions::default());
        assert_eq!(kept.len(), 2);
        assert!(edits.is_empty());
    }

    #[test]
    fn a_scene_with_nowhere_to_be_gets_a_place() {
        let mut places = HashSet::new();
        for scene in [
            "smile", "maid", "dress", "hoodie", "bikini", "jacket", "skirt", "sweater", "wind",
            "choker",
        ] {
            let (out, _) = supplemented(&format!("1girl, solo, {scene}"));
            let added: Vec<&String> = out
                .iter()
                .filter(|t| *t == "indoors" || *t == "outdoors")
                .collect();
            assert_eq!(added.len(), 1, "{out:?}");
            assert_eq!(
                out.last(),
                added.last().copied(),
                "added at the end: {out:?}"
            );
            places.insert(added[0].clone());
        }
        assert_eq!(places.len(), 2, "both places are chosen somewhere");
        for line in [
            "1girl, solo, white background",
            "1girl, solo, blurry background",
            "1girl, solo, beach",
            "1girl, solo, sky",
            "1girl, solo, night",
        ] {
            let (out, edits) = supplemented(line);
            assert!(
                !out.contains(&"indoors".to_string()) && !out.contains(&"outdoors".to_string()),
                "{line}: {out:?}"
            );
            assert!(
                !edits.iter().any(|e| e.rule_id == "setting.add-place"),
                "{line}"
            );
        }
        let off: HashSet<String> = [
            "setting.add-place".to_string(),
            "cast.write-solo".to_string(),
        ]
        .into_iter()
        .collect();
        let d = decompose_line("1girl, smile", None);
        let (out, edits) = supplement(
            d.placed().cloned().collect(),
            &ResolveOptions {
                disabled: &off,
                ..Default::default()
            },
        );
        assert_eq!(out.len(), 2);
        assert!(edits.is_empty());
    }

    #[test]
    fn only_what_the_renders_showed_covering_drops_a_colour() {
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
            &ResolveOptions {
                pinned: &pinned,
                pin_policy: PinPolicy::OccluderWins,
                ..Default::default()
            },
        );
        assert!(!kept.iter().any(|t| t.normalized == "red eyes"));
        assert!(edits[0].reason.contains("pinned"));

        let (kept, edits) = resolve(
            d.placed().cloned().collect(),
            &ResolveOptions {
                pinned: &pinned,
                pin_policy: PinPolicy::PinWins,
                ..Default::default()
            },
        );
        assert!(kept.iter().any(|t| t.normalized == "red eyes"));
        assert!(
            !kept.iter().any(|t| t.normalized == "covered eyes"),
            "{kept:?}"
        );
        assert!(
            edits
                .iter()
                .any(|e| e.reason.contains("instead of the pinned red eyes")),
            "{edits:?}"
        );
    }

    #[test]
    fn a_pinned_character_loses_only_what_the_scene_hides() {
        let pinned: HashSet<String> = [
            "black hair",
            "black eyes",
            "empty eyes",
            "ringed eyes",
            "long hair",
            "glasses",
        ]
        .iter()
        .map(|t| t.to_string())
        .collect();
        let options = ResolveOptions {
            pinned: &pinned,
            ..Default::default()
        };
        let run_pinned = |line: &str| -> Vec<String> {
            let d = decompose_line(line, None);
            resolve(d.placed().cloned().collect(), &options)
                .0
                .into_iter()
                .map(|t| t.normalized)
                .collect()
        };
        let kept = run_pinned(
            "1girl, solo, black hair, long hair, black eyes, empty eyes, ringed eyes, glasses, closed eyes, smile",
        );
        for t in ["closed eyes", "black hair", "long hair", "glasses", "smile"] {
            assert!(kept.contains(&t.to_string()), "{t}: {kept:?}");
        }
        for t in ["black eyes", "empty eyes", "ringed eyes"] {
            assert!(!kept.contains(&t.to_string()), "{t}: {kept:?}");
        }
        let kept = run_pinned("1girl, solo, black hair, long hair, very long hair, smile");
        assert!(
            kept.contains(&"long hair".to_string())
                && !kept.contains(&"very long hair".to_string()),
            "{kept:?}"
        );
        let (kept, _) = run("1girl, solo, black hair, long hair, very long hair, smile");
        assert_eq!(
            kept.iter()
                .filter(|t| t.ends_with(" hair") && t.contains("long"))
                .count(),
            1,
            "{kept:?}"
        );
    }

    #[test]
    fn a_side_holding_a_pinned_tag_is_the_side_that_stays() {
        let pinned: HashSet<String> = ["profile".to_string()].into_iter().collect();
        let options = ResolveOptions {
            pinned: &pinned,
            pin_policy: PinPolicy::PinWins,
            ..Default::default()
        };
        for scene in [
            "smile",
            "maid",
            "dress",
            "hoodie",
            "bikini",
            "jacket",
            "school uniform",
            "sweater",
        ] {
            let d = decompose_line(
                &format!("1girl, solo, straight-on, profile, from side, {scene}"),
                None,
            );
            let kept: Vec<String> = resolve(d.placed().cloned().collect(), &options)
                .0
                .into_iter()
                .map(|t| t.normalized)
                .collect();
            assert!(
                kept.contains(&"profile".to_string()) && !kept.contains(&"straight-on".to_string()),
                "{kept:?}"
            );
        }
    }

    #[test]
    fn resolution_reaches_a_fixed_point() {
        let (kept, edits) = run(
            "solo, 2girls, covered eyes, red eyes, blue eyes, black hair, white hair, \
             standing, sitting, nude, white dress, open mouth, closed mouth",
        );
        assert!(!edits.is_empty());
        let again = decompose_line(&kept.join(", "), None);
        let (_, second) = resolve(
            again.placed().cloned().collect(),
            &ResolveOptions::default(),
        );
        assert!(
            second.is_empty(),
            "a resolved prompt must be stable: {second:?}"
        );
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
        let (kept, _) = run("1girl, fingerless gloves, nail polish");
        assert!(kept.contains(&"nail polish".to_string()));
    }

    #[test]
    fn the_vocabulary_no_curated_rule_uses_yet_still_works() {
        let d = decompose_line(
            "1girl, closed eyes, red eyes, heterochromia, white shirt",
            None,
        );
        let tags: Vec<PlacedTag> = d.placed().cloned().collect();

        assert!(resolve::holds(
            &Cond::Any(&[Cond::Tag("wink"), Cond::Tag("closed eyes")]),
            &tags
        ));
        assert!(!resolve::holds(
            &Cond::Any(&[Cond::Tag("wink"), Cond::AnyTag(&["eyepatch"])]),
            &tags
        ));
        assert!(resolve::holds(&Cond::Not(&Cond::Tag("wink")), &tags));
        assert!(!resolve::holds(
            &Cond::Not(&Cond::Tag("closed eyes")),
            &tags
        ));

        let whole = ConflictRule {
            id: "test.region",
            kind: Kind::Occlusion,
            evidence: Evidence::Curated,
            when: Cond::Marked {
                region: Region::Eyes,
                role: Role::Occluder,
            },
            then: Act::DropRegionDetails(Region::Eyes),
            except: &[],
            note: "test",
            off_by_default: false,
        };
        let gone = resolve::victims(&whole, &tags);
        assert!(gone.contains(&"red eyes".to_string()), "{gone:?}");
        assert!(gone.contains(&"heterochromia".to_string()), "{gone:?}");
        assert!(!gone.contains(&"closed eyes".to_string()), "{gone:?}");
        assert!(!gone.contains(&"white shirt".to_string()), "{gone:?}");
    }

    #[test]
    fn every_colour_rule_names_a_head_that_takes_a_colour() {
        for rule in CURATED {
            if let Act::DropColoursOf(head) | Act::KeepHues { head, .. } = rule.then {
                assert!(
                    facets::is_colour_head(head),
                    "{}: `{head}` takes no colour",
                    rule.id
                );
            }
            if let Cond::HueCount { head, .. } = rule.when {
                assert!(
                    facets::is_colour_head(head),
                    "{}: `{head}` takes no colour",
                    rule.id
                );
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
            assert_eq!(
                rule.off_by_default,
                rule.evidence.rejects(),
                "{}: a rule ships off exactly when its evidence argues against it",
                rule.id
            );
        }
    }
}
