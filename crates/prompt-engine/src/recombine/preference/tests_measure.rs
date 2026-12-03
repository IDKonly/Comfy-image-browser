use std::collections::{BTreeSet, HashMap, HashSet};

use super::effects::{companion, scatter};
use super::tests::{five, obs, render, render_factorial, scenery, session};
use super::*;
use crate::recombine::avoid::Avoided;
use crate::tagdict::normalize_tag;

#[test]
fn a_factorial_round_reads_back_without_knowing_the_workflows_block() {
    let ledger = Ledger::build(scenery(1000));
    let factors = five();
    let cells = factorial_trial(&ledger, &factors, 60, &Avoided::default());
    let trial = Trial {
        id: "f".into(),
        cells,
        factors,
        crosses: Vec::new(),
    };
    let bare = measure(&trial, &render_factorial(&trial, |_| 0.6, 2));
    let mut blocked = trial.clone();
    for cell in &mut blocked.cells {
        cell.text = format!(
            "masterpiece, best quality, usa37107692, flat color, narrow waist, @shim 46, {}",
            cell.text
        );
    }
    let found = measure(&trial, &render_factorial(&blocked, |_| 0.6, 2));
    assert_eq!(found[0].blocks, 60);
    assert_eq!(found[0].arms, bare[0].arms);
}

#[test]
fn a_question_no_block_could_answer_is_reported_as_answering_nothing() {
    let ledger = Ledger::build(scenery(400));
    let factors = five();
    let cells = factorial_trial(&ledger, &factors, 30, &Avoided::default());
    let trial = Trial {
        id: "f".into(),
        cells,
        factors,
        crosses: vec![Cross {
            trigger: "hat".into(),
            victim: "scarf".into(),
            label: "headwear".into(),
        }],
    };
    let mut rendered = render_factorial(&trial, |_| 0.6, 1);
    rendered
        .observations
        .retain(|o| !o.file.ends_with("#3-0.png"));
    let rendered = Ledger::build(rendered.observations);
    let found = measure(&trial, &rendered);
    assert!(found.iter().all(|o| o.blocks == 0), "{found:?}");
    assert!(found.iter().all(|o| o.arms.iter().all(|&(_, n, _)| n == 0)));
}

#[test]
fn no_two_cells_in_a_round_are_the_same_prompt() {
    let mut rows = session("2026-01-01", 600, 0.6, "no panties", -0.25);
    rows.extend(session("2026-01-02", 600, 0.5, "no panties", -0.25));
    let ledger = Ledger::build(rows);
    let tags = tag_effects(&ledger);
    let rules = rule_effects(&ledger, None);
    let trial = propose(&ledger, &rules, &tags, 400, None, &Avoided::default());
    let texts: HashSet<&str> = trial.cells.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(texts.len(), trial.cells.len());
    let mut arms: HashMap<&str, usize> = HashMap::new();
    let mut units: HashMap<&str, HashSet<&str>> = HashMap::new();
    for cell in &trial.cells {
        *arms.entry(cell.block.as_str()).or_default() += 1;
        units
            .entry(cell.unit.as_str())
            .or_default()
            .insert(cell.block.as_str());
    }
    assert!(arms.values().all(|&n| n == 2 || n == 4), "{arms:?}");
    for (unit, blocks) in &units {
        assert!(
            blocks.len() >= MIN_BLOCKS,
            "{unit} got {} blocks",
            blocks.len()
        );
    }
}

#[test]
fn a_round_read_back_recovers_the_difference_it_was_designed_to_find() {
    let ledger = Ledger::build(scenery(400));
    let trial = Trial::arms("t", pair_trial(&ledger, "thighhighs", "no panties", 30));
    let rendered = render(
        &trial,
        |arm| match arm {
            Arm::Neither | Arm::OnlyA => 0.8,
            Arm::OnlyB => 0.7,
            _ => 0.2,
        },
        6,
        None,
    );
    let found = measure(&trial, &rendered);
    assert_eq!(found.len(), 1);
    let pair = &found[0];
    assert_eq!(pair.kind, "pair");
    assert_eq!(pair.blocks, 30);
    assert!((pair.delta + 0.5).abs() < 0.15, "{:?}", pair.delta);
    assert!(pair.high < 0.0);
    assert!(pair.as_evidence().is_none());
}

#[test]
fn a_block_missing_an_arm_answers_nothing_and_takes_its_other_arms_with_it() {
    let ledger = Ledger::build(scenery(400));
    let trial = Trial::arms("t", pair_trial(&ledger, "thighhighs", "no panties", 8));
    let rendered = render(&trial, |_| 0.5, 4, Some(Arm::Both));
    let found = measure(&trial, &rendered);
    assert_eq!(found[0].blocks, 0);
    assert!(found[0].arms.iter().all(|&(_, n, _)| n == 0));
}

#[test]
fn a_rule_trial_reads_back_as_the_evidence_line_the_rule_would_carry() {
    let scenery = [
        "outdoors",
        "indoors",
        "beach",
        "classroom",
        "rooftop",
        "forest",
    ];
    let mut rows = Vec::new();
    for i in 0..120 {
        let tags = vec![
            "1girl",
            "solo",
            "blue eyes",
            "blindfold",
            scenery[i % scenery.len()],
            "day",
            "tree",
            "shirt",
            "skirt",
            "smile",
        ];
        rows.push(obs(
            &format!("2026-01-01-{i:04}.png"),
            i % 3 == 0,
            "2026-01-01",
            &tags,
        ));
    }
    let ledger = Ledger::build(rows);
    let trial = Trial::arms("t", rule_trial(&ledger, "occlusion.eyes", 6, None));
    assert_eq!(trial.cells.len(), 12);
    let rendered = render(
        &trial,
        |arm| if arm == Arm::Resolved { 0.9 } else { 0.4 },
        40,
        None,
    );
    let found = measure(&trial, &rendered);
    assert_eq!(found[0].kind, "rule");
    assert!((found[0].delta - 0.5).abs() < 0.12, "{:?}", found[0].delta);
    let evidence = found[0].evidence().expect("evidence");
    assert!(!evidence.rejects());
    let line = found[0].as_evidence().unwrap();
    assert!(line.ends_with("pairs: 6 }"), "{line}");
}

#[test]
fn a_session_nobody_went_through_cannot_drag_down_the_tags_it_happened_to_hold() {
    let mut rows = session("2026-01-01", 400, 0.7, "no panties", -0.2);
    for i in 0..400 {
        let tags = vec![
            "1girl",
            "solo",
            "shirt",
            "skirt",
            "outdoors",
            "day",
            "tree",
            "smile",
            "no panties",
        ];
        rows.push(obs(
            &format!("2026-01-02-{i:04}.png"),
            false,
            "2026-01-02",
            &tags,
        ));
    }
    let ledger = Ledger::build(rows);
    let found = tag_effects(&ledger)
        .into_iter()
        .find(|e| e.label == "no panties")
        .expect("the culled day still speaks");
    assert!((found.delta + 0.2).abs() < 0.03, "{:?}", found.delta);
    assert_eq!(found.strata, 1);
}

#[test]
fn the_tag_to_pair_against_is_the_one_that_arrives_together_not_the_one_in_every_prompt() {
    let mut rows = Vec::new();
    for i in 0..600 {
        let mut tags = vec![
            "1girl", "solo", "shirt", "skirt", "outdoors", "day", "tree", "smile",
        ];
        if i % 6 == 0 {
            tags.push("all fours");
            tags.push("from behind");
        } else if i % 5 == 0 {
            tags.push("from behind");
        }
        rows.push(obs(
            &format!("2026-01-01-{i:04}.png"),
            i % 3 != 0,
            "2026-01-01",
            &tags,
        ));
    }
    let ledger = Ledger::build(rows);
    assert_eq!(
        companion(&ledger, "all fours").as_deref(),
        Some("from behind")
    );
}

#[test]
fn a_round_is_queued_so_that_no_scene_sits_beside_its_other_arms() {
    let ledger = Ledger::build(scenery(600));
    let built = pair_trial(&ledger, "thighhighs", "no panties", 40);
    assert_eq!(built.len(), 160);
    let queued = scatter(built.clone(), 7);

    let mut ids: Vec<&str> = queued.iter().map(|c| c.id.as_str()).collect();
    ids.sort_unstable();
    let mut before: Vec<&str> = built.iter().map(|c| c.id.as_str()).collect();
    before.sort_unstable();
    assert_eq!(ids, before);

    let closest = |cells: &[Cell]| {
        let mut last: HashMap<&str, usize> = HashMap::new();
        let mut closest = usize::MAX;
        for (i, cell) in cells.iter().enumerate() {
            if let Some(&earlier) = last.get(cell.block.as_str()) {
                closest = closest.min(i - earlier);
            }
            last.insert(cell.block.as_str(), i);
        }
        closest
    };
    for seed in 0..40 {
        let gap = closest(&scatter(built.clone(), seed));
        assert!(gap > SPREAD, "seed {seed}: {gap}");
    }

    let again = scatter(built.clone(), 7);
    assert!(queued.iter().zip(&again).all(|(a, b)| a.id == b.id));
    let other = scatter(built, 8);
    assert!(queued.iter().zip(&other).any(|(a, b)| a.id != b.id));
}

#[test]
fn a_round_never_spends_more_renders_than_it_was_given() {
    let mut rows = session("2026-01-01", 600, 0.6, "no panties", -0.25);
    rows.extend(session("2026-01-02", 600, 0.5, "no panties", -0.25));
    let ledger = Ledger::build(rows);
    let tags = tag_effects(&ledger);
    let rules = rule_effects(&ledger, None);
    let trial = propose(&ledger, &rules, &tags, 80, None, &Avoided::default());
    assert!(trial.cells.len() <= 80 + 4);
    assert_eq!(trial.prompt_file().lines().count(), trial.cells.len());
    let unique: HashSet<&str> = trial.cells.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(unique.len(), trial.cells.len());
}

#[test]
fn a_rendered_cell_comes_back_as_an_observation_of_the_prompt_it_was_built_from() {
    let rows = session("2026-01-01", 400, 0.6, "no panties", -0.2);
    let ledger = Ledger::build(rows);
    let cells = pair_trial(&ledger, "thighhighs", "no panties", 2);
    for cell in &cells {
        let back = from_prompt(
            "2026-02-01/_Keep/x.png",
            Verdict::Keep,
            &cell.text,
            "m".into(),
            None,
        );
        let mine: BTreeSet<String> = cell.text.split(", ").map(normalize_tag).collect();
        assert_eq!(back.tags, mine);
        assert_eq!(back.day, "2026-02-01");
    }
}
