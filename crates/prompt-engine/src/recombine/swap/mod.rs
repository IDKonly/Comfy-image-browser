//! Changing one component at a time.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::recombine::bindings::Bindings;
use crate::recombine::colour::{ColourStats, DecolourOptions, RecolourOptions};
use crate::recombine::conflicts::{Edit, PinPolicy};
use crate::recombine::cooc::CoocIndex;
use crate::recombine::wardrobe::Wardrobe;

mod assembly;
mod scoring;

pub use assembly::{recombine, recombine_with_corpus};
pub use scoring::corpus_contradictions;

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecombineOptions {
    pub count: u32,
    pub seed: u64,
    #[serde(default)]
    pub vary: Vec<String>,
    #[serde(default)]
    pub pinned_character: Vec<String>,
    #[serde(default)]
    pub pin_policy: PinPolicy,
    #[serde(default)]
    pub independent_donors: bool,
    #[serde(default)]
    pub outfit_pieces: bool,
    #[serde(default = "default_true")]
    pub conflicts_enabled: bool,
    #[serde(default)]
    pub disabled_rules: Vec<String>,
    #[serde(default)]
    pub enabled_extra_rules: Vec<String>,
    #[serde(default = "default_true")]
    pub dedupe_corpus: bool,
    #[serde(default)]
    pub replace_unclassified: bool,
    #[serde(default)]
    pub keep_quality: bool,
    #[serde(default)]
    pub exclude_tags: Vec<String>,
    #[serde(default)]
    pub exclude_contains: Vec<String>,
    #[serde(default)]
    pub exclude_exceptions: Vec<String>,
    #[serde(default)]
    pub minor_tag_cap: u32,
    #[serde(default)]
    pub decolour: DecolourOptions,
    #[serde(default)]
    pub recolour: RecolourOptions,
    #[serde(skip)]
    pub bindings: Option<std::sync::Arc<Bindings>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StageTrace {
    pub stage: &'static str,
    pub edits: Vec<Edit>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecombinedPrompt {
    pub text: String,
    pub score: f32,
    pub contradictions: u32,
    pub stages: Vec<StageTrace>,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecombineStats {
    pub corpus_lines: usize,
    pub distinct_lines: usize,
    pub duplicate_rate: f32,
    pub coverage: f32,
    pub coherence: f32,
    pub contradictions: f32,
    pub novelty: f32,
    pub novel_outfits: f32,
    pub avg_tags: f32,
    pub conflicts_resolved: f32,
    pub decoloured: f32,
    pub recoloured: f32,
    pub left_bare: f32,
    pub pin_unseen: f32,
    pub dict_installed: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecombineRunResult {
    pub prompts: Vec<RecombinedPrompt>,
    pub stats: RecombineStats,
}

/// Precomputed corpus data (`Source`s, `CoocIndex`, `Wardrobe`, optional `ColourStats`) reusable
/// across multiple [`recombine_with_corpus`] calls without rebuilding per round.
pub struct PreparedCorpus {
    raw_count: usize,
    sources: Vec<assembly::Source>,
    coverage: f32,
    cooc: CoocIndex,
    wardrobe: Wardrobe,
    colour_stats: Option<ColourStats>,
    source_keys: HashSet<String>,
}

#[cfg(test)]
mod tests {
    use super::assembly::has_phrase;
    use super::*;
    use crate::workshop::facets;

    fn corpus() -> Vec<String> {
        vec![
            "1girl, solo, blonde hair, blue eyes, smile, white shirt, pleated skirt, classroom"
                .into(),
            "1girl, solo, black hair, red eyes, covered eyes, blush, nun, church".into(),
            "1girl, solo, brown hair, green eyes, frown, black dress, gloves, night".into(),
            "1girl, solo, silver hair, purple eyes, grin, bikini, beach, day".into(),
            "1girl, solo, pink hair, yellow eyes, pout, hoodie, shorts, street".into(),
        ]
    }

    fn opts(count: u32) -> RecombineOptions {
        RecombineOptions {
            count,
            seed: 42,
            vary: Vec::new(),
            pinned_character: Vec::new(),
            pin_policy: PinPolicy::OccluderWins,
            independent_donors: false,
            outfit_pieces: false,
            conflicts_enabled: true,
            disabled_rules: Vec::new(),
            enabled_extra_rules: Vec::new(),
            dedupe_corpus: true,
            replace_unclassified: false,
            keep_quality: false,
            exclude_tags: Vec::new(),
            exclude_contains: Vec::new(),
            exclude_exceptions: Vec::new(),
            minor_tag_cap: 0,
            decolour: DecolourOptions::default(),
            recolour: RecolourOptions::default(),
            bindings: None,
        }
    }

    #[test]
    fn the_workflow_boosters_never_reach_the_output() {
        let noisy = vec![
            "masterpiece, best quality, newest, <lora:Foo:0.8>,              1girl, solo, blonde hair, smile, white shirt, classroom"
                .to_string(),
        ];
        let result = recombine(noisy, opts(5), None);
        assert!(!result.prompts.is_empty());
        for prompt in &result.prompts {
            for booster in ["masterpiece", "best quality", "newest", "<lora:Foo:0.8>"] {
                assert!(
                    !prompt.text.contains(booster),
                    "{booster} survived: {}",
                    prompt.text
                );
            }
            assert!(prompt.text.contains("blonde hair"));
            assert!(prompt.text.contains("classroom"));
        }
    }

    #[test]
    fn an_emphasised_tag_is_excluded_by_its_plain_name() {
        let lines = vec!["(quasarcake), 1girl, solo, blonde hair, classroom".to_string()];
        assert!(recombine(lines.clone(), opts(5), None).prompts[0]
            .text
            .contains("quasarcake"));

        for spelling in ["quasarcake", "(quasarcake)", "((quasarcake))"] {
            let stripped = recombine(
                lines.clone(),
                RecombineOptions {
                    exclude_tags: vec![spelling.into()],
                    ..opts(5)
                },
                None,
            );
            assert!(!stripped.prompts[0].text.contains("quasarcake"));
        }
    }

    #[test]
    fn an_excluded_tag_is_gone_even_though_it_is_ordinary_content() {
        let lines = vec!["1girl, solo, blonde hair, simple background, smile".to_string()];
        let kept = recombine(lines.clone(), opts(5), None);
        assert!(kept.prompts[0].text.contains("simple background"));

        let stripped = recombine(
            lines,
            RecombineOptions {
                exclude_tags: vec!["simple background".into()],
                ..opts(5)
            },
            None,
        );
        assert!(!stripped.prompts[0].text.contains("simple background"));
        assert!(stripped.prompts[0].text.contains("smile"));
    }

    #[test]
    fn keeping_quality_is_available_for_whoever_wants_it() {
        let noisy = vec!["masterpiece, 1girl, solo, blonde hair, classroom".to_string()];
        let result = recombine(
            noisy,
            RecombineOptions {
                keep_quality: true,
                ..opts(5)
            },
            None,
        );
        assert!(result.prompts[0].text.contains("masterpiece"));
    }

    #[test]
    fn varying_nothing_reproduces_the_corpus() {
        let result = recombine(
            corpus(),
            RecombineOptions {
                conflicts_enabled: false,
                ..opts(20)
            },
            None,
        );
        assert!(!result.prompts.is_empty());
        assert_eq!(result.stats.novelty, 0.0);
    }

    #[test]
    fn the_rules_fix_a_corpus_line_that_contradicts_itself() {
        let result = recombine(corpus(), opts(20), None);
        let fixed: Vec<&RecombinedPrompt> = result
            .prompts
            .iter()
            .filter(|p| p.text.split(", ").any(|t| t == "covered eyes"))
            .collect();
        assert!(!fixed.is_empty());
        for prompt in fixed {
            let tags: Vec<&str> = prompt.text.split(", ").collect();
            assert!(!tags.contains(&"red eyes"), "{}", prompt.text);
            assert!(prompt
                .stages
                .iter()
                .any(|s| s.stage == "conflict" && !s.edits.is_empty()));
        }
        assert!(result.stats.novelty < 0.5);
    }

    #[test]
    fn varying_one_component_leaves_the_others_alone() {
        let result = recombine(
            corpus(),
            RecombineOptions {
                vary: vec!["character".into()],
                ..opts(20)
            },
            None,
        );
        assert!(!result.prompts.is_empty());
        for prompt in &result.prompts {
            let scenes = ["classroom", "church", "night", "beach", "street"]
                .iter()
                .filter(|s| prompt.text.contains(**s))
                .count();
            assert!(scenes <= 1);
        }
    }

    #[test]
    fn a_swapped_character_has_its_conflicts_resolved() {
        let result = recombine(
            corpus(),
            RecombineOptions {
                vary: vec!["character".into(), "expression".into()],
                ..opts(60)
            },
            None,
        );
        let mut seen_occluded = false;
        for prompt in &result.prompts {
            let tags: Vec<&str> = prompt.text.split(", ").collect();
            if !tags.contains(&"covered eyes") {
                continue;
            }
            seen_occluded = true;
            let coloured_eyes = tags
                .iter()
                .filter(|t| facets::split_colour(t).is_some_and(|(_, h)| h == "eyes"))
                .collect::<Vec<_>>();
            assert!(
                coloured_eyes.is_empty(),
                "eye colour survived an occluder: {:?} in {}",
                coloured_eyes,
                prompt.text
            );
        }
        assert!(seen_occluded);
    }

    #[test]
    fn a_pinned_cast_replaces_the_source_lines_cast() {
        let mut corpus = corpus();
        corpus.push("2girls, multiple girls, red hair, kissing, bedroom".into());
        let result = recombine(
            corpus,
            RecombineOptions {
                vary: vec!["concept".into()],
                pinned_character: vec!["1girl".into(), "black hair".into()],
                ..opts(30)
            },
            None,
        );
        assert!(!result.prompts.is_empty());
        for prompt in &result.prompts {
            let tags: Vec<&str> = prompt.text.split(", ").collect();
            assert!(tags.contains(&"1girl"), "{}", prompt.text);
            assert!(!tags.contains(&"2girls"), "{}", prompt.text);
        }
    }

    #[test]
    fn a_pin_can_clear_the_names_the_dictionary_never_learned() {
        let pinned = vec!["1girl".to_string(), "black hair".to_string()];
        let kept = recombine(
            corpus(),
            RecombineOptions {
                pinned_character: pinned.clone(),
                ..opts(30)
            },
            None,
        );
        assert!(kept.prompts.iter().any(|p| p.text.contains("nun")));

        let cleared = recombine(
            corpus(),
            RecombineOptions {
                pinned_character: pinned,
                replace_unclassified: true,
                ..opts(30)
            },
            None,
        );
        assert!(cleared.prompts.iter().all(|p| !p.text.contains("nun")));
    }

    #[test]
    fn a_pinned_character_leads_every_prompt() {
        let pinned = vec![
            "1girl".to_string(),
            "black hair".to_string(),
            "red eyes".to_string(),
            "absurdly long hair".to_string(),
        ];
        let result = recombine(
            corpus(),
            RecombineOptions {
                vary: vec!["concept".into(), "clothing".into()],
                pinned_character: pinned,
                ..opts(20)
            },
            None,
        );
        assert!(!result.prompts.is_empty());
        for prompt in &result.prompts {
            assert!(prompt.text.contains("black hair"), "{}", prompt.text);
            assert!(
                prompt.text.contains("absurdly long hair"),
                "{}",
                prompt.text
            );
            for other in ["blonde hair", "brown hair", "silver hair", "pink hair"] {
                assert!(!prompt.text.contains(other), "{} in {}", other, prompt.text);
            }
        }
    }

    #[test]
    fn pin_dressed_does_not_double_emit_clothing_from_corpus() {
        let pinned = vec![
            "1girl".to_string(),
            "black hair".to_string(),
            "red eyes".to_string(),
            "white dress".to_string(),
        ];
        let result = recombine(
            corpus(),
            RecombineOptions {
                vary: vec!["clothing".into()],
                pinned_character: pinned,
                conflicts_enabled: false,
                ..opts(20)
            },
            None,
        );
        assert!(!result.prompts.is_empty());
        for prompt in &result.prompts {
            let tags: Vec<&str> = prompt.text.split(", ").collect();
            assert!(tags.contains(&"white dress"), "{}", prompt.text);
            for corpus_garment in [
                "white shirt",
                "pleated skirt",
                "black dress",
                "bikini",
                "hoodie",
                "shorts",
                "gloves",
            ] {
                assert!(
                    !tags.contains(&corpus_garment),
                    "double clothing emitted `{corpus_garment}` in: {}",
                    prompt.text
                );
            }
        }
    }

    #[test]
    fn standalone_recolour_works_when_decolour_is_disabled() {
        let bare_corpus = vec![
            "1girl, solo, shirt, skirt, classroom".to_string(),
            "1girl, solo, white shirt, black skirt, library".to_string(),
            "1girl, solo, blue shirt, blue skirt, street".to_string(),
        ];
        let mut options = opts(5);
        options.decolour.enabled = false;
        options.recolour.enabled = true;
        options.recolour.donor_ratio = 1.0;

        let result = recombine(bare_corpus, options, None);
        assert!(!result.prompts.is_empty());
        assert!(
            result.stats.recoloured > 0.0,
            "recolour should colour bare garments even with decolour.enabled == false"
        );
        let bare_prompt = result
            .prompts
            .iter()
            .find(|p| {
                p.stages
                    .iter()
                    .find(|s| s.stage == "recolour")
                    .is_some_and(|s| !s.edits.is_empty())
            })
            .expect("at least one prompt should have recolour trace edits");
        assert!(bare_prompt
            .stages
            .iter()
            .find(|s| s.stage == "decolour")
            .is_some_and(|s| s.edits.is_empty()));
    }

    #[test]
    fn prepared_corpus_reproduces_recombine_identically() {
        let lines = corpus();
        let options = RecombineOptions {
            vary: vec!["character".into(), "concept".into()],
            ..opts(15)
        };
        let prepared = PreparedCorpus::build(&lines, &options, None);
        let via_prepared = recombine_with_corpus(&prepared, &options, None);
        let via_direct = recombine(lines, options, None);
        let t1: Vec<&str> = via_prepared
            .prompts
            .iter()
            .map(|p| p.text.as_str())
            .collect();
        let t2: Vec<&str> = via_direct.prompts.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(t1, t2);
    }

    #[test]
    fn the_same_seed_gives_the_same_batch() {
        let a = recombine(
            corpus(),
            RecombineOptions {
                vary: vec!["character".into()],
                ..opts(15)
            },
            None,
        );
        let b = recombine(
            corpus(),
            RecombineOptions {
                vary: vec!["character".into()],
                ..opts(15)
            },
            None,
        );
        let c = recombine(
            corpus(),
            RecombineOptions {
                seed: 7,
                vary: vec!["character".into()],
                ..opts(15)
            },
            None,
        );
        let texts =
            |r: &RecombineRunResult| r.prompts.iter().map(|p| p.text.clone()).collect::<Vec<_>>();
        assert_eq!(texts(&a), texts(&b));
        assert_ne!(texts(&a), texts(&c));
    }

    #[test]
    fn output_is_bounded_and_free_of_duplicates() {
        let result = recombine(
            corpus(),
            RecombineOptions {
                vary: vec!["character".into()],
                ..opts(500)
            },
            None,
        );
        assert!(result.prompts.len() <= 500);
        let texts: HashSet<&str> = result.prompts.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(texts.len(), result.prompts.len());
    }

    #[test]
    fn one_donor_keeps_a_swapped_outfit_together() {
        let result = recombine(
            corpus(),
            RecombineOptions {
                vary: vec!["clothing".into(), "accessory".into()],
                ..opts(40)
            },
            None,
        );
        for prompt in &result.prompts {
            let garments = ["white shirt", "black dress", "bikini", "hoodie"]
                .iter()
                .filter(|g| prompt.text.contains(**g))
                .count();
            assert!(garments <= 1, "two outfits at once: {}", prompt.text);
        }
    }

    #[test]
    fn outfit_pieces_dress_one_figure_in_outfits_the_corpus_never_wrote() {
        let lines: Vec<String> = vec![
            "1girl, solo, white shirt, pleated skirt, black thighhighs, classroom",
            "1girl, solo, hoodie, crop top, denim shorts, white socks, street",
            "1girl, solo, blue shirt, jeans, sneakers, park",
            "1girl, solo, t-shirt, red skirt, loafers, school",
            "1girl, solo, sweater, black pants, boots, snow",
            "1girl, solo, black dress, sleeveless, high heels, night",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let run = |pieces: bool| {
            recombine(
                lines.clone(),
                RecombineOptions {
                    vary: vec!["clothing".into()],
                    outfit_pieces: pieces,
                    ..opts(40)
                },
                None,
            )
        };
        let whole = run(false);
        let pieces = run(true);
        assert_eq!(whole.stats.novel_outfits, 0.0);
        assert!(pieces.stats.novel_outfits > 0.3);
        for prompt in &pieces.prompts {
            let tags: Vec<&str> = prompt.text.split(", ").collect();
            assert!(crate::recombine::outfits::split(&tags).len() <= 1);
            let bottoms = ["skirt", "shorts", "jeans", "pants"]
                .iter()
                .filter(|b| tags.iter().any(|t| t.ends_with(**b)))
                .count();
            assert!(bottoms <= 1);
        }
    }

    #[test]
    fn the_trace_explains_every_change() {
        let result = recombine(
            corpus(),
            RecombineOptions {
                vary: vec!["character".into()],
                ..opts(10)
            },
            None,
        );
        for prompt in &result.prompts {
            let stages: Vec<&str> = prompt.stages.iter().map(|s| s.stage).collect();
            assert_eq!(
                stages,
                vec!["swap", "outfit", "conflict", "cap", "decolour", "recolour"]
            );
            for edit in prompt.stages.iter().flat_map(|s| &s.edits) {
                assert!(!edit.reason.is_empty());
                assert!(matches!(edit.op, "add" | "drop" | "replace" | "keep"));
            }
        }
    }

    #[test]
    fn stats_describe_the_batch_that_was_returned() {
        let result = recombine(
            corpus(),
            RecombineOptions {
                vary: vec!["character".into()],
                ..opts(20)
            },
            None,
        );
        let stats = &result.stats;
        assert_eq!(stats.corpus_lines, 5);
        assert_eq!(stats.distinct_lines, 5);
        assert!(stats.avg_tags > 0.0);
        assert!((0.0..=1.0).contains(&stats.novelty));
        assert!((0.0..=1.0).contains(&stats.coverage));
        assert!(!stats.dict_installed);
    }

    #[test]
    fn an_empty_corpus_returns_nothing_rather_than_panicking() {
        let result = recombine(Vec::new(), opts(10), None);
        assert!(result.prompts.is_empty());
        assert_eq!(result.stats.corpus_lines, 0);
    }

    fn scenes() -> Vec<String> {
        vec![
            "1girl, solo, blonde hair, blue eyes, round eyewear, smile, white shirt, classroom"
                .into(),
            "1girl, solo, pink hair, red eyes, hairclip, adjusting eyewear, grin, hoodie, street"
                .into(),
            "1girl, solo, silver hair, purple eyes, alternate costume, maid, closed eyes, kitchen"
                .into(),
            "1girl, solo, brown hair, green eyes, sunglasses, bikini, beach, day".into(),
            "1girl, solo, red hair, yellow eyes, hatsune miku (cosplay), pout, black dress, night"
                .into(),
        ]
    }

    #[test]
    fn a_pinned_character_arrives_whole_and_the_scene_keeps_nothing_of_whoever_wore_it() {
        let pinned: Vec<String> = [
            "1girl",
            "black hair",
            "black eyes",
            "empty eyes",
            "long hair",
            "blunt bangs",
            "glasses",
            "large breasts",
            "bags under eyes",
            "ringed eyes",
        ]
        .iter()
        .map(|t| t.to_string())
        .collect();
        let result = recombine(
            scenes(),
            RecombineOptions {
                pinned_character: pinned,
                vary: vec!["concept".into()],
                conflicts_enabled: false,
                ..opts(40)
            },
            None,
        );
        assert!(!result.prompts.is_empty());
        for p in &result.prompts {
            let tags: Vec<&str> = p.text.split(", ").collect();
            assert!(
                p.text.starts_with(
                    "1girl, solo, black hair, black eyes, empty eyes, long hair, blunt bangs, glasses"
                ),
                "{}",
                p.text
            );
            for foreign in [
                "round eyewear",
                "sunglasses",
                "alternate costume",
                "hatsune miku (cosplay)",
            ] {
                assert!(!tags.contains(&foreign), "{foreign} in {}", p.text);
            }
        }
        assert!(result.prompts.iter().any(|p| p.text.contains("hairclip")));
        assert!(result
            .prompts
            .iter()
            .any(|p| p.stages[0].edits.iter().any(|e| e.rule_id == "pin")));
    }

    #[test]
    fn a_pin_without_eyewear_takes_no_handling_of_eyewear_either() {
        let pinned = vec![
            "1girl".to_string(),
            "black hair".to_string(),
            "red eyes".to_string(),
        ];
        let result = recombine(
            scenes(),
            RecombineOptions {
                pinned_character: pinned,
                ..opts(40)
            },
            None,
        );
        for p in &result.prompts {
            assert!(
                !p.text.contains("eyewear") && !p.text.contains("glasses"),
                "{}",
                p.text
            );
        }
    }

    #[test]
    fn a_bound_ornament_goes_with_its_character_and_an_unbound_one_stays_with_the_scene() {
        let table = Bindings::parse(
            r#"{"characters": [
            {"name": "pink", "match": ["pink hair", "red eyes"], "bound": ["hairclip"]}
        ]}"#,
        )
        .unwrap();
        let corpus: Vec<String> = vec![
            "1girl, solo, pink hair, red eyes, hairclip, grin, hoodie, street".into(),
            "1girl, solo, blonde hair, blue eyes, hair ribbon, smile, white shirt, classroom"
                .into(),
        ];
        let result = recombine(
            corpus,
            RecombineOptions {
                vary: vec!["character".into()],
                bindings: Some(std::sync::Arc::new(table)),
                ..opts(20)
            },
            None,
        );
        assert!(!result.prompts.is_empty());
        for p in &result.prompts {
            assert_eq!(
                p.text.contains("pink hair"),
                p.text.contains("hairclip"),
                "{}",
                p.text
            );
            assert_eq!(
                p.text.contains("classroom"),
                p.text.contains("hair ribbon"),
                "{}",
                p.text
            );
        }
    }

    #[test]
    fn unwanted_words_match_whole_words_and_never_touch_the_pin() {
        assert!(has_phrase("request inset", "inset") && has_phrase("inset border", "inset"));
        assert!(has_phrase("english text", "text") && !has_phrase("textured blazer", "text"));
        assert!(has_phrase("fat", "fat") && !has_phrase("artoria pendragon (fate)", "fat"));
        assert!(has_phrase("art program in frame", "program"));
        assert!(has_phrase("{a|b}", "|") && !has_phrase("anything", ""));
        let corpus: Vec<String> = vec![
            "1girl, solo, blonde hair, request inset, english text, textured blazer, smile, classroom".into(),
            "1girl, solo, pink hair, chibi inset, makeup, lipstick, grin, hoodie, street".into(),
        ];
        let result = recombine(
            corpus,
            RecombineOptions {
                exclude_contains: vec![
                    "inset".into(),
                    "text".into(),
                    "makeup".into(),
                    "lipstick".into(),
                ],
                exclude_exceptions: vec!["chibi inset".into()],
                pinned_character: vec!["1girl".into(), "black hair".into(), "lipstick".into()],
                vary: vec!["concept".into()],
                ..opts(20)
            },
            None,
        );
        assert!(!result.prompts.is_empty());
        for p in &result.prompts {
            for gone in ["request inset", "english text", "makeup"] {
                assert!(!p.text.contains(gone), "{gone} in {}", p.text);
            }
            assert!(p.text.contains("lipstick"), "{}", p.text);
        }
        assert!(result
            .prompts
            .iter()
            .any(|p| p.text.contains("textured blazer")));
        assert!(result
            .prompts
            .iter()
            .any(|p| p.text.contains("chibi inset")));
    }

    #[test]
    fn the_minor_tag_cap_thins_detail_and_never_the_pin() {
        let line = "1girl, solo, smile, blush, earrings, choker, hat, bracelet, necklace, navel, \
                    closed eyes, mouth mask, white shirt, classroom";
        let minor = [
            "smile", "blush", "earrings", "choker", "hat", "bracelet", "necklace", "navel",
        ];
        let off = recombine(vec![line.into()], opts(1), None).prompts[0]
            .text
            .clone();
        assert!(minor.iter().all(|t| off.contains(t)));
        let pinned = RecombineOptions {
            minor_tag_cap: 3,
            pinned_character: vec!["1girl".into(), "black hair".into(), "choker".into()],
            ..opts(1)
        };
        let p = recombine(vec![line.into()], pinned, None).prompts.remove(0);
        let left: Vec<&str> = minor
            .iter()
            .copied()
            .filter(|t| p.text.split(", ").any(|x| x == *t))
            .collect();
        assert!(p.text.contains("choker"), "{}", p.text);
        assert_eq!(left.iter().filter(|t| **t != "choker").count(), 3);
        assert!(
            p.text.contains("closed eyes")
                && p.text.contains("mouth mask")
                && p.text.contains("white shirt")
        );
        let cap = p.stages.iter().find(|s| s.stage == "cap").unwrap();
        assert_eq!(cap.edits.len(), 4, "{:?}", cap.edits);
    }

    #[test]
    fn a_girl_alone_is_written_solo_and_a_known_misspelling_is_put_right() {
        let lines = vec!["1girl, vary long hair, smile, white shirt, classroom".to_string()];
        let text = recombine(lines.clone(), opts(3), None).prompts[0]
            .text
            .clone();
        assert!(text.starts_with("1girl, solo, "), "{text}");
        assert!(
            text.contains("very long hair") && !text.contains("vary"),
            "{text}"
        );
        let pinned = RecombineOptions {
            pinned_character: vec!["1girl".into(), "black hair".into(), "vary long hair".into()],
            ..opts(3)
        };
        let text = recombine(lines.clone(), pinned, None).prompts[0]
            .text
            .clone();
        assert!(
            text.starts_with("1girl, solo, black hair, very long hair"),
            "{text}"
        );
        let raw = recombine(
            lines,
            RecombineOptions {
                conflicts_enabled: false,
                ..opts(3)
            },
            None,
        );
        assert!(!raw.prompts[0].text.contains("solo"));
    }
}
