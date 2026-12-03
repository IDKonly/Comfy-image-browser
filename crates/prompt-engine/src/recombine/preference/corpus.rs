//! Observation loading, prompt parsing, session folding, and scene serialization.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::strata::{FoldKey, Interner, Ledger};
use super::MIN_TAGS;
use crate::recombine::avoid::Avoided;
use crate::recombine::boilerplate::Boilerplate;
use crate::recombine::decompose::decompose;
use crate::tagdict::{normalize_tag, TagDict};
use crate::traits::{DefaultMetadataSource, MetadataSource};
use crate::workshop::utils::split_prompt_tags;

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
    pub fn kept(&self) -> usize {
        usize::from(self.keeps > 0)
    }

    /// The character's own name, when the block names one. A block without a name still pins
    /// an appearance, but two unnamed blocks are not the same girl, so they cannot share a
    /// stratum by name.
    pub fn character_name(&self) -> Option<&str> {
        self.character
            .iter()
            .find(|t| t.contains('('))
            .map(String::as_str)
    }
}

/// Every render under these roots, using an injected [`MetadataSource`].
pub fn read_labels_with_source(
    roots: &[String],
    dict: Option<&TagDict>,
    boiler: &Boilerplate,
    metadata: &dyn MetadataSource,
) -> Vec<Observation> {
    use rayon::prelude::*;
    let mut files: Vec<(PathBuf, Verdict)> = Vec::new();
    for root in roots {
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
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
    files
        .par_iter()
        .filter_map(|(path, verdict)| observe(path, *verdict, dict, boiler, metadata))
        .collect()
}

/// Every render under these roots, kept or not, using [`DefaultMetadataSource`].
pub fn read_labels(
    roots: &[String],
    dict: Option<&TagDict>,
    boiler: &Boilerplate,
) -> Vec<Observation> {
    read_labels_with_source(roots, dict, boiler, &DefaultMetadataSource::default())
}

/// Kept if any folder on the way to the file is a `_Keep`.
fn verdict_of(path: &str) -> Verdict {
    let kept = path
        .replace('\\', "/")
        .split('/')
        .any(|part| part.eq_ignore_ascii_case("_keep"));
    if kept {
        Verdict::Keep
    } else {
        Verdict::Drop
    }
}

fn observe(
    path: &Path,
    verdict: Verdict,
    dict: Option<&TagDict>,
    boiler: &Boilerplate,
    metadata: &dyn MetadataSource,
) -> Option<Observation> {
    let meta = metadata.read_metadata(path).ok()?;
    let prompt = meta.prompt_opt()?;
    Some(from_prompt_with(
        &path.to_string_lossy(),
        verdict,
        &prompt,
        meta.model.unwrap_or_default(),
        dict,
        boiler,
    ))
}

/// Derive the session folder stratum relative to the `_Keep` / `_Trash` convention.
///
/// Strips a trailing `_Keep` or `_Trash` bucket segment before the filename if present, then
/// returns the containing session folder name so moved keeps (`.../session/_Keep/img.png` or
/// `session/_Keep/img.png`) and unmoved drops (`.../session/img.png` or `session/img.png`)
/// share the exact same `session` stratum.
pub(crate) fn session_folder(path: &str) -> String {
    let mut dirs = path.rsplit('/').skip(1).filter(|s| !s.is_empty());
    let Some(parent) = dirs.next() else {
        return String::new();
    };
    if parent.eq_ignore_ascii_case("_keep") || parent.eq_ignore_ascii_case("_trash") {
        dirs.next().unwrap_or("").to_string()
    } else {
        parent.to_string()
    }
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
    let day = date_prefix(name)
        .or_else(|| path.split('/').rev().find_map(date_prefix))
        .unwrap_or_default();
    let folder = session_folder(&path);

    Observation {
        file: path,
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
        && bytes
            .iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit()))
    .then(|| head.to_string())
}

/// Every render the database remembers, kept or not.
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
    let has_image_prompts: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='image_prompts')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);

    let sql = if has_image_prompts {
        "SELECT i.path, i.folder, p.prompt, i.model, i.seed, i.mtime \
         FROM images i \
         INNER JOIN image_prompts p ON p.image_id = i.id \
         WHERE p.prompt IS NOT NULL AND p.prompt <> ''"
    } else {
        "SELECT path, folder, prompt, model, seed, mtime FROM images \
         WHERE prompt IS NOT NULL AND prompt <> ''"
    };
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    type Row = (
        String,
        String,
        String,
        Option<String>,
        Option<i64>,
        Option<i64>,
    );
    let raw: Vec<Row> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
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

fn utc_day(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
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
/// Uses integerized [`FoldKey`]s instead of per-row string formatting, and only updates
/// `row.file` when `o.keeps > 0` so a subsequent Drop observation never overwrites a Keep
/// winner's path.
pub fn fold(observations: Vec<Observation>) -> Vec<Observation> {
    let mut interner = Interner::default();
    let mut index: HashMap<FoldKey, usize> = HashMap::new();
    let mut seeds: HashMap<usize, HashSet<i64>> = HashMap::new();
    let mut out: Vec<Observation> = Vec::new();
    for o in observations {
        let key = FoldKey {
            folder: interner.intern(&o.folder),
            day: interner.intern(&o.day),
            model: interner.intern(&o.model),
            style: interner.intern_seq(o.style.iter().map(String::as_str)),
            tags: interner.intern_seq(o.tags.iter().map(String::as_str)),
        };
        match index.get(&key) {
            Some(&at) => {
                let fresh = o
                    .seed
                    .is_none_or(|s| seeds.entry(at).or_default().insert(s));
                let row: &mut Observation = &mut out[at];
                if fresh {
                    row.renders += 1;
                    row.keeps += o.keeps;
                } else if o.keeps > 0 && row.keeps == 0 {
                    row.keeps = 1;
                }
                if row.keeps > 0 {
                    row.verdict = Verdict::Keep;
                }
                if o.keeps > 0 {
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

/// Base scenes for a trial: real prompts from the ledger, spread across strata.
pub(crate) fn scenes<'a>(
    ledger: &'a Ledger,
    exclude: &[&str],
    cap: usize,
    want: usize,
    avoided: &Avoided,
) -> Vec<(usize, &'a Observation)> {
    let mut seen: HashSet<&BTreeSet<String>> = HashSet::new();
    let mut picked: Vec<(usize, &Observation)> = Vec::new();
    let mut by_stratum: HashMap<usize, Vec<(usize, &Observation)>> = HashMap::new();
    for (idx, (o, &s)) in ledger
        .observations
        .iter()
        .zip(ledger.strata_slice())
        .enumerate()
    {
        if o.tags.len() < MIN_TAGS
            || o.tags.len() > cap
            || exclude.iter().any(|t| o.tags.contains(*t))
            || o.tags.iter().any(|t| avoided.hits(t))
        {
            continue;
        }
        by_stratum.entry(s).or_default().push((idx, o));
    }
    let mut order: Vec<usize> = by_stratum.keys().copied().collect();
    order.sort_unstable();
    let mut round = 0;
    while picked.len() < want {
        let mut added = false;
        for s in &order {
            let Some(&(idx, o)) = by_stratum[s].get(round) else {
                continue;
            };
            added = true;
            if seen.insert(&o.tags) {
                picked.push((idx, o));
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
pub fn write_scene(scene: &Observation, keep: &HashSet<&str>, add: &[&str]) -> (String, String) {
    let mut out: Vec<&str> = scene
        .written
        .iter()
        .map(String::as_str)
        .filter(|t| keep.contains(t) && !add.contains(t))
        .collect();
    if scene.written.is_empty() {
        out = scene
            .tags
            .iter()
            .map(String::as_str)
            .filter(|t| keep.contains(t) && !add.contains(t))
            .collect();
    }
    out.extend(add.iter().copied());
    let mut sorted = out.clone();
    sorted.sort_unstable();
    sorted.dedup();
    let text: Vec<String> = out.iter().map(|t| escaped(t)).collect();
    (text.join(", "), sorted.join(","))
}

fn escaped(tag: &str) -> String {
    if tag.contains(['(', ')']) {
        tag.replace('(', "\\(").replace(')', "\\)")
    } else {
        tag.to_string()
    }
}

pub(crate) fn cell_text(scene: &Observation, add: &[&str]) -> (String, String) {
    let all: HashSet<&str> = scene.tags.iter().map(String::as_str).collect();
    write_scene(scene, &all, add)
}

pub(crate) fn fnv(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::ExtractedMetadata;

    #[test]
    fn from_prompt_with_pairs_keep_and_drop_in_same_session_stratum() {
        let keep_abs = from_prompt(
            "E:/renders/session_alpha/_Keep/2026-09-01_0001.png",
            Verdict::Keep,
            "1girl, solo, smile",
            "m".into(),
            None,
        );
        let drop_abs = from_prompt(
            "E:/renders/session_alpha/2026-09-01_0002.png",
            Verdict::Drop,
            "1girl, solo, smile",
            "m".into(),
            None,
        );
        let trash_abs = from_prompt(
            r"E:\renders\session_alpha\_Trash\2026-09-01_0003.png",
            Verdict::Drop,
            "1girl, solo, smile",
            "m".into(),
            None,
        );
        assert_eq!(keep_abs.folder, "session_alpha");
        assert_eq!(drop_abs.folder, "session_alpha");
        assert_eq!(trash_abs.folder, "session_alpha");

        let keep_rel = from_prompt(
            "session_beta/_Keep/img1.png",
            Verdict::Keep,
            "1girl, solo",
            "m".into(),
            None,
        );
        let drop_rel = from_prompt(
            "session_beta/img2.png",
            Verdict::Drop,
            "1girl, solo",
            "m".into(),
            None,
        );
        assert_eq!(keep_rel.folder, "session_beta");
        assert_eq!(drop_rel.folder, "session_beta");
    }

    #[test]
    fn fold_preserves_keep_file_when_drop_follows() {
        let mut keep = from_prompt(
            "session/_Keep/winner.png",
            Verdict::Keep,
            "1girl, solo, shirt, skirt, outdoors, day, tree, smile",
            "m".into(),
            None,
        );
        keep.seed = Some(10);
        let mut drop = from_prompt(
            "session/loser.png",
            Verdict::Drop,
            "1girl, solo, shirt, skirt, outdoors, day, tree, smile",
            "m".into(),
            None,
        );
        drop.seed = Some(11);

        let folded = fold(vec![keep, drop]);
        assert_eq!(folded.len(), 1);
        assert_eq!(folded[0].verdict, Verdict::Keep);
        assert_eq!(folded[0].renders, 2);
        assert_eq!(folded[0].keeps, 1);
        assert_eq!(folded[0].file, "session/_Keep/winner.png");

        // Same-seed duplicate drop must also not overwrite the keeper's path.
        let mut keep2 = from_prompt(
            "session/_Keep/winner2.png",
            Verdict::Keep,
            "1girl, solo, shirt, skirt, outdoors, day, tree, smile",
            "m".into(),
            None,
        );
        keep2.seed = Some(20);
        let mut dup_drop = from_prompt(
            "session/dup_loser.png",
            Verdict::Drop,
            "1girl, solo, shirt, skirt, outdoors, day, tree, smile",
            "m".into(),
            None,
        );
        dup_drop.seed = Some(20);
        let folded2 = fold(vec![keep2, dup_drop]);
        assert_eq!(folded2[0].file, "session/_Keep/winner2.png");

        // Drop followed by Keep updates to the keeper's path.
        let mut drop_first = from_prompt(
            "session/drop_first.png",
            Verdict::Drop,
            "1girl, solo, shirt, skirt, outdoors, day, tree, smile",
            "m".into(),
            None,
        );
        drop_first.seed = Some(30);
        let mut keep_second = from_prompt(
            "session/_Keep/keep_second.png",
            Verdict::Keep,
            "1girl, solo, shirt, skirt, outdoors, day, tree, smile",
            "m".into(),
            None,
        );
        keep_second.seed = Some(31);
        let folded3 = fold(vec![drop_first, keep_second]);
        assert_eq!(folded3[0].verdict, Verdict::Keep);
        assert_eq!(folded3[0].file, "session/_Keep/keep_second.png");
    }

    struct StubMetadataSource;
    impl MetadataSource for StubMetadataSource {
        fn read_metadata(&self, path: &Path) -> Result<ExtractedMetadata, String> {
            let name = path.file_name().unwrap().to_string_lossy();
            Ok(ExtractedMetadata {
                prompt: format!("1girl, solo, {name}"),
                model: Some("test-model".into()),
                ..Default::default()
            })
        }

        fn read_text_chunks(&self, _path: &Path) -> Result<Vec<(String, String)>, String> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn read_labels_with_source_reads_keep_and_drop_verdicts() {
        let dir = tempfile::tempdir().unwrap();
        let keep_dir = dir.path().join("sess").join("_Keep");
        let drop_dir = dir.path().join("sess");
        std::fs::create_dir_all(&keep_dir).unwrap();
        std::fs::write(keep_dir.join("a.png"), b"").unwrap();
        std::fs::write(drop_dir.join("b.png"), b"").unwrap();

        let obs = read_labels_with_source(
            &[dir.path().to_string_lossy().into_owned()],
            None,
            &Boilerplate::default(),
            &StubMetadataSource,
        );
        assert_eq!(obs.len(), 2);
        assert!(obs.iter().all(|o| o.folder == "sess"));
        assert!(obs
            .iter()
            .any(|o| o.verdict == Verdict::Keep && o.file.ends_with("a.png")));
        assert!(obs
            .iter()
            .any(|o| o.verdict == Verdict::Drop && o.file.ends_with("b.png")));
    }

    #[test]
    fn the_workflows_block_and_every_artist_are_neither_judged_nor_written() {
        const BLOCK: &str = "masterpiece, best quality, amazing quality, very aesthetic, absurdres, \
                             newest, usa37107692, ambient occlusion, simple background, no lineart, \
                             flat color, deformed";
        let library: Vec<String> = (0..80)
            .flat_map(|i| {
                [
                    format!("{BLOCK}, 1girl, solo, standing, shirt, skirt, place {i}"),
                    format!(
                        "{}, 1girl, solo, sitting, dress, room {i}",
                        BLOCK.replace("flat color, ", "")
                    ),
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
            assert!(
                o.style.contains(tag),
                "{tag} is the workflow's: {:?}",
                o.style
            );
            assert!(!o.tags.contains(tag), "{tag} must not be judged");
        }
        assert_eq!(
            o.written,
            ["1girl", "solo", "skirt", "shirt", "outdoors"],
            "the prompt's own order"
        );

        let ledger = Ledger::build(vec![o]);
        let (text, key) = cell_text(&ledger.observations[0], &["thighhighs"]);
        assert_eq!(text, "1girl, solo, skirt, shirt, outdoors, thighhighs");
        assert_eq!(key, "1girl,outdoors,shirt,skirt,solo,thighhighs");
    }

    #[test]
    fn one_generation_saved_four_times_is_one_render() {
        let mut rows = Vec::new();
        for copy in 0..4 {
            let mut o = from_prompt(
                &format!("2026-01-01/_Keep/2026-01-01-0001_{copy:05}.png"),
                if copy == 3 {
                    Verdict::Keep
                } else {
                    Verdict::Drop
                },
                "1girl, solo, shirt, skirt, outdoors, day, tree, smile",
                "m".into(),
                None,
            );
            o.seed = Some(77);
            rows.push(o);
        }
        let mut other = from_prompt(
            "2026-01-01/2026-01-01-0002_00000.png",
            Verdict::Drop,
            "1girl, solo, shirt, skirt, outdoors, day, tree, smile",
            "m".into(),
            None,
        );
        other.seed = Some(78);
        rows.push(other);

        let folded = fold(rows);
        assert_eq!(folded.len(), 1, "one prompt, one session, one row");
        assert_eq!(folded[0].renders, 2, "two generations, not five files");
        assert_eq!(folded[0].keeps, 1);
        assert_eq!(
            folded[0].verdict,
            Verdict::Keep,
            "a prompt that produced a keeper"
        );
    }

    #[test]
    fn read_history_supports_v3_image_prompts_and_v2_legacy_db() {
        use comfy_core::db::DB;
        use comfy_core::metadata::ImageMetadata;
        use comfy_core::types::ImageInfo;

        let dir = tempfile::tempdir().unwrap();

        // 1. `.image_manager_v3.db` schema (`images` + `image_prompts`)
        let v3_db_path = dir.path().join(".image_manager_v3.db");
        {
            let mut db = DB::open(&v3_db_path).unwrap();
            let keep_info = ImageInfo {
                path: r"E:\out\sess_v3\_Keep\img1.png".into(),
                name: "img1.png".into(),
                mtime: 1_700_000_000,
                size: 1024,
            };
            let keep_meta = ImageMetadata {
                prompt: Some("1girl, solo, blue dress, smile, outdoors".into()),
                model: Some("model_a".into()),
                seed: Some(12345),
                ..Default::default()
            };
            db.insert_image(&keep_info, &keep_meta).unwrap();

            let drop_info = ImageInfo {
                path: r"E:\out\sess_v3\img2.png".into(),
                name: "img2.png".into(),
                mtime: 1_700_000_100,
                size: 1024,
            };
            let drop_meta = ImageMetadata {
                prompt: Some("1girl, solo, red dress, smile, indoors".into()),
                model: Some("model_a".into()),
                seed: Some(12346),
                ..Default::default()
            };
            db.insert_image(&drop_info, &drop_meta).unwrap();
        }
        let (obs_v3, _) = read_history(v3_db_path.to_str().unwrap(), &[], &[], None).unwrap();
        assert_eq!(obs_v3.len(), 2);
        assert!(obs_v3
            .iter()
            .any(|o| o.verdict == Verdict::Keep && o.tags.contains("blue dress")));
        assert!(obs_v3
            .iter()
            .any(|o| o.verdict == Verdict::Drop && o.tags.contains("red dress")));
        assert!(obs_v3.iter().all(|o| o.folder.ends_with("sess_v3")));

        // 2. `.image_manager_v2.db` legacy schema (`images.prompt`)
        let v2_db_path = dir.path().join(".image_manager_v2.db");
        {
            let con = rusqlite::Connection::open(&v2_db_path).unwrap();
            con.execute(
                "CREATE TABLE images (path TEXT PRIMARY KEY, folder TEXT, prompt TEXT, model TEXT, seed INTEGER, mtime INTEGER)",
                [],
            )
            .unwrap();
            con.execute(
                "INSERT INTO images (path, folder, prompt, model, seed, mtime) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    "E:/out/sess_v2/_Keep/img1.png",
                    "E:/out/sess_v2/_Keep",
                    "1girl, solo, white shirt, smile",
                    "model_b",
                    99i64,
                    1_700_000_200i64
                ],
            )
            .unwrap();
        }
        let (obs_v2, _) = read_history(v2_db_path.to_str().unwrap(), &[], &[], None).unwrap();
        assert_eq!(obs_v2.len(), 1);
        assert_eq!(obs_v2[0].verdict, Verdict::Keep);
        assert_eq!(obs_v2[0].folder, "e:/out/sess_v2".replace("e:/", "E:/"));
        assert!(obs_v2[0].tags.contains("white shirt"));
    }
}
