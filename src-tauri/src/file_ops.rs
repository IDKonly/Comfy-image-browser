use std::fs;
use std::path::{Path, PathBuf};
use crate::db::{DbState, DB};
use crate::scanner::WatcherState;
use crate::nsfw::NsfwMatcher;
use serde::{Serialize, Deserialize};

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct AutoClassifyResult {
    pub total_moved: usize,
    pub folder_summary: std::collections::HashMap<String, usize>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct NsfwClassifyResult {
    pub moved: usize,
    pub scanned: usize,
}

/// Pick a destination path inside `dir` for `file_name`, appending `_1`, `_2`, … if a
/// file with that name already exists (recursive classification can pull same-named files
/// from different subfolders into one `nsfw` folder).
fn unique_dest(dir: &Path, file_name: &std::ffi::OsStr) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let name = Path::new(file_name);
    let stem = name.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let ext = name.extension().map(|e| e.to_string_lossy().to_string());
    for i in 1.. {
        let new_name = match &ext {
            Some(e) => format!("{}_{}.{}", stem, i, e),
            None => format!("{}_{}", stem, i),
        };
        let candidate = dir.join(&new_name);
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!()
}

/// Move `src` into the `_Keep`/`_Trash` bucket `dir` without overwriting anything there.
///
/// `fs::rename` silently replaces an existing destination on Windows, and a generator that
/// restarts its counter once the folder has been emptied reuses file names — so keeping the
/// second `ComfyUI_00001_.png` used to destroy the first one kept. Whatever already holds the
/// name is renamed aside first (`name_1.png`, …) and the newest arrival takes the plain name,
/// because that is the path an Undo of this move goes back to: the desktop and the mobile page
/// both derive it as `<folder>/<bucket>/<file name>`.
fn move_into_bucket(db: &DB, dir: &Path, src: &Path) -> Result<PathBuf, String> {
    let name = src.file_name().ok_or("Invalid filename")?;
    let dest = dir.join(name);
    if dest.exists() {
        let aside = unique_dest(dir, name);
        fs::rename(&dest, &aside).map_err(|e| e.to_string())?;
        let _ = db.update_image_path(&dest.to_string_lossy(), &aside.to_string_lossy());
    }
    fs::rename(src, &dest).map_err(|e| e.to_string())?;
    Ok(dest)
}

/// Helper to validate if paths are within the authorized root directory.
pub(crate) fn validate_paths(paths: &[String], watcher_state: &tauri::State<'_, WatcherState>) -> Result<PathBuf, String> {
    let ws = watcher_state.0.lock().unwrap();
    let current_root = ws.current_path.as_ref()
        .ok_or("No directory is currently open")?;
    
    // Normalize and canonicalize for robust comparison
    let root_path = PathBuf::from(current_root).canonicalize()
        .map_err(|e| format!("Invalid root path: {}", e))?;

    for path_str in paths {
        let path = PathBuf::from(path_str);
        if !path.exists() { continue; } 
        
        let canonical_path = path.canonicalize()
            .map_err(|e| format!("Invalid path {}: {}", path_str, e))?;
        
        if !canonical_path.starts_with(&root_path) {
            return Err(format!("Access denied: Path {} is outside of the open directory", path_str));
        }
    }
    
    Ok(root_path)
}

pub fn delete_to_trash_impl(
    db_state: &DbState, 
    paths: Vec<String>
) -> Result<(), String> {
    let state = db_state.0.lock().unwrap();
    let db = state.as_ref().ok_or("Database not initialized")?;

    for path in paths {
        let p = Path::new(&path);
        if !p.exists() { 
            let _ = db.delete_image(&path);
            continue; 
        }

        let parent = p.parent().ok_or("No parent directory")?;
        let is_in_trash = parent.file_name()
            .map(|n| n.to_string_lossy().to_lowercase() == "_trash")
            .unwrap_or(false);

        if is_in_trash {
            fs::remove_file(p).map_err(|e| e.to_string())?;
            let _ = db.delete_image(&path);
        } else {
            let trash_dir = parent.join("_Trash");
            if !trash_dir.exists() {
                fs::create_dir(&trash_dir).map_err(|e| e.to_string())?;
            }

            let dest = move_into_bucket(db, &trash_dir, p)?;
            let _ = db.update_image_path(&path, &dest.to_string_lossy());
        }
    }
    Ok(())
}

#[tauri::command]
pub fn delete_to_trash(
    db_state: tauri::State<'_, DbState>, 
    watcher_state: tauri::State<'_, WatcherState>,
    paths: Vec<String>
) -> Result<(), String> {
    validate_paths(&paths, &watcher_state)?;
    delete_to_trash_impl(&db_state, paths)
}

pub fn move_to_keep_impl(
    db_state: &DbState, 
    paths: Vec<String>
) -> Result<(), String> {
    let state = db_state.0.lock().unwrap();
    let db = state.as_ref().ok_or("Database not initialized")?;

    for path in paths {
        let p = Path::new(&path);
        if !p.exists() { continue; }

        let parent = p.parent().ok_or("No parent directory")?;
        let keep_dir = parent.join("_Keep");
        
        if !keep_dir.exists() {
            fs::create_dir(&keep_dir).map_err(|e| e.to_string())?;
        }

        let dest = move_into_bucket(db, &keep_dir, p)?;
        let _ = db.update_image_path(&path, &dest.to_string_lossy());
    }
    Ok(())
}

#[tauri::command]
pub fn move_to_keep(
    db_state: tauri::State<'_, DbState>, 
    watcher_state: tauri::State<'_, WatcherState>,
    paths: Vec<String>
) -> Result<(), String> {
    validate_paths(&paths, &watcher_state)?;
    move_to_keep_impl(&db_state, paths)
}

#[tauri::command]
pub fn move_files_to_folder(
    db_state: tauri::State<'_, DbState>, 
    watcher_state: tauri::State<'_, WatcherState>,
    paths: Vec<String>, 
    folder_name: String
) -> Result<(), String> {
    if paths.is_empty() { return Ok(()); }
    validate_paths(&paths, &watcher_state)?;

    let state = db_state.0.lock().unwrap();
    let db = state.as_ref().ok_or("Database not initialized")?;

    let first_path = Path::new(&paths[0]);
    let parent = first_path.parent().ok_or("No parent directory")?;
    let dest_dir = parent.join(&folder_name);

    if !dest_dir.exists() {
        fs::create_dir(&dest_dir).map_err(|e| e.to_string())?;
    }

    for path_str in paths {
        let p = Path::new(&path_str);
        if p.exists() {
            // A same-named file already in the folder is left alone; the newcomer gets `_1`.
            let dest = unique_dest(&dest_dir, p.file_name().ok_or("Invalid filename")?);
            let dest_str = dest.to_string_lossy().to_string();
            fs::rename(p, dest).map_err(|e| e.to_string())?;
            let _ = db.update_image_path(&path_str, &dest_str);
        }
    }

    Ok(())
}

pub fn undo_move_impl(
    db_state: &DbState,
    original_path: &str,
    current_path: &str,
) -> Result<(), String> {
    restore_moved(db_state, original_path, current_path).map(|_| ())
}

/// Move a kept/trashed file back to where it came from and say where it landed.
///
/// A different file may hold the original name by now — the generator reuses names once the
/// folder has been emptied — and renaming over it would destroy it, so the restored file takes
/// the next free name beside it (`name_1.png`) instead.
pub fn restore_moved(
    db_state: &DbState,
    original_path: &str,
    current_path: &str,
) -> Result<String, String> {
    let src = Path::new(current_path);
    let mut dst = PathBuf::from(original_path);

    if !src.exists() { return Err("Source file for undo does not exist".to_string()); }

    if let Some(parent) = dst.parent() {
        if !parent.exists() { fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
    }

    if dst.exists() {
        let parent = dst.parent().ok_or("No parent directory")?.to_path_buf();
        let name = dst.file_name().ok_or("Invalid filename")?.to_os_string();
        dst = unique_dest(&parent, &name);
    }

    fs::rename(src, &dst).map_err(|e| e.to_string())?;
    let restored = dst.to_string_lossy().to_string();

    let state = db_state.0.lock().unwrap();
    let db = state.as_ref().ok_or("Database not initialized")?;
    let _ = db.update_image_path(current_path, &restored);

    Ok(restored)
}

/// Undo a Keep/Trash. Answers the path the file was restored to, which differs from
/// `original_path` when another file has taken that name since.
#[tauri::command]
pub fn undo_move(
    db_state: tauri::State<'_, DbState>,
    watcher_state: tauri::State<'_, WatcherState>,
    original_path: String,
    current_path: String
) -> Result<String, String> {
    validate_paths(&vec![original_path.clone(), current_path.clone()], &watcher_state)?;
    restore_moved(&db_state, &original_path, &current_path)
}

#[tauri::command]
pub fn auto_classify(
    db_state: tauri::State<'_, DbState>,
    watcher_state: tauri::State<'_, WatcherState>,
    root: String, 
    recursive: bool
) -> Result<AutoClassifyResult, String> {
    validate_paths(&vec![root.clone()], &watcher_state)?;
    
    let root_path = Path::new(&root);
    if !root_path.exists() { return Err("Root path does not exist".to_string()); }

    let entries = fs::read_dir(root_path).map_err(|e| e.to_string())?;
    let mut subfolders = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.path().is_dir() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('_') || name.starts_with('.') { continue; } 
            subfolders.push(entry.path().to_string_lossy().to_string());
        }
    }

    if subfolders.is_empty() {
        return Ok(AutoClassifyResult { total_moved: 0, folder_summary: std::collections::HashMap::new() });
    }

    let state = db_state.0.lock().unwrap();
    let db = state.as_ref().ok_or("Database not initialized")?;
    let counts = db.get_subfolder_counts(subfolders.clone()).map_err(|e| e.to_string())?;

    subfolders.sort_by(|a, b| {
        let count_a = counts.get(a).unwrap_or(&0);
        let count_b = counts.get(b).unwrap_or(&0);
        count_b.cmp(count_a)
    });

    let images = db.get_all_images_with_tags(&root, recursive).map_err(|e| e.to_string())?;
    
    let mut move_map: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    let mut total_moved = 0;

    for img in images {
        let img_path = Path::new(&img.path);
        let img_parent = img_path.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
        if subfolders.contains(&img_parent) { continue; }

        for folder_path_str in &subfolders {
            let folder_path = Path::new(folder_path_str);
            let folder_name = folder_path.file_name().unwrap().to_string_lossy().to_string().to_lowercase();
            
            let name_match = img.name.to_lowercase().contains(&folder_name);
            let prompt_match = img.prompt.as_ref().map(|p| p.to_lowercase().contains(&folder_name)).unwrap_or(false);
            let neg_match = img.negative_prompt.as_ref().map(|p| p.to_lowercase().contains(&folder_name)).unwrap_or(false);

            if name_match || prompt_match || neg_match {
                move_map.entry(folder_path_str.clone()).or_default().push(img.path);
                total_moved += 1;
                break;
            }
        }
    }

    let mut folder_summary = std::collections::HashMap::new();
    for (dest_folder, paths) in move_map {
        let dest_path = Path::new(&dest_folder);
        let mut actual_moved = 0;
        for path_str in paths {
            let src = Path::new(&path_str);
            if src.exists() {
                // Never over a same-named image already sorted into that folder.
                let dest = unique_dest(dest_path, src.file_name().unwrap());
                let dest_str = dest.to_string_lossy().to_string();
                if fs::rename(src, dest).is_ok() {
                    let _ = db.update_image_path(&path_str, &dest_str);
                    actual_moved += 1;
                }
            }
        }
        let folder_name = dest_path.file_name().unwrap().to_string_lossy().to_string();
        folder_summary.insert(folder_name, actual_moved);
    }

    Ok(AutoClassifyResult { total_moved, folder_summary })
}

/// Move every image in `root` (optionally recursive) whose positive prompt or filename
/// contains a configured NSFW keyword into a single `nsfw` subfolder under `root`. Shares
/// the same `NsfwMatcher` the mobile SFW feed uses, so both judge identically.
#[tauri::command]
pub fn classify_nsfw(
    db_state: tauri::State<'_, DbState>,
    watcher_state: tauri::State<'_, WatcherState>,
    root: String,
    recursive: bool,
    tags: Vec<String>,
) -> Result<NsfwClassifyResult, String> {
    validate_paths(&vec![root.clone()], &watcher_state)?;

    let matcher = NsfwMatcher::new(&tags);
    if matcher.is_empty() {
        return Ok(NsfwClassifyResult { moved: 0, scanned: 0 });
    }

    let root_path = Path::new(&root);
    if !root_path.exists() {
        return Err("Root path does not exist".to_string());
    }
    let dest_dir = root_path.join("nsfw");

    let state = db_state.0.lock().unwrap();
    let db = state.as_ref().ok_or("Database not initialized")?;
    let images = db.get_all_images_with_tags(&root, recursive).map_err(|e| e.to_string())?;
    let scanned = images.len();

    let mut to_move = Vec::new();
    for img in images {
        // Skip files already inside an `nsfw` folder so re-runs are idempotent.
        let parent_name = Path::new(&img.path)
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if parent_name == "nsfw" {
            continue;
        }
        if matcher.is_nsfw(img.prompt.as_deref(), Some(&img.name)) {
            to_move.push(img.path);
        }
    }

    if to_move.is_empty() {
        return Ok(NsfwClassifyResult { moved: 0, scanned });
    }

    if !dest_dir.exists() {
        fs::create_dir_all(&dest_dir).map_err(|e| e.to_string())?;
    }

    let mut moved = 0;
    for path_str in to_move {
        let src = Path::new(&path_str);
        if !src.exists() {
            continue;
        }
        let fname = match src.file_name() {
            Some(f) => f,
            None => continue,
        };
        let dest = unique_dest(&dest_dir, fname);
        let dest_str = dest.to_string_lossy().to_string();
        if fs::rename(src, &dest).is_ok() {
            let _ = db.update_image_path(&path_str, &dest_str);
            moved += 1;
        }
    }

    Ok(NsfwClassifyResult { moved, scanned })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A scratch folder with its own index, removed when the guard drops.
    struct Fixture { root: PathBuf, dir: PathBuf, db: DbState }
    impl Fixture {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("cv_fileops_{}_{}", tag, std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let dir = root.join("out");
            fs::create_dir_all(&dir).unwrap();
            let db = DbState(Mutex::new(Some(DB::open(&root.join("t.db")).unwrap())));
            Fixture { root, dir, db }
        }
        fn write(&self, name: &str, body: &[u8]) -> String {
            let p = self.dir.join(name);
            fs::write(&p, body).unwrap();
            p.to_string_lossy().to_string()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.db.0.lock().unwrap().take();
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn keep_never_overwrites_an_earlier_keeper_of_the_same_name() {
        let f = Fixture::new("keep");
        let a = f.write("ComfyUI_00001_.png", b"first");
        move_to_keep_impl(&f.db, vec![a.clone()]).unwrap();
        // The folder was emptied, so the generator starts its counter over and reuses the name.
        f.write("ComfyUI_00001_.png", b"second");
        move_to_keep_impl(&f.db, vec![a.clone()]).unwrap();

        let keep = f.dir.join("_Keep");
        assert_eq!(fs::read(keep.join("ComfyUI_00001_.png")).unwrap(), b"second");
        assert_eq!(fs::read(keep.join("ComfyUI_00001__1.png")).unwrap(), b"first");

        // Undo of the latest Keep — computed the way both front ends do — restores the latest file.
        undo_move_impl(&f.db, &a, &keep.join("ComfyUI_00001_.png").to_string_lossy()).unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"second");
        assert_eq!(fs::read(keep.join("ComfyUI_00001__1.png")).unwrap(), b"first");
    }

    #[test]
    fn trash_never_overwrites_an_earlier_trashed_file_of_the_same_name() {
        let f = Fixture::new("trash");
        let a = f.write("x.png", b"one");
        delete_to_trash_impl(&f.db, vec![a.clone()]).unwrap();
        f.write("x.png", b"two");
        delete_to_trash_impl(&f.db, vec![a.clone()]).unwrap();

        let trash = f.dir.join("_Trash");
        assert_eq!(fs::read(trash.join("x.png")).unwrap(), b"two");
        assert_eq!(fs::read(trash.join("x_1.png")).unwrap(), b"one");
    }

    #[test]
    fn undo_does_not_overwrite_a_file_that_took_the_name_since() {
        let f = Fixture::new("undo");
        let a = f.write("x.png", b"old");
        delete_to_trash_impl(&f.db, vec![a.clone()]).unwrap();
        f.write("x.png", b"new");

        let restored = restore_moved(&f.db, &a, &f.dir.join("_Trash").join("x.png").to_string_lossy()).unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"new", "the newer file keeps its place");
        assert!(restored.ends_with("x_1.png"), "restored as {}", restored);
        assert_eq!(fs::read(&restored).unwrap(), b"old");
    }

    #[test]
    fn plain_undo_returns_the_original_path() {
        let f = Fixture::new("plain");
        let a = f.write("y.png", b"y");
        move_to_keep_impl(&f.db, vec![a.clone()]).unwrap();
        let restored = restore_moved(&f.db, &a, &f.dir.join("_Keep").join("y.png").to_string_lossy()).unwrap();
        assert_eq!(Path::new(&restored), Path::new(&a));
        assert_eq!(fs::read(&a).unwrap(), b"y");
    }
}
