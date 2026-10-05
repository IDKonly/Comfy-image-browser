//! Splitting a prompt into its components, and putting one back together.
//!
//! Decomposition is lossless by construction: every tag lands in exactly one block, the
//! blocks are emitted in a fixed order, and [`rebuild`] concatenates them. A tag the lexicon
//! cannot place goes to `unclassified` and is carried through untouched — the recombiner
//! never varies it and the decolourer never touches it — so an incomplete lexicon costs
//! variety, never correctness.
//!
//! The one thing decomposition deliberately does *not* preserve is the original tag order.
//! A recombined prompt mixes fragments from several sources, so it has no original order to
//! preserve; writing every prompt in [`Component::ORDER`] instead makes the output read the
//! way the corpus reads.

use serde::{Deserialize, Serialize};

use super::super::tagdict::{normalize_tag, TagDict};
use super::lexicon::{assign, Assignment, Component, Source};

/// One tag, as written, plus what the lexicon made of it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacedTag {
    /// The tag as it appeared in the prompt.
    pub tag: String,
    /// Lowercased, underscores expanded — the form every rule is written against.
    pub normalized: String,
    #[serde(flatten)]
    pub assignment: Assignment,
}

/// The tags of one component, in the order they were read.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Block {
    pub component: String,
    pub label: String,
    pub tags: Vec<PlacedTag>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Decomposition {
    /// Non-empty blocks, in [`Component::ORDER`].
    pub blocks: Vec<Block>,
    /// Share of tags the lexicon placed — everything but `unclassified`.
    pub coverage: f32,
    pub total_tags: usize,
    pub unclassified: usize,
}

impl Decomposition {
    /// The tags of one component, as written.
    ///
    /// Test-only: the app reads `blocks` whole, and the recombiner works on normalized tags.
    #[cfg(test)]
    pub fn component(&self, component: Component) -> Vec<String> {
        self.blocks
            .iter()
            .find(|b| b.component == component.id())
            .map(|b| b.tags.iter().map(|t| t.tag.clone()).collect())
            .unwrap_or_default()
    }

    pub fn placed(&self) -> impl Iterator<Item = &PlacedTag> {
        self.blocks.iter().flat_map(|b| b.tags.iter())
    }
}

/// Split already-separated tags into component blocks.
///
/// Duplicates are dropped on their normalized form: a prompt carrying both `1girl` and
/// `1Girl` describes one thing, and the recombiner would otherwise emit it twice.
pub fn decompose(tags: &[String], dict: Option<&TagDict>) -> Decomposition {
    let mut buckets: Vec<Vec<PlacedTag>> = vec![Vec::new(); Component::ORDER.len()];
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut total = 0usize;
    let mut unclassified = 0usize;

    for tag in tags {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = normalize_tag(trimmed);
        if normalized.is_empty() || !seen.insert(normalized.clone()) {
            continue;
        }
        total += 1;

        let assignment = assign(&normalized, dict);
        if assignment.component == Component::Unclassified {
            unclassified += 1;
        }
        let slot = Component::ORDER
            .iter()
            .position(|c| *c == assignment.component)
            .expect("every component is in ORDER");
        buckets[slot].push(PlacedTag { tag: trimmed.to_string(), normalized, assignment });
    }

    let blocks = Component::ORDER
        .iter()
        .zip(buckets)
        .filter(|(_, tags)| !tags.is_empty())
        .map(|(component, tags)| Block {
            component: component.id().to_string(),
            label: component.label().to_string(),
            tags,
        })
        .collect();

    let coverage = if total == 0 {
        1.0
    } else {
        (total - unclassified) as f32 / total as f32
    };

    Decomposition { blocks, coverage, total_tags: total, unclassified }
}

/// Split a whole prompt line.
pub fn decompose_line(line: &str, dict: Option<&TagDict>) -> Decomposition {
    decompose(&super::super::utils::split_prompt_tags(line), dict)
}

/// Write a decomposition back out as a prompt line.
///
/// Test-only: it is how the tests prove decomposition lossless. The recombiner writes its own
/// output from the tags that survived its stages, never from an untouched decomposition.
#[cfg(test)]
pub fn rebuild(decomposition: &Decomposition) -> String {
    let tags: Vec<&str> = decomposition.placed().map(|t| t.tag.as_str()).collect();
    tags.join(", ")
}

/// How many tags each stage of the lexicon claimed. The health metric the research harness
/// reports: a large `exact` share means the lexicon is decaying into a keyword list.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceCounts {
    pub quality: usize,
    pub exact: usize,
    pub prefix: usize,
    pub head: usize,
    pub morphology: usize,
    pub facet: usize,
    pub identity: usize,
    pub dict: usize,
    pub none: usize,
}

impl SourceCounts {
    pub fn add(&mut self, assignment: &Assignment) {
        let slot = match assignment.source {
            Source::Quality => &mut self.quality,
            Source::Exact => &mut self.exact,
            Source::Prefix => &mut self.prefix,
            Source::Head => &mut self.head,
            Source::Morphology => &mut self.morphology,
            Source::Facet => &mut self.facet,
            Source::Identity => &mut self.identity,
            Source::Dict => &mut self.dict,
            Source::None => &mut self.none,
        };
        *slot += 1;
    }

    /// Test-only. The Recombiner tab divides these counts by `totalTags`, which is only right
    /// while every placed tag is counted by exactly one stage — the test below holds that.
    #[cfg(test)]
    pub fn total(&self) -> usize {
        self.quality
            + self.exact
            + self.prefix
            + self.head
            + self.morphology
            + self.facet
            + self.identity
            + self.dict
            + self.none
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROMPT: &str = "masterpiece, 1girl, solo, blonde hair, blue eyes, large breasts, \
        smile, blush, sitting, white shirt, pleated skirt, black thighhighs, red bowtie, \
        cowboy shot, classroom, hatsune miku";

    #[test]
    fn a_prompt_splits_into_the_components_it_is_made_of() {
        let d = decompose_line(PROMPT, None);
        assert_eq!(d.component(Component::Cast), vec!["1girl", "solo"]);
        assert_eq!(
            d.component(Component::Character),
            vec!["blonde hair", "blue eyes", "large breasts"]
        );
        assert_eq!(d.component(Component::Expression), vec!["smile", "blush"]);
        assert_eq!(d.component(Component::Pose), vec!["sitting"]);
        assert_eq!(
            d.component(Component::Clothing),
            vec!["white shirt", "pleated skirt", "black thighhighs"]
        );
        assert_eq!(d.component(Component::Accessory), vec!["red bowtie"]);
        assert_eq!(d.component(Component::Composition), vec!["cowboy shot"]);
        assert_eq!(d.component(Component::Concept), vec!["classroom"]);
        assert_eq!(d.component(Component::Quality), vec!["masterpiece"]);
    }

    #[test]
    fn decomposition_loses_no_tags() {
        let d = decompose_line(PROMPT, None);
        let source: std::collections::HashSet<String> =
            super::super::super::utils::split_prompt_tags(PROMPT)
                .into_iter()
                .map(|t| normalize_tag(&t))
                .collect();
        let rebuilt: std::collections::HashSet<String> = super::super::super::utils::split_prompt_tags(rebuild(&d))
            .into_iter()
            .map(|t| normalize_tag(&t))
            .collect();
        assert_eq!(source, rebuilt);
    }

    #[test]
    fn a_tag_the_lexicon_cannot_place_is_held_rather_than_dropped() {
        let d = decompose_line(PROMPT, None);
        // With no dictionary the character name has nowhere to go...
        assert_eq!(d.component(Component::Unclassified), vec!["hatsune miku"]);
        // ...but it survives the round trip untouched.
        assert!(rebuild(&d).contains("hatsune miku"));
        assert_eq!(d.unclassified, 1);
        assert!(d.coverage > 0.9 && d.coverage < 1.0);
    }

    #[test]
    fn the_same_tag_twice_is_one_tag() {
        let d = decompose_line("1girl, 1girl, 1Girl, blonde_hair, blonde hair", None);
        assert_eq!(d.total_tags, 2);
        assert_eq!(d.component(Component::Cast), vec!["1girl"]);
        assert_eq!(d.component(Component::Character), vec!["blonde_hair"]);
    }

    #[test]
    fn an_empty_prompt_is_fully_covered_rather_than_a_division_by_zero() {
        let d = decompose_line("", None);
        assert_eq!(d.total_tags, 0);
        assert_eq!(d.coverage, 1.0);
        assert!(d.blocks.is_empty());
        assert_eq!(rebuild(&d), "");
    }

    #[test]
    fn every_placed_tag_is_counted_by_exactly_one_stage() {
        for line in [PROMPT, "", "1girl, 1girl, blonde_hair, blonde hair, <lora:x:1>"] {
            let d = decompose_line(line, None);
            let mut sources = SourceCounts::default();
            for placed in d.placed() {
                sources.add(&placed.assignment);
            }
            assert_eq!(sources.total(), d.total_tags, "{line}");
        }
    }

    #[test]
    fn blocks_come_back_in_reading_order() {
        let d = decompose_line(PROMPT, None);
        let order: Vec<&str> = d.blocks.iter().map(|b| b.component.as_str()).collect();
        let expected: Vec<&str> = Component::ORDER
            .iter()
            .map(|c| c.id())
            .filter(|id| order.contains(id))
            .collect();
        assert_eq!(order, expected);
        assert_eq!(order.first(), Some(&"quality"));
    }
}
