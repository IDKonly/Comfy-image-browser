//! Writing the conflict rules out for the ComfyUI node that already runs them.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::conflicts::{Act, Cond, ConflictRule, Evidence};
use crate::tagdict::{TagCategory, TagDict};
use crate::workshop::facets;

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
    Explicit,
    Compact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ColourSource {
    All,
    DictValidated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Dialect {
    Legacy,
    Extended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum OnUnexportable {
    Skip,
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
    #[serde(default = "default_min_count")]
    pub min_tag_count: u32,
    #[serde(default)]
    pub include_disabled: bool,
    #[serde(default = "default_true")]
    pub include_comments: bool,
    /// Rule ids the user turned off in the app; they should not export either.
    #[serde(default)]
    pub disabled_rules: Vec<String>,
    /// Off-by-default rule ids individually enabled by the user.
    #[serde(default)]
    pub enabled_extra_rules: Vec<String>,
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
    pub text: String,
    pub rules_written: usize,
    pub lines: usize,
    pub skipped: Vec<Skipped>,
    pub colours_patch: Option<String>,
}

fn condition(cond: &Cond, dialect: Dialect) -> Result<Vec<String>, String> {
    let extended = dialect == Dialect::Extended;
    match cond {
        Cond::Tag(t) => Ok(vec![(*t).to_string()]),
        Cond::AnyTag(list) => Ok(list.iter().map(|t| (*t).to_string()).collect()),
        Cond::All(parts) => {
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
        Cond::AnyHead(list) if extended => Ok(list.iter().map(|h| format!("any {h}")).collect()),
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
        Cond::HueCount { head, .. } if extended => Ok(vec![format!("any {head}")]),
        Cond::HueCount { .. } => Err("counts colours, which the original node cannot do".into()),
        Cond::Not(inner) if extended => {
            let alternatives = condition(inner, dialect)?;
            if alternatives.iter().any(|a| a.contains(" and ")) {
                return Err("negates a conjunction, which the node cannot nest".into());
            }
            Ok(vec![alternatives
                .iter()
                .map(|a| format!("not {a}"))
                .collect::<Vec<_>>()
                .join(" and ")])
        }
        Cond::Not(_) => Err("negates, and the original DSL has no `not`".into()),
        Cond::SomeoneElse if extended => Ok(super::solo::OTHERS
            .iter()
            .map(|t| (*t).to_string())
            .chain(super::solo::PARTS.iter().map(|p| format!("contains {p}")))
            .chain(super::solo::WORDS.iter().map(|w| format!("word {w}")))
            .collect()),
        Cond::SomeoneElse => {
            Err("looks inside tags for someone else, which the original node cannot".into())
        }
    }
}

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
    words.sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
    words
}

fn actions(
    act: &Act,
    options: &ExportOptions,
    dict: Option<&TagDict>,
) -> Result<Vec<String>, String> {
    match act {
        Act::DropTags(list) => {
            let mut tags: Vec<&&str> = list.iter().collect();
            tags.sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
            Ok(tags.iter().map(|t| format!("delete {t}")).collect())
        }
        Act::DropColoursOf(head) if !facets::is_colour_head(head) => Err(format!(
            "`{head}` does not take a colour, so there is nothing to delete"
        )),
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
        Act::PickSide(a, b) if options.dialect == Dialect::Extended => Ok(vec![format!(
            "keep random side of {} || {}",
            a.join(" | "),
            b.join(" | ")
        )]),
        Act::PickCluster { clusters, .. } if options.dialect == Dialect::Extended => {
            Ok(vec![format!(
                "keep random side of {}",
                clusters
                    .iter()
                    .map(|c| c.join(" | "))
                    .collect::<Vec<_>>()
                    .join(" || ")
            )])
        }
        Act::KeepOneOutfit if options.dialect == Dialect::Extended => {
            Ok(vec!["keep one outfit".to_string()])
        }
        Act::InsertAfter { tag, anchor } if options.dialect == Dialect::Extended => {
            Ok(vec![format!("insert {tag} after {anchor}")])
        }
        Act::AddOneOf(list) if options.dialect == Dialect::Extended => {
            Ok(vec![format!("append random of {}", list.join(" | "))])
        }
        Act::KeepFirstOf(_)
        | Act::KeepHues { .. }
        | Act::PickOne(_)
        | Act::PickSide(..)
        | Act::PickCluster { .. }
        | Act::KeepOneOutfit => Err(
            "keeps one of a set; the original DSL has only delete, replace, append and \
             prepend, and cannot express a choice"
                .into(),
        ),
        Act::InsertAfter { .. } | Act::AddOneOf(_) => Err(
            "writes a tag at a chosen place or at random; the original DSL appends only fixed text"
                .into(),
        ),
    }
}

/// Render the curated rules as a rules file for the node.
pub fn export(
    rules: &[ConflictRule],
    options: &ExportOptions,
    dict: Option<&TagDict>,
) -> ExportResult {
    let disabled: HashSet<&str> = options.disabled_rules.iter().map(String::as_str).collect();
    let enabled_extra: HashSet<&str> = options
        .enabled_extra_rules
        .iter()
        .map(String::as_str)
        .collect();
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
            skipped.push(Skipped {
                id: rule.id,
                reason: "turned off in the app".into(),
            });
            continue;
        }
        if rule.off_by_default && !options.include_disabled && !enabled_extra.contains(rule.id) {
            skipped.push(Skipped {
                id: rule.id,
                reason: "the corpus contradicted this rule, so it ships off".into(),
            });
            continue;
        }
        let clauses = match condition(&rule.when, options.dialect) {
            Ok(clauses) => clauses,
            Err(reason) => {
                skipped.push(Skipped {
                    id: rule.id,
                    reason,
                });
                continue;
            }
        };
        let lines = match actions(&rule.then, options, dict) {
            Ok(lines) => lines,
            Err(reason) => {
                skipped.push(Skipped {
                    id: rule.id,
                    reason,
                });
                continue;
            }
        };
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
                            if lost.is_empty() {
                                "(inexpressible)".to_string()
                            } else {
                                lost
                            }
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
                Evidence::Rendered {
                    conflict,
                    resolved,
                    pairs,
                } => format!(
                    "rendered {:.0}% -> {:.0}% over {pairs} pairs",
                    conflict * 100.0,
                    resolved * 100.0
                ),
                Evidence::Contradicted { raw, keep } => format!("CONTRADICTED {raw:.2}/{keep:.2}"),
            };
            out.push_str(&format!("# {} [{}] — {}\n", rule.id, evidence, rule.note));
        }
        let tail = unless.map_or_else(
            || " in modifying target".to_string(),
            |guard| format!(" unless {guard}"),
        );
        for line in lines {
            out.push_str(&format!("if {when} in condition : {line}{tail}\n"));
        }
        if options.include_comments {
            out.push('\n');
        }
        written += 1;
    }

    let colours_patch = (options.mode == Mode::Compact).then(|| {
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

    let lines = out
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .count();
    ExportResult {
        text: out,
        rules_written: written,
        lines,
        skipped,
        colours_patch,
    }
}

#[cfg(test)]
mod tests {
    use super::super::conflicts::CURATED;
    use super::*;
    use regex::Regex;

    fn opts(mode: Mode) -> ExportOptions {
        ExportOptions {
            dialect: Dialect::Legacy,
            mode,
            colours: ColourSource::All,
            on_unexportable: OnUnexportable::Skip,
            min_tag_count: 500,
            include_disabled: false,
            include_comments: true,
            disabled_rules: Vec::new(),
            enabled_extra_rules: Vec::new(),
        }
    }

    fn rule_lines(text: &str) -> Vec<&str> {
        text.lines().filter(|l| l.starts_with("if ")).collect()
    }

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
            &ExportOptions {
                on_unexportable: OnUnexportable::Degrade,
                ..opts(Mode::Compact)
            },
            None,
        );
        let re = node_regex();
        for line in rule_lines(&result.text) {
            let caps = re.captures(line).unwrap();
            let cond = caps.get(1).unwrap().as_str();
            assert!(!cond.contains('{'), "braces in a condition: {line}");
            assert!(!cond.contains(','), "comma in a condition: {line}");
        }
    }

    #[test]
    fn explicit_mode_deletes_the_long_colour_before_the_short_one() {
        let result = export(
            CURATED,
            &ExportOptions {
                on_unexportable: OnUnexportable::Degrade,
                ..opts(Mode::Explicit)
            },
            None,
        );
        let deletes: Vec<&str> = rule_lines(&result.text)
            .into_iter()
            .filter(|l| l.contains(" eyes in modifying target"))
            .collect();
        let position = |needle: &str| deletes.iter().position(|l| l.contains(needle));
        let (long, short) = (
            position("delete light blue eyes"),
            position("delete blue eyes"),
        );
        assert!(long.is_some() && short.is_some(), "{deletes:?}");
        assert!(long < short, "`light blue eyes` must be deleted first");
    }

    #[test]
    fn compact_mode_ships_the_patch_its_own_output_needs() {
        let result = export(
            CURATED,
            &ExportOptions {
                on_unexportable: OnUnexportable::Degrade,
                ..opts(Mode::Compact)
            },
            None,
        );
        assert!(rule_lines(&result.text)
            .iter()
            .any(|l| l.contains("{color}")));
        let patch = result
            .colours_patch
            .expect("compact mode must explain how to make it work");
        assert!(patch.contains("\"aqua\"") && patch.contains("\"light blue\""));
        let first = patch.find("\"light blue\"").unwrap();
        let second = patch.find("\"blue\"").unwrap();
        assert!(first < second);
        assert!(result.text.contains("COLORS = ["));
    }

    #[test]
    fn explicit_mode_needs_no_patch() {
        assert!(export(CURATED, &opts(Mode::Explicit), None)
            .colours_patch
            .is_none());
    }

    #[test]
    fn a_rule_the_dsl_cannot_express_is_reported_rather_than_dropped() {
        let result = export(CURATED, &opts(Mode::Explicit), None);
        let reasons: Vec<&str> = result.skipped.iter().map(|s| s.reason.as_str()).collect();
        assert!(result
            .skipped
            .iter()
            .any(|s| s.id.starts_with("exclusivity.")));
        assert!(
            reasons
                .iter()
                .any(|r| r.contains("cannot express a choice")),
            "{reasons:?}"
        );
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
    fn enabled_extra_rules_exports_selected_off_by_default_rules() {
        let base = export(CURATED, &extended(), None);
        assert!(!base.text.contains("framing.from-behind"));
        assert!(base.skipped.iter().any(|s| s.id == "framing.from-behind"));

        let with_extra = export(
            CURATED,
            &ExportOptions {
                enabled_extra_rules: vec!["framing.from-behind".into()],
                ..extended()
            },
            None,
        );
        assert!(with_extra.text.contains("framing.from-behind"));
        assert!(!with_extra
            .skipped
            .iter()
            .any(|s| s.id == "framing.from-behind"));
        // Unrequested off-by-default rules remain skipped.
        assert!(!with_extra.text.contains("occlusion.sunglasses"));

        // disabled_rules still overrides enabled_extra_rules.
        let both = export(
            CURATED,
            &ExportOptions {
                disabled_rules: vec!["framing.from-behind".into()],
                enabled_extra_rules: vec!["framing.from-behind".into()],
                ..extended()
            },
            None,
        );
        assert!(!both.text.contains("framing.from-behind"));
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
        let skipped = export(CURATED, &opts(Mode::Explicit), None);
        assert!(skipped.skipped.iter().any(|s| s.id == "occlusion.eyes"));

        let degraded = export(
            CURATED,
            &ExportOptions {
                on_unexportable: OnUnexportable::Degrade,
                ..opts(Mode::Explicit)
            },
            None,
        );
        assert!(degraded.text.contains("occlusion.eyes"));
        assert!(degraded.text.contains("WARNING") && degraded.text.contains("one eye closed"));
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
        assert!(
            !eyes.iter().any(|l| l.contains("delete aqua eyes")),
            "{eyes:?}"
        );
    }

    #[test]
    fn any_and_not_are_written_where_the_dialect_can_say_them() {
        let any = Cond::Any(&[
            Cond::Tag("wink"),
            Cond::AnyTag(&["eyepatch", "one eye closed"]),
        ]);
        assert_eq!(
            condition(&any, Dialect::Legacy).unwrap(),
            vec!["wink", "eyepatch", "one eye closed"]
        );
        let not = Cond::Not(&Cond::Tag("wink"));
        assert_eq!(
            condition(&not, Dialect::Extended).unwrap(),
            vec!["not wink"]
        );
        assert!(condition(&not, Dialect::Legacy).is_err());
        let none = Cond::Not(&Cond::AnyTag(&["wink", "eyepatch"]));
        assert_eq!(
            condition(&none, Dialect::Extended).unwrap(),
            vec!["not wink and not eyepatch"]
        );
        let neither = Cond::Not(&Cond::All(&[Cond::Tag("wink"), Cond::Tag("smile")]));
        assert!(condition(&neither, Dialect::Extended).is_err());
    }

    #[test]
    fn the_rules_that_add_export_with_the_nodes_own_words() {
        let result = export(CURATED, &extended(), None);
        let lines = rule_lines(&result.text);
        let solo = lines
            .iter()
            .find(|l| l.contains("insert solo after 1girl"))
            .expect("write-solo should export");
        assert!(
            solo.starts_with("if 1girl and not solo in condition : "),
            "{solo}"
        );
        let (_, guard) = solo
            .split_once(" unless ")
            .expect("someone else excuses it");
        for other in [
            "1boy",
            "hetero",
            "contains disembodied",
            "contains another's",
            "word sex",
        ] {
            assert!(
                guard.split(" or ").any(|g| g == other),
                "`{other}` missing from: {guard}"
            );
        }
        let place = lines
            .iter()
            .find(|l| l.contains("append random of indoors | outdoors"))
            .expect("add-place should export");
        assert!(
            place.starts_with("if not any background in condition : "),
            "{place}"
        );
        assert!(place.contains(" unless outdoors or indoors or "), "{place}");
        let legacy = export(CURATED, &opts(Mode::Explicit), None);
        for id in ["cast.write-solo", "setting.add-place"] {
            assert!(legacy.skipped.iter().any(|s| s.id == id), "{id}");
        }
    }

    #[test]
    fn a_colour_is_only_deleted_from_a_head_that_takes_one() {
        for mode in [Mode::Explicit, Mode::Compact] {
            assert!(actions(&Act::DropColoursOf("lines"), &opts(mode), None).is_err());
            assert!(actions(&Act::DropColoursOf("eyes"), &opts(mode), None).is_ok());
        }
        let region = Act::DropRegionDetails(super::super::lexicon::Region::Eyes);
        assert!(actions(&region, &opts(Mode::Explicit), None).is_err());
    }

    fn extended() -> ExportOptions {
        ExportOptions {
            dialect: Dialect::Extended,
            ..opts(Mode::Explicit)
        }
    }

    #[test]
    fn a_delete_list_puts_the_longer_tag_first() {
        let result = export(CURATED, &extended(), None);
        let lines = rule_lines(&result.text);
        let position = |needle: &str| lines.iter().position(|l| l.contains(needle));
        let (long, short) = (
            position("delete long fingernails"),
            position("delete fingernails"),
        );
        assert!(long.is_some() && short.is_some());
        assert!(long < short);
    }

    #[test]
    fn the_extended_dialect_exports_what_the_original_could_not() {
        let legacy = export(CURATED, &opts(Mode::Explicit), None);
        let extended = export(CURATED, &extended(), None);
        assert!(extended.rules_written > legacy.rules_written * 2);
        assert!(extended.text.contains("keep first of"));
        assert!(extended.text.contains("keep colors of"));
        assert!(extended.text.contains("any "));
        assert!(extended.text.contains("keep random of "));
        assert!(extended
            .text
            .contains("keep random side of straight-on || profile | from side"));
        assert!(!legacy.text.contains("keep random"));
        assert!(legacy.skipped.iter().any(|s| s.id == "framing.front-view"));
    }

    #[test]
    fn an_exception_guards_the_whole_rule_not_one_alternative() {
        let result = export(CURATED, &extended(), None);
        let eyes = rule_lines(&result.text)
            .into_iter()
            .find(|l| l.contains("covered eyes") && l.contains("delete"))
            .expect("the eye-occlusion rule should export");

        let condition = node_regex()
            .captures(eyes)
            .unwrap()
            .get(1)
            .unwrap()
            .as_str();
        assert!(condition.split(" or ").count() > 1, "{condition}");
        assert!(!condition.contains(" not "), "{condition}");

        let (_, guard) = eyes.split_once(" unless ").expect("no unless clause");
        for excused in ["one eye closed", "wink", "eyepatch"] {
            assert!(guard.contains(excused), "`{excused}` missing from {guard}");
        }
    }

    #[test]
    fn a_cluster_rule_exports_one_side_per_cluster() {
        let result = export(CURATED, &extended(), None);
        let pose = rule_lines(&result.text)
            .into_iter()
            .find(|l| l.contains("keep random side of") && l.contains("wariza"))
            .expect("the pose rule should export");
        let sides: Vec<&str> = pose
            .split("keep random side of ")
            .nth(1)
            .unwrap()
            .split(" || ")
            .collect();
        assert!(sides.len() >= 4, "{pose}");
        let side_of = |needle: &str| {
            sides
                .iter()
                .position(|s| s.split(" | ").any(|i| i.trim().starts_with(needle)))
        };
        assert_eq!(side_of("wariza"), side_of("sitting"));
        assert_ne!(side_of("sitting"), side_of("standing"));
        assert!(rule_lines(&result.text)
            .iter()
            .any(|l| l.ends_with("keep one outfit") || l.contains(": keep one outfit")));
    }

    #[test]
    fn a_whole_component_becomes_a_list_of_nouns() {
        let result = export(CURATED, &extended(), None);
        let nude = rule_lines(&result.text)
            .into_iter()
            .find(|l| l.contains("delete nude"))
            .expect("the nude rule should export");
        assert!(
            nude.contains("any dress") || nude.contains("any shirt"),
            "{nude}"
        );
        let (_, guard) = nude
            .split_once(" unless ")
            .expect("the nude rule needs its exception");
        assert!(guard.contains("any thighhighs"), "{guard}");
    }

    #[test]
    fn the_legacy_dialect_still_refuses_what_the_original_node_cannot_do() {
        let result = export(CURATED, &opts(Mode::Explicit), None);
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
        let result = export(
            CURATED,
            &ExportOptions {
                on_unexportable: OnUnexportable::Degrade,
                ..opts(Mode::Explicit)
            },
            None,
        );
        let lines = rule_lines(&result.text).join("\n");
        for trigger in ["closed eyes", "covered eyes"] {
            assert!(
                lines.contains(trigger),
                "{trigger} is not a trigger anywhere"
            );
        }
        for target in ["delete red eyes", "delete empty eyes", "delete ringed eyes"] {
            assert!(lines.contains(target), "{target} missing");
        }
    }
}
