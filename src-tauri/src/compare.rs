//! Workflow summaries for the Batch → Compare view.
//!
//! Two images generated from "the same prompt" often differ only *inside* the graph — a
//! prompt-enhancer node (TIPO), a different sampler chain, a bypassed LoRA. None of that
//! reaches the A1111-style `parameters` text the Inspector shows, so comparing the two
//! images by their saved prompts reports "identical" for runs that are anything but.
//!
//! This module reduces the embedded ComfyUI graph to the parts worth diffing: which nodes
//! ran, and the literal values typed into their widgets. Linked inputs are dropped — they
//! encode topology (node 6 reads node 83), and their ids are renumbered between workflows,
//! so diffing them produces noise rather than signal.

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::db::DbState;
use crate::metadata::sanitize_comfy_json;
use crate::wildcard::utils::{is_prompt_syntax_token, split_prompt_tags};

/// Long text (a full prompt, a TIPO format string) is kept, but a runaway value — an
/// embedded base64 image, a pasted novel — is truncated so the payload stays sane.
const MAX_VALUE_LEN: usize = 4000;

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct WorkflowNode {
    pub id: String,
    pub class_type: String,
    /// The node's display title, or its class type when untitled.
    pub title: String,
    /// Literal widget values, keyed by input name (`text`, `seed`, …). Sorted for a
    /// stable diff order.
    pub values: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct WorkflowSummary {
    pub available: bool,
    /// Which chunk it came from: `prompt` (the executed API graph), `workflow` (the UI
    /// graph, which also carries bypassed nodes), or empty when there is no graph at all.
    pub source: String,
    pub nodes: Vec<WorkflowNode>,
}

fn scalar_to_string(v: &Value) -> Option<String> {
    let s = match v {
        Value::String(s) => {
            if s.trim().is_empty() { return None; }
            s.clone()
        }
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        // Arrays are links (`["83", 0]`) or nested widget state; objects are metadata.
        _ => return None,
    };
    Some(if s.len() > MAX_VALUE_LEN { format!("{}…", &s[..floor_char_boundary(&s, MAX_VALUE_LEN)]) } else { s })
}

/// `str::floor_char_boundary` is still unstable, and slicing a multi-byte value mid-character
/// would panic.
fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    if idx >= s.len() { return s.len(); }
    while idx > 0 && !s.is_char_boundary(idx) { idx -= 1; }
    idx
}

/// The executed graph: `{ "6": { "class_type": …, "inputs": {…}, "_meta": {…} }, … }`.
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
                // `__`-prefixed keys are editor bookkeeping (autocomplete history, …).
                if key.starts_with("__") { continue; }
                if let Some(s) = scalar_to_string(val) { values.insert(key.clone(), s); }
            }
        }
        nodes.push(WorkflowNode { id: id.clone(), class_type, title, values });
    }
    if nodes.is_empty() { None } else { Some(nodes) }
}

/// The UI graph: `{ "nodes": [ { "id": 6, "type": …, "widgets_values": [...] }, … ] }`.
/// Widget names are not stored here, so values are keyed positionally.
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
        let title = node.get("title").and_then(|t| t.as_str()).unwrap_or(&class_type).to_string();

        let mut values = BTreeMap::new();
        match node.get("widgets_values") {
            Some(Value::Array(widgets)) => {
                for (i, w) in widgets.iter().enumerate() {
                    if let Some(s) = scalar_to_string(w) { values.insert(format!("widget_{}", i), s); }
                }
            }
            Some(Value::Object(widgets)) => {
                for (key, w) in widgets {
                    if let Some(s) = scalar_to_string(w) { values.insert(key.clone(), s); }
                }
            }
            _ => {}
        }
        // A muted/bypassed node still exists in the UI graph but contributes nothing —
        // toggling one is a common "same prompt, different workflow" change worth showing.
        match node.get("mode").and_then(|m| m.as_u64()) {
            Some(2) => { values.insert("(mode)".into(), "muted".into()); }
            Some(4) => { values.insert("(mode)".into(), "bypassed".into()); }
            _ => {}
        }
        nodes.push(WorkflowNode { id, class_type, title, values });
    }
    if nodes.is_empty() { None } else { Some(nodes) }
}

/// Stable ordering so the same graph always yields the same node sequence, and so the
/// frontend's positional matching (Nth `CLIPTextEncode` titled X) lines up across images.
fn sort_nodes(nodes: &mut [WorkflowNode]) {
    nodes.sort_by(|a, b| {
        a.class_type
            .cmp(&b.class_type)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| numeric_id(&a.id).cmp(&numeric_id(&b.id)))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn numeric_id(id: &str) -> u64 { id.parse::<u64>().unwrap_or(u64::MAX) }

pub fn summarize_graph(raw: &str) -> Option<Vec<WorkflowNode>> {
    // Shared with the metadata parser: ComfyUI graphs carry Python's bare `NaN`/`Infinity`
    // literals, which serde rejects outright.
    let v: Value = serde_json::from_str(&sanitize_comfy_json(raw)).ok()?;
    let mut nodes = parse_api_graph(&v).or_else(|| parse_ui_graph(&v))?;
    sort_nodes(&mut nodes);
    Some(nodes)
}

#[tauri::command(async)]
pub fn get_workflow_summary(path: String) -> Result<WorkflowSummary, String> {
    let chunks = crate::metadata::read_text_chunks(&path)?;
    // `prompt` is the graph ComfyUI actually executed; `workflow` is the editor's copy and
    // only a fallback (some savers embed one but not the other).
    for key in ["prompt", "workflow"] {
        if let Some(raw) = chunks.get(key) {
            if let Some(nodes) = summarize_graph(raw) {
                return Ok(WorkflowSummary { available: true, source: key.to_string(), nodes });
            }
        }
    }
    Ok(WorkflowSummary::default())
}

// --- prompt pairing --------------------------------------------------------
//
// Workflow experiments are usually run as two isolated output folders: the same prompt list
// through pipeline A, then through pipeline B. Lining those up by hand is the tedious part,
// so pairing matches every image on the left to its counterpart on the right by prompt
// content, and the Compare view then steps through the pairs.

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct PromptPair {
    pub a: String,
    /// `None` when nothing on the right side cleared the similarity threshold.
    pub b: Option<String>,
    /// Tag overlap of the pair, 0.0–1.0 (1.0 = same tag set).
    pub score: f32,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct PairingResult {
    /// One entry per left-hand image, in the order they were given.
    pub pairs: Vec<PromptPair>,
    pub unmatched_b: Vec<String>,
    pub matched: usize,
    /// Images whose prompt could not be read at all, on either side.
    pub without_prompt: usize,
    /// Left-hand images dropped because they live inside the folder being paired against.
    pub excluded_overlap: usize,
    /// Images left out because they are not indexed yet and the on-demand read budget ran
    /// out. Re-pairing once the scan finishes picks them up.
    pub skipped_unindexed: usize,
}

/// Each unmatched left-hand image keeps only its best few candidates, so the greedy pass
/// works over a bounded list instead of materialising every combination.
const CANDIDATES_PER_IMAGE: usize = 3;

/// Reading an unindexed image means opening the file, so the on-demand fallback is bounded.
/// Anything beyond this is reported back rather than silently dropped.
const MAX_UNINDEXED_READS: usize = 600;

/// The content tags of a prompt: LoRA/embedding tokens are dropped because their weights are
/// exactly what gets retuned between two runs of "the same" prompt, and case and spacing are
/// normalised so cosmetic edits do not count as differences.
fn content_tags(prompt: &str) -> BTreeSet<String> {
    split_prompt_tags(prompt)
        .into_iter()
        .filter(|t| !is_prompt_syntax_token(t))
        .map(|t| t.trim().to_lowercase().split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|t| !t.is_empty())
        .collect()
}

fn jaccard(intersection: usize, len_a: usize, len_b: usize) -> f32 {
    let union = len_a + len_b - intersection;
    if union == 0 { 0.0 } else { intersection as f32 / union as f32 }
}

/// Prompts for a batch of paths, plus the number left unread.
///
/// The index is authoritative and answers in one batched query. It fills in lazily on a
/// background thread after a scan though, so anything still missing is read off the disk —
/// bounded, because that means opening every file.
fn resolve_prompts(
    db_state: &tauri::State<'_, DbState>,
    paths: &[String],
) -> (HashMap<String, String>, usize) {
    let mut found: HashMap<String, String> = HashMap::with_capacity(paths.len());
    let mut missing: Vec<&String> = Vec::new();

    {
        let indexed = db_state
            .read(|db| db.get_prompts_map(paths).map_err(|e| e.to_string()))
            .unwrap_or_default();
        for path in paths {
            match indexed.get(&path.to_lowercase()) {
                Some(Some(prompt)) if !prompt.trim().is_empty() => { found.insert(path.clone(), prompt.clone()); }
                _ => missing.push(path),
            }
        }
    }

    let budget = missing.len().min(MAX_UNINDEXED_READS);
    let read: Vec<(String, String)> = missing[..budget]
        .par_iter()
        .filter_map(|path| {
            let prompt = crate::metadata::read_metadata(path).ok()?.prompt?;
            if prompt.trim().is_empty() { None } else { Some(((*path).clone(), prompt)) }
        })
        .collect();
    found.extend(read);
    (found, missing.len() - budget)
}

/// Match each left-hand image to the right-hand image with the most similar prompt.
///
/// Two passes: identical tag sets pair up first (the common case — the same prompt list run
/// twice), then the leftovers are matched greedily by best overlap above `threshold`. Ties
/// are broken by relative position, so two runs of the same list stay in step even when a
/// prompt appears more than once.
///
/// The two sides may overlap — pairing a recursive listing against one of its own folders,
/// or a folder against itself to surface near-duplicate prompts. An image is never matched
/// with itself, which is the only thing that would make an overlap meaningless.
pub fn pair_by_prompt(
    prompts_a: &[(String, BTreeSet<String>)],
    prompts_b: &[(String, BTreeSet<String>)],
    threshold: f32,
) -> (Vec<(usize, usize, f32)>, Vec<usize>, Vec<usize>) {
    let mut taken_b = vec![false; prompts_b.len()];
    let mut match_of_a: Vec<Option<(usize, f32)>> = vec![None; prompts_a.len()];
    let same_image = |i: usize, j: usize| prompts_a[i].0.eq_ignore_ascii_case(&prompts_b[j].0);

    // Pass 1 — identical tag sets, first unclaimed candidate wins.
    let mut by_signature: HashMap<&BTreeSet<String>, Vec<usize>> = HashMap::new();
    for (j, (_, tags)) in prompts_b.iter().enumerate() {
        by_signature.entry(tags).or_default().push(j);
    }
    for (i, (_, tags)) in prompts_a.iter().enumerate() {
        if let Some(candidates) = by_signature.get(tags) {
            if let Some(&j) = candidates.iter().find(|&&j| !taken_b[j] && !same_image(i, j)) {
                taken_b[j] = true;
                match_of_a[i] = Some((j, 1.0));
            }
        }
    }

    // Pass 2 — best remaining overlap, strongest pairs claimed first.
    //
    // Scoring every remaining combination would be O(n·m) set intersections, which turns a
    // recursive folder with a few thousand images into a stall. Instead an inverted tag index
    // gives each left-hand image only the right-hand images that share at least one tag, and
    // the overlap count falls out of the walk.
    let remaining_a: Vec<usize> = (0..prompts_a.len()).filter(|&i| match_of_a[i].is_none()).collect();
    let remaining_b: Vec<usize> = (0..prompts_b.len()).filter(|&j| !taken_b[j]).collect();

    if !remaining_a.is_empty() && !remaining_b.is_empty() {
        let mut postings: HashMap<&str, Vec<usize>> = HashMap::new();
        for &j in &remaining_b {
            for tag in &prompts_b[j].1 {
                postings.entry(tag.as_str()).or_default().push(j);
            }
        }

        let span_a = prompts_a.len().max(1) as f32;
        let span_b = prompts_b.len().max(1) as f32;
        let by_score_then_position = |x: &(usize, usize, f32, f32), y: &(usize, usize, f32, f32)| {
            y.2.partial_cmp(&x.2)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(x.3.partial_cmp(&y.3).unwrap_or(std::cmp::Ordering::Equal))
                .then(x.0.cmp(&y.0))
                .then(x.1.cmp(&y.1))
        };

        let mut candidates: Vec<(usize, usize, f32, f32)> = remaining_a
            .par_iter()
            .flat_map_iter(|&i| {
                let tags = &prompts_a[i].1;
                let mut shared: HashMap<usize, usize> = HashMap::new();
                for tag in tags {
                    if let Some(list) = postings.get(tag.as_str()) {
                        for &j in list { *shared.entry(j).or_insert(0) += 1; }
                    }
                }
                let mut best: Vec<(usize, usize, f32, f32)> = shared
                    .into_iter()
                    .filter_map(|(j, intersection)| {
                        if same_image(i, j) { return None; }
                        let score = jaccard(intersection, tags.len(), prompts_b[j].1.len());
                        if score < threshold { return None; }
                        let drift = ((i as f32 / span_a) - (j as f32 / span_b)).abs();
                        Some((i, j, score, drift))
                    })
                    .collect();
                best.sort_by(by_score_then_position);
                best.truncate(CANDIDATES_PER_IMAGE);
                best
            })
            .collect();

        candidates.sort_by(by_score_then_position);
        for (i, j, score, _) in candidates {
            if match_of_a[i].is_some() || taken_b[j] { continue; }
            taken_b[j] = true;
            match_of_a[i] = Some((j, score));
        }
    }

    let matches: Vec<(usize, usize, f32)> = match_of_a
        .iter()
        .enumerate()
        .filter_map(|(i, m)| m.map(|(j, score)| (i, j, score)))
        .collect();
    let unmatched_a: Vec<usize> = (0..prompts_a.len()).filter(|&i| match_of_a[i].is_none()).collect();
    let unmatched_b: Vec<usize> = (0..prompts_b.len()).filter(|&j| !taken_b[j]).collect();
    (matches, unmatched_a, unmatched_b)
}

fn folder_b_prefix(folder_b: Option<&str>) -> Option<String> {
    folder_b
        .map(|f| comfy_core::normalize_folder_scope(f).to_lowercase())
        .filter(|norm| !norm.is_empty())
        .map(|norm| {
            if norm.ends_with('/') {
                norm
            } else {
                format!("{}/", norm)
            }
        })
}

/// Pair one set of images against another by prompt.
///
/// `folder_b` is set only when the right-hand side came from picking a folder: a recursive
/// listing of the shared parent then has that folder's images on the left as well, and
/// pairing those against themselves says nothing, so they are dropped from the left. When
/// the caller chose both sides deliberately (two folders already in the list, or one folder
/// against itself to surface near-duplicates) it passes `None` and both sides stand as given.
#[tauri::command(async)]
pub fn pair_images_by_prompt(
    db_state: tauri::State<'_, DbState>,
    paths_a: Vec<String>,
    paths_b: Vec<String>,
    folder_b: Option<String>,
    threshold: f32,
) -> Result<PairingResult, String> {
    let normalize = |p: &String| comfy_core::normalize_path(p);
    let paths_b: Vec<String> = paths_b.iter().map(normalize).collect();

    let b_prefix = folder_b_prefix(folder_b.as_deref());

    let all_a = paths_a.len();
    let paths_a: Vec<String> = match &b_prefix {
        Some(prefix) => {
            let b_set: BTreeSet<String> = paths_b.iter().map(|p| p.to_lowercase()).collect();
            paths_a
                .iter()
                .map(normalize)
                .filter(|p| {
                    let key = p.to_lowercase();
                    !b_set.contains(&key) && !key.starts_with(prefix)
                })
                .collect()
        }
        None => paths_a.iter().map(normalize).collect(),
    };
    let excluded_overlap = all_a - paths_a.len();

    let (prompt_map_a, skipped_a) = resolve_prompts(&db_state, &paths_a);
    let (prompt_map_b, skipped_b) = resolve_prompts(&db_state, &paths_b);

    let tagged = |paths: &[String], map: &HashMap<String, String>| -> Vec<(String, BTreeSet<String>)> {
        paths
            .iter()
            .filter_map(|p| map.get(p).map(|prompt| (p.clone(), content_tags(prompt))))
            .filter(|(_, tags)| !tags.is_empty())
            .collect()
    };
    let tagged_a = tagged(&paths_a, &prompt_map_a);
    let tagged_b = tagged(&paths_b, &prompt_map_b);
    let skipped_unindexed = skipped_a + skipped_b;
    let without_prompt = (paths_a.len() - tagged_a.len()) + (paths_b.len() - tagged_b.len())
        - skipped_unindexed;

    let (matches, unmatched_a, unmatched_b) =
        pair_by_prompt(&tagged_a, &tagged_b, threshold.clamp(0.0, 1.0));

    // Rebuild in left-hand order so the Compare view can step through the folder as listed.
    let mut pairs: Vec<PromptPair> = Vec::with_capacity(tagged_a.len());
    let mut by_a: HashMap<usize, (usize, f32)> = HashMap::new();
    for (i, j, score) in &matches {
        by_a.insert(*i, (*j, *score));
    }
    for i in 0..tagged_a.len() {
        match by_a.get(&i) {
            Some((j, score)) => pairs.push(PromptPair {
                a: tagged_a[i].0.clone(),
                b: Some(tagged_b[*j].0.clone()),
                score: *score,
            }),
            None => pairs.push(PromptPair { a: tagged_a[i].0.clone(), b: None, score: 0.0 }),
        }
    }
    let _ = unmatched_a;

    Ok(PairingResult {
        matched: matches.len(),
        pairs,
        unmatched_b: unmatched_b.into_iter().map(|j| tagged_b[j].0.clone()).collect(),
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

        let encode = nodes.iter().find(|n| n.class_type == "CLIPTextEncode").unwrap();
        assert_eq!(encode.title, "positive");
        // Both inputs are links, and an empty string is not a value the user chose.
        assert!(encode.values.is_empty());

        let tipo = nodes.iter().find(|n| n.class_type == "TIPO").unwrap();
        assert_eq!(tipo.title, "TIPO", "an untitled node falls back to its class type");
        assert_eq!(tipo.values.get("temperature").map(String::as_str), Some("0.5"));
        assert_eq!(tipo.values.get("ban_tags").map(String::as_str), Some("censored"));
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
        assert_eq!(lora.values.get("(mode)").map(String::as_str), Some("bypassed"));
        assert_eq!(lora.values.get("widget_0").map(String::as_str), Some("style.safetensors"));

        let sampler = nodes.iter().find(|n| n.class_type == "KSampler").unwrap();
        assert_eq!(sampler.title, "main");
        assert!(!sampler.values.contains_key("(mode)"), "an active node carries no mode marker");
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
            Some("a NaN in a prompt, and Infinity too"),
            "literals inside strings must survive untouched"
        );
    }

    fn tagged(prompts: &[(&str, &str)]) -> Vec<(String, BTreeSet<String>)> {
        prompts.iter().map(|(p, prompt)| (p.to_string(), content_tags(prompt))).collect()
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
        // The motivating layout: one folder per pipeline, same prompts, different filenames.
        let a = tagged(&[("a/1.png", "1girl, halo"), ("a/2.png", "cat, tree"), ("a/3.png", "car, road")]);
        let b = tagged(&[("b/9.png", "car, road"), ("b/7.png", "1girl, halo"), ("b/8.png", "cat, tree")]);

        let (matches, unmatched_a, unmatched_b) = pair_by_prompt(&a, &b, 0.6);
        assert_eq!(unmatched_a, Vec::<usize>::new());
        assert_eq!(unmatched_b, Vec::<usize>::new());
        let paired: Vec<(&str, &str)> = matches.iter().map(|(i, j, _)| (a[*i].0.as_str(), b[*j].0.as_str())).collect();
        assert_eq!(paired, vec![("a/1.png", "b/7.png"), ("a/2.png", "b/8.png"), ("a/3.png", "b/9.png")]);
        assert!(matches.iter().all(|(_, _, score)| *score == 1.0));
    }

    #[test]
    fn matches_a_near_miss_and_reports_the_score() {
        let a = tagged(&[("a/1.png", "1girl, halo, blue eyes, smile")]);
        let b = tagged(&[("b/1.png", "1girl, halo, blue eyes, frown")]);

        let (matches, _, _) = pair_by_prompt(&a, &b, 0.5);
        assert_eq!(matches.len(), 1);
        // 3 shared of 5 distinct tags.
        assert!((matches[0].2 - 0.6).abs() < 1e-6, "score was {}", matches[0].2);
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
        // The same prompt twice on both sides: pair first-with-first, not both onto one.
        let a = tagged(&[("a/1.png", "1girl, halo"), ("a/2.png", "1girl, halo")]);
        let b = tagged(&[("b/1.png", "1girl, halo"), ("b/2.png", "1girl, halo")]);

        let (matches, _, unmatched_b) = pair_by_prompt(&a, &b, 0.6);
        let paired: Vec<(&str, &str)> = matches.iter().map(|(i, j, _)| (a[*i].0.as_str(), b[*j].0.as_str())).collect();
        assert_eq!(paired, vec![("a/1.png", "b/1.png"), ("a/2.png", "b/2.png")]);
        assert!(unmatched_b.is_empty());
    }

    #[test]
    fn shares_no_tags_at_all_stays_unmatched() {
        // The inverted index never even considers this pair; it must not slip through.
        let a = tagged(&[("a/1.png", "spaceship, nebula")]);
        let b = tagged(&[("b/1.png", "1girl, halo")]);

        let (matches, unmatched_a, unmatched_b) = pair_by_prompt(&a, &b, 0.0);
        assert!(matches.is_empty(), "disjoint prompts have zero overlap even at threshold 0");
        assert_eq!(unmatched_a, vec![0]);
        assert_eq!(unmatched_b, vec![0]);
    }

    #[test]
    fn a_common_tag_alone_does_not_beat_the_threshold() {
        // "1girl" is on everything; matching on it alone would pair the whole folder wrongly.
        let a = tagged(&[("a/1.png", "1girl, spaceship, nebula, stars")]);
        let b = tagged(&[("b/1.png", "1girl, halo, beach, bikini")]);

        let (matches, unmatched_a, _) = pair_by_prompt(&a, &b, 0.6);
        assert!(matches.is_empty());
        assert_eq!(unmatched_a, vec![0]);
    }

    #[test]
    fn never_matches_an_image_with_itself() {
        // Pairing a folder against itself is how near-duplicate prompts get surfaced; every
        // image would otherwise pair with its own copy at 100%.
        let side = tagged(&[
            ("a/1.png", "1girl, halo, blue eyes, smile"),
            ("a/2.png", "1girl, halo, blue eyes, frown"),
            ("a/3.png", "spaceship, nebula"),
        ]);

        let (matches, unmatched_a, _) = pair_by_prompt(&side, &side, 0.5);
        assert!(matches.iter().all(|(i, j, _)| i != j));
        // The two near-identical prompts find each other; the odd one out finds nobody.
        let paired: Vec<(&str, &str)> = matches.iter().map(|(i, j, _)| (side[*i].0.as_str(), side[*j].0.as_str())).collect();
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
        let raw = format!(r#"{{"1": {{"class_type": "Note", "inputs": {{"text": "{}"}}}}}}"#, long);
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
}
