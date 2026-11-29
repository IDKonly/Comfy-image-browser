//! Jaccard clustering & weighted recursive wildcard factorization.

use std::collections::{HashMap, HashSet};

use rayon::prelude::*;

use super::utils::{calculate_jaccard_similarity_optimized, find_connected_components};

/// Merges a list of tag sets into a single wildcard string using a recursive factorization approach.
pub fn recursive_merge(
    tag_sets: &[HashSet<String>],
    threshold: f32,
    current_depth: u32,
    max_depth: u32,
) -> String {
    if tag_sets.is_empty() {
        return String::new();
    }

    let mut all_tags: Vec<String> = tag_sets
        .iter()
        .flat_map(|s| s.iter().cloned())
        .collect();
    all_tags.sort();
    all_tags.dedup();

    let tag_to_id: HashMap<String, u32> = all_tags
        .iter()
        .cloned()
        .enumerate()
        .map(|(i, t)| (t, i as u32))
        .collect();
    let id_to_tag: HashMap<u32, String> = all_tags
        .into_iter()
        .enumerate()
        .map(|(i, t)| (i as u32, t))
        .collect();

    let id_sets: Vec<(HashSet<u32>, u32)> = tag_sets
        .iter()
        .map(|s| (s.iter().map(|t| *tag_to_id.get(t).unwrap()).collect(), 1))
        .collect();

    recursive_merge_id(&id_sets, threshold, current_depth, max_depth, &id_to_tag)
}

/// Core recursive merge logic using tag IDs (`u32`) and multiplicity weights so identical
/// prompt sets do not cause O(count^2) expansion or blowups.
fn recursive_merge_id(
    tag_sets: &[(HashSet<u32>, u32)],
    threshold: f32,
    current_depth: u32,
    max_depth: u32,
    id_to_tag: &HashMap<u32, String>,
) -> String {
    if tag_sets.is_empty() {
        return String::new();
    }
    if tag_sets.len() == 1 {
        let mut sorted: Vec<_> = tag_sets[0].0.iter().cloned().collect();
        sorted.sort();
        return sorted
            .iter()
            .map(|id| id_to_tag.get(id).unwrap().as_str())
            .collect::<Vec<_>>()
            .join(", ");
    }

    // 1. Extract Universal Common Base (Tags present in ALL sets)
    let mut universal_base = tag_sets[0].0.clone();
    for (s, _) in &tag_sets[1..] {
        universal_base.retain(|tag| s.contains(tag));
    }

    let mut sorted_base: Vec<_> = universal_base.iter().cloned().collect();
    sorted_base.sort();
    let base_str = sorted_base
        .iter()
        .map(|id| id_to_tag.get(id).unwrap().as_str())
        .collect::<Vec<_>>()
        .join(", ");

    let pool: Vec<(HashSet<u32>, u32)> = tag_sets
        .iter()
        .map(|(s, w)| (s.difference(&universal_base).cloned().collect(), *w))
        .collect();

    if pool.iter().all(|(s, _)| s.is_empty()) {
        return base_str;
    }

    // 2. Stop recursion if max depth reached
    if current_depth >= max_depth {
        let mut parts: Vec<String> = pool
            .iter()
            .map(|(s, _)| {
                let mut sorted: Vec<_> = s.iter().cloned().collect();
                sorted.sort();
                sorted
                    .iter()
                    .map(|id| id_to_tag.get(id).unwrap().as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .collect();
        parts.sort();
        parts.dedup();

        let has_empty = parts.iter().any(|a| a.is_empty());
        let mut final_parts = Vec::new();

        if has_empty {
            final_parts.push(" ".to_string());
        }

        for p in parts {
            if !p.is_empty() {
                if base_str.is_empty() {
                    final_parts.push(p);
                } else {
                    final_parts.push(format!(", {p}"));
                }
            }
        }

        let diff_str = final_parts.join("|");

        return if base_str.is_empty() {
            if final_parts.len() == 1 {
                final_parts[0].clone()
            } else {
                format!("{{{diff_str}}}")
            }
        } else if final_parts.is_empty() {
            base_str
        } else {
            format!("{base_str}{{{diff_str}}}")
        };
    }

    // 3. Multi-way Factorization using weighted frequencies across distinct sets
    let mut factor_groups = Vec::new();

    let mut tag_freqs: HashMap<u32, (usize, u32)> = HashMap::new();
    for (s, weight) in &pool {
        for &tag_id in s {
            let entry = tag_freqs.entry(tag_id).or_insert((0, 0));
            entry.0 += 1;
            entry.1 = entry.1.saturating_add(*weight);
        }
    }

    let mut candidates: Vec<_> = tag_freqs
        .into_iter()
        .filter(|(_, (distinct_cnt, _))| *distinct_cnt >= 2)
        .map(|(id, (_, weighted_cnt))| {
            let val = (weighted_cnt.saturating_sub(1) as usize)
                * (id_to_tag.get(&id).unwrap().len() + 2);
            (id, val)
        })
        .collect();
    candidates.sort_by_key(|&(id, val)| (std::cmp::Reverse(val), id));

    let mut used_in_pool = vec![false; pool.len()];
    let mut processed_sets_count = 0;

    for (tag_id, _) in candidates {
        if processed_sets_count >= pool.len() {
            break;
        }

        let mut group_indices = Vec::new();
        for (idx, used) in used_in_pool.iter().enumerate() {
            if !*used && pool[idx].0.contains(&tag_id) {
                group_indices.push(idx);
            }
        }

        if group_indices.len() < 2 {
            continue;
        }

        let mut group_sets = Vec::with_capacity(group_indices.len());
        for &idx in &group_indices {
            group_sets.push(pool[idx].clone());
            used_in_pool[idx] = true;
            processed_sets_count += 1;
        }

        factor_groups.push(group_sets);
    }

    let mut alternatives = Vec::new();

    for group_sets in factor_groups {
        let inner = recursive_merge_id(
            &group_sets,
            threshold,
            current_depth + 1,
            max_depth,
            id_to_tag,
        );
        if !inner.is_empty() {
            alternatives.push(inner);
        }
    }

    for (idx, is_used) in used_in_pool.iter().enumerate() {
        if !*is_used {
            let mut sorted: Vec<_> = pool[idx].0.iter().cloned().collect();
            sorted.sort();
            alternatives.push(
                sorted
                    .iter()
                    .map(|id| id_to_tag.get(id).unwrap().as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        }
    }

    alternatives.sort();
    alternatives.dedup();

    let has_empty = alternatives.iter().any(|a| a.is_empty());
    let mut final_parts = Vec::new();

    if has_empty {
        final_parts.push(" ".to_string());
    }

    for a in alternatives {
        if !a.is_empty() {
            if base_str.is_empty() {
                final_parts.push(a);
            } else {
                final_parts.push(format!(", {a}"));
            }
        }
    }

    let diff_str = final_parts.join("|");

    if base_str.is_empty() {
        if final_parts.len() == 1 {
            final_parts[0].clone()
        } else {
            format!("{{{diff_str}}}")
        }
    } else if final_parts.is_empty() {
        base_str
    } else {
        format!("{base_str}{{{diff_str}}}")
    }
}

/// Main entry point for merging large numbers of tag sets without re-expanding identical sets.
pub fn merge_tag_groups(
    tag_groups: Vec<HashSet<String>>,
    threshold: f32,
    max_depth: u32,
) -> Vec<String> {
    if tag_groups.is_empty() {
        return Vec::new();
    }

    let mut set_counts: HashMap<Vec<String>, (u32, usize)> = HashMap::new();
    for (idx, s) in tag_groups.into_iter().enumerate() {
        let mut v: Vec<_> = s.into_iter().collect();
        v.sort();
        let e = set_counts.entry(v).or_insert((0, idx));
        e.0 += 1;
        if idx < e.1 {
            e.1 = idx;
        }
    }

    let total_instances: u32 = set_counts.values().map(|(c, _)| *c).sum();
    let avg_freq = total_instances as f32 / set_counts.len() as f32;

    let mut major_sets: Vec<(usize, HashSet<String>, u32)> = Vec::new();
    let mut minor_sets: Vec<(usize, HashSet<String>, u32)> = Vec::new();

    for (tags, (count, first_idx)) in set_counts {
        let set: HashSet<String> = tags.into_iter().collect();
        if count as f32 > avg_freq * 1.5 || count > 5 {
            major_sets.push((first_idx, set, count));
        } else {
            minor_sets.push((first_idx, set, count));
        }
    }

    major_sets.sort_by_key(|(idx, _, _)| *idx);
    minor_sets.sort_by_key(|(idx, _, _)| *idx);

    let mut all_unique_tags = HashSet::new();
    for (_, s, _) in major_sets.iter().chain(minor_sets.iter()) {
        for t in s {
            all_unique_tags.insert(t.clone());
        }
    }
    let mut tag_vec: Vec<_> = all_unique_tags.into_iter().collect();
    tag_vec.sort();

    let tag_to_id: HashMap<String, u32> = tag_vec
        .iter()
        .cloned()
        .enumerate()
        .map(|(i, t)| (t, i as u32))
        .collect();
    let id_to_tag: HashMap<u32, String> = tag_vec
        .into_iter()
        .enumerate()
        .map(|(i, t)| (i as u32, t))
        .collect();

    let mut final_results: Vec<(usize, String)> = Vec::new();
    if !major_sets.is_empty() {
        final_results.extend(process_merge_logic_id(
            major_sets,
            threshold,
            max_depth,
            &tag_to_id,
            &id_to_tag,
        ));
    }
    if !minor_sets.is_empty() {
        final_results.extend(process_merge_logic_id(
            minor_sets,
            threshold,
            max_depth,
            &tag_to_id,
            &id_to_tag,
        ));
    }

    final_results.sort_by_key(|(idx, _)| *idx);
    final_results.into_iter().map(|(_, line)| line).collect()
}

fn process_merge_logic_id(
    tag_groups: Vec<(usize, HashSet<String>, u32)>,
    threshold: f32,
    max_depth: u32,
    tag_to_id: &HashMap<String, u32>,
    id_to_tag: &HashMap<u32, String>,
) -> Vec<(usize, String)> {
    let num_sets = tag_groups.len();
    if num_sets == 0 {
        return Vec::new();
    }

    let source_idx: Vec<usize> = tag_groups.iter().map(|(i, _, _)| *i).collect();
    let weights: Vec<u32> = tag_groups.iter().map(|(_, _, w)| *w).collect();

    let id_sets: Vec<Vec<u32>> = tag_groups
        .par_iter()
        .map(|(_, s, _)| {
            let mut ids: Vec<_> = s.iter().map(|t| *tag_to_id.get(t).unwrap()).collect();
            ids.sort();
            ids
        })
        .collect();

    let id_sets_hash: Vec<HashSet<u32>> =
        id_sets.iter().map(|v| v.iter().cloned().collect()).collect();

    let mut inverted_index: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, set) in id_sets.iter().enumerate() {
        for &tag_id in set {
            inverted_index.entry(tag_id).or_default().push(i);
        }
    }

    let edges: Vec<(usize, usize)> = (0..num_sets)
        .into_par_iter()
        .flat_map(|i| {
            let mut candidates = HashSet::new();
            for &tag_id in &id_sets[i] {
                if let Some(matches) = inverted_index.get(&tag_id) {
                    for &j in matches {
                        if j > i {
                            candidates.insert(j);
                        }
                    }
                }
            }

            let mut local_edges = Vec::new();
            for j in candidates {
                if calculate_jaccard_similarity_optimized(&id_sets[i], &id_sets[j]) >= threshold {
                    local_edges.push((i, j));
                }
            }
            local_edges
        })
        .collect();

    let components = find_connected_components(num_sets, &edges);

    components
        .into_par_iter()
        .map(|component| {
            let component_sets: Vec<(HashSet<u32>, u32)> = component
                .iter()
                .map(|&i| (id_sets_hash[i].clone(), weights[i]))
                .collect();
            let first = component.iter().map(|&i| source_idx[i]).min().unwrap_or(0);
            (
                first,
                recursive_merge_id(&component_sets, threshold, 0, max_depth, id_to_tag),
            )
        })
        .collect()
}

#[cfg(test)]
mod order_tests {
    use super::*;
    use crate::workshop::expansion::expand_single_line;

    fn set(tags: &[&str]) -> HashSet<String> {
        tags.iter().map(|s| s.to_string()).collect()
    }

    fn corpus() -> Vec<HashSet<String>> {
        vec![
            set(&["alpha", "beta"]),
            set(&["gamma", "delta", "epsilon", "zeta"]),
            set(&["eta", "theta"]),
            set(&["iota", "kappa", "lambda"]),
        ]
    }

    #[test]
    fn output_follows_input_order() {
        let out = merge_tag_groups(corpus(), 0.9, 3);
        assert_eq!(out.len(), 4);
        assert!(out[0].contains("alpha"));
        assert!(out[1].contains("gamma"));
        assert!(out[2].contains("eta"));
        assert!(out[3].contains("iota"));
    }

    #[test]
    fn merged_line_takes_its_earliest_source_position() {
        let groups = vec![
            set(&["shared", "one", "two", "three"]),
            set(&["solo"]),
            set(&["shared", "one", "two", "four"]),
        ];
        let out = merge_tag_groups(groups, 0.5, 3);
        assert_eq!(out.len(), 2);
        assert!(out[0].contains("shared"));
        assert!(out[1].contains("solo"));
    }

    #[test]
    fn merging_is_reproducible() {
        let a = merge_tag_groups(corpus(), 0.5, 3);
        let b = merge_tag_groups(corpus(), 0.5, 3);
        assert_eq!(a, b);
    }

    #[test]
    fn merged_lines_never_contain_a_line_break() {
        let groups = vec![
            crate::workshop::utils::split_prompt_tags("1girl, \nyuuka, \n\nsmile, blue eyes")
                .into_iter()
                .collect::<HashSet<String>>(),
            crate::workshop::utils::split_prompt_tags("1girl, \nyuuka, \n\ngrin, blue eyes")
                .into_iter()
                .collect::<HashSet<String>>(),
        ];
        let out = merge_tag_groups(groups, 0.5, 3);
        assert!(!out.is_empty());
        assert!(out.iter().all(|l| !l.chars().any(char::is_control)));
    }

    #[test]
    fn identical_repeated_prompts_merge_without_blowup() {
        let mut groups = Vec::with_capacity(5000);
        for _ in 0..2500 {
            groups.push(set(&["1girl", "solo", "smile", "outdoors"]));
        }
        for _ in 0..2500 {
            groups.push(set(&["1girl", "solo", "grin", "outdoors"]));
        }
        let out = merge_tag_groups(groups, 0.5, 5);
        assert_eq!(out.len(), 1);
        let expanded = expand_single_line(&out[0]);
        assert_eq!(expanded.len(), 2);
    }

    #[test]
    fn test_wildcard_io_consistency() {
        let input_sets = vec![
            set(&["tag1", "tag2"]),
            set(&["tag1", "tag3"]),
            set(&["tag1", "tag2", "tag4"]),
        ];
        let merged = recursive_merge(&input_sets, 0.5, 0, 5);
        let expanded = expand_single_line(&merged);
        for ex in expanded {
            let ex_tags: HashSet<String> = ex
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            assert!(input_sets.iter().any(|input| *input == ex_tags));
        }
    }
}
