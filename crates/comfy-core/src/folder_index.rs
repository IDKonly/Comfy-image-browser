//! Indexing a folder into the library database without opening it.

use std::collections::HashMap;
use std::path::Path;
use std::time::UNIX_EPOCH;

use rayon::prelude::*;
use walkdir::WalkDir;

use crate::db::DbState;
use crate::metadata::{extract_metadata, ImageMetadata};
use crate::paths::{normalize_folder_scope, normalize_path};
use crate::types::ImageInfo;

/// Skip `_Trash` and `_Keep` subdirectories during recursive walks (`depth > 0`),
/// while still allowing a user to open `_Trash` or `_Keep` directly (`depth == 0`).
pub fn is_excluded_subdir(entry: &walkdir::DirEntry) -> bool {
    entry.depth() > 0
        && entry.file_type().is_dir()
        && entry.file_name().to_str().is_some_and(|name| {
            name.eq_ignore_ascii_case("_trash") || name.eq_ignore_ascii_case("_keep")
        })
}

/// Index the images under `root` (and below it when `recursive`) that the database doesn't
/// have yet, or has an older copy of. Answers how many were read, once the folder is done.
pub fn index_folder_impl(
    db_state: &DbState,
    root: &Path,
    recursive: bool,
) -> Result<usize, String> {
    if !root.is_dir() {
        return Err(format!("Not a folder: {}", root.display()));
    }
    let root_str = normalize_folder_scope(&root.to_string_lossy());
    let known_ci: HashMap<String, (u64, u64)> = {
        db_state
            .read(|db| {
                Ok(db
                    .get_folder_stats(&root_str, recursive)
                    .unwrap_or_default())
            })
            .map_err(|_| "The library database is not open".to_string())?
            .into_iter()
            .map(|(k, v)| (normalize_path(&k).to_lowercase(), v))
            .collect()
    };

    let extensions = ["png", "jpg", "jpeg", "webp"];
    let todo: Vec<ImageInfo> = WalkDir::new(root)
        .max_depth(if recursive { 99 } else { 1 })
        .into_iter()
        .filter_entry(|e| !is_excluded_subdir(e))
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter_map(|entry| {
            let ext = entry.path().extension()?.to_str()?.to_lowercase();
            if !extensions.contains(&ext.as_str()) {
                return None;
            }
            let meta = entry.metadata().ok()?;
            let mtime = meta
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_secs();
            let path = normalize_path(&entry.path().to_string_lossy());
            if known_ci.get(&path.to_lowercase()) == Some(&(mtime, meta.len())) {
                return None;
            }
            Some(ImageInfo {
                path,
                name: entry.file_name().to_string_lossy().to_string(),
                mtime,
                size: meta.len(),
            })
        })
        .collect();

    // Chunked so files are parsed in parallel outside the DB lock and committed in small batches.
    for chunk in todo.chunks(24) {
        let read: Vec<(&ImageInfo, ImageMetadata, u32, u32)> = chunk
            .par_iter()
            .map(|img| match extract_metadata(&img.path) {
                Ok(ex) => (img, ex.metadata, ex.width, ex.height),
                Err(_) => (img, ImageMetadata::default(), 0, 0),
            })
            .collect();
        db_state.write(|db| {
            db.insert_images_batch_with_dims(read)
                .map_err(|e| e.to_string())
        })?;
    }
    Ok(todo.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::DB;
    use img_parts::png::{Png, PngChunk};
    use std::fs;
    use tempfile::tempdir;

    fn write_png_with_a1111_text(path: &Path, w: u32, h: u32, params: &str) {
        let mut raw = Vec::new();
        image::RgbImage::new(w, h)
            .write_to(&mut std::io::Cursor::new(&mut raw), image::ImageFormat::Png)
            .unwrap();
        let mut png = Png::from_bytes(raw.into()).unwrap();
        let mut payload = Vec::from(b"parameters\0".as_slice());
        payload.extend_from_slice(params.as_bytes());
        png.chunks_mut()
            .insert(1, PngChunk::new(*b"tEXt", payload.into()));
        let mut out = Vec::new();
        png.encoder().write_to(&mut out).unwrap();
        fs::write(path, out).unwrap();
    }

    #[test]
    fn indexes_what_is_new_and_only_that() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("out");
        fs::create_dir_all(dir.join("sub")).unwrap();
        let db = DbState::with(DB::open(&tmp.path().join("t.db")).unwrap());
        fs::write(dir.join("a.png"), b"not really a png").unwrap();
        fs::write(dir.join("sub").join("b.webp"), b"nor a webp").unwrap();
        fs::write(dir.join("notes.txt"), b"skipped").unwrap();

        assert_eq!(index_folder_impl(&db, &dir, false).unwrap(), 1);
        assert_eq!(
            index_folder_impl(&db, &dir, true).unwrap(),
            1,
            "only the subfolder's image is new"
        );
        assert_eq!(
            index_folder_impl(&db, &dir, true).unwrap(),
            0,
            "nothing changed since"
        );
        assert!(index_folder_impl(&db, &dir.join("missing"), true).is_err());
    }

    #[test]
    fn excludes_trash_and_keep_subdirs_unless_opened_directly() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("lib");
        fs::create_dir_all(dir.join("_Trash/nested")).unwrap();
        fs::create_dir_all(dir.join("_Keep")).unwrap();
        fs::create_dir_all(dir.join("good")).unwrap();

        write_png_with_a1111_text(&dir.join("top.png"), 16, 12, "1girl, smile");
        write_png_with_a1111_text(&dir.join("good/ok.png"), 32, 24, "1girl, blue sky");
        write_png_with_a1111_text(&dir.join("_Trash/del.png"), 8, 8, "trashed");
        write_png_with_a1111_text(&dir.join("_Trash/nested/deep.png"), 8, 8, "deep trashed");
        write_png_with_a1111_text(&dir.join("_Keep/kept.png"), 8, 8, "kept");

        let db = DbState::with(DB::open(&tmp.path().join("t.db")).unwrap());
        assert_eq!(index_folder_impl(&db, &dir, true).unwrap(), 2);

        // Opening _Trash directly (`depth == 0`) still indexes files inside it.
        assert_eq!(
            index_folder_impl(&db, &dir.join("_Trash"), true).unwrap(),
            2
        );
    }

    #[test]
    fn populates_v3_dims_batch_key_raw_tags_and_fts() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("v3");
        fs::create_dir_all(&dir).unwrap();
        let img_path = dir.join("sample.png");
        write_png_with_a1111_text(
            &img_path,
            48,
            32,
            "1girl, <lora:foo,bar:1.0>, sunset\nNegative prompt: bad_hands\nSteps: 20",
        );

        let db = DbState::with(DB::open(&tmp.path().join("v3.db")).unwrap());
        assert_eq!(index_folder_impl(&db, &dir, false).unwrap(), 1);

        let norm = normalize_path(&img_path.to_string_lossy());
        db.read(|conn| {
            let (w, h, bkey): (i64, i64, i64) = conn
                .conn
                .query_row(
                    "SELECT width, height, batch_key FROM images WHERE path = ?1 COLLATE NOCASE",
                    rusqlite::params![norm],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(|e| e.to_string())?;
            assert_eq!((w, h), (48, 32));
            assert_ne!(bkey, 0);

            let raw_len: i64 = conn
                .conn
                .query_row("SELECT COUNT(*) FROM image_raw", [], |r| r.get(0))
                .map_err(|e| e.to_string())?;
            assert_eq!(raw_len, 1);

            let tag_hit: i64 = conn
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM image_tags WHERE tag = '<lora:foo,bar:1.0>'",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?;
            assert_eq!(tag_hit, 1);

            let fts_hits = conn
                .search(&normalize_folder_scope(&dir.to_string_lossy()), "sunset")
                .map_err(|e| e.to_string())?;
            assert_eq!(fts_hits.len(), 1);
            Ok(())
        })
        .unwrap();
    }
}
