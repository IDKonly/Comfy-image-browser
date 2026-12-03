//! Integerized stratum keys, Cochran-weighted ledger stratification, and FDR statistics.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use serde::Serialize;

use super::corpus::Observation;
use super::effects::BaselineCache;
use super::{MIN_CELL, MIN_CHARACTER, MIN_SUPPORT};
use crate::tagdict::TagDict;

/// Interns stratum strings and tag sequences to compact `u32` IDs so `fold` and
/// [`Ledger::build`] avoid per-observation `format!` / `join` heap allocations.
#[derive(Default)]
pub(crate) struct Interner {
    strings: HashMap<String, u32>,
    seqs: HashMap<Vec<u32>, u32>,
    scratch: Vec<u32>,
}

impl Interner {
    pub(crate) fn intern(&mut self, s: &str) -> u32 {
        if let Some(&id) = self.strings.get(s) {
            return id;
        }
        let id = self.strings.len() as u32;
        self.strings.insert(s.to_string(), id);
        id
    }

    pub(crate) fn intern_seq<'a>(&mut self, items: impl IntoIterator<Item = &'a str>) -> u32 {
        self.scratch.clear();
        for item in items {
            let id = if let Some(&id) = self.strings.get(item) {
                id
            } else {
                let id = self.strings.len() as u32;
                self.strings.insert(item.to_string(), id);
                id
            };
            self.scratch.push(id);
        }
        if let Some(&id) = self.seqs.get(&self.scratch) {
            return id;
        }
        let id = self.seqs.len() as u32;
        self.seqs.insert(self.scratch.clone(), id);
        id
    }
}

/// Integerized key for folding generations of the same prompt within one session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct FoldKey {
    pub(crate) folder: u32,
    pub(crate) day: u32,
    pub(crate) model: u32,
    pub(crate) style: u32,
    pub(crate) tags: u32,
}

/// Integerized key for [`Ledger`] strata (`level = 0` includes LoRA + style; `level = 1`
/// coarsens away LoRA/style when a fine stratum has fewer than `2 * MIN_CELL` rows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StratumKey {
    pub level: u8,
    pub folder: u32,
    pub day: u32,
    pub model: u32,
    pub look: u32,
    pub who: u32,
}

/// Every observation, with each one's stratum resolved.
pub struct Ledger {
    pub observations: Vec<Observation>,
    /// Parallel to `observations`: which stratum each belongs to.
    stratum: Vec<usize>,
    /// Per stratum: rows, and rows kept.
    totals: Vec<(usize, usize)>,
    keys: Vec<StratumKey>,
    baseline_none: OnceLock<Arc<BaselineCache>>,
    baseline_dict: Mutex<Option<(usize, Arc<BaselineCache>)>>,
}

impl Ledger {
    /// Which stratum an observation belongs to — one session's checkpoint, day and character.
    pub fn stratum_of(&self, index: usize) -> usize {
        self.stratum.get(index).copied().unwrap_or(0)
    }

    pub(crate) fn strata_slice(&self) -> &[usize] {
        &self.stratum
    }

    pub(crate) fn totals(&self) -> &[(usize, usize)] {
        &self.totals
    }

    /// Return (computing once if absent) the baseline `conflicts::resolve` cache for this
    /// ledger and tag dictionary.
    pub fn baseline_cache(&self, dict: Option<&TagDict>) -> Arc<BaselineCache> {
        match dict {
            None => Arc::clone(
                self.baseline_none
                    .get_or_init(|| Arc::new(BaselineCache::build(self, None))),
            ),
            Some(d) => {
                let ptr = d as *const TagDict as usize;
                let mut guard = self.baseline_dict.lock().expect("baseline cache lock");
                if let Some((cached_ptr, cache)) = guard.as_ref() {
                    if *cached_ptr == ptr {
                        return Arc::clone(cache);
                    }
                }
                let cache = Arc::new(BaselineCache::build(self, Some(d)));
                *guard = Some((ptr, Arc::clone(&cache)));
                cache
            }
        }
    }

    pub fn build(observations: Vec<Observation>) -> Ledger {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for o in &observations {
            if let Some(name) = o.character_name() {
                *seen.entry(name).or_default() += 1;
            }
        }

        let mut interner = Interner::default();
        let block_id = interner.intern("(block)");
        let none_id = interner.intern("(none)");

        let mut fine_keys = Vec::with_capacity(observations.len());
        let mut coarse_keys = Vec::with_capacity(observations.len());
        let mut fine_counts: HashMap<StratumKey, usize> = HashMap::new();

        for o in &observations {
            let folder = interner.intern(&o.folder);
            let day = interner.intern(&o.day);
            let model = interner.intern(&o.model);
            let who = match o.character_name() {
                Some(name) if seen.get(name).copied().unwrap_or(0) >= MIN_CHARACTER => {
                    interner.intern(name)
                }
                _ if o.character.len() >= 6 => block_id,
                _ => none_id,
            };
            let look = interner.intern_seq(
                o.loras
                    .iter()
                    .map(String::as_str)
                    .chain(o.style.iter().map(String::as_str)),
            );
            let fine = StratumKey {
                level: 0,
                folder,
                day,
                model,
                look,
                who,
            };
            let coarse = StratumKey {
                level: 1,
                folder,
                day,
                model,
                look: 0,
                who,
            };
            *fine_counts.entry(fine).or_default() += 1;
            fine_keys.push(fine);
            coarse_keys.push(coarse);
        }

        let mut index: HashMap<StratumKey, usize> = HashMap::new();
        let mut keys: Vec<StratumKey> = Vec::new();
        let mut stratum = Vec::with_capacity(observations.len());
        let mut totals: Vec<(usize, usize)> = Vec::new();

        for ((o, fine), coarse) in observations.iter().zip(fine_keys).zip(coarse_keys) {
            let key = if fine_counts.get(&fine).copied().unwrap_or(0) >= 2 * MIN_CELL {
                fine
            } else {
                coarse
            };
            let id = *index.entry(key).or_insert_with(|| {
                keys.push(key);
                totals.push((0, 0));
                keys.len() - 1
            });
            totals[id].0 += 1;
            totals[id].1 += o.kept();
            stratum.push(id);
        }

        Ledger {
            observations,
            stratum,
            totals,
            keys,
            baseline_none: OnceLock::new(),
            baseline_dict: Mutex::new(None),
        }
    }

    pub fn len(&self) -> usize {
        self.observations.len()
    }

    pub fn is_empty(&self) -> bool {
        self.observations.is_empty()
    }

    pub fn kept(&self) -> usize {
        self.observations.iter().map(Observation::kept).sum()
    }

    pub fn strata(&self) -> usize {
        self.keys.len()
    }

    /// Strata that can say something: both verdicts occur, and there are rows to spare.
    pub fn informative(&self) -> usize {
        self.totals
            .iter()
            .filter(|(n, k)| *n >= 2 * MIN_CELL && *k > 0 && k < n)
            .count()
    }

    /// Rows inside a stratum that can say something.
    pub fn comparable(&self) -> usize {
        self.totals
            .iter()
            .filter(|(n, k)| *n >= 2 * MIN_CELL && *k > 0 && k < n)
            .map(|(n, _)| n)
            .sum()
    }

    pub fn renders(&self) -> usize {
        self.observations.iter().map(|o| o.renders).sum()
    }

    /// Whether keeping a render is the prompt's doing or the seed's.
    pub fn consistency(&self) -> Repeats {
        let mut out = Repeats::default();
        for (stratum, &(n, k)) in self.totals.iter().enumerate() {
            if n < 2 * MIN_CELL || k == 0 || k == n {
                continue;
            }
            let rows: Vec<&Observation> = self
                .observations
                .iter()
                .zip(&self.stratum)
                .filter(|(_, &s)| s == stratum)
                .map(|(o, _)| o)
                .collect();
            let generations: usize = rows.iter().map(|o| o.renders).sum();
            let keeps: usize = rows.iter().map(|o| o.keeps).sum();
            if generations == 0 || keeps == 0 {
                continue;
            }
            let rate = keeps as f64 / generations as f64;
            for o in rows {
                if o.renders < 2 {
                    continue;
                }
                out.repeated += 1;
                out.mixed += usize::from(o.keeps > 0 && o.keeps < o.renders);
                out.expected +=
                    1.0 - rate.powi(o.renders as i32) - (1.0 - rate).powi(o.renders as i32);
            }
        }
        out
    }
}

/// How consistent a prompt's outcome is across generations. See [`Ledger::consistency`].
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Repeats {
    pub repeated: usize,
    pub mixed: usize,
    pub expected: f64,
}

/// One stratum's 2x2: rows and keeps with the thing, rows and keeps without it.
pub(crate) type Strat = (usize, usize, usize, usize);

/// A difference in keep rate, pooled over strata.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Effect {
    pub label: String,
    /// Keep rate with, minus keep rate without, in points.
    pub delta: f64,
    pub se: f64,
    pub low: f64,
    pub high: f64,
    pub p: f64,
    /// Benjamini-Hochberg false discovery rate across everything tested in the same pass.
    pub q: f64,
    pub with: (usize, usize),
    pub without: (usize, usize),
    /// Strata that contributed.
    pub strata: usize,
    /// Rows carrying it over rows in the ledger — how much of the library this touches.
    pub prevalence: f64,
    #[serde(default)]
    pub travels_with: Vec<String>,
}

pub(crate) type PooledStratum = (f64, f64, (usize, usize), (usize, usize), usize);

/// Pool per-stratum risk differences with Cochran weights.
pub(crate) fn pool(cells: &[Strat], total: usize) -> Option<PooledStratum> {
    let (mut num, mut den, mut var) = (0.0, 0.0, 0.0);
    let (mut n1t, mut k1t, mut n0t, mut k0t, mut used) = (0, 0, 0, 0, 0);
    for &(n1, k1, n0, k0) in cells {
        if n1 < MIN_CELL || n0 < MIN_CELL || k1 + k0 == 0 || k1 + k0 == n1 + n0 {
            continue;
        }
        let (p1, p0) = (k1 as f64 / n1 as f64, k0 as f64 / n0 as f64);
        let (v1, v0) = (
            (k1 + 1) as f64 / (n1 + 2) as f64,
            (k0 + 1) as f64 / (n0 + 2) as f64,
        );
        let w = (n1 * n0) as f64 / (n1 + n0) as f64;
        num += w * (p1 - p0);
        den += w;
        var += w * w * (v1 * (1.0 - v1) / n1 as f64 + v0 * (1.0 - v0) / n0 as f64);
        n1t += n1;
        k1t += k1;
        n0t += n0;
        k0t += k0;
        used += 1;
    }
    if den == 0.0 || n1t < MIN_SUPPORT || total == 0 {
        return None;
    }
    Some((num / den, var.sqrt() / den, (n1t, k1t), (n0t, k0t), used))
}

pub(crate) fn effect(
    label: String,
    cells: &[Strat],
    carriers: usize,
    total: usize,
) -> Option<Effect> {
    let (delta, se, with, without, strata) = pool(cells, total)?;
    if se <= 0.0 {
        return None;
    }
    Some(Effect {
        label,
        delta,
        se,
        low: delta - 1.96 * se,
        high: delta + 1.96 * se,
        p: two_sided(delta / se),
        q: 1.0,
        with,
        without,
        strata,
        prevalence: carriers as f64 / total as f64,
        travels_with: Vec::new(),
    })
}

/// Normal tail, two-sided. Abramowitz and Stegun 7.1.26.
pub(crate) fn two_sided(z: f64) -> f64 {
    let x = z.abs() / std::f64::consts::SQRT_2;
    let t = 1.0 / (1.0 + 0.3275911 * x);
    let poly = t
        * (0.254829592
            + t * (-0.284496736 + t * (1.421413741 + t * (-1.453152027 + t * 1.061405429))));
    (poly * (-x * x).exp()).clamp(0.0, 1.0)
}

/// Benjamini-Hochberg, in place. Sorts by p as a side effect.
pub fn control_fdr(effects: &mut [Effect]) {
    effects.sort_by(|a, b| a.p.total_cmp(&b.p));
    let m = effects.len() as f64;
    let mut running = 1.0_f64;
    for (i, e) in effects.iter_mut().enumerate().rev() {
        running = running.min(e.p * m / (i + 1) as f64).min(1.0);
        e.q = running;
    }
}

#[cfg(test)]
mod tests {
    use super::super::corpus::{fold, from_prompt, Verdict};
    use super::*;

    fn obs(file: &str, keep: bool, day: &str, tags: &[&str]) -> Observation {
        from_prompt(
            file,
            if keep { Verdict::Keep } else { Verdict::Drop },
            &tags.join(", "),
            "m".to_string(),
            None,
        )
        .tap_day(day)
    }

    trait TapDay {
        fn tap_day(self, day: &str) -> Self;
    }
    impl TapDay for Observation {
        fn tap_day(mut self, day: &str) -> Self {
            self.day = day.to_string();
            self
        }
    }

    fn legacy_strata(observations: &[Observation]) -> Vec<usize> {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for o in observations {
            if let Some(name) = o.character_name() {
                *seen.entry(name).or_default() += 1;
            }
        }
        let who: Vec<&str> = observations
            .iter()
            .map(|o| match o.character_name() {
                Some(name) if seen.get(name).copied().unwrap_or(0) >= MIN_CHARACTER => name,
                _ if o.character.len() >= 6 => "(block)",
                _ => "(none)",
            })
            .collect();
        type StratumKeyFn = Box<dyn Fn(&Observation, &str) -> String>;
        let keys: [StratumKeyFn; 2] = [
            Box::new(|o: &Observation, w: &str| {
                let look: Vec<&str> = o
                    .loras
                    .iter()
                    .map(String::as_str)
                    .chain(o.style.iter().map(String::as_str))
                    .collect();
                format!(
                    "{}|{}|{}|{}|{}",
                    o.folder,
                    o.day,
                    o.model,
                    look.join("+"),
                    w
                )
            }),
            Box::new(|o: &Observation, w: &str| {
                format!("{}|{}|{}|*|{}", o.folder, o.day, o.model, w)
            }),
        ];
        let mut assigned: Vec<Option<String>> = vec![None; observations.len()];
        for (depth, key) in keys.iter().enumerate() {
            let last = depth + 1 == keys.len();
            let mut counts: HashMap<String, usize> = HashMap::new();
            for (i, o) in observations.iter().enumerate() {
                if assigned[i].is_none() {
                    *counts.entry(key(o, who[i])).or_default() += 1;
                }
            }
            for (i, o) in observations.iter().enumerate() {
                if assigned[i].is_some() {
                    continue;
                }
                let k = key(o, who[i]);
                if last || counts[&k] >= 2 * MIN_CELL {
                    assigned[i] = Some(k);
                }
            }
        }
        let mut index: HashMap<String, usize> = HashMap::new();
        let mut stratum = Vec::with_capacity(observations.len());
        for key in assigned {
            let key = key.unwrap();
            let next = index.len();
            let id = *index.entry(key).or_insert(next);
            stratum.push(id);
        }
        stratum
    }

    #[test]
    fn integerized_stratum_keys_match_legacy_grouping_equivalence() {
        let mut rows = Vec::new();
        // Group A: 24 rows in session1/_Keep & session1 with same LoRA -> stays fine (level 0)
        for i in 0..24 {
            let path = if i % 2 == 0 {
                format!("E:/out/session1/_Keep/2026-01-01-{i:02}.png")
            } else {
                format!("E:/out/session1/2026-01-01-{i:02}.png")
            };
            rows.push(obs(
                &path,
                i % 2 == 0,
                "2026-01-01",
                &[
                    "1girl",
                    "solo",
                    "<lora:styleA:0.8>",
                    "shirt",
                    "skirt",
                    "smile",
                    "tree",
                    "day",
                ],
            ));
        }
        // Group B: 10 rows with loraB + 12 rows with loraC in session1 -> both < 2*MIN_CELL, coarsen to level 1 together!
        for i in 0..10 {
            rows.push(obs(
                &format!("E:/out/session1/2026-01-01-b{i:02}.png"),
                i % 2 == 0,
                "2026-01-01",
                &[
                    "1girl",
                    "solo",
                    "<lora:styleB:0.8>",
                    "shirt",
                    "skirt",
                    "smile",
                    "tree",
                    "day",
                ],
            ));
        }
        for i in 0..12 {
            rows.push(obs(
                &format!("E:/out/session1/_Keep/2026-01-01-c{i:02}.png"),
                true,
                "2026-01-01",
                &[
                    "1girl",
                    "solo",
                    "<lora:styleC:0.8>",
                    "shirt",
                    "skirt",
                    "smile",
                    "tree",
                    "day",
                ],
            ));
        }
        // Group C: different day -> separate stratum
        for i in 0..22 {
            rows.push(obs(
                &format!("E:/out/session1/2026-01-02-{i:02}.png"),
                i % 3 == 0,
                "2026-01-02",
                &[
                    "1girl",
                    "solo",
                    "<lora:styleA:0.8>",
                    "shirt",
                    "skirt",
                    "smile",
                    "tree",
                    "day",
                ],
            ));
        }

        let expected = legacy_strata(&rows);
        let ledger = Ledger::build(rows);
        assert_eq!(ledger.strata_slice(), expected.as_slice());
        // Fine group A (0..24), merged coarse group B (24..46), fine group C (46..68) -> 3 strata
        assert_eq!(ledger.strata(), 3);
        assert!(ledger.strata_slice()[..24]
            .iter()
            .all(|&s| s == ledger.stratum_of(0)));
        assert!(ledger.strata_slice()[24..46]
            .iter()
            .all(|&s| s == ledger.stratum_of(24)));
        assert_ne!(ledger.stratum_of(0), ledger.stratum_of(24));
        assert_ne!(ledger.stratum_of(0), ledger.stratum_of(46));
    }

    #[test]
    fn a_session_is_never_pooled_with_another_one() {
        let mut rows = Vec::new();
        for day in 1..=4 {
            for i in 0..15 {
                let mut tags = vec![
                    "1girl", "solo", "shirt", "skirt", "outdoors", "day", "tree", "smile",
                ];
                if i % 2 == 0 {
                    tags.push("no panties");
                }
                rows.push(obs(
                    &format!("2026-01-0{day}/_x/2026-01-0{day}-{i:04}.png"),
                    day > 1 && i % 3 != 0,
                    &format!("2026-01-0{day}"),
                    &tags,
                ));
            }
        }
        let ledger = Ledger::build(rows);
        assert_eq!(ledger.strata(), 4, "one stratum per day");
        assert_eq!(
            ledger.informative(),
            0,
            "fifteen rows is too few to compare inside a day"
        );
        assert_eq!(ledger.comparable(), 0);
    }

    #[test]
    fn a_prompt_that_comes_out_both_ways_is_counted_against_what_chance_would_give() {
        let mut rows = Vec::new();
        for i in 0..60 {
            let label = format!("scene {i}");
            let tags = vec![
                "1girl",
                "solo",
                "shirt",
                "skirt",
                "outdoors",
                "day",
                "tree",
                label.as_str(),
            ];
            for (r, seed) in [(0, 1), (1, 2)] {
                let keep = if i < 12 { r == 0 } else { i % 2 == 0 };
                let mut o = obs(
                    &format!("2026-01-01/_x/2026-01-01-{i:03}{r}.png"),
                    keep,
                    "2026-01-01",
                    &tags,
                );
                o.seed = Some(seed);
                rows.push(o);
            }
        }
        let ledger = Ledger::build(fold(rows));
        let repeats = ledger.consistency();
        assert_eq!(repeats.repeated, 60);
        assert_eq!(repeats.mixed, 12);
        assert!(repeats.expected > 25.0, "{:?}", repeats.expected);
    }
}
