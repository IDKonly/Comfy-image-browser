//! Outfits assembled piece by piece, on the pattern of a real one.
//!
//! Swapping the clothing component whole hands back outfits the library already wrote: of the
//! 7,154 pairs of a common top (98 of them) and a common bottom (73), the library has 614. This
//! takes a real line's clothing as a **template** — which slots it fills and how many garments
//! each holds — and fills every slot with that slot's garments from another real line.

use std::collections::{HashMap, HashSet};

use super::conflicts::Edit;
use super::cooc::CoocIndex;
use super::decompose::PlacedTag;
use super::outfits;
use crate::workshop::utils::Rng;

/// Where one garment goes on the figure. One block per slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Slot {
    /// A one-piece garment or an ensemble: a dress, a swimsuit, a uniform, a kimono.
    Whole,
    Outer,
    Top,
    Bottom,
    Legwear,
    Footwear,
    Handwear,
    Underwear,
    Apron,
}

impl Slot {
    pub fn id(self) -> &'static str {
        match self {
            Slot::Whole => "one-piece",
            Slot::Outer => "outerwear",
            Slot::Top => "top",
            Slot::Bottom => "bottom",
            Slot::Legwear => "legwear",
            Slot::Footwear => "footwear",
            Slot::Handwear => "handwear",
            Slot::Underwear => "underwear",
            Slot::Apron => "apron",
        }
    }
}

const OUTER: &[&str] = &[
    "jacket",
    "coat",
    "blazer",
    "cardigan",
    "hoodie",
    "parka",
    "windbreaker",
    "cape",
    "cloak",
    "capelet",
    "poncho",
];
const LEGWEAR: &[&str] = &[
    "thighhighs",
    "thighhigh",
    "pantyhose",
    "stockings",
    "kneehighs",
    "kneehigh",
    "socks",
    "sock",
    "leggings",
    "tights",
    "legwear",
    "garter straps",
    "garter belt",
    "leg warmers",
];
const FOOTWEAR: &[&str] = &[
    "boots",
    "shoes",
    "sneakers",
    "loafers",
    "mary janes",
    "pumps",
    "uwabaki",
    "sandals",
    "flip-flops",
    "geta",
    "zouri",
    "slippers",
    "heels",
    "footwear",
];
const HANDWEAR: &[&str] = &["gloves", "mittens"];
const UNDERWEAR: &[&str] = &[
    "bra",
    "panties",
    "lingerie",
    "thong",
    "briefs",
    "underwear",
    "fundoshi",
    "sarashi",
];
const APRON: &[&str] = &["apron"];

/// Words saying something is done to clothing, as against naming a part of it.
const ACTS: &[&str] = &[
    "under",
    "unworn",
    "removed",
    "removing",
    "adjusting",
    "lift",
    "lifted",
    "lifting",
    "pull",
    "pulled",
    "pulling",
    "aside",
    "grab",
    "tug",
    "around",
    "holding",
    "no",
    "without",
    "open",
    "unbuttoned",
    "undone",
    "undressing",
];

/// Share of slots filled by a candidate drawn at random rather than by fit.
const EXPLORE: f64 = 0.2;
/// Temperature on the fit (mean PMI) when choosing among a slot's candidates.
const TEMPERATURE: f64 = 0.25;
/// What a never-written pair of common tags scores in the fit.
const UNSEEN: f64 = -1.0;
const UNSEEN_MIN_DF: u32 = 20;
/// Candidates looked at per slot.
const CANDIDATES: usize = 64;

/// Every garment head with its slot. Whole garments by family (`serafuku` → school uniform).
fn heads() -> &'static [(String, Slot)] {
    static HEADS: std::sync::OnceLock<Vec<(String, Slot)>> = std::sync::OnceLock::new();
    HEADS.get_or_init(|| {
        let mut v: Vec<(String, Slot)> = Vec::new();
        for (list, slot) in [
            (OUTER, Slot::Outer),
            (LEGWEAR, Slot::Legwear),
            (FOOTWEAR, Slot::Footwear),
            (HANDWEAR, Slot::Handwear),
            (UNDERWEAR, Slot::Underwear),
            (APRON, Slot::Apron),
            (outfits::BOTTOMS, Slot::Bottom),
        ] {
            v.extend(list.iter().map(|h| (h.to_string(), slot)));
        }
        v.extend(
            outfits::TOPS
                .iter()
                .filter(|h| !OUTER.contains(h))
                .map(|h| (h.to_string(), Slot::Top)),
        );
        v.extend(
            outfits::FAMILY
                .iter()
                .map(|(h, _)| (h.to_string(), Slot::Whole)),
        );
        v
    })
}

fn family(head: &str) -> &str {
    outfits::FAMILY
        .iter()
        .find(|(h, _)| *h == head)
        .map_or(head, |(_, f)| f)
}

/// What one clothing tag is to the outfit.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    /// A garment worn, by slot and head (`white shirt` → top, shirt).
    Garment(Slot, String),
    /// Something done to a garment, or a part of one, that needs the garment there
    /// (`open jacket`, `skirt lift`, `bikini strap`).
    Ref(Slot, String),
    /// Something done to clothes in general (`lifting another's clothes`, `clothes pull`): kept.
    Act,
    /// A word about the main garment that names none (`sleeveless`, `long sleeves`, `frills`).
    Trim,
}

/// The longest head the tag ends with.
fn final_head(tag: &str) -> Option<(Slot, String)> {
    heads()
        .iter()
        .filter(|(h, _)| {
            tag == h || (tag.ends_with(h.as_str()) && tag[..tag.len() - h.len()].ends_with(' '))
        })
        .max_by_key(|(h, _)| h.len())
        .map(|(h, s)| {
            (
                *s,
                if *s == Slot::Whole {
                    family(h).to_string()
                } else {
                    h.clone()
                },
            )
        })
}

/// Zero-allocation whole-word/phrase boundary search for `needle` in space-separated `haystack`.
fn contains_word_phrase(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(needle) {
        let pos = start + rel;
        let left_ok = pos == 0 || bytes[pos - 1] == b' ';
        let end = pos + needle.len();
        let right_ok = end == bytes.len() || bytes[end] == b' ';
        if left_ok && right_ok {
            return true;
        }
        let step = haystack[pos..].chars().next().map_or(1, char::len_utf8);
        start = pos + step;
    }
    false
}

/// The longest head written anywhere in the tag as whole words (zero heap allocations).
pub fn any_head(tag: &str) -> Option<(Slot, String)> {
    heads()
        .iter()
        .filter(|(h, _)| contains_word_phrase(tag, h))
        .max_by_key(|(h, _)| h.len())
        .map(|(h, s)| {
            (
                *s,
                if *s == Slot::Whole {
                    family(h).to_string()
                } else {
                    h.clone()
                },
            )
        })
}

fn piece(tag: &str) -> Piece {
    let aliased = outfits::ALIAS.iter().any(|(from, _)| *from == tag);
    if outfits::skipped(tag) && !aliased {
        return match any_head(tag) {
            Some((slot, head)) => Piece::Ref(slot, head),
            // `clothes lift` is done to the clothes; `long sleeves` is a part of them
            None if tag.split(' ').any(|w| ACTS.contains(&w)) => Piece::Act,
            None => Piece::Trim,
        };
    }
    match final_head(outfits::alias(tag)) {
        Some((slot, head)) => Piece::Garment(slot, head),
        None if tag.split(' ').any(|w| ACTS.contains(&w)) => Piece::Act,
        None => Piece::Trim,
    }
}

/// The garment a tag elsewhere in the prompt acts on: `skirt lift` in the exposure slot.
pub fn acted_on(tag: &str) -> Option<(Slot, String)> {
    match piece(tag) {
        Piece::Ref(slot, head) => Some((slot, head)),
        _ => None,
    }
}

/// The slot carrying the trims: the main garment.
fn torso(slots: &[Slot]) -> Option<Slot> {
    [Slot::Whole, Slot::Top, Slot::Outer]
        .into_iter()
        .find(|s| slots.contains(s))
}

/// One slot's garments from one line, with that line's trims when it is the main garment.
#[derive(Debug, Clone)]
struct Fill {
    tags: Vec<PlacedTag>,
    heads: Vec<String>,
    ids: Vec<u32>,
}

/// The library's clothing, by slot.
pub struct Wardrobe {
    fills: Vec<Fill>,
    /// (slot, how many garments) → fills.
    by_count: HashMap<(Slot, usize), Vec<usize>>,
    /// (slot, head) → fills holding that garment.
    by_head: HashMap<(Slot, String), Vec<usize>>,
    /// Every line's garments, as a sorted key: the outfits the library has already written.
    known: HashSet<String>,
}

/// A clothing block cut into slots, in the order each slot first appears.
struct Cut<'a> {
    slots: Vec<(Slot, Vec<&'a PlacedTag>, Vec<String>)>,
    trims: Vec<&'a PlacedTag>,
    refs: Vec<(&'a PlacedTag, Slot, String)>,
}

fn cut(block: &[PlacedTag]) -> Cut<'_> {
    let mut c = Cut {
        slots: Vec::new(),
        trims: Vec::new(),
        refs: Vec::new(),
    };
    for t in block {
        match piece(&t.normalized) {
            Piece::Garment(slot, head) => match c.slots.iter_mut().find(|(s, _, _)| *s == slot) {
                Some((_, tags, heads)) => {
                    tags.push(t);
                    if !heads.contains(&head) {
                        heads.push(head);
                    }
                }
                None => c.slots.push((slot, vec![t], vec![head])),
            },
            Piece::Ref(slot, head) => c.refs.push((t, slot, head)),
            Piece::Trim => c.trims.push(t),
            Piece::Act => {}
        }
    }
    c
}

fn one_outfit(block: &[PlacedTag]) -> bool {
    let names: Vec<&str> = block.iter().map(|t| t.normalized.as_str()).collect();
    outfits::split(&names).len() <= 1
}

/// The garments of a clothing block as one key, for "has the library written this outfit".
pub fn outfit_key(block: &[PlacedTag]) -> Option<String> {
    let mut garments: Vec<&str> = block
        .iter()
        .filter(|t| matches!(piece(&t.normalized), Piece::Garment(..)))
        .map(|t| t.normalized.as_str())
        .collect();
    if garments.is_empty() {
        return None;
    }
    garments.sort_unstable();
    garments.dedup();
    Some(garments.join(","))
}

impl Wardrobe {
    /// Index the clothing blocks of every line.
    pub fn build<'a>(blocks: impl Iterator<Item = &'a [PlacedTag]>, cooc: &CoocIndex) -> Self {
        let mut w = Wardrobe {
            fills: Vec::new(),
            by_count: HashMap::new(),
            by_head: HashMap::new(),
            known: HashSet::new(),
        };
        let mut seen: HashSet<String> = HashSet::new();
        for block in blocks {
            if let Some(key) = outfit_key(block) {
                w.known.insert(key);
            }
            if !one_outfit(block) {
                continue;
            }
            let c = cut(block);
            let main = torso(&c.slots.iter().map(|(s, _, _)| *s).collect::<Vec<_>>());
            for (slot, tags, heads) in &c.slots {
                let mut fill: Vec<PlacedTag> = tags.iter().map(|t| (*t).clone()).collect();
                fill.extend(
                    c.refs
                        .iter()
                        .filter(|(_, s, h)| s == slot && heads.contains(h))
                        .map(|(t, _, _)| (*t).clone()),
                );
                if Some(*slot) == main {
                    fill.extend(c.trims.iter().map(|t| (*t).clone()));
                }
                let key = format!(
                    "{}|{}",
                    slot.id(),
                    fill.iter()
                        .map(|t| t.normalized.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                );
                if !seen.insert(key) {
                    continue;
                }
                let names: Vec<String> = fill.iter().map(|t| t.normalized.clone()).collect();
                let i = w.fills.len();
                w.fills.push(Fill {
                    ids: cooc.ids_of(&names),
                    tags: fill,
                    heads: heads.clone(),
                });
                w.by_count.entry((*slot, heads.len())).or_default().push(i);
                for h in heads {
                    w.by_head.entry((*slot, h.clone())).or_default().push(i);
                }
            }
        }
        w
    }

    pub fn is_known(&self, key: &str) -> bool {
        self.known.contains(key)
    }

    /// The template's outfit with every slot refilled from another line.
    pub fn dress(
        &self,
        template: &[PlacedTag],
        context: &[PlacedTag],
        cooc: &CoocIndex,
        rng: &mut Rng,
    ) -> Option<(Vec<PlacedTag>, Vec<Edit>)> {
        let c = cut(template);
        if c.slots.is_empty() || !one_outfit(template) {
            return None;
        }
        let mut needed: HashMap<Slot, Vec<String>> = HashMap::new();
        for (slot, head) in c
            .refs
            .iter()
            .map(|(_, s, h)| (*s, h.clone()))
            .chain(context.iter().filter_map(|t| acted_on(&t.normalized)))
        {
            let list = needed.entry(slot).or_default();
            if !list.contains(&head) {
                list.push(head);
            }
        }
        let main = torso(&c.slots.iter().map(|(s, _, _)| *s).collect::<Vec<_>>());
        let has = |s: Slot| c.slots.iter().any(|(x, _, _)| *x == s);
        let mut plan: Vec<(Slot, usize, Vec<String>)> = c
            .slots
            .iter()
            .map(|(slot, _, heads)| {
                (
                    *slot,
                    heads.len(),
                    needed.get(slot).cloned().unwrap_or_default(),
                )
            })
            .collect();
        for (slot, must) in &needed {
            let fits = match slot {
                Slot::Whole => false,
                Slot::Top | Slot::Bottom => !has(Slot::Whole),
                _ => true,
            };
            if !has(*slot) && fits {
                plan.push((*slot, must.len(), must.clone()));
            }
        }
        plan.sort_by_key(|(slot, _, _)| Some(*slot) != main);

        let mut chosen_ids: Vec<u32> = cooc.ids_of(
            &context
                .iter()
                .map(|t| t.normalized.clone())
                .collect::<Vec<_>>(),
        );
        let mut filled: HashMap<Slot, &Fill> = HashMap::new();
        for (slot, count, must) in &plan {
            let pool: &[usize] = match must.first() {
                Some(h) => self
                    .by_head
                    .get(&(*slot, h.clone()))
                    .map_or(&[], Vec::as_slice),
                None => self
                    .by_count
                    .get(&(*slot, *count))
                    .map_or(&[], Vec::as_slice),
            };
            let mut cands: Vec<usize> = Vec::new();
            for _ in 0..CANDIDATES.min(pool.len() * 2) {
                let f = pool[pick(rng, pool.len())];
                if must.iter().all(|h| self.fills[f].heads.contains(h)) && !cands.contains(&f) {
                    cands.push(f);
                }
            }
            if cands.is_empty() {
                continue;
            }
            let f = if rng.next_f64() < EXPLORE {
                cands[pick(rng, cands.len())]
            } else {
                let scores: Vec<f64> = cands
                    .iter()
                    .map(|&f| fit(cooc, &chosen_ids, &self.fills[f].ids))
                    .collect();
                cands[softmax(&scores, rng)]
            };
            chosen_ids.extend(&self.fills[f].ids);
            filled.insert(*slot, &self.fills[f]);
        }
        if filled.is_empty() {
            return None;
        }

        let mut out: Vec<PlacedTag> = Vec::new();
        let mut placed: HashSet<Slot> = HashSet::new();
        let main_kept = main.is_none_or(|m| !filled.contains_key(&m));
        for t in template {
            match piece(&t.normalized) {
                Piece::Garment(slot, _) => match filled.get(&slot) {
                    Some(fill) => {
                        if placed.insert(slot) {
                            out.extend(fill.tags.iter().cloned());
                        }
                    }
                    None => out.push(t.clone()),
                },
                Piece::Ref(..) | Piece::Act => out.push(t.clone()),
                Piece::Trim => {
                    if main_kept {
                        out.push(t.clone());
                    }
                }
            }
        }
        for (slot, _, _) in &plan {
            if let Some(fill) = filled.get(slot) {
                if placed.insert(*slot) {
                    out.extend(fill.tags.iter().cloned());
                }
            }
        }
        let mut seen = HashSet::new();
        out.retain(|t| seen.insert(t.normalized.clone()));

        let kept: HashSet<&str> = out.iter().map(|t| t.normalized.as_str()).collect();
        let was: HashSet<&str> = template.iter().map(|t| t.normalized.as_str()).collect();
        let slot_of = |t: &PlacedTag| match piece(&t.normalized) {
            Piece::Garment(s, _) | Piece::Ref(s, _) => s.id(),
            Piece::Trim | Piece::Act => "main garment",
        };
        let mut edits: Vec<Edit> = template
            .iter()
            .filter(|t| !kept.contains(t.normalized.as_str()))
            .map(|t| Edit {
                op: "drop",
                tag: t.tag.clone(),
                to: None,
                rule_id: "outfit",
                reason: format!("the {} slot was refilled", slot_of(t)),
            })
            .collect();
        edits.extend(
            out.iter()
                .filter(|t| !was.contains(t.normalized.as_str()))
                .map(|t| Edit {
                    op: "add",
                    tag: t.tag.clone(),
                    to: None,
                    rule_id: "outfit",
                    reason: format!("{} from another line's outfit", slot_of(t)),
                }),
        );
        Some((out, edits))
    }
}

fn fit(cooc: &CoocIndex, context: &[u32], cand: &[u32]) -> f64 {
    if context.is_empty() || cand.is_empty() {
        return 0.0;
    }
    let mut sum = 0.0;
    for &a in context {
        for &b in cand {
            if a != b {
                sum += if cooc.never_together(&[a, b], UNSEEN_MIN_DF) > 0 {
                    UNSEEN
                } else {
                    cooc.pmi(a, b)
                };
            }
        }
    }
    sum / (context.len() * cand.len()) as f64
}

fn softmax(scores: &[f64], rng: &mut Rng) -> usize {
    let max = scores.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let w: Vec<f64> = scores
        .iter()
        .map(|s| ((s - max) / TEMPERATURE).exp())
        .collect();
    let mut r = rng.next_f64() * w.iter().sum::<f64>();
    for (i, x) in w.iter().enumerate() {
        r -= x;
        if r <= 0.0 {
            return i;
        }
    }
    w.len() - 1
}

fn pick(rng: &mut Rng, len: usize) -> usize {
    ((rng.next_f64() * len as f64) as usize).min(len.saturating_sub(1))
}

#[cfg(test)]
mod tests {
    use super::super::decompose::decompose_line;
    use super::*;

    fn clothing(line: &str) -> Vec<PlacedTag> {
        decompose_line(line, None)
            .placed()
            .filter(|p| p.assignment.component == super::super::lexicon::Component::Clothing)
            .cloned()
            .collect()
    }

    fn rest(line: &str) -> Vec<PlacedTag> {
        decompose_line(line, None)
            .placed()
            .filter(|p| p.assignment.component != super::super::lexicon::Component::Clothing)
            .cloned()
            .collect()
    }

    fn library() -> Vec<String> {
        vec![
            "1girl, white shirt, collared shirt, sweater vest, pleated skirt, black thighhighs, classroom".into(),
            "1girl, hoodie, crop top, denim shorts, white socks, kneehighs, street".into(),
            "1girl, black dress, sleeveless, frills, high heels, night".into(),
            "1girl, blue shirt, jeans, sneakers, park".into(),
            "1girl, t-shirt, red skirt, loafers, shoes, school".into(),
            "1girl, bikini, dress, beach".into(),
            "1girl, jacket, open jacket, white shirt, black pants, city".into(),
            "1girl, maid, maid apron, black dress, white thighhighs, mansion".into(),
        ]
    }

    fn wardrobe(lines: &[String]) -> (Wardrobe, CoocIndex) {
        let cooc = CoocIndex::build(lines);
        let blocks: Vec<Vec<PlacedTag>> = lines.iter().map(|l| clothing(l)).collect();
        (
            Wardrobe::build(blocks.iter().map(Vec::as_slice), &cooc),
            cooc,
        )
    }

    fn slots(block: &[PlacedTag]) -> Vec<(Slot, usize)> {
        cut(block)
            .slots
            .iter()
            .map(|(s, _, h)| (*s, h.len()))
            .collect()
    }

    #[test]
    fn a_tag_is_a_garment_something_done_to_one_or_a_word_about_one() {
        assert_eq!(
            piece("white shirt"),
            Piece::Garment(Slot::Top, "shirt".into())
        );
        assert_eq!(
            piece("black jacket"),
            Piece::Garment(Slot::Outer, "jacket".into())
        );
        assert_eq!(
            piece("serafuku"),
            Piece::Garment(Slot::Whole, "school uniform".into())
        );
        assert_eq!(
            piece("bikini top"),
            Piece::Garment(Slot::Whole, "swimwear".into())
        );
        assert_eq!(
            piece("high heels"),
            Piece::Garment(Slot::Footwear, "heels".into())
        );
        assert_eq!(
            piece("maid apron"),
            Piece::Garment(Slot::Whole, "maid".into())
        );
        assert_eq!(
            piece("open jacket"),
            Piece::Ref(Slot::Outer, "jacket".into())
        );
        assert_eq!(
            piece("skirt lift"),
            Piece::Ref(Slot::Bottom, "skirt".into())
        );
        assert_eq!(piece("sleeveless"), Piece::Trim);
        assert_eq!(piece("long sleeves"), Piece::Trim);
        assert_eq!(piece("lifting another's clothes"), Piece::Act);
        assert_eq!(
            piece("pantyhose around one leg"),
            Piece::Ref(Slot::Legwear, "pantyhose".into())
        );
    }

    #[test]
    fn any_head_matches_exact_word_boundaries_without_partial_word_false_positives() {
        assert_eq!(any_head("skirt lift"), Some((Slot::Bottom, "skirt".into())));
        assert_eq!(
            any_head("miniskirt lift"),
            Some((Slot::Bottom, "miniskirt".into()))
        );
        assert_eq!(
            any_head("open jacket"),
            Some((Slot::Outer, "jacket".into()))
        );
        assert_eq!(any_head("skirts lift"), None);
        assert_eq!(any_head("jacketless"), None);
        assert_eq!(any_head("skirt-lift"), None);
    }

    #[test]
    fn the_template_keeps_its_slots_and_how_many_garments_each_holds() {
        let (w, cooc) = wardrobe(&library());
        let template = clothing(&library()[0]);
        for seed in 0..40 {
            let (out, _) = w
                .dress(&template, &[], &cooc, &mut Rng(seed))
                .expect("dressed");
            assert_eq!(
                slots(&out),
                slots(&template),
                "seed {seed}: {:?}",
                out.iter().map(|t| &t.tag).collect::<Vec<_>>()
            );
            assert!(one_outfit(&out));
        }
    }

    #[test]
    fn slots_come_from_different_lines_so_new_outfits_appear() {
        let (w, cooc) = wardrobe(&library());
        let template = clothing(&library()[3]);
        let mut new = 0;
        for seed in 0..60 {
            let (out, _) = w.dress(&template, &[], &cooc, &mut Rng(seed)).unwrap();
            if !w.is_known(&outfit_key(&out).unwrap()) {
                new += 1;
            }
        }
        assert!(new > 10, "only {new} of 60 outfits were new");
    }

    #[test]
    fn a_garment_something_acts_on_stays_that_kind_of_garment() {
        let (w, cooc) = wardrobe(&library());
        let template = clothing(&library()[0]);
        let context = decompose_line("skirt lift", None)
            .placed()
            .cloned()
            .collect::<Vec<_>>();
        for seed in 0..40 {
            let (out, _) = w.dress(&template, &context, &cooc, &mut Rng(seed)).unwrap();
            assert!(
                out.iter().any(|t| t.normalized.ends_with("skirt")),
                "seed {seed}: no skirt left to lift"
            );
        }
        let template = clothing(&library()[6]);
        let context = rest(&library()[6]);
        for seed in 0..40 {
            let (out, _) = w.dress(&template, &context, &cooc, &mut Rng(seed)).unwrap();
            assert!(out.iter().any(|t| t.normalized == "jacket"), "seed {seed}");
        }
    }

    #[test]
    fn what_the_prompt_acts_on_is_put_on_but_never_as_a_second_outfit() {
        let mut lines = library();
        lines.push("1girl, white bra, white panties, bedroom".into());
        let (w, cooc) = wardrobe(&lines);
        let template = clothing(&lines[3]);
        let context = decompose_line("panties aside, skirt lift, dress lift", None)
            .placed()
            .cloned()
            .collect::<Vec<_>>();
        for seed in 0..30 {
            let (out, _) = w.dress(&template, &context, &cooc, &mut Rng(seed)).unwrap();
            let names: Vec<&str> = out.iter().map(|t| t.normalized.as_str()).collect();
            assert!(
                names.iter().any(|t| t.ends_with("panties")),
                "seed {seed}: {names:?}"
            );
            assert!(
                names.iter().any(|t| t.ends_with("skirt")),
                "seed {seed}: the jeans should have become a skirt: {names:?}"
            );
            assert!(
                !names.iter().any(|t| t.ends_with("dress")),
                "seed {seed}: a dress beside separates: {names:?}"
            );
            assert!(one_outfit(&out));
        }
    }

    #[test]
    fn two_outfits_are_neither_a_template_nor_a_fill() {
        let (w, cooc) = wardrobe(&library());
        assert!(w
            .dress(&clothing("1girl, bikini, dress"), &[], &cooc, &mut Rng(1))
            .is_none());
        for f in &w.fills {
            assert!(
                !f.tags.iter().any(|t| t.normalized == "bikini"),
                "the bikini-and-dress line gave a fill"
            );
        }
    }

    #[test]
    fn the_main_garments_words_travel_with_it() {
        let (w, cooc) = wardrobe(&library());
        let dress = w
            .fills
            .iter()
            .find(|f| f.heads == ["dress"] && f.tags.iter().any(|t| t.normalized == "black dress"))
            .unwrap();
        assert!(dress.tags.iter().any(|t| t.normalized == "sleeveless"));
        let template = clothing("1girl, white dress, long sleeves");
        for seed in 0..20 {
            let (out, _) = w.dress(&template, &[], &cooc, &mut Rng(seed)).unwrap();
            if !out.iter().any(|t| t.normalized == "white dress") {
                assert!(
                    !out.iter().any(|t| t.normalized == "long sleeves"),
                    "seed {seed}"
                );
            }
        }
    }
}
