//! SQLite `v3` image index (`.image_manager_v3.db`).
//!
//! Improvements over v2:
//! - Consistent `COLLATE NOCASE` across schema, writes, and reads.
//! - Root-safe normalized paths and folder range bounds (`C:/`, `/`, `//server/share`).
//! - Compact `images` B-tree with `width`, `height`, `batch_key`, `has_metadata`, `has_enhanced`,
//!   `is_nsfw`, `prompt_summary`, `negative_summary`.
//! - Out-of-line `image_prompts` and `image_raw` tables (preventing 100KB+ JSON overflow bloat).
//! - Normalized `image_tags` (`WITHOUT ROWID`) for indexed similarity lookup (`search_similar_candidates`).
//! - FTS5 `trigram` (`image_fts`) for fast substring search with 1–2 char `LIKE` fallback.
//! - WAL reader pool (`DbState::read`), exclusive writer (`DbState::write`), and non-blocking
//!   `DbState::clear` via `auto_vacuum = INCREMENTAL` + `wal_checkpoint(TRUNCATE)`.

use crate::paths::{
    normalize_folder_scope, normalize_path, parent_folder_scope, scope_bounds, split_prompt_tags,
};
use crate::types::{ImageInfo, ImageMetadata, SortMethod};
use rusqlite::{params, Connection, OptionalExtension, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

pub const DB_FILE_NAME: &str = ".image_manager_v3.db";
pub const SCHEMA_VERSION: i64 = 3;
const IDLE_READERS: usize = 4;
const SQL_BATCH_CHUNK: usize = 500;

/// Read-only connection pool over the open WAL database.
#[derive(Default)]
pub struct Readers {
    path: Mutex<Option<PathBuf>>,
    idle: Mutex<Vec<Connection>>,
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
                log::warn!(
                    "Read connection to {} failed, reading on the writer: {}",
                    path.display(),
                    e
                );
                None
            }
        }
    }

    fn checkin(&self, conn: Connection) {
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
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.execute_batch(
        "PRAGMA query_only = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -8192;",
    )?;
    Ok(conn)
}

/// Library index handle: one writer connection (`.0`) and a WAL read-only pool (`.1`).
pub struct DbState(pub Mutex<Option<DB>>, pub Readers);

impl Default for DbState {
    fn default() -> Self {
        DbState(Mutex::new(None), Readers::default())
    }
}

impl DbState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Open `.image_manager_v3.db` inside `app_data_dir` (creating the directory if needed).
    pub fn open(app_data_dir: &Path) -> std::result::Result<Self, String> {
        std::fs::create_dir_all(app_data_dir).map_err(|e| e.to_string())?;
        let db = DB::open(&app_data_dir.join(DB_FILE_NAME)).map_err(|e| e.to_string())?;
        Ok(Self::with(db))
    }

    /// Wrap an already-open [`DB`] (tests, tools).
    pub fn with(db: DB) -> Self {
        let state = Self::new();
        state.install(db);
        state
    }

    /// Make `db` the active writer and point the reader pool at its file.
    pub fn install(&self, db: DB) {
        let path = db.conn.path().filter(|p| !p.is_empty()).map(PathBuf::from);
        *self.1.path.lock().unwrap() = path;
        self.1.idle.lock().unwrap().clear();
        *self.0.lock().unwrap() = Some(db);
    }

    /// Close every connection (writer + pooled readers).
    pub fn close(&self) {
        *self.1.path.lock().unwrap() = None;
        self.1.idle.lock().unwrap().clear();
        self.0.lock().unwrap().take();
    }

    /// Execute a read-only closure on a pooled WAL reader (falling back to the writer for `:memory:`).
    pub fn read<T>(
        &self,
        f: impl FnOnce(&DB) -> std::result::Result<T, String>,
    ) -> std::result::Result<T, String> {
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

    /// Execute a write closure exclusively against the writer connection.
    pub fn write<T>(
        &self,
        f: impl FnOnce(&mut DB) -> std::result::Result<T, String>,
    ) -> std::result::Result<T, String> {
        let mut state = self.0.lock().unwrap();
        let db = state.as_mut().ok_or("Database not initialized")?;
        f(db)
    }

    /// Clear all indexed rows and FTS5 postings without holding an exclusive `VACUUM` table lock.
    pub fn clear(&self) -> std::result::Result<(), String> {
        let mut state = self.0.lock().unwrap();
        let db = state.as_mut().ok_or("Database not initialized")?;
        self.1.idle.lock().unwrap().clear();

        {
            let tx = db.conn.transaction().map_err(|e| e.to_string())?;
            tx.execute_batch(
                "DELETE FROM image_tags;
                 DELETE FROM image_raw;
                 DELETE FROM image_prompts;
                 DELETE FROM images;
                 DELETE FROM tag_counts;
                 DELETE FROM image_fts;",
            )
            .map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
        }
        wrote();
        let _ = db
            .conn
            .execute_batch("PRAGMA incremental_vacuum; PRAGMA wal_checkpoint(TRUNCATE);");
        Ok(())
    }

    /// Return diagnostic counts, sample paths, and the active database file path.
    pub fn status(&self, folder: &str) -> std::result::Result<DbStatus, String> {
        self.read(|db| db.status(folder).map_err(|e| e.to_string()))
    }
}

static WRITES: AtomicU64 = AtomicU64::new(0);

/// Monotonic write generation counter for invalidating suggestion caches.
pub fn write_generation() -> u64 {
    WRITES.load(Ordering::Relaxed)
}

fn wrote() {
    WRITES.fetch_add(1, Ordering::Relaxed);
}

/// FNV-1a hash of the trimmed prompt text (`0` means "no prompt").
pub fn prompt_key(prompt: &str) -> u32 {
    let t = prompt.trim();
    if t.is_empty() {
        return 0;
    }
    let mut h: u32 = 0x811c9dc5;
    for b in t.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    h.max(1)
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

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct DbStatus {
    pub total_images: i64,
    pub folder_images: i64,
    pub samples: Vec<String>,
    pub db_path: Option<String>,
}

fn prompt_tags_vec(prompt: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in split_prompt_tags(prompt) {
        let tag = raw.trim().to_lowercase();
        if !tag.is_empty() && seen.insert(tag.clone()) {
            out.push(tag);
        }
    }
    out
}

fn prompt_tags(prompt: &str) -> HashSet<String> {
    prompt_tags_vec(prompt).into_iter().collect()
}

fn tally(delta: &mut HashMap<String, i64>, prompt: Option<&str>, sign: i64) {
    if let Some(p) = prompt {
        for tag in prompt_tags(p) {
            *delta.entry(tag).or_insert(0) += sign;
        }
    }
}

fn apply_tag_deltas(conn: &Connection, delta: &HashMap<String, i64>) -> Result<()> {
    let mut add = conn.prepare_cached(
        "INSERT INTO tag_counts (tag, count) VALUES (?1, ?2)
         ON CONFLICT(tag) DO UPDATE SET count = count + excluded.count",
    )?;
    let mut prune =
        conn.prepare_cached("DELETE FROM tag_counts WHERE tag = ?1 COLLATE NOCASE AND count <= 0")?;
    for (tag, d) in delta {
        if *d == 0 {
            continue;
        }
        add.execute(params![tag, d])?;
        if *d < 0 {
            prune.execute(params![tag])?;
        }
    }
    Ok(())
}

fn truncate_summary(s: Option<&str>) -> Option<String> {
    let s = s?;
    if s.len() <= 200 {
        return Some(s.to_string());
    }
    let mut end = 200;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    Some(s[..end].to_string())
}

fn has_any_metadata(meta: &ImageMetadata) -> bool {
    meta.prompt.as_deref().is_some_and(|s| !s.is_empty())
        || meta
            .negative_prompt
            .as_deref()
            .is_some_and(|s| !s.is_empty())
        || meta
            .enhanced_prompt
            .as_deref()
            .is_some_and(|s| !s.is_empty())
        || meta.model.as_deref().is_some_and(|s| !s.is_empty())
        || meta.sampler.as_deref().is_some_and(|s| !s.is_empty())
        || meta.steps.is_some()
        || meta.cfg.is_some()
        || meta.seed.is_some()
        || !meta.raw.is_empty()
}

fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

fn quote_fts_literal(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

/// SQL range fragment matching a folder (or folder tree when `recursive`), using 1 parameter
/// (`?idx`) for flat scope and 3 parameters (`?idx`, `?idx+1`, `?idx+2` from [`scope_bounds`])
/// for recursive scope.
pub fn folder_scope_sql(recursive: bool, idx: usize) -> String {
    if recursive {
        format!(
            "(i.folder = ?{i} COLLATE NOCASE OR (i.folder > ?{lo} COLLATE NOCASE AND i.folder < ?{hi} COLLATE NOCASE))",
            i = idx,
            lo = idx + 1,
            hi = idx + 2
        )
    } else {
        format!("i.folder = ?{idx} COLLATE NOCASE")
    }
}

/// SQL range fragment matching a path or any descendant under it (`?idx`, `?idx+1`, `?idx+2`).
pub fn path_scope_sql(idx: usize) -> String {
    format!(
        "(i.path = ?{i} COLLATE NOCASE OR (i.path > ?{lo} COLLATE NOCASE AND i.path < ?{hi} COLLATE NOCASE))",
        i = idx,
        lo = idx + 1,
        hi = idx + 2
    )
}

fn push_folder_scope_params(
    sql: &mut String,
    params: &mut Vec<String>,
    folder: &str,
    recursive: bool,
) {
    let idx = params.len() + 1;
    sql.push_str(&folder_scope_sql(recursive, idx));
    if recursive {
        let (exact, lo, hi) = scope_bounds(folder);
        params.push(exact);
        params.push(lo);
        params.push(hi);
    } else {
        params.push(normalize_folder_scope(folder));
    }
}

fn push_path_scope_params(sql: &mut String, params: &mut Vec<String>, folder: &str) {
    let idx = params.len() + 1;
    sql.push_str(&path_scope_sql(idx));
    let (exact, lo, hi) = scope_bounds(folder);
    params.push(exact);
    params.push(lo);
    params.push(hi);
}

fn sort_order_clause(sort_method: SortMethod) -> &'static str {
    match sort_method {
        SortMethod::Newest => "ORDER BY i.mtime DESC",
        SortMethod::Oldest => "ORDER BY i.mtime ASC",
        SortMethod::NameAsc => "ORDER BY i.name COLLATE NOCASE ASC",
        SortMethod::NameDesc => "ORDER BY i.name COLLATE NOCASE DESC",
    }
}

fn append_fts_and_short_filters(
    where_sql: &mut String,
    params: &mut Vec<String>,
    query: &str,
) -> bool {
    if query.trim().is_empty() {
        return false;
    }
    let terms: Vec<&str> = query
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if terms.is_empty() {
        return false;
    }

    let mut pos_fts_terms = Vec::new();
    let mut pos_short_terms = Vec::new();
    let mut neg_fts_terms = Vec::new();
    let mut neg_short_terms = Vec::new();
    for raw in terms {
        if let Some(rest) = raw.strip_prefix('-') {
            let neg = rest.trim();
            if neg.is_empty() {
                continue;
            }
            if neg.chars().count() >= 3 {
                neg_fts_terms.push(format!("{{name prompt}} : {}", quote_fts_literal(neg)));
            } else {
                neg_short_terms.push(neg);
            }
        } else {
            let pos = raw
                .strip_prefix('+')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(raw);
            if pos.chars().count() >= 3 {
                pos_fts_terms.push(quote_fts_literal(pos));
            } else {
                pos_short_terms.push(pos);
            }
        }
    }

    if !pos_fts_terms.is_empty() {
        let idx = params.len() + 1;
        where_sql.push_str(&format!(
            " AND i.id IN (SELECT rowid FROM image_fts WHERE image_fts MATCH ?{idx})"
        ));
        params.push(pos_fts_terms.join(" AND "));
    }

    for neg_expr in neg_fts_terms {
        let idx = params.len() + 1;
        where_sql.push_str(&format!(
            " AND i.id NOT IN (SELECT rowid FROM image_fts WHERE image_fts MATCH ?{idx})"
        ));
        params.push(neg_expr);
    }

    let needs_prompts_join = !pos_short_terms.is_empty() || !neg_short_terms.is_empty();
    for st in pos_short_terms {
        let idx = params.len() + 1;
        where_sql.push_str(&format!(
            " AND (i.name LIKE ?{idx} ESCAPE '\\' COLLATE NOCASE OR p.prompt LIKE ?{idx} ESCAPE '\\' COLLATE NOCASE OR p.negative_prompt LIKE ?{idx} ESCAPE '\\' COLLATE NOCASE)"
        ));
        params.push(format!("%{}%", escape_like(st)));
    }
    for st in neg_short_terms {
        let idx = params.len() + 1;
        where_sql.push_str(&format!(
            " AND NOT (i.name LIKE ?{idx} ESCAPE '\\' COLLATE NOCASE OR COALESCE(p.prompt, '') LIKE ?{idx} ESCAPE '\\' COLLATE NOCASE)"
        ));
        params.push(format!("%{}%", escape_like(st)));
    }
    needs_prompts_join
}

fn init_schema(conn: &Connection) -> Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.execute_batch(
        "PRAGMA auto_vacuum = INCREMENTAL;
         PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -16384;",
    )?;

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS images (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            path TEXT NOT NULL UNIQUE COLLATE NOCASE,
            name TEXT NOT NULL COLLATE NOCASE,
            folder TEXT NOT NULL COLLATE NOCASE,
            mtime INTEGER NOT NULL DEFAULT 0,
            size INTEGER NOT NULL DEFAULT 0,
            width INTEGER NOT NULL DEFAULT 0,
            height INTEGER NOT NULL DEFAULT 0,
            batch_key INTEGER NOT NULL DEFAULT 0,
            model TEXT COLLATE NOCASE,
            sampler TEXT COLLATE NOCASE,
            steps INTEGER,
            cfg REAL,
            seed INTEGER,
            has_metadata INTEGER NOT NULL DEFAULT 0,
            has_enhanced INTEGER NOT NULL DEFAULT 0,
            is_nsfw INTEGER NOT NULL DEFAULT 0,
            prompt_summary TEXT,
            negative_summary TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_images_folder_mtime ON images (folder COLLATE NOCASE, mtime DESC);
        CREATE INDEX IF NOT EXISTS idx_images_folder_name  ON images (folder COLLATE NOCASE, name COLLATE NOCASE);
        CREATE INDEX IF NOT EXISTS idx_images_mtime        ON images (mtime DESC);

        CREATE TABLE IF NOT EXISTS image_prompts (
            image_id INTEGER PRIMARY KEY REFERENCES images(id) ON DELETE CASCADE,
            prompt TEXT,
            negative_prompt TEXT,
            enhanced_prompt TEXT
        );

        CREATE TABLE IF NOT EXISTS image_raw (
            image_id INTEGER PRIMARY KEY REFERENCES images(id) ON DELETE CASCADE,
            raw_metadata TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS image_tags (
            image_id INTEGER NOT NULL REFERENCES images(id) ON DELETE CASCADE,
            tag TEXT NOT NULL COLLATE NOCASE,
            PRIMARY KEY (image_id, tag)
        ) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS idx_image_tags_tag ON image_tags (tag COLLATE NOCASE, image_id);

        CREATE TABLE IF NOT EXISTS tag_counts (
            tag TEXT PRIMARY KEY COLLATE NOCASE,
            count INTEGER NOT NULL DEFAULT 0
        );

        CREATE VIRTUAL TABLE IF NOT EXISTS image_fts USING fts5(
            name,
            prompt,
            negative_prompt,
            tokenize = 'trigram case_sensitive 0'
        );",
    )?;
    Ok(())
}

pub struct DB {
    pub conn: Connection,
}

impl DB {
    pub fn open(db_path: &Path) -> Result<Self> {
        let conn = Connection::open(db_path)?;
        init_schema(&conn)?;
        let db = DB { conn };
        let version: i64 = db
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap_or(0);
        if version < SCHEMA_VERSION {
            if let Err(e) = db.rebuild_tag_counts() {
                log::warn!("Rebuilding tag counts failed: {}", e);
            } else {
                let _ = db.conn.pragma_update(None, "user_version", SCHEMA_VERSION);
            }
        }
        Ok(db)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        init_schema(&conn)?;
        let _ = conn.pragma_update(None, "user_version", SCHEMA_VERSION);
        Ok(DB { conn })
    }

    /// Return diagnostic counts, sample paths, and active DB file path.
    pub fn status(&self, folder: &str) -> Result<DbStatus> {
        let total_images: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0))
            .unwrap_or(0);

        let mut count_sql = "SELECT COUNT(*) FROM images i WHERE ".to_string();
        let mut count_params = Vec::new();
        push_folder_scope_params(&mut count_sql, &mut count_params, folder, true);
        let folder_images: i64 = self
            .conn
            .query_row(
                &count_sql,
                rusqlite::params_from_iter(count_params.iter()),
                |r| r.get(0),
            )
            .unwrap_or(0);

        let mut sample_sql = "SELECT i.path FROM images i WHERE ".to_string();
        let mut sample_params = Vec::new();
        push_folder_scope_params(&mut sample_sql, &mut sample_params, folder, true);
        sample_sql.push_str(" LIMIT 3");
        let mut stmt = self.conn.prepare(&sample_sql)?;
        let samples_iter = stmt
            .query_map(rusqlite::params_from_iter(sample_params.iter()), |r| {
                r.get::<_, String>(0)
            })?;
        let mut samples = Vec::new();
        for s in samples_iter.flatten() {
            samples.push(s);
        }

        let db_path = self
            .conn
            .path()
            .filter(|p| !p.is_empty())
            .map(normalize_path);

        Ok(DbStatus {
            total_images,
            folder_images,
            samples,
            db_path,
        })
    }

    // ---- tag_counts & image_tags helpers ----

    /// Full rebuild of `tag_counts` and `image_tags` from `image_prompts`.
    pub fn rebuild_tag_counts(&self) -> Result<()> {
        let mut counts: HashMap<String, i64> = HashMap::new();
        let mut per_image: Vec<(i64, Vec<String>)> = Vec::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT image_id, prompt FROM image_prompts WHERE prompt IS NOT NULL")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows.flatten() {
                let tags = prompt_tags_vec(&row.1);
                for tag in &tags {
                    *counts.entry(tag.clone()).or_insert(0) += 1;
                }
                per_image.push((row.0, tags));
            }
        }

        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM tag_counts", [])?;
        tx.execute("DELETE FROM image_tags", [])?;
        {
            let mut ins_count =
                tx.prepare("INSERT OR REPLACE INTO tag_counts (tag, count) VALUES (?1, ?2)")?;
            for (tag, count) in &counts {
                ins_count.execute(params![tag, count])?;
            }
            let mut ins_tag =
                tx.prepare("INSERT OR IGNORE INTO image_tags (image_id, tag) VALUES (?1, ?2)")?;
            for (image_id, tags) in &per_image {
                for tag in tags {
                    ins_tag.execute(params![image_id, tag])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Batched lookup of `tag_counts` for `tags` (`COLLATE NOCASE`, keyed lowercase).
    pub fn get_tag_counts_for(&self, tags: &[String]) -> Result<HashMap<String, u32>> {
        let mut map = HashMap::new();
        if tags.is_empty() {
            return Ok(map);
        }
        let clean: Vec<String> = tags
            .iter()
            .map(|t| t.trim().to_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        for chunk in clean.chunks(SQL_BATCH_CHUNK) {
            let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT tag, count FROM tag_counts WHERE tag IN ({placeholders}) COLLATE NOCASE"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?;
            for row in rows.flatten() {
                map.insert(row.0.to_lowercase(), row.1.max(0) as u32);
            }
        }
        Ok(map)
    }

    /// Read all tag counts as a HashMap.
    pub fn get_tag_counts(&self) -> Result<HashMap<String, u32>> {
        let mut stmt = self.conn.prepare("SELECT tag, count FROM tag_counts")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut map = HashMap::new();
        for row in rows.flatten() {
            map.insert(row.0.to_lowercase(), row.1.max(0) as u32);
        }
        Ok(map)
    }

    // ---- image CRUD ----

    /// Write or update rows for `data`, maintaining `images`, `image_prompts`, `image_raw`,
    /// `image_tags`, `tag_counts`, and `image_fts` in one transaction with zero N+1 queries.
    pub fn insert_images_batch(&mut self, data: Vec<(&ImageInfo, ImageMetadata)>) -> Result<()> {
        let with_dims: Vec<(&ImageInfo, ImageMetadata, u32, u32)> = data
            .into_iter()
            .map(|(info, meta)| (info, meta, 0u32, 0u32))
            .collect();
        self.insert_images_batch_with_dims(with_dims)
    }

    /// Same as [`Self::insert_images_batch`], also recording pixel `(width, height)`.
    pub fn insert_images_batch_with_dims(
        &mut self,
        data: Vec<(&ImageInfo, ImageMetadata, u32, u32)>,
    ) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }

        let norm_paths: Vec<String> = data
            .iter()
            .map(|(info, _, _, _)| normalize_path(&info.path))
            .collect();

        // Pre-fetch existing `(id, path, prompt)` in chunks of 500 — zero N+1 selects.
        let mut existing: HashMap<String, (i64, Option<String>)> =
            HashMap::with_capacity(norm_paths.len());
        for chunk in norm_paths.chunks(SQL_BATCH_CHUNK) {
            let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT i.id, i.path, p.prompt
                 FROM images i
                 LEFT JOIN image_prompts p ON p.image_id = i.id
                 WHERE i.path IN ({placeholders}) COLLATE NOCASE"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?;
            for row in rows.flatten() {
                existing.insert(normalize_path(&row.1).to_lowercase(), (row.0, row.2));
            }
        }

        let tx = self.conn.transaction()?;
        let mut delta: HashMap<String, i64> = HashMap::new();
        {
            let mut upsert_img = tx.prepare_cached(
                "INSERT INTO images
                 (path, name, folder, mtime, size, width, height, batch_key, model, sampler,
                  steps, cfg, seed, has_metadata, has_enhanced, is_nsfw, prompt_summary, negative_summary)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 0, ?16, ?17)
                 ON CONFLICT(path) DO UPDATE SET
                    path = excluded.path,
                    name = excluded.name,
                    folder = excluded.folder,
                    mtime = excluded.mtime,
                    size = excluded.size,
                    width = CASE WHEN excluded.width > 0 THEN excluded.width ELSE images.width END,
                    height = CASE WHEN excluded.height > 0 THEN excluded.height ELSE images.height END,
                    batch_key = excluded.batch_key,
                    model = excluded.model,
                    sampler = excluded.sampler,
                    steps = excluded.steps,
                    cfg = excluded.cfg,
                    seed = excluded.seed,
                    has_metadata = excluded.has_metadata,
                    has_enhanced = excluded.has_enhanced,
                    prompt_summary = excluded.prompt_summary,
                    negative_summary = excluded.negative_summary
                 RETURNING id",
            )?;
            let mut upsert_prompts = tx.prepare_cached(
                "INSERT INTO image_prompts (image_id, prompt, negative_prompt, enhanced_prompt)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(image_id) DO UPDATE SET
                    prompt = excluded.prompt,
                    negative_prompt = excluded.negative_prompt,
                    enhanced_prompt = excluded.enhanced_prompt",
            )?;
            let mut delete_prompts =
                tx.prepare_cached("DELETE FROM image_prompts WHERE image_id = ?1")?;
            let mut upsert_raw = tx.prepare_cached(
                "INSERT INTO image_raw (image_id, raw_metadata) VALUES (?1, ?2)
                 ON CONFLICT(image_id) DO UPDATE SET raw_metadata = excluded.raw_metadata",
            )?;
            let mut delete_raw = tx.prepare_cached("DELETE FROM image_raw WHERE image_id = ?1")?;
            let mut delete_tags =
                tx.prepare_cached("DELETE FROM image_tags WHERE image_id = ?1")?;
            let mut insert_tag = tx.prepare_cached(
                "INSERT OR IGNORE INTO image_tags (image_id, tag) VALUES (?1, ?2)",
            )?;
            let mut delete_fts = tx.prepare_cached("DELETE FROM image_fts WHERE rowid = ?1")?;
            let mut insert_fts = tx.prepare_cached(
                "INSERT INTO image_fts (rowid, name, prompt, negative_prompt) VALUES (?1, ?2, ?3, ?4)",
            )?;

            for ((info, meta, width, height), norm_path) in data.iter().zip(norm_paths.iter()) {
                let folder = parent_folder_scope(norm_path);
                let norm_lower = norm_path.to_lowercase();
                let b_key = meta.prompt.as_deref().map_or(0, prompt_key) as i64;
                let has_meta = i64::from(has_any_metadata(meta));
                let has_enh = i64::from(
                    meta.enhanced_prompt
                        .as_deref()
                        .is_some_and(|s| !s.is_empty()),
                );
                let p_sum = truncate_summary(meta.prompt.as_deref());
                let n_sum = truncate_summary(meta.negative_prompt.as_deref());

                let image_id: i64 = upsert_img.query_row(
                    params![
                        norm_path,
                        info.name,
                        folder,
                        info.mtime as i64,
                        info.size as i64,
                        *width as i64,
                        *height as i64,
                        b_key,
                        meta.model,
                        meta.sampler,
                        meta.steps,
                        meta.cfg,
                        meta.seed.map(|s| s as i64),
                        has_meta,
                        has_enh,
                        p_sum,
                        n_sum,
                    ],
                    |r| r.get(0),
                )?;

                let old_entry = existing.get(&norm_lower).cloned();
                let old_prompt = old_entry.as_ref().and_then(|(_, p)| p.clone());
                let existed = old_entry.is_some();

                if meta.prompt.is_some()
                    || meta.negative_prompt.is_some()
                    || meta.enhanced_prompt.is_some()
                {
                    upsert_prompts.execute(params![
                        image_id,
                        meta.prompt,
                        meta.negative_prompt,
                        meta.enhanced_prompt,
                    ])?;
                } else if existed {
                    delete_prompts.execute(params![image_id])?;
                }

                if !meta.raw.is_empty() {
                    upsert_raw.execute(params![image_id, meta.raw])?;
                } else if existed {
                    delete_raw.execute(params![image_id])?;
                }

                if !existed || old_prompt != meta.prompt {
                    tally(&mut delta, old_prompt.as_deref(), -1);
                    tally(&mut delta, meta.prompt.as_deref(), 1);
                    if existed {
                        delete_tags.execute(params![image_id])?;
                    }
                    if let Some(ref p) = meta.prompt {
                        for tag in prompt_tags_vec(p) {
                            insert_tag.execute(params![image_id, tag])?;
                        }
                    }
                }

                if existed {
                    delete_fts.execute(params![image_id])?;
                }
                insert_fts.execute(params![
                    image_id,
                    info.name,
                    meta.prompt.as_deref().unwrap_or(""),
                    meta.negative_prompt.as_deref().unwrap_or(""),
                ])?;

                existing.insert(norm_lower, (image_id, meta.prompt.clone()));
            }
        }

        apply_tag_deltas(&tx, &delta)?;
        tx.commit()?;
        wrote();
        Ok(())
    }

    pub fn insert_image(&mut self, info: &ImageInfo, meta: &ImageMetadata) -> Result<()> {
        self.insert_images_batch(vec![(info, meta.clone())])
    }

    pub fn delete_image(&self, path: &str) -> Result<()> {
        self.delete_images(&[path.to_string()])
    }

    pub fn delete_images(&self, paths: &[String]) -> Result<()> {
        self.follow_moves(&[], paths)
    }

    pub fn update_image_path(&self, old_path: &str, new_path: &str) -> Result<()> {
        self.follow_moves(&[(old_path.to_string(), new_path.to_string())], &[])
    }

    /// Apply deleted paths (`gone`) and file renames (`moves`) in one transaction.
    /// Moving preserves `images.id`, keeping `image_prompts`, `image_raw`, and `image_tags` intact!
    pub fn follow_moves(&self, moves: &[(String, String)], gone: &[String]) -> Result<()> {
        if moves.is_empty() && gone.is_empty() {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        let mut delta: HashMap<String, i64> = HashMap::new();

        if !gone.is_empty() {
            let norm_gone: Vec<String> = gone.iter().map(|p| normalize_path(p)).collect();
            forget_rows_batch(&tx, &norm_gone, &mut delta)?;
        }

        for (from, to) in moves {
            let from_norm = normalize_path(from);
            let to_norm = normalize_path(to);
            if from_norm == to_norm {
                continue;
            }
            // Clear any stale row occupying `to_norm` (if different from `from_norm`).
            let src_id: Option<i64> = tx
                .prepare_cached("SELECT id FROM images WHERE path = ?1 COLLATE NOCASE")?
                .query_row(params![from_norm], |r| r.get(0))
                .optional()?;
            let dst_row: Option<(i64, Option<String>)> = tx
                .prepare_cached(
                    "SELECT i.id, p.prompt FROM images i
                     LEFT JOIN image_prompts p ON p.image_id = i.id
                     WHERE i.path = ?1 COLLATE NOCASE",
                )?
                .query_row(params![to_norm], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;

            if let Some((dst_id, dst_prompt)) = dst_row {
                if Some(dst_id) != src_id {
                    tally(&mut delta, dst_prompt.as_deref(), -1);
                    tx.prepare_cached("DELETE FROM image_fts WHERE rowid = ?1")?
                        .execute(params![dst_id])?;
                    tx.prepare_cached("DELETE FROM images WHERE id = ?1")?
                        .execute(params![dst_id])?;
                }
            }

            if let Some(id) = src_id {
                let new_folder = parent_folder_scope(&to_norm);
                let new_name = to_norm.rsplit('/').next().unwrap_or_default().to_string();
                tx.prepare_cached(
                    "UPDATE images SET path = ?1, name = ?2, folder = ?3 WHERE id = ?4",
                )?
                .execute(params![to_norm, new_name, new_folder, id])?;

                let (prompt, neg): (Option<String>, Option<String>) = tx
                    .prepare_cached(
                        "SELECT prompt, negative_prompt FROM image_prompts WHERE image_id = ?1",
                    )?
                    .query_row(params![id], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?
                    .unwrap_or((None, None));
                tx.prepare_cached("DELETE FROM image_fts WHERE rowid = ?1")?
                    .execute(params![id])?;
                tx.prepare_cached(
                    "INSERT INTO image_fts (rowid, name, prompt, negative_prompt) VALUES (?1, ?2, ?3, ?4)",
                )?
                .execute(params![
                    id,
                    new_name,
                    prompt.as_deref().unwrap_or(""),
                    neg.as_deref().unwrap_or(""),
                ])?;
            }
        }

        apply_tag_deltas(&tx, &delta)?;
        tx.commit()?;
        wrote();
        Ok(())
    }

    // ---- Queries ----

    pub fn get_all_paths_in_folder(&self, folder: &str, recursive: bool) -> Result<Vec<String>> {
        let mut sql = "SELECT i.path FROM images i WHERE ".to_string();
        let mut params = Vec::new();
        push_folder_scope_params(&mut sql, &mut params, folder, recursive);

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| row.get(0))?;
        rows.collect()
    }

    pub fn get_enhanced_prompts_by_paths(
        &self,
        paths: &[String],
    ) -> Result<HashMap<String, String>> {
        let mut out = HashMap::new();
        if paths.is_empty() {
            return Ok(out);
        }
        let clean: Vec<String> = paths.iter().map(|p| normalize_path(p)).collect();
        for chunk in clean.chunks(SQL_BATCH_CHUNK) {
            let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT i.path, p.enhanced_prompt
                 FROM images i
                 INNER JOIN image_prompts p ON p.image_id = i.id
                 WHERE i.path IN ({placeholders}) COLLATE NOCASE
                   AND i.has_enhanced = 1
                   AND p.enhanced_prompt IS NOT NULL
                   AND p.enhanced_prompt <> ''"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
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
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let clean: Vec<String> = paths.iter().map(|p| normalize_path(p)).collect();
        let mut results = Vec::new();
        for chunk in clean.chunks(SQL_BATCH_CHUNK) {
            let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT i.path, i.name, i.mtime, i.size, p.prompt, p.negative_prompt
                 FROM images i
                 LEFT JOIN image_prompts p ON p.image_id = i.id
                 WHERE i.path IN ({placeholders}) COLLATE NOCASE"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                Ok(ImageInfoWithTags {
                    path: row.get(0)?,
                    name: row.get(1)?,
                    mtime: row.get::<_, i64>(2)? as u64,
                    size: row.get::<_, i64>(3)? as u64,
                    prompt: row.get(4)?,
                    negative_prompt: row.get(5)?,
                })
            })?;
            for img in rows {
                results.push(img?);
            }
        }
        Ok(results)
    }

    pub fn get_all_images_with_tags(
        &self,
        root_folder: &str,
        recursive: bool,
    ) -> Result<Vec<ImageInfoWithTags>> {
        let mut sql = "SELECT i.path, i.name, i.mtime, i.size, p.prompt, p.negative_prompt
                       FROM images i
                       LEFT JOIN image_prompts p ON p.image_id = i.id
                       WHERE "
            .to_string();
        let mut params = Vec::new();
        push_folder_scope_params(&mut sql, &mut params, root_folder, recursive);

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
            Ok(ImageInfoWithTags {
                path: row.get(0)?,
                name: row.get(1)?,
                mtime: row.get::<_, i64>(2)? as u64,
                size: row.get::<_, i64>(3)? as u64,
                prompt: row.get(4)?,
                negative_prompt: row.get(5)?,
            })
        })?;
        rows.collect()
    }

    /// Batched count of direct images per subfolder (`GROUP BY folder COLLATE NOCASE`, zero N+1).
    pub fn get_subfolder_counts(&self, subfolders: Vec<String>) -> Result<HashMap<String, i64>> {
        let mut counts = HashMap::new();
        if subfolders.is_empty() {
            return Ok(counts);
        }

        let norm_pairs: Vec<(String, String)> = subfolders
            .iter()
            .map(|s| (s.clone(), normalize_folder_scope(s)))
            .collect();
        let norm_list: Vec<String> = norm_pairs.iter().map(|(_, n)| n.clone()).collect();

        let mut by_norm: HashMap<String, i64> = HashMap::new();
        for chunk in norm_list.chunks(SQL_BATCH_CHUNK) {
            let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT folder, COUNT(*) FROM images
                 WHERE folder IN ({placeholders}) COLLATE NOCASE
                 GROUP BY folder COLLATE NOCASE"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?;
            for r in rows.flatten() {
                by_norm.insert(normalize_folder_scope(&r.0).to_lowercase(), r.1);
            }
        }

        for (orig, norm) in norm_pairs {
            let count = by_norm.get(&norm.to_lowercase()).copied().unwrap_or(0);
            counts.insert(orig, count);
        }
        Ok(counts)
    }

    pub fn get_images_in_folder_fast(
        &self,
        folder: &str,
        recursive: bool,
    ) -> Result<Vec<ImageInfo>> {
        let mut sql = "SELECT i.path, i.name, i.mtime, i.size FROM images i WHERE ".to_string();
        let mut params = Vec::new();
        push_folder_scope_params(&mut sql, &mut params, folder, recursive);

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
            Ok(ImageInfo {
                path: row.get(0)?,
                name: row.get(1)?,
                mtime: row.get::<_, i64>(2)? as u64,
                size: row.get::<_, i64>(3)? as u64,
            })
        })?;
        rows.collect()
    }

    pub fn get_folder_stats(
        &self,
        folder: &str,
        recursive: bool,
    ) -> Result<HashMap<String, (u64, u64)>> {
        let mut sql = "SELECT i.path, i.mtime, i.size FROM images i WHERE ".to_string();
        let mut params = Vec::new();
        push_folder_scope_params(&mut sql, &mut params, folder, recursive);

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)? as u64,
                row.get::<_, i64>(2)? as u64,
            ))
        })?;

        let mut stats = HashMap::new();
        for r in rows.flatten() {
            stats.insert(r.0, (r.1, r.2));
        }
        Ok(stats)
    }

    pub fn get_all_prompts(&self, folder: &str, recursive: bool) -> Result<Vec<String>> {
        let mut sql = "SELECT p.prompt
                       FROM images i
                       INNER JOIN image_prompts p ON p.image_id = i.id
                       WHERE "
            .to_string();
        let mut params = Vec::new();
        push_folder_scope_params(&mut sql, &mut params, folder, recursive);
        sql.push_str(" AND p.prompt IS NOT NULL");

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
            row.get::<_, String>(0)
        })?;
        let mut results = Vec::new();
        for r in rows.flatten() {
            results.push(r);
        }
        Ok(results)
    }

    pub fn get_prompts_by_paths(&self, paths: &[String]) -> Result<Vec<String>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let clean: Vec<String> = paths.iter().map(|p| normalize_path(p)).collect();
        let mut results = Vec::new();
        for chunk in clean.chunks(SQL_BATCH_CHUNK) {
            let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT p.prompt
                 FROM images i
                 INNER JOIN image_prompts p ON p.image_id = i.id
                 WHERE i.path IN ({placeholders}) COLLATE NOCASE
                   AND p.prompt IS NOT NULL"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                row.get::<_, String>(0)
            })?;
            for p in rows.flatten() {
                results.push(p);
            }
        }
        Ok(results)
    }

    /// Read pre-computed `images.batch_key` directly in path order without touching `image_prompts`.
    pub fn get_batch_keys(&self, paths: &[String]) -> Result<Vec<u32>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let clean: Vec<String> = paths.iter().map(|p| normalize_path(p)).collect();
        let mut map: HashMap<String, u32> = HashMap::with_capacity(clean.len());
        for chunk in clean.chunks(SQL_BATCH_CHUNK) {
            let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT path, batch_key FROM images WHERE path IN ({placeholders}) COLLATE NOCASE"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?;
            for row in rows.flatten() {
                map.insert(normalize_path(&row.0).to_lowercase(), row.1.max(0) as u32);
            }
        }
        Ok(clean
            .iter()
            .map(|p| map.get(&p.to_lowercase()).copied().unwrap_or(0))
            .collect())
    }

    /// Read `(batch_key, width, height)` in path order in a single batched index query.
    pub fn get_image_layout_meta(&self, paths: &[String]) -> Result<Vec<(u32, u32, u32)>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let clean: Vec<String> = paths.iter().map(|p| normalize_path(p)).collect();
        let mut map: HashMap<String, (u32, u32, u32)> = HashMap::with_capacity(clean.len());
        for chunk in clean.chunks(SQL_BATCH_CHUNK) {
            let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT path, batch_key, width, height FROM images WHERE path IN ({placeholders}) COLLATE NOCASE"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?;
            for row in rows.flatten() {
                map.insert(
                    normalize_path(&row.0).to_lowercase(),
                    (
                        row.1.max(0) as u32,
                        row.2.max(0) as u32,
                        row.3.max(0) as u32,
                    ),
                );
            }
        }
        Ok(clean
            .iter()
            .map(|p| map.get(&p.to_lowercase()).copied().unwrap_or((0, 0, 0)))
            .collect())
    }

    pub fn get_prompts_map_exact(
        &self,
        paths: &[String],
    ) -> Result<HashMap<String, Option<String>>> {
        let mut results = HashMap::new();
        if paths.is_empty() {
            return Ok(results);
        }
        let clean: Vec<String> = paths.iter().map(|p| normalize_path(p)).collect();
        for chunk in clean.chunks(SQL_BATCH_CHUNK) {
            let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT i.path, p.prompt
                 FROM images i
                 LEFT JOIN image_prompts p ON p.image_id = i.id
                 WHERE i.path IN ({placeholders}) COLLATE NOCASE"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })?;
            for row in rows.flatten() {
                results.insert(row.0, row.1);
            }
        }
        Ok(results)
    }

    pub fn search(&self, folder: &str, query: &str) -> Result<Vec<ImageInfo>> {
        let normalized_folder = normalize_folder_scope(folder);
        let mut where_sql = "i.folder = ?1 COLLATE NOCASE".to_string();
        let mut params = vec![normalized_folder];
        let needs_prompts = append_fts_and_short_filters(&mut where_sql, &mut params, query);
        let join_sql = if needs_prompts {
            "LEFT JOIN image_prompts p ON p.image_id = i.id"
        } else {
            ""
        };
        let sql = format!(
            "SELECT i.path, i.name, i.mtime, i.size
             FROM images i
             {join_sql}
             WHERE {where_sql}
             ORDER BY i.mtime DESC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
            Ok(ImageInfo {
                path: row.get(0)?,
                name: row.get(1)?,
                mtime: row.get::<_, i64>(2)? as u64,
                size: row.get::<_, i64>(3)? as u64,
            })
        })?;
        rows.collect()
    }

    pub fn get_indexed_stats(&self, path: &str) -> Result<Option<(u64, u64)>> {
        let norm = normalize_path(path);
        self.conn
            .prepare_cached("SELECT mtime, size FROM images WHERE path = ?1 COLLATE NOCASE")?
            .query_row(params![norm], |r| {
                Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64))
            })
            .optional()
    }

    pub fn get_indexed_stats_batch(&self, paths: &[String]) -> Result<HashMap<String, (u64, u64)>> {
        let mut stats = HashMap::new();
        if paths.is_empty() {
            return Ok(stats);
        }
        let clean: Vec<String> = paths.iter().map(|p| normalize_path(p)).collect();
        for chunk in clean.chunks(SQL_BATCH_CHUNK) {
            let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT path, mtime, size FROM images WHERE path IN ({placeholders}) COLLATE NOCASE"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)? as u64,
                    row.get::<_, i64>(2)? as u64,
                ))
            })?;
            for r in rows.flatten() {
                stats.insert(r.0, (r.1, r.2));
            }
        }
        Ok(stats)
    }

    pub fn get_indexed_mtime(&self, path: &str) -> Result<Option<u64>> {
        let norm = normalize_path(path);
        self.conn
            .prepare_cached("SELECT mtime FROM images WHERE path = ?1 COLLATE NOCASE")?
            .query_row(params![norm], |r| Ok(r.get::<_, i64>(0)? as u64))
            .optional()
    }

    pub fn get_folder_prompts(&self, folder: &str) -> Result<HashMap<String, Option<String>>> {
        let normalized_folder = normalize_folder_scope(folder);
        let mut stmt = self.conn.prepare(
            "SELECT i.path, p.prompt
             FROM images i
             LEFT JOIN image_prompts p ON p.image_id = i.id
             WHERE i.folder = ?1 COLLATE NOCASE",
        )?;
        let rows = stmt.query_map(params![normalized_folder], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        let mut prompts = HashMap::new();
        for row in rows {
            let (path, prompt) = row?;
            prompts.insert(path, prompt);
        }
        Ok(prompts)
    }

    pub fn get_distinct_models(&self, folder: &str) -> Result<Vec<String>> {
        let mut sql = "SELECT DISTINCT i.model FROM images i WHERE ".to_string();
        let mut params = Vec::new();
        push_folder_scope_params(&mut sql, &mut params, folder, true);
        sql.push_str(" AND i.model IS NOT NULL AND i.model != '' ORDER BY i.model");

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| row.get(0))?;
        rows.collect()
    }

    pub fn get_distinct_samplers(&self, folder: &str) -> Result<Vec<String>> {
        let mut sql = "SELECT DISTINCT i.sampler FROM images i WHERE ".to_string();
        let mut params = Vec::new();
        push_folder_scope_params(&mut sql, &mut params, folder, true);
        sql.push_str(" AND i.sampler IS NOT NULL AND i.sampler != '' ORDER BY i.sampler");

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| row.get(0))?;
        rows.collect()
    }

    pub fn search_advanced(
        &self,
        folder: &str,
        query: &str,
        model: &str,
        sampler: &str,
        sort_method: SortMethod,
        recursive: bool,
    ) -> Result<Vec<ImageInfo>> {
        let mut where_sql = String::new();
        let mut params = Vec::new();
        push_folder_scope_params(&mut where_sql, &mut params, folder, recursive);

        let needs_prompts = append_fts_and_short_filters(&mut where_sql, &mut params, query);

        if !model.is_empty() {
            let idx = params.len() + 1;
            where_sql.push_str(&format!(" AND i.model = ?{idx} COLLATE NOCASE"));
            params.push(model.to_string());
        }
        if !sampler.is_empty() {
            let idx = params.len() + 1;
            where_sql.push_str(&format!(" AND i.sampler = ?{idx} COLLATE NOCASE"));
            params.push(sampler.to_string());
        }

        let join_sql = if needs_prompts {
            "LEFT JOIN image_prompts p ON p.image_id = i.id"
        } else {
            ""
        };
        let order_by = sort_order_clause(sort_method);
        let sql = format!(
            "SELECT i.path, i.name, i.mtime, i.size
             FROM images i
             {join_sql}
             WHERE {where_sql}
             {order_by}"
        );

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
            Ok(ImageInfo {
                path: row.get(0)?,
                name: row.get(1)?,
                mtime: row.get::<_, i64>(2)? as u64,
                size: row.get::<_, i64>(3)? as u64,
            })
        })?;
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

        let mut where_sql = "(".to_string();
        let mut params = Vec::new();
        for (i, folder) in folders.iter().enumerate() {
            if i > 0 {
                where_sql.push_str(" OR ");
            }
            push_path_scope_params(&mut where_sql, &mut params, folder);
        }
        where_sql.push(')');

        let needs_prompts = append_fts_and_short_filters(&mut where_sql, &mut params, query);

        if !model.is_empty() {
            let idx = params.len() + 1;
            where_sql.push_str(&format!(" AND i.model = ?{idx} COLLATE NOCASE"));
            params.push(model.to_string());
        }
        if !sampler.is_empty() {
            let idx = params.len() + 1;
            where_sql.push_str(&format!(" AND i.sampler = ?{idx} COLLATE NOCASE"));
            params.push(sampler.to_string());
        }

        let join_sql = if needs_prompts {
            "LEFT JOIN image_prompts p ON p.image_id = i.id"
        } else {
            ""
        };
        let order_by = sort_order_clause(sort_method);
        let sql = format!(
            "SELECT i.path, i.name, i.mtime, i.size
             FROM images i
             {join_sql}
             WHERE {where_sql}
             {order_by}"
        );

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
            Ok(ImageInfo {
                path: row.get(0)?,
                name: row.get(1)?,
                mtime: row.get::<_, i64>(2)? as u64,
                size: row.get::<_, i64>(3)? as u64,
            })
        })?;
        rows.collect()
    }

    /// Indexed similarity search using `image_tags` joins (`WITHOUT ROWID`) under `auth_folders`.
    /// Replaces raw SQL `LIKE` + Rust re-tokenization.
    pub fn search_similar_candidates(
        &self,
        auth_folders: &[String],
        selected_tags: &[String],
    ) -> Result<Vec<ImageInfo>> {
        if auth_folders.is_empty() || selected_tags.is_empty() {
            return Ok(Vec::new());
        }

        let mut seen = HashSet::new();
        let mut clean_tags = Vec::with_capacity(selected_tags.len());
        for t in selected_tags {
            let lower = t.trim().to_lowercase();
            if !lower.is_empty() && seen.insert(lower.clone()) {
                clean_tags.push(lower);
            }
        }
        if clean_tags.is_empty() {
            return Ok(Vec::new());
        }

        let mut joins = String::new();
        let mut params = Vec::new();
        for (idx, tag) in clean_tags.iter().enumerate() {
            let p_idx = params.len() + 1;
            joins.push_str(&format!(
                " INNER JOIN image_tags t{idx} ON t{idx}.image_id = i.id AND t{idx}.tag = ?{p_idx} COLLATE NOCASE"
            ));
            params.push(tag.clone());
        }

        let mut where_sql = "(".to_string();
        for (i, folder) in auth_folders.iter().enumerate() {
            if i > 0 {
                where_sql.push_str(" OR ");
            }
            push_path_scope_params(&mut where_sql, &mut params, folder);
        }
        where_sql.push(')');

        let sql = format!(
            "SELECT i.path, i.name, i.mtime, i.size
             FROM images i
             {joins}
             WHERE {where_sql}
             ORDER BY i.mtime DESC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), |row| {
            Ok(ImageInfo {
                path: row.get(0)?,
                name: row.get(1)?,
                mtime: row.get::<_, i64>(2)? as u64,
                size: row.get::<_, i64>(3)? as u64,
            })
        })?;
        rows.collect()
    }

    /// Prompts for many paths at once, keyed by lower-cased normalized forward-slash path.
    pub fn get_prompts_map(&self, paths: &[String]) -> Result<HashMap<String, Option<String>>> {
        let mut results = HashMap::with_capacity(paths.len());
        if paths.is_empty() {
            return Ok(results);
        }
        let clean: Vec<String> = paths.iter().map(|p| normalize_path(p)).collect();
        for chunk in clean.chunks(SQL_BATCH_CHUNK) {
            let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT i.path, p.prompt
                 FROM images i
                 LEFT JOIN image_prompts p ON p.image_id = i.id
                 WHERE i.path IN ({placeholders}) COLLATE NOCASE"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })?;
            for row in rows.flatten() {
                results.insert(normalize_path(&row.0).to_lowercase(), row.1);
            }
        }
        Ok(results)
    }

    pub fn get_metadata(&self, path: &str) -> Result<Option<ImageMetadata>> {
        let normalized_path = normalize_path(path);
        let mut stmt = self.conn.prepare_cached(
            "SELECT p.prompt, p.negative_prompt, i.steps, i.sampler, i.cfg, i.seed, i.model,
                    COALESCE(r.raw_metadata, ''), p.enhanced_prompt
             FROM images i
             LEFT JOIN image_prompts p ON p.image_id = i.id
             LEFT JOIN image_raw r ON r.image_id = i.id
             WHERE i.path = ?1 COLLATE NOCASE",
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

fn forget_rows_batch(
    conn: &Connection,
    norm_paths: &[String],
    delta: &mut HashMap<String, i64>,
) -> Result<()> {
    for chunk in norm_paths.chunks(SQL_BATCH_CHUNK) {
        let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sel_sql = format!(
            "SELECT i.id, p.prompt
             FROM images i
             LEFT JOIN image_prompts p ON p.image_id = i.id
             WHERE i.path IN ({placeholders}) COLLATE NOCASE"
        );
        let mut ids: Vec<i64> = Vec::new();
        {
            let mut stmt = conn.prepare(&sel_sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
            })?;
            for row in rows.flatten() {
                ids.push(row.0);
                tally(delta, row.1.as_deref(), -1);
            }
        }
        if ids.is_empty() {
            continue;
        }
        for id_chunk in ids.chunks(SQL_BATCH_CHUNK) {
            let id_ph: String = id_chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            conn.prepare(&format!("DELETE FROM image_fts WHERE rowid IN ({id_ph})"))?
                .execute(rusqlite::params_from_iter(id_chunk.iter()))?;
            conn.prepare(&format!("DELETE FROM images WHERE id IN ({id_ph})"))?
                .execute(rusqlite::params_from_iter(id_chunk.iter()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod enhanced_prompt_tests {
    use super::*;
    use tempfile::tempdir;

    fn info(path: &str) -> ImageInfo {
        ImageInfo {
            path: path.to_string(),
            name: path.rsplit('/').next().unwrap().to_string(),
            mtime: 1,
            size: 1,
        }
    }

    fn db_with(rows: &[(&str, Option<&str>)]) -> DB {
        let dir = tempdir().unwrap();
        let mut db = DB::open(&dir.path().join("t.db")).unwrap();
        let items: Vec<(ImageInfo, ImageMetadata)> = rows
            .iter()
            .map(|(path, enhanced)| {
                (
                    info(path),
                    ImageMetadata {
                        prompt: Some("plain".to_string()),
                        enhanced_prompt: enhanced.map(|s| s.to_string()),
                        ..Default::default()
                    },
                )
            })
            .collect();
        let batch: Vec<(&ImageInfo, ImageMetadata)> =
            items.iter().map(|(i, m)| (i, m.clone())).collect();
        db.insert_images_batch(batch).unwrap();
        std::mem::forget(dir);
        db
    }

    #[test]
    fn returns_only_paths_with_enhancer_output() {
        let db = db_with(&[
            ("C:/a.png", Some("1girl, \nsmile")),
            ("C:/b.png", None),
            ("C:/c.png", Some("")),
        ]);
        let got = db
            .get_enhanced_prompts_by_paths(&[
                "C:/a.png".to_string(),
                "C:/b.png".to_string(),
                "C:/c.png".to_string(),
            ])
            .unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(
            got.get("C:/a.png").map(String::as_str),
            Some("1girl, \nsmile")
        );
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

    fn fixture() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute(
            "CREATE TABLE images (path TEXT PRIMARY KEY, folder TEXT)",
            [],
        )
        .unwrap();
        for folder in [
            "C:/out/day",
            "C:/out/day/sub",
            "C:/out/day/sub/deep",
            "C:/out/day-old",
            "C:/out/day.bak",
            "C:/out/day 2",
            "C:/out/day0",
            "C:/out/DAY/upper",
            "C:/out/other",
            "C:/",
            "/",
            "//nas/share",
            "//nas/share/sub",
            "//nas/share2",
        ] {
            let p = if folder.ends_with('/') {
                format!("{folder}x.png")
            } else {
                format!("{folder}/x.png")
            };
            conn.execute(
                "INSERT INTO images (path, folder) VALUES (?1, ?2)",
                params![p, folder],
            )
            .unwrap();
        }
        conn
    }

    fn matched_folder(conn: &Connection, scope: &str, recursive: bool) -> Vec<String> {
        let mut sql = "SELECT i.folder FROM images i WHERE ".to_string();
        let mut params = Vec::new();
        push_folder_scope_params(&mut sql, &mut params, scope, recursive);
        sql.push_str(" ORDER BY i.folder");
        let mut stmt = conn.prepare(&sql).unwrap();
        let mut out: Vec<String> = stmt
            .query_map(rusqlite::params_from_iter(params.iter()), |r| r.get(0))
            .unwrap()
            .filter_map(|r| r.ok())
            .collect();
        out.sort();
        out
    }

    #[test]
    fn recursive_scope_matches_the_folder_and_its_descendants_only() {
        let conn = fixture();
        let got = matched_folder(&conn, "C:/out/day", true);
        assert_eq!(
            got,
            vec![
                "C:/out/DAY/upper".to_string(),
                "C:/out/day".to_string(),
                "C:/out/day/sub".to_string(),
                "C:/out/day/sub/deep".to_string(),
            ],
            "siblings sharing the prefix must not be swept in"
        );
    }

    #[test]
    fn recursive_scope_agrees_with_the_like_spelling_it_replaced() {
        let conn = fixture();
        let old = "(folder = ?1 COLLATE NOCASE OR folder LIKE ?1 || '/%' COLLATE NOCASE)";
        for folder in ["C:/out/day", "C:/out", "C:/out/day0", "C:/out/missing"] {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT folder FROM images WHERE {old} ORDER BY folder"
                ))
                .unwrap();
            let mut expected: Vec<String> = stmt
                .query_map([folder], |r| r.get(0))
                .unwrap()
                .filter_map(|r| r.ok())
                .collect();
            expected.sort();
            assert_eq!(
                matched_folder(&conn, folder, true),
                expected,
                "disagreement for {folder}"
            );
        }
    }

    #[test]
    fn flat_scope_takes_the_folder_alone() {
        let conn = fixture();
        assert_eq!(
            matched_folder(&conn, "C:/out/day", false),
            vec!["C:/out/day".to_string()]
        );
    }

    #[test]
    fn path_scope_agrees_with_the_like_spelling_it_replaced() {
        let conn = fixture();
        let mut sql = "SELECT i.path FROM images i WHERE ".to_string();
        let mut params = Vec::new();
        push_path_scope_params(&mut sql, &mut params, "C:/out/day");
        sql.push_str(" ORDER BY i.path");
        let mut stmt = conn.prepare(&sql).unwrap();
        let mut got: Vec<String> = stmt
            .query_map(rusqlite::params_from_iter(params.iter()), |r| r.get(0))
            .unwrap()
            .filter_map(|r| r.ok())
            .collect();
        got.sort();

        let mut old_stmt = conn
            .prepare("SELECT path FROM images WHERE (path LIKE ?1 || '/%' COLLATE NOCASE OR path = ?1 COLLATE NOCASE) ORDER BY path")
            .unwrap();
        let mut expected: Vec<String> = old_stmt
            .query_map(["C:/out/day"], |r| r.get(0))
            .unwrap()
            .filter_map(|r| r.ok())
            .collect();
        expected.sort();

        assert_eq!(got, expected);
    }

    #[test]
    fn drive_root_unix_root_and_unc_scopes_work_without_truncation() {
        let conn = fixture();
        let c_flat = matched_folder(&conn, "C:/", false);
        assert_eq!(c_flat, vec!["C:/".to_string()]);
        let c_rec = matched_folder(&conn, r"C:\", true);
        assert!(c_rec.contains(&"C:/".to_string()));
        assert!(c_rec.contains(&"C:/out/day".to_string()));
        assert!(!c_rec.contains(&"/".to_string()));

        let unc_rec = matched_folder(&conn, "//nas/share/", true);
        assert_eq!(
            unc_rec,
            vec!["//nas/share".to_string(), "//nas/share/sub".to_string()]
        );

        let unix_flat = matched_folder(&conn, "/", false);
        assert_eq!(unix_flat, vec!["/".to_string()]);
    }

    #[test]
    fn empty_scope_matches_no_unix_unc_or_windows_folders() {
        let conn = fixture();
        assert!(matched_folder(&conn, "", true).is_empty());
        assert!(matched_folder(&conn, "", false).is_empty());
    }
}

#[cfg(test)]
mod tag_count_and_v3_tests {
    use super::*;
    use tempfile::tempdir;

    fn info(path: &str) -> ImageInfo {
        ImageInfo {
            path: path.to_string(),
            name: path.rsplit('/').next().unwrap().to_string(),
            mtime: 1,
            size: 1,
        }
    }

    fn meta(prompt: &str) -> ImageMetadata {
        ImageMetadata {
            prompt: Some(prompt.to_string()),
            ..Default::default()
        }
    }

    fn count(db: &DB, tag: &str) -> Option<u32> {
        db.get_tag_counts().unwrap().get(tag).copied()
    }

    #[test]
    fn a_read_runs_while_the_writer_is_held_and_sees_what_it_committed() {
        let dir = tempdir().unwrap();
        let state = DbState::with(DB::open(&dir.path().join(DB_FILE_NAME)).unwrap());
        state
            .write(|db| {
                db.insert_image(&info("C:/f/a.png"), &meta("1girl, solo"))
                    .map_err(|e| e.to_string())
            })
            .unwrap();

        let writer = state.0.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                let prompts = state
                    .read(|db| db.get_folder_prompts("C:/f").map_err(|e| e.to_string()))
                    .unwrap();
                tx.send(prompts).unwrap();
            });
            let prompts = rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("read waited for the writer");
            assert_eq!(
                prompts.get("C:/f/a.png"),
                Some(&Some("1girl, solo".to_string()))
            );
        });
        drop(writer);

        let write_via_reader = state.read(|db| {
            db.conn
                .execute("DELETE FROM images", [])
                .map_err(|e| e.to_string())
        });
        assert!(write_via_reader.is_err());
        state.close();
        assert!(state.read(|_| Ok(())).is_err(), "closed: nothing to read");
    }

    #[test]
    fn an_in_memory_database_reads_on_the_writer() {
        let state = DbState::new();
        state.install(DB::open_in_memory().unwrap());
        let n: i64 = state
            .read(|db| {
                db.conn
                    .query_row("SELECT 1", [], |r| r.get(0))
                    .map_err(|e| e.to_string())
            })
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn reindexing_an_image_does_not_count_its_tags_again() {
        let dir = tempdir().unwrap();
        let mut db = DB::open(&dir.path().join(DB_FILE_NAME)).unwrap();
        let a = info("C:/f/a.png");
        for _ in 0..3 {
            db.insert_images_batch(vec![(&a, meta("1girl, smile, smile"))])
                .unwrap();
        }
        assert_eq!(count(&db, "1girl"), Some(1));
        assert_eq!(count(&db, "smile"), Some(1));
    }

    #[test]
    fn a_rewritten_prompt_moves_the_counts() {
        let dir = tempdir().unwrap();
        let mut db = DB::open(&dir.path().join(DB_FILE_NAME)).unwrap();
        let a = info("C:/f/a.png");
        let b = info("C:/f/b.png");
        db.insert_images_batch(vec![(&a, meta("1girl, smile")), (&b, meta("1girl, smile"))])
            .unwrap();
        db.insert_images_batch(vec![(&a, meta("1girl, frown"))])
            .unwrap();
        assert_eq!(count(&db, "1girl"), Some(2));
        assert_eq!(count(&db, "smile"), Some(1));
        assert_eq!(count(&db, "frown"), Some(1));
    }

    #[test]
    fn deleting_takes_the_tags_with_it() {
        let dir = tempdir().unwrap();
        let mut db = DB::open(&dir.path().join(DB_FILE_NAME)).unwrap();
        let a = info("C:/f/a.png");
        let b = info("C:/f/b.png");
        db.insert_images_batch(vec![(&a, meta("1girl, cat ears")), (&b, meta("1girl"))])
            .unwrap();
        db.delete_images(&[r"C:\f\a.png".to_string(), "C:/f/missing.png".to_string()])
            .unwrap();
        assert_eq!(count(&db, "1girl"), Some(1));
        assert_eq!(count(&db, "cat ears"), None);
        assert!(db.get_metadata("C:/f/a.png").unwrap().is_none());
    }

    #[test]
    fn a_move_onto_a_stale_row_replaces_it() {
        let dir = tempdir().unwrap();
        let mut db = DB::open(&dir.path().join(DB_FILE_NAME)).unwrap();
        let a = info("C:/f/a.png");
        let stale = info("C:/f/_Trash/a.png");
        db.insert_images_batch(vec![(&a, meta("1girl, cat")), (&stale, meta("dog"))])
            .unwrap();
        db.update_image_path("C:/f/a.png", r"C:\f\_Trash\a.png")
            .unwrap();
        assert_eq!(
            db.get_metadata("C:/f/_Trash/a.png")
                .unwrap()
                .unwrap()
                .prompt
                .as_deref(),
            Some("1girl, cat")
        );
        assert!(db.get_metadata("C:/f/a.png").unwrap().is_none());
        assert_eq!(count(&db, "dog"), None);
        assert_eq!(count(&db, "cat"), Some(1));
    }

    #[test]
    fn tags_are_split_the_way_the_similarity_search_reads_them() {
        let dir = tempdir().unwrap();
        let mut db = DB::open(&dir.path().join(DB_FILE_NAME)).unwrap();
        let a = info("C:/f/a.png");
        db.insert_images_batch(vec![(
            &a,
            meta("White Sports Bra<lora:x:1.0>, 1girl\nsmile, <3"),
        )])
        .unwrap();
        assert_eq!(count(&db, "white sports bra"), Some(1));
        assert_eq!(count(&db, "<lora:x:1.0>"), Some(1));
        assert_eq!(count(&db, "smile"), Some(1));
        assert_eq!(count(&db, "<3"), Some(1));
    }

    #[test]
    fn an_older_database_has_its_counts_rebuilt_once() {
        let dir = tempdir().unwrap();
        let path = dir.path().join(DB_FILE_NAME);
        {
            let mut db = DB::open(&path).unwrap();
            db.insert_images_batch(vec![(&info("C:/f/a.png"), meta("1girl, smile"))])
                .unwrap();
            db.conn
                .execute("UPDATE tag_counts SET count = 99", [])
                .unwrap();
            db.conn.pragma_update(None, "user_version", 0).unwrap();
        }
        let db = DB::open(&path).unwrap();
        assert_eq!(count(&db, "smile"), Some(1));
        let version: i64 = db
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
    }

    #[test]
    fn writes_move_the_generation() {
        let dir = tempdir().unwrap();
        let mut db = DB::open(&dir.path().join(DB_FILE_NAME)).unwrap();
        let before = write_generation();
        db.insert_images_batch(vec![(&info("C:/f/a.png"), meta("1girl"))])
            .unwrap();
        assert!(write_generation() > before);
    }

    #[test]
    fn case_insensitive_upsert_and_delete_produce_single_row() {
        let dir = tempdir().unwrap();
        let mut db = DB::open(&dir.path().join(DB_FILE_NAME)).unwrap();
        let upper = info(r"C:\Out\A.PNG");
        let lower = info("c:/out/a.png");
        db.insert_images_batch(vec![(&upper, meta("1girl, smile"))])
            .unwrap();
        db.insert_images_batch(vec![(&lower, meta("1girl, smile"))])
            .unwrap();

        let total: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(count(&db, "1girl"), Some(1));
        assert_eq!(count(&db, "smile"), Some(1));

        db.delete_image("C:/OUT/A.png").unwrap();
        let after: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0))
            .unwrap();
        assert_eq!(after, 0);
        assert_eq!(count(&db, "1girl"), None);
    }

    #[test]
    fn image_raw_and_batch_keys_are_stored_and_separated_cleanly() {
        let dir = tempdir().unwrap();
        let mut db = DB::open(&dir.path().join(DB_FILE_NAME)).unwrap();
        let a = info("C:/a.png");
        let b = info("C:/sub/b.png");
        let meta_a = ImageMetadata {
            prompt: Some("1girl, blue eyes".to_string()),
            negative_prompt: Some("bad hands".to_string()),
            raw: r#"{"1":{"inputs":{"text":"1girl"}}}"#.to_string(),
            ..Default::default()
        };
        let meta_b = ImageMetadata {
            prompt: Some("1girl, blue eyes".to_string()),
            raw: String::new(),
            ..Default::default()
        };
        db.insert_images_batch_with_dims(vec![(&a, meta_a, 832, 1216), (&b, meta_b, 1024, 1024)])
            .unwrap();

        // `images` schema stores width, height, batch_key, has_metadata, and no `raw` column
        let (w, h, bk, has_m): (i64, i64, i64, i64) = db
            .conn
            .query_row(
                "SELECT width, height, batch_key, has_metadata FROM images WHERE path = 'C:/a.png' COLLATE NOCASE",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!((w, h, has_m), (832, 1216, 1));
        assert_eq!(bk, prompt_key("1girl, blue eyes") as i64);

        let raw_rows: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM image_raw", [], |r| r.get(0))
            .unwrap();
        assert_eq!(raw_rows, 1, "image_raw only stores non-empty raw metadata");

        let keys = db
            .get_batch_keys(&[
                r"C:\a.png".to_string(),
                "C:/sub/b.png".to_string(),
                "C:/missing.png".to_string(),
            ])
            .unwrap();
        assert_eq!(keys[0], keys[1]);
        assert_ne!(keys[0], 0);
        assert_eq!(keys[2], 0);

        let loaded_a = db.get_metadata("C:/a.png").unwrap().unwrap();
        assert!(loaded_a.raw.contains("inputs"));

        let st = db.status("C:/").unwrap();
        assert_eq!(st.total_images, 2);
        assert_eq!(st.folder_images, 2);
        assert!(st.db_path.unwrap().ends_with(DB_FILE_NAME));
    }

    #[test]
    fn fts5_search_and_similarity_handle_special_chars_korean_and_short_terms() {
        let dir = tempdir().unwrap();
        let mut db = DB::open(&dir.path().join(DB_FILE_NAME)).unwrap();
        let a = info("C:/art/ComfyUI_00042_.png");
        let b = info("C:/art/other.png");
        let meta_a = ImageMetadata {
            prompt: Some("1girl, yuuka_(blue_archive), <lora:foo:1.0>, <3, 한복".to_string()),
            negative_prompt: Some("lowres".to_string()),
            model: Some("animagine".to_string()),
            sampler: Some("euler_a".to_string()),
            ..Default::default()
        };
        let meta_b = ImageMetadata {
            prompt: Some("1boy, suit, ai".to_string()),
            ..Default::default()
        };
        db.insert_images_batch(vec![(&a, meta_a), (&b, meta_b)])
            .unwrap();

        // FTS5 trigram matches special punctuation, substrings, LoRA syntax, and Korean
        for q in [
            "<lora:foo:1.0>",
            "yuuka_(blue_archive)",
            "한복",
            "00042",
            "yuuka_(blue_archive), 한복",
        ] {
            let hits = db
                .search_advanced("C:/art", q, "", "", SortMethod::Newest, false)
                .unwrap();
            assert_eq!(hits.len(), 1, "expected 1 hit for query `{q}`");
            assert_eq!(hits[0].path, "C:/art/ComfyUI_00042_.png");
        }

        // 1-2 char LIKE fallback
        let short_hits = db
            .search_advanced("C:/art", "<3", "", "", SortMethod::Newest, false)
            .unwrap();
        assert_eq!(short_hits.len(), 1);
        assert_eq!(short_hits[0].path, "C:/art/ComfyUI_00042_.png");

        let two_char = db
            .search_advanced("C:/art", "ai", "", "", SortMethod::Newest, false)
            .unwrap();
        assert_eq!(two_char.len(), 1);
        assert_eq!(two_char[0].path, "C:/art/other.png");

        // Quoted/operator characters never cause FTS5 syntax errors
        let safe_weird = db
            .search_advanced(
                "C:/art",
                "foo\"bar OR NOT (baz)*",
                "",
                "",
                SortMethod::Newest,
                false,
            )
            .unwrap();
        assert!(safe_weird.is_empty());

        // Similarity search via image_tags
        let sim = db
            .search_similar_candidates(
                &["C:/art".to_string()],
                &["<lora:foo:1.0>".to_string(), "<3".to_string()],
            )
            .unwrap();
        assert_eq!(sim.len(), 1);
        assert_eq!(sim[0].path, "C:/art/ComfyUI_00042_.png");
    }

    #[test]
    fn clear_database_succeeds_with_concurrent_reader_and_empties_all_tables() {
        let dir = tempdir().unwrap();
        let state = DbState::open(dir.path()).unwrap();
        state
            .write(|db| {
                db.insert_image(
                    &info("C:/f/a.png"),
                    &ImageMetadata {
                        prompt: Some("1girl, smile".to_string()),
                        raw: "raw-json".to_string(),
                        ..Default::default()
                    },
                )
                .map_err(|e| e.to_string())
            })
            .unwrap();

        // Hold an open read transaction while clearing
        let reader_conn = open_reader(&dir.path().join(DB_FILE_NAME)).unwrap();
        let count_before: i64 = reader_conn
            .query_row("SELECT COUNT(*) FROM images", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count_before, 1);

        state.clear().unwrap();
        drop(reader_conn);

        state
            .read(|db| {
                for table in [
                    "images",
                    "image_prompts",
                    "image_raw",
                    "image_tags",
                    "tag_counts",
                    "image_fts",
                ] {
                    let c: i64 = db
                        .conn
                        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                        .map_err(|e| e.to_string())?;
                    assert_eq!(c, 0, "table {table} must be empty after clear");
                }
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn get_image_layout_meta_returns_batch_key_and_dims_in_order() {
        let mut db = DB::open_in_memory().unwrap();
        let a = info("C:/Art/A.png");
        let b = info("C:/Art/B.png");
        let meta_a = ImageMetadata {
            prompt: Some("1girl, blue sky".to_string()),
            raw: "raw-a".to_string(),
            ..Default::default()
        };
        let meta_b = ImageMetadata {
            prompt: Some("1girl, blue sky".to_string()),
            raw: "raw-b".to_string(),
            ..Default::default()
        };
        db.insert_images_batch_with_dims(vec![(&a, meta_a, 832, 1216), (&b, meta_b, 1216, 832)])
            .unwrap();

        let query_paths = vec![
            "c:\\art\\b.png".to_string(),
            "C:/Art/missing.png".to_string(),
            "C:/Art/A.png".to_string(),
        ];
        let rows = db.get_image_layout_meta(&query_paths).unwrap();
        assert_eq!(rows.len(), 3);
        assert_ne!(rows[0].0, 0);
        assert_eq!((rows[0].1, rows[0].2), (1216, 832));
        assert_eq!(rows[1], (0, 0, 0));
        assert_eq!(rows[2].0, rows[0].0);
        assert_eq!((rows[2].1, rows[2].2), (832, 1216));
    }

    #[test]
    fn search_advanced_supports_negative_tag_exclusion_without_excluding_negative_prompt() {
        let mut db = DB::open_in_memory().unwrap();
        let img1 = info("C:/Art/sfw_blue.png");
        let img2 = info("C:/Art/mono.png");
        let img3 = info("C:/Art/short_x.png");
        db.insert_images_batch(vec![
            (
                &img1,
                ImageMetadata {
                    prompt: Some("1girl, blue eyes, solo".to_string()),
                    negative_prompt: Some("monochrome, nsfw, x".to_string()),
                    ..Default::default()
                },
            ),
            (
                &img2,
                ImageMetadata {
                    prompt: Some("1girl, monochrome, portrait".to_string()),
                    negative_prompt: Some("lowres".to_string()),
                    ..Default::default()
                },
            ),
            (
                &img3,
                ImageMetadata {
                    prompt: Some("1boy, x, solo".to_string()),
                    negative_prompt: Some("lowres".to_string()),
                    ..Default::default()
                },
            ),
        ])
        .unwrap();

        // Excluding `-monochrome` drops img2 (prompt contains monochrome) while keeping img1
        // even though img1 lists `monochrome` in its `negative_prompt`.
        let res = db
            .search_advanced(
                "C:/Art",
                "1girl, -monochrome",
                "",
                "",
                SortMethod::NameAsc,
                false,
            )
            .unwrap();
        let names: Vec<&str> = res.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["sfw_blue.png"]);

        // Excluding `-nsfw` keeps all images that only mention `nsfw` in `negative_prompt`.
        let res_nsfw = db
            .search_advanced("C:/Art", "-nsfw", "", "", SortMethod::NameAsc, false)
            .unwrap();
        assert_eq!(res_nsfw.len(), 3);

        // Short (< 3 chars) negative term `-x` excludes img3 (name + prompt) without excluding img1.
        let res_short = db
            .search_advanced("C:/Art", "-x", "", "", SortMethod::NameAsc, false)
            .unwrap();
        let short_names: Vec<&str> = res_short.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(short_names, vec!["mono.png", "sfw_blue.png"]);
    }
}
