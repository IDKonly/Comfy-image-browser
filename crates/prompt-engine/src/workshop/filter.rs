//! Workshop tag filtering, facet abstraction, dictionary rules, and unified ban SSOT.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use super::facets::{facet_of, slot_token};
use super::identity::identity_group_of;
use super::types::WildcardFilter;
pub use crate::tagdict::{normalize_tag, TagDict};

/// Canonical Workshop ban lists after applying `exceptions` subtraction (`exact_match - exceptions`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveWorkshopBans {
    pub exact: Vec<String>,
    pub partial: Vec<String>,
    pub exceptions: Vec<String>,
}

/// Single Source of Truth for `workshop.exact_match` minus `workshop.exceptions`,
/// case-insensitive and normalized via [`normalize_tag`].
pub fn effective_exact_bans(filter: &WildcardFilter) -> Vec<String> {
    let exc: HashSet<String> = filter
        .exceptions
        .iter()
        .map(|s| normalize_tag(s))
        .filter(|s| !s.is_empty())
        .collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in &filter.exact_match {
        let norm = normalize_tag(raw);
        if norm.is_empty() || exc.contains(&norm) {
            continue;
        }
        if seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    out
}

/// Canonical deduplicated partial-match patterns (normalized where non-empty, else trimmed lowercase).
pub fn effective_partial_bans(filter: &WildcardFilter) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in &filter.partial_match {
        let norm = normalize_tag(raw);
        let pat = if !norm.is_empty() {
            norm
        } else {
            raw.trim().to_lowercase()
        };
        if pat.is_empty() {
            continue;
        }
        if seen.insert(pat.clone()) {
            out.push(pat);
        }
    }
    out
}

/// Resolve the full effective Workshop ban/exception SSOT.
pub fn effective_workshop_bans(filter: &WildcardFilter) -> EffectiveWorkshopBans {
    let mut exc_seen = HashSet::new();
    let mut exceptions = Vec::new();
    for raw in &filter.exceptions {
        let norm = normalize_tag(raw);
        if !norm.is_empty() && exc_seen.insert(norm.clone()) {
            exceptions.push(norm);
        }
    }
    EffectiveWorkshopBans {
        exact: effective_exact_bans(filter),
        partial: effective_partial_bans(filter),
        exceptions,
    }
}

pub fn apply_simple_filter(tags: HashSet<String>, exclusions: &[String]) -> HashSet<String> {
    let mut filtered = HashSet::new();
    let ex_set: HashSet<_> = exclusions.iter().map(|s| s.to_lowercase()).collect();
    for tag in tags {
        let tag_low = tag.to_lowercase();
        let mut should_exclude = false;
        if ex_set.contains(&tag_low) {
            should_exclude = true;
        } else {
            for ex in exclusions {
                if !ex.is_empty() && tag_low.contains(&ex.to_lowercase()) {
                    should_exclude = true;
                    break;
                }
            }
        }
        if !should_exclude {
            filtered.insert(tag);
        }
    }
    filtered
}

/// Folds each enabled facet's members onto one slot token, remembering normalized variants.
pub struct Abstractor {
    enabled: HashSet<String>,
    observed: RwLock<HashMap<&'static str, BTreeSet<String>>>,
}

impl Abstractor {
    pub fn prepare(filter: &WildcardFilter) -> Option<Self> {
        if filter.abstract_facets.is_empty() {
            return None;
        }
        Some(Abstractor {
            enabled: filter.abstract_facets.iter().cloned().collect(),
            observed: RwLock::new(HashMap::new()),
        })
    }

    /// The slot `tag` collapses onto, or `None` if no enabled facet claims it.
    ///
    /// Normalizes `tag` with [`normalize_tag`] before inserting into the observed set so
    /// `"Blonde Hair"` and `"blonde_hair"` do not duplicate.
    pub fn slot_for(&self, tag: &str) -> Option<String> {
        let norm = normalize_tag(tag);
        let facet = facet_of(&norm)?;
        if !self.enabled.contains(facet) {
            return None;
        }
        let known = self
            .observed
            .read()
            .ok()
            .is_some_and(|o| o.get(facet).is_some_and(|v| v.contains(&norm)));
        if !known {
            if let Ok(mut observed) = self.observed.write() {
                observed.entry(facet).or_default().insert(norm);
            }
        }
        Some(slot_token(facet))
    }

    pub fn expand_line(&self, line: &str) -> String {
        let Ok(observed) = self.observed.read() else {
            return line.to_string();
        };
        let mut out = line.to_string();
        for (facet, values) in observed.iter() {
            let token = slot_token(facet);
            if !out.contains(&token) {
                continue;
            }
            let replacement = if values.len() == 1 {
                values.iter().next().cloned().unwrap_or_default()
            } else {
                format!(
                    "{{{}}}",
                    values.iter().cloned().collect::<Vec<_>>().join("|")
                )
            };
            out = out.replace(&token, &replacement);
        }
        out
    }
}

#[derive(Clone, Copy, Default)]
pub struct FilterContext<'a> {
    pub dict: Option<&'a TagDict>,
    pub abstractor: Option<&'a Abstractor>,
}

impl<'a> FilterContext<'a> {
    pub fn new(dict: Option<&'a TagDict>, abstractor: Option<&'a Abstractor>) -> Self {
        FilterContext { dict, abstractor }
    }
}

pub struct DictRules<'a> {
    dict: &'a TagDict,
    drop_categories: HashSet<&'a str>,
    identity_groups: &'a [String],
    min_post_count: u32,
}

impl<'a> DictRules<'a> {
    pub fn prepare(filter: &'a WildcardFilter, dict: Option<&'a TagDict>) -> Option<Self> {
        let dict = dict?;
        let has_rules = !filter.drop_categories.is_empty()
            || !filter.identity_groups.is_empty()
            || filter.min_post_count > 0;
        if !has_rules {
            return None;
        }
        Some(DictRules {
            dict,
            drop_categories: filter.drop_categories.iter().map(String::as_str).collect(),
            identity_groups: &filter.identity_groups,
            min_post_count: filter.min_post_count,
        })
    }

    pub fn excludes(&self, tag: &str) -> bool {
        let judgement = self.dict.classify(tag);
        if self.drop_categories.contains(judgement.category.rule_id()) {
            return true;
        }
        if identity_group_of(&normalize_tag(tag), self.identity_groups).is_some() {
            return true;
        }
        self.min_post_count > 0 && judgement.in_dict && judgement.count < self.min_post_count
    }
}

pub fn apply_filters_ordered(
    tags: Vec<String>,
    filter: &WildcardFilter,
    ctx: FilterContext<'_>,
) -> Vec<String> {
    if filter.simple_mode {
        let ex_set: HashSet<_> = filter
            .simple_exclusions
            .iter()
            .map(|s| s.to_lowercase())
            .collect();
        return tags
            .into_iter()
            .filter(|tag| {
                let tag_low = tag.to_lowercase();
                !ex_set.contains(&tag_low)
                    && !filter
                        .simple_exclusions
                        .iter()
                        .any(|ex| !ex.is_empty() && tag_low.contains(&ex.to_lowercase()))
            })
            .collect();
    }
    let rules = TagRules::prepare(filter, ctx);
    tags.into_iter()
        .filter_map(|tag| rules.judge(tag))
        .collect()
}

pub fn apply_filters(
    tags: HashSet<String>,
    filter: &WildcardFilter,
    ctx: FilterContext<'_>,
) -> HashSet<String> {
    if filter.simple_mode {
        return apply_simple_filter(tags, &filter.simple_exclusions);
    }
    let rules = TagRules::prepare(filter, ctx);
    tags.into_iter()
        .filter_map(|tag| rules.judge(tag))
        .collect()
}

struct PartialPattern {
    norm: String,
    raw_low: String,
}

struct TagRules<'a> {
    filter: &'a WildcardFilter,
    exact_norm: HashSet<String>,
    exceptions_norm: HashSet<String>,
    partial_patterns: Vec<PartialPattern>,
    dict: Option<DictRules<'a>>,
    abstractor: Option<&'a Abstractor>,
}

impl<'a> TagRules<'a> {
    fn prepare(filter: &'a WildcardFilter, ctx: FilterContext<'a>) -> Self {
        let exact_norm = filter
            .exact_match
            .iter()
            .map(|s| normalize_tag(s))
            .filter(|s| !s.is_empty())
            .collect();
        let exceptions_norm = filter
            .exceptions
            .iter()
            .map(|s| normalize_tag(s))
            .filter(|s| !s.is_empty())
            .collect();
        let partial_patterns = filter
            .partial_match
            .iter()
            .filter_map(|p| {
                let norm = normalize_tag(p);
                let raw_low = p.trim().to_lowercase();
                if norm.is_empty() && raw_low.is_empty() {
                    None
                } else {
                    Some(PartialPattern { norm, raw_low })
                }
            })
            .collect();

        TagRules {
            filter,
            exact_norm,
            exceptions_norm,
            partial_patterns,
            dict: DictRules::prepare(filter, ctx.dict),
            abstractor: ctx.abstractor,
        }
    }

    fn judge(&self, tag: String) -> Option<String> {
        let norm = normalize_tag(&tag);
        if self.exceptions_norm.contains(&norm) {
            return Some(tag);
        }
        if self.exact_norm.contains(&norm) {
            return None;
        }
        if !self.partial_patterns.is_empty() {
            let tag_low = tag.to_lowercase();
            let hit = self.partial_patterns.iter().any(|p| {
                if !p.norm.is_empty() {
                    norm.contains(p.norm.as_str()) || tag_low.contains(p.raw_low.as_str())
                } else {
                    !p.raw_low.is_empty() && tag_low.contains(p.raw_low.as_str())
                }
            });
            if hit {
                return None;
            }
        }
        if self.filter.max_words > 0
            && tag.split_whitespace().count() > self.filter.max_words as usize
        {
            return None;
        }
        if let Some(abstractor) = self.abstractor {
            if let Some(slot) = abstractor.slot_for(&tag) {
                return Some(slot);
            }
        }
        if let Some(dict) = &self.dict {
            if dict.excludes(&tag) {
                return None;
            }
        }
        Some(tag)
    }
}

#[cfg(test)]
mod dict_rule_tests {
    use super::*;

    const SAMPLE: &str = concat!(
        "1girl,0,6008644,\n",
        "solo,0,5000954,\n",
        "outdoors,0,900000,\n",
        "blonde_hair,0,1537942,\"blond\"\n",
        "absurdres,5,1782391,\n",
        "blue_archive,3,300000,\n",
        "yuuka_(blue_archive),4,20000,\n",
        "aris_(blue_archive),4,15000,\n",
        "hoshino_(blue_archive),4,18000,\n",
        "wanke,1,50000,\n",
        "simple_background,0,1821185,\n",
        "shiwudesu,1,81,\n",
        "chappii_(paon_gunsou),1,37,\n",
        "white_shirt,0,700000,\n",
        "classroom,0,200000,\n",
        "obscure_thing,0,3,\n",
    );

    fn dict() -> TagDict {
        TagDict::parse(SAMPLE)
    }

    fn filter_with(f: impl FnOnce(&mut WildcardFilter)) -> WildcardFilter {
        let mut filter = WildcardFilter {
            drop_categories: Vec::new(),
            identity_groups: Vec::new(),
            ..WildcardFilter::default()
        };
        f(&mut filter);
        filter
    }

    fn run(tags: &[&str], filter: &WildcardFilter, dict: Option<&TagDict>) -> Vec<String> {
        apply_filters_ordered(
            tags.iter().map(|s| s.to_string()).collect(),
            filter,
            FilterContext::new(dict, None),
        )
    }

    #[test]
    fn the_default_rules_strip_a_workflows_injected_boosters() {
        let dict = dict();
        let filter = filter_with(|f| {
            f.drop_categories = vec![
                "character".into(),
                "copyright".into(),
                "artist".into(),
                "meta".into(),
                "quality".into(),
                "syntax".into(),
            ];
        });
        let line = r"masterpiece, best quality, amazing quality, very aesthetic, absurdres, newest, shiwudesu, chappii \(paon gunsou\), (quasarcake), Ambient Occlusion, <lora:DarkfireStyle20:0.45>, 1girl, solo, blonde hair, white shirt, simple background, classroom";
        let kept = apply_filters_ordered(
            crate::workshop::utils::split_prompt_tags(line),
            &filter,
            FilterContext::new(Some(&dict), None),
        );

        for injected in [
            "masterpiece",
            "best quality",
            "amazing quality",
            "very aesthetic",
            "absurdres",
            "newest",
            "shiwudesu",
            "Ambient Occlusion",
        ] {
            assert!(
                !kept.iter().any(|t| t == injected),
                "{injected} survived: {kept:?}"
            );
        }
        assert!(!kept.iter().any(|t| t.contains("lora")), "{kept:?}");
        assert!(!kept.iter().any(|t| t.contains("chappii")), "{kept:?}");
        for content in ["1girl", "solo", "blonde hair", "white shirt", "classroom"] {
            assert!(
                kept.iter().any(|t| t == content),
                "{content} was lost: {kept:?}"
            );
        }
        assert!(kept.iter().any(|t| t == "simple background"), "{kept:?}");
        assert!(kept.iter().any(|t| t == "(quasarcake)"), "{kept:?}");

        let named = filter_with(|f| {
            f.drop_categories = vec!["quality".into(), "syntax".into(), "artist".into()];
            f.exact_match = vec!["simple background".into(), "quasarcake".into()];
        });
        let kept = apply_filters_ordered(
            crate::workshop::utils::split_prompt_tags(line),
            &named,
            FilterContext::new(Some(&dict), None),
        );
        assert!(!kept.iter().any(|t| t == "simple background"), "{kept:?}");
        assert!(!kept.iter().any(|t| t.contains("quasarcake")), "{kept:?}");
    }

    #[test]
    fn no_dictionary_means_no_change() {
        let filter = filter_with(|f| {
            f.drop_categories = vec!["character".into(), "meta".into()];
            f.identity_groups = vec!["hair".into()];
        });
        let tags = [
            "1girl",
            "yuuka \\(blue archive\\)",
            "absurdres",
            "blonde hair",
        ];
        assert_eq!(run(&tags, &filter, None).len(), 4);
    }

    #[test]
    fn no_rules_means_no_change() {
        let filter = filter_with(|_| {});
        let d = dict();
        let tags = ["yuuka \\(blue archive\\)", "absurdres", "masterpiece"];
        assert_eq!(run(&tags, &filter, Some(&d)).len(), 3);
    }

    #[test]
    fn categories_drop_identity_and_junk_keep_description() {
        let filter = filter_with(|f| {
            f.drop_categories = vec![
                "character".into(),
                "copyright".into(),
                "artist".into(),
                "meta".into(),
                "quality".into(),
                "syntax".into(),
            ];
        });
        let d = dict();
        let kept = run(
            &[
                "1girl",
                "outdoors",
                "yuuka \\(blue archive\\)",
                "blue archive",
                "wanke",
                "absurdres",
                "masterpiece",
                "<lora:foo:0.8>",
                "blonde hair",
            ],
            &filter,
            Some(&d),
        );
        assert_eq!(kept, vec!["1girl", "outdoors", "blonde hair"]);
    }

    #[test]
    fn identity_groups_reach_what_the_categories_cannot() {
        let filter = filter_with(|f| {
            f.identity_groups = vec!["hair".into(), "count".into()];
        });
        let d = dict();
        assert_eq!(
            run(&["1girl", "blonde hair", "outdoors"], &filter, Some(&d)),
            vec!["outdoors"]
        );
    }

    #[test]
    fn rarity_only_judges_tags_that_have_a_count() {
        let filter = filter_with(|f| f.min_post_count = 1000);
        let d = dict();
        assert_eq!(
            run(
                &["outdoors", "obscure thing", "dokibird"],
                &filter,
                Some(&d)
            ),
            vec!["outdoors", "dokibird"]
        );
    }

    #[test]
    fn unknown_rule_is_separate_from_rarity() {
        let filter = filter_with(|f| f.drop_categories = vec!["unknown".into()]);
        let d = dict();
        assert_eq!(
            run(
                &["outdoors", "obscure thing", "dokibird"],
                &filter,
                Some(&d)
            ),
            vec!["outdoors", "obscure thing"]
        );
    }

    #[test]
    fn exceptions_still_win() {
        let filter = filter_with(|f| {
            f.drop_categories = vec!["character".into()];
            f.identity_groups = vec!["hair".into()];
            f.exceptions = vec!["blonde hair".into(), "yuuka \\(blue archive\\)".into()];
        });
        let d = dict();
        let tags = [
            "blonde hair",
            "yuuka \\(blue archive\\)",
            "aris \\(blue archive\\)",
        ];
        assert_eq!(
            run(&tags, &filter, Some(&d)),
            vec!["blonde hair", "yuuka \\(blue archive\\)"]
        );
    }

    #[test]
    fn tag_rules_match_case_insensitively_and_normalized() {
        let filter = filter_with(|f| {
            f.exact_match = vec!["White Shirt".into(), "blue_skirt".into()];
            f.partial_match = vec!["CENSOR".into()];
            f.exceptions = vec!["Censored_Keep".into(), "White_Shirt".into()];
        });
        let kept = run(
            &[
                "white_shirt",
                "Blue Skirt",
                "mosaic censoring",
                "censored keep",
                "outdoors",
            ],
            &filter,
            None,
        );
        assert_eq!(kept, vec!["white_shirt", "censored keep", "outdoors"]);
    }

    #[test]
    fn effective_exact_bans_ssot_subtracts_exceptions_normalized() {
        let filter = filter_with(|f| {
            f.exact_match = vec![
                "Futanari".into(),
                "white_shirt".into(),
                "WHITE SHIRT".into(),
                "bad_tag".into(),
            ];
            f.exceptions = vec!["White Shirt".into()];
        });
        assert_eq!(effective_exact_bans(&filter), vec!["futanari", "bad tag"]);
    }

    #[test]
    fn set_and_ordered_paths_agree() {
        let filter = filter_with(|f| {
            f.drop_categories = vec!["character".into(), "meta".into()];
            f.identity_groups = vec!["count".into()];
        });
        let d = dict();
        let tags = [
            "1girl",
            "outdoors",
            "yuuka \\(blue archive\\)",
            "absurdres",
            "solo",
        ];
        let ordered: HashSet<String> = run(&tags, &filter, Some(&d)).into_iter().collect();
        let set = apply_filters(
            tags.iter().map(|s| s.to_string()).collect(),
            &filter,
            FilterContext::new(Some(&d), None),
        );
        assert_eq!(ordered, set);
        assert_eq!(set, HashSet::from(["outdoors".to_string()]));
    }

    #[test]
    fn simple_mode_ignores_the_dictionary() {
        let filter = filter_with(|f| {
            f.simple_mode = true;
            f.drop_categories = vec!["character".into()];
        });
        let d = dict();
        assert_eq!(
            run(&["yuuka \\(blue archive\\)"], &filter, Some(&d)).len(),
            1
        );
    }
}

#[cfg(test)]
mod abstraction_tests {
    use super::*;

    fn filter_with(f: impl FnOnce(&mut WildcardFilter)) -> WildcardFilter {
        let mut filter = WildcardFilter {
            drop_categories: Vec::new(),
            identity_groups: Vec::new(),
            ..WildcardFilter::default()
        };
        f(&mut filter);
        filter
    }

    fn run(tags: &[&str], filter: &WildcardFilter, abs: &Abstractor) -> Vec<String> {
        apply_filters_ordered(
            tags.iter().map(|s| s.to_string()).collect(),
            filter,
            FilterContext::new(None, Some(abs)),
        )
    }

    #[test]
    fn abstractor_normalizes_before_inserting_into_observed_set() {
        let filter = filter_with(|f| f.abstract_facets = vec!["color:hair".into()]);
        let abs = Abstractor::prepare(&filter).expect("facet enabled");
        let a = run(&["Blonde Hair"], &filter, &abs);
        let b = run(&["blonde_hair"], &filter, &abs);
        assert_eq!(a, vec!["__color_hair__"]);
        assert_eq!(b, vec!["__color_hair__"]);
        // Both variants collapsed to a single normalized value, so no `{a|b}` noise.
        assert_eq!(abs.expand_line("__color_hair__"), "blonde hair");
    }

    #[test]
    fn members_of_one_family_collapse_onto_one_slot() {
        let filter = filter_with(|f| f.abstract_facets = vec!["color:hair".into()]);
        let abs = Abstractor::prepare(&filter).expect("facet enabled");

        let a = run(&["1girl", "blonde hair", "outdoors"], &filter, &abs);
        let b = run(&["1girl", "black hair", "outdoors"], &filter, &abs);
        assert_eq!(a, b);
        assert_eq!(a, vec!["1girl", "__color_hair__", "outdoors"]);

        let line = abs.expand_line(&a.join(", "));
        assert_eq!(line, "1girl, {black hair|blonde hair}, outdoors");
    }

    #[test]
    fn a_single_observed_value_expands_without_braces() {
        let filter = filter_with(|f| f.abstract_facets = vec!["color:eyes".into()]);
        let abs = Abstractor::prepare(&filter).unwrap();
        let line = run(&["blue eyes", "smile"], &filter, &abs).join(", ");
        assert_eq!(abs.expand_line(&line), "blue eyes, smile");
    }

    #[test]
    fn only_enabled_facets_are_folded() {
        let filter = filter_with(|f| f.abstract_facets = vec!["color:hair".into()]);
        let abs = Abstractor::prepare(&filter).unwrap();
        assert_eq!(
            run(&["blonde hair", "blue eyes"], &filter, &abs),
            vec!["__color_hair__", "blue eyes"]
        );
    }

    #[test]
    fn abstraction_beats_the_drop_rules() {
        let dict = TagDict::parse("blonde_hair,0,1537942,\nblack_hair,0,1504581,\n");
        let filter = filter_with(|f| {
            f.abstract_facets = vec!["color:hair".into()];
            f.identity_groups = vec!["hair".into()];
        });
        let abs = Abstractor::prepare(&filter).unwrap();
        let kept = apply_filters_ordered(
            vec!["blonde hair".to_string(), "hair ornament".to_string()],
            &filter,
            FilterContext::new(Some(&dict), Some(&abs)),
        );
        assert_eq!(kept, vec!["__color_hair__"]);
    }

    #[test]
    fn exceptions_outrank_abstraction() {
        let filter = filter_with(|f| {
            f.abstract_facets = vec!["color:hair".into()];
            f.exceptions = vec!["blonde hair".into()];
        });
        let abs = Abstractor::prepare(&filter).unwrap();
        assert_eq!(
            run(&["blonde hair", "black hair"], &filter, &abs),
            vec!["blonde hair", "__color_hair__"]
        );
    }

    #[test]
    fn exclusion_lists_prune_the_pool_before_it_is_built() {
        let filter = filter_with(|f| {
            f.abstract_facets = vec!["color:hair".into()];
            f.exact_match = vec!["pink hair".into()];
        });
        let abs = Abstractor::prepare(&filter).unwrap();
        let line = run(&["blonde hair"], &filter, &abs).join(", ");
        run(&["pink hair"], &filter, &abs);
        run(&["black hair"], &filter, &abs);
        assert_eq!(abs.expand_line(&line), "{black hair|blonde hair}");
    }

    #[test]
    fn slots_expand_inside_a_merged_alternation() {
        let filter = filter_with(|f| f.abstract_facets = vec!["color:hair".into()]);
        let abs = Abstractor::prepare(&filter).unwrap();
        run(&["blonde hair", "black hair"], &filter, &abs);
        let merged = "1girl, {__color_hair__|hat}, outdoors";
        assert_eq!(
            abs.expand_line(merged),
            "1girl, {{black hair|blonde hair}|hat}, outdoors"
        );
    }

    #[test]
    fn no_enabled_facet_means_no_abstractor_at_all() {
        let filter = filter_with(|_| {});
        assert!(Abstractor::prepare(&filter).is_none());
    }
}
