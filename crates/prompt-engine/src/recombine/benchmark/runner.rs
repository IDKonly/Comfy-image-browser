//! Corpus/queue loading, prompt preparation, hoisted `PreparedCorpus` recombination, and plan builder.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::{
    ArmInfo, BuildOptions, CaseSpec, CorpusLine, Focus, GroupInfo, Inputs, Plan, PlanPrompt,
    RuleShare, SourceInfo, SourcePrompt, SourceValue, Thresholds, UnitInfo, CASES, MIN_TAGS,
    NEAR_DUPLICATE, OK_LABEL, PER_CHARACTER, QUALITY_FAIL, QUALITY_OK, QUALITY_QUESTION,
    QUEUE_SAMPLE, RECOMBINE_CORPUS,
};
use crate::recombine::conflicts::{self, Act, ConflictRule, ResolveOptions};
use crate::recombine::decompose::{decompose, PlacedTag};
use crate::recombine::lexicon::Component;
use crate::recombine::swap::{self, PreparedCorpus, RecombineOptions};
use crate::recombine::wildsample::{self, WildcardSet};
use crate::tagdict::{normalize_tag, TagDict};
use crate::traits::{sanitize_comfy_json, DefaultMetadataSource, MetadataSource};
use crate::workshop::facets;
use crate::workshop::utils::{split_prompt_tags, Rng};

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

/// Every prompt under a folder, with the image it came from, using an injected [`MetadataSource`].
pub fn read_corpus_with_source(folder: &str, metadata: &dyn MetadataSource) -> Vec<CorpusLine> {
    use rayon::prelude::*;
    image_files(folder)
        .par_iter()
        .filter_map(|path| {
            let prompt = metadata.read_metadata(path).ok()?.prompt_opt()?;
            Some(CorpusLine {
                source: path.to_string_lossy().into_owned(),
                prompt,
            })
        })
        .collect()
}

/// Every prompt under a folder, using [`DefaultMetadataSource`].
pub fn read_corpus(folder: &str) -> Vec<CorpusLine> {
    read_corpus_with_source(folder, &DefaultMetadataSource::default())
}

/// The prompts earlier renders were queued with, as they stood before any rule node.
pub fn read_queue_prompts_with_source(
    folder: &str,
    sample: usize,
    metadata: &dyn MetadataSource,
) -> Vec<SourcePrompt> {
    use rayon::prelude::*;
    let files = image_files(folder);
    let step = (files.len() / sample.max(1)).max(1);
    let picked: Vec<&PathBuf> = files.iter().step_by(step).collect();
    let texts: Vec<(String, String)> = picked
        .par_iter()
        .filter_map(|path| {
            let chunks = metadata.read_text_chunks(path).ok()?;
            let raw = chunks
                .iter()
                .find(|(k, _)| k == "prompt")
                .map(|(_, v)| v.as_str())?;
            let graph: serde_json::Value =
                serde_json::from_str(&sanitize_comfy_json(raw)).ok()?;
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
                out.push(SourcePrompt {
                    text: line.to_string(),
                    origin: path.clone(),
                });
            }
        }
    }
    out
}

/// The prompts earlier renders were queued with, using [`DefaultMetadataSource`].
pub fn read_queue_prompts(folder: &str, sample: usize) -> Vec<SourcePrompt> {
    read_queue_prompts_with_source(folder, sample, &DefaultMetadataSource::default())
}

/// Read everything the options point at using an injected [`MetadataSource`].
pub fn load_inputs_with_source(
    options: &BuildOptions,
    metadata: &dyn MetadataSource,
) -> Inputs {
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
            read_queue_prompts_with_source(&options.queue_folder, QUEUE_SAMPLE, metadata)
        },
        corpus: if options.corpus_folder.is_empty() {
            Vec::new()
        } else {
            read_corpus_with_source(&options.corpus_folder, metadata)
        },
        characters: wildsample::character_pool(&set, &options.character_files, options.seed),
        missing_wildcards,
    }
}

/// Read everything the options point at using [`DefaultMetadataSource`].
pub fn load_inputs(options: &BuildOptions) -> Inputs {
    load_inputs_with_source(options, &DefaultMetadataSource::default())
}

pub(crate) struct Line {
    source: &'static str,
    origin: String,
    written: Vec<String>,
    tags: Vec<PlacedTag>,
    set: HashSet<String>,
    key: String,
    single: bool,
    fired: Vec<&'static str>,
    resolved: Vec<PlacedTag>,
}

const NOT_ONE_SUBJECT: &[&str] = &[
    "solo focus",
    "multiple views",
    "comic",
    "4koma",
    "split screen",
    "reference sheet",
    "character sheet",
    "monochrome",
    "greyscale",
    "hetero",
    "yuri",
    "yaoi",
    "couple",
    "group",
    "multiple girls",
    "multiple boys",
    "multiple others",
    "chibi inset",
    "collage",
    "variations",
    "sex",
    "hug",
    "hug from behind",
    "kiss",
    "holding hands",
    "looking at another",
    "faceless male",
    "penis",
    "pov hands",
];

fn is_count_tag(t: &str) -> bool {
    t.chars().next().is_some_and(|c| c.is_ascii_digit())
        && ["girl", "girls", "boy", "boys", "other", "others"]
            .iter()
            .any(|s| t.ends_with(s))
}

pub(crate) fn one_subject(tags: &[PlacedTag]) -> bool {
    let names: Vec<&str> = tags.iter().map(|t| t.normalized.as_str()).collect();
    let counts: Vec<&str> = names.iter().copied().filter(|t| is_count_tag(t)).collect();
    let female = names
        .iter()
        .any(|t| t.ends_with("breasts") || *t == "flat chest" || t.ends_with(" girl"));
    counts.len() <= 1
        && counts
            .iter()
            .all(|c| ["1girl", "1boy", "1other"].contains(c))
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

pub(crate) fn shuffle<T>(items: &mut [T], rng: &mut Rng) {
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
    if union == 0 {
        1.0
    } else {
        shared as f64 / union as f64
    }
}

fn edit_keys(tags: &[PlacedTag], options: &ResolveOptions<'_>) -> Vec<(&'static str, String)> {
    let (_, edits) = conflicts::resolve(tags.to_vec(), options);
    let mut keys: Vec<(&'static str, String)> = edits
        .into_iter()
        .map(|e| (e.rule_id, normalize_tag(&e.tag)))
        .collect();
    keys.sort();
    keys
}

pub(crate) fn tag_set(tags: &[PlacedTag]) -> HashSet<String> {
    tags.iter().map(|t| t.normalized.clone()).collect()
}

pub(crate) fn garments(b: &[PlacedTag]) -> Vec<&str> {
    const NOT_A_GARMENT: &[&str] = &[
        "clitoral hood",
        "bandages",
        "bandaged hand",
        "bandaid",
        "hood up",
        "hood down",
    ];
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
            .filter(|t| {
                spec.trigger
                    .is_some_and(|list| list.contains(&t.normalized.as_str()))
            })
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
        .map(|(rule, count)| RuleShare {
            rule,
            count,
            share: count as f64 / total,
        })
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

/// Recombined prompts with a random character pinned, hoisting [`PreparedCorpus`] once outside
/// the per-round loop so `CoocIndex`, `Wardrobe`, and `Source` preparation are not rebuilt per round.
pub(crate) fn recombined(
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
    let lines: Vec<String> = order
        .into_iter()
        .take(RECOMBINE_CORPUS)
        .map(|i| corpus[i].prompt.clone())
        .collect();

    let mut options = RecombineOptions {
        count: PER_CHARACTER as u32,
        seed,
        vary: ["expression", "clothing", "pose", "composition"]
            .map(String::from)
            .to_vec(),
        pinned_character: Vec::new(),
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
    };
    let prepared = PreparedCorpus::build(&lines, &options, dict);

    let mut out = Vec::new();
    let rounds = n.div_ceil(PER_CHARACTER) * 2;
    for round in 0..rounds {
        if out.len() >= n {
            break;
        }
        let character = &characters[(rng.next_u64() % characters.len() as u64) as usize];
        options.seed = seed.wrapping_add(round as u64);
        options.pinned_character = split_prompt_tags(character);
        let result = swap::recombine_with_corpus(&prepared, &options, dict);
        for prompt in result.prompts {
            if out.len() < n {
                out.push(SourcePrompt {
                    text: prompt.text,
                    origin: character.clone(),
                });
            }
        }
    }
    out
}

pub fn build(inputs: &Inputs, dict: Option<&TagDict>, options: &BuildOptions) -> Plan {
    let exclude: HashSet<String> = options
        .exclude_tags
        .iter()
        .map(|t| normalize_tag(t))
        .filter(|t| !t.is_empty())
        .collect();
    let mut rng = Rng(options.seed);

    let expression = pool(
        "expression",
        &inputs.expression,
        options.sample_pool,
        &mut rng,
        dict,
        &exclude,
    );
    let queue = pool(
        "queue",
        &inputs.queue,
        options.sample_pool,
        &mut rng,
        dict,
        &exclude,
    );
    let corpus_prompts: Vec<SourcePrompt> = inputs
        .corpus
        .iter()
        .map(|l| SourcePrompt {
            text: l.prompt.clone(),
            origin: l.source.clone(),
        })
        .collect();
    let corpus = pool(
        "corpus",
        &corpus_prompts,
        options.generator_prompts * 4,
        &mut rng,
        dict,
        &exclude,
    );
    let recombined_prompts = recombined(
        &inputs.corpus,
        &inputs.characters,
        &options.exclude_tags,
        options.generator_prompts * 2,
        options.seed,
        dict,
    );
    let recombiner = pool(
        "recombiner",
        &recombined_prompts,
        usize::MAX,
        &mut rng,
        dict,
        &exclude,
    );

    let production: [(&'static str, &Vec<Line>); 2] =
        [("expression", &expression), ("queue", &queue)];
    let mut picker = Picker::default();
    for text in &options.existing_prompts {
        let set: HashSet<String> = decompose(&split_prompt_tags(text), dict)
            .placed()
            .map(|t| t.normalized.clone())
            .collect();
        let mut sorted: Vec<&str> = set.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        picker.used.insert(sorted.join(","));
        picker.accepted.push(set);
    }
    let mut drafts: Vec<Draft> = Vec::new();
    let mut units: Vec<UnitInfo> = Vec::new();
    let mut groups: Vec<GroupInfo> = Vec::new();
    let all_ids: Vec<&'static str> = conflicts::catalog().iter().map(|r| r.id).collect();

    // 1. rule effect
    for spec in CASES {
        let rule = conflicts::catalog()
            .iter()
            .find(|r| r.id == spec.rule)
            .expect("a case names a real rule");
        let only_disabled: HashSet<String> = all_ids
            .iter()
            .filter(|id| **id != spec.rule)
            .map(|id| id.to_string())
            .collect();
        let only_extra: HashSet<String> = [spec.rule.to_string()].into_iter().collect();
        let without_disabled: HashSet<String> = [spec.rule.to_string()].into_iter().collect();
        let only = ResolveOptions {
            disabled: &only_disabled,
            enabled_extra: &only_extra,
            ..Default::default()
        };
        let without = ResolveOptions {
            disabled: &without_disabled,
            ..Default::default()
        };

        let matches_trigger = |line: &Line| {
            spec.trigger.is_none_or(|list| {
                line.tags
                    .iter()
                    .any(|t| list.contains(&t.normalized.as_str()))
            })
        };
        let mut candidates = Vec::new();
        let mut prevalence = Vec::new();
        let mut eligible: Vec<(&'static str, Vec<usize>)> = Vec::new();
        for (source, lines) in production {
            if lines.is_empty() {
                continue;
            }
            let firing = lines
                .iter()
                .filter(|l| l.fired.contains(&spec.rule) && matches_trigger(l))
                .count();
            prevalence.push(SourceValue {
                source,
                value: firing as f64 / lines.len() as f64,
            });
            let indices: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter(|(_, l)| l.single && l.fired.contains(&spec.rule) && matches_trigger(l))
                .map(|(i, _)| i)
                .collect();
            candidates.push(SourceValue {
                source,
                value: indices.len() as f64,
            });
            eligible.push((source, indices));
        }

        let want = spec.pairs * options.pairs_scale / 100;
        let per_source = want.div_ceil(eligible.len().max(1));
        let mut chosen: Vec<HashSet<String>> = Vec::new();
        let mut cursors: Vec<usize> = vec![0; eligible.len()];
        let mut taken_per_source: Vec<usize> = vec![0; eligible.len()];
        for pass in 0..2 {
            for (s, (source, indices)) in eligible.iter().enumerate() {
                let lines = production
                    .iter()
                    .find(|(id, _)| id == source)
                    .map(|(_, l)| *l)
                    .expect("source");
                while chosen.len() < want && (pass == 1 || taken_per_source[s] < per_source) {
                    let Some(&index) = indices.get(cursors[s]) else {
                        break;
                    };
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
                    let Some(focus) = focus_text(spec, rule, &kept) else {
                        continue;
                    };
                    if chosen
                        .iter()
                        .any(|c| jaccard(c, &line.set) >= NEAR_DUPLICATE)
                    {
                        continue;
                    }
                    if !picker.free(line, &[&line.set, &b_set]) {
                        continue;
                    }
                    let pair = format!("{}#{}{:02}", spec.id, options.id_prefix, chosen.len() + 1);
                    let victims: Vec<String> = line.set.difference(&b_set).cloned().collect();
                    for (arm, keep, victims) in
                        [("A", &line.set, victims), ("B", &b_set, Vec::new())]
                    {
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
            label: if trigger_label.is_empty() {
                spec.rule.to_string()
            } else {
                format!("{} — {}", spec.rule, trigger_label)
            },
            group: spec.id.to_string(),
            rule: spec.rule,
            arms: vec![
                ArmInfo {
                    id: "A",
                    label: "규칙 적용 전",
                },
                ArmInfo {
                    id: "B",
                    label: "규칙 적용 후",
                },
            ],
            planned: chosen.len() * 2,
            candidates,
            prevalence,
            note: spec.note,
        });
    }

    // 2. all rules on/off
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
            arms: vec![
                ArmInfo {
                    id: "off",
                    label: "규칙 없음",
                },
                ArmInfo {
                    id: "on",
                    label: "규칙 전체 적용",
                },
            ],
            planned: count * 2,
            candidates: vec![SourceValue {
                source,
                value: conflicted.len() as f64,
            }],
            prevalence: vec![SourceValue {
                source,
                value: share,
            }],
            note: "",
        });
    }

    // 3. generators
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
        arms.push(ArmInfo {
            id: arm,
            label: source_label(arm),
        });
        candidates.push(SourceValue {
            source: arm,
            value: lines.len() as f64,
        });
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
            id: format!(
                "{}{:04}",
                if options.id_prefix.is_empty() {
                    "p"
                } else {
                    &options.id_prefix
                },
                i + 1
            ),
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
    for (id, lines) in [
        ("expression", &expression),
        ("queue", &queue),
        ("recombiner", &recombiner),
        ("corpus", &corpus),
    ] {
        if !lines.is_empty() {
            sources.push(source_info(id, lines));
        }
    }
    let fingerprint = prompts
        .iter()
        .map(|p| p.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Plan {
        id: format!("{:08x}", fnv(&fingerprint) as u32),
        title: "Conflict Rule Benchmark".to_string(),
        seed: options.seed,
        thresholds: Thresholds {
            alpha: 0.05,
            min_diff: 0.15,
            min_per_arm: 10,
            z: 1.96,
        },
        sources,
        groups,
        units,
        prompts,
        missing_wildcards: inputs.missing_wildcards.clone(),
    }
}
