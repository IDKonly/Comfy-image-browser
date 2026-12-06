//! Tags the user keeps out of every prompt because they do not want them.
//!
//! The Workshop filter mixes two kinds of entry. Most exist to take a character out of a
//! prompt — names, franchises, and the appearance tags that pin a look to one character — so
//! another can be swapped in. The rest are there because the user simply does not want them
//! in a picture. The second kind is a preference already stated, and a round has no business
//! rendering it again to find that out, nor building a scene around one.
//!
//! The filter does not say which entry is which, but its own rules nearly do. The dictionary
//! rules — categories and identity groups — and the word limit describe tags by *kind*; they
//! are the character-stripping machinery. A hand-listed entry those rules would drop anyway
//! is part of that machinery. One they would keep is on the list for a reason the machinery
//! does not explain, and that reason is the user.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::tagdict::{TagCategory, TagDict};
use crate::workshop::filter::{effective_workshop_bans, DictRules};
use crate::workshop::types::WildcardFilter;

/// Share of the library an entry may reach and still be read as a dislike.
///
/// A tag the user filters out for not wanting it is rare in what they render. One that is
/// everywhere is being put back by something — the pinned character's own block carries
/// `ahoge` and five hair tags — and treating it as a dislike would take every scene that
/// character appears in out of every round. `hair` in the partial list is the same case at
/// its most extreme.
const MAX_REACH: f64 = 0.05;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Avoided {
    /// Whole tags, normalized.
    pub exact: BTreeSet<String>,
    /// Substrings, lowercased, matched anywhere in a tag.
    pub partial: Vec<String>,
}

impl Avoided {
    /// Whether a normalized tag is one the user does not want.
    pub fn hits(&self, tag: &str) -> bool {
        self.exact.contains(tag) || self.partial.iter().any(|p| tag.contains(p.as_str()))
    }

    /// Whether no avoided tags or patterns are present.
    pub fn is_empty(&self) -> bool {
        self.exact.is_empty() && self.partial.is_empty()
    }
}

/// The dislikes in a Workshop filter.
///
/// Uses [`effective_workshop_bans`] as the single source of truth for normalization and
/// `exact_match - exceptions` subtraction.
///
/// `library` is the tags of every prompt the user has rendered, normalized: it is what says
/// how far an entry reaches. Without a dictionary nothing is returned.
pub fn from_filter(
    filter: &WildcardFilter,
    dict: Option<&TagDict>,
    library: &[&BTreeSet<String>],
) -> Avoided {
    let Some(dict) = dict else {
        return Avoided::default();
    };
    let Some(rules) = DictRules::prepare(filter, Some(dict)) else {
        return Avoided::default();
    };
    if filter.simple_mode {
        // Simple mode keeps a single hand list and no machinery to read it against.
        return Avoided::default();
    }
    // A dislike is something a picture shows: an ordinary content tag the dictionary knows.
    // Anything else on the hand list is a name — most of them characters too new for the
    // dictionary, which files them as unknown and so leaves them to the hand list to catch.
    let ordinary = |tag: &str| {
        let judgement = dict.classify(tag);
        judgement.in_dict && judgement.category == TagCategory::General
    };
    let structural = |tag: &str| {
        (filter.max_words > 0 && tag.split_whitespace().count() > filter.max_words as usize)
            || rules.excludes(tag)
            || !ordinary(tag)
    };
    let bans = effective_workshop_bans(filter);
    let excepted: BTreeSet<String> = bans.exceptions.into_iter().collect();
    let total = library.len().max(1) as f64;
    let reach = |hit: &dyn Fn(&str) -> bool| {
        library
            .iter()
            .filter(|tags| tags.iter().any(|t| hit(t)))
            .count() as f64
            / total
    };

    let mut out = Avoided::default();
    for tag in bans.exact {
        if structural(&tag) {
            continue;
        }
        if reach(&|t: &str| t == tag) <= MAX_REACH {
            out.exact.insert(tag);
        }
    }

    for pattern in bans.partial {
        // Generator syntax and separators are not tags anyone dislikes.
        if pattern.is_empty() || pattern.contains('<') || pattern == "|" {
            continue;
        }
        let reached: BTreeSet<&str> = library
            .iter()
            .flat_map(|tags| tags.iter())
            .filter(|t| t.contains(pattern.as_str()) && !excepted.contains(t.as_str()))
            .map(String::as_str)
            .collect();
        // A pattern whose tags are mostly the machinery's own is character stripping written
        // as a substring.
        let machinery = reached.iter().filter(|t| structural(t)).count();
        if machinery * 2 > reached.len() {
            continue;
        }
        if reach(&|t: &str| t.contains(pattern.as_str())) <= MAX_REACH {
            out.partial.push(pattern);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const DICT: &str = concat!(
        "1girl,0,6008644,\n",
        "solo,0,5000954,\n",
        "red_eyes,0,1500000,\n",
        "long_hair,0,4000000,\n",
        "hair_ribbon,0,600000,\n",
        "futanari,0,200000,\n",
        "speech_bubble,0,300000,\n",
        "censored,0,500000,\n",
        "mosaic_censoring,0,200000,\n",
        "shirt,0,900000,\n",
        "skirt,0,900000,\n",
        "outdoors,0,900000,\n",
        "yuuka_(blue_archive),4,20000,\n",
        "blue_archive,3,300000,\n",
    );

    fn filter() -> WildcardFilter {
        WildcardFilter {
            exact_match: vec![
                "yuuka \\(blue archive\\)".into(),
                "red eyes".into(),
                "futanari".into(),
                "1girl".into(),
            ],
            partial_match: vec!["censor".into(), "hair".into(), "<lora:".into(), "|".into()],
            exceptions: vec![],
            drop_categories: vec!["character".into(), "copyright".into()],
            identity_groups: vec!["eyes".into(), "hair".into(), "count".into()],
            max_words: 5,
            ..Default::default()
        }
    }

    fn library() -> Vec<BTreeSet<String>> {
        let mut out = Vec::new();
        for i in 0..200 {
            let mut tags: BTreeSet<String> = ["1girl", "solo", "shirt", "long hair", "hair ribbon"]
                .iter()
                .map(|t| t.to_string())
                .collect();
            tags.insert(if i % 2 == 0 { "outdoors" } else { "skirt" }.to_string());
            if i == 0 {
                tags.insert("censored".into());
            }
            if i == 1 {
                tags.insert("futanari".into());
            }
            out.push(tags);
        }
        out
    }

    #[test]
    fn a_dislike_is_what_the_character_machinery_does_not_explain() {
        let dict = TagDict::parse(DICT);
        let lib = library();
        let refs: Vec<&BTreeSet<String>> = lib.iter().collect();
        let avoided = from_filter(&filter(), Some(&dict), &refs);

        // A character name, an eye colour and a head count are how a character is taken out
        // of a prompt; none of them is a dislike.
        assert!(!avoided.hits("yuuka (blue archive)"));
        assert!(!avoided.hits("red eyes"));
        assert!(!avoided.hits("1girl"));
        // `futanari` is on the list by hand, and nothing but the user explains it.
        assert!(avoided.hits("futanari"));
        // `censor` reaches censorship tags, which no dictionary rule touches.
        assert!(avoided.hits("mosaic censoring"));
        // `hair` reaches every prompt in the library through the character's own block, so
        // it cannot be a dislike however the dictionary reads it.
        assert!(!avoided.partial.contains(&"hair".to_string()));
        assert!(!avoided.hits("hair ribbon"));
        // Generator syntax is not a tag.
        assert!(avoided.partial.iter().all(|p| p != "|" && !p.contains('<')));
    }

    #[test]
    fn without_a_dictionary_nothing_is_read_as_a_dislike() {
        let lib = library();
        let refs: Vec<&BTreeSet<String>> = lib.iter().collect();
        assert!(from_filter(&filter(), None, &refs).is_empty());
    }

    #[test]
    fn from_filter_uses_ssot_exception_subtraction_case_insensitively() {
        let dict = TagDict::parse(DICT);
        let lib = library();
        let refs: Vec<&BTreeSet<String>> = lib.iter().collect();
        let mut f = filter();
        f.exact_match.push("Speech_Bubble".into());
        f.exceptions = vec!["FUTANARI".into(), "speech bubble".into()];
        let avoided = from_filter(&f, Some(&dict), &refs);
        assert!(!avoided.hits("futanari"));
        assert!(!avoided.hits("speech bubble"));
    }
}
