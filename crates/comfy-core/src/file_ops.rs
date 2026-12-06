//! File operations (Trash, Keep, Move-to-folder, Undo, Auto-classify, NSFW classify)
//! and SQLite index synchronization.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::db::DbState;
use crate::nsfw::{plan_nsfw_moves, NsfwMatcher};
use crate::paths::{normalize_folder_scope, normalize_path};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MovedItem {
    pub from: String,
    pub to: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FailedItem {
    pub path: String,
    pub error: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MoveBatchResult {
    pub moved: Vec<MovedItem>,
    pub failed: Vec<FailedItem>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoClassifyResult {
    pub total_moved: usize,
    pub folder_summary: HashMap<String, usize>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct NsfwClassifyResult {
    pub moved: usize,
    pub scanned: usize,
}

/// True when any ancestor directory segment of `path` is `_Trash` (case-insensitive).
///
/// Checks only directory segments (never the filename itself), so `C:/out/_Trash/sub/a.png`
/// returns `true` while `C:/out/my_trash.png` returns `false`.
pub fn has_trash_ancestor(path: &Path) -> bool {
    let norm = normalize_path(&path.to_string_lossy());
    let Some((dirs, _file)) = norm.rsplit_once('/') else {
        return false;
    };
    dirs.split('/')
        .any(|seg| seg.eq_ignore_ascii_case("_trash"))
}

/// True when any ancestor directory segment of `path` is `_Trash` or `_Keep` (case-insensitive).
///
/// Checks only directory segments (never the filename itself), so `C:/out/_Keep/sub/a.png`
/// returns `true` while `C:/out/my_keep.png` and `C:/out/_Trash_notes/a.png` return `false`.
pub(crate) fn has_bucket_ancestor(path: &Path) -> bool {
    let norm = normalize_path(&path.to_string_lossy());
    let Some((dirs, _file)) = norm.rsplit_once('/') else {
        return false;
    };
    dirs.split('/')
        .any(|seg| seg.eq_ignore_ascii_case("_trash") || seg.eq_ignore_ascii_case("_keep"))
}

/// Pick a destination path inside `dir` for `file_name`, appending `_1`, `_2`, … if a
/// file with that name already exists.
pub fn unique_dest(dir: &Path, file_name: &std::ffi::OsStr) -> Result<PathBuf, String> {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return Ok(candidate);
    }
    let name = Path::new(file_name);
    let stem = name
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let ext = name.extension().map(|e| e.to_string_lossy().to_string());
    for i in 1..=1_000_000u64 {
        let new_name = match &ext {
            Some(e) => format!("{}_{}.{}", stem, i, e),
            None => format!("{}_{}", stem, i),
        };
        let candidate = dir.join(&new_name);
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "Could not allocate unique filename in {} for {}",
        dir.display(),
        name.display()
    ))
}

/// Move `src` into the `_Keep`/`_Trash` bucket `dir` without overwriting anything there.
fn move_into_bucket(moved: &mut Moved, dir: &Path, src: &Path) -> Result<PathBuf, String> {
    let name = src.file_name().ok_or("Invalid filename")?;
    let dest = dir.join(name);
    if dest.exists() {
        let aside = unique_dest(dir, name)?;
        fs::rename(&dest, &aside).map_err(|e| e.to_string())?;
        moved.moved(&dest, &aside);
    }
    fs::rename(src, &dest).map_err(|e| e.to_string())?;
    moved.moved(src, &dest);
    Ok(dest)
}

/// What a batch of file operations did on disk, for the index to follow once they are done.
#[derive(Default)]
struct Moved {
    moves: Vec<(String, String)>,
    gone: Vec<String>,
}

impl Moved {
    fn moved(&mut self, from: &Path, to: &Path) {
        self.moves.push((
            normalize_path(&from.to_string_lossy()),
            normalize_path(&to.to_string_lossy()),
        ));
    }

    fn record(self, db_state: &DbState) -> Result<(), String> {
        if self.moves.is_empty() && self.gone.is_empty() {
            return Ok(());
        }
        db_state
            .write(|db| {
                db.follow_moves(&self.moves, &self.gone)
                    .map_err(|e| e.to_string())
            })
            .map_err(|e| {
                log::warn!(
                    "The index could not follow {} moved file(s): {}",
                    self.moves.len() + self.gone.len(),
                    e
                );
                e
            })
    }
}

/// `name` if it is one plain path component — a folder name to create inside the target root,
/// never a path (`..` or `/` / `\` / `:` are rejected).
pub fn plain_folder_name(name: &str) -> Result<&str, String> {
    let mut parts = Path::new(name).components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(_)), None) if !name.contains(['/', '\\', ':']) => Ok(name),
        _ => Err(format!("Not a folder name: {name:?}")),
    }
}

/// Move `paths` into `<parent>/_Trash`, or permanently delete files already under a `_Trash`
/// ancestor. Processes every item and reports partial successes/failures via [`MoveBatchResult`]
/// (missing files prune stale DB entries and also report a [`FailedItem`] for parity with
/// [`move_to_keep`]), always synchronizing successful disk moves to `db_state`.
pub fn delete_to_trash(db_state: &DbState, paths: &[String]) -> Result<MoveBatchResult, String> {
    let mut moved = Moved::default();
    let mut out = MoveBatchResult::default();

    for path in paths {
        let p = Path::new(path);
        let norm = normalize_path(path);
        if !p.exists() {
            moved.gone.push(norm.clone());
            out.failed.push(FailedItem {
                path: norm,
                error: "File does not exist".to_string(),
            });
            continue;
        }

        if has_trash_ancestor(p) {
            match fs::remove_file(p) {
                Ok(()) => {
                    moved.gone.push(norm.clone());
                    out.moved.push(MovedItem {
                        from: norm,
                        to: String::new(),
                    });
                }
                Err(e) => out.failed.push(FailedItem {
                    path: norm,
                    error: e.to_string(),
                }),
            }
            continue;
        }

        let Some(parent) = p.parent() else {
            out.failed.push(FailedItem {
                path: norm,
                error: "No parent directory".to_string(),
            });
            continue;
        };
        let trash_dir = parent.join("_Trash");
        if !trash_dir.exists() {
            if let Err(e) = fs::create_dir(&trash_dir) {
                out.failed.push(FailedItem {
                    path: norm,
                    error: e.to_string(),
                });
                continue;
            }
        }
        match move_into_bucket(&mut moved, &trash_dir, p) {
            Ok(dest) => out.moved.push(MovedItem {
                from: norm,
                to: normalize_path(&dest.to_string_lossy()),
            }),
            Err(error) => out.failed.push(FailedItem { path: norm, error }),
        }
    }

    moved.record(db_state)?;
    Ok(out)
}

/// Move `paths` into `<parent>/_Keep`. Missing files or rename errors are recorded in `failed`
/// rather than silently skipped or aborting the rest of the batch.
pub fn move_to_keep(db_state: &DbState, paths: &[String]) -> Result<MoveBatchResult, String> {
    let mut moved = Moved::default();
    let mut out = MoveBatchResult::default();

    for path in paths {
        let p = Path::new(path);
        let norm = normalize_path(path);
        if !p.exists() {
            out.failed.push(FailedItem {
                path: norm,
                error: "File does not exist".to_string(),
            });
            continue;
        }

        let Some(parent) = p.parent() else {
            out.failed.push(FailedItem {
                path: norm,
                error: "No parent directory".to_string(),
            });
            continue;
        };
        let keep_dir = parent.join("_Keep");
        if !keep_dir.exists() {
            if let Err(e) = fs::create_dir(&keep_dir) {
                out.failed.push(FailedItem {
                    path: norm,
                    error: e.to_string(),
                });
                continue;
            }
        }
        match move_into_bucket(&mut moved, &keep_dir, p) {
            Ok(dest) => out.moved.push(MovedItem {
                from: norm,
                to: normalize_path(&dest.to_string_lossy()),
            }),
            Err(error) => out.failed.push(FailedItem { path: norm, error }),
        }
    }

    moved.record(db_state)?;
    Ok(out)
}

/// Move `paths` into `<dest_root>/<folder_name>`, handling files from multiple subfolders under
/// `dest_root` without assuming `paths[0].parent()`.
pub fn move_files_to_folder(
    db_state: &DbState,
    dest_root: &Path,
    paths: &[String],
    folder_name: &str,
) -> Result<MoveBatchResult, String> {
    if paths.is_empty() {
        return Ok(MoveBatchResult::default());
    }
    let folder_name = plain_folder_name(folder_name)?;
    let dest_dir = dest_root.join(folder_name);

    if !dest_dir.exists() {
        fs::create_dir_all(&dest_dir).map_err(|e| e.to_string())?;
    }
    let dest_dir_norm_ci = normalize_folder_scope(&dest_dir.to_string_lossy()).to_lowercase();

    let mut moved = Moved::default();
    let mut out = MoveBatchResult::default();

    for path_str in paths {
        let p = Path::new(path_str);
        let norm = normalize_path(path_str);
        if !p.exists() {
            out.failed.push(FailedItem {
                path: norm,
                error: "File does not exist".to_string(),
            });
            continue;
        }

        let already_in_dest = p
            .parent()
            .map(|par| {
                normalize_folder_scope(&par.to_string_lossy()).to_lowercase() == dest_dir_norm_ci
            })
            .unwrap_or(false);
        if already_in_dest {
            out.moved.push(MovedItem {
                from: norm.clone(),
                to: norm,
            });
            continue;
        }

        let Some(fname) = p.file_name() else {
            out.failed.push(FailedItem {
                path: norm,
                error: "Invalid filename".to_string(),
            });
            continue;
        };
        let dest = match unique_dest(&dest_dir, fname) {
            Ok(d) => d,
            Err(error) => {
                out.failed.push(FailedItem { path: norm, error });
                continue;
            }
        };
        match fs::rename(p, &dest) {
            Ok(()) => {
                moved.moved(p, &dest);
                out.moved.push(MovedItem {
                    from: norm,
                    to: normalize_path(&dest.to_string_lossy()),
                });
            }
            Err(e) => out.failed.push(FailedItem {
                path: norm,
                error: e.to_string(),
            }),
        }
    }

    moved.record(db_state)?;
    Ok(out)
}

/// Move a kept/trashed file back to where it came from and return the landing path.
pub fn restore_moved(
    db_state: &DbState,
    original_path: &str,
    current_path: &str,
) -> Result<String, String> {
    let src = Path::new(current_path);
    let mut dst = PathBuf::from(original_path);

    if !src.exists() {
        return Err("Source file for undo does not exist".to_string());
    }

    if let Some(parent) = dst.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }

    if dst.exists() {
        let parent = dst.parent().ok_or("No parent directory")?.to_path_buf();
        let name = dst.file_name().ok_or("Invalid filename")?.to_os_string();
        dst = unique_dest(&parent, &name)?;
    }

    fs::rename(src, &dst).map_err(|e| e.to_string())?;
    let restored = normalize_path(&dst.to_string_lossy());

    db_state.write(|db| {
        db.update_image_path(current_path, &restored)
            .map_err(|e| e.to_string())
    })?;

    Ok(restored)
}

struct AutoClassifyPlan {
    moves: HashMap<String, Vec<String>>,
    total: usize,
}

fn plan_auto_classify(
    db_state: &DbState,
    root: &Path,
    recursive: bool,
) -> Result<AutoClassifyPlan, String> {
    if !root.exists() {
        return Err("Root path does not exist".to_string());
    }

    let entries = fs::read_dir(root).map_err(|e| e.to_string())?;
    let mut subfolders = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.path().is_dir() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('_') || name.starts_with('.') {
                continue;
            }
            subfolders.push(normalize_folder_scope(&entry.path().to_string_lossy()));
        }
    }

    if subfolders.is_empty() {
        return Ok(AutoClassifyPlan {
            moves: HashMap::new(),
            total: 0,
        });
    }

    let root_scope = normalize_folder_scope(&root.to_string_lossy());
    let (counts, images) = db_state.read(|db| {
        Ok((
            db.get_subfolder_counts(subfolders.clone())
                .map_err(|e| e.to_string())?,
            db.get_all_images_with_tags(&root_scope, recursive)
                .map_err(|e| e.to_string())?,
        ))
    })?;

    subfolders.sort_by(|a, b| {
        let count_a = counts.get(a).unwrap_or(&0);
        let count_b = counts.get(b).unwrap_or(&0);
        count_b.cmp(count_a)
    });

    let mut move_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut total_moved = 0;

    let sorted_into: HashSet<String> = subfolders
        .iter()
        .map(|s| normalize_folder_scope(s).to_lowercase())
        .collect();

    for img in images {
        let img_path = Path::new(&img.path);
        if has_bucket_ancestor(img_path) {
            continue;
        }
        let img_parent = img_path
            .parent()
            .map(|p| normalize_folder_scope(&p.to_string_lossy()).to_lowercase())
            .unwrap_or_default();
        if sorted_into.contains(&img_parent) {
            continue;
        }

        for folder_path_str in &subfolders {
            let folder_path = Path::new(folder_path_str);
            let Some(fname) = folder_path.file_name() else {
                continue;
            };
            let folder_name = fname.to_string_lossy().to_lowercase();

            let name_match = img.name.to_lowercase().contains(&folder_name);
            let prompt_match = img
                .prompt
                .as_ref()
                .map(|p| p.to_lowercase().contains(&folder_name))
                .unwrap_or(false);
            let neg_match = img
                .negative_prompt
                .as_ref()
                .map(|p| p.to_lowercase().contains(&folder_name))
                .unwrap_or(false);

            if name_match || prompt_match || neg_match {
                move_map
                    .entry(folder_path_str.clone())
                    .or_default()
                    .push(img.path);
                total_moved += 1;
                break;
            }
        }
    }

    Ok(AutoClassifyPlan {
        moves: move_map,
        total: total_moved,
    })
}

pub fn preview_auto_classify(
    db_state: &DbState,
    root: &Path,
    recursive: bool,
) -> Result<AutoClassifyResult, String> {
    let plan = plan_auto_classify(db_state, root, recursive)?;
    let folder_summary = plan
        .moves
        .iter()
        .filter_map(|(folder, paths)| {
            let name = Path::new(folder).file_name()?.to_string_lossy().to_string();
            Some((name, paths.len()))
        })
        .collect();
    Ok(AutoClassifyResult {
        total_moved: plan.total,
        folder_summary,
    })
}

pub fn auto_classify(
    db_state: &DbState,
    root: &Path,
    recursive: bool,
) -> Result<AutoClassifyResult, String> {
    let plan = plan_auto_classify(db_state, root, recursive)?;
    let mut moved = Moved::default();
    let mut folder_summary = HashMap::new();

    for (dest_folder, paths) in plan.moves {
        let dest_path = Path::new(&dest_folder);
        let Some(folder_os) = dest_path.file_name() else {
            continue;
        };
        let folder_name = folder_os.to_string_lossy().to_string();
        let mut actual_moved = 0;

        for path_str in paths {
            let src = Path::new(&path_str);
            if !src.exists() {
                continue;
            }
            let Some(fname) = src.file_name() else {
                continue;
            };
            let dest = match unique_dest(dest_path, fname) {
                Ok(d) => d,
                Err(e) => {
                    log::warn!("[auto_classify] skipping {}: {}", path_str, e);
                    continue;
                }
            };
            match fs::rename(src, &dest) {
                Ok(()) => {
                    moved.moved(src, &dest);
                    actual_moved += 1;
                }
                Err(e) => {
                    log::warn!(
                        "[auto_classify] failed to move {} -> {}: {}",
                        path_str,
                        dest.display(),
                        e
                    );
                }
            }
        }
        folder_summary.insert(folder_name, actual_moved);
    }

    moved.record(db_state)?;
    let total_moved = folder_summary.values().sum();
    Ok(AutoClassifyResult {
        total_moved,
        folder_summary,
    })
}

/// Move every image in `root` (optionally recursive) whose positive prompt or filename
/// contains a configured NSFW keyword into `<root>/nsfw`, delegating planning to
/// [`crate::nsfw::plan_nsfw_moves`].
pub fn classify_nsfw(
    db_state: &DbState,
    root: &Path,
    recursive: bool,
    tags: &[String],
) -> Result<NsfwClassifyResult, String> {
    let matcher = NsfwMatcher::new(tags);
    if matcher.is_empty() {
        return Ok(NsfwClassifyResult {
            moved: 0,
            scanned: 0,
        });
    }

    let plan = plan_nsfw_moves(db_state, root, recursive, &matcher)?;
    if plan.to_move.is_empty() {
        return Ok(NsfwClassifyResult {
            moved: 0,
            scanned: plan.scanned,
        });
    }

    let dest_dir = root.join("nsfw");
    if !dest_dir.exists() {
        fs::create_dir_all(&dest_dir).map_err(|e| e.to_string())?;
    }

    let mut moved = Moved::default();
    for path_str in plan.to_move {
        let src = Path::new(&path_str);
        if !src.exists() {
            continue;
        }
        let Some(fname) = src.file_name() else {
            continue;
        };
        let dest = match unique_dest(&dest_dir, fname) {
            Ok(d) => d,
            Err(e) => {
                log::warn!("[classify_nsfw] skipping {}: {}", path_str, e);
                continue;
            }
        };
        match fs::rename(src, &dest) {
            Ok(()) => moved.moved(src, &dest),
            Err(e) => {
                log::warn!(
                    "[classify_nsfw] failed to move {} -> {}: {}",
                    path_str,
                    dest.display(),
                    e
                );
            }
        }
    }

    let count = moved.moves.len();
    moved.record(db_state)?;
    Ok(NsfwClassifyResult {
        moved: count,
        scanned: plan.scanned,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::DB;
    use crate::types::{ImageInfo, ImageMetadata};
    use tempfile::TempDir;

    struct Fixture {
        _tmp: TempDir,
        dir: PathBuf,
        db: DbState,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("out");
            fs::create_dir_all(&dir).unwrap();
            let db = DbState::with(DB::open(&tmp.path().join("t.db")).unwrap());
            Fixture { _tmp: tmp, dir, db }
        }

        fn write(&self, rel: &str, body: &[u8]) -> String {
            let p = self.dir.join(rel);
            if let Some(par) = p.parent() {
                fs::create_dir_all(par).unwrap();
            }
            fs::write(&p, body).unwrap();
            normalize_path(&p.to_string_lossy())
        }
    }

    #[test]
    fn keep_never_overwrites_an_earlier_keeper_of_the_same_name() {
        let f = Fixture::new();
        let a = f.write("ComfyUI_00001_.png", b"first");
        let r1 = move_to_keep(&f.db, std::slice::from_ref(&a)).unwrap();
        assert_eq!(r1.moved.len(), 1);
        assert!(r1.failed.is_empty());

        f.write("ComfyUI_00001_.png", b"second");
        let r2 = move_to_keep(&f.db, std::slice::from_ref(&a)).unwrap();
        assert_eq!(r2.moved.len(), 1);
        assert!(r2.failed.is_empty());

        let keep = f.dir.join("_Keep");
        assert_eq!(
            fs::read(keep.join("ComfyUI_00001_.png")).unwrap(),
            b"second"
        );
        assert_eq!(
            fs::read(keep.join("ComfyUI_00001__1.png")).unwrap(),
            b"first"
        );

        restore_moved(
            &f.db,
            &a,
            &keep.join("ComfyUI_00001_.png").to_string_lossy(),
        )
        .unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"second");
        assert_eq!(
            fs::read(keep.join("ComfyUI_00001__1.png")).unwrap(),
            b"first"
        );
    }

    #[test]
    fn trash_never_overwrites_an_earlier_trashed_file_and_handles_nested_trash_ancestors() {
        let f = Fixture::new();
        let a = f.write("x.png", b"one");
        delete_to_trash(&f.db, std::slice::from_ref(&a)).unwrap();
        f.write("x.png", b"two");
        delete_to_trash(&f.db, std::slice::from_ref(&a)).unwrap();

        let trash = f.dir.join("_Trash");
        assert_eq!(fs::read(trash.join("x.png")).unwrap(), b"two");
        assert_eq!(fs::read(trash.join("x_1.png")).unwrap(), b"one");

        // Nested file under `_Trash/sub/nested.png` is permanently removed, not moved to `_Trash/sub/_Trash`.
        let nested = f.write("_Trash/sub/nested.png", b"gone");
        let res = delete_to_trash(&f.db, std::slice::from_ref(&nested)).unwrap();
        assert_eq!(res.moved.len(), 1);
        assert_eq!(res.moved[0].to, "");
        assert!(!Path::new(&nested).exists());
        assert!(!f.dir.join("_Trash/sub/_Trash").exists());

        // Filename containing `_trash` outside a `_Trash` directory is NOT treated as trashed.
        let tricky = f.write("my_trash.png", b"safe");
        assert!(!has_trash_ancestor(Path::new(&tricky)));
        let res2 = delete_to_trash(&f.db, std::slice::from_ref(&tricky)).unwrap();
        assert_eq!(res2.moved.len(), 1);
        assert!(f.dir.join("_Trash/my_trash.png").exists());
    }

    #[test]
    fn move_to_keep_reports_missing_files_and_persists_partial_successes_to_db() {
        let f = Fixture::new();
        let existing = f.write("good.png", b"ok");
        let missing = normalize_path(&f.dir.join("missing.png").to_string_lossy());

        let info = ImageInfo {
            path: existing.clone(),
            name: "good.png".into(),
            mtime: 1,
            size: 2,
        };
        f.db.write(|db| {
            db.insert_image(&info, &ImageMetadata::default())
                .map_err(|e| e.to_string())
        })
        .unwrap();

        let res = move_to_keep(&f.db, &[missing.clone(), existing.clone()]).unwrap();
        assert_eq!(res.moved.len(), 1);
        assert_eq!(res.failed.len(), 1);
        assert_eq!(res.failed[0].path, missing);

        // DB was still updated for `existing` despite `missing` failing.
        let kept_path = normalize_path(&f.dir.join("_Keep/good.png").to_string_lossy());
        let db_paths =
            f.db.read(|db| {
                db.get_all_paths_in_folder(&normalize_folder_scope(&f.dir.to_string_lossy()), true)
                    .map_err(|e| e.to_string())
            })
            .unwrap();
        assert_eq!(db_paths, vec![kept_path]);
    }

    #[test]
    fn delete_to_trash_reports_missing_files_and_persists_partial_successes_to_db() {
        let f = Fixture::new();
        let existing = f.write("good.png", b"ok");
        let missing = normalize_path(&f.dir.join("missing.png").to_string_lossy());

        for (p, name) in [(&existing, "good.png"), (&missing, "missing.png")] {
            let info = ImageInfo {
                path: p.clone(),
                name: name.into(),
                mtime: 1,
                size: 2,
            };
            f.db.write(|db| {
                db.insert_image(&info, &ImageMetadata::default())
                    .map_err(|e| e.to_string())
            })
            .unwrap();
        }

        let res = delete_to_trash(&f.db, &[existing.clone(), missing.clone()]).unwrap();
        assert_eq!(res.moved.len(), 1);
        assert_eq!(res.failed.len(), 1);
        assert_eq!(res.failed[0].path, missing);

        // Existing file moved to `_Trash` and missing stale DB row pruned.
        let trashed_path = normalize_path(&f.dir.join("_Trash/good.png").to_string_lossy());
        let db_paths =
            f.db.read(|db| {
                db.get_all_paths_in_folder(&normalize_folder_scope(&f.dir.to_string_lossy()), true)
                    .map_err(|e| e.to_string())
            })
            .unwrap();
        assert_eq!(db_paths, vec![trashed_path]);
    }

    #[test]
    fn move_files_to_folder_handles_multi_parent_paths_and_existing_dest_without_suffix() {
        let f = Fixture::new();
        let sub_a = f.write("sub_a/pic1.png", b"1");
        let sub_b = f.write("sub_b/pic2.png", b"2");
        let already = f.write("saved/already.png", b"3");
        let missing = normalize_path(&f.dir.join("nope.png").to_string_lossy());

        let res = move_files_to_folder(
            &f.db,
            &f.dir,
            &[sub_a, sub_b, already.clone(), missing.clone()],
            "saved",
        )
        .unwrap();

        assert_eq!(res.moved.len(), 3);
        assert_eq!(res.failed.len(), 1);
        assert_eq!(res.failed[0].path, missing);
        assert!(f.dir.join("saved/pic1.png").exists());
        assert!(f.dir.join("saved/pic2.png").exists());
        assert!(f.dir.join("saved/already.png").exists());
        assert!(!f.dir.join("saved/already_1.png").exists());
        assert!(!f.dir.join("sub_a/saved").exists());
    }

    #[test]
    fn undo_does_not_overwrite_a_file_that_took_the_name_since() {
        let f = Fixture::new();
        let a = f.write("x.png", b"old");
        delete_to_trash(&f.db, std::slice::from_ref(&a)).unwrap();
        f.write("x.png", b"new");

        let restored = restore_moved(
            &f.db,
            &a,
            &f.dir.join("_Trash").join("x.png").to_string_lossy(),
        )
        .unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"new");
        assert!(restored.ends_with("x_1.png"), "restored as {}", restored);
        assert_eq!(fs::read(&restored).unwrap(), b"old");
    }

    #[test]
    fn a_results_folder_is_a_plain_name() {
        assert_eq!(plain_folder_name("blue_archive"), Ok("blue_archive"));
        for bad in [
            "../x",
            r"..\x",
            "C:/Windows",
            r"C:\x",
            "a/b",
            "..",
            ".",
            "",
            "C:x",
        ] {
            assert!(plain_folder_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn classify_nsfw_delegates_to_plan_nsfw_moves_and_skips_nested_nsfw_subfolders() {
        let f = Fixture::new();
        let p_nsfw = f.write("bad.png", b"1");
        let p_clean = f.write("good.png", b"2");
        let p_nested = f.write("nsfw/sub/already.png", b"3");

        let i1 = ImageInfo {
            path: p_nsfw.clone(),
            name: "bad.png".into(),
            mtime: 1,
            size: 1,
        };
        let i2 = ImageInfo {
            path: p_clean.clone(),
            name: "good.png".into(),
            mtime: 1,
            size: 1,
        };
        let i3 = ImageInfo {
            path: p_nested.clone(),
            name: "already.png".into(),
            mtime: 1,
            size: 1,
        };
        let m_nsfw = ImageMetadata {
            prompt: Some("1girl, nude".into()),
            ..Default::default()
        };
        let m_clean = ImageMetadata {
            prompt: Some("1girl, smile".into()),
            ..Default::default()
        };

        f.db.write(|db| {
            db.insert_images_batch(vec![(&i1, m_nsfw.clone()), (&i2, m_clean), (&i3, m_nsfw)])
                .map_err(|e| e.to_string())
        })
        .unwrap();

        let res = classify_nsfw(&f.db, &f.dir, true, &["nude".into()]).unwrap();
        assert_eq!(res.scanned, 3);
        assert_eq!(res.moved, 1);
        assert!(f.dir.join("nsfw/bad.png").exists());
        assert!(Path::new(&p_clean).exists());
        assert!(Path::new(&p_nested).exists());
    }

    #[test]
    fn recursive_auto_classify_and_preview_never_pull_files_from_trash_or_keep() {
        let f = Fixture::new();
        fs::create_dir_all(f.dir.join("cat_girl")).unwrap();
        let p_normal = f.write("loose/nested/cat_girl_loose.png", b"loose");
        let p_trash = f.write("_Trash/cat_girl_trashed.png", b"trash");
        let p_trash_nested = f.write("sub/_trash/nested_trashed.png", b"trash2");
        let p_keep = f.write("_Keep/cat_girl_kept.png", b"keep");
        let p_keep_nested = f.write("sub/_KEEP/nested_kept.png", b"keep2");
        // Filename containing `_trash` outside a bucket dir MUST still be classified.
        let p_tricky_name = f.write("my_trash_cat.png", b"tricky");

        let meta_cat = ImageMetadata {
            prompt: Some("1girl, cat_girl, smile".into()),
            ..Default::default()
        };
        let rows: Vec<ImageInfo> = [
            (&p_normal, "cat_girl_loose.png"),
            (&p_trash, "cat_girl_trashed.png"),
            (&p_trash_nested, "nested_trashed.png"),
            (&p_keep, "cat_girl_kept.png"),
            (&p_keep_nested, "nested_kept.png"),
            (&p_tricky_name, "my_trash_cat.png"),
        ]
        .into_iter()
        .map(|(p, name)| ImageInfo {
            path: p.clone(),
            name: name.into(),
            mtime: 1,
            size: 5,
        })
        .collect();

        f.db.write(|db| {
            let batch: Vec<(&ImageInfo, ImageMetadata)> =
                rows.iter().map(|i| (i, meta_cat.clone())).collect();
            db.insert_images_batch(batch).map_err(|e| e.to_string())
        })
        .unwrap();

        let preview = preview_auto_classify(&f.db, &f.dir, true).unwrap();
        assert_eq!(preview.total_moved, 2);
        assert_eq!(preview.folder_summary.get("cat_girl"), Some(&2));

        let res = auto_classify(&f.db, &f.dir, true).unwrap();
        assert_eq!(res.total_moved, 2);
        assert_eq!(res.folder_summary.get("cat_girl"), Some(&2));

        assert!(f.dir.join("cat_girl/cat_girl_loose.png").exists());
        assert!(f.dir.join("cat_girl/my_trash_cat.png").exists());
        assert!(!Path::new(&p_normal).exists());
        assert!(!Path::new(&p_tricky_name).exists());

        // Trashed and kept images remain untouched in their buckets.
        assert!(Path::new(&p_trash).exists());
        assert!(Path::new(&p_trash_nested).exists());
        assert!(Path::new(&p_keep).exists());
        assert!(Path::new(&p_keep_nested).exists());
    }
}
