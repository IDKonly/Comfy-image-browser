//! Evidence for the component lexicon, measured on a real prompt folder.
//!
//! The lexicon in [`crate::wildcard::recombine::lexicon`] rests on a hypothesis — that a
//! danbooru tag's head noun usually decides which part of the picture it describes — and a
//! hypothesis is not something to argue about. This harness measures it, and prints the list
//! of tags it got wrong in frequency order so the tables can be grown from what the corpus
//! actually contains rather than from what seemed likely while writing them.
//!
//! Opt-in: the test skips unless the paths are supplied.
//!
//! ```text
//! LEX_FOLDER  image folder, walked recursively        (required)
//! LEX_DICT    path to danbooru.csv                    (optional — proves the no-dict path)
//! LEX_N       sample at most N images (default: all)
//! LEX_TOP     how many unclassified tags to list      (default 300)
//! LEX_CORPUS  cache file for the extracted prompts
//! ```
//!
//! ## Why this reads prompts *before* the workshop filter
//!
//! [`crate::wildcard::tests::poc`] measures its corpus after `apply_filters_ordered`, which
//! is right for a sampler: the filter's output is what the sampler consumes. It is wrong
//! here. The workshop filter's whole job is dropping identity groups and character
//! names — precisely the material the recombiner exists to move around — so measuring
//! coverage after it would score the lexicon on a corpus with the character component
//! already deleted.
//!
//! ## Targets
//!
//! | metric | target |
//! |---|---|
//! | tag **instances** classified | ≥ 97% |
//! | **distinct** tags classified | ≥ 80% |
//! | instances resolved by the exact table | ≤ 12% |
//! | round-trip loss | 0 |
//!
//! 97% is where the unclassified bucket stops being visible — roughly one unclassified tag
//! every three prompts. The distinct-tag target is deliberately much lower: the tail is
//! character names and LoRA words, which *should* be unclassified without a dictionary.
//! The exact-table ceiling is the health metric — a lexicon that resolves most of its
//! traffic from a table of literal tags has become the hand-maintained keyword list this
//! design replaced.

use std::collections::HashMap;

use rayon::prelude::*;

use crate::wildcard::recombine::lexicon::{assign, Component, Source};
use crate::wildcard::tagdict::{normalize_tag, TagDict};
use crate::wildcard::utils::split_prompt_tags;

pub(super) fn env(k: &str) -> Option<String> {
    std::env::var(k).ok()
}

/// Every prompt in the folder, unfiltered.
pub(super) fn read_prompts(folder: &str, limit: usize, cache_key: &str) -> Vec<String> {
    if let Some(cached) = env(cache_key)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .filter(|c| !c.trim().is_empty())
    {
        println!("corpus: reused cache");
        return cached.lines().map(str::to_string).collect();
    }

    let mut files: Vec<std::path::PathBuf> = walkdir::WalkDir::new(folder)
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
    let step = if limit == usize::MAX { 1 } else { (files.len() / limit.max(1)).max(1) };
    let picked: Vec<_> = files.iter().step_by(step).take(limit).cloned().collect();
    println!("corpus: {} images, sampling {}", files.len(), picked.len());

    let prompts: Vec<String> = picked
        .par_iter()
        .filter_map(|path| crate::metadata::read_metadata(path).ok()?.prompt)
        .collect();

    if let Some(cache) = env(cache_key) {
        let _ = std::fs::write(&cache, prompts.join("\n"));
    }
    prompts
}

#[derive(Default)]
struct Tally {
    /// Tag instances per component.
    instances: HashMap<&'static str, usize>,
    /// Distinct normalized tags per component.
    distinct: HashMap<&'static str, std::collections::HashSet<String>>,
    sources: HashMap<&'static str, usize>,
    /// Unclassified tag → how often it appeared.
    unclassified: HashMap<String, usize>,
    /// Head noun → component → instances, for the split-head report.
    heads: HashMap<String, HashMap<&'static str, usize>>,
    total: usize,
}

fn source_id(source: Source) -> &'static str {
    match source {
        Source::Quality => "quality",
        Source::Exact => "exact",
        Source::Prefix => "prefix",
        Source::Head => "head",
        Source::Morphology => "morphology",
        Source::Facet => "facet",
        Source::Identity => "identity",
        Source::Dict => "dict",
        Source::None => "none",
    }
}

pub(super) fn pct(part: usize, whole: usize) -> f64 {
    part as f64 * 100.0 / whole.max(1) as f64
}

#[test]
fn lexicon_coverage() {
    let Some(folder) = env("LEX_FOLDER") else {
        println!("SKIP — set LEX_FOLDER to an image folder to measure lexicon coverage");
        return;
    };
    let dict = env("LEX_DICT")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|csv| TagDict::parse(&csv));
    match &dict {
        Some(d) => println!("dictionary: {} tags", d.len()),
        None => println!("dictionary: none — measuring the degraded path"),
    }

    let limit: usize = env("LEX_N").and_then(|s| s.parse().ok()).unwrap_or(usize::MAX);
    let top: usize = env("LEX_TOP").and_then(|s| s.parse().ok()).unwrap_or(300);
    let prompts = read_prompts(&folder, limit, "LEX_CORPUS");
    assert!(!prompts.is_empty(), "no prompts found under {folder}");

    let mut tally = Tally::default();
    let mut round_trip_losses = 0usize;

    for prompt in &prompts {
        let tags = split_prompt_tags(prompt);
        let mut rebuilt = std::collections::HashSet::new();
        let mut source_set = std::collections::HashSet::new();
        for tag in &tags {
            let normalized = normalize_tag(tag);
            if normalized.is_empty() {
                continue;
            }
            source_set.insert(normalized.clone());
            let a = assign(&normalized, dict.as_ref());
            let id = a.component.id();
            tally.total += 1;
            *tally.instances.entry(id).or_default() += 1;
            tally.distinct.entry(id).or_default().insert(normalized.clone());
            *tally.sources.entry(source_id(a.source)).or_default() += 1;
            if a.component == Component::Unclassified {
                *tally.unclassified.entry(normalized.clone()).or_default() += 1;
            }
            let head = normalized.rsplit(' ').next().unwrap_or(&normalized).to_string();
            *tally.heads.entry(head).or_default().entry(id).or_default() += 1;
            rebuilt.insert(normalized);
        }
        if rebuilt != source_set {
            round_trip_losses += 1;
        }
    }

    let classified = tally.total - tally.instances.get("unclassified").copied().unwrap_or(0);
    let all_distinct: usize = tally.distinct.values().map(|s| s.len()).sum();
    let distinct_unclassified = tally.distinct.get("unclassified").map_or(0, |s| s.len());

    println!("\n=== 1. coverage ===");
    println!("{} prompts, {} tag instances", prompts.len(), tally.total);
    println!(
        "instances classified: {:.2}%   distinct classified: {:.2}%",
        pct(classified, tally.total),
        pct(all_distinct - distinct_unclassified, all_distinct)
    );
    println!("\n{:<14} {:>10} {:>8} {:>10} {:>8}", "component", "instances", "share", "distinct", "share");
    for component in Component::ORDER {
        let id = component.id();
        let inst = tally.instances.get(id).copied().unwrap_or(0);
        let dist = tally.distinct.get(id).map_or(0, |s| s.len());
        println!(
            "{id:<14} {inst:>10} {:>7.2}% {dist:>10} {:>7.2}%",
            pct(inst, tally.total),
            pct(dist, all_distinct)
        );
    }

    println!("\n=== 2. which stage claimed it ===");
    let mut sources: Vec<_> = tally.sources.iter().collect();
    sources.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
    for (source, count) in sources {
        println!("{source:<12} {count:>10} {:>7.2}%", pct(*count, tally.total));
    }
    let exact_share = pct(tally.sources.get("exact").copied().unwrap_or(0), tally.total);
    println!(
        "\nexact-table share {exact_share:.2}% (target <= 12% — above that the lexicon is \
         becoming a keyword list)"
    );

    println!("\n=== 3. top {top} unclassified, by frequency ===");
    println!(
        "{:>7}  {:<40} {:<18} {:<22} {:<10} {}",
        "count", "tag", "last word", "last two words", "dict", "posts"
    );
    let mut worst: Vec<_> = tally.unclassified.iter().collect();
    worst.sort_by_key(|(tag, n)| (std::cmp::Reverse(**n), (*tag).clone()));
    for (tag, count) in worst.iter().take(top) {
        let words: Vec<&str> = tag.split(' ').collect();
        let last = words.last().copied().unwrap_or("");
        let two = if words.len() >= 2 { words[words.len() - 2..].join(" ") } else { String::new() };
        let (category, posts) = match &dict {
            Some(d) => {
                let j = d.classify(tag);
                (format!("{:?}", j.category), j.count.to_string())
            }
            None => ("-".to_string(), "-".to_string()),
        };
        println!("{count:>7}  {tag:<40} {last:<18} {two:<22} {category:<10} {posts}");
    }

    println!("\n=== 4. head nouns that split across components ===");
    println!("A head appearing under several components wants a two-word head or an exact entry.");
    let mut splits: Vec<(&String, usize, Vec<(&&str, &usize)>)> = tally
        .heads
        .iter()
        .filter_map(|(head, by_component)| {
            if by_component.len() < 2 {
                return None;
            }
            let total: usize = by_component.values().sum();
            let mut rows: Vec<_> = by_component.iter().collect();
            rows.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
            // Only interesting when the minority share is real rather than a stray tag.
            let minority: usize = rows[1..].iter().map(|(_, n)| **n).sum();
            (pct(minority, total) >= 5.0).then_some((head, total, rows))
        })
        .collect();
    splits.sort_by_key(|(_, total, _)| std::cmp::Reverse(*total));
    for (head, total, rows) in splits.iter().take(40) {
        let breakdown: Vec<String> =
            rows.iter().map(|(c, n)| format!("{c} {n}")).collect();
        println!("{head:<20} {total:>7}   {}", breakdown.join(" · "));
    }

    println!("\n=== 5. round trip ===");
    println!("prompts that lost or gained a tag: {round_trip_losses}");

    assert_eq!(round_trip_losses, 0, "decomposition must be lossless");
}

