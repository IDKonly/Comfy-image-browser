//! Stage 1 of the conflict screen: prompts that put a candidate pair to the render.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::avoid::Avoided;
use super::decompose::decompose;
use super::lexicon::{Region, Role};
use super::palette;
use super::preference::{Arm, Cell, Ledger, Observation};
use super::solo;
use crate::tagdict::{normalize_tag, TagCategory, TagDict};
use crate::workshop::facets;

/// A pair to settle, as stage 0 or the user proposes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub a: String,
    pub b: String,
    pub kind: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub blocks: usize,
}

impl Candidate {
    pub fn new(a: &str, b: &str, kind: &str) -> Candidate {
        Candidate {
            a: a.to_string(),
            b: b.to_string(),
            kind: kind.to_string(),
            note: String::new(),
            blocks: 0,
        }
    }
}

const MIN_TAGS: usize = 8;
const MAX_TAGS: usize = 34;

fn evicted<'a>(scene: &'a Observation, add: &[&str], dict: Option<&TagDict>) -> HashSet<&'a str> {
    let mut out = HashSet::new();
    let added: Vec<String> = add.iter().map(|t| normalize_tag(t)).collect();
    let added_places = places(&added.iter().map(String::as_str).collect::<Vec<_>>(), dict);
    let scene_tags: Vec<&str> = scene.tags.iter().map(String::as_str).collect();
    for (tag, place) in scene_tags.iter().zip(places(&scene_tags, dict)) {
        if added.iter().any(|a| a == tag) {
            continue;
        }
        let clashes = added_places.iter().any(|new| {
            let same_colour = match (&place.colour, &new.colour) {
                (Some((_, head)), Some((_, new_head))) => head == new_head,
                _ => false,
            };
            let same_state = place.region != Region::None
                && place.region == new.region
                && place.role == Role::State
                && new.role == Role::State;
            same_colour || same_state
        });
        if clashes {
            out.insert(*tag);
        }
    }
    out
}

/// Whether a normalized tag names a character, copyright franchise, or artist (stripped when
/// building neutral base scenes).
pub fn is_named_tag(tag: &str, dict: Option<&TagDict>) -> bool {
    match dict {
        Some(dict) => matches!(
            dict.classify(tag).category,
            TagCategory::Character | TagCategory::Copyright | TagCategory::Artist
        ),
        None => tag.contains('('),
    }
}

struct Place {
    colour: Option<(String, String)>,
    region: Region,
    role: Role,
}

fn places(tags: &[&str], dict: Option<&TagDict>) -> Vec<Place> {
    let owned: Vec<String> = tags.iter().map(|t| t.to_string()).collect();
    let decomposed = decompose(&owned, dict);
    let by_tag: HashMap<&str, &super::decompose::PlacedTag> = decomposed
        .placed()
        .map(|p| (p.normalized.as_str(), p))
        .collect();
    tags.iter()
        .map(|tag| {
            let normalized = normalize_tag(tag);
            let colour = match palette::split_modifier(&normalized) {
                Some((word, head, palette::Modifier::Colour)) => {
                    Some((word.to_string(), head.to_string()))
                }
                _ => None,
            };
            let placed = by_tag.get(normalized.as_str());
            Place {
                colour,
                region: placed.map_or(Region::None, |p| p.assignment.region),
                role: placed.map_or(Role::None, |p| p.assignment.role),
            }
        })
        .collect()
}

fn usable(o: &Observation, pair: [&str; 2], avoided: &Avoided) -> bool {
    o.tags.len() >= MIN_TAGS
        && o.tags.len() <= MAX_TAGS
        && solo::one_girl_alone(&o.tags)
        && !pair.iter().any(|t| o.tags.contains(*t))
        && !o.tags.iter().any(|t| avoided.hits(t))
}

/// Build the screen trial cells for every candidate pair.
pub fn screen_trial(
    ledger: &Ledger,
    candidates: &[Candidate],
    blocks: usize,
    avoided: &Avoided,
    dict: Option<&TagDict>,
) -> Vec<Cell> {
    let mut cells = Vec::new();
    let mut used: HashSet<&str> = HashSet::new();
    let mut seen_prompt: HashSet<String> = HashSet::new();
    for candidate in candidates {
        let (a, b) = (candidate.a.as_str(), candidate.b.as_str());
        let wanted = if candidate.blocks > 0 {
            candidate.blocks
        } else {
            blocks
        };
        let mut taken = 0;
        let mut order: Vec<(usize, &Observation)> = ledger
            .observations
            .iter()
            .enumerate()
            .map(|(i, o)| (ledger.stratum_of(i), o))
            .collect();
        order.sort_by_key(|(s, o)| (*s, o.file.clone()));
        for (_, o) in order {
            if taken == wanted {
                break;
            }
            if used.contains(o.file.as_str()) || !usable(o, [a, b], avoided) {
                continue;
            }
            let mut key: Vec<&str> = o.tags.iter().map(String::as_str).collect();
            key.sort_unstable();
            if !seen_prompt.insert(key.join(",")) {
                continue;
            }
            used.insert(o.file.as_str());
            taken += 1;
            let unit = format!("{a} × {b}");
            let block = format!("{a}|{b}|{taken:02}");
            let evict = evicted(o, &[a, b], dict);
            let keep: HashSet<&str> = o
                .tags
                .iter()
                .map(String::as_str)
                .filter(|t| !evict.contains(t) && !is_named_tag(t, dict))
                .collect();
            for (arm, add) in [
                (Arm::Neither, Vec::new()),
                (Arm::OnlyA, vec![a]),
                (Arm::OnlyB, vec![b]),
                (Arm::Both, vec![a, b]),
            ] {
                let (text, cell_key) = super::preference::write_scene(o, &keep, &add);
                cells.push(Cell {
                    id: format!("{block}#{}", cells.len()),
                    unit: unit.clone(),
                    block: block.clone(),
                    arm,
                    text,
                    key: cell_key,
                    factors: add.iter().map(|t| t.to_string()).collect(),
                });
            }
        }
    }
    cells
}

/// The tags a round asks about, for the report and for the reader.
pub fn asked(candidates: &[Candidate]) -> BTreeSet<String> {
    candidates
        .iter()
        .flat_map(|c| [c.a.clone(), c.b.clone()])
        .collect()
}

/// One rendered cell, as the runner wrote it down.
pub struct Render<'a> {
    pub id: &'a str,
    pub solo: f64,
    pub seen: &'a HashMap<String, f64>,
}

pub const SOLO: f64 = 0.5;
pub const SEEN: f64 = 0.5296;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reading {
    pub a: String,
    pub b: String,
    pub kind: String,
    pub note: String,
    pub blocks: usize,
    pub cast: [usize; 4],
    pub b_with_a: usize,
    pub b_alone: usize,
    pub a_with_b: usize,
    pub a_alone: usize,
    pub leak: [usize; 4],
    pub cast_only_together: usize,
}

impl Reading {
    pub fn b_lost(&self) -> i64 {
        self.b_alone as i64 - self.b_with_a as i64
    }
    pub fn a_lost(&self) -> i64 {
        self.a_alone as i64 - self.a_with_b as i64
    }
}

fn arm_index(arm: Arm) -> Option<usize> {
    match arm {
        Arm::Neither => Some(0),
        Arm::OnlyA => Some(1),
        Arm::OnlyB => Some(2),
        Arm::Both => Some(3),
        _ => None,
    }
}

/// Whether the picture shows a colour on a head noun the prompt requested with a different colour.
pub fn leaked(requested: &BTreeSet<String>, seen: &HashMap<String, f64>) -> bool {
    let asked: HashSet<(String, String)> = requested
        .iter()
        .filter_map(|t| facets::split_colour(t).map(|(c, h)| (c.to_string(), h.to_string())))
        .collect();
    let mixed: HashSet<&String> = asked.iter().map(|(_, head)| head).collect();
    if requested.iter().any(|t| {
        t.contains("multicolored")
            || t.contains("two-tone")
            || t.contains("gradient")
            || t.contains("heterochromia")
    }) {
        return false;
    }
    seen.iter().filter(|(_, p)| **p >= SEEN).any(|(tag, _)| {
        match facets::split_colour(&tag.replace('_', " ")) {
            Some((colour, head)) => {
                mixed.contains(&head.to_string())
                    && !asked.contains(&(colour.to_string(), head.to_string()))
            }
            None => false,
        }
    })
}

/// Read a stage 1 round: every candidate against the blocks rendered for it.
pub fn read_screen(
    cells: &[Cell],
    candidates: &[Candidate],
    renders: &[Render<'_>],
) -> Vec<Reading> {
    let by_id: HashMap<&str, &Cell> = cells.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut blocks: HashMap<&str, [Option<&Render<'_>>; 4]> = HashMap::new();
    for render in renders {
        let Some(cell) = by_id.get(render.id) else {
            continue;
        };
        let Some(at) = arm_index(cell.arm) else {
            continue;
        };
        blocks.entry(cell.block.as_str()).or_insert([None; 4])[at] = Some(render);
    }
    let requested: HashMap<&str, BTreeSet<String>> = cells
        .iter()
        .map(|c| {
            (
                c.id.as_str(),
                c.key
                    .split(',')
                    .map(str::to_string)
                    .collect::<BTreeSet<String>>(),
            )
        })
        .collect();
    let mut out = Vec::new();
    for candidate in candidates {
        let (a, b) = (candidate.a.as_str(), candidate.b.as_str());
        let prefix = format!("{a}|{b}|");
        let mut reading = Reading {
            a: a.to_string(),
            b: b.to_string(),
            kind: candidate.kind.clone(),
            note: candidate.note.clone(),
            ..Reading::default()
        };
        for (_, arms) in blocks
            .iter()
            .filter(|(block, _)| block.starts_with(&prefix))
        {
            let Some(arms) = arms.iter().copied().collect::<Option<Vec<&Render<'_>>>>() else {
                continue;
            };
            reading.blocks += 1;
            let split = |r: &Render<'_>| r.solo < SOLO;
            for (i, r) in arms.iter().enumerate() {
                if split(r) {
                    reading.cast[i] += 1;
                }
                let empty = BTreeSet::new();
                let asked = requested.get(r.id).unwrap_or(&empty);
                if leaked(asked, r.seen) {
                    reading.leak[i] += 1;
                }
            }
            if split(arms[3]) && !split(arms[1]) && !split(arms[2]) {
                reading.cast_only_together += 1;
            }
            let shows = |r: &Render<'_>, tag: &str| {
                r.seen.get(&tag.replace(' ', "_")).copied().unwrap_or(0.0) >= SEEN
            };
            if shows(arms[2], b) {
                reading.b_alone += 1;
            }
            if shows(arms[3], b) {
                reading.b_with_a += 1;
            }
            if shows(arms[1], a) {
                reading.a_alone += 1;
            }
            if shows(arms[3], a) {
                reading.a_with_b += 1;
            }
        }
        out.push(reading);
    }
    out.sort_by_key(|r| {
        (
            -(r.b_lost().max(r.a_lost())),
            -(r.cast_only_together as i64),
            r.a.clone(),
            r.b.clone(),
        )
    });
    out
}

#[cfg(test)]
mod tests {
    use super::super::preference::{from_prompt, Verdict};
    use super::*;

    fn scene(tags: &str) -> Observation {
        from_prompt(
            "E:/out/2026-09-01/a.png",
            Verdict::Keep,
            tags,
            "model".into(),
            None,
        )
    }

    fn ledger(lines: &[&str]) -> Ledger {
        let observations: Vec<Observation> = lines
            .iter()
            .enumerate()
            .map(|(i, line)| {
                let mut o = from_prompt(
                    &format!("E:/out/2026-09-01/{i}.png"),
                    Verdict::Keep,
                    line,
                    "model".into(),
                    None,
                );
                o.day = "2026-09-01".into();
                o
            })
            .collect();
        Ledger::build(observations)
    }

    #[test]
    fn an_added_colour_evicts_the_one_already_on_that_head() {
        let s = scene(
            "1girl, solo, blue eyes, blonde hair, smile, school uniform, classroom, sitting, window",
        );
        let out = evicted(&s, &["red eyes"], None);
        assert!(out.contains("blue eyes"), "{out:?}");
        assert!(!out.contains("blonde hair"), "{out:?}");
    }

    #[test]
    fn a_scene_keeps_everything_the_added_tag_does_not_contradict() {
        let s = scene(
            "1girl, solo, blue eyes, blonde hair, smile, school uniform, classroom, sitting, window",
        );
        assert!(evicted(&s, &["from behind"], None).is_empty());
    }

    #[test]
    fn every_block_is_one_scene_in_four_arms_and_no_scene_is_used_twice() {
        let lines: Vec<String> = (0..6)
            .map(|i| {
                format!("1girl, solo, blue eyes, blonde hair, smile, school uniform, classroom, sitting, window, bag, tag{i}")
            })
            .collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let ledger = ledger(&refs);
        let candidates = vec![
            Candidate::new("closed eyes", "red eyes", "cast"),
            Candidate::new("from behind", "navel", "suppression"),
        ];
        let cells = screen_trial(&ledger, &candidates, 2, &Avoided::default(), None);
        assert_eq!(cells.len(), 2 * 2 * 4);
        let blocks: HashSet<&str> = cells.iter().map(|c| c.block.as_str()).collect();
        assert_eq!(blocks.len(), 4);
        for block in blocks {
            let arms: Vec<&Cell> = cells.iter().filter(|c| c.block == block).collect();
            assert_eq!(arms.len(), 4);
            let without: Vec<Vec<&str>> = arms
                .iter()
                .map(|c| {
                    c.key
                        .split(',')
                        .filter(|t| !c.factors.iter().any(|f| f == t))
                        .collect()
                })
                .collect();
            assert!(without.windows(2).all(|w| w[0] == w[1]), "{without:?}");
        }
        assert!(cells
            .iter()
            .filter(|c| c.unit.starts_with("closed eyes"))
            .all(|c| {
                c.arm == Arm::Neither || c.key.contains("closed eyes") || c.key.contains("red eyes")
            }));
    }

    fn seen_of(pairs: &[(&str, f64)]) -> HashMap<String, f64> {
        pairs
            .iter()
            .map(|(t, p)| (t.replace(' ', "_"), *p))
            .collect()
    }

    #[test]
    fn a_tag_that_only_comes_out_when_the_other_is_away_reads_as_swallowed() {
        let lines: Vec<String> = (0..3)
            .map(|i| format!("1girl, solo, blonde hair, smile, school uniform, classroom, sitting, window, bag, tag{i}"))
            .collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let ledger = ledger(&refs);
        let candidates = vec![Candidate::new("closed eyes", "red eyes", "cast")];
        let cells = screen_trial(&ledger, &candidates, 3, &Avoided::default(), None);
        let both = seen_of(&[("closed eyes", 0.9), ("red eyes", 0.1)]);
        let only_b = seen_of(&[("red eyes", 0.9)]);
        let plain = seen_of(&[("smile", 0.9)]);
        let renders: Vec<Render> = cells
            .iter()
            .map(|c| Render {
                id: &c.id,
                solo: 0.9,
                seen: match c.arm {
                    Arm::Both => &both,
                    Arm::OnlyB => &only_b,
                    _ => &plain,
                },
            })
            .collect();
        let readings = read_screen(&cells, &candidates, &renders);
        assert_eq!(readings.len(), 1);
        let r = &readings[0];
        assert_eq!(r.blocks, 3);
        assert_eq!((r.b_alone, r.b_with_a), (3, 0));
        assert_eq!(r.b_lost(), 3);
        assert_eq!(r.cast, [0, 0, 0, 0]);
        assert_eq!(r.cast_only_together, 0);
    }

    #[test]
    fn a_pair_that_splits_the_cast_only_together_is_counted_as_such() {
        let lines: Vec<String> = (0..2)
            .map(|i| format!("1girl, solo, blonde hair, smile, school uniform, classroom, sitting, window, bag, tag{i}"))
            .collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let ledger = ledger(&refs);
        let candidates = vec![Candidate::new("from behind", "full body", "castTag")];
        let cells = screen_trial(&ledger, &candidates, 2, &Avoided::default(), None);
        let seen = seen_of(&[("from behind", 0.9), ("full body", 0.9)]);
        let renders: Vec<Render> = cells
            .iter()
            .map(|c| Render {
                id: &c.id,
                solo: if c.arm == Arm::Both { 0.1 } else { 0.9 },
                seen: &seen,
            })
            .collect();
        let r = &read_screen(&cells, &candidates, &renders)[0];
        assert_eq!(r.cast, [0, 0, 0, 2]);
        assert_eq!(r.cast_only_together, 2);
    }

    #[test]
    fn a_colour_on_a_head_noun_the_prompt_asked_about_differently_is_a_leak() {
        let asked: BTreeSet<String> = ["1girl", "blonde hair"]
            .iter()
            .map(|t| t.to_string())
            .collect();
        assert!(leaked(&asked, &seen_of(&[("pink hair", 0.8)])));
        assert!(!leaked(
            &asked,
            &seen_of(&[("blonde hair", 0.8), ("blue eyes", 0.8)])
        ));
        let mixed: BTreeSet<String> = ["1girl", "blonde hair", "pink hair", "two-tone hair"]
            .iter()
            .map(|t| t.to_string())
            .collect();
        assert!(!leaked(&mixed, &seen_of(&[("pink hair", 0.8)])));
    }

    #[test]
    fn a_pair_that_asks_for_more_scenes_gets_them() {
        let lines: Vec<String> = (0..5)
            .map(|i| format!("1girl, solo, blonde hair, smile, school uniform, classroom, sitting, window, bag, tag{i}"))
            .collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let ledger = ledger(&refs);
        let mut deep = Candidate::new("closed eyes", "red eyes", "cast");
        deep.blocks = 4;
        let candidates = vec![deep, Candidate::new("from behind", "navel", "suppression")];
        let cells = screen_trial(&ledger, &candidates, 1, &Avoided::default(), None);
        let blocks_of = |unit: &str| {
            cells
                .iter()
                .filter(|c| c.unit == unit)
                .map(|c| c.block.as_str())
                .collect::<HashSet<_>>()
                .len()
        };
        assert_eq!(blocks_of("closed eyes \u{d7} red eyes"), 4);
        assert_eq!(blocks_of("from behind \u{d7} navel"), 1);
    }

    #[test]
    fn the_character_block_is_left_out_of_every_cell() {
        let ledger = ledger(&[
            "1girl, solo, koseki bijou (vtuber), purple hair, purple eyes, smile, onsen, night, towel, wet, outdoors",
        ]);
        let candidates = vec![Candidate::new("closed eyes", "red eyes", "control")];
        let cells = screen_trial(&ledger, &candidates, 1, &Avoided::default(), None);
        assert_eq!(cells.len(), 4);
        for cell in &cells {
            assert!(!cell.text.contains("vtuber"), "{}", cell.text);
            assert!(!cell.text.contains("purple eyes"), "{}", cell.text);
            assert!(cell.text.contains("onsen"), "{}", cell.text);
        }
    }

    #[test]
    fn a_scene_that_already_says_one_of_the_tags_is_not_used_for_that_pair() {
        let ledger = ledger(&[
            "1girl, solo, red eyes, blonde hair, smile, school uniform, classroom, sitting, window",
            "1girl, solo, blue eyes, black hair, smile, sailor collar, classroom, standing, window",
        ]);
        let cells = screen_trial(
            &ledger,
            &[Candidate::new("closed eyes", "red eyes", "cast")],
            2,
            &Avoided::default(),
            None,
        );
        assert_eq!(cells.len(), 4);
        assert!(cells.iter().all(|c| c.block.ends_with("01")));
    }

    #[test]
    fn a_scene_with_somebody_else_in_it_is_not_used() {
        let ledger = ledger(&[
            "1girl, 1boy, hetero, blue eyes, black hair, smile, classroom, standing, window, sex",
            "1girl, solo, blue eyes, black hair, smile, sailor collar, classroom, standing, window",
        ]);
        let cells = screen_trial(
            &ledger,
            &[Candidate::new("closed eyes", "red eyes", "cast")],
            2,
            &Avoided::default(),
            None,
        );
        assert_eq!(cells.len(), 4);
    }
}
