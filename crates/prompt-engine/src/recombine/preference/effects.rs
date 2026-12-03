//! Tag/rule screening, baseline conflict caching, trial generation, and trial measurement.

use std::collections::{BTreeSet, HashMap, HashSet};

#[cfg(test)]
use super::corpus::write_scene;
use super::corpus::{cell_text, fnv, scenes, Observation};
use super::strata::{control_fdr, effect, Effect, Ledger, Strat};
use super::{
    Arm, Cell, Cross, Factor, Trial, CANDIDATES, COLUMNS, MAX_FACTORS, MAX_SCENE, MIN_BLOCKS,
    MIN_CELL, MIN_SPREAD, MIN_SUPPORT, PROBE, SPAN,
};
use crate::recombine::avoid::Avoided;
use crate::recombine::conflicts::{self, ResolveOptions};
use crate::recombine::decompose::{decompose, PlacedTag};
use crate::tagdict::TagDict;
use crate::workshop::utils::Rng;

/// Precomputed baseline `decompose` + `conflicts::resolve` verdict for one unique prompt.
#[derive(Debug, Clone)]
pub struct BaselineEntry {
    pub before: Vec<String>,
    pub after: Vec<String>,
    pub fired: HashSet<&'static str>,
    pub rule_victims: Vec<(&'static str, String)>,
}

impl BaselineEntry {
    pub fn first_victim(&self, rule_id: &str) -> Option<&str> {
        self.rule_victims
            .iter()
            .find(|(id, _)| *id == rule_id)
            .map(|(_, v)| v.as_str())
    }
}

/// Cached baseline `conflicts::resolve` outputs shared across `rule_effects`, `rule_trial`,
/// and `rule_pair` so each unique prompt in a [`Ledger`] is resolved only once.
#[derive(Debug, Clone)]
pub struct BaselineCache {
    unique: Vec<BaselineEntry>,
    obs_to_unique: Vec<usize>,
}

impl BaselineCache {
    pub fn build(ledger: &Ledger, dict: Option<&TagDict>) -> Self {
        use rayon::prelude::*;

        let mut prompt_index: HashMap<&BTreeSet<String>, usize> = HashMap::new();
        let mut unique_prompts: Vec<&BTreeSet<String>> = Vec::new();
        let mut obs_to_unique = Vec::with_capacity(ledger.observations.len());

        for o in &ledger.observations {
            let idx = *prompt_index.entry(&o.tags).or_insert_with(|| {
                let next = unique_prompts.len();
                unique_prompts.push(&o.tags);
                next
            });
            obs_to_unique.push(idx);
        }

        let every: HashSet<String> = conflicts::catalog()
            .iter()
            .map(|r| r.id.to_string())
            .collect();
        let options = ResolveOptions {
            enabled_extra: &every,
            ..Default::default()
        };

        let unique: Vec<BaselineEntry> = unique_prompts
            .par_iter()
            .map(|tag_set| {
                let tags: Vec<String> = tag_set.iter().cloned().collect();
                let placed: Vec<PlacedTag> = decompose(&tags, dict).placed().cloned().collect();
                let before: Vec<String> = placed.iter().map(|t| t.normalized.clone()).collect();
                let (resolved, edits) = conflicts::resolve(placed.clone(), &options);
                let after: Vec<String> = resolved.iter().map(|t| t.normalized.clone()).collect();
                let fired: HashSet<&'static str> = edits.iter().map(|e| e.rule_id).collect();
                let mut rule_victims: Vec<(&'static str, String)> = Vec::new();
                for edit in &edits {
                    if !rule_victims.iter().any(|(id, _)| *id == edit.rule_id) {
                        if let Some(victim) = placed.iter().find(|t| t.tag == edit.tag) {
                            rule_victims.push((edit.rule_id, victim.normalized.clone()));
                        }
                    }
                }
                BaselineEntry {
                    before,
                    after,
                    fired,
                    rule_victims,
                }
            })
            .collect();

        Self {
            unique,
            obs_to_unique,
        }
    }

    pub fn unique_prompt_count(&self) -> usize {
        self.unique.len()
    }

    pub fn entry(&self, obs_index: usize) -> &BaselineEntry {
        &self.unique[self.obs_to_unique[obs_index]]
    }
}

/// Every tag the ledger can say something about, ranked by how much it moves the keep rate.
pub fn tag_effects(ledger: &Ledger) -> Vec<Effect> {
    let total = ledger.len();
    let mut carriers: HashMap<&str, usize> = HashMap::new();
    for o in &ledger.observations {
        for tag in &o.tags {
            if !o.character.contains(tag) {
                *carriers.entry(tag.as_str()).or_default() += 1;
            }
        }
    }

    let mut names: Vec<&str> = carriers
        .iter()
        .filter(|(_, &n)| n >= MIN_SUPPORT && n + MIN_SUPPORT <= total)
        .map(|(&t, _)| t)
        .collect();
    names.sort_unstable();

    let mut holders: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, o) in ledger.observations.iter().enumerate() {
        for tag in &o.tags {
            if let Some(list) = holders.get_mut(tag.as_str()) {
                list.push(i);
            } else if names.binary_search(&tag.as_str()).is_ok() {
                holders.insert(tag.as_str(), vec![i]);
            }
        }
    }

    let mut with: HashMap<&str, Vec<(usize, usize)>> = names
        .iter()
        .map(|&t| (t, vec![(0, 0); ledger.strata()]))
        .collect();
    for (o, &s) in ledger.observations.iter().zip(ledger.strata_slice()) {
        for tag in &o.tags {
            if let Some(cells) = with.get_mut(tag.as_str()) {
                cells[s].0 += 1;
                cells[s].1 += o.kept();
            }
        }
    }

    use rayon::prelude::*;
    let mut out: Vec<Effect> = names
        .par_iter()
        .filter_map(|tag| {
            let cells: Vec<Strat> = with[tag]
                .iter()
                .zip(ledger.totals())
                .map(|(&(n1, k1), &(n, k))| (n1, k1, n - n1, k - k1))
                .collect();
            effect(tag.to_string(), &cells, carriers[tag], total)
        })
        .collect();
    control_fdr(&mut out);

    let mut by_delta: Vec<usize> = (0..out.len()).collect();
    by_delta.sort_by(|&a, &b| out[a].delta.total_cmp(&out[b].delta));
    let mut wanted = vec![false; out.len()];
    for &i in by_delta
        .iter()
        .take(60)
        .chain(by_delta.iter().rev().take(30))
    {
        wanted[i] = true;
    }
    out.par_iter_mut().enumerate().for_each(|(i, e)| {
        if wanted[i] || e.q < 0.25 {
            e.travels_with = travelling_with(ledger, &e.label, &holders);
        }
    });
    out
}

fn travelling_with(ledger: &Ledger, tag: &str, holders: &HashMap<&str, Vec<usize>>) -> Vec<String> {
    let Some(mine) = holders.get(tag) else {
        return Vec::new();
    };
    let floor = (mine.len() * 4) / 5;
    let mut together: HashMap<&str, usize> = HashMap::new();
    for &i in mine {
        for other in &ledger.observations[i].tags {
            if other != tag && !ledger.observations[i].character.contains(other) {
                *together.entry(other.as_str()).or_default() += 1;
            }
        }
    }
    let mut close: Vec<(usize, &str)> = together
        .into_iter()
        .filter(|&(other, n)| {
            n >= floor.max(MIN_CELL)
                && holders
                    .get(other)
                    .is_some_and(|all| all.len() <= mine.len() * 2)
        })
        .map(|(t, n)| (n, t))
        .collect();
    close.sort_unstable_by(|a, b| b.cmp(a));
    close.truncate(4);
    close.into_iter().map(|(_, t)| t.to_string()).collect()
}

/// Evaluate conflict rule firing effects using a precomputed [`BaselineCache`].
pub fn rule_effects_with_cache(ledger: &Ledger, cache: &BaselineCache) -> Vec<Effect> {
    let total = ledger.len();
    let mut out = Vec::new();
    for rule in conflicts::catalog() {
        let mut carriers = 0usize;
        let mut with = vec![(0usize, 0usize); ledger.strata()];
        for (i, (o, &s)) in ledger
            .observations
            .iter()
            .zip(ledger.strata_slice())
            .enumerate()
        {
            if cache.entry(i).fired.contains(rule.id) {
                carriers += 1;
                with[s].0 += 1;
                with[s].1 += o.kept();
            }
        }
        if carriers < MIN_SUPPORT {
            continue;
        }
        let cells: Vec<Strat> = with
            .iter()
            .zip(ledger.totals())
            .map(|(&(n1, k1), &(n, k))| (n1, k1, n - n1, k - k1))
            .collect();
        if let Some(e) = effect(rule.id.to_string(), &cells, carriers, total) {
            out.push(e);
        }
    }
    control_fdr(&mut out);
    out
}

/// The same question asked of each conflict rule, using the ledger's cached baseline.
pub fn rule_effects(ledger: &Ledger, dict: Option<&TagDict>) -> Vec<Effect> {
    let cache = ledger.baseline_cache(dict);
    rule_effects_with_cache(ledger, &cache)
}

/// A tag pair over all four presence combinations.
#[cfg(test)]
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Interaction {
    pub a: String,
    pub b: String,
    pub cells: [(usize, usize); 4],
    pub delta: f64,
    pub se: f64,
    pub low: f64,
    pub high: f64,
    pub strata: usize,
}

#[cfg(test)]
pub fn interaction(ledger: &Ledger, a: &str, b: &str) -> Option<Interaction> {
    let mut cells = vec![[(0usize, 0usize); 4]; ledger.strata()];
    for (o, &s) in ledger.observations.iter().zip(ledger.strata_slice()) {
        let slot = usize::from(o.tags.contains(a)) + 2 * usize::from(o.tags.contains(b));
        cells[s][slot].0 += 1;
        cells[s][slot].1 += o.kept();
    }

    let (mut num, mut den) = (0.0, 0.0);
    let mut totals = [(0usize, 0usize); 4];
    let mut used = 0;
    for stratum in &cells {
        if stratum.iter().any(|&(n, _)| n < MIN_CELL) {
            continue;
        }
        let keeps: usize = stratum.iter().map(|&(_, k)| k).sum();
        let rows: usize = stratum.iter().map(|&(n, _)| n).sum();
        if keeps == 0 || keeps == rows {
            continue;
        }
        let rate = |i: usize| stratum[i].1 as f64 / stratum[i].0 as f64;
        let smooth = |i: usize| (stratum[i].1 + 1) as f64 / (stratum[i].0 + 2) as f64;
        let var: f64 = (0..4)
            .map(|i| {
                let p = smooth(i);
                p * (1.0 - p) / stratum[i].0 as f64
            })
            .sum();
        if var <= 0.0 {
            continue;
        }
        let d = (rate(3) - rate(1)) - (rate(2) - rate(0));
        num += d / var;
        den += 1.0 / var;
        for i in 0..4 {
            totals[i].0 += stratum[i].0;
            totals[i].1 += stratum[i].1;
        }
        used += 1;
    }
    if used == 0 {
        return None;
    }
    let delta = num / den;
    let se = (1.0 / den).sqrt();
    Some(Interaction {
        a: a.to_string(),
        b: b.to_string(),
        cells: totals,
        delta,
        se,
        low: delta - 1.96 * se,
        high: delta + 1.96 * se,
        strata: used,
    })
}

/// Cells that test one pair: four per base scene.
#[doc(hidden)]
pub fn pair_trial(ledger: &Ledger, a: &str, b: &str, blocks: usize) -> Vec<Cell> {
    let unit = format!("{a} \u{d7} {b}");
    let mut cells = Vec::new();
    for (i, (_, scene)) in scenes(ledger, &[a, b], usize::MAX, blocks, &Avoided::default())
        .into_iter()
        .enumerate()
    {
        let block = format!("{a}|{b}|{i:03}");
        for (arm, add) in [
            (Arm::Neither, Vec::new()),
            (Arm::OnlyA, vec![a]),
            (Arm::OnlyB, vec![b]),
            (Arm::Both, vec![a, b]),
        ] {
            let (text, key) = cell_text(scene, &add);
            cells.push(Cell {
                id: format!("{block}#{}", cells.len()),
                unit: unit.clone(),
                block: block.clone(),
                arm,
                text,
                key,
                factors: Vec::new(),
            });
        }
    }
    cells
}

/// Cells that test one rule: the prompts in the ledger it fires on, as they are and resolved.
#[cfg(test)]
pub fn rule_trial(
    ledger: &Ledger,
    rule_id: &str,
    blocks: usize,
    dict: Option<&TagDict>,
) -> Vec<Cell> {
    let cache = ledger.baseline_cache(dict);
    let mut cells = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (idx, scene) in scenes(ledger, &[], usize::MAX, usize::MAX, &Avoided::default()) {
        if cells.len() >= blocks * 2 {
            break;
        }
        let entry = cache.entry(idx);
        if !entry.fired.contains(rule_id) || entry.fired.iter().any(|&id| id != rule_id) {
            continue;
        }
        if entry.after.len() == entry.before.len() || !seen.insert(entry.before.join(",")) {
            continue;
        }
        let block = format!("{rule_id}|{:03}", cells.len() / 2);
        let (conflict_text, conflict_key) = write_scene(
            scene,
            &entry.before.iter().map(String::as_str).collect(),
            &[],
        );
        let (resolved_text, resolved_key) = write_scene(
            scene,
            &entry.after.iter().map(String::as_str).collect(),
            &[],
        );
        cells.push(Cell {
            id: format!("{block}#0"),
            unit: rule_id.to_string(),
            block: block.clone(),
            arm: Arm::Conflict,
            text: conflict_text,
            key: conflict_key,
            factors: Vec::new(),
        });
        cells.push(Cell {
            id: format!("{block}#1"),
            unit: rule_id.to_string(),
            block,
            arm: Arm::Resolved,
            text: resolved_text,
            key: resolved_key,
            factors: Vec::new(),
        });
    }
    cells
}

fn hadamard(row: usize, col: usize) -> bool {
    (row & col).count_ones().is_multiple_of(2)
}

fn column(factor: usize) -> usize {
    COLUMNS[factor]
}

fn common_candidates(ledger: &Ledger) -> Vec<(&str, usize)> {
    let mut common: HashMap<&str, usize> = HashMap::new();
    for o in &ledger.observations {
        for tag in &o.tags {
            if !o.character.contains(tag) {
                *common.entry(tag.as_str()).or_default() += 1;
            }
        }
    }
    let mut candidates: Vec<(&str, usize)> = common.into_iter().collect();
    candidates.sort_by_key(|&(tag, n)| (std::cmp::Reverse(n), tag));
    candidates.truncate(CANDIDATES + 1);
    candidates
}

fn rule_pair_cached(
    ledger: &Ledger,
    cache: &BaselineCache,
    candidates: &[(&str, usize)],
    pair_cache: &mut HashMap<(String, String), HashSet<&'static str>>,
    options: &ResolveOptions<'_>,
    rule_id: &str,
    dict: Option<&TagDict>,
) -> Option<Cross> {
    let mut victims: HashMap<&str, usize> = HashMap::new();
    let mut probed = 0;
    for (i, o) in ledger.observations.iter().enumerate() {
        if probed >= PROBE {
            break;
        }
        let Some(victim_norm) = cache.entry(i).first_victim(rule_id) else {
            continue;
        };
        probed += 1;
        if let Some(found) = o.tags.iter().find(|t| **t == victim_norm) {
            *victims.entry(found.as_str()).or_default() += 1;
        }
    }
    let victim = victims
        .into_iter()
        .filter(|&(_, n)| n >= 2)
        .max_by_key(|&(tag, n)| (n, std::cmp::Reverse(tag)))
        .map(|(tag, _)| tag.to_string())?;

    let mut checked = 0usize;
    for &(candidate, _) in candidates {
        if candidate == victim {
            continue;
        }
        if checked >= CANDIDATES {
            break;
        }
        checked += 1;
        let cache_key = (candidate.to_string(), victim.clone());
        let fired = pair_cache.entry(cache_key).or_insert_with(|| {
            let pair = [candidate.to_string(), victim.clone()];
            let placed: Vec<_> = decompose(&pair, dict).placed().cloned().collect();
            let (_, edits) = conflicts::resolve(placed, options);
            edits.into_iter().map(|e| e.rule_id).collect()
        });
        if fired.contains(rule_id) {
            return Some(Cross {
                trigger: candidate.to_string(),
                victim,
                label: rule_id.to_string(),
            });
        }
    }
    None
}

/// Cells for a factorial round: blocks of [`SPAN`] different scenes, every factor switched on
/// in half of each block.
pub fn factorial_trial(
    ledger: &Ledger,
    factors: &[Factor],
    blocks: usize,
    avoided: &Avoided,
) -> Vec<Cell> {
    let mut cells = Vec::new();
    if factors.is_empty() || factors.len() > MAX_FACTORS {
        return cells;
    }
    let exclude: Vec<&str> = factors
        .iter()
        .flat_map(|f| f.add.iter().map(String::as_str))
        .collect();
    let pool = scenes(ledger, &exclude, MAX_SCENE, blocks * SPAN, avoided);
    let mut rng = Rng(0x5eed_f00d | 1);
    for (b, chunk) in pool.as_chunks::<SPAN>().0.iter().enumerate() {
        let mut chunk: Vec<(usize, &Observation)> = chunk.to_vec();
        for i in (1..chunk.len()).rev() {
            let j = (rng.next_u64() % (i as u64 + 1)) as usize;
            chunk.swap(i, j);
        }
        let block = format!("factorial|{b:04}");
        for (row, (_, scene)) in chunk.into_iter().enumerate() {
            let mut on: Vec<String> = Vec::new();
            let mut add: Vec<&str> = Vec::new();
            for (i, factor) in factors.iter().enumerate() {
                if hadamard(row, column(i)) != (b % 2 == 1) {
                    on.push(factor.id.clone());
                    add.extend(factor.add.iter().map(String::as_str));
                }
            }
            let (text, key) = cell_text(scene, &add);
            cells.push(Cell {
                id: format!("{block}#{row}"),
                unit: "factorial".to_string(),
                block: block.clone(),
                arm: Arm::Neither,
                text,
                key,
                factors: on,
            });
        }
    }
    cells
}

fn queue(cells: Vec<Cell>, seed: u64) -> Vec<Cell> {
    let mut rng = Rng(seed | 1);
    let mut out = Vec::with_capacity(cells.len());
    for block in cells.chunk_by(|a, b| a.block == b.block) {
        let mut block = block.to_vec();
        for i in (1..block.len()).rev() {
            let j = (rng.next_u64() % (i as u64 + 1)) as usize;
            block.swap(i, j);
        }
        out.extend(block);
    }
    out
}

/// What to render next: the questions the screen left open, all of them at once.
pub fn propose_with_cache(
    ledger: &Ledger,
    cache: &BaselineCache,
    rules: &[Effect],
    tags: &[Effect],
    budget: usize,
    dict: Option<&TagDict>,
    avoided: &Avoided,
) -> Trial {
    let mut wanted: Vec<(f64, &Effect)> = rules
        .iter()
        .filter(|e| e.strata >= MIN_SPREAD)
        .map(|e| (e.prevalence * (-e.low).max(0.0), e))
        .filter(|(score, _)| *score > 0.0)
        .collect();
    wanted.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.label.cmp(&b.1.label)));

    let every: HashSet<String> = conflicts::catalog()
        .iter()
        .map(|r| r.id.to_string())
        .collect();
    let options = ResolveOptions {
        enabled_extra: &every,
        ..Default::default()
    };
    let candidates = common_candidates(ledger);
    let mut pair_cache: HashMap<(String, String), HashSet<&'static str>> = HashMap::new();

    let mut factors: Vec<Factor> = Vec::new();
    let mut crosses: Vec<Cross> = Vec::new();
    let mut taken: HashSet<String> = HashSet::new();
    for (_, rule) in &wanted {
        if factors.len() + 2 > MAX_FACTORS {
            break;
        }
        let Some(cross) = rule_pair_cached(
            ledger,
            cache,
            &candidates,
            &mut pair_cache,
            &options,
            &rule.label,
            dict,
        ) else {
            continue;
        };
        if avoided.hits(&cross.trigger) || avoided.hits(&cross.victim) {
            continue;
        }
        if !taken.insert(cross.trigger.clone()) {
            continue;
        }
        if !taken.insert(cross.victim.clone()) {
            taken.remove(&cross.trigger);
            continue;
        }
        factors.push(Factor {
            id: cross.trigger.clone(),
            add: vec![cross.trigger.clone()],
        });
        factors.push(Factor {
            id: cross.victim.clone(),
            add: vec![cross.victim.clone()],
        });
        crosses.push(cross);
    }

    let mut suspects: Vec<&Effect> = tags
        .iter()
        .filter(|e| {
            e.q < 0.1
                && e.delta < 0.0
                && e.prevalence > 0.01
                && e.strata >= MIN_SPREAD
                && e.travels_with.is_empty()
                && !avoided.hits(&e.label)
        })
        .collect();
    suspects.sort_by(|a, b| {
        a.delta
            .total_cmp(&b.delta)
            .then_with(|| a.label.cmp(&b.label))
    });

    if factors.len() + 2 <= MAX_FACTORS {
        for suspect in &suspects {
            if taken.contains(&suspect.label) {
                continue;
            }
            let Some(partner) = companion(ledger, &suspect.label) else {
                continue;
            };
            if taken.contains(&partner) || avoided.hits(&partner) {
                continue;
            }
            taken.insert(suspect.label.clone());
            taken.insert(partner.clone());
            factors.push(Factor {
                id: partner.clone(),
                add: vec![partner.clone()],
            });
            factors.push(Factor {
                id: suspect.label.clone(),
                add: vec![suspect.label.clone()],
            });
            crosses.push(Cross {
                label: format!("{} \u{d7} {partner}", suspect.label),
                trigger: partner,
                victim: suspect.label.clone(),
            });
            break;
        }
    }

    for suspect in suspects {
        if factors.len() >= MAX_FACTORS {
            break;
        }
        if !taken.insert(suspect.label.clone()) {
            continue;
        }
        factors.push(Factor {
            id: suspect.label.clone(),
            add: vec![suspect.label.clone()],
        });
    }

    let cells = factorial_trial(ledger, &factors, budget / SPAN, avoided);
    let (factors, crosses) = if cells.len() < MIN_BLOCKS * SPAN {
        (Vec::new(), Vec::new())
    } else {
        (factors, crosses)
    };
    let cells = if factors.is_empty() {
        Vec::new()
    } else {
        cells
    };
    let id = format!(
        "{:08x}",
        fnv(&cells.iter().map(|c| c.text.as_str()).collect::<String>())
    );
    let cells = queue(cells, fnv(&id));
    Trial {
        id,
        cells,
        factors,
        crosses,
    }
}

/// What to render next: the questions the screen left open, all of them at once.
pub fn propose(
    ledger: &Ledger,
    rules: &[Effect],
    tags: &[Effect],
    budget: usize,
    dict: Option<&TagDict>,
    avoided: &Avoided,
) -> Trial {
    let cache = ledger.baseline_cache(dict);
    propose_with_cache(ledger, &cache, rules, tags, budget, dict, avoided)
}

#[cfg(test)]
pub(crate) fn scatter(cells: Vec<Cell>, seed: u64) -> Vec<Cell> {
    let mut pending = cells;
    let mut rng = Rng(seed | 1);
    for i in (1..pending.len()).rev() {
        let j = (rng.next_u64() % (i as u64 + 1)) as usize;
        pending.swap(i, j);
    }
    let mut left: HashMap<String, usize> = HashMap::new();
    for cell in &pending {
        *left.entry(cell.block.clone()).or_default() += 1;
    }
    let spread = super::SPREAD.min(left.len().saturating_sub(1)).max(1);
    let mut out: Vec<Cell> = Vec::with_capacity(pending.len());
    while !pending.is_empty() {
        let recent: HashSet<&str> = out
            .iter()
            .rev()
            .take(spread)
            .map(|c| c.block.as_str())
            .collect();
        let allowed: Vec<(usize, usize)> = pending
            .iter()
            .enumerate()
            .filter(|(_, c)| !recent.contains(c.block.as_str()))
            .map(|(i, _)| (i, 1))
            .collect();
        let total: usize = allowed.iter().map(|&(_, w)| w).sum();
        if total == 0 {
            let next = pending.remove(0);
            *left.get_mut(&next.block).expect("counted") -= 1;
            let clear = |j: usize| {
                out[j.saturating_sub(spread)..(j + spread).min(out.len())]
                    .iter()
                    .all(|c| c.block != next.block)
            };
            let start = (rng.next_u64() % (out.len() as u64 + 1)) as usize;
            let at = (0..=out.len())
                .map(|k| (start + k) % (out.len() + 1))
                .find(|&j| clear(j))
                .unwrap_or(out.len());
            out.insert(at, next);
            continue;
        }
        let at = {
            let mut draw = (rng.next_u64() % total as u64) as usize;
            allowed
                .iter()
                .find(|&&(_, w)| {
                    if draw < w {
                        true
                    } else {
                        draw -= w;
                        false
                    }
                })
                .map_or(0, |&(i, _)| i)
        };
        let next = pending.remove(at);
        *left.get_mut(&next.block).expect("counted") -= 1;
        out.push(next);
    }
    out
}

pub(crate) fn companion(ledger: &Ledger, tag: &str) -> Option<String> {
    let total = ledger.len() as f64;
    let mut together: HashMap<&str, usize> = HashMap::new();
    let mut overall: HashMap<&str, usize> = HashMap::new();
    let mut carriers = 0usize;
    for o in &ledger.observations {
        let has = o.tags.contains(tag);
        carriers += usize::from(has);
        for other in &o.tags {
            if other == tag || o.character.contains(other) {
                continue;
            }
            *overall.entry(other.as_str()).or_default() += 1;
            if has {
                *together.entry(other.as_str()).or_default() += 1;
            }
        }
    }
    if carriers == 0 {
        return None;
    }
    let mut best: Option<(f64, &str)> = None;
    for (other, &n) in &together {
        let seen = overall[other];
        let share = seen as f64 / total;
        if n < MIN_CELL || seen < MIN_SUPPORT || !(0.02..=0.40).contains(&share) {
            continue;
        }
        let lift = (n as f64 / carriers as f64) / share;
        if best.is_none_or(|(score, held)| (lift, *other) > (score, held)) {
            best = Some((lift, other));
        }
    }
    best.map(|(_, t)| t.to_string())
}
