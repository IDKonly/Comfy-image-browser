use std::collections::{BTreeSet, HashMap, HashSet};

use super::corpus::fnv;
use super::effects::interaction;
use super::*;
use crate::recombine::avoid::Avoided;
use crate::recombine::conflicts::{self, ResolveOptions};
use crate::recombine::decompose::decompose;

pub(super) fn obs(file: &str, keep: bool, day: &str, tags: &[&str]) -> Observation {
    let prompt = tags.join(", ");
    from_prompt(
        &format!("{day}/_x/{file}"),
        if keep { Verdict::Keep } else { Verdict::Drop },
        &prompt,
        "m".to_string(),
        None,
    )
}

pub(super) fn session(day: &str, n: usize, base: f64, tag: &str, cost: f64) -> Vec<Observation> {
    let mut out = Vec::new();
    for i in 0..n {
        let carries = i % 2 == 0;
        let rate = if carries { base + cost } else { base };
        let position = (i / 2) as f64 / (n / 2) as f64;
        let mut tags = vec![
            "1girl", "solo", "outdoors", "shirt", "skirt", "smile", "day", "tree",
        ];
        if carries {
            tags.push(tag);
        }
        if i % 3 == 0 {
            tags.push("umbrella");
        }
        if i % 5 == 0 {
            tags.push("cloud");
        }
        out.push(obs(
            &format!("{day}-{i:04}.png"),
            position < rate,
            day,
            &tags,
        ));
    }
    out
}

#[test]
fn a_tag_that_costs_renders_is_found_with_the_size_it_costs() {
    let mut rows = session("2026-01-01", 400, 0.7, "no panties", -0.2);
    rows.extend(session("2026-01-02", 400, 0.4, "no panties", -0.2));
    let ledger = Ledger::build(rows);
    let effects = tag_effects(&ledger);
    let found = effects
        .iter()
        .find(|e| e.label == "no panties")
        .expect("the tag is tested");
    assert!((found.delta + 0.2).abs() < 0.03, "{:?}", found.delta);
    assert!(found.low < -0.2 && found.high > -0.2, "{found:?}");
    assert!(found.q < 0.01, "{}", found.q);
    assert_eq!(found.strata, 2);
}

#[test]
fn a_session_the_user_kept_whole_tells_us_nothing_about_the_tags_in_it() {
    let mut rows = session("2026-01-01", 400, 0.7, "no panties", -0.2);
    let mut untouched = session("2026-01-02", 400, 1.0, "bicycle", 0.0);
    for row in &mut untouched {
        row.verdict = Verdict::Keep;
        row.keeps = 1;
    }
    rows.extend(untouched);
    let ledger = Ledger::build(rows);
    let effects = tag_effects(&ledger);
    assert!(
        effects.iter().all(|e| e.label != "bicycle"),
        "a tag seen only where everything was kept cannot be scored"
    );
    let found = effects.iter().find(|e| e.label == "no panties").unwrap();
    assert_eq!(found.strata, 1, "only the culled session contributes");
}

#[test]
fn a_tag_that_only_rides_along_with_one_character_is_not_credited_with_its_keep_rate() {
    let mut rows = Vec::new();
    for i in 0..300 {
        let hers = i % 2 == 0;
        let tags: Vec<&str> = if hers {
            vec![
                "1girl",
                "solo",
                "kisaki (blue archive)",
                "grey hair",
                "grey eyes",
                "halo",
                "shirt",
                "skirt",
                "outdoors",
            ]
        } else {
            vec![
                "1girl",
                "solo",
                "aris (blue archive)",
                "black hair",
                "red eyes",
                "halo",
                "shirt",
                "skirt",
                "outdoors",
            ]
        };
        rows.push(obs(
            &format!("2026-01-01-{i:04}.png"),
            hers,
            "2026-01-01",
            &tags,
        ));
    }
    let ledger = Ledger::build(rows);
    let effects = tag_effects(&ledger);
    assert!(
        effects.iter().all(|e| e.label != "grey hair"),
        "a character's own hair colour is held fixed, not tested: {:?}",
        effects.iter().map(|e| &e.label).collect::<Vec<_>>()
    );
}

#[test]
fn tags_that_never_arrive_apart_are_named_beside_each_other() {
    let mut rows = session("2026-01-01", 600, 0.6, "leotard", -0.3);
    for row in &mut rows {
        if row.tags.contains("leotard") {
            row.tags.insert("earclip".to_string());
            row.tags.insert("grey sweater".to_string());
        }
    }
    let ledger = Ledger::build(rows);
    let effects = tag_effects(&ledger);
    let found = effects
        .iter()
        .find(|e| e.label == "leotard")
        .expect("tested");
    assert!(
        found.travels_with.contains(&"earclip".to_string())
            && found.travels_with.contains(&"grey sweater".to_string()),
        "{:?}",
        found.travels_with
    );
    let alone = effects
        .iter()
        .find(|e| e.label == "umbrella")
        .expect("tested");
    assert!(alone.travels_with.is_empty(), "{:?}", alone.travels_with);
}

#[test]
fn the_false_discovery_rate_never_falls_below_the_p_value_it_corrects() {
    let mut rows = session("2026-01-01", 600, 0.6, "cameltoe", -0.15);
    rows.extend(session("2026-01-02", 600, 0.5, "cameltoe", -0.15));
    let ledger = Ledger::build(rows);
    let effects = tag_effects(&ledger);
    assert!(effects.len() > 1);
    for e in &effects {
        assert!(e.q >= e.p - 1e-12, "{} q {} < p {}", e.label, e.q, e.p);
        assert!(e.q <= 1.0);
    }
    for pair in effects.windows(2) {
        assert!(pair[0].q <= pair[1].q + 1e-12, "q must not fall as p rises");
    }
}

#[test]
fn an_interaction_separates_a_bad_pair_from_two_bad_tags() {
    let mut rows = Vec::new();
    for i in 0..1200 {
        let a = i % 2 == 0;
        let b = (i / 2) % 2 == 0;
        let rate = 0.8 - 0.1 * f64::from(b) - 0.3 * f64::from(a && b);
        let position = (i / 4) as f64 / 300.0;
        let mut tags = vec![
            "1girl", "solo", "shirt", "skirt", "outdoors", "day", "tree", "smile",
        ];
        if a {
            tags.push("nude");
        }
        if b {
            tags.push("bra");
        }
        rows.push(obs(
            &format!("2026-01-01-{i:04}.png"),
            position < rate,
            "2026-01-01",
            &tags,
        ));
    }
    let ledger = Ledger::build(rows);
    let found = interaction(&ledger, "nude", "bra").expect("all four cells are present");
    assert!((found.delta + 0.3).abs() < 0.05, "{:?}", found.delta);
    assert!(
        found.high < 0.0,
        "the pair is worse than its parts: {found:?}"
    );
}

#[test]
fn cached_baseline_conflicts_resolve_matches_uncached_verdicts() {
    let mut rows = Vec::new();
    for i in 0..120 {
        let mut tags = vec![
            "1girl",
            "solo",
            "blue eyes",
            "blindfold",
            "outdoors",
            "day",
            "tree",
            "shirt",
            "skirt",
            "smile",
        ];
        if i % 2 == 0 {
            tags.push("nude");
        }
        rows.push(obs(
            &format!("2026-01-01-{i:04}.png"),
            i % 3 == 0,
            "2026-01-01",
            &tags,
        ));
    }
    let ledger = Ledger::build(rows);
    let cache = ledger.baseline_cache(None);
    // 120 observations share only 2 distinct prompts, so baseline resolution deduplicates them.
    assert_eq!(cache.unique_prompt_count(), 2);

    let every: HashSet<String> = conflicts::catalog()
        .iter()
        .map(|r| r.id.to_string())
        .collect();
    let options = ResolveOptions {
        enabled_extra: &every,
        ..Default::default()
    };

    for (i, o) in ledger.observations.iter().enumerate() {
        let tags: Vec<String> = o.tags.iter().cloned().collect();
        let placed: Vec<_> = decompose(&tags, None).placed().cloned().collect();
        let (expected_resolved, expected_edits) = conflicts::resolve(placed, &options);
        let expected_after: Vec<String> = expected_resolved
            .iter()
            .map(|t| t.normalized.clone())
            .collect();
        let expected_fired: HashSet<&'static str> =
            expected_edits.iter().map(|e| e.rule_id).collect();

        let cached = cache.entry(i);
        assert_eq!(cached.after, expected_after);
        assert_eq!(cached.fired, expected_fired);
    }

    let effects = rule_effects(&ledger, None);
    let uncached_effects = rule_effects_with_cache(&ledger, &BaselineCache::build(&ledger, None));
    assert_eq!(effects.len(), uncached_effects.len());
    for (a, b) in effects.iter().zip(&uncached_effects) {
        assert_eq!(a.label, b.label);
        assert!((a.delta - b.delta).abs() < 1e-12);
    }
}

#[test]
fn a_pair_trial_changes_nothing_but_the_two_tags_under_test() {
    let ledger = Ledger::build(scenery(400));
    let cells = pair_trial(&ledger, "thighhighs", "no panties", 5);
    assert_eq!(cells.len(), 20);
    for block in cells.chunks(4) {
        let base: HashSet<&str> = block[0].text.split(", ").collect();
        assert!(!base.contains("thighhighs") && !base.contains("no panties"));
        for cell in block {
            let mine: HashSet<&str> = cell.text.split(", ").collect();
            let extra: BTreeSet<&&str> = mine.difference(&base).collect();
            let expected: BTreeSet<&&str> = match cell.arm {
                Arm::Neither => BTreeSet::new(),
                Arm::OnlyA => [&"thighhighs"].into_iter().collect(),
                Arm::OnlyB => [&"no panties"].into_iter().collect(),
                Arm::Both => [&"thighhighs", &"no panties"].into_iter().collect(),
                other => panic!("a pair trial has no {other:?} arm"),
            };
            assert_eq!(extra, expected, "{:?}", cell.text);
            assert!(mine.is_superset(&base), "the scene survives");
        }
        assert!(block.iter().all(|c| c.block == block[0].block));
    }
}

#[test]
fn a_rule_trial_pairs_a_real_conflict_with_the_same_prompt_resolved() {
    let mut rows = Vec::new();
    for i in 0..120 {
        let tags = vec![
            "1girl",
            "solo",
            "blue eyes",
            "blindfold",
            "outdoors",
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
    let cells = rule_trial(&ledger, "occlusion.eyes", 3, None);
    assert!(
        !cells.is_empty(),
        "a blindfold beside an eye colour trips the eye rule"
    );
    for block in cells.chunks(2) {
        assert_eq!(block[0].arm, Arm::Conflict);
        assert_eq!(block[1].arm, Arm::Resolved);
        let before: HashSet<&str> = block[0].text.split(", ").collect();
        let after: HashSet<&str> = block[1].text.split(", ").collect();
        assert!(after.is_subset(&before), "resolving only removes");
        assert!(before.contains("blue eyes") && !after.contains("blue eyes"));
        assert!(after.contains("blindfold"), "the occluder is what stays");
    }
}

pub(super) fn render(
    trial: &Trial,
    rate: impl Fn(Arm) -> f64,
    per_cell: usize,
    skip: Option<Arm>,
) -> Ledger {
    render_with(trial, rate, per_cell, skip, "")
}

fn render_with(
    trial: &Trial,
    rate: impl Fn(Arm) -> f64,
    per_cell: usize,
    skip: Option<Arm>,
    block: &str,
) -> Ledger {
    let mut rows = Vec::new();
    for cell in &trial.cells {
        if skip == Some(cell.arm) {
            continue;
        }
        let rate = rate(cell.arm);
        for r in 0..per_cell {
            let draw = (fnv(&format!("{}|{r}", cell.id)) % 1000) as f64 / 1000.0;
            rows.push(from_prompt(
                &format!("2026-02-01/_Keep/{}-{r}.png", cell.id),
                if draw < rate {
                    Verdict::Keep
                } else {
                    Verdict::Drop
                },
                &format!("{block}{}", cell.text),
                "m".to_string(),
                None,
            ));
        }
    }
    Ledger::build(rows)
}

#[test]
fn a_round_reads_back_without_knowing_the_workflows_block() {
    let ledger = Ledger::build(scenery(400));
    let trial = Trial::arms("t", pair_trial(&ledger, "thighhighs", "no panties", 30));
    let rates = |arm| match arm {
        Arm::Neither | Arm::OnlyA => 0.8,
        Arm::OnlyB => 0.7,
        _ => 0.2,
    };
    let plain = measure(&trial, &render(&trial, rates, 6, None));
    let blocked = measure(
        &trial,
        &render_with(
            &trial,
            rates,
            6,
            None,
            "masterpiece, best quality, usa37107692, flat color, narrow waist, @shim 46, ",
        ),
    );
    assert_eq!(blocked[0].blocks, 30);
    assert_eq!(blocked[0].arms, plain[0].arms);
}

pub(super) fn scenery(n: usize) -> Vec<Observation> {
    let hair = [
        "black hair",
        "blonde hair",
        "red hair",
        "blue hair",
        "pink hair",
        "grey hair",
        "brown hair",
    ];
    let where_ = [
        "outdoors",
        "indoors",
        "beach",
        "classroom",
        "rooftop",
        "forest",
        "kitchen",
        "bedroom",
        "park",
        "shrine",
        "cafe",
    ];
    let mood = [
        "smile",
        "frown",
        "pout",
        "grin",
        "smirk",
        "blush",
        "sweatdrop",
        "surprised",
        "sleepy",
        "serious",
        "wink",
        "laughing",
        "crying",
    ];
    let pose = ["standing", "sitting", "lying", "kneeling", "walking"];
    (0..n)
        .map(|i| {
            let tags = vec![
                "1girl",
                "solo",
                "long hair",
                "shirt",
                "skirt",
                "day",
                "tree",
                hair[i % hair.len()],
                where_[i % where_.len()],
                mood[i % mood.len()],
                pose[i % pose.len()],
            ];
            obs(
                &format!("2026-03-01-{i:04}.png"),
                i % 3 == 0,
                "2026-03-01",
                &tags,
            )
        })
        .collect()
}

pub(super) fn five() -> Vec<Factor> {
    ["no panties", "thighhighs", "barefoot", "hat", "scarf"]
        .into_iter()
        .map(|t| Factor {
            id: t.to_string(),
            add: vec![t.to_string()],
        })
        .collect()
}

#[test]
fn a_prompt_that_came_round_again_is_only_built_into_one_block() {
    let mut rows = scenery(40);
    for o in scenery(40) {
        rows.push(obs(
            &o.file
                .rsplit('/')
                .next()
                .expect("a name")
                .replace("2026-03", "2026-05"),
            true,
            "2026-05-01",
            &o.tags.iter().map(String::as_str).collect::<Vec<_>>(),
        ));
    }
    let ledger = Ledger::build(rows);
    assert_eq!(ledger.len(), 80, "both sessions are in the ledger");
    let cells = factorial_trial(&ledger, &five(), 60, &Avoided::default());
    let keys: HashSet<&str> = cells.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(keys.len(), cells.len(), "no prompt is in the round twice");
    assert_eq!(cells.len(), (40 / SPAN) * SPAN, "forty scenes, not eighty");
}

#[test]
fn a_name_in_brackets_is_written_so_the_sampler_reads_it_as_a_name() {
    let rows: Vec<Observation> = (0..40)
        .map(|i| {
            let scene = scenery(40).remove(i);
            let mut tags: Vec<&str> = scene.tags.iter().map(String::as_str).collect();
            tags.push("mari (blue archive)");
            tags.push("alternate breast size (larger)");
            obs(&format!("2026-06-01-{i:04}.png"), true, "2026-06-01", &tags)
        })
        .collect();
    let ledger = Ledger::build(rows);
    let trial = Trial {
        id: "f".into(),
        cells: factorial_trial(&ledger, &five(), 20, &Avoided::default()),
        factors: five(),
        crosses: Vec::new(),
    };
    assert!(!trial.cells.is_empty());
    for cell in &trial.cells {
        assert!(
            cell.text.contains(r"mari \(blue archive\)"),
            "{}",
            cell.text
        );
        assert!(
            cell.text.contains(r"alternate breast size \(larger\)"),
            "{}",
            cell.text
        );
        assert!(!cell.text.contains("mari (blue"));
        assert!(cell.key.contains("mari (blue archive)"), "{}", cell.key);
    }
    let found = measure(&trial, &render_factorial(&trial, |_| 0.6, 1));
    assert!(found.iter().all(|o| o.blocks == 40 / SPAN), "{found:?}");
}

#[test]
fn a_scene_carrying_a_tag_the_user_filters_out_is_never_built_into_a_round() {
    let mut rows = scenery(640);
    for (i, o) in rows.iter_mut().enumerate() {
        if i % 4 == 0 {
            o.tags.insert("speech bubble".into());
        }
    }
    let ledger = Ledger::build(rows);
    let avoided = Avoided {
        exact: BTreeSet::new(),
        partial: vec!["bubble".into()],
    };
    let cells = factorial_trial(&ledger, &five(), 30, &avoided);
    assert_eq!(cells.len(), 30 * SPAN);
    assert!(cells.iter().all(|c| !c.text.contains("bubble")));
}

#[test]
fn every_question_of_a_factorial_round_is_balanced_inside_every_block() {
    let ledger = Ledger::build(scenery(1000));
    let factors = five();
    let cells = factorial_trial(&ledger, &factors, 60, &Avoided::default());
    assert_eq!(cells.len(), 60 * SPAN);

    let factor_tags: HashSet<&str> = factors.iter().map(|f| f.id.as_str()).collect();
    let mut scenes_seen: HashSet<Vec<&str>> = HashSet::new();
    for cell in &cells {
        let mut scene: Vec<&str> = cell
            .text
            .split(", ")
            .filter(|t| !factor_tags.contains(t))
            .collect();
        scene.sort_unstable();
        assert!(
            scenes_seen.insert(scene),
            "a scene came round twice: {}",
            cell.text
        );
    }

    let mut columns: HashMap<&str, Vec<f64>> = HashMap::new();
    for block in cells.chunks(SPAN) {
        assert!(block.iter().all(|c| c.block == block[0].block));
        assert!(
            block[0].factors.is_empty() || block[0].factors.len() == factors.len(),
            "{:?}",
            block[0].factors
        );
        for factor in &factors {
            let on = block
                .iter()
                .filter(|c| c.factors.contains(&factor.id))
                .count();
            assert_eq!(on, SPAN / 2, "{} in {}", factor.id, block[0].block);
        }
        let sign = |cell: &Cell, f: &Factor| {
            if cell.factors.contains(&f.id) {
                1i32
            } else {
                -1
            }
        };
        for (i, a) in factors.iter().enumerate() {
            for b in &factors[i + 1..] {
                let both = block
                    .iter()
                    .filter(|c| c.factors.contains(&a.id) && c.factors.contains(&b.id))
                    .count();
                assert_eq!(both, SPAN / 4);
                for c in &factors {
                    let dot: i32 = block
                        .iter()
                        .map(|x| sign(x, a) * sign(x, b) * sign(x, c))
                        .sum();
                    assert_eq!(dot, 0);
                }
            }
        }
        for cell in block {
            let mine: HashSet<&str> = cell.text.split(", ").collect();
            let added: HashSet<&str> = mine.intersection(&factor_tags).copied().collect();
            let expected: HashSet<&str> = cell.factors.iter().map(String::as_str).collect();
            assert_eq!(added, expected, "{}", cell.text);
            for factor in &factors {
                columns.entry(factor.id.as_str()).or_default().push(
                    if cell.factors.contains(&factor.id) {
                        1.0
                    } else {
                        -1.0
                    },
                );
            }
        }
    }

    let bare = cells.iter().filter(|c| c.factors.is_empty()).count();
    let full = cells
        .iter()
        .filter(|c| c.factors.len() == factors.len())
        .count();
    assert_eq!((bare, full), (30, 30));

    for (i, a) in factors.iter().enumerate() {
        for b in &factors[i + 1..] {
            let (x, y) = (&columns[a.id.as_str()], &columns[b.id.as_str()]);
            let dot: f64 = x.iter().zip(y).map(|(p, q)| p * q).sum();
            assert!(dot.abs() < 1e-9);
        }
    }
}

fn uniform(seed: &str) -> f64 {
    let mut z = fnv(seed);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    (z >> 11) as f64 / (1u64 << 53) as f64
}

pub(super) fn render_factorial(
    trial: &Trial,
    rate: impl Fn(&Cell) -> f64,
    per_cell: usize,
) -> Ledger {
    let mut rows = Vec::new();
    for cell in &trial.cells {
        let rate = rate(cell);
        for r in 0..per_cell {
            let draw = uniform(&format!("{}|{r}|salt", cell.id));
            rows.push(from_prompt(
                &format!("2026-04-01/_Keep/{}-{r}.png", cell.id),
                if draw < rate {
                    Verdict::Keep
                } else {
                    Verdict::Drop
                },
                &cell.text,
                "m".to_string(),
                None,
            ));
        }
    }
    Ledger::build(rows)
}

#[test]
fn a_factorial_round_recovers_every_effect_planted_in_it_at_once() {
    let ledger = Ledger::build(scenery(2400));
    let factors = five();
    let cells = factorial_trial(&ledger, &factors, 150, &Avoided::default());
    let crosses = vec![Cross {
        trigger: "hat".into(),
        victim: "scarf".into(),
        label: "headwear".into(),
    }];
    let trial = Trial {
        id: "f".into(),
        cells,
        factors: factors.clone(),
        crosses,
    };

    let rendered = render_factorial(
        &trial,
        |cell| {
            let has = |t: &str| cell.factors.iter().any(|f| f == t);
            let mut rate: f64 = 0.55;
            rate += if has("no panties") { 0.20 } else { 0.0 };
            rate -= if has("thighhighs") { 0.10 } else { 0.0 };
            rate -= if has("hat") && has("scarf") {
                0.25
            } else {
                0.0
            };
            rate
        },
        2,
    );
    let found = measure(&trial, &rendered);
    let at = |unit: &str| {
        found
            .iter()
            .find(|o| o.unit == unit)
            .unwrap_or_else(|| panic!("{unit} was asked"))
    };
    assert_eq!(found.len(), factors.len() + 1 + 9);
    assert_eq!(found.iter().filter(|o| o.kind == "scan").count(), 9);
    assert!(found.iter().all(|o| o.blocks == 150));

    let planted = at("no panties");
    assert!((planted.delta - 0.20).abs() < 0.05, "{planted:?}");
    assert!(planted.low > 0.0 && planted.q < 0.01, "{planted:?}");
    let costly = at("thighhighs");
    assert!((costly.delta + 0.10).abs() < 0.05, "{costly:?}");
    assert!(costly.high < 0.0, "{costly:?}");
    let cross = at("headwear");
    assert_eq!(cross.kind, "cross");
    assert!((cross.delta + 0.25).abs() < 0.10, "{cross:?}");
    assert!(cross.high < 0.0);
    assert!(cross.as_evidence().is_none());

    let bare = at("barefoot");
    assert_eq!(bare.kind, "factor");
    assert!(bare.low < 0.0 && bare.high > 0.0);
    assert!(bare.q > 0.1);

    for e in found.iter().filter(|o| o.kind == "scan") {
        assert!(e.q > 0.1);
        assert!(e.as_evidence().is_none());
    }
}

#[test]
fn a_tag_that_is_merely_disliked_is_not_evidence_for_the_rule_that_drops_it() {
    let cross = |both: usize| Outcome {
        unit: "state.no-panties".into(),
        kind: "cross",
        blocks: 150,
        arms: vec![
            (Arm::Neither, 600, 171),
            (Arm::OnlyA, 600, 171),
            (Arm::OnlyB, 600, 121),
            (Arm::Both, 600, both),
        ],
        delta: 0.0,
        se: 0.0,
        low: 0.0,
        high: 0.0,
        q: 1.0,
    };
    let Some(conflicts::Evidence::Rendered {
        conflict, resolved, ..
    }) = cross(120).evidence()
    else {
        panic!("a cross on a catalogued rule is evidence");
    };
    assert!((conflict - resolved).abs() < 0.01);
    assert!(cross(120).evidence().expect("evidence").rejects());
    assert!(!cross(20).evidence().expect("evidence").rejects());
}

#[test]
fn a_conflict_nobody_asked_about_still_turns_up_in_the_scan() {
    let ledger = Ledger::build(scenery(2400));
    let factors = five();
    let cells = factorial_trial(&ledger, &factors, 150, &Avoided::default());
    let trial = Trial {
        id: "f".into(),
        cells,
        factors: factors.clone(),
        crosses: vec![Cross {
            trigger: "hat".into(),
            victim: "scarf".into(),
            label: "headwear".into(),
        }],
    };
    let rendered = render_factorial(
        &trial,
        |cell| {
            let has = |t: &str| cell.factors.iter().any(|f| f == t);
            if has("barefoot") && has("thighhighs") {
                0.25
            } else {
                0.65
            }
        },
        1,
    );
    let found = measure(&trial, &rendered);
    let scan: Vec<&Outcome> = found.iter().filter(|o| o.kind == "scan").collect();
    let hidden = scan
        .iter()
        .find(|o| o.unit.contains("barefoot") && o.unit.contains("thighhighs"))
        .expect("the pair is scanned");
    assert!((hidden.delta + 0.40).abs() < 0.12, "{hidden:?}");
    assert!(hidden.high < 0.0 && hidden.q < 0.05, "{hidden:?}");
    let claims: Vec<&str> = scan
        .iter()
        .filter(|o| o.q < 0.05)
        .map(|o| o.unit.as_str())
        .collect();
    assert_eq!(claims, vec![hidden.unit.as_str()], "{claims:?}");
    let declared = found
        .iter()
        .find(|o| o.unit == "headwear")
        .expect("declared");
    assert!(declared.low < 0.0 && declared.high > 0.0, "{declared:?}");
}
