//! Sampling an Impact Pack wildcard expression the way the node expands it.
//!
//! Only the syntax the expressions here use: `{a|b|c}` picks one option uniformly, nested to
//! any depth, and `__name__` is a random line of the wildcard file of that name. Impact Pack
//! normalises names by lowercasing and turning spaces into hyphens, so the file
//! `260827 tags_clothes.txt` answers to `__260827-tags_clothes__`. Weights (`1::a`) and
//! multi-select (`{2$$a|b}`) are not implemented; nothing in use needs them.

use std::collections::HashMap;
use std::path::Path;

use crate::workshop::utils::Rng;

pub struct WildcardSet {
    files: HashMap<String, Vec<String>>,
}

/// The key Impact Pack looks a wildcard up by.
pub fn normalise(name: &str) -> String {
    name.replace('\\', "/").replace(' ', "-").to_lowercase()
}

fn pick(rng: &mut Rng, len: usize) -> usize {
    (rng.next_u64() % len.max(1) as u64) as usize
}

/// Resolve every `{…}` group, innermost first, by picking one option.
fn choose_braces(text: &str, rng: &mut Rng) -> String {
    let mut current = text.to_string();
    loop {
        let Some(close) = current.find('}') else {
            return current;
        };
        let Some(open) = current[..close].rfind('{') else {
            return current;
        };
        let options: Vec<&str> = current[open + 1..close].split('|').collect();
        let choice = options[pick(rng, options.len())].to_string();
        current.replace_range(open..=close, &choice);
    }
}

/// Tags as the sampler receives them: trimmed, no empty fragments, no repeats.
pub fn clean(text: &str) -> String {
    let mut seen = std::collections::HashSet::new();
    text.split([',', '\n'])
        .map(str::trim)
        .filter(|t| !t.is_empty() && seen.insert(t.to_lowercase()))
        .collect::<Vec<_>>()
        .join(", ")
}

impl WildcardSet {
    /// Every `.txt` under a folder, keyed by its normalised path without the extension.
    pub fn load(dir: &Path) -> Self {
        let mut files = HashMap::new();
        for entry in walkdir::WalkDir::new(dir)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            let path = entry.path();
            if !entry.file_type().is_file()
                || !path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("txt"))
            {
                continue;
            }
            let Ok(relative) = path.strip_prefix(dir) else {
                continue;
            };
            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            let lines = String::from_utf8_lossy(&bytes)
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(str::to_string)
                .collect();
            files.insert(
                normalise(&relative.with_extension("").to_string_lossy()),
                lines,
            );
        }
        WildcardSet { files }
    }

    /// A set built in memory rather than read from a folder.
    pub fn from_files(files: HashMap<String, Vec<String>>) -> Self {
        WildcardSet {
            files: files.into_iter().map(|(k, v)| (normalise(&k), v)).collect(),
        }
    }

    pub fn lines(&self, name: &str) -> Option<&[String]> {
        self.files.get(&normalise(name)).map(Vec::as_slice)
    }

    /// One expansion, and the names that did not resolve.
    pub fn expand(&self, text: &str, rng: &mut Rng) -> (String, Vec<String>) {
        let mut missing = Vec::new();
        let mut current = text.to_string();
        // A wildcard line may itself hold braces or wildcards; a few rounds settle any real
        // file, and the bound stops a file that refers to itself.
        for _ in 0..8 {
            let chosen = choose_braces(&current, rng);
            let (substituted, changed) = self.substitute(&chosen, rng, &mut missing);
            current = substituted;
            if !changed {
                break;
            }
        }
        (clean(&current), missing)
    }

    fn substitute(&self, text: &str, rng: &mut Rng, missing: &mut Vec<String>) -> (String, bool) {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        let mut changed = false;
        while let Some(start) = rest.find("__") {
            let after = &rest[start + 2..];
            let Some(len) = after.find("__") else {
                break;
            };
            let name = &after[..len];
            if name.is_empty() || name.contains([',', '{', '}', '|', '\n']) {
                out.push_str(&rest[..start + 2]);
                rest = after;
                continue;
            }
            out.push_str(&rest[..start]);
            match self.lines(name) {
                Some(lines) if !lines.is_empty() => {
                    out.push_str(&lines[pick(rng, lines.len())]);
                    changed = true;
                }
                _ => {
                    if !missing.iter().any(|m| m == name) {
                        missing.push(name.to_string());
                    }
                    out.push_str(&rest[start..start + len + 4]);
                }
            }
            rest = &after[len + 2..];
        }
        out.push_str(rest);
        (out, changed)
    }
}

/// `n` prompts: a random character block, then the expression.
///
/// The character file is picked first and the line second, so a short hand-made list is not
/// drowned by a long generated one. Returns `(prompt, character)` pairs and unresolved names.
pub fn sample_prompts(
    set: &WildcardSet,
    expression: &str,
    character_files: &[String],
    n: usize,
    seed: u64,
) -> (Vec<(String, String)>, Vec<String>) {
    let mut rng = Rng(seed ^ 0x5a3e_91c7);
    let mut missing: Vec<String> = Vec::new();
    let files: Vec<&[String]> = character_files
        .iter()
        .filter_map(|name| {
            let lines = set.lines(name);
            if lines.is_none_or(|l| l.is_empty()) && !missing.contains(name) {
                missing.push(name.clone());
            }
            lines.filter(|l| !l.is_empty())
        })
        .collect();

    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let character = if files.is_empty() {
            String::new()
        } else {
            let file = files[pick(&mut rng, files.len())];
            let (text, unresolved) = set.expand(&file[pick(&mut rng, file.len())], &mut rng);
            for name in unresolved {
                if !missing.contains(&name) {
                    missing.push(name);
                }
            }
            text
        };
        let (body, unresolved) = set.expand(expression, &mut rng);
        for name in unresolved {
            if !missing.contains(&name) {
                missing.push(name);
            }
        }
        out.push((clean(&format!("{character}, {body}")), character));
    }
    (out, missing)
}

/// Every character line in the files, each expanded once.
pub fn character_pool(set: &WildcardSet, character_files: &[String], seed: u64) -> Vec<String> {
    let mut rng = Rng(seed ^ 0xc4a7);
    character_files
        .iter()
        .filter_map(|name| set.lines(name))
        .flat_map(|lines| lines.iter())
        .map(|line| set.expand(line, &mut rng).0)
        .filter(|c| !c.is_empty())
        .collect::<Vec<_>>()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set() -> WildcardSet {
        WildcardSet::from_files(HashMap::from([
            (
                "260827 tags_clothes".to_string(),
                vec!["white shirt, skirt".to_string()],
            ),
            (
                "angle".to_string(),
                vec!["from above".to_string(), "from below".to_string()],
            ),
            (
                "chars".to_string(),
                vec!["1girl, {blue|red} hair".to_string()],
            ),
            ("nested".to_string(), vec!["__angle__, smile".to_string()]),
        ]))
    }

    #[test]
    fn a_file_name_with_a_space_answers_to_a_hyphen() {
        let (text, missing) = set().expand("__260827-tags_clothes__", &mut Rng(1));
        assert_eq!(text, "white shirt, skirt");
        assert!(missing.is_empty());
    }

    #[test]
    fn braces_nest_and_pick_exactly_one_option() {
        for seed in 0..40 {
            let (text, _) = set().expand("a, {b|{c|d}}, {|, e}", &mut Rng(seed));
            let tags: Vec<&str> = text.split(", ").collect();
            assert_eq!(tags[0], "a");
            assert!(["b", "c", "d"].contains(&tags[1]), "{text}");
            assert!(
                tags.len() == 2 || (tags.len() == 3 && tags[2] == "e"),
                "{text}"
            );
        }
    }

    #[test]
    fn a_wildcard_line_may_hold_another_wildcard() {
        let (text, _) = set().expand("__nested__", &mut Rng(3));
        assert!(
            text.starts_with("from above") || text.starts_with("from below"),
            "{text}"
        );
        assert!(text.ends_with("smile"));
    }

    #[test]
    fn an_unknown_name_is_reported_not_silently_dropped() {
        let (text, missing) = set().expand("smile, __nope__", &mut Rng(1));
        assert_eq!(missing, vec!["nope".to_string()]);
        assert!(text.contains("__nope__"));
    }

    #[test]
    fn samples_put_a_character_first_and_are_reproducible() {
        let files = vec!["chars".to_string()];
        let (a, missing) = sample_prompts(&set(), "__angle__", &files, 20, 9);
        assert!(missing.is_empty());
        for (prompt, character) in &a {
            assert!(prompt.starts_with("1girl, "), "{prompt}");
            assert!(character.ends_with(" hair"));
        }
        let (b, _) = sample_prompts(&set(), "__angle__", &files, 20, 9);
        assert_eq!(a, b);
    }

    #[test]
    fn clean_drops_empty_fragments_and_repeats() {
        assert_eq!(clean(", smile,, Smile , blush,"), "smile, blush");
    }
}
