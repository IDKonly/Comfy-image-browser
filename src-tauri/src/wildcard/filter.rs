use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::RwLock;

use super::facets::{facet_of, slot_token};
use super::identity::identity_group_of;
use super::tagdict::{normalize_tag, TagDict};
use super::types::WildcardFilter;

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

/// Folds each enabled facet's members onto one slot token, remembering what it saw.
///
/// This is the alternative to dropping an attribute: instead of losing `blonde hair`,
/// every `<colour> hair` tag becomes `__color_hair__`, which makes lines that differed
/// only by hair colour identical — so they merge — and [`Abstractor::expand_line`] then
/// puts the observed colours back as `{blonde hair|black hair|brown hair}`.
///
/// Recording is behind an `RwLock` rather than a plain `Mutex` because the tag loop runs
/// under rayon and the same handful of colours repeat across the whole corpus: after the
/// first few lines every lookup is a read.
pub struct Abstractor {
    enabled: HashSet<String>,
    observed: RwLock<HashMap<&'static str, BTreeSet<String>>>,
}

impl Abstractor {
    /// `None` when no facet is switched on, so the tag loop skips this entirely.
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
    pub fn slot_for(&self, tag: &str) -> Option<String> {
        let facet = facet_of(&normalize_tag(tag))?;
        if !self.enabled.contains(facet) {
            return None;
        }
        let known = self
            .observed
            .read()
            .ok()
            .map_or(false, |o| o.get(facet).is_some_and(|v| v.contains(tag)));
        if !known {
            if let Ok(mut observed) = self.observed.write() {
                observed.entry(facet).or_default().insert(tag.to_string());
            }
        }
        Some(slot_token(facet))
    }

    /// Put the observed members back into a finished line.
    ///
    /// A facet seen with a single value expands to that value alone — `{black hair}` is
    /// a wildcard with one option, which is just noise.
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
                format!("{{{}}}", values.iter().cloned().collect::<Vec<_>>().join("|"))
            };
            out = out.replace(&token, &replacement);
        }
        out
    }
}

/// What the filter knows beyond the rules in [`WildcardFilter`] itself: the installed
/// dictionary and the facet abstractor, both optional and both absent by default.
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

/// The dictionary half of the filter, prepared once per run.
///
/// Built only when there is something for it to do — no installed dictionary, or no
/// dictionary rule switched on, and [`DictRules::prepare`] returns `None` so the tag
/// loop skips the work entirely and the filter is exactly what it was before.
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

    /// Whether the dictionary rules drop `tag`. Category first, then the curated
    /// identity groups, then rarity — the order only decides which rule gets the credit
    /// in the UI, since any hit drops the tag.
    pub fn excludes(&self, tag: &str) -> bool {
        let judgement = self.dict.classify(tag);
        if self.drop_categories.contains(judgement.category.rule_id()) {
            return true;
        }
        if identity_group_of(&normalize_tag(tag), self.identity_groups).is_some() {
            return true;
        }
        // Rarity is only meaningful for tags that actually have a post count.
        self.min_post_count > 0 && judgement.in_dict && judgement.count < self.min_post_count
    }
}

/// Like `apply_filters` but preserves original tag order (no HashSet dedup).
pub fn apply_filters_ordered(
    tags: Vec<String>,
    filter: &WildcardFilter,
    ctx: FilterContext<'_>,
) -> Vec<String> {
    if filter.simple_mode {
        let ex_set: HashSet<_> = filter.simple_exclusions.iter().map(|s| s.to_lowercase()).collect();
        return tags.into_iter().filter(|tag| {
            let tag_low = tag.to_lowercase();
            !ex_set.contains(&tag_low) &&
            !filter.simple_exclusions.iter().any(|ex| !ex.is_empty() && tag_low.contains(&ex.to_lowercase()))
        }).collect();
    }
    let rules = TagRules::prepare(filter, ctx);
    tags.into_iter().filter_map(|tag| rules.judge(tag)).collect()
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
    tags.into_iter().filter_map(|tag| rules.judge(tag)).collect()
}

/// The whole per-tag decision, prepared once so the tag loop does lookups and nothing
/// else.
///
/// The order is the contract, and it is the same one the UI mirrors in
/// `filterState.ts`:
///
/// 1. **Exceptions** — listed verbatim means kept verbatim, before any rule runs. Also
///    the escape hatch for the false positives the pattern rules will inevitably have.
/// 2. **Exact / partial / max-words** — the hand-maintained lists, unchanged.
/// 3. **Facets** — a surviving tag that belongs to an enabled family is rewritten to its
///    slot and kept. Abstraction beats the dictionary rules deliberately: switching on
///    "Hair colour" means you want the hair, varied, not the hair gone.
/// 4. **Dictionary** — category, identity group, rarity.
struct TagRules<'a> {
    filter: &'a WildcardFilter,
    exact: HashSet<&'a String>,
    exceptions: HashSet<&'a String>,
    dict: Option<DictRules<'a>>,
    abstractor: Option<&'a Abstractor>,
}

impl<'a> TagRules<'a> {
    fn prepare(filter: &'a WildcardFilter, ctx: FilterContext<'a>) -> Self {
        TagRules {
            filter,
            exact: filter.exact_match.iter().collect(),
            exceptions: filter.exceptions.iter().collect(),
            dict: DictRules::prepare(filter, ctx.dict),
            abstractor: ctx.abstractor,
        }
    }

    /// `Some(tag)` to keep it, `Some(slot)` to keep it abstracted, `None` to drop it.
    fn judge(&self, tag: String) -> Option<String> {
        if self.exceptions.contains(&tag) {
            return Some(tag);
        }
        if self.exact.contains(&tag) {
            return None;
        }
        if self.filter.partial_match.iter().any(|p| !p.is_empty() && tag.contains(p.as_str())) {
            return None;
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

    /// The boosters a workflow injects, against the rules the app ships with.
    ///
    /// These say how good the image should be, not what is in it, so a prompt corpus that
    /// keeps them teaches every downstream tool that `masterpiece` belongs beside `1girl`.
    /// The default category rules already remove all but one of them; the exception is the
    /// point of the test, because it is the one no dictionary can recognise.
    #[test]
    fn the_default_rules_strip_a_workflows_injected_boosters() {
        let dict = dict();
        let filter = filter_with(|f| {
            f.drop_categories = vec![
                "character".into(), "copyright".into(), "artist".into(),
                "meta".into(), "quality".into(), "syntax".into(),
            ];
        });
        // A raw string: the prompt really does carry `\(` — that is how ComfyUI escapes
        // parentheses inside a character or artist name.
        let line = r"masterpiece, best quality, amazing quality, very aesthetic, absurdres, newest, shiwudesu, chappii \(paon gunsou\), (quasarcake), Ambient Occlusion, <lora:DarkfireStyle20:0.45>, 1girl, solo, blonde hair, white shirt, simple background, classroom";
        let kept = apply_filters_ordered(
            super::super::utils::split_prompt_tags(line),
            &filter,
            FilterContext::new(Some(&dict), None),
        );

        // Quality words, the recency bucket, both artists and the LoRA are all gone.
        for injected in [
            "masterpiece", "best quality", "amazing quality", "very aesthetic", "absurdres",
            "newest", "shiwudesu", "Ambient Occlusion",
        ] {
            assert!(!kept.iter().any(|t| t == injected), "{injected} survived: {kept:?}");
        }
        assert!(!kept.iter().any(|t| t.contains("lora")), "{kept:?}");
        assert!(!kept.iter().any(|t| t.contains("chappii")), "{kept:?}");

        // The content survives...
        for content in ["1girl", "solo", "blonde hair", "white shirt", "classroom"] {
            assert!(kept.iter().any(|t| t == content), "{content} was lost: {kept:?}");
        }
        // Two injections survive, and both survive *correctly*.
        //
        // `simple background` is a real compositional tag with 1.8M posts. `(quasarcake)` is
        // a style name at x1.1 emphasis — the parentheses are weight syntax, so the tag is
        // `quasarcake`, and a name no dictionary has heard of is exactly what `Unknown`
        // means. Neither is knowable as an injection from the tag alone; only the workflow
        // that glues them on can say.
        assert!(kept.iter().any(|t| t == "simple background"), "{kept:?}");
        assert!(kept.iter().any(|t| t == "(quasarcake)"), "{kept:?}");

        // Naming them is all it takes — and the emphasised spelling is reached by the plain
        // name, because both normalise to the same tag.
        let named = filter_with(|f| {
            f.drop_categories = vec!["quality".into(), "syntax".into(), "artist".into()];
            f.exact_match = vec!["simple background".into(), "(quasarcake)".into()];
        });
        let kept = apply_filters_ordered(
            super::super::utils::split_prompt_tags(line),
            &named,
            FilterContext::new(Some(&dict), None),
        );
        assert!(!kept.iter().any(|t| t == "simple background"), "{kept:?}");
        assert!(!kept.iter().any(|t| t.contains("quasarcake")), "{kept:?}");
    }

    fn filter_with(f: impl FnOnce(&mut WildcardFilter)) -> WildcardFilter {
        let mut filter = WildcardFilter::default();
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
    fn no_dictionary_means_no_change() {
        let filter = filter_with(|f| {
            f.drop_categories = vec!["character".into(), "meta".into()];
            f.identity_groups = vec!["hair".into()];
        });
        let tags = ["1girl", "yuuka \\(blue archive\\)", "absurdres", "blonde hair"];
        assert_eq!(run(&tags, &filter, None).len(), 4);
    }

    #[test]
    fn no_rules_means_no_change() {
        let filter = WildcardFilter::default();
        let d = dict();
        let tags = ["yuuka \\(blue archive\\)", "absurdres", "masterpiece"];
        assert_eq!(run(&tags, &filter, Some(&d)).len(), 3);
    }

    #[test]
    fn categories_drop_identity_and_junk_keep_description() {
        let filter = filter_with(|f| {
            f.drop_categories = vec![
                "character".into(), "copyright".into(), "artist".into(),
                "meta".into(), "quality".into(), "syntax".into(),
            ];
        });
        let d = dict();
        let kept = run(
            &[
                "1girl", "outdoors", "yuuka \\(blue archive\\)", "blue archive",
                "wanke", "absurdres", "masterpiece", "<lora:foo:0.8>", "blonde hair",
            ],
            &filter,
            Some(&d),
        );
        assert_eq!(kept, vec!["1girl", "outdoors", "blonde hair"]);
    }

    #[test]
    fn identity_groups_reach_what_the_categories_cannot() {
        // `blonde hair` and `1girl` are both plain category-0 tags to danbooru.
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
        // `obscure thing` has 3 posts; `dokibird` has no row at all and so survives —
        // dropping it is the `unknown` rule's job, not this one's.
        assert_eq!(
            run(&["outdoors", "obscure thing", "dokibird"], &filter, Some(&d)),
            vec!["outdoors", "dokibird"]
        );
    }

    #[test]
    fn unknown_rule_is_separate_from_rarity() {
        let filter = filter_with(|f| f.drop_categories = vec!["unknown".into()]);
        let d = dict();
        assert_eq!(
            run(&["outdoors", "obscure thing", "dokibird"], &filter, Some(&d)),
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
        let tags = ["blonde hair", "yuuka \\(blue archive\\)", "aris \\(blue archive\\)"];
        assert_eq!(
            run(&tags, &filter, Some(&d)),
            vec!["blonde hair", "yuuka \\(blue archive\\)"]
        );
    }

    #[test]
    fn set_and_ordered_paths_agree() {
        let filter = filter_with(|f| {
            f.drop_categories = vec!["character".into(), "meta".into()];
            f.identity_groups = vec!["count".into()];
        });
        let d = dict();
        let tags = ["1girl", "outdoors", "yuuka \\(blue archive\\)", "absurdres", "solo"];
        let ordered: HashSet<String> = run(&tags, &filter, Some(&d)).into_iter().collect();
        let set = apply_filters(
            tags.iter().map(|s| s.to_string()).collect(),
            &filter,
            FilterContext::new(Some(&d), None),
        );
        assert_eq!(ordered, set);
        assert_eq!(set, HashSet::from(["outdoors".to_string()]));
    }

    /// Simple mode is a plain string-removal escape hatch, and stays one.
    #[test]
    fn simple_mode_ignores_the_dictionary() {
        let filter = filter_with(|f| {
            f.simple_mode = true;
            f.drop_categories = vec!["character".into()];
        });
        let d = dict();
        assert_eq!(run(&["yuuka \\(blue archive\\)"], &filter, Some(&d)).len(), 1);
    }
}

#[cfg(test)]
mod abstraction_tests {
    use super::*;

    fn filter_with(f: impl FnOnce(&mut WildcardFilter)) -> WildcardFilter {
        let mut filter = WildcardFilter::default();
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
    fn members_of_one_family_collapse_onto_one_slot() {
        let filter = filter_with(|f| f.abstract_facets = vec!["color:hair".into()]);
        let abs = Abstractor::prepare(&filter).expect("facet enabled");

        let a = run(&["1girl", "blonde hair", "outdoors"], &filter, &abs);
        let b = run(&["1girl", "black hair", "outdoors"], &filter, &abs);
        // The two lines are now identical, which is what lets the merger fold them.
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
        // Eye colour is a facet, but not an enabled one.
        assert_eq!(
            run(&["blonde hair", "blue eyes"], &filter, &abs),
            vec!["__color_hair__", "blue eyes"]
        );
    }

    #[test]
    fn abstraction_beats_the_drop_rules() {
        // Switching on "Hair colour" means you want hair, varied — so it must win over
        // an identity group that would otherwise delete the same tag.
        let dict = TagDict::parse("blonde_hair,0,1537942,
black_hair,0,1504581,
");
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
        // The colour is abstracted; `hair ornament` is not part of the facet, so the
        // identity group still takes it.
        assert_eq!(kept, vec!["__color_hair__"]);
    }

    #[test]
    fn exceptions_outrank_abstraction() {
        let filter = filter_with(|f| {
            f.abstract_facets = vec!["color:hair".into()];
            f.exceptions = vec!["blonde hair".into()];
        });
        let abs = Abstractor::prepare(&filter).unwrap();
        assert_eq!(run(&["blonde hair", "black hair"], &filter, &abs), vec!["blonde hair", "__color_hair__"]);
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
        // `pink hair` was dropped before the facet saw it, so it never joins the roll.
        assert_eq!(abs.expand_line(&line), "{black hair|blonde hair}");
    }

    #[test]
    fn slots_expand_inside_a_merged_alternation() {
        let filter = filter_with(|f| f.abstract_facets = vec!["color:hair".into()]);
        let abs = Abstractor::prepare(&filter).unwrap();
        run(&["blonde hair", "black hair"], &filter, &abs);
        // What the merger emits when a slot ends up inside a branch group.
        let merged = "1girl, {__color_hair__|hat}, outdoors";
        assert_eq!(
            abs.expand_line(merged),
            "1girl, {{black hair|blonde hair}|hat}, outdoors"
        );
    }

    #[test]
    fn no_enabled_facet_means_no_abstractor_at_all() {
        assert!(Abstractor::prepare(&WildcardFilter::default()).is_none());
    }
}
