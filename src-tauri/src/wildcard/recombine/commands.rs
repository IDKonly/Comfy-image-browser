//! The recombiner's Tauri surface.
//!
//! Wire types are camelCase on both sides — invoke arguments included, because a snake_case
//! key fails silently rather than erroring.

use serde::Serialize;

use super::super::tagdict;
use super::benchmark;
use super::conflicts::{self, Act, Evidence, Kind};
use super::export::{self, ExportOptions, ExportResult};
use super::decompose::{decompose_line, Decomposition, SourceCounts};
use super::lexicon::Component;
use super::swap::{self, RecombineOptions, RecombineRunResult};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    /// Whether the recombiner may draw a replacement for this component. `quality` and
    /// `unclassified` are carried through untouched.
    pub varies: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LexiconCatalog {
    pub components: Vec<ComponentInfo>,
    /// Whether a danbooru dictionary is installed. Without one the lexicon still runs, but
    /// character names fall through to `unclassified`.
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

/// Whether the recombiner may draw a replacement for a component.
fn varies(component: Component) -> bool {
    !matches!(component, Component::Quality | Component::Unclassified)
}

/// What the lexicon can classify, for the UI's component toggles.
#[tauri::command(async)]
pub fn recombine_lexicon_catalog(app_handle: tauri::AppHandle) -> LexiconCatalog {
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
        dict_installed: tagdict::load(&app_handle).is_some(),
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
///
/// The inspector behind the Recombiner tab, and the thing "Pin from prompt" runs to find a
/// pasted prompt's character block.
#[tauri::command(async)]
pub fn recombine_decompose(
    app_handle: tauri::AppHandle,
    prompts: Vec<String>,
) -> Vec<DecomposeResult> {
    let dict = tagdict::load(&app_handle);
    prompts
        .into_iter()
        .map(|line| {
            let decomposition = decompose_line(&line, dict.as_deref());
            let mut sources = SourceCounts::default();
            for placed in decomposition.placed() {
                sources.add(&placed.assignment);
            }
            DecomposeResult { line, decomposition, sources }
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
    /// What the rule does, in words. The `Act` enum is not on the wire — the UI shows a
    /// sentence, and only the backend needs to be able to execute one.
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
        Act::PickSide(a, b) => format!("keep either {} or {}, chosen at random", a.join(", "), b.join(", ")),
        Act::PickCluster { clusters, .. } => format!(
            "keep one of {}, chosen at random",
            clusters.iter().map(|c| c.join(" / ")).collect::<Vec<_>>().join(" | ")
        ),
        Act::KeepOneOutfit => "keep one outfit, chosen at random".to_string(),
        Act::InsertAfter { tag, anchor } => format!("write {tag} right after {anchor}"),
        Act::AddOneOf(list) => format!("add one of {}, chosen at random", list.join(" | ")),
    }
}

/// The conflict rules, with what each one rests on.
///
/// Evidence is on the wire because a rule derived from measurement and a rule derived from
/// judgement should not look alike to whoever is deciding whether to turn it off.
#[tauri::command(async)]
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
#[tauri::command(async)]
pub fn recombine_run(
    app_handle: tauri::AppHandle,
    corpus_lines: Vec<String>,
    mut options: RecombineOptions,
) -> RecombineRunResult {
    let dict = tagdict::load(&app_handle);
    options.bindings = tagdict::dict_path(&app_handle)
        .ok()
        .and_then(|p| super::bindings::Bindings::beside(&p))
        .map(std::sync::Arc::new);
    swap::recombine(corpus_lines, options, dict.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InjectionCandidate {
    pub tag: String,
    pub count: usize,
    /// Share of prompts carrying it, 0..1.
    pub share: f32,
    /// Which component the lexicon puts it in — how you tell `1girl` from `simple background`.
    pub component: &'static str,
    /// Danbooru post count, or 0 when the dictionary has no row. A tag on every prompt that
    /// the dictionary has never heard of is almost certainly a trigger word.
    pub posts: u32,
}

/// Tags that appear on nearly every prompt, ranked by how nearly.
///
/// A workflow that injects a fixed block — a quality node, an artist node, a style node —
/// leaves those tags on 100% of its output, so they carry no information and must not be
/// recombined. **Which tags those are cannot be known from the tags themselves**: the same
/// `simple background` is a deliberate compositional choice in one library and a fixed
/// injection in another, and two folders from the same machine can have entirely different
/// injection sets.
///
/// So this reports rather than decides. `1girl` also sits near 100% in a solo-character
/// library and is emphatically not an injection, which is why the component and the post
/// count come back alongside: an injection is usually the tag that is *both* ubiquitous and
/// either quality-ish or unknown to danbooru.
#[tauri::command(async)]
pub fn recombine_detect_injections(
    app_handle: tauri::AppHandle,
    corpus_lines: Vec<String>,
    min_share: f32,
) -> Vec<InjectionCandidate> {
    let dict = tagdict::load(&app_handle);
    let floor = if min_share <= 0.0 { 0.85 } else { min_share };
    let total = corpus_lines.len().max(1);

    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for line in &corpus_lines {
        let mut seen = std::collections::HashSet::new();
        for tag in super::super::utils::split_prompt_tags(line) {
            let normalized = tagdict::normalize_tag(&tag);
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
                component: super::lexicon::assign(&tag, dict.as_deref()).component.id(),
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
    /// The node's title in the graph — usually the clearest statement of intent available,
    /// since the person who built the workflow wrote it.
    pub title: String,
    pub class_type: String,
    /// The text the node contributes, as written.
    pub text: String,
    /// That text split into tags, ready to go into the exclusion list.
    pub tags: Vec<String>,
    /// How many of the sampled images carried this node.
    pub images: usize,
    /// A negative-prompt node. Fixed like the rest, but it never reaches the positive prompt,
    /// so excluding it would be harmless and pointless — the UI says so rather than listing it
    /// beside the real injections.
    pub negative: bool,
    /// Whether its text was **identical** in every sampled image.
    ///
    /// This is the whole point. A node fed by wildcards produces different text per image; a
    /// node holding a fixed block produces the same text every time. Frequency over tags can
    /// only guess at that distinction — `1girl` is on 98% of one folder and is not injected —
    /// whereas the graph states it.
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
    // Spread the sample across the folder rather than taking the first N: a run of images
    // generated back to back shares everything, including whatever varies.
    let step = (files.len() / sample.max(1)).max(1);
    files.into_iter().step_by(step).take(sample).collect()
}

/// The fixed text blocks a folder's ComfyUI workflow injects into every prompt.
///
/// Frequency analysis has to guess whether a ubiquitous tag is injected or simply what the
/// library is about. The graph does not have to guess: a node whose text never changes across
/// images is a fixed block, and its title says what its author meant it for. On one real
/// folder this returns "Quality prompt", "Base / Artist Prompt" and a "Global prompt" holding
/// `simple background, (no lineart:1.5), flat color, (deformed:0.6)` — none of which any
/// amount of tag counting could have separated from the content beside them.
#[tauri::command(async)]
pub fn recombine_workflow_injections(
    folder: String,
    recursive: bool,
    sample: usize,
) -> Vec<InjectionNode> {
    let files = image_paths(&folder, recursive, sample.clamp(2, 200));
    // node id -> (title, class, distinct texts seen, how many images had it)
    let mut seen: std::collections::HashMap<
        String,
        (String, String, std::collections::HashSet<String>, usize),
    > = std::collections::HashMap::new();
    let mut read = 0usize;

    for path in &files {
        let Ok(chunks) = crate::metadata::read_text_chunks(path) else { continue };
        let Some(raw) = chunks.get("prompt").or_else(|| chunks.get("workflow")) else { continue };
        let Ok(graph) = serde_json::from_str::<serde_json::Value>(
            &crate::metadata::sanitize_comfy_json(raw),
        ) else {
            continue;
        };
        let Some(nodes) = graph.as_object() else { continue };
        read += 1;
        for (id, node) in nodes {
            let Some(inputs) = node.get("inputs").and_then(|v| v.as_object()) else { continue };
            let text: String = inputs
                .iter()
                .filter(|(k, _)| crate::metadata::is_text_input(k))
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
            let class_type =
                node.get("class_type").and_then(|c| c.as_str()).unwrap_or_default().to_string();
            let entry = seen.entry(id.clone()).or_insert_with(|| {
                (title, class_type, std::collections::HashSet::new(), 0)
            });
            entry.2.insert(text);
            entry.3 += 1;
        }
    }

    let mut found: Vec<InjectionNode> = seen
        .into_iter()
        .map(|(id, (title, class_type, texts, images))| {
            // One distinct text across every image that carried the node.
            let constant = texts.len() == 1 && images == read && read >= 2;
            let text = texts.iter().next().cloned().unwrap_or_default();
            let tags = if constant {
                super::super::utils::split_prompt_tags(&text)
            } else {
                Vec::new()
            };
            // The graph does not label which conditioning input a node feeds, but whoever
            // built it named the node, and that name is the intent.
            let negative = title.to_lowercase().contains("negative");
            InjectionNode { id, title, class_type, text, tags, images, constant, negative }
        })
        .collect();
    // Fixed blocks first, then the biggest, so the injections lead.
    found.sort_by_key(|n| (!n.constant, n.negative, std::cmp::Reverse(n.tags.len()), n.id.clone()));
    found
}

/// Render the conflict rules as a rules file for the ComfyUI node.
///
/// The point is that the rules stop being maintained twice. The app's table is the source;
/// this writes the subset the node's DSL can express, and says plainly which rules it could
/// not — the exclusivity family has no equivalent primitive there and never will.
#[tauri::command(async)]
pub fn recombine_export_rules(
    app_handle: tauri::AppHandle,
    options: ExportOptions,
) -> ExportResult {
    let dict = tagdict::load(&app_handle);
    export::export(conflicts::catalog(), &options, dict.as_deref())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BenchmarkBuild {
    /// One prompt per line, for a batch loader such as the package's `Text Queue Line` node.
    pub prompts: String,
    /// The scoring page, with the plan embedded. Opened straight from disk.
    pub html: String,
    /// Every pair in reading form, for checking by hand before generating.
    pub review: String,
    pub plan: benchmark::Plan,
}

/// Build the benchmark: rule effects, all rules on/off, and prompt generators side by side.
///
/// The prompts come from real generation — the wildcard expression with a random character,
/// and the queue earlier renders were made from — because the corpus is consistent by
/// construction and would show the rules nothing to fix. Reads the wildcard folder, a sample
/// of those renders and the corpus, which is why it runs off the main thread.
#[tauri::command(async)]
pub fn recombine_benchmark_build(
    app_handle: tauri::AppHandle,
    options: benchmark::BuildOptions,
) -> Result<BenchmarkBuild, String> {
    if options.wildcard_dir.trim().is_empty() || options.expression.trim().is_empty() {
        return Err("a wildcard folder and an expression are required".into());
    }
    let dict = tagdict::load(&app_handle);
    let inputs = benchmark::load_inputs(&options);
    let mut options = options;
    if !options.corpus_folder.is_empty() {
        for node in recombine_workflow_injections(options.corpus_folder.clone(), true, 24) {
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
