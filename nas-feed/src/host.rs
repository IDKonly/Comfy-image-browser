//! The NAS server as the mobile server's host: a prompt cache of its own in place of the desktop
//! app's image index, and Keep/Trash/Undo as plain file moves.

use mobile_core::FeedHost;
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

/// Normalize folders consistently (`/` and `C:/` preserved, trailing `/` trimmed on children).
fn folder_key(folder: &str) -> String {
    comfy_core::normalize_folder_scope(folder)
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
        .map(|e| {
            matches!(
                e.to_string_lossy().to_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp"
            )
        })
        .unwrap_or(false)
}

/// Image files directly in `folder`, with their modification time in seconds.
fn images_on_disk(folder: &str) -> Vec<(String, i64)> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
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
        let conn =
            Connection::open(db_path).map_err(|e| format!("{}: {}", db_path.display(), e))?;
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
            inner: Arc::new(Inner {
                db: Mutex::new(conn),
                indexing: Mutex::new(HashSet::new()),
            }),
        })
    }

    #[cfg(test)]
    fn wait_for_index(&self, folder: &str) {
        let key = folder_key(folder);
        while self.inner.indexing.lock().unwrap().contains(&key) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

impl Inner {
    fn cached(&self, folder: &str) -> HashMap<String, (i64, Option<String>)> {
        let db = self.db.lock().unwrap();
        let Ok(mut stmt) =
            db.prepare_cached("SELECT name, mtime, prompt FROM prompts WHERE folder = ?1")
        else {
            return HashMap::new();
        };
        let rows = stmt.query_map(params![folder], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?),
            ))
        });
        match rows {
            Ok(rows) => rows.flatten().collect(),
            Err(_) => HashMap::new(),
        }
    }

    fn index_folder(&self, folder: &str) {
        let started = std::time::Instant::now();
        let cached = self.cached(folder);
        let on_disk = images_on_disk(folder);
        let present: HashSet<&str> = on_disk.iter().map(|(n, _)| n.as_str()).collect();
        let gone: Vec<&String> = cached
            .keys()
            .filter(|n| !present.contains(n.as_str()))
            .collect();
        let todo: Vec<&(String, i64)> = on_disk
            .iter()
            .filter(|(n, m)| cached.get(n).map_or(true, |(cm, _)| cm != m))
            .collect();

        if !gone.is_empty() {
            let mut db = self.db.lock().unwrap();
            if let Ok(tx) = db.transaction() {
                for n in &gone {
                    let _ = tx.execute(
                        "DELETE FROM prompts WHERE folder = ?1 AND name = ?2",
                        params![folder, n],
                    );
                }
                let _ = tx.commit();
            };
        }

        for chunk in todo.chunks(200) {
            let mut verified_ok: Vec<(&str, i64, Option<String>)> = Vec::new();
            let mut failed: Vec<&str> = Vec::new();
            for (name, mtime) in chunk {
                let path = Path::new(folder).join(name);
                match comfy_core::metadata::read_metadata_verified(&path) {
                    Ok(m) => verified_ok.push((name.as_str(), *mtime, m.prompt)),
                    Err(_) => {
                        if cached.contains_key(name) {
                            failed.push(name.as_str());
                        }
                    }
                }
            }
            if verified_ok.is_empty() && failed.is_empty() {
                continue;
            }
            let mut db = self.db.lock().unwrap();
            if let Ok(tx) = db.transaction() {
                for (name, mtime, prompt) in verified_ok {
                    let _ = tx.execute(
                        "INSERT OR REPLACE INTO prompts (folder, name, mtime, prompt) VALUES (?1, ?2, ?3, ?4)",
                        params![folder, name, mtime, prompt],
                    );
                }
                for name in failed {
                    let _ = tx.execute(
                        "DELETE FROM prompts WHERE folder = ?1 AND name = ?2",
                        params![folder, name],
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
    fn folder_prompts(&self, folder: &str) -> HashMap<String, Option<String>> {
        let key = folder_key(folder);
        let cached = self.inner.cached(&key);
        let on_disk = images_on_disk(&key);
        let stale = on_disk.len() != cached.len()
            || on_disk
                .iter()
                .any(|(n, m)| cached.get(n).map_or(true, |(cm, _)| cm != m));
        if stale && self.inner.indexing.lock().unwrap().insert(key.clone()) {
            let inner = Arc::clone(&self.inner);
            let k = key.clone();
            std::thread::spawn(move || {
                inner.index_folder(&k);
                inner.indexing.lock().unwrap().remove(&k);
            });
        }
        let mtimes: HashMap<&str, i64> =
            on_disk.iter().map(|(n, m)| (n.as_str(), *m)).collect();
        cached
            .into_iter()
            .filter(|(n, (m, _))| mtimes.get(n.as_str()) == Some(m))
            .map(|(n, (_, prompt))| {
                let p = Path::new(&key).join(n);
                (comfy_core::normalize_path(&p.to_string_lossy()), prompt)
            })
            .collect()
    }

    fn keep(&self, path: &str) -> Result<Option<String>, String> {
        let p = Path::new(path);
        if !p.exists() {
            return Ok(None);
        }
        let dir = p.parent().ok_or("No parent directory")?.join("_Keep");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let dest = move_into_bucket(&dir, p)?;
        Ok(Some(comfy_core::normalize_path(&dest.to_string_lossy())))
    }

    fn trash(&self, path: &str) -> Result<Option<String>, String> {
        let p = Path::new(path);
        if !p.exists() {
            return Ok(None);
        }
        let parent = p.parent().ok_or("No parent directory")?;
        let in_trash = parent
            .file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("_trash"));
        if in_trash {
            fs::remove_file(p).map_err(|e| e.to_string())?;
            return Ok(None);
        }
        let dir = parent.join("_Trash");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let dest = move_into_bucket(&dir, p)?;
        Ok(Some(comfy_core::normalize_path(&dest.to_string_lossy())))
    }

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
        Ok(comfy_core::normalize_path(&dst.to_string_lossy()))
    }

    fn read_metadata(&self, path: &Path) -> Result<comfy_core::types::ImageMetadata, String> {
        comfy_core::metadata::read_metadata_verified(path)
    }

    fn thumbnail_file(&self, path: &str, size: u32) -> Result<PathBuf, String> {
        comfy_core::thumbnails::thumbnail_file(path, size)
    }
}

/// A free path in `dir` for `file_name`: the name itself, else `stem_1.ext`, `stem_2.ext`, …
pub fn unique_dest(dir: &Path, file_name: &std::ffi::OsStr) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let name = Path::new(file_name);
    let stem = name
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let ext = name.extension().map(|e| e.to_string_lossy().to_string());
    (1..)
        .map(|i| match &ext {
            Some(e) => dir.join(format!("{}_{}.{}", stem, i, e)),
            None => dir.join(format!("{}_{}", stem, i)),
        })
        .find(|c| !c.exists())
        .expect("an unused name exists")
}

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
        assert!(host.keep(a.to_str().unwrap()).unwrap().is_some());
        png(&a);
        assert!(host.keep(a.to_str().unwrap()).unwrap().is_some());
        assert!(dir.join("_Keep/a.png").exists() && dir.join("_Keep/a_1.png").exists());

        png(&a);
        let landed = host
            .undo(a.to_str().unwrap(), dir.join("_Keep/a.png").to_str().unwrap())
            .unwrap();
        assert!(landed.ends_with("a_1.png"));
        assert!(a.exists() && dir.join("a_1.png").exists());

        assert!(host.trash(a.to_str().unwrap()).unwrap().is_some());
        assert!(!a.exists() && dir.join("_Trash/a.png").exists());
        assert_eq!(
            host.trash(dir.join("_Trash/a.png").to_str().unwrap()).unwrap(),
            None,
            "trashing inside _Trash deletes permanently"
        );
        assert!(!dir.join("_Trash/a.png").exists());
        assert_eq!(
            host.trash(a.to_str().unwrap()).unwrap(),
            None,
            "a file that is already gone returns Ok(None)"
        );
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

        let first = host.folder_prompts(folder);
        assert!(first.len() <= 2);
        host.wait_for_index(folder);
        let known = host.folder_prompts(folder);
        assert_eq!(known.len(), 2);
        assert!(known.values().all(|p| p.is_none()));

        fs::remove_file(dir.join("b.png")).unwrap();
        let after = host.folder_prompts(folder);
        assert_eq!(after.len(), 1);
        host.wait_for_index(folder);
        assert_eq!(host.inner.cached(&folder_key(folder)).len(), 1);
    }

    #[test]
    fn corrupt_png_returns_err_and_is_not_cached_as_sfw() {
        let tmp = tempfile::tempdir().unwrap();
        let host = NasHost::open(&tmp.path().join("p.db")).unwrap();
        let dir = tmp.path().join("out");
        fs::create_dir_all(&dir).unwrap();

        let good_path = dir.join("good.png");
        png(&good_path);

        // Corrupt PNG: valid PNG signature + IHDR + tEXt with corrupted CRC + IDAT + IEND
        let bad_path = dir.join("corrupt.png");
        let mut raw = fs::read(&good_path).unwrap();
        // Flip the last byte of the first chunk's CRC (right after PNG sig 8 + IHDR len 4 + type 4 + 13 data = 29, CRC at 29..33)
        raw[32] ^= 0xFF;
        fs::write(&bad_path, &raw).unwrap();

        assert!(host.read_metadata(&good_path).is_ok());
        assert!(host.read_metadata(&bad_path).is_err());

        let folder = dir.to_str().unwrap();
        let _ = host.folder_prompts(folder);
        host.wait_for_index(folder);

        let cached = host.inner.cached(&folder_key(folder));
        assert!(cached.contains_key("good.png"));
        assert!(
            !cached.contains_key("corrupt.png"),
            "corrupt PNG must not be cached with prompt = NULL"
        );

        let prompts = host.folder_prompts(folder);
        host.wait_for_index(folder);
        let bad_norm = comfy_core::normalize_path(&bad_path.to_string_lossy());
        assert!(
            !prompts.contains_key(&bad_norm),
            "corrupt PNG must not appear in folder_prompts as Some(None)"
        );
    }
}
