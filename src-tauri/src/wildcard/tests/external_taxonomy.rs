//! Agreement with an independently built tag taxonomy.
//!
//! `Jio7/danbooru-tags-classified` on HuggingFace assigns 191,162 danbooru tags to 14
//! categories with an LLM pass. It was built for a different purpose and shares no code, no
//! author and no method with [`crate::wildcard::recombine::lexicon`], which makes it the only
//! outside opinion available on whether the head-noun hypothesis lands where a reader would
//! expect.
//!
//! **It is not a ground truth.** Its own README says the labels are "not hand-verified;
//! expect some noise", and the two taxonomies were drawn for different jobs, so several
//! disagreements are definitional rather than mistakes:
//!
//! | theirs | mine | why they differ |
//! |---|---|---|
//! | `attire` | `clothing` + `accessory` | occluders live among accessories; a hat and a skirt need separate slots |
//! | `action` | `pose` + `action` | posture is exclusive with itself, holding a cup is not |
//! | `feature` | `character` + `exposure` | `bare shoulders` says what is *not* covered |
//! | — | `composition` | framing has no category there at all |
//! | `artist`/`meta`/`style` | `quality` | all injected by the workflow, none describe the picture |
//! | `series` | `character` | a franchise name travels with the character block |
//!
//! So the number that matters is agreement *after* mapping their categories onto mine, and
//! the disagreement list is the useful output: it is a second reader pointing at the tags
//! this lexicon most likely gets wrong.
//!
//! ```text
//! TAX_DIR   directory of their <category>.csv files   (required)
//! LEX_DICT  danbooru.csv
//! TAX_TOP   how many disagreements to print per pair  (default 12)
//! TAX_MIN   ignore tags below this post count         (default 5000)
//! ```

use std::collections::HashMap;

use crate::wildcard::recombine::lexicon::{assign, Component};
use crate::wildcard::tagdict::{normalize_tag, TagDict};

use super::lexicon::{env, pct};

/// Their category → the component this lexicon would call it, where the two agree on intent.
///
/// `None` means the category has no counterpart: `other` is their own dumping ground, and
/// `meme` has no equivalent here.
fn expected(category: &str) -> Option<&'static [Component]> {
    Some(match category {
        "artist" | "meta" | "style" => &[Component::Quality],
        "character" | "series" => &[Component::Character],
        "count" => &[Component::Cast],
        "expression" => &[Component::Expression],
        "attire" => &[Component::Clothing, Component::Accessory],
        "action" => &[Component::Action, Component::Pose],
        // Their `feature` is body and appearance; mine splits off what is uncovered.
        "feature" => &[Component::Character, Component::Exposure],
        "setting" => &[Component::Concept, Component::Composition],
        "object" => &[Component::Concept, Component::Accessory],
        _ => return None,
    })
}

const CATEGORIES: &[&str] = &[
    "count", "expression", "attire", "action", "feature", "setting", "object", "style",
    "meta", "artist", "character", "series", "meme", "other",
];

#[test]
fn agreement_with_an_independent_taxonomy() {
    let Some(dir) = env("TAX_DIR") else {
        println!("SKIP — set TAX_DIR to a directory of Jio7/danbooru-tags-classified CSVs");
        return;
    };
    let dict = env("LEX_DICT")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|csv| TagDict::parse(&csv));
    let top: usize = env("TAX_TOP").and_then(|s| s.parse().ok()).unwrap_or(12);
    let floor: u64 = env("TAX_MIN").and_then(|s| s.parse().ok()).unwrap_or(5_000);

    // theirs → mine → count, plus the busiest disagreements for reading.
    let mut matrix: HashMap<(&str, &'static str), usize> = HashMap::new();
    let mut examples: HashMap<(&str, &'static str), Vec<(String, u64)>> = HashMap::new();
    let mut totals: HashMap<&str, usize> = HashMap::new();

    for category in CATEGORIES {
        let path = format!("{dir}/{category}.csv");
        let Ok(body) = std::fs::read_to_string(&path) else {
            println!("(missing {path})");
            continue;
        };
        for line in body.lines().skip(1) {
            let Some((tag, count)) = line.rsplit_once(',') else { continue };
            let Ok(count) = count.trim().parse::<u64>() else { continue };
            if count < floor {
                continue;
            }
            let normalized = normalize_tag(tag);
            if normalized.is_empty() {
                continue;
            }
            let mine = assign(&normalized, dict.as_ref()).component.id();
            *matrix.entry((category, mine)).or_default() += 1;
            *totals.entry(category).or_default() += 1;
            let bucket = examples.entry((category, mine)).or_default();
            if bucket.len() < 400 {
                bucket.push((normalized, count));
            }
        }
    }

    println!(
        "\nTags above {floor} posts. `agree` counts the components this lexicon would map that \
         category onto — see the table in the module docs for why several differ by design.\n"
    );
    println!("{:<12} {:>8} {:>8}   {}", "theirs", "tags", "agree", "where mine puts them");
    println!("{}", "-".repeat(100));

    let (mut agreed_all, mut total_all) = (0usize, 0usize);
    for category in CATEGORIES {
        let total = totals.get(category).copied().unwrap_or(0);
        if total == 0 {
            continue;
        }
        let mut mine: Vec<(&'static str, usize)> = matrix
            .iter()
            .filter(|((theirs, _), _)| theirs == category)
            .map(|((_, m), n)| (*m, *n))
            .collect();
        mine.sort_by_key(|(m, n)| (std::cmp::Reverse(*n), *m));

        let agreed = expected(category).map(|want| {
            mine.iter().filter(|(m, _)| want.iter().any(|w| w.id() == *m)).map(|(_, n)| n).sum()
        });
        if let Some(a) = agreed {
            agreed_all += a;
            total_all += total;
        }
        let spread: Vec<String> =
            mine.iter().take(4).map(|(m, n)| format!("{m} {:.0}%", pct(*n, total))).collect();
        println!(
            "{category:<12} {total:>8} {:>8}   {}",
            agreed.map_or("—".to_string(), |a: usize| format!("{:.0}%", pct(a, total))),
            spread.join(" · ")
        );
    }
    println!(
        "\noverall agreement on the {} tags where the two taxonomies are comparable: {:.1}%",
        total_all,
        pct(agreed_all, total_all)
    );

    println!("\n=== where we disagree, most-used tags first ===");
    let mut pairs: Vec<(&(&str, &'static str), &usize)> = matrix
        .iter()
        .filter(|((theirs, mine), _)| {
            expected(theirs).is_some_and(|want| !want.iter().any(|w| w.id() == *mine))
        })
        .collect();
    pairs.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
    for ((theirs, mine), n) in pairs.into_iter().take(10) {
        let mut sample = examples.get(&(theirs, mine)).cloned().unwrap_or_default();
        sample.sort_by_key(|(t, c)| (std::cmp::Reverse(*c), t.clone()));
        let names: Vec<&str> =
            sample.iter().take(top).map(|(t, _)| t.as_str()).collect();
        println!("\n{theirs} -> {mine}  ({n} tags)");
        println!("   {}", names.join(", "));
    }
}
