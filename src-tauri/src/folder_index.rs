//! Indexing a folder into the library database without opening it.
use std::path::Path;
use std::time::UNIX_EPOCH;

use rayon::prelude::*;
use tauri::Manager;
use walkdir::WalkDir;

use crate::db::DbState;
use crate::metadata::read_metadata;
use crate::scanner::ImageInfo;

/// Index the images under `path` (and below it when `recursive`) that the database doesn't
/// have yet, or has an older copy of. Answers how many were read, once the folder is done.
///
/// Settings used `scan_directory` for this, which also opens the folder: it moved the folder
/// watcher off the library's folder (new renders stopped showing up) and cancelled the open
/// folder's indexing; folders indexed together cancelled each other, all but the last stopping
/// early after "finished" had already been reported. This leaves both alone.
#[tauri::command]
pub async fn index_folder(app: tauri::AppHandle, path: String, recursive: Option<bool>) -> Result<usize, String> {
    tokio::task::spawn_blocking(move || {
        index_folder_impl(&app.state::<DbState>(), Path::new(&path), recursive.unwrap_or(true))
    })
    .await
    .map_err(|e| e.to_string())?
}

pub fn index_folder_impl(db_state: &DbState, root: &Path, recursive: bool) -> Result<usize, String> {
    if !root.is_dir() {
        return Err(format!("Not a folder: {}", root.display()));
    }
    let root_str = root.to_string_lossy().replace('\\', "/");
    let known = {
        let state = db_state.0.lock().unwrap();
        let db = state.as_ref().ok_or("The library database is not open")?;
        db.get_folder_stats(&root_str, recursive).unwrap_or_default()
    };
    let extensions = ["png", "jpg", "jpeg", "webp"];
    let todo: Vec<ImageInfo> = WalkDir::new(root)
        .max_depth(if recursive { 99 } else { 1 })
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter_map(|entry| {
            let ext = entry.path().extension()?.to_str()?.to_lowercase();
            if !extensions.contains(&ext.as_str()) {
                return None;
            }
            let meta = entry.metadata().ok()?;
            let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
            let path = entry.path().to_string_lossy().replace('\\', "/");
            if known.get(&path) == Some(&(mtime, meta.len())) {
                return None;
            }
            Some(ImageInfo { path, name: entry.file_name().to_string_lossy().to_string(), mtime, size: meta.len() })
        })
        .collect();
    // Same chunking as the open folder's indexer: files are read in parallel, and the database
    // lock is taken once per chunk so the app's own work isn't held up for the whole folder.
    for chunk in todo.chunks(24) {
        let read: Vec<_> = chunk.par_iter().map(|img| (img, read_metadata(&img.path).unwrap_or_default())).collect();
        let mut state = db_state.0.lock().unwrap();
        if let Some(db) = state.as_mut() {
            db.insert_images_batch(read).map_err(|e| e.to_string())?;
        }
    }
    Ok(todo.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::DB;
    use std::fs;
    use std::sync::Mutex;

    #[test]
    fn indexes_what_is_new_and_only_that() {
        let root = std::env::temp_dir().join(format!("cv_folder_index_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("out");
        fs::create_dir_all(dir.join("sub")).unwrap();
        let db = DbState(Mutex::new(Some(DB::open(&root.join("t.db")).unwrap())));
        fs::write(dir.join("a.png"), b"not really a png").unwrap();
        fs::write(dir.join("sub").join("b.webp"), b"nor a webp").unwrap();
        fs::write(dir.join("notes.txt"), b"skipped").unwrap();

        assert_eq!(index_folder_impl(&db, &dir, false).unwrap(), 1);
        assert_eq!(index_folder_impl(&db, &dir, true).unwrap(), 1, "only the subfolder's image is new");
        assert_eq!(index_folder_impl(&db, &dir, true).unwrap(), 0, "nothing changed since");
        assert!(index_folder_impl(&db, &dir.join("missing"), true).is_err());

        db.0.lock().unwrap().take();
        let _ = fs::remove_dir_all(&root);
    }
}
