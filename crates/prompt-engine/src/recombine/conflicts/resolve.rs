//! Conflict rule evaluation and resolution engine.

use std::collections::HashSet;

use super::{catalog::CURATED, Act, Cond, ConflictRule, Edit, ResolveOptions};
use crate::recombine::decompose::{decompose_line, PlacedTag};
use crate::recombine::lexicon::Role;
use crate::recombine::outfits;
use crate::recombine::solo;
use crate::tagdict::TagDict;
use crate::workshop::facets;

pub(super) fn hue_count(tags: &[PlacedTag], head: &str) -> u8 {
    let mut hues: HashSet<&str> = HashSet::new();
    for tag in tags {
        if let Some((colour, h)) = facets::split_colour(&tag.normalized) {
            if h == head && facets::is_hue_word(colour) {
                hues.insert(colour);
            }
        }
    }
    hues.len().min(u8::MAX as usize) as u8
}

fn has_multicolour_marker(tags: &[PlacedTag], head: &str) -> bool {
    tags.iter().any(|t| {
        facets::split_colour(&t.normalized)
            .is_some_and(|(colour, h)| h == head && facets::is_multicolour_marker(colour))
    }) || (head == "eyes" && tags.iter().any(|t| t.normalized == "heterochromia"))
}

pub(super) fn holds(cond: &Cond, tags: &[PlacedTag]) -> bool {
    match cond {
        Cond::Tag(t) => tags.iter().any(|x| x.normalized == *t),
        Cond::AnyTag(list) => tags.iter().any(|x| list.contains(&x.normalized.as_str())),
        Cond::AnyHead(list) => tags.iter().any(|x| {
            let head = x.normalized.rsplit(' ').next().unwrap_or(&x.normalized);
            list.contains(&head)
        }),
        Cond::Marked { region, role } => tags
            .iter()
            .any(|x| x.assignment.region == *region && x.assignment.role == *role),
        Cond::Component(c) => tags.iter().any(|x| x.assignment.component == *c),
        Cond::HueCount { head, at_least } => hue_count(tags, head) >= *at_least,
        Cond::All(list) => list.iter().all(|c| holds(c, tags)),
        Cond::Any(list) => list.iter().any(|c| holds(c, tags)),
        Cond::Not(inner) => !holds(inner, tags),
        Cond::SomeoneElse => !someone_else(tags).is_empty(),
    }
}

fn someone_else(tags: &[PlacedTag]) -> Vec<String> {
    let names: std::collections::BTreeSet<String> =
        tags.iter().map(|t| t.normalized.clone()).collect();
    solo::others(&names)
        .into_iter()
        .map(str::to_string)
        .collect()
}

fn names_colour_of(tag: &str, head: &str) -> bool {
    if facets::split_colour(tag).is_some_and(|(_, h)| h == head) {
        return true;
    }
    let Some(modifier) = tag.strip_suffix(head).and_then(|m| m.strip_suffix(' ')) else {
        return false;
    };
    let words: Vec<&str> = modifier.split(' ').collect();
    let last_two = words.len() >= 2 && facets::is_colour_word(&words[words.len() - 2..].join(" "));
    last_two || words.last().is_some_and(|w| facets::is_colour_word(w))
}

pub(super) fn names_kind_of(tag: &str, key: &str) -> bool {
    if tag == key {
        return true;
    }
    let Some(front) = tag.strip_suffix(key).and_then(|m| m.strip_suffix(' ')) else {
        return false;
    };
    !front.is_empty() && !matches!(front.split(' ').next(), Some("no" | "without"))
}

fn coin(rule: &ConflictRule, tags: &[PlacedTag], sides: usize) -> usize {
    use std::hash::{Hash, Hasher};
    let mut names: Vec<&str> = tags.iter().map(|t| t.normalized.as_str()).collect();
    names.sort_unstable();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    rule.id.hash(&mut h);
    names.hash(&mut h);
    (h.finish() % sides.max(1) as u64) as usize
}

pub(super) fn victims(rule: &ConflictRule, tags: &[PlacedTag]) -> Vec<String> {
    let present = |list: &[&str]| -> Vec<String> {
        list.iter()
            .filter(|k| tags.iter().any(|t| t.normalized == **k))
            .map(|k| k.to_string())
            .collect()
    };
    match &rule.then {
        Act::PickOne(list) => {
            let here = present(list);
            if here.len() < 2 {
                return Vec::new();
            }
            let keep = coin(rule, tags, here.len());
            here.into_iter()
                .enumerate()
                .filter(|(i, _)| *i != keep)
                .map(|(_, t)| t)
                .collect()
        }
        Act::PickSide(a, b) => {
            let kinds = |list: &[&str]| -> Vec<String> {
                tags.iter()
                    .filter(|t| list.iter().any(|k| names_kind_of(&t.normalized, k)))
                    .map(|t| t.normalized.clone())
                    .collect()
            };
            let (here_a, here_b) = (kinds(a), kinds(b));
            if here_a.is_empty() || here_b.is_empty() {
                return Vec::new();
            }
            if coin(rule, tags, 2) == 0 {
                here_b
            } else {
                here_a
            }
        }
        Act::PickCluster { clusters, specific } => {
            let placed: Vec<(usize, &PlacedTag)> = tags
                .iter()
                .filter_map(|t| cluster_of(clusters, t).map(|c| (c, t)))
                .collect();
            let mut present: Vec<usize> = placed.iter().map(|(c, _)| *c).collect();
            present.sort_unstable();
            present.dedup();
            let Some(&first) = present.first() else {
                return Vec::new();
            };
            let chosen = if present.len() > 1 {
                present[coin(rule, tags, present.len())]
            } else {
                first
            };
            let mut out: Vec<String> = placed
                .iter()
                .filter(|(c, _)| *c != chosen)
                .map(|(_, t)| t.normalized.clone())
                .collect();
            if *specific {
                let rank = |t: &PlacedTag| {
                    clusters[chosen]
                        .iter()
                        .position(|k| names_kind_of(&t.normalized, k))
                        .unwrap_or(usize::MAX)
                };
                let inside: Vec<&PlacedTag> = placed
                    .iter()
                    .filter(|(c, _)| *c == chosen)
                    .map(|(_, t)| *t)
                    .collect();
                if let Some(best) = inside.iter().map(|t| rank(t)).min() {
                    out.extend(
                        inside
                            .iter()
                            .filter(|t| rank(t) != best)
                            .map(|t| t.normalized.clone()),
                    );
                }
            }
            out
        }
        Act::KeepOneOutfit => {
            let names: Vec<&str> = tags.iter().map(|t| t.normalized.as_str()).collect();
            let outfits = outfits::split(&names);
            if outfits.len() < 2 {
                return Vec::new();
            }
            let keep = coin(rule, tags, outfits.len());
            let kept: HashSet<&str> = outfits[keep].tags.iter().map(String::as_str).collect();
            let mut out: Vec<String> = Vec::new();
            for t in outfits
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != keep)
                .flat_map(|(_, o)| o.tags.iter())
            {
                if !kept.contains(t.as_str()) && !out.contains(t) {
                    out.push(t.clone());
                }
            }
            out
        }
        Act::DropRegionDetails(region) => tags
            .iter()
            .filter(|t| t.assignment.region == *region && t.assignment.role == Role::Detail)
            .map(|t| t.normalized.clone())
            .collect(),
        Act::DropTags(list) => tags
            .iter()
            .filter(|t| list.contains(&t.normalized.as_str()))
            .map(|t| t.normalized.clone())
            .collect(),
        Act::DropColoursOf(head) => tags
            .iter()
            .filter(|t| names_colour_of(&t.normalized, head))
            .map(|t| t.normalized.clone())
            .collect(),
        Act::KeepFirstOf(ordered) => {
            let present: Vec<&str> = ordered
                .iter()
                .copied()
                .filter(|k| tags.iter().any(|t| t.normalized == *k))
                .collect();
            present.into_iter().skip(1).map(str::to_string).collect()
        }
        Act::InsertAfter { .. } | Act::AddOneOf(_) => Vec::new(),
        Act::KeepHues { head, max } => {
            let allowance = if has_multicolour_marker(tags, head) {
                max + 1
            } else {
                *max
            };
            let mut seen: Vec<&str> = Vec::new();
            let mut drop = Vec::new();
            for tag in tags {
                let Some((colour, h)) = facets::split_colour(&tag.normalized) else {
                    continue;
                };
                if h != *head || !facets::is_hue_word(colour) {
                    continue;
                }
                if seen.contains(&colour) {
                    continue;
                }
                if seen.len() as u8 >= allowance {
                    drop.push(tag.normalized.clone());
                } else {
                    seen.push(colour);
                }
            }
            drop
        }
    }
}

fn active(rule: &ConflictRule, options: &ResolveOptions<'_>) -> bool {
    if options.disabled.contains(rule.id) {
        return false;
    }
    !rule.off_by_default || options.enabled_extra.contains(rule.id)
}

/// Apply every active rule until nothing more changes.
pub fn resolve(
    mut tags: Vec<PlacedTag>,
    options: &ResolveOptions<'_>,
) -> (Vec<PlacedTag>, Vec<Edit>) {
    let mut order: Vec<&ConflictRule> = CURATED
        .iter()
        .filter(|r| !r.then.adds() && active(r, options))
        .collect();
    order.sort_by_key(|r| r.kind);

    let mut edits = Vec::new();
    for _ in 0..3 {
        let before = tags.len();
        for rule in &order {
            if !holds(&rule.when, &tags) || rule.except.iter().any(|c| holds(c, &tags)) {
                continue;
            }
            let mut chosen = victims(rule, &tags);
            let mut spared = Vec::new();
            if options.pin_policy.spares_pins_of(rule)
                && chosen.iter().any(|v| options.pinned.contains(v))
            {
                spared = chosen
                    .iter()
                    .filter(|v| options.pinned.contains(*v))
                    .cloned()
                    .collect();
                chosen = spare_the_pinned(rule, &tags, chosen, options.pinned);
            }
            for victim in chosen {
                let pinned = options.pinned.contains(&victim);
                let Some(position) = tags.iter().position(|t| t.normalized == victim) else {
                    continue;
                };
                let removed = tags.remove(position);
                edits.push(Edit {
                    op: "drop",
                    tag: removed.tag,
                    to: None,
                    rule_id: rule.id,
                    reason: if pinned {
                        format!("{} (pinned, but an occluder outranks it)", rule.note)
                    } else if !spared.is_empty() {
                        format!(
                            "{} (dropped instead of the pinned {})",
                            rule.note,
                            spared.join(", ")
                        )
                    } else {
                        rule.note.to_string()
                    },
                });
            }
        }
        if tags.len() == before {
            break;
        }
    }
    (tags, edits)
}

/// Apply the rules that write a tag in: `solo` after `1girl`, a place for a scene with none.
pub fn supplement(
    mut tags: Vec<PlacedTag>,
    options: &ResolveOptions<'_>,
) -> (Vec<PlacedTag>, Vec<Edit>) {
    let mut edits = Vec::new();
    for rule in CURATED
        .iter()
        .filter(|r| r.then.adds() && active(r, options))
    {
        if !holds(&rule.when, &tags) || rule.except.iter().any(|c| holds(c, &tags)) {
            continue;
        }
        let present = |t: &str| tags.iter().any(|x| x.normalized == t);
        let (tag, at) = match &rule.then {
            Act::InsertAfter { tag, anchor } if !present(tag) => {
                let at = tags
                    .iter()
                    .position(|t| t.normalized == *anchor)
                    .map_or(tags.len(), |i| i + 1);
                (*tag, at)
            }
            Act::AddOneOf(list) if !list.iter().any(|t| present(t)) => {
                (list[coin(rule, &tags, list.len())], tags.len())
            }
            _ => continue,
        };
        let Some(placed) = decompose_line(tag, None).placed().next().cloned() else {
            continue;
        };
        tags.insert(at, placed);
        edits.push(Edit {
            op: "add",
            tag: tag.to_string(),
            to: None,
            rule_id: rule.id,
            reason: rule.note.to_string(),
        });
    }
    (tags, edits)
}

/// Convenience SSOT helper: decompose a prompt line, run `resolve` then `supplement`, and return
/// the surviving placed tags plus combined trace edits.
pub fn resolve_and_supplement_line(
    line: &str,
    dict: Option<&TagDict>,
    options: &ResolveOptions<'_>,
) -> (Vec<PlacedTag>, Vec<Edit>) {
    let tags: Vec<PlacedTag> = decompose_line(line, dict).placed().cloned().collect();
    let (kept, mut edits) = resolve(tags, options);
    let (out, added) = supplement(kept, options);
    edits.extend(added);
    (out, edits)
}

fn spare_the_pinned(
    rule: &ConflictRule,
    tags: &[PlacedTag],
    victims: Vec<String>,
    pinned: &HashSet<String>,
) -> Vec<String> {
    let free = |list: Vec<String>| -> Vec<String> {
        list.into_iter().filter(|t| !pinned.contains(t)).collect()
    };
    match &rule.then {
        Act::PickSide(a, b) => {
            let side = |list: &[&str]| -> Vec<String> {
                tags.iter()
                    .filter(|t| list.iter().any(|k| names_kind_of(&t.normalized, k)))
                    .map(|t| t.normalized.clone())
                    .collect()
            };
            let (here_a, here_b) = (side(a), side(b));
            let pins = |side: &[String]| side.iter().any(|t| pinned.contains(t));
            match (pins(&here_a), pins(&here_b)) {
                (true, false) => here_b,
                (false, true) => here_a,
                _ => Vec::new(),
            }
        }
        Act::PickOne(list) => {
            let here: Vec<String> = list
                .iter()
                .filter(|k| tags.iter().any(|t| t.normalized == **k))
                .map(|k| k.to_string())
                .collect();
            free(here)
        }
        Act::PickCluster { clusters, .. } => {
            let groups: Vec<Vec<String>> = (0..clusters.len())
                .map(|c| {
                    tags.iter()
                        .filter(|t| cluster_of(clusters, t) == Some(c))
                        .map(|t| t.normalized.clone())
                        .collect()
                })
                .collect();
            keep_the_pinned_group(&groups, victims, pinned)
        }
        Act::KeepOneOutfit => {
            let names: Vec<&str> = tags.iter().map(|t| t.normalized.as_str()).collect();
            let groups: Vec<Vec<String>> =
                outfits::split(&names).into_iter().map(|o| o.tags).collect();
            keep_the_pinned_group(&groups, victims, pinned)
        }
        _ => {
            let mut out = free(victims);
            for t in free(triggers(&rule.when, tags)) {
                if !out.contains(&t) {
                    out.push(t);
                }
            }
            out
        }
    }
}

fn keep_the_pinned_group(
    groups: &[Vec<String>],
    victims: Vec<String>,
    pinned: &HashSet<String>,
) -> Vec<String> {
    let holding: Vec<&Vec<String>> = groups
        .iter()
        .filter(|g| g.iter().any(|t| pinned.contains(t)))
        .collect();
    if let [kept] = holding.as_slice() {
        let mut out = Vec::new();
        for t in groups.iter().flatten() {
            if !kept.contains(t) && !pinned.contains(t) && !out.contains(t) {
                out.push(t.clone());
            }
        }
        out
    } else {
        victims
            .into_iter()
            .filter(|t| !pinned.contains(t))
            .collect()
    }
}

fn cluster_of(clusters: &[&[&str]], t: &PlacedTag) -> Option<usize> {
    clusters
        .iter()
        .position(|c| c.iter().any(|k| names_kind_of(&t.normalized, k)))
}

fn triggers(cond: &Cond, tags: &[PlacedTag]) -> Vec<String> {
    let pick = |f: &dyn Fn(&PlacedTag) -> bool| -> Vec<String> {
        tags.iter()
            .filter(|t| f(t))
            .map(|t| t.normalized.clone())
            .collect()
    };
    match cond {
        Cond::Tag(k) => pick(&|t| t.normalized == *k),
        Cond::AnyTag(list) => pick(&|t| list.contains(&t.normalized.as_str())),
        Cond::AnyHead(list) => pick(&|t| {
            let head = t.normalized.rsplit(' ').next().unwrap_or(&t.normalized);
            list.contains(&head)
        }),
        Cond::Marked { region, role } => {
            pick(&|t| t.assignment.region == *region && t.assignment.role == *role)
        }
        Cond::Component(_) | Cond::Not(_) => Vec::new(),
        Cond::SomeoneElse => someone_else(tags),
        Cond::HueCount { head, .. } => pick(&|t| names_colour_of(&t.normalized, head)),
        Cond::All(list) | Cond::Any(list) => {
            let mut out = Vec::new();
            for c in list.iter().filter(|c| holds(c, tags)) {
                for t in triggers(c, tags) {
                    if !out.contains(&t) {
                        out.push(t);
                    }
                }
            }
            out
        }
    }
}
