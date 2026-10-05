//! Stage 1 of the conflict screen: prompts that put a candidate pair to the render.
//!
//! Stage 0 ([`super::super::super::library_conflicts`], run from the lab) reads the library as
//! it is. It cannot settle anything, because the library was not written to answer a question:
//! `closed eyes` lands in prompts that differ from the rest in a hundred other ways. What it
//! gives is a shortlist.
//!
//! This builds the round that settles one. Each candidate pair gets a few base scenes, and each
//! base is written out four times — with neither tag, with each, with both. The four share a
//! seed (the runner takes it from the block), so within a block the only difference between two
//! pictures is the tags under test: common random numbers, which is what makes a handful of
//! blocks enough where the library needed thousands of prompts.
//!
//! Two things keep the cells honest, both learned the hard way:
//!
//! - **The slot is cleared before the tag goes in.** Adding `red eyes` to a scene that already
//!   says `blue eyes` asks about a contradiction anyone can see, not about the pair. An earlier
//!   round spent 79% of its cells that way. So an added tag evicts what it would contradict:
//!   another colour on the same head noun, another tag with the same region and role. The
//!   clearing is done for the whole block at once, so the arm without the tags is the same
//!   scene as the arm with them, minus the tags and nothing else.
//! - **The base is a real prompt, with its character taken out.** The parts nobody asked to
//!   change came from a picture that worked, so the renders are pictures worth keeping and not
//!   just test cards. The character's *name* does go: `koseki bijou` carries her own purple eyes
//!   into the picture whatever the prompt says, and the first batch spent its `red eyes` control
//!   discovering exactly that — the name won, three blocks out of three. Her appearance tags
//!   stay: those the prompt can talk to, and an added colour evicts the one it contradicts.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::super::tagdict::{normalize_tag, TagDict};
use super::avoid::Avoided;
use super::decompose::decompose;
use super::lexicon::{Region, Role};
use super::palette;
use super::preference::{Arm, Cell, Ledger, Observation};
use super::solo;

/// A pair to settle, as stage 0 or the user proposes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    /// The tag suspected of doing the damage.
    pub a: String,
    /// The tag it is suspected of damaging. For a cast candidate, the other half of the pair.
    pub b: String,
    /// What stage 0 saw: `cast`, `suppression`, `leakage`, or `control` for a pair put in to
    /// check the screen itself.
    pub kind: String,
    /// Ordering. Pairs are taken in the order given; this is carried through for the report.
    #[serde(default)]
    pub note: String,
    /// Base scenes for this pair, when it deserves more than the round's usual number — a pair
    /// an earlier batch saw something in, which now has to be settled rather than spotted.
    /// Zero means the round's own number.
    #[serde(default)]
    pub blocks: usize,
}

impl Candidate {
    pub fn new(a: &str, b: &str, kind: &str) -> Candidate {
        Candidate { a: a.to_string(), b: b.to_string(), kind: kind.to_string(), note: String::new(), blocks: 0 }
    }
}

/// Scenes shorter than this are too bare to be worth rendering, longer than this crowd the
/// tags under test out of the frame.
const MIN_TAGS: usize = 8;
const MAX_TAGS: usize = 34;

/// What an added tag evicts from the scene it joins.
///
/// A prompt can only say one colour per head noun, and only one thing at a time about a
/// region — `standing` and `sitting`, `nude` and `clothed`. Everything else stays: the point of
/// a base scene is that the rest of it works.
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
            // One hue per head noun: `red eyes` and `blue eyes`, `black shirt` and `white shirt`.
            let same_colour = match (&place.colour, &new.colour) {
                (Some((_, head)), Some((_, new_head))) => head == new_head,
                _ => false,
            };
            // One state per region: `nude` against `topless`, `standing` against `sitting`.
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

/// Whether a tag names a girl or the work she comes from. Her appearance tags stay — those
/// the prompt can talk to, and an added colour evicts the one it contradicts — but her name
/// cannot be argued with: it carries her eyes, her hair and her outfit past anything the
/// prompt says.
fn named(tag: &str, dict: Option<&TagDict>) -> bool {
    use super::super::tagdict::TagCategory;
    match dict {
        Some(dict) => matches!(
            dict.classify(tag).category,
            TagCategory::Character | TagCategory::Copyright | TagCategory::Artist
        ),
        // Without the dictionary, the shape of a franchise tag is all there is to go on.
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
    let by_tag: HashMap<&str, &super::decompose::PlacedTag> =
        decomposed.placed().map(|p| (p.normalized.as_str(), p)).collect();
    tags.iter()
        .map(|tag| {
            let normalized = normalize_tag(tag);
            let colour = match palette::split_modifier(&normalized) {
                Some((word, head, palette::Modifier::Colour)) => Some((word.to_string(), head.to_string())),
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

/// Whether a scene can carry this pair: it is one girl alone, the right length, carries neither
/// tag already, and nothing the user filters out.
fn usable(o: &Observation, pair: [&str; 2], avoided: &Avoided) -> bool {
    o.tags.len() >= MIN_TAGS
        && o.tags.len() <= MAX_TAGS
        && solo::one_girl_alone(&o.tags)
        && !pair.iter().any(|t| o.tags.contains(*t))
        && !o.tags.iter().any(|t| avoided.hits(t))
}

/// The round: for every candidate, its own number of base scenes — or `blocks` when it does not
/// ask for one — each written out as the four arms.
///
/// Scenes are handed out so that no two blocks of the round share one, and each candidate's
/// scenes are spread over the library's strata rather than taken from one session.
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
        let wanted = if candidate.blocks > 0 { candidate.blocks } else { blocks };
        let mut taken = 0;
        // One pass over the library per candidate, in stratum order, so the scenes of a pair
        // come from different sessions.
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
            // Cleared once for the whole block, from both tags: the arm without them must be
            // the same scene as the arm with them, minus the tags and nothing else. The
            // character block goes with it — a named girl brings an appearance the prompt
            // cannot talk it out of.
            let evict = evicted(o, &[a, b], dict);
            let keep: HashSet<&str> =
                o.tags.iter().map(String::as_str).filter(|t| !evict.contains(t) && !named(t, dict)).collect();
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
    candidates.iter().flat_map(|c| [c.a.clone(), c.b.clone()]).collect()
}

/// One rendered cell, as the runner wrote it down.
pub struct Render<'a> {
    pub id: &'a str,
    /// The tagger's `solo`. Below [`SOLO`] the picture is not one girl alone.
    pub solo: f64,
    /// Every tag the tagger was at all sure of, and how sure.
    pub seen: &'a HashMap<String, f64>,
}

/// Below this the tagger does not see one girl alone: a clone, a turnaround sheet, a second
/// character. Above [`SEEN`] a tag is in the picture — the tagger's own calibration.
pub const SOLO: f64 = 0.5;
pub const SEEN: f64 = 0.5296;

/// What one candidate pair's blocks came to.
///
/// Everything here is counted over blocks, and a block only counts when all four of its
/// pictures came back. Within a block the four share a seed and a scene, so a difference
/// between two arms is the tags and nothing else — which is why counts this small are worth
/// reading at all. They are still counts of three or four things: this says which pairs to
/// render more of, not which rule to write.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reading {
    pub a: String,
    pub b: String,
    pub kind: String,
    pub note: String,
    /// Blocks with all four arms rendered.
    pub blocks: usize,
    /// Pictures the tagger did not see one girl alone in, by arm.
    pub cast: [usize; 4],
    /// Of the blocks asking for `b`: how often it came out with `a` beside it, and without.
    pub b_with_a: usize,
    pub b_alone: usize,
    /// The same for `a`, which the pair may damage in the other direction.
    pub a_with_b: usize,
    pub a_alone: usize,
    /// Pictures carrying a hair or eye colour nobody asked for, by arm.
    pub leak: [usize; 4],
    /// Blocks where the pair cost the picture its solo girl and neither tag did alone.
    pub cast_only_together: usize,
}

impl Reading {
    /// How much of `b` the pair swallowed, in blocks. Negative means `a` helped it along.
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

/// Whether the picture shows a colour on a head noun the prompt said nothing about — the
/// leak stage 0 measures on the library, read here per picture.
fn leaked(requested: &BTreeSet<String>, seen: &HashMap<String, f64>) -> bool {
    let asked: HashSet<(String, String)> = requested
        .iter()
        .filter_map(|t| super::super::facets::split_colour(t).map(|(c, h)| (c.to_string(), h.to_string())))
        .collect();
    // A prompt that asks for two colours on one head noun — `two-tone hair` — has no wrong
    // colour to catch.
    let mixed: HashSet<&String> = asked.iter().map(|(_, head)| head).collect();
    if requested.iter().any(|t| {
        t.contains("multicolored") || t.contains("two-tone") || t.contains("gradient") || t.contains("heterochromia")
    }) {
        return false;
    }
    seen.iter().filter(|(_, p)| **p >= SEEN).any(|(tag, _)| {
        match super::super::facets::split_colour(&tag.replace('_', " ")) {
            Some((colour, head)) => {
                mixed.contains(&head.to_string())
                    && !asked.contains(&(colour.to_string(), head.to_string()))
            }
            None => false,
        }
    })
}

/// Read a stage 1 round: every candidate against the blocks rendered for it.
pub fn read_screen(cells: &[Cell], candidates: &[Candidate], renders: &[Render<'_>]) -> Vec<Reading> {
    let by_id: HashMap<&str, &Cell> = cells.iter().map(|c| (c.id.as_str(), c)).collect();
    // block -> arm -> render
    let mut blocks: HashMap<&str, [Option<&Render<'_>>; 4]> = HashMap::new();
    for render in renders {
        let Some(cell) = by_id.get(render.id) else { continue };
        let Some(at) = arm_index(cell.arm) else { continue };
        blocks.entry(cell.block.as_str()).or_insert([None; 4])[at] = Some(render);
    }
    let requested: HashMap<&str, BTreeSet<String>> = cells
        .iter()
        .map(|c| (c.id.as_str(), c.key.split(',').map(str::to_string).collect::<BTreeSet<String>>()))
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
        for (block, arms) in blocks.iter().filter(|(block, _)| block.starts_with(&prefix)) {
            let Some(arms) = arms.iter().map(|a| *a).collect::<Option<Vec<&Render<'_>>>>() else { continue };
            let _ = block;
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
    // Worst first: what swallowed the most, then what split the cast.
    out.sort_by_key(|r| {
        (-(r.b_lost().max(r.a_lost())), -(r.cast_only_together as i64), r.a.clone(), r.b.clone())
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::preference::{from_prompt, Verdict};

    fn scene(tags: &str) -> Observation {
        from_prompt("E:/out/2026-09-01/a.png", Verdict::Keep, tags, "model".into(), None)
    }

    fn ledger(lines: &[&str]) -> Ledger {
        let observations: Vec<Observation> = lines
            .iter()
            .enumerate()
            .map(|(i, line)| {
                let mut o =
                    from_prompt(&format!("E:/out/2026-09-01/{i}.png"), Verdict::Keep, line, "model".into(), None);
                o.day = "2026-09-01".into();
                o
            })
            .collect();
        Ledger::build(observations)
    }

    #[test]
    fn an_added_colour_evicts_the_one_already_on_that_head() {
        let s = scene("1girl, solo, blue eyes, blonde hair, smile, school uniform, classroom, sitting, window");
        let out = evicted(&s, &["red eyes"], None);
        assert!(out.contains("blue eyes"), "{out:?}");
        assert!(!out.contains("blonde hair"), "another head noun is left alone: {out:?}");
    }

    #[test]
    fn a_scene_keeps_everything_the_added_tag_does_not_contradict() {
        let s = scene("1girl, solo, blue eyes, blonde hair, smile, school uniform, classroom, sitting, window");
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
        let candidates =
            vec![Candidate::new("closed eyes", "red eyes", "cast"), Candidate::new("from behind", "navel", "suppression")];
        let cells = screen_trial(&ledger, &candidates, 2, &Avoided::default(), None);
        assert_eq!(cells.len(), 2 * 2 * 4, "two candidates, two blocks each, four arms");
        let blocks: HashSet<&str> = cells.iter().map(|c| c.block.as_str()).collect();
        assert_eq!(blocks.len(), 4);
        for block in blocks {
            let arms: Vec<&Cell> = cells.iter().filter(|c| c.block == block).collect();
            assert_eq!(arms.len(), 4);
            // The four differ only by the tags under test.
            let without: Vec<Vec<&str>> = arms
                .iter()
                .map(|c| c.key.split(',').filter(|t| !c.factors.iter().any(|f| f == t)).collect())
                .collect();
            assert!(without.windows(2).all(|w| w[0] == w[1]), "{without:?}");
        }
        // A scene carrying a tag under test is never chosen for that pair.
        assert!(cells.iter().filter(|c| c.unit.starts_with("closed eyes")).all(|c| {
            c.arm == Arm::Neither || c.key.contains("closed eyes") || c.key.contains("red eyes")
        }));
    }

    fn seen_of(pairs: &[(&str, f64)]) -> HashMap<String, f64> {
        pairs.iter().map(|(t, p)| (t.replace(' ', "_"), *p)).collect()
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
        // `red eyes` comes out on its own and not beside `closed eyes`; nothing splits the cast.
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
        assert_eq!((r.b_alone, r.b_with_a), (3, 0), "red eyes only survives alone");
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
            .map(|c| Render { id: &c.id, solo: if c.arm == Arm::Both { 0.1 } else { 0.9 }, seen: &seen })
            .collect();
        let r = &read_screen(&cells, &candidates, &renders)[0];
        assert_eq!(r.cast, [0, 0, 0, 2]);
        assert_eq!(r.cast_only_together, 2);
    }

    #[test]
    fn a_colour_on_a_head_noun_the_prompt_asked_about_differently_is_a_leak() {
        let asked: BTreeSet<String> = ["1girl", "blonde hair"].iter().map(|t| t.to_string()).collect();
        assert!(leaked(&asked, &seen_of(&[("pink hair", 0.8)])));
        assert!(!leaked(&asked, &seen_of(&[("blonde hair", 0.8), ("blue eyes", 0.8)])), "eyes were not asked about");
        let mixed: BTreeSet<String> =
            ["1girl", "blonde hair", "pink hair", "two-tone hair"].iter().map(|t| t.to_string()).collect();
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
            cells.iter().filter(|c| c.unit == unit).map(|c| c.block.as_str()).collect::<HashSet<_>>().len()
        };
        assert_eq!(blocks_of("closed eyes \u{d7} red eyes"), 4);
        assert_eq!(blocks_of("from behind \u{d7} navel"), 1, "the round's usual number");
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
            // Without a dictionary only the franchise shape is visible, so the test uses a
            // name written that way; what matters is that a name never reaches a cell.
            assert!(!cell.text.contains("vtuber"), "{}", cell.text);
            assert!(!cell.text.contains("purple eyes"), "the eye colour is evicted by `red eyes`: {}", cell.text);
            assert!(cell.text.contains("onsen"), "the scene stays: {}", cell.text);
        }
    }

    #[test]
    fn a_scene_that_already_says_one_of_the_tags_is_not_used_for_that_pair() {
        let ledger = ledger(&[
            "1girl, solo, red eyes, blonde hair, smile, school uniform, classroom, sitting, window",
            "1girl, solo, blue eyes, black hair, smile, sailor collar, classroom, standing, window",
        ]);
        let cells = screen_trial(&ledger, &[Candidate::new("closed eyes", "red eyes", "cast")], 2, &Avoided::default(), None);
        assert_eq!(cells.len(), 4, "only the scene without `red eyes` can serve");
        assert!(cells.iter().all(|c| c.block.ends_with("01")));
    }

    #[test]
    fn a_scene_with_somebody_else_in_it_is_not_used() {
        let ledger = ledger(&[
            "1girl, 1boy, hetero, blue eyes, black hair, smile, classroom, standing, window, sex",
            "1girl, solo, blue eyes, black hair, smile, sailor collar, classroom, standing, window",
        ]);
        let cells = screen_trial(&ledger, &[Candidate::new("closed eyes", "red eyes", "cast")], 2, &Avoided::default(), None);
        assert_eq!(cells.len(), 4);
    }
}
