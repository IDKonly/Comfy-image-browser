#![cfg(test)]

use super::actions::{moved_to, UNDO_RECORDS_CAP};
use super::handlers::filter_entries_by_query;
use super::listing::{
    acquire_feed_watcher, as_listed, cached_listing, is_feed_image, list_folder_images, path_key,
    strip_root, with_dimensions, Order, SfwCtx, WatcherDeduper,
};
use super::roots::{
    authorize_path, is_device_namespace_path, is_unc_like_path, passes_lexical_root_precheck,
    safe_normalized_unc_fallback,
};
use super::*;
use crate::nsfw::NsfwMatcher;
use axum::body::Body;
use axum::http::StatusCode;
use std::fs;
use std::path::Path;
use tower::ServiceExt;

struct DiskTestHost {
    prompts: HashMap<String, Option<String>>,
}

impl DiskTestHost {
    fn new() -> Self {
        Self {
            prompts: HashMap::new(),
        }
    }
    fn with_prompts(prompts: HashMap<String, Option<String>>) -> Self {
        Self { prompts }
    }
}

fn unique_dest_test(dir: &Path, file_name: &std::ffi::OsStr) -> PathBuf {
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
        .unwrap()
}

fn move_into_bucket_test(dir: &Path, src: &Path) -> Result<PathBuf, String> {
    let name = src.file_name().ok_or("Invalid filename")?;
    let dest = dir.join(name);
    if dest.exists() {
        fs::rename(&dest, unique_dest_test(dir, name)).map_err(|e| e.to_string())?;
    }
    fs::rename(src, &dest).map_err(|e| e.to_string())?;
    Ok(dest)
}

impl FeedHost for DiskTestHost {
    fn folder_prompts(&self, _folder: &str) -> HashMap<String, Option<String>> {
        self.prompts.clone()
    }
    fn keep(&self, path: &str) -> Result<Option<String>, String> {
        let p = Path::new(path);
        if !p.exists() {
            return Ok(None);
        }
        let dir = p.parent().ok_or("No parent")?.join("_Keep");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let dest = move_into_bucket_test(&dir, p)?;
        Ok(Some(comfy_core::normalize_path(&dest.to_string_lossy())))
    }
    fn trash(&self, path: &str) -> Result<Option<String>, String> {
        let p = Path::new(path);
        if !p.exists() {
            return Ok(None);
        }
        let parent = p.parent().ok_or("No parent")?;
        let in_trash = parent
            .file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("_trash"));
        if in_trash {
            fs::remove_file(p).map_err(|e| e.to_string())?;
            return Ok(None);
        }
        let dir = parent.join("_Trash");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let dest = move_into_bucket_test(&dir, p)?;
        Ok(Some(comfy_core::normalize_path(&dest.to_string_lossy())))
    }
    fn undo(&self, original: &str, current: &str) -> Result<String, String> {
        let src = Path::new(current);
        if !src.exists() {
            return Err("Source file for undo does not exist".to_string());
        }
        let mut dst = PathBuf::from(original);
        let parent = dst.parent().ok_or("No parent")?.to_path_buf();
        fs::create_dir_all(&parent).map_err(|e| e.to_string())?;
        if dst.exists() {
            let name = dst.file_name().ok_or("Invalid filename")?.to_os_string();
            dst = unique_dest_test(&parent, &name);
        }
        fs::rename(src, &dst).map_err(|e| e.to_string())?;
        Ok(comfy_core::normalize_path(&dst.to_string_lossy()))
    }
    fn read_metadata(&self, path: &Path) -> Result<comfy_core::types::ImageMetadata, String> {
        // Read simple sidecar `<path>.prompt` for test metadata verification.
        let sidecar = PathBuf::from(format!("{}.prompt", path.display()));
        let prompt = fs::read_to_string(sidecar).ok();
        Ok(comfy_core::types::ImageMetadata {
            prompt,
            ..Default::default()
        })
    }
    fn thumbnail_file(&self, path: &str, _size: u32) -> Result<PathBuf, String> {
        let src = Path::new(path);
        if !src.exists() {
            return Err("File not found".to_string());
        }
        let thumb = src.with_extension("thumb.jpg");
        let img = image::open(src).map_err(|e| e.to_string())?;
        let rgb = image::DynamicImage::ImageRgb8(img.thumbnail(64, 64).to_rgb8());
        rgb.save_with_format(&thumb, image::ImageFormat::Jpeg)
            .map_err(|e| e.to_string())?;
        Ok(thumb)
    }
}

fn png(p: &Path, w: u32, h: u32) {
    image::RgbImage::new(w, h).save(p).unwrap();
}

fn test_server_state(folder: &Path) -> SharedState {
    let folder_norm = comfy_core::normalize_folder_scope(&folder.to_string_lossy());
    Arc::new(Mutex::new(GlobalMobileState::new(
        MobileServerSettings {
            enabled: true,
            port: 0,
            local_only: false,
            authorized_folders: vec![folder_norm.clone()],
            nsfw_tags: Vec::new(),
        },
        MobileState {
            recent_folders: Vec::new(),
            authorized_folders: vec![folder_norm],
        },
        Some(Arc::new(DiskTestHost::new())),
    )))
}

#[test]
fn feed_image_ignores_the_watch_roots_own_path() {
    assert!(is_feed_image(
        Path::new("D:/AI/_comfy/output/a.png"),
        "D:/AI/_comfy/output"
    ));
    assert!(is_feed_image(
        Path::new("C:/Users/me/.comfy/out/a.png"),
        "C:/Users/me/.comfy/out"
    ));
    assert!(is_feed_image(
        Path::new(r"d:\AI\_comfy\output\a.png"),
        "D:/AI/_comfy/output"
    ));
}

#[test]
fn feed_image_still_skips_buckets_below_the_root() {
    assert!(!is_feed_image(Path::new("D:/out/_Trash/a.png"), "D:/out"));
    assert!(!is_feed_image(Path::new("D:/out/_Keep/a.png"), "D:/out"));
    assert!(!is_feed_image(Path::new("D:/out/.cache/a.png"), "D:/out"));
    assert!(is_feed_image(Path::new("D:/out/batch1/a.png"), "D:/out"));
}

#[test]
fn feed_image_requires_an_image_extension() {
    assert!(!is_feed_image(Path::new("D:/out/a.txt"), "D:/out"));
    assert!(!is_feed_image(Path::new("D:/out/a.png.tmp"), "D:/out"));
    assert!(is_feed_image(Path::new("D:/out/a.WEBP"), "D:/out"));
}

#[test]
fn action_request_takes_one_path_or_a_batch() {
    let one: ActionRequest =
        serde_json::from_str(r#"{"path":"D:/o/a.png","action":"keep"}"#).unwrap();
    assert_eq!(one.path.as_deref(), Some("D:/o/a.png"));
    assert!(one.paths.is_none());

    let batch: ActionRequest = serde_json::from_str(
        r#"{"paths":["D:/o/a.png","D:/o/b.png"],"action":"undo","prevAction":"trash"}"#,
    )
    .unwrap();
    assert!(batch.path.is_none());
    assert_eq!(batch.paths.unwrap().len(), 2);
    assert_eq!(batch.prev_action.as_deref(), Some("trash"));
}

#[test]
fn undo_looks_in_the_bucket_the_action_used() {
    let o = Path::new("D:/o/a.png");
    assert_eq!(
        moved_to(o, Some("keep")).unwrap(),
        Path::new("D:/o/_Keep/a.png")
    );
    assert_eq!(
        moved_to(o, Some("trash")).unwrap(),
        Path::new("D:/o/_Trash/a.png")
    );
    assert!(moved_to(o, None).is_err());
    assert!(moved_to(o, Some("skip")).is_err());
    assert_eq!(
        moved_to(Path::new("D:/o/_Trash/a.png"), Some("keep")).unwrap(),
        Path::new("D:/o/a.png")
    );
    assert_eq!(
        moved_to(Path::new("D:/o/_keep/a.png"), Some("trash")).unwrap(),
        Path::new("D:/o/_Trash/a.png")
    );
    assert!(moved_to(Path::new("D:/o/_Trash/a.png"), Some("trash")).is_err());
}

#[test]
fn dimensions_are_read_for_the_served_slice() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.png");
    png(&a, 8, 12);
    let entry = |p: &Path| ImageEntry {
        path: p.to_string_lossy().to_string(),
        name: "x".into(),
        mtime: 0,
        w: None,
        h: None,
    };
    let out = with_dimensions(&[entry(&a), entry(&dir.path().join("missing.png"))]);
    assert_eq!((out[0].w, out[0].h), (Some(8), Some(12)));
    assert_eq!((out[1].w, out[1].h), (None, None));
    assert!(!serde_json::to_string(&out[1]).unwrap().contains("\"w\""));
}

#[test]
fn batch_actions_move_files_and_undo_restores_them() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("out");
    fs::create_dir_all(&dir).unwrap();
    let file = |n: &str| {
        let p = dir.join(n);
        png(&p, 4, 4);
        p.to_string_lossy().to_string()
    };
    let (a, b, c) = (file("a.png"), file("b.png"), file("c.png"));
    let outside_dir = tempfile::tempdir().unwrap();
    let outside = outside_dir.path().join("outside.png");
    png(&outside, 4, 4);

    let state = test_server_state(&dir);
    let host = DiskTestHost::new();
    let roots = [dir.to_string_lossy().to_string()];
    let authorized = |p: &Path| is_under_roots(p, roots.iter());

    let r = apply_batch(
        Some(&state),
        &authorized,
        &host,
        vec![a.clone(), outside.to_string_lossy().to_string()],
        "trash",
        None,
    );
    assert_eq!(r.done, vec![a.clone()]);
    assert_eq!(r.failed.len(), 1);
    assert!(dir.join("_Trash/a.png").exists() && !dir.join("a.png").exists());
    assert!(outside.exists());

    let r = apply_batch(
        Some(&state),
        &authorized,
        &host,
        vec![b.clone(), c.clone()],
        "keep",
        None,
    );
    assert_eq!(r.done.len(), 2);
    assert!(r.failed.is_empty());

    let r = apply_batch(
        Some(&state),
        &authorized,
        &host,
        vec![b.clone(), c.clone()],
        "undo",
        Some("keep"),
    );
    assert_eq!(r.done.len(), 2);
    let r = apply_batch(
        Some(&state),
        &authorized,
        &host,
        vec![a.clone(), b.clone()],
        "undo",
        Some("trash"),
    );
    assert_eq!(r.done, vec![a.clone()]);
    assert_eq!(r.failed.len(), 1);
    for p in [&a, &b, &c] {
        assert!(Path::new(p).exists(), "{} back in place", p);
    }
}

#[test]
fn bucket_review_restores_deletes_and_undoes() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("out");
    for b in ["_Trash", "_Keep"] {
        fs::create_dir_all(dir.join(b)).unwrap();
    }
    let file = |rel: &str| {
        let p = dir.join(rel);
        png(&p, 4, 4);
        p.to_string_lossy().to_string()
    };
    let (t1, t2, k1) = (
        file("_Trash/t1.png"),
        file("_Trash/t2.png"),
        file("_Keep/k1.png"),
    );
    let state = test_server_state(&dir);
    let host = DiskTestHost::new();
    let roots = [dir.to_string_lossy().to_string()];
    let authorized = |p: &Path| is_under_roots(p, roots.iter());

    assert_eq!(
        apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![t1.clone()],
            "keep",
            None
        )
        .done
        .len(),
        1
    );
    assert!(dir.join("t1.png").exists() && !dir.join("_Trash/t1.png").exists());
    assert_eq!(
        apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![t1.clone()],
            "undo",
            Some("keep")
        )
        .done
        .len(),
        1
    );
    assert!(dir.join("_Trash/t1.png").exists() && !dir.join("t1.png").exists());

    assert_eq!(
        apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![t2.clone()],
            "trash",
            None
        )
        .done
        .len(),
        1
    );
    assert!(!dir.join("_Trash/t2.png").exists());
    let r = apply_batch(
        Some(&state),
        &authorized,
        &host,
        vec![t2.clone()],
        "undo",
        Some("trash"),
    );
    assert!(r.done.is_empty() && r.failed[0].error.contains("permanently"));

    assert_eq!(
        apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![k1.clone()],
            "trash",
            None
        )
        .done
        .len(),
        1
    );
    assert!(
        dir.join("_Trash/k1.png").exists()
            && !dir.join("_Keep/_Trash").exists()
            && !dir.join("k1.png").exists()
    );
    assert_eq!(
        apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![k1.clone()],
            "undo",
            Some("trash")
        )
        .done
        .len(),
        1
    );
    assert!(dir.join("_Keep/k1.png").exists() && !dir.join("_Trash/k1.png").exists());

    assert_eq!(
        apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![k1.clone()],
            "keep",
            None
        )
        .done
        .len(),
        1
    );
    assert!(dir.join("_Keep/k1.png").exists() && !dir.join("_Keep/_Keep").exists());
}

#[test]
fn undo_after_collision_rename_never_clobbers_existing_original() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("out");
    for b in ["_Trash", "_Keep"] {
        fs::create_dir_all(dir.join(b)).unwrap();
    }
    // Existing untouched original a.png in home + colliding _Trash/a.png
    let home_a = dir.join("a.png");
    let trash_a = dir.join("_Trash/a.png");
    png(&home_a, 10, 10);
    png(&trash_a, 2, 2);

    let state = test_server_state(&dir);
    let host = DiskTestHost::new();
    let roots = [dir.to_string_lossy().to_string()];
    let authorized = |p: &Path| is_under_roots(p, roots.iter());

    // 1. Keep _Trash/a.png -> collides with home/a.png, lands at home/a_1.png
    let t_str = trash_a.to_string_lossy().to_string();
    assert_eq!(
        apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![t_str.clone()],
            "keep",
            None
        )
        .done
        .len(),
        1
    );
    assert!(home_a.exists());
    assert!(dir.join("a_1.png").exists());
    assert_eq!(image::image_dimensions(&home_a).unwrap(), (10, 10));

    // 2. Undo that keep -> MUST move a_1.png back to _Trash, leaving untouched 10x10 a.png alone!
    assert_eq!(
        apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![t_str],
            "undo",
            Some("keep")
        )
        .done
        .len(),
        1
    );
    assert!(home_a.exists());
    assert_eq!(image::image_dimensions(&home_a).unwrap(), (10, 10));
    assert!(!dir.join("a_1.png").exists());
    assert!(dir.join("_Trash/a_1.png").exists());

    // 3. Reviewing _Keep: trash _Keep/b.png while both b.png and _Trash/b.png already exist
    let home_b = dir.join("b.png");
    let trash_b = dir.join("_Trash/b.png");
    let keep_b = dir.join("_Keep/b.png");
    png(&home_b, 12, 12);
    png(&trash_b, 14, 14);
    png(&keep_b, 3, 3);
    let k_str = keep_b.to_string_lossy().to_string();

    assert_eq!(
        apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![k_str.clone()],
            "trash",
            None
        )
        .done
        .len(),
        1
    );
    assert!(!keep_b.exists());
    assert!(dir.join("_Trash/b_1.png").exists());
    assert_eq!(image::image_dimensions(&trash_b).unwrap(), (14, 14));

    // Undo -> MUST restore _Trash/b_1.png back to _Keep/b.png and leave _Trash/b.png untouched!
    assert_eq!(
        apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![k_str],
            "undo",
            Some("trash")
        )
        .done
        .len(),
        1
    );
    assert!(keep_b.exists());
    assert_eq!(image::image_dimensions(&keep_b).unwrap(), (3, 3));
    assert!(!dir.join("_Trash/b_1.png").exists());
    assert!(trash_b.exists());
    assert_eq!(image::image_dimensions(&trash_b).unwrap(), (14, 14));
}

#[test]
fn undo_records_stays_synced_after_remove_and_rerecord_at_capacity() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("out");
    for b in ["_Trash", "_Keep"] {
        fs::create_dir_all(dir.join(b)).unwrap();
    }
    let home_target = dir.join("target.png");
    let trash_target = dir.join("_Trash/target.png");
    png(&home_target, 10, 10);
    png(&trash_target, 2, 2);

    let state = test_server_state(&dir);
    let host = DiskTestHost::new();
    let roots = [dir.to_string_lossy().to_string()];
    let authorized = |p: &Path| is_under_roots(p, roots.iter());
    let target_str = trash_target.to_string_lossy().to_string();

    // 1. Keep _Trash/target.png -> collides with home/target.png, lands at home/target_1.png.
    assert_eq!(
        apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![target_str.clone()],
            "keep",
            None
        )
        .done
        .len(),
        1
    );
    assert!(dir.join("target_1.png").exists());

    // 2. Undo -> removes key from UndoRecords (must also remove from order).
    assert_eq!(
        apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![target_str.clone()],
            "undo",
            Some("keep")
        )
        .done
        .len(),
        1
    );
    assert!(!dir.join("target_1.png").exists());
    assert_eq!(image::image_dimensions(&home_target).unwrap(), (10, 10));

    // 3. Recreate _Trash/target.png and keep again -> lands at home/target_1.png.
    png(&trash_target, 2, 2);
    assert_eq!(
        apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![target_str.clone()],
            "keep",
            None
        )
        .done
        .len(),
        1
    );
    assert!(dir.join("target_1.png").exists());

    // 4. Perform 511 unrelated keeps (total live entries = 512 == UNDO_RECORDS_CAP).
    let mut tiny_png = Vec::new();
    image::RgbImage::new(2, 2)
        .write_to(
            &mut std::io::Cursor::new(&mut tiny_png),
            image::ImageFormat::Png,
        )
        .unwrap();
    let unrelated: Vec<String> = (0..(UNDO_RECORDS_CAP - 1))
        .map(|i| {
            let p = dir.join(format!("x_{i}.png"));
            fs::write(&p, &tiny_png).unwrap();
            p.to_string_lossy().to_string()
        })
        .collect();
    assert_eq!(
        apply_batch(Some(&state), &authorized, &host, unrelated, "keep", None)
            .done
            .len(),
        UNDO_RECORDS_CAP - 1
    );
    {
        let gs = state.lock().unwrap();
        assert_eq!(gs.undo_records.map.len(), UNDO_RECORDS_CAP);
        assert_eq!(gs.undo_records.order.len(), UNDO_RECORDS_CAP);
    }

    // 5. Undo _Trash/target.png -> must still restore home/target_1.png and leave home/target.png untouched.
    assert_eq!(
        apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![target_str],
            "undo",
            Some("keep")
        )
        .done
        .len(),
        1
    );
    assert!(home_target.exists());
    assert_eq!(image::image_dimensions(&home_target).unwrap(), (10, 10));
    assert!(!dir.join("target_1.png").exists());
    assert!(dir.join("_Trash/target_1.png").exists());
}

#[test]
fn listing_cache_sees_files_come_and_go_and_normalizes_folder_keys() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().to_string_lossy().to_string();
    let folder_slash = format!("{}/", folder.replace('\\', "/"));
    let names = |f: &str| {
        let (l, index) = cached_listing(f, Order::NameAsc, None, None, || None);
        assert_eq!(index.len(), l.entries.len());
        l.entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>()
    };
    png(&dir.path().join("a.png"), 2, 2);
    assert_eq!(names(&folder), vec!["a.png"]);
    assert_eq!(names(&folder_slash), vec!["a.png"]);
    png(&dir.path().join("b.png"), 2, 2);
    assert_eq!(names(&folder), vec!["a.png", "b.png"]);
    fs::rename(dir.path().join("b.png"), dir.path().join("c.png")).unwrap();
    assert_eq!(names(&folder), vec!["a.png", "c.png"]);
    fs::remove_file(dir.path().join("a.png")).unwrap();
    assert_eq!(names(&folder), vec!["c.png"]);
    let (_, index) = cached_listing(&folder, Order::NameAsc, None, None, || None);
    assert_eq!(
        index.get(&path_key(&dir.path().join("C.PNG").to_string_lossy())),
        Some(&0)
    );
}

#[test]
fn listings_come_in_the_order_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let base = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
    for (name, secs) in [("a.png", 10), ("b.png", 0), ("c.png", 10)] {
        let p = dir.path().join(name);
        png(&p, 2, 2);
        let f = fs::File::options().write(true).open(&p).unwrap();
        f.set_modified(base + std::time::Duration::from_secs(secs))
            .unwrap();
    }
    let folder = dir.path().to_string_lossy().to_string();
    let names = |sort: &str| {
        list_folder_images(&folder, Order::parse(Some(sort)), None, None)
            .entries
            .into_iter()
            .map(|e| e.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(names("mtime"), ["b.png", "a.png", "c.png"]);
    assert_eq!(names("mtime_desc"), ["c.png", "a.png", "b.png"]);
    assert_eq!(names("name"), ["a.png", "b.png", "c.png"]);
    assert_eq!(names("name_desc"), ["c.png", "b.png", "a.png"]);
    assert_eq!(Order::parse(None), Order::NameAsc);
    assert_eq!(Order::parse(Some("size")), Order::NameAsc);
}

#[test]
fn live_paths_are_spelled_like_the_listing() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("sub")).unwrap();
    png(&dir.path().join("a.png"), 2, 2);
    let native = dir.path().to_string_lossy().to_string();
    let root_norm = native.replace('\\', "/");
    for folder in [native.clone(), root_norm.clone()] {
        let listed = list_folder_images(&folder, Order::NameAsc, None, None).entries[0]
            .path
            .clone();
        let live = format!("{}/a.png", root_norm);
        assert_eq!(as_listed(&folder, &live, &root_norm), listed);
    }
    let sub = as_listed(&native, &format!("{}/sub/b.png", root_norm), &root_norm);
    assert_eq!(Path::new(&sub), dir.path().join("sub").join("b.png"));
    assert_eq!(
        as_listed(&native, "Z:/elsewhere/c.png", &root_norm),
        "Z:/elsewhere/c.png"
    );
}

#[test]
fn strip_root_falls_back_to_the_whole_path() {
    assert_eq!(
        strip_root("D:/other/_Trash/a.png", "D:/out"),
        "D:/other/_Trash/a.png"
    );
    assert_eq!(
        strip_root("D:/outtakes/a.png", "D:/out"),
        "D:/outtakes/a.png"
    );
    assert_eq!(strip_root("D:/out/a.png", "D:/out/"), "a.png");
}

#[test]
fn hosts_a_phone_or_this_pc_would_use_are_allowed() {
    for h in [
        "localhost:4882",
        "127.0.0.1:4882",
        "[::1]:4882",
        "[::1]",
        "localhost",
        "LOCALHOST:4882",
    ] {
        assert!(host_allowed(Some(h), true), "{h}");
        assert!(host_allowed(Some(h), false), "{h}");
    }
    for h in [
        "192.168.50.10:4882",
        "100.121.189.6:4882",
        "desktop-abc:4882",
        "pc.local:4882",
        "pc.tail1234.ts.net",
    ] {
        assert!(host_allowed(Some(h), false), "{h}");
    }
    assert!(host_allowed(Some("pc.tail1234.ts.net"), true));
    assert!(host_allowed(None, true));
}

#[test]
fn a_public_name_pointed_at_this_pc_is_refused() {
    for h in [
        "evil.example.com:4882",
        "attacker.com",
        "127.0.0.1.nip.io:4882",
        "localhost.evil.com",
        "a:b:c",
        "[::1]evil:4882",
        "[::1]:",
        "[::1]:abc",
    ] {
        assert!(!host_allowed(Some(h), false), "{h}");
        assert!(!host_allowed(Some(h), true), "{h}");
    }
    assert!(!host_allowed(Some("192.168.50.10:4882"), true));
    assert!(!host_allowed(Some("desktop-abc"), true));
}

#[tokio::test]
async fn the_server_checks_the_host_and_the_password_and_shares_nothing_cross_origin() {
    let dir = tempfile::tempdir().unwrap();
    let auth = Arc::new(Auth::new(Some("pw".to_string())));
    let app = behind_host_guard(
        behind_login(router(test_server_state(dir.path())), auth),
        false,
    );
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap()
    });
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let rebound = client
        .get(format!("{base}/api/state"))
        .header(reqwest::header::HOST, "evil.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(rebound.status(), 403);

    assert_eq!(
        client
            .get(format!("{base}/api/state"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let page = client.get(format!("{base}/")).send().await.unwrap();
    assert_eq!(page.status(), 401);
    assert!(page.text().await.unwrap().contains(r#"action="/login""#));

    let wrong = client
        .post(format!("{base}/login"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("password=nope")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 401);
    let signed_in = client
        .post(format!("{base}/login"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("password=pw")
        .send()
        .await
        .unwrap();
    assert_eq!(signed_in.status(), 303);
    let cookie = signed_in
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    assert!(!cookie.contains("pw"));

    let state = client
        .get(format!("{base}/api/state"))
        .header(reqwest::header::COOKIE, &cookie)
        .header(reqwest::header::ORIGIN, "http://evil.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(state.status(), 200);
    assert!(state
        .headers()
        .get(reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN)
        .is_none());

    let preflight = client
        .request(reqwest::Method::OPTIONS, format!("{base}/api/action"))
        .header(reqwest::header::ORIGIN, "http://evil.example.com")
        .header(reqwest::header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .send()
        .await
        .unwrap();
    assert!(preflight
        .headers()
        .get(reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN)
        .is_none());
}

#[test]
fn query_filter_matches_prompts_and_exclusions() {
    let entries = vec![
        ImageEntry {
            path: "D:/out/a.png".into(),
            name: "a.png".into(),
            mtime: 1,
            w: None,
            h: None,
        },
        ImageEntry {
            path: "D:/out/b.png".into(),
            name: "b.png".into(),
            mtime: 2,
            w: None,
            h: None,
        },
        ImageEntry {
            path: "D:/out/c_sunset.png".into(),
            name: "c_sunset.png".into(),
            mtime: 3,
            w: None,
            h: None,
        },
    ];
    let mut map = HashMap::new();
    map.insert(
        "D:/out/a.png".into(),
        Some("1girl, blue eyes, smile".into()),
    );
    map.insert(
        "D:/out/b.png".into(),
        Some("1girl, red eyes, monochrome".into()),
    );
    map.insert(
        "D:/out/c_sunset.png".into(),
        Some("scenery, outdoors".into()),
    );
    let host = DiskTestHost::with_prompts(map);

    let res = filter_entries_by_query(&entries, "1girl, -monochrome", "D:/out", Some(&host));
    assert_eq!(res.len(), 1);
    assert_eq!(res[0].name, "a.png");

    let by_name = filter_entries_by_query(&entries, "sunset", "D:/out", Some(&host));
    assert_eq!(by_name.len(), 1);
    assert_eq!(by_name[0].name, "c_sunset.png");
}

#[test]
fn unindexed_search_is_not_truncated_at_150_images() {
    let dir = tempfile::tempdir().unwrap();
    let host = DiskTestHost::new();
    let mut entries = Vec::with_capacity(200);
    for i in 0..200 {
        let p = dir.path().join(format!("img_{:03}.png", i));
        fs::write(&p, b"x").unwrap();
        if i == 195 {
            fs::write(
                PathBuf::from(format!("{}.prompt", p.display())),
                "rare_dragon_needle, masterpiece",
            )
            .unwrap();
        }
        entries.push(ImageEntry {
            path: p.to_string_lossy().to_string(),
            name: format!("img_{:03}.png", i),
            mtime: i as u64,
            w: None,
            h: None,
        });
    }

    let res = filter_entries_by_query(
        &entries,
        "rare_dragon_needle",
        &dir.path().to_string_lossy(),
        Some(&host),
    );
    assert_eq!(res.len(), 1);
    assert_eq!(res[0].name, "img_195.png");
}

#[tokio::test]
async fn info_endpoint_returns_dimensions_and_prompt_and_guards_access() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let img_path = dir.path().join("sample.png");
    let out_path = outside.path().join("secret.png");
    png(&img_path, 16, 24);
    png(&out_path, 8, 8);

    let state = test_server_state(dir.path());
    {
        let mut map = HashMap::new();
        map.insert(
            img_path.to_string_lossy().to_string(),
            Some("masterpiece, 1girl, silver hair".into()),
        );
        state.lock().unwrap().host = Some(Arc::new(DiskTestHost::with_prompts(map)));
    }

    let app = router(state);
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();

    let forbidden = client
        .get(format!("{base}/api/info"))
        .query(&[("path", out_path.to_string_lossy().as_ref())])
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden.status(), 403);

    let ok = client
        .get(format!("{base}/api/info"))
        .query(&[("path", img_path.to_string_lossy().as_ref())])
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
    let info: ImageInfoResponse = ok.json().await.unwrap();
    assert_eq!(info.w, Some(16));
    assert_eq!(info.h, Some(24));
    assert_eq!(
        info.prompt.as_deref(),
        Some("masterpiece, 1girl, silver hair")
    );
}

#[tokio::test]
async fn image_download_streams_and_sanitizes_control_chars_without_panicking() {
    let dir = tempfile::tempdir().unwrap();
    // Also verify non-ASCII Korean filename + sanitize_header_filename on control chars.
    let img_path = dir.path().join("한글_그림.png");
    png(&img_path, 4, 4);
    let expected = fs::read(&img_path).unwrap();

    let state = test_server_state(dir.path());
    let app = router(state);
    let resp = app
        .oneshot(
            axum::http::Request::builder()
                .uri(format!(
                    "/api/image?path={}&dl=1",
                    percent_encoding::utf8_percent_encode(
                        &img_path.to_string_lossy(),
                        percent_encoding::NON_ALPHANUMERIC
                    )
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let cd = resp
        .headers()
        .get(axum::http::header::CONTENT_DISPOSITION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(cd.contains("filename*=UTF-8''"));
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(bytes.as_ref(), expected.as_slice());

    // Header sanitizer strips \r, \n, \0, quotes, backslash, semicolon
    let sanitized = sanitize_header_filename("evil\r\n\0\";\\.png");
    assert!(!sanitized.chars().any(|c| c.is_ascii_control()));
    assert!(!sanitized.contains('"'));
    assert!(!sanitized.contains('\\'));
    assert!(!sanitized.contains(';'));
}

#[tokio::test]
async fn controller_recovers_from_bind_failure_and_restarts_cleanly_on_same_port() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_server_state(dir.path());
    let controller = MobileServerController::new(state.clone());

    // Occupy a port to force a bind failure.
    let blocker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy_port = blocker.local_addr().unwrap().port();
    let folder = dir.path().to_string_lossy().replace('\\', "/");

    let err = controller
        .apply_settings(
            MobileServerSettings {
                enabled: true,
                port: busy_port,
                local_only: true,
                authorized_folders: vec![folder.clone()],
                nsfw_tags: Vec::new(),
            },
            Vec::new(),
            None,
        )
        .await;
    assert!(err.is_err());
    let st = controller.status();
    assert!(!st.running);
    assert!(st.url.is_none());
    assert!(state.lock().unwrap().handle.is_none());

    drop(blocker);

    // Now binding the exact same port must succeed immediately.
    let ok = controller
        .apply_settings(
            MobileServerSettings {
                enabled: true,
                port: busy_port,
                local_only: true,
                authorized_folders: vec![folder.clone()],
                nsfw_tags: Vec::new(),
            },
            Vec::new(),
            None,
        )
        .await
        .unwrap();
    assert!(ok.running);
    assert_eq!(ok.bound_port, Some(busy_port));
    assert!(ok.url.is_some());

    // Rapid restart (toggling local_only/port -> same port) must await shutdown and not race.
    let restarted = controller
        .apply_settings(
            MobileServerSettings {
                enabled: true,
                port: busy_port,
                local_only: false,
                authorized_folders: vec![folder.clone()],
                nsfw_tags: Vec::new(),
            },
            Vec::new(),
            None,
        )
        .await
        .unwrap();
    assert!(restarted.running);

    let stopped = controller.stop().await;
    assert!(!stopped.running);
    assert!(stopped.url.is_none());
    assert!(state.lock().unwrap().handle.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_serve_on_same_port_never_clobbers_active_server() {
    for _ in 0..3 {
        let dir = tempfile::tempdir().unwrap();
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let state = test_server_state(dir.path());
        {
            let mut gs = state.lock().unwrap();
            gs.settings.port = port;
            gs.settings.local_only = true;
        }

        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let mut t1 = tokio::spawn({
            let st = state.clone();
            let b = barrier.clone();
            async move {
                b.wait().await;
                serve(st, None).await
            }
        });
        let mut t2 = tokio::spawn({
            let st = state.clone();
            let b = barrier.clone();
            async move {
                b.wait().await;
                serve(st, None).await
            }
        });

        // Wait for the losing task to exit (either Ok(()) on entry/re-check or Err(bind_err)),
        // while the active server continues running.
        let survivor = tokio::select! {
            res = &mut t1 => {
                let _ = res.unwrap();
                t2
            }
            res = &mut t2 => {
                let _ = res.unwrap();
                t1
            }
        };

        // Give the winning task a moment to populate gs.handle if the loser exited during bind.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if state.lock().unwrap().handle.is_some()
                || survivor.is_finished()
                || tokio::time::Instant::now() >= deadline
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        let shutdown_tx = {
            let mut gs = state.lock().unwrap();
            assert!(gs.handle.is_some(), "active handle was clobbered");
            assert!(
                gs.status.running,
                "active server status.running was clobbered"
            );
            assert_eq!(gs.status.bound_port, Some(port));
            assert!(
                gs.status.last_error.is_none(),
                "losing serve() overwrote active status.last_error: {:?}",
                gs.status.last_error
            );
            gs.handle.take().unwrap().shutdown_tx
        };
        let _ = shutdown_tx.send(());
        assert_eq!(survivor.await.unwrap(), Ok(()));
    }
}

#[test]
fn watcher_deduper_unit_suppresses_inflight_and_same_mtime_size() {
    let mut d = WatcherDeduper::default();
    assert!(d.begin("d:/out/a.png"));
    assert!(
        !d.begin("d:/out/a.png"),
        "duplicate while inflight is suppressed"
    );
    d.finish_inflight("d:/out/a.png");

    assert!(d.should_emit("d:/out/a.png", 1000, 42));
    assert!(
        !d.should_emit("d:/out/a.png", 1000, 42),
        "same (mtime, size) suppressed"
    );
    assert!(
        d.should_emit("d:/out/a.png", 1001, 42),
        "updated mtime emits again"
    );
}

#[tokio::test]
async fn watcher_deduper_suppresses_duplicate_bursts() {
    let dir = tempfile::tempdir().unwrap();
    let watch_dir = dir
        .path()
        .canonicalize()
        .unwrap_or_else(|_| dir.path().to_path_buf());
    let state = test_server_state(&watch_dir);
    let folder_norm = normalize_folder_key(&watch_dir.to_string_lossy());
    let _sub = acquire_feed_watcher(&state, &folder_norm).expect("watcher started");
    let mut rx = state.lock().unwrap().feed_tx.subscribe();

    let p = watch_dir.join("burst.png");
    let tmp = watch_dir.join("burst.tmp");
    let img = image::DynamicImage::ImageRgb8(image::RgbImage::new(6, 6));
    img.save_with_format(&tmp, image::ImageFormat::Png).unwrap();
    fs::rename(&tmp, &p).unwrap();

    // Wait for the first event, then confirm no duplicate arrives within 500ms.
    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("expected live feed event")
        .unwrap();
    assert_eq!(ev.name, "burst.png");
    assert_eq!((ev.w, ev.h), (Some(6), Some(6)));

    let second = tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv()).await;
    assert!(second.is_err(), "duplicate SSE event should be suppressed");
}

#[tokio::test]
async fn thumb_and_subfolders_endpoints_work_and_enforce_root_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("alpha")).unwrap();
    fs::create_dir_all(dir.path().join("_Keep")).unwrap();
    fs::create_dir_all(dir.path().join(".hidden")).unwrap();
    let img = dir.path().join("pic.png");
    let out_img = outside.path().join("secret.png");
    png(&img, 16, 16);
    png(&out_img, 8, 8);

    let app = router(test_server_state(dir.path()));

    // Subfolders: alpha before _Keep, .hidden excluded
    let sub_resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri(format!(
                    "/api/subfolders?path={}",
                    percent_encoding::utf8_percent_encode(
                        &dir.path().to_string_lossy(),
                        percent_encoding::NON_ALPHANUMERIC
                    )
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sub_resp.status(), StatusCode::OK);
    let subs: Vec<serde_json::Value> = serde_json::from_slice(
        &axum::body::to_bytes(sub_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let names: Vec<&str> = subs.iter().filter_map(|v| v["name"].as_str()).collect();
    assert_eq!(names, vec!["alpha", "_Keep"]);

    // Thumbnail: 200 JPEG for authorized image, 403 for outside image
    let thumb_ok = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri(format!(
                    "/api/thumb?path={}&size=128",
                    percent_encoding::utf8_percent_encode(
                        &img.to_string_lossy(),
                        percent_encoding::NON_ALPHANUMERIC
                    )
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(thumb_ok.status(), StatusCode::OK);
    assert_eq!(
        thumb_ok
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap(),
        "image/jpeg"
    );

    let thumb_denied = app
        .oneshot(
            axum::http::Request::builder()
                .uri(format!(
                    "/api/thumb?path={}",
                    percent_encoding::utf8_percent_encode(
                        &out_img.to_string_lossy(),
                        percent_encoding::NON_ALPHANUMERIC
                    )
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(thumb_denied.status(), StatusCode::FORBIDDEN);
}

#[test]
fn sfw_listing_hides_unreadable_corrupt_files_as_unknown() {
    struct CorruptRejectingHost;
    impl FeedHost for CorruptRejectingHost {
        fn folder_prompts(&self, _folder: &str) -> HashMap<String, Option<String>> {
            HashMap::new()
        }
        fn keep(&self, _path: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn trash(&self, _path: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn undo(&self, _original: &str, _current: &str) -> Result<String, String> {
            Err("unsupported".into())
        }
        fn read_metadata(&self, path: &Path) -> Result<comfy_core::types::ImageMetadata, String> {
            comfy_core::metadata::read_metadata_verified(path)
        }
        fn thumbnail_file(&self, _path: &str, _size: u32) -> Result<PathBuf, String> {
            Err("unsupported".into())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("clean.png");
    png(&good, 4, 4);

    let corrupt = dir.path().join("corrupt.png");
    let mut bad_bytes = fs::read(&good).unwrap();
    bad_bytes[32] ^= 0xFF;
    fs::write(&corrupt, &bad_bytes).unwrap();

    let host = CorruptRejectingHost;
    let sfw = SfwCtx {
        matcher: NsfwMatcher::new(&["nsfw".to_string()]),
        indexed: HashMap::new(),
    };
    let listing = list_folder_images(
        &dir.path().to_string_lossy(),
        Order::NameAsc,
        Some(&sfw),
        Some(&host),
    );
    let visible: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(visible, vec!["clean.png"]);
    assert_eq!(listing.hidden_nsfw, 0);
    assert_eq!(listing.hidden_unknown, 1);
}

#[test]
fn offline_unc_path_is_rejected_lexically_in_under_100ms_when_roots_are_local_or_empty() {
    let dir = tempfile::tempdir().unwrap();
    let canonical_local = dir.path().canonicalize().unwrap();

    assert!(is_device_namespace_path(Path::new(
        r"\\?\GLOBALROOT\Device\Mup\198.51.100.247\offline_share"
    )));
    assert!(is_device_namespace_path(Path::new(
        "//?/GLOBALROOT/Device/Mup/198.51.100.246/offline_share"
    )));
    assert!(is_device_namespace_path(Path::new(
        r"\\?\Volume{00000000-0000-0000-0000-000000000000}\offline"
    )));
    assert!(is_device_namespace_path(Path::new(r"\\?\Pipe\offline")));
    assert!(is_device_namespace_path(Path::new(
        r"\\?\HarddiskVolume1\offline"
    )));
    assert!(is_device_namespace_path(Path::new("//?")));
    assert!(is_device_namespace_path(Path::new("//?/")));
    assert!(is_device_namespace_path(Path::new(
        r"\??\GLOBALROOT\Device\Mup\203.0.113.81\offline_share"
    )));
    assert!(is_device_namespace_path(Path::new(
        r"\??\GLOBALROOT\Device\LanmanRedirector\198.51.100.104\share"
    )));
    assert!(is_device_namespace_path(Path::new(
        r"\??\UNC\203.0.113.83\offline_share"
    )));
    assert!(is_device_namespace_path(Path::new(
        r"///??/GLOBALROOT/Device/Mup/203.0.113.99/offline_share"
    )));
    assert!(is_device_namespace_path(Path::new(
        r"\Device\Mup\203.0.113.98\offline_share"
    )));
    assert!(is_device_namespace_path(Path::new(
        "//device/Mup/203.0.113.98/offline_share"
    )));
    assert!(is_device_namespace_path(Path::new(
        r"\\Device\Mup\203.0.113.98\offline_share"
    )));
    assert!(is_device_namespace_path(Path::new(
        r"\DosDevices\UNC\203.0.113.97\offline_share"
    )));
    assert!(is_device_namespace_path(Path::new(
        "//dosdevices/UNC/203.0.113.97/offline_share"
    )));
    assert!(is_device_namespace_path(Path::new(
        r"\\DosDevices\UNC\203.0.113.97\offline_share"
    )));
    assert!(is_device_namespace_path(Path::new(
        r"///?/UNC/203.0.113.96/offline_share"
    )));
    assert!(is_device_namespace_path(Path::new(
        r"///./UNC/203.0.113.95/offline_share"
    )));
    assert!(!is_device_namespace_path(Path::new(r"\\?\C:")));
    assert!(!is_device_namespace_path(Path::new(r"\\?\C:\dir\a.png")));
    assert!(!is_device_namespace_path(Path::new("//?/C:/dir/a.png")));
    assert!(!is_device_namespace_path(Path::new(r"C:\dir\a.png")));
    assert!(!is_device_namespace_path(Path::new("C:/dir/a.png")));
    assert!(!is_device_namespace_path(Path::new(r"\\?\UNC\nas\share")));
    assert!(!is_device_namespace_path(Path::new(r"\\?\Unc\nas\share")));

    let t0 = std::time::Instant::now();
    for p in [
        "//192.0.2.254/offline_share",
        r"\\192.0.2.254\offline_share\sub\img.png",
        "//192.0.2.254",
        r"\\?\Unc\192.0.2.254\offline_share",
        r"\\.\UNC\192.0.2.254\offline_share",
        r"\\.\PhysicalDrive0",
        r"\\?\GLOBALROOT\Device\Mup\198.51.100.247\offline_share",
        "//?/GLOBALROOT/Device/Mup/198.51.100.246/offline_share",
        r"\\?\Volume{00000000-0000-0000-0000-000000000000}\offline",
        r"\\?\Pipe\offline",
        r"\\?\UNC",
        r"\\?\UNC\\198.51.100.245\offline_share",
        r"\??\GLOBALROOT\Device\Mup\203.0.113.81\offline_share",
        r"\??\GLOBALROOT\Device\LanmanRedirector\198.51.100.104\share",
        r"\??\UNC\203.0.113.83\offline_share",
        r"///??/GLOBALROOT/Device/Mup/203.0.113.99/offline_share",
        r"\Device\Mup\203.0.113.98\offline_share",
        r"\DosDevices\UNC\203.0.113.97\offline_share",
        r"///?/UNC/203.0.113.96/offline_share",
        r"////203.0.113.95/offline_share",
    ] {
        assert!(
            !is_under_resolved_roots(Path::new(p), &[]),
            "empty roots: {p}"
        );
        assert!(
            !is_under_resolved_roots(Path::new(p), std::slice::from_ref(&canonical_local)),
            "local root: {p}"
        );
    }
    assert!(is_under_resolved_roots(
        &canonical_local,
        std::slice::from_ref(&canonical_local)
    ));
    let local_fwd = comfy_core::normalize_path(&dir.path().to_string_lossy());
    assert!(is_under_resolved_roots(
        Path::new(&local_fwd),
        std::slice::from_ref(&canonical_local)
    ));
    assert!(is_under_resolved_roots(
        dir.path(),
        std::slice::from_ref(&canonical_local)
    ));
    let unc_root = [PathBuf::from(r"\\?\UNC\nas\share")];
    assert!(passes_lexical_root_precheck(
        Path::new(r"\\nas\share\sub\a.png"),
        &unc_root
    ));
    assert!(passes_lexical_root_precheck(
        Path::new("//nas/share/sub/a.png"),
        &unc_root
    ));
    assert!(passes_lexical_root_precheck(
        Path::new(r"\\?\UNC\nas\share\sub\a.png"),
        &unc_root
    ));
    assert!(!passes_lexical_root_precheck(
        Path::new(r"\??\UNC\nas\share\sub\a.png"),
        &unc_root
    ));
    assert!(!passes_lexical_root_precheck(
        Path::new(r"///?/UNC/nas/share/sub/a.png"),
        &unc_root
    ));
    assert!(
        t0.elapsed() < std::time::Duration::from_millis(100),
        "UNC/device-namespace rejection stalled for {:?}",
        t0.elapsed()
    );
}

#[tokio::test]
async fn subfolders_endpoint_rejects_offline_unc_with_403_without_blocking() {
    use futures_util::FutureExt;

    let dir = tempfile::tempdir().unwrap();
    let state = test_server_state(dir.path());
    let resolved_roots = {
        let gs = state.lock().unwrap();
        gs.authorized_roots.resolved().to_vec()
    };
    let app = router(state);

    for raw_path in [
        "//192.0.2.254/offline_share",
        "//?/Unc/198.51.100.254/offline_share",
        "//./UNC/198.51.100.254/offline_share",
        r"\\?\GLOBALROOT\Device\Mup\198.51.100.247\offline_share",
        "//?/GLOBALROOT/Device/Mup/198.51.100.246/offline_share",
        r"\\?\Volume{00000000-0000-0000-0000-000000000000}\offline",
        r"\??\GLOBALROOT\Device\Mup\203.0.113.81\offline_share",
        r"\??\GLOBALROOT\Device\LanmanRedirector\198.51.100.104\share",
        r"\??\UNC\203.0.113.83\offline_share",
        r"///??/GLOBALROOT/Device/Mup/203.0.113.99/offline_share",
        r"\Device\Mup\203.0.113.98\offline_share",
        "//device/Mup/203.0.113.98/offline_share",
        "//dosdevices/UNC/203.0.113.97/offline_share",
    ] {
        // Deterministic non-blocking guarantee: lexical precheck rejects before any
        // `spawn_blocking` / `canonicalize()` syscall, and `authorize_path` resolves
        // on its very first poll (`now_or_never()`).
        assert!(
            !passes_lexical_root_precheck(Path::new(raw_path), &resolved_roots),
            "lexical precheck must reject offline/device path: {raw_path}"
        );
        assert_eq!(
            authorize_path(PathBuf::from(raw_path), resolved_roots.clone()).now_or_never(),
            Some(false),
            "authorize_path must not yield/block on: {raw_path}"
        );

        let encoded =
            percent_encoding::utf8_percent_encode(raw_path, percent_encoding::NON_ALPHANUMERIC);
        let uri = format!("/api/subfolders?path={encoded}");
        let resp = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri(&uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .now_or_never()
            .expect("handler must resolve immediately with 403 without yielding to I/O")
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "raw_path={raw_path}");
    }
}

#[test]
fn device_namespace_rules_cover_double_slash_and_scope_posix_paths() {
    assert!(is_device_namespace_path(Path::new("//device/Mup/share")));
    assert!(is_device_namespace_path(Path::new(r"\\device\Mup\share")));
    assert!(is_device_namespace_path(Path::new(
        "//dosdevices/UNC/nas/s"
    )));
    assert!(is_device_namespace_path(Path::new(
        r"\\dosdevices\UNC\nas\s"
    )));
    assert!(is_device_namespace_path(Path::new("//??/GLOBALROOT/x")));
    assert!(is_device_namespace_path(Path::new(r"\Device\Mup\share")));
    assert!(is_device_namespace_path(Path::new(r"\DosDevices\UNC\s")));

    #[cfg(windows)]
    {
        assert!(is_device_namespace_path(Path::new("/device/Mup/share")));
        assert!(is_device_namespace_path(Path::new("/dosdevices/UNC/s")));
    }
    #[cfg(not(windows))]
    {
        assert!(!is_device_namespace_path(Path::new("/device/renders")));
        assert!(!is_device_namespace_path(Path::new("/dosdevices/renders")));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apply_settings_with_unreachable_unc_never_stalls_status_or_mutex() {
    let dir = tempfile::tempdir().unwrap();
    let state = test_server_state(dir.path());
    let existing_key = "//nas/existing_share".to_string();
    let existing_resolved = dir.path().canonicalize().unwrap();
    {
        let mut gs = state.lock().unwrap();
        gs.authorized_roots
            .resolved_by_key
            .insert(existing_key.clone(), existing_resolved.clone());
        gs.authorized_roots.resolved.push(existing_resolved.clone());
        gs.authorized_roots.source_keys.push(existing_key.clone());
    }

    let controller = Arc::new(MobileServerController::new(state.clone()));
    let offline_unc = r"\\192.0.2.254\offline_share".to_string();

    // Part 1: Simulate a canonicalize() call that blocks inside `spawn_blocking` until
    // released (simulating Windows's 21s SMB TCP timeout), verifying:
    // - `controller.status()` returns immediately while `apply_settings` is in flight,
    // - `apply_settings` finishes within bounded `remote_timeout`,
    // - prior resolved root is preserved and new unreachable UNC gets safe normalized fallback.
    let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(Some(release_rx)));
    let entered_clone = entered.clone();
    let release_rx_clone = release_rx.clone();

    let ctrl_task = controller.clone();
    let existing_for_task = existing_key.clone();
    let offline_for_task = offline_unc.clone();
    let apply_fut = tokio::spawn(async move {
        ctrl_task
            .apply_settings_with_resolver(
                MobileServerSettings {
                    enabled: false,
                    port: 0,
                    local_only: true,
                    authorized_folders: vec![existing_for_task, offline_for_task],
                    nsfw_tags: Vec::new(),
                },
                Vec::new(),
                None,
                std::time::Duration::from_millis(120),
                move |p| {
                    if is_unc_like_path(p) {
                        entered_clone.store(true, std::sync::atomic::Ordering::Release);
                        if let Some(rx) = release_rx_clone.lock().unwrap().take() {
                            let _ = rx.recv_timeout(std::time::Duration::from_secs(5));
                        }
                        return None;
                    }
                    p.canonicalize().ok()
                },
            )
            .await
    });

    while !entered.load(std::sync::atomic::Ordering::Acquire) {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(
        !apply_fut.is_finished(),
        "apply_settings must still be waiting on bounded UNC timeout"
    );
    // Mutex MUST NOT be held while `spawn_blocking` canonicalizes UNC roots.
    let _lock_check = state
        .try_lock()
        .expect("GlobalMobileState mutex must be free");
    drop(_lock_check);
    let st_while_inflight = controller.status();
    assert!(!st_while_inflight.running);

    let apply_res = apply_fut.await.unwrap().unwrap();
    assert!(!apply_res.running);
    let _ = release_tx.send(());

    {
        let gs = state.lock().unwrap();
        let resolved = gs.authorized_roots.resolved();
        assert!(
            resolved.contains(&existing_resolved),
            "prior resolved root should be preserved on timeout: {resolved:?}"
        );
        let expected_fallback = safe_normalized_unc_fallback(&offline_unc).unwrap();
        assert!(
            resolved.contains(&expected_fallback),
            "unreachable UNC should fall back to safe normalized path {expected_fallback:?}: {resolved:?}"
        );
    }

    // Part 2: Real `apply_settings` with unreachable `\\192.0.2.254\offline_share`
    // completes in bounded time (well under Windows's 21s SMB timeout).
    let t_real = std::time::Instant::now();
    let real_res = controller
        .apply_settings(
            MobileServerSettings {
                enabled: false,
                port: 0,
                local_only: true,
                authorized_folders: vec![
                    dir.path().to_string_lossy().to_string(),
                    r"\\192.0.2.254\offline_share_2".to_string(),
                ],
                nsfw_tags: Vec::new(),
            },
            Vec::new(),
            None,
        )
        .await
        .unwrap();
    assert!(!real_res.running);
    assert!(
        t_real.elapsed() < std::time::Duration::from_secs(3),
        "real apply_settings on offline UNC stalled for {:?}",
        t_real.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_frees_bound_port_even_when_child_spawned_while_listening() {
    struct ChildGuard(Option<std::process::Child>);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let state = test_server_state(dir.path());
    let controller = MobileServerController::new(state);
    let folder = dir.path().to_string_lossy().replace('\\', "/");

    let status = controller
        .apply_settings(
            MobileServerSettings {
                enabled: true,
                port: 0,
                local_only: true,
                authorized_folders: vec![folder],
                nsfw_tags: Vec::new(),
            },
            Vec::new(),
            None,
        )
        .await
        .unwrap();
    assert!(status.running);
    let port = status.bound_port.expect("ephemeral bound port");
    let addr = SocketAddr::from(([127, 0, 0, 1], port));

    // Verify the server is live before spawning the child process.
    {
        let client = reqwest::Client::builder()
            .pool_max_idle_per_host(0)
            .no_proxy()
            .build()
            .unwrap();
        let resp = client
            .get(format!("http://{addr}/api/state"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // Spawn a long-lived child with piped stdout (which forces `bInheritHandles = TRUE`
    // on Windows `CreateProcessW`) while the mobile listener is active.
    #[cfg(windows)]
    let mut cmd = {
        let mut c = std::process::Command::new("ping");
        c.args(["-n", "30", "127.0.0.1"]);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = std::process::Command::new("sleep");
        c.arg("15");
        c
    };
    let child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn long-lived child process");
    let mut guard = ChildGuard(Some(child));

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        guard.0.as_mut().unwrap().try_wait().unwrap().is_none(),
        "child process must still be alive before controller.stop()"
    );

    let stopped = controller.stop().await;
    assert!(!stopped.running);
    assert!(stopped.bound_port.is_none());

    // Child must still be alive while we verify the port is completely closed & rebindable.
    assert!(
        guard.0.as_mut().unwrap().try_wait().unwrap().is_none(),
        "child process must still be alive after controller.stop()"
    );

    let connect_err = tokio::task::spawn_blocking(move || {
        let err = std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(5))
            .expect_err(
                "port must refuse connections after controller.stop() even with live child",
            );
        let rebind = std::net::TcpListener::bind(addr)
            .expect("bound port must be rebindable immediately while child is still alive");
        drop(rebind);
        err
    })
    .await
    .unwrap();
    assert_eq!(
        connect_err.kind(),
        std::io::ErrorKind::ConnectionRefused,
        "unexpected connect error kind: {connect_err:?}"
    );
}
