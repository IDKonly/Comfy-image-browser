//! NSFW keyword matching (`RegexSet`) and pure move-planning helpers.

use crate::db::DbState;
use crate::paths::{normalize_folder_scope, normalize_path};
use regex::{Regex, RegexSet};
use std::path::Path;

/// Default NSFW keyword set, seeded into settings and the mobile server's initial state.
/// Kept as base forms — plural/`-es` variants are handled by [`NsfwMatcher`], so `"nipple"`
/// already covers `"nipples"`.
pub fn default_nsfw_tags() -> Vec<String> {
    [
        "sex",
        "nsfw",
        "nude",
        "nudity",
        "naked",
        "topless",
        "bottomless",
        "nipple",
        "areola",
        "penis",
        "pussy",
        "vagina",
        "vaginal",
        "anus",
        "clitoris",
        "testicle",
        "cum",
        "ejaculation",
        "penetration",
        "fellatio",
        "cunnilingus",
        "masturbation",
        "pubic",
        "ahegao",
        "cameltoe",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Compiled single-pass set of NSFW keyword matchers.
///
/// A keyword matches as a whole word with an optional plural suffix (`s`/`es`):
/// `"sex"` matches `"sex"`/`"sexes"` but not `"sexy"`/`"unisex"`; `"nipple"` also matches
/// `"nipples"`. Word boundaries are any non-alphanumeric character.
pub struct NsfwMatcher {
    set: RegexSet,
}

impl NsfwMatcher {
    pub fn new(tags: &[String]) -> Self {
        let mut patterns = Vec::with_capacity(tags.len());
        for tag in tags {
            let t = tag.trim().to_lowercase();
            if t.is_empty() {
                continue;
            }
            let escaped = regex::escape(&t);
            // (boundary)(keyword)(optional es|s)(boundary). Text is lowercased before matching.
            patterns.push(format!(
                r"(^|[^a-z0-9])(?:{})(?:es|s)?([^a-z0-9]|$)",
                escaped
            ));
        }

        let set = if patterns.is_empty() {
            RegexSet::empty()
        } else {
            match RegexSet::new(&patterns) {
                Ok(set) => set,
                Err(_) => {
                    let valid: Vec<String> = patterns
                        .into_iter()
                        .filter(|p| Regex::new(p).is_ok())
                        .collect();
                    RegexSet::new(&valid).unwrap_or_else(|_| RegexSet::empty())
                }
            }
        };

        Self { set }
    }

    pub fn is_empty(&self) -> bool {
        self.set.is_empty()
    }

    /// Match against text the caller has already lowercased — lets hot loops that
    /// probe several matchers per line lowercase the line once instead of per probe.
    pub fn matches_lowercase(&self, lower: &str) -> bool {
        !self.set.is_empty() && self.set.is_match(lower)
    }

    fn matches_text(&self, text: &str) -> bool {
        if self.set.is_empty() {
            return false;
        }
        self.matches_lowercase(&text.to_lowercase())
    }

    /// NSFW is judged from the POSITIVE prompt and the filename only — never the negative
    /// prompt, since users put `"nsfw"`/`"nude"` there to *avoid* such content.
    pub fn is_nsfw(&self, prompt: Option<&str>, name: Option<&str>) -> bool {
        if let Some(p) = prompt {
            if self.matches_text(p) {
                return true;
            }
        }
        if let Some(n) = name {
            if self.matches_text(n) {
                return true;
            }
        }
        false
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NsfwPlan {
    pub scanned: usize,
    pub to_move: Vec<String>,
}

fn path_segments(norm: &str) -> Vec<&str> {
    if norm == "/" {
        return vec![""];
    }
    if norm == "//" {
        return vec!["", ""];
    }
    norm.trim_end_matches('/').split('/').collect()
}

fn seg_eq_ci(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || (!a.is_ascii() && a.to_lowercase() == b.to_lowercase())
}

fn is_already_in_nsfw_folder(root_scope: &str, image_path: &str) -> bool {
    let norm_scope = normalize_folder_scope(root_scope);
    let norm_img = normalize_path(image_path);

    let Some((dirs_part, _file)) = norm_img.rsplit_once('/') else {
        return false;
    };
    let dir_segs: Vec<&str> = if dirs_part.is_empty() {
        vec![""]
    } else {
        dirs_part.split('/').collect()
    };
    let scope_segs = path_segments(&norm_scope);

    // Preserve no-nesting when `root_scope` itself is `.../nsfw` (immediate parent is `nsfw`).
    if dir_segs
        .last()
        .is_some_and(|last| last.eq_ignore_ascii_case("nsfw"))
    {
        return true;
    }

    if dir_segs.len() >= scope_segs.len()
        && dir_segs[..scope_segs.len()]
            .iter()
            .zip(scope_segs.iter())
            .all(|(a, b)| seg_eq_ci(a, b))
    {
        return dir_segs[scope_segs.len()..]
            .iter()
            .any(|seg| seg.eq_ignore_ascii_case("nsfw"));
    }

    false
}

/// Plan which indexed images under `root` should be moved into `<root>/nsfw`.
///
/// Pure planning step shared between Phase 1 `file_ops::classify_nsfw` and Phase 2 GPUI.
pub fn plan_nsfw_moves(
    db: &DbState,
    root: &Path,
    recursive: bool,
    matcher: &NsfwMatcher,
) -> Result<NsfwPlan, String> {
    if matcher.is_empty() {
        return Ok(NsfwPlan::default());
    }
    if !root.exists() {
        return Err("Root path does not exist".to_string());
    }
    let root_scope = normalize_folder_scope(&root.to_string_lossy());
    let images = db.read(|conn| {
        conn.get_all_images_with_tags(&root_scope, recursive)
            .map_err(|e| e.to_string())
    })?;
    let scanned = images.len();

    let mut to_move = Vec::new();
    for img in images {
        if crate::file_ops::has_bucket_ancestor(Path::new(&img.path))
            || is_already_in_nsfw_folder(&root_scope, &img.path)
        {
            continue;
        }
        if matcher.is_nsfw(img.prompt.as_deref(), Some(&img.name)) {
            to_move.push(normalize_path(&img.path));
        }
    }

    Ok(NsfwPlan { scanned, to_move })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::DB;
    use crate::types::{ImageInfo, ImageMetadata};

    fn matcher() -> NsfwMatcher {
        NsfwMatcher::new(&["sex".into(), "nipple".into(), "pussy".into()])
    }

    #[test]
    fn whole_word_matches() {
        let m = matcher();
        assert!(m.is_nsfw(Some("1girl, sex, indoors"), None));
        assert!(m.is_nsfw(Some("exposed nipples"), None)); // plural
        assert!(m.is_nsfw(Some("pussy"), None));
    }

    #[test]
    fn avoids_false_positives() {
        let m = matcher();
        assert!(!m.is_nsfw(Some("sexy dress, unisex"), None));
        assert!(!m.is_nsfw(Some("a landscape photo"), None));
    }

    #[test]
    fn empty_matcher_never_matches() {
        let m = NsfwMatcher::new(&[]);
        assert!(m.is_empty());
        assert!(!m.is_nsfw(Some("sex"), Some("sex.png")));
    }

    #[test]
    fn regex_set_handles_case_es_plural_and_filename() {
        let m = NsfwMatcher::new(&default_nsfw_tags());
        assert!(m.is_nsfw(Some("1girl, SEXES, indoor"), None));
        assert!(m.is_nsfw(Some("UPPERCASE NUDE"), None));
        assert!(m.is_nsfw(None, Some("render_nsfw_01.png")));
        assert!(!m.is_nsfw(Some("sexy pose, unisex outfit"), Some("clean.png")));
        assert!(m.matches_lowercase("1girl, nipple"));
    }

    #[test]
    fn plan_nsfw_moves_skips_existing_nsfw_folders_and_matches_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("lib");
        std::fs::create_dir_all(root.join("nsfw/sub")).unwrap();
        let db = DbState::with(DB::open(&dir.path().join("idx.db")).unwrap());

        let p1 = normalize_path(&root.join("a.png").to_string_lossy());
        let p2 = normalize_path(&root.join("b.png").to_string_lossy());
        let p3 = normalize_path(&root.join("nsfw/sub/c.png").to_string_lossy());

        let i1 = ImageInfo {
            path: p1.clone(),
            name: "a.png".into(),
            mtime: 1,
            size: 10,
        };
        let i2 = ImageInfo {
            path: p2.clone(),
            name: "b.png".into(),
            mtime: 1,
            size: 10,
        };
        let i3 = ImageInfo {
            path: p3.clone(),
            name: "c.png".into(),
            mtime: 1,
            size: 10,
        };

        let m_nsfw = ImageMetadata {
            prompt: Some("1girl, nude".into()),
            ..Default::default()
        };
        let m_sfw = ImageMetadata {
            prompt: Some("1girl, forest".into()),
            ..Default::default()
        };

        db.write(|conn| {
            conn.insert_images_batch(vec![(&i1, m_nsfw.clone()), (&i2, m_sfw), (&i3, m_nsfw)])
                .map_err(|e| e.to_string())
        })
        .unwrap();

        let matcher = NsfwMatcher::new(&default_nsfw_tags());
        let plan = plan_nsfw_moves(&db, &root, true, &matcher).unwrap();
        assert_eq!(plan.scanned, 3);
        assert_eq!(plan.to_move, vec![p1]);
    }

    fn invert_dir_ascii_case(norm_path: &str) -> String {
        let Some((dirs, file)) = norm_path.rsplit_once('/') else {
            return norm_path.to_string();
        };
        let flipped_dirs: String = dirs
            .chars()
            .map(|c| {
                if c.is_ascii_lowercase() {
                    c.to_ascii_uppercase()
                } else if c.is_ascii_uppercase() {
                    c.to_ascii_lowercase()
                } else {
                    c
                }
            })
            .collect();
        format!("{flipped_dirs}/{file}")
    }

    #[test]
    fn plan_nsfw_moves_ignores_nsfw_ancestor_above_root_even_with_case_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("nsfw/lib");
        std::fs::create_dir_all(root.join("nsfw")).unwrap();
        let db = DbState::with(DB::open(&dir.path().join("idx.db")).unwrap());

        let p_a = invert_dir_ascii_case(&normalize_path(&root.join("a.png").to_string_lossy()));
        let p_b =
            invert_dir_ascii_case(&normalize_path(&root.join("nsfw/b.png").to_string_lossy()));

        let i_a = ImageInfo {
            path: p_a.clone(),
            name: "a.png".into(),
            mtime: 1,
            size: 10,
        };
        let i_b = ImageInfo {
            path: p_b.clone(),
            name: "b.png".into(),
            mtime: 1,
            size: 10,
        };
        let m_nsfw = ImageMetadata {
            prompt: Some("1girl, nude".into()),
            ..Default::default()
        };

        db.write(|conn| {
            conn.insert_images_batch(vec![(&i_a, m_nsfw.clone()), (&i_b, m_nsfw)])
                .map_err(|e| e.to_string())
        })
        .unwrap();

        let matcher = NsfwMatcher::new(&default_nsfw_tags());
        let plan = plan_nsfw_moves(&db, &root, true, &matcher).unwrap();
        assert_eq!(plan.scanned, 2);
        assert_eq!(plan.to_move, vec![p_a]);

        // Also guard against partial folder-name prefix matches (`.../foo` vs `.../foobar/nsfw/sub/c.png`).
        assert!(!is_already_in_nsfw_folder(
            "C:/foo",
            "c:/foobar/nsfw/sub/c.png"
        ));
        assert!(is_already_in_nsfw_folder("C:/foo", "c:/FOO/nsfw/sub/c.png"));
    }

    #[test]
    fn recursive_plan_nsfw_moves_excludes_trash_and_keep_buckets() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("lib");
        for sub in [
            "_Trash",
            "sub/_trash",
            "_Keep",
            "sub/_KEEP",
            "loose",
            "_Keep_notes",
        ] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        let db = DbState::with(DB::open(&dir.path().join("idx.db")).unwrap());

        let p_loose = normalize_path(&root.join("loose/a.png").to_string_lossy());
        let p_keep_notes = normalize_path(&root.join("_Keep_notes/keep_me.png").to_string_lossy());
        let p_trash = normalize_path(&root.join("_Trash/t.png").to_string_lossy());
        let p_trash_sub = normalize_path(&root.join("sub/_trash/t2.png").to_string_lossy());
        let p_keep = normalize_path(&root.join("_Keep/k.png").to_string_lossy());
        let p_keep_sub = normalize_path(&root.join("sub/_KEEP/k2.png").to_string_lossy());

        let m_nsfw = ImageMetadata {
            prompt: Some("1girl, nude".into()),
            ..Default::default()
        };
        let infos: Vec<ImageInfo> = [
            (&p_loose, "a.png"),
            (&p_keep_notes, "keep_me.png"),
            (&p_trash, "t.png"),
            (&p_trash_sub, "t2.png"),
            (&p_keep, "k.png"),
            (&p_keep_sub, "k2.png"),
        ]
        .into_iter()
        .map(|(p, name)| ImageInfo {
            path: p.clone(),
            name: name.into(),
            mtime: 1,
            size: 10,
        })
        .collect();

        db.write(|conn| {
            let batch: Vec<(&ImageInfo, ImageMetadata)> =
                infos.iter().map(|i| (i, m_nsfw.clone())).collect();
            conn.insert_images_batch(batch).map_err(|e| e.to_string())
        })
        .unwrap();

        let matcher = NsfwMatcher::new(&default_nsfw_tags());
        let plan = plan_nsfw_moves(&db, &root, true, &matcher).unwrap();
        assert_eq!(plan.scanned, 6);
        assert_eq!(plan.to_move.len(), 2);
        assert!(plan.to_move.contains(&p_loose));
        assert!(plan.to_move.contains(&p_keep_notes));
        assert!(!plan.to_move.contains(&p_trash));
        assert!(!plan.to_move.contains(&p_trash_sub));
        assert!(!plan.to_move.contains(&p_keep));
        assert!(!plan.to_move.contains(&p_keep_sub));
    }
}
