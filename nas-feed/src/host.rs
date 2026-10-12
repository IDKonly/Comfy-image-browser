//! The NAS server as the mobile server's host: a prompt cache of its own in place of the desktop
//! app's image index, and Keep/Trash/Undo as plain file moves.

use crate::mobile_server::FeedHost;
use rusqlite::{params, Connection};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub struct NasHost {
    inner: Arc<Inner>,
}

struct Inner {
    db: Mutex<Connection>,
    /// Folders a background pass is reading prompts for right now, so a burst of page requests
    /// starts one pass per folder rather than one each.
    indexing: Mutex<HashSet<String>>,
}

/// Folders are stored without a trailing separator, so `/photos/` and `/photos` share rows.
fn folder_key(folder: &str) -> String {
    let t = folder.trim_end_matches('/');
    if t.is_empty() { "/".to_string() } else { t.to_string() }
}

fn mtime_secs(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn is_image(p: &Path) -> bool {
    p.extension()
        .map(|e| matches!(e.to_string_lossy().to_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp"))
        .unwrap_or(false)
}

/// Image files directly in `folder`, with their modification time in seconds.
fn images_on_disk(folder: &str) -> Vec<(String, i64)> {
    let Ok(entries) = fs::read_dir(folder) else { return Vec::new() };
    entries
        .flatten()
        .filter(|e| is_image(&e.path()))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let mtime = e.metadata().as_ref().map(mtime_secs).ok()?;
            Some((name, mtime))
        })
        .collect()
}

impl NasHost {
    pub fn open(db_path: &Path) -> Result<NasHost, String> {
        let conn = Connection::open(db_path).map_err(|e| format!("{}: {}", db_path.display(), e))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS prompts (
                 folder TEXT NOT NULL,
                 name   TEXT NOT NULL,
                 mtime  INTEGER NOT NULL,
                 prompt TEXT,
                 PRIMARY KEY (folder, name)
             );",
        )
        .map_err(|e| e.to_string())?;
        Ok(NasHost {
            inner: Arc::new(Inner { db: Mutex::new(conn), indexing: Mutex::new(HashSet::new()) }),
        })
    }

    /// Wait for the background pass over `folder`, if one is running. Tests only.
    #[cfg(test)]
    fn wait_for_index(&self, folder: &str) {
        while self.inner.indexing.lock().unwrap().contains(&folder_key(folder)) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

impl Inner {
    /// Cached prompts for `folder` as (name -> (mtime, prompt)).
    fn cached(&self, folder: &str) -> HashMap<String, (i64, Option<String>)> {
        let db = self.db.lock().unwrap();
        let Ok(mut stmt) = db.prepare_cached("SELECT name, mtime, prompt FROM prompts WHERE folder = ?1") else {
            return HashMap::new();
        };
        let rows = stmt.query_map(params![folder], |r| {
            Ok((r.get::<_, String>(0)?, (r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?)))
        });
        match rows {
            Ok(rows) => rows.flatten().collect(),
            Err(_) => HashMap::new(),
        }
    }

    /// Read the prompt of every image in `folder` the cache doesn't have at its current mtime,
    /// and drop rows for files that have left. Written in chunks so page requests interleave.
    fn index_folder(&self, folder: &str) {
        let started = std::time::Instant::now();
        let cached = self.cached(folder);
        let on_disk = images_on_disk(folder);
        let present: HashSet<&str> = on_disk.iter().map(|(n, _)| n.as_str()).collect();
        let gone: Vec<&String> = cached.keys().filter(|n| !present.contains(n.as_str())).collect();
        let todo: Vec<&(String, i64)> = on_disk
            .iter()
            .filter(|(n, m)| cached.get(n).map_or(true, |(cm, _)| cm != m))
            .collect();

        if !gone.is_empty() {
            let mut db = self.db.lock().unwrap();
            if let Ok(tx) = db.transaction() {
                for n in &gone {
                    let _ = tx.execute("DELETE FROM prompts WHERE folder = ?1 AND name = ?2", params![folder, n]);
                }
                let _ = tx.commit();
            };
        }

        for chunk in todo.chunks(200) {
            let read: Vec<(&str, i64, Option<String>)> = chunk
                .iter()
                .map(|(name, mtime)| {
                    let prompt = crate::metadata::read_metadata(Path::new(folder).join(name))
                        .ok()
                        .and_then(|m| m.prompt);
                    (name.as_str(), *mtime, prompt)
                })
                .collect();
            let mut db = self.db.lock().unwrap();
            if let Ok(tx) = db.transaction() {
                for (name, mtime, prompt) in read {
                    let _ = tx.execute(
                        "INSERT OR REPLACE INTO prompts (folder, name, mtime, prompt) VALUES (?1, ?2, ?3, ?4)",
                        params![folder, name, mtime, prompt],
                    );
                }
                let _ = tx.commit();
            };
        }
        if !todo.is_empty() || !gone.is_empty() {
            log::info!(
                "Prompt index: {} read, {} dropped in {} ({:.1}s)",
                todo.len(),
                gone.len(),
                folder,
                started.elapsed().as_secs_f32()
            );
        }
    }
}

impl FeedHost for NasHost {
    /// What the cache knows now. Anything missing or stale starts a background pass, and the
    /// listing — cached only briefly while images are unjudged — picks the results up on a
    /// later page request.
    fn folder_prompts(&self, folder: &str) -> HashMap<String, Option<String>> {
        let key = folder_key(folder);
        let cached = self.inner.cached(&key);
        let on_disk = images_on_disk(&key);
        let stale = on_disk.len() != cached.len()
            || on_disk.iter().any(|(n, m)| cached.get(n).map_or(true, |(cm, _)| cm != m));
        if stale && self.inner.indexing.lock().unwrap().insert(key.clone()) {
            let inner = Arc::clone(&self.inner);
            let k = key.clone();
            std::thread::spawn(move || {
                inner.index_folder(&k);
                inner.indexing.lock().unwrap().remove(&k);
            });
        }
        let mtimes: HashMap<&str, i64> = on_disk.iter().map(|(n, m)| (n.as_str(), *m)).collect();
        cached
            .into_iter()
            .filter(|(n, (m, _))| mtimes.get(n.as_str()) == Some(m))
            .map(|(n, (_, prompt))| (Path::new(&key).join(n).to_string_lossy().to_string(), prompt))
            .collect()
    }

    fn keep(&self, path: &str) -> Result<(), String> {
        let p = Path::new(path);
        if !p.exists() {
            return Ok(());
        }
        let dir = p.parent().ok_or("No parent directory")?.join("_Keep");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        move_into_bucket(&dir, p).map(|_| ())
    }

    fn trash(&self, path: &str) -> Result<(), String> {
        let p = Path::new(path);
        if !p.exists() {
            return Ok(());
        }
        let parent = p.parent().ok_or("No parent directory")?;
        let in_trash = parent.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("_trash"));
        if in_trash {
            return fs::remove_file(p).map_err(|e| e.to_string());
        }
        let dir = parent.join("_Trash");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        move_into_bucket(&dir, p).map(|_| ())
    }

    /// A file that has taken the original name since is left alone; the restored one lands
    /// beside it as `name_1.png`.
    fn undo(&self, original: &str, current: &str) -> Result<String, String> {
        let src = Path::new(current);
        if !src.exists() {
            return Err("Source file for undo does not exist".to_string());
        }
        let mut dst = PathBuf::from(original);
        let parent = dst.parent().ok_or("No parent directory")?.to_path_buf();
        fs::create_dir_all(&parent).map_err(|e| e.to_string())?;
        if dst.exists() {
            let name = dst.file_name().ok_or("Invalid filename")?.to_os_string();
            dst = unique_dest(&parent, &name);
        }
        fs::rename(src, &dst).map_err(|e| e.to_string())?;
        Ok(dst.to_string_lossy().to_string())
    }
}

/// A free path in `dir` for `file_name`: the name itself, else `stem_1.ext`, `stem_2.ext`, …
pub fn unique_dest(dir: &Path, file_name: &std::ffi::OsStr) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let name = Path::new(file_name);
    let stem = name.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let ext = name.extension().map(|e| e.to_string_lossy().to_string());
    (1..)
        .map(|i| match &ext {
            Some(e) => dir.join(format!("{}_{}.{}", stem, i, e)),
            None => dir.join(format!("{}_{}", stem, i)),
        })
        .find(|c| !c.exists())
        .expect("an unused name exists")
}

/// Move `src` into the `_Keep`/`_Trash` folder `dir` under its own name. `rename` replaces an
/// existing file, and a generator that restarts its counter reuses names, so whatever holds the
/// name is moved aside first: the newest arrival takes the plain name, which is the path the
/// page's Undo derives (`<folder>/<bucket>/<file name>`). Same rule as the desktop app.
fn move_into_bucket(dir: &Path, src: &Path) -> Result<PathBuf, String> {
    let name = src.file_name().ok_or("Invalid filename")?;
    let dest = dir.join(name);
    if dest.exists() {
        fs::rename(&dest, unique_dest(dir, name)).map_err(|e| e.to_string())?;
    }
    fs::rename(src, &dest).map_err(|e| e.to_string())?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(p: &Path) {
        image::RgbImage::new(2, 2).save(p).unwrap();
    }

    #[test]
    fn keep_and_trash_never_overwrite_and_undo_restores() {
        let tmp = tempfile::tempdir().unwrap();
        let host = NasHost::open(&tmp.path().join("p.db")).unwrap();
        let dir = tmp.path().join("out");
        fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.png");

        png(&a);
        host.keep(a.to_str().unwrap()).unwrap();
        png(&a); // the generator reuses the name
        host.keep(a.to_str().unwrap()).unwrap();
        assert!(dir.join("_Keep/a.png").exists() && dir.join("_Keep/a_1.png").exists());

        // Undo of the second keep while a third a.png holds the name: lands beside it.
        png(&a);
        host.undo(a.to_str().unwrap(), dir.join("_Keep/a.png").to_str().unwrap()).unwrap();
        assert!(a.exists() && dir.join("a_1.png").exists());

        host.trash(a.to_str().unwrap()).unwrap();
        assert!(!a.exists() && dir.join("_Trash/a.png").exists());
        host.trash(dir.join("_Trash/a.png").to_str().unwrap()).unwrap();
        assert!(!dir.join("_Trash/a.png").exists(), "trashing inside _Trash deletes");
        assert!(host.trash(a.to_str().unwrap()).is_ok(), "a file that is already gone is fine");
    }

    #[test]
    fn prompts_are_indexed_in_the_background_and_follow_the_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let host = NasHost::open(&tmp.path().join("p.db")).unwrap();
        let dir = tmp.path().join("out");
        fs::create_dir_all(&dir).unwrap();
        png(&dir.join("a.png"));
        png(&dir.join("b.png"));
        let folder = dir.to_str().unwrap();

        // First ask: nothing cached yet, a pass starts.
        let first = host.folder_prompts(folder);
        assert!(first.len() <= 2);
        host.wait_for_index(folder);
        let known = host.folder_prompts(folder);
        assert_eq!(known.len(), 2, "both images known after the pass (with no prompt)");
        assert!(known.values().all(|p| p.is_none()));

        fs::remove_file(dir.join("b.png")).unwrap();
        let after = host.folder_prompts(folder);
        assert_eq!(after.len(), 1, "a removed file is no longer reported");
        host.wait_for_index(folder);
        assert_eq!(host.inner.cached(&folder_key(folder)).len(), 1, "and its row is dropped");
    }
}
