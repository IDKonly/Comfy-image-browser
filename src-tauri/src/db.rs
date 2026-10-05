use rusqlite::{params, Connection, Result};
use std::path::Path;
use std::collections::HashMap;
use crate::metadata::ImageMetadata;
use crate::scanner::{ImageInfo, SortMethod};
use serde::{Serialize, Deserialize};
use std::sync::Mutex;

pub struct DbState(pub Mutex<Option<DB>>);

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ImageInfoWithTags {
    pub path: String,
    pub name: String,
    pub mtime: u64,
    pub size: u64,
    pub prompt: Option<String>,
    pub negative_prompt: Option<String>,
}

#[tauri::command]
pub fn get_db_status(db_state: tauri::State<'_, DbState>, folder: String) -> Result<serde_json::Value, String> {
    let state = db_state.0.lock().unwrap();
    let db = state.as_ref().ok_or("Database not initialized")?;
    
    let normalized_folder = folder.replace("\\", "/").trim_end_matches('/').to_string();

    let total_count: i64 = db.conn.query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0)).unwrap_or(0);
    
    let folder_count: i64 = db.conn.query_row(
        &format!("SELECT COUNT(*) FROM images WHERE {}", folder_scope(true, 1)),
        [normalized_folder.clone()], 
        |r| r.get(0)
    ).unwrap_or(0);
    
    let mut stmt = db.conn.prepare(&format!("SELECT path FROM images WHERE {} LIMIT 3", folder_scope(true, 1))).map_err(|e| e.to_string())?;
    let samples_iter = stmt.query_map([normalized_folder], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?;
    
    let mut samples = Vec::new();
    for s in samples_iter {
        if let Ok(path) = s { samples.push(path); }
    }

    Ok(serde_json::json!({
        "total_images": total_count,
        "folder_images": folder_count,
        "samples": samples
    }))
}

#[tauri::command]
pub fn clear_database(db_state: tauri::State<'_, DbState>) -> Result<(), String> {
    let state = db_state.0.lock().unwrap();
    let db = state.as_ref().ok_or("Database not initialized")?;
    
    db.conn.execute("DELETE FROM images", []).map_err(|e| e.to_string())?;
    db.conn.execute("DELETE FROM tag_counts", []).map_err(|e| e.to_string())?;
    db.conn.execute("VACUUM", []).map_err(|e| e.to_string())?; 
    Ok(())
}

#[tauri::command]
pub fn get_all_prompts(db_state: tauri::State<'_, DbState>, folder: String, recursive: bool) -> Result<Vec<String>, String> {
    let state = db_state.0.lock().unwrap();
    let db = state.as_ref().ok_or("Database not initialized")?;

    let clean_folder = folder.replace("\\", "/").trim_end_matches('/').to_string();
    db.get_all_prompts(&clean_folder, recursive).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn get_prompts_by_paths(db_state: tauri::State<'_, DbState>, paths: Vec<String>) -> Result<Vec<String>, String> {
    if paths.is_empty() { return Ok(Vec::new()); }
    let state = db_state.0.lock().unwrap();
    let db = state.as_ref().ok_or("Database not initialized")?;
    
    let clean_paths: Vec<String> = paths.into_iter().map(|p| p.replace("\\", "/")).collect();
    let mut results = Vec::new();
    
    for chunk in clean_paths.chunks(500) {
        let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!("SELECT prompt FROM images WHERE path IN ({}) COLLATE NOCASE AND prompt IS NOT NULL", placeholders);
        let mut stmt = db.conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt.query_map(rusqlite::params_from_iter(chunk), |row| row.get::<_, String>(0)).map_err(|e| e.to_string())?;
        for p in rows {
            if let Ok(prompt) = p { results.push(prompt); }
        }
    }
    Ok(results)
}

/// Which batch each path belongs to, in the order given: a number per distinct prompt (a hash of
/// the trimmed text), 0 where there is no prompt or no index row yet.
///
/// Batch mode groups neighbouring images that share a prompt, and only needs to know which are
/// equal — yet it used to fetch every prompt in full, for the whole folder, on every change to the
/// listing: about 18MB for 30k images, each time a new one arrived. Numbers are a few bytes each,
/// and the page asks only for paths it has no number for.
#[tauri::command]
pub fn get_batch_keys(db_state: tauri::State<'_, DbState>, paths: Vec<String>) -> Result<Vec<u32>, String> {
    if paths.is_empty() { return Ok(Vec::new()); }
    let state = db_state.0.lock().unwrap();
    let db = state.as_ref().ok_or("Database not initialized")?;
    let prompts = db.get_prompts_map(&paths).map_err(|e| e.to_string())?;
    Ok(paths.iter().map(|p| {
        let key = p.replace('\\', "/").to_lowercase();
        prompts.get(&key).and_then(|v| v.as_deref()).map_or(0, prompt_key)
    }).collect())
}

/// Batch key of one prompt: FNV-1a of the trimmed text, never 0 (0 means "no prompt").
pub fn prompt_key(prompt: &str) -> u32 {
    let t = prompt.trim();
    if t.is_empty() { return 0; }
    let mut h: u32 = 0x811c9dc5;
    for b in t.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    h.max(1)
}

#[tauri::command]
pub fn get_prompts_map_by_paths(db_state: tauri::State<'_, DbState>, paths: Vec<String>) -> Result<std::collections::HashMap<String, Option<String>>, String> {
    if paths.is_empty() { return Ok(std::collections::HashMap::new()); }
    let state = db_state.0.lock().unwrap();
    let db = state.as_ref().ok_or("Database not initialized")?;

    let clean_paths: Vec<String> = paths.into_iter().map(|p| p.replace("\\", "/")).collect();
    let mut results = std::collections::HashMap::new();

    for chunk in clean_paths.chunks(500) {
        let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!("SELECT path, prompt FROM images WHERE path IN ({}) COLLATE NOCASE", placeholders);
        let mut stmt = db.conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt.query_map(rusqlite::params_from_iter(chunk), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        }).map_err(|e| e.to_string())?;

        for row in rows {
            if let Ok((path, prompt)) = row {
                results.insert(path, prompt);
            }
        }
    }
    Ok(results)
}

#[tauri::command]
pub fn get_folder_prompts_map(db_state: tauri::State<'_, DbState>, folder: String) -> Result<std::collections::HashMap<String, Option<String>>, String> {
    let state = db_state.0.lock().unwrap();
    let db = state.as_ref().ok_or("Database not initialized")?;
    db.get_folder_prompts(&folder).map_err(|e| e.to_string())
}

/// SQL for "this folder, and everything beneath it", written so SQLite can serve it from
/// `idx_folder_nocase`.
///
/// The obvious spelling — `folder = ?1 OR folder LIKE ?1 || '/%'` — cannot use an index,
/// because the LIKE pattern is only known at run time. Every descendant sorts between `P/`
/// and `P0` ('0' is the byte after '/'), so expressing them as a range gives the planner
/// something to seek on: a MULTI-INDEX OR over two index lookups instead of a full scan.
/// Over 63k rows that is 216ms versus 26ms, on a query the folder watcher runs every time
/// a new image lands.
fn folder_scope(recursive: bool, idx: usize) -> String {
    if recursive {
        format!(
            "(folder = ?{i} COLLATE NOCASE OR (folder > ?{i} || '/' COLLATE NOCASE AND folder < ?{i} || '0' COLLATE NOCASE))",
            i = idx
        )
    } else {
        format!("folder = ?{} COLLATE NOCASE", idx)
    }
}

/// The same range trick against `path`, for "this file or anything under this directory".
fn path_scope(idx: usize) -> String {
    format!(
        "(path = ?{i} COLLATE NOCASE OR (path > ?{i} || '/' COLLATE NOCASE AND path < ?{i} || '0' COLLATE NOCASE))",
        i = idx
    )
}

#[cfg(test)]
mod enhanced_prompt_tests {
    use super::*;
    use tempfile::tempdir;

    fn db_with(rows: &[(&str, Option<&str>)]) -> DB {
        let dir = tempdir().unwrap();
        let db = DB::open(&dir.path().join("t.db")).unwrap();
        for (path, enhanced) in rows {
            db.conn.execute(
                "INSERT INTO images (path, prompt, enhanced_prompt) VALUES (?1, 'plain', ?2)",
                params![path, enhanced],
            ).unwrap();
        }
        // The tempdir must outlive the connection, so leak it for the test's lifetime.
        std::mem::forget(dir);
        db
    }

    /// Only paths that actually carry enhancer output come back — that absence is what
    /// lets the Workshop's enhanced mode select a subset instead of falling back.
    #[test]
    fn returns_only_paths_with_enhancer_output() {
        let db = db_with(&[
            ("C:/a.png", Some("1girl, \nsmile")),
            ("C:/b.png", None),
            ("C:/c.png", Some("")),
        ]);
        let got = db.get_enhanced_prompts_by_paths(&[
            "C:/a.png".to_string(), "C:/b.png".to_string(), "C:/c.png".to_string(),
        ]).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got.get("C:/a.png").map(String::as_str), Some("1girl, \nsmile"));
    }

    #[test]
    fn empty_input_is_not_a_query() {
        let db = db_with(&[]);
        assert!(db.get_enhanced_prompts_by_paths(&[]).unwrap().is_empty());
    }
}

#[cfg(test)]
mod scope_tests {
    use super::*;

    /// A throwaway database with folders chosen to catch the range trick over-reaching:
    /// siblings whose names extend the prefix with a byte just below `/`.
    fn fixture() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute("CREATE TABLE images (path TEXT PRIMARY KEY, folder TEXT)", []).unwrap();
        for folder in [
            "C:/out/day",            // the folder itself
            "C:/out/day/sub",        // a descendant
            "C:/out/day/sub/deep",   // a deeper descendant
            "C:/out/day-old",        // sibling: '-' sorts below '/'
            "C:/out/day.bak",        // sibling: '.' sorts just below '/'
            "C:/out/day 2",          // sibling: ' ' sorts below '/'
            "C:/out/day0",           // sibling: '0' is the byte the range stops at
            "C:/out/DAY/upper",      // descendant differing only in case
            "C:/out/other",
        ] {
            conn.execute("INSERT INTO images (path, folder) VALUES (?1 || '/x.png', ?1)", [folder]).unwrap();
        }
        conn
    }

    fn matched(conn: &Connection, sql_fragment: &str, folder: &str) -> Vec<String> {
        let sql = format!("SELECT folder FROM images WHERE {} ORDER BY folder", sql_fragment);
        let mut stmt = conn.prepare(&sql).unwrap();
        let mut out: Vec<String> = stmt.query_map([folder], |r| r.get(0)).unwrap().filter_map(|r| r.ok()).collect();
        out.sort();
        out
    }

    #[test]
    fn recursive_scope_matches_the_folder_and_its_descendants_only() {
        let conn = fixture();
        let got = matched(&conn, &folder_scope(true, 1), "C:/out/day");
        assert_eq!(got, vec![
            "C:/out/DAY/upper".to_string(),  // case-insensitive, like the old predicate
            "C:/out/day".to_string(),
            "C:/out/day/sub".to_string(),
            "C:/out/day/sub/deep".to_string(),
        ], "siblings sharing the prefix must not be swept in");
    }

    #[test]
    fn recursive_scope_agrees_with_the_like_spelling_it_replaced() {
        let conn = fixture();
        let old = "(folder = ?1 COLLATE NOCASE OR folder LIKE ?1 || '/%' COLLATE NOCASE)";
        for folder in ["C:/out/day", "C:/out", "C:/out/day0", "C:/out/missing"] {
            assert_eq!(
                matched(&conn, &folder_scope(true, 1), folder),
                matched(&conn, old, folder),
                "disagreement for {folder}"
            );
        }
    }

    #[test]
    fn flat_scope_takes_the_folder_alone() {
        let conn = fixture();
        assert_eq!(matched(&conn, &folder_scope(false, 1), "C:/out/day"), vec!["C:/out/day".to_string()]);
    }

    #[test]
    fn path_scope_agrees_with_the_like_spelling_it_replaced() {
        let conn = fixture();
        let sql = |frag: &str| {
            let mut stmt = conn.prepare(&format!("SELECT path FROM images WHERE {} ORDER BY path", frag)).unwrap();
            let mut out: Vec<String> = stmt.query_map(["C:/out/day"], |r| r.get(0)).unwrap().filter_map(|r| r.ok()).collect();
            out.sort();
            out
        };
        assert_eq!(sql(&path_scope(1)), sql("(path LIKE ?1 || '/%' COLLATE NOCASE OR path = ?1 COLLATE NOCASE)"));
    }
}

pub struct DB {
    pub conn: Connection,
}

impl DB {
    pub fn open(db_path: &Path) -> Result<Self> {
        let conn = Connection::open(db_path)?;
        
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        
        conn.execute(
            "CREATE TABLE IF NOT EXISTS images (
                path TEXT PRIMARY KEY,
                name TEXT,
                folder TEXT,
                mtime INTEGER,
                size INTEGER,
                prompt TEXT,
                negative_prompt TEXT,
                steps INTEGER,
                sampler TEXT,
                cfg REAL,
                seed INTEGER,
                model TEXT,
                raw TEXT
            )",
            [],
        )?;

        // Added after the table shipped; errors when the column is already present.
        let _ = conn.execute("ALTER TABLE images ADD COLUMN enhanced_prompt TEXT", []);

        conn.execute("CREATE INDEX IF NOT EXISTS idx_folder ON images (folder)", [])?;
        conn.execute("CREATE INDEX IF NOT EXISTS idx_mtime ON images (mtime)", [])?;

        // Every lookup in this file compares paths and folders case-insensitively, and an
        // index is only usable when its collation matches the comparison's. Without these the
        // implicit BINARY indexes above are ignored and each `WHERE path = ?1 COLLATE NOCASE`
        // becomes a full table scan — 191ms per image navigation over a 63k-row table, versus
        // 7µs once the index applies.
        conn.execute("CREATE INDEX IF NOT EXISTS idx_path_nocase ON images (path COLLATE NOCASE)", [])?;
        conn.execute("CREATE INDEX IF NOT EXISTS idx_folder_nocase ON images (folder COLLATE NOCASE)", [])?;

        conn.execute(
            "CREATE TABLE IF NOT EXISTS tag_counts (
                tag TEXT PRIMARY KEY,
                count INTEGER NOT NULL DEFAULT 0
            )",
            [],
        )?;

        let db = DB { conn };
        // Rebuild tag_counts if the table is empty (first launch / schema migration)
        {
            let existing: i64 = db.conn
                .query_row("SELECT COUNT(*) FROM tag_counts", [], |r| r.get(0))
                .unwrap_or(0);
            if existing == 0 {
                let _ = db.rebuild_tag_counts();
            }
        }
        Ok(db)
    }

    // ---- tag_counts helpers ----

    /// Full rebuild of tag_counts from all prompts. O(N) but only on first launch or clear.
    pub fn rebuild_tag_counts(&self) -> Result<()> {
        let mut stmt = self.conn.prepare("SELECT prompt FROM images WHERE prompt IS NOT NULL")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;

        let mut counts: HashMap<String, i64> = HashMap::new();
        for prompt_res in rows {
            if let Ok(p) = prompt_res {
                for tag in p.split(',') {
                    let cleaned = crate::wildcard::utils::remove_unbalanced_braces(tag);
                    let trimmed = cleaned.trim().to_lowercase();
                    if !trimmed.is_empty() {
                        *counts.entry(trimmed).or_insert(0) += 1;
                    }
                }
            }
        }

        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM tag_counts", [])?;
        let mut ins = tx.prepare(
            "INSERT OR REPLACE INTO tag_counts (tag, count) VALUES (?1, ?2)"
        )?;
        for (tag, count) in &counts {
            ins.execute(params![tag, count])?;
        }
        drop(ins);
        tx.commit()?;
        Ok(())
    }

    /// Increment counts for each tag parsed from the given prompts (+1 per occurrence).
    fn increment_tag_counts(&self, prompts: &[Option<String>]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let mut stmt = tx.prepare(
            "INSERT INTO tag_counts (tag, count) VALUES (?1, 1)
             ON CONFLICT(tag) DO UPDATE SET count = count + 1"
        )?;
        for prompt_opt in prompts {
            if let Some(p) = prompt_opt {
                for tag in p.split(',') {
                    let cleaned = crate::wildcard::utils::remove_unbalanced_braces(tag);
                    let trimmed = cleaned.trim().to_lowercase();
                    if !trimmed.is_empty() {
                        stmt.execute(params![trimmed])?;
                    }
                }
            }
        }
        drop(stmt);
        tx.commit()?;
        Ok(())
    }

    /// Decrement counts for each tag parsed from the given prompts; remove rows that reach 0.
    fn decrement_tag_counts(&self, prompts: &[Option<String>]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let mut dec = tx.prepare(
            "UPDATE tag_counts SET count = count - 1 WHERE tag = ?1"
        )?;
        let mut del = tx.prepare(
            "DELETE FROM tag_counts WHERE tag = ?1 AND count <= 0"
        )?;
        for prompt_opt in prompts {
            if let Some(p) = prompt_opt {
                for tag in p.split(',') {
                    let cleaned = crate::wildcard::utils::remove_unbalanced_braces(tag);
                    let trimmed = cleaned.trim().to_lowercase();
                    if !trimmed.is_empty() {
                        dec.execute(params![trimmed])?;
                        del.execute(params![trimmed])?;
                    }
                }
            }
        }
        drop(dec);
        drop(del);
        tx.commit()?;
        Ok(())
    }

    /// Read all tag counts as a HashMap (used by similarity search).
    pub fn get_tag_counts(&self) -> Result<HashMap<String, u32>> {
        let mut stmt = self.conn.prepare("SELECT tag, count FROM tag_counts")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut map = HashMap::new();
        for row in rows {
            if let Ok((tag, count)) = row {
                map.insert(tag, count.max(0) as u32);
            }
        }
        Ok(map)
    }

    // ---- image CRUD ----

    pub fn insert_images_batch(&mut self, data: Vec<(&ImageInfo, ImageMetadata)>) -> Result<()> {
        let tx = self.conn.transaction()?;
        let mut new_prompts: Vec<Option<String>> = Vec::with_capacity(data.len());
        {
            let mut stmt = tx.prepare(
                "INSERT OR REPLACE INTO images 
                (path, name, folder, mtime, size, prompt, negative_prompt, steps, sampler, cfg, seed, model, raw, enhanced_prompt) 
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"
            )?;

            for (info, meta) in &data {
                let normalized_path = info.path.replace("\\", "/");
                let folder = Path::new(&normalized_path).parent()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();

                stmt.execute(params![
                    normalized_path,
                    info.name,
                    folder,
                    info.mtime as i64,
                    info.size as i64,
                    meta.prompt,
                    meta.negative_prompt,
                    meta.steps,
                    meta.sampler,
                    meta.cfg,
                    meta.seed.map(|s| s as i64),
                    meta.model,
                    meta.raw,
                    meta.enhanced_prompt,
                ])?;
                new_prompts.push(meta.prompt.clone());
            }
        }
        tx.commit()?;
        // Incrementally update tag_counts after the main transaction succeeds.
        let _ = self.increment_tag_counts(&new_prompts);
        Ok(())
    }

    #[allow(dead_code)]
    pub fn insert_image(&self, info: &ImageInfo, meta: &ImageMetadata) -> Result<()> {
        let normalized_path = info.path.replace("\\", "/");
        let folder = Path::new(&normalized_path).parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();

        self.conn.execute(
            "INSERT OR REPLACE INTO images 
            (path, name, folder, mtime, size, prompt, negative_prompt, steps, sampler, cfg, seed, model, raw, enhanced_prompt) 
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                normalized_path,
                info.name,
                folder,
                info.mtime as i64,
                info.size as i64,
                meta.prompt,
                meta.negative_prompt,
                meta.steps,
                meta.sampler,
                meta.cfg,
                meta.seed.map(|s| s as i64),
                meta.model,
                meta.raw,
                meta.enhanced_prompt,
            ],
        )?;
        Ok(())
    }

    pub fn delete_image(&self, path: &str) -> Result<()> {
        // Fetch prompt before deletion so we can decrement tag_counts.
        let prompt: Option<String> = self.conn
            .query_row("SELECT prompt FROM images WHERE path = ?1", params![path], |r| r.get(0))
            .ok()
            .flatten();
        self.conn.execute("DELETE FROM images WHERE path = ?1", params![path])?;
        let _ = self.decrement_tag_counts(&[prompt]);
        Ok(())
    }

    pub fn delete_images(&self, paths: &[String]) -> Result<()> {
        if paths.is_empty() { return Ok(()); }
        // Fetch all prompts first, then bulk delete, then bulk decrement.
        let mut prompts: Vec<Option<String>> = Vec::with_capacity(paths.len());
        {
            let mut sel = self.conn.prepare("SELECT prompt FROM images WHERE path = ?1")?;
            for path in paths {
                let p: Option<String> = sel
                    .query_row(params![path], |r| r.get(0))
                    .ok()
                    .flatten();
                prompts.push(p);
            }
        }
        let mut stmt = self.conn.prepare("DELETE FROM images WHERE path = ?1")?;
        for path in paths {
            let _ = stmt.execute(params![path]);
        }
        let _ = self.decrement_tag_counts(&prompts);
        Ok(())
    }

    pub fn update_image_path(&self, old_path: &str, new_path: &str) -> Result<()> {
        let normalized_old = old_path.replace("\\", "/");
        let normalized_new = new_path.replace("\\", "/");
        let new_folder = Path::new(&normalized_new).parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let new_name = Path::new(&normalized_new).file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();

        self.conn.execute(
            "UPDATE images SET path = ?1, name = ?2, folder = ?3 WHERE path = ?4",
            params![normalized_new, new_name, new_folder, normalized_old],
        )?;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn get_all_paths_in_folder(&self, folder: &str, recursive: bool) -> Result<Vec<String>> {
        let normalized_folder = folder.replace("\\", "/").trim_end_matches('/').to_string();
        let sql = format!("SELECT path FROM images WHERE {}", folder_scope(recursive, 1));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![normalized_folder], |row| row.get(0))?;

        let mut results = Vec::new();
        for r in rows { results.push(r?); }
        Ok(results)
    }

    /// Enhancer output per path, for the paths that have any.
    ///
    /// Deliberately narrower than `get_images_by_paths`, which does not select the
    /// column at all: the Workshop's enhanced mode needs this one field for a few
    /// thousand paths and nothing else. Paths with no recorded enhancer output are
    /// simply absent from the map, which is what lets the caller skip them.
    pub fn get_enhanced_prompts_by_paths(&self, paths: &[String]) -> Result<HashMap<String, String>> {
        let mut out = HashMap::new();
        if paths.is_empty() { return Ok(out); }

        for chunk in paths.chunks(500) {
            let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT path, enhanced_prompt FROM images WHERE path IN ({}) COLLATE NOCASE \
                 AND enhanced_prompt IS NOT NULL AND enhanced_prompt <> ''",
                placeholders
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for r in rows {
                let (path, enhanced) = r?;
                out.insert(path, enhanced);
            }
        }
        Ok(out)
    }

    pub fn get_images_by_paths(&self, paths: &[String]) -> Result<Vec<ImageInfoWithTags>> {
        if paths.is_empty() { return Ok(Vec::new()); }
        
        let mut results = Vec::new();
        for chunk in paths.chunks(500) {
            let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!("SELECT path, name, mtime, size, prompt, negative_prompt FROM images WHERE path IN ({}) COLLATE NOCASE", placeholders);
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk), |row| {
                Ok(ImageInfoWithTags {
                    path: row.get(0)?,
                    name: row.get(1)?,
                    mtime: row.get::<_, i64>(2)? as u64,
                    size: row.get::<_, i64>(3)? as u64,
                    prompt: row.get(4)?,
                    negative_prompt: row.get(5)?,
                })
            })?;
            for img in rows { results.push(img?); }
        }
        Ok(results)
    }

    pub fn get_all_images_with_tags(&self, root_folder: &str, recursive: bool) -> Result<Vec<ImageInfoWithTags>> {
        let normalized_folder = root_folder.replace("\\", "/").trim_end_matches('/').to_string();
        let sql = format!("SELECT path, name, mtime, size, prompt, negative_prompt FROM images WHERE {}", folder_scope(recursive, 1));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![normalized_folder], |row| {
            Ok(ImageInfoWithTags {
                path: row.get(0)?,
                name: row.get(1)?,
                mtime: row.get::<_, i64>(2)? as u64,
                size: row.get::<_, i64>(3)? as u64,
                prompt: row.get(4)?,
                negative_prompt: row.get(5)?,
            })
        })?;

        let mut results = Vec::new();
        for img in rows { results.push(img?); }
        Ok(results)
    }

    pub fn get_subfolder_counts(&self, subfolders: Vec<String>) -> Result<std::collections::HashMap<String, i64>> {
        let mut counts = std::collections::HashMap::new();
        if subfolders.is_empty() { return Ok(counts); }

        let mut stmt = self.conn.prepare("SELECT COUNT(*) FROM images WHERE folder = ?1 COLLATE NOCASE")?;
        for folder in subfolders {
            let normalized = folder.replace("\\", "/").trim_end_matches('/').to_string();
            let count: i64 = stmt.query_row(params![normalized], |r| r.get(0)).unwrap_or(0);
            counts.insert(folder, count);
        }
        Ok(counts)
    }

    #[allow(dead_code)]
    pub fn get_images_in_folder_fast(&self, folder: &str, recursive: bool) -> Result<Vec<ImageInfo>> {
        let normalized_folder = folder.replace("\\", "/").trim_end_matches('/').to_string();
        let sql = format!("SELECT path, name, mtime, size FROM images WHERE {}", folder_scope(recursive, 1));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![normalized_folder], |row| {
            Ok(ImageInfo {
                path: row.get(0)?,
                name: row.get(1)?,
                mtime: row.get::<_, i64>(2)? as u64,
                size: row.get::<_, i64>(3)? as u64,
            })
        })?;

        let mut results = Vec::new();
        for img in rows { results.push(img?); }
        Ok(results)
    }

    pub fn get_folder_stats(&self, folder: &str, recursive: bool) -> Result<std::collections::HashMap<String, (u64, u64)>> {
        let normalized_folder = folder.replace("\\", "/").trim_end_matches('/').to_string();
        let sql = format!("SELECT path, mtime, size FROM images WHERE {}", folder_scope(recursive, 1));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![normalized_folder], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)? as u64,
                row.get::<_, i64>(2)? as u64
            ))
        })?;

        let mut stats = std::collections::HashMap::new();
        for r in rows {
            if let Ok((path, mtime, size)) = r {
                stats.insert(path, (mtime, size));
            }
        }
        Ok(stats)
    }

    pub fn get_all_prompts(&self, folder: &str, recursive: bool) -> Result<Vec<String>> {
        let normalized_folder = folder.replace("\\", "/").trim_end_matches('/').to_string();
        
        let folder_condition = folder_scope(recursive, 1);
        
        let query = format!(
            "SELECT prompt FROM images WHERE {} AND prompt IS NOT NULL",
            folder_condition
        );
        
        let mut stmt = self.conn.prepare(&query)?;
        let rows = stmt.query_map([normalized_folder], |row| {
            row.get::<_, String>(0)
        })?;
        
        let mut results = Vec::new();
        for r in rows {
            if let Ok(prompt) = r {
                results.push(prompt);
            }
        }
        Ok(results)
    }

    pub fn search(&self, folder: &str, query: &str) -> Result<Vec<ImageInfo>> {
        let normalized_folder = folder.replace("\\", "/").trim_end_matches('/').to_string();
        let mut stmt = self.conn.prepare(
            "SELECT path, name, mtime, size FROM images 
             WHERE folder = ?1 COLLATE NOCASE AND (prompt LIKE ?2 OR negative_prompt LIKE ?2 OR name LIKE ?2)
             ORDER BY mtime DESC"
        )?;
        
        let pattern = format!("%{}%", query);
        let rows = stmt.query_map(params![normalized_folder, pattern], |row| {
            Ok(ImageInfo {
                path: row.get(0)?,
                name: row.get(1)?,
                mtime: row.get::<_, i64>(2)? as u64,
                size: row.get::<_, i64>(3)? as u64,
            })
        })?;

        let mut results = Vec::new();
        let mut stale_paths = Vec::new();
        for img in rows {
            let img = img?;
            if std::path::Path::new(&img.path).exists() {
                results.push(img);
            } else {
                stale_paths.push(img.path.clone());
            }
        }
        if !stale_paths.is_empty() {
            let _ = self.delete_images(&stale_paths);
        }
        Ok(results)
    }

    #[allow(dead_code)]
    pub fn get_indexed_stats(&self, path: &str) -> Result<Option<(u64, u64)>> {
        let mut stmt = self.conn.prepare("SELECT mtime, size FROM images WHERE path = ?1 COLLATE NOCASE")?;
        let mut rows = stmt.query(params![path])?;
        if let Some(row) = rows.next()? {
            let mtime: i64 = row.get(0)?;
            let size: i64 = row.get(1)?;
            Ok(Some((mtime as u64, size as u64)))
        } else {
            Ok(None)
        }
    }

    pub fn get_indexed_stats_batch(&self, paths: &[String]) -> Result<std::collections::HashMap<String, (u64, u64)>> {
        if paths.is_empty() { return Ok(std::collections::HashMap::new()); }
        
        let mut stats = std::collections::HashMap::new();
        for chunk in paths.chunks(500) {
            let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!("SELECT path, mtime, size FROM images WHERE path IN ({}) COLLATE NOCASE", placeholders);
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)? as u64,
                    row.get::<_, i64>(2)? as u64
                ))
            })?;
            for r in rows {
                if let Ok((path, mtime, size)) = r {
                    stats.insert(path, (mtime, size));
                }
            }
        }
        Ok(stats)
    }

    #[allow(dead_code)]
    pub fn get_indexed_mtime(&self, path: &str) -> Result<Option<u64>> {
        let mut stmt = self.conn.prepare("SELECT mtime FROM images WHERE path = ?1 COLLATE NOCASE")?;
        let mut rows = stmt.query(params![path])?;
        if let Some(row) = rows.next()? {
            let mtime: i64 = row.get(0)?;
            Ok(Some(mtime as u64))
        } else {
            Ok(None)
        }
    }

    pub fn get_folder_prompts(&self, folder: &str) -> Result<std::collections::HashMap<String, Option<String>>> {
        let normalized_folder = folder.replace("\\", "/").trim_end_matches('/').to_string();
        let mut stmt = self.conn.prepare("SELECT path, prompt FROM images WHERE folder = ?1 COLLATE NOCASE")?;
        let rows = stmt.query_map(params![normalized_folder], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;

        let mut prompts = std::collections::HashMap::new();
        for row in rows {
            let (path, prompt) = row?;
            prompts.insert(path, prompt);
        }
        Ok(prompts)
    }

    pub fn get_distinct_models(&self, folder: &str) -> Result<Vec<String>> {
        let normalized_folder = folder.replace("\\", "/").trim_end_matches('/').to_string();
        let mut stmt = self.conn.prepare(&format!("SELECT DISTINCT model FROM images WHERE {} AND model IS NOT NULL AND model != '' ORDER BY model", folder_scope(true, 1)))?;
        let rows = stmt.query_map(params![normalized_folder], |row| row.get(0))?;
        let mut results = Vec::new();
        for r in rows { results.push(r?); }
        Ok(results)
    }

    pub fn get_distinct_samplers(&self, folder: &str) -> Result<Vec<String>> {
        let normalized_folder = folder.replace("\\", "/").trim_end_matches('/').to_string();
        let mut stmt = self.conn.prepare(&format!("SELECT DISTINCT sampler FROM images WHERE {} AND sampler IS NOT NULL AND sampler != '' ORDER BY sampler", folder_scope(true, 1)))?;
        let rows = stmt.query_map(params![normalized_folder], |row| row.get(0))?;
        let mut results = Vec::new();
        for r in rows { results.push(r?); }
        Ok(results)
    }

    pub fn search_advanced(&self, folder: &str, query: &str, model: &str, sampler: &str, sort_method: SortMethod, recursive: bool) -> Result<Vec<ImageInfo>> {
        let normalized_folder = folder.replace("\\", "/").trim_end_matches('/').to_string();
        
        let folder_condition = folder_scope(recursive, 1);

        let mut sql = format!("SELECT path, name, mtime, size FROM images WHERE {} ", folder_condition);
        let mut params: Vec<String> = vec![normalized_folder];

        if !query.trim().is_empty() {
            let tags: Vec<&str> = query.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
            for tag in tags {
                let param_idx = params.len() + 1;
                sql.push_str(&format!(" AND (prompt LIKE ?{} COLLATE NOCASE OR negative_prompt LIKE ?{} COLLATE NOCASE OR name LIKE ?{} COLLATE NOCASE)", param_idx, param_idx, param_idx));
                params.push(format!("%{}%", tag));
            }
        }

        if !model.is_empty() {
            let param_idx = params.len() + 1;
            sql.push_str(&format!(" AND model = ?{} COLLATE NOCASE", param_idx));
            params.push(model.to_string());
        }

        if !sampler.is_empty() {
            let param_idx = params.len() + 1;
            sql.push_str(&format!(" AND sampler = ?{} COLLATE NOCASE", param_idx));
            params.push(sampler.to_string());
        }

        let order_by = match sort_method {
            SortMethod::Newest => "ORDER BY mtime DESC",
            SortMethod::Oldest => "ORDER BY mtime ASC",
            SortMethod::NameAsc => "ORDER BY name COLLATE NOCASE ASC",
            SortMethod::NameDesc => "ORDER BY name COLLATE NOCASE DESC",
        };
        sql.push_str(&format!(" {}", order_by));
        
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
             Ok(ImageInfo {
                path: row.get(0)?,
                name: row.get(1)?,
                mtime: row.get::<_, i64>(2)? as u64,
                size: row.get::<_, i64>(3)? as u64,
            })
        })?;

        let mut results = Vec::new();
        let mut stale_paths = Vec::new();
        for img in rows {
            let img = img?;
            if std::path::Path::new(&img.path).exists() {
                results.push(img);
            } else {
                stale_paths.push(img.path.clone());
            }
        }
        if !stale_paths.is_empty() {
            let _ = self.delete_images(&stale_paths);
        }
        Ok(results)
    }

    pub fn search_advanced_multi(
        &self,
        folders: &[String],
        query: &str,
        model: &str,
        sampler: &str,
        sort_method: SortMethod,
    ) -> Result<Vec<ImageInfo>> {
        if folders.is_empty() {
            return Ok(Vec::new());
        }

        let mut sql = "SELECT path, name, mtime, size FROM images WHERE (".to_string();
        let mut params: Vec<String> = Vec::new();

        for (i, folder) in folders.iter().enumerate() {
            if i > 0 {
                sql.push_str(" OR ");
            }
            let normalized = folder.replace("\\", "/").trim_end_matches('/').to_string();
            let param_idx = params.len() + 1;
            sql.push_str(&path_scope(param_idx));
            params.push(normalized);
        }
        sql.push_str(")");

        if !query.trim().is_empty() {
            let tags: Vec<&str> = query.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
            for tag in tags {
                let param_idx = params.len() + 1;
                sql.push_str(&format!(" AND (prompt LIKE ?{} COLLATE NOCASE OR negative_prompt LIKE ?{} COLLATE NOCASE OR name LIKE ?{} COLLATE NOCASE)", param_idx, param_idx, param_idx));
                params.push(format!("%{}%", tag));
            }
        }

        if !model.is_empty() {
            let param_idx = params.len() + 1;
            sql.push_str(&format!(" AND model = ?{} COLLATE NOCASE", param_idx));
            params.push(model.to_string());
        }

        if !sampler.is_empty() {
            let param_idx = params.len() + 1;
            sql.push_str(&format!(" AND sampler = ?{} COLLATE NOCASE", param_idx));
            params.push(sampler.to_string());
        }

        let order_by = match sort_method {
            SortMethod::Newest => "ORDER BY mtime DESC",
            SortMethod::Oldest => "ORDER BY mtime ASC",
            SortMethod::NameAsc => "ORDER BY name COLLATE NOCASE ASC",
            SortMethod::NameDesc => "ORDER BY name COLLATE NOCASE DESC",
        };
        sql.push_str(&format!(" {}", order_by));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
             Ok(ImageInfo {
                path: row.get(0)?,
                name: row.get(1)?,
                mtime: row.get::<_, i64>(2)? as u64,
                size: row.get::<_, i64>(3)? as u64,
            })
        })?;

        let mut results = Vec::new();
        let mut stale_paths = Vec::new();
        for img in rows {
            let img = img?;
            if std::path::Path::new(&img.path).exists() {
                results.push(img);
            } else {
                stale_paths.push(img.path.clone());
            }
        }
        if !stale_paths.is_empty() {
            let _ = self.delete_images(&stale_paths);
        }
        Ok(results)
    }

    /// Prompts for many paths at once, keyed by lower-cased forward-slash path.
    ///
    /// Deliberately selects only `path, prompt`: `get_metadata` also returns `raw`, which for a
    /// ComfyUI image is the whole embedded graph (well over 100 KB), so calling it per path to
    /// collect prompts moves hundreds of megabytes and holds the connection far too long.
    pub fn get_prompts_map(&self, paths: &[String]) -> Result<HashMap<String, Option<String>>> {
        let mut results = HashMap::with_capacity(paths.len());
        if paths.is_empty() { return Ok(results); }

        let clean_paths: Vec<String> = paths.iter().map(|p| p.replace('\\', "/")).collect();
        for chunk in clean_paths.chunks(500) {
            let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!("SELECT path, prompt FROM images WHERE path IN ({}) COLLATE NOCASE", placeholders);
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })?;
            for row in rows.flatten() {
                results.insert(row.0.replace('\\', "/").to_lowercase(), row.1);
            }
        }
        Ok(results)
    }

    pub fn get_metadata(&self, path: &str) -> Result<Option<ImageMetadata>> {
        let normalized_path = path.replace("\\", "/");
        let mut stmt = self.conn.prepare(
            "SELECT prompt, negative_prompt, steps, sampler, cfg, seed, model, raw, enhanced_prompt 
             FROM images WHERE path = ?1 COLLATE NOCASE"
        )?;
        
        let mut rows = stmt.query(params![normalized_path])?;
        if let Some(row) = rows.next()? {
            Ok(Some(ImageMetadata {
                prompt: row.get(0)?,
                negative_prompt: row.get(1)?,
                steps: row.get(2)?,
                sampler: row.get(3)?,
                cfg: row.get(4)?,
                seed: row.get::<_, Option<i64>>(5)?.map(|s| s as u64),
                model: row.get(6)?,
                raw: row.get(7).unwrap_or_default(),
                enhanced_prompt: row.get(8).unwrap_or_default(),
            }))
        } else {
            Ok(None)
        }
    }
}
