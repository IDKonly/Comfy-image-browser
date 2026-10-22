//! A benchmark for the conflict rules and the prompt generators, scored in a browser.
//!
//! Three studies share one prompt file and one scoring page:
//!
//! 1. **Rule effect.** For each rule that fires often in real generation: the same prompt
//!    before (A) and after (B) that one rule. Scored on the trigger — "are both eyes closed?" —
//!    which reads the same for both arms, so nothing on screen says which arm it is.
//! 2. **All rules on/off.** Prompts with at least one conflict, before and after every rule.
//!    Scored on a general question, "could this image be used as it is?", because several rules
//!    can be involved at once. This is the decision whether to switch the rules on.
//! 3. **Generators.** The wildcard expression as it runs today, the queue earlier renders were
//!    made from, the recombiner, and plain corpus prompts — same general question. Their
//!    content differs, so this compares ways of generating, not rules.
//!
//! ## Where A comes from
//!
//! Real generation, from two places: the wildcard expression sampled the way Impact Pack
//! expands it, with a random character block in front; and the Text Queue Line text stored in
//! earlier renders, which is the prompt *before* that workflow's rule node touched it. A corpus
//! prompt would not do. The corpus is consistent by construction — 125 of its lines carried no
//! conflict at all — while the wildcard mix put one in almost half its prompts.
//!
//! ## Isolation
//!
//! A rule-effect pair comes only from a single-subject prompt where no *other* rule fires, so
//! the difference belongs to one rule. The on/off study has no such filter: several rules at
//! once is what it measures.
//!
//! ## Scoring
//!
//! Every render goes into one shuffled pool with one question: is this a good image? The
//! scorer is never told what is being compared, which keeps the judgement free of the
//! expectation. The price is that a failure which still looks like a good picture — open eyes
//! where the prompt said closed — is not a failure to someone who has not read the prompt, so
//! rule effects come out smaller than a trigger question would show them. Plans are sized for
//! that, and [`merge_into`] adds prompts to a plan already being rendered rather than
//! replacing it. The per-case `question` and `fail` text remain for readers of `review.md`.
//!
//! ## Seeds
//!
//! Not required. Every render is scored on its own against a fixed question, so arms are
//! compared as groups. Pairs that happen to share a seed get a paired sign test as well.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::super::facets;
use super::super::tagdict::{normalize_tag, TagDict};
use super::super::utils::{split_prompt_tags, Rng};
use super::conflicts::{self, Act, ConflictRule, ResolveOptions};
use super::decompose::{decompose, PlacedTag};
use super::lexicon::Component;
use super::swap::{self, RecombineOptions};
use super::wildsample::{self, WildcardSet};

const SCORER_TEMPLATE: &str = include_str!("benchmark_scorer.html");

const MIN_TAGS: usize = 6;
/// Two prompts sharing this much of their tags are the same prompt for a unit's purposes.
const NEAR_DUPLICATE: f64 = 0.6;
/// Renders to open when collecting queue text. A queue is shared by every render made from
/// it, so a spread-out sample finds each one without reading tens of thousands of images.
const QUEUE_SAMPLE: usize = 400;
/// Corpus lines handed to the recombiner. Enough donors; far quicker than the whole folder.
const RECOMBINE_CORPUS: usize = 8000;
const PER_CHARACTER: usize = 5;

// ---------------------------------------------------------------------- the rule cases

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    /// The trigger tags themselves.
    Trigger,
    /// The two most specific garments, for the rules that trade a state against clothing.
    Clothing,
    Footwear,
    /// Whatever the rule kept — the pose it chose, the eye colour it left.
    Kept,
}

struct CaseSpec {
    id: &'static str,
    rule: &'static str,
    /// Narrows which firings count. `occlusion.eyes` fires on closed eyes and half-closed
    /// eyes alike, and those are different claims.
    trigger: Option<&'static [&'static str]>,
    focus: Focus,
    /// `{focus}` is filled in per image. It names tags both arms carry, so it gives nothing
    /// away.
    question: &'static str,
    /// What counts as a failure. The answer is yes or no: a scorer who cannot name what is
    /// wrong can still say whether the question was met.
    fail: &'static str,
    /// Pairs to aim for, tuned per case from the first run — the cases with an effect worth
    /// pinning down get more, the settled ones are gone.
    pairs: usize,
    note: &'static str,
}

/// Picked by how often each rule fired across 19,513 real renders and 2,000 samples of the
/// expression: nude and no-panties 3–5%, eye occlusion 2–6%, pose and feet 2–4%, framing
/// 0.4–3%. Rules under half a percent in both are left out — even a perfect one could not
/// change much.
///
/// The corpus benchmark has already answered some questions, and they are not asked again:
/// `from behind` and `half-closed eyes` made no difference and no longer fire; masked mouths
/// and gloved nails are settled and too rare in real generation to be worth renders. Closed
/// eyes stay, to see whether an effect found on corpus prompts holds on real ones.
const CASES: &[CaseSpec] = &[
    CaseSpec {
        id: "eyes.closed",
        rule: "occlusion.eyes",
        trigger: Some(&["closed eyes", "eyes closed"]),
        focus: Focus::Trigger,
        question: "두 눈을 감고 있나요?",
        fail: "한쪽이라도 눈을 떴거나, 눈꺼풀 위로 홍채 색이 비치거나, 눈이 겹쳐 그려짐",
        pairs: 60,
        note: "",
    },
    CaseSpec {
        id: "state.nude",
        rule: "state.nude",
        trigger: None,
        focus: Focus::Clothing,
        question: "‘{focus}’을(를) 입고 있나요?",
        fail: "알몸이거나, 의상이 일부만 남았거나, 피부와 뒤섞여 옷으로 보이지 않음",
        pairs: 80,
        note: "",
    },
    CaseSpec {
        id: "feet.shoes",
        rule: "occlusion.feet",
        trigger: None,
        focus: Focus::Footwear,
        question: "‘{focus}’을(를) 신고 있나요?",
        fail: "맨발이거나, 신발 위로 발가락·발바닥이 비침",
        pairs: 40,
        note: "발이 화면에 보이지 않으면 반드시 X로 제외하세요. 지난 회차에서 양쪽 모두 실패율이 50% 근처로 나온 원인일 수 있습니다.",
    },
    CaseSpec {
        id: "pose",
        rule: "exclusivity.pose",
        trigger: None,
        focus: Focus::Kept,
        question: "자세가 ‘{focus}’인가요?",
        fail: "다른 자세이거나, 자세가 섞여 몸이 꼬임",
        pairs: 40,
        note: "",
    },
    CaseSpec {
        id: "framing.shot",
        rule: "framing.shot",
        trigger: None,
        focus: Focus::Kept,
        question: "구도가 ‘{focus}’인가요?",
        fail: "다른 구도이거나, 인물이 어색하게 잘리고 비율이 무너짐",
        pairs: 60,
        note: "",
    },
    CaseSpec {
        id: "eyes.one-hue",
        rule: "exclusivity.eye-hue",
        trigger: None,
        focus: Focus::Kept,
        question: "눈 색이 ‘{focus}’ 한 가지로 그려졌나요?",
        fail: "두 색이 섞이거나 좌우 눈 색이 다르거나, 다른 색으로 그려짐",
        pairs: 40,
        note: "",
    },
];

const QUALITY_QUESTION: &str = "이 이미지를 그대로 쓸 수 있나요?";
/// Two answers, not three. The first run's verdicts already counted "flawed" and "failed"
/// together, so the middle step only slowed scoring down — and a scorer who cannot say what
/// is wrong with an image can still say whether they would keep it.
const QUALITY_OK: &str = "그대로 쓸 만함";
const QUALITY_FAIL: &str = "버리거나 다시 뽑을 이미지";
/// Every rule case shares one success label; only failure needs describing per case.
const OK_LABEL: &str = "질문대로 그려짐";

// ---------------------------------------------------------------------- options and inputs

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildOptions {
    #[serde(default)]
    pub seed: u64,
    /// Impact Pack's wildcard folder.
    #[serde(default)]
    pub wildcard_dir: String,
    /// The expression as typed into the workflow.
    #[serde(default)]
    pub expression: String,
    /// Wildcards a character block is drawn from, one picked per prompt.
    #[serde(default = "default_character_files")]
    pub character_files: Vec<String>,
    /// Renders whose Text Queue Line holds earlier prompts. Optional.
    #[serde(default)]
    pub queue_folder: String,
    /// Corpus folder for the recombiner and the corpus arm. Optional.
    #[serde(default)]
    pub corpus_folder: String,
    /// Prompts to draw per source before selecting.
    #[serde(default = "default_pool")]
    pub sample_pool: usize,
    /// Percent of each case's own pair target; 100 keeps the tuned numbers.
    #[serde(default = "default_scale")]
    pub pairs_scale: usize,
    /// Per source.
    #[serde(default = "default_pipeline")]
    pub pipeline_pairs: usize,
    /// Per generator.
    #[serde(default = "default_generators")]
    pub generator_prompts: usize,
    #[serde(default)]
    pub exclude_tags: Vec<String>,
    /// Prompts an earlier plan already holds. An extension never picks their source lines
    /// again, and never makes a prompt that could be mistaken for one of them.
    #[serde(default)]
    pub existing_prompts: Vec<String>,
    /// Prefixes this build's prompt and pair ids, so an extension's ids cannot collide with
    /// the plan it extends. Empty for a first build.
    #[serde(default)]
    pub id_prefix: String,
}

fn default_character_files() -> Vec<String> {
    vec!["premadeCharicter".to_string(), "hololive_wildcard".to_string()]
}
fn default_pool() -> usize {
    6000
}
fn default_scale() -> usize {
    100
}
fn default_pipeline() -> usize {
    120
}
fn default_generators() -> usize {
    100
}

impl Default for BuildOptions {
    fn default() -> Self {
        BuildOptions {
            seed: 42,
            wildcard_dir: String::new(),
            expression: String::new(),
            character_files: default_character_files(),
            queue_folder: String::new(),
            corpus_folder: String::new(),
            sample_pool: default_pool(),
            pairs_scale: default_scale(),
            pipeline_pairs: default_pipeline(),
            generator_prompts: default_generators(),
            exclude_tags: Vec::new(),
            existing_prompts: Vec::new(),
            id_prefix: String::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SourcePrompt {
    pub text: String,
    /// Where it came from — a character block, a render path.
    pub origin: String,
}

pub struct CorpusLine {
    pub source: String,
    pub prompt: String,
}

/// Everything the builder reads, already loaded, so the build itself is a pure function.
pub struct Inputs {
    pub expression: Vec<SourcePrompt>,
    pub queue: Vec<SourcePrompt>,
    pub corpus: Vec<CorpusLine>,
    /// Expanded character blocks, for pinning in the recombiner.
    pub characters: Vec<String>,
    pub missing_wildcards: Vec<String>,
}

// ---------------------------------------------------------------------- wire types

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Thresholds {
    pub alpha: f64,
    /// The smallest difference in bad-render rate worth acting on.
    pub min_diff: f64,
    pub min_per_arm: usize,
    /// For the confidence intervals.
    pub z: f64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleShare {
    pub rule: &'static str,
    pub count: usize,
    pub share: f64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub pool: usize,
    pub single_subject: usize,
    /// Share of prompts where at least one rule fires.
    pub conflict_share: f64,
    pub rules: Vec<RuleShare>,
}

/// One scoring queue: every image in it is asked the same question.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupInfo {
    pub id: String,
    pub label: String,
    pub question: String,
    /// Success label first, failure label second.
    pub levels: [&'static str; 2],
    pub note: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArmInfo {
    pub id: &'static str,
    pub label: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceValue {
    pub source: &'static str,
    pub value: f64,
}

/// One comparison: the arms whose scores are set against each other.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnitInfo {
    pub id: String,
    /// `rule`, `pipeline` or `generators`.
    pub study: &'static str,
    pub label: String,
    pub group: String,
    pub rule: &'static str,
    pub arms: Vec<ArmInfo>,
    pub planned: usize,
    /// Eligible prompts per source before selection.
    pub candidates: Vec<SourceValue>,
    /// How often this situation occurs per source — what turns an effect into an impact.
    pub prevalence: Vec<SourceValue>,
    pub note: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanPrompt {
    pub id: String,
    pub unit: String,
    pub group: String,
    pub arm: &'static str,
    pub pair: Option<String>,
    pub source: &'static str,
    pub origin: String,
    pub text: String,
    /// Fills `{focus}` in the question.
    pub focus: String,
    /// Tags this arm has and its partner does not.
    pub victims: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub id: String,
    pub title: String,
    pub seed: u64,
    pub thresholds: Thresholds,
    pub sources: Vec<SourceInfo>,
    pub groups: Vec<GroupInfo>,
    pub units: Vec<UnitInfo>,
    pub prompts: Vec<PlanPrompt>,
    pub missing_wildcards: Vec<String>,
}

// ---------------------------------------------------------------------- loading

/// Every prompt under a folder, with the image it came from.
pub fn read_corpus(folder: &str) -> Vec<CorpusLine> {
    use rayon::prelude::*;
    image_files(folder)
        .par_iter()
        .filter_map(|path| {
            let prompt = crate::metadata::read_metadata(path).ok()?.prompt?;
            (!prompt.trim().is_empty())
                .then(|| CorpusLine { source: path.to_string_lossy().into_owned(), prompt })
        })
        .collect()
}

fn image_files(folder: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = walkdir::WalkDir::new(folder)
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
    files
}

/// The prompts earlier renders were queued with, as they stood before any rule node.
///
/// A Text Queue Line node stores its whole text in every render's graph, one prompt per line.
/// That text is upstream of whatever rewrote the prompt on its way to the sampler, which makes
/// it the honest "before" — the rendered positive is not.
pub fn read_queue_prompts(folder: &str, sample: usize) -> Vec<SourcePrompt> {
    use rayon::prelude::*;
    let files = image_files(folder);
    let step = (files.len() / sample.max(1)).max(1);
    let picked: Vec<&PathBuf> = files.iter().step_by(step).collect();
    let texts: Vec<(String, String)> = picked
        .par_iter()
        .filter_map(|path| {
            let chunks = crate::metadata::read_text_chunks(path).ok()?;
            let raw = chunks.get("prompt")?;
            let graph: serde_json::Value =
                serde_json::from_str(&crate::metadata::sanitize_comfy_json(raw)).ok()?;
            let text = graph
                .as_object()?
                .values()
                .find(|n| n.get("class_type").and_then(|c| c.as_str()) == Some("TextQueueLine"))?
                .get("inputs")?
                .get("text")?
                .as_str()?
                .to_string();
            Some((path.to_string_lossy().into_owned(), text))
        })
        .collect();

    let mut seen_texts = HashSet::new();
    let mut seen_lines = HashSet::new();
    let mut out = Vec::new();
    for (path, text) in texts {
        if !seen_texts.insert(text.clone()) {
            continue;
        }
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if seen_lines.insert(line.to_string()) {
                out.push(SourcePrompt { text: line.to_string(), origin: path.clone() });
            }
        }
    }
    out
}

/// Read everything the options point at.
pub fn load_inputs(options: &BuildOptions) -> Inputs {
    let set = WildcardSet::load(Path::new(&options.wildcard_dir));
    let (sampled, missing_wildcards) = wildsample::sample_prompts(
        &set,
        &options.expression,
        &options.character_files,
        options.sample_pool,
        options.seed,
    );
    Inputs {
        expression: sampled
            .into_iter()
            .map(|(text, origin)| SourcePrompt { text, origin })
            .collect(),
        queue: if options.queue_folder.is_empty() {
            Vec::new()
        } else {
            read_queue_prompts(&options.queue_folder, QUEUE_SAMPLE)
        },
        corpus: if options.corpus_folder.is_empty() {
            Vec::new()
        } else {
            read_corpus(&options.corpus_folder)
        },
        characters: wildsample::character_pool(&set, &options.character_files, options.seed),
        missing_wildcards,
    }
}

// ---------------------------------------------------------------------- preparing prompts

struct Line {
    source: &'static str,
    origin: String,
    /// Content tags as written, in the prompt's own order.
    written: Vec<String>,
    tags: Vec<PlacedTag>,
    set: HashSet<String>,
    key: String,
    single: bool,
    /// Rules the default rule set fires on this prompt.
    fired: Vec<&'static str>,
    resolved: Vec<PlacedTag>,
}

const NOT_ONE_SUBJECT: &[&str] = &[
    "solo focus", "multiple views", "comic", "4koma", "split screen", "reference sheet",
    "character sheet", "monochrome", "greyscale", "hetero", "yuri", "yaoi", "couple", "group",
    "multiple girls", "multiple boys", "multiple others", "chibi inset", "collage", "variations",
    // Acts and gazes that need a second person in the picture.
    "sex", "hug", "hug from behind", "kiss", "holding hands", "looking at another",
    "faceless male", "penis", "pov hands",
];

fn is_count_tag(t: &str) -> bool {
    t.chars().next().is_some_and(|c| c.is_ascii_digit())
        && ["girl", "girls", "boy", "boys", "other", "others"].iter().any(|s| t.ends_with(s))
}

/// One figure in colour — what the trigger questions assume. `closed eyes, blue eyes` can be
/// about two different people otherwise.
///
/// Count tags alone do not settle it. A hololive character block names its girl without
/// `1girl`, so a `1boy` from the wildcard is then the only count tag in a prompt about two
/// people. A `1boy` beside anything only a girl carries is read as a couple.
fn one_subject(tags: &[PlacedTag]) -> bool {
    let names: Vec<&str> = tags.iter().map(|t| t.normalized.as_str()).collect();
    let counts: Vec<&str> = names.iter().copied().filter(|t| is_count_tag(t)).collect();
    let female = names.iter().any(|t| t.ends_with("breasts") || *t == "flat chest" || t.ends_with(" girl"));
    counts.len() <= 1
        && counts.iter().all(|c| ["1girl", "1boy", "1other"].contains(c))
        && !(counts == ["1boy"] && female)
        && !names.iter().any(|t| NOT_ONE_SUBJECT.contains(t))
}

fn head_of(normalized: &str) -> &str {
    normalized.rsplit(' ').next().unwrap_or(normalized)
}

fn prepare(
    source: &'static str,
    prompt: &SourcePrompt,
    dict: Option<&TagDict>,
    exclude: &HashSet<String>,
) -> Option<Line> {
    let written: Vec<String> = split_prompt_tags(&prompt.text)
        .into_iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    // Boosters, artists and LoRA calls go, and so does anything the workflow injects: the
    // benchmark's workflow adds its own. Names stay — they are part of real generation.
    let tags: Vec<PlacedTag> = decompose(&written, dict)
        .placed()
        .filter(|t| t.assignment.component != Component::Quality && !exclude.contains(&t.normalized))
        .cloned()
        .collect();
    if tags.len() < MIN_TAGS {
        return None;
    }
    let set: HashSet<String> = tags.iter().map(|t| t.normalized.clone()).collect();
    let key = {
        let mut sorted: Vec<&str> = set.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        sorted.join(",")
    };
    let (resolved, edits) = conflicts::resolve(tags.clone(), &ResolveOptions::default());
    let mut fired: Vec<&'static str> = edits.iter().map(|e| e.rule_id).collect();
    fired.sort_unstable();
    fired.dedup();
    Some(Line {
        source,
        origin: prompt.origin.clone(),
        single: one_subject(&tags),
        written,
        tags,
        set,
        key,
        fired,
        resolved,
    })
}

/// A prompt's tags in its own order, keeping only `keep`. Reordering would be a difference of
/// its own between the arms.
fn ordered_text(written: &[String], keep: &HashSet<String>) -> String {
    let mut seen = HashSet::new();
    written
        .iter()
        .filter(|w| {
            let n = normalize_tag(w);
            keep.contains(&n) && seen.insert(n)
        })
        .map(|w| w.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn shuffle<T>(items: &mut [T], rng: &mut Rng) {
    for i in (1..items.len()).rev() {
        let j = (rng.next_u64() % (i as u64 + 1)) as usize;
        items.swap(i, j);
    }
}

fn pool(
    source: &'static str,
    prompts: &[SourcePrompt],
    cap: usize,
    rng: &mut Rng,
    dict: Option<&TagDict>,
    exclude: &HashSet<String>,
) -> Vec<Line> {
    let mut order: Vec<usize> = (0..prompts.len()).collect();
    shuffle(&mut order, rng);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for i in order {
        if out.len() >= cap {
            break;
        }
        if let Some(line) = prepare(source, &prompts[i], dict, exclude) {
            if seen.insert(line.key.clone()) {
                out.push(line);
            }
        }
    }
    out
}

fn fnv(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    let shared = a.intersection(b).count();
    let union = a.len() + b.len() - shared;
    if union == 0 { 1.0 } else { shared as f64 / union as f64 }
}

fn edit_keys(tags: &[PlacedTag], options: &ResolveOptions<'_>) -> Vec<(&'static str, String)> {
    let (_, edits) = conflicts::resolve(tags.to_vec(), options);
    let mut keys: Vec<(&'static str, String)> =
        edits.into_iter().map(|e| (e.rule_id, normalize_tag(&e.tag))).collect();
    keys.sort();
    keys
}

fn tag_set(tags: &[PlacedTag]) -> HashSet<String> {
    tags.iter().map(|t| t.normalized.clone()).collect()
}

/// Garments worth naming in a question, most specific first.
///
/// The lexicon files some things under clothing that nobody would ask "is she wearing it?"
/// about — `covered navel`, `clitoral hood`, `clothes lift` — so those are passed over.
fn garments(b: &[PlacedTag]) -> Vec<&str> {
    const NOT_A_GARMENT: &[&str] = &["clitoral hood", "bandages", "bandaged hand", "bandaid", "hood up", "hood down"];
    const NOT_A_GARMENT_PREFIX: &[&str] = &["covered ", "open ", "lifting ", "clothes ", "no "];
    let mut picked: Vec<&PlacedTag> = b
        .iter()
        .filter(|t| t.assignment.component == Component::Clothing)
        .filter(|t| {
            let n = t.normalized.as_str();
            !NOT_A_GARMENT.contains(&n)
                && !NOT_A_GARMENT_PREFIX.iter().any(|p| n.starts_with(p))
                && !n.ends_with(" lift")
                && !n.ends_with(" pull")
        })
        .collect();
    picked.sort_by_key(|t| std::cmp::Reverse(t.normalized.len()));
    picked.into_iter().take(2).map(|t| t.tag.as_str()).collect()
}

fn focus_text(spec: &CaseSpec, rule: &ConflictRule, b: &[PlacedTag]) -> Option<String> {
    const FOOTWEAR: &[&str] = &["boots", "shoes", "heels", "sneakers", "loafers", "sandals"];
    let picked: Vec<&str> = match spec.focus {
        Focus::Trigger => b
            .iter()
            .filter(|t| spec.trigger.is_some_and(|list| list.contains(&t.normalized.as_str())))
            .map(|t| t.tag.as_str())
            .collect(),
        Focus::Clothing => garments(b),
        Focus::Footwear => b
            .iter()
            .filter(|t| FOOTWEAR.contains(&head_of(&t.normalized)))
            .map(|t| t.tag.as_str())
            .collect(),
        Focus::Kept => match rule.then {
            Act::KeepFirstOf(list) => b
                .iter()
                .filter(|t| list.contains(&t.normalized.as_str()))
                .map(|t| t.tag.as_str())
                .collect(),
            Act::KeepHues { head, .. } => b
                .iter()
                .filter(|t| {
                    facets::split_colour(&t.normalized)
                        .is_some_and(|(c, h)| h == head && facets::is_hue_word(c))
                })
                .map(|t| t.tag.as_str())
                .collect(),
            _ => Vec::new(),
        },
    };
    (!picked.is_empty()).then(|| picked.join(", "))
}

/// Keeps prompts apart across every study: the page matches a render to the largest prompt
/// whose tags it carries, so no prompt may sit inside another.
#[derive(Default)]
struct Picker {
    used: HashSet<String>,
    accepted: Vec<HashSet<String>>,
}

impl Picker {
    fn free(&self, line: &Line, sets: &[&HashSet<String>]) -> bool {
        !self.used.contains(&line.key)
            && !self
                .accepted
                .iter()
                .any(|s| sets.iter().any(|x| s.is_subset(x) || x.is_subset(s)))
    }

    fn take(&mut self, line: &Line, sets: Vec<HashSet<String>>) {
        self.used.insert(line.key.clone());
        self.accepted.extend(sets);
    }
}

struct Draft {
    unit: String,
    group: String,
    arm: &'static str,
    pair: Option<String>,
    source: &'static str,
    origin: String,
    text: String,
    focus: String,
    victims: Vec<String>,
}

fn source_label(id: &str) -> &'static str {
    match id {
        "expression" => "와일드카드 표현식 + 캐릭터",
        "queue" => "기존 렌더의 큐",
        "recombiner" => "리컴바이너",
        _ => "원본 코퍼스",
    }
}

fn source_info(id: &'static str, lines: &[Line]) -> SourceInfo {
    let mut counts: HashMap<&'static str, usize> = HashMap::new();
    for line in lines {
        for rule in &line.fired {
            *counts.entry(rule).or_default() += 1;
        }
    }
    let total = lines.len().max(1) as f64;
    let mut rules: Vec<RuleShare> = counts
        .into_iter()
        .map(|(rule, count)| RuleShare { rule, count, share: count as f64 / total })
        .collect();
    rules.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.rule.cmp(b.rule)));
    SourceInfo {
        id,
        label: source_label(id),
        pool: lines.len(),
        single_subject: lines.iter().filter(|l| l.single).count(),
        conflict_share: lines.iter().filter(|l| !l.fired.is_empty()).count() as f64 / total,
        rules,
    }
}

/// Recombined prompts with a random character pinned, varying what the wildcard expression
/// varies — expression, clothing, pose and framing — so the two generators do the same job.
fn recombined(
    corpus: &[CorpusLine],
    characters: &[String],
    exclude: &[String],
    n: usize,
    seed: u64,
    dict: Option<&TagDict>,
) -> Vec<SourcePrompt> {
    if corpus.is_empty() || characters.is_empty() || n == 0 {
        return Vec::new();
    }
    let mut rng = Rng(seed ^ 0x7ec0);
    let mut order: Vec<usize> = (0..corpus.len()).collect();
    shuffle(&mut order, &mut rng);
    let lines: Vec<String> =
        order.into_iter().take(RECOMBINE_CORPUS).map(|i| corpus[i].prompt.clone()).collect();

    let mut out = Vec::new();
    let rounds = n.div_ceil(PER_CHARACTER) * 2;
    for round in 0..rounds {
        if out.len() >= n {
            break;
        }
        let character = &characters[(rng.next_u64() % characters.len() as u64) as usize];
        let result = swap::recombine(
            lines.clone(),
            RecombineOptions {
                count: PER_CHARACTER as u32,
                seed: seed.wrapping_add(round as u64),
                vary: ["expression", "clothing", "pose", "composition"].map(String::from).to_vec(),
                pinned_character: split_prompt_tags(character),
                pin_policy: Default::default(),
                independent_donors: false,
                outfit_pieces: false,
                conflicts_enabled: true,
                disabled_rules: Vec::new(),
                enabled_extra_rules: Vec::new(),
                dedupe_corpus: true,
                replace_unclassified: true,
                keep_quality: false,
                exclude_tags: exclude.to_vec(),
                exclude_contains: Vec::new(),
                exclude_exceptions: Vec::new(),
                minor_tag_cap: 0,
                decolour: Default::default(),
                recolour: Default::default(),
                bindings: None,
            },
            dict,
        );
        for prompt in result.prompts {
            if out.len() < n {
                out.push(SourcePrompt { text: prompt.text, origin: character.clone() });
            }
        }
    }
    out
}

// ---------------------------------------------------------------------- building

pub fn build(inputs: &Inputs, dict: Option<&TagDict>, options: &BuildOptions) -> Plan {
    let exclude: HashSet<String> =
        options.exclude_tags.iter().map(|t| normalize_tag(t)).filter(|t| !t.is_empty()).collect();
    let mut rng = Rng(options.seed);

    let expression = pool("expression", &inputs.expression, options.sample_pool, &mut rng, dict, &exclude);
    let queue = pool("queue", &inputs.queue, options.sample_pool, &mut rng, dict, &exclude);
    let corpus_prompts: Vec<SourcePrompt> = inputs
        .corpus
        .iter()
        .map(|l| SourcePrompt { text: l.prompt.clone(), origin: l.source.clone() })
        .collect();
    let corpus = pool("corpus", &corpus_prompts, options.generator_prompts * 4, &mut rng, dict, &exclude);
    let recombined_prompts = recombined(
        &inputs.corpus,
        &inputs.characters,
        &options.exclude_tags,
        options.generator_prompts * 2,
        options.seed,
        dict,
    );
    let recombiner = pool("recombiner", &recombined_prompts, usize::MAX, &mut rng, dict, &exclude);

    let production: [(&'static str, &Vec<Line>); 2] = [("expression", &expression), ("queue", &queue)];
    let mut picker = Picker::default();
    for text in &options.existing_prompts {
        let set: HashSet<String> =
            decompose(&split_prompt_tags(text), dict).placed().map(|t| t.normalized.clone()).collect();
        let mut sorted: Vec<&str> = set.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        picker.used.insert(sorted.join(","));
        picker.accepted.push(set);
    }
    let mut drafts: Vec<Draft> = Vec::new();
    let mut units: Vec<UnitInfo> = Vec::new();
    let mut groups: Vec<GroupInfo> = Vec::new();
    let all_ids: Vec<&'static str> = conflicts::catalog().iter().map(|r| r.id).collect();

    // ------------------------------------------------------------ 1. rule effect
    for spec in CASES {
        let rule = conflicts::catalog().iter().find(|r| r.id == spec.rule).expect("a case names a real rule");
        let only_disabled: HashSet<String> = all_ids.iter().filter(|id| **id != spec.rule).map(|id| id.to_string()).collect();
        let only_extra: HashSet<String> = [spec.rule.to_string()].into_iter().collect();
        let without_disabled: HashSet<String> = [spec.rule.to_string()].into_iter().collect();
        let only = ResolveOptions { disabled: &only_disabled, enabled_extra: &only_extra, ..Default::default() };
        let without = ResolveOptions { disabled: &without_disabled, ..Default::default() };

        let matches_trigger = |line: &Line| {
            spec.trigger.is_none_or(|list| line.tags.iter().any(|t| list.contains(&t.normalized.as_str())))
        };
        let mut candidates = Vec::new();
        let mut prevalence = Vec::new();
        let mut eligible: Vec<(&'static str, Vec<usize>)> = Vec::new();
        for (source, lines) in production {
            if lines.is_empty() {
                continue;
            }
            let firing = lines.iter().filter(|l| l.fired.contains(&spec.rule) && matches_trigger(l)).count();
            prevalence.push(SourceValue { source, value: firing as f64 / lines.len() as f64 });
            let indices: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter(|(_, l)| l.single && l.fired.contains(&spec.rule) && matches_trigger(l))
                .map(|(i, _)| i)
                .collect();
            candidates.push(SourceValue { source, value: indices.len() as f64 });
            eligible.push((source, indices));
        }

        let want = spec.pairs * options.pairs_scale / 100;
        let per_source = want.div_ceil(eligible.len().max(1));
        let mut chosen: Vec<HashSet<String>> = Vec::new();
        let mut cursors: Vec<usize> = vec![0; eligible.len()];
        let mut taken_per_source: Vec<usize> = vec![0; eligible.len()];
        // Each source up to its share first, then whichever still has material fills the rest.
        for pass in 0..2 {
            for (s, (source, indices)) in eligible.iter().enumerate() {
                let lines = production.iter().find(|(id, _)| id == source).map(|(_, l)| *l).expect("source");
                while chosen.len() < want && (pass == 1 || taken_per_source[s] < per_source) {
                    let Some(&index) = indices.get(cursors[s]) else { break };
                    cursors[s] += 1;
                    let line = &lines[index];
                    let (kept, edits) = conflicts::resolve(line.tags.clone(), &only);
                    if edits.is_empty()
                        || !edit_keys(&line.tags, &without).is_empty()
                        || !edit_keys(&kept, &without).is_empty()
                    {
                        continue;
                    }
                    let b_set = tag_set(&kept);
                    let Some(focus) = focus_text(spec, rule, &kept) else { continue };
                    if chosen.iter().any(|c| jaccard(c, &line.set) >= NEAR_DUPLICATE) {
                        continue;
                    }
                    if !picker.free(line, &[&line.set, &b_set]) {
                        continue;
                    }
                    let pair = format!("{}#{}{:02}", spec.id, options.id_prefix, chosen.len() + 1);
                    let victims: Vec<String> = line.set.difference(&b_set).cloned().collect();
                    for (arm, keep, victims) in [("A", &line.set, victims), ("B", &b_set, Vec::new())] {
                        drafts.push(Draft {
                            unit: spec.id.to_string(),
                            group: spec.id.to_string(),
                            arm,
                            pair: Some(pair.clone()),
                            source,
                            origin: line.origin.clone(),
                            text: ordered_text(&line.written, keep),
                            focus: focus.clone(),
                            victims,
                        });
                    }
                    picker.take(line, vec![line.set.clone(), b_set]);
                    chosen.push(line.set.clone());
                    taken_per_source[s] += 1;
                }
            }
        }

        let trigger_label = spec.trigger.map(|t| t.join(" / ")).unwrap_or_default();
        groups.push(GroupInfo {
            id: spec.id.to_string(),
            label: spec.id.to_string(),
            question: spec.question.to_string(),
            levels: [OK_LABEL, spec.fail],
            note: spec.note.to_string(),
        });
        units.push(UnitInfo {
            id: spec.id.to_string(),
            study: "rule",
            label: if trigger_label.is_empty() { spec.rule.to_string() } else { format!("{} — {}", spec.rule, trigger_label) },
            group: spec.id.to_string(),
            rule: spec.rule,
            arms: vec![ArmInfo { id: "A", label: "규칙 적용 전" }, ArmInfo { id: "B", label: "규칙 적용 후" }],
            planned: chosen.len() * 2,
            candidates,
            prevalence,
            note: spec.note,
        });
    }

    // ------------------------------------------------------------ 2. all rules on/off
    groups.push(GroupInfo {
        id: "quality".to_string(),
        label: "전반적 품질".to_string(),
        question: QUALITY_QUESTION.to_string(),
        levels: [QUALITY_OK, QUALITY_FAIL],
        note: "규칙 on/off와 생성 방식 비교가 이 질문을 함께 씁니다. 무엇이 잘못됐는지 꼬집기 어려우면 그냥 쓸 수 있는지 없는지로만 판단하세요.".to_string(),
    });
    for (source, lines) in production {
        if lines.is_empty() {
            continue;
        }
        let unit = format!("pipeline.{source}");
        let conflicted: Vec<&Line> = lines.iter().filter(|l| !l.fired.is_empty()).collect();
        let mut count = 0;
        for line in &conflicted {
            if count >= options.pipeline_pairs {
                break;
            }
            let b_set = tag_set(&line.resolved);
            if !picker.free(line, &[&line.set, &b_set]) {
                continue;
            }
            count += 1;
            let pair = format!("{unit}#{}{count:02}", options.id_prefix);
            let victims: Vec<String> = line.set.difference(&b_set).cloned().collect();
            for (arm, keep, victims) in [("off", &line.set, victims), ("on", &b_set, Vec::new())] {
                drafts.push(Draft {
                    unit: unit.clone(),
                    group: "quality".to_string(),
                    arm,
                    pair: Some(pair.clone()),
                    source: line.source,
                    origin: line.origin.clone(),
                    text: ordered_text(&line.written, keep),
                    focus: String::new(),
                    victims,
                });
            }
            picker.take(line, vec![line.set.clone(), b_set]);
        }
        let share = conflicted.len() as f64 / lines.len() as f64;
        units.push(UnitInfo {
            id: unit.clone(),
            study: "pipeline",
            label: format!("규칙 전체 — {}", source_label(source)),
            group: "quality".to_string(),
            rule: "",
            arms: vec![ArmInfo { id: "off", label: "규칙 없음" }, ArmInfo { id: "on", label: "규칙 전체 적용" }],
            planned: count * 2,
            candidates: vec![SourceValue { source, value: conflicted.len() as f64 }],
            prevalence: vec![SourceValue { source, value: share }],
            note: "",
        });
    }

    // ------------------------------------------------------------ 3. generators
    let generator_pools: [(&'static str, &Vec<Line>); 4] = [
        ("expression", &expression),
        ("queue", &queue),
        ("recombiner", &recombiner),
        ("corpus", &corpus),
    ];
    let mut arms = Vec::new();
    let mut planned = 0;
    let mut candidates = Vec::new();
    for (arm, lines) in generator_pools {
        if lines.is_empty() {
            continue;
        }
        arms.push(ArmInfo { id: arm, label: source_label(arm) });
        candidates.push(SourceValue { source: arm, value: lines.len() as f64 });
        let mut count = 0;
        for line in lines.iter() {
            if count >= options.generator_prompts {
                break;
            }
            if !picker.free(line, &[&line.set]) {
                continue;
            }
            count += 1;
            drafts.push(Draft {
                unit: "generators".to_string(),
                group: "quality".to_string(),
                arm,
                pair: None,
                source: arm,
                origin: line.origin.clone(),
                // As generated: no rules on top, except those the recombiner runs itself.
                text: ordered_text(&line.written, &line.set),
                focus: String::new(),
                victims: Vec::new(),
            });
            picker.take(line, vec![line.set.clone()]);
        }
        planned += count;
    }
    units.push(UnitInfo {
        id: "generators".to_string(),
        study: "generators",
        label: "생성 방식 비교".to_string(),
        group: "quality".to_string(),
        rule: "",
        arms,
        planned,
        candidates,
        prevalence: Vec::new(),
        note: "",
    });

    let prompts: Vec<PlanPrompt> = drafts
        .into_iter()
        .enumerate()
        .map(|(i, d)| PlanPrompt {
            id: format!("{}{:04}", if options.id_prefix.is_empty() { "p" } else { &options.id_prefix }, i + 1),
            unit: d.unit,
            group: d.group,
            arm: d.arm,
            pair: d.pair,
            source: d.source,
            origin: d.origin,
            text: d.text,
            focus: d.focus,
            victims: d.victims,
        })
        .collect();

    let mut sources = Vec::new();
    for (id, lines) in [("expression", &expression), ("queue", &queue), ("recombiner", &recombiner), ("corpus", &corpus)] {
        if !lines.is_empty() {
            sources.push(source_info(id, lines));
        }
    }
    let fingerprint = prompts.iter().map(|p| p.text.as_str()).collect::<Vec<_>>().join("\n");
    Plan {
        id: format!("{:08x}", fnv(&fingerprint) as u32),
        title: "Conflict Rule Benchmark".to_string(),
        seed: options.seed,
        thresholds: Thresholds { alpha: 0.05, min_diff: 0.15, min_per_arm: 10, z: 1.96 },
        sources,
        groups,
        units,
        prompts,
        missing_wildcards: inputs.missing_wildcards.clone(),
    }
}

// ---------------------------------------------------------------------- outputs

/// One prompt per line for a batch loader, shuffled so an interrupted run does not leave
/// whole studies unrendered. The page identifies each render by the prompt stored in it.
pub fn prompt_file(plan: &Plan) -> String {
    let mut texts: Vec<&str> = plan.prompts.iter().map(|p| p.text.as_str()).collect();
    shuffle(&mut texts, &mut Rng(plan.seed ^ 0x5eed));
    texts.join("\n")
}

/// Script-safe JSON: `<` never appears raw, so neither `</script>` nor `<!--` in a prompt can
/// end the data block early.
fn embed(json: &str) -> String {
    json.replace('<', "\\u003c")
}

/// The scoring page, with a plan inside it — a fresh [`Plan`] or one merged as JSON.
pub fn render_html<T: Serialize>(plan: &T) -> String {
    let json = serde_json::to_string(plan).expect("a plan always serializes");
    SCORER_TEMPLATE.replacen("__BENCHMARK_DATA__", &embed(&json), 1)
}

/// The plan a scoring page carries, as JSON.
///
/// This is how a plan already being rendered is extended: the page is the record of exactly
/// which prompts went out, so the extension reads them from there rather than trusting a
/// rebuild to reproduce them.
///
/// Extending is done from the research harness (`tests::colour_stats::emit_benchmark`), not
/// from the app, so this and [`merge_into`] are built with the tests.
#[cfg(test)]
pub fn plan_from_html(html: &str) -> Result<serde_json::Value, String> {
    const OPEN: &str = "<script id=\"bench-data\" type=\"application/json\">";
    let start = html.find(OPEN).ok_or("the page holds no benchmark data")? + OPEN.len();
    let end = html[start..].find("</script>").ok_or("the benchmark data is not closed")? + start;
    serde_json::from_str(&html[start..end]).map_err(|e| format!("the benchmark data does not parse: {e}"))
}

/// Add an extension's prompts to an existing plan.
///
/// The existing plan keeps its id, so a page rebuilt from the merge still finds every score
/// already given in the browser. Units the extension adds to are topped up; any it
/// introduces are appended.
#[cfg(test)]
pub fn merge_into(mut base: serde_json::Value, extra: &Plan) -> Result<serde_json::Value, String> {
    let extra = serde_json::to_value(extra).map_err(|e| e.to_string())?;
    {
        let prompts = base
            .get_mut("prompts")
            .and_then(|p| p.as_array_mut())
            .ok_or("the base plan has no prompts")?;
        let ids: HashSet<String> =
            prompts.iter().filter_map(|p| p["id"].as_str().map(str::to_string)).collect();
        for prompt in extra["prompts"].as_array().cloned().unwrap_or_default() {
            if prompt["id"].as_str().is_some_and(|id| ids.contains(id)) {
                return Err(format!(
                    "prompt id {} is already in the base plan — build the extension with an id prefix",
                    prompt["id"]
                ));
            }
            prompts.push(prompt);
        }
    }
    let units = base
        .get_mut("units")
        .and_then(|u| u.as_array_mut())
        .ok_or("the base plan has no units")?;
    for unit in extra["units"].as_array().cloned().unwrap_or_default() {
        let added = unit["planned"].as_u64().unwrap_or(0);
        if added == 0 {
            continue;
        }
        match units.iter_mut().find(|u| u["id"] == unit["id"]) {
            Some(existing) => {
                let before = existing["planned"].as_u64().unwrap_or(0);
                existing["planned"] = (before + added).into();
            }
            None => units.push(unit),
        }
    }
    Ok(base)
}

/// Every unit in reading form, for checking by hand before generating.
pub fn review(plan: &Plan) -> String {
    let mut out = format!("# Benchmark review — {}\n\n", plan.id);
    if !plan.missing_wildcards.is_empty() {
        out.push_str(&format!("**unresolved wildcards:** {}\n\n", plan.missing_wildcards.join(", ")));
    }
    out.push_str("## Sources\n\n");
    for s in &plan.sources {
        let top: Vec<String> = s.rules.iter().take(6).map(|r| format!("{} {:.1}%", r.rule, r.share * 100.0)).collect();
        out.push_str(&format!(
            "- {} — {} prompts ({} single-subject), conflict in {:.0}%: {}\n",
            s.label,
            s.pool,
            s.single_subject,
            s.conflict_share * 100.0,
            top.join(", ")
        ));
    }
    for unit in &plan.units {
        out.push_str(&format!("\n## {} — {} ({} prompts)\n\n", unit.id, unit.label, unit.planned));
        let prompts: Vec<&PlanPrompt> = plan.prompts.iter().filter(|p| p.unit == unit.id).collect();
        let mut shown = 0;
        for p in &prompts {
            if shown >= 24 {
                out.push_str("- …\n");
                break;
            }
            let marked: Vec<String> = p
                .text
                .split(", ")
                .map(|t| if p.victims.contains(&normalize_tag(t)) { format!("**{t}**") } else { t.to_string() })
                .collect();
            out.push_str(&format!(
                "- `{}` {} · {}{} — {}\n",
                p.pair.as_deref().unwrap_or(&p.id),
                p.arm,
                p.source,
                if p.focus.is_empty() { String::new() } else { format!(" · focus `{}`", p.focus) },
                marked.join(", ")
            ));
            shown += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const VOCAB: &[&str] = &[
        "smile", "blush", "white shirt", "black skirt", "jacket", "collarbone", "bare shoulders",
        "ponytail", "twintails", "bangs", "sidelocks", "ahoge", "hand up", "arms behind back",
        "classroom", "window", "sky", "cloud", "tree", "flower", "bench", "sweater", "hoodie",
        "frills", "shorts", "belt", "school uniform", "cardigan", "pleated skirt", "long sleeves",
    ];

    fn vocab_line(n: u64, subject: &str) -> String {
        let mut rng = Rng(n.wrapping_mul(7919).wrapping_add(1));
        let mut picked: Vec<&str> = Vec::new();
        while picked.len() < 10 {
            let tag = VOCAB[(rng.next_u64() % VOCAB.len() as u64) as usize];
            if !picked.contains(&tag) {
                picked.push(tag);
            }
        }
        format!("{subject}, {}", picked.join(", "))
    }

    fn prompts(groups: &[(&str, usize)], offset: u64) -> Vec<SourcePrompt> {
        let mut out = Vec::new();
        let mut n = offset;
        for (subject, count) in groups {
            for _ in 0..*count {
                n += 1;
                out.push(SourcePrompt { text: vocab_line(n, subject), origin: format!("o{n}") });
            }
        }
        out
    }

    fn inputs() -> Inputs {
        Inputs {
            expression: prompts(
                &[
                    ("1girl, solo, closed eyes, blue eyes", 8),
                    ("1girl, solo, nude, white dress", 8),
                    ("1girl, solo, standing, sitting", 8),
                    ("1boy, 1girl, hetero, closed eyes, blue eyes", 6),
                    ("1girl, solo, boots, toes", 8),
                    ("1girl, solo, masterpiece, best quality", 20),
                ],
                0,
            ),
            queue: prompts(
                &[
                    ("1girl, solo, upper body, full body", 8),
                    ("1girl, solo, closed eyes, green eyes", 8),
                    ("1girl, solo, no panties", 8),
                    ("1girl, solo", 20),
                ],
                1000,
            ),
            corpus: (0..40)
                .map(|n| CorpusLine { source: format!("c{n}.png"), prompt: vocab_line(5000 + n, "1girl, solo, blue eyes, long hair") })
                .collect(),
            characters: vec!["1girl, pink hair, green eyes".to_string()],
            missing_wildcards: Vec::new(),
        }
    }

    fn options() -> BuildOptions {
        BuildOptions { seed: 3, pairs_scale: 8, pipeline_pairs: 4, generator_prompts: 4, sample_pool: 1000, ..Default::default() }
    }

    fn plan() -> Plan {
        build(&inputs(), None, &options())
    }

    fn tags(text: &str) -> HashSet<String> {
        text.split(", ").map(normalize_tag).collect()
    }

    fn placed(text: &str) -> Vec<PlacedTag> {
        decompose(&split_prompt_tags(text), None).placed().cloned().collect()
    }

    fn pairs<'p>(plan: &'p Plan, unit: &str) -> Vec<(&'p PlanPrompt, &'p PlanPrompt)> {
        let mut ids: Vec<&str> = plan.prompts.iter().filter(|p| p.unit == unit).filter_map(|p| p.pair.as_deref()).collect();
        ids.dedup();
        ids.into_iter()
            .map(|id| {
                let arm = |i: usize| plan.prompts.iter().filter(|p| p.pair.as_deref() == Some(id)).nth(i).unwrap();
                (arm(0), arm(1))
            })
            .collect()
    }

    #[test]
    fn a_rule_pair_is_that_one_rule_applied_to_a_real_single_subject_prompt() {
        let plan = plan();
        let all: Vec<&str> = conflicts::catalog().iter().map(|r| r.id).collect();
        let mut seen = 0;
        for case in CASES {
            for (a, b) in pairs(&plan, case.id) {
                seen += 1;
                let disabled: HashSet<String> = all.iter().filter(|id| **id != case.rule).map(|id| id.to_string()).collect();
                let (kept, _) = conflicts::resolve(placed(&a.text), &ResolveOptions { disabled: &disabled, ..Default::default() });
                assert_eq!(tag_set(&kept), tags(&b.text), "{}", a.pair.as_deref().unwrap());
                let (_, edits) = conflicts::resolve(placed(&a.text), &ResolveOptions::default());
                assert!(edits.iter().all(|e| e.rule_id == case.rule), "another rule fired on {}", a.text);
                assert!(!tags(&a.text).contains("hetero"), "{}", a.text);
                assert!(!a.victims.is_empty() && b.victims.is_empty());
            }
        }
        assert!(seen > 0);
    }

    #[test]
    fn the_focus_names_tags_both_arms_carry() {
        let plan = plan();
        for p in plan.prompts.iter().filter(|p| p.group != "quality") {
            assert!(!p.focus.is_empty(), "{} has no focus", p.id);
            for tag in p.focus.split(", ") {
                assert!(tags(&p.text).contains(&normalize_tag(tag)), "{tag} not in {}", p.text);
            }
        }
    }

    #[test]
    fn both_production_sources_feed_the_rule_study() {
        let plan = plan();
        let sources: HashSet<&str> = plan.prompts.iter().filter(|p| p.unit == "eyes.closed").map(|p| p.source).collect();
        assert!(sources.contains("expression") && sources.contains("queue"), "{sources:?}");
    }

    #[test]
    fn the_on_off_study_applies_every_rule() {
        let plan = plan();
        let mut seen = 0;
        for unit in ["pipeline.expression", "pipeline.queue"] {
            for (off, on) in pairs(&plan, unit) {
                seen += 1;
                assert_eq!((off.arm, on.arm), ("off", "on"));
                let (kept, edits) = conflicts::resolve(placed(&off.text), &ResolveOptions::default());
                assert!(!edits.is_empty());
                assert_eq!(tag_set(&kept), tags(&on.text));
            }
        }
        assert!(seen > 0);
    }

    #[test]
    fn generators_are_compared_as_generated() {
        let plan = plan();
        let unit = plan.units.iter().find(|u| u.id == "generators").unwrap();
        let arms: Vec<&str> = unit.arms.iter().map(|a| a.id).collect();
        for arm in ["expression", "queue", "corpus"] {
            assert!(arms.contains(&arm), "{arm} missing");
            let n = plan.prompts.iter().filter(|p| p.unit == "generators" && p.arm == arm).count();
            assert!(n > 0 && n <= 4, "{arm}: {n}");
        }
    }

    #[test]
    fn prevalence_is_measured_per_source() {
        let plan = plan();
        let expression = plan.sources.iter().find(|s| s.id == "expression").unwrap();
        assert!(expression.conflict_share > 0.0 && expression.conflict_share < 1.0);
        let queue = plan.sources.iter().find(|s| s.id == "queue").unwrap();
        assert!(queue.rules.iter().any(|r| r.rule == "framing.shot"));
    }

    #[test]
    fn boosters_never_reach_a_prompt_and_the_source_order_is_kept() {
        let plan = plan();
        for p in &plan.prompts {
            assert!(!tags(&p.text).contains("masterpiece"), "{}", p.text);
            assert!(!p.text.is_empty());
        }
        for (a, _) in pairs(&plan, "eyes.closed") {
            let order: Vec<&str> = a.text.split(", ").collect();
            let girl = order.iter().position(|t| *t == "1girl").unwrap();
            let eyes = order.iter().position(|t| *t == "closed eyes").unwrap();
            assert!(girl < eyes, "{}", a.text);
        }
    }

    #[test]
    fn no_prompt_can_be_mistaken_for_another() {
        let plan = plan();
        for x in &plan.prompts {
            for y in &plan.prompts {
                if x.id == y.id || (x.pair.is_some() && x.pair == y.pair) {
                    continue;
                }
                assert!(!tags(&x.text).is_subset(&tags(&y.text)), "{} sits inside {}", x.id, y.id);
            }
        }
        let file = prompt_file(&plan);
        assert_eq!(file.lines().collect::<HashSet<_>>().len(), plan.prompts.len());
    }

    #[test]
    fn a_named_girl_beside_a_wildcard_boy_is_two_people() {
        // A hololive block has no `1girl`; the wildcard's `1boy` is then the only count tag.
        assert!(!one_subject(&placed("nakiri ayame, medium breasts, closed eyes, 1boy, standing")));
        assert!(!one_subject(&placed("1girl, solo, closed eyes, hug from behind")));
        assert!(one_subject(&placed("hakos baelz, blue eyes, medium breasts, closed eyes")));
        assert!(one_subject(&placed("1girl, solo, closed eyes, blue eyes")));
        assert!(one_subject(&placed("1boy, solo, short hair, closed eyes")));
    }

    #[test]
    fn a_clothing_question_names_real_garments() {
        let b = placed("1girl, covered navel, clitoral hood, clothes lift, black socks, blue pleated skirt, shirt");
        assert_eq!(garments(&b), vec!["blue pleated skirt", "black socks"]);
    }

    fn extension(base: &Plan) -> Plan {
        build(
            &inputs(),
            None,
            &BuildOptions {
                existing_prompts: base.prompts.iter().map(|p| p.text.clone()).collect(),
                id_prefix: "x".to_string(),
                pairs_scale: 20,
                pipeline_pairs: 8,
                generator_prompts: 0,
                ..options()
            },
        )
    }

    #[test]
    fn an_extension_never_repeats_or_shadows_the_plan_it_extends() {
        let base = plan();
        let extra = extension(&base);
        assert!(!extra.prompts.is_empty(), "the synthetic corpus has room for more");
        for x in &extra.prompts {
            assert!(x.id.starts_with('x'), "{}", x.id);
            assert!(x.pair.as_deref().is_none_or(|p| p.contains("#x")), "{:?}", x.pair);
            for b in &base.prompts {
                let (tx, tb) = (tags(&x.text), tags(&b.text));
                assert!(!tx.is_subset(&tb) && !tb.is_subset(&tx), "{} shadows {}", x.id, b.id);
            }
        }
    }

    #[test]
    fn a_merged_plan_keeps_the_base_prompts_and_its_id() {
        let base = plan();
        let extra = extension(&base);
        let read_back = plan_from_html(&render_html(&base)).unwrap();
        assert_eq!(read_back["prompts"].as_array().unwrap().len(), base.prompts.len());
        let merged = merge_into(read_back, &extra).unwrap();
        assert_eq!(merged["id"], base.id.as_str());
        assert_eq!(merged["prompts"].as_array().unwrap().len(), base.prompts.len() + extra.prompts.len());
        for unit in &extra.units {
            let before = base.units.iter().find(|u| u.id == unit.id).map_or(0, |u| u.planned);
            let after = merged["units"]
                .as_array()
                .unwrap()
                .iter()
                .find(|u| u["id"] == unit.id.as_str())
                .map_or(0, |u| u["planned"].as_u64().unwrap() as usize);
            assert_eq!(after, before + unit.planned, "{}", unit.id);
        }
        // And the page still renders from the merged JSON.
        assert!(render_html(&merged).contains(&base.id));
        // An extension without a prefix would collide, and is refused rather than silently merged.
        assert!(merge_into(plan_from_html(&render_html(&base)).unwrap(), &base).is_err());
    }

    #[test]
    fn the_plan_is_reproducible() {
        assert_eq!(plan().id, plan().id);
        assert_eq!(prompt_file(&plan()), prompt_file(&plan()));
    }

    #[test]
    fn every_case_names_a_real_rule_and_can_be_asked() {
        let known: HashSet<&str> = conflicts::catalog().iter().map(|r| r.id).collect();
        for case in CASES {
            assert!(known.contains(case.rule), "{}", case.id);
            assert!(!case.fail.is_empty() && case.pairs > 0);
            if case.focus != Focus::Trigger || case.trigger.is_some() {
                continue;
            }
            panic!("{} asks about its trigger but has none", case.id);
        }
    }

    #[test]
    fn the_page_embeds_the_plan_without_breaking_out_of_its_script_block() {
        let mut plan = plan();
        plan.prompts[0].text.push_str(", </script><!--");
        let html = render_html(&plan);
        assert!(!html.contains("__BENCHMARK_DATA__"));
        assert!(html.contains(&plan.id));
        assert_eq!(html.matches("</script>").count(), SCORER_TEMPLATE.matches("</script>").count());
        assert!(!html.contains("<!--"));
    }
}
