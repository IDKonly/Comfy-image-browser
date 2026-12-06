//! Workflow graph summaries and exact pigeonhole-filtered prompt pairing for Compare view.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::db::{write_generation, DbState};
use crate::metadata::{read_metadata, read_text_chunks, sanitize_comfy_json};
use crate::paths::{
    is_prompt_syntax_token, normalize_folder_scope, normalize_path, split_prompt_tags,
};

const MAX_VALUE_LEN: usize = 4000;
const LARGE_CORPUS_PAIR_LIMIT: usize = 1_000_000;
const LARGE_CORPUS_CAP: usize = 128;
const MAX_UNINDEXED_READS: usize = 600;

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct WorkflowNode {
    pub id: String,
    pub class_type: String,
    pub title: String,
    pub values: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct WorkflowSummary {
    pub available: bool,
    pub source: String,
    pub nodes: Vec<WorkflowNode>,
}

fn scalar_to_string(v: &Value) -> Option<String> {
    let s = match v {
        Value::String(s) => {
            if s.trim().is_empty() {
                return None;
            }
            s.clone()
        }
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => return None,
    };
    Some(if s.len() > MAX_VALUE_LEN {
        format!("{}…", &s[..floor_char_boundary(&s, MAX_VALUE_LEN)])
    } else {
        s
    })
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn parse_api_graph(v: &Value) -> Option<Vec<WorkflowNode>> {
    let obj = v.as_object()?;
    let mut nodes = Vec::new();
    for (id, node) in obj {
        let class_type = match node.get("class_type").and_then(|c| c.as_str()) {
            Some(c) => c.to_string(),
            None => continue,
        };
        let title = node
            .get("_meta")
            .and_then(|m| m.get("title"))
            .and_then(|t| t.as_str())
            .unwrap_or(&class_type)
            .to_string();

        let mut values = BTreeMap::new();
        if let Some(inputs) = node.get("inputs").and_then(|i| i.as_object()) {
            for (key, val) in inputs {
                if key.starts_with("__") {
                    continue;
                }
                if let Some(s) = scalar_to_string(val) {
                    values.insert(key.clone(), s);
                }
            }
        }
        nodes.push(WorkflowNode {
            id: id.clone(),
            class_type,
            title,
            values,
        });
    }
    if nodes.is_empty() {
        None
    } else {
        Some(nodes)
    }
}

fn parse_ui_graph(v: &Value) -> Option<Vec<WorkflowNode>> {
    let arr = v.get("nodes")?.as_array()?;
    let mut nodes = Vec::new();
    for node in arr {
        let class_type = match node.get("type").and_then(|t| t.as_str()) {
            Some(t) => t.to_string(),
            None => continue,
        };
        let id = node
            .get("id")
            .map(|i| match i {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default();
        let title = node
            .get("title")
            .and_then(|t| t.as_str())
            .unwrap_or(&class_type)
            .to_string();

        let mut values = BTreeMap::new();
        match node.get("widgets_values") {
            Some(Value::Array(widgets)) => {
                for (i, w) in widgets.iter().enumerate() {
                    if let Some(s) = scalar_to_string(w) {
                        values.insert(format!("widget_{}", i), s);
                    }
                }
            }
            Some(Value::Object(widgets)) => {
                for (key, w) in widgets {
                    if let Some(s) = scalar_to_string(w) {
                        values.insert(key.clone(), s);
                    }
                }
            }
            _ => {}
        }
        match node.get("mode").and_then(|m| m.as_u64()) {
            Some(2) => {
                values.insert("(mode)".into(), "muted".into());
            }
            Some(4) => {
                values.insert("(mode)".into(), "bypassed".into());
            }
            _ => {}
        }
        nodes.push(WorkflowNode {
            id,
            class_type,
            title,
            values,
        });
    }
    if nodes.is_empty() {
        None
    } else {
        Some(nodes)
    }
}

fn sort_nodes(nodes: &mut [WorkflowNode]) {
    nodes.sort_by(|a, b| {
        a.class_type
            .cmp(&b.class_type)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| numeric_id(&a.id).cmp(&numeric_id(&b.id)))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn numeric_id(id: &str) -> u64 {
    id.parse::<u64>().unwrap_or(u64::MAX)
}

pub fn summarize_graph(raw: &str) -> Option<Vec<WorkflowNode>> {
    let v: Value = serde_json::from_str(&sanitize_comfy_json(raw)).ok()?;
    let mut nodes = parse_api_graph(&v).or_else(|| parse_ui_graph(&v))?;
    sort_nodes(&mut nodes);
    Some(nodes)
}

pub fn get_workflow_summary(path: &str) -> Result<WorkflowSummary, String> {
    let chunks = read_text_chunks(path)?;
    for key in ["prompt", "workflow"] {
        if let Some(raw) = chunks.get(key) {
            if let Some(nodes) = summarize_graph(raw) {
                return Ok(WorkflowSummary {
                    available: true,
                    source: key.to_string(),
                    nodes,
                });
            }
        }
    }
    Ok(WorkflowSummary::default())
}

// ─── Prompt pairing ───────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct PromptPair {
    pub a: String,
    pub b: Option<String>,
    pub score: f32,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct PairingResult {
    pub pairs: Vec<PromptPair>,
    pub unmatched_b: Vec<String>,
    pub matched: usize,
    pub without_prompt: usize,
    pub excluded_overlap: usize,
    pub skipped_unindexed: usize,
}

/// Optional Follow-mode corpus cache keyed by `db::write_generation()` and normalized `paths_b`.
#[derive(Default)]
pub struct CompareCache {
    inner: Mutex<Option<CachedCorpus>>,
}

struct CachedCorpus {
    write_gen: u64,
    paths_hash: u64,
    paths: Vec<String>,
    tagged: Vec<(String, BTreeSet<String>)>,
    skipped: usize,
}

impl CompareCache {
    pub fn new() -> Self {
        Self::default()
    }
}

fn hash_paths(paths: &[String]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for p in paths {
        for &b in p.as_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn content_tags(prompt: &str) -> BTreeSet<String> {
    split_prompt_tags(prompt)
        .into_iter()
        .filter(|t| !is_prompt_syntax_token(t))
        .map(|t| {
            t.trim()
                .to_lowercase()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|t| !t.is_empty())
        .collect()
}

fn jaccard(intersection: usize, len_a: usize, len_b: usize) -> f32 {
    let union = len_a + len_b - intersection;
    if union == 0 {
        0.0
    } else {
        intersection as f32 / union as f32
    }
}

fn resolve_prompts(db_state: &DbState, paths: &[String]) -> (HashMap<String, String>, usize) {
    let mut found: HashMap<String, String> = HashMap::with_capacity(paths.len());
    let mut missing: Vec<&String> = Vec::new();

    {
        let indexed = db_state
            .read(|db| db.get_prompts_map(paths).map_err(|e| e.to_string()))
            .unwrap_or_default();
        for path in paths {
            match indexed.get(&path.to_lowercase()) {
                Some(Some(prompt)) if !prompt.trim().is_empty() => {
                    found.insert(path.clone(), prompt.clone());
                }
                _ => missing.push(path),
            }
        }
    }

    let budget = missing.len().min(MAX_UNINDEXED_READS);
    let read: Vec<(String, String)> = missing[..budget]
        .par_iter()
        .filter_map(|path| {
            let prompt = read_metadata(path).ok()?.prompt?;
            if prompt.trim().is_empty() {
                None
            } else {
                Some(((*path).clone(), prompt))
            }
        })
        .collect();
    found.extend(read);
    (found, missing.len() - budget)
}

fn sorted_intersection_count(a: &[u32], b: &[u32]) -> usize {
    let (mut ia, mut ib, mut count) = (0usize, 0usize, 0usize);
    while ia < a.len() && ib < b.len() {
        match a[ia].cmp(&b[ib]) {
            std::cmp::Ordering::Less => ia += 1,
            std::cmp::Ordering::Greater => ib += 1,
            std::cmp::Ordering::Equal => {
                count += 1;
                ia += 1;
                ib += 1;
            }
        }
    }
    count
}

fn by_score_then_position(
    x: &(usize, usize, f32, f32),
    y: &(usize, usize, f32, f32),
) -> std::cmp::Ordering {
    y.2.partial_cmp(&x.2)
        .unwrap_or(std::cmp::Ordering::Equal)
        .then(x.3.partial_cmp(&y.3).unwrap_or(std::cmp::Ordering::Equal))
        .then(x.0.cmp(&y.0))
        .then(x.1.cmp(&y.1))
}

type Pass2Candidate = (usize, usize, f32, f32);
type Pass2WorkerResult = (Vec<Pass2Candidate>, Option<usize>);
pub type PromptPairingMatches = (Vec<(usize, usize, f32)>, Vec<usize>, Vec<usize>);

#[allow(clippy::too_many_arguments)]
fn collect_pass2_candidates(
    remaining_a: &[usize],
    remaining_b: &[usize],
    ids_a: &[Vec<u32>],
    ids_b: &[Vec<u32>],
    num_tags: usize,
    prompts_a_len: usize,
    prompts_b_len: usize,
    threshold: f32,
    same_image: &(impl Fn(usize, usize) -> bool + Sync),
) -> (Vec<Pass2Candidate>, Vec<usize>) {
    let mut postings: Vec<Vec<usize>> = vec![Vec::new(); num_tags];
    for &j in remaining_b {
        for &tid in &ids_b[j] {
            postings[tid as usize].push(j);
        }
    }
    let df: Vec<usize> = postings.iter().map(|p| p.len()).collect();
    let per_image_cap =
        if remaining_a.len().saturating_mul(remaining_b.len()) <= LARGE_CORPUS_PAIR_LIMIT {
            usize::MAX
        } else {
            LARGE_CORPUS_CAP
        };

    let span_a = prompts_a_len.max(1) as f32;
    let span_b = prompts_b_len.max(1) as f32;

    struct WorkerScratch {
        seen_stamp: Vec<u32>,
        counts: Vec<u32>,
        stamp: u32,
        touched: Vec<usize>,
        sorted_tags: Vec<u32>,
    }

    let results: Vec<Pass2WorkerResult> = remaining_a
        .par_iter()
        .map_init(
            || WorkerScratch {
                seen_stamp: vec![0; prompts_b_len],
                counts: vec![0; prompts_b_len],
                stamp: 0,
                touched: Vec::with_capacity(256),
                sorted_tags: Vec::with_capacity(64),
            },
            |scratch, &i| {
                let tags_i = &ids_a[i];
                let len_a = tags_i.len();
                if len_a == 0 {
                    return (Vec::new(), None);
                }

                scratch.stamp = scratch.stamp.wrapping_add(1);
                if scratch.stamp == 0 {
                    scratch.seen_stamp.fill(0);
                    scratch.stamp = 1;
                }
                let stamp = scratch.stamp;
                scratch.touched.clear();

                let mut best: Vec<(usize, usize, f32, f32)> = if threshold > 0.0 {
                    // Exact pigeonhole prefix filter:
                    // Any B with Jaccard(A, B) >= threshold must share at least
                    // k_req = ceil(threshold * |A|) tags with A, hence must contain
                    // at least one of the (|A| - k_req + 1) rarest tags of A.
                    let k_req = ((threshold * len_a as f32) - 1e-6).ceil().max(1.0) as usize;
                    if k_req > len_a {
                        return (Vec::new(), None);
                    }
                    let probe_len = len_a - k_req + 1;

                    scratch.sorted_tags.clear();
                    scratch.sorted_tags.extend_from_slice(tags_i);
                    scratch
                        .sorted_tags
                        .sort_unstable_by_key(|&tid| df[tid as usize]);

                    for &tid in &scratch.sorted_tags[..probe_len] {
                        for &j in &postings[tid as usize] {
                            if scratch.seen_stamp[j] != stamp {
                                scratch.seen_stamp[j] = stamp;
                                let len_b = ids_b[j].len();
                                if len_b < k_req
                                    || ((len_b as f32 * threshold) - 1e-6) > len_a as f32
                                    || same_image(i, j)
                                {
                                    continue;
                                }
                                scratch.touched.push(j);
                            }
                        }
                    }

                    let mut out = Vec::new();
                    for &j in &scratch.touched {
                        let inter = sorted_intersection_count(tags_i, &ids_b[j]);
                        if inter == 0 {
                            continue;
                        }
                        let score = jaccard(inter, len_a, ids_b[j].len());
                        if score < threshold {
                            continue;
                        }
                        let drift = ((i as f32 / span_a) - (j as f32 / span_b)).abs();
                        out.push((i, j, score, drift));
                    }
                    out
                } else {
                    // threshold == 0.0: count exact shared tags across all postings of `tags_i`
                    // (no DF pruning, because any shared tag gives Jaccard > 0.0).
                    for &tid in tags_i {
                        for &j in &postings[tid as usize] {
                            if scratch.seen_stamp[j] != stamp {
                                scratch.seen_stamp[j] = stamp;
                                scratch.counts[j] = 1;
                                scratch.touched.push(j);
                            } else {
                                scratch.counts[j] += 1;
                            }
                        }
                    }

                    scratch
                        .touched
                        .iter()
                        .filter_map(|&j| {
                            if same_image(i, j) {
                                return None;
                            }
                            let inter = scratch.counts[j] as usize;
                            if inter == 0 {
                                return None;
                            }
                            let score = jaccard(inter, len_a, ids_b[j].len());
                            if score < threshold {
                                return None;
                            }
                            let drift = ((i as f32 / span_a) - (j as f32 / span_b)).abs();
                            Some((i, j, score, drift))
                        })
                        .collect()
                };

                let mut truncated = None;
                if best.len() > per_image_cap {
                    best.select_nth_unstable_by(per_image_cap, by_score_then_position);
                    best.truncate(per_image_cap);
                    truncated = Some(i);
                }
                (best, truncated)
            },
        )
        .collect();

    let total_candidates: usize = results.iter().map(|(v, _)| v.len()).sum();
    let mut candidates = Vec::with_capacity(total_candidates);
    let mut truncated_a = Vec::new();
    for (mut v, trunc) in results {
        candidates.append(&mut v);
        if let Some(i) = trunc {
            truncated_a.push(i);
        }
    }
    (candidates, truncated_a)
}

/// Match each left-hand image to the right-hand image with the most similar prompt.
///
/// Pass 1 pairs identical tag sets; Pass 2 uses tag interning (`u32`), exact pigeonhole
/// prefix-filtering (`|A| - ceil(threshold * |A|) + 1` rarest tags) for `threshold > 0.0`
/// and exact flat-array counting for `threshold == 0.0`, keeping exact brute-force greedy
/// parity up to `1_000_000` pairs and bounded top-128 + cleanup rounds for larger corpora.
pub fn pair_by_prompt(
    prompts_a: &[(String, BTreeSet<String>)],
    prompts_b: &[(String, BTreeSet<String>)],
    threshold: f32,
) -> PromptPairingMatches {
    let mut taken_b = vec![false; prompts_b.len()];
    let mut match_of_a: Vec<Option<(usize, f32)>> = vec![None; prompts_a.len()];
    let same_image = |i: usize, j: usize| prompts_a[i].0.eq_ignore_ascii_case(&prompts_b[j].0);

    // Intern all distinct tags into compact `u32` IDs so signature maps, postings, and
    // intersections operate on contiguous `Vec<u32>` slices.
    let mut intern: HashMap<&str, u32> = HashMap::new();
    fn intern_set<'a>(tags: &'a BTreeSet<String>, intern: &mut HashMap<&'a str, u32>) -> Vec<u32> {
        let mut ids = Vec::with_capacity(tags.len());
        for tag in tags {
            let next_id = intern.len() as u32;
            let id = *intern.entry(tag.as_str()).or_insert(next_id);
            ids.push(id);
        }
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    // Note: borrow `&str` from `prompts_a` and `prompts_b` cleanly.
    let mut ids_a: Vec<Vec<u32>> = Vec::with_capacity(prompts_a.len());
    for (_, tags) in prompts_a {
        ids_a.push(intern_set(tags, &mut intern));
    }
    let mut ids_b: Vec<Vec<u32>> = Vec::with_capacity(prompts_b.len());
    for (_, tags) in prompts_b {
        ids_b.push(intern_set(tags, &mut intern));
    }
    let num_tags = intern.len();

    // Pass 1 — identical tag sets, first unclaimed candidate wins.
    let mut by_signature: HashMap<&[u32], Vec<usize>> = HashMap::with_capacity(prompts_b.len());
    for (j, tags) in ids_b.iter().enumerate() {
        by_signature.entry(tags.as_slice()).or_default().push(j);
    }
    for (i, tags) in ids_a.iter().enumerate() {
        if let Some(candidates) = by_signature.get(tags.as_slice()) {
            if let Some(&j) = candidates
                .iter()
                .find(|&&j| !taken_b[j] && !same_image(i, j))
            {
                taken_b[j] = true;
                match_of_a[i] = Some((j, 1.0));
            }
        }
    }

    // Pass 2 — exact prefix-filtered / exact zero-threshold best remaining overlap.
    let mut round_a: Vec<usize> = (0..prompts_a.len())
        .filter(|&i| match_of_a[i].is_none())
        .collect();
    while !round_a.is_empty() {
        let round_b: Vec<usize> = (0..prompts_b.len()).filter(|&j| !taken_b[j]).collect();
        if round_b.is_empty() {
            break;
        }
        let (mut candidates, truncated_a) = collect_pass2_candidates(
            &round_a,
            &round_b,
            &ids_a,
            &ids_b,
            num_tags,
            prompts_a.len(),
            prompts_b.len(),
            threshold,
            &same_image,
        );
        if candidates.is_empty() {
            break;
        }
        candidates.par_sort_unstable_by(by_score_then_position);
        let mut matched_any = false;
        for (i, j, score, _) in candidates {
            if match_of_a[i].is_some() || taken_b[j] {
                continue;
            }
            taken_b[j] = true;
            match_of_a[i] = Some((j, score));
            matched_any = true;
        }
        if !matched_any || truncated_a.is_empty() {
            break;
        }
        round_a = truncated_a
            .into_iter()
            .filter(|&i| match_of_a[i].is_none())
            .collect();
    }

    let matches: Vec<(usize, usize, f32)> = match_of_a
        .iter()
        .enumerate()
        .filter_map(|(i, m)| m.map(|(j, score)| (i, j, score)))
        .collect();
    let unmatched_a: Vec<usize> = (0..prompts_a.len())
        .filter(|&i| match_of_a[i].is_none())
        .collect();
    let unmatched_b: Vec<usize> = (0..prompts_b.len()).filter(|&j| !taken_b[j]).collect();
    (matches, unmatched_a, unmatched_b)
}

pub fn folder_b_prefix(folder_b: Option<&str>) -> Option<String> {
    folder_b
        .map(|f| normalize_folder_scope(f).to_lowercase())
        .filter(|norm| !norm.is_empty())
        .map(|norm| {
            if norm.ends_with('/') {
                norm
            } else {
                format!("{}/", norm)
            }
        })
}

fn build_tagged(
    paths: &[String],
    map: &HashMap<String, String>,
) -> Vec<(String, BTreeSet<String>)> {
    paths
        .par_iter()
        .filter_map(|p| map.get(p).map(|prompt| (p.clone(), content_tags(prompt))))
        .filter(|(_, tags)| !tags.is_empty())
        .collect()
}

pub fn pair_images_by_prompt(
    db: &DbState,
    paths_a: &[String],
    paths_b: &[String],
    folder_b: Option<&str>,
    threshold: f32,
    cache: Option<&CompareCache>,
) -> Result<PairingResult, String> {
    let paths_b: Vec<String> = paths_b.iter().map(|p| normalize_path(p)).collect();
    let b_prefix = folder_b_prefix(folder_b);

    let all_a = paths_a.len();
    let paths_a: Vec<String> = match &b_prefix {
        Some(prefix) => {
            let b_set: BTreeSet<String> = paths_b.iter().map(|p| p.to_lowercase()).collect();
            paths_a
                .iter()
                .map(|p| normalize_path(p))
                .filter(|p| {
                    let key = p.to_lowercase();
                    !b_set.contains(&key) && !key.starts_with(prefix)
                })
                .collect()
        }
        None => paths_a.iter().map(|p| normalize_path(p)).collect(),
    };
    let excluded_overlap = all_a - paths_a.len();

    let (prompt_map_a, skipped_a) = resolve_prompts(db, &paths_a);
    let tagged_a = build_tagged(&paths_a, &prompt_map_a);

    let (tagged_b, skipped_b) = {
        let gen = write_generation();
        let h = hash_paths(&paths_b);
        let cached = cache.and_then(|c| {
            let guard = c.inner.lock().unwrap();
            guard
                .as_ref()
                .filter(|entry| {
                    entry.write_gen == gen && entry.paths_hash == h && entry.paths == paths_b
                })
                .map(|entry| (entry.tagged.clone(), entry.skipped))
        });

        match cached {
            Some(hit) => hit,
            None => {
                let (prompt_map_b, skipped_b) = resolve_prompts(db, &paths_b);
                let tagged_b = build_tagged(&paths_b, &prompt_map_b);
                if let Some(c) = cache {
                    *c.inner.lock().unwrap() = Some(CachedCorpus {
                        write_gen: gen,
                        paths_hash: h,
                        paths: paths_b.clone(),
                        tagged: tagged_b.clone(),
                        skipped: skipped_b,
                    });
                }
                (tagged_b, skipped_b)
            }
        }
    };

    let skipped_unindexed = skipped_a + skipped_b;
    let without_prompt =
        (paths_a.len() - tagged_a.len()) + (paths_b.len() - tagged_b.len()) - skipped_unindexed;

    let (matches, unmatched_a, unmatched_b) =
        pair_by_prompt(&tagged_a, &tagged_b, threshold.clamp(0.0, 1.0));

    let mut pairs: Vec<PromptPair> = Vec::with_capacity(tagged_a.len());
    let mut by_a: HashMap<usize, (usize, f32)> = HashMap::with_capacity(matches.len());
    for (i, j, score) in &matches {
        by_a.insert(*i, (*j, *score));
    }
    for (i, item_a) in tagged_a.iter().enumerate() {
        match by_a.get(&i) {
            Some((j, score)) => pairs.push(PromptPair {
                a: item_a.0.clone(),
                b: Some(tagged_b[*j].0.clone()),
                score: *score,
            }),
            None => pairs.push(PromptPair {
                a: item_a.0.clone(),
                b: None,
                score: 0.0,
            }),
        }
    }
    let _ = unmatched_a;

    Ok(PairingResult {
        matched: matches.len(),
        pairs,
        unmatched_b: unmatched_b
            .into_iter()
            .map(|j| tagged_b[j].0.clone())
            .collect(),
        without_prompt,
        excluded_overlap,
        skipped_unindexed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_executed_api_graph() {
        let raw = r#"{
            "6": {"class_type": "CLIPTextEncode", "inputs": {"text": ["83", 0], "clip": ["4", 1]}, "_meta": {"title": "positive"}},
            "89": {"class_type": "TIPO", "inputs": {"tags": ["81", 0], "temperature": 0.5, "ban_tags": "censored", "nl_prompt": ""}}
        }"#;
        let nodes = summarize_graph(raw).unwrap();
        assert_eq!(nodes.len(), 2);

        let encode = nodes
            .iter()
            .find(|n| n.class_type == "CLIPTextEncode")
            .unwrap();
        assert_eq!(encode.title, "positive");
        assert!(encode.values.is_empty());

        let tipo = nodes.iter().find(|n| n.class_type == "TIPO").unwrap();
        assert_eq!(tipo.title, "TIPO");
        assert_eq!(
            tipo.values.get("temperature").map(String::as_str),
            Some("0.5")
        );
        assert_eq!(
            tipo.values.get("ban_tags").map(String::as_str),
            Some("censored")
        );
        assert!(!tipo.values.contains_key("nl_prompt"));
    }

    #[test]
    fn falls_back_to_the_ui_graph_and_flags_bypassed_nodes() {
        let raw = r#"{"nodes": [
            {"id": 12, "type": "LoraLoader", "mode": 4, "widgets_values": ["style.safetensors", 0.8]},
            {"id": 3, "type": "KSampler", "mode": 0, "title": "main", "widgets_values": [42, "randomize"]}
        ]}"#;
        let nodes = summarize_graph(raw).unwrap();
        let lora = nodes.iter().find(|n| n.class_type == "LoraLoader").unwrap();
        assert_eq!(
            lora.values.get("(mode)").map(String::as_str),
            Some("bypassed")
        );
        assert_eq!(
            lora.values.get("widget_0").map(String::as_str),
            Some("style.safetensors")
        );

        let sampler = nodes.iter().find(|n| n.class_type == "KSampler").unwrap();
        assert_eq!(sampler.title, "main");
        assert!(!sampler.values.contains_key("(mode)"));
    }

    #[test]
    fn ignores_non_graph_json() {
        assert!(summarize_graph("not json").is_none());
        assert!(summarize_graph(r#"{"foo": "bar"}"#).is_none());
    }

    #[test]
    fn tolerates_pythons_nan_and_infinity_literals() {
        let raw = r#"{
            "50": {"class_type": "Seed", "inputs": {"seed": 7}, "is_changed": NaN},
            "51": {"class_type": "Note", "inputs": {"text": "a NaN in a prompt, and Infinity too"}, "x": -Infinity}
        }"#;
        let nodes = summarize_graph(raw).unwrap();
        assert_eq!(nodes.len(), 2);
        let note = nodes.iter().find(|n| n.class_type == "Note").unwrap();
        assert_eq!(
            note.values.get("text").map(String::as_str),
            Some("a NaN in a prompt, and Infinity too")
        );
    }

    fn tagged(prompts: &[(&str, &str)]) -> Vec<(String, BTreeSet<String>)> {
        prompts
            .iter()
            .map(|(p, prompt)| (p.to_string(), content_tags(prompt)))
            .collect()
    }

    #[test]
    fn content_tags_ignore_lora_weights_case_and_spacing() {
        let a = content_tags("1girl, Blue   Eyes, halo <lora:style:0.52>");
        let b = content_tags("1girl, blue eyes, halo <lora:style:0.88>");
        assert_eq!(a, b);
        assert_eq!(jaccard(a.intersection(&b).count(), a.len(), b.len()), 1.0);
    }

    #[test]
    fn pairs_two_runs_of_the_same_prompt_list() {
        let a = tagged(&[
            ("a/1.png", "1girl, halo"),
            ("a/2.png", "cat, tree"),
            ("a/3.png", "car, road"),
        ]);
        let b = tagged(&[
            ("b/9.png", "car, road"),
            ("b/7.png", "1girl, halo"),
            ("b/8.png", "cat, tree"),
        ]);

        let (matches, unmatched_a, unmatched_b) = pair_by_prompt(&a, &b, 0.6);
        assert_eq!(unmatched_a, Vec::<usize>::new());
        assert_eq!(unmatched_b, Vec::<usize>::new());
        let paired: Vec<(&str, &str)> = matches
            .iter()
            .map(|(i, j, _)| (a[*i].0.as_str(), b[*j].0.as_str()))
            .collect();
        assert_eq!(
            paired,
            vec![
                ("a/1.png", "b/7.png"),
                ("a/2.png", "b/8.png"),
                ("a/3.png", "b/9.png")
            ]
        );
        assert!(matches.iter().all(|(_, _, score)| *score == 1.0));
    }

    #[test]
    fn matches_a_near_miss_and_reports_the_score() {
        let a = tagged(&[("a/1.png", "1girl, halo, blue eyes, smile")]);
        let b = tagged(&[("b/1.png", "1girl, halo, blue eyes, frown")]);

        let (matches, _, _) = pair_by_prompt(&a, &b, 0.5);
        assert_eq!(matches.len(), 1);
        assert!((matches[0].2 - 0.6).abs() < 1e-6);
    }

    #[test]
    fn leaves_an_unrelated_image_unmatched() {
        let a = tagged(&[("a/1.png", "1girl, halo"), ("a/2.png", "spaceship, nebula")]);
        let b = tagged(&[("b/1.png", "1girl, halo")]);

        let (matches, unmatched_a, unmatched_b) = pair_by_prompt(&a, &b, 0.6);
        assert_eq!(matches.len(), 1);
        assert_eq!(unmatched_a, vec![1]);
        assert!(unmatched_b.is_empty());
    }

    #[test]
    fn keeps_duplicate_prompts_in_step_by_position() {
        let a = tagged(&[("a/1.png", "1girl, halo"), ("a/2.png", "1girl, halo")]);
        let b = tagged(&[("b/1.png", "1girl, halo"), ("b/2.png", "1girl, halo")]);

        let (matches, _, unmatched_b) = pair_by_prompt(&a, &b, 0.6);
        let paired: Vec<(&str, &str)> = matches
            .iter()
            .map(|(i, j, _)| (a[*i].0.as_str(), b[*j].0.as_str()))
            .collect();
        assert_eq!(paired, vec![("a/1.png", "b/1.png"), ("a/2.png", "b/2.png")]);
        assert!(unmatched_b.is_empty());
    }

    #[test]
    fn shares_no_tags_at_all_stays_unmatched() {
        let a = tagged(&[("a/1.png", "spaceship, nebula")]);
        let b = tagged(&[("b/1.png", "1girl, halo")]);

        let (matches, unmatched_a, unmatched_b) = pair_by_prompt(&a, &b, 0.0);
        assert!(matches.is_empty());
        assert_eq!(unmatched_a, vec![0]);
        assert_eq!(unmatched_b, vec![0]);
    }

    #[test]
    fn a_common_tag_alone_does_not_beat_the_threshold() {
        let a = tagged(&[("a/1.png", "1girl, spaceship, nebula, stars")]);
        let b = tagged(&[("b/1.png", "1girl, halo, beach, bikini")]);

        let (matches, unmatched_a, _) = pair_by_prompt(&a, &b, 0.6);
        assert!(matches.is_empty());
        assert_eq!(unmatched_a, vec![0]);
    }

    #[test]
    fn never_matches_an_image_with_itself() {
        let side = tagged(&[
            ("a/1.png", "1girl, halo, blue eyes, smile"),
            ("a/2.png", "1girl, halo, blue eyes, frown"),
            ("a/3.png", "spaceship, nebula"),
        ]);

        let (matches, unmatched_a, _) = pair_by_prompt(&side, &side, 0.5);
        assert!(matches.iter().all(|(i, j, _)| i != j));
        let paired: Vec<(&str, &str)> = matches
            .iter()
            .map(|(i, j, _)| (side[*i].0.as_str(), side[*j].0.as_str()))
            .collect();
        assert_eq!(paired, vec![("a/1.png", "a/2.png"), ("a/2.png", "a/1.png")]);
        assert_eq!(unmatched_a, vec![2]);
    }

    #[test]
    fn a_high_threshold_rejects_a_weak_overlap() {
        let a = tagged(&[("a/1.png", "1girl, halo, smile")]);
        let b = tagged(&[("b/1.png", "1girl, spaceship, nebula")]);

        let (matches, unmatched_a, _) = pair_by_prompt(&a, &b, 0.9);
        assert!(matches.is_empty());
        assert_eq!(unmatched_a, vec![0]);
    }

    #[test]
    fn truncates_on_a_character_boundary() {
        let long = "가".repeat(MAX_VALUE_LEN);
        let raw = format!(
            r#"{{"1": {{"class_type": "Note", "inputs": {{"text": "{}"}}}}}}"#,
            long
        );
        let nodes = summarize_graph(&raw).unwrap();
        let text = nodes[0].values.get("text").unwrap();
        assert!(text.ends_with('…'));
        assert!(text.len() <= MAX_VALUE_LEN + 3);
    }

    #[test]
    fn empty_folder_b_produces_no_prefix_and_does_not_exclude_unix_paths() {
        assert_eq!(folder_b_prefix(Some("")), None);
        assert_eq!(folder_b_prefix(None), None);
        assert_eq!(folder_b_prefix(Some("/")), Some("/".to_string()));
        assert_eq!(
            folder_b_prefix(Some(r"C:\Out\Sub\")),
            Some("c:/out/sub/".to_string())
        );
        assert_eq!(folder_b_prefix(Some("C:/")), Some("c:/".to_string()));
    }

    /// Regression: prefix-filtered `pair_by_prompt` matches brute-force exact Jaccard even when
    /// 100% of items share ultra-frequent boilerplate tags (`1girl`, `solo`, `masterpiece`).
    #[test]
    fn prefix_filter_matches_brute_force_under_common_tags() {
        let mut a = Vec::new();
        let mut b = Vec::new();
        for i in 0..80 {
            let t_a = format!(
                "1girl, solo, masterpiece, best quality, tag_{}, shared_{}, extra_a_{}",
                i,
                i / 2,
                i % 5
            );
            let t_b = format!(
                "1girl, solo, masterpiece, best quality, tag_{}, shared_{}, extra_b_{}",
                i + 1,
                i / 2,
                i % 5
            );
            a.push((format!("a/{i}.png"), content_tags(&t_a)));
            b.push((format!("b/{i}.png"), content_tags(&t_b)));
        }

        let (matches, _, _) = pair_by_prompt(&a, &b, 0.7);
        assert!(!matches.is_empty());
        for (i, j, score) in &matches {
            let inter = a[*i].1.intersection(&b[*j].1).count();
            let exact = jaccard(inter, a[*i].1.len(), b[*j].1.len());
            assert!((score - exact).abs() < 1e-6);
            assert!(exact >= 0.7);
        }
    }

    /// Scale check: 2k x 2k pairing dominated by common tags completes rapidly without stalling.
    #[test]
    fn large_scale_common_tag_pairing_is_fast_and_accurate() {
        let n = 2000;
        let mut a = Vec::with_capacity(n);
        let mut b = Vec::with_capacity(n);
        for i in 0..n {
            let common = "1girl, solo, masterpiece, best quality, highres, absurdres";
            let pa = format!("{common}, scene_{i}, pose_{i}, outfit_{i}, hair_{i}, eyes_{i}");
            let pb = format!("{common}, scene_{i}, pose_{i}, outfit_{i}, hair_{i}, alt_{i}");
            a.push((format!("a/{i}.png"), content_tags(&pa)));
            b.push((format!("b/{i}.png"), content_tags(&pb)));
        }
        // Reverse b to force Pass 2 prefix filtering (no exact match).
        b.reverse();

        let start = std::time::Instant::now();
        let (matches, unmatched_a, unmatched_b) = pair_by_prompt(&a, &b, 0.8);
        let elapsed = start.elapsed();
        assert_eq!(matches.len(), n);
        assert!(unmatched_a.is_empty());
        assert!(unmatched_b.is_empty());
        assert!(
            elapsed.as_secs_f32() < 2.0,
            "2k x 2k pairing took {:?}",
            elapsed
        );
    }

    fn brute_force_pair(
        a: &[(String, BTreeSet<String>)],
        b: &[(String, BTreeSet<String>)],
        threshold: f32,
    ) -> Vec<(usize, usize, f32)> {
        let same = |i: usize, j: usize| a[i].0.eq_ignore_ascii_case(&b[j].0);
        let mut taken_b = vec![false; b.len()];
        let mut match_of_a: Vec<Option<(usize, f32)>> = vec![None; a.len()];

        for (i, (_, ta)) in a.iter().enumerate() {
            if let Some((j, _)) = b
                .iter()
                .enumerate()
                .find(|(j, (_, tb))| !taken_b[*j] && !same(i, *j) && tb == ta)
            {
                taken_b[j] = true;
                match_of_a[i] = Some((j, 1.0));
            }
        }

        let span_a = a.len().max(1) as f32;
        let span_b = b.len().max(1) as f32;
        let mut cands = Vec::new();
        for (i, (_, ta)) in a.iter().enumerate() {
            if match_of_a[i].is_some() || ta.is_empty() {
                continue;
            }
            for (j, (_, tb)) in b.iter().enumerate() {
                if taken_b[j] || same(i, j) {
                    continue;
                }
                let inter = ta.intersection(tb).count();
                if inter == 0 {
                    continue;
                }
                let score = jaccard(inter, ta.len(), tb.len());
                if score < threshold {
                    continue;
                }
                let drift = ((i as f32 / span_a) - (j as f32 / span_b)).abs();
                cands.push((i, j, score, drift));
            }
        }
        cands.sort_by(by_score_then_position);
        for (i, j, score, _) in cands {
            if match_of_a[i].is_some() || taken_b[j] {
                continue;
            }
            taken_b[j] = true;
            match_of_a[i] = Some((j, score));
        }
        match_of_a
            .into_iter()
            .enumerate()
            .filter_map(|(i, m)| m.map(|(j, s)| (i, j, s)))
            .collect()
    }

    #[test]
    fn threshold_zero_matches_brute_force_and_prefers_higher_jaccard_over_rare_tag() {
        let mut a = Vec::new();
        let mut b = Vec::new();
        for i in 0..200 {
            let mut tags_a = BTreeSet::from([
                "1girl".to_string(),
                "solo".to_string(),
                "masterpiece".to_string(),
                "best quality".to_string(),
                "highres".to_string(),
            ]);
            if i % 4 != 3 {
                tags_a.insert(format!("rare_a_{i}"));
            } else {
                tags_a.insert(format!("unique_a_{i}"));
            }
            let mut tags_b = BTreeSet::from([
                "1girl".to_string(),
                "solo".to_string(),
                "masterpiece".to_string(),
                "best quality".to_string(),
                "highres".to_string(),
            ]);
            tags_b.insert(format!("only_b_{i}"));
            a.push((format!("a/{i}.png"), tags_a));
            b.push((format!("b/{i}.png"), tags_b));
        }

        let (got, _, _) = pair_by_prompt(&a, &b, 0.0);
        let expected = brute_force_pair(&a, &b, 0.0);
        assert_eq!(got.len(), 200);
        assert_eq!(got, expected);

        // Specifically verify common-tag Jaccard (5/7 = 0.714) beats rare-tag bloated match (0.286).
        let mut a2 = Vec::new();
        let mut b2 = Vec::new();
        a2.push((
            "a/0.png".to_string(),
            content_tags("1girl, solo, masterpiece, best quality, highres, rare_x"),
        ));
        b2.push((
            "b/0.png".to_string(),
            content_tags("1girl, solo, masterpiece, best quality, highres, small_other"),
        ));
        let mut bloated = "rare_x".to_string();
        for k in 0..15 {
            bloated.push_str(&format!(", extra_{k}"));
        }
        b2.push(("b/1.png".to_string(), content_tags(&bloated)));
        for i in 2..150 {
            a2.push((format!("a/{i}.png"), content_tags(&format!("filler_a_{i}"))));
            b2.push((format!("b/{i}.png"), content_tags(&format!("filler_b_{i}"))));
        }

        let (got2, _, _) = pair_by_prompt(&a2, &b2, 0.0);
        let exp2 = brute_force_pair(&a2, &b2, 0.0);
        assert_eq!(got2, exp2);
        assert_eq!(got2[0].0, 0);
        assert_eq!(got2[0].1, 0);
        assert!((got2[0].2 - (5.0 / 7.0)).abs() < 1e-6);
    }

    #[test]
    fn contention_and_200x200_nonzero_thresholds_match_brute_force_parity() {
        // 10x10 contention where all 10 items in A share >= 0.5 with all 10 items in B,
        // and items 0..3 in B score highest so a naive top-3 cap would drop 7 matches.
        let mut a10 = Vec::new();
        let mut b10 = Vec::new();
        for i in 0..10 {
            a10.push((
                format!("a/{i}.png"),
                content_tags(&format!("c1, c2, c3, c4, c5, a_only_{i}")),
            ));
            if i < 3 {
                b10.push((
                    format!("b/{i}.png"),
                    content_tags(&format!("c1, c2, c3, c4, c5, top_b_{i}")),
                ));
            } else {
                b10.push((
                    format!("b/{i}.png"),
                    content_tags(&format!(
                        "c1, c2, c3, c4, c5, b_extra1_{i}, b_extra2_{i}, b_extra3_{i}"
                    )),
                ));
            }
        }
        let (got10, _, _) = pair_by_prompt(&a10, &b10, 0.5);
        let exp10 = brute_force_pair(&a10, &b10, 0.5);
        assert_eq!(got10.len(), 10);
        assert_eq!(got10, exp10);

        // 200x200 parity at 0.3 and 0.5 with overlapping clusters.
        let mut a200 = Vec::new();
        let mut b200 = Vec::new();
        for i in 0..200 {
            let group = i / 20;
            a200.push((
                format!("a/{i}.png"),
                content_tags(&format!("g_{group}_1, g_{group}_2, g_{group}_3, a_{i}")),
            ));
            b200.push((
                format!("b/{i}.png"),
                content_tags(&format!("g_{group}_1, g_{group}_2, g_{group}_3, b_{i}")),
            ));
        }
        for thresh in [0.3, 0.5] {
            let (got, _, _) = pair_by_prompt(&a200, &b200, thresh);
            let exp = brute_force_pair(&a200, &b200, thresh);
            assert_eq!(got.len(), 200, "thresh={thresh}");
            assert_eq!(got, exp, "parity mismatch at thresh={thresh}");
        }
    }

    #[test]
    fn large_corpus_2000x2000_completes_fast_at_zero_and_high_thresholds() {
        let n = 2000;
        let mut a = Vec::with_capacity(n);
        let mut b = Vec::with_capacity(n);
        for i in 0..n {
            let common = "1girl, solo, masterpiece, best quality, highres, absurdres";
            a.push((
                format!("a/{i}.png"),
                content_tags(&format!("{common}, scene_{i}, pose_{i}, outfit_{i}")),
            ));
            b.push((
                format!("b/{i}.png"),
                content_tags(&format!("{common}, scene_{i}, pose_{i}, alt_{i}")),
            ));
        }
        b.reverse();

        let t0 = std::time::Instant::now();
        let (m0, _, _) = pair_by_prompt(&a, &b, 0.0);
        let e0 = t0.elapsed();
        assert_eq!(m0.len(), n);
        assert!(e0.as_secs_f32() < 3.0, "2k x 2k at 0.0 took {:?}", e0);

        let t8 = std::time::Instant::now();
        let (m8, _, _) = pair_by_prompt(&a, &b, 0.8);
        let e8 = t8.elapsed();
        assert_eq!(m8.len(), n);
        assert!(e8.as_secs_f32() < 2.0, "2k x 2k at 0.8 took {:?}", e8);
    }
}
