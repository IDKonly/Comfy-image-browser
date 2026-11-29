//! Pure-Rust operations for the prompt recombiner (Tauri-free, ready for Tauri & GPUI callers).

use std::path::Path;

use serde::Serialize;

use super::benchmark;
use super::bindings::Bindings;
use super::conflicts::{self, Act, Evidence, Kind};
use super::decompose::{decompose_line, Decomposition, SourceCounts};
use super::export::{self, ExportOptions, ExportResult};
use super::lexicon::Component;
use super::swap::{self, RecombineOptions, RecombineRunResult};
use crate::tagdict::{self, normalize_tag};
use crate::traits::{is_text_input, sanitize_comfy_json, DefaultMetadataSource, MetadataSource};
use crate::workshop::utils::split_prompt_tags;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    /// Whether the recombiner may draw a replacement for this component.
    pub varies: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LexiconCatalog {
    pub components: Vec<ComponentInfo>,
    /// Whether a danbooru dictionary is installed.
    pub dict_installed: bool,
}

fn hint(component: Component) -> &'static str {
    match component {
        Component::Cast => "1girl, solo, 2girls — survives a character swap",
        Component::Character => "hair, eyes, body, species, name — the pinnable block",
        Component::Expression => "smile, blush, closed eyes, open mouth",
        Component::Pose => "standing, sitting, hand on hip, arms behind back",
        Component::Action => "holding a cup, eating, hugging",
        Component::Clothing => "garments — what the decolourer strips",
        Component::Accessory => "hats, glasses, jewelry — and most of the occluders",
        Component::Exposure => "nude, bare shoulders, open shirt, no panties",
        Component::Composition => "cowboy shot, from above, close-up",
        Component::Concept => "setting, background, lighting, weather",
        Component::Quality => "masterpiece, score tags, artists, LoRA syntax",
        Component::Unclassified => "held verbatim — never varied, never decoloured",
    }
}

fn varies(component: Component) -> bool {
    !matches!(component, Component::Quality | Component::Unclassified)
}

/// What the lexicon can classify, for the UI's component toggles.
pub fn recombine_lexicon_catalog(app_data_dir: &Path) -> LexiconCatalog {
    LexiconCatalog {
        components: Component::ORDER
            .iter()
            .map(|c| ComponentInfo {
                id: c.id(),
                label: c.label(),
                hint: hint(*c),
                varies: varies(*c),
            })
            .collect(),
        dict_installed: tagdict::load(app_data_dir).is_some(),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecomposeResult {
    pub line: String,
    #[serde(flatten)]
    pub decomposition: Decomposition,
    pub sources: SourceCounts,
}

/// Split prompts into their components.
pub fn recombine_decompose(app_data_dir: &Path, prompts: Vec<String>) -> Vec<DecomposeResult> {
    let dict = tagdict::load(app_data_dir);
    prompts
        .into_iter()
        .map(|line| {
            let decomposition = decompose_line(&line, dict.as_deref());
            let mut sources = SourceCounts::default();
            for placed in decomposition.placed() {
                sources.add(&placed.assignment);
            }
            DecomposeResult {
                line,
                decomposition,
                sources,
            }
        })
        .collect()
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictRuleInfo {
    pub id: &'static str,
    pub kind: Kind,
    pub evidence: Evidence,
    pub note: &'static str,
    pub action: String,
    pub off_by_default: bool,
}

fn describe(act: &Act) -> String {
    match act {
        Act::DropRegionDetails(region) => format!("drop the details of the {}", region.id()),
        Act::DropTags(list) => format!("drop {}", list.join(", ")),
        Act::DropColoursOf(head) => format!("drop any <colour> {head}"),
        Act::KeepFirstOf(list) => format!("keep only the first of {}", list.join(" > ")),
        Act::KeepHues { head, max } => format!("keep at most {max} hue(s) of {head}"),
        Act::PickOne(list) => format!("keep one of {}, chosen at random", list.join(" | ")),
        Act::PickSide(a, b) => format!(
            "keep either {} or {}, chosen at random",
            a.join(", "),
            b.join(", ")
        ),
        Act::PickCluster { clusters, .. } => format!(
            "keep one of {}, chosen at random",
            clusters
                .iter()
                .map(|c| c.join(" / "))
                .collect::<Vec<_>>()
                .join(" | ")
        ),
        Act::KeepOneOutfit => "keep one outfit, chosen at random".to_string(),
        Act::InsertAfter { tag, anchor } => format!("write {tag} right after {anchor}"),
        Act::AddOneOf(list) => format!("add one of {}, chosen at random", list.join(" | ")),
    }
}

/// The conflict rules, with what each one rests on.
pub fn recombine_conflict_rules() -> Vec<ConflictRuleInfo> {
    conflicts::catalog()
        .iter()
        .map(|r| ConflictRuleInfo {
            id: r.id,
            kind: r.kind,
            evidence: r.evidence,
            note: r.note,
            action: describe(&r.then),
            off_by_default: r.off_by_default,
        })
        .collect()
}

/// Recombine a corpus: swap the named components, then resolve what no longer fits.
pub fn recombine_run(
    app_data_dir: &Path,
    corpus_lines: Vec<String>,
    mut options: RecombineOptions,
) -> RecombineRunResult {
    let dict = tagdict::load(app_data_dir);
    let dict_file = tagdict::dict_path(app_data_dir);
    options.bindings = Bindings::beside(&dict_file).map(std::sync::Arc::new);
    swap::recombine(corpus_lines, options, dict.as_deref())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InjectionCandidate {
    pub tag: String,
    pub count: usize,
    pub share: f32,
    pub component: &'static str,
    pub posts: u32,
}

/// Tags that appear on nearly every prompt, ranked by how nearly.
pub fn recombine_detect_injections(
    app_data_dir: &Path,
    corpus_lines: Vec<String>,
    min_share: f32,
) -> Vec<InjectionCandidate> {
    let dict = tagdict::load(app_data_dir);
    let floor = if min_share <= 0.0 { 0.85 } else { min_share };
    let total = corpus_lines.len().max(1);

    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for line in &corpus_lines {
        let mut seen = std::collections::HashSet::new();
        for tag in split_prompt_tags(line) {
            let normalized = normalize_tag(&tag);
            if !normalized.is_empty() && seen.insert(normalized.clone()) {
                *counts.entry(normalized).or_default() += 1;
            }
        }
    }

    let mut found: Vec<InjectionCandidate> = counts
        .into_iter()
        .filter(|(_, n)| *n as f32 / total as f32 >= floor)
        .map(|(tag, count)| {
            let judgement = dict.as_ref().map(|d| d.classify(&tag));
            InjectionCandidate {
                component: super::lexicon::assign(&tag, dict.as_deref())
                    .component
                    .id(),
                posts: judgement.map_or(0, |j| j.count),
                share: count as f32 / total as f32,
                count,
                tag,
            }
        })
        .collect();
    found.sort_by(|a, b| {
        b.share
            .partial_cmp(&a.share)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.tag.cmp(&b.tag))
    });
    found
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InjectionNode {
    pub id: String,
    pub title: String,
    pub class_type: String,
    pub text: String,
    pub tags: Vec<String>,
    pub images: usize,
    pub negative: bool,
    pub constant: bool,
}

fn image_paths(folder: &str, recursive: bool, sample: usize) -> Vec<std::path::PathBuf> {
    let mut walk = walkdir::WalkDir::new(folder);
    if !recursive {
        walk = walk.max_depth(1);
    }
    let mut files: Vec<std::path::PathBuf> = walk
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .filter(|p| {
            p.extension().is_some_and(|e| {
                let e = e.to_string_lossy().to_lowercase();
                e == "png" || e == "webp" || e == "jpg" || e == "jpeg"
            })
        })
        .collect();
    files.sort();
    let step = (files.len() / sample.max(1)).max(1);
    files.into_iter().step_by(step).take(sample).collect()
}

/// The fixed text blocks a folder's ComfyUI workflow injects into every prompt.
pub fn recombine_workflow_injections_with_source(
    folder: &str,
    recursive: bool,
    sample: usize,
    metadata: &dyn MetadataSource,
) -> Vec<InjectionNode> {
    let files = image_paths(folder, recursive, sample.clamp(2, 200));
    let mut seen: std::collections::HashMap<
        String,
        (String, String, std::collections::HashSet<String>, usize),
    > = std::collections::HashMap::new();
    let mut read = 0usize;

    for path in &files {
        let Ok(chunks) = metadata.read_text_chunks(path) else {
            continue;
        };
        let raw = chunks
            .iter()
            .find(|(k, _)| k == "prompt")
            .or_else(|| chunks.iter().find(|(k, _)| k == "workflow"))
            .map(|(_, v)| v.as_str());
        let Some(raw) = raw else {
            continue;
        };
        let Ok(graph) = serde_json::from_str::<serde_json::Value>(&sanitize_comfy_json(raw)) else {
            continue;
        };
        let Some(nodes) = graph.as_object() else {
            continue;
        };
        read += 1;
        for (id, node) in nodes {
            let Some(inputs) = node.get("inputs").and_then(|v| v.as_object()) else {
                continue;
            };
            let text: String = inputs
                .iter()
                .filter(|(k, _)| is_text_input(k))
                .filter_map(|(_, v)| v.as_str())
                .filter(|t| !t.trim().is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            if text.trim().is_empty() {
                continue;
            }
            let title = node
                .get("_meta")
                .and_then(|m| m.get("title"))
                .and_then(|t| t.as_str())
                .unwrap_or_default()
                .to_string();
            let class_type = node
                .get("class_type")
                .and_then(|c| c.as_str())
                .unwrap_or_default()
                .to_string();
            let entry = seen
                .entry(id.clone())
                .or_insert_with(|| (title, class_type, std::collections::HashSet::new(), 0));
            entry.2.insert(text);
            entry.3 += 1;
        }
    }

    let mut found: Vec<InjectionNode> = seen
        .into_iter()
        .map(|(id, (title, class_type, texts, images))| {
            let constant = texts.len() == 1 && images == read && read >= 2;
            let text = texts.iter().next().cloned().unwrap_or_default();
            let tags = if constant {
                split_prompt_tags(&text)
            } else {
                Vec::new()
            };
            let negative = title.to_lowercase().contains("negative");
            InjectionNode {
                id,
                title,
                class_type,
                text,
                tags,
                images,
                constant,
                negative,
            }
        })
        .collect();
    found.sort_by_key(|n| {
        (
            !n.constant,
            n.negative,
            std::cmp::Reverse(n.tags.len()),
            n.id.clone(),
        )
    });
    found
}

pub fn recombine_workflow_injections(
    folder: &str,
    recursive: bool,
    sample: usize,
) -> Vec<InjectionNode> {
    recombine_workflow_injections_with_source(
        folder,
        recursive,
        sample,
        &DefaultMetadataSource::default(),
    )
}

/// Render the conflict rules as a rules file for the ComfyUI node.
pub fn recombine_export_rules(app_data_dir: &Path, options: ExportOptions) -> ExportResult {
    let dict = tagdict::load(app_data_dir);
    export::export(conflicts::catalog(), &options, dict.as_deref())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BenchmarkBuild {
    pub prompts: String,
    pub html: String,
    pub review: String,
    pub plan: benchmark::Plan,
}

/// Build the benchmark using an injected [`MetadataSource`].
pub fn recombine_benchmark_build_with_source(
    app_data_dir: &Path,
    options: benchmark::BuildOptions,
    metadata: &dyn MetadataSource,
) -> Result<BenchmarkBuild, String> {
    if options.wildcard_dir.trim().is_empty() || options.expression.trim().is_empty() {
        return Err("a wildcard folder and an expression are required".into());
    }
    let dict = tagdict::load(app_data_dir);
    let inputs = benchmark::load_inputs_with_source(&options, metadata);
    let mut options = options;
    if !options.corpus_folder.is_empty() {
        for node in recombine_workflow_injections_with_source(
            &options.corpus_folder,
            true,
            24,
            metadata,
        ) {
            if node.constant && !node.negative {
                options.exclude_tags.extend(node.tags);
            }
        }
    }
    let plan = benchmark::build(&inputs, dict.as_deref(), &options);
    Ok(BenchmarkBuild {
        prompts: benchmark::prompt_file(&plan),
        html: benchmark::render_html(&plan),
        review: benchmark::review(&plan),
        plan,
    })
}

/// Build the benchmark using [`DefaultMetadataSource`].
pub fn recombine_benchmark_build(
    app_data_dir: &Path,
    options: benchmark::BuildOptions,
) -> Result<BenchmarkBuild, String> {
    recombine_benchmark_build_with_source(app_data_dir, options, &DefaultMetadataSource::default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::ExtractedMetadata;

    #[test]
    fn only_the_components_worth_varying_are_offered() {
        for component in Component::ORDER {
            let expected = !matches!(component, Component::Quality | Component::Unclassified);
            assert_eq!(varies(*component), expected, "{}", component.id());
        }
    }

    #[test]
    fn every_component_carries_a_hint() {
        for component in Component::ORDER {
            assert!(!hint(*component).is_empty(), "{}", component.id());
        }
    }

    #[test]
    fn ops_catalog_and_decompose_work_with_explicit_app_data_dir() {
        let dir = tempfile::tempdir().unwrap();
        let cat = recombine_lexicon_catalog(dir.path());
        assert!(!cat.dict_installed);
        assert_eq!(cat.components.len(), Component::ORDER.len());

        let decomposed = recombine_decompose(
            dir.path(),
            vec!["1girl, solo, white shirt, classroom".into()],
        );
        assert_eq!(decomposed.len(), 1);
        assert_eq!(decomposed[0].decomposition.total_tags, 4);
    }

    struct MockMetaSource;
    impl MetadataSource for MockMetaSource {
        fn read_metadata(&self, _path: &Path) -> Result<ExtractedMetadata, String> {
            Ok(ExtractedMetadata::default())
        }
        fn read_text_chunks(&self, _path: &Path) -> Result<Vec<(String, String)>, String> {
            Ok(vec![(
                "prompt".into(),
                r#"{
                    "1": {"class_type": "CLIPTextEncode", "_meta": {"title": "Quality Prompt"}, "inputs": {"text": "masterpiece, best quality"}},
                    "2": {"class_type": "CLIPTextEncode", "_meta": {"title": "Negative Prompt"}, "inputs": {"text": "lowres"}}
                }"#.into(),
            )])
        }
    }

    #[test]
    fn workflow_injections_use_metadata_source_and_detect_constant_nodes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.png"), b"not used by mock").unwrap();
        std::fs::write(dir.path().join("b.png"), b"not used by mock").unwrap();

        let nodes = recombine_workflow_injections_with_source(
            &dir.path().to_string_lossy(),
            false,
            10,
            &MockMetaSource,
        );
        assert_eq!(nodes.len(), 2);
        assert!(nodes[0].constant);
        assert!(!nodes[0].negative);
        assert_eq!(nodes[0].tags, vec!["masterpiece", "best quality"]);
        assert!(nodes[1].negative);
    }
}
