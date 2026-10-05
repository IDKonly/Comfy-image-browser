//! What the two corpora actually dress people in.
//!
//! The recolourer weights its choices by `P(colour | garment)` drawn from the user's own
//! library, so which library it reads from is a real decision rather than a detail:
//!
//! - `896x1152` is near-raw danbooru harvest — ~20k lines, so every garment has a usable
//!   sample, but the colours are whatever danbooru's contributors happened to draw.
//! - `_Keep` is the user's own kept output — the palettes that actually rendered well, but
//!   only a few thousand images, so the tail garments have almost no sample. And it was
//!   selected on the *picture* being good, not the prompt being right.
//!
//! This prints both side by side per garment, with the sample size beside each, so the
//! blend can be chosen from what the numbers look like instead of from a guess.
//!
//! ```text
//! LEX_FOLDER    raw corpus                (required)
//! LEX_CORPUS    cache for it
//! LEX_FOLDER_B  curated corpus, e.g. output/_Keep
//! LEX_CORPUS_B  cache for that
//! COL_TOP       garments to list          (default 24)
//! ```

use crate::wildcard::recombine::colour::ColourStats;

use super::lexicon::{env, read_prompts};

/// The sample below which one corpus's opinion about a garment is not worth having.
const THIN: u32 = 30;

#[test]
fn colour_distributions() {
    let Some(folder) = env("LEX_FOLDER") else {
        println!("SKIP — set LEX_FOLDER (and ideally LEX_FOLDER_B) to compare colour taste");
        return;
    };
    let limit: usize = env("LEX_N").and_then(|s| s.parse().ok()).unwrap_or(usize::MAX);
    let top: usize = env("COL_TOP").and_then(|s| s.parse().ok()).unwrap_or(24);

    let raw = ColourStats::build(&read_prompts(&folder, limit, "LEX_CORPUS"));
    let keep = env("LEX_FOLDER_B")
        .map(|b| ColourStats::build(&read_prompts(&b, limit, "LEX_CORPUS_B")));

    println!("\n{:<14} {:>7}  {:<34} {:>7}  {}", "garment", "raw n", "raw favourites", "keep n", "keep favourites");
    println!("{}", "-".repeat(120));

    let show = |list: &[(&str, u32)]| -> String {
        list.iter()
            .take(3)
            .map(|(colour, n)| format!("{colour} {n}"))
            .collect::<Vec<_>>()
            .join(", ")
    };

    let mut thin_in_keep = 0;
    let mut disagreements = 0;
    let mut compared = 0;

    for (head, raw_list) in raw.heads().into_iter().take(top) {
        let raw_n: u32 = raw_list.iter().map(|(_, n)| n).sum();
        let (keep_n, keep_list) = match &keep {
            Some(k) => k
                .heads()
                .into_iter()
                .find(|(h, _)| *h == head)
                .map(|(_, list)| (list.iter().map(|(_, n)| n).sum::<u32>(), list))
                .unwrap_or((0, Vec::new())),
            None => (0, Vec::new()),
        };
        println!(
            "{head:<14} {raw_n:>7}  {:<34} {keep_n:>7}  {}",
            show(&raw_list),
            show(&keep_list)
        );
        if keep.is_some() {
            if keep_n < THIN {
                thin_in_keep += 1;
            } else {
                compared += 1;
                if raw_list.first().map(|(c, _)| *c) != keep_list.first().map(|(c, _)| *c) {
                    disagreements += 1;
                }
            }
        }
    }

    if keep.is_some() {
        println!(
            "\nOf the top {top} garments, {thin_in_keep} have fewer than {THIN} samples in the \
             curated corpus — for those it can only be a tie-breaker, not the source."
        );
        println!(
            "Of the {compared} with enough samples in both, the favourite colour differs on \
             {disagreements}."
        );
        println!(
            "\nReading: agreement means either corpus would do and the larger one is safer. \
             Disagreement is where the curated corpus is saying something the raw one cannot."
        );
    }
}


/// What the injection detector would report for a real folder.
///
/// The ranking that matters is not frequency — `1girl` is on 98% of this folder and is not an
/// injection — so this prints the component and post count beside each, which is what the UI
/// ranks on.
#[test]
fn injection_candidates() {
    let Some(folder) = env("LEX_FOLDER") else {
        println!("SKIP — set LEX_FOLDER to list injection candidates");
        return;
    };
    let dict = env("LEX_DICT")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|csv| crate::wildcard::tagdict::TagDict::parse(&csv));
    let limit: usize = env("LEX_N").and_then(|s| s.parse().ok()).unwrap_or(usize::MAX);
    let corpus = read_prompts(&folder, limit, "LEX_CORPUS");
    let total = corpus.len().max(1);

    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for line in &corpus {
        let mut seen = std::collections::HashSet::new();
        for tag in crate::wildcard::utils::split_prompt_tags(line) {
            let n = crate::wildcard::tagdict::normalize_tag(&tag);
            if !n.is_empty() && seen.insert(n.clone()) {
                *counts.entry(n).or_default() += 1;
            }
        }
    }
    let mut rows: Vec<(String, usize)> = counts
        .into_iter()
        .filter(|(_, n)| *n as f32 / total as f32 >= 0.85)
        .collect();
    rows.sort_by_key(|(t, n)| (std::cmp::Reverse(*n), t.clone()));

    println!();
    println!("{:<44} {:>7} {:<14} {:>12}", "tag", "share", "component", "posts");
    println!("{}", "-".repeat(82));
    for (tag, n) in rows {
        let posts = dict.as_ref().map_or(0, |d| d.classify(&tag).count);
        let component =
            crate::wildcard::recombine::lexicon::assign(&tag, dict.as_ref()).component.id();
        println!(
            "{tag:<44} {:>6.1}% {component:<14} {posts:>12}",
            n as f32 * 100.0 / total as f32
        );
    }
}

/// The workflow's own account of what it injects.
///
/// `LEX_FOLDER` (and optionally `LEX_FOLDER_B`) must point at folders of generated images.
#[test]
fn workflow_injection_nodes() {
    let Some(folder) = env("LEX_FOLDER") else {
        println!("SKIP — set LEX_FOLDER to read a folder's workflow");
        return;
    };
    let mut folders = vec![folder];
    if let Some(b) = env("LEX_FOLDER_B") {
        folders.push(b);
    }
    for folder in folders {
        println!("\n=== {folder} ===");
        let nodes =
            crate::wildcard::recombine::commands::recombine_workflow_injections(folder, true, 12);
        for node in nodes.iter().filter(|n| n.constant) {
            println!(
                "  FIXED   [{}] {:<24} {}",
                node.id,
                if node.title.is_empty() { &node.class_type } else { &node.title },
                node.text.chars().take(110).collect::<String>()
            );
        }
        for node in nodes.iter().filter(|n| !n.constant) {
            println!(
                "  varies  [{}] {:<24} {}",
                node.id,
                if node.title.is_empty() { &node.class_type } else { &node.title },
                node.text.chars().take(80).collect::<String>()
            );
        }
    }
}

/// Write the rules file the ComfyUI node would receive, for inspection.
///
/// `EXPORT_OUT` names the file; `EXPORT_MODE=compact` and `EXPORT_COLOURS=all` switch modes.
#[test]
fn emit_rules_file() {
    let Some(out) = env("EXPORT_OUT") else {
        println!("SKIP — set EXPORT_OUT to write the node's rules file");
        return;
    };
    use crate::wildcard::recombine::export::{
        export, ColourSource, Dialect, ExportOptions, Mode, OnUnexportable,
    };
    let dict = env("LEX_DICT")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|csv| crate::wildcard::tagdict::TagDict::parse(&csv));
    let options = ExportOptions {
        dialect: if env("EXPORT_DIALECT").as_deref() == Some("legacy") {
            Dialect::Legacy
        } else {
            Dialect::Extended
        },
        mode: if env("EXPORT_MODE").as_deref() == Some("compact") {
            Mode::Compact
        } else {
            Mode::Explicit
        },
        colours: if env("EXPORT_COLOURS").as_deref() == Some("all") {
            ColourSource::All
        } else {
            ColourSource::DictValidated
        },
        on_unexportable: OnUnexportable::Degrade,
        min_tag_count: 500,
        include_disabled: false,
        include_comments: true,
        disabled_rules: Vec::new(),
    };
    let result = export(
        crate::wildcard::recombine::conflicts::catalog(),
        &options,
        dict.as_ref(),
    );
    println!(
        "{} rules, {} rule lines, {} skipped",
        result.rules_written,
        result.lines,
        result.skipped.len()
    );
    for s in &result.skipped {
        println!("  skipped {:<24} {}", s.id, s.reason);
    }
    std::fs::write(&out, &result.text).expect("write");
    println!("wrote {out}");
}

/// Build the benchmark from real generation.
///
/// ```text
/// BENCH_OUT         output directory                                     (required)
/// BENCH_WILDCARDS   Impact Pack wildcard folder                          (required)
/// BENCH_EXPRESSION  file holding the wildcard expression                  (required)
/// BENCH_CHARACTERS  character wildcards   (default: premadeCharicter,hololive_wildcard)
/// BENCH_QUEUE       renders whose Text Queue Line holds earlier prompts
/// LEX_FOLDER        corpus folder, for the recombiner and corpus arms
/// BENCH_CORPUS      cache: one `source<TAB>prompt` per line
/// LEX_DICT          danbooru.csv
/// BENCH_SEED                                   (default 42)
/// BENCH_SCALE       percent of each case's pair target  (default 100)
/// BENCH_PIPELINE    on/off pairs per source     (default 120)
/// BENCH_GENERATORS  prompts per generator       (default 100)
/// BENCH_POOL        prompts drawn per source    (default 6000)
/// BENCH_EXCLUDE     extra tags to strip   (default: simple background)
/// BENCH_EXTEND      an existing benchmark.html to add prompts to; writes prompts_extra.txt
///                   and a merged benchmark.html that keeps the original's id and scores
/// BENCH_ID_PREFIX   id prefix for the extension's prompts (default: x)
/// ```
#[test]
fn emit_benchmark() {
    use crate::wildcard::recombine::benchmark::{self, BuildOptions, CorpusLine, Inputs, SourcePrompt};
    use crate::wildcard::recombine::wildsample::{self, WildcardSet};

    let (Some(dir), Some(wildcards), Some(expression_file)) =
        (env("BENCH_OUT"), env("BENCH_WILDCARDS"), env("BENCH_EXPRESSION"))
    else {
        println!("SKIP — set BENCH_OUT, BENCH_WILDCARDS and BENCH_EXPRESSION to build the benchmark");
        return;
    };
    let number = |key: &str, default: usize| env(key).and_then(|s| s.parse().ok()).unwrap_or(default);
    let list = |value: String| -> Vec<String> {
        value.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
    };
    let expression = std::fs::read_to_string(&expression_file).expect("read the expression file");
    let mut options = BuildOptions {
        seed: env("BENCH_SEED").and_then(|s| s.parse().ok()).unwrap_or(42),
        wildcard_dir: wildcards.clone(),
        expression: expression.trim_start_matches('\u{feff}').trim().to_string(),
        character_files: env("BENCH_CHARACTERS").map(list).unwrap_or_else(|| BuildOptions::default().character_files),
        queue_folder: env("BENCH_QUEUE").unwrap_or_default(),
        corpus_folder: env("LEX_FOLDER").unwrap_or_default(),
        sample_pool: number("BENCH_POOL", 6000),
        pairs_scale: number("BENCH_SCALE", 100),
        pipeline_pairs: number("BENCH_PIPELINE", 120),
        generator_prompts: number("BENCH_GENERATORS", 100),
        exclude_tags: list(env("BENCH_EXCLUDE").unwrap_or_else(|| "simple background".to_string())),
        existing_prompts: Vec::new(),
        id_prefix: String::new(),
    };
    let dict = env("LEX_DICT")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|csv| crate::wildcard::tagdict::TagDict::parse(&csv));

    let extend = env("BENCH_EXTEND").map(|path| {
        let html = std::fs::read_to_string(&path).expect("read the page to extend");
        benchmark::plan_from_html(&html).expect("the page holds a plan")
    });
    if let Some(base) = &extend {
        options.existing_prompts = base["prompts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p["text"].as_str().map(str::to_string))
            .collect();
        options.id_prefix = env("BENCH_ID_PREFIX").unwrap_or_else(|| "x".to_string());
        println!("extending a plan of {} prompts", options.existing_prompts.len());
    }

    let set = WildcardSet::load(std::path::Path::new(&wildcards));
    let (sampled, missing) = wildsample::sample_prompts(
        &set,
        &options.expression,
        &options.character_files,
        options.sample_pool,
        options.seed,
    );
    if !missing.is_empty() {
        println!("UNRESOLVED wildcards: {missing:?}");
    }
    let queue = if options.queue_folder.is_empty() {
        Vec::new()
    } else {
        benchmark::read_queue_prompts(&options.queue_folder, 400)
    };
    println!("expression: {} samples · queue: {} distinct prompts", sampled.len(), queue.len());

    let corpus: Vec<CorpusLine> = if options.corpus_folder.is_empty() {
        Vec::new()
    } else {
        let cache = env("BENCH_CORPUS");
        let cached: Option<Vec<CorpusLine>> = cache
            .as_deref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .filter(|text| !text.trim().is_empty())
            .map(|text| {
                text.lines()
                    .filter_map(|l| {
                        let (source, prompt) = l.split_once('\t')?;
                        Some(CorpusLine { source: source.to_string(), prompt: prompt.to_string() })
                    })
                    .collect()
            });
        match cached {
            Some(lines) => lines,
            None => {
                let lines = benchmark::read_corpus(&options.corpus_folder);
                if let Some(path) = &cache {
                    // Newlines and tabs are tag separators to the splitter, so a comma keeps the
                    // meaning while keeping one prompt per line.
                    let body: String = lines
                        .iter()
                        .map(|l| format!("{}\t{}\n", l.source, l.prompt.replace(['\n', '\r', '\t'], ",")))
                        .collect();
                    let _ = std::fs::write(path, body);
                }
                lines
            }
        }
    };
    if !options.corpus_folder.is_empty() {
        for node in crate::wildcard::recombine::commands::recombine_workflow_injections(options.corpus_folder.clone(), true, 24) {
            if node.constant && !node.negative {
                options.exclude_tags.extend(node.tags);
            }
        }
    }
    println!("corpus: {} prompts", corpus.len());

    let inputs = Inputs {
        expression: sampled.into_iter().map(|(text, origin)| SourcePrompt { text, origin }).collect(),
        queue,
        corpus,
        characters: wildsample::character_pool(&set, &options.character_files, options.seed),
        missing_wildcards: missing,
    };
    let plan = benchmark::build(&inputs, dict.as_ref(), &options);

    std::fs::create_dir_all(&dir).expect("create dir");
    let write = |name: &str, body: String| {
        std::fs::write(format!("{dir}/{name}"), body).expect("write");
    };
    match extend {
        Some(base) => {
            let merged = benchmark::merge_into(base, &plan).expect("merge the extension");
            write("prompts_extra.txt", benchmark::prompt_file(&plan));
            write("benchmark.html", benchmark::render_html(&merged));
            write("review_extra.md", benchmark::review(&plan));
        }
        None => {
            write("prompts.txt", benchmark::prompt_file(&plan));
            write("benchmark.html", benchmark::render_html(&plan));
            write("review.md", benchmark::review(&plan));
        }
    }

    println!("\nbenchmark {} — {} prompts", plan.id, plan.prompts.len());
    for s in &plan.sources {
        let top: Vec<String> = s.rules.iter().take(5).map(|r| format!("{} {:.1}%", r.rule, r.share * 100.0)).collect();
        println!("  source {:<11} {:>5} prompts, conflict {:>4.1}%: {}", s.id, s.pool, s.conflict_share * 100.0, top.join(", "));
    }
    for unit in &plan.units {
        let candidates: Vec<String> = unit.candidates.iter().map(|c| format!("{} {}", c.source, c.value)).collect();
        println!("  unit {:<22} {:>4} prompts   candidates: {}", unit.id, unit.planned, candidates.join(", "));
    }
    println!("wrote to {dir}");
}

/// How often each conflict rule fires on a file of prompts, one per line.
///
/// The benchmark measures what a rule does *when* it fires; this measures how often that is in
/// a real generator's output, which is the other half of how much the rule is worth.
///
/// ```text
/// PREVALENCE_FILE  prompts, one per line   (required)
/// LEX_DICT         danbooru.csv
/// ```
#[test]
fn rule_prevalence() {
    use crate::wildcard::recombine::conflicts::{catalog, resolve, ResolveOptions};
    use crate::wildcard::recombine::decompose::decompose_line;

    let Some(path) = env("PREVALENCE_FILE") else {
        println!("SKIP — set PREVALENCE_FILE to count rule firings");
        return;
    };
    let dict = env("LEX_DICT")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|csv| crate::wildcard::tagdict::TagDict::parse(&csv));
    let text = std::fs::read_to_string(&path).expect("read prompts");
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();

    let mut fired: std::collections::HashMap<&str, (usize, Vec<String>)> = std::collections::HashMap::new();
    let mut any = 0usize;
    for line in &lines {
        let tags = decompose_line(line, dict.as_ref()).placed().cloned().collect();
        let (_, edits) = resolve(tags, &ResolveOptions::default());
        if !edits.is_empty() {
            any += 1;
        }
        let mut rules: Vec<&str> = edits.iter().map(|e| e.rule_id).collect();
        rules.sort_unstable();
        rules.dedup();
        for rule in rules {
            let entry = fired.entry(rule).or_default();
            entry.0 += 1;
            if entry.1.len() < 2 {
                let dropped: Vec<&str> = edits.iter().filter(|e| e.rule_id == rule).map(|e| e.tag.as_str()).collect();
                entry.1.push(dropped.join(", "));
            }
        }
    }

    println!(
        "{} prompts, {} with at least one conflict ({:.0}%)",
        lines.len(),
        any,
        super::lexicon::pct(any, lines.len())
    );
    for rule in catalog() {
        if let Some((n, examples)) = fired.get(rule.id) {
            println!(
                "  {:<26} {:>4} ({:>3.0}%)  dropped: {}",
                rule.id,
                n,
                super::lexicon::pct(*n, lines.len()),
                examples.join(" | ")
            );
        }
    }
}

/// What the already-culled library says, and the prompts that would settle the rest.
///
/// No scoring page and no questions: the `_Keep` and `_Trash` folders the user's own culling
/// produced are the labels. Writes the screen, and a round of trial prompts to render next.
///
/// ```text
/// PREF_DB      the library database; reads the whole history instead of walking folders
/// PREF_ROOTS   folders to walk, ';' separated   (required unless PREF_DB is set)
/// PREF_EXCLUDE folder substrings to skip        (default: tag screening)
/// PREF_OUT     where to write                   (default: the first root)
/// PREF_BUDGET  renders the next round may cost  (default 800)
/// PREF_CACHE   json to read the walk from, or write it to
/// PREF_TRIAL   a previous trial.json to read back
/// PREF_RENDERED  the folder that trial was rendered into
/// LEX_DICT     danbooru.csv
/// ```
#[test]
fn emit_preference() {
    use crate::wildcard::recombine::boilerplate::Boilerplate;
    use crate::wildcard::recombine::preference;

    let database = env("PREF_DB");
    let Some(roots) = env("PREF_ROOTS") else {
        println!("SKIP — set PREF_ROOTS to read the culled folders");
        return;
    };
    let roots: Vec<String> =
        roots.split(';').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
    let exclude: Vec<String> = env("PREF_EXCLUDE")
        .unwrap_or_else(|| "tag screening".to_string())
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let budget: usize = env("PREF_BUDGET").and_then(|s| s.parse().ok()).unwrap_or(800);
    let out = env("PREF_OUT").unwrap_or_else(|| roots[0].clone());
    let dict = env("LEX_DICT")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|csv| crate::wildcard::tagdict::TagDict::parse(&csv));

    // Reading the library takes a while; the screen takes a second. The cache keeps the
    // learned block beside the observations, because reading a round back needs the same one.
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Cached {
        boilerplate: Vec<String>,
        observations: Vec<preference::Observation>,
    }
    let cache = env("PREF_CACHE");
    let cached = cache
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|j| serde_json::from_str::<Cached>(&j).ok());
    let (observations, boiler) = match cached {
        Some(c) => {
            println!("read {} judged prompts from the cache", c.observations.len());
            (c.observations, Boilerplate::from_list(c.boilerplate))
        }
        None => {
            let (read, boiler) = match &database {
                Some(db) => preference::read_history(db, &roots, &exclude, dict.as_ref())
                    .expect("read the library"),
                None => {
                    // Without the database the folders are all there is to learn the block from.
                    let first = preference::read_labels(&roots, dict.as_ref(), &Boilerplate::default());
                    let prompts: Vec<String> = first
                        .iter()
                        .map(|o| o.style.iter().chain(&o.written).cloned().collect::<Vec<_>>().join(", "))
                        .collect();
                    let boiler = Boilerplate::learn(prompts.iter().map(String::as_str), dict.as_ref());
                    (preference::read_labels(&roots, dict.as_ref(), &boiler), boiler)
                }
            };
            println!("{} renders", read.len());
            let read = preference::fold(read);
            if let Some(path) = &cache {
                let body = Cached { boilerplate: boiler.learned.clone(), observations: read };
                let _ = std::fs::write(path, serde_json::to_string(&body).expect("serialize"));
                (body.observations, boiler)
            } else {
                (read, boiler)
            }
        }
    };
    println!("the workflows' block, as learned: {}", boiler.learned.join(", "));

    let ledger = preference::Ledger::build(observations);
    if ledger.is_empty() {
        println!("no judged renders under {}", roots.join(", "));
        return;
    }
    let repeats = ledger.consistency();
    println!(
        "{} generations of {} prompts, {} of the prompts kept; {} strata, {} comparable \
         ({} prompts); repeated prompts {} of which {} mixed (chance would give {:.0})",
        ledger.renders(),
        ledger.len(),
        ledger.kept(),
        ledger.strata(),
        ledger.informative(),
        ledger.comparable(),
        repeats.repeated,
        repeats.mixed,
        repeats.expected,
    );

    let tags = preference::tag_effects(&ledger);
    let rules = preference::rule_effects(&ledger, dict.as_ref());
    // The Workshop filter's dislikes, when the app's settings are given.
    let avoided = env("PREF_SETTINGS")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|j| serde_json::from_str::<serde_json::Value>(&j).ok())
        .and_then(|v| {
            serde_json::from_value::<crate::wildcard::types::WildcardFilter>(v.get("workshop_filter")?.clone()).ok()
        })
        .map(|filter| {
            let library: Vec<&std::collections::BTreeSet<String>> =
                ledger.observations.iter().map(|o| &o.tags).collect();
            crate::wildcard::recombine::avoid::from_filter(&filter, dict.as_ref(), &library)
        })
        .unwrap_or_default();
    println!("avoiding {} tags and {} patterns from the Workshop filter", avoided.exact.len(), avoided.partial.len());
    let trial = preference::propose(&ledger, &rules, &tags, budget, dict.as_ref(), &avoided);

    // A round that has come back. Read only from the folder it was rendered into: a cell's
    // text is a real prompt, and the whole library would match cells to older renders.
    let measured = match (env("PREF_TRIAL"), env("PREF_RENDERED")) {
        (Some(path), Some(folder)) => {
            let json = std::fs::read_to_string(&path).expect("read the trial");
            let last: preference::Trial = serde_json::from_str(&json).expect("parse the trial");
            let done = preference::Ledger::build(preference::read_labels(
                &[folder],
                dict.as_ref(),
                &boiler,
            ));
            println!("reading round {} back from {} judged renders", last.id, done.len());
            let found = preference::measure(&last, &done);
            let blocks: usize = found.iter().map(|m| m.blocks).sum();
            if blocks == 0 {
                println!(
                    "  none of the {} cells matched a render; the renders' quality block has to \
                     be one this library taught, and LEX_DICT the dictionary the round was built \
                     with",
                    last.cells.len()
                );
            }
            found
        }
        _ => Vec::new(),
    };

    std::fs::create_dir_all(&out).expect("create the output folder");
    let write = |name: &str, body: String| {
        std::fs::write(std::path::Path::new(&out).join(name), body).expect("write");
    };
    write("preference.md", preference::report(&ledger, &rules, &tags, &measured, &trial));
    write("trial.txt", trial.prompt_file());
    write("trial.json", serde_json::to_string_pretty(&trial).expect("serialize the trial"));
    write("boilerplate.txt", boiler.learned.join("\n") + "\n");
    println!("wrote preference.md, trial.txt, trial.json, boilerplate.txt to {out}");
}
