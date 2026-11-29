//! Hair ornaments and eyewear that belong to one particular character.
//!
//! The lexicon files `glasses`, `hair ornament` and `hairclip` under [`Accessory`], which is right
//! for most lines: a hairclip a scene puts on is styling, and it should stay with the scene when
//! the character is swapped. For some characters it is not styling but part of who they are —
//! the user's own black-haired preset wears `glasses` in every one of its pictures, a named
//! character may never appear without her `x hair ornament`. Filed as an accessory, such a tag
//! stays behind with the scene: on the modifier round's pool the preset lost its glasses in 20% of
//! prompts, every time because the character or the accessories had been swapped.
//!
//! The table says which characters bind which of these tags. It is built outside the app, by
//! `character_features.py`, from the user's tag screening folder — a tag a character carries in
//! nearly all of its pictures there is bound — and from Danbooru for a named character the folder
//! has too few pictures of. A character the table does not know binds nothing: an ornament it
//! cannot judge stays an ornament (the user's rule, 2026-10-04).
//!
//! [`Accessory`]: super::lexicon::Component::Accessory

use std::collections::HashSet;
use std::path::Path;

use serde::Deserialize;

/// One character and what it binds.
#[derive(Debug, Clone, Deserialize)]
pub struct Binding {
    /// Tags that together say a line is this character — her name, or for an original
    /// character with no name, the hair and eye tags that define her.
    #[serde(rename = "match")]
    pub match_tags: Vec<String>,
    /// Accessories that move with her.
    #[serde(default)]
    pub bound: Vec<String>,
}

/// The whole table, as `character_features.json` holds it.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Bindings {
    #[serde(default)]
    pub characters: Vec<Binding>,
}

impl Bindings {
    /// The file's name, beside the tag dictionary.
    pub const FILE: &'static str = "character_features.json";

    pub fn parse(json: &str) -> Result<Bindings, String> {
        let mut table: Bindings = serde_json::from_str(json).map_err(|e| e.to_string())?;
        for b in &mut table.characters {
            b.match_tags = b.match_tags.iter().map(|t| normalize(t)).collect();
            b.bound = b.bound.iter().map(|t| normalize(t)).collect();
        }
        table
            .characters
            .retain(|b| !b.match_tags.is_empty() && !b.bound.is_empty());
        Ok(table)
    }

    /// The table beside a dictionary file, if there is one and it reads.
    pub fn beside(dict_path: &Path) -> Option<Bindings> {
        let text = std::fs::read_to_string(dict_path.with_file_name(Self::FILE)).ok()?;
        Self::parse(&text).ok()
    }

    /// The bound tags among `tags`, for every character the line is.
    pub fn bound_in(&self, tags: &HashSet<&str>) -> HashSet<String> {
        let mut out = HashSet::new();
        for b in &self.characters {
            if b.match_tags.iter().all(|m| tags.contains(m.as_str())) {
                out.extend(
                    b.bound
                        .iter()
                        .filter(|t| tags.contains(t.as_str()))
                        .cloned(),
                );
            }
        }
        out
    }
}

/// The form the lexicon matches against: lowercase, spaces for underscores, brackets unescaped.
fn normalize(tag: &str) -> String {
    tag.trim()
        .to_lowercase()
        .replace('_', " ")
        .replace("\\(", "(")
        .replace("\\)", ")")
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = r#"{"characters": [
        {"name": "the black-haired preset", "match": ["black hair", "ringed eyes", "empty eyes"], "bound": ["glasses"]},
        {"name": "a named one", "match": ["hatsune_miku"], "bound": ["hair_ornament", "headset"]},
        {"name": "binds nothing", "match": ["blonde hair"], "bound": []}
    ]}"#;

    fn set<'a>(tags: &'a [&'a str]) -> HashSet<&'a str> {
        tags.iter().copied().collect()
    }

    #[test]
    fn a_tag_is_bound_only_on_the_character_that_binds_it() {
        let table = Bindings::parse(TABLE).unwrap();
        let preset = set(&[
            "1girl",
            "black hair",
            "ringed eyes",
            "empty eyes",
            "glasses",
            "hairclip",
        ]);
        assert_eq!(
            table.bound_in(&preset),
            ["glasses".to_string()].into_iter().collect()
        );
        // The same glasses on someone else are just glasses.
        let other = set(&["1girl", "black hair", "red eyes", "glasses"]);
        assert!(table.bound_in(&other).is_empty());
        // Names are matched in the lexicon's form, whatever the file wrote.
        let miku = set(&["1girl", "hatsune miku", "hair ornament", "hairclip"]);
        assert_eq!(
            table.bound_in(&miku),
            ["hair ornament".to_string()].into_iter().collect()
        );
    }

    #[test]
    fn an_entry_that_binds_nothing_is_dropped_on_load() {
        let table = Bindings::parse(TABLE).unwrap();
        assert_eq!(table.characters.len(), 2);
        assert!(Bindings::parse("not json").is_err());
    }
}
