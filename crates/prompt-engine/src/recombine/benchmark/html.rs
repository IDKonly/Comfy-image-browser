//! Benchmark output rendering: prompt queue file, embedded HTML scorer, plan merge, and review.

use std::collections::HashSet;

use serde::Serialize;

use super::runner::shuffle;
use super::{Plan, PlanPrompt};
use crate::tagdict::normalize_tag;
use crate::workshop::utils::Rng;

pub const SCORER_TEMPLATE: &str = include_str!("benchmark_scorer.html");

/// One prompt per line for a batch loader, shuffled so an interrupted run does not leave
/// whole studies unrendered.
pub fn prompt_file(plan: &Plan) -> String {
    let mut texts: Vec<&str> = plan.prompts.iter().map(|p| p.text.as_str()).collect();
    shuffle(&mut texts, &mut Rng(plan.seed ^ 0x5eed));
    texts.join("\n")
}

/// Script-safe JSON: `<` never appears raw, so neither `</script>` nor `<!--` in a prompt can
/// end the data block early.
fn embed(json: &str) -> String {
    json.replace('<', "\\u003c")
}

/// The scoring page, with a plan inside it — a fresh [`Plan`] or one merged as JSON.
pub fn render_html<T: Serialize>(plan: &T) -> String {
    let json = serde_json::to_string(plan).expect("a plan always serializes");
    SCORER_TEMPLATE.replacen("__BENCHMARK_DATA__", &embed(&json), 1)
}

/// The plan a scoring page carries, as JSON.
pub fn plan_from_html(html: &str) -> Result<serde_json::Value, String> {
    const OPEN: &str = "<script id=\"bench-data\" type=\"application/json\">";
    let start = html
        .find(OPEN)
        .ok_or("the page holds no benchmark data")?
        + OPEN.len();
    let end = html[start..]
        .find("</script>")
        .ok_or("the benchmark data is not closed")?
        + start;
    serde_json::from_str(&html[start..end])
        .map_err(|e| format!("the benchmark data does not parse: {e}"))
}

/// Add an extension's prompts to an existing plan.
pub fn merge_into(mut base: serde_json::Value, extra: &Plan) -> Result<serde_json::Value, String> {
    let extra = serde_json::to_value(extra).map_err(|e| e.to_string())?;
    {
        let prompts = base
            .get_mut("prompts")
            .and_then(|p| p.as_array_mut())
            .ok_or("the base plan has no prompts")?;
        let ids: HashSet<String> = prompts
            .iter()
            .filter_map(|p| p["id"].as_str().map(str::to_string))
            .collect();
        for prompt in extra["prompts"].as_array().cloned().unwrap_or_default() {
            if prompt["id"].as_str().is_some_and(|id| ids.contains(id)) {
                return Err(format!(
                    "prompt id {} is already in the base plan — build the extension with an id prefix",
                    prompt["id"]
                ));
            }
            prompts.push(prompt);
        }
    }
    let units = base
        .get_mut("units")
        .and_then(|u| u.as_array_mut())
        .ok_or("the base plan has no units")?;
    for unit in extra["units"].as_array().cloned().unwrap_or_default() {
        let added = unit["planned"].as_u64().unwrap_or(0);
        if added == 0 {
            continue;
        }
        match units.iter_mut().find(|u| u["id"] == unit["id"]) {
            Some(existing) => {
                let before = existing["planned"].as_u64().unwrap_or(0);
                existing["planned"] = (before + added).into();
            }
            None => units.push(unit),
        }
    }
    Ok(base)
}

/// Every unit in reading form, for checking by hand before generating.
pub fn review(plan: &Plan) -> String {
    let mut out = format!("# Benchmark review — {}\n\n", plan.id);
    if !plan.missing_wildcards.is_empty() {
        out.push_str(&format!(
            "**unresolved wildcards:** {}\n\n",
            plan.missing_wildcards.join(", ")
        ));
    }
    out.push_str("## Sources\n\n");
    for s in &plan.sources {
        let top: Vec<String> = s
            .rules
            .iter()
            .take(6)
            .map(|r| format!("{} {:.1}%", r.rule, r.share * 100.0))
            .collect();
        out.push_str(&format!(
            "- {} — {} prompts ({} single-subject), conflict in {:.0}%: {}\n",
            s.label,
            s.pool,
            s.single_subject,
            s.conflict_share * 100.0,
            top.join(", ")
        ));
    }
    for unit in &plan.units {
        out.push_str(&format!(
            "\n## {} — {} ({} prompts)\n\n",
            unit.id, unit.label, unit.planned
        ));
        let prompts: Vec<&PlanPrompt> = plan.prompts.iter().filter(|p| p.unit == unit.id).collect();
        let mut shown = 0;
        for p in &prompts {
            if shown >= 24 {
                out.push_str("- …\n");
                break;
            }
            let marked: Vec<String> = p
                .text
                .split(", ")
                .map(|t| {
                    if p.victims.contains(&normalize_tag(t)) {
                        format!("**{t}**")
                    } else {
                        t.to_string()
                    }
                })
                .collect();
            out.push_str(&format!(
                "- `{}` {} · {}{} — {}\n",
                p.pair.as_deref().unwrap_or(&p.id),
                p.arm,
                p.source,
                if p.focus.is_empty() {
                    String::new()
                } else {
                    format!(" · focus `{}`", p.focus)
                },
                marked.join(", ")
            ));
            shown += 1;
        }
    }
    out
}
