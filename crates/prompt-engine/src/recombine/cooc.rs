use std::collections::{HashMap, HashSet};

/// Pairs co-occurring fewer than this many times in the corpus contribute no
/// signal (their PMI is treated as 0), to suppress noise from rare tags.
pub const MIN_COOC: u32 = 3;

pub fn norm_tag(t: &str) -> String {
    t.trim().to_lowercase()
}

pub fn split_norm(line: &str) -> Vec<String> {
    line.split(',')
        .map(norm_tag)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Global tag co-occurrence index over the whole corpus, used by recombination
/// and wardrobe assembly to score tag coherence and detect unseen pairings.
pub struct CoocIndex {
    ids: HashMap<String, u32>,
    df: Vec<u32>,
    pair: HashMap<(u32, u32), u32>,
    n: f64,
}

impl CoocIndex {
    pub fn build(corpus_lines: &[String]) -> Self {
        let mut ids: HashMap<String, u32> = HashMap::new();
        let mut df: Vec<u32> = Vec::new();
        let mut pair: HashMap<(u32, u32), u32> = HashMap::new();

        for line in corpus_lines {
            let mut line_ids: Vec<u32> = Vec::new();
            let mut seen: HashSet<u32> = HashSet::new();
            for tag in split_norm(line) {
                let next = ids.len() as u32;
                let id = *ids.entry(tag).or_insert(next);
                if id as usize >= df.len() {
                    df.push(0);
                }
                if seen.insert(id) {
                    line_ids.push(id);
                    df[id as usize] += 1;
                }
            }
            for i in 0..line_ids.len() {
                for j in (i + 1)..line_ids.len() {
                    let (a, b) = (line_ids[i], line_ids[j]);
                    let key = if a < b { (a, b) } else { (b, a) };
                    *pair.entry(key).or_insert(0) += 1;
                }
            }
        }

        CoocIndex {
            ids,
            df,
            pair,
            n: corpus_lines.len().max(1) as f64,
        }
    }

    pub fn pmi(&self, a: u32, b: u32) -> f64 {
        let key = if a < b { (a, b) } else { (b, a) };
        let count = *self.pair.get(&key).unwrap_or(&0);
        if count < MIN_COOC {
            return 0.0;
        }
        let df_a = self.df[a as usize] as f64;
        let df_b = self.df[b as usize] as f64;
        (count as f64 * self.n / (df_a * df_b)).ln()
    }

    pub fn ids_of(&self, tags: &[String]) -> Vec<u32> {
        tags.iter()
            .filter_map(|t| self.ids.get(&norm_tag(t)).copied())
            .collect()
    }

    /// Mean PMI over every pair *within* one tag list — how much the finished prompt
    /// looks like something this corpus would actually contain.
    pub fn coherence(&self, ids: &[u32]) -> f64 {
        if ids.len() < 2 {
            return 0.0;
        }
        let mut sum = 0.0;
        let mut n = 0.0;
        for i in 0..ids.len() {
            for j in (i + 1)..ids.len() {
                sum += self.pmi(ids[i], ids[j]);
                n += 1.0;
            }
        }
        sum / n
    }

    /// Never-co-occurring pairs, split by whether an exempt tag is involved.
    ///
    /// Returns `(among_the_rest, involving_exempt)`.
    pub fn never_together_split(
        &self,
        ids: &[u32],
        min_df: u32,
        exempt: &HashSet<u32>,
    ) -> (u32, u32) {
        let mut count = 0;
        let mut with_exempt = 0;
        for i in 0..ids.len() {
            for j in (i + 1)..ids.len() {
                let (a, b) = (ids[i], ids[j]);
                if a == b {
                    continue;
                }
                let touches_exempt = exempt.contains(&a) || exempt.contains(&b);
                if self.df[a as usize] >= min_df
                    && self.df[b as usize] >= min_df
                    && !self
                        .pair
                        .contains_key(&if a < b { (a, b) } else { (b, a) })
                {
                    if touches_exempt {
                        with_exempt += 1;
                    } else {
                        count += 1;
                    }
                }
            }
        }
        (count, with_exempt)
    }

    pub fn never_together(&self, ids: &[u32], min_df: u32) -> u32 {
        let mut hits = 0;
        for i in 0..ids.len() {
            for j in (i + 1)..ids.len() {
                let (a, b) = (ids[i], ids[j]);
                if a == b {
                    continue;
                }
                let key = if a < b { (a, b) } else { (b, a) };
                if self.df[a as usize] >= min_df
                    && self.df[b as usize] >= min_df
                    && !self.pair.contains_key(&key)
                {
                    hits += 1;
                }
            }
        }
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pmi_and_coherence_reflect_cooccurrence() {
        let mut corpus = vec!["1girl, red dress, smile".to_string(); 5];
        corpus.extend(vec!["1girl, blue skirt, blush".to_string(); 5]);
        let idx = CoocIndex::build(&corpus);
        let co_ids = idx.ids_of(&["red dress".into(), "smile".into()]);
        let cross_ids = idx.ids_of(&["red dress".into(), "blush".into()]);
        assert!(idx.pmi(co_ids[0], co_ids[1]) > 0.0);
        assert_eq!(idx.pmi(cross_ids[0], cross_ids[1]), 0.0);
        assert!(idx.coherence(&co_ids) > idx.coherence(&cross_ids));
    }

    #[test]
    fn never_together_and_exempt_split_count_unseen_pairs() {
        let mut corpus = vec!["a, b".to_string(); 4];
        corpus.extend(vec!["c, d".to_string(); 4]);
        let idx = CoocIndex::build(&corpus);
        let ids = idx.ids_of(&["a".into(), "c".into(), "d".into()]);
        // (a, c) and (a, d) never co-occurred; (c, d) did.
        assert_eq!(idx.never_together(&ids, 3), 2);
        let exempt: HashSet<u32> = idx.ids_of(&["a".into()]).into_iter().collect();
        assert_eq!(idx.never_together_split(&ids, 3, &exempt), (0, 2));
    }
}
