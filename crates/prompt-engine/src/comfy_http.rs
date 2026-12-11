//! Async ComfyUI HTTP client, PNG/JSON workflow template loader, and pure-Rust graph builder.
//!
//! Replaces `tools/v3/comfy_send.py` and the HTTP/graph portions of `experiments/py/auto_screen.py`
//! without Python coldstarts.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use crate::traits::{
    sanitize_comfy_json, DefaultMetadataSource, EngineError, MetadataSource, ProgressSink,
};

pub const DEFAULT_COMFY_URL: &str = "http://127.0.0.1:8188";
pub const DEFAULT_SUBFOLDER: &str = "auto screening/v3auto/{date}";
pub const CLIENT_ID: &str = "comfyview-v3";

const MAIN_NODE_TITLE: &str = "main prompt";

/// Status summary returned by [`comfy_status`], matching `V3ComfyStatus` in `src/api/v3.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComfyStatus {
    pub reachable: bool,
    pub url: String,
    pub running: usize,
    pub pending: usize,
    pub default_template_ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Loaded ComfyUI API workflow graph (`prompt` chunk) plus optional UI workflow (`workflow` chunk).
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowTemplate {
    pub api: Map<String, Value>,
    pub ui: Option<Value>,
}

/// Options for [`comfy_send`], matching `V3ComfySendOptions` in `src/api/v3.ts`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComfySendOptions {
    pub url: Option<String>,
    pub template: Option<PathBuf>,
    pub subfolder: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    #[serde(default)]
    pub random_sizes: Vec<(u32, u32)>,
    pub seed_base: Option<u64>,
}

/// Summary returned by [`comfy_send`], matching `V3ComfySendResult` in `src/api/v3.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComfySendResult {
    pub queued: usize,
    pub failed: usize,
    pub total: usize,
    pub subfolder: String,
    pub url: String,
    pub prompt_ids: Vec<String>,
    pub errors: Vec<String>,
}

/// Output image reference reported by `/history/{prompt_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComfyOutputImage {
    pub subfolder: String,
    pub filename: String,
}

/// Execution state for a single queued `prompt_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ComfyPromptState {
    Waiting,
    Done { outputs: Vec<ComfyOutputImage> },
    Failed { message: Option<String> },
    Lost,
}

/// History outcome returned by [`poll_history_until_done`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComfyHistoryOutcome {
    pub prompt_id: String,
    pub state: ComfyPromptState,
}

/// Resolve ComfyUI base URL from `COMFYVIEW_COMFY_URL` or [`DEFAULT_COMFY_URL`].
pub fn default_comfy_url() -> String {
    std::env::var("COMFYVIEW_COMFY_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_COMFY_URL.to_string())
}

fn clean_url(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        default_comfy_url()
    } else {
        trimmed.to_string()
    }
}

/// Default directory for ComfyView's saved `week1` workflow template (`template_api.json`).
pub fn default_template_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.trim().is_empty() {
            return PathBuf::from(appdata)
                .join("com.kill9.comfyview")
                .join("preference-lab")
                .join("autoloop")
                .join("week1");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("com.kill9.comfyview")
                .join("preference-lab")
                .join("autoloop")
                .join("week1");
        }
    }
    PathBuf::from("preference-lab")
        .join("autoloop")
        .join("week1")
}

fn is_default_template_ready(default_template: Option<&Path>) -> bool {
    match default_template {
        Some(p) if p.is_dir() => p.join("template_api.json").is_file(),
        Some(p) => p.is_file(),
        None => default_template_dir().join("template_api.json").is_file(),
    }
}

fn is_valid_comfy_weight_number(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let rest = trimmed
        .strip_prefix('+')
        .or_else(|| trimmed.strip_prefix('-'))
        .unwrap_or(trimmed);
    if rest.is_empty() {
        return false;
    }
    let mut parts = rest.split('.');
    let Some(int_part) = parts.next() else {
        return false;
    };
    if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let valid_syntax = match parts.next() {
        None => true,
        Some(frac_part) => {
            parts.next().is_none()
                && !frac_part.is_empty()
                && frac_part.bytes().all(|b| b.is_ascii_digit())
        }
    };
    valid_syntax
        && trimmed
            .parse::<f64>()
            .is_ok_and(|v| v.is_finite() && v.abs() <= 10.0)
}

fn is_token_start_boundary(text: &str, open_idx: usize) -> bool {
    match text[..open_idx].trim_end().chars().next_back() {
        None => true,
        Some(',' | '\n' | '\r') => true,
        Some(_) => false,
    }
}

fn is_token_end_boundary(text: &str, after_close_idx: usize) -> bool {
    match text[after_close_idx..].trim_start().chars().next() {
        None => true,
        Some(',' | '\n' | '\r') => true,
        Some(_) => false,
    }
}

fn has_top_level_comma(text: &str) -> bool {
    let mut depth: i32 = 0;
    let mut prev_backslash = false;
    for ch in text.chars() {
        if prev_backslash {
            prev_backslash = false;
            continue;
        }
        match ch {
            '\\' => prev_backslash = true,
            '(' => depth += 1,
            ')' => depth = (depth - 1).max(0),
            ',' if depth == 0 => return true,
            _ => {}
        }
    }
    false
}

fn find_matching_unescaped_paren(text: &str, open_idx: usize) -> Option<usize> {
    let mut depth: usize = 0;
    let mut prev_backslash = false;
    for (offset, ch) in text[open_idx..].char_indices() {
        if prev_backslash {
            prev_backslash = false;
            continue;
        }
        match ch {
            '\\' => prev_backslash = true,
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(open_idx + offset);
                }
            }
            _ => {}
        }
    }
    None
}

fn escape_all_unescaped_parens(text: &str, out: &mut String) {
    let mut prev_backslash = false;
    for ch in text.chars() {
        if (ch == '(' || ch == ')') && !prev_backslash {
            out.push('\\');
            out.push(ch);
            prev_backslash = false;
        } else {
            out.push(ch);
            prev_backslash = ch == '\\';
        }
    }
}

/// Escape unescaped `(` and `)` so ComfyUI treats Danbooru qualifiers verbatim instead of weights,
/// while preserving valid ComfyUI attention weight wrappers such as `(from above:1.5)`.
pub fn escape_prompt(text: &str) -> String {
    let trimmed = text.trim();
    let mut out = String::with_capacity(trimmed.len() + 8);
    let mut cursor = 0usize;

    while cursor < trimmed.len() {
        let ch = trimmed[cursor..]
            .chars()
            .next()
            .expect("valid char boundary");
        let next = cursor + ch.len_utf8();

        if ch == '\\' && next < trimmed.len() {
            let escaped_ch = trimmed[next..].chars().next().expect("valid char boundary");
            out.push('\\');
            out.push(escaped_ch);
            cursor = next + escaped_ch.len_utf8();
            continue;
        }

        if ch == '(' {
            if is_token_start_boundary(trimmed, cursor) {
                if let Some(close_idx) = find_matching_unescaped_paren(trimmed, cursor) {
                    if is_token_end_boundary(trimmed, close_idx + 1) {
                        let inner = &trimmed[next..close_idx];
                        if let Some((tag_part, weight_part)) = inner.rsplit_once(':') {
                            if !tag_part.trim().is_empty()
                                && !has_top_level_comma(tag_part)
                                && is_valid_comfy_weight_number(weight_part)
                            {
                                out.push('(');
                                escape_all_unescaped_parens(tag_part, &mut out);
                                out.push(':');
                                out.push_str(weight_part);
                                out.push(')');
                                cursor = close_idx + 1;
                                continue;
                            }
                        }
                    }
                }
            }
            out.push_str(r"\(");
            cursor = next;
            continue;
        }

        if ch == ')' {
            out.push_str(r"\)");
            cursor = next;
            continue;
        }

        out.push(ch);
        cursor = next;
    }

    out
}

/// Expand `{datetime}`, `{date}`, `{time}` and strip traversal segments (`.`, `..`).
pub fn sanitize_subfolder(subfolder: &str, now: Option<DateTime<Local>>) -> String {
    let dt = now.unwrap_or_else(Local::now);
    let raw = subfolder
        .trim()
        .replace("{datetime}", &dt.format("%Y-%m-%d_%H%M%S").to_string())
        .replace("{date}", &dt.format("%Y-%m-%d").to_string())
        .replace("{time}", &dt.format("%H%M%S").to_string());
    raw.replace('\\', "/")
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
        .collect::<Vec<_>>()
        .join("/")
}

/// Load a ComfyUI workflow template from a `.png` (scanning all chunks up to `IEND`, past `IDAT`)
/// or an API `.json` file.
pub fn load_template_workflow(path: &Path) -> Result<WorkflowTemplate, EngineError> {
    if !path.exists() {
        return Err(EngineError::InvalidInput(format!(
            "Template file not found: {}",
            path.display()
        )));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();

    match ext.as_str() {
        "png" => {
            let chunks = DefaultMetadataSource::default()
                .read_text_chunks(path)
                .map_err(EngineError::Metadata)?;
            let mut prompt_map: Option<Map<String, Value>> = None;
            let mut ui_val: Option<Value> = None;

            for (key, val) in chunks {
                if key == "prompt" && prompt_map.is_none() {
                    let sanitized = sanitize_comfy_json(&val);
                    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&sanitized) {
                        prompt_map = Some(obj);
                    }
                } else if key == "workflow" && ui_val.is_none() {
                    let sanitized = sanitize_comfy_json(&val);
                    if let Ok(parsed) = serde_json::from_str::<Value>(&sanitized) {
                        ui_val = Some(parsed);
                    }
                }
            }

            let api = prompt_map.ok_or_else(|| {
                EngineError::Metadata(format!(
                    "PNG template does not contain a ComfyUI API 'prompt' chunk: {}",
                    path.display()
                ))
            })?;
            Ok(WorkflowTemplate { api, ui: ui_val })
        }
        "json" => {
            let raw = std::fs::read_to_string(path)?;
            let sanitized = sanitize_comfy_json(&raw);
            let parsed: Value = serde_json::from_str(&sanitized)?;
            let obj = parsed.as_object().ok_or_else(|| {
                EngineError::InvalidInput(
                    "JSON template must be a ComfyUI API object keyed by node ID".into(),
                )
            })?;
            if obj.is_empty()
                || !obj
                    .values()
                    .all(|v| v.as_object().is_some_and(|m| m.contains_key("class_type")))
            {
                return Err(EngineError::InvalidInput(
                    "JSON template is not in ComfyUI API format (missing class_type)".into(),
                ));
            }
            Ok(WorkflowTemplate {
                api: obj.clone(),
                ui: None,
            })
        }
        _ => Err(EngineError::InvalidInput(format!(
            "Unsupported template format (expected .png or .json): {}",
            path.display()
        ))),
    }
}

/// Load a user-chosen template path or fall back to `template_api.json` / `template_ui.json`
/// in `default_dir` (or [`default_template_dir`]).
pub fn load_template_or_default(
    template_path: Option<&Path>,
    default_dir: Option<&Path>,
) -> Result<WorkflowTemplate, EngineError> {
    if let Some(p) = template_path.filter(|p| !p.as_os_str().is_empty()) {
        return load_template_workflow(p);
    }

    let dir = default_dir
        .map(PathBuf::from)
        .unwrap_or_else(default_template_dir);
    let api_path = dir.join("template_api.json");
    if !api_path.exists() {
        return Err(EngineError::InvalidInput(format!(
            "Default workflow template not found: {}",
            api_path.display()
        )));
    }
    let api_raw = std::fs::read_to_string(&api_path)?;
    let api_val: Value = serde_json::from_str(&sanitize_comfy_json(&api_raw))?;
    let api = api_val.as_object().cloned().ok_or_else(|| {
        EngineError::InvalidInput("Default template_api.json is not a JSON object".into())
    })?;

    let ui_path = dir.join("template_ui.json");
    let ui = if ui_path.exists() {
        let ui_raw = std::fs::read_to_string(&ui_path)?;
        Some(serde_json::from_str(&sanitize_comfy_json(&ui_raw))?)
    } else {
        None
    };

    Ok(WorkflowTemplate { api, ui })
}

/// True when `value` is a ComfyUI link tuple `[node_id_str, slot_idx]`.
pub fn is_comfy_link(value: &Value) -> bool {
    matches!(value, Value::Array(arr) if arr.len() == 2 && arr[0].is_string())
}

fn value_id_to_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn ui_input_name(ui: &Value, node_id: &str, slot: usize) -> Result<String, EngineError> {
    let nodes = ui
        .get("nodes")
        .and_then(|v| v.as_array())
        .ok_or_else(|| EngineError::InvalidInput("UI workflow missing nodes array".into()))?;
    let node = nodes
        .iter()
        .find(|n| n.get("id").and_then(value_id_to_string).as_deref() == Some(node_id))
        .ok_or_else(|| {
            EngineError::InvalidInput(format!("UI workflow node {node_id} not found"))
        })?;
    let name = node
        .get("inputs")
        .and_then(|i| i.as_array())
        .and_then(|arr| arr.get(slot))
        .and_then(|inp| inp.get("name"))
        .and_then(|n| n.as_str())
        .ok_or_else(|| {
            EngineError::InvalidInput(format!(
                "UI workflow node {node_id} missing input slot {slot}"
            ))
        })?;
    Ok(name.to_string())
}

fn ensure_inputs_obj(node: &mut Value) -> &mut Map<String, Value> {
    let obj = node.as_object_mut().expect("node must be JSON object");
    if !obj.get("inputs").is_some_and(|v| v.is_object()) {
        obj.insert("inputs".to_string(), Value::Object(Map::new()));
    }
    obj.get_mut("inputs")
        .and_then(|v| v.as_object_mut())
        .expect("inputs must be object")
}

fn restore_main(graph: &mut Map<String, Value>, ui: &Value) -> Result<String, EngineError> {
    let nodes = ui
        .get("nodes")
        .and_then(|v| v.as_array())
        .ok_or_else(|| EngineError::InvalidInput("UI workflow missing nodes array".into()))?;
    let main_node = nodes
        .iter()
        .find(|n| {
            n.get("title")
                .and_then(|t| t.as_str())
                .map(|t| t.trim().eq_ignore_ascii_case(MAIN_NODE_TITLE))
                .unwrap_or(false)
        })
        .ok_or_else(|| {
            EngineError::InvalidInput("Workflow does not contain a 'main prompt' node".into())
        })?;

    let key = main_node
        .get("id")
        .and_then(value_id_to_string)
        .ok_or_else(|| EngineError::InvalidInput("'main prompt' UI node missing id".into()))?;
    if graph.contains_key(&key) {
        return Ok(key);
    }

    let node_type = main_node.get("type").and_then(|t| t.as_str()).unwrap_or("");
    if node_type != "ImpactWildcardProcessor" {
        return Err(EngineError::InvalidInput(format!(
            "Unsupported 'main prompt' node type: {node_type}"
        )));
    }

    graph.insert(
        key.clone(),
        json!({
            "class_type": node_type,
            "inputs": {
                "wildcard_text": "",
                "populated_text": "",
                "mode": "fixed",
                "seed": 0,
                "Select to add Wildcard": "Select the Wildcard to add to the text"
            }
        }),
    );

    if let Some(links) = ui.get("links").and_then(|l| l.as_array()) {
        for link in links {
            let Some(arr) = link.as_array() else {
                continue;
            };
            if arr.len() < 5 {
                continue;
            }
            let Some(src) = value_id_to_string(&arr[1]) else {
                continue;
            };
            let Some(src_slot) = arr[2].as_u64() else {
                continue;
            };
            let Some(dst) = value_id_to_string(&arr[3]) else {
                continue;
            };
            let Some(dst_slot) = arr[4].as_u64().map(|v| v as usize) else {
                continue;
            };

            if dst == key {
                let input_name = ui_input_name(ui, &dst, dst_slot)?;
                if let Some(main_entry) = graph.get_mut(&key) {
                    ensure_inputs_obj(main_entry).insert(input_name, json!([src, src_slot]));
                }
            } else if src == key && graph.contains_key(&dst) {
                let input_name = ui_input_name(ui, &dst, dst_slot)?;
                if let Some(dst_entry) = graph.get_mut(&dst) {
                    ensure_inputs_obj(dst_entry).insert(input_name, json!([key, src_slot]));
                }
            }
        }
    }

    Ok(key)
}

fn inject_prompt(
    graph: &mut Map<String, Value>,
    ui: Option<&Value>,
    escaped_text: &str,
) -> Result<String, EngineError> {
    let has_ui_main = ui
        .and_then(|u| u.get("nodes"))
        .and_then(|n| n.as_array())
        .is_some_and(|nodes| {
            nodes.iter().any(|n| {
                n.get("title")
                    .and_then(|t| t.as_str())
                    .map(|t| t.trim().eq_ignore_ascii_case(MAIN_NODE_TITLE))
                    .unwrap_or(false)
            })
        });

    if has_ui_main {
        let ui_val = ui.expect("has_ui_main checked");
        let main_id = restore_main(graph, ui_val)?;
        if let Some(node) = graph.get_mut(&main_id) {
            let ins = ensure_inputs_obj(node);
            ins.insert(
                "wildcard_text".into(),
                Value::String(escaped_text.to_string()),
            );
            ins.insert(
                "populated_text".into(),
                Value::String(escaped_text.to_string()),
            );
            ins.insert("mode".into(), Value::String("fixed".to_string()));
        }
        return Ok(main_id);
    }

    let wildcard_id = graph
        .iter()
        .find(|(_, node)| {
            node.get("class_type").and_then(|c| c.as_str()) == Some("ImpactWildcardProcessor")
        })
        .map(|(k, _)| k.clone());
    if let Some(k) = wildcard_id {
        if let Some(node) = graph.get_mut(&k) {
            let ins = ensure_inputs_obj(node);
            ins.insert(
                "wildcard_text".into(),
                Value::String(escaped_text.to_string()),
            );
            ins.insert(
                "populated_text".into(),
                Value::String(escaped_text.to_string()),
            );
            ins.insert("mode".into(), Value::String("fixed".to_string()));
        }
        return Ok(k);
    }

    let pos_targets: Vec<String> = graph
        .values()
        .filter_map(|node| node.get("inputs")?.as_object())
        .filter_map(|ins| ins.get("positive"))
        .filter(|v| is_comfy_link(v))
        .filter_map(|v| v.as_array()?.first()?.as_str().map(String::from))
        .collect();

    for target in pos_targets {
        if let Some(node) = graph.get_mut(&target) {
            if let Some(ins) = node.get_mut("inputs").and_then(|i| i.as_object_mut()) {
                if ins.get("text").is_some_and(|t| t.is_string()) {
                    ins.insert("text".into(), Value::String(escaped_text.to_string()));
                    return Ok(target);
                }
            }
        }
    }

    Err(EngineError::InvalidInput(
        "Workflow has neither a 'main prompt' node nor a positive CLIPTextEncode node".into(),
    ))
}

fn scalar_to_string(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(if *b { "True".into() } else { "False".into() }),
        Value::Number(n) => Some(n.to_string()),
        Value::Array(_) | Value::Object(_) => Some(v.to_string()),
    }
}

/// Construct an executable ComfyUI API graph for `prompt_text` without mutating `template`.
pub fn build_prompt_graph(
    template: &WorkflowTemplate,
    prompt_text: &str,
    seed: u64,
    subfolder: &str,
    filename: &str,
    width: Option<u32>,
    height: Option<u32>,
) -> Result<Map<String, Value>, EngineError> {
    let mut graph = template.api.clone();

    // 1. Remove `TextQueueLine*` nodes and unlink their consumers.
    let queue_keys: Vec<String> = graph
        .iter()
        .filter(|(_, n)| {
            n.get("class_type")
                .and_then(|c| c.as_str())
                .is_some_and(|c| c.starts_with("TextQueueLine"))
        })
        .map(|(k, _)| k.clone())
        .collect();
    for k in queue_keys {
        for node in graph.values_mut() {
            if let Some(ins) = node.get_mut("inputs").and_then(|i| i.as_object_mut()) {
                ins.retain(|_, v| !(is_comfy_link(v) && v[0].as_str() == Some(k.as_str())));
            }
        }
        graph.remove(&k);
    }

    // 2. Bypass `RuleBasedPromptModifier` by rewiring consumers to `original_prompt`.
    let rule_keys: Vec<String> = graph
        .iter()
        .filter(|(_, n)| {
            n.get("class_type").and_then(|c| c.as_str()) == Some("RuleBasedPromptModifier")
        })
        .map(|(k, _)| k.clone())
        .collect();
    for k in rule_keys {
        let passed = graph
            .get(&k)
            .and_then(|n| n.get("inputs"))
            .and_then(|i| i.get("original_prompt"))
            .filter(|v| !v.is_null())
            .cloned()
            .ok_or_else(|| {
                EngineError::InvalidInput(
                    "RuleBasedPromptModifier cannot be bypassed: missing original_prompt".into(),
                )
            })?;
        for node in graph.values_mut() {
            if let Some(ins) = node.get_mut("inputs").and_then(|i| i.as_object_mut()) {
                for (_, val) in ins.iter_mut() {
                    if is_comfy_link(val) && val[0].as_str() == Some(k.as_str()) {
                        *val = passed.clone();
                    }
                }
            }
        }
        graph.remove(&k);
    }

    // 3. Inject escaped prompt (restoring bypassed `main prompt` if present in `template.ui`).
    let escaped = escape_prompt(prompt_text);
    inject_prompt(&mut graph, template.ui.as_ref(), &escaped)?;

    // 4. Inline `WidgetToString` references from target node widgets.
    let w2s_keys: Vec<String> = graph
        .iter()
        .filter(|(_, n)| n.get("class_type").and_then(|c| c.as_str()) == Some("WidgetToString"))
        .map(|(k, _)| k.clone())
        .collect();
    for k in w2s_keys {
        let resolved = {
            let Some(ins) = graph.get(&k).and_then(|n| n.get("inputs")) else {
                continue;
            };
            let Some(target_id) = ins.get("id").and_then(value_id_to_string) else {
                continue;
            };
            let Some(widget_name) = ins.get("widget_name").and_then(|w| w.as_str()) else {
                continue;
            };
            let Some(raw_val) = graph
                .get(&target_id)
                .and_then(|n| n.get("inputs"))
                .and_then(|i| i.get(widget_name))
            else {
                continue;
            };
            if is_comfy_link(raw_val) {
                None
            } else {
                scalar_to_string(raw_val)
            }
        };
        let Some(str_val) = resolved else {
            continue;
        };
        for node in graph.values_mut() {
            if let Some(ins) = node.get_mut("inputs").and_then(|i| i.as_object_mut()) {
                for (_, val) in ins.iter_mut() {
                    if is_comfy_link(val) && val[0].as_str() == Some(k.as_str()) {
                        *val = Value::String(str_val.clone());
                    }
                }
            }
        }
        graph.remove(&k);
    }

    // 5. Update latent size, seeds, and Image Saver / SaveImage nodes.
    let (set_w, set_h) = match (width.filter(|&w| w > 0), height.filter(|&h| h > 0)) {
        (Some(w), Some(h)) => (Some(w), Some(h)),
        _ => (None, None),
    };
    let clean_sub = sanitize_subfolder(subfolder, None);
    let mut savers = 0usize;

    for node in graph.values_mut() {
        let kind = node
            .get("class_type")
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_string();
        let ins = ensure_inputs_obj(node);

        if let (Some(w), Some(h)) = (set_w, set_h) {
            if kind == "EmptyLatentImage" || kind == "EmptySD3LatentImage" {
                ins.insert("width".into(), json!(w));
                ins.insert("height".into(), json!(h));
            } else if kind == "Image Saver Metadata" {
                if !ins.get("width").is_some_and(is_comfy_link) {
                    ins.insert("width".into(), json!(w));
                }
                if !ins.get("height").is_some_and(is_comfy_link) {
                    ins.insert("height".into(), json!(h));
                }
            }
        }

        if kind != "ImpactWildcardProcessor"
            && ins.get("seed").is_some_and(|v| v.is_i64() || v.is_u64())
        {
            ins.insert("seed".into(), json!(seed));
        }
        if kind == "Image Saver Metadata"
            && ins
                .get("seed_value")
                .is_some_and(|v| v.is_i64() || v.is_u64())
        {
            ins.insert("seed_value".into(), json!(seed));
        }

        if kind == "Image Saver Simple" || kind == "Image Saver" {
            ins.insert("filename".into(), json!(filename));
            ins.insert("path".into(), json!(clean_sub));
            ins.insert("show_preview".into(), json!(true));
            savers += 1;
        } else if kind == "SaveImage" {
            let prefix = if clean_sub.is_empty() {
                filename.to_string()
            } else {
                format!("{clean_sub}/{filename}")
            };
            ins.insert("filename_prefix".into(), json!(prefix));
            savers += 1;
        }
    }

    if savers == 0 {
        return Err(EngineError::InvalidInput(
            "Workflow does not contain a SaveImage or Image Saver node".into(),
        ));
    }

    // 6. Strip preview-only nodes.
    graph.retain(|_, node| {
        !matches!(
            node.get("class_type").and_then(|c| c.as_str()),
            Some("PreviewImage" | "PreviewAny")
        )
    });

    Ok(graph)
}

fn build_http_client(timeout: Duration) -> Result<reqwest::Client, EngineError> {
    reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|e| EngineError::Http(format!("Failed to construct HTTP client: {e}")))
}

/// Query ComfyUI `/system_stats` and `/queue` and report reachability, queue depth, and default template readiness.
pub async fn comfy_status(
    url: &str,
    default_template: Option<&Path>,
) -> Result<ComfyStatus, EngineError> {
    let base = clean_url(url);
    let template_ready = is_default_template_ready(default_template);
    let client = build_http_client(Duration::from_secs(3))?;

    // Check `/system_stats` first (tolerating 404 on minimal servers, but failing on transport/5xx errors).
    match client.get(format!("{base}/system_stats")).send().await {
        Ok(resp) => {
            let st = resp.status();
            if !st.is_success() && st != reqwest::StatusCode::NOT_FOUND {
                return Ok(ComfyStatus {
                    reachable: false,
                    url: base,
                    running: 0,
                    pending: 0,
                    default_template_ready: template_ready,
                    error: Some(format!("/system_stats returned HTTP {st}")),
                });
            }
        }
        Err(e) => {
            return Ok(ComfyStatus {
                reachable: false,
                url: base,
                running: 0,
                pending: 0,
                default_template_ready: template_ready,
                error: Some(e.to_string()),
            });
        }
    }

    match client.get(format!("{base}/queue")).send().await {
        Ok(resp) => {
            let st = resp.status();
            if !st.is_success() {
                return Ok(ComfyStatus {
                    reachable: false,
                    url: base,
                    running: 0,
                    pending: 0,
                    default_template_ready: template_ready,
                    error: Some(format!("/queue returned HTTP {st}")),
                });
            }
            match resp.json::<Value>().await {
                Ok(q) => {
                    let running = q
                        .get("queue_running")
                        .and_then(|v| v.as_array())
                        .map_or(0, Vec::len);
                    let pending = q
                        .get("queue_pending")
                        .and_then(|v| v.as_array())
                        .map_or(0, Vec::len);
                    Ok(ComfyStatus {
                        reachable: true,
                        url: base,
                        running,
                        pending,
                        default_template_ready: template_ready,
                        error: None,
                    })
                }
                Err(e) => Ok(ComfyStatus {
                    reachable: false,
                    url: base,
                    running: 0,
                    pending: 0,
                    default_template_ready: template_ready,
                    error: Some(format!("Invalid /queue JSON: {e}")),
                }),
            }
        }
        Err(e) => Ok(ComfyStatus {
            reachable: false,
            url: base,
            running: 0,
            pending: 0,
            default_template_ready: template_ready,
            error: Some(e.to_string()),
        }),
    }
}

/// Ask ComfyUI to unload models and free VRAM (`POST /free`).
pub async fn free_vram(url: &str) -> Result<(), EngineError> {
    let base = clean_url(url);
    let client = build_http_client(Duration::from_secs(10))?;
    let resp = client
        .post(format!("{base}/free"))
        .json(&json!({ "unload_models": true, "free_memory": true }))
        .send()
        .await
        .map_err(|e| EngineError::Http(format!("POST {base}/free failed: {e}")))?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(EngineError::Http(format!(
            "POST {base}/free returned HTTP {status}: {body}"
        )));
    }
    Ok(())
}

/// Queue each non-empty prompt into ComfyUI via `POST /prompt`.
pub async fn comfy_send(
    prompts: &[String],
    opts: &ComfySendOptions,
    progress: &dyn ProgressSink,
    cancel: &CancellationToken,
) -> Result<ComfySendResult, EngineError> {
    let cleaned: Vec<&str> = prompts
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if cleaned.is_empty() {
        return Err(EngineError::InvalidInput(
            "No prompts to send to ComfyUI".into(),
        ));
    }

    let base = clean_url(opts.url.as_deref().unwrap_or(""));
    let st = comfy_status(&base, opts.template.as_deref()).await?;
    if !st.reachable {
        return Err(EngineError::Http(format!(
            "ComfyUI unreachable at {base}: {}",
            st.error.unwrap_or_else(|| "connection failed".into())
        )));
    }

    let template = load_template_or_default(opts.template.as_deref(), None)?;
    let now = Local::now();
    let sub_raw = opts.subfolder.as_deref().unwrap_or(DEFAULT_SUBFOLDER);
    let clean_sub = sanitize_subfolder(sub_raw, Some(now));
    let stamp = format!("v3_{}", now.format("%Y%m%d_%H%M%S"));

    let mut rng: StdRng = match opts.seed_base {
        Some(seed) => StdRng::seed_from_u64(seed),
        None => StdRng::from_entropy(),
    };

    let client = build_http_client(Duration::from_secs(30))?;
    let total = cleaned.len();
    let mut prompt_ids = Vec::with_capacity(total);
    let mut errors = Vec::new();

    for (idx, text) in cleaned.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(EngineError::InvalidInput("ComfyUI send cancelled".into()));
        }
        let seed: u64 = rng.gen_range(1..(1u64 << 48));
        let fname = format!("{stamp}_{:05}", idx + 1);
        let (prompt_w, prompt_h) = match (opts.width, opts.height) {
            (Some(w), Some(h)) => (Some(w), Some(h)),
            _ if !opts.random_sizes.is_empty() => {
                let pick_ix = rng.gen_range(0..opts.random_sizes.len());
                let (w, h) = opts.random_sizes[pick_ix];
                (Some(w), Some(h))
            }
            _ => (opts.width, opts.height),
        };
        let graph = build_prompt_graph(
            &template, text, seed, &clean_sub, &fname, prompt_w, prompt_h,
        )?;

        let req_fut = client
            .post(format!("{base}/prompt"))
            .json(&json!({ "prompt": graph, "client_id": CLIENT_ID }))
            .send();

        let resp_res = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(EngineError::InvalidInput("ComfyUI send cancelled".into()));
            }
            res = req_fut => res,
        };

        match resp_res {
            Ok(resp) => {
                let status = resp.status();
                let body_text = resp.text().await.unwrap_or_default();
                if !status.is_success() {
                    errors.push(format!("#{}: HTTP {status} {body_text}", idx + 1));
                } else {
                    match serde_json::from_str::<Value>(&body_text) {
                        Ok(val) => {
                            let has_node_errors = val
                                .get("node_errors")
                                .and_then(|v| v.as_object())
                                .is_some_and(|m| !m.is_empty());
                            if has_node_errors {
                                let ne = val.get("node_errors").unwrap();
                                errors.push(format!("#{}: {ne}", idx + 1));
                            } else if let Some(pid) = val.get("prompt_id").and_then(|v| v.as_str())
                            {
                                prompt_ids.push(pid.to_string());
                            } else {
                                errors.push(format!("#{}: prompt_id missing in response", idx + 1));
                            }
                        }
                        Err(e) => {
                            errors.push(format!("#{}: invalid JSON response: {e}", idx + 1));
                        }
                    }
                }
            }
            Err(e) => {
                errors.push(format!("#{}: {e}", idx + 1));
            }
        }

        let pct = (idx + 1) as f64 * 100.0 / total as f64;
        progress.emit_progress(
            "v3-comfy-progress",
            pct,
            &format!("Queued {}/{total}", idx + 1),
        );
    }

    let queued = prompt_ids.len();
    let failed = errors.len();
    errors.truncate(10);

    Ok(ComfySendResult {
        queued,
        failed,
        total,
        subfolder: clean_sub,
        url: base,
        prompt_ids,
        errors,
    })
}

fn collect_waiting_ids(queue_json: &Value) -> HashSet<String> {
    let mut waiting = HashSet::new();
    for key in ["queue_running", "queue_pending"] {
        if let Some(entries) = queue_json.get(key).and_then(|v| v.as_array()) {
            for entry in entries {
                if let Some(id) = entry
                    .as_array()
                    .and_then(|a| a.get(1))
                    .and_then(|v| v.as_str())
                {
                    waiting.insert(id.to_string());
                }
            }
        }
    }
    waiting
}

fn parse_history_entry(entry: &Value) -> Option<ComfyPromptState> {
    let status = entry.get("status")?;
    if status.get("status_str").and_then(|s| s.as_str()) == Some("error") {
        let msg = status
            .get("messages")
            .and_then(|m| m.as_array())
            .and_then(|arr| arr.last())
            .map(|v| v.to_string());
        return Some(ComfyPromptState::Failed { message: msg });
    }
    if status.get("completed").and_then(|c| c.as_bool()) == Some(true) {
        let mut outputs = Vec::new();
        if let Some(out_map) = entry.get("outputs").and_then(|o| o.as_object()) {
            for node_out in out_map.values() {
                if let Some(images) = node_out.get("images").and_then(|i| i.as_array()) {
                    for img in images {
                        if img.get("type").and_then(|t| t.as_str()) == Some("output") {
                            if let Some(filename) = img.get("filename").and_then(|f| f.as_str()) {
                                let subfolder = img
                                    .get("subfolder")
                                    .and_then(|s| s.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                outputs.push(ComfyOutputImage {
                                    subfolder,
                                    filename: filename.to_string(),
                                });
                            }
                        }
                    }
                }
            }
        }
        return Some(ComfyPromptState::Done { outputs });
    }
    None
}

/// Poll `/queue` and `/history/{prompt_id}` until all `prompt_ids` reach a terminal state
/// (`Done`, `Failed`, or `Lost`), `timeout` elapses, or `cancel` is triggered.
pub async fn poll_history_until_done(
    url: &str,
    prompt_ids: &[String],
    poll_interval: Duration,
    timeout: Duration,
    progress: &dyn ProgressSink,
    cancel: &CancellationToken,
) -> Result<Vec<ComfyHistoryOutcome>, EngineError> {
    if prompt_ids.is_empty() {
        return Ok(Vec::new());
    }
    let base = clean_url(url);
    let client = build_http_client(Duration::from_secs(10))?;
    let started = Instant::now();
    let total = prompt_ids.len();
    let mut states: HashMap<String, ComfyPromptState> = HashMap::new();

    loop {
        if cancel.is_cancelled() {
            return Err(EngineError::InvalidInput(
                "History polling cancelled".into(),
            ));
        }

        let q_resp = client
            .get(format!("{base}/queue"))
            .send()
            .await
            .map_err(|e| EngineError::Http(format!("GET {base}/queue failed: {e}")))?;
        if !q_resp.status().is_success() {
            return Err(EngineError::Http(format!(
                "GET {base}/queue returned HTTP {}",
                q_resp.status()
            )));
        }
        let q_json: Value = q_resp
            .json()
            .await
            .map_err(|e| EngineError::Http(format!("Invalid /queue JSON: {e}")))?;
        let waiting = collect_waiting_ids(&q_json);

        let mut terminal_count = 0usize;
        for pid in prompt_ids {
            if matches!(
                states.get(pid),
                Some(
                    ComfyPromptState::Done { .. }
                        | ComfyPromptState::Failed { .. }
                        | ComfyPromptState::Lost
                )
            ) {
                terminal_count += 1;
                continue;
            }

            let h_resp = client
                .get(format!("{base}/history/{pid}"))
                .send()
                .await
                .map_err(|e| EngineError::Http(format!("GET {base}/history/{pid} failed: {e}")))?;
            if !h_resp.status().is_success() {
                return Err(EngineError::Http(format!(
                    "GET {base}/history/{pid} returned HTTP {}",
                    h_resp.status()
                )));
            }
            let h_json: Value = h_resp
                .json()
                .await
                .map_err(|e| EngineError::Http(format!("Invalid /history JSON: {e}")))?;

            let next_state = if let Some(entry) = h_json.get(pid).filter(|v| !v.is_null()) {
                parse_history_entry(entry).unwrap_or(ComfyPromptState::Waiting)
            } else if waiting.contains(pid) {
                ComfyPromptState::Waiting
            } else {
                ComfyPromptState::Lost
            };

            if !matches!(next_state, ComfyPromptState::Waiting) {
                terminal_count += 1;
            }
            states.insert(pid.clone(), next_state);
        }

        progress.emit_progress(
            "v3-comfy-history",
            (terminal_count as f64 / total as f64) * 100.0,
            &format!("Completed {terminal_count}/{total}"),
        );

        if terminal_count == total {
            break;
        }
        if started.elapsed() >= timeout {
            return Err(EngineError::Http(format!(
                "Timed out waiting for {} ComfyUI prompt(s)",
                total - terminal_count
            )));
        }

        tokio::select! {
            _ = cancel.cancelled() => {
                return Err(EngineError::InvalidInput("History polling cancelled".into()));
            }
            _ = tokio::time::sleep(poll_interval) => {}
        }
    }

    Ok(prompt_ids
        .iter()
        .map(|pid| ComfyHistoryOutcome {
            prompt_id: pid.clone(),
            state: states.remove(pid).unwrap_or(ComfyPromptState::Lost),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::{FnProgress, NoopProgress};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[derive(Clone)]
    struct MockRouteResponse {
        status: u16,
        body: String,
    }

    type MockHandler = Arc<dyn Fn(&str, &str, &str) -> MockRouteResponse + Send + Sync + 'static>;

    async fn spawn_mock_http_server(handler: MockHandler) -> (String, tokio::task::JoinHandle<()>) {
        let listener = crate::bind_test_loopback_listener();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end;
                    loop {
                        let Ok(n) = socket.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }
                    let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let mut lines = header_str.lines();
                    let req_line = lines.next().unwrap_or("");
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or("GET");
                    let path = parts.next().unwrap_or("/");
                    let content_len: usize = lines
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            if k.eq_ignore_ascii_case("content-length") {
                                v.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);

                    while buf.len() < header_end + content_len {
                        let Ok(n) = socket.read(&mut tmp).await else {
                            break;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = String::from_utf8_lossy(
                        &buf[header_end..buf.len().min(header_end + content_len)],
                    )
                    .to_string();
                    let resp = handler(method, path, &body);
                    let status_text = match resp.status {
                        200 => "OK",
                        400 => "Bad Request",
                        404 => "Not Found",
                        500 => "Internal Server Error",
                        _ => "Status",
                    };
                    let raw = format!(
                        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp.status,
                        status_text,
                        resp.body.len(),
                        resp.body
                    );
                    let _ = socket.write_all(raw.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), handle)
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&[0, 0, 0, 0]);
        out
    }

    #[test]
    fn escaping_and_subfolder_sanitization_match_python() {
        assert_eq!(
            escape_prompt("1girl, yuuka (blue archive), \\(already\\)"),
            "1girl, yuuka \\(blue archive\\), \\(already\\)"
        );
        assert_eq!(
            escape_prompt(
                "1girl, yuuka (blue archive), (from above:1.5), (from side:0.75), :d, (:d)"
            ),
            "1girl, yuuka \\(blue archive\\), (from above:1.5), (from side:0.75), :d, \\(:d\\)"
        );
        assert_eq!(
            escape_prompt("(yuuka (blue archive):1.25)"),
            "(yuuka \\(blue archive\\):1.25)"
        );
        assert_eq!(
            escape_prompt("(:1.5), (unclosed:1.5"),
            "\\(:1.5\\), \\(unclosed:1.5"
        );
        assert_eq!(
            escape_prompt("1girl, marsha (reverse:1999), (from above:1.5)"),
            "1girl, marsha \\(reverse:1999\\), (from above:1.5)"
        );
        let fixed = chrono::TimeZone::with_ymd_and_hms(&Local, 2026, 11, 29, 14, 5, 9).unwrap();
        let sub = sanitize_subfolder("auto screening/../../v3auto/{date}/", Some(fixed));
        assert_eq!(sub, "auto screening/v3auto/2026-11-29");
        assert!(!sub.contains(".."));
    }

    #[test]
    fn load_template_workflow_reads_png_chunks_past_idat() {
        let dir = tempfile::tempdir().unwrap();
        let png_path = dir.path().join("trailing_template.png");
        let prompt_json = json!({
            "4": {"class_type": "CLIPTextEncode", "inputs": {"text": "", "clip": ["9", 0]}},
            "6": {"class_type": "KSampler", "inputs": {"positive": ["4", 0], "seed": 1}},
            "7": {"class_type": "SaveImage", "inputs": {"filename_prefix": "init"}}
        })
        .to_string();
        let workflow_json = json!({
            "nodes": [{"id": 10, "title": "main prompt", "type": "ImpactWildcardProcessor", "inputs": [{"name": "text"}]}],
            "links": []
        })
        .to_string();

        let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
        png.extend(png_chunk(b"IHDR", &[0; 13]));
        png.extend(png_chunk(b"IDAT", &[9u8; 128]));
        let mut p_chunk = b"prompt\0".to_vec();
        p_chunk.extend_from_slice(prompt_json.as_bytes());
        png.extend(png_chunk(b"tEXt", &p_chunk));
        let mut w_chunk = b"workflow\0".to_vec();
        w_chunk.extend_from_slice(workflow_json.as_bytes());
        png.extend(png_chunk(b"tEXt", &w_chunk));
        png.extend(png_chunk(b"IEND", &[]));
        std::fs::write(&png_path, png).unwrap();

        let tpl = load_template_workflow(&png_path).unwrap();
        assert!(tpl.api.contains_key("4"));
        assert!(tpl.ui.is_some());
    }

    #[test]
    fn build_prompt_graph_applies_all_transforms() {
        let api: Map<String, Value> = serde_json::from_value(json!({
            "1": {"class_type": "TextQueueLine", "inputs": {"text": "old"}},
            "10": {"class_type": "DF_Text", "inputs": {"Text": "kept input"}},
            "2": {
                "class_type": "RuleBasedPromptModifier",
                "inputs": {"original_prompt": ["10", 0], "rules": "x", "trigger_prompt": ""}
            },
            "3": {"class_type": "CLIPTextEncode", "inputs": {"text": ["2", 0], "clip": ["9", 0]}},
            "4": {"class_type": "CLIPTextEncode", "inputs": {"text": "raw positive", "clip": ["9", 0]}},
            "5": {"class_type": "EmptySD3LatentImage", "inputs": {"width": 512, "height": 512, "batch_size": 1}},
            "6": {"class_type": "KSampler", "inputs": {"positive": ["4", 0], "seed": 1}},
            "7": {"class_type": "SaveImage", "inputs": {"filename_prefix": "old", "images": ["8", 0]}},
            "11": {"class_type": "WidgetToString", "inputs": {"id": 5, "widget_name": "width"}},
            "12": {"class_type": "Image Saver Metadata", "inputs": {"width": 512, "height": 512, "seed_value": 1, "note": ["11", 0]}},
            "13": {"class_type": "PreviewImage", "inputs": {"images": ["8", 0]}},
            "14": {"class_type": "PreviewAny", "inputs": {"source": ["10", 0]}}
        }))
        .unwrap();
        let tpl = WorkflowTemplate { api, ui: None };
        let g = build_prompt_graph(
            &tpl,
            "1girl, solo, marsha (reverse:1999), smile",
            123456,
            "v3auto/test",
            "img_001",
            Some(896),
            Some(1152),
        )
        .unwrap();

        assert!(!g.contains_key("1"));
        assert!(!g.contains_key("2"));
        assert!(!g.contains_key("11"));
        assert!(!g.contains_key("13"));
        assert!(!g.contains_key("14"));
        assert_eq!(g["3"]["inputs"]["text"], json!(["10", 0]));
        assert_eq!(
            g["4"]["inputs"]["text"],
            json!("1girl, solo, marsha \\(reverse:1999\\), smile")
        );
        assert_eq!(g["5"]["inputs"]["width"], json!(896));
        assert_eq!(g["5"]["inputs"]["height"], json!(1152));
        assert_eq!(g["6"]["inputs"]["seed"], json!(123456));
        assert_eq!(
            g["7"]["inputs"]["filename_prefix"],
            json!("v3auto/test/img_001")
        );
        assert_eq!(g["12"]["inputs"]["seed_value"], json!(123456));
        assert_eq!(g["12"]["inputs"]["note"], json!("512"));
    }

    #[test]
    fn build_prompt_graph_restores_bypassed_main_prompt_from_ui() {
        let api: Map<String, Value> = serde_json::from_value(json!({
            "20": {"class_type": "CLIPTextEncode", "inputs": {"text": ["99", 0]}},
            "30": {"class_type": "KSampler", "inputs": {"positive": ["20", 0], "seed": 7}},
            "40": {"class_type": "Image Saver", "inputs": {"filename": "old", "path": "old", "show_preview": false}}
        }))
        .unwrap();
        let ui = json!({
            "nodes": [
                {"id": 99, "title": "main prompt", "type": "ImpactWildcardProcessor", "inputs": [{"name": "extra"}]},
                {"id": 20, "title": "CLIP", "type": "CLIPTextEncode", "inputs": [{"name": "text"}]}
            ],
            "links": [
                [1, 99, 0, 20, 0, "STRING"]
            ]
        });
        let tpl = WorkflowTemplate { api, ui: Some(ui) };
        let g = build_prompt_graph(
            &tpl,
            "1girl, smile (cute)",
            42,
            "v3auto/d",
            "shot_1",
            None,
            None,
        )
        .unwrap();
        assert_eq!(g["99"]["class_type"], json!("ImpactWildcardProcessor"));
        assert_eq!(
            g["99"]["inputs"]["wildcard_text"],
            json!("1girl, smile \\(cute\\)")
        );
        assert_eq!(g["99"]["inputs"]["mode"], json!("fixed"));
        assert_eq!(g["20"]["inputs"]["text"], json!(["99", 0]));
        assert_eq!(g["40"]["inputs"]["filename"], json!("shot_1"));
        assert_eq!(g["40"]["inputs"]["path"], json!("v3auto/d"));
        assert_eq!(g["40"]["inputs"]["show_preview"], json!(true));
    }

    #[tokio::test]
    async fn mock_http_server_covers_status_free_send_node_errors_history_and_cancel() {
        let received = Arc::new(Mutex::new(Vec::<Value>::new()));
        let free_calls = Arc::new(Mutex::new(0usize));
        let history_polls = Arc::new(Mutex::new(0usize));

        let received_c = Arc::clone(&received);
        let free_c = Arc::clone(&free_calls);
        let hist_c = Arc::clone(&history_polls);

        let (url, server) = spawn_mock_http_server(Arc::new(move |method, path, body| {
            match (method, path) {
                ("GET", "/system_stats") => MockRouteResponse {
                    status: 200,
                    body: json!({"system": {"os": "windows"}}).to_string(),
                },
                ("GET", "/queue") => {
                    let polls = *hist_c.lock().unwrap();
                    let running = if polls == 0 {
                        json!([["0", "pid-1"]])
                    } else {
                        json!([])
                    };
                    MockRouteResponse {
                        status: 200,
                        body: json!({"queue_running": running, "queue_pending": [["x", "p0"]]}).to_string(),
                    }
                }
                ("POST", "/free") => {
                    let parsed: Value = serde_json::from_str(body).unwrap();
                    assert_eq!(parsed["unload_models"], json!(true));
                    assert_eq!(parsed["free_memory"], json!(true));
                    *free_c.lock().unwrap() += 1;
                    MockRouteResponse {
                        status: 200,
                        body: "{}".to_string(),
                    }
                }
                ("POST", "/prompt") => {
                    let parsed: Value = serde_json::from_str(body).unwrap();
                    let mut guard = received_c.lock().unwrap();
                    guard.push(parsed.clone());
                    let text = parsed["prompt"]["4"]["inputs"]["text"]
                        .as_str()
                        .unwrap_or("");
                    if text.contains("BAD_NODE") {
                        MockRouteResponse {
                            status: 200,
                            body: json!({"node_errors": {"4": {"errors": ["bad tag"]}}}).to_string(),
                        }
                    } else {
                        MockRouteResponse {
                            status: 200,
                            body: json!({"prompt_id": format!("pid-{}", guard.len()), "node_errors": {}}).to_string(),
                        }
                    }
                }
                ("GET", p) if p.starts_with("/history/") => {
                    let pid = p.trim_start_matches("/history/");
                    let mut polls = hist_c.lock().unwrap();
                    *polls += 1;
                    if *polls == 1 {
                        MockRouteResponse {
                            status: 200,
                            body: "{}".to_string(),
                        }
                    } else {
                        MockRouteResponse {
                            status: 200,
                            body: json!({
                                pid: {
                                    "status": {"completed": true, "status_str": "success"},
                                    "outputs": {
                                        "7": {
                                            "images": [{"filename": "out.png", "subfolder": "v3auto", "type": "output"}]
                                        }
                                    }
                                }
                            })
                            .to_string(),
                        }
                    }
                }
                _ => MockRouteResponse {
                    status: 404,
                    body: "{}".to_string(),
                },
            }
        }))
        .await;

        let dir = tempfile::tempdir().unwrap();
        let tpl_path = dir.path().join("tpl.json");
        std::fs::write(
            &tpl_path,
            json!({
                "4": {"class_type": "CLIPTextEncode", "inputs": {"text": ""}},
                "5": {"class_type": "EmptyLatentImage", "inputs": {"width": 896, "height": 1152}},
                "6": {"class_type": "KSampler", "inputs": {"positive": ["4", 0], "seed": 1}},
                "7": {"class_type": "SaveImage", "inputs": {"filename_prefix": "init"}}
            })
            .to_string(),
        )
        .unwrap();

        let status = comfy_status(&url, Some(&tpl_path)).await.unwrap();
        assert!(status.reachable);
        assert_eq!(status.pending, 1);
        assert!(status.default_template_ready);

        free_vram(&url).await.unwrap();
        assert_eq!(*free_calls.lock().unwrap(), 1);

        let seen_pct = Arc::new(Mutex::new(Vec::new()));
        let seen_pct_c = Arc::clone(&seen_pct);
        let progress = FnProgress::new(move |_: &str, pct: f64, _: &str| {
            seen_pct_c.lock().unwrap().push(pct);
        });
        let cancel = CancellationToken::new();
        let opts = ComfySendOptions {
            url: Some(url.clone()),
            template: Some(tpl_path.clone()),
            subfolder: Some("auto screening/v3auto/2026-11-29".into()),
            width: None,
            height: None,
            random_sizes: Vec::new(),
            seed_base: Some(77),
        };
        let res = comfy_send(
            &[
                "1girl, solo, smile".into(),
                "1girl, BAD_NODE".into(),
                "1girl, yuuka (blue archive)".into(),
            ],
            &opts,
            &progress,
            &cancel,
        )
        .await
        .unwrap();

        assert_eq!(res.queued, 2);
        assert_eq!(res.failed, 1);
        assert_eq!(res.total, 3);
        assert_eq!(res.prompt_ids, vec!["pid-1", "pid-3"]);
        assert!(res.errors[0].contains("bad tag"));
        assert_eq!(seen_pct.lock().unwrap().len(), 3);

        let outcomes = poll_history_until_done(
            &url,
            &["pid-1".into()],
            Duration::from_millis(10),
            Duration::from_secs(2),
            &NoopProgress,
            &cancel,
        )
        .await
        .unwrap();
        assert_eq!(outcomes.len(), 1);
        match &outcomes[0].state {
            ComfyPromptState::Done { outputs } => {
                assert_eq!(outputs.len(), 1);
                assert_eq!(outputs[0].filename, "out.png");
            }
            other => panic!("expected Done, got {other:?}"),
        }

        // Verify CancellationToken aborts immediately.
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let err = comfy_send(&["1girl, smile".into()], &opts, &NoopProgress, &cancelled)
            .await
            .unwrap_err();
        assert!(err.to_string().to_lowercase().contains("cancel"));

        server.abort();
    }

    #[tokio::test]
    async fn comfy_send_random_sizes_samples_per_prompt_from_pool() {
        let received_dims = Arc::new(Mutex::new(Vec::<(u32, u32)>::new()));
        let received_c = Arc::clone(&received_dims);

        let (url, server) =
            spawn_mock_http_server(Arc::new(move |method, path, body| match (method, path) {
                ("GET", "/system_stats") => MockRouteResponse {
                    status: 200,
                    body: json!({"system": {"os": "windows"}}).to_string(),
                },
                ("GET", "/queue") => MockRouteResponse {
                    status: 200,
                    body: json!({"queue_running": [], "queue_pending": []}).to_string(),
                },
                ("POST", "/prompt") => {
                    let parsed: Value = serde_json::from_str(body).unwrap();
                    let w = parsed["prompt"]["5"]["inputs"]["width"].as_u64().unwrap() as u32;
                    let h = parsed["prompt"]["5"]["inputs"]["height"].as_u64().unwrap() as u32;
                    let mut guard = received_c.lock().unwrap();
                    guard.push((w, h));
                    MockRouteResponse {
                        status: 200,
                        body:
                            json!({"prompt_id": format!("pid-{}", guard.len()), "node_errors": {}})
                                .to_string(),
                    }
                }
                _ => MockRouteResponse {
                    status: 404,
                    body: "{}".to_string(),
                },
            }))
            .await;

        let dir = tempfile::tempdir().unwrap();
        let tpl_path = dir.path().join("tpl.json");
        std::fs::write(
            &tpl_path,
            json!({
                "4": {"class_type": "CLIPTextEncode", "inputs": {"text": ""}},
                "5": {"class_type": "EmptyLatentImage", "inputs": {"width": 896, "height": 1152}},
                "6": {"class_type": "KSampler", "inputs": {"positive": ["4", 0], "seed": 1}},
                "7": {"class_type": "SaveImage", "inputs": {"filename_prefix": "init"}}
            })
            .to_string(),
        )
        .unwrap();

        let pool = vec![(896, 1152), (1152, 896), (832, 1216)];
        let prompts: Vec<String> = (0..12).map(|i| format!("1girl, solo, pose_{i}")).collect();
        let opts = ComfySendOptions {
            url: Some(url),
            template: Some(tpl_path),
            subfolder: Some("v3auto/rand_test".into()),
            width: None,
            height: None,
            random_sizes: pool.clone(),
            seed_base: Some(42),
        };

        let res = comfy_send(&prompts, &opts, &NoopProgress, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(res.queued, 12);
        assert_eq!(res.failed, 0);

        let dims = received_dims.lock().unwrap().clone();
        assert_eq!(dims.len(), 12);
        assert!(dims.iter().all(|d| pool.contains(d)));
        let unique: std::collections::HashSet<(u32, u32)> = dims.into_iter().collect();
        assert!(
            unique.len() >= 2,
            "expected at least 2 distinct sampled resolutions across 12 prompts, got {unique:?}"
        );

        server.abort();
    }
}
