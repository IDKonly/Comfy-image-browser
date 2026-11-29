//! Prompt tag classification against ordered `TaxonomySubset` waterfalls and `RegexSet`-prefiltered `TaxonomyWordGroup` aliases.

use crate::workshop::utils::split_prompt_tags;
use comfy_core::settings::{ClassifierPreset, ClassifierSettings, Subset, WordGroup as CoreWordGroup};
use rayon::prelude::*;
use regex::{Regex, RegexSet};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxonomySubset {
    pub id: u64,
    pub name: String,
    pub keywords: Vec<String>,
    #[serde(default, alias = "exclude_keywords")]
    pub exclude_keywords: Vec<String>,
}

impl From<&Subset> for TaxonomySubset {
    fn from(s: &Subset) -> Self {
        Self {
            id: s.id,
            name: s.name.clone(),
            keywords: s.keywords.clone(),
            exclude_keywords: s.exclude_keywords.clone(),
        }
    }
}

impl From<Subset> for TaxonomySubset {
    fn from(s: Subset) -> Self {
        Self::from(&s)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxonomyWordGroup {
    pub id: u64,
    pub name: String,
    pub words: Vec<String>,
}

impl From<&CoreWordGroup> for TaxonomyWordGroup {
    fn from(w: &CoreWordGroup) -> Self {
        Self {
            id: w.id,
            name: w.name.clone(),
            words: w.words.clone(),
        }
    }
}

impl From<CoreWordGroup> for TaxonomyWordGroup {
    fn from(w: CoreWordGroup) -> Self {
        Self::from(&w)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxonomyResult {
    pub line_index: usize,
    pub data: Vec<SubsetMatch>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubsetMatch {
    pub id: u64,
    pub name: String,
    pub matches: Vec<String>,
}

/// Complete resolved Tag Taxonomy preset (subsets, word groups, registers).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxonomyPreset {
    #[serde(default)]
    pub subsets: Vec<TaxonomySubset>,
    #[serde(default, alias = "word_groups")]
    pub word_groups: Vec<TaxonomyWordGroup>,
    #[serde(default)]
    pub registers: Vec<super::registers::TaxonomyRegister>,
}

impl From<&ClassifierPreset> for TaxonomyPreset {
    fn from(p: &ClassifierPreset) -> Self {
        Self {
            subsets: p.subsets.iter().map(TaxonomySubset::from).collect(),
            word_groups: p.word_groups.iter().map(TaxonomyWordGroup::from).collect(),
            registers: p
                .registers
                .iter()
                .map(super::registers::TaxonomyRegister::from)
                .collect(),
        }
    }
}

impl TaxonomyPreset {
    /// Resolve a preset by name from unified [`ClassifierSettings`], falling back to the
    /// active top-level `subsets` / `word_groups` / `registers` when `"default"` or matching `last_preset`.
    pub fn from_classifier_settings(settings: &ClassifierSettings, preset_name: &str) -> Option<Self> {
        if let Some(preset) = settings.presets.get(preset_name) {
            return Some(Self::from(preset));
        }
        if preset_name == "default" || preset_name == settings.last_preset || preset_name.is_empty() {
            if !settings.subsets.is_empty()
                || !settings.word_groups.is_empty()
                || !settings.registers.is_empty()
            {
                return Some(Self {
                    subsets: settings.subsets.iter().map(TaxonomySubset::from).collect(),
                    word_groups: settings
                        .word_groups
                        .iter()
                        .map(TaxonomyWordGroup::from)
                        .collect(),
                    registers: settings
                        .registers
                        .iter()
                        .map(super::registers::TaxonomyRegister::from)
                        .collect(),
                });
            }
        }
        None
    }
}

// Backward-compatible type aliases.
pub type ClassifierSubset = TaxonomySubset;
pub type WordGroup = TaxonomyWordGroup;
pub type ClassificationResult = TaxonomyResult;

struct PreparedSubset {
    id: u64,
    name: String,
    keywords: Vec<String>,
    exclude_keywords: Vec<String>,
}

struct CompiledWordGroups {
    regex_set: Option<RegexSet>,
    patterns: Vec<(Regex, String)>,
}

impl CompiledWordGroups {
    fn compile(word_groups: &[TaxonomyWordGroup]) -> Self {
        let mut raw_patterns = Vec::new();
        let mut patterns = Vec::new();

        for wg in word_groups {
            let mut sorted_words = wg.words.clone();
            sorted_words.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

            let escaped_name = wg.name.replace('$', "$$");
            let replacement = format!("${{1}}{{{}}}${{2}}", escaped_name);
            for word in sorted_words {
                let w = word.trim().to_lowercase();
                if w.is_empty() {
                    continue;
                }
                let pat = format!(r"(^|\s){}(\s|$)", regex::escape(&w));
                if let Ok(re) = Regex::new(&pat) {
                    raw_patterns.push(pat);
                    patterns.push((re, replacement.clone()));
                }
            }
        }

        let regex_set = if raw_patterns.is_empty() {
            None
        } else {
            RegexSet::new(&raw_patterns).ok()
        };

        Self {
            regex_set,
            patterns,
        }
    }

    fn apply(&self, lower_tag: &str) -> String {
        if self.patterns.is_empty() {
            return lower_tag.to_string();
        }
        match &self.regex_set {
            Some(set) => {
                let matches = set.matches(lower_tag);
                if !matches.matched_any() {
                    return lower_tag.to_string();
                }
                let mut merged = lower_tag.to_string();
                for idx in matches.iter() {
                    let (re, replacement) = &self.patterns[idx];
                    merged = re.replace_all(&merged, replacement.as_str()).into_owned();
                }
                merged
            }
            None => {
                let mut merged = lower_tag.to_string();
                for (re, replacement) in &self.patterns {
                    if re.is_match(&merged) {
                        merged = re.replace_all(&merged, replacement.as_str()).into_owned();
                    }
                }
                merged
            }
        }
    }
}

struct ProcessedTag {
    original: String,
    lower: String,
    merged: String,
}

pub fn classify_prompts(
    lines: &[String],
    subsets: &[TaxonomySubset],
    word_groups: &[TaxonomyWordGroup],
) -> Vec<TaxonomyResult> {
    let compiled_groups = CompiledWordGroups::compile(word_groups);

    let prepared_subsets: Vec<PreparedSubset> = subsets
        .iter()
        .map(|s| PreparedSubset {
            id: s.id,
            name: s.name.clone(),
            keywords: s.keywords.iter().map(|k| k.to_lowercase()).collect(),
            exclude_keywords: s
                .exclude_keywords
                .iter()
                .map(|k| k.to_lowercase())
                .collect(),
        })
        .collect();

    lines
        .par_iter()
        .enumerate()
        .map(|(idx, line)| {
            let tags: Vec<ProcessedTag> = split_prompt_tags(line)
                .into_iter()
                .map(|original| {
                    let lower = original.to_lowercase();
                    let merged = compiled_groups.apply(&lower).to_lowercase();
                    ProcessedTag {
                        original,
                        lower,
                        merged,
                    }
                })
                .collect();

            let mut remaining_tags = tags;
            let mut data: Vec<SubsetMatch> = prepared_subsets
                .iter()
                .map(|sub| {
                    let mut matched = Vec::new();
                    let mut next_remaining = Vec::new();

                    for tag in remaining_tags.drain(..) {
                        let is_exact_inc = sub
                            .keywords
                            .iter()
                            .any(|k| tag.lower == *k || tag.merged == *k);
                        let is_inc = is_exact_inc
                            || sub
                                .keywords
                                .iter()
                                .any(|k| tag.lower.contains(k) || tag.merged.contains(k));

                        let is_exc = !is_exact_inc
                            && sub
                                .exclude_keywords
                                .iter()
                                .any(|k| tag.lower.contains(k) || tag.merged.contains(k));

                        if is_inc && !is_exc {
                            matched.push(tag.original);
                        } else {
                            next_remaining.push(tag);
                        }
                    }
                    remaining_tags = next_remaining;
                    SubsetMatch {
                        id: sub.id,
                        name: sub.name.clone(),
                        matches: matched,
                    }
                })
                .collect();

            data.push(SubsetMatch {
                id: 0,
                name: "Unclassified".to_string(),
                matches: remaining_tags.into_iter().map(|t| t.original).collect(),
            });

            TaxonomyResult {
                line_index: idx + 1,
                data,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_classification_logic_accuracy() {
        let lines = vec![
            "1girl, solo, long hair, blue dress, outdoors".to_string(),
            "2girls, multiple girls, short hair, red dress".to_string(),
        ];

        let subsets = vec![
            TaxonomySubset {
                id: 1,
                name: "Solo Girls".to_string(),
                keywords: vec!["1girl".to_string(), "solo".to_string()],
                exclude_keywords: vec!["multiple".to_string()],
            },
            TaxonomySubset {
                id: 2,
                name: "Hair Styles".to_string(),
                keywords: vec!["hair".to_string()],
                exclude_keywords: vec![],
            },
        ];

        let results = classify_prompts(&lines, &subsets, &[]);
        assert_eq!(results[0].data[0].matches, vec!["1girl", "solo"]);
        assert_eq!(results[0].data[1].matches, vec!["long hair"]);
        assert_eq!(results[1].data[0].matches.len(), 0);
    }

    #[test]
    fn handles_newlines_and_glued_loras_and_less_than_three() {
        let lines = vec![
            "1girl\nwhite sports bra<lora:foo:1.0> <3\nschool uniform".to_string(),
        ];
        let subsets = vec![
            TaxonomySubset {
                id: 1,
                name: "Outfit".to_string(),
                keywords: vec!["{Uniform}".to_string(), "bra".to_string()],
                exclude_keywords: vec![],
            },
            TaxonomySubset {
                id: 2,
                name: "Expression".to_string(),
                keywords: vec!["<3".to_string()],
                exclude_keywords: vec![],
            },
        ];
        let word_groups = vec![TaxonomyWordGroup {
            id: 1,
            name: "Uniform".to_string(),
            words: vec!["school uniform".to_string(), "serafuku".to_string()],
        }];

        let results = classify_prompts(&lines, &subsets, &word_groups);
        assert_eq!(
            results[0].data[0].matches,
            vec!["white sports bra", "school uniform"]
        );
        assert_eq!(results[0].data[1].matches, vec!["<3"]);
        // `<lora:foo:1.0>` stayed intact as a single unclassified tag
        assert_eq!(
            results[0].data[2].matches,
            vec!["1girl", "<lora:foo:1.0>"]
        );
    }

    #[test]
    fn regex_set_applies_word_groups_accurately() {
        let groups = vec![
            TaxonomyWordGroup {
                id: 1,
                name: "Uniform".to_string(),
                words: vec!["school uniform".to_string(), "serafuku".to_string()],
            },
            TaxonomyWordGroup {
                id: 2,
                name: "Footwear".to_string(),
                words: vec!["shoes".to_string(), "loafers".to_string()],
            },
        ];
        let compiled = CompiledWordGroups::compile(&groups);
        assert_eq!(compiled.apply("blue school uniform"), "blue {Uniform}");
        assert_eq!(compiled.apply("brown loafers"), "brown {Footwear}");
        assert_eq!(compiled.apply("white shirt"), "white shirt");
    }

    #[test]
    fn word_group_name_with_dollar_matches_literally() {
        let lines = vec!["blue school uniform".to_string()];
        let subsets = vec![TaxonomySubset {
            id: 1,
            name: "Matched".to_string(),
            keywords: vec!["{price$1}".to_string()],
            exclude_keywords: vec![],
        }];
        let word_groups = vec![TaxonomyWordGroup {
            id: 1,
            name: "price$1".to_string(),
            words: vec!["school uniform".to_string()],
        }];

        let results = classify_prompts(&lines, &subsets, &word_groups);
        assert_eq!(results[0].data[0].matches, vec!["blue school uniform"]);
        assert!(results[0].data[1].matches.is_empty());
    }

    #[test]
    fn preserves_comma_inside_lora_angle_token() {
        let lines = vec!["1girl\nblue school uniform\n<lora:foo,bar:1.0>".to_string()];
        let subsets = vec![TaxonomySubset {
            id: 1,
            name: "Outfit".to_string(),
            keywords: vec!["school uniform".to_string()],
            exclude_keywords: vec![],
        }];
        let results = classify_prompts(&lines, &subsets, &[]);
        assert_eq!(results[0].data[0].matches, vec!["blue school uniform"]);
        assert_eq!(
            results[0].data[1].matches,
            vec!["1girl", "<lora:foo,bar:1.0>"]
        );
    }
}
