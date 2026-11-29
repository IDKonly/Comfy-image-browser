//! The part of a prompt the workflow wrote, as opposed to the part that was drawn.
//!
//! Every workflow in the library opens its positive prompt with a fixed block:
//!
//! ```text
//! masterpiece, best quality, amazing quality, very aesthetic, absurdres, newest,
//! usa37107692, ambient occlusion, simple background, no lineart, flat color, deformed,
//! 1girl, …
//! ```
//!
//! None of it is what the picture is *of*. Some of it the lexicon recognises — boosters,
//! danbooru artists — but not all: an artist handle newer than the dictionary, `@shim 46`
//! written the way Anima wants its artists, and the general tags a workflow bakes in for its
//! look (`flat color`, `narrow waist`, `toned female`) all read as content to a classifier
//! that sees one tag at a time.
//!
//! So the block is read off the library instead. It is what comes before the first cast tag,
//! and a tag belongs to it when that is almost always where it is found, in a leading run
//! that many prompts share word for word. A character name can sit before `1girl` too, and a
//! run of renders of one character repeats it often enough to look like a prefix. So a tag
//! must also either open the prompts of more than one workflow, or sit inside a block among
//! tags that do; the tail of a run, where a pinned name goes, is never claimed. Names the
//! dictionary knows are refused outright.
//!
//! Artists are dropped wherever they appear, block or not.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::lexicon::{assign, Component};
use crate::tagdict::{normalize_tag, TagCategory, TagDict};
use crate::workshop::utils::split_prompt_tags;

/// Uses before a tag's position can be believed.
const MIN_USES: usize = 50;
/// Share of a tag's uses that must fall in the block.
const BLOCK_SHARE: f64 = 0.9;
/// Prompts that must share one leading run, word for word, before it counts as a workflow's.
const MIN_SHARED: usize = 50;

/// The tags a workflow writes, learned from the prompts it wrote them into.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Boilerplate {
    /// Learned from position, sorted, for the record the report prints.
    pub learned: Vec<String>,
    #[serde(skip)]
    index: HashSet<String>,
}

impl Boilerplate {
    /// Read the block off a set of prompts.
    pub fn learn<'a, I: IntoIterator<Item = &'a str>>(prompts: I, dict: Option<&TagDict>) -> Self {
        let mut components: HashMap<String, Component> = HashMap::new();
        let mut component = |tag: &str| -> Component {
            *components
                .entry(tag.to_string())
                .or_insert_with(|| assign(tag, dict).component)
        };

        let mut runs: HashMap<Vec<String>, usize> = HashMap::new();
        let mut uses: HashMap<String, (usize, usize)> = HashMap::new();
        for prompt in prompts {
            let tags = normalized_tags(prompt);
            let Some(first) = tags.iter().position(|t| component(t) == Component::Cast) else {
                continue;
            };
            for (i, tag) in tags.iter().enumerate() {
                let slot = uses.entry(tag.clone()).or_default();
                if i < first {
                    slot.0 += 1;
                } else {
                    slot.1 += 1;
                }
            }
            if first > 0 {
                *runs.entry(tags[..first].to_vec()).or_default() += 1;
            }
        }

        let placed = |tag: &str| {
            uses.get(tag).is_some_and(|&(block, content)| {
                let total = block + content;
                total >= MIN_USES
                    && block as f64 >= BLOCK_SHARE * total as f64
                    && !is_name(tag, dict)
            })
        };
        let shared: Vec<&Vec<String>> = runs
            .iter()
            .filter(|(_, &n)| n >= MIN_SHARED)
            .map(|(run, _)| run)
            .collect();

        // The core: tags found in the prefix of more than one workflow. A character pinned for
        // a run of renders repeats its run, but not across workflows.
        let mut runs_holding: HashMap<&str, usize> = HashMap::new();
        for run in &shared {
            for tag in run.iter() {
                *runs_holding.entry(tag.as_str()).or_default() += 1;
            }
        }
        let core: HashSet<&str> = runs_holding
            .iter()
            .filter(|(tag, &n)| n >= 2 && placed(tag))
            .map(|(&tag, _)| tag)
            .collect();

        // Then whatever one workflow writes *inside* its block — `chibi` between `flat color` and
        // `deformed`. What trails the last core tag is where a pinned name sits
        // (`toned female, alice thymefield, 1girl`), and it stays out.
        let mut learned: HashSet<String> = core.iter().map(|t| t.to_string()).collect();
        for run in &shared {
            let Some(last) = run.iter().rposition(|t| core.contains(t.as_str())) else {
                continue;
            };
            learned.extend(run[..last].iter().filter(|t| placed(t)).cloned());
        }
        let mut learned: Vec<String> = learned.into_iter().collect();
        learned.sort_unstable();
        Self::from_list(learned)
    }

    pub fn from_list(learned: Vec<String>) -> Self {
        let index = learned.iter().cloned().collect();
        Boilerplate { learned, index }
    }

    /// Whether a normalized tag is the workflow's rather than the picture's.
    pub fn contains(&self, tag: &str, dict: Option<&TagDict>) -> bool {
        self.index.contains(tag)
            || is_artist(tag, dict)
            || assign(tag, dict).component == Component::Quality
    }
}

/// A character or series name. Only names are refused, not the rest of the character
/// component: `narrow waist` and `toned female` are the lexicon's body tags, and a workflow
/// that writes them into its prefix writes them for every girl it draws.
pub fn is_name(tag: &str, dict: Option<&TagDict>) -> bool {
    if is_artist(tag, dict) {
        return false;
    }
    let by_dict = dict.is_some_and(|d| {
        matches!(
            d.classify(tag).category,
            TagCategory::Character | TagCategory::Copyright
        )
    });
    by_dict || (tag.ends_with(')') && tag.contains(" ("))
}

/// An artist, by the dictionary or by the `@` Anima writes artists with.
pub fn is_artist(tag: &str, dict: Option<&TagDict>) -> bool {
    tag.starts_with('@') || dict.is_some_and(|d| d.classify(tag).category == TagCategory::Artist)
}

/// Split and normalize a prompt into unique non-syntax tags in prompt order.
pub fn normalized_tags(prompt: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    split_prompt_tags(prompt)
        .iter()
        .map(|t| normalize_tag(t))
        .filter(|t| !t.is_empty() && !t.starts_with('<') && seen.insert(t.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library() -> Vec<String> {
        let mut out = Vec::new();
        for i in 0..120 {
            // Two workflows sharing most of a block, then a drawn scene. The second writes
            // `chibi` inside its block and pins a character, unnamed by any dictionary, at the end.
            out.push(format!(
                "masterpiece, best quality, usa37107692, ambient occlusion, flat color, narrow waist, \
                 1girl, solo, shirt, skirt, scene {i}"
            ));
            out.push(format!(
                "masterpiece, best quality, usa37107692, ambient occlusion, chibi, narrow waist, \
                 alice thymefield, 1girl, solo, dress, scene c{i}"
            ));
        }
        for i in 0..60 {
            // A name before the cast tag, once per character: not a workflow.
            out.push(format!(
                "character{i} (blue archive), 1girl, solo, dress, scene {i}"
            ));
            // A general tag the first workflow writes, drawn as content elsewhere.
            out.push(format!("1girl, solo, flat color, hat, scene b{i}"));
            out.push(format!("1girl, solo, flat color, cap, scene d{i}"));
        }
        out
    }

    #[test]
    fn the_block_is_what_many_prompts_open_with_before_anyone_is_in_frame() {
        let learned = Boilerplate::learn(library().iter().map(String::as_str), None);
        for tag in [
            "usa37107692",
            "ambient occlusion",
            "narrow waist",
            "masterpiece",
        ] {
            assert!(
                learned.learned.contains(&tag.to_string()),
                "{tag}: {:?}",
                learned.learned
            );
        }
        assert!(
            learned.learned.contains(&"chibi".to_string()),
            "one workflow's own tag, inside its block: {:?}",
            learned.learned
        );
        for tag in ["shirt", "skirt", "dress", "1girl", "solo"] {
            assert!(
                !learned.learned.contains(&tag.to_string()),
                "{tag} is drawn, not written"
            );
        }
        assert!(
            !learned.learned.contains(&"alice thymefield".to_string()),
            "a character pinned at the tail of one run is not a workflow's: {:?}",
            learned.learned
        );
        assert!(
            learned.learned.iter().all(|t| !t.contains("blue archive")),
            "{:?}",
            learned.learned
        );
    }

    #[test]
    fn a_tag_the_workflow_also_draws_as_content_is_not_claimed() {
        // `flat color` opens 120 prompts but is drawn in 120 more: half is not almost always.
        let learned = Boilerplate::learn(library().iter().map(String::as_str), None);
        assert!(
            !learned.learned.contains(&"flat color".to_string()),
            "{:?}",
            learned.learned
        );
    }

    #[test]
    fn artists_go_wherever_they_are_written() {
        let none = Boilerplate::default();
        assert!(none.contains("@shim 46", None), "Anima's artist syntax");
        assert!(none.contains("masterpiece", None));
        assert!(!none.contains("shirt", None));
    }
}
