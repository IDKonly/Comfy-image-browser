//! A benchmark for the conflict rules and the prompt generators, scored in a browser.

use serde::{Deserialize, Serialize};

pub mod html;
pub mod runner;

#[cfg(test)]
mod tests;

pub use html::{
    merge_into, plan_from_html, prompt_file, render_html, review, SCORER_TEMPLATE,
};
pub use runner::{
    build, load_inputs, load_inputs_with_source, read_corpus, read_corpus_with_source,
    read_queue_prompts, read_queue_prompts_with_source,
};

pub(crate) const MIN_TAGS: usize = 6;
/// Two prompts sharing this much of their tags are the same prompt for a unit's purposes.
pub(crate) const NEAR_DUPLICATE: f64 = 0.6;
/// Renders to open when collecting queue text.
pub(crate) const QUEUE_SAMPLE: usize = 400;
/// Corpus lines handed to the recombiner.
pub(crate) const RECOMBINE_CORPUS: usize = 8000;
pub(crate) const PER_CHARACTER: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Focus {
    Trigger,
    Clothing,
    Footwear,
    Kept,
}

pub(crate) struct CaseSpec {
    pub(crate) id: &'static str,
    pub(crate) rule: &'static str,
    pub(crate) trigger: Option<&'static [&'static str]>,
    pub(crate) focus: Focus,
    pub(crate) question: &'static str,
    pub(crate) fail: &'static str,
    pub(crate) pairs: usize,
    pub(crate) note: &'static str,
}

pub(crate) const CASES: &[CaseSpec] = &[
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

pub(crate) const QUALITY_QUESTION: &str = "이 이미지를 그대로 쓸 수 있나요?";
pub(crate) const QUALITY_OK: &str = "그대로 쓸 만함";
pub(crate) const QUALITY_FAIL: &str = "버리거나 다시 뽑을 이미지";
pub(crate) const OK_LABEL: &str = "질문대로 그려짐";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildOptions {
    #[serde(default)]
    pub seed: u64,
    #[serde(default)]
    pub wildcard_dir: String,
    #[serde(default)]
    pub expression: String,
    #[serde(default = "default_character_files")]
    pub character_files: Vec<String>,
    #[serde(default)]
    pub queue_folder: String,
    #[serde(default)]
    pub corpus_folder: String,
    #[serde(default = "default_pool")]
    pub sample_pool: usize,
    #[serde(default = "default_scale")]
    pub pairs_scale: usize,
    #[serde(default = "default_pipeline")]
    pub pipeline_pairs: usize,
    #[serde(default = "default_generators")]
    pub generator_prompts: usize,
    #[serde(default)]
    pub exclude_tags: Vec<String>,
    #[serde(default)]
    pub existing_prompts: Vec<String>,
    #[serde(default)]
    pub id_prefix: String,
}

fn default_character_files() -> Vec<String> {
    vec![
        "premadeCharicter".to_string(),
        "hololive_wildcard".to_string(),
    ]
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
    pub origin: String,
}

pub struct CorpusLine {
    pub source: String,
    pub prompt: String,
}

/// Everything the builder reads, already loaded, so the build itself is a pure function.
#[derive(Default)]
pub struct Inputs {
    pub expression: Vec<SourcePrompt>,
    pub queue: Vec<SourcePrompt>,
    pub corpus: Vec<CorpusLine>,
    pub characters: Vec<String>,
    pub missing_wildcards: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Thresholds {
    pub alpha: f64,
    pub min_diff: f64,
    pub min_per_arm: usize,
    pub z: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleShare {
    pub rule: &'static str,
    pub count: usize,
    pub share: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub pool: usize,
    pub single_subject: usize,
    pub conflict_share: f64,
    pub rules: Vec<RuleShare>,
}

/// One scoring queue: every image in it is asked the same question.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupInfo {
    pub id: String,
    pub label: String,
    pub question: String,
    pub levels: [&'static str; 2],
    pub note: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArmInfo {
    pub id: &'static str,
    pub label: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceValue {
    pub source: &'static str,
    pub value: f64,
}

/// One comparison: the arms whose scores are set against each other.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnitInfo {
    pub id: String,
    pub study: &'static str,
    pub label: String,
    pub group: String,
    pub rule: &'static str,
    pub arms: Vec<ArmInfo>,
    pub planned: usize,
    pub candidates: Vec<SourceValue>,
    pub prevalence: Vec<SourceValue>,
    pub note: &'static str,
}

#[derive(Debug, Clone, Serialize)]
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
    pub focus: String,
    pub victims: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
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

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            alpha: 0.05,
            min_diff: 0.15,
            min_per_arm: 10,
            z: 1.96,
        }
    }
}
