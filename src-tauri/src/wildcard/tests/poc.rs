//! Benchmark: does correlating the draws across subset files produce more plausible
//! prompts than drawing each file independently?
//!
//! The pipeline writes one file per (register, subset) and the ComfyUI template
//! concatenates one uniformly random line from each. Nothing ties the clothes fragment
//! from image A to the facial fragment from image B, so the assembled prompt is a
//! collage of unrelated looks. This measures that, and two ways of fixing it.
//!
//! Schemes compared, each sampled 3000 times over the same corpus:
//!
//! - `baseline`  — today's scheme: independent uniform draw per subset file.
//! - `cluster`   — hard-cluster a register's lines by tag overlap (Jaccard >= POC_T),
//!                 emit one line per cluster holding a frequency-weighted alternation
//!                 per subset. Coherent, but every line without a close neighbour is
//!                 dropped.
//! - `neighbour` — one bundle per source line: itself plus its POC_K nearest
//!                 neighbours. 100% coverage, bundles overlap, so far more of the
//!                 corpus stays reachable.
//! - `oracle`    — replay a whole source line verbatim. The ceiling for coherence and
//!                 the floor for novelty; it is here to bound the other two.
//!
//! Metrics, all against a co-occurrence index built from the same corpus:
//!
//! - `coherence`      mean PMI over every tag pair in the prompt — how much the result
//!                    looks like something this corpus would actually contain.
//! - `contradictions` pairs of individually-common tags (df >= 20) that the corpus has
//!                    NEVER put together. The concrete cost of independent draws.
//! - `distinct` / `verbatim` — the control. A scheme could win on coherence simply by
//!                    reproducing source lines, so these have to be read together with it.
//!
//! Measured on 1436 `daily` lines from a real 7138-image folder:
//!
//! ```text
//!   scheme           coherence  contradictions  distinct  verbatim  combinations
//!   baseline           +0.273        5.00        100.0%     0.0%     --
//!   cluster t=0.30     +0.527        0.80         56.1%    17.4%     8k  (21% coverage)
//!   cluster t=0.20     +0.377        2.06         90.8%     5.9%     80k (69% coverage)
//!   neighbour k=3      +0.390        1.31         91.9%    11.1%     64k
//!   neighbour k=5      +0.376        1.64         97.6%     4.6%     208k
//!   neighbour k=8      +0.359        1.95         99.0%     2.7%     671k
//!   neighbour k=16     +0.333        2.48         99.9%     0.6%     4.2M
//!   oracle             +0.400        0.00         39.8%   100.0%     --
//! ```
//!
//! `neighbour` with k around 5 buys a 38% coherence gain and a 67% cut in
//! contradictions while keeping 97.6% of draws distinct — the gain is not coming from
//! copying the source.
//!
//! Opt-in: the test skips unless every path is supplied.
//! Env: POC_FOLDER, POC_DICT, POC_SETTINGS, POC_CLASSIFIER, POC_N, POC_T, POC_K
use std::collections::{HashMap, HashSet};

use rayon::prelude::*;

use crate::wildcard::classifier::{
    classify_prompts, classify_registers, ClassifierSubset, RegisterDef, WordGroup,
};
use crate::wildcard::filter::{apply_filters_ordered, FilterContext};
use crate::wildcard::tagdict::TagDict;
use crate::wildcard::types::WildcardFilter;
use crate::wildcard::utils::{split_prompt_tags, Rng};

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok()
}

// ---------------------------------------------------------------- co-occurrence

struct Cooc {
    ids: HashMap<String, u32>,
    df: Vec<u32>,
    pair: HashMap<(u32, u32), u32>,
    n: f64,
}

impl Cooc {
    fn build(lines: &[Vec<String>]) -> Self {
        let mut ids = HashMap::new();
        let mut df: Vec<u32> = Vec::new();
        let mut pair: HashMap<(u32, u32), u32> = HashMap::new();
        for tags in lines {
            let mut seen = HashSet::new();
            let mut line_ids = Vec::new();
            for t in tags {
                let next = ids.len() as u32;
                let id = *ids.entry(t.clone()).or_insert(next);
                if id as usize >= df.len() {
                    df.push(0);
                }
                if seen.insert(id) {
                    line_ids.push(id);
                    df[id as usize] += 1;
                }
            }
            for i in 0..line_ids.len() {
                for j in (i + 1)..line_ids.len() {
                    let (a, b) = (line_ids[i], line_ids[j]);
                    *pair.entry(if a < b { (a, b) } else { (b, a) }).or_insert(0) += 1;
                }
            }
        }
        Cooc { ids, df, pair, n: lines.len().max(1) as f64 }
    }

    fn id(&self, t: &str) -> Option<u32> {
        self.ids.get(t).copied()
    }

    fn cooc(&self, a: u32, b: u32) -> u32 {
        *self.pair.get(&if a < b { (a, b) } else { (b, a) }).unwrap_or(&0)
    }

    fn pmi(&self, a: u32, b: u32) -> f64 {
        let c = self.cooc(a, b);
        if c < 3 {
            return 0.0;
        }
        (c as f64 * self.n / (self.df[a as usize] as f64 * self.df[b as usize] as f64)).ln()
    }

    /// Mean PMI over every pair in the prompt — "how much does this look like something
    /// the corpus would actually contain".
    fn coherence(&self, tags: &[String]) -> f64 {
        let ids: Vec<u32> = tags.iter().filter_map(|t| self.id(t)).collect();
        if ids.len() < 2 {
            return 0.0;
        }
        let mut sum = 0.0;
        let mut n = 0.0;
        for i in 0..ids.len() {
            for j in (i + 1)..ids.len() {
                sum += self.pmi(ids[i], ids[j]);
                n += 1.0;
            }
        }
        sum / n
    }

    /// Pairs of individually-common tags the corpus has NEVER put together. A prompt
    /// containing one is asking for something the user has never actually generated.
    fn contradictions(&self, tags: &[String]) -> u32 {
        let ids: Vec<u32> = tags.iter().filter_map(|t| self.id(t)).collect();
        let mut hits = 0;
        for i in 0..ids.len() {
            for j in (i + 1)..ids.len() {
                let (a, b) = (ids[i], ids[j]);
                if a == b {
                    continue;
                }
                if self.df[a as usize] >= 20 && self.df[b as usize] >= 20 && self.cooc(a, b) == 0 {
                    hits += 1;
                }
            }
        }
        hits
    }
}

// ---------------------------------------------------------------- helpers

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = (a.len() + b.len()) as f64 - inter;
    if union <= 0.0 { 0.0 } else { inter / union }
}

fn pick_weighted(rng: &mut Rng, weights: &[usize]) -> usize {
    let total: usize = weights.iter().sum();
    if total == 0 {
        return 0;
    }
    let mut r = (rng.next_f64() * total as f64) as usize;
    for (i, w) in weights.iter().enumerate() {
        if r < *w {
            return i;
        }
        r -= *w;
    }
    weights.len() - 1
}

/// One source line, split into per-subset fragments.
struct Line {
    all: Vec<String>,
    set: HashSet<String>,
    /// Fragment text per subset slot; empty when this line had nothing there.
    frags: Vec<String>,
}

#[test]
fn poc_look_bundles() {
    let (Some(folder), Some(dict_path), Some(settings), Some(classifier)) = (
        env("POC_FOLDER"),
        env("POC_DICT"),
        env("POC_SETTINGS"),
        env("POC_CLASSIFIER"),
    ) else {
        println!("SKIP");
        return;
    };

    let dict = TagDict::parse(&std::fs::read_to_string(&dict_path).unwrap());
    let sraw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    let mut filter: WildcardFilter = serde_json::from_value(sraw["workshop_filter"].clone()).unwrap();
    filter.preserve_order = true; // one cleaned line per source image

    let craw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&classifier).unwrap()).unwrap();
    let subsets: Vec<ClassifierSubset> = serde_json::from_value(craw["subsets"].clone()).unwrap();
    let word_groups: Vec<WordGroup> =
        serde_json::from_value(craw["wordGroups"].clone()).unwrap_or_default();

    // The registers the app's "Add defaults" seeds.
    let reg = |id, name: &str, kw: &[&str], fb| RegisterDef {
        id,
        name: name.to_string(),
        keywords: kw.iter().map(|s| s.to_string()).collect(),
        exclude_keywords: vec![],
        is_fallback: fb,
    };
    let registers = vec![
        reg(1, "explicit", &[
            "sex", "penetration", "cum", "ejaculation", "fellatio", "cunnilingus",
            "masturbation", "vaginal", "anal", "hetero", "dildo", "object insertion",
            "paizuri", "handjob", "gangbang",
        ], false),
        reg(2, "exposure", &[
            "nude", "nudity", "naked", "topless", "bottomless", "nipple", "areola",
            "penis", "pussy", "vagina", "anus", "clitoris", "testicle", "pubic",
            "ahegao", "cameltoe", "no panties", "no bra", "nsfw",
        ], false),
        reg(3, "daily", &[], true),
    ];

    // ---- read + clean ------------------------------------------------------
    let n: usize = env("POC_N").and_then(|s| s.parse().ok()).unwrap_or(usize::MAX);
    // Recursive: the interesting registers live in subfolders (an `nsfw/` sibling holds
    // most of the explicit and exposure material, and sampling only the top level left
    // those two registers on 150 and 222 lines).
    let mut files: Vec<std::path::PathBuf> = walkdir::WalkDir::new(&folder)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .filter(|p| {
            p.extension().map_or(false, |e| {
                let e = e.to_string_lossy().to_lowercase();
                e == "png" || e == "webp" || e == "jpg" || e == "jpeg"
            })
        })
        .collect();
    files.sort();
    let step = if n == usize::MAX { 1 } else { (files.len() / n.max(1)).max(1) };
    let ctx = FilterContext::new(Some(&dict), None);
    let picked: Vec<_> = files.iter().step_by(step).take(n).cloned().collect();
    // A cached corpus short-circuits the expensive half, so sweeping k is cheap.
    let cached = env("POC_CORPUS")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .filter(|c| !c.trim().is_empty());
    let cleaned: Vec<String> = match cached {
        Some(c) => {
            println!("corpus: reused cache");
            c.lines().map(|l| l.to_string()).collect()
        }
        None => picked
            .par_iter()
            .filter_map(|path| {
                let meta = crate::metadata::read_metadata(path).ok()?;
                let p = meta.prompt?;
                let kept = apply_filters_ordered(split_prompt_tags(&p), &filter, ctx);
                if kept.len() >= 4 { Some(kept.join(", ")) } else { None }
            })
            .collect(),
    };
    let raw_count = cleaned.len();
    // Distinct lines only, which is what the pipeline's own `removeDuplicates` does. It
    // matters more than it looks: a corpus generated in batches repeats whole prompts, and
    // a bundle whose neighbours are all copies of each other has nothing to alternate.
    let cleaned: Vec<String> = if env("POC_DEDUP").as_deref() == Some("0") {
        cleaned
    } else {
        let mut seen = HashSet::new();
        cleaned.into_iter().filter(|l| seen.insert(l.clone())).collect()
    };
    println!(
        "corpus: {} cleaned lines from {} files -> {} distinct ({:.0}% were repeats)",
        raw_count,
        files.len(),
        cleaned.len(),
        (raw_count - cleaned.len()) as f64 * 100.0 / raw_count.max(1) as f64
    );
    // Reading and cleaning 20k images dominates the run; cache it so a k sweep costs
    // only the clustering.
    if let Some(cache) = env("POC_CORPUS") {
        let _ = std::fs::write(&cache, cleaned.join("\n"));
    }

    // ---- classify ----------------------------------------------------------
    let reg_ids = classify_registers(cleaned.clone(), registers.clone());
    let results = classify_prompts(cleaned.clone(), subsets.clone(), word_groups);
    // Slot order: the preset's subsets, then "unclassified" (id 0) last.
    let mut slots: Vec<u64> = subsets.iter().map(|s| s.id).collect();
    slots.push(0);
    let slot_names: Vec<String> = (0..subsets.len())
        .map(|i| format!("subset{}", i + 1))
        .chain(std::iter::once("unclassified".to_string()))
        .collect();

    let mut lines: Vec<Line> = Vec::with_capacity(cleaned.len());
    for (i, r) in results.iter().enumerate() {
        let frags: Vec<String> = slots
            .iter()
            .map(|id| {
                r.data
                    .iter()
                    .find(|d| d.id == *id)
                    .map(|d| d.matches.join(", "))
                    .unwrap_or_default()
            })
            .collect();
        let all: Vec<String> = split_prompt_tags(&cleaned[i])
            .into_iter()
            .map(|t| t.trim().to_lowercase())
            .collect();
        let set: HashSet<String> = all.iter().cloned().collect();
        lines.push(Line { all, set, frags });
    }

    let cooc = Cooc::build(&lines.iter().map(|l| l.all.clone()).collect::<Vec<_>>());
    println!("slots: {:?}", slot_names);

    // When POC_OUT is set the run also writes the artefacts: the wildcard file the
    // scheme would emit, and expanded prompts from both schemes for side-by-side
    // evaluation. Registers contribute in proportion to their share of the corpus, which
    // is what the pipeline's own output distribution looks like.
    let out_dir = env("POC_OUT");
    let want: usize = env("POC_PROMPTS").and_then(|s| s.parse().ok()).unwrap_or(2000);
    let mut out_bundles: Vec<String> = Vec::new();
    let mut out_neighbour: Vec<String> = Vec::new();
    let mut out_baseline: Vec<String> = Vec::new();

    // ---- per register ------------------------------------------------------
    for r in &registers {
        let idx: Vec<usize> = (0..lines.len()).filter(|&i| reg_ids[i] == r.id).collect();
        if idx.len() < 50 {
            println!("\n[{}] {} lines — skipped", r.name, idx.len());
            continue;
        }
        println!("\n================ register '{}' ({} lines) ================", r.name, idx.len());

        // BASELINE: one file per subset, drawn independently.
        let mut pools: Vec<Vec<String>> = vec![Vec::new(); slots.len()];
        for &i in &idx {
            for (s, f) in lines[i].frags.iter().enumerate() {
                if !f.is_empty() {
                    pools[s].push(f.clone());
                }
            }
        }
        for (s, p) in pools.iter().enumerate() {
            println!("  baseline file {:<14} {} lines", slot_names[s], p.len());
        }

        // PROPOSAL: greedy leader clustering on tag overlap, then per-cluster weighted
        // alternations per subset.
        let threshold: f64 = env("POC_T").and_then(|s| s.parse().ok()).unwrap_or(0.30);
        let mut medoids: Vec<usize> = Vec::new();
        let mut members: Vec<Vec<usize>> = Vec::new();
        for &i in &idx {
            let mut best = (0.0f64, usize::MAX);
            for (c, &m) in medoids.iter().enumerate() {
                let s = jaccard(&lines[i].set, &lines[m].set);
                if s > best.0 {
                    best = (s, c);
                }
            }
            if best.0 >= threshold && best.1 != usize::MAX {
                members[best.1].push(i);
            } else {
                medoids.push(i);
                members.push(vec![i]);
            }
        }
        // A cluster of one or two offers no mixing; keep the ones that do.
        let mut keep: Vec<usize> = (0..members.len()).filter(|&c| members[c].len() >= 3).collect();
        if keep.is_empty() {
            keep = (0..members.len()).collect();
        }
        let covered: usize = keep.iter().map(|&c| members[c].len()).sum();
        println!(
            "  proposal: {} clusters, {} kept (>=3 members) covering {:.0}% of lines, threshold {:.2}",
            members.len(), keep.len(), covered as f64 * 100.0 / idx.len() as f64, threshold
        );

        // Per cluster, per slot: distinct fragment -> count (the `{}` weights).
        let bundles: Vec<Vec<Vec<(String, usize)>>> = keep
            .iter()
            .map(|&c| {
                (0..slots.len())
                    .map(|s| {
                        let mut m: HashMap<String, usize> = HashMap::new();
                        for &i in &members[c] {
                            let f = &lines[i].frags[s];
                            if !f.is_empty() {
                                *m.entry(f.clone()).or_insert(0) += 1;
                            }
                        }
                        let mut v: Vec<(String, usize)> = m.into_iter().collect();
                        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                        v
                    })
                    .collect()
            })
            .collect();
        let cluster_sizes: Vec<usize> = keep.iter().map(|&c| members[c].len()).collect();
        let options: usize = bundles.iter().map(|b| b.iter().map(|s| s.len()).sum::<usize>()).sum();
        let combos: f64 = bundles
            .iter()
            .map(|b| b.iter().map(|s| s.len().max(1) as f64).product::<f64>())
            .sum();
        println!(
            "  proposal: 1 file, {} lines, {} alternation options, ~{:.0} reachable combinations",
            bundles.len(), options, combos
        );

        // ---- sample and score ---------------------------------------------
        let draws: usize = 3000;
        let source_sets: HashSet<String> = idx
            .iter()
            .map(|&i| {
                let mut v = lines[i].all.clone();
                v.sort();
                v.dedup();
                v.join(",")
            })
            .collect();

        let score = |name: &str, samples: &[Vec<String>]| {
            let mut coh = 0.0;
            let mut contra = 0.0;
            let mut copies = 0usize;
            let mut distinct: HashSet<String> = HashSet::new();
            for s in samples {
                coh += cooc.coherence(s);
                contra += cooc.contradictions(s) as f64;
                let mut k = s.clone();
                k.sort();
                k.dedup();
                let key = k.join(",");
                if source_sets.contains(&key) {
                    copies += 1;
                }
                distinct.insert(key);
            }
            let n = samples.len() as f64;
            println!(
                "  {:<9} coherence {:+.4}  contradictions/prompt {:5.2}  distinct {:5.1}%  verbatim {:5.1}%  avg tags {:.1}",
                name,
                coh / n,
                contra / n,
                distinct.len() as f64 * 100.0 / n,
                copies as f64 * 100.0 / n,
                samples.iter().map(|s| s.len()).sum::<usize>() as f64 / n,
            );
        };

        let to_tags = |parts: &[String]| -> Vec<String> {
            let joined = parts
                .iter()
                .filter(|p| !p.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            let mut seen = HashSet::new();
            split_prompt_tags(&joined)
                .into_iter()
                .map(|t| t.trim().to_lowercase())
                .filter(|t| seen.insert(t.clone()))
                .collect()
        };

        let mut rng = Rng(0xC0FFEE);
        let baseline: Vec<Vec<String>> = (0..draws)
            .map(|_| {
                let parts: Vec<String> = pools
                    .iter()
                    .map(|p| {
                        if p.is_empty() {
                            String::new()
                        } else {
                            p[(rng.next_f64() * p.len() as f64) as usize % p.len()].clone()
                        }
                    })
                    .collect();
                to_tags(&parts)
            })
            .collect();

        let mut rng = Rng(0xC0FFEE);
        let proposal: Vec<Vec<String>> = (0..draws)
            .map(|_| {
                let c = pick_weighted(&mut rng, &cluster_sizes);
                let parts: Vec<String> = (0..slots.len())
                    .map(|s| {
                        let opts = &bundles[c][s];
                        if opts.is_empty() {
                            return String::new();
                        }
                        let w: Vec<usize> = opts.iter().map(|o| o.1).collect();
                        opts[pick_weighted(&mut rng, &w)].0.clone()
                    })
                    .collect();
                to_tags(&parts)
            })
            .collect();

        // PROPOSAL 2 — "neighbourhood bundles". Hard clustering throws away every line
        // that has no close neighbour, which above was 79% of them. Instead give EVERY
        // line its own bundle: itself plus its k nearest neighbours. Coverage is total,
        // bundles overlap (so more combinations survive), and each is coherent by
        // construction because it is built around one real line.
        let k: usize = env("POC_K").and_then(|s| s.parse().ok()).unwrap_or(8);
        // O(n^2) over the register, so it runs across cores. Keeping only the top k
        // means a bounded heap rather than sorting every distance.
        let nbr_bundles: Vec<Vec<Vec<(String, usize)>>> = idx
            .par_iter()
            .map(|&i| {
                let mut best: Vec<(f64, usize)> = Vec::with_capacity(k + 1);
                for &j in &idx {
                    if j == i {
                        continue;
                    }
                    let sim = jaccard(&lines[i].set, &lines[j].set);
                    if best.len() < k {
                        best.push((sim, j));
                        if best.len() == k {
                            best.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
                        }
                    } else if sim > best[0].0 {
                        best[0] = (sim, j);
                        best.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
                    }
                }
                let mut group: Vec<usize> = vec![i];
                group.extend(best.iter().map(|(_, j)| *j));
                (0..slots.len())
                    .map(|s| {
                        let mut m: HashMap<String, usize> = HashMap::new();
                        for &g in &group {
                            let f = &lines[g].frags[s];
                            if !f.is_empty() {
                                *m.entry(f.clone()).or_insert(0) += 1;
                            }
                        }
                        let mut v: Vec<(String, usize)> = m.into_iter().collect();
                        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                        v
                    })
                    .collect()
            })
            .collect();
        let nbr_combos: f64 = nbr_bundles
            .iter()
            .map(|b| b.iter().map(|s| s.len().max(1) as f64).product::<f64>())
            .sum();
        println!(
            "  neighbour: 1 file, {} lines (100% coverage), k={}, ~{:.0} reachable combinations",
            nbr_bundles.len(), k, nbr_combos
        );

        let mut rng = Rng(0xC0FFEE);
        let oracle: Vec<Vec<String>> = (0..draws)
            .map(|_| {
                let i = idx[(rng.next_f64() * idx.len() as f64) as usize % idx.len()];
                lines[i].all.clone()
            })
            .collect();

        let mut rng = Rng(0xC0FFEE);
        let neighbour: Vec<Vec<String>> = (0..draws)
            .map(|_| {
                let c = (rng.next_f64() * nbr_bundles.len() as f64) as usize % nbr_bundles.len();
                let parts: Vec<String> = (0..slots.len())
                    .map(|s| {
                        let opts = &nbr_bundles[c][s];
                        if opts.is_empty() {
                            return String::new();
                        }
                        let w: Vec<usize> = opts.iter().map(|o| o.1).collect();
                        opts[pick_weighted(&mut rng, &w)].0.clone()
                    })
                    .collect();
                to_tags(&parts)
            })
            .collect();

        score("baseline", &baseline);
        score("cluster", &proposal);
        score("neighbour", &neighbour);
        score("oracle", &oracle);

        if out_dir.is_some() {
            // The wildcard file itself: one line per bundle, a frequency-weighted
            // alternation per subset. This is what the pipeline would write.
            for b in &nbr_bundles {
                let parts: Vec<String> = b
                    .iter()
                    .filter(|opts| !opts.is_empty())
                    .map(|opts| {
                        if opts.len() == 1 {
                            opts[0].0.clone()
                        } else {
                            let inner: Vec<String> = opts
                                .iter()
                                .map(|(t, c)| if *c > 1 { format!("{c}::{t}") } else { t.clone() })
                                .collect();
                            format!("{{{}}}", inner.join("|"))
                        }
                    })
                    .collect();
                if !parts.is_empty() {
                    out_bundles.push(format!("[{}] {}", r.name, parts.join(", ")));
                }
            }
            // Prompts, in proportion to this register's share of the corpus. Over-drawn
            // by a fifth so that de-duplication still leaves the requested count.
            let share = (want * idx.len() * 12 / 10) / lines.len().max(1);
            let take = share.max(24).min(draws);
            out_neighbour.extend(neighbour.iter().take(take).map(|s| s.join(", ")));
            out_baseline.extend(baseline.iter().take(take).map(|s| s.join(", ")));
            println!("  collected {} prompts for the output files", take);
        }

        if r.name == "daily" {
            println!("\n  --- 3 baseline draws ---");
            for s in baseline.iter().take(3) {
                println!("   {}", s.join(", "));
            }
            println!("  --- 3 neighbour-bundle draws ---");
            for s in neighbour.iter().take(3) {
                println!("   {}", s.join(", "));
            }
        }
    }

    if let Some(dir) = out_dir {
        std::fs::create_dir_all(&dir).unwrap();
        // Distinct prompts only: a duplicate is not a second thing to evaluate.
        let dedup = |v: Vec<String>| -> Vec<String> {
            let mut seen = HashSet::new();
            v.into_iter()
                .filter(|l| !l.trim().is_empty() && seen.insert(l.clone()))
                .collect()
        };
        let mut n_out = dedup(out_neighbour);
        let mut b_out = dedup(out_baseline);
        n_out.truncate(want);
        b_out.truncate(want);
        let write = |name: &str, lines: &[String]| {
            let path = format!("{dir}/{name}");
            std::fs::write(&path, lines.join("\n")).unwrap();
            println!("wrote {} ({} lines)", path, lines.len());
        };
        write("prompts_neighbour.txt", &n_out);
        write("prompts_baseline.txt", &b_out);
        write("wildcard_bundles.txt", &out_bundles);
    }
}
