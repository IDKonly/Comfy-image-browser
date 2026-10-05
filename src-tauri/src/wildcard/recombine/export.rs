//! Writing the conflict rules out for the ComfyUI node that already runs them.
//!
//! The user's `comfyUI-conditional-prompt-modifier` reads a small DSL:
//!
//! ```text
//! if closed eyes in condition : delete {color} eyes in modifying target
//! ```
//!
//! Their hand-written file has six such lines. This module emits the same rules from
//! [`super::conflicts`], so the workflow gets the coverage the app has without anyone
//! maintaining two lists.
//!
//! ## What the DSL can and cannot say
//!
//! Read from `rule_based_prompt_modifier.py`, not assumed:
//!
//! - A **condition** is matched as whole-tag set membership over a comma-split, weight-stripped
//!   prompt. ` and ` / ` or ` are supported, with `and` binding tighter.
//! - **`{color}` cannot appear in a condition.** `_parse_and_clean_tags` strips `{}` before
//!   matching, so `{color} eyes` would be compared as the literal `color eyes`.
//! - An **action** is `delete <pattern>`, `replace <from> with <to>`, `append`, or `prepend`.
//!   There is no "keep one of these", and no negation anywhere.
//! - `{color}` *in an action* expands to the node's own hardcoded list of **17** colours.
//!   `facets` knows 52, so `delete {color} eyes` silently misses `aqua eyes`, `teal eyes` and
//!   every `light`/`dark` compound.
//!
//! So roughly the occlusion, state and cast families export, and the exclusivity family
//! cannot: `KeepFirstOf` has no equivalent primitive. Nothing is dropped quietly — every rule
//! that cannot be written comes back in [`ExportResult::skipped`] with the reason.
//!
//! ## The partial-match bug, and why order fixes it
//!
//! `_build_regex_pattern` produces `\b(?:red|blue|…)\s+eyes\b`. Against `light blue eyes` that
//! matches the `blue eyes` inside it and deletes just that, leaving an orphaned `light` that
//! `_clean_prompt` does not remove. Explicit mode emits one line per concrete colour **longest
//! first**, and because the node applies rules in order, `delete light blue eyes` has already
//! consumed the tag before `delete blue eyes` runs.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::super::facets;
use super::super::tagdict::{TagCategory, TagDict};
use super::conflicts::{Act, Cond, ConflictRule, Evidence};

/// The colours the node itself knows, copied from its `COLORS` list.
const NODE_COLOURS: &[&str] = &[
    "red", "blue", "green", "yellow", "black", "white", "brown", "purple", "pink", "orange",
    "cyan", "magenta", "grey", "gray", "gold", "silver", "violet",
];

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    /// One `delete` line per concrete `<colour> <head>`. Longer, and works against the node
    /// exactly as it is today.
    Explicit,
    /// `delete {color} eyes`. Shorter, and **only correct once the node's 17-colour list has
    /// been extended** — otherwise it silently misses two thirds of the colours.
    Compact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ColourSource {
    /// Every colour `facets` knows. Exhaustive and long.
    All,
    /// Only the colours the dictionary vouches for on that garment — the same test the
    /// recolourer uses, so the export covers exactly what can be generated.
    DictValidated,
}

/// Which version of the node the rules are being written for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Dialect {
    /// The node as originally written: `and` / `or` over whole tags, and delete / replace /
    /// append / prepend. Two thirds of the rules here cannot be said in it.
    Legacy,
    /// The extended node: `not`, `any <head>`, `contains <text>`, `word <text>`,
    /// `keep first of a | b | c`, `keep colors of <head> max n`, the random choices
    /// `keep random of a | b` and `keep random side of a | b || c | d`, `keep one outfit`, and
    /// the two that add, `insert <tag> after <anchor>` and `append random of a | b`. Every family
    /// exports.
    Extended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum OnUnexportable {
    /// Leave the rule out and say so.
    Skip,
    /// Write what can be written and note in a comment what was lost. Only meaningful for a
    /// rule whose `except` is inexpressible — the rule still fires, just too often.
    ///
    /// The sensible default, because the cost is usually nil. `occlusion.eyes` excepts
    /// `wink`, `eyepatch` and `one eye closed`, but its *condition* already enumerates only
    /// genuine occluders and those three are not among them — so the exception guards a case
    /// that needs both an occluder and a wink at once. Skipping the whole rule to preserve
    /// that guard would leave the workflow with nothing, when the rule being exported is the
    /// one the hand-written file was written to express in the first place.
    Degrade,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportOptions {
    #[serde(default = "default_dialect")]
    pub dialect: Dialect,
    pub mode: Mode,
    pub colours: ColourSource,
    pub on_unexportable: OnUnexportable,
    /// Minimum danbooru post count for `DictValidated`.
    #[serde(default = "default_min_count")]
    pub min_tag_count: u32,
    /// Include rules that ship off. Off by default — a rule the corpus contradicted should
    /// not quietly reach a workflow.
    #[serde(default)]
    pub include_disabled: bool,
    #[serde(default = "default_true")]
    pub include_comments: bool,
    /// Rule ids the user turned off in the app; they should not export either.
    #[serde(default)]
    pub disabled_rules: Vec<String>,
}

fn default_min_count() -> u32 {
    500
}

fn default_dialect() -> Dialect {
    Dialect::Extended
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Skipped {
    pub id: &'static str,
    pub reason: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportResult {
    /// The file to paste into the node's `rules` box.
    pub text: String,
    pub rules_written: usize,
    pub lines: usize,
    pub skipped: Vec<Skipped>,
    /// For compact mode: the Python line that extends the node's colour list, length-sorted
    /// because its alternation is leftmost-first. `None` in explicit mode, which needs no
    /// patch.
    pub colours_patch: Option<String>,
}

/// A condition, as a list of alternatives the node would join with ` or `.
///
/// Alternatives rather than one string because `and` binds tighter than `or` in the node's
/// parser. Appending an exception to `A or B` would give `A or (B and not X)` — the guard
/// would cover only the second alternative. Keeping them apart lets the exception be
/// distributed over every one.
fn condition(cond: &Cond, dialect: Dialect) -> Result<Vec<String>, String> {
    let extended = dialect == Dialect::Extended;
    match cond {
        Cond::Tag(t) => Ok(vec![(*t).to_string()]),
        Cond::AnyTag(list) => Ok(list.iter().map(|t| (*t).to_string()).collect()),
        Cond::All(parts) => {
            // Every combination of the parts' alternatives, joined by `and`. In practice each
            // part has one alternative and this is a plain join.
            let mut clauses: Vec<String> = vec![String::new()];
            for part in *parts {
                let options = condition(part, dialect)?;
                clauses = clauses
                    .iter()
                    .flat_map(|so_far| {
                        options.iter().map(move |option| {
                            if so_far.is_empty() {
                                option.clone()
                            } else {
                                format!("{so_far} and {option}")
                            }
                        })
                    })
                    .collect();
            }
            Ok(clauses)
        }
        Cond::Any(parts) => {
            let mut out = Vec::new();
            for part in *parts {
                out.extend(condition(part, dialect)?);
            }
            Ok(out)
        }
        Cond::Marked { region, role } => {
            let tags = super::lexicon::tags_marked(*region, *role);
            if tags.is_empty() {
                Err(format!("nothing is marked {:?}/{:?}", region, role))
            } else {
                Ok(tags.iter().map(|t| (*t).to_string()).collect())
            }
        }
        Cond::AnyHead(list) if extended => {
            Ok(list.iter().map(|h| format!("any {h}")).collect())
        }
        Cond::AnyHead(_) => Err(
            "matches a head noun across every colour of every garment; the original node \
             compares whole tags, so this would need one line per garment colour"
                .into(),
        ),
        Cond::Component(component) if extended => {
            let heads = super::lexicon::heads_of(*component);
            if heads.is_empty() {
                Err(format!("no head noun belongs to {}", component.id()))
            } else {
                Ok(heads.iter().map(|h| format!("any {h}")).collect())
            }
        }
        Cond::Component(_) => {
            Err("matches a whole component, which the original node cannot name".into())
        }
        // With `keep colors of` the counting happens in the action, so the condition only has
        // to establish that the noun is present at all.
        Cond::HueCount { head, .. } if extended => Ok(vec![format!("any {head}")]),
        Cond::HueCount { .. } => Err("counts colours, which the original node cannot do".into()),
        // Not (a or b) is (not a and not b): one alternative, every item negated. A negated
        // conjunction would need an `or` inside an `and`, which the node cannot nest.
        Cond::Not(inner) if extended => {
            let alternatives = condition(inner, dialect)?;
            if alternatives.iter().any(|a| a.contains(" and ")) {
                return Err("negates a conjunction, which the node cannot nest".into());
            }
            Ok(vec![alternatives.iter().map(|a| format!("not {a}")).collect::<Vec<_>>().join(" and ")])
        }
        Cond::Not(_) => Err("negates, and the original DSL has no `not`".into()),
        // The node's `contains` matches inside a tag, `word` a whole word in it — the two ways
        // `solo::others` reads a phrase.
        Cond::SomeoneElse if extended => Ok(super::solo::OTHERS
            .iter()
            .map(|t| (*t).to_string())
            .chain(super::solo::PARTS.iter().map(|p| format!("contains {p}")))
            .chain(super::solo::WORDS.iter().map(|w| format!("word {w}")))
            .collect()),
        Cond::SomeoneElse => Err("looks inside tags for someone else, which the original node cannot".into()),
    }
}

/// Colours to write for a head noun, longest first.
fn colours_for(head: &str, options: &ExportOptions, dict: Option<&TagDict>) -> Vec<&'static str> {
    let mut words: Vec<&'static str> = facets::colour_words()
        .into_iter()
        .filter(|c| facets::facet_of(&format!("{c} {head}")).is_some())
        .filter(|c| match (options.colours, dict) {
            (ColourSource::DictValidated, Some(dict)) => {
                let j = dict.classify(&format!("{c} {head}"));
                j.in_dict && j.count >= options.min_tag_count && j.category == TagCategory::General
            }
            _ => true,
        })
        .collect();
    // Longest first. The node's `\b<colour>\s+<head>\b` matches the `blue eyes` inside
    // `light blue eyes`, so the compound has to be deleted before the short form runs.
    words.sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
    words
}

/// The `delete` lines an action becomes.
fn actions(
    act: &Act,
    options: &ExportOptions,
    dict: Option<&TagDict>,
) -> Result<Vec<String>, String> {
    match act {
        Act::DropTags(list) => {
            // Longest first, for the same reason the colours are. The node deletes with
            // `<pattern>`, so `delete fingernails` run before `delete long fingernails`
            // matches inside the longer tag and leaves an orphaned `long` behind — exactly
            // the failure the colour ordering was written to avoid.
            let mut tags: Vec<&&str> = list.iter().collect();
            tags.sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
            Ok(tags.iter().map(|t| format!("delete {t}")).collect())
        }
        // The resolver only ever drops a colour from a head noun `facets` says takes one, so
        // the export must not write a delete the app itself would never perform.
        Act::DropColoursOf(head) if !facets::is_colour_head(head) => {
            Err(format!("`{head}` does not take a colour, so there is nothing to delete"))
        }
        Act::DropColoursOf(head) => match options.mode {
            Mode::Compact => Ok(vec![format!("delete {{color}} {head}")]),
            Mode::Explicit => {
                let words = colours_for(head, options, dict);
                if words.is_empty() {
                    Err(format!("no colour of `{head}` passed the dictionary check"))
                } else {
                    Ok(words.iter().map(|c| format!("delete {c} {head}")).collect())
                }
            }
        },
        Act::DropRegionDetails(region) => Err(format!(
            "would delete every detail of the {}, which as a literal pattern is too broad — \
             `delete eyes` also matches `closed eyes`",
            region.id()
        )),
        Act::KeepFirstOf(ordered) if options.dialect == Dialect::Extended => {
            Ok(vec![format!("keep first of {}", ordered.join(" | "))])
        }
        Act::KeepHues { head, max } if options.dialect == Dialect::Extended => {
            Ok(vec![format!("keep colors of {head} max {max}")])
        }
        Act::PickOne(list) if options.dialect == Dialect::Extended => {
            Ok(vec![format!("keep random of {}", list.join(" | "))])
        }
        Act::PickSide(a, b) if options.dialect == Dialect::Extended => {
            Ok(vec![format!("keep random side of {} || {}", a.join(" | "), b.join(" | "))])
        }
        Act::PickCluster { clusters, .. } if options.dialect == Dialect::Extended => Ok(vec![format!(
            "keep random side of {}",
            clusters.iter().map(|c| c.join(" | ")).collect::<Vec<_>>().join(" || ")
        )]),
        Act::KeepOneOutfit if options.dialect == Dialect::Extended => Ok(vec!["keep one outfit".to_string()]),
        Act::InsertAfter { tag, anchor } if options.dialect == Dialect::Extended => {
            Ok(vec![format!("insert {tag} after {anchor}")])
        }
        Act::AddOneOf(list) if options.dialect == Dialect::Extended => {
            Ok(vec![format!("append random of {}", list.join(" | "))])
        }
        Act::KeepFirstOf(_) | Act::KeepHues { .. } | Act::PickOne(_) | Act::PickSide(..) | Act::PickCluster { .. }
        | Act::KeepOneOutfit => Err(
            "keeps one of a set; the original DSL has only delete, replace, append and \
             prepend, and cannot express a choice"
                .into(),
        ),
        Act::InsertAfter { .. } | Act::AddOneOf(_) => Err(
            "writes a tag at a chosen place or at random; the original DSL appends only fixed text".into(),
        ),
    }
}

/// Render the curated rules as a rules file for the node.
pub fn export(rules: &[ConflictRule], options: &ExportOptions, dict: Option<&TagDict>) -> ExportResult {
    let disabled: HashSet<&str> = options.disabled_rules.iter().map(String::as_str).collect();
    let mut out = String::new();
    let mut skipped = Vec::new();
    let mut written = 0usize;

    if options.include_comments {
        out.push_str("# Conflict rules exported from ComfyView's Recombiner.\n");
        out.push_str(&format!(
            "# Mode: {}. {}\n",
            match options.mode {
                Mode::Explicit => "explicit",
                Mode::Compact => "compact",
            },
            match options.mode {
                Mode::Explicit =>
                    "One line per colour, longest first — works with the node as it ships.",
                Mode::Compact =>
                    "Uses {color}. REQUIRES the node's COLORS list to be extended; see the end \
                     of this file.",
            }
        ));
        out.push_str(
            "# Exclusivity rules (one hair colour, one pose, one framing) are absent by \
             necessity:\n# the DSL has no way to say \"keep one of these\".\n\n",
        );
    }

    for rule in rules {
        if disabled.contains(rule.id) {
            skipped.push(Skipped { id: rule.id, reason: "turned off in the app".into() });
            continue;
        }
        if rule.off_by_default && !options.include_disabled {
            skipped.push(Skipped {
                id: rule.id,
                reason: "the corpus contradicted this rule, so it ships off".into(),
            });
            continue;
        }
        let clauses = match condition(&rule.when, options.dialect) {
            Ok(clauses) => clauses,
            Err(reason) => {
                skipped.push(Skipped { id: rule.id, reason });
                continue;
            }
        };
        let lines = match actions(&rule.then, options, dict) {
            Ok(lines) => lines,
            Err(reason) => {
                skipped.push(Skipped { id: rule.id, reason });
                continue;
            }
        };
        // An exception is a negation. The extended dialect can say it; the original cannot.
        let mut unless: Option<String> = None;
        if !rule.except.is_empty() {
            let guards: Option<Vec<String>> = rule
                .except
                .iter()
                .map(|c| condition(c, options.dialect).ok())
                .collect::<Option<Vec<Vec<String>>>>()
                .map(|nested| nested.into_iter().flatten().collect());

            match (options.dialect, guards) {
                (Dialect::Extended, Some(guards)) if !guards.is_empty() => {
                    // A rule-level `unless`, not a `not` inside the condition. Because `and`
                    // binds tighter than `or`, an inline `not` has to be repeated on every
                    // alternative — nine of them on the eye rule, which made one condition
                    // longer than the rest of the file.
                    unless = Some(guards.join(" or "));
                }
                (_, guards) => {
                    if options.on_unexportable == OnUnexportable::Skip {
                        skipped.push(Skipped {
                            id: rule.id,
                            reason: "has an exception this dialect cannot express — skipped \
                                     rather than exported without it"
                                .into(),
                        });
                        continue;
                    }
                    if options.include_comments {
                        let lost = guards.unwrap_or_default().join(" or ");
                        out.push_str(&format!(
                            "# WARNING: this rule normally does NOT fire when: {}\n\
                             # This dialect cannot express that, so here it fires anyway.\n",
                            if lost.is_empty() { "(inexpressible)".to_string() } else { lost }
                        ));
                    }
                }
            }
        }
        let when = clauses.join(" or ");

        if options.include_comments {
            let evidence = match rule.evidence {
                Evidence::Curated => "curated".to_string(),
                Evidence::Measured { raw, keep } => format!("measured {raw:.2}/{keep:.2}"),
                Evidence::Rendered { conflict, resolved, pairs } => format!(
                    "rendered {:.0}% -> {:.0}% over {pairs} pairs",
                    conflict * 100.0,
                    resolved * 100.0
                ),
                Evidence::Contradicted { raw, keep } => format!("CONTRADICTED {raw:.2}/{keep:.2}"),
            };
            out.push_str(&format!("# {} [{}] — {}\n", rule.id, evidence, rule.note));
        }
        // `unless` when there is a guard to write; otherwise the node's own optional
        // `in modifying target` clause, which the hand-written file uses.
        let tail = unless
            .map_or_else(|| " in modifying target".to_string(), |guard| format!(" unless {guard}"));
        for line in lines {
            out.push_str(&format!("if {when} in condition : {line}{tail}\n"));
        }
        if options.include_comments {
            out.push('\n');
        }
        written += 1;
    }

    let colours_patch = (options.mode == Mode::Compact).then(|| {
        // Length-sorted: Python alternation is leftmost-first, so an unsorted list would
        // match `blue` inside `light blue` and reintroduce the orphan-word bug.
        let words = facets::colour_words();
        let quoted: Vec<String> = words.iter().map(|c| format!("\"{c}\"")).collect();
        format!("COLORS = [{}]", quoted.join(", "))
    });

    if options.mode == Mode::Compact && options.include_comments {
        out.push_str(&format!(
            "\n# The node ships with {} colours and misses the rest, so `{{color}}` above only\n\
             # works once rule_based_prompt_modifier.py has this list instead:\n# {}\n",
            NODE_COLOURS.len(),
            colours_patch.as_deref().unwrap_or_default()
        ));
    }

    let lines = out.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')).count();
    ExportResult { text: out, rules_written: written, lines, skipped, colours_patch }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::conflicts::CURATED;
    use regex::Regex;

    fn opts(mode: Mode) -> ExportOptions {
        // Legacy by default here so the existing tests keep describing the original node;
        // the extended dialect has its own tests below.
        ExportOptions {
            dialect: Dialect::Legacy,
            mode,
            colours: ColourSource::All,
            on_unexportable: OnUnexportable::Skip,
            min_tag_count: 500,
            include_disabled: false,
            include_comments: true,
            disabled_rules: Vec::new(),
        }
    }

    fn rule_lines(text: &str) -> Vec<&str> {
        text.lines().filter(|l| l.starts_with("if ")).collect()
    }

    /// The node's own parser, copied from `_process_rule`.
    fn node_regex() -> Regex {
        Regex::new(r"(?i)^if\s+(.+?)\s+in\s+condition\s*:\s*(.+)$").unwrap()
    }

    #[test]
    fn every_exported_line_parses_with_the_nodes_own_regex() {
        let result = export(CURATED, &opts(Mode::Explicit), None);
        let re = node_regex();
        assert!(result.rules_written > 0);
        for line in rule_lines(&result.text) {
            assert!(re.is_match(line), "the node would reject: {line}");
        }
    }

    #[test]
    fn a_condition_never_contains_what_the_node_would_mangle() {
        let result = export(
            CURATED,
            &ExportOptions { on_unexportable: OnUnexportable::Degrade, ..opts(Mode::Compact) },
            None,
        );
        let re = node_regex();
        for line in rule_lines(&result.text) {
            let caps = re.captures(line).unwrap();
            let cond = caps.get(1).unwrap().as_str();
            // `_parse_and_clean_tags` strips braces, so `{color}` in a condition becomes the
            // literal `color` and matches nothing.
            assert!(!cond.contains('{'), "braces in a condition: {line}");
            // It also splits on commas, so a comma would silently become two conditions.
            assert!(!cond.contains(','), "comma in a condition: {line}");
        }
    }

    #[test]
    fn explicit_mode_deletes_the_long_colour_before_the_short_one() {
        // `\b(?:blue)\s+eyes\b` matches inside `light blue eyes`, so the compound must be
        // gone before the short rule runs. Rules apply in file order.
        let result = export(
            CURATED,
            &ExportOptions { on_unexportable: OnUnexportable::Degrade, ..opts(Mode::Explicit) },
            None,
        );
        let deletes: Vec<&str> = rule_lines(&result.text)
            .into_iter()
            .filter(|l| l.contains(" eyes in modifying target"))
            .collect();
        let position = |needle: &str| deletes.iter().position(|l| l.contains(needle));
        let (long, short) = (position("delete light blue eyes"), position("delete blue eyes"));
        assert!(long.is_some() && short.is_some(), "{deletes:?}");
        assert!(long < short, "`light blue eyes` must be deleted first");
    }

    #[test]
    fn compact_mode_ships_the_patch_its_own_output_needs() {
        let result = export(
            CURATED,
            &ExportOptions { on_unexportable: OnUnexportable::Degrade, ..opts(Mode::Compact) },
            None,
        );
        assert!(rule_lines(&result.text).iter().any(|l| l.contains("{color}")));
        let patch = result.colours_patch.expect("compact mode must explain how to make it work");
        // Every colour facets knows, not the node's 17.
        assert!(patch.contains("\"aqua\"") && patch.contains("\"light blue\""));
        // Length-sorted, or Python's leftmost-first alternation reintroduces the bug.
        let first = patch.find("\"light blue\"").unwrap();
        let second = patch.find("\"blue\"").unwrap();
        assert!(first < second, "compound colours must precede the words they contain");
        assert!(result.text.contains("COLORS = ["), "the patch belongs in the file too");
    }

    #[test]
    fn explicit_mode_needs_no_patch() {
        assert!(export(CURATED, &opts(Mode::Explicit), None).colours_patch.is_none());
    }

    #[test]
    fn a_rule_the_dsl_cannot_express_is_reported_rather_than_dropped() {
        let result = export(CURATED, &opts(Mode::Explicit), None);
        let reasons: Vec<&str> = result.skipped.iter().map(|s| s.reason.as_str()).collect();
        // The exclusivity family has no equivalent primitive.
        assert!(
            result.skipped.iter().any(|s| s.id.starts_with("exclusivity.")),
            "exclusivity should not silently vanish"
        );
        assert!(reasons.iter().any(|r| r.contains("cannot express a choice")), "{reasons:?}");
        // Nothing is lost without a reason.
        assert!(result.skipped.iter().all(|s| !s.reason.is_empty()));
    }

    #[test]
    fn a_contradicted_rule_does_not_reach_the_workflow() {
        let result = export(CURATED, &opts(Mode::Explicit), None);
        assert!(!result.text.contains("occlusion.sunglasses"));
        assert!(result
            .skipped
            .iter()
            .any(|s| s.id == "occlusion.sunglasses" && s.reason.contains("contradicted")));
    }

    #[test]
    fn a_rule_switched_off_in_the_app_is_switched_off_in_the_export() {
        let options = ExportOptions {
            disabled_rules: vec!["occlusion.mouth".into()],
            ..opts(Mode::Explicit)
        };
        let result = export(CURATED, &options, None);
        assert!(!result.text.contains("occlusion.mouth"));
        assert!(result.skipped.iter().any(|s| s.id == "occlusion.mouth"));
    }

    #[test]
    fn an_exception_is_either_skipped_or_shouted_about() {
        // `occlusion.eyes` must not fire on a wink, and the DSL cannot say so.
        let skipped = export(CURATED, &opts(Mode::Explicit), None);
        assert!(skipped.skipped.iter().any(|s| s.id == "occlusion.eyes"));

        let degraded = export(
            CURATED,
            &ExportOptions { on_unexportable: OnUnexportable::Degrade, ..opts(Mode::Explicit) },
            None,
        );
        assert!(degraded.text.contains("occlusion.eyes"));
        assert!(
            degraded.text.contains("WARNING") && degraded.text.contains("one eye closed"),
            "degrading must say what was lost"
        );
    }

    #[test]
    fn the_dictionary_narrows_the_colours_to_ones_that_exist() {
        let dict = TagDict::parse("blue_eyes,0,900000,\nred_eyes,0,800000,\naqua_eyes,0,10,\n");
        let options = ExportOptions {
            colours: ColourSource::DictValidated,
            on_unexportable: OnUnexportable::Degrade,
            ..opts(Mode::Explicit)
        };
        let result = export(CURATED, &options, Some(&dict));
        let eyes: Vec<&str> = rule_lines(&result.text)
            .into_iter()
            .filter(|l| l.contains(" eyes in modifying target"))
            .collect();
        assert!(eyes.iter().any(|l| l.contains("delete blue eyes")));
        // Below the post-count floor, so it is not worth a line.
        assert!(!eyes.iter().any(|l| l.contains("delete aqua eyes")), "{eyes:?}");
    }

    #[test]
    fn any_and_not_are_written_where_the_dialect_can_say_them() {
        let any = Cond::Any(&[Cond::Tag("wink"), Cond::AnyTag(&["eyepatch", "one eye closed"])]);
        assert_eq!(condition(&any, Dialect::Legacy).unwrap(), vec!["wink", "eyepatch", "one eye closed"]);
        let not = Cond::Not(&Cond::Tag("wink"));
        assert_eq!(condition(&not, Dialect::Extended).unwrap(), vec!["not wink"]);
        assert!(condition(&not, Dialect::Legacy).is_err(), "the original DSL has no `not`");
        // Not (a or b) is one alternative, not two: `not a or not b` would hold almost always.
        let none = Cond::Not(&Cond::AnyTag(&["wink", "eyepatch"]));
        assert_eq!(condition(&none, Dialect::Extended).unwrap(), vec!["not wink and not eyepatch"]);
        let neither = Cond::Not(&Cond::All(&[Cond::Tag("wink"), Cond::Tag("smile")]));
        assert!(condition(&neither, Dialect::Extended).is_err(), "the node cannot nest an `or` in an `and`");
    }

    #[test]
    fn the_rules_that_add_export_with_the_nodes_own_words() {
        let result = export(CURATED, &extended(), None);
        let lines = rule_lines(&result.text);
        let solo = lines.iter().find(|l| l.contains("insert solo after 1girl")).expect("write-solo should export");
        assert!(solo.starts_with("if 1girl and not solo in condition : "), "{solo}");
        let (_, guard) = solo.split_once(" unless ").expect("someone else excuses it");
        for other in ["1boy", "hetero", "contains disembodied", "contains another's", "word sex"] {
            assert!(guard.split(" or ").any(|g| g == other), "`{other}` missing from: {guard}");
        }
        let place = lines.iter().find(|l| l.contains("append random of indoors | outdoors")).expect("add-place should export");
        assert!(place.starts_with("if not any background in condition : "), "{place}");
        assert!(place.contains(" unless outdoors or indoors or "), "{place}");
        // The original node can do neither.
        let legacy = export(CURATED, &opts(Mode::Explicit), None);
        for id in ["cast.write-solo", "setting.add-place"] {
            assert!(legacy.skipped.iter().any(|s| s.id == id), "{id}");
        }
    }

    #[test]
    fn a_colour_is_only_deleted_from_a_head_that_takes_one() {
        // `tan lines` is not tan-coloured lines, and the resolver knows it; the export must not
        // write a delete the app would never perform.
        for mode in [Mode::Explicit, Mode::Compact] {
            assert!(actions(&Act::DropColoursOf("lines"), &opts(mode), None).is_err());
            assert!(actions(&Act::DropColoursOf("eyes"), &opts(mode), None).is_ok());
        }
        // A whole region stays inexpressible: `delete eyes` would also take `closed eyes`.
        let region = Act::DropRegionDetails(super::super::lexicon::Region::Eyes);
        assert!(actions(&region, &opts(Mode::Explicit), None).is_err());
    }

    fn extended() -> ExportOptions {
        ExportOptions { dialect: Dialect::Extended, ..opts(Mode::Explicit) }
    }

    #[test]
    fn a_delete_list_puts_the_longer_tag_first() {
        // `fingernails` matches inside `long fingernails`, so deleting the short form
        // first strands the word `long`. The node applies rules in file order.
        let result = export(CURATED, &extended(), None);
        let lines = rule_lines(&result.text);
        let position = |needle: &str| lines.iter().position(|l| l.contains(needle));
        let (long, short) = (position("delete long fingernails"), position("delete fingernails"));
        assert!(long.is_some() && short.is_some());
        assert!(long < short, "the longer tag must be deleted first");
    }

    #[test]
    fn the_extended_dialect_exports_what_the_original_could_not() {
        let legacy = export(CURATED, &opts(Mode::Explicit), None);
        let extended = export(CURATED, &extended(), None);
        assert!(
            extended.rules_written > legacy.rules_written * 2,
            "extended wrote {} rules, legacy {}",
            extended.rules_written,
            legacy.rules_written
        );
        // The families the original node has no primitive for.
        assert!(extended.text.contains("keep first of"), "no exclusivity rule exported");
        assert!(extended.text.contains("keep colors of"), "no hue-count rule exported");
        assert!(extended.text.contains("any "), "no head-noun condition exported");
        // The random choices: one of a set, and one whole side of two.
        assert!(extended.text.contains("keep random of "), "no random choice exported");
        assert!(extended.text.contains("keep random side of straight-on || profile | from side"), "{}", extended.text);
        // The original node cannot choose at random; those rules come back skipped, not mangled.
        assert!(!legacy.text.contains("keep random"));
        assert!(legacy.skipped.iter().any(|s| s.id == "framing.front-view"));
    }

    #[test]
    fn an_exception_guards_the_whole_rule_not_one_alternative() {
        // `and` binds tighter than `or`, so a `not` written inside the condition would guard
        // only the alternative it sits beside — and repeating it on all nine alternatives of
        // the eye rule made one condition longer than the rest of the file. A rule-level
        // `unless` covers them all once.
        let result = export(CURATED, &extended(), None);
        let eyes = rule_lines(&result.text)
            .into_iter()
            .find(|l| l.contains("covered eyes") && l.contains("delete"))
            .expect("the eye-occlusion rule should export");

        let condition = node_regex().captures(eyes).unwrap().get(1).unwrap().as_str();
        assert!(condition.split(" or ").count() > 1, "{condition}");
        assert!(!condition.contains(" not "), "the guard belongs after the action: {condition}");

        let (_, guard) = eyes.split_once(" unless ").expect("no unless clause: {eyes}");
        for excused in ["one eye closed", "wink", "eyepatch"] {
            assert!(guard.contains(excused), "`{excused}` is not excused by: {guard}");
        }
    }

    #[test]
    fn a_cluster_rule_exports_one_side_per_cluster() {
        // Postures are clusters: one is kept at random, and a cluster's refinements stay together
        // (`wariza` with `sitting`), so each cluster is one side of the node's random choice.
        let result = export(CURATED, &extended(), None);
        let pose = rule_lines(&result.text)
            .into_iter()
            .find(|l| l.contains("keep random side of") && l.contains("wariza"))
            .expect("the pose rule should export");
        let sides: Vec<&str> = pose.split("keep random side of ").nth(1).unwrap().split(" || ").collect();
        assert!(sides.len() >= 4, "{pose}");
        let side_of = |needle: &str| sides.iter().position(|s| s.split(" | ").any(|i| i.trim().starts_with(needle)));
        assert_eq!(side_of("wariza"), side_of("sitting"));
        assert_ne!(side_of("sitting"), side_of("standing"));
        // An outfit rule is one action the extended node knows by name.
        assert!(rule_lines(&result.text).iter().any(|l| l.ends_with("keep one outfit") || l.contains(": keep one outfit")), "{}", result.text);
    }

    #[test]
    fn a_whole_component_becomes_a_list_of_nouns() {
        // `nude` beside any garment. The node knows nothing about components, so the rule
        // has to name the nouns.
        let result = export(CURATED, &extended(), None);
        let nude = rule_lines(&result.text)
            .into_iter()
            .find(|l| l.contains("delete nude"))
            .expect("the nude rule should export");
        assert!(nude.contains("any dress") || nude.contains("any shirt"), "{nude}");
        // ...and it must still be excused for the canonical "nude except for thighhighs".
        let (_, guard) = nude.split_once(" unless ").expect("the nude rule needs its exception");
        assert!(guard.contains("any thighhighs"), "{guard}");
    }

    #[test]
    fn the_legacy_dialect_still_refuses_what_the_original_node_cannot_do() {
        let result = export(CURATED, &opts(Mode::Explicit), None);
        // Rule lines only — the warning *comments* are allowed to use the word `not` to
        // explain the guard that could not be written.
        for line in rule_lines(&result.text) {
            assert!(!line.contains("keep first of"), "{line}");
            assert!(!line.contains("keep colors of"), "{line}");
            assert!(!line.contains(" not "), "{line}");
            assert!(!line.contains("any "), "{line}");
        }
        assert!(result.skipped.iter().any(|s| s.reason.contains("original")));
    }

    #[test]
    fn the_users_own_six_rules_are_covered() {
        // Their hand-written file says, in effect: closed or covered eyes removes eye colour,
        // `empty eyes` and `ringed eyes`. Everything there should come out of the export.
        let result = export(
            CURATED,
            &ExportOptions { on_unexportable: OnUnexportable::Degrade, ..opts(Mode::Explicit) },
            None,
        );
        let lines = rule_lines(&result.text).join("\n");
        for trigger in ["closed eyes", "covered eyes"] {
            assert!(lines.contains(trigger), "{trigger} is not a trigger anywhere");
        }
        for target in ["delete red eyes", "delete empty eyes", "delete ringed eyes"] {
            assert!(lines.contains(target), "{target} missing");
        }
    }
}
