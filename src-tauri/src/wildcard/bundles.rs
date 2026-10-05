//! Bundle sampler — whole prompts assembled from *one neighbourhood* of the corpus.
//!
//! The other sampler in `generator.rs` picks each subset's fragment independently and
//! leans on PMI to keep the result plausible. That still lets the clothes of one image
//! meet the pose of another that has nothing to do with it; measured on a real 19,871
//! image folder, the independent scheme produced ~9.5 pairs per prompt that the corpus
//! had *never* put together, despite both tags being common in it.
//!
//! This sampler removes the independence instead of correcting for it. Every source line
//! becomes a **bundle**: itself plus its `k` nearest neighbours by tag overlap. A draw
//! picks one bundle and then one fragment per subset *from inside it*, so the whole
//! prompt comes from lines that already resemble each other, while the per-subset choice
//! keeps it combinatorial. Measured against the same corpus, that cut those never-seen
//! pairs by about two thirds and raised mean pairwise PMI by about a quarter, with 97-99%
//! of draws still distinct.
//!
//! Two knobs matter and both are exposed:
//!
//! - `k` — bundle width. Small is conservative (higher coherence, more repetition of the
//!   source); large is adventurous. The elbow on real data sits around 8.
//! - `register_weights` — how much of the output comes from each scene register. With the
//!   default explicit/exposure/daily registers this is the intensity control.
//!
//! De-duplicating the corpus is not optional in practice: 44% of that folder's lines were
//! byte-identical repeats of each other, and a bundle whose neighbours are all copies has
//! nothing left to alternate.

use std::collections::{HashMap, HashSet};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use super::generator::{CoocIndex, FragmentSetIn, GeneratedPrompt};
use super::utils::Rng;

/// Tags must be this common before a never-co-occurring pair counts as a contradiction;
/// rare tags simply have not had the chance to meet.
const CONTRADICTION_MIN_DF: u32 = 20;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleOptions {
    /// How many prompts to return. Fewer come back if the corpus cannot fill it.
    pub count: u32,
    /// Bundle width: each source line plus its `k` nearest neighbours.
    pub k: u32,
    /// Sampling seed. Vary it for a fresh batch, keep it to reproduce one.
    pub seed: u64,
    /// Drop byte-identical corpus lines before bundling.
    #[serde(default = "default_true")]
    pub dedupe_corpus: bool,
    /// Relative weight per register name. Empty (or all zero) falls back to each
    /// register's share of the corpus.
    #[serde(default)]
    pub register_weights: Vec<RegisterWeight>,
    /// Tags forced into the front of every prompt.
    #[serde(default)]
    pub must_include: Vec<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterWeight {
    pub name: String,
    pub weight: f32,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterStat {
    pub name: String,
    /// Distinct corpus lines in this register.
    pub lines: usize,
    /// How many of the returned prompts came from it.
    pub prompts: usize,
    /// Distinct fragment combinations its bundles can reach.
    pub reachable: f64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleStats {
    pub corpus_lines: usize,
    pub distinct_lines: usize,
    /// Share of the corpus that was a repeat of an earlier line.
    pub duplicate_rate: f32,
    pub registers: Vec<RegisterStat>,
    /// Mean pairwise PMI across the returned prompts. Higher = more like the corpus.
    pub coherence: f32,
    /// Mean never-co-occurring common-tag pairs per prompt. Lower is better.
    pub contradictions: f32,
    /// Share of returned prompts that are not a verbatim repeat of a source line. The
    /// control on `coherence`: a sampler could score well simply by copying.
    pub novelty: f32,
    pub avg_tags: f32,
    /// Total distinct combinations the bundles could produce.
    pub reachable: f64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleRunResult {
    pub prompts: Vec<GeneratedPrompt>,
    pub stats: BundleStats,
}

fn norm(t: &str) -> String {
    t.trim().to_lowercase()
}

/// One corpus line, reduced to what the sampler needs.
struct Line {
    /// Every tag, normalized — the similarity key and the verbatim-copy key.
    set: HashSet<String>,
    sorted: String,
    /// Fragment text per subset slot; empty when the line had nothing in that slot.
    frags: Vec<String>,
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = (a.len() + b.len()) as f64 - inter;
    if union <= 0.0 {
        0.0
    } else {
        inter / union
    }
}

fn pick_weighted(rng: &mut Rng, weights: &[f64]) -> usize {
    let total: f64 = weights.iter().sum();
    if total <= 0.0 {
        return 0;
    }
    let mut r = rng.next_f64() * total;
    for (i, w) in weights.iter().enumerate() {
        r -= w;
        if r <= 0.0 {
            return i;
        }
    }
    weights.len() - 1
}

/// A bundle: for each subset slot, the distinct fragments its member lines offered,
/// with how many of them offered it.
type Bundle = Vec<Vec<(String, usize)>>;

/// Build one bundle per line in `idx`: that line plus its `k` nearest neighbours.
///
/// O(n²) within a register and run across cores. Only the top `k` are kept, so the inner
/// loop maintains a small ordered buffer instead of sorting every distance.
fn build_bundles(lines: &[Line], idx: &[usize], k: usize, slots: usize) -> Vec<Bundle> {
    idx.par_iter()
        .map(|&i| {
            let mut best: Vec<(f64, usize)> = Vec::with_capacity(k + 1);
            for &j in idx {
                if j == i {
                    continue;
                }
                let sim = jaccard(&lines[i].set, &lines[j].set);
                if best.len() < k {
                    best.push((sim, j));
                    if best.len() == k {
                        best.sort_by(|a, b| a.0.total_cmp(&b.0));
                    }
                } else if k > 0 && sim > best[0].0 {
                    best[0] = (sim, j);
                    best.sort_by(|a, b| a.0.total_cmp(&b.0));
                }
            }
            let mut group: Vec<usize> = vec![i];
            group.extend(best.iter().map(|(_, j)| *j));

            (0..slots)
                .map(|s| {
                    let mut counts: HashMap<&str, usize> = HashMap::new();
                    for &g in &group {
                        let f = lines[g].frags[s].as_str();
                        if !f.is_empty() {
                            *counts.entry(f).or_insert(0) += 1;
                        }
                    }
                    let mut v: Vec<(String, usize)> =
                        counts.into_iter().map(|(t, c)| (t.to_string(), c)).collect();
                    // Most-offered first, then by text, so a given corpus always yields
                    // the same bundle for the same seed.
                    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                    v
                })
                .collect()
        })
        .collect()
}

fn reachable(bundles: &[Bundle]) -> f64 {
    bundles
        .iter()
        .map(|b| b.iter().map(|s| s.len().max(1) as f64).product::<f64>())
        .sum()
}

pub fn generate_bundles(
    corpus_lines: Vec<String>,
    fragment_sets: Vec<FragmentSetIn>,
    subset_order: Vec<u64>,
    options: BundleOptions,
) -> BundleRunResult {
    let slots = subset_order.len().max(1);
    let raw_count = corpus_lines.len().min(fragment_sets.len());

    // Build lines, de-duplicating corpus and fragments in lockstep.
    let mut seen_lines: HashSet<String> = HashSet::new();
    let mut lines: Vec<Line> = Vec::with_capacity(raw_count);
    let mut registers_of: Vec<String> = Vec::with_capacity(raw_count);
    for i in 0..raw_count {
        let text = &corpus_lines[i];
        if options.dedupe_corpus && !seen_lines.insert(text.clone()) {
            continue;
        }
        let set: HashSet<String> = text.split(',').map(norm).filter(|t| !t.is_empty()).collect();
        if set.is_empty() {
            continue;
        }
        let mut sorted: Vec<&str> = set.iter().map(|s| s.as_str()).collect();
        sorted.sort_unstable();
        let frags: Vec<String> = subset_order
            .iter()
            .map(|id| {
                fragment_sets[i]
                    .fragments
                    .iter()
                    .find(|f| f.subset_id == *id)
                    .map(|f| f.tags.join(", "))
                    .unwrap_or_default()
            })
            .collect();
        lines.push(Line { sorted: sorted.join(","), set, frags });
        registers_of.push(fragment_sets[i].register.clone());
    }

    let cooc = CoocIndex::build(&corpus_lines);
    let source_keys: HashSet<&str> = lines.iter().map(|l| l.sorted.as_str()).collect();

    // Group by register, preserving first-seen order so the stats read predictably.
    let mut order: Vec<String> = Vec::new();
    let mut by_register: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, r) in registers_of.iter().enumerate() {
        if !by_register.contains_key(r) {
            order.push(r.clone());
        }
        by_register.entry(r.clone()).or_default().push(i);
    }

    let k = options.k as usize;
    // Weights either govern the whole mix or none of it — they must never be mixed with
    // the corpus fallback, because the two live on different scales. A slider reading 100
    // against another register's 5,636 source lines would read as "almost never", i.e. the
    // opposite of what raising it says.
    //
    // So: supply no weights (or all zeroes) and every register is drawn in proportion to
    // its share of the corpus. Supply any, and they define the mix outright — a register
    // you did not name is simply not drawn from.
    let steering = options.register_weights.iter().any(|w| w.weight > 0.0);
    let weight_of = |name: &str, lines_in: usize| -> f64 {
        if !steering {
            return lines_in as f64;
        }
        options
            .register_weights
            .iter()
            .find(|w| w.name == name)
            .map_or(0.0, |w| w.weight.max(0.0) as f64)
    };

    let mut register_bundles: Vec<(String, Vec<usize>, Vec<Bundle>)> = Vec::new();
    for name in &order {
        let idx = by_register.get(name).cloned().unwrap_or_default();
        if idx.is_empty() {
            continue;
        }
        let bundles = build_bundles(&lines, &idx, k, slots);
        register_bundles.push((name.clone(), idx, bundles));
    }

    let weights: Vec<f64> = register_bundles
        .iter()
        .map(|(name, idx, _)| weight_of(name, idx.len()))
        .collect();

    // ---- sample ----------------------------------------------------------
    let mut rng = Rng(options.seed);
    let mut emitted: HashSet<String> = HashSet::new();
    let mut prompts: Vec<GeneratedPrompt> = Vec::new();
    let mut from_register: Vec<usize> = vec![0; register_bundles.len()];
    let mut coherence_sum = 0.0f64;
    let mut contradiction_sum = 0u64;
    let mut tag_sum = 0usize;
    let mut copies = 0usize;

    let want = options.count as usize;
    // Bounded: a corpus with little variety must not spin forever chasing `count`.
    let max_attempts = want.saturating_mul(20).max(200);
    let must: Vec<String> = options.must_include.iter().map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty()).collect();

    for _ in 0..max_attempts {
        if prompts.len() >= want || register_bundles.is_empty() {
            break;
        }
        let r = pick_weighted(&mut rng, &weights);
        let bundles = &register_bundles[r].2;
        if bundles.is_empty() {
            continue;
        }
        let b = (rng.next_f64() * bundles.len() as f64) as usize % bundles.len();

        let mut tags: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for t in &must {
            if seen.insert(norm(t)) {
                tags.push(t.clone());
            }
        }
        for slot in &bundles[b] {
            if slot.is_empty() {
                continue;
            }
            let w: Vec<f64> = slot.iter().map(|o| o.1 as f64).collect();
            let chosen = &slot[pick_weighted(&mut rng, &w)].0;
            for t in chosen.split(',') {
                let t = t.trim();
                if !t.is_empty() && seen.insert(norm(t)) {
                    tags.push(t.to_string());
                }
            }
        }
        if tags.len() < 2 {
            continue;
        }
        let text = tags.join(", ");
        if !emitted.insert(text.clone()) {
            continue;
        }

        let mut key: Vec<String> = tags.iter().map(|t| norm(t)).collect();
        key.sort();
        key.dedup();
        if source_keys.contains(key.join(",").as_str()) {
            copies += 1;
        }

        let ids = cooc.ids_of(&tags);
        let coh = cooc.coherence(&ids);
        coherence_sum += coh;
        contradiction_sum += cooc.never_together(&ids, CONTRADICTION_MIN_DF) as u64;
        tag_sum += tags.len();
        from_register[r] += 1;
        prompts.push(GeneratedPrompt { text, score: coh as f32 });
    }

    let n = prompts.len().max(1) as f32;
    let stats = BundleStats {
        corpus_lines: raw_count,
        distinct_lines: lines.len(),
        duplicate_rate: if raw_count == 0 {
            0.0
        } else {
            (raw_count - lines.len()) as f32 / raw_count as f32
        },
        registers: register_bundles
            .iter()
            .enumerate()
            .map(|(i, (name, idx, bundles))| RegisterStat {
                name: name.clone(),
                lines: idx.len(),
                prompts: from_register[i],
                reachable: reachable(bundles),
            })
            .collect(),
        coherence: (coherence_sum / prompts.len().max(1) as f64) as f32,
        contradictions: contradiction_sum as f32 / n,
        novelty: 1.0 - (copies as f32 / n),
        avg_tags: tag_sum as f32 / n,
        reachable: register_bundles.iter().map(|(_, _, b)| reachable(b)).sum(),
    };

    BundleRunResult { prompts, stats }
}

/// `(async)` keeps the O(n²) bundling and the index build off the main thread.
#[tauri::command(async)]
pub fn generate_bundle_prompts(
    corpus_lines: Vec<String>,
    fragment_sets: Vec<FragmentSetIn>,
    subset_order: Vec<u64>,
    options: BundleOptions,
) -> Result<BundleRunResult, String> {
    Ok(generate_bundles(corpus_lines, fragment_sets, subset_order, options))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wildcard::generator::FragmentGroup;

    fn set(register: &str, clothes: &[&str], face: &[&str]) -> FragmentSetIn {
        FragmentSetIn {
            register: register.to_string(),
            fragments: vec![
                FragmentGroup { subset_id: 1, tags: clothes.iter().map(|s| s.to_string()).collect() },
                FragmentGroup { subset_id: 2, tags: face.iter().map(|s| s.to_string()).collect() },
            ],
        }
    }

    fn opts(count: u32, k: u32) -> BundleOptions {
        BundleOptions {
            count,
            k,
            seed: 42,
            dedupe_corpus: true,
            register_weights: vec![],
            must_include: vec![],
        }
    }

    /// Two disjoint looks. A bundle must never mix them, which is the whole point.
    fn two_looks() -> (Vec<String>, Vec<FragmentSetIn>) {
        let mut corpus = Vec::new();
        let mut sets = Vec::new();
        for i in 0..12 {
            corpus.push(format!("school uniform, serafuku, classroom, smile, indoors, tag{i}"));
            sets.push(set("daily", &["school uniform", "serafuku"], &["smile"]));
            corpus.push(format!("bikini, beach, ocean, blush, outdoors, other{i}"));
            sets.push(set("daily", &["bikini"], &["blush"]));
        }
        (corpus, sets)
    }

    #[test]
    fn a_prompt_never_mixes_two_unrelated_looks() {
        let (corpus, sets) = two_looks();
        let out = generate_bundles(corpus, sets, vec![1, 2], opts(30, 4));
        assert!(!out.prompts.is_empty());
        for p in &out.prompts {
            let uniform = p.text.contains("school uniform");
            let bikini = p.text.contains("bikini");
            assert!(uniform ^ bikini, "mixed two looks: {}", p.text);
            // ...and the facial fragment has to come from the same side.
            if uniform {
                assert!(p.text.contains("smile") && !p.text.contains("blush"), "{}", p.text);
            }
        }
    }

    #[test]
    fn same_seed_same_batch_different_seed_different_batch() {
        let (corpus, sets) = two_looks();
        let a = generate_bundles(corpus.clone(), sets.clone(), vec![1, 2], opts(10, 4));
        let b = generate_bundles(corpus.clone(), sets.clone(), vec![1, 2], opts(10, 4));
        let texts = |r: &BundleRunResult| r.prompts.iter().map(|p| p.text.clone()).collect::<Vec<_>>();
        assert_eq!(texts(&a), texts(&b));

        let mut other = opts(10, 4);
        other.seed = 7;
        let c = generate_bundles(corpus, sets, vec![1, 2], other);
        assert_ne!(texts(&a), texts(&c));
    }

    #[test]
    fn output_is_bounded_and_free_of_duplicates() {
        let (corpus, sets) = two_looks();
        let out = generate_bundles(corpus, sets, vec![1, 2], opts(500, 4));
        // The corpus cannot fill 500, and the sampler stops rather than spinning.
        assert!(out.prompts.len() <= 500);
        let distinct: HashSet<&str> = out.prompts.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(distinct.len(), out.prompts.len());
    }

    #[test]
    fn register_weights_steer_the_mix() {
        let mut corpus = Vec::new();
        let mut sets = Vec::new();
        for i in 0..20 {
            corpus.push(format!("school uniform, classroom, smile, a{i}"));
            sets.push(set("daily", &["school uniform"], &["smile"]));
            corpus.push(format!("nude, bed, blush, b{i}"));
            sets.push(set("explicit", &["nude"], &["blush"]));
        }
        let mut o = opts(40, 4);
        o.register_weights = vec![
            RegisterWeight { name: "daily".into(), weight: 1.0 },
            RegisterWeight { name: "explicit".into(), weight: 0.0 },
        ];
        let out = generate_bundles(corpus, sets, vec![1, 2], o);
        assert!(!out.prompts.is_empty());
        for p in &out.prompts {
            assert!(!p.text.contains("nude"), "explicit leaked at weight 0: {}", p.text);
        }
        let explicit = out.stats.registers.iter().find(|r| r.name == "explicit").unwrap();
        assert_eq!(explicit.prompts, 0);
        assert!(explicit.lines > 0, "the register still exists, it just was not drawn from");
    }

    /// Weights govern the whole mix or none of it. Naming one register and leaving the
    /// other to a corpus-sized fallback used to put a slider reading 100 against a
    /// line-count of thousands, so raising it to maximum *lowered* that register's share.
    #[test]
    fn a_partial_weight_list_does_not_mix_scales() {
        let mut corpus = Vec::new();
        let mut sets = Vec::new();
        for i in 0..40 {
            corpus.push(format!("nude, bed, blush, b{i}"));
            sets.push(set("explicit", &["nude"], &["blush"]));
        }
        for i in 0..400 {
            corpus.push(format!("school uniform, classroom, smile, a{i}"));
            sets.push(set("daily", &["school uniform"], &["smile"]));
        }
        // Only `explicit` named, and turned up. The 400-line `daily` register must not
        // drown it out on the strength of its line count.
        let mut o = opts(40, 4);
        o.register_weights = vec![RegisterWeight { name: "explicit".into(), weight: 100.0 }];
        let out = generate_bundles(corpus, sets, vec![1, 2], o);
        assert!(!out.prompts.is_empty());
        for p in &out.prompts {
            assert!(p.text.contains("nude"), "daily leaked in unnamed: {}", p.text);
        }
    }

    #[test]
    fn no_weights_follows_the_corpus() {
        // Each register needs enough *fragment* variety for a proportion to be visible:
        // output is de-duplicated, so a register whose bundles can only spell one prompt
        // contributes one prompt however heavily it is weighted.
        let mut corpus = Vec::new();
        let mut sets = Vec::new();
        for i in 0..10 {
            let (c, f) = (format!("nude{i}"), format!("blush{i}"));
            corpus.push(format!("{c}, bed, {f}"));
            sets.push(set("explicit", &[&c], &[&f]));
        }
        for i in 0..90 {
            let (c, f) = (format!("uniform{i}"), format!("smile{i}"));
            corpus.push(format!("{c}, classroom, {f}"));
            sets.push(set("daily", &[&c], &[&f]));
        }
        let out = generate_bundles(corpus, sets, vec![1, 2], opts(400, 4));
        let daily = out.stats.registers.iter().find(|r| r.name == "daily").unwrap();
        let drawn: usize = out.stats.registers.iter().map(|r| r.prompts).sum();
        // 90 of 100 source lines are daily, so most of the batch should be too. Loose
        // bounds: this asserts the proportion is followed, not an exact sample.
        let share = daily.prompts as f64 / drawn.max(1) as f64;
        assert!((0.75..=0.99).contains(&share), "daily share was {share}");
    }

    #[test]
    fn duplicate_corpus_lines_are_reported_and_removed() {
        let corpus: Vec<String> = std::iter::repeat("school uniform, smile, classroom".to_string())
            .take(10)
            .chain(std::iter::once("bikini, blush, beach".to_string()))
            .collect();
        let sets: Vec<FragmentSetIn> = std::iter::repeat(set("daily", &["school uniform"], &["smile"]))
            .take(10)
            .chain(std::iter::once(set("daily", &["bikini"], &["blush"])))
            .collect();
        let out = generate_bundles(corpus, sets, vec![1, 2], opts(5, 3));
        assert_eq!(out.stats.corpus_lines, 11);
        assert_eq!(out.stats.distinct_lines, 2);
        assert!((out.stats.duplicate_rate - 9.0 / 11.0).abs() < 0.01);
    }

    #[test]
    fn must_include_leads_every_prompt() {
        let (corpus, sets) = two_looks();
        let mut o = opts(8, 4);
        o.must_include = vec!["1girl".into(), "masterpiece".into()];
        let out = generate_bundles(corpus, sets, vec![1, 2], o);
        assert!(!out.prompts.is_empty());
        for p in &out.prompts {
            assert!(p.text.starts_with("1girl, masterpiece,"), "{}", p.text);
        }
    }

    #[test]
    fn stats_describe_the_batch_that_was_returned() {
        let (corpus, sets) = two_looks();
        let out = generate_bundles(corpus, sets, vec![1, 2], opts(20, 4));
        let s = &out.stats;
        assert_eq!(s.registers.len(), 1);
        assert_eq!(s.registers[0].prompts, out.prompts.len());
        assert!(s.avg_tags > 0.0);
        assert!((0.0..=1.0).contains(&s.novelty));
        assert!(s.reachable >= 1.0);
    }
}
