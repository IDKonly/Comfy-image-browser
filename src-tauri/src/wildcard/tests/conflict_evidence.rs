//! Evidence for the conflict rules — and an honest account of where the evidence runs out.
//!
//! A conflict rule says two tags cannot coexist. The tempting way to find them is arithmetic:
//! take pairs of individually-common tags that never co-occur and call them conflicts. That
//! works, but only on a corpus whose prompts describe what they show. **Neither corpus here
//! is that.**
//!
//! - `896x1152` is near-raw danbooru harvest. Danbooru tags what is *known*, not what is
//!   *visible*, and — the sharper problem — **a prompt that names a character tends not to
//!   spell out that character's appearance**, because the name already implies it. Every
//!   appearance tag is therefore under-counted exactly on the prompts where a character is
//!   present, which is not a uniform bias: it correlates with whatever else those prompts
//!   have in common.
//! - `_Keep` is curated output, so its prompts are synthetic and complete — but it was
//!   curated for the *picture* being good, not for the *prompt* being right. A bad tag that
//!   the model happened to ignore survives selection.
//!
//! So this harness does three things rather than one:
//!
//! 1. **Stratifies.** Every ratio is reported separately over prompts that name a character
//!    and prompts that do not. The named stratum is where the under-description bias lives;
//!    if a candidate's two strata disagree, the arithmetic is measuring the bias.
//! 2. **Cross-checks.** The same candidate is measured on both corpora. Agreement across two
//!    corpora with *different* failure modes is worth far more than a low ratio on either.
//! 3. **Reports rather than decides.** The output is input to curation. Rules are written by
//!    hand in [`crate::wildcard::recombine::conflicts`]; this says which of them the data
//!    supports, which it contradicts, and — the important column — which it cannot speak to.
//!
//! ```text
//! LEX_FOLDER    raw corpus            (required)
//! LEX_CORPUS    cache for it
//! LEX_FOLDER_B  curated corpus, e.g. output/_Keep
//! LEX_CORPUS_B  cache for that
//! LEX_DICT      danbooru.csv — needed to tell a character name from a description
//! LEX_N         sample cap
//! ```

use std::collections::HashSet;

use crate::wildcard::facets;
use crate::wildcard::recombine::lexicon::{assign, Component};
use crate::wildcard::tagdict::{normalize_tag, TagDict};
use crate::wildcard::utils::split_prompt_tags;

use super::lexicon::{env, pct, read_prompts};

/// One side of a candidate conflict.
enum Side {
    Tag(&'static str),
    Any(&'static [&'static str]),
    /// Any `<colour> <head>` for this head noun — the whole facet at once, which is a far
    /// stronger signal than any single pair.
    Coloured(&'static str),
    /// Any tag the lexicon puts in this component.
    Comp(Component),
}

struct Candidate {
    label: &'static str,
    trigger: Side,
    /// The rule does not apply when this is also present.
    unless: Option<Side>,
    family: Side,
}

const fn c(label: &'static str, trigger: Side, family: Side) -> Candidate {
    Candidate { label, trigger, unless: None, family }
}

const fn c_unless(label: &'static str, trigger: Side, unless: Side, family: Side) -> Candidate {
    Candidate { label, trigger, unless: Some(unless), family }
}

/// The starting rule set, stated as things to measure.
fn candidates() -> Vec<Candidate> {
    vec![
        // --- occlusion: eyes ---
        c("closed eyes -> eye colour", Side::Any(&["closed eyes", "eyes closed"]), Side::Coloured("eyes")),
        c("covered eyes -> eye colour", Side::Tag("covered eyes"), Side::Coloured("eyes")),
        c("blindfold -> eye colour", Side::Tag("blindfold"), Side::Coloured("eyes")),
        c("hair over eyes -> eye colour", Side::Tag("hair over eyes"), Side::Coloured("eyes")),
        c("sunglasses -> eye colour", Side::Tag("sunglasses"), Side::Coloured("eyes")),
        c("eyepatch -> eye colour", Side::Tag("eyepatch"), Side::Coloured("eyes")),
        c("one eye closed -> eye colour", Side::Tag("one eye closed"), Side::Coloured("eyes")),
        c("closed eyes -> pupils", Side::Any(&["closed eyes", "eyes closed"]), Side::Coloured("pupils")),
        // --- occlusion: mouth ---
        c(
            "mask -> open mouth",
            Side::Any(&["mask", "surgical mask", "mouth mask"]),
            Side::Any(&["open mouth", "parted lips", "teeth", "tongue out"]),
        ),
        // --- occlusion: hair ---
        c("helmet -> hair colour", Side::Tag("helmet"), Side::Coloured("hair")),
        c("hood up -> hair colour", Side::Tag("hood up"), Side::Coloured("hair")),
        // --- occlusion: extremities ---
        c(
            "gloves -> nails",
            Side::Any(&["gloves", "elbow gloves"]),
            Side::Any(&["nail polish", "fingernails", "long fingernails"]),
        ),
        c(
            "footwear -> bare feet",
            Side::Any(&["boots", "shoes", "high heels"]),
            Side::Any(&["barefoot", "toes", "soles"]),
        ),
        // --- composition x expression ---
        c_unless(
            "from behind -> eye colour",
            Side::Tag("from behind"),
            Side::Any(&["looking back", "looking at viewer"]),
            Side::Coloured("eyes"),
        ),
        // --- state ---
        c("nude -> clothing", Side::Tag("nude"), Side::Comp(Component::Clothing)),
        c("completely nude -> clothing", Side::Tag("completely nude"), Side::Comp(Component::Clothing)),
        c("topless -> a top", Side::Tag("topless"), Side::Any(&["shirt", "bra", "bikini top", "dress"])),
        c("no panties -> panties", Side::Tag("no panties"), Side::Coloured("panties")),
        // --- cast ---
        c("solo -> more than one", Side::Tag("solo"), Side::Any(&["2girls", "3girls", "multiple girls", "multiple boys"])),
        c("solo -> hetero", Side::Tag("solo"), Side::Any(&["hetero", "yuri", "yaoi"])),
        // --- pose exclusivity ---
        c("standing -> sitting", Side::Tag("standing"), Side::Any(&["sitting", "lying", "kneeling", "squatting"])),
        c("sitting -> lying", Side::Tag("sitting"), Side::Any(&["lying", "on back", "on stomach"])),
        // --- framing exclusivity ---
        c("from above -> from below", Side::Tag("from above"), Side::Tag("from below")),
        c(
            "close-up -> full body",
            Side::Tag("close-up"),
            Side::Any(&["full body", "cowboy shot", "upper body"]),
        ),
        // --- scene exclusivity ---
        c("indoors -> outdoors", Side::Tag("indoors"), Side::Tag("outdoors")),
        c("day -> night", Side::Tag("day"), Side::Tag("night")),
        // --- expression exclusivity ---
        c("open mouth -> closed mouth", Side::Tag("open mouth"), Side::Tag("closed mouth")),
    ]
}

struct Line {
    tags: HashSet<String>,
    /// Whether the prompt names a character. The stratum that under-describes appearance.
    named: bool,
    components: Vec<Component>,
}

fn matches(line: &Line, side: &Side) -> bool {
    match side {
        Side::Tag(t) => line.tags.contains(*t),
        Side::Any(list) => list.iter().any(|t| line.tags.contains(*t)),
        Side::Coloured(head) => line
            .tags
            .iter()
            .any(|t| facets::split_colour(t).is_some_and(|(_, h)| h == *head)),
        Side::Comp(component) => line.components.contains(component),
    }
}

fn build(prompts: &[String], dict: Option<&TagDict>) -> Vec<Line> {
    prompts
        .iter()
        .map(|p| {
            let tags: HashSet<String> =
                split_prompt_tags(p).iter().map(|t| normalize_tag(t)).collect();
            let mut components: Vec<Component> = tags
                .iter()
                .map(|t| assign(t, dict).component)
                .collect();
            components.sort_by_key(|c| c.id());
            components.dedup();
            // A named character is one the dictionary recognises by name. Without a
            // dictionary nothing can be named, and the stratification silently becomes a
            // no-op — which the report says out loud rather than hiding.
            let named = dict.is_some_and(|d| {
                tags.iter().any(|t| {
                    matches!(
                        d.classify(t).category,
                        crate::wildcard::tagdict::TagCategory::Character
                    )
                })
            });
            Line { tags, named, components }
        })
        .collect()
}

/// Observed co-occurrence against what independence would predict.
///
/// `None` when the trigger is too rare for the number to mean anything — the "cannot speak to
/// it" case, which is the whole point of reporting it separately from a low ratio.
fn ratio(lines: &[&Line], candidate: &Candidate) -> Option<(usize, usize, f64, f64)> {
    let triggered: Vec<&&Line> = lines
        .iter()
        .filter(|l| {
            matches(l, &candidate.trigger)
                && !candidate.unless.as_ref().is_some_and(|u| matches(l, u))
        })
        .collect();
    let df_trigger = triggered.len();
    let df_family = lines.iter().filter(|l| matches(l, &candidate.family)).count();
    let n = lines.len();
    if df_trigger < 20 || df_family == 0 || n == 0 {
        return None;
    }
    let together = triggered.iter().filter(|l| matches(l, &candidate.family)).count();
    let expected = df_trigger as f64 * df_family as f64 / n as f64;
    if expected < 1.0 {
        return None;
    }
    Some((df_trigger, together, expected, together as f64 / expected))
}

fn verdict(raw: Option<f64>, keep: Option<f64>) -> &'static str {
    match (raw, keep) {
        (Some(a), Some(b)) if a < 0.35 && b < 0.35 => "SUPPORTED  both corpora",
        (Some(a), Some(b)) if a > 0.8 && b > 0.8 => "CONTRADICTED  both corpora",
        (Some(a), Some(b)) if (a < 0.35) != (b < 0.35) => "SPLIT  corpora disagree — curate",
        (Some(a), None) if a < 0.35 => "weak  raw only",
        (None, Some(b)) if b < 0.35 => "weak  curated only",
        (None, None) => "NO DATA  curate by hand",
        _ => "inconclusive  curate by hand",
    }
}

/// Prompts that spell out what they show. Free of the under-description bias.
fn described(lines: &[Line]) -> Vec<&Line> {
    lines.iter().filter(|l| !l.named).collect()
}

/// Prompts that name a character, and so tend to leave the appearance implicit.
fn named(lines: &[Line]) -> Vec<&Line> {
    lines.iter().filter(|l| l.named).collect()
}

#[test]
fn conflict_evidence() {
    let Some(folder) = env("LEX_FOLDER") else {
        println!("SKIP — set LEX_FOLDER (and ideally LEX_FOLDER_B) to gather conflict evidence");
        return;
    };
    let dict = env("LEX_DICT")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|csv| TagDict::parse(&csv));
    if dict.is_none() {
        println!(
            "WARNING: no LEX_DICT. Character names cannot be detected, so the named/described \
             split below is meaningless and every prompt counts as described."
        );
    }
    let limit: usize = env("LEX_N").and_then(|s| s.parse().ok()).unwrap_or(usize::MAX);

    let raw = build(&read_prompts(&folder, limit, "LEX_CORPUS"), dict.as_ref());
    let keep = match env("LEX_FOLDER_B") {
        Some(b) => build(&read_prompts(&b, limit, "LEX_CORPUS_B"), dict.as_ref()),
        None => Vec::new(),
    };


    println!(
        "\nraw corpus     {:>6} prompts — {} name a character ({:.0}%), {} describe",
        raw.len(),
        named(&raw).len(),
        pct(named(&raw).len(), raw.len()),
        described(&raw).len()
    );
    if !keep.is_empty() {
        println!(
            "curated corpus {:>6} prompts — {} name a character ({:.0}%), {} describe",
            keep.len(),
            named(&keep).len(),
            pct(named(&keep).len(), keep.len()),
            described(&keep).len()
        );
    }
    println!(
        "\nRatio = observed co-occurrence / independence. Near 0 the tags exclude each other; \
         near 1 they are unrelated.\n'raw named' is the stratum with the under-description \
         bias — where it diverges from 'raw desc', the arithmetic is measuring the bias, not \
         the picture.\n"
    );
    println!(
        "{:<34} {:>9} {:>9} {:>9} {:>9}   {}",
        "candidate", "raw desc", "raw named", "keep desc", "n(trig)", "verdict"
    );
    println!("{}", "-".repeat(110));

    let show = |r: Option<(usize, usize, f64, f64)>| -> String {
        r.map_or_else(|| "   —".to_string(), |(_, _, _, ratio)| format!("{ratio:>9.2}"))
    };

    for candidate in candidates() {
        let raw_desc = ratio(&described(&raw), &candidate);
        let raw_named = ratio(&named(&raw), &candidate);
        let keep_desc = if keep.is_empty() {
            None
        } else {
            // The curated corpus is small, so both strata together is the usable sample.
            ratio(&keep.iter().collect::<Vec<_>>(), &candidate)
        };
        println!(
            "{:<34} {} {} {} {:>9}   {}",
            candidate.label,
            show(raw_desc),
            show(raw_named),
            show(keep_desc),
            raw_desc.map_or(0, |r| r.0),
            verdict(raw_desc.map(|r| r.3), keep_desc.map(|r| r.3)),
        );
    }

    println!(
        "\nA verdict of NO DATA or SPLIT is not a reason to drop the rule — it is a reason the \
         rule has to be established by hand and marked as curated."
    );
}
