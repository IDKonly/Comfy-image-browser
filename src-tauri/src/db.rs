use rusqlite::{params, Connection, OptionalExtension, Result};
use std::path::Path;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use crate::metadata::ImageMetadata;
use crate::scanner::{ImageInfo, SortMethod};
use serde::{Serialize, Deserialize};
use std::sync::Mutex;

/// The library index: one writer connection (`.0`) and a few read-only ones (`.1`).
///
/// Everything used to share the one connection behind one lock, so a search or the Inspector's
/// metadata lookup waited for the indexer's batch inserts, and a long search held up indexing.
/// The database is in WAL mode, where readers on their own connections see the last committed
/// state without blocking the writer or each other — so reads go through [`DbState::read`],
/// and only writes take `.0`.
pub struct DbState(pub Mutex<Option<DB>>, pub Readers);

/// Read-only connections to the open database, opened on first use and kept for the next read.
#[derive(Default)]
pub struct Readers {
    path: Mutex<Option<std::path::PathBuf>>,
    idle: Mutex<Vec<Connection>>,
}

/// Idle read connections kept open; a burst beyond this opens more and closes them after.
const IDLE_READERS: usize = 4;

impl Default for DbState {
    fn default() -> Self {
        DbState(Mutex::new(None), Readers::default())
    }
}

impl DbState {
    pub fn new() -> Self {
        Self::default()
    }

    /// A state with `db` already open (tests, tools).
    #[allow(dead_code)]
    pub fn with(db: DB) -> Self {
        let state = Self::new();
        state.install(db);
        state
    }

    /// Make `db` the writer, and point the readers at its file.
    pub fn install(&self, db: DB) {
        let path = db.conn.path().filter(|p| !p.is_empty()).map(std::path::PathBuf::from);
        *self.1.path.lock().unwrap() = path;
        self.1.idle.lock().unwrap().clear();
        *self.0.lock().unwrap() = Some(db);
    }

    /// Close every connection, so the file can be removed.
    #[allow(dead_code)]
    pub fn close(&self) {
        *self.1.path.lock().unwrap() = None;
        self.1.idle.lock().unwrap().clear();
        self.0.lock().unwrap().take();
    }

    /// Run a read on a connection of its own. Falls back to the writer when no read connection
    /// can be had (an in-memory database, or one that failed to open). `f` must not write.
    pub fn read<T>(&self, f: impl FnOnce(&DB) -> std::result::Result<T, String>) -> std::result::Result<T, String> {
        if let Some(conn) = self.1.checkout() {
            let db = DB { conn };
            let out = f(&db);
            self.1.checkin(db.conn);
            return out;
        }
        let state = self.0.lock().unwrap();
        let db = state.as_ref().ok_or("Database not initialized")?;
        f(db)
    }
}

impl Readers {
    fn checkout(&self) -> Option<Connection> {
        if let Some(conn) = self.idle.lock().unwrap().pop() {
            return Some(conn);
        }
        let path = self.path.lock().unwrap().clone()?;
        match open_reader(&path) {
            Ok(conn) => Some(conn),
            Err(e) => {
                log::warn!("Read connection to {} failed, reading on the writer: {}", path.display(), e);
                None
            }
        }
    }

    fn checkin(&self, conn: Connection) {
        // A database closed or replaced while this read ran: its connection is not kept.
        if self.path.lock().unwrap().is_none() {
            return;
        }
        let mut idle = self.idle.lock().unwrap();
        if idle.len() < IDLE_READERS {
            idle.push(conn);
        }
    }
}

fn open_reader(path: &Path) -> Result<Connection> {
    use rusqlite::OpenFlags;
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI,
    )?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(conn)
}

/// Bumped by every write to `images`, so a cache built from the index (the search box's tag
/// suggestions) can tell it is out of date without asking the database.
static WRITES: AtomicU64 = AtomicU64::new(0);

/// How many writes the index has seen; changes whenever an image row does.
pub fn write_generation() -> u64 {
    WRITES.load(Ordering::Relaxed)
}

fn wrote() {
    WRITES.fetch_add(1, Ordering::Relaxed);
}

/// Schema revision kept in `PRAGMA user_version`.
///
/// 1: `tag_counts` counts images per tag, tokenised the way the similarity search reads them.
/// Before it, every re-index of an image added its tags again without taking the old ones away,
/// so a folder reloaded a few times had its tags counted several times over — and the similarity
/// search, which picks the rarest tags by these counts, picked the wrong ones. Opening an older
/// database rebuilds the table once.
const SCHEMA_VERSION: i64 = 1;

/// The distinct tags of a prompt, as `tag_counts` counts them: split the way the similarity search
/// splits (a trailing `<lora:…>` is its own token, newlines separate tags), then trimmed and
/// lowercased. Distinct, because the count is of images, not of mentions.
fn prompt_tags(prompt: &str) -> HashSet<String> {
    crate::wildcard::utils::split_prompt_tags(prompt)
        .into_iter()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty())
        .collect()
}

/// Add `sign` (±1) to `delta` for each tag of `prompt`.
fn tally(delta: &mut HashMap<String, i64>, prompt: Option<&str>, sign: i64) {
    if let Some(p) = prompt {
        for tag in prompt_tags(p) {
            *delta.entry(tag).or_insert(0) += sign;
        }
    }
}

/// Delete the row of `path` (forward slashes), noting its tags in `delta`. False when there was none.
fn forget_row(conn: &Connection, path: &str, delta: &mut HashMap<String, i64>) -> Result<bool> {
    let prompt: Option<Option<String>> = conn
        .prepare_cached("SELECT prompt FROM images WHERE path = ?1")?
        .query_row(params![path], |r| r.get(0))
        .optional()?;
    let Some(prompt) = prompt else { return Ok(false) };
    conn.prepare_cached("DELETE FROM images WHERE path = ?1")?.execute(params![path])?;
    tally(delta, prompt.as_deref(), -1);
    Ok(true)
}

/// Point the row of a file that moved at its new path; a row already there gives way (see
/// `DB::update_image_path`).
fn move_row(conn: &Connection, old_path: &str, new_path: &str, delta: &mut HashMap<String, i64>) -> Result<()> {
    let normalized_old = old_path.replace('\\', "/");
    let normalized_new = new_path.replace('\\', "/");
    if normalized_old == normalized_new { return Ok(()); }
    let new_folder = Path::new(&normalized_new).parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let new_name = Path::new(&normalized_new).file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    forget_row(conn, &normalized_new, delta)?;
    conn.prepare_cached("UPDATE images SET path = ?1, name = ?2, folder = ?3 WHERE path = ?4")?
        .execute(params![normalized_new, new_name, new_folder, normalized_old])?;
    Ok(())
}

/// Apply per-tag count changes, dropping the tags no image has any more.
fn apply_tag_deltas(conn: &Connection, delta: &HashMap<String, i64>) -> Result<()> {
    let mut add = conn.prepare_cached(
        "INSERT INTO tag_counts (tag, count) VALUES (?1, ?2)
         ON CONFLICT(tag) DO UPDATE SET count = count + excluded.count"
    )?;
    let mut prune = conn.prepare_cached("DELETE FROM tag_counts WHERE tag = ?1 AND count <= 0")?;
    for (tag, d) in delta {
        if *d == 0 { continue; }
        add.execute(params![tag, d])?;
        if *d < 0 { prune.execute(params![tag])?; }
    }
    Ok(())
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ImageInfoWithTags {
    pub path: String,
    pub name: String,
    pub mtime: u64,
    pub size: u64,
    pub prompt: Option<String>,
    pub negative_prompt: Option<String>,
}

#[tauri::command(async)]
pub fn get_db_status(db_state: tauri::State<'_, DbState>, folder: String) -> Result<serde_json::Value, String> {
    db_state.read(|db| {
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
    })
}

#[tauri::command(async)]
pub fn clear_database(db_state: tauri::State<'_, DbState>) -> Result<(), String> {
    let state = db_state.0.lock().unwrap();
    let db = state.as_ref().ok_or("Database not initialized")?;
    
    db.conn.execute("DELETE FROM images", []).map_err(|e| e.to_string())?;
    db.conn.execute("DELETE FROM tag_counts", []).map_err(|e| e.to_string())?;
    wrote();
    db.conn.execute("VACUUM", []).map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command(async)]
pub fn get_all_prompts(db_state: tauri::State<'_, DbState>, folder: String, recursive: bool) -> Result<Vec<String>, String> {
    let clean_folder = folder.replace("\\", "/").trim_end_matches('/').to_string();
    db_state.read(|db| db.get_all_prompts(&clean_folder, recursive).map_err(|e| e.to_string()))
}

#[tauri::command(async)]
pub fn get_prompts_by_paths(db_state: tauri::State<'_, DbState>, paths: Vec<String>) -> Result<Vec<String>, String> {
    if paths.is_empty() { return Ok(Vec::new()); }
    let clean_paths: Vec<String> = paths.into_iter().map(|p| p.replace("\\", "/")).collect();
    db_state.read(|db| {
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
    })
}

/// Which batch each path belongs to, in the order given: a number per distinct prompt (a hash of
/// the trimmed text), 0 where there is no prompt or no index row yet.
///
/// Batch mode groups neighbouring images that share a prompt, and only needs to know which are
/// equal — yet it used to fetch every prompt in full, for the whole folder, on every change to the
/// listing: about 18MB for 30k images, each time a new one arrived. Numbers are a few bytes each,
/// and the page asks only for paths it has no number for.
#[tauri::command(async)]
pub fn get_batch_keys(db_state: tauri::State<'_, DbState>, paths: Vec<String>) -> Result<Vec<u32>, String> {
    if paths.is_empty() { return Ok(Vec::new()); }
    let prompts = db_state.read(|db| db.get_prompts_map(&paths).map_err(|e| e.to_string()))?;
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

#[tauri::command(async)]
pub fn get_prompts_map_by_paths(db_state: tauri::State<'_, DbState>, paths: Vec<String>) -> Result<std::collections::HashMap<String, Option<String>>, String> {
    if paths.is_empty() { return Ok(std::collections::HashMap::new()); }
    let clean_paths: Vec<String> = paths.into_iter().map(|p| p.replace("\\", "/")).collect();
    db_state.read(|db| {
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
    })
}

#[tauri::command(async)]
pub fn get_folder_prompts_map(db_state: tauri::State<'_, DbState>, folder: String) -> Result<std::collections::HashMap<String, Option<String>>, String> {
    db_state.read(|db| db.get_folder_prompts(&folder).map_err(|e| e.to_string()))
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
pub(crate) fn path_scope(idx: usize) -> String {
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
        // Rebuild tag_counts on first launch (empty table) and when it was counted by an older
        // revision — see SCHEMA_VERSION.
        {
            let version: i64 = db.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap_or(0);
            let existing: i64 = db.conn
                .query_row("SELECT COUNT(*) FROM tag_counts", [], |r| r.get(0))
                .unwrap_or(0);
            if existing == 0 || version < SCHEMA_VERSION {
                match db.rebuild_tag_counts() {
                    Ok(()) => { let _ = db.conn.pragma_update(None, "user_version", SCHEMA_VERSION); }
                    Err(e) => log::warn!("Rebuilding tag counts failed: {}", e),
                }
            }
        }
        Ok(db)
    }

    // ---- tag_counts helpers ----

    /// Full rebuild of tag_counts from all prompts. O(N) but only on first launch, a clear or a
    /// schema upgrade.
    pub fn rebuild_tag_counts(&self) -> Result<()> {
        let mut counts: HashMap<String, i64> = HashMap::new();
        {
            let mut stmt = self.conn.prepare("SELECT prompt FROM images WHERE prompt IS NOT NULL")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            for p in rows.flatten() {
                tally(&mut counts, Some(&p), 1);
            }
        }

        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM tag_counts", [])?;
        {
            let mut ins = tx.prepare("INSERT OR REPLACE INTO tag_counts (tag, count) VALUES (?1, ?2)")?;
            for (tag, count) in &counts {
                ins.execute(params![tag, count])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The counts of `tags` (lowercased), one index lookup each; a tag no image has is absent.
    pub fn get_tag_counts_for(&self, tags: &[String]) -> Result<HashMap<String, u32>> {
        let mut stmt = self.conn.prepare_cached("SELECT count FROM tag_counts WHERE tag = ?1")?;
        let mut map = HashMap::new();
        for tag in tags {
            if let Some(count) = stmt.query_row(params![tag], |r| r.get::<_, i64>(0)).optional()? {
                map.insert(tag.clone(), count.max(0) as u32);
            }
        }
        Ok(map)
    }

    /// Read all tag counts as a HashMap.
    #[allow(dead_code)]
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

    /// Write (or rewrite) the rows for `data`, keeping `tag_counts` in step.
    ///
    /// A re-indexed image replaces its row, so its old prompt's tags come off before the new ones
    /// go on — counting only the new ones inflated every tag of a folder each time it was
    /// re-indexed (Reload, an edited file). Counts change in the same transaction as the rows.
    pub fn insert_images_batch(&mut self, data: Vec<(&ImageInfo, ImageMetadata)>) -> Result<()> {
        let tx = self.conn.transaction()?;
        let mut delta: HashMap<String, i64> = HashMap::new();
        {
            // `path` is the primary key, compared exactly: the row this finds is the one the
            // INSERT OR REPLACE below replaces.
            let mut previous = tx.prepare("SELECT prompt FROM images WHERE path = ?1")?;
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

                let old: Option<Option<String>> = previous
                    .query_row(params![normalized_path], |r| r.get(0))
                    .optional()?;
                tally(&mut delta, old.flatten().as_deref(), -1);
                tally(&mut delta, meta.prompt.as_deref(), 1);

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
            }
        }
        apply_tag_deltas(&tx, &delta)?;
        tx.commit()?;
        wrote();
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
        self.delete_images(&[path.to_string()])
    }

    /// Remove the rows for `paths`, and their images from `tag_counts`, in one transaction.
    pub fn delete_images(&self, paths: &[String]) -> Result<()> {
        self.follow_moves(&[], paths)
    }

    /// Follow a file that moved from `old_path` to `new_path`.
    ///
    /// Called once the file is already at `new_path`, so a row still there describes a file that
    /// is gone (it was moved or deleted outside the app); it gives way. Left in place it made the
    /// UPDATE fail on the primary key, which kept the moved file's row at its old path and showed
    /// the vanished file's prompt for the new one.
    pub fn update_image_path(&self, old_path: &str, new_path: &str) -> Result<()> {
        self.follow_moves(&[(old_path.to_string(), new_path.to_string())], &[])
    }

    /// What a batch of file operations did on disk, applied to the index in one transaction: the
    /// rows of `gone` removed, then each of `moves` (from, to) followed in order — the order matters
    /// when a move clears a name for the next one (Keep renaming an earlier keeper aside).
    ///
    /// Taken once the files have moved, so the database is not held while they do: renames on a
    /// network drive take long enough to stall every query behind them.
    pub fn follow_moves(&self, moves: &[(String, String)], gone: &[String]) -> Result<()> {
        if moves.is_empty() && gone.is_empty() { return Ok(()); }
        let tx = self.conn.unchecked_transaction()?;
        let mut delta: HashMap<String, i64> = HashMap::new();
        for path in gone {
            forget_row(&tx, &path.replace('\\', "/"), &mut delta)?;
        }
        for (from, to) in moves {
            move_row(&tx, from, to, &mut delta)?;
        }
        apply_tag_deltas(&tx, &delta)?;
        tx.commit()?;
        wrote();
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

        // Whether each file is still there is the caller's to check once the database is let go:
        // on a network drive that is a round trip per row (see `scanner::keep_existing`).
        rows.collect()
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

        // Existence is checked by the caller, outside the database lock (`scanner::keep_existing`).
        rows.collect()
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

        // Existence is checked by the caller, outside the database lock (`scanner::keep_existing`).
        rows.collect()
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

#[cfg(test)]
mod tag_count_tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn a_read_runs_while_the_writer_is_held_and_sees_what_it_committed() {
        let dir = tempdir().unwrap();
        let state = DbState::with(DB::open(&dir.path().join("t.db")).unwrap());
        state.0.lock().unwrap().as_ref().unwrap()
            .insert_image(&info("C:/f/a.png"), &meta("1girl, solo")).unwrap();
        // The indexer holds the writer for a batch: a read does not wait for it.
        let writer = state.0.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                let prompts = state.read(|db| db.get_folder_prompts("C:/f").map_err(|e| e.to_string())).unwrap();
                tx.send(prompts).unwrap();
            });
            let prompts = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("read waited for the writer");
            assert_eq!(prompts.get("C:/f/a.png"), Some(&Some("1girl, solo".to_string())));
        });
        drop(writer);
        // Read connections are read-only.
        let write = state.read(|db| db.conn.execute("DELETE FROM images", []).map_err(|e| e.to_string()));
        assert!(write.is_err());
        state.close();
        assert!(state.read(|_| Ok(())).is_err(), "closed: nothing to read from");
    }

    #[test]
    fn an_in_memory_database_reads_on_the_writer() {
        let state = DbState::new();
        state.install(DB { conn: Connection::open_in_memory().unwrap() });
        let n: i64 = state.read(|db| db.conn.query_row("SELECT 1", [], |r| r.get(0)).map_err(|e| e.to_string())).unwrap();
        assert_eq!(n, 1);
    }

    fn info(path: &str) -> ImageInfo {
        ImageInfo { path: path.to_string(), name: path.rsplit('/').next().unwrap().to_string(), mtime: 1, size: 1 }
    }

    fn meta(prompt: &str) -> ImageMetadata {
        ImageMetadata { prompt: Some(prompt.to_string()), ..Default::default() }
    }

    fn count(db: &DB, tag: &str) -> Option<u32> {
        db.get_tag_counts().unwrap().get(tag).copied()
    }

    /// Reload re-indexes the whole folder. Each pass used to add every tag again.
    #[test]
    fn reindexing_an_image_does_not_count_its_tags_again() {
        let dir = tempdir().unwrap();
        let mut db = DB::open(&dir.path().join("t.db")).unwrap();
        let a = info("C:/f/a.png");
        for _ in 0..3 {
            db.insert_images_batch(vec![(&a, meta("1girl, smile, smile"))]).unwrap();
        }
        assert_eq!(count(&db, "1girl"), Some(1));
        assert_eq!(count(&db, "smile"), Some(1), "an image counts once per tag");
    }

    #[test]
    fn a_rewritten_prompt_moves_the_counts() {
        let dir = tempdir().unwrap();
        let mut db = DB::open(&dir.path().join("t.db")).unwrap();
        let a = info("C:/f/a.png");
        let b = info("C:/f/b.png");
        db.insert_images_batch(vec![(&a, meta("1girl, smile")), (&b, meta("1girl, smile"))]).unwrap();
        db.insert_images_batch(vec![(&a, meta("1girl, frown"))]).unwrap();
        assert_eq!(count(&db, "1girl"), Some(2));
        assert_eq!(count(&db, "smile"), Some(1));
        assert_eq!(count(&db, "frown"), Some(1));
    }

    #[test]
    fn deleting_takes_the_tags_with_it() {
        let dir = tempdir().unwrap();
        let mut db = DB::open(&dir.path().join("t.db")).unwrap();
        let a = info("C:/f/a.png");
        let b = info("C:/f/b.png");
        db.insert_images_batch(vec![(&a, meta("1girl, cat ears")), (&b, meta("1girl"))]).unwrap();
        // Backslashes are the same file; the index stores forward slashes.
        db.delete_images(&[r"C:\f\a.png".to_string(), "C:/f/missing.png".to_string()]).unwrap();
        assert_eq!(count(&db, "1girl"), Some(1));
        assert_eq!(count(&db, "cat ears"), None, "a tag no image has any more is gone");
        assert!(db.get_metadata("C:/f/a.png").unwrap().is_none());
    }

    /// The file is already at the new path when this is called, so a row there is a file that is
    /// gone. It used to make the UPDATE fail, leaving the vanished file's prompt on the new one.
    #[test]
    fn a_move_onto_a_stale_row_replaces_it() {
        let dir = tempdir().unwrap();
        let mut db = DB::open(&dir.path().join("t.db")).unwrap();
        let a = info("C:/f/a.png");
        let stale = info("C:/f/_Trash/a.png");
        db.insert_images_batch(vec![(&a, meta("1girl, cat")), (&stale, meta("dog"))]).unwrap();
        db.update_image_path("C:/f/a.png", r"C:\f\_Trash\a.png").unwrap();
        assert_eq!(db.get_metadata("C:/f/_Trash/a.png").unwrap().unwrap().prompt.as_deref(), Some("1girl, cat"));
        assert!(db.get_metadata("C:/f/a.png").unwrap().is_none());
        assert_eq!(count(&db, "dog"), None);
        assert_eq!(count(&db, "cat"), Some(1));
    }

    /// Counted the way the similarity search looks tags up: a LoRA glued to the tag before it, or
    /// a line break, no longer fuses two tags into one that nothing ever asks for.
    #[test]
    fn tags_are_split_the_way_the_similarity_search_reads_them() {
        let dir = tempdir().unwrap();
        let mut db = DB::open(&dir.path().join("t.db")).unwrap();
        let a = info("C:/f/a.png");
        db.insert_images_batch(vec![(&a, meta("White Sports Bra<lora:x:1.0>, 1girl\nsmile"))]).unwrap();
        assert_eq!(count(&db, "white sports bra"), Some(1));
        assert_eq!(count(&db, "<lora:x:1.0>"), Some(1));
        assert_eq!(count(&db, "smile"), Some(1));
    }

    #[test]
    fn an_older_database_has_its_counts_rebuilt_once() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("t.db");
        {
            let mut db = DB::open(&path).unwrap();
            db.insert_images_batch(vec![(&info("C:/f/a.png"), meta("1girl, smile"))]).unwrap();
            // What years of Reload did to it, on a database from before the fix.
            db.conn.execute("UPDATE tag_counts SET count = 99", []).unwrap();
            db.conn.pragma_update(None, "user_version", 0).unwrap();
        }
        let db = DB::open(&path).unwrap();
        assert_eq!(count(&db, "smile"), Some(1));
        let version: i64 = db.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, SCHEMA_VERSION);
    }

    #[test]
    fn writes_move_the_generation() {
        let dir = tempdir().unwrap();
        let mut db = DB::open(&dir.path().join("t.db")).unwrap();
        let before = write_generation();
        db.insert_images_batch(vec![(&info("C:/f/a.png"), meta("1girl"))]).unwrap();
        assert!(write_generation() > before);
    }
}
