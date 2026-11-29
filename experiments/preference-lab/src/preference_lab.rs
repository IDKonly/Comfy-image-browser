//! A local page for the keep/drop study, so a round does not need a test runner and a line of
//! environment variables.
//!
//! Started by the `preference-lab` binary, it serves one page on localhost and opens it. The
//! page does three things, in the order they are done in practice: read the library, make the
//! next round, and read a rendered round back. Everything it makes goes into one workspace
//! folder beside the library database, one subfolder per round, so a round can be read back
//! days later without remembering where its files went.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::{
    extract::{Path as UrlPath, State},
    http::{header, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};

use tauri_app_lib::wildcard::recombine::avoid::{self, Avoided};
use tauri_app_lib::wildcard::recombine::boilerplate::Boilerplate;
use tauri_app_lib::wildcard::recombine::preference::{self, Effect, Ledger, Observation, Outcome, Trial, Verdict};
use tauri_app_lib::wildcard::recombine::screen::{self, Candidate};
use tauri_app_lib::wildcard::recombine::solo;
use tauri_app_lib::wildcard::tagdict::TagDict;
use tauri_app_lib::wildcard::types::WildcardFilter;

const PAGE: &str = include_str!("preference_lab.html");
/// What renders an automatic round and has the tagger judge it. Written out next to the rounds
/// when a run starts, so the script that runs is always the one this build was made with.
const RUNNER: &str = include_str!("../../py/auto_screen.py");
/// Stage 0 of the conflict screen: the library, tagged and read, with no rendering. The same
/// way as the runner, written out when a run starts.
const SCREENER: &[(&str, &str)] = &[
    ("library_screen.py", include_str!("../../py/library_screen.py")),
    ("library_tag.py", include_str!("../../py/library_tag.py")),
    ("library_conflicts.py", include_str!("../../py/library_conflicts.py")),
];
/// ComfyUI's address. The lab queues automatic rounds there directly.
const COMFY_URL: &str = "http://127.0.0.1:8188";
const FIRST_PORT: u16 = 4417;
/// The pictures the study reads unless `--library` says otherwise.
const DEFAULT_LIBRARY: &str = "ComfyUI/output";

/// Where the app keeps its database, dictionary and settings.
fn app_data() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("com.kill9.comfyview")
}

struct Paths {
    db: PathBuf,
    dict: PathBuf,
    /// The app's settings, for the Workshop filter the user maintains.
    settings: PathBuf,
    workspace: PathBuf,
    /// Which pictures count as the study's library: those whose path holds one of these.
    /// `--library <fragment>` (repeatable) replaces the default, ComfyUI's output folder.
    library: Vec<String>,
}

impl Paths {
    fn locate() -> Self {
        let data = app_data();
        Paths {
            db: data.join(".image_manager_v2.db"),
            dict: data.join("tags").join("danbooru.csv"),
            settings: data.join(".settings.json"),
            workspace: data.join("preference-lab"),
            library: vec![DEFAULT_LIBRARY.to_string()],
        }
    }
    fn cache(&self) -> PathBuf {
        self.workspace.join("history.json")
    }
    fn rounds(&self) -> PathBuf {
        self.workspace.join("rounds")
    }
    /// Stage 0's scripts, its tagged table, its status and its reading.
    fn stage0(&self) -> PathBuf {
        self.workspace.join("stage0")
    }
    /// The lab's own settings: for now, which picture's workflow automatic rounds render with.
    fn lab_settings(&self) -> PathBuf {
        self.workspace.join("lab.json")
    }
}

/// The library as last read, kept in memory so making a round does not reread it.
#[derive(Serialize, Deserialize)]
struct Cached {
    #[serde(default)]
    saved_at: String,
    boilerplate: Vec<String>,
    observations: Vec<Observation>,
}

struct Lab {
    paths: Paths,
    dict: Option<TagDict>,
    library: Option<Cached>,
    /// The screen of that library, for the page and for choosing a round.
    screen: Option<Screen>,
}

type Shared = Arc<Mutex<Lab>>;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    saved_at: String,
    renders: usize,
    prompts: usize,
    kept: usize,
    strata: usize,
    comparable_strata: usize,
    comparable_prompts: usize,
    repeated: usize,
    mixed: usize,
    expected: f64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Screen {
    summary: Summary,
    rules: Vec<Effect>,
    tags: Vec<Effect>,
    boilerplate: Vec<String>,
    /// What the Workshop filter keeps out for no reason but not wanting it. No round builds a
    /// scene around one of these or asks about one.
    avoided: Avoided,
}

// ---------------------------------------------------------------------- entry

/// `--workspace <dir>` keeps rounds somewhere other than beside the database, `--library
/// <fragment>` (repeatable) reads pictures whose path holds that instead of ComfyUI's output
/// folder, and `--no-browser` leaves opening the page to whoever started it.
///
/// Commands that run without the page: `--index` brings the database up to
/// date with every ComfyUI output folder it already knows, printing `done/total` as it goes;
/// `--export <file>` writes every picture's decomposed prompt there, one JSON line each; and
/// `--resolve <in> <out> [--rules id,...]` applies the conflict rules to prompts, and
/// `--lexicon <tags> <out>` gives each tag's component, body region and role, `--recombine <corpus>
/// <options.json> <out>` runs the recombiner, and `--export-rules <out> [--compact]` writes the rules
/// for the ComfyUI node (all for the screens).
pub fn run() {
    let args: Vec<String> = std::env::args().collect();
    let mut paths = Paths::locate();
    if args.iter().any(|a| a == "--index") {
        let roots = output_roots(&paths.db);
        match crate::lab_cli::index_library(&paths.db, &roots) {
            Ok((on_disk, indexed)) => println!("{on_disk} pictures on disk, {indexed} indexed now"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(at) = args.iter().position(|a| a == "--export") {
        let Some(out) = args.get(at + 1) else {
            eprintln!("--export <file>");
            std::process::exit(2);
        };
        match crate::lab_cli::export_library_requests(&paths.db, &paths.dict, Path::new(out)) {
            Ok(n) => println!("{n} pictures"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(at) = args.iter().position(|a| a == "--recombine") {
        let (Some(corpus), Some(options), Some(out)) = (args.get(at + 1), args.get(at + 2), args.get(at + 3)) else {
            eprintln!("--recombine <corpus.txt> <options.json> <out.jsonl>");
            std::process::exit(2);
        };
        match crate::lab_cli::recombine_file(Path::new(corpus), Path::new(options), &paths.dict, Path::new(out)) {
            Ok(n) => println!("{n} prompts"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(at) = args.iter().position(|a| a == "--export-rules") {
        let Some(out) = args.get(at + 1) else {
            eprintln!("--export-rules <out.txt> [--compact]");
            std::process::exit(2);
        };
        match crate::lab_cli::export_rules_file(&paths.dict, args.iter().any(|a| a == "--compact"), Path::new(out)) {
            Ok(n) => println!("{n} rules"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(at) = args.iter().position(|a| a == "--lexicon") {
        let (Some(input), Some(out)) = (args.get(at + 1), args.get(at + 2)) else {
            eprintln!("--lexicon <tags.txt> <out.jsonl>");
            std::process::exit(2);
        };
        match crate::lab_cli::classify_tags(Path::new(input), &paths.dict, Path::new(out)) {
            Ok(n) => println!("{n} tags"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(at) = args.iter().position(|a| a == "--resolve") {
        let (Some(input), Some(out)) = (args.get(at + 1), args.get(at + 2)) else {
            eprintln!("--resolve <in.jsonl> <out.jsonl> [--rules id,id,...]");
            std::process::exit(2);
        };
        let only: Option<Vec<String>> = args
            .iter()
            .position(|a| a == "--rules")
            .and_then(|i| args.get(i + 1))
            .map(|s| s.split(',').map(|x| x.trim().to_string()).collect());
        match crate::lab_cli::resolve_lines(Path::new(input), Path::new(out), only.as_deref()) {
            Ok(n) => println!("{n} prompts"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(at) = args.iter().position(|a| a == "--workspace") {
        if let Some(dir) = args.get(at + 1) {
            paths.workspace = PathBuf::from(dir);
        }
    }
    let library: Vec<String> = args
        .windows(2)
        .filter(|w| w[0] == "--library")
        .map(|w| w[1].replace('\\', "/"))
        .collect();
    if !library.is_empty() {
        paths.library = library;
    }
    let open_browser = !args.iter().any(|a| a == "--no-browser");
    let _ = std::fs::create_dir_all(paths.rounds());
    let dict = std::fs::read_to_string(&paths.dict).ok().map(|csv| TagDict::parse(&csv));
    let library = std::fs::read_to_string(paths.cache())
        .ok()
        .and_then(|json| serde_json::from_str::<Cached>(&json).ok());
    let lab: Shared = Arc::new(Mutex::new(Lab {
        paths,
        dict,
        library,
        screen: None,
    }));

    let app = Router::new()
        .route("/", get(|| async { Html(PAGE) }))
        .route("/api/status", get(status))
        .route("/api/screen", post(screen))
        .route("/api/rounds", post(new_round))
        .route("/api/rounds/:id/trial.txt", get(trial_file))
        .route("/api/rounds/:id/read", post(read_round))
        .route("/api/rounds/:id/auto/start", post(start_auto))
        .route("/api/rounds/:id/auto/stop", post(stop_auto))
        .route("/api/stage0", get(stage0_status))
        .route("/api/stage0/start", post(start_stage0))
        .route("/api/stage0/stop", post(stop_stage0))
        .route("/api/stage0/stage0.json", get(stage0_file))
        .with_state(lab);

    let runtime = tokio::runtime::Runtime::new().expect("start the runtime");
    runtime.block_on(async move {
        let mut bound = None;
        for port in FIRST_PORT..FIRST_PORT + 20 {
            // Opened through std, which makes the socket non-inheritable, then handed to tokio.
            // Bound by tokio directly it is inheritable, and an automatic run started from the
            // page would carry it off: with the lab closed, the run would still be holding the
            // port, and the next lab would land on another one while the old tab hung.
            let Ok(listener) = std::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port))) else {
                continue;
            };
            if listener.set_nonblocking(true).is_err() {
                continue;
            }
            if let Ok(listener) = tokio::net::TcpListener::from_std(listener) {
                bound = Some((listener, port));
                break;
            }
        }
        let (listener, port) = bound.expect("no free port between 4417 and 4436");
        let url = format!("http://127.0.0.1:{port}/");
        println!("Preference lab: {url}");
        println!("Close this window to stop it.");
        if open_browser {
            let _ = std::process::Command::new("cmd").args(["/C", "start", "", &url]).spawn();
        }
        axum::serve(listener, app).await.expect("serve");
    });
}

// ---------------------------------------------------------------------- handlers

fn fail(message: impl Into<String>) -> Response {
    (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": message.into() }))).into_response()
}

/// Run blocking work off the async threads, with the lab locked for the duration.
async fn blocking<T, F>(lab: Shared, work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&mut Lab) -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let mut guard = lab.lock().map_err(|_| "실험실이 멈췄습니다. 창을 닫고 다시 실행해 주세요.".to_string())?;
        work(&mut guard)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    /// The ComfyUI install automatic rounds are rendered with, when one could be found.
    comfy: Option<String>,
    /// The picture whose workflow new automatic rounds render with, as last chosen.
    template: Option<String>,
    db: String,
    db_found: bool,
    dict: String,
    dict_found: bool,
    workspace: String,
    library: Option<LibraryInfo>,
    screen: Option<Screen>,
    rounds: Vec<RoundInfo>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LibraryInfo {
    saved_at: String,
    prompts: usize,
}

async fn status(State(lab): State<Shared>) -> Response {
    match blocking(lab, |lab| {
        Ok(Status {
            comfy: comfy_root(lab).map(|p| p.display().to_string()),
            template: saved_template(lab),
            db: lab.paths.db.display().to_string(),
            db_found: lab.paths.db.exists(),
            dict: lab.paths.dict.display().to_string(),
            dict_found: lab.dict.is_some(),
            workspace: lab.paths.workspace.display().to_string(),
            library: lab.library.as_ref().map(|c| LibraryInfo {
                saved_at: c.saved_at.clone(),
                prompts: c.observations.len(),
            }),
            screen: lab.screen.clone(),
            rounds: list_rounds(&lab.paths.rounds()),
        })
    })
    .await
    {
        Ok(s) => Json(s).into_response(),
        Err(e) => fail(e),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScreenRequest {
    /// Read the database again rather than the saved copy.
    #[serde(default)]
    reread: bool,
    #[serde(default = "default_exclude")]
    exclude: Vec<String>,
}

fn default_exclude() -> Vec<String> {
    vec!["tag screening".to_string()]
}

async fn screen(State(lab): State<Shared>, Json(req): Json<ScreenRequest>) -> Response {
    match blocking(lab, move |lab| {
        if req.reread || lab.library.is_none() {
            reread(lab, &req.exclude)?;
        }
        let screen = run_screen(lab)?;
        lab.screen = Some(screen.clone());
        Ok(screen)
    })
    .await
    {
        Ok(s) => Json(s).into_response(),
        Err(e) => fail(e),
    }
}

fn reread(lab: &mut Lab, exclude: &[String]) -> Result<(), String> {
    if !lab.paths.db.exists() {
        return Err(format!("라이브러리 DB가 없습니다: {}", lab.paths.db.display()));
    }
    let (read, boiler) = preference::read_history(
        &lab.paths.db.to_string_lossy(),
        &lab.paths.library,
        exclude,
        lab.dict.as_ref(),
    )?;
    let cached = Cached {
        saved_at: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
        boilerplate: boiler.learned,
        observations: preference::fold(read),
    };
    let _ = std::fs::create_dir_all(&lab.paths.workspace);
    if let Ok(json) = serde_json::to_string(&cached) {
        let _ = std::fs::write(lab.paths.cache(), json);
    }
    lab.library = Some(cached);
    Ok(())
}

fn ledger(lab: &Lab) -> Result<Ledger, String> {
    let library = lab.library.as_ref().ok_or("먼저 라이브러리를 읽어 주세요.")?;
    Ok(Ledger::build(library.observations.clone()))
}

fn run_screen(lab: &Lab) -> Result<Screen, String> {
    let library = lab.library.as_ref().ok_or("먼저 라이브러리를 읽어 주세요.")?;
    let ledger = ledger(lab)?;
    let repeats = ledger.consistency();
    let summary = Summary {
        saved_at: library.saved_at.clone(),
        renders: ledger.renders(),
        prompts: ledger.len(),
        kept: ledger.kept(),
        strata: ledger.strata(),
        comparable_strata: ledger.informative(),
        comparable_prompts: ledger.comparable(),
        repeated: repeats.repeated,
        mixed: repeats.mixed,
        expected: repeats.expected,
    };
    let rules = preference::rule_effects(&ledger, lab.dict.as_ref());
    let tags = preference::tag_effects(&ledger);
    let avoided = avoided(lab, &ledger);
    Ok(Screen { summary, rules, tags, boilerplate: library.boilerplate.clone(), avoided })
}

/// The dislikes in the Workshop filter, read fresh each time so an edit in the app is picked
/// up by the next screen. A missing or unreadable settings file avoids nothing.
fn avoided(lab: &Lab, ledger: &Ledger) -> Avoided {
    let Ok(text) = std::fs::read_to_string(&lab.paths.settings) else { return Avoided::default() };
    let Some(filter) = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| serde_json::from_value::<WildcardFilter>(v.get("workshop_filter")?.clone()).ok())
    else {
        return Avoided::default();
    };
    let library: Vec<&std::collections::BTreeSet<String>> =
        ledger.observations.iter().map(|o| &o.tags).collect();
    avoid::from_filter(&filter, lab.dict.as_ref(), &library)
}

#[derive(Deserialize)]
struct RoundRequest {
    budget: usize,
    /// `auto` for a round ComfyUI renders and the tagger judges; anything else is culled by
    /// hand.
    #[serde(default)]
    mode: String,
    #[serde(default = "default_width")]
    width: u32,
    #[serde(default = "default_height")]
    height: u32,
    /// The picture whose workflow an automatic round renders with.
    #[serde(default)]
    template: String,
    /// Stage 1 only: base scenes per candidate pair. Four cells each.
    #[serde(default = "default_blocks")]
    blocks: usize,
    /// Stage 1 only: the pairs to ask about. Empty means "whatever stage 0 shortlisted, and
    /// whatever an earlier batch saw something in", which is the usual case; naming them is for
    /// asking a few pairs again.
    #[serde(default)]
    candidates: Vec<Candidate>,
    /// Stage 1 only: base scenes for a pair an earlier batch saw something in.
    #[serde(default = "default_deep_blocks")]
    deep_blocks: usize,
}

/// Ten scenes — forty pictures — behind a pair that is being settled rather than spotted.
fn default_deep_blocks() -> usize {
    10
}

/// Three scenes per pair: enough for a strong conflict to show with common random numbers,
/// few enough that a first batch is a few hours rather than a night.
fn default_blocks() -> usize {
    3
}

/// Landscape, because a character told two incompatible things splits more readily when there
/// is room beside her for the second one; not as wide as it could be, so the renders are still
/// pictures worth keeping.
fn default_width() -> u32 {
    1152
}

fn default_height() -> u32 {
    896
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RoundMeta {
    id: String,
    created_at: String,
    budget: usize,
    #[serde(default)]
    folder: Option<String>,
    /// Empty for a round culled by hand, `auto` for one the tagger judges.
    #[serde(default)]
    mode: String,
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
    /// For an automatic round, the picture its workflow came from.
    #[serde(default)]
    template: String,
}

/// What the stage 1 rounds already in the workspace asked, and which of those pairs showed
/// something.
///
/// A batch is only worth its renders if it spends them on what is still open, so a new round
/// skips pairs already put to the render — unless the last batch saw something in one, in which
/// case it comes back with more scenes behind it. Three blocks can spot a conflict; they cannot
/// settle one.
fn earlier_rounds(rounds: &Path) -> (std::collections::HashSet<(String, String)>, Vec<Candidate>) {
    let mut asked = std::collections::HashSet::new();
    let mut again: Vec<Candidate> = Vec::new();
    let Ok(entries) = std::fs::read_dir(rounds) else { return (asked, again) };
    let mut dirs: Vec<PathBuf> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    dirs.sort();
    for dir in dirs {
        let Ok(candidates) = read_json::<Vec<Candidate>>(&dir.join("candidates.json")) else { continue };
        for candidate in &candidates {
            asked.insert(pair_key(&candidate.a, &candidate.b));
        }
        let Ok(readings) = read_json::<Vec<screen::Reading>>(&dir.join("screen.json")) else { continue };
        for reading in readings {
            let swallowed = reading.b_lost() >= 2 || reading.a_lost() >= 2;
            let split = reading.cast_only_together >= 1;
            let leaked = reading.leak[3] as i64 - reading.leak[0] as i64 >= 2;
            let control = reading.kind == "control";
            if !(swallowed || split || leaked || control) {
                continue;
            }
            let why = if control {
                "대조군".to_string()
            } else if swallowed {
                format!("{}블록 중 {}→{}", reading.blocks, reading.b_alone.max(reading.a_alone), reading.b_with_a.min(reading.a_with_b))
            } else if split {
                format!("둘 다일 때만 {}블록 깨짐", reading.cast_only_together)
            } else {
                format!("색 번짐 {}블록", reading.leak[3])
            };
            // The same pair seen twice keeps the newer round's note; rounds are read in order.
            again.retain(|c| pair_key(&c.a, &c.b) != pair_key(&reading.a, &reading.b));
            again.push(Candidate {
                note: format!("다시: {why}"),
                ..Candidate::new(&reading.a, &reading.b, &reading.kind)
            });
        }
    }
    (asked, again)
}

fn pair_key(a: &str, b: &str) -> (String, String) {
    if a <= b {
        (a.to_string(), b.to_string())
    } else {
        (b.to_string(), a.to_string())
    }
}

/// The pairs a stage 1 round puts to the render, as chosen from stage 0's reading.
///
/// Spread rather than skimmed: at most two pairs share a trigger and two share a victim, so a
/// round does not spend itself on one busy tag. Alongside them go controls — pairs already
/// settled by rendering, which the round must reproduce, and pairs nothing has ever flagged,
/// which it must not.
fn screen_candidates(
    reading: &serde_json::Value,
    ledger: &Ledger,
    pairs: usize,
    asked: &std::collections::HashSet<(String, String)>,
) -> Vec<Candidate> {
    let tag = |t: &str| t.replace('_', " ");
    let mut out: Vec<Candidate> = Vec::new();
    let mut taken: std::collections::HashSet<(String, String)> = asked.clone();
    let mut push = |out: &mut Vec<Candidate>, a: String, b: String, kind: &str, note: String| {
        if a == b || a.is_empty() || b.is_empty() {
            return;
        }
        // The round renders one girl alone and reads the tagger's verdict on that. A tag that
        // brings somebody else in — `hetero`, `penis`, a hand from off-frame — would fail that
        // reading for the plainest of reasons, so it cannot be one of the tags under test.
        let brings_company = |t: &String| {
            !solo::others(&std::iter::once(t.clone()).collect::<std::collections::BTreeSet<_>>()).is_empty()
        };
        if brings_company(&a) || brings_company(&b) {
            return;
        }
        let key = if a < b { (a.clone(), b.clone()) } else { (b.clone(), a.clone()) };
        if taken.insert(key) {
            out.push(Candidate { a, b, kind: kind.to_string(), note, blocks: 0 });
        }
    };
    let list = |key: &str| reading[key].as_array().cloned().unwrap_or_default();

    // What the library said splits the cast: the pairs first, then the strongest single tags
    // paired off with each other, so each one's own effect is measured too.
    for row in list("cast_pairs") {
        let note = format!("z {}", row["z"]);
        push(&mut out, tag(row["a"].as_str().unwrap_or_default()), tag(row["b"].as_str().unwrap_or_default()), "cast", note);
    }
    let cast_tags: Vec<String> =
        list("cast_tags").iter().filter_map(|r| r["tag"].as_str().map(tag)).collect();
    for pair in cast_tags.chunks(2).take(6) {
        if let [a, b] = pair {
            push(&mut out, a.clone(), b.clone(), "castTag", "단독 신호 두 개".into());
        }
    }

    // Colour that went where it was not sent, against the tag the library blames.
    for row in list("leakage").iter().take(4) {
        let into = row["into"].as_array().and_then(|i| i.first().cloned()).unwrap_or_default();
        push(
            &mut out,
            tag(row["tag"].as_str().unwrap_or_default()),
            tag(into.as_str().unwrap_or_default()),
            "leakage",
            format!("{}로 번짐", into.as_str().unwrap_or_default().replace('_', " ")),
        );
    }

    // Controls. Two that rendering already settled, and two the library has never flagged:
    // the round should find the first pair and nothing in the second.
    push(&mut out, "closed eyes".into(), "red eyes".into(), "control", "이미 렌더로 확인된 충돌".into());
    push(&mut out, "indoors".into(), "simple background".into(), "control", "말 자체가 모순".into());
    // `flagged` below is read from `out`, so the negative controls are picked after the rest.
    let flagged = screen::asked(&out);
    let mut common: Vec<(&str, usize)> = {
        let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        for o in &ledger.observations {
            for t in &o.tags {
                if !flagged.contains(t) && !o.character.contains(t) {
                    *counts.entry(t.as_str()).or_default() += 1;
                }
            }
        }
        counts.into_iter().collect()
    };
    common.sort_by_key(|&(t, n)| (std::cmp::Reverse(n), t));
    // Not the most common of all: a tag every prompt already carries — `1girl`, `solo` — has no
    // scene left to add it to. Common enough to find scenes, rare enough to be a real change.
    let ceiling = ledger.observations.len() / 2;
    let plain: Vec<String> =
        common.iter().filter(|&&(_, n)| n <= ceiling).take(8).map(|(t, _)| (*t).to_string()).collect();
    for pair in plain.chunks(2).take(2) {
        if let [a, b] = pair {
            push(&mut out, a.clone(), b.clone(), "control", "아무도 지목한 적 없는 짝".into());
        }
    }
    // Suppression, spread over triggers and victims.
    let mut per_trigger: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut per_victim: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for row in list("suppression") {
        if out.len() >= pairs {
            break;
        }
        let (a, b) = (tag(row["a"].as_str().unwrap_or_default()), tag(row["b"].as_str().unwrap_or_default()));
        let trigger = per_trigger.entry(a.clone()).or_default();
        if *trigger >= 2 {
            continue;
        }
        let victim = per_victim.entry(b.clone()).or_default();
        if *victim >= 2 {
            continue;
        }
        *per_trigger.get_mut(&a).expect("just counted") += 1;
        *per_victim.get_mut(&b).expect("just counted") += 1;
        let note = format!("검출 {} · 기대 {}", row["seen"], row["expected"]);
        push(&mut out, a, b, "suppression", note);
    }

    out.truncate(pairs.max(4));
    out
}

async fn new_round(State(lab): State<Shared>, Json(req): Json<RoundRequest>) -> Response {
    match blocking(lab, move |lab| make_round(lab, &req)).await {
        Ok(r) => Json(r).into_response(),
        Err(e) => fail(e),
    }
}

/// Make the next round from the library as last read, and file it in the workspace.
fn make_round(lab: &mut Lab, req: &RoundRequest) -> Result<RoundInfo, String> {
    let budget = req.budget;
    let stage1 = req.mode == "screen";
    let auto = req.mode == "auto" || stage1;
    // An automatic round is tied to one workflow from the start, and the choice is kept for
    // the next one.
    let template = if auto {
        let chosen = req.template.trim().trim_matches('"').to_string();
        let chosen = if chosen.is_empty() { saved_template(lab).unwrap_or_default() } else { chosen };
        if !Path::new(&chosen).is_file() {
            return Err(format!("기준 워크플로 그림이 없습니다: {chosen}"));
        }
        write_json(&lab.paths.lab_settings(), &serde_json::json!({ "template": chosen }))?;
        chosen
    } else {
        String::new()
    };
    if lab.library.is_none() {
        reread(lab, &default_exclude())?;
    }
    if lab.screen.is_none() {
        lab.screen = Some(run_screen(lab)?);
    }
    let screen = lab.screen.as_ref().expect("just made");
    let mut candidates: Vec<Candidate> = Vec::new();
    let trial = if stage1 {
        // Stage 1 asks what stage 0 shortlisted, on scenes chosen for the question rather than
        // on whatever the library happened to render.
        let reading: serde_json::Value = read_json(&lab.paths.stage0().join("stage0.json"))
            .map_err(|_| "0단계 결과가 없습니다. 위에서 0단계를 먼저 돌려 주세요.".to_string())?;
        let blocks = req.blocks.clamp(1, 12);
        let library = lab.library.as_ref().expect("read above");
        let alone: Vec<Observation> =
            library.observations.iter().filter(|o| solo::one_girl_alone(&o.tags)).cloned().collect();
        let ledger = Ledger::build(alone);
        candidates = if req.candidates.is_empty() {
            // What earlier batches saw comes back with more scenes; the rest of the budget goes
            // to pairs nothing has rendered yet.
            let (asked, mut again) = earlier_rounds(&lab.paths.rounds());
            let deep = req.deep_blocks.clamp(blocks, 20);
            let mut spent = 0;
            for candidate in &mut again {
                candidate.blocks = deep;
                spent += 4 * deep;
            }
            let left = budget.saturating_sub(spent);
            let fresh = screen_candidates(&reading, &ledger, left / (4 * blocks), &asked);
            again.extend(fresh);
            again
        } else {
            req.candidates.clone()
        };
        let cells = screen::screen_trial(&ledger, &candidates, blocks, &screen.avoided, lab.dict.as_ref());
        if cells.is_empty() {
            return Err("후보에 맞는 장면을 찾지 못했습니다.".into());
        }
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&cells.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), &mut hash);
        Trial::arms(format!("{:016x}", std::hash::Hasher::finish(&hash)), cells)
    } else if auto {
        // The tagger can only judge a prompt that asked for one girl and nobody else, so the
        // round's scenes, and the screen that picks its questions, come from those alone.
        let library = lab.library.as_ref().expect("read above");
        let alone: Vec<Observation> = library
            .observations
            .iter()
            .filter(|o| solo::one_girl_alone(&o.tags))
            .cloned()
            .collect();
        let ledger = Ledger::build(alone);
        let rules = preference::rule_effects(&ledger, lab.dict.as_ref());
        let tags = preference::tag_effects(&ledger);
        preference::propose(&ledger, &rules, &tags, budget.max(40), lab.dict.as_ref(), &screen.avoided)
    } else {
        let ledger = ledger(lab)?;
        preference::propose(
            &ledger,
            &screen.rules,
            &screen.tags,
            budget.max(40),
            lab.dict.as_ref(),
            &screen.avoided,
        )
    };
    let ledger = ledger(lab)?;
    if trial.cells.is_empty() {
        return Err("지금 라이브러리에는 라운드를 쓸 만큼 불확실한 질문이 없습니다.".into());
    }
    let now = chrono::Local::now();
    let dir = lab.paths.rounds().join(format!("{}_{}", now.format("%Y-%m-%d_%H%M%S"), trial.id));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let meta = RoundMeta {
        id: trial.id.clone(),
        created_at: now.format("%Y-%m-%d %H:%M").to_string(),
        budget,
        folder: None,
        mode: if stage1 {
            "screen".into()
        } else if auto {
            "auto".into()
        } else {
            String::new()
        },
        width: if auto { req.width } else { 0 },
        height: if auto { req.height } else { 0 },
        template,
    };
    write_json(&dir.join("round.json"), &meta)?;
    write_json(&dir.join("trial.json"), &trial)?;
    if stage1 {
        write_json(&dir.join("candidates.json"), &candidates)?;
    }
    std::fs::write(dir.join("trial.txt"), trial.prompt_file()).map_err(|e| e.to_string())?;
    if !stage1 {
        let report = preference::report(&ledger, &screen.rules, &screen.tags, &[], &trial);
        let _ = std::fs::write(dir.join("preference.md"), report);
    }
    round_info(&dir).ok_or_else(|| "라운드는 저장했지만 다시 읽지 못했습니다.".to_string())
}

async fn trial_file(State(lab): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    let found = blocking(lab, move |lab| {
        let dir = round_dir(&lab.paths.rounds(), &id).ok_or("그런 라운드가 없습니다.")?;
        std::fs::read_to_string(dir.join("trial.txt")).map_err(|e| e.to_string())
    })
    .await;
    match found {
        Ok(text) => (
            [
                (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
                (header::CONTENT_DISPOSITION, "attachment; filename=\"trial.txt\""),
            ],
            text,
        )
            .into_response(),
        Err(e) => fail(e),
    }
}

#[derive(Deserialize)]
struct ReadRequest {
    folder: String,
}

async fn read_round(
    State(lab): State<Shared>,
    UrlPath(id): UrlPath<String>,
    Json(req): Json<ReadRequest>,
) -> Response {
    match blocking(lab, move |lab| read_back(lab, &id, &req.folder)).await {
        Ok(r) => Json(r).into_response(),
        Err(e) => fail(e),
    }
}

/// Read a rendered round back from the folder it was rendered into.
fn read_back(lab: &Lab, id: &str, folder: &str) -> Result<RoundInfo, String> {
    let dir = round_dir(&lab.paths.rounds(), id).ok_or("그런 라운드가 없습니다.")?;
    let meta: RoundMeta = read_json(&dir.join("round.json"))?;
    if meta.mode == "screen" {
        return read_screen_round(&dir);
    }
    if meta.mode == "ablation" {
        // Built and read by `solo_screen.py`: its questions are about whole prompts with parts
        // taken out, which the pair reader has no shape for.
        return Err("제거 실험 라운드는 solo_screen.py로 읽습니다.".into());
    }
    if meta.mode == "auto" {
        return read_auto(&dir);
    }
    let folder = folder.trim().trim_matches('"').to_string();
    if !Path::new(&folder).is_dir() {
        return Err(format!("폴더가 아닙니다: {folder}"));
    }
    let trial: Trial = read_json(&dir.join("trial.json"))?;
    // The renders carry the workflow's block; the round's cells do not. The block the library
    // taught is what takes it back off.
    let boiler =
        Boilerplate::from_list(lab.library.as_ref().map(|c| c.boilerplate.clone()).unwrap_or_default());
    let done = Ledger::build(preference::read_labels(&[folder.clone()], lab.dict.as_ref(), &boiler));
    if done.is_empty() {
        return Err(format!("프롬프트가 들어 있는 이미지가 없습니다: {folder}"));
    }
    let outcomes = preference::measure(&trial, &done);
    if outcomes.iter().all(|o| o.blocks == 0) {
        return Err(format!(
            "이 폴더의 이미지 {}장 중 이 라운드의 프롬프트와 맞는 것이 없습니다. 이 라운드를 뽑은 폴더가 맞나요?",
            done.len()
        ));
    }
    let result: Vec<OutcomeInfo> = outcomes
        .into_iter()
        .map(OutcomeInfo::new)
        .collect();
    write_json(&dir.join("result.json"), &result)?;
    let mut meta: RoundMeta = read_json(&dir.join("round.json"))?;
    meta.folder = Some(folder);
    write_json(&dir.join("round.json"), &meta)?;
    round_info(&dir).ok_or_else(|| "결과는 저장했지만 다시 읽지 못했습니다.".to_string())
}

/// An automatic round, read from the tagger's verdicts rather than from where the user put the
/// pictures. A picture still showing one girl is the round's "kept"; one the tagger does not
/// call solo is the failure. Each verdict already names its cell, so nothing has to be matched
/// by tags.
fn read_auto(dir: &Path) -> Result<RoundInfo, String> {
    let trial: Trial = read_json(&dir.join("trial.json"))?;
    let text = std::fs::read_to_string(dir.join("auto.jsonl"))
        .map_err(|_| "아직 자동 검사 결과가 없습니다. 자동 검사를 먼저 시작하세요.".to_string())?;
    let by_id: std::collections::HashMap<&str, &preference::Cell> =
        trial.cells.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut seen = Vec::new();
    for line in text.lines() {
        let Ok(row) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let (Some(id), Some(solo)) = (row["id"].as_str(), row["solo"].as_f64()) else { continue };
        let Some(cell) = by_id.get(id) else { continue };
        // The workflow can take a tag out on its way to the model — its conflict-rule node
        // deletes an eye colour beside `closed eyes`. A picture that lost one of the tags the
        // round switched on never asked its question, so it is left out, and its block with it.
        let lost: Vec<&str> =
            row["lost"].as_array().map(|l| l.iter().filter_map(|t| t.as_str()).collect()).unwrap_or_default();
        if cell.factors.iter().any(|f| lost.contains(&f.as_str())) {
            continue;
        }
        let prompt = &cell.text;
        let file = row["file"].as_str().unwrap_or(id);
        let verdict = if solo >= 0.5 { Verdict::Keep } else { Verdict::Drop };
        seen.push(preference::from_prompt(file, verdict, prompt, "auto".into(), None));
    }
    if seen.is_empty() {
        return Err("자동 검사 결과가 비어 있습니다.".into());
    }
    let outcomes = preference::measure(&trial, &Ledger::build(seen));
    let result: Vec<OutcomeInfo> = outcomes
        .into_iter()
        .map(OutcomeInfo::new)
        .collect();
    write_json(&dir.join("result.json"), &result)?;
    round_info(dir).ok_or_else(|| "결과는 저장했지만 다시 읽지 못했습니다.".to_string())
}

/// A stage 1 round, read from the tagger's own note of every picture: what split the cast,
/// what was asked for and did not come out, and what colour went where it was not sent.
fn read_screen_round(dir: &Path) -> Result<RoundInfo, String> {
    let trial: Trial = read_json(&dir.join("trial.json"))?;
    let candidates: Vec<Candidate> = read_json(&dir.join("candidates.json"))?;
    let text = std::fs::read_to_string(dir.join("auto.jsonl"))
        .map_err(|_| "아직 렌더 결과가 없습니다. 먼저 렌더를 돌려 주세요.".to_string())?;
    let rows: Vec<serde_json::Value> =
        text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
    // A picture whose workflow dropped one of the tags under test never asked its question.
    let mut seen_maps: Vec<(String, f64, std::collections::HashMap<String, f64>)> = Vec::new();
    let by_id: std::collections::HashMap<&str, &preference::Cell> =
        trial.cells.iter().map(|c| (c.id.as_str(), c)).collect();
    for row in &rows {
        let (Some(id), Some(solo)) = (row["id"].as_str(), row["solo"].as_f64()) else { continue };
        let Some(cell) = by_id.get(id) else { continue };
        let lost: Vec<&str> =
            row["lost"].as_array().map(|l| l.iter().filter_map(|t| t.as_str()).collect()).unwrap_or_default();
        if cell.factors.iter().any(|f| lost.contains(&f.as_str())) {
            continue;
        }
        let seen = row["seen"]
            .as_object()
            .map(|o| o.iter().filter_map(|(k, v)| v.as_f64().map(|p| (k.clone(), p))).collect())
            .unwrap_or_default();
        seen_maps.push((id.to_string(), solo, seen));
    }
    if seen_maps.is_empty() {
        return Err("렌더 결과가 비어 있습니다. 러너가 태거의 전체 판정을 기록하는 판인지 확인해 주세요.".into());
    }
    let renders: Vec<screen::Render> = seen_maps
        .iter()
        .map(|(id, solo, seen)| screen::Render { id, solo: *solo, seen })
        .collect();
    let readings = screen::read_screen(&trial.cells, &candidates, &renders);
    write_json(&dir.join("screen.json"), &readings)?;
    round_info(dir).ok_or_else(|| "결과는 저장했지만 다시 읽지 못했습니다.".to_string())
}

// ---------------------------------------------------------------------- automatic rounds

/// The ComfyUI install that rendered the newest picture in the library.
///
/// Not the one with the most pictures: an older install can hold a longer history than the
/// one in use now. Only an install with its own embedded Python counts, since that is what
/// runs the tagger.
fn comfy_root(lab: &Lab) -> Option<PathBuf> {
    let library = lab.library.as_ref()?;
    let mut newest: Vec<&Observation> = library.observations.iter().collect();
    newest.sort_by(|a, b| b.day.cmp(&a.day));
    for o in newest.into_iter().take(2000) {
        let file = o.file.replace('\\', "/");
        let Some(at) = file.to_lowercase().find("/comfyui/output/") else { continue };
        let root = PathBuf::from(&file[..at]);
        if root.join("python_embeded").join("python.exe").exists() {
            return Some(root);
        }
    }
    None
}

async fn start_auto(State(lab): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    match blocking(lab, move |lab| {
        let dir = round_dir(&lab.paths.rounds(), &id).ok_or("그런 라운드가 없습니다.")?;
        let meta: RoundMeta = read_json(&dir.join("round.json"))?;
        if !matches!(meta.mode.as_str(), "auto" | "screen" | "ablation") {
            return Err("사람이 고르는 라운드입니다. 자동 검사는 자동 라운드에서만 됩니다.".to_string());
        }
        if alive(&dir) {
            return Err("이미 돌고 있습니다.".to_string());
        }
        let root = comfy_root(lab)
            .ok_or("ComfyUI 설치 폴더를 찾지 못했습니다. 라이브러리를 먼저 읽어 주세요.")?;
        let script = lab.paths.workspace.join("auto_screen.py");
        std::fs::write(&script, RUNNER).map_err(|e| e.to_string())?;
        // Appended, not replaced: an overnight run that was restarted twice keeps all three logs.
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("auto_log.txt"))
            .map_err(|e| e.to_string())?;
        let template =
            if meta.template.is_empty() { saved_template(lab).unwrap_or_default() } else { meta.template.clone() };
        let args: Vec<String> = vec![
            script.to_string_lossy().into(),
            "--round".into(),
            dir.to_string_lossy().into(),
            "--comfy".into(),
            root.to_string_lossy().into(),
            "--url".into(),
            COMFY_URL.into(),
            "--template".into(),
            template,
            "--width".into(),
            meta.width.max(64).to_string(),
            "--height".into(),
            meta.height.max(64).to_string(),
        ];
        spawn_detached(&root.join("python_embeded").join("python.exe"), &args, &log)
            .map_err(|e| format!("자동 검사를 시작하지 못했습니다: {e}"))?;
        // Until the run writes its own first heartbeat, say that it is starting, so the page
        // shows it and a second click is refused.
        let mut status = read_json::<serde_json::Value>(&dir.join("auto_status.json"))
            .unwrap_or_else(|_| serde_json::json!({}));
        status["state"] = "starting".into();
        status["message"] = "".into();
        status["beat"] = now_seconds().into();
        write_json(&dir.join("auto_status.json"), &status)?;
        round_info(&dir).ok_or_else(|| "라운드를 다시 읽지 못했습니다.".to_string())
    })
    .await
    {
        Ok(r) => Json(r).into_response(),
        Err(e) => fail(e),
    }
}

/// Start a long run as its own process, not the lab's child: closing the lab's window must not
/// end an overnight run. A run reports through its status file and stops on a file of its own,
/// so nothing needs to hold on to it. Whatever started the lab may have put it in a job that
/// takes every child down with it — `cargo run` does — so the run asks to leave the job first;
/// a job that forbids leaving refuses, and the run starts inside it instead, where a later start
/// will still pick it up from where it was cut off.
fn spawn_detached(program: &Path, args: &[String], log: &std::fs::File) -> std::io::Result<()> {
    let launch = |flags: u32| -> std::io::Result<std::process::Child> {
        let mut command = std::process::Command::new(program);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(flags);
        }
        #[cfg(not(windows))]
        let _ = flags;
        command.args(args).stdout(log.try_clone()?).stderr(log.try_clone()?).spawn()
    };
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let alone = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
    launch(alone | CREATE_BREAKAWAY_FROM_JOB).or_else(|_| launch(alone)).map(|_| ())
}

// ---------------------------------------------------------------------- stage 0

/// Every `.../ComfyUI/output` folder the database already holds pictures from and that is
/// still on disk: what `--index` keeps up to date.
fn output_roots(db: &Path) -> Vec<String> {
    let Ok(conn) = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return Vec::new();
    };
    let Ok(mut stmt) = conn.prepare("SELECT DISTINCT folder FROM images") else { return Vec::new() };
    let folders: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default();
    let mut roots: Vec<String> = folders
        .iter()
        .filter_map(|f| {
            let f = f.replace('\\', "/");
            let at = f.to_lowercase().find("/comfyui/output")?;
            Some(f[..at + "/comfyui/output".len()].to_string())
        })
        .filter(|r| Path::new(r).is_dir())
        .collect();
    roots.sort();
    roots.dedup();
    roots
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stage0Request {
    /// Copy "not solo" samples for the strongest cast signals into a review folder.
    #[serde(default)]
    samples: bool,
}

/// Where the run is and, once there is one, what the last reading found — the head of each
/// list; the whole reading is at `/api/stage0/stage0.json`.
async fn stage0_status(State(lab): State<Shared>) -> Response {
    match blocking(lab, |lab| {
        let dir = lab.paths.stage0();
        let status_file = dir.join("status.json");
        let mut status = read_json::<serde_json::Value>(&status_file).ok();
        if let Some(s) = status.as_mut() {
            if matches!(s["state"].as_str(), Some("starting" | "running")) && !alive_at(&status_file) {
                s["state"] = "interrupted".into();
            }
        }
        let result = read_json::<serde_json::Value>(&dir.join("stage0.json")).ok().map(|r| {
            let head = |key: &str, n: usize| -> serde_json::Value {
                r[key].as_array().map(|a| a.iter().take(n).cloned().collect::<Vec<_>>().into()).unwrap_or_default()
            };
            let count = |key: &str| r[key].as_array().map_or(0, Vec::len);
            let mut unrenderable: Vec<serde_json::Value> = r["unrenderable"].as_array().cloned().unwrap_or_default();
            unrenderable.sort_by_key(|u| std::cmp::Reverse(u["prompts"].as_u64().unwrap_or(0)));
            unrenderable.truncate(60);
            let read_at = std::fs::metadata(dir.join("stage0.json"))
                .and_then(|m| m.modified())
                .ok()
                .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M").to_string());
            serde_json::json!({
                "summary": r["summary"],
                "readAt": read_at,
                "counts": {
                    "suppression": count("suppression"), "castPairs": count("cast_pairs"),
                    "castTags": count("cast_tags"), "leakage": count("leakage"),
                    "unrenderable": count("unrenderable"),
                },
                "castTags": head("cast_tags", 25),
                "castPairs": head("cast_pairs", 25),
                "suppression": head("suppression", 50),
                "broad": head("broad_suppressors", 25),
                "leakage": head("leakage", 25),
                "unrenderable": unrenderable,
            })
        });
        Ok(serde_json::json!({
            "status": status,
            "result": result,
            "comfy": comfy_root(lab).map(|p| p.display().to_string()),
        }))
    })
    .await
    {
        Ok(s) => Json(s).into_response(),
        Err(e) => fail(e),
    }
}

async fn start_stage0(State(lab): State<Shared>, Json(req): Json<Stage0Request>) -> Response {
    match blocking(lab, move |lab| {
        let dir = lab.paths.stage0();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let status_file = dir.join("status.json");
        if alive_at(&status_file) {
            return Err("이미 돌고 있습니다.".to_string());
        }
        let root = comfy_root(lab).ok_or("ComfyUI 설치 폴더를 찾지 못했습니다. 라이브러리를 먼저 읽어 주세요.")?;
        for (name, body) in SCREENER {
            std::fs::write(dir.join(name), body).map_err(|e| e.to_string())?;
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        // Appended, not replaced, as with the automatic rounds.
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("log.txt"))
            .map_err(|e| e.to_string())?;
        // Outside `output`, so the samples are never read back into the library as pictures.
        let review = if req.samples {
            root.join("ComfyUI").join("검토").join("0단계 솔로 아님").to_string_lossy().to_string()
        } else {
            String::new()
        };
        let args: Vec<String> = vec![
            "-u".into(),
            dir.join("library_screen.py").to_string_lossy().into(),
            "--dir".into(),
            dir.to_string_lossy().into(),
            "--comfy".into(),
            root.to_string_lossy().into(),
            "--lab".into(),
            exe.to_string_lossy().into(),
            "--review".into(),
            review,
        ];
        spawn_detached(&root.join("python_embeded").join("python.exe"), &args, &log)
            .map_err(|e| format!("0단계를 시작하지 못했습니다: {e}"))?;
        let mut status = read_json::<serde_json::Value>(&status_file).unwrap_or_else(|_| serde_json::json!({}));
        status["state"] = "starting".into();
        status["message"] = "".into();
        status["beat"] = now_seconds().into();
        write_json(&status_file, &status)?;
        Ok(status)
    })
    .await
    {
        Ok(s) => Json(s).into_response(),
        Err(e) => fail(e),
    }
}

/// Ask stage 0 to stop. Whatever was tagged is kept; a later start carries on from there.
async fn stop_stage0(State(lab): State<Shared>) -> Response {
    match blocking(lab, |lab| {
        let dir = lab.paths.stage0();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("stop"), "").map_err(|e| e.to_string())?;
        Ok(serde_json::json!({}))
    })
    .await
    {
        Ok(s) => Json(s).into_response(),
        Err(e) => fail(e),
    }
}

async fn stage0_file(State(lab): State<Shared>) -> Response {
    let path = match lab.lock() {
        Ok(lab) => lab.paths.stage0().join("stage0.json"),
        Err(_) => return fail("실험실이 멈췄습니다."),
    };
    match std::fs::read(&path) {
        Ok(body) => ([(header::CONTENT_TYPE, "application/json; charset=utf-8")], body).into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "아직 읽은 결과가 없습니다.").into_response(),
    }
}

fn saved_template(lab: &Lab) -> Option<String> {
    let settings: serde_json::Value = read_json(&lab.paths.lab_settings()).ok()?;
    settings["template"].as_str().map(str::to_string).filter(|t| !t.is_empty())
}

/// A heartbeat older than this means the run that wrote it is gone.
const ALIVE_SECONDS: f64 = 30.0;

fn now_seconds() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Whether an automatic run of this round is alive: it says it is running and its heartbeat
/// is fresh. A status that says running with an old heartbeat is a run that was killed — the
/// lab closed with it, the machine switched off — and never got to say so.
fn alive(dir: &Path) -> bool {
    alive_at(&dir.join("auto_status.json"))
}

fn alive_at(status_file: &Path) -> bool {
    let Ok(status) = read_json::<serde_json::Value>(status_file) else { return false };
    let running = matches!(status["state"].as_str(), Some("starting" | "running"));
    let beat = status["beat"].as_f64().unwrap_or(0.0);
    // A run about to do something that holds its interpreter — loading a model onto the GPU —
    // says how long it may go quiet for.
    let quiet = status["quiet"].as_f64().unwrap_or(0.0).max(0.0);
    running && now_seconds() - beat < ALIVE_SECONDS + quiet
}

/// Ask a run to stop. It finishes the few prompts already in ComfyUI's queue first, and a
/// later start carries on from where it left off.
async fn stop_auto(State(lab): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    match blocking(lab, move |lab| {
        let dir = round_dir(&lab.paths.rounds(), &id).ok_or("그런 라운드가 없습니다.")?;
        std::fs::write(dir.join("auto_stop"), "").map_err(|e| e.to_string())?;
        round_info(&dir).ok_or_else(|| "라운드를 다시 읽지 못했습니다.".to_string())
    })
    .await
    {
        Ok(r) => Json(r).into_response(),
        Err(e) => fail(e),
    }
}

// ---------------------------------------------------------------------- rounds on disk

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RoundInfo {
    id: String,
    dir: String,
    created_at: String,
    /// `auto` for a round the tagger judges.
    mode: String,
    width: u32,
    height: u32,
    /// How far an automatic run has got, as the runner last wrote it.
    auto: Option<serde_json::Value>,
    prompts: usize,
    units: Vec<UnitInfo>,
    folder: Option<String>,
    /// As written by [`read_round`]; returned as it was stored.
    outcomes: Option<serde_json::Value>,
    /// A stage 1 round's reading, pair by pair.
    screen: Option<serde_json::Value>,
    /// Which script-built experiment an `ablation` round is, from the head of its
    /// `design.json`: `solo-<n>` for the solo-failure rounds, otherwise the design's `screen`
    /// (`composition`, `modifier`, …). `None` for rounds the lab built itself.
    kind: Option<String>,
}

/// The experiment a script-built round belongs to, read from the first bytes of its design
/// file only — some designs run to megabytes, and the page polls every few seconds. The scripts
/// write `screen` or `round` as the first key.
fn design_kind(dir: &Path) -> Option<String> {
    use std::io::Read;
    let mut head = [0u8; 256];
    let n = std::fs::File::open(dir.join("design.json")).ok()?.read(&mut head).ok()?;
    let head = String::from_utf8_lossy(&head[..n]);
    let after = |key: &str| head.find(key).map(|i| head[i + key.len()..].trim_start_matches([':', ' ', '\n']).to_string());
    if let Some(rest) = after("\"screen\"") {
        let rest = rest.trim_start_matches('"');
        return rest.find('"').map(|end| rest[..end].to_string());
    }
    let rest = after("\"round\"")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then(|| format!("solo-{digits}"))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UnitInfo {
    unit: String,
    blocks: usize,
    prompts: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OutcomeInfo {
    #[serde(flatten)]
    outcome: Outcome,
    evidence: Option<String>,
    /// The evidence argues against the rule, so pasting it in means shipping the rule off —
    /// the table's own test holds `off_by_default` to exactly this.
    ships_off: bool,
}

impl OutcomeInfo {
    fn new(outcome: Outcome) -> Self {
        let evidence = outcome.as_evidence();
        let ships_off = outcome.evidence().is_some_and(|e| e.rejects());
        OutcomeInfo { outcome, evidence, ships_off }
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let json = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    std::fs::write(path, json).map_err(|e| e.to_string())
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, String> {
    let json = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&json).map_err(|e| format!("{}: {e}", path.display()))
}

fn round_dir(rounds: &Path, id: &str) -> Option<PathBuf> {
    std::fs::read_dir(rounds)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().ends_with(&format!("_{id}"))))
}

fn round_info(dir: &Path) -> Option<RoundInfo> {
    let meta: RoundMeta = read_json(&dir.join("round.json")).ok()?;
    let trial: Trial = read_json(&dir.join("trial.json")).ok()?;
    let mut units: Vec<UnitInfo> = Vec::new();
    if trial.factors.is_empty() {
        for cell in &trial.cells {
            match units.iter_mut().find(|u| u.unit == cell.unit) {
                Some(u) => u.prompts += 1,
                None => units.push(UnitInfo { unit: cell.unit.clone(), blocks: 0, prompts: 1 }),
            }
        }
        for unit in &mut units {
            let blocks: std::collections::HashSet<&str> = trial
                .cells
                .iter()
                .filter(|c| c.unit == unit.unit)
                .map(|c| c.block.as_str())
                .collect();
            unit.blocks = blocks.len();
        }
        units.sort_by(|a, b| b.prompts.cmp(&a.prompts));
    } else {
        // Every block carries every question, so there is nothing to divide between them:
        // what differs is how many of a question's prompts have the tag switched on.
        let blocks: std::collections::HashSet<&str> =
            trial.cells.iter().map(|c| c.block.as_str()).collect();
        for factor in &trial.factors {
            let prompts = trial.cells.iter().filter(|c| c.factors.contains(&factor.id)).count();
            units.push(UnitInfo { unit: factor.id.clone(), blocks: blocks.len(), prompts });
        }
        for cross in &trial.crosses {
            let prompts = trial
                .cells
                .iter()
                .filter(|c| c.factors.contains(&cross.trigger) && c.factors.contains(&cross.victim))
                .count();
            units.push(UnitInfo {
                unit: format!("{} = {} \u{d7} {}", cross.label, cross.victim, cross.trigger),
                blocks: blocks.len(),
                prompts,
            });
        }
    }
    let outcomes = read_json::<serde_json::Value>(&dir.join("result.json")).ok();
    let screen = read_json::<serde_json::Value>(&dir.join("screen.json")).ok();
    let mut auto = read_json::<serde_json::Value>(&dir.join("auto_status.json")).ok();
    if let Some(status) = auto.as_mut() {
        if matches!(status["state"].as_str(), Some("starting" | "running")) && !alive(dir) {
            status["state"] = "interrupted".into();
            status["eta"] = "".into();
            status["message"] =
                "실행이 끊겼습니다. 이어서 검사를 누르면 남은 것부터 합니다.".into();
        }
    }
    Some(RoundInfo {
        id: meta.id,
        dir: dir.display().to_string(),
        created_at: meta.created_at,
        mode: meta.mode,
        width: meta.width,
        height: meta.height,
        auto,
        prompts: trial.cells.len(),
        units,
        folder: meta.folder,
        outcomes,
        screen,
        kind: design_kind(dir),
    })
}

fn list_rounds(rounds: &Path) -> Vec<RoundInfo> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(rounds)
        .map(|it| it.filter_map(Result::ok).map(|e| e.path()).filter(|p| p.is_dir()).collect())
        .unwrap_or_default();
    dirs.sort();
    dirs.reverse();
    dirs.iter().filter_map(|d| round_info(d)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri_app_lib::wildcard::recombine::preference::{from_prompt, pair_trial, Arm, Verdict};

    fn png(path: &Path, parameters: &str) {
        fn chunk(kind: &[u8], data: &[u8]) -> Vec<u8> {
            let mut crc = flate2::Crc::new();
            crc.update(kind);
            crc.update(data);
            let mut out = (data.len() as u32).to_be_bytes().to_vec();
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            out.extend_from_slice(&crc.sum().to_be_bytes());
            out
        }
        let mut text = b"parameters\0".to_vec();
        text.extend_from_slice(parameters.as_bytes());
        let idat = {
            use std::io::Write;
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            z.write_all(&[0, 0]).unwrap();
            z.finish().unwrap()
        };
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        bytes.extend(chunk(b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 0, 0, 0, 0]));
        bytes.extend(chunk(b"tEXt", &text));
        bytes.extend(chunk(b"IDAT", &idat));
        bytes.extend(chunk(b"IEND", &[]));
        std::fs::write(path, bytes).unwrap();
    }

    /// A lab that has never read the library: no database, no cache, no dictionary.
    fn fresh(workspace: &Path) -> Lab {
        Lab {
            paths: Paths {
                db: workspace.join("missing.db"),
                dict: workspace.join("missing.csv"),
                settings: workspace.join("missing.json"),
                workspace: workspace.to_path_buf(),
                library: vec![DEFAULT_LIBRARY.to_string()],
            },
            dict: None,
            library: None,
            screen: None,
        }
    }

    #[test]
    fn a_round_is_read_back_without_reading_the_library_first() {
        let root = tempfile::tempdir().unwrap();
        let lab = fresh(&root.path().join("lab"));

        // A round, filed the way the page files one.
        let scenes: Vec<Observation> = (0..120)
            .map(|i| {
                from_prompt(
                    &format!("2026-01-01/_Keep/{i}.png"),
                    Verdict::Keep,
                    &format!("1girl, solo, shirt, skirt, outdoors, day, tree, smile, place {i}"),
                    "m".into(),
                    None,
                )
            })
            .collect();
        let ledger = Ledger::build(scenes);
        let trial = Trial::arms("abc123", pair_trial(&ledger, "thighhighs", "no panties", 25));
        let dir = lab.paths.rounds().join("2026-01-02_000000_abc123");
        std::fs::create_dir_all(&dir).unwrap();
        let meta = RoundMeta {
            id: "abc123".into(),
            created_at: "2026-01-02 00:00".into(),
            budget: 100,
            folder: None,
            mode: String::new(),
            width: 0,
            height: 0,
            template: String::new(),
        };
        write_json(&dir.join("round.json"), &meta).unwrap();
        write_json(&dir.join("trial.json"), &trial).unwrap();

        // Rendered by a workflow that puts its own block in front, and culled: the cells with
        // both tags are never kept, everything else always is.
        let rendered = root.path().join("rendered");
        std::fs::create_dir_all(rendered.join("_Keep")).unwrap();
        for (i, cell) in trial.cells.iter().enumerate() {
            let at = if cell.arm == Arm::Both { rendered.join(format!("{i:04}.png")) } else { rendered.join("_Keep").join(format!("{i:04}.png")) };
            png(
                &at,
                &format!(
                    "masterpiece, best quality, usa37107692, flat color, narrow waist, {}\nNegative prompt: bad\nSteps: 30, Seed: {i}, Model: m",
                    cell.text
                ),
            );
        }

        let info = read_back(&lab, "abc123", &format!("\"{}\"", rendered.display())).expect("read back");
        let outcomes = info.outcomes.expect("stored");
        let pair = &outcomes[0];
        assert_eq!(pair["blocks"], 25, "{pair}");
        assert!(pair["delta"].as_f64().unwrap() < -0.9, "{pair}");
        assert_eq!(info.folder.as_deref(), Some(rendered.display().to_string().as_str()));

        // And a folder that is not this round's says so, in words.
        let other = root.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        png(&other.join("x.png"), "1girl, solo, beach, swimsuit\nSteps: 30");
        let error = match read_back(&lab, "abc123", &other.display().to_string()) {
            Err(e) => e,
            Ok(_) => panic!("an unrelated folder must not read back as this round"),
        };
        assert!(error.contains("맞는 것이 없습니다"), "{error}");
    }

    #[test]
    fn an_automatic_round_is_read_from_the_taggers_verdicts() {
        use tauri_app_lib::wildcard::recombine::preference::{factorial_trial, Factor};
        use tauri_app_lib::wildcard::recombine::avoid::Avoided;
        let root = tempfile::tempdir().unwrap();
        let lab = fresh(&root.path().join("lab"));

        let scenes: Vec<Observation> = (0..400)
            .map(|i| {
                from_prompt(
                    &format!("2026-01-01/_Keep/{i}.png"),
                    Verdict::Keep,
                    &format!("1girl, solo, shirt, skirt, outdoors, day, tree, smile, place {i}"),
                    "m".into(),
                    None,
                )
            })
            .collect();
        let factors: Vec<Factor> = ["closed eyes", "red eyes", "hat", "scarf", "gloves"]
            .into_iter()
            .map(|t| Factor { id: t.into(), add: vec![t.into()] })
            .collect();
        let cells = factorial_trial(&Ledger::build(scenes), &factors, 20, &Avoided::default());
        assert_eq!(cells.len(), 320);
        let trial = Trial { id: "auto1".into(), cells, factors, crosses: Vec::new() };
        let dir = lab.paths.rounds().join("2026-01-02_000000_auto1");
        std::fs::create_dir_all(&dir).unwrap();
        let meta = RoundMeta {
            id: "auto1".into(),
            created_at: "2026-01-02 00:00".into(),
            budget: 320,
            folder: None,
            mode: "auto".into(),
            width: 1344,
            height: 768,
            template: String::new(),
        };
        write_json(&dir.join("round.json"), &meta).unwrap();
        write_json(&dir.join("trial.json"), &trial).unwrap();

        // Before any run there is nothing to read, and it says so.
        let error = match read_back(&lab, "auto1", "") {
            Err(e) => e,
            Ok(_) => panic!("no verdicts yet"),
        };
        assert!(error.contains("자동 검사"), "{error}");

        // The tagger splits every girl whose eyes are closed and nobody else.
        let lines: Vec<String> = trial
            .cells
            .iter()
            .map(|c| {
                let solo = if c.factors.iter().any(|f| f == "closed eyes") { 0.05 } else { 0.95 };
                serde_json::json!({ "id": c.id, "file": format!("x/{}.png", c.id), "solo": solo }).to_string()
            })
            .collect();
        std::fs::write(dir.join("auto.jsonl"), lines.join("
")).unwrap();
        let info = read_back(&lab, "auto1", "").expect("read back");
        assert_eq!(info.mode, "auto");
        let outcomes = info.outcomes.expect("stored");
        let find = |unit: &str| {
            outcomes.as_array().unwrap().iter().find(|o| o["unit"] == unit).cloned().expect(unit)
        };
        let closed = find("closed eyes");
        assert_eq!(closed["blocks"], 20, "{closed}");
        // Solo is a verdict at 0.5, so every closed-eyes picture is a failure and every other
        // one is not.
        assert!((closed["delta"].as_f64().unwrap() + 1.0).abs() < 1e-9, "{closed}");
        assert!(closed["q"].as_f64().unwrap() < 0.01, "a difference every block agrees on is not in doubt: {closed}");
        assert!(find("hat")["delta"].as_f64().unwrap().abs() < 1e-9);

        // One picture where the workflow took the question's own tag out on the way: it never
        // asked the question, so it is left out, and the block it belonged to goes with it.
        let first_on = trial.cells.iter().position(|c| c.factors.iter().any(|f| f == "closed eyes")).unwrap();
        let mut lines = lines;
        let mut row: serde_json::Value = serde_json::from_str(&lines[first_on]).unwrap();
        row["lost"] = serde_json::json!(["closed eyes"]);
        lines[first_on] = row.to_string();
        std::fs::write(dir.join("auto.jsonl"), lines.join("
")).unwrap();
        let info = read_back(&lab, "auto1", "").expect("read back");
        let outcomes = info.outcomes.expect("stored");
        let closed = outcomes.as_array().unwrap().iter().find(|o| o["unit"] == "closed eyes").unwrap();
        assert_eq!(closed["blocks"], 19, "{closed}");
    }

    #[test]
    fn a_run_that_stopped_beating_shows_as_interrupted_not_running() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("round");
        std::fs::create_dir_all(&dir).unwrap();
        let meta = RoundMeta {
            id: "r".into(),
            created_at: "2026-01-02 00:00".into(),
            budget: 320,
            folder: None,
            mode: "auto".into(),
            width: 1344,
            height: 768,
            template: String::new(),
        };
        write_json(&dir.join("round.json"), &meta).unwrap();
        write_json(&dir.join("trial.json"), &Trial::arms("r", Vec::new())).unwrap();

        // Killed mid-run: the file still says running, but nothing has beaten for a minute.
        let status = |beat: f64| serde_json::json!({ "state": "running", "done": 19, "total": 320, "beat": beat, "eta": "1시간" });
        write_json(&dir.join("auto_status.json"), &status(now_seconds() - 60.0)).unwrap();
        assert!(!alive(&dir));
        let info = round_info(&dir).expect("round");
        let auto = info.auto.expect("status");
        assert_eq!(auto["state"], "interrupted");
        assert_eq!(auto["done"], 19, "how far it got is kept");
        assert_eq!(auto["eta"], "");

        // Beating a moment ago: running, and a second start must be refused.
        write_json(&dir.join("auto_status.json"), &status(now_seconds() - 2.0)).unwrap();
        assert!(alive(&dir));
        assert_eq!(round_info(&dir).expect("round").auto.expect("status")["state"], "running");
    }

    #[test]
    fn a_run_that_said_it_would_go_quiet_is_not_given_up_on() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("status.json");
        // Loading the tagger: a minute without a beat, having said it may take five.
        let status = |quiet: f64| serde_json::json!({ "state": "running", "beat": now_seconds() - 60.0, "quiet": quiet });
        write_json(&file, &status(300.0)).unwrap();
        assert!(alive_at(&file));
        // The same silence with no warning is a run that died.
        write_json(&file, &status(0.0)).unwrap();
        assert!(!alive_at(&file));
    }
}
