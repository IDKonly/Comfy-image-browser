//! What the culled library already says about tags, and what to render next to learn more.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::recombine::conflicts;

pub mod corpus;
pub mod effects;
pub mod strata;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_measure;

pub use corpus::{
    fold, from_prompt, from_prompt_with, read_history, read_labels, read_labels_with_source,
    write_scene, Observation, Verdict,
};
pub use effects::{
    factorial_trial, pair_trial, propose, propose_with_cache, rule_effects,
    rule_effects_with_cache, tag_effects, BaselineCache, BaselineEntry,
};
#[cfg(test)]
pub use effects::{interaction, rule_trial, Interaction};
pub use strata::{control_fdr, Effect, Ledger, Repeats, StratumKey};

/// Rows a stratum needs in each arm before it is allowed to contribute.
pub(crate) const MIN_CELL: usize = 10;
/// Rows carrying the tag, summed over contributing strata, before an effect is reported.
pub(crate) const MIN_SUPPORT: usize = 40;
/// Observations of one character before the character is held fixed by name rather than by
/// the coarse "has a block at all".
pub(crate) const MIN_CHARACTER: usize = 80;
/// Prompts shorter than this are fragments, not scenes.
pub(crate) const MIN_TAGS: usize = 8;
/// Prompts in one factorial block: sixteen different scenes, queued one after another.
pub(crate) const SPAN: usize = 16;
/// The Sylvester columns the factors sit on.
pub(crate) const COLUMNS: [usize; 5] = [1, 2, 4, 8, 15];
/// Questions a factorial round may ask, one column each.
pub(crate) const MAX_FACTORS: usize = COLUMNS.len();
/// A scene longer than this leaves no room for the factors.
pub(crate) const MAX_SCENE: usize = 30;
/// Prompts probed before giving up on learning what a rule drops.
pub(crate) const PROBE: usize = 40;
/// Tags of the library, most used first, tried as the other half of a rule's pair.
pub(crate) const CANDIDATES: usize = 400;
/// Renders that must separate two cells of one block in `scatter`'s queue.
#[cfg(test)]
pub(crate) const SPREAD: usize = 12;
/// Blocks below which a question is not worth asking this round.
pub(crate) const MIN_BLOCKS: usize = 20;
/// Sessions a screening result must span before a round is spent on it.
pub(crate) const MIN_SPREAD: usize = 6;

/// What a cell is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Arm {
    /// A rule trial: the prompt as the generator would produce it.
    Conflict,
    /// A rule trial: the same prompt with the rule applied.
    Resolved,
    /// A pair trial cell, by which of the two tags it carries.
    Neither,
    OnlyA,
    OnlyB,
    Both,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cell {
    pub id: String,
    /// Which comparison this belongs to — a rule id, or `a × b`.
    pub unit: String,
    /// Cells sharing a block came from one base scene and differ only by the tags under test.
    pub block: String,
    pub arm: Arm,
    /// The prompt to render, quality prefix and all.
    pub text: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub factors: Vec<String>,
}

/// One question a factorial round asks: tags a scene either carries or does not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Factor {
    pub id: String,
    pub add: Vec<String>,
}

/// Two factors whose *interaction* is the question, which is what a conflict rule claims.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cross {
    pub trigger: String,
    pub victim: String,
    pub label: String,
}

/// A round of renders, designed to answer what the screen could only propose.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Trial {
    pub id: String,
    pub cells: Vec<Cell>,
    #[serde(default)]
    pub factors: Vec<Factor>,
    #[serde(default)]
    pub crosses: Vec<Cross>,
}

impl Trial {
    /// A round built arm by arm, the way `rule_trial` and `pair_trial` build one.
    pub fn arms(id: impl Into<String>, cells: Vec<Cell>) -> Trial {
        Trial {
            id: id.into(),
            cells,
            factors: Vec::new(),
            crosses: Vec::new(),
        }
    }

    /// One prompt per line, for the queue node.
    pub fn prompt_file(&self) -> String {
        let mut out = String::new();
        for cell in &self.cells {
            out.push_str(&cell.text);
            out.push('\n');
        }
        out
    }
}

/// What a trial found, once its renders have been culled.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub unit: String,
    /// `rule` or `pair` in an arm-by-arm round; `factor` or `cross` in a factorial one.
    pub kind: &'static str,
    /// Blocks where every arm was rendered and judged.
    pub blocks: usize,
    /// Per arm: rendered, kept.
    pub arms: Vec<(Arm, usize, usize)>,
    pub delta: f64,
    pub se: f64,
    pub low: f64,
    pub high: f64,
    #[serde(default)]
    pub q: f64,
}

impl Outcome {
    fn rate(&self, arm: Arm) -> f64 {
        self.arms
            .iter()
            .find(|(a, ..)| *a == arm)
            .map_or(f64::NAN, |&(_, n, k)| k as f64 / n.max(1) as f64)
    }

    /// What the rule's `evidence` becomes, for a rule trial or catalogued cross.
    pub fn evidence(&self) -> Option<conflicts::Evidence> {
        if self.blocks == 0 {
            return None;
        }
        let (conflict, resolved) = match self.kind {
            "rule" => (self.rate(Arm::Conflict), self.rate(Arm::Resolved)),
            "cross" if conflicts::catalog().iter().any(|r| r.id == self.unit) => {
                let apart =
                    self.rate(Arm::OnlyA) + self.rate(Arm::OnlyB) - self.rate(Arm::Neither);
                (self.rate(Arm::Both), apart.clamp(0.0, 1.0))
            }
            _ => return None,
        };
        Some(conflicts::Evidence::Rendered {
            conflict: (1.0 - conflict) as f32,
            resolved: (1.0 - resolved) as f32,
            pairs: self.blocks.min(u16::MAX as usize) as u16,
        })
    }

    /// The line to paste into the rule's `evidence`.
    pub fn as_evidence(&self) -> Option<String> {
        match self.evidence()? {
            conflicts::Evidence::Rendered {
                conflict,
                resolved,
                pairs,
            } => Some(format!(
                "Evidence::Rendered {{ conflict: {conflict:.2}, resolved: {resolved:.2}, pairs: {pairs} }}"
            )),
            _ => None,
        }
    }
}

fn row(e: &Effect) -> String {
    format!(
        "| {}{} | {:+.1}%p | [{:+.1}, {:+.1}] | {:.3} | {}/{} vs {}/{} | {} | {:.1}% |\n",
        e.label,
        if e.travels_with.is_empty() {
            String::new()
        } else {
            format!(" *(with {})*", e.travels_with.join(", "))
        },
        e.delta * 100.0,
        e.low * 100.0,
        e.high * 100.0,
        e.q,
        e.with.1,
        e.with.0,
        e.without.1,
        e.without.0,
        e.strata,
        e.prevalence * 100.0
    )
}

const HEAD: &str =
    "| what | keep rate | 95% CI | q | kept with vs without | strata | of library |\n\
     |---|---|---|---|---|---|---|\n";

pub fn report(
    ledger: &Ledger,
    rules: &[Effect],
    tags: &[Effect],
    measured: &[Outcome],
    trial: &Trial,
) -> String {
    let mut out = String::from("# What the culled library says\n\n");
    let repeats = ledger.consistency();
    out.push_str(&format!(
        "{} generations of {} prompts. {:.0}% of the prompts produced something worth \
         keeping.\n\n\
         Of {} strata — one folder, one day, one checkpoint, one LoRA stack, one character — \
         {} can compare anything at all, holding {} prompts. The rest are sessions kept \
         wholesale or lost wholesale, which say nothing about the tags inside them. Every \
         figure below is a difference in keep rate *within* a stratum, pooled with Cochran \
         weights; `q` is the false discovery rate over everything tested in that pass.\n\n\
         Of the {} prompts generated more than once in a comparable session, {} came out both \
         ways. If the seed decided rather than the prompt, it would have been about {:.0}. \
         The prompt decides most of the time, and about one prompt in {:.0} is genuinely on \
         the fence.\n\n",
        ledger.renders(),
        ledger.len(),
        100.0 * ledger.kept() as f64 / ledger.len().max(1) as f64,
        ledger.strata(),
        ledger.informative(),
        ledger.comparable(),
        repeats.repeated,
        repeats.mixed,
        repeats.expected,
        repeats.repeated as f64 / repeats.mixed.max(1) as f64,
    ));

    out.push_str("## Conflict rules\n\n");
    out.push_str(
        "Prompts the rule would fire on, against prompts it would leave alone. \
         Observational: a rule fires on a kind of prompt, and the kind may be what is \
         being judged.\n\n",
    );
    out.push_str(HEAD);
    let mut sorted: Vec<&Effect> = rules.iter().collect();
    sorted.sort_by(|a, b| a.delta.total_cmp(&b.delta));
    for e in sorted {
        out.push_str(&row(e));
    }

    out.push_str("\n## Tags that cost renders\n\n");
    out.push_str(HEAD);
    let mut worst: Vec<&Effect> = tags.iter().filter(|e| e.delta < 0.0).collect();
    worst.sort_by(|a, b| a.delta.total_cmp(&b.delta));
    for e in worst.iter().take(40) {
        out.push_str(&row(e));
    }

    out.push_str("\n## Tags that earn them\n\n");
    out.push_str(HEAD);
    let mut best: Vec<&Effect> = tags.iter().filter(|e| e.delta > 0.0).collect();
    best.sort_by(|a, b| b.delta.total_cmp(&a.delta));
    for e in best.iter().take(20) {
        out.push_str(&row(e));
    }

    if !measured.is_empty() {
        out.push_str(
            "\n## Last round, rendered\n\nCells of one block share a base scene, so each block \
             is compared with itself and the blocks averaged. This is causal; it is the only \
             table here that is.\n\n\
             | what | kind | blocks | effect | 95% CI | q | arms |\n\
             |---|---|---|---|---|---|---|\n",
        );
        for m in measured {
            let arms: Vec<String> = m
                .arms
                .iter()
                .map(|&(a, n, k)| format!("{a:?} {k}/{n}"))
                .collect();
            out.push_str(&format!(
                "| {} | {} | {} | {:+.1}%p | [{:+.1}, {:+.1}] | {:.3} | {} |\n",
                m.unit,
                m.kind,
                m.blocks,
                m.delta * 100.0,
                m.low * 100.0,
                m.high * 100.0,
                m.q,
                arms.join(", ")
            ));
        }
        let lines: Vec<String> = measured
            .iter()
            .filter_map(|m| {
                let off = if m.evidence()?.rejects() {
                    " — rejects the rule: wrap it in `shipped_off`"
                } else {
                    ""
                };
                Some(format!("- `{}` — `{}`{off}\n", m.unit, m.as_evidence()?))
            })
            .collect();
        if !lines.is_empty() {
            out.push_str("\nFor `conflicts.rs`:\n\n");
            out.extend(lines);
        }
    }

    out.push_str(&format!(
        "\n## Next round — {}\n\n{} prompts.\n\n",
        trial.id,
        trial.cells.len()
    ));
    let blocks: HashSet<&str> = trial.cells.iter().map(|c| c.block.as_str()).collect();
    if trial.factors.is_empty() {
        let mut units: Vec<&str> = trial.cells.iter().map(|c| c.unit.as_str()).collect();
        units.sort_unstable();
        units.dedup();
        for unit in units {
            let n = trial.cells.iter().filter(|c| c.unit == unit).count();
            let mine: HashSet<&str> = trial
                .cells
                .iter()
                .filter(|c| c.unit == unit)
                .map(|c| c.block.as_str())
                .collect();
            out.push_str(&format!("- `{unit}` — {n} prompts in {} blocks\n", mine.len()));
        }
    } else {
        out.push_str(&format!(
            "{} blocks of {SPAN} prompts, each prompt its own scene, so none is shown twice. \
             Every prompt answers all of it:\n\n",
            blocks.len()
        ));
        for factor in &trial.factors {
            out.push_str(&format!("- `{}` — on in half the prompts\n", factor.id));
        }
        for cross in &trial.crosses {
            out.push_str(&format!(
                "- `{}` — `{}` beside `{}`, over and above what each costs apart\n",
                cross.label, cross.victim, cross.trigger
            ));
        }
        let pairs = trial.factors.len() * (trial.factors.len() - 1) / 2;
        out.push_str(&format!(
            "\nThe other {} pairs of those tags are read too, reported apart from the \
             questions above and corrected apart from them. Nothing there is a finding: it is \
             where a conflict nobody has thought of would first show, and what the next round \
             would then declare.\n",
            pairs - trial.crosses.len()
        ));
    }
    out.push_str(
        "\nRender these into one folder and cull it as usual. The verdicts join the ledger and \
         the next screen is run over both.\n",
    );
    out
}

/// What the trial's renders say, read back through the blocks they were designed as.
pub fn measure(trial: &Trial, rendered: &Ledger) -> Vec<Outcome> {
    use rayon::prelude::*;
    let cells: Vec<(HashSet<&str>, &str)> = trial
        .cells
        .iter()
        .map(|c| {
            (
                c.key.split(',').filter(|t| !t.is_empty()).collect(),
                c.key.as_str(),
            )
        })
        .collect();
    let assigned: Vec<Option<(&str, usize)>> = rendered
        .observations
        .par_iter()
        .map(|o| {
            let mine: HashSet<&str> = o
                .tags
                .iter()
                .chain(&o.style)
                .map(String::as_str)
                .collect();
            let mut best: Option<(usize, &str)> = None;
            let mut tied = false;
            for (set, key) in &cells {
                if set.is_empty() || set.len() > mine.len() || !set.is_subset(&mine) {
                    continue;
                }
                match best {
                    Some((size, _)) if size > set.len() => {}
                    Some((size, held)) if size == set.len() => tied |= held != *key,
                    _ => {
                        best = Some((set.len(), key));
                        tied = false;
                    }
                }
            }
            best.filter(|_| !tied).map(|(_, key)| (key, o.kept()))
        })
        .collect();
    let mut judged: HashMap<&str, (usize, usize)> = HashMap::new();
    for (key, kept) in assigned.into_iter().flatten() {
        let entry = judged.entry(key).or_default();
        entry.0 += 1;
        entry.1 += kept;
    }

    if !trial.factors.is_empty() {
        let mut out = factorial(trial, &judged);
        let mut asked: Vec<Outcome> =
            out.iter().filter(|o| o.kind != "scan").cloned().collect();
        rank(&mut asked);
        asked.extend(out.drain(..).filter(|o| o.kind == "scan"));
        return asked;
    }

    let mut units: Vec<&str> = trial.cells.iter().map(|c| c.unit.as_str()).collect();
    units.sort_unstable();
    units.dedup();

    let mut out = Vec::new();
    for unit in units {
        let cells: Vec<&Cell> = trial.cells.iter().filter(|c| c.unit == unit).collect();
        let kind = if cells.iter().any(|c| c.arm == Arm::Conflict) {
            "rule"
        } else {
            "pair"
        };
        let wanted: &[Arm] = if kind == "rule" {
            &[Arm::Conflict, Arm::Resolved]
        } else {
            &[Arm::Neither, Arm::OnlyA, Arm::OnlyB, Arm::Both]
        };

        let mut blocks: HashMap<&str, HashMap<Arm, (usize, usize)>> = HashMap::new();
        for cell in &cells {
            if let Some(&(n, k)) = judged.get(cell.key.as_str()) {
                let slot = blocks
                    .entry(cell.block.as_str())
                    .or_default()
                    .entry(cell.arm)
                    .or_default();
                slot.0 += n;
                slot.1 += k;
            }
        }

        let mut deltas: Vec<f64> = Vec::new();
        let mut arms: Vec<(Arm, usize, usize)> = wanted.iter().map(|&a| (a, 0, 0)).collect();
        for found in blocks.values() {
            if wanted
                .iter()
                .any(|a| found.get(a).is_none_or(|&(n, _)| n == 0))
            {
                continue;
            }
            let rate = |a: Arm| {
                let (n, k) = found[&a];
                k as f64 / n as f64
            };
            deltas.push(if kind == "rule" {
                rate(Arm::Resolved) - rate(Arm::Conflict)
            } else {
                (rate(Arm::Both) - rate(Arm::OnlyA)) - (rate(Arm::OnlyB) - rate(Arm::Neither))
            });
            for slot in &mut arms {
                let (n, k) = found[&slot.0];
                slot.1 += n;
                slot.2 += k;
            }
        }

        out.push(summarise(unit.to_string(), kind, &deltas, arms));
    }
    rank(&mut out);
    out
}

fn summarise(
    unit: String,
    kind: &'static str,
    deltas: &[f64],
    arms: Vec<(Arm, usize, usize)>,
) -> Outcome {
    let blocks = deltas.len();
    let (delta, se) = match blocks {
        0 => (f64::NAN, f64::NAN),
        1 => (deltas[0], f64::NAN),
        n => {
            let mean = deltas.iter().sum::<f64>() / n as f64;
            let var = deltas.iter().map(|d| (d - mean).powi(2)).sum::<f64>() / (n - 1) as f64;
            (mean, (var / n as f64).sqrt())
        }
    };
    Outcome {
        unit,
        kind,
        blocks,
        arms,
        delta,
        se,
        low: delta - 1.96 * se,
        high: delta + 1.96 * se,
        q: 1.0,
    }
}

fn p_of(o: &Outcome) -> f64 {
    if o.se > 0.0 && o.se.is_finite() {
        strata::two_sided(o.delta / o.se)
    } else if o.se == 0.0 && o.blocks >= MIN_BLOCKS && o.delta != 0.0 && o.delta.is_finite() {
        0.0
    } else {
        1.0
    }
}

fn rank(out: &mut [Outcome]) {
    out.sort_by(|a, b| p_of(a).total_cmp(&p_of(b)).then_with(|| a.unit.cmp(&b.unit)));
    let m = out.len() as f64;
    let mut running = 1.0_f64;
    for (i, o) in out.iter_mut().enumerate().rev() {
        let p = p_of(o);
        running = running.min(p * m / (i + 1) as f64).min(1.0);
        o.q = running;
    }
}

fn factorial(trial: &Trial, judged: &HashMap<&str, (usize, usize)>) -> Vec<Outcome> {
    let mut sized: HashMap<&str, usize> = HashMap::new();
    for cell in &trial.cells {
        *sized.entry(cell.block.as_str()).or_default() += 1;
    }
    let mut blocks: HashMap<&str, Vec<(&Cell, usize, usize)>> = HashMap::new();
    for cell in &trial.cells {
        if let Some(&(n, k)) = judged.get(cell.key.as_str()) {
            if n > 0 {
                blocks
                    .entry(cell.block.as_str())
                    .or_default()
                    .push((cell, n, k));
            }
        }
    }
    let mut whole: Vec<&Vec<(&Cell, usize, usize)>> = blocks
        .iter()
        .filter(|(block, found)| found.len() == sized[**block])
        .map(|(_, found)| found)
        .collect();
    whole.sort_by_key(|found| found[0].0.block.as_str());

    let mut out = Vec::new();
    for factor in &trial.factors {
        let mut deltas = Vec::new();
        let mut arms = vec![(Arm::OnlyA, 0, 0), (Arm::Neither, 0, 0)];
        for found in &whole {
            let mut tally = [(0usize, 0usize); 2];
            for (cell, n, k) in found.iter() {
                let slot = usize::from(!cell.factors.contains(&factor.id));
                tally[slot].0 += n;
                tally[slot].1 += k;
            }
            if tally[0].0 == 0 || tally[1].0 == 0 {
                continue;
            }
            deltas.push(
                tally[0].1 as f64 / tally[0].0 as f64 - tally[1].1 as f64 / tally[1].0 as f64,
            );
            for (slot, arm) in arms.iter_mut().enumerate() {
                arm.1 += tally[slot].0;
                arm.2 += tally[slot].1;
            }
        }
        out.push(summarise(factor.id.clone(), "factor", &deltas, arms));
    }

    for cross in &trial.crosses {
        out.push(pair(
            &whole,
            &cross.trigger,
            &cross.victim,
            cross.label.clone(),
            "cross",
        ));
    }

    let declared: HashSet<(&str, &str)> = trial
        .crosses
        .iter()
        .flat_map(|c| {
            [
                (c.trigger.as_str(), c.victim.as_str()),
                (c.victim.as_str(), c.trigger.as_str()),
            ]
        })
        .collect();
    let mut scan = Vec::new();
    for (i, a) in trial.factors.iter().enumerate() {
        for b in &trial.factors[i + 1..] {
            if declared.contains(&(a.id.as_str(), b.id.as_str())) {
                continue;
            }
            let label = format!("{} \u{d7} {}", a.id, b.id);
            scan.push(pair(&whole, &a.id, &b.id, label, "scan"));
        }
    }
    rank(&mut scan);
    out.extend(scan);
    out
}

fn pair(
    whole: &[&Vec<(&Cell, usize, usize)>],
    a: &str,
    b: &str,
    label: String,
    kind: &'static str,
) -> Outcome {
    let order = [Arm::Neither, Arm::OnlyA, Arm::OnlyB, Arm::Both];
    let mut deltas = Vec::new();
    let mut arms: Vec<(Arm, usize, usize)> = order.iter().map(|&a| (a, 0, 0)).collect();
    for found in whole {
        let mut tally = [(0usize, 0usize); 4];
        for (cell, n, k) in found.iter() {
            let slot = usize::from(cell.factors.iter().any(|f| f == a))
                + 2 * usize::from(cell.factors.iter().any(|f| f == b));
            tally[slot].0 += n;
            tally[slot].1 += k;
        }
        if tally.iter().any(|&(n, _)| n == 0) {
            continue;
        }
        let rate = |slot: usize| tally[slot].1 as f64 / tally[slot].0 as f64;
        deltas.push((rate(3) - rate(1)) - (rate(2) - rate(0)));
        for (slot, arm) in arms.iter_mut().enumerate() {
            arm.1 += tally[slot].0;
            arm.2 += tally[slot].1;
        }
    }
    summarise(label, kind, &deltas, arms)
}
