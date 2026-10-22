//! The recombiner end to end, on a real folder.
//!
//! The unit tests prove each rule on a five-line fixture. This runs the whole thing over the
//! user's own corpus and prints what comes out, because the only real test of "does this
//! produce prompts worth generating" is reading them.
//!
//! ```text
//! LEX_FOLDER   image folder                       (required)
//! LEX_CORPUS   cache for the extracted prompts
//! LEX_DICT     danbooru.csv
//! LEX_N        sample cap
//! RUN_VARY     components to vary, comma separated (default: character)
//! RUN_PIN      a character block to force in, comma separated
//! RUN_COUNT    how many to produce                (default 12)
//! RUN_OUT      write every result to this file
//! RUN_REPLACE_UNCLASSIFIED  set to drop source names the dictionary does not know
//! RUN_DECOLOUR  set to strip outfit colours
//! RUN_RECOLOUR  set to put new ones back (needs RUN_DECOLOUR)
//! RUN_DONOR     0..1 — how often to copy a real outfit's palette (default 0.5)
//! RUN_OUTFIT_PIECES  set to refill the outfit's slots from other lines (clothing must vary)
//! RUN_KEEP_QUALITY  set to keep boosters, artists and LoRA syntax in the output
//! RUN_EXCLUDE   comma-separated tags to strip on the way in
//! ```

use crate::wildcard::recombine::colour::{DecolourOptions, RecolourOptions};
use crate::wildcard::recombine::swap::{recombine, RecombineOptions};
use crate::wildcard::tagdict::{normalize_tag, TagDict};
use crate::wildcard::utils::split_prompt_tags;

use super::lexicon::{env, read_prompts};

#[test]
fn recombine_a_real_folder() {
    let Some(folder) = env("LEX_FOLDER") else {
        println!("SKIP — set LEX_FOLDER to recombine a real folder");
        return;
    };
    let dict = env("LEX_DICT")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|csv| TagDict::parse(&csv));
    let limit: usize = env("LEX_N").and_then(|s| s.parse().ok()).unwrap_or(usize::MAX);
    let count: u32 = env("RUN_COUNT").and_then(|s| s.parse().ok()).unwrap_or(12);
    let vary: Vec<String> = env("RUN_VARY")
        .unwrap_or_else(|| "character".to_string())
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let pinned: Vec<String> = env("RUN_PIN")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let corpus = read_prompts(&folder, limit, "LEX_CORPUS");
    assert!(!corpus.is_empty(), "no prompts under {folder}");
    let corpus_for_baseline = corpus.clone();

    let result = recombine(
        corpus,
        RecombineOptions {
            count,
            seed: 42,
            vary: vary.clone(),
            pinned_character: pinned.clone(),
            pin_policy: Default::default(),
            independent_donors: false,
            outfit_pieces: env("RUN_OUTFIT_PIECES").is_some(),
            conflicts_enabled: true,
            disabled_rules: Vec::new(),
            enabled_extra_rules: Vec::new(),
            dedupe_corpus: true,
            replace_unclassified: env("RUN_REPLACE_UNCLASSIFIED").is_some(),
            keep_quality: env("RUN_KEEP_QUALITY").is_some(),
            exclude_tags: env("RUN_EXCLUDE")
                .unwrap_or_default()
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            decolour: DecolourOptions {
                enabled: env("RUN_DECOLOUR").is_some(),
                ..Default::default()
            },
            recolour: RecolourOptions {
                enabled: env("RUN_RECOLOUR").is_some(),
                donor_ratio: env("RUN_DONOR").and_then(|s| s.parse().ok()).unwrap_or(0.5),
                ..Default::default()
            },
            exclude_contains: Vec::new(),
            exclude_exceptions: Vec::new(),
            minor_tag_cap: 0,
            bindings: None,
        },
        dict.as_ref(),
    );

    let s = &result.stats;
    println!("\nvarying {vary:?}{}", if pinned.is_empty() { String::new() } else { format!(", pinned {pinned:?}") });
    println!(
        "corpus {} lines ({} distinct, {:.0}% repeats), coverage {:.1}%",
        s.corpus_lines,
        s.distinct_lines,
        s.duplicate_rate * 100.0,
        s.coverage * 100.0
    );
    println!(
        "produced {} — coherence {:+.3}, novelty {:.1}%, {:.2} conflicts resolved per prompt, \
         {:.2} contradictions left",
        result.prompts.len(),
        s.coherence,
        s.novelty * 100.0,
        s.conflicts_resolved,
        s.contradictions
    );

    // A contradiction count means nothing on its own: it grows with the square of the prompt
    // length, and these prompts are long. The only useful reading is against a random mix at
    // the same length, which is what this measures.
    let ceiling = random_mix_contradictions(&corpus_for_baseline, s.avg_tags, 42);
    println!(
        "scale: an untouched corpus line scores 0 by construction, {n} tags drawn at random score {ceiling:.0}. This batch is at {got:.0} — {frac:.0}% of the way to random.",
        n = s.avg_tags.round(),
        got = s.contradictions,
        frac = s.contradictions / ceiling.max(1.0) * 100.0
    );
    println!("outfits no corpus line wears: {:.1}% of dressed prompts", s.novel_outfits * 100.0);
    if s.decoloured > 0.0 || s.recoloured > 0.0 {
        println!(
            "colour: {:.1} garments stripped, {:.1} recoloured, {:.1} left bare per prompt",
            s.decoloured, s.recoloured, s.left_bare
        );
    }
    if s.pin_unseen > 0.0 {
        println!(
            "pin: {:.1} pin-to-scene pairs per prompt that the library has never shown together — how new the pinned character is here, counted apart from the line above because it is not a defect",
            s.pin_unseen
        );
    }

    println!("\n--- sample ---");
    for prompt in result.prompts.iter().take(8) {
        println!("\n{}", prompt.text);
        for stage in &prompt.stages {
            let drops: Vec<&str> = stage
                .edits
                .iter()
                .filter(|e| e.op == "drop")
                .map(|e| e.tag.as_str())
                .collect();
            if !drops.is_empty() {
                println!("   {:<9} removed {}", stage.stage, drops.join(", "));
            }
        }
    }

    if let Some(out) = env("RUN_OUT") {
        let body: String =
            result.prompts.iter().map(|p| p.text.as_str()).collect::<Vec<_>>().join("\n");
        let _ = std::fs::write(&out, body);
        println!("\nwrote {} prompts to {out}", result.prompts.len());
    }

    assert!(!result.prompts.is_empty(), "a real corpus must produce something");
}

/// The contradiction rate of a *random* mix at the same length.
///
/// The other end of the scale, and the only useful one. An untouched corpus line always
/// scores exactly zero — every pair inside it co-occurs in that very line, so `never_together`
/// cannot fire. The question is therefore not "is this above zero" but "how far is this from
/// tags thrown together at random", and that is what this measures.
fn random_mix_contradictions(corpus: &[String], target_tags: f32, seed: u64) -> f32 {
    use crate::wildcard::recombine::swap::corpus_contradictions;
    use crate::wildcard::utils::Rng;

    // Every *occurrence*, not the deduplicated vocabulary. Drawing uniformly from distinct
    // tags would pull almost entirely from the rare tail, and the contradiction metric ignores
    // tags below its frequency floor — so the "random" mix would contain nothing it could
    // count and score deceptively well.
    let vocabulary: Vec<String> = corpus
        .iter()
        .flat_map(|l| split_prompt_tags(l).iter().map(|t| normalize_tag(t)).collect::<Vec<_>>())
        .collect();
    if vocabulary.is_empty() {
        return 0.0;
    }
    let mut rng = Rng(seed);
    let n = target_tags.round().max(2.0) as usize;
    // Distinct tags, drawn until the target length is reached. Sampling with replacement and
    // keeping the duplicates would leave far fewer than `n` real tags, and the pair count
    // grows with the square of that — the comparison has to be like for like.
    let prompts: Vec<Vec<String>> = (0..200)
        .map(|_| {
            let mut picked: Vec<String> = Vec::with_capacity(n);
            let mut guard = 0;
            while picked.len() < n && guard < n * 50 {
                guard += 1;
                let i = (rng.next_f64() * vocabulary.len() as f64) as usize;
                let tag = &vocabulary[i.min(vocabulary.len() - 1)];
                if !picked.iter().any(|p| p == tag) {
                    picked.push(tag.clone());
                }
            }
            picked
        })
        .collect();
    corpus_contradictions(corpus, &prompts)
}
