//! Deterministic PRNG, Jaccard similarity, graph clustering, and prompt-tag tokenizers.

pub use comfy_core::paths::{is_prompt_syntax_token, remove_unbalanced_braces};

/// Split a prompt string into individual tags (comma and control-char separated, isolating
/// balanced `<...>` tokens on the same line—preserving commas inside tokens such as
/// `<lora:foo,bar:1.0>`—while keeping emoticons/unclosed `<3` and `>_<` literal, trimming,
/// balancing edge braces, and dropping empties).
pub fn split_prompt_tags<S: AsRef<str>>(prompt: S) -> Vec<String> {
    let s = prompt.as_ref();
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut chars = s.char_indices().peekable();

    let push_buf = |buf: &mut String, out: &mut Vec<String>| {
        if !buf.is_empty() {
            let cleaned = remove_unbalanced_braces(buf);
            if !cleaned.is_empty() {
                out.push(cleaned);
            }
            buf.clear();
        }
    };

    while let Some((idx, c)) = chars.next() {
        if c == ',' || c.is_control() {
            push_buf(&mut buf, &mut out);
        } else if c == '<' {
            let rest = &s[idx + 1..];
            let is_heart_emoticon = rest == "3"
                || rest.starts_with("3,")
                || rest.starts_with("3 ")
                || rest.starts_with("3\t")
                || rest.starts_with("3\r")
                || rest.starts_with("3\n");
            let closes_token = !is_heart_emoticon
                && rest
                    .chars()
                    .find_map(|nc| match nc {
                        '>' => Some(true),
                        '<' | '\r' | '\n' => Some(false),
                        _ => None,
                    })
                    .unwrap_or(false);
            if closes_token {
                push_buf(&mut buf, &mut out);
                let mut token = String::from('<');
                for (_, nc) in chars.by_ref() {
                    token.push(nc);
                    if nc == '>' {
                        break;
                    }
                }
                let cleaned = remove_unbalanced_braces(&token);
                if !cleaned.is_empty() {
                    out.push(cleaned);
                }
            } else {
                buf.push('<');
            }
        } else {
            buf.push(c);
        }
    }
    push_buf(&mut buf, &mut out);
    out
}

/// Deterministic SplitMix64 PRNG.
pub struct Rng(pub u64);

impl Rng {
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in [0, 1).
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

pub fn calculate_jaccard_similarity_optimized(set1: &[u32], set2: &[u32]) -> f32 {
    if set1.is_empty() && set2.is_empty() {
        return 1.0;
    }
    if set1.is_empty() || set2.is_empty() {
        return 0.0;
    }

    let mut intersect = 0;
    let mut i = 0;
    let mut j = 0;

    while i < set1.len() && j < set2.len() {
        if set1[i] == set2[j] {
            intersect += 1;
            i += 1;
            j += 1;
        } else if set1[i] < set2[j] {
            i += 1;
        } else {
            j += 1;
        }
    }

    let union = set1.len() + set2.len() - intersect;
    intersect as f32 / union as f32
}

pub fn find_connected_components(num_nodes: usize, edges: &[(usize, usize)]) -> Vec<Vec<usize>> {
    let mut adj = vec![Vec::new(); num_nodes];
    for &(u, v) in edges {
        adj[u].push(v);
        adj[v].push(u);
    }

    let mut visited = vec![false; num_nodes];
    let mut components = Vec::new();

    for i in 0..num_nodes {
        if !visited[i] {
            let mut component = Vec::new();
            let mut stack = vec![i];
            visited[i] = true;

            while let Some(u) = stack.pop() {
                component.push(u);
                for &v in &adj[u] {
                    if !visited[v] {
                        visited[v] = true;
                        stack.push(v);
                    }
                }
            }
            components.push(component);
        }
    }
    components
}

pub fn find_innermost_braces(s: &str) -> Option<(usize, usize)> {
    let mut last_open = None;
    for (i, c) in s.char_indices() {
        if c == '{' {
            last_open = Some(i);
        } else if c == '}' {
            if let Some(open) = last_open {
                return Some((open, i));
            }
        }
    }
    None
}

#[cfg(test)]
mod split_tests {
    use super::split_prompt_tags;

    #[test]
    fn isolates_lora_without_comma() {
        let prompt = "1girl, white sports bra<lora:cutesexy(taken2212)-@yjcg:1.0> <lora:kisaki_(swimsuit)-@a6uj:1.0>";
        let tags = split_prompt_tags(prompt);
        assert_eq!(tags[0], "1girl");
        assert_eq!(tags[1], "white sports bra");
        assert_eq!(tags[2], "<lora:cutesexy(taken2212)-@yjcg:1.0>");
        assert_eq!(tags[3], "<lora:kisaki_(swimsuit)-@a6uj:1.0>");
    }

    #[test]
    fn newlines_separate_tags_like_commas() {
        let enhanced = "1girl, \nyuuka \\(blue archive\\), \n\nalternate costume, arm rest, ass";
        let tags = split_prompt_tags(enhanced);
        assert_eq!(
            tags,
            vec![
                "1girl",
                "yuuka \\(blue archive\\)",
                "alternate costume",
                "arm rest",
                "ass",
            ]
        );
        assert!(tags.iter().all(|t| !t.chars().any(char::is_control)));
        assert_eq!(split_prompt_tags("a\r\nb"), vec!["a", "b"]);
    }

    #[test]
    fn plain_prompt_unchanged() {
        let tags = split_prompt_tags("1girl, solo, smile");
        assert_eq!(tags, vec!["1girl", "solo", "smile"]);
    }

    #[test]
    fn syntax_tokens_are_detectable_after_split() {
        use super::is_prompt_syntax_token;
        let prompt = "1girl, white background, <lora:asutora-@5h46:0.43> <lora:ohako-@kldv:0.88>";
        let kept: Vec<String> = split_prompt_tags(prompt)
            .into_iter()
            .filter(|t| !is_prompt_syntax_token(t))
            .collect();
        assert_eq!(kept, vec!["1girl", "white background"]);
    }

    #[test]
    fn describing_tags_are_not_syntax_tokens() {
        use super::is_prompt_syntax_token;
        assert!(!is_prompt_syntax_token("1girl"));
        assert!(!is_prompt_syntax_token("suou \\(blue archive\\)"));
        assert!(!is_prompt_syntax_token("<3"));
        assert!(is_prompt_syntax_token(" <embedding:easynegative>"));
    }

    #[test]
    fn less_than_three_and_lora_mixed() {
        let tags = split_prompt_tags("1girl, <3, smile <lora:foo:1.0>, >_<");
        assert_eq!(tags, vec!["1girl", "<3", "smile", "<lora:foo:1.0>", ">_<"]);
    }

    #[test]
    fn preserves_comma_inside_balanced_angle_token() {
        assert_eq!(
            split_prompt_tags("1girl, <lora:foo,bar:1.0>, smile"),
            vec!["1girl", "<lora:foo,bar:1.0>", "smile"]
        );
        assert_eq!(
            split_prompt_tags("1girl, <3, <lora:foo:1.0>"),
            vec!["1girl", "<3", "<lora:foo:1.0>"]
        );
        assert_eq!(
            split_prompt_tags("1girl, <3, smile, >_<"),
            vec!["1girl", "<3", "smile", ">_<"]
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_remove_unbalanced_braces() {
        assert_eq!(remove_unbalanced_braces("tag}"), "tag");
        assert_eq!(remove_unbalanced_braces("{tag"), "tag");
        assert_eq!(remove_unbalanced_braces("{{tag}"), "{tag}");
        assert_eq!(remove_unbalanced_braces("{tag}}"), "{tag}");
        assert_eq!(remove_unbalanced_braces("{tag}"), "{tag}");
        assert_eq!(remove_unbalanced_braces("tag"), "tag");
        assert_eq!(remove_unbalanced_braces("a { b } }"), "a { b }");
        assert_eq!(remove_unbalanced_braces("{{ a { b }"), "a { b }");
    }
}
