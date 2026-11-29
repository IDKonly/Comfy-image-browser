//! What the culled library already says about tags, and what to render next to learn more.
//!
//! The benchmark in [`super::benchmark`] asks a scorer a question about an image. This module
//! asks nobody anything. Picking out what is worth keeping is what this application is *for*,
//! so the library is already a labelled set: prompt in, binary verdict out.
//!
//! ## What counts as kept
//!
//! A render was kept if it ended up inside a `_Keep`. Everything else was not — including
//! `_Trash`, which is where a prompt goes that might be worth another try, not a verdict of
//! its own. Most rejects were deleted outright rather than filed, so the negatives that
//! survive are a fraction of the negatives there were; the labels are read from the database,
//! which still holds rows for images the folders no longer do.
//!
//! Renders are counted per *generation*: one seed saved four times is one render. Then the
//! generations of one prompt inside one session are folded into a single observation carrying
//! how many there were and how many were kept, because a prompt queued four times and kept
//! four times is one opinion, not four.
//!
//! A verdict mixes two things — the model made a mess of the prompt, or the prompt was never
//! to the user's taste — and the difference does not matter for the first question this
//! answers, which is *which tags cost renders*. It matters for the second, and that is what
//! the interaction below is for.
//!
//! ## What is not a tag
//!
//! The quality block a workflow opens every prompt with, and every artist tag wherever it
//! appears, are not things a picture is *of*. They are the dial the batch was rendered at.
//! The lexicon alone cannot find all of them — `@shim 46`, a handle newer than the dictionary,
//! or `flat color` and `narrow waist` written into a workflow's prefix all look like content
//! one tag at a time — so the block is learned from the library's own prompts
//! ([`Boilerplate`]). What it holds is pulled out of the tags being screened and into the
//! stratum, beside the LoRA stack it belongs with.
//!
//! It is left out of every prompt a [`Trial`] writes, too. The workflow that renders the trial
//! adds its own block, and a second copy in the queue text would be a prompt nobody runs.
//!
//! ## Strata
//!
//! Raw keep rates are worthless here. Only about a third of the library sits in a session
//! that was triaged at all — the rest was kept wholesale or lost wholesale, and a session
//! with one outcome cannot say which of its tags caused it. Keep rate swings wildly between
//! the sessions that remain, and
//! prompts carrying a named character's appearance block are kept at 89% against 59% for the
//! rest — so on a naive count every tag a character block happens to contain (`blue eyes`,
//! `streaked hair`, `twintails`) looks like a triumph of taste, at 100% keep. Every comparison
//! here is therefore made *within* a stratum — one folder, one day, one checkpoint, one LoRA
//! stack, one character — and pooled across strata with Cochran weights. A session where
//! everything was kept separates the outcome perfectly, carries no information about anything
//! inside it, and is dropped.
//!
//! That leaves what varies within a session on one character: the tags the wildcards drew.
//! Which is exactly the population the conflict rules act on.
//!
//! ## What this can and cannot conclude
//!
//! Screening is observational. A tag that co-occurs with a worse one inherits its verdict, and
//! no amount of stratifying fixes that. So the screen *proposes*: it ranks candidates by effect
//! and by how much of the library they touch, and controls the false discovery rate across the
//! several hundred tags it tests, because at 500 tags and p < 0.05 twenty-five findings are
//! free.
//!
//! What confirms is a [`Trial`]: prompts built as cells that differ by one tag on a base scene
//! taken from the library itself, rendered, and culled the same way. Two kinds:
//!
//! - **Rule trial** — a prompt where a conflict rule fires, and the same prompt resolved. Two
//!   cells. This is the comparison [`conflicts::Evidence::Rendered`] is written from.
//! - **Pair trial** — a tag pair over all four presence combinations. Four cells, so roughly
//!   twice the renders for the same precision, and the only design that separates "B is a bad
//!   tag" from "B is bad *next to* A". Only the second is a conflict.
//!
//! Each round's renders join the ledger, so the next round's screen is sharper and proposes
//! different candidates. Nothing is thrown away between rounds.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::super::tagdict::{normalize_tag, TagDict};
use super::super::utils::{split_prompt_tags, Rng};
use super::avoid::Avoided;
use super::boilerplate::Boilerplate;
use super::conflicts::{self, ResolveOptions};
use super::decompose::decompose;

/// Rows a stratum needs in each arm before it is allowed to contribute.
const MIN_CELL: usize = 10;
/// Rows carrying the tag, summed over contributing strata, before an effect is reported.
const MIN_SUPPORT: usize = 40;
/// Observations of one character before the character is held fixed by name rather than by
/// the coarse "has a block at all".
const MIN_CHARACTER: usize = 80;
/// Prompts shorter than this are fragments, not scenes.
const MIN_TAGS: usize = 8;
/// Prompts in one factorial block: sixteen different scenes, queued one after another.
///
/// Every question is balanced *inside* every block, so whatever the block shares cancels for
/// all of them at once and each render answers all of them at once. What a block shares is a
/// stretch of the session, not a scene. A round built on repeated scenes showed the same
/// scene sixteen times, and the keep rate fell from 39% the first time to 11% the sixteenth:
/// a scene seen often stops being looked at. So no scene is shown twice, and the block
/// instead absorbs what does drift across a long cull — how strict the judging has become by
/// the time it reaches this stretch.
const SPAN: usize = 16;
/// Questions a factorial round may ask, one column each.
const MAX_FACTORS: usize = COLUMNS.len();
/// The Sylvester columns the factors sit on.
///
/// Sixteen runs carry fifteen usable columns, so seven questions would fit — but a column is
/// not the only thing a question occupies. In a Sylvester matrix the elementwise product of
/// two columns *is* another column, so a pair's effect lands on whichever factor sits there
/// and the two cannot be told apart. Packing the columns full means every pair is confounded
/// with some main effect, and the round would report conflicts that are really the main
/// effects of other tags.
///
/// These five are chosen so that no pair's product is any column in use: the ten products
/// are 3, 5, 6, 7, 9, 10, 11, 12, 13, 14 — all distinct, and none of them a factor. So five
/// questions and all ten of their pairs are estimated separately, which is what lets a round
/// look for a conflict nobody declared.
const COLUMNS: [usize; 5] = [1, 2, 4, 8, 15];
/// A scene longer than this leaves no room for the factors. Long prompts are kept less often
/// to begin with, and every factor adds tags to half the cells it appears in.
const MAX_SCENE: usize = 30;
/// Prompts probed before giving up on learning what a rule drops.
const PROBE: usize = 40;
/// Tags of the library, most used first, tried as the other half of a rule's pair.
const CANDIDATES: usize = 400;
/// Renders that must separate two cells of one block in [`scatter`]'s queue.
#[cfg(test)]
const SPREAD: usize = 12;
/// Blocks below which a question is not worth asking this round. A dozen blocks carries
/// thirty points of interval, which is wider than any answer that would change a rule.
const MIN_BLOCKS: usize = 20;
/// Sessions a screening result must span before a round is spent on it. A finding that lives
/// in two sessions is a finding about two sessions: the library is rendered in themed
/// batches, and one batch's subject explains its own verdict.
const MIN_SPREAD: usize = 6;

// ---------------------------------------------------------------------- observations

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Keep,
    Drop,
}

/// One prompt the user has already judged, with the renders it was judged on.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Observation {
    pub file: String,
    pub verdict: Verdict,
    /// Generations of this prompt in this session — distinct seeds, not saved copies.
    #[serde(default = "one")]
    pub renders: usize,
    /// How many of them were kept. Zero is the verdict `Drop`.
    #[serde(default)]
    pub keeps: usize,
    /// The seed, before folding.
    #[serde(default)]
    pub seed: Option<i64>,
    /// Normalized, deduplicated, order dropped — nothing here is about tag order.
    pub tags: BTreeSet<String>,
    /// The character block's tags, held fixed rather than tested.
    pub character: BTreeSet<String>,
    /// The workflow's block and every artist tag: the batch's dial, not its subject. Held
    /// fixed, and never written into a prompt built from this one.
    #[serde(default)]
    pub style: BTreeSet<String>,
    /// `tags` in the order the prompt wrote them. A prompt built from this one keeps that
    /// order, because moving a tag is a difference of its own.
    #[serde(default)]
    pub written: Vec<String>,
    pub model: String,
    pub loras: Vec<String>,
    /// Folder the judging happened in — the `_Keep`/`_Trash` pair's parent.
    pub folder: String,
    /// `YYYY-MM-DD`, from the filename where it carries one.
    pub day: String,
}

fn one() -> usize {
    1
}

impl Observation {
    /// Whether this prompt ever produced something worth keeping. The outcome every table
    /// here is about: a prompt that never does is one the rules should have caught.
    fn kept(&self) -> usize {
        usize::from(self.keeps > 0)
    }

    /// The character's own name, when the block names one. A block without a name still pins
    /// an appearance, but two unnamed blocks are not the same girl, so they cannot share a
    /// stratum by name.
    fn character_name(&self) -> Option<&str> {
        self.character.iter().find(|t| t.contains('(')).map(String::as_str)
    }
}

/// Every render under these roots, kept or not.
///
/// Kept means filed into a `_Keep`. Everything else counts against the prompt — a render left
/// where it landed was looked at and passed over, which is the same answer as one moved to
/// `_Trash`. That is only true of a folder that has actually been gone through, and
/// [`Ledger::build`] is what drops the ones that have not.
pub fn read_labels(
    roots: &[String],
    dict: Option<&TagDict>,
    boiler: &Boilerplate,
) -> Vec<Observation> {
    use rayon::prelude::*;
    let mut files: Vec<(PathBuf, Verdict)> = Vec::new();
    for root in roots {
        for entry in walkdir::WalkDir::new(root).into_iter().filter_map(Result::ok) {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.into_path();
            if path.extension().is_some_and(|e| {
                let e = e.to_string_lossy().to_lowercase();
                e == "png" || e == "webp" || e == "jpg" || e == "jpeg"
            }) {
                let verdict = verdict_of(&path.to_string_lossy());
                files.push((path, verdict));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files.par_iter().filter_map(|(path, verdict)| observe(path, *verdict, dict, boiler)).collect()
}

/// Kept if any folder on the way to the file is a `_Keep`.
fn verdict_of(path: &str) -> Verdict {
    let kept = path
        .replace('\\', "/")
        .split('/')
        .any(|part| part.eq_ignore_ascii_case("_keep"));
    if kept { Verdict::Keep } else { Verdict::Drop }
}

fn observe(
    path: &Path,
    verdict: Verdict,
    dict: Option<&TagDict>,
    boiler: &Boilerplate,
) -> Option<Observation> {
    let meta = crate::metadata::read_metadata(path).ok()?;
    let prompt = meta.prompt?;
    Some(from_prompt_with(
        &path.to_string_lossy(),
        verdict,
        &prompt,
        meta.model.unwrap_or_default(),
        dict,
        boiler,
    ))
}

/// The parsing half of [`observe`], without a file to read or a library to learn from.
pub fn from_prompt(
    file: &str,
    verdict: Verdict,
    prompt: &str,
    model: String,
    dict: Option<&TagDict>,
) -> Observation {
    from_prompt_with(file, verdict, prompt, model, dict, &Boilerplate::default())
}

/// [`from_prompt`], with the workflow's block as the library taught it.
pub fn from_prompt_with(
    file: &str,
    verdict: Verdict,
    prompt: &str,
    model: String,
    dict: Option<&TagDict>,
    boiler: &Boilerplate,
) -> Observation {
    let raw = split_prompt_tags(prompt);
    let mut loras: Vec<String> = raw
        .iter()
        .filter_map(|t| {
            let t = t.trim();
            let inner = t.strip_prefix("<lora:")?.strip_suffix('>')?;
            Some(inner.split(':').next().unwrap_or(inner).to_string())
        })
        .collect();
    loras.sort();
    loras.dedup();

    let decomposed = decompose(&raw, dict);
    let mut tags = BTreeSet::new();
    let mut character = BTreeSet::new();
    let mut style = BTreeSet::new();
    for block in &decomposed.blocks {
        for tag in &block.tags {
            if tag.normalized.starts_with('<') {
                continue;
            }
            if block.component == "quality" || boiler.contains(&tag.normalized, dict) {
                style.insert(tag.normalized.clone());
                continue;
            }
            if block.component == "character" {
                character.insert(tag.normalized.clone());
            }
            tags.insert(tag.normalized.clone());
        }
    }
    let mut seen: HashSet<String> = HashSet::new();
    let written: Vec<String> = raw
        .iter()
        .map(|t| normalize_tag(t))
        .filter(|t| tags.contains(t) && seen.insert(t.clone()))
        .collect();

    let path = file.replace('\\', "/");
    let name = path.rsplit('/').next().unwrap_or(&path);
    // The render session. Named `2026-06-28_123937.png` by the workflow; a folder named for
    // the day is the fallback, for batches saved under a name of their own.
    let day = date_prefix(name)
        .or_else(|| path.split('/').rev().find_map(date_prefix))
        .unwrap_or_default();
    // The folder the culling happened in: the `_Keep`/`_Trash` bucket's parent.
    let folder = path.rsplitn(3, '/').nth(2).unwrap_or("").to_string();

    Observation {
        file: path.clone(),
        verdict,
        renders: 1,
        keeps: usize::from(verdict == Verdict::Keep),
        seed: None,
        tags,
        character,
        style,
        written,
        model,
        loras,
        folder,
        day,
    }
}

fn date_prefix(text: &str) -> Option<String> {
    let head = text.get(..10)?;
    let bytes = head.as_bytes();
    (bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit()))
    .then(|| head.to_string())
}

/// Every render the database remembers, kept or not.
///
/// The folders no longer hold what was deleted; the database often still does, because a row
/// is only pruned when its folder is rescanned. That makes it the fuller record, and the only
/// one that remembers prompts whose renders are all gone.
///
/// `exclude` drops folders by substring — `tag screening` is where prompts are collected from
/// elsewhere, so nothing in it is a judgement about the user's own generation.
pub fn read_history(
    db_path: &str,
    roots: &[String],
    exclude: &[String],
    dict: Option<&TagDict>,
) -> Result<(Vec<Observation>, Boilerplate), String> {
    use rayon::prelude::*;
    let conn = rusqlite::Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| format!("open the library: {e}"))?;
    let mut stmt = conn
        .prepare(
            "SELECT path, folder, prompt, model, seed, mtime FROM images \
             WHERE prompt IS NOT NULL AND prompt <> ''",
        )
        .map_err(|e| e.to_string())?;
    type Row = (String, String, String, Option<String>, Option<i64>, Option<i64>);
    let raw: Vec<Row> = stmt
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .filter(|row: &Row| {
            let lower = row.1.replace('\\', "/").to_lowercase();
            (roots.is_empty() || roots.iter().any(|r| lower.contains(&r.to_lowercase())))
                && !exclude.iter().any(|e| lower.contains(&e.to_lowercase()))
        })
        .collect();

    let boiler = Boilerplate::learn(raw.iter().map(|r| r.2.as_str()), dict);
    let observations = raw
        .par_iter()
        .map(|(path, folder, prompt, model, seed, mtime)| {
            let folder = folder.replace('\\', "/");
            let mut o = from_prompt_with(
                path,
                verdict_of(path),
                prompt,
                model.clone().unwrap_or_default(),
                dict,
                &boiler,
            );
            // The folder the render was made in, whichever bucket it was later filed into.
            o.folder = folder
                .split('/')
                .filter(|p| !p.eq_ignore_ascii_case("_keep") && !p.eq_ignore_ascii_case("_trash"))
                .collect::<Vec<_>>()
                .join("/");
            o.seed = *seed;
            if let Some(mtime) = mtime {
                o.day = utc_day(*mtime);
            }
            o
        })
        .collect();
    Ok((observations, boiler))
}

/// `YYYY-MM-DD` from unix seconds. Days are only ever compared with each other, so which
/// timezone draws the boundary does not matter as long as one does.
fn utc_day(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    // Days since 1970-01-01, by the civil-from-days algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", y + i64::from(m <= 2), m, d)
}

/// Collapse renders into one observation per prompt per session.
///
/// Two things are folded away. A generation saved several times is one render — four files
/// from one seed, one second apart, are the same picture. And a prompt queued several times
/// in one sitting is one opinion about that prompt, so its generations become counts on a
/// single row rather than several rows that would each vote.
pub fn fold(observations: Vec<Observation>) -> Vec<Observation> {
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut seeds: HashMap<usize, HashSet<i64>> = HashMap::new();
    let mut out: Vec<Observation> = Vec::new();
    for o in observations {
        let key = format!(
            "{}|{}|{}|{}|{}",
            o.folder,
            o.day,
            o.model,
            o.style.iter().cloned().collect::<Vec<_>>().join(","),
            o.tags.iter().cloned().collect::<Vec<_>>().join(",")
        );
        match index.get(&key) {
            Some(&at) => {
                // A seed already counted is the same generation saved again; it can still
                // carry the news that the picture was kept.
                let fresh = o.seed.is_none_or(|s| seeds.entry(at).or_default().insert(s));
                let row: &mut Observation = &mut out[at];
                if fresh {
                    row.renders += 1;
                    row.keeps += o.keeps;
                } else if o.keeps > 0 && row.keeps == 0 {
                    row.keeps = 1;
                }
                if row.keeps > 0 {
                    row.verdict = Verdict::Keep;
                    row.file = o.file;
                }
            }
            None => {
                index.insert(key, out.len());
                if let Some(seed) = o.seed {
                    seeds.entry(out.len()).or_default().insert(seed);
                }
                out.push(o);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------- the ledger

/// Every observation, with each one's stratum resolved.
pub struct Ledger {
    pub observations: Vec<Observation>,
    /// Parallel to `observations`: which stratum each belongs to.
    stratum: Vec<usize>,
    /// Per stratum: rows, and rows kept.
    totals: Vec<(usize, usize)>,
    labels: Vec<String>,
}

impl Ledger {
    /// Which stratum an observation belongs to — one session's checkpoint, day and character.
    pub fn stratum_of(&self, index: usize) -> usize {
        self.stratum.get(index).copied().unwrap_or(0)
    }

    pub fn build(observations: Vec<Observation>) -> Ledger {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for o in &observations {
            if let Some(name) = o.character_name() {
                *seen.entry(name).or_default() += 1;
            }
        }
        let who: Vec<&str> = observations
            .iter()
            .map(|o| match o.character_name() {
                // Held fixed by name only where the library has enough of that character to
                // hold it fixed; below that the name would split the stratum into ones and
                // twos, and a stratum of one compares nothing.
                Some(name) if seen.get(name).copied().unwrap_or(0) >= MIN_CHARACTER => name,
                _ if o.character.len() >= 6 => "(block)",
                _ => "(none)",
            })
            .collect();

        // Finest first. A row lands in the finest stratum that has enough company to compare
        // anything, and the LoRA stack is the only thing ever coarsened away. Neither the
        // session nor the character may be: a session is what decides whether anything was
        // kept at all, and the character is what every tag in a block would otherwise be
        // credited with. Rows still alone at the coarser level simply drop out later.
        let keys: [Box<dyn Fn(&Observation, &str) -> String>; 2] = [
            Box::new(|o: &Observation, w: &str| {
                let look: Vec<&str> = o
                    .loras
                    .iter()
                    .map(String::as_str)
                    .chain(o.style.iter().map(String::as_str))
                    .collect();
                format!("{}|{}|{}|{}|{}", o.folder, o.day, o.model, look.join("+"), w)
            }),
            Box::new(|o: &Observation, w: &str| format!("{}|{}|{}|*|{}", o.folder, o.day, o.model, w)),
        ];

        let mut assigned: Vec<Option<String>> = vec![None; observations.len()];
        for (depth, key) in keys.iter().enumerate() {
            let last = depth + 1 == keys.len();
            let mut counts: HashMap<String, usize> = HashMap::new();
            for (i, o) in observations.iter().enumerate() {
                if assigned[i].is_none() {
                    *counts.entry(key(o, who[i])).or_default() += 1;
                }
            }
            for (i, o) in observations.iter().enumerate() {
                if assigned[i].is_some() {
                    continue;
                }
                let k = key(o, who[i]);
                if last || counts[&k] >= 2 * MIN_CELL {
                    assigned[i] = Some(k);
                }
            }
        }

        let mut index: HashMap<String, usize> = HashMap::new();
        let mut labels: Vec<String> = Vec::new();
        let mut stratum = Vec::with_capacity(observations.len());
        let mut totals: Vec<(usize, usize)> = Vec::new();
        for (o, key) in observations.iter().zip(assigned) {
            let key = key.expect("the coarsest key takes every row");
            let id = *index.entry(key.clone()).or_insert_with(|| {
                labels.push(key);
                totals.push((0, 0));
                labels.len() - 1
            });
            totals[id].0 += 1;
            totals[id].1 += o.kept();
            stratum.push(id);
        }
        Ledger { observations, stratum, totals, labels }
    }

    pub fn len(&self) -> usize {
        self.observations.len()
    }

    pub fn is_empty(&self) -> bool {
        self.observations.is_empty()
    }

    pub fn kept(&self) -> usize {
        self.observations.iter().map(Observation::kept).sum()
    }

    pub fn strata(&self) -> usize {
        self.labels.len()
    }

    /// Strata that can say something: both verdicts occur, and there are rows to spare.
    pub fn informative(&self) -> usize {
        self.totals.iter().filter(|(n, k)| *n >= 2 * MIN_CELL && *k > 0 && k < n).count()
    }

    /// Rows inside a stratum that can say something. The rest of the ledger is sessions that
    /// were kept wholesale or lost wholesale, and they are read here only as a count.
    pub fn comparable(&self) -> usize {
        self.totals
            .iter()
            .filter(|(n, k)| *n >= 2 * MIN_CELL && *k > 0 && k < n)
            .map(|(n, _)| n)
            .sum()
    }

    pub fn renders(&self) -> usize {
        self.observations.iter().map(|o| o.renders).sum()
    }

    /// Whether keeping a render is the prompt's doing or the seed's.
    ///
    /// Of the prompts generated more than once in a comparable session, how many came out
    /// both ways — against how many would have, if each generation were an independent draw
    /// at its session's rate. Far fewer means the prompt decides; the same means the seed
    /// does, and no rule about prompts could help.
    pub fn consistency(&self) -> Repeats {
        let mut out = Repeats::default();
        for (stratum, &(n, k)) in self.totals.iter().enumerate() {
            if n < 2 * MIN_CELL || k == 0 || k == n {
                continue;
            }
            let rows: Vec<&Observation> = self
                .observations
                .iter()
                .zip(&self.stratum)
                .filter(|(_, &s)| s == stratum)
                .map(|(o, _)| o)
                .collect();
            let generations: usize = rows.iter().map(|o| o.renders).sum();
            let keeps: usize = rows.iter().map(|o| o.keeps).sum();
            if generations == 0 || keeps == 0 {
                continue;
            }
            let rate = keeps as f64 / generations as f64;
            for o in rows {
                if o.renders < 2 {
                    continue;
                }
                out.repeated += 1;
                out.mixed += usize::from(o.keeps > 0 && o.keeps < o.renders);
                out.expected +=
                    1.0 - rate.powi(o.renders as i32) - (1.0 - rate).powi(o.renders as i32);
            }
        }
        out
    }
}

/// How consistent a prompt's outcome is across generations. See [`Ledger::consistency`].
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Repeats {
    /// Prompts generated more than once inside a comparable session.
    pub repeated: usize,
    /// Of them, how many came out both kept and not.
    pub mixed: usize,
    /// How many would have, if the seed decided.
    pub expected: f64,
}

// ---------------------------------------------------------------------- statistics

/// One stratum's 2x2: rows and keeps with the thing, rows and keeps without it.
type Strat = (usize, usize, usize, usize);

/// A difference in keep rate, pooled over strata.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Effect {
    pub label: String,
    /// Keep rate with, minus keep rate without, in points.
    pub delta: f64,
    pub se: f64,
    pub low: f64,
    pub high: f64,
    pub p: f64,
    /// Benjamini-Hochberg false discovery rate across everything tested in the same pass.
    pub q: f64,
    pub with: (usize, usize),
    pub without: (usize, usize),
    /// Strata that contributed.
    pub strata: usize,
    /// Rows carrying it over rows in the ledger — how much of the library this touches.
    pub prevalence: f64,
    /// Tags that are in nearly every prompt this one is in. The screen cannot tell them
    /// apart: a wildcard file, or one character's uniform, moves as a block, and every tag in
    /// the block gets the block's verdict. A row with a long list here is one finding wearing
    /// several names.
    #[serde(default)]
    pub travels_with: Vec<String>,
}

/// Pool per-stratum risk differences with Cochran weights.
///
/// A stratum contributes only when both arms are big enough to estimate a rate and the
/// stratum's own verdicts are not all one way; the second condition is what keeps a session
/// the user kept wholesale from handing every tag in it a perfect score. The variance uses
/// rates smoothed by one success and one failure, so an arm that happens to be all-keep
/// claims uncertainty rather than none.
fn pool(cells: &[Strat], total: usize) -> Option<(f64, f64, (usize, usize), (usize, usize), usize)> {
    let (mut num, mut den, mut var) = (0.0, 0.0, 0.0);
    let (mut n1t, mut k1t, mut n0t, mut k0t, mut used) = (0, 0, 0, 0, 0);
    for &(n1, k1, n0, k0) in cells {
        if n1 < MIN_CELL || n0 < MIN_CELL || k1 + k0 == 0 || k1 + k0 == n1 + n0 {
            continue;
        }
        let (p1, p0) = (k1 as f64 / n1 as f64, k0 as f64 / n0 as f64);
        let (v1, v0) = ((k1 + 1) as f64 / (n1 + 2) as f64, (k0 + 1) as f64 / (n0 + 2) as f64);
        let w = (n1 * n0) as f64 / (n1 + n0) as f64;
        num += w * (p1 - p0);
        den += w;
        var += w * w * (v1 * (1.0 - v1) / n1 as f64 + v0 * (1.0 - v0) / n0 as f64);
        n1t += n1;
        k1t += k1;
        n0t += n0;
        k0t += k0;
        used += 1;
    }
    if den == 0.0 || n1t < MIN_SUPPORT || total == 0 {
        return None;
    }
    Some((num / den, var.sqrt() / den, (n1t, k1t), (n0t, k0t), used))
}

fn effect(label: String, cells: &[Strat], carriers: usize, total: usize) -> Option<Effect> {
    let (delta, se, with, without, strata) = pool(cells, total)?;
    if se <= 0.0 {
        return None;
    }
    Some(Effect {
        label,
        delta,
        se,
        low: delta - 1.96 * se,
        high: delta + 1.96 * se,
        p: two_sided(delta / se),
        q: 1.0,
        with,
        without,
        strata,
        prevalence: carriers as f64 / total as f64,
        travels_with: Vec::new(),
    })
}

/// Normal tail, two-sided. Abramowitz and Stegun 7.1.26 — good to about 1.5e-7, which is
/// several orders finer than anything a few hundred renders can resolve.
fn two_sided(z: f64) -> f64 {
    let x = z.abs() / std::f64::consts::SQRT_2;
    let t = 1.0 / (1.0 + 0.3275911 * x);
    let poly = t * (0.254829592
        + t * (-0.284496736 + t * (1.421413741 + t * (-1.453152027 + t * 1.061405429))));
    (poly * (-x * x).exp()).clamp(0.0, 1.0)
}

/// Benjamini-Hochberg, in place. Sorts by p as a side effect.
///
/// Several hundred tags get tested at once; at p < 0.05 that hands out a couple of dozen
/// findings for free. `q` is the share of claims at or above this one that are expected to be
/// wrong, which is the number worth acting on.
pub fn control_fdr(effects: &mut Vec<Effect>) {
    effects.sort_by(|a, b| a.p.total_cmp(&b.p));
    let m = effects.len() as f64;
    let mut running = 1.0_f64;
    for (i, e) in effects.iter_mut().enumerate().rev() {
        running = running.min(e.p * m / (i + 1) as f64).min(1.0);
        e.q = running;
    }
}

// ---------------------------------------------------------------------- screening

/// Every tag the ledger can say something about, ranked by how much it moves the keep rate.
///
/// Character tags are excluded, not because they say nothing but because they are held fixed:
/// inside a stratum a character's own hair colour barely varies, and where it does the answer
/// is about which characters the user likes, which no conflict rule can act on.
pub fn tag_effects(ledger: &Ledger) -> Vec<Effect> {
    let total = ledger.len();
    let mut carriers: HashMap<&str, usize> = HashMap::new();
    for o in &ledger.observations {
        for tag in &o.tags {
            if !o.character.contains(tag) {
                *carriers.entry(tag.as_str()).or_default() += 1;
            }
        }
    }

    let mut names: Vec<&str> = carriers
        .iter()
        .filter(|(_, &n)| n >= MIN_SUPPORT && n + MIN_SUPPORT <= total)
        .map(|(&t, _)| t)
        .collect();
    names.sort_unstable();

    let mut holders: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, o) in ledger.observations.iter().enumerate() {
        for tag in &o.tags {
            if let Some(list) = holders.get_mut(tag.as_str()) {
                list.push(i);
            } else if names.binary_search(&tag.as_str()).is_ok() {
                holders.insert(tag.as_str(), vec![i]);
            }
        }
    }

    // Every tag's per-stratum counts in one pass. Letting each tag scan the ledger for itself
    // took half a minute on a library of fifty thousand prompts.
    let mut with: HashMap<&str, Vec<(usize, usize)>> =
        names.iter().map(|&t| (t, vec![(0, 0); ledger.strata()])).collect();
    for (o, &s) in ledger.observations.iter().zip(&ledger.stratum) {
        for tag in &o.tags {
            if let Some(cells) = with.get_mut(tag.as_str()) {
                cells[s].0 += 1;
                cells[s].1 += o.kept();
            }
        }
    }

    use rayon::prelude::*;
    let mut out: Vec<Effect> = names
        .par_iter()
        .filter_map(|tag| {
            let cells: Vec<Strat> = with[tag]
                .iter()
                .zip(&ledger.totals)
                .map(|(&(n1, k1), &(n, k))| (n1, k1, n - n1, k - k1))
                .collect();
            effect(tag.to_string(), &cells, carriers[tag], total)
        })
        .collect();
    control_fdr(&mut out);

    // Companions only for the rows anyone reads or a round acts on: whatever survives the false
    // discovery rate loosely, and the extremes either way. The rest of several thousand tags
    // would cost seconds to annotate and never be shown.
    let mut by_delta: Vec<usize> = (0..out.len()).collect();
    by_delta.sort_by(|&a, &b| out[a].delta.total_cmp(&out[b].delta));
    let mut wanted = vec![false; out.len()];
    for &i in by_delta.iter().take(60).chain(by_delta.iter().rev().take(30)) {
        wanted[i] = true;
    }
    out.par_iter_mut().enumerate().for_each(|(i, e)| {
        if wanted[i] || e.q < 0.25 {
            e.travels_with = travelling_with(ledger, &e.label, &holders);
        }
    });
    out
}

/// Tags in at least four fifths of the prompts this one is in.
///
/// A wildcard file's tags arrive together, so they cannot be told apart by any amount of
/// arithmetic. Naming them beside the finding is the honest alternative to reporting each as
/// a discovery of its own.
fn travelling_with(
    ledger: &Ledger,
    tag: &str,
    holders: &HashMap<&str, Vec<usize>>,
) -> Vec<String> {
    let Some(mine) = holders.get(tag) else { return Vec::new() };
    let floor = (mine.len() * 4) / 5;
    let mut together: HashMap<&str, usize> = HashMap::new();
    for &i in mine {
        for other in &ledger.observations[i].tags {
            if other != tag && !ledger.observations[i].character.contains(other) {
                *together.entry(other.as_str()).or_default() += 1;
            }
        }
    }
    let mut close: Vec<(usize, &str)> = together
        .into_iter()
        .filter(|&(other, n)| {
            n >= floor.max(MIN_CELL)
                && holders.get(other).is_some_and(|all| all.len() <= mine.len() * 2)
        })
        .map(|(t, n)| (n, t))
        .collect();
    close.sort_unstable_by(|a, b| b.cmp(a));
    close.truncate(4);
    close.into_iter().map(|(_, t)| t.to_string()).collect()
}

/// The same question asked of each conflict rule: do the prompts it would fire on get kept
/// less often than the prompts it would leave alone?
///
/// Observational, so a rule can look bad because the prompts that trip it are unpleasant for
/// unrelated reasons. What it is good for is ordering: a rule that fires on a tenth of the
/// library and shows nothing is a rule not worth spending renders on.
pub fn rule_effects(ledger: &Ledger, dict: Option<&TagDict>) -> Vec<Effect> {
    let every: HashSet<String> = conflicts::catalog().iter().map(|r| r.id.to_string()).collect();
    let options = ResolveOptions { enabled_extra: &every, ..Default::default() };

    let fired: Vec<HashSet<&'static str>> = {
        use rayon::prelude::*;
        ledger
            .observations
            .par_iter()
            .map(|o| {
                let tags: Vec<String> = o.tags.iter().cloned().collect();
                let (_, edits) = conflicts::resolve(decompose(&tags, dict).placed().cloned().collect(), &options);
                edits.iter().map(|e| e.rule_id).collect()
            })
            .collect()
    };

    let total = ledger.len();
    let mut out = Vec::new();
    for rule in conflicts::catalog() {
        let carriers = fired.iter().filter(|f| f.contains(rule.id)).count();
        if carriers < MIN_SUPPORT {
            continue;
        }
        let mut with = vec![(0usize, 0usize); ledger.strata()];
        for ((o, &s), f) in ledger.observations.iter().zip(&ledger.stratum).zip(&fired) {
            if f.contains(rule.id) {
                with[s].0 += 1;
                with[s].1 += o.kept();
            }
        }
        let cells: Vec<Strat> = with
            .iter()
            .zip(&ledger.totals)
            .map(|(&(n1, k1), &(n, k))| (n1, k1, n - n1, k - k1))
            .collect();
        if let Some(e) = effect(rule.id.to_string(), &cells, carriers, total) {
            out.push(e);
        }
    }
    control_fdr(&mut out);
    out
}

/// A tag pair over all four presence combinations.
#[cfg(test)]
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Interaction {
    pub a: String,
    pub b: String,
    /// Rows and keeps for neither, a only, b only, both.
    pub cells: [(usize, usize); 4],
    /// `(both - a only) - (b only - neither)`, in points. Negative means B costs more beside
    /// A than it does alone, which is the only thing that makes a pair a conflict rather than
    /// two independently unwelcome tags.
    pub delta: f64,
    pub se: f64,
    pub low: f64,
    pub high: f64,
    pub strata: usize,
}

/// The interaction for one pair, where the ledger has all four cells inside single strata.
///
/// Usually it does not. Four cells at ten rows each inside one session is a lot to ask of data
/// nobody designed, which is why the question went to rendered rounds instead: first
/// [`pair_trial`], now a factorial round's crosses and the stage 1 screen. Kept, test-only, as
/// the observational estimate those are checked against.
#[cfg(test)]
pub fn interaction(ledger: &Ledger, a: &str, b: &str) -> Option<Interaction> {
    let mut cells = vec![[(0usize, 0usize); 4]; ledger.strata()];
    for (o, &s) in ledger.observations.iter().zip(&ledger.stratum) {
        let slot = usize::from(o.tags.contains(a)) + 2 * usize::from(o.tags.contains(b));
        cells[s][slot].0 += 1;
        cells[s][slot].1 += o.kept();
    }

    let (mut num, mut den) = (0.0, 0.0);
    let mut totals = [(0usize, 0usize); 4];
    let mut used = 0;
    for stratum in &cells {
        if stratum.iter().any(|&(n, _)| n < MIN_CELL) {
            continue;
        }
        let keeps: usize = stratum.iter().map(|&(_, k)| k).sum();
        let rows: usize = stratum.iter().map(|&(n, _)| n).sum();
        if keeps == 0 || keeps == rows {
            continue;
        }
        let rate = |i: usize| stratum[i].1 as f64 / stratum[i].0 as f64;
        let smooth = |i: usize| (stratum[i].1 + 1) as f64 / (stratum[i].0 + 2) as f64;
        let var: f64 = (0..4)
            .map(|i| {
                let p = smooth(i);
                p * (1.0 - p) / stratum[i].0 as f64
            })
            .sum();
        if var <= 0.0 {
            continue;
        }
        let d = (rate(3) - rate(1)) - (rate(2) - rate(0));
        num += d / var;
        den += 1.0 / var;
        for i in 0..4 {
            totals[i].0 += stratum[i].0;
            totals[i].1 += stratum[i].1;
        }
        used += 1;
    }
    if used == 0 {
        return None;
    }
    let delta = num / den;
    let se = (1.0 / den).sqrt();
    Some(Interaction {
        a: a.to_string(),
        b: b.to_string(),
        cells: totals,
        delta,
        se,
        low: delta - 1.96 * se,
        high: delta + 1.96 * se,
        strata: used,
    })
}

// ---------------------------------------------------------------------- the next round

/// What a cell is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Arm {
    /// A rule trial: the prompt as the generator would produce it.
    Conflict,
    /// A rule trial: the same prompt with the rule applied.
    Resolved,
    /// A pair trial cell, by which of the two tags it carries.
    Neither,
    OnlyA,
    OnlyB,
    Both,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cell {
    pub id: String,
    /// Which comparison this belongs to — a rule id, or `a × b`.
    pub unit: String,
    /// Cells sharing a block came from one base scene and differ only by the tags under test.
    pub block: String,
    pub arm: Arm,
    /// The prompt to render, quality prefix and all.
    pub text: String,
    /// What the cell is matched on when its render comes back: the same tags with the quality
    /// prefix taken off again, sorted. Two cells that differ only in their style trigger would
    /// otherwise be one prompt to the reader and two here.
    #[serde(default)]
    pub key: String,
    /// In a factorial round, the factors this cell has switched on. Empty in an arm-by-arm
    /// round, and empty too for the cell of a factorial block that has everything switched
    /// off — which is why the round carries its own factor list rather than inferring one.
    #[serde(default)]
    pub factors: Vec<String>,
}

/// One question a factorial round asks: tags a scene either carries or does not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Factor {
    pub id: String,
    pub add: Vec<String>,
}

/// Two factors whose *interaction* is the question, which is what a conflict rule claims:
/// not that either tag is bad, but that the two together cost more than each apart.
///
/// Declared before the round is rendered, so the round answers what it set out to ask rather
/// than whichever of the pairs turned out most striking afterwards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cross {
    /// The tag that makes the rule fire.
    pub trigger: String,
    /// The tag the rule would drop.
    pub victim: String,
    /// The rule this pair stands in for.
    pub label: String,
}

/// A round of renders, designed to answer what the screen could only propose.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Trial {
    pub id: String,
    pub cells: Vec<Cell>,
    /// The questions a factorial round asks. Empty in an arm-by-arm round, and what tells the
    /// two apart when the round is read back.
    #[serde(default)]
    pub factors: Vec<Factor>,
    #[serde(default)]
    pub crosses: Vec<Cross>,
}

impl Trial {
    /// A round built arm by arm, the way [`rule_trial`] and [`pair_trial`] build one.
    pub fn arms(id: impl Into<String>, cells: Vec<Cell>) -> Trial {
        Trial { id: id.into(), cells, factors: Vec::new(), crosses: Vec::new() }
    }

    /// One prompt per line, for the queue node.
    pub fn prompt_file(&self) -> String {
        let mut out = String::new();
        for cell in &self.cells {
            out.push_str(&cell.text);
            out.push('\n');
        }
        out
    }
}

/// Base scenes for a trial: real prompts from the ledger, one per line, longest first so a
/// scene has something to be about.
fn scenes<'a>(
    ledger: &'a Ledger,
    exclude: &[&str],
    cap: usize,
    want: usize,
    avoided: &Avoided,
) -> Vec<&'a Observation> {
    // By tag set, not by file: the ledger holds one row per prompt *per session*, so the
    // same prompt comes round again from another day. Two scenes that are the same prompt
    // would write the same cells, and a render can only answer for one of them.
    let mut seen: HashSet<String> = HashSet::new();
    let mut picked: Vec<&Observation> = Vec::new();
    // Spread over strata rather than taking a run of near-identical prompts from one session.
    let mut by_stratum: HashMap<usize, Vec<&Observation>> = HashMap::new();
    for (o, &s) in ledger.observations.iter().zip(&ledger.stratum) {
        // A scene carrying a tag the user filters out is one their generator would never
        // write now; judging it would be judging a prompt they do not make.
        if o.tags.len() < MIN_TAGS
            || o.tags.len() > cap
            || exclude.iter().any(|t| o.tags.contains(*t))
            || o.tags.iter().any(|t| avoided.hits(t))
        {
            continue;
        }
        by_stratum.entry(s).or_default().push(o);
    }
    let mut order: Vec<usize> = by_stratum.keys().copied().collect();
    order.sort_unstable();
    let mut round = 0;
    while picked.len() < want {
        let mut added = false;
        for s in &order {
            let Some(o) = by_stratum[s].get(round) else { continue };
            added = true;
            let mut key: Vec<&str> = o.tags.iter().map(String::as_str).collect();
            key.sort_unstable();
            if seen.insert(key.join(",")) {
                picked.push(o);
                if picked.len() == want {
                    return picked;
                }
            }
        }
        if !added {
            break;
        }
        round += 1;
    }
    picked
}

/// Write a scene back out as a prompt: the tags it keeps, in the order it wrote them, then
/// `add` in a fixed order.
///
/// No quality block and no artists — the workflow the trial is rendered with adds its own.
/// Appending the tags under test rather than inserting them keeps the cells of one block
/// identical up to those tags.
pub fn write_scene(scene: &Observation, keep: &HashSet<&str>, add: &[&str]) -> (String, String) {
    let mut out: Vec<&str> = scene
        .written
        .iter()
        .map(String::as_str)
        .filter(|t| keep.contains(t) && !add.contains(t))
        .collect();
    // An observation read from an older cache has no order; its sorted tags still work.
    if scene.written.is_empty() {
        out = scene.tags.iter().map(String::as_str).filter(|t| keep.contains(t) && !add.contains(t)).collect();
    }
    out.extend(add.iter().copied());
    let mut sorted = out.clone();
    sorted.sort_unstable();
    sorted.dedup();
    let text: Vec<String> = out.iter().map(|t| escaped(t)).collect();
    (text.join(", "), sorted.join(","))
}

/// A tag written out so the sampler reads its parentheses as part of the name.
///
/// Unescaped, `mari (blue archive)` is an emphasis group: the model is told `mari blue
/// archive` at 1.1 weight, and the character tag it was supposed to receive never arrives.
/// The key keeps the plain spelling, because a render comes back with the escape already
/// dropped by [`normalize_tag`] and has to match what the cell was built from.
fn escaped(tag: &str) -> String {
    if tag.contains(['(', ')']) {
        tag.replace('(', "\\(").replace(')', "\\)")
    } else {
        tag.to_string()
    }
}

/// A scene's own tags, with `add` appended and never repeated.
fn cell_text(scene: &Observation, add: &[&str]) -> (String, String) {
    let all: HashSet<&str> = scene.tags.iter().map(String::as_str).collect();
    write_scene(scene, &all, add)
}

/// Cells that test one pair: four per base scene.
///
/// The arm-by-arm round the lab no longer builds — pairs are asked by a factorial round's
/// crosses, or by [`super::screen::screen_trial`] in stage 1 — but still reads back. Tests
/// build one to check that reading.
#[doc(hidden)]
pub fn pair_trial(ledger: &Ledger, a: &str, b: &str, blocks: usize) -> Vec<Cell> {
    let unit = format!("{a} \u{d7} {b}");
    let mut cells = Vec::new();
    for (i, scene) in scenes(ledger, &[a, b], usize::MAX, blocks, &Avoided::default()).into_iter().enumerate() {
        let block = format!("{a}|{b}|{i:03}");
        for (arm, add) in [
            (Arm::Neither, Vec::new()),
            (Arm::OnlyA, vec![a]),
            (Arm::OnlyB, vec![b]),
            (Arm::Both, vec![a, b]),
        ] {
            let (text, key) = cell_text(scene, &add);
            cells.push(Cell {
                id: format!("{block}#{}", cells.len()),
                unit: unit.clone(),
                block: block.clone(),
                arm,
                text,
                key,
                factors: Vec::new(),
            });
        }
    }
    cells
}

/// Cells that test one rule: the prompts in the ledger it fires on, as they are and resolved.
///
/// The base scenes are prompts that already tripped the rule, so nothing has to be added to
/// make the conflict happen — it is the conflict the generator really produces.
///
/// Superseded, like [`pair_trial`], by the factorial round's rule crosses; kept for the tests
/// of how a `rule` outcome turns into evidence.
#[cfg(test)]
pub fn rule_trial(ledger: &Ledger, rule_id: &str, blocks: usize, dict: Option<&TagDict>) -> Vec<Cell> {
    let every: HashSet<String> = conflicts::catalog().iter().map(|r| r.id.to_string()).collect();
    let options = ResolveOptions { enabled_extra: &every, ..Default::default() };
    let mut cells = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for scene in scenes(ledger, &[], usize::MAX, usize::MAX, &Avoided::default()) {
        if cells.len() >= blocks * 2 {
            break;
        }
        let tags: Vec<String> = scene.tags.iter().cloned().collect();
        let placed: Vec<_> = decompose(&tags, dict).placed().cloned().collect();
        let before: Vec<String> = placed.iter().map(|t| t.normalized.clone()).collect();
        let (after, edits) = conflicts::resolve(placed, &options);
        if !edits.iter().any(|e| e.rule_id == rule_id) {
            continue;
        }
        // Only this rule, so the difference between the two cells belongs to it.
        if edits.iter().any(|e| e.rule_id != rule_id) {
            continue;
        }
        let resolved: Vec<String> = after.iter().map(|t| t.normalized.clone()).collect();
        if resolved.len() == before.len() || !seen.insert(before.join(",")) {
            continue;
        }
        let block = format!("{rule_id}|{:03}", cells.len() / 2);
        let (conflict_text, conflict_key) =
            write_scene(scene, &before.iter().map(String::as_str).collect(), &[]);
        let (resolved_text, resolved_key) =
            write_scene(scene, &resolved.iter().map(String::as_str).collect(), &[]);
        cells.push(Cell {
            id: format!("{block}#0"),
            unit: rule_id.to_string(),
            block: block.clone(),
            arm: Arm::Conflict,
            text: conflict_text,
            key: conflict_key,
            factors: Vec::new(),
        });
        cells.push(Cell {
            id: format!("{block}#1"),
            unit: rule_id.to_string(),
            block,
            arm: Arm::Resolved,
            text: resolved_text,
            key: resolved_key,
            factors: Vec::new(),
        });
    }
    cells
}

/// The sign of a Sylvester matrix entry, without building the matrix.
///
/// `H[row][col] = (-1)^popcount(row & col)`, so column 0 is all-on and every other column is
/// exactly half on, half off, and orthogonal to every other column. `true` is on.
fn hadamard(row: usize, col: usize) -> bool {
    (row & col).count_ones() % 2 == 0
}

/// Which column a factor takes.
///
/// Fixed, not rotated: [`COLUMNS`] already keeps every pair's product off every factor, so
/// there is nothing left for a rotation to shake loose.
fn column(factor: usize) -> usize {
    COLUMNS[factor]
}

/// The two tags a rule fires on, learned from the library rather than read off the rule.
///
/// A rule is written in terms of regions and roles, not tag pairs, so what it fires on cannot
/// be quoted from its definition. What can be done is to watch it work. The tag it drops is
/// the **victim**, taken from prompts the library already holds. The **trigger** is then the
/// most-used tag in the library that fires the rule when it stands beside that victim and
/// nothing else.
///
/// Asking it that way round matters. Most of these rules fire on a whole class — `state.nude`
/// fires on any garment at all — so no single tag is *the* trigger, and asking which tag
/// stops the rule when taken away elects whichever oddity happened to be the only garment in
/// a prompt. Asking which common tag fires it on its own elects a garment the library
/// actually uses, and verifies the pair at the same time: the round is about to render
/// exactly that pair, so it had better trip the rule on its own.
fn rule_pair(ledger: &Ledger, rule_id: &str, dict: Option<&TagDict>) -> Option<Cross> {
    let every: HashSet<String> = conflicts::catalog().iter().map(|r| r.id.to_string()).collect();
    let options = ResolveOptions { enabled_extra: &every, ..Default::default() };
    let mut victims: HashMap<&str, usize> = HashMap::new();
    let mut probed = 0;
    for o in &ledger.observations {
        if probed >= PROBE {
            break;
        }
        let tags: Vec<String> = o.tags.iter().cloned().collect();
        let placed: Vec<_> = decompose(&tags, dict).placed().cloned().collect();
        let (_, edits) = conflicts::resolve(placed.clone(), &options);
        let Some(edit) = edits.iter().find(|e| e.rule_id == rule_id) else { continue };
        let Some(victim) = placed.iter().find(|t| t.tag == edit.tag) else { continue };
        probed += 1;
        // The victim is looked up in the ledger's own vocabulary so the round can write it
        // back out as a tag; `Edit` carries the prompt's spelling, not the normalized one.
        if let Some(found) = o.tags.iter().find(|t| **t == victim.normalized) {
            *victims.entry(found.as_str()).or_default() += 1;
        }
    }
    // Ties go to the alphabetically earlier tag, so a round is reproducible.
    let victim = victims
        .into_iter()
        .filter(|&(_, n)| n >= 2)
        .max_by_key(|&(tag, n)| (n, std::cmp::Reverse(tag)))
        .map(|(tag, _)| tag.to_string())?;

    let mut common: HashMap<&str, usize> = HashMap::new();
    for o in &ledger.observations {
        for tag in &o.tags {
            if *tag != victim && !o.character.contains(tag) {
                *common.entry(tag.as_str()).or_default() += 1;
            }
        }
    }
    let mut candidates: Vec<(&str, usize)> = common.into_iter().collect();
    candidates.sort_by_key(|&(tag, n)| (std::cmp::Reverse(n), tag));
    candidates.truncate(CANDIDATES);
    for (candidate, _) in candidates {
        let pair = [candidate.to_string(), victim.clone()];
        let placed: Vec<_> = decompose(&pair, dict).placed().cloned().collect();
        let (_, edits) = conflicts::resolve(placed, &options);
        if edits.iter().any(|e| e.rule_id == rule_id) {
            return Some(Cross {
                trigger: candidate.to_string(),
                victim,
                label: rule_id.to_string(),
            });
        }
    }
    None
}

/// Cells for a factorial round: blocks of [`SPAN`] different scenes, every factor switched on
/// in half of each block.
///
/// Every cell is its own scene, so the tags under test are never the only thing that changed
/// between two pictures the user sees — the difference is hidden among everything else that
/// differs, which is what lets a verdict be about the picture rather than about spotting what
/// moved. The estimator's variance is `4 σ²/N` whichever way the renders are cut up, so the
/// round still answers every question with every render; it pays for the hiding with the
/// spread between scenes, about a third more renders for the same interval.
pub fn factorial_trial(
    ledger: &Ledger,
    factors: &[Factor],
    blocks: usize,
    avoided: &Avoided,
) -> Vec<Cell> {
    let mut cells = Vec::new();
    if factors.is_empty() || factors.len() > MAX_FACTORS {
        return cells;
    }
    let exclude: Vec<&str> =
        factors.iter().flat_map(|f| f.add.iter().map(String::as_str)).collect();
    let pool = scenes(ledger, &exclude, MAX_SCENE, blocks * SPAN, avoided);
    let mut rng = Rng(0x5eed_f00d | 1);
    for (b, chunk) in pool.chunks_exact(SPAN).enumerate() {
        // `scenes` hands them out a stratum at a time; which scene gets which row is drawn,
        // so no factor pattern is tied to where in the library its scene came from.
        let mut chunk: Vec<&Observation> = chunk.to_vec();
        for i in (1..chunk.len()).rev() {
            let j = (rng.next_u64() % (i as u64 + 1)) as usize;
            chunk.swap(i, j);
        }
        let block = format!("factorial|{b:04}");
        for (row, scene) in chunk.into_iter().enumerate() {
            let mut on: Vec<String> = Vec::new();
            let mut add: Vec<&str> = Vec::new();
            for (i, factor) in factors.iter().enumerate() {
                // Row zero of a Sylvester matrix is all ones. Folding every other block over
                // turns half of those prompts into a scene with nothing added, which costs the
                // design nothing — inverting a whole block leaves each factor at half on, and
                // each pair at a quarter — and keeps the round's prompts nearer their own length.
                if hadamard(row, column(i)) != (b % 2 == 1) {
                    on.push(factor.id.clone());
                    add.extend(factor.add.iter().map(String::as_str));
                }
            }
            let (text, key) = cell_text(scene, &add);
            cells.push(Cell {
                id: format!("{block}#{row}"),
                unit: "factorial".to_string(),
                block: block.clone(),
                arm: Arm::Neither,
                text,
                key,
                factors: on,
            });
        }
    }
    cells
}

/// Queue order for a factorial round: blocks one after another, each block's prompts in a
/// drawn order.
///
/// Blocks are kept whole because a block *is* a stretch of the session; spreading one across
/// the queue would hand it the whole cull's drift instead of cancelling it. Inside a block the
/// order is drawn so the all-on (or all-off) row is not always the one judged first.
fn queue(cells: Vec<Cell>, seed: u64) -> Vec<Cell> {
    let mut rng = Rng(seed | 1);
    let mut out = Vec::with_capacity(cells.len());
    for block in cells.chunk_by(|a, b| a.block == b.block) {
        let mut block = block.to_vec();
        for i in (1..block.len()).rev() {
            let j = (rng.next_u64() % (i as u64 + 1)) as usize;
            block.swap(i, j);
        }
        out.extend(block);
    }
    out
}

/// What to render next: the questions the screen left open, all of them at once.
///
/// Candidates are ordered by how much of the library they touch times the worst they could
/// plausibly be doing, so a round never spends renders re-confirming something settled and
/// never spends them on a rule that fires twice a year. What has changed is that the round no
/// longer has to *choose* between the two or three it can afford: the factors are orthogonal
/// inside every block, so each render answers every question and the budget buys precision
/// rather than coverage.
pub fn propose(
    ledger: &Ledger,
    rules: &[Effect],
    tags: &[Effect],
    budget: usize,
    dict: Option<&TagDict>,
    avoided: &Avoided,
) -> Trial {
    let mut wanted: Vec<(f64, &Effect)> = rules
        .iter()
        .filter(|e| e.strata >= MIN_SPREAD)
        .map(|e| (e.prevalence * (-e.low).max(0.0), e))
        .filter(|(score, _)| *score > 0.0)
        .collect();
    wanted.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.label.cmp(&b.1.label)));

    let mut factors: Vec<Factor> = Vec::new();
    let mut crosses: Vec<Cross> = Vec::new();
    let mut taken: HashSet<String> = HashSet::new();
    // A rule costs two columns — one per side — because the rule's claim is about the two
    // together, and a single column could not tell "this tag is disliked" from "these two
    // fight". One column is held back for a tag, so a round that learns nothing about its
    // rules still learns something.
    for (_, rule) in &wanted {
        if factors.len() + 2 > MAX_FACTORS {
            break;
        }
        let Some(cross) = rule_pair(ledger, &rule.label, dict) else { continue };
        // A rule whose pair the user already filters out is a question they have answered.
        if avoided.hits(&cross.trigger) || avoided.hits(&cross.victim) {
            continue;
        }
        if !taken.insert(cross.trigger.clone()) {
            continue;
        }
        if !taken.insert(cross.victim.clone()) {
            taken.remove(&cross.trigger);
            continue;
        }
        factors.push(Factor { id: cross.trigger.clone(), add: vec![cross.trigger.clone()] });
        factors.push(Factor { id: cross.victim.clone(), add: vec![cross.victim.clone()] });
        crosses.push(cross);
    }

    // The columns left over go to the worst tags the screen found. A tag that never arrives
    // without its neighbours cannot be tested apart from them, and spending a column on one
    // of them would answer for the wildcard file rather than for the tag.
    let mut suspects: Vec<&Effect> = tags
        .iter()
        .filter(|e| {
            e.q < 0.1
                && e.delta < 0.0
                && e.prevalence > 0.01
                && e.strata >= MIN_SPREAD
                && e.travels_with.is_empty()
                // Already filtered out: the user has said so, and a round would only say it
                // back to them.
                && !avoided.hits(&e.label)
        })
        .collect();
    suspects.sort_by(|a, b| a.delta.total_cmp(&b.delta).then_with(|| a.label.cmp(&b.label)));

    // If two columns are free, the worst tag goes in paired against the tag it most often
    // arrives with — the shape a new rule would have, and the only way to tell a tag that is
    // disliked from a tag that is disliked *here*.
    if factors.len() + 2 <= MAX_FACTORS {
        for suspect in &suspects {
            if taken.contains(&suspect.label) {
                continue;
            }
            let Some(partner) = companion(ledger, &suspect.label) else { continue };
            if taken.contains(&partner) || avoided.hits(&partner) {
                continue;
            }
            taken.insert(suspect.label.clone());
            taken.insert(partner.clone());
            factors.push(Factor { id: partner.clone(), add: vec![partner.clone()] });
            factors.push(Factor { id: suspect.label.clone(), add: vec![suspect.label.clone()] });
            crosses.push(Cross {
                label: format!("{} \u{d7} {partner}", suspect.label),
                trigger: partner,
                victim: suspect.label.clone(),
            });
            break;
        }
    }

    for suspect in suspects {
        if factors.len() >= MAX_FACTORS {
            break;
        }
        if !taken.insert(suspect.label.clone()) {
            continue;
        }
        factors.push(Factor { id: suspect.label.clone(), add: vec![suspect.label.clone()] });
    }

    let cells = factorial_trial(ledger, &factors, budget / SPAN, avoided);
    let (factors, crosses) = if cells.len() < MIN_BLOCKS * SPAN {
        (Vec::new(), Vec::new())
    } else {
        (factors, crosses)
    };
    let cells = if factors.is_empty() { Vec::new() } else { cells };
    let id = format!("{:08x}", fnv(&cells.iter().map(|c| c.text.as_str()).collect::<String>()));
    let cells = queue(cells, fnv(&id));
    Trial { id, cells, factors, crosses }
}

/// Queue order in which nothing gives the comparison away.
///
/// Built in blocks, the cells of one scene would render one after another, and culling them
/// would become spotting the difference between neighbours — a choice between arms, not a
/// judgement of each picture. So the round is shuffled, and then spread so that no two cells
/// of one block land within [`SPREAD`] renders of each other wherever the round is big enough
/// to allow it. Matching a render back to its cell goes by the tags, so order costs nothing.
///
/// Only an arm-by-arm round culled by hand needs this, and the lab no longer builds one: a
/// factorial round is queued by [`queue`], and a stage 1 round is judged by the tagger, which
/// cannot compare neighbours.
#[cfg(test)]
fn scatter(cells: Vec<Cell>, seed: u64) -> Vec<Cell> {
    let mut pending = cells;
    let mut rng = Rng(seed | 1);
    for i in (1..pending.len()).rev() {
        let j = (rng.next_u64() % (i as u64 + 1)) as usize;
        pending.swap(i, j);
    }
    let mut left: HashMap<String, usize> = HashMap::new();
    for cell in &pending {
        *left.entry(cell.block.clone()).or_default() += 1;
    }
    // Keeping a scene apart from itself needs more other scenes than the gap is wide.
    let spread = SPREAD.min(left.len().saturating_sub(1)).max(1);
    let mut out: Vec<Cell> = Vec::with_capacity(pending.len());
    while !pending.is_empty() {
        let recent: HashSet<&str> =
            out.iter().rev().take(spread).map(|c| c.block.as_str()).collect();
        // Any cell allowed here, at even odds. Favouring scenes with more cells left would keep
        // the tail of the queue from clumping, but it front-loads every four-cell comparison —
        // a pattern of its own. The tail is handled below instead.
        let allowed: Vec<(usize, usize)> = pending
            .iter()
            .enumerate()
            .filter(|(_, c)| !recent.contains(c.block.as_str()))
            .map(|(i, _)| (i, 1))
            .collect();
        let total: usize = allowed.iter().map(|&(_, w)| w).sum();
        if total == 0 {
            // Every scene still waiting was placed a moment ago. Tuck the cell back into the
            // queue where its own scene is far enough away on both sides; inserting only ever
            // pushes other cells further apart.
            let next = pending.remove(0);
            *left.get_mut(&next.block).expect("counted") -= 1;
            let clear = |j: usize| {
                out[j.saturating_sub(spread)..(j + spread).min(out.len())]
                    .iter()
                    .all(|c| c.block != next.block)
            };
            let start = (rng.next_u64() % (out.len() as u64 + 1)) as usize;
            let at = (0..=out.len())
                .map(|k| (start + k) % (out.len() + 1))
                .find(|&j| clear(j))
                .unwrap_or(out.len());
            out.insert(at, next);
            continue;
        }
        let at = {
            let mut draw = (rng.next_u64() % total as u64) as usize;
            allowed
                .iter()
                .find(|&&(_, w)| {
                    if draw < w {
                        true
                    } else {
                        draw -= w;
                        false
                    }
                })
                .map_or(0, |&(i, _)| i)
        };
        let next = pending.remove(at);
        *left.get_mut(&next.block).expect("counted") -= 1;
        out.push(next);
    }
    out
}

/// The tag worth pairing this one against: the one that arrives with it far more often than
/// chance would explain.
///
/// Raw co-occurrence is no good — it elects `1girl`, which is in everything and so cannot fill
/// the cells that lack it. What a conflict looks like in the library is two tags that keep
/// turning up together, so the score is lift, and the field is narrowed to tags common enough
/// to build four cells from and rare enough that "without it" is a real prompt.
fn companion(ledger: &Ledger, tag: &str) -> Option<String> {
    let total = ledger.len() as f64;
    let mut together: HashMap<&str, usize> = HashMap::new();
    let mut overall: HashMap<&str, usize> = HashMap::new();
    let mut carriers = 0usize;
    for o in &ledger.observations {
        let has = o.tags.contains(tag);
        carriers += usize::from(has);
        for other in &o.tags {
            if other == tag || o.character.contains(other) {
                continue;
            }
            *overall.entry(other.as_str()).or_default() += 1;
            if has {
                *together.entry(other.as_str()).or_default() += 1;
            }
        }
    }
    if carriers == 0 {
        return None;
    }
    let mut best: Option<(f64, &str)> = None;
    for (other, &n) in &together {
        let seen = overall[other];
        let share = seen as f64 / total;
        if n < MIN_CELL || seen < MIN_SUPPORT || !(0.02..=0.40).contains(&share) {
            continue;
        }
        let lift = (n as f64 / carriers as f64) / share;
        // Ties go to the alphabetically earlier tag, so a round is reproducible.
        if best.is_none_or(|(score, held)| (lift, *other) > (score, held)) {
            best = Some((lift, other));
        }
    }
    best.map(|(_, t)| t.to_string())
}

fn fnv(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in text.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

// ---------------------------------------------------------------------- reading a round back

/// What a trial found, once its renders have been culled.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub unit: String,
    /// `rule` or `pair` in an arm-by-arm round; `factor` or `cross` in a factorial one.
    pub kind: &'static str,
    /// Blocks where every arm was rendered and judged. A block missing an arm is dropped
    /// whole: half a block answers nothing and its scene would bias whatever it was paired
    /// against.
    pub blocks: usize,
    /// Per arm: rendered, kept.
    pub arms: Vec<(Arm, usize, usize)>,
    /// For a rule, the keep rate resolving buys. For a pair, the interaction: what the two
    /// tags cost together beyond what they cost apart.
    pub delta: f64,
    pub se: f64,
    pub low: f64,
    pub high: f64,
    /// Benjamini-Hochberg false discovery rate over everything this round asked. A factorial
    /// round asks ten questions at once, and at p < 0.05 that hands out half a finding for
    /// free; `q` is what is worth acting on.
    #[serde(default)]
    pub q: f64,
}

impl Outcome {
    fn rate(&self, arm: Arm) -> f64 {
        self.arms
            .iter()
            .find(|(a, ..)| *a == arm)
            .map_or(f64::NAN, |&(_, n, k)| k as f64 / n.max(1) as f64)
    }

    /// What the rule's `evidence` becomes, for a rule trial.
    ///
    /// [`conflicts::Evidence::Rendered`] counts failures, and a render nobody kept is the
    /// failure this measures, so the shares are the keep rates turned around. Whether the
    /// rule survives is then [`conflicts::Evidence::rejects`]'s decision, on the same bar
    /// every other rule was held to.
    pub fn evidence(&self) -> Option<conflicts::Evidence> {
        if self.blocks == 0 {
            return None;
        }
        // A cross is the rule's claim tested directly: the two tags together, against what
        // the two would give together if they did not fight. That second figure is not the
        // trigger-alone cell. Comparing against trigger-alone hands the rule the whole cost
        // of the victim tag — `no panties` cost eight points beside a shirt and eight points
        // without one, which is a tag being disliked, not a contradiction, and a rule that
        // drops it would be credited for removing a conflict that was never there. The
        // expectation takes each tag's own cost out, so only what the pair adds is left.
        let (conflict, resolved) = match self.kind {
            "rule" => (self.rate(Arm::Conflict), self.rate(Arm::Resolved)),
            // A cross between two suspect tags is a question about the tags, not about a
            // rule; there is nothing in the catalog for its answer to be pasted into.
            // `scan` never lands here: a pair nobody declared is a lead, not a verdict.
            "cross" if conflicts::catalog().iter().any(|r| r.id == self.unit) => {
                let apart = self.rate(Arm::OnlyA) + self.rate(Arm::OnlyB) - self.rate(Arm::Neither);
                (self.rate(Arm::Both), apart.clamp(0.0, 1.0))
            }
            _ => return None,
        };
        Some(conflicts::Evidence::Rendered {
            conflict: (1.0 - conflict) as f32,
            resolved: (1.0 - resolved) as f32,
            pairs: self.blocks.min(u16::MAX as usize) as u16,
        })
    }

    /// The line to paste into the rule's `evidence`.
    pub fn as_evidence(&self) -> Option<String> {
        match self.evidence()? {
            conflicts::Evidence::Rendered { conflict, resolved, pairs } => Some(format!(
                "Evidence::Rendered {{ conflict: {conflict:.2}, resolved: {resolved:.2}, pairs: {pairs} }}"
            )),
            _ => None,
        }
    }
}

/// What the trial's renders say, read back through the blocks they were designed as.
///
/// Build `rendered` from the folder the trial was rendered into and nothing else. A cell's
/// text is a real prompt — the unresolved arm of a rule trial is one the library already
/// holds — so a ledger spanning the whole library would match a cell to a render made months
/// before the trial existed.
///
/// Arms of a block share a base scene, which is the whole point of building them that way:
/// the comparison is made inside each block and averaged over blocks, so everything the scene
/// decides — the character, the setting, how hard the prompt was — cancels instead of
/// widening the interval.
pub fn measure(trial: &Trial, rendered: &Ledger) -> Vec<Outcome> {
    use rayon::prelude::*;
    // Each render goes to the largest cell whose tags it carries. Usually that is an exact
    // match. But a render's prompt also carries whatever the workflow put in front of it, and
    // unless the reader already knows that block — which would mean reading the library first —
    // those tags look like content. Every cell's tags are a subset of the prompt rendered from
    // it, and a larger cell of the same block needs a tag the render does not have, so the
    // largest subset is still the right cell. A render two cells fit equally is left out.
    let cells: Vec<(HashSet<&str>, &str)> = trial
        .cells
        .iter()
        .map(|c| (c.key.split(',').filter(|t| !t.is_empty()).collect(), c.key.as_str()))
        .collect();
    let assigned: Vec<Option<(&str, usize)>> = rendered
        .observations
        .par_iter()
        .map(|o| {
            let mine: HashSet<&str> = o.tags.iter().chain(&o.style).map(String::as_str).collect();
            let mut best: Option<(usize, &str)> = None;
            let mut tied = false;
            for (set, key) in &cells {
                if set.is_empty() || set.len() > mine.len() || !set.is_subset(&mine) {
                    continue;
                }
                match best {
                    Some((size, _)) if size > set.len() => {}
                    // The same prompt listed twice is one answer, not two candidates.
                    Some((size, held)) if size == set.len() => tied |= held != *key,
                    _ => {
                        best = Some((set.len(), key));
                        tied = false;
                    }
                }
            }
            best.filter(|_| !tied).map(|(_, key)| (key, o.kept()))
        })
        .collect();
    let mut judged: HashMap<&str, (usize, usize)> = HashMap::new();
    for (key, kept) in assigned.into_iter().flatten() {
        let entry = judged.entry(key).or_default();
        entry.0 += 1;
        entry.1 += kept;
    }

    if !trial.factors.is_empty() {
        let mut out = factorial(trial, &judged);
        // The declared questions are corrected among themselves; `factorial` has already
        // corrected the scan among itself. Mixing the two families would let eighteen
        // afterthoughts raise the bar on the three questions the round was built to answer.
        let mut asked: Vec<Outcome> = out.iter().filter(|o| o.kind != "scan").cloned().collect();
        rank(&mut asked);
        asked.extend(out.drain(..).filter(|o| o.kind == "scan"));
        return asked;
    }

    let mut units: Vec<&str> = trial.cells.iter().map(|c| c.unit.as_str()).collect();
    units.sort_unstable();
    units.dedup();

    let mut out = Vec::new();
    for unit in units {
        let cells: Vec<&Cell> = trial.cells.iter().filter(|c| c.unit == unit).collect();
        let kind = if cells.iter().any(|c| c.arm == Arm::Conflict) { "rule" } else { "pair" };
        let wanted: &[Arm] = if kind == "rule" {
            &[Arm::Conflict, Arm::Resolved]
        } else {
            &[Arm::Neither, Arm::OnlyA, Arm::OnlyB, Arm::Both]
        };

        let mut blocks: HashMap<&str, HashMap<Arm, (usize, usize)>> = HashMap::new();
        for cell in &cells {
            if let Some(&(n, k)) = judged.get(cell.key.as_str()) {
                let slot = blocks.entry(cell.block.as_str()).or_default().entry(cell.arm).or_default();
                slot.0 += n;
                slot.1 += k;
            }
        }

        let mut deltas: Vec<f64> = Vec::new();
        let mut arms: Vec<(Arm, usize, usize)> = wanted.iter().map(|&a| (a, 0, 0)).collect();
        for found in blocks.values() {
            if wanted.iter().any(|a| found.get(a).is_none_or(|&(n, _)| n == 0)) {
                continue;
            }
            let rate = |a: Arm| {
                let (n, k) = found[&a];
                k as f64 / n as f64
            };
            deltas.push(if kind == "rule" {
                rate(Arm::Resolved) - rate(Arm::Conflict)
            } else {
                (rate(Arm::Both) - rate(Arm::OnlyA)) - (rate(Arm::OnlyB) - rate(Arm::Neither))
            });
            for slot in &mut arms {
                let (n, k) = found[&slot.0];
                slot.1 += n;
                slot.2 += k;
            }
        }

        out.push(summarise(unit.to_string(), kind, &deltas, arms));
    }
    rank(&mut out);
    out
}

/// Blocks averaged into one answer. The spread *between* blocks is the whole standard error:
/// each block already contains its own comparison, so nothing has to be assumed about how
/// alike two scenes are.
fn summarise(
    unit: String,
    kind: &'static str,
    deltas: &[f64],
    arms: Vec<(Arm, usize, usize)>,
) -> Outcome {
    let blocks = deltas.len();
    let (delta, se) = match blocks {
        0 => (f64::NAN, f64::NAN),
        1 => (deltas[0], f64::NAN),
        n => {
            let mean = deltas.iter().sum::<f64>() / n as f64;
            let var = deltas.iter().map(|d| (d - mean).powi(2)).sum::<f64>() / (n - 1) as f64;
            (mean, (var / n as f64).sqrt())
        }
    };
    Outcome {
        unit,
        kind,
        blocks,
        arms,
        delta,
        se,
        low: delta - 1.96 * se,
        high: delta + 1.96 * se,
        q: 1.0,
    }
}

/// A round outcome's two-sided p. Blocks that all agree exactly leave no spread to put an
/// interval on; that is certainty, not doubt, when there are enough of them and the difference
/// is not zero — an automatic round, whose tagger gives the same verdict every time, can say
/// that. A lone block, or no difference, says nothing.
fn p_of(o: &Outcome) -> f64 {
    if o.se > 0.0 && o.se.is_finite() {
        two_sided(o.delta / o.se)
    } else if o.se == 0.0 && o.blocks >= MIN_BLOCKS && o.delta != 0.0 && o.delta.is_finite() {
        0.0
    } else {
        1.0
    }
}

/// Benjamini-Hochberg over the round, strongest first.
fn rank(out: &mut [Outcome]) {
    out.sort_by(|a, b| p_of(a).total_cmp(&p_of(b)).then_with(|| a.unit.cmp(&b.unit)));
    let m = out.len() as f64;
    let mut running = 1.0_f64;
    for (i, o) in out.iter_mut().enumerate().rev() {
        let p = p_of(o);
        running = running.min(p * m / (i + 1) as f64).min(1.0);
        o.q = running;
    }
}

/// What a factorial round found: one answer per factor, plus one per declared cross.
///
/// Every complete block contributes to every question. A factor's cells are half on and half
/// off *within* the block by construction, so the block's own difficulty cancels, and two
/// factors never share a column, so neither stands in for the other.
fn factorial(trial: &Trial, judged: &HashMap<&str, (usize, usize)>) -> Vec<Outcome> {
    let mut sized: HashMap<&str, usize> = HashMap::new();
    for cell in &trial.cells {
        *sized.entry(cell.block.as_str()).or_default() += 1;
    }
    let mut blocks: HashMap<&str, Vec<(&Cell, usize, usize)>> = HashMap::new();
    for cell in &trial.cells {
        if let Some(&(n, k)) = judged.get(cell.key.as_str()) {
            if n > 0 {
                blocks.entry(cell.block.as_str()).or_default().push((cell, n, k));
            }
        }
    }
    // A block missing a cell is dropped whole: its remaining cells are no longer balanced,
    // and an unbalanced block would hand the scene's own difficulty to whichever factor
    // happens to be on in what is left.
    let mut whole: Vec<&Vec<(&Cell, usize, usize)>> = blocks
        .iter()
        .filter(|(block, found)| found.len() == sized[**block])
        .map(|(_, found)| found)
        .collect();
    whole.sort_by_key(|found| found[0].0.block.as_str());

    let mut out = Vec::new();
    for factor in &trial.factors {
        let mut deltas = Vec::new();
        let mut arms = vec![(Arm::OnlyA, 0, 0), (Arm::Neither, 0, 0)];
        for found in &whole {
            let mut tally = [(0usize, 0usize); 2];
            for (cell, n, k) in found.iter() {
                let slot = usize::from(!cell.factors.contains(&factor.id));
                tally[slot].0 += n;
                tally[slot].1 += k;
            }
            if tally[0].0 == 0 || tally[1].0 == 0 {
                continue;
            }
            deltas.push(
                tally[0].1 as f64 / tally[0].0 as f64 - tally[1].1 as f64 / tally[1].0 as f64,
            );
            for (slot, arm) in arms.iter_mut().enumerate() {
                arm.1 += tally[slot].0;
                arm.2 += tally[slot].1;
            }
        }
        out.push(summarise(factor.id.clone(), "factor", &deltas, arms));
    }

    for cross in &trial.crosses {
        out.push(pair(&whole, &cross.trigger, &cross.victim, cross.label.clone(), "cross"));
    }

    // Every other pair of factors is a question nobody asked, and it is already paid for:
    // the columns are orthogonal, so each pair's four combinations are as balanced as the
    // declared ones. Reported apart from them, and corrected apart from them, because a
    // question chosen after seeing the data is not the same kind of claim as one chosen
    // before. What comes out here is a candidate for the next round to declare, not a
    // finding — and with four cells to fill it takes a large conflict to clear the bar.
    let declared: HashSet<(&str, &str)> = trial
        .crosses
        .iter()
        .flat_map(|c| [(c.trigger.as_str(), c.victim.as_str()), (c.victim.as_str(), c.trigger.as_str())])
        .collect();
    let mut scan = Vec::new();
    for (i, a) in trial.factors.iter().enumerate() {
        for b in &trial.factors[i + 1..] {
            if declared.contains(&(a.id.as_str(), b.id.as_str())) {
                continue;
            }
            let label = format!("{} \u{d7} {}", a.id, b.id);
            scan.push(pair(&whole, &a.id, &b.id, label, "scan"));
        }
    }
    rank(&mut scan);
    out.extend(scan);
    out
}

/// One pair's interaction, block by block: what the two cost together beyond what they cost
/// apart. Negative is a conflict.
fn pair(
    whole: &[&Vec<(&Cell, usize, usize)>],
    a: &str,
    b: &str,
    label: String,
    kind: &'static str,
) -> Outcome {
    let order = [Arm::Neither, Arm::OnlyA, Arm::OnlyB, Arm::Both];
    let mut deltas = Vec::new();
    let mut arms: Vec<(Arm, usize, usize)> = order.iter().map(|&a| (a, 0, 0)).collect();
    for found in whole {
        let mut tally = [(0usize, 0usize); 4];
        for (cell, n, k) in found.iter() {
            let slot = usize::from(cell.factors.iter().any(|f| f == a))
                + 2 * usize::from(cell.factors.iter().any(|f| f == b));
            tally[slot].0 += n;
            tally[slot].1 += k;
        }
        if tally.iter().any(|&(n, _)| n == 0) {
            continue;
        }
        let rate = |slot: usize| tally[slot].1 as f64 / tally[slot].0 as f64;
        deltas.push((rate(3) - rate(1)) - (rate(2) - rate(0)));
        for (slot, arm) in arms.iter_mut().enumerate() {
            arm.1 += tally[slot].0;
            arm.2 += tally[slot].1;
        }
    }
    summarise(label, kind, &deltas, arms)
}


// ---------------------------------------------------------------------- report

fn row(e: &Effect) -> String {
    format!(
        "| {}{} | {:+.1}%p | [{:+.1}, {:+.1}] | {:.3} | {}/{} vs {}/{} | {} | {:.1}% |\n",
        e.label,
        if e.travels_with.is_empty() {
            String::new()
        } else {
            format!(" *(with {})*", e.travels_with.join(", "))
        },
        e.delta * 100.0,
        e.low * 100.0,
        e.high * 100.0,
        e.q,
        e.with.1,
        e.with.0,
        e.without.1,
        e.without.0,
        e.strata,
        e.prevalence * 100.0
    )
}

const HEAD: &str =
    "| what | keep rate | 95% CI | q | kept with vs without | strata | of library |\n\
     |---|---|---|---|---|---|---|\n";

pub fn report(
    ledger: &Ledger,
    rules: &[Effect],
    tags: &[Effect],
    measured: &[Outcome],
    trial: &Trial,
) -> String {
    let mut out = String::from("# What the culled library says\n\n");
    let repeats = ledger.consistency();
    out.push_str(&format!(
        "{} generations of {} prompts. {:.0}% of the prompts produced something worth \
         keeping.\n\n\
         Of {} strata — one folder, one day, one checkpoint, one LoRA stack, one character — \
         {} can compare anything at all, holding {} prompts. The rest are sessions kept \
         wholesale or lost wholesale, which say nothing about the tags inside them. Every \
         figure below is a difference in keep rate *within* a stratum, pooled with Cochran \
         weights; `q` is the false discovery rate over everything tested in that pass.\n\n\
         Of the {} prompts generated more than once in a comparable session, {} came out both \
         ways. If the seed decided rather than the prompt, it would have been about {:.0}. \
         The prompt decides most of the time, and about one prompt in {:.0} is genuinely on \
         the fence.\n\n",
        ledger.renders(),
        ledger.len(),
        100.0 * ledger.kept() as f64 / ledger.len().max(1) as f64,
        ledger.strata(),
        ledger.informative(),
        ledger.comparable(),
        repeats.repeated,
        repeats.mixed,
        repeats.expected,
        repeats.repeated as f64 / repeats.mixed.max(1) as f64,
    ));

    out.push_str("## Conflict rules\n\n");
    out.push_str("Prompts the rule would fire on, against prompts it would leave alone. \
                  Observational: a rule fires on a kind of prompt, and the kind may be what is \
                  being judged.\n\n");
    out.push_str(HEAD);
    let mut sorted: Vec<&Effect> = rules.iter().collect();
    sorted.sort_by(|a, b| a.delta.total_cmp(&b.delta));
    for e in sorted {
        out.push_str(&row(e));
    }

    out.push_str("\n## Tags that cost renders\n\n");
    out.push_str(HEAD);
    let mut worst: Vec<&Effect> = tags.iter().filter(|e| e.delta < 0.0).collect();
    worst.sort_by(|a, b| a.delta.total_cmp(&b.delta));
    for e in worst.iter().take(40) {
        out.push_str(&row(e));
    }

    out.push_str("\n## Tags that earn them\n\n");
    out.push_str(HEAD);
    let mut best: Vec<&Effect> = tags.iter().filter(|e| e.delta > 0.0).collect();
    best.sort_by(|a, b| b.delta.total_cmp(&a.delta));
    for e in best.iter().take(20) {
        out.push_str(&row(e));
    }

    if !measured.is_empty() {
        out.push_str(
            "\n## Last round, rendered\n\nCells of one block share a base scene, so each block \
             is compared with itself and the blocks averaged. This is causal; it is the only \
             table here that is.\n\n\
             | what | kind | blocks | effect | 95% CI | q | arms |\n\
             |---|---|---|---|---|---|---|\n",
        );
        for m in measured {
            let arms: Vec<String> =
                m.arms.iter().map(|&(a, n, k)| format!("{a:?} {k}/{n}")).collect();
            out.push_str(&format!(
                "| {} | {} | {} | {:+.1}%p | [{:+.1}, {:+.1}] | {:.3} | {} |\n",
                m.unit,
                m.kind,
                m.blocks,
                m.delta * 100.0,
                m.low * 100.0,
                m.high * 100.0,
                m.q,
                arms.join(", ")
            ));
        }
        let lines: Vec<String> = measured
            .iter()
            .filter_map(|m| {
                // The table's own test holds `off_by_default` to exactly this, so evidence that
                // rejects the rule cannot be pasted in without shipping the rule off.
                let off = if m.evidence()?.rejects() { " — rejects the rule: wrap it in `shipped_off`" } else { "" };
                Some(format!("- `{}` — `{}`{off}\n", m.unit, m.as_evidence()?))
            })
            .collect();
        if !lines.is_empty() {
            out.push_str("\nFor `conflicts.rs`:\n\n");
            out.extend(lines);
        }
    }

    out.push_str(&format!("\n## Next round — {}\n\n{} prompts.\n\n", trial.id, trial.cells.len()));
    let blocks: HashSet<&str> = trial.cells.iter().map(|c| c.block.as_str()).collect();
    if trial.factors.is_empty() {
        let mut units: Vec<&str> = trial.cells.iter().map(|c| c.unit.as_str()).collect();
        units.sort_unstable();
        units.dedup();
        for unit in units {
            let n = trial.cells.iter().filter(|c| c.unit == unit).count();
            let mine: HashSet<&str> =
                trial.cells.iter().filter(|c| c.unit == unit).map(|c| c.block.as_str()).collect();
            out.push_str(&format!("- `{unit}` — {n} prompts in {} blocks\n", mine.len()));
        }
    } else {
        // Every prompt answers every question, so there is nothing to divide between them.
        out.push_str(&format!(
            "{} blocks of {SPAN} prompts, each prompt its own scene, so none is shown twice. \
             Every prompt answers all of it:\n\n",
            blocks.len()
        ));
        for factor in &trial.factors {
            out.push_str(&format!("- `{}` — on in half the prompts\n", factor.id));
        }
        for cross in &trial.crosses {
            out.push_str(&format!(
                "- `{}` — `{}` beside `{}`, over and above what each costs apart\n",
                cross.label, cross.victim, cross.trigger
            ));
        }
        let pairs = trial.factors.len() * (trial.factors.len() - 1) / 2;
        out.push_str(&format!(
            "\nThe other {} pairs of those tags are read too, reported apart from the \
             questions above and corrected apart from them. Nothing there is a finding: it is \
             where a conflict nobody has thought of would first show, and what the next round \
             would then declare.\n",
            pairs - trial.crosses.len()
        ));
    }
    out.push_str(
        "\nRender these into one folder and cull it as usual. The verdicts join the ledger and \
         the next screen is run over both.\n",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(file: &str, keep: bool, day: &str, tags: &[&str]) -> Observation {
        let prompt = tags.join(", ");
        from_prompt(
            &format!("{day}/_x/{file}"),
            if keep { Verdict::Keep } else { Verdict::Drop },
            &prompt,
            "m".to_string(),
            None,
        )
    }

    /// A session of `n` prompts where `tag` costs `cost` points of keep rate.
    fn session(day: &str, n: usize, base: f64, tag: &str, cost: f64) -> Vec<Observation> {
        let mut out = Vec::new();
        for i in 0..n {
            let carries = i % 2 == 0;
            let rate = if carries { base + cost } else { base };
            // Deterministic: the first `rate` share of each arm is kept.
            let position = (i / 2) as f64 / (n / 2) as f64;
            let mut tags = vec!["1girl", "solo", "outdoors", "shirt", "skirt", "smile", "day", "tree"];
            if carries {
                tags.push(tag);
            }
            // Two tags with nothing to do with the verdict, so a pass has something to
            // correct for and the null is represented.
            if i % 3 == 0 {
                tags.push("umbrella");
            }
            if i % 5 == 0 {
                tags.push("cloud");
            }
            out.push(obs(
                &format!("{day}-{i:04}.png"),
                position < rate,
                day,
                &tags,
            ));
        }
        out
    }

    #[test]
    fn a_tag_that_costs_renders_is_found_with_the_size_it_costs() {
        let mut rows = session("2026-01-01", 400, 0.7, "no panties", -0.2);
        rows.extend(session("2026-01-02", 400, 0.4, "no panties", -0.2));
        let ledger = Ledger::build(rows);
        let effects = tag_effects(&ledger);
        let found = effects.iter().find(|e| e.label == "no panties").expect("the tag is tested");
        assert!((found.delta + 0.2).abs() < 0.03, "{:?}", found.delta);
        assert!(found.low < -0.2 && found.high > -0.2, "{found:?}");
        assert!(found.q < 0.01, "{}", found.q);
        assert_eq!(found.strata, 2);
    }

    #[test]
    fn a_session_the_user_kept_whole_tells_us_nothing_about_the_tags_in_it() {
        // Same tag, same size, but one session was never culled: everything in it was kept.
        let mut rows = session("2026-01-01", 400, 0.7, "no panties", -0.2);
        let mut untouched = session("2026-01-02", 400, 1.0, "bicycle", 0.0);
        for row in &mut untouched {
            row.verdict = Verdict::Keep;
        }
        rows.extend(untouched);
        let ledger = Ledger::build(rows);
        let effects = tag_effects(&ledger);
        assert!(
            effects.iter().all(|e| e.label != "bicycle"),
            "a tag seen only where everything was kept cannot be scored"
        );
        let found = effects.iter().find(|e| e.label == "no panties").unwrap();
        assert_eq!(found.strata, 1, "only the culled session contributes");
    }

    #[test]
    fn a_tag_that_only_rides_along_with_one_character_is_not_credited_with_its_keep_rate() {
        // Two characters, one of whom the user keeps. Her hair colour is not the reason, and
        // holding the character fixed is what says so.
        let mut rows = Vec::new();
        for i in 0..300 {
            let hers = i % 2 == 0;
            let tags: Vec<&str> = if hers {
                vec!["1girl", "solo", "kisaki (blue archive)", "grey hair", "grey eyes", "halo", "shirt", "skirt", "outdoors"]
            } else {
                vec!["1girl", "solo", "aris (blue archive)", "black hair", "red eyes", "halo", "shirt", "skirt", "outdoors"]
            };
            rows.push(obs(&format!("2026-01-01-{i:04}.png"), hers, "2026-01-01", &tags));
        }
        let ledger = Ledger::build(rows);
        let effects = tag_effects(&ledger);
        assert!(
            effects.iter().all(|e| e.label != "grey hair"),
            "a character's own hair colour is held fixed, not tested: {:?}",
            effects.iter().map(|e| &e.label).collect::<Vec<_>>()
        );
    }

    #[test]
    fn tags_that_never_arrive_apart_are_named_beside_each_other() {
        // One wildcard file's worth of tags, always drawn together, in a session that kept
        // nothing they were in. Each of them scores the same, because each of them *is* the
        // same finding.
        let mut rows = session("2026-01-01", 600, 0.6, "leotard", -0.3);
        for row in &mut rows {
            if row.tags.contains("leotard") {
                row.tags.insert("earclip".to_string());
                row.tags.insert("grey sweater".to_string());
            }
        }
        let ledger = Ledger::build(rows);
        let effects = tag_effects(&ledger);
        let found = effects.iter().find(|e| e.label == "leotard").expect("tested");
        assert!(
            found.travels_with.contains(&"earclip".to_string())
                && found.travels_with.contains(&"grey sweater".to_string()),
            "{:?}",
            found.travels_with
        );
        // And a tag that keeps its own company says so by naming nobody.
        let alone = effects.iter().find(|e| e.label == "umbrella").expect("tested");
        assert!(alone.travels_with.is_empty(), "{:?}", alone.travels_with);
    }

    #[test]
    fn the_false_discovery_rate_never_falls_below_the_p_value_it_corrects() {
        let mut rows = session("2026-01-01", 600, 0.6, "cameltoe", -0.15);
        rows.extend(session("2026-01-02", 600, 0.5, "cameltoe", -0.15));
        let ledger = Ledger::build(rows);
        let effects = tag_effects(&ledger);
        assert!(effects.len() > 1);
        for e in &effects {
            assert!(e.q >= e.p - 1e-12, "{} q {} < p {}", e.label, e.q, e.p);
            assert!(e.q <= 1.0);
        }
        for pair in effects.windows(2) {
            assert!(pair[0].q <= pair[1].q + 1e-12, "q must not fall as p rises");
        }
    }

    #[test]
    fn an_interaction_separates_a_bad_pair_from_two_bad_tags() {
        // `b` costs 10 points on its own and 40 beside `a`: an interaction of -30.
        let mut rows = Vec::new();
        for i in 0..1200 {
            let a = i % 2 == 0;
            let b = (i / 2) % 2 == 0;
            let rate = 0.8 - 0.1 * f64::from(b) - 0.3 * f64::from(a && b);
            let position = (i / 4) as f64 / 300.0;
            let mut tags = vec!["1girl", "solo", "shirt", "skirt", "outdoors", "day", "tree", "smile"];
            if a {
                tags.push("nude");
            }
            if b {
                tags.push("bra");
            }
            rows.push(obs(&format!("2026-01-01-{i:04}.png"), position < rate, "2026-01-01", &tags));
        }
        let ledger = Ledger::build(rows);
        let found = interaction(&ledger, "nude", "bra").expect("all four cells are present");
        assert!((found.delta + 0.3).abs() < 0.05, "{:?}", found.delta);
        assert!(found.high < 0.0, "the pair is worse than its parts: {found:?}");
    }

    #[test]
    fn the_workflows_block_and_every_artist_are_neither_judged_nor_written() {
        // The block exactly as the library's workflows write it, before a drawn scene. No
        // dictionary: what the lexicon cannot name, the library's own prompts have to teach.
        const BLOCK: &str = "masterpiece, best quality, amazing quality, very aesthetic, absurdres, \
                             newest, usa37107692, ambient occlusion, simple background, no lineart, \
                             flat color, deformed";
        // Two workflows: the second drops `flat color` from its block.
        let library: Vec<String> = (0..80)
            .flat_map(|i| {
                [
                    format!("{BLOCK}, 1girl, solo, standing, shirt, skirt, place {i}"),
                    format!("{}, 1girl, solo, sitting, dress, room {i}", BLOCK.replace("flat color, ", "")),
                ]
            })
            .collect();
        let boiler = Boilerplate::learn(library.iter().map(String::as_str), None);

        let o = from_prompt_with(
            "2026-01-01/_Keep/x.png",
            Verdict::Keep,
            &format!("{BLOCK}, 1girl, solo, skirt, shirt, @shim 46, outdoors"),
            "m".to_string(),
            None,
            &boiler,
        );
        for tag in BLOCK.split(", ").chain(["@shim 46"]) {
            assert!(o.style.contains(tag), "{tag} is the workflow's: {:?}", o.style);
            assert!(!o.tags.contains(tag), "{tag} must not be judged");
        }
        assert_eq!(o.written, ["1girl", "solo", "skirt", "shirt", "outdoors"], "the prompt's own order");

        let ledger = Ledger::build(vec![o]);
        let (text, key) = cell_text(&ledger.observations[0], &["thighhighs"]);
        assert_eq!(text, "1girl, solo, skirt, shirt, outdoors, thighhighs");
        assert_eq!(key, "1girl,outdoors,shirt,skirt,solo,thighhighs");
    }

    #[test]
    fn a_pair_trial_changes_nothing_but_the_two_tags_under_test() {
        let ledger = Ledger::build(scenery(400));
        let cells = pair_trial(&ledger, "thighhighs", "no panties", 5);
        assert_eq!(cells.len(), 20);
        for block in cells.chunks(4) {
            let base: HashSet<&str> = block[0].text.split(", ").collect();
            assert!(!base.contains("thighhighs") && !base.contains("no panties"));
            for cell in block {
                let mine: HashSet<&str> = cell.text.split(", ").collect();
                let extra: BTreeSet<&&str> = mine.difference(&base).collect();
                let expected: BTreeSet<&&str> = match cell.arm {
                    Arm::Neither => BTreeSet::new(),
                    Arm::OnlyA => [&"thighhighs"].into_iter().collect(),
                    Arm::OnlyB => [&"no panties"].into_iter().collect(),
                    Arm::Both => [&"thighhighs", &"no panties"].into_iter().collect(),
                    other => panic!("a pair trial has no {other:?} arm"),
                };
                assert_eq!(extra, expected, "{:?}", cell.text);
                assert!(mine.is_superset(&base), "the scene survives");
            }
            assert!(block.iter().all(|c| c.block == block[0].block));
        }
    }

    #[test]
    fn a_rule_trial_pairs_a_real_conflict_with_the_same_prompt_resolved() {
        let mut rows = Vec::new();
        for i in 0..120 {
            let tags = vec![
                "1girl", "solo", "blue eyes", "blindfold", "outdoors", "day", "tree", "shirt",
                "skirt", "smile",
            ];
            rows.push(obs(&format!("2026-01-01-{i:04}.png"), i % 3 == 0, "2026-01-01", &tags));
        }
        let ledger = Ledger::build(rows);
        let cells = rule_trial(&ledger, "occlusion.eyes", 3, None);
        assert!(!cells.is_empty(), "a blindfold beside an eye colour trips the eye rule");
        for block in cells.chunks(2) {
            assert_eq!(block[0].arm, Arm::Conflict);
            assert_eq!(block[1].arm, Arm::Resolved);
            let before: HashSet<&str> = block[0].text.split(", ").collect();
            let after: HashSet<&str> = block[1].text.split(", ").collect();
            assert!(after.is_subset(&before), "resolving only removes");
            assert!(before.contains("blue eyes") && !after.contains("blue eyes"));
            assert!(after.contains("blindfold"), "the occluder is what stays");
        }
    }

    /// Renders a trial, letting each arm keep at the rate given.
    fn render(trial: &Trial, rate: impl Fn(Arm) -> f64, per_cell: usize, skip: Option<Arm>) -> Ledger {
        render_with(trial, rate, per_cell, skip, "")
    }

    /// As the workflow renders it: `block` in front of every cell's prompt.
    fn render_with(
        trial: &Trial,
        rate: impl Fn(Arm) -> f64,
        per_cell: usize,
        skip: Option<Arm>,
        block: &str,
    ) -> Ledger {
        let mut rows = Vec::new();
        for cell in &trial.cells {
            if skip == Some(cell.arm) {
                continue;
            }
            let rate = rate(cell.arm);
            for r in 0..per_cell {
                let draw = (fnv(&format!("{}|{r}", cell.id)) % 1000) as f64 / 1000.0;
                rows.push(from_prompt(
                    &format!("2026-02-01/_Keep/{}-{r}.png", cell.id),
                    if draw < rate { Verdict::Keep } else { Verdict::Drop },
                    &format!("{block}{}", cell.text),
                    "m".to_string(),
                    None,
                ));
            }
        }
        Ledger::build(rows)
    }

    #[test]
    fn a_round_reads_back_without_knowing_the_workflows_block() {
        // The renders open with a block nothing has taught the reader: no library, no
        // dictionary. `flat color` and `narrow waist` land among the content tags, and each
        // render must still find its own cell rather than none, or a larger sibling.
        let ledger = Ledger::build(scenery(400));
        let trial = Trial::arms("t", pair_trial(&ledger, "thighhighs", "no panties", 30));
        let rates = |arm| match arm {
            Arm::Neither | Arm::OnlyA => 0.8,
            Arm::OnlyB => 0.7,
            _ => 0.2,
        };
        let plain = measure(&trial, &render(&trial, rates, 6, None));
        let blocked = measure(
            &trial,
            &render_with(
                &trial,
                rates,
                6,
                None,
                "masterpiece, best quality, usa37107692, flat color, narrow waist, @shim 46, ",
            ),
        );
        assert_eq!(blocked[0].blocks, 30);
        assert_eq!(blocked[0].arms, plain[0].arms, "the same renders land in the same cells");
    }

    /// Scenes no two of which are the same prompt, which is what a factorial round needs:
    /// two blocks sharing a prompt would share a render, and the render carries one factor
    /// pattern while both blocks want their own.
    fn scenery(n: usize) -> Vec<Observation> {
        let hair = ["black hair", "blonde hair", "red hair", "blue hair", "pink hair", "grey hair", "brown hair"];
        let where_ = ["outdoors", "indoors", "beach", "classroom", "rooftop", "forest", "kitchen", "bedroom", "park", "shrine", "cafe"];
        let mood = ["smile", "frown", "pout", "grin", "smirk", "blush", "sweatdrop", "surprised", "sleepy", "serious", "wink", "laughing", "crying"];
        let pose = ["standing", "sitting", "lying", "kneeling", "walking"];
        (0..n)
            .map(|i| {
                let tags = vec![
                    "1girl", "solo", "long hair", "shirt", "skirt", "day", "tree",
                    hair[i % hair.len()], where_[i % where_.len()], mood[i % mood.len()],
                    pose[i % pose.len()],
                ];
                obs(&format!("2026-03-01-{i:04}.png"), i % 3 == 0, "2026-03-01", &tags)
            })
            .collect()
    }

    fn five() -> Vec<Factor> {
        ["no panties", "thighhighs", "barefoot", "hat", "scarf"]
            .into_iter()
            .map(|t| Factor { id: t.to_string(), add: vec![t.to_string()] })
            .collect()
    }

    #[test]
    fn a_prompt_that_came_round_again_is_only_built_into_one_block() {
        // The ledger holds a row per prompt per session, so the same prompt arrives twice
        // from two days. Built into two blocks it would be one render answering for both.
        let mut rows = scenery(40);
        for o in scenery(40) {
            rows.push(obs(
                &o.file.rsplit('/').next().expect("a name").replace("2026-03", "2026-05"),
                true,
                "2026-05-01",
                &o.tags.iter().map(String::as_str).collect::<Vec<_>>(),
            ));
        }
        let ledger = Ledger::build(rows);
        assert_eq!(ledger.len(), 80, "both sessions are in the ledger");
        let cells = factorial_trial(&ledger, &five(), 60, &Avoided::default());
        let keys: HashSet<&str> = cells.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(keys.len(), cells.len(), "no prompt is in the round twice");
        assert_eq!(cells.len(), (40 / SPAN) * SPAN, "forty scenes, not eighty");
    }

    #[test]
    fn a_name_in_brackets_is_written_so_the_sampler_reads_it_as_a_name() {
        // Unescaped, `mari (blue archive)` is an emphasis group: the sampler is handed
        // `mari blue archive` at 1.1 weight and never receives the character tag.
        let rows: Vec<Observation> = (0..40)
            .map(|i| {
                let scene = scenery(40).remove(i);
                let mut tags: Vec<&str> = scene.tags.iter().map(String::as_str).collect();
                tags.push("mari (blue archive)");
                tags.push("alternate breast size (larger)");
                obs(&format!("2026-06-01-{i:04}.png"), true, "2026-06-01", &tags)
            })
            .collect();
        let ledger = Ledger::build(rows);
        let trial = Trial {
            id: "f".into(),
            cells: factorial_trial(&ledger, &five(), 20, &Avoided::default()),
            factors: five(),
            crosses: Vec::new(),
        };
        assert!(!trial.cells.is_empty());
        for cell in &trial.cells {
            assert!(cell.text.contains(r"mari \(blue archive\)"), "{}", cell.text);
            assert!(cell.text.contains(r"alternate breast size \(larger\)"), "{}", cell.text);
            assert!(!cell.text.contains("mari (blue"), "no bare bracket survives");
            // The key is what a render is matched on, and a render comes back with the
            // escape already dropped, so the key keeps the plain spelling.
            assert!(cell.key.contains("mari (blue archive)"), "{}", cell.key);
        }
        // And the round still reads back: every cell finds itself.
        let found = measure(&trial, &render_factorial(&trial, |_| 0.6, 1));
        assert!(found.iter().all(|o| o.blocks == 40 / SPAN), "{found:?}");
    }

    #[test]
    fn a_scene_carrying_a_tag_the_user_filters_out_is_never_built_into_a_round() {
        let mut rows = scenery(640);
        for (i, o) in rows.iter_mut().enumerate() {
            if i % 4 == 0 {
                o.tags.insert("speech bubble".into());
            }
        }
        let ledger = Ledger::build(rows);
        let avoided = Avoided {
            exact: std::collections::BTreeSet::new(),
            partial: vec!["bubble".into()],
        };
        let cells = factorial_trial(&ledger, &five(), 30, &avoided);
        assert_eq!(cells.len(), 30 * SPAN, "the other three quarters are plenty");
        assert!(cells.iter().all(|c| !c.text.contains("bubble")), "no disliked tag is rendered");
    }

    #[test]
    fn a_factorial_round_is_queued_a_block_at_a_time() {
        let ledger = Ledger::build(scenery(1000));
        let built = factorial_trial(&ledger, &five(), 20, &Avoided::default());
        let queued = queue(built.clone(), 7);
        // A block is a stretch of the session, so its prompts stay together…
        for stretch in queued.chunks(SPAN) {
            assert!(stretch.iter().all(|c| c.block == stretch[0].block));
        }
        // …in a drawn order, so the all-on row is not always the one judged first.
        let firsts: HashSet<usize> = queued
            .chunks(SPAN)
            .map(|b| b[0].id.rsplit('#').next().expect("row").parse().expect("number"))
            .collect();
        assert!(firsts.len() > 3, "{firsts:?}");
        let mut ids: Vec<&str> = queued.iter().map(|c| c.id.as_str()).collect();
        ids.sort_unstable();
        let mut before: Vec<&str> = built.iter().map(|c| c.id.as_str()).collect();
        before.sort_unstable();
        assert_eq!(ids, before, "every cell, once");
    }

    #[test]
    fn every_question_of_a_factorial_round_is_balanced_inside_every_block() {
        let ledger = Ledger::build(scenery(1000));
        let factors = five();
        let cells = factorial_trial(&ledger, &factors, 60, &Avoided::default());
        assert_eq!(cells.len(), 60 * SPAN);

        // No scene is shown twice: take each prompt's factor tags back off and what is left
        // must be different every time.
        let factor_tags: HashSet<&str> = factors.iter().map(|f| f.id.as_str()).collect();
        let mut scenes_seen: HashSet<Vec<&str>> = HashSet::new();
        for cell in &cells {
            let mut scene: Vec<&str> =
                cell.text.split(", ").filter(|t| !factor_tags.contains(t)).collect();
            scene.sort_unstable();
            assert!(scenes_seen.insert(scene), "a scene came round twice: {}", cell.text);
        }

        let mut columns: HashMap<&str, Vec<f64>> = HashMap::new();
        for block in cells.chunks(SPAN) {
            assert!(block.iter().all(|c| c.block == block[0].block));
            // Half the blocks open with every factor on and half with none: row zero of a
            // Sylvester matrix is all ones, and every other block is folded over.
            assert!(
                block[0].factors.is_empty() || block[0].factors.len() == factors.len(),
                "{:?}",
                block[0].factors
            );
            for factor in &factors {
                // Half on, half off within the block: the scene cancels for this question.
                let on = block.iter().filter(|c| c.factors.contains(&factor.id)).count();
                assert_eq!(on, SPAN / 2, "{} in {}", factor.id, block[0].block);
            }
            let sign = |cell: &Cell, f: &Factor| if cell.factors.contains(&f.id) { 1i32 } else { -1 };
            for (i, a) in factors.iter().enumerate() {
                for b in &factors[i + 1..] {
                    // Every pair splits its four combinations evenly, so neither question can
                    // stand in for the other.
                    let both = block
                        .iter()
                        .filter(|c| c.factors.contains(&a.id) && c.factors.contains(&b.id))
                        .count();
                    assert_eq!(both, SPAN / 4, "{} with {} in {}", a.id, b.id, block[0].block);
                    // And the pair's own effect is orthogonal to every single question, which
                    // is what a pair nobody declared needs before it can be believed: no main
                    // effect can masquerade as this conflict, and this conflict cannot
                    // masquerade as a main effect.
                    for c in &factors {
                        let dot: i32 =
                            block.iter().map(|x| sign(x, a) * sign(x, b) * sign(x, c)).sum();
                        assert_eq!(dot, 0, "{} x {} leaks into {}", a.id, b.id, c.id);
                    }
                }
            }
            for cell in block {
                // What was added is exactly what is switched on, and nothing else.
                let mine: HashSet<&str> = cell.text.split(", ").collect();
                let added: HashSet<&str> = mine.intersection(&factor_tags).copied().collect();
                let expected: HashSet<&str> =
                    cell.factors.iter().map(String::as_str).collect();
                assert_eq!(added, expected, "{}", cell.text);
                for factor in &factors {
                    columns
                        .entry(factor.id.as_str())
                        .or_default()
                        .push(if cell.factors.contains(&factor.id) { 1.0 } else { -1.0 });
                }
            }
        }

        let bare = cells.iter().filter(|c| c.factors.is_empty()).count();
        let full = cells.iter().filter(|c| c.factors.len() == factors.len()).count();
        assert_eq!((bare, full), (30, 30), "one bare prompt and one full one in alternate blocks");

        // Balanced inside each block means balanced over the round; what is worth checking
        // over the round is that the rotation left no two questions correlated either.
        for (i, a) in factors.iter().enumerate() {
            for b in &factors[i + 1..] {
                let (x, y) = (&columns[a.id.as_str()], &columns[b.id.as_str()]);
                let dot: f64 = x.iter().zip(y).map(|(p, q)| p * q).sum();
                assert!(dot.abs() < 1e-9, "{} against {}: {dot}", a.id, b.id);
            }
        }
    }

    /// A draw in [0, 1) from a string.
    ///
    /// FNV alone will not do here. A cell's id ends in its row, the row *is* the factor
    /// pattern, and a hash whose low bits carry any of that structure hands the round
    /// interactions that were never planted — which is exactly what the scan is built to
    /// notice. So the hash goes through SplitMix64's finaliser first.
    fn uniform(seed: &str) -> f64 {
        let mut z = fnv(seed);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        (z >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Renders a factorial trial, letting the cell's own factors decide the keep rate.
    fn render_factorial(
        trial: &Trial,
        rate: impl Fn(&Cell) -> f64,
        per_cell: usize,
    ) -> Ledger {
        let mut rows = Vec::new();
        for cell in &trial.cells {
            let rate = rate(cell);
            for r in 0..per_cell {
                let draw = uniform(&format!("{}|{r}|salt", cell.id));
                rows.push(from_prompt(
                    &format!("2026-04-01/_Keep/{}-{r}.png", cell.id),
                    if draw < rate { Verdict::Keep } else { Verdict::Drop },
                    &cell.text,
                    "m".to_string(),
                    None,
                ));
            }
        }
        Ledger::build(rows)
    }

    #[test]
    fn a_factorial_round_recovers_every_effect_planted_in_it_at_once() {
        let ledger = Ledger::build(scenery(2400));
        let factors = five();
        let cells = factorial_trial(&ledger, &factors, 150, &Avoided::default());
        let crosses = vec![Cross {
            trigger: "hat".into(),
            victim: "scarf".into(),
            label: "headwear".into(),
        }];
        let trial = Trial { id: "f".into(), cells, factors: factors.clone(), crosses };

        // One tag earns twenty points, one costs ten, `hat` and `scarf` cost twenty-five
        // together beyond what they cost apart, and the other four do nothing at all.
        let rendered = render_factorial(
            &trial,
            |cell| {
                let has = |t: &str| cell.factors.iter().any(|f| f == t);
                let mut rate: f64 = 0.55;
                rate += if has("no panties") { 0.20 } else { 0.0 };
                rate -= if has("thighhighs") { 0.10 } else { 0.0 };
                rate -= if has("hat") && has("scarf") { 0.25 } else { 0.0 };
                rate
            },
            2,
        );
        let found = measure(&trial, &rendered);
        let at = |unit: &str| {
            found.iter().find(|o| o.unit == unit).unwrap_or_else(|| panic!("{unit} was asked"))
        };
        // Five factors, the declared cross, and the nine pairs nobody declared.
        assert_eq!(found.len(), factors.len() + 1 + 9);
        assert_eq!(found.iter().filter(|o| o.kind == "scan").count(), 9);
        assert!(found.iter().all(|o| o.blocks == 150), "{:?}", found.iter().map(|o| o.blocks).collect::<Vec<_>>());

        let planted = at("no panties");
        assert!((planted.delta - 0.20).abs() < 0.05, "{planted:?}");
        assert!(planted.low > 0.0 && planted.q < 0.01, "{planted:?}");
        let costly = at("thighhighs");
        assert!((costly.delta + 0.10).abs() < 0.05, "{costly:?}");
        assert!(costly.high < 0.0, "{costly:?}");
        let cross = at("headwear");
        assert_eq!(cross.kind, "cross");
        assert!((cross.delta + 0.25).abs() < 0.10, "{cross:?}");
        assert!(cross.high < 0.0, "the two together cost more than apart: {cross:?}");
        assert!(cross.as_evidence().is_none(), "`headwear` is not a rule in the catalog");

        // `hat` and `scarf` each carry half of the interaction as a main effect, which is
        // what an interaction *is*; the four that were planted with nothing must say so.
        for null in ["barefoot"] {
            let e = at(null);
            assert_eq!(e.kind, "factor");
            assert!(e.low < 0.0 && e.high > 0.0, "{null}: {e:?}");
            assert!(e.q > 0.1, "{null} claims a finding at q={}", e.q);
        }

        // Nothing was planted in any undeclared pair, and none of them may claim otherwise.
        for e in found.iter().filter(|o| o.kind == "scan") {
            assert!(e.q > 0.1, "{} claims a conflict at q={}", e.unit, e.q);
            assert!(e.as_evidence().is_none(), "a pair nobody declared is not evidence");
        }
    }

    #[test]
    fn a_tag_that_is_merely_disliked_is_not_evidence_for_the_rule_that_drops_it() {
        // The round's real numbers for `state.no-panties`: `no panties` cost the same eight
        // points with a shirt as without one. That is a disliked tag, not a contradiction,
        // and the evidence line must not credit the rule with it.
        let cross = |both: usize| Outcome {
            unit: "state.no-panties".into(),
            kind: "cross",
            blocks: 150,
            arms: vec![
                (Arm::Neither, 600, 171),
                (Arm::OnlyA, 600, 171),
                (Arm::OnlyB, 600, 121),
                (Arm::Both, 600, both),
            ],
            delta: 0.0,
            se: 0.0,
            low: 0.0,
            high: 0.0,
            q: 1.0,
        };
        let Some(conflicts::Evidence::Rendered { conflict, resolved, .. }) = cross(120).evidence()
        else {
            panic!("a cross on a catalogued rule is evidence");
        };
        assert!((conflict - resolved).abs() < 0.01, "{conflict} against {resolved}");
        assert!(cross(120).evidence().expect("evidence").rejects());

        // Had the pair really fought — both together far below what each costs apart —
        // the same line clears the bar.
        assert!(!cross(20).evidence().expect("evidence").rejects());
    }

    #[test]
    fn a_conflict_nobody_asked_about_still_turns_up_in_the_scan() {
        let ledger = Ledger::build(scenery(2400));
        let factors = five();
        let cells = factorial_trial(&ledger, &factors, 150, &Avoided::default());
        // The round declares one pair and plants the conflict in a different one.
        let trial = Trial {
            id: "f".into(),
            cells,
            factors: factors.clone(),
            crosses: vec![Cross {
                trigger: "hat".into(),
                victim: "scarf".into(),
                label: "headwear".into(),
            }],
        };
        let rendered = render_factorial(
            &trial,
            |cell| {
                let has = |t: &str| cell.factors.iter().any(|f| f == t);
                if has("barefoot") && has("thighhighs") { 0.25 } else { 0.65 }
            },
            1,
        );
        let found = measure(&trial, &rendered);
        let scan: Vec<&Outcome> = found.iter().filter(|o| o.kind == "scan").collect();
        let hidden = scan
            .iter()
            .find(|o| o.unit.contains("barefoot") && o.unit.contains("thighhighs"))
            .expect("the pair is scanned even though nobody declared it");
        assert!((hidden.delta + 0.40).abs() < 0.12, "{hidden:?}");
        assert!(hidden.high < 0.0 && hidden.q < 0.05, "{hidden:?}");
        // And it is the only one: the other nineteen pairs had nothing planted in them.
        let claims: Vec<&str> =
            scan.iter().filter(|o| o.q < 0.05).map(|o| o.unit.as_str()).collect();
        assert_eq!(claims, vec![hidden.unit.as_str()], "{claims:?}");
        // The declared cross is corrected on its own and stays null.
        let declared = found.iter().find(|o| o.unit == "headwear").expect("declared");
        assert!(declared.low < 0.0 && declared.high > 0.0, "{declared:?}");
    }

    #[test]
    fn a_factorial_round_reads_back_without_knowing_the_workflows_block() {
        let ledger = Ledger::build(scenery(1000));
        let factors = five();
        let cells = factorial_trial(&ledger, &factors, 60, &Avoided::default());
        let trial =
            Trial { id: "f".into(), cells, factors, crosses: Vec::new() };
        let bare = measure(&trial, &render_factorial(&trial, |_| 0.6, 2));
        let mut blocked = trial.clone();
        for cell in &mut blocked.cells {
            cell.text = format!(
                "masterpiece, best quality, usa37107692, flat color, narrow waist, @shim 46, {}",
                cell.text
            );
        }
        // The renders carry the workflow's block; the round does not. Reading them back must
        // not need the library that would have taught it.
        let found = measure(&trial, &render_factorial(&blocked, |_| 0.6, 2));
        assert_eq!(found[0].blocks, 60);
        assert_eq!(found[0].arms, bare[0].arms, "the same renders land in the same cells");
    }

    #[test]
    fn a_question_no_block_could_answer_is_reported_as_answering_nothing() {
        let ledger = Ledger::build(scenery(400));
        let factors = five();
        let cells = factorial_trial(&ledger, &factors, 30, &Avoided::default());
        let trial = Trial {
            id: "f".into(),
            cells,
            factors,
            crosses: vec![Cross {
                trigger: "hat".into(),
                victim: "scarf".into(),
                label: "headwear".into(),
            }],
        };
        // Every block is short a cell, so no block is balanced and none may be used.
        let mut rendered = render_factorial(&trial, |_| 0.6, 1);
        rendered.observations.retain(|o| !o.file.ends_with("#3-0.png"));
        let rendered = Ledger::build(rendered.observations);
        let found = measure(&trial, &rendered);
        assert!(found.iter().all(|o| o.blocks == 0), "{found:?}");
        assert!(found.iter().all(|o| o.arms.iter().all(|&(_, n, _)| n == 0)));
    }

    #[test]
    fn no_two_cells_in_a_round_are_the_same_prompt() {
        let mut rows = session("2026-01-01", 600, 0.6, "no panties", -0.25);
        rows.extend(session("2026-01-02", 600, 0.5, "no panties", -0.25));
        let ledger = Ledger::build(rows);
        let tags = tag_effects(&ledger);
        let rules = rule_effects(&ledger, None);
        let trial = propose(&ledger, &rules, &tags, 400, None, &Avoided::default());
        let texts: HashSet<&str> = trial.cells.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(texts.len(), trial.cells.len(), "one render can only answer for one cell");
        // And every block still has all of its arms.
        let mut arms: HashMap<&str, usize> = HashMap::new();
        let mut units: HashMap<&str, HashSet<&str>> = HashMap::new();
        for cell in &trial.cells {
            *arms.entry(cell.block.as_str()).or_default() += 1;
            units.entry(cell.unit.as_str()).or_default().insert(cell.block.as_str());
        }
        assert!(arms.values().all(|&n| n == 2 || n == 4), "{arms:?}");
        for (unit, blocks) in &units {
            assert!(blocks.len() >= MIN_BLOCKS, "{unit} got {} blocks", blocks.len());
        }
    }

    #[test]
    fn a_round_read_back_recovers_the_difference_it_was_designed_to_find() {
        let ledger = Ledger::build(scenery(400));
        let trial = Trial::arms("t", pair_trial(&ledger, "thighhighs", "no panties", 30));
        // `no panties` costs ten points on its own and sixty beside `thighhighs`: the pair is
        // worth fifty points more than its parts, and only the interaction can say so.
        let rendered = render(
            &trial,
            |arm| match arm {
                Arm::Neither | Arm::OnlyA => 0.8,
                Arm::OnlyB => 0.7,
                _ => 0.2,
            },
            6,
            None,
        );
        let found = measure(&trial, &rendered);
        assert_eq!(found.len(), 1);
        let pair = &found[0];
        assert_eq!(pair.kind, "pair");
        assert_eq!(pair.blocks, 30);
        assert!((pair.delta + 0.5).abs() < 0.15, "{:?}", pair.delta);
        assert!(pair.high < 0.0, "the pair is worse than its parts: {pair:?}");
        assert!(pair.as_evidence().is_none(), "a pair is not a rule");
    }

    #[test]
    fn a_block_missing_an_arm_answers_nothing_and_takes_its_other_arms_with_it() {
        let ledger = Ledger::build(scenery(400));
        let trial = Trial::arms("t", pair_trial(&ledger, "thighhighs", "no panties", 8));
        let rendered = render(&trial, |_| 0.5, 4, Some(Arm::Both));
        let found = measure(&trial, &rendered);
        assert_eq!(found[0].blocks, 0, "three arms out of four is not a comparison");
        assert!(found[0].arms.iter().all(|&(_, n, _)| n == 0), "{:?}", found[0].arms);
    }

    #[test]
    fn a_rule_trial_reads_back_as_the_evidence_line_the_rule_would_carry() {
        let scenery = ["outdoors", "indoors", "beach", "classroom", "rooftop", "forest"];
        let mut rows = Vec::new();
        for i in 0..120 {
            let tags = vec![
                "1girl", "solo", "blue eyes", "blindfold", scenery[i % scenery.len()], "day",
                "tree", "shirt", "skirt", "smile",
            ];
            rows.push(obs(&format!("2026-01-01-{i:04}.png"), i % 3 == 0, "2026-01-01", &tags));
        }
        let ledger = Ledger::build(rows);
        let trial = Trial::arms("t", rule_trial(&ledger, "occlusion.eyes", 6, None));
        assert_eq!(trial.cells.len(), 12, "six scenes, two arms each");
        let rendered = render(
            &trial,
            |arm| if arm == Arm::Resolved { 0.9 } else { 0.4 },
            40,
            None,
        );
        let found = measure(&trial, &rendered);
        assert_eq!(found[0].kind, "rule");
        assert!((found[0].delta - 0.5).abs() < 0.12, "{:?}", found[0].delta);
        let evidence = found[0].evidence().expect("a rule trial writes evidence");
        assert!(!evidence.rejects(), "half the renders saved is not a rejection: {evidence:?}");
        let line = found[0].as_evidence().unwrap();
        assert!(line.ends_with("pairs: 6 }"), "{line}");
    }

    #[test]
    fn a_session_is_never_pooled_with_another_one() {
        // Four days of fifteen renders each, all the same folder and character. Pooling them
        // would make a comparable stratum out of four that are not — and a day nobody went
        // through would lend its zero keeps to a day that was culled.
        let mut rows = Vec::new();
        for day in 1..=4 {
            for i in 0..15 {
                let mut tags = vec!["1girl", "solo", "shirt", "skirt", "outdoors", "day", "tree", "smile"];
                if i % 2 == 0 {
                    tags.push("no panties");
                }
                rows.push(obs(
                    &format!("2026-01-0{day}-{i:04}.png"),
                    day > 1 && i % 3 != 0,
                    &format!("2026-01-0{day}"),
                    &tags,
                ));
            }
        }
        let ledger = Ledger::build(rows);
        assert_eq!(ledger.strata(), 4, "one stratum per day");
        assert_eq!(ledger.informative(), 0, "fifteen rows is too few to compare inside a day");
        assert_eq!(ledger.comparable(), 0);
        assert!(tag_effects(&ledger).is_empty(), "and so nothing is claimed");
    }

    #[test]
    fn a_session_nobody_went_through_cannot_drag_down_the_tags_it_happened_to_hold() {
        // One culled day where the tag costs twenty points, and one untouched day of the same
        // size where the tag is everywhere and nothing was kept.
        let mut rows = session("2026-01-01", 400, 0.7, "no panties", -0.2);
        for i in 0..400 {
            let tags = vec![
                "1girl", "solo", "shirt", "skirt", "outdoors", "day", "tree", "smile",
                "no panties",
            ];
            rows.push(obs(&format!("2026-01-02-{i:04}.png"), false, "2026-01-02", &tags));
        }
        let ledger = Ledger::build(rows);
        let found = tag_effects(&ledger)
            .into_iter()
            .find(|e| e.label == "no panties")
            .expect("the culled day still speaks");
        assert!((found.delta + 0.2).abs() < 0.03, "{:?}", found.delta);
        assert_eq!(found.strata, 1, "only the culled day contributes");
    }

    #[test]
    fn one_generation_saved_four_times_is_one_render() {
        let mut rows = Vec::new();
        for copy in 0..4 {
            let mut o = obs(
                &format!("2026-01-01-0001_{copy:05}.png"),
                copy == 3,
                "2026-01-01",
                &["1girl", "solo", "shirt", "skirt", "outdoors", "day", "tree", "smile"],
            );
            o.seed = Some(77);
            rows.push(o);
        }
        // And the same prompt again, from a seed of its own.
        let mut other = obs(
            "2026-01-01-0002_00000.png",
            false,
            "2026-01-01",
            &["1girl", "solo", "shirt", "skirt", "outdoors", "day", "tree", "smile"],
        );
        other.seed = Some(78);
        rows.push(other);

        let folded = fold(rows);
        assert_eq!(folded.len(), 1, "one prompt, one session, one row");
        assert_eq!(folded[0].renders, 2, "two generations, not five files");
        assert_eq!(folded[0].keeps, 1);
        assert_eq!(folded[0].verdict, Verdict::Keep, "a prompt that produced a keeper");
    }

    #[test]
    fn a_prompt_that_comes_out_both_ways_is_counted_against_what_chance_would_give() {
        // Sixty prompts, each generated twice, in a session that kept half its generations.
        // Twelve of them came out both ways; chance alone would have given about thirty.
        let mut rows = Vec::new();
        for i in 0..60 {
            let mut tags = vec!["1girl", "solo", "shirt", "skirt", "outdoors", "day", "tree"];
            let label = format!("scene {i}");
            tags.push(&label);
            for (r, seed) in [(0, 1), (1, 2)] {
                let keep = if i < 12 { r == 0 } else { i % 2 == 0 };
                let mut o = obs(&format!("2026-01-01-{i:03}{r}.png"), keep, "2026-01-01", &tags);
                o.seed = Some(seed);
                rows.push(o);
            }
        }
        let ledger = Ledger::build(fold(rows));
        let repeats = ledger.consistency();
        assert_eq!(repeats.repeated, 60);
        assert_eq!(repeats.mixed, 12);
        assert!(repeats.expected > 25.0, "{:?}", repeats.expected);
    }

    #[test]
    fn the_tag_to_pair_against_is_the_one_that_arrives_together_not_the_one_in_every_prompt() {
        let mut rows = Vec::new();
        for i in 0..600 {
            let mut tags = vec!["1girl", "solo", "shirt", "skirt", "outdoors", "day", "tree", "smile"];
            if i % 6 == 0 {
                tags.push("all fours");
                tags.push("from behind");
            } else if i % 5 == 0 {
                tags.push("from behind");
            }
            rows.push(obs(&format!("2026-01-01-{i:04}.png"), i % 3 != 0, "2026-01-01", &tags));
        }
        let ledger = Ledger::build(rows);
        assert_eq!(companion(&ledger, "all fours").as_deref(), Some("from behind"));
    }

    #[test]
    fn a_round_is_queued_so_that_no_scene_sits_beside_its_other_arms() {
        let ledger = Ledger::build(scenery(600));
        let built = pair_trial(&ledger, "thighhighs", "no panties", 40);
        assert_eq!(built.len(), 160);
        let queued = scatter(built.clone(), 7);

        let mut ids: Vec<&str> = queued.iter().map(|c| c.id.as_str()).collect();
        ids.sort_unstable();
        let mut before: Vec<&str> = built.iter().map(|c| c.id.as_str()).collect();
        before.sort_unstable();
        assert_eq!(ids, before, "every cell, once");

        let closest = |cells: &[Cell]| {
            let mut last: HashMap<&str, usize> = HashMap::new();
            let mut closest = usize::MAX;
            for (i, cell) in cells.iter().enumerate() {
                if let Some(&earlier) = last.get(cell.block.as_str()) {
                    closest = closest.min(i - earlier);
                }
                last.insert(cell.block.as_str(), i);
            }
            closest
        };
        for seed in 0..40 {
            let gap = closest(&scatter(built.clone(), seed));
            assert!(gap > SPREAD, "seed {seed}: two cells of one scene {gap} apart");
        }

        // The same round queues the same way, so it can be rebuilt; another seed does not.
        let again = scatter(built.clone(), 7);
        assert!(queued.iter().zip(&again).all(|(a, b)| a.id == b.id));
        let other = scatter(built, 8);
        assert!(queued.iter().zip(&other).any(|(a, b)| a.id != b.id));
    }

    #[test]
    fn a_round_never_spends_more_renders_than_it_was_given() {
        let mut rows = session("2026-01-01", 600, 0.6, "no panties", -0.25);
        rows.extend(session("2026-01-02", 600, 0.5, "no panties", -0.25));
        let ledger = Ledger::build(rows);
        let tags = tag_effects(&ledger);
        let rules = rule_effects(&ledger, None);
        let trial = propose(&ledger, &rules, &tags, 80, None, &Avoided::default());
        assert!(trial.cells.len() <= 80 + 4, "{} cells for a budget of 80", trial.cells.len());
        assert_eq!(trial.prompt_file().lines().count(), trial.cells.len());
        let unique: HashSet<&str> = trial.cells.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(unique.len(), trial.cells.len(), "cell ids are unique");
    }

    #[test]
    fn a_rendered_cell_comes_back_as_an_observation_of_the_prompt_it_was_built_from() {
        let rows = session("2026-01-01", 400, 0.6, "no panties", -0.2);
        let ledger = Ledger::build(rows);
        let cells = pair_trial(&ledger, "thighhighs", "no panties", 2);
        for cell in &cells {
            let back = from_prompt("2026-02-01/_Keep/x.png", Verdict::Keep, &cell.text, "m".into(), None);
            let mine: BTreeSet<String> = cell.text.split(", ").map(normalize_tag).collect();
            assert_eq!(back.tags, mine, "a trial prompt reads back as the tags it was written from");
            assert_eq!(back.day, "2026-02-01");
        }
    }
}
