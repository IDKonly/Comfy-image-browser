//! Bigram inverted-index tag reach calculation (ported from `src/components/ui/tagReach.ts`).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

/// Compute how many tags in `unique_tags` contain each tag as a substring.
///
/// Tags are expected pre-lowercased by the caller, matching `tagReach.ts`.
/// Uses a character-bigram inverted index + length-sorted verification to avoid O(n^2)
/// pairwise scans while remaining exact.
pub fn compute_reach(unique_tags: &[String]) -> HashMap<String, usize> {
    let total = unique_tags.len();
    let mut reach = HashMap::with_capacity(total);
    if total == 0 {
        return reach;
    }

    let mut seen_tags = HashSet::with_capacity(total);
    let mut by_length: Vec<(&str, Vec<char>)> = unique_tags
        .iter()
        .filter(|t| seen_tags.insert(t.as_str()))
        .map(|t| (t.as_str(), t.chars().collect::<Vec<char>>()))
        .collect();
    by_length.sort_by(|a, b| a.1.len().cmp(&b.1.len()).then_with(|| a.0.cmp(b.0)));

    let mut buckets: HashMap<(char, char), Vec<usize>> = HashMap::new();
    for (i, (_, chars)) in by_length.iter().enumerate() {
        if chars.len() < 2 {
            continue;
        }
        let mut seen = HashSet::new();
        for w in chars.windows(2) {
            let bigram = (w[0], w[1]);
            if seen.insert(bigram) {
                buckets.entry(bigram).or_default().push(i);
            }
        }
    }

    for (i, (candidate, chars)) in by_length.iter().enumerate() {
        if chars.len() < 2 {
            let n = by_length[i..]
                .iter()
                .filter(|(tag, _)| tag.contains(candidate))
                .count();
            reach.insert((*candidate).to_string(), n);
            continue;
        }

        let mut narrowest: Option<&[usize]> = None;
        for w in chars.windows(2) {
            match buckets.get(&(w[0], w[1])) {
                None => {
                    narrowest = Some(&[]);
                    break;
                }
                Some(bucket) => {
                    if narrowest.is_none_or(|cur| bucket.len() < cur.len()) {
                        narrowest = Some(bucket.as_slice());
                    }
                }
            }
        }

        let mut n = 0usize;
        if let Some(indices) = narrowest {
            for &j in indices {
                if j >= i && by_length[j].0.contains(candidate) {
                    n += 1;
                }
            }
        }
        reach.insert((*candidate).to_string(), n);
    }

    reach
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagSortMode {
    Reach,
    Alpha,
}

/// Filter and sort pre-sorted unique tags using precomputed reach counts.
pub fn filter_and_sort_tags(
    tags: &[String],
    query: &str,
    sort_mode: TagSortMode,
    reach: &HashMap<String, usize>,
) -> Vec<String> {
    let q = query.trim().to_lowercase();
    let mut list: Vec<String> = if q.is_empty() {
        tags.to_vec()
    } else {
        tags.iter().filter(|t| t.contains(&q)).cloned().collect()
    };
    if sort_mode == TagSortMode::Alpha {
        return list;
    }
    list.sort_by(|a, b| {
        let ra = reach.get(a).copied().unwrap_or(1);
        let rb = reach.get(b).copied().unwrap_or(1);
        rb.cmp(&ra)
            .then_with(|| a.chars().count().cmp(&b.chars().count()))
            .then_with(|| a.cmp(b))
    });
    let _ = Ordering::Equal;
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_naive_quadratic_reach_exactly() {
        let tags: Vec<String> = vec![
            "a",
            "hair",
            "long hair",
            "very long hair",
            "blue hair",
            "hair ornament",
            "aaaa",
            "aa",
            "한글",
            "한글 태그",
            "dress",
            "white dress",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let fast = compute_reach(&tags);
        for t in &tags {
            let expected = tags
                .iter()
                .filter(|other| other.contains(t.as_str()))
                .count();
            assert_eq!(fast.get(t).copied(), Some(expected), "mismatch for {t:?}");
        }
    }

    #[test]
    fn empty_input_returns_empty_map() {
        assert!(compute_reach(&[]).is_empty());
    }

    #[test]
    fn duplicate_input_tags_do_not_overwrite_reach() {
        let tags: Vec<String> = vec!["hair", "hair", "long hair"]
            .into_iter()
            .map(String::from)
            .collect();
        let reach = compute_reach(&tags);
        assert_eq!(reach.get("hair").copied(), Some(2));
        assert_eq!(reach.get("long hair").copied(), Some(1));
    }
}
