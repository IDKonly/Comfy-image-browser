//! A prompt's clothing, split into the outfits it describes.
//!
//! One figure wears one outfit at a time: a whole garment (a dress, a swimsuit, a leotard), a set
//! of separates (tops with bottoms), or a named ensemble that is a whole outfit in itself (a maid
//! outfit, a school uniform, a playboy bunny). Two of them in one prompt — `bikini, playboy bunny`,
//! `dress, white dress, shirt, grey skirt` — cannot both be worn, and the model answers by drawing
//! one figure per outfit: on the modifier round's pool a prompt of two or more outfits failed 25.7%
//! against 11.6% for one (OR 3.5 observed, 3.3 where the clothing had been swapped in at random).
//!
//! The rules, the same as the screen's `outfits.py` this was ported from:
//! - `dress` and `white dress` are one dress; `white dress` and `blue dress` are two.
//! - An ensemble (a uniform, a maid outfit, pajamas, a kimono) takes the pieces it is made of —
//!   `serafuku` and its skirt are one outfit — unless a piece comes twice in different colours.
//! - Tops go with the bottoms (with every set of bottoms, when the bottoms are two outfits), and
//!   otherwise layer over the whole garment. A tag can therefore sit in two outfits.
//! - Legwear and footwear are not outfits.

use crate::workshop::facets;

/// One outfit and the tags that describe it, in prompt order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outfit {
    pub kind: String,
    pub tags: Vec<String>,
}

/// Shared SSOT colour vocabulary from [`facets::COLOURS`] (50+ entries).
pub use crate::workshop::facets::COLOURS;

/// Ensembles made of pieces: the pieces are the outfit, not a second one.
const COMPOSITE: &[&str] = &[
    "school uniform",
    "uniform",
    "maid",
    "sleepwear",
    "suit",
    "tracksuit",
    "kimono",
];
/// An ensemble that takes a whole garment it is made of.
const ABSORBS: &[(&str, &str)] = &[("maid", "dress"), ("school uniform", "dress")];
/// Head noun → the whole-outfit family it belongs to.
pub(super) const FAMILY: &[(&str, &str)] = &[
    ("bikini", "swimwear"),
    ("swimsuit", "swimwear"),
    ("wetsuit", "swimwear"),
    ("swimwear", "swimwear"),
    ("dress", "dress"),
    ("gown", "dress"),
    ("sundress", "dress"),
    ("qipao", "dress"),
    ("cheongsam", "dress"),
    ("nightgown", "sleepwear"),
    ("pajamas", "sleepwear"),
    ("negligee", "sleepwear"),
    ("babydoll", "sleepwear"),
    ("kimono", "kimono"),
    ("yukata", "kimono"),
    ("furisode", "kimono"),
    ("hanfu", "hanfu"),
    ("serafuku", "school uniform"),
    ("school uniform", "school uniform"),
    ("uniform", "uniform"),
    ("maid", "maid"),
    ("maid apron", "maid"),
    ("leotard", "leotard"),
    ("playboy bunny", "leotard"),
    ("reverse bunnysuit", "leotard"),
    ("bodysuit", "bodysuit"),
    ("plugsuit", "bodysuit"),
    ("bodystocking", "bodystocking"),
    ("armor", "armor"),
    ("robe", "robe"),
    ("jumpsuit", "jumpsuit"),
    ("overalls", "overalls"),
    ("tracksuit", "tracksuit"),
    ("track suit", "tracksuit"),
    ("suit", "suit"),
    ("habit", "nun"),
];
pub(super) const TOPS: &[&str] = &[
    "shirt",
    "blouse",
    "sweater",
    "hoodie",
    "jacket",
    "coat",
    "blazer",
    "cardigan",
    "tank top",
    "crop top",
    "camisole",
    "t-shirt",
    "tube top",
    "vest",
    "bustier",
    "corset",
    "parka",
    "windbreaker",
    "top",
];
pub(super) const BOTTOMS: &[&str] = &[
    "skirt",
    "miniskirt",
    "pants",
    "shorts",
    "jeans",
    "trousers",
    "hakama",
];
/// Words that make a garment tag describe something done to it, or a part of it, not a garment worn.
const SKIP_WORDS: &[&str] = &[
    "under",
    "unworn",
    "removed",
    "adjusting",
    "lift",
    "lifted",
    "pull",
    "pulled",
    "aside",
    "grab",
    "tug",
    "around",
    "holding",
    "no",
    "without",
    "tied",
    "print",
    "trim",
    "trimmed",
    "cutout",
    "strap",
    "straps",
    "bow",
    "frill",
    "frills",
    "collar",
    "sleeve",
    "sleeves",
    "pocket",
    "button",
    "buttons",
    "zipper",
    "hem",
    "belt",
    "ribbon",
    "flower",
    "tie",
    "removing",
    "open",
    "unbuttoned",
    "undone",
];
const SKIP_PHRASES: &[&str] = &["in mouth", "on head"];
pub(super) const NOT_A_GARMENT: &[&str] = &[
    "bikini top only",
    "dress shirt",
    "shirt dress",
    "sweater dress",
    "suit jacket",
    "bikini armor",
];
pub(super) const ALIAS: &[(&str, &str)] = &[
    ("bikini top", "bikini"),
    ("bikini bottom", "bikini"),
    ("bikini top only", "bikini"),
    ("dress shirt", "shirt"),
    ("shirt dress", "dress"),
    ("sweater dress", "dress"),
    ("suit jacket", "jacket"),
    ("bikini armor", "armor"),
    ("high heels", "heels"),
    ("miniskirt", "skirt"),
    ("jeans", "pants"),
    ("torn jeans", "pants"),
    ("sailor dress", "dress"),
    ("china dress", "dress"),
    ("wedding dress", "dress"),
    ("one-piece swimsuit", "swimsuit"),
    ("school swimsuit", "swimsuit"),
    ("competition swimsuit", "swimsuit"),
    ("highleg swimsuit", "swimsuit"),
    ("highleg leotard", "leotard"),
];

pub(super) fn alias(tag: &str) -> &str {
    ALIAS
        .iter()
        .find(|(from, _)| *from == tag)
        .map_or(tag, |(_, to)| to)
}

/// The longest head in `heads` the tag ends with (or is).
pub(super) fn head_of<'a>(tag: &str, heads: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    heads
        .filter(|h| tag == *h || (tag.ends_with(h) && tag[..tag.len() - h.len()].ends_with(' ')))
        .max_by_key(|h| h.len())
}

/// Leading colour modifier of a garment tag using [`facets::COLOURS`].
pub fn colour_of(tag: &str) -> Option<String> {
    let words: Vec<&str> = tag.split(' ').collect();
    (1..=2).rev().find_map(|n| {
        (words.len() > n)
            .then(|| words[..n].join(" "))
            .filter(|w| facets::is_colour_word(w))
    })
}

pub(super) fn skipped(tag: &str) -> bool {
    tag.split(' ').any(|w| SKIP_WORDS.contains(&w)) || SKIP_PHRASES.iter().any(|p| tag.contains(p))
}

/// The outfits among `tags` (normalized), in the order they first appear.
pub fn split(tags: &[&str]) -> Vec<Outfit> {
    let mut wholes: Vec<(String, Vec<String>)> = Vec::new();
    let (mut tops, mut bottoms) = (Vec::new(), Vec::new());
    for &t in tags {
        if skipped(t) && ALIAS.iter().all(|(from, _)| *from != t) {
            continue;
        }
        let a = alias(t);
        if let Some(h) = head_of(a, FAMILY.iter().map(|(h, _)| *h)) {
            if a == h || !NOT_A_GARMENT.contains(&a) {
                let family = FAMILY
                    .iter()
                    .find(|(head, _)| *head == h)
                    .map(|(_, f)| *f)
                    .unwrap_or(h);
                match wholes.iter_mut().find(|(f, _)| f == family) {
                    Some((_, ts)) => ts.push(t.to_string()),
                    None => wholes.push((family.to_string(), vec![t.to_string()])),
                }
                continue;
            }
        }
        if head_of(a, BOTTOMS.iter().copied()).is_some() {
            bottoms.push(t.to_string());
        } else if head_of(a, TOPS.iter().copied()).is_some() {
            tops.push(t.to_string());
        }
    }
    // an ensemble takes the dress it is made of, unless that dress comes in two colours
    for (ensemble, piece) in ABSORBS {
        let has_ensemble = wholes.iter().any(|(f, _)| f == ensemble);
        let piece_at = wholes.iter().position(|(f, _)| f == piece);
        if let (true, Some(i)) = (has_ensemble, piece_at) {
            let colours: std::collections::HashSet<String> =
                wholes[i].1.iter().filter_map(|t| colour_of(t)).collect();
            if colours.len() <= 1 {
                let (_, moved) = wholes.remove(i);
                if let Some((_, ts)) = wholes.iter_mut().find(|(f, _)| f == ensemble) {
                    ts.extend(moved);
                }
            }
        }
    }
    let composite = wholes
        .iter()
        .map(|(f, _)| f.clone())
        .find(|f| COMPOSITE.contains(&f.as_str()));
    let mut outfits: Vec<Outfit> = Vec::new();
    for (family, ts) in wholes {
        let mut by_colour: Vec<(String, Vec<String>)> = Vec::new();
        for t in &ts {
            if let Some(c) = colour_of(t) {
                match by_colour.iter_mut().find(|(k, _)| *k == c) {
                    Some((_, v)) => v.push(t.clone()),
                    None => by_colour.push((c, vec![t.clone()])),
                }
            }
        }
        if by_colour.len() <= 1 {
            outfits.push(Outfit {
                kind: family,
                tags: ts,
            });
        } else {
            let plain: Vec<String> = ts
                .iter()
                .filter(|t| colour_of(t).is_none())
                .cloned()
                .collect();
            for (i, (_, group)) in by_colour.into_iter().enumerate() {
                let tags = if i == 0 {
                    plain.iter().cloned().chain(group).collect()
                } else {
                    group
                };
                outfits.push(Outfit {
                    kind: family.clone(),
                    tags,
                });
            }
        }
    }
    if !bottoms.is_empty() {
        type ColourTagGroup = (Option<String>, Vec<String>);
        let mut kinds: Vec<(&str, Vec<ColourTagGroup>)> = Vec::new();
        for t in &bottoms {
            let head = head_of(alias(t), BOTTOMS.iter().copied()).unwrap_or("");
            let colour = colour_of(t);
            let entry = match kinds.iter_mut().find(|(h, _)| *h == head) {
                Some(e) => e,
                None => {
                    kinds.push((head, Vec::new()));
                    kinds.last_mut().unwrap()
                }
            };
            match entry.1.iter_mut().find(|(c, _)| *c == colour) {
                Some((_, v)) => v.push(t.clone()),
                None => entry.1.push((colour, vec![t.clone()])),
            }
        }
        let mut sets: Vec<Vec<String>> = Vec::new();
        for (_, colours) in kinds {
            let plain: Vec<String> = colours
                .iter()
                .filter(|(c, _)| c.is_none())
                .flat_map(|(_, v)| v.clone())
                .collect();
            let coloured: Vec<Vec<String>> = colours
                .into_iter()
                .filter(|(c, _)| c.is_some())
                .map(|(_, v)| v)
                .collect();
            if coloured.len() <= 1 {
                sets.push(
                    plain
                        .into_iter()
                        .chain(coloured.into_iter().flatten())
                        .collect(),
                );
            } else {
                for (i, group) in coloured.into_iter().enumerate() {
                    sets.push(if i == 0 {
                        plain.iter().cloned().chain(group).collect()
                    } else {
                        group
                    });
                }
            }
        }
        let sets: Vec<Vec<String>> = sets
            .into_iter()
            .map(|s| tops.iter().cloned().chain(s).collect())
            .collect();
        match (&composite, sets.len()) {
            (Some(c), 1) => {
                if let Some(o) = outfits.iter_mut().find(|o| &o.kind == c) {
                    o.tags.extend(sets.into_iter().flatten());
                }
            }
            _ => outfits.extend(sets.into_iter().map(|tags| Outfit {
                kind: "separates".to_string(),
                tags,
            })),
        }
    } else if !tops.is_empty() {
        let layered = composite
            .as_ref()
            .and_then(|c| outfits.iter().position(|o| &o.kind == c))
            .or(if outfits.is_empty() { None } else { Some(0) });
        match layered {
            Some(i) => outfits[i].tags.extend(tops),
            None => outfits.push(Outfit {
                kind: "separates".to_string(),
                tags: tops,
            }),
        }
    }
    outfits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(line: &str) -> Vec<(String, Vec<String>)> {
        let tags: Vec<&str> = line.split(", ").collect();
        split(&tags).into_iter().map(|o| (o.kind, o.tags)).collect()
    }

    #[test]
    fn the_users_example_is_a_swimsuit_a_dress_and_a_shirt_with_a_skirt() {
        let o = kinds("1girl, bikini, dress, grey skirt, shirt, swimsuit, white dress, hair ribbon, bare shoulders, full body");
        assert_eq!(o.len(), 3, "{o:?}");
        assert_eq!(
            o[0],
            ("swimwear".into(), vec!["bikini".into(), "swimsuit".into()])
        );
        assert_eq!(
            o[1],
            ("dress".into(), vec!["dress".into(), "white dress".into()])
        );
        assert_eq!(
            o[2],
            (
                "separates".into(),
                vec!["shirt".into(), "grey skirt".into()]
            )
        );
    }

    #[test]
    fn a_bikini_and_a_bunny_suit_are_two_outfits_and_a_uniform_is_one() {
        assert_eq!(kinds("bikini, playboy bunny, leotard").len(), 2);
        let o = kinds("serafuku, school uniform, pleated skirt, white shirt");
        assert_eq!(o.len(), 1, "{o:?}");
        let o = kinds("maid, maid apron, black dress, frills");
        assert_eq!(o.len(), 1, "{o:?}");
        assert_eq!(kinds("white dress, blue dress").len(), 2);
        assert_eq!(kinds("skirt, skirt lift, shirt, open jacket").len(), 1);
    }

    #[test]
    fn full_facets_colour_vocabulary_classifies_crimson_and_compound_colours() {
        assert_eq!(colour_of("crimson dress"), Some("crimson".to_string()));
        assert_eq!(colour_of("scarlet ribbon"), Some("scarlet".to_string()));
        assert_eq!(
            colour_of("light blue dress"),
            Some("light blue".to_string())
        );
        assert_eq!(colour_of("dark grey skirt"), Some("dark grey".to_string()));
        // Differently coloured crimson vs ivory dresses split into two outfits.
        assert_eq!(kinds("crimson dress, ivory dress").len(), 2);
        assert_eq!(kinds("reverse bunnysuit, leotard").len(), 1);
    }
}
