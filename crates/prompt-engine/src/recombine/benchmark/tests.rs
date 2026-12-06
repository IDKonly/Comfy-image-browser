use std::collections::HashSet;
use std::path::Path;

use super::runner::{garments, one_subject, recombined, tag_set};
use super::*;
use crate::recombine::conflicts::{self, ResolveOptions};
use crate::recombine::decompose::{decompose, PlacedTag};
use crate::tagdict::normalize_tag;
use crate::traits::{ExtractedMetadata, MetadataSource};
use crate::workshop::utils::{split_prompt_tags, Rng};

const VOCAB: &[&str] = &[
    "smile",
    "blush",
    "white shirt",
    "black skirt",
    "jacket",
    "collarbone",
    "bare shoulders",
    "ponytail",
    "twintails",
    "bangs",
    "sidelocks",
    "ahoge",
    "hand up",
    "arms behind back",
    "classroom",
    "window",
    "sky",
    "cloud",
    "tree",
    "flower",
    "bench",
    "sweater",
    "hoodie",
    "frills",
    "shorts",
    "belt",
    "school uniform",
    "cardigan",
    "pleated skirt",
    "long sleeves",
];

fn vocab_line(n: u64, subject: &str) -> String {
    let mut rng = Rng(n.wrapping_mul(7919).wrapping_add(1));
    let mut picked: Vec<&str> = Vec::new();
    while picked.len() < 10 {
        let tag = VOCAB[(rng.next_u64() % VOCAB.len() as u64) as usize];
        if !picked.contains(&tag) {
            picked.push(tag);
        }
    }
    format!("{subject}, {}", picked.join(", "))
}

fn prompts(groups: &[(&str, usize)], offset: u64) -> Vec<SourcePrompt> {
    let mut out = Vec::new();
    let mut n = offset;
    for (subject, count) in groups {
        for _ in 0..*count {
            n += 1;
            out.push(SourcePrompt {
                text: vocab_line(n, subject),
                origin: format!("o{n}"),
            });
        }
    }
    out
}

fn inputs() -> Inputs {
    Inputs {
        expression: prompts(
            &[
                ("1girl, solo, closed eyes, blue eyes", 8),
                ("1girl, solo, nude, white dress", 8),
                ("1girl, solo, standing, sitting", 8),
                ("1boy, 1girl, hetero, closed eyes, blue eyes", 6),
                ("1girl, solo, boots, toes", 8),
                ("1girl, solo, masterpiece, best quality", 20),
            ],
            0,
        ),
        queue: prompts(
            &[
                ("1girl, solo, upper body, full body", 8),
                ("1girl, solo, closed eyes, green eyes", 8),
                ("1girl, solo, no panties", 8),
                ("1girl, solo", 20),
            ],
            1000,
        ),
        corpus: (0..40)
            .map(|n| CorpusLine {
                source: format!("c{n}.png"),
                prompt: vocab_line(5000 + n, "1girl, solo, blue eyes, long hair"),
            })
            .collect(),
        characters: vec!["1girl, pink hair, green eyes".to_string()],
        missing_wildcards: Vec::new(),
    }
}

fn options() -> BuildOptions {
    BuildOptions {
        seed: 3,
        pairs_scale: 8,
        pipeline_pairs: 4,
        generator_prompts: 4,
        sample_pool: 1000,
        ..Default::default()
    }
}

fn plan() -> Plan {
    build(&inputs(), None, &options())
}

fn tags(text: &str) -> HashSet<String> {
    text.split(", ").map(normalize_tag).collect()
}

fn placed(text: &str) -> Vec<PlacedTag> {
    decompose(&split_prompt_tags(text), None)
        .placed()
        .cloned()
        .collect()
}

fn pairs<'p>(plan: &'p Plan, unit: &str) -> Vec<(&'p PlanPrompt, &'p PlanPrompt)> {
    let mut ids: Vec<&str> = plan
        .prompts
        .iter()
        .filter(|p| p.unit == unit)
        .filter_map(|p| p.pair.as_deref())
        .collect();
    ids.dedup();
    ids.into_iter()
        .map(|id| {
            let arm = |i: usize| {
                plan.prompts
                    .iter()
                    .filter(|p| p.pair.as_deref() == Some(id))
                    .nth(i)
                    .unwrap()
            };
            (arm(0), arm(1))
        })
        .collect()
}

#[test]
fn a_rule_pair_is_that_one_rule_applied_to_a_real_single_subject_prompt() {
    let plan = plan();
    let all: Vec<&str> = conflicts::catalog().iter().map(|r| r.id).collect();
    let mut seen = 0;
    for case in CASES {
        for (a, b) in pairs(&plan, case.id) {
            seen += 1;
            let disabled: HashSet<String> = all
                .iter()
                .filter(|id| **id != case.rule)
                .map(|id| id.to_string())
                .collect();
            let (kept, _) = conflicts::resolve(
                placed(&a.text),
                &ResolveOptions {
                    disabled: &disabled,
                    ..Default::default()
                },
            );
            assert_eq!(
                tag_set(&kept),
                tags(&b.text),
                "{}",
                a.pair.as_deref().unwrap()
            );
            let (_, edits) = conflicts::resolve(placed(&a.text), &ResolveOptions::default());
            assert!(
                edits.iter().all(|e| e.rule_id == case.rule),
                "another rule fired on {}",
                a.text
            );
            assert!(!tags(&a.text).contains("hetero"), "{}", a.text);
            assert!(!a.victims.is_empty() && b.victims.is_empty());
        }
    }
    assert!(seen > 0);
}

#[test]
fn the_focus_names_tags_both_arms_carry() {
    let plan = plan();
    for p in plan.prompts.iter().filter(|p| p.group != "quality") {
        assert!(!p.focus.is_empty(), "{} has no focus", p.id);
        for tag in p.focus.split(", ") {
            assert!(
                tags(&p.text).contains(&normalize_tag(tag)),
                "{tag} not in {}",
                p.text
            );
        }
    }
}

#[test]
fn both_production_sources_feed_the_rule_study() {
    let plan = plan();
    let sources: HashSet<&str> = plan
        .prompts
        .iter()
        .filter(|p| p.unit == "eyes.closed")
        .map(|p| p.source)
        .collect();
    assert!(
        sources.contains("expression") && sources.contains("queue"),
        "{sources:?}"
    );
}

#[test]
fn the_on_off_study_applies_every_rule() {
    let plan = plan();
    let mut seen = 0;
    for unit in ["pipeline.expression", "pipeline.queue"] {
        for (off, on) in pairs(&plan, unit) {
            seen += 1;
            assert_eq!((off.arm, on.arm), ("off", "on"));
            let (kept, edits) = conflicts::resolve(placed(&off.text), &ResolveOptions::default());
            assert!(!edits.is_empty());
            assert_eq!(tag_set(&kept), tags(&on.text));
        }
    }
    assert!(seen > 0);
}

#[test]
fn generators_are_compared_as_generated() {
    let plan = plan();
    let unit = plan.units.iter().find(|u| u.id == "generators").unwrap();
    let arms: Vec<&str> = unit.arms.iter().map(|a| a.id).collect();
    for arm in ["expression", "queue", "corpus"] {
        assert!(arms.contains(&arm), "{arm} missing");
        let n = plan
            .prompts
            .iter()
            .filter(|p| p.unit == "generators" && p.arm == arm)
            .count();
        assert!(n > 0 && n <= 4, "{arm}: {n}");
    }
}

#[test]
fn prevalence_is_measured_per_source() {
    let plan = plan();
    let expression = plan.sources.iter().find(|s| s.id == "expression").unwrap();
    assert!(expression.conflict_share > 0.0 && expression.conflict_share < 1.0);
    let queue = plan.sources.iter().find(|s| s.id == "queue").unwrap();
    assert!(queue.rules.iter().any(|r| r.rule == "framing.shot"));
}

#[test]
fn boosters_never_reach_a_prompt_and_the_source_order_is_kept() {
    let plan = plan();
    for p in &plan.prompts {
        assert!(!tags(&p.text).contains("masterpiece"), "{}", p.text);
        assert!(!p.text.is_empty());
    }
    for (a, _) in pairs(&plan, "eyes.closed") {
        let order: Vec<&str> = a.text.split(", ").collect();
        let girl = order.iter().position(|t| *t == "1girl").unwrap();
        let eyes = order.iter().position(|t| *t == "closed eyes").unwrap();
        assert!(girl < eyes, "{}", a.text);
    }
}

#[test]
fn no_prompt_can_be_mistaken_for_another() {
    let plan = plan();
    for x in &plan.prompts {
        for y in &plan.prompts {
            if x.id == y.id || (x.pair.is_some() && x.pair == y.pair) {
                continue;
            }
            assert!(
                !tags(&x.text).is_subset(&tags(&y.text)),
                "{} sits inside {}",
                x.id,
                y.id
            );
        }
    }
    let file = prompt_file(&plan);
    assert_eq!(
        file.lines().collect::<HashSet<_>>().len(),
        plan.prompts.len()
    );
}

#[test]
fn a_named_girl_beside_a_wildcard_boy_is_two_people() {
    assert!(!one_subject(&placed(
        "nakiri ayame, medium breasts, closed eyes, 1boy, standing"
    )));
    assert!(!one_subject(&placed(
        "1girl, solo, closed eyes, hug from behind"
    )));
    assert!(one_subject(&placed(
        "hakos baelz, blue eyes, medium breasts, closed eyes"
    )));
    assert!(one_subject(&placed("1girl, solo, closed eyes, blue eyes")));
    assert!(one_subject(&placed("1boy, solo, short hair, closed eyes")));
}

#[test]
fn a_clothing_question_names_real_garments() {
    let b = placed(
        "1girl, covered navel, clitoral hood, clothes lift, black socks, blue pleated skirt, shirt",
    );
    assert_eq!(garments(&b), vec!["blue pleated skirt", "black socks"]);
}

fn extension(base: &Plan) -> Plan {
    build(
        &inputs(),
        None,
        &BuildOptions {
            existing_prompts: base.prompts.iter().map(|p| p.text.clone()).collect(),
            id_prefix: "x".to_string(),
            pairs_scale: 20,
            pipeline_pairs: 8,
            generator_prompts: 0,
            ..options()
        },
    )
}

#[test]
fn an_extension_never_repeats_or_shadows_the_plan_it_extends() {
    let base = plan();
    let extra = extension(&base);
    assert!(
        !extra.prompts.is_empty(),
        "the synthetic corpus has room for more"
    );
    for x in &extra.prompts {
        assert!(x.id.starts_with('x'), "{}", x.id);
        assert!(
            x.pair.as_deref().is_none_or(|p| p.contains("#x")),
            "{:?}",
            x.pair
        );
        for b in &base.prompts {
            let (tx, tb) = (tags(&x.text), tags(&b.text));
            assert!(
                !tx.is_subset(&tb) && !tb.is_subset(&tx),
                "{} shadows {}",
                x.id,
                b.id
            );
        }
    }
}

#[test]
fn a_merged_plan_keeps_the_base_prompts_and_its_id() {
    let base = plan();
    let extra = extension(&base);
    let read_back = plan_from_html(&render_html(&base)).unwrap();
    assert_eq!(
        read_back["prompts"].as_array().unwrap().len(),
        base.prompts.len()
    );
    let merged = merge_into(read_back, &extra).unwrap();
    assert_eq!(merged["id"], base.id.as_str());
    assert_eq!(
        merged["prompts"].as_array().unwrap().len(),
        base.prompts.len() + extra.prompts.len()
    );
    for unit in &extra.units {
        let before = base
            .units
            .iter()
            .find(|u| u.id == unit.id)
            .map_or(0, |u| u.planned);
        let after = merged["units"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["id"] == unit.id.as_str())
            .map_or(0, |u| u["planned"].as_u64().unwrap() as usize);
        assert_eq!(after, before + unit.planned, "{}", unit.id);
    }
    assert!(render_html(&merged).contains(&base.id));
    assert!(merge_into(plan_from_html(&render_html(&base)).unwrap(), &base).is_err());
}

#[test]
fn the_plan_is_reproducible() {
    assert_eq!(plan().id, plan().id);
    assert_eq!(prompt_file(&plan()), prompt_file(&plan()));
}

#[test]
fn every_case_names_a_real_rule_and_can_be_asked() {
    let known: HashSet<&str> = conflicts::catalog().iter().map(|r| r.id).collect();
    for case in CASES {
        assert!(known.contains(case.rule), "{}", case.id);
        assert!(!case.fail.is_empty() && case.pairs > 0);
        if case.focus != Focus::Trigger || case.trigger.is_some() {
            continue;
        }
        panic!("{} asks about its trigger but has none", case.id);
    }
}

#[test]
fn the_page_embeds_the_plan_without_breaking_out_of_its_script_block() {
    let mut plan = plan();
    plan.prompts[0].text.push_str(", </script><!--");
    let html = render_html(&plan);
    assert!(!html.contains("__BENCHMARK_DATA__"));
    assert!(html.contains(&plan.id));
    assert_eq!(
        html.matches("</script>").count(),
        SCORER_TEMPLATE.matches("</script>").count()
    );
    assert!(!html.contains("<!--"));
}

#[test]
fn recombined_reuses_prepared_corpus_across_multiple_rounds() {
    let inp = inputs();
    let characters = vec![
        "1girl, pink hair, green eyes".to_string(),
        "1girl, black hair, red eyes".to_string(),
    ];
    // Request 15 prompts (> PER_CHARACTER=5 -> runs multiple rounds reusing the hoisted PreparedCorpus).
    let generated = recombined(&inp.corpus, &characters, &[], 15, 42, None);
    assert_eq!(generated.len(), 15);
    for sp in &generated {
        assert!(!sp.text.trim().is_empty());
        assert!(characters.contains(&sp.origin));
    }
}

#[test]
fn scorer_html_revokes_gallery_blob_urls_on_rerender_and_unload() {
    assert!(SCORER_TEMPLATE.contains("URL.createObjectURL"));
    assert!(SCORER_TEMPLATE.contains("URL.revokeObjectURL"));
    assert!(SCORER_TEMPLATE.contains("revokeGalleryUrls"));
    assert!(SCORER_TEMPLATE.contains("beforeunload"));
    assert!(SCORER_TEMPLATE.contains("galleryUrls.push"));
}

struct MockQueueMeta;
impl MetadataSource for MockQueueMeta {
    fn read_metadata(&self, path: &Path) -> Result<ExtractedMetadata, String> {
        Ok(ExtractedMetadata {
            prompt: format!(
                "1girl, solo, {}",
                path.file_stem().unwrap().to_string_lossy()
            ),
            ..Default::default()
        })
    }
    fn read_text_chunks(&self, _path: &Path) -> Result<Vec<(String, String)>, String> {
        Ok(vec![(
            "prompt".into(),
            r#"{"1":{"class_type":"TextQueueLine","inputs":{"text":"1girl, solo, smile\n1girl, solo, blush"}}}"#.into(),
        )])
    }
}

#[test]
fn read_corpus_and_queue_prompts_use_metadata_source() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("img1.png"), b"").unwrap();
    std::fs::write(dir.path().join("img2.png"), b"").unwrap();

    let dir_str = dir.path().to_string_lossy().into_owned();
    let corpus = read_corpus_with_source(&dir_str, &MockQueueMeta);
    assert_eq!(corpus.len(), 2);

    let queue = read_queue_prompts_with_source(&dir_str, 10, &MockQueueMeta);
    assert_eq!(queue.len(), 2);
    assert_eq!(queue[0].text, "1girl, solo, smile");
    assert_eq!(queue[1].text, "1girl, solo, blush");
}
