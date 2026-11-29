/// Deterministic SplitMix64 PRNG — avoids a production `rand` dependency and
/// keeps any seeded sampling/shuffling reproducible for a given seed.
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
    if set1.is_empty() && set2.is_empty() { return 1.0; }
    if set1.is_empty() || set2.is_empty() { return 0.0; }
    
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
        if c == '{' { last_open = Some(i); }
        else if c == '}' { if let Some(open) = last_open { return Some((open, i)); } }
    }
    None
}

pub use comfy_core::paths::{
    is_prompt_syntax_token, remove_unbalanced_braces, split_prompt_tags,
};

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

    /// A wildcard line must never contain a line break, so newlines separate tags.
    #[test]
    fn newlines_separate_tags_like_commas() {
        // The exact shape an enhancer's recorded output takes.
        let enhanced = "1girl, \nyuuka \\(blue archive\\), \n\nalternate costume, arm rest, ass";
        let tags = split_prompt_tags(enhanced);
        assert_eq!(tags, vec![
            "1girl",
            "yuuka \\(blue archive\\)",
            "alternate costume",
            "arm rest",
            "ass",
        ]);
        assert!(tags.iter().all(|t| !t.chars().any(char::is_control)));
        // Windows line endings too.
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
        // The tail of a real Image Saver prompt: LoRAs separated by spaces, not commas.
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
        assert!(!is_prompt_syntax_token("<3")); // a real booru tag, not syntax
        assert!(is_prompt_syntax_token(" <embedding:easynegative>"));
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
