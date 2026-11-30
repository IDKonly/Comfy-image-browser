//! Path normalization, folder scoping, path validation, and prompt-token helpers.

use std::path::{Path, PathBuf};

/// Canonicalize path separators to forward slashes while stripping Windows extended-length
/// prefixes (`\\?\`, `\\?\UNC\`), preserving leading `//` UNC prefixes and `C:/` drive roots,
/// and collapsing duplicate internal slashes.
pub fn normalize_path(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let s = path.replace('\\', "/");
    let s = if s.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("//?/UNC"))
        && (s.len() == 7 || s.as_bytes()[7] == b'/')
    {
        let rest = s[7..].trim_start_matches('/');
        format!("//{rest}")
    } else if let Some(rest) = s.strip_prefix("//?/") {
        rest.to_string()
    } else {
        s
    };

    let is_unc = s.starts_with("//") && !s.starts_with("///");
    let body = if is_unc { &s[2..] } else { s.as_str() };

    let mut out = String::with_capacity(s.len());
    if is_unc {
        out.push_str("//");
    }
    let mut prev_slash = false;
    for ch in body.chars() {
        if ch == '/' {
            if !prev_slash {
                out.push('/');
            }
            prev_slash = true;
        } else {
            out.push(ch);
            prev_slash = false;
        }
    }
    out
}

/// True when `normalized` (already normalized via [`normalize_path`]) is a filesystem root
/// (`"/"`, `"//"`, or `"C:/"` / `"[A-Za-z]:/"`).
pub fn is_root_scope(normalized: &str) -> bool {
    if normalized == "/" || normalized == "//" {
        return true;
    }
    let b = normalized.as_bytes();
    b.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/'
}

/// Normalize a folder scope string for SQLite queries and prefix comparisons.
///
/// Preserves `"/"`, `"//"`, and `"[A-Za-z]:/"` (also converts bare `"C:"` to `"C:/"`),
/// and trims trailing `/` from non-root folders (`"C:/out/"` -> `"C:/out"`,
/// `"//nas/share/"` -> `"//nas/share"`).
pub fn normalize_folder_scope(path: &str) -> String {
    let mut s = normalize_path(path);
    if s.is_empty() {
        return s;
    }
    let b = s.as_bytes();
    if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        s.push('/');
        return s;
    }
    while s.ends_with('/') && !is_root_scope(&s) {
        s.pop();
    }
    s
}

/// Compute `(exact, lo, hi)` range bounds for folder/path prefix queries.
///
/// Matches `(col = ?1 COLLATE NOCASE OR (col > ?2 COLLATE NOCASE AND col < ?3 COLLATE NOCASE))`
/// without truncating `"C:/"` -> `"C:"` and without sweeping in sibling prefixes like
/// `"C:/out/day-old"` or `"C:/out/day0"`.
pub fn scope_bounds(scope: &str) -> (String, String, String) {
    let exact = normalize_folder_scope(scope);
    if exact.is_empty() {
        // Impossible range (lo > hi) so recursive queries match only `col = ''` and never Unix/UNC paths.
        return (String::new(), "\u{1}".to_string(), "\u{0}".to_string());
    }
    if let Some(prefix) = exact.strip_suffix('/') {
        let lo = exact.clone();
        let hi = format!("{}0", prefix);
        (exact, lo, hi)
    } else {
        let lo = format!("{}/", exact);
        let hi = format!("{}0", exact);
        (exact, lo, hi)
    }
}

/// Extract the parent folder scope from a normalized path string.
pub fn parent_folder_scope(path: &str) -> String {
    let norm = normalize_path(path);
    let Some(idx) = norm.rfind('/') else {
        return String::new();
    };
    if idx == 0 {
        return if norm.starts_with("//") {
            "//".to_string()
        } else {
            "/".to_string()
        };
    }
    if idx == 1 && norm.starts_with("//") {
        return "//".to_string();
    }
    normalize_folder_scope(&norm[..=idx])
}

/// Resolve `path` even if it does not exist yet: canonicalize its nearest existing ancestor
/// and append the remaining path components as written.
///
/// Missing components cannot contain `..` (`file_name()` rejects it), preventing traversal
/// outside the resolved ancestor.
pub fn resolve_even_if_missing(path: &Path) -> Result<PathBuf, String> {
    let mut missing = Vec::new();
    let mut at = path.to_path_buf();
    loop {
        if at.exists() {
            let mut resolved = at
                .canonicalize()
                .map_err(|e| format!("Invalid path {}: {}", path.display(), e))?;
            resolved.extend(missing.iter().rev());
            return Ok(resolved);
        }
        let name = at
            .file_name()
            .ok_or_else(|| format!("Invalid path {}", path.display()))?
            .to_os_string();
        missing.push(name);
        if !at.pop() {
            return Err(format!("Invalid path {}", path.display()));
        }
    }
}

/// Check that `path_str` resolves under an already-canonicalized `root` directory.
pub fn check_under_root(path_str: &str, resolved_root: &Path) -> Result<PathBuf, String> {
    let resolved = resolve_even_if_missing(Path::new(path_str))?;
    if !resolved.starts_with(resolved_root) {
        return Err(format!(
            "Access denied: Path {} is outside of the open directory",
            path_str
        ));
    }
    Ok(resolved)
}

/// Validate that `target` (existing or not yet created) resolves inside `root`.
pub fn validate_path(root: &Path, target: &Path) -> Result<PathBuf, String> {
    let resolved_root = root
        .canonicalize()
        .map_err(|e| format!("Invalid root path {}: {}", root.display(), e))?;
    let resolved_target = resolve_even_if_missing(target)?;
    if !resolved_target.starts_with(&resolved_root) {
        return Err(format!(
            "Access denied: Path {} is outside of {}",
            target.display(),
            root.display()
        ));
    }
    Ok(resolved_target)
}

/// Operating-system and installed-program directories that picture tools must never modify or delete.
pub fn system_dirs() -> Vec<PathBuf> {
    #[cfg(windows)]
    let candidates: Vec<PathBuf> = [
        "SystemRoot",
        "windir",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "ProgramData",
    ]
    .iter()
    .filter_map(std::env::var_os)
    .map(PathBuf::from)
    .collect();
    #[cfg(not(windows))]
    let candidates: Vec<PathBuf> = [
        "/bin",
        "/sbin",
        "/boot",
        "/dev",
        "/etc",
        "/lib",
        "/lib64",
        "/proc",
        "/sys",
        "/usr",
        "/System",
        "/Library",
        "/Applications",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    candidates
        .into_iter()
        .filter_map(|d| d.canonicalize().ok())
        .collect()
}

/// Validate a user-picked file before reading/rewriting/deleting: must exist, be a regular file
/// (not a symlink or directory), and not live under a system directory.
pub fn check_picked_file(path: &Path) -> Result<PathBuf, String> {
    let display = path.display();
    let meta = std::fs::symlink_metadata(path).map_err(|_| format!("Not found: {display}"))?;
    if meta.file_type().is_symlink() {
        return Err(format!("Refused: {display} is a link"));
    }
    if !meta.is_file() {
        return Err(format!("Not a file: {display}"));
    }
    let resolved = path
        .canonicalize()
        .map_err(|e| format!("Invalid path {display}: {e}"))?;
    if system_dirs().iter().any(|d| resolved.starts_with(d)) {
        return Err(format!("Refused: {display} is in a system folder"));
    }
    Ok(resolved)
}

/// Remove unbalanced leading `{` or trailing `}` from a tag string.
pub fn remove_unbalanced_braces(s: &str) -> String {
    // Match ECMAScript `String.prototype.trim()` semantics (strips U+FEFF BOM, preserves U+0085 NEL)
    // for 1:1 parity with `src/components/wildcardtools/utils.ts`.
    let is_es_ws = |c: char| (c.is_whitespace() && c != '\u{0085}') || c == '\u{feff}';
    let mut s = s.trim_matches(is_es_ws);
    if s.is_empty() {
        return String::new();
    }

    loop {
        let open_count = s.chars().filter(|&c| c == '{').count();
        let close_count = s.chars().filter(|&c| c == '}').count();

        if open_count == close_count {
            break;
        }

        if open_count > close_count && s.starts_with('{') {
            s = s[1..].trim_start_matches(is_es_ws);
        } else if close_count > open_count && s.ends_with('}') {
            s = s[..s.len() - 1].trim_end_matches(is_es_ws);
        } else {
            break;
        }
    }

    s.trim_matches(is_es_ws).to_string()
}

/// True when the slice immediately following `'<'` is a `<3` heart emoticon (`"<3"`, `"<3, ..."`,
/// `"<3!..."`, `"<3 ..."`, or `"<3\n..."`) rather than a syntax token like `<lora:...>`.
fn is_heart_emoticon_after_lt(rest: &str) -> bool {
    rest.strip_prefix('3').is_some_and(|after| {
        after.is_empty()
            || after.starts_with(|c: char| {
                matches!(c, ',' | '!' | '.' | '?' | ')' | '~')
                    || c.is_whitespace()
                    || c.is_control()
            })
    })
}

/// Wrap every closed `<...>` token in commas so a later comma-split separates LoRA/embedding
/// tokens from adjacent tags even without commas, while keeping emoticons/unclosed `<3` and
/// `>_<` literal and allowing commas inside balanced `<...>` tokens (e.g. `<lora:foo,bar:1.0>`).
///
/// Lookahead: `<` enters angle-token mode only if it is not `<3` and a matching `>` appears
/// before the next `<` or control character (`\r`, `\n`, `\0`, etc.).
pub fn isolate_angle_tokens(s: &str) -> String {
    if !s.contains('<') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 8);
    let mut inside = false;
    for (idx, c) in s.char_indices() {
        match c {
            '<' if !inside => {
                let rest = &s[idx + 1..];
                let closes_token = !is_heart_emoticon_after_lt(rest)
                    && rest
                        .chars()
                        .find_map(|nc| match nc {
                            '>' => Some(true),
                            '<' | '\r' | '\n' => Some(false),
                            _ if nc.is_control() => Some(false),
                            _ => None,
                        })
                        .unwrap_or(false);
                if closes_token {
                    out.push(',');
                    out.push('<');
                    inside = true;
                } else {
                    out.push('<');
                }
            }
            '>' if inside => {
                out.push('>');
                out.push(',');
                inside = false;
            }
            _ => out.push(c),
        }
    }
    out
}

/// Split a prompt string into individual tags (comma and control-char separated, isolating
/// balanced `<...>` tokens on the same line—preserving commas inside tokens such as
/// `<lora:foo,bar:1.0>`—while keeping emoticons/unclosed `<3` and `>_<` literal, trimming,
/// balancing edge braces, and dropping empties).
pub fn split_prompt_tags<S: AsRef<str>>(prompt: S) -> Vec<String> {
    let s = prompt.as_ref();
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut chars = s.char_indices().peekable();

    let push_buf = |buf: &mut String, out: &mut Vec<String>| {
        if !buf.is_empty() {
            let cleaned = remove_unbalanced_braces(buf);
            if !cleaned.is_empty() {
                out.push(cleaned);
            }
            buf.clear();
        }
    };

    while let Some((idx, c)) = chars.next() {
        if c == ',' || c.is_control() {
            push_buf(&mut buf, &mut out);
        } else if c == '<' {
            let rest = &s[idx + 1..];
            let closes_token = !is_heart_emoticon_after_lt(rest)
                && rest
                    .chars()
                    .find_map(|nc| match nc {
                        '>' => Some(true),
                        '<' | '\r' | '\n' => Some(false),
                        _ if nc.is_control() => Some(false),
                        _ => None,
                    })
                    .unwrap_or(false);
            if closes_token {
                push_buf(&mut buf, &mut out);
                let mut token = String::from('<');
                for (_, nc) in chars.by_ref() {
                    token.push(nc);
                    if nc == '>' {
                        break;
                    }
                }
                let cleaned = remove_unbalanced_braces(&token);
                if !cleaned.is_empty() {
                    out.push(cleaned);
                }
            } else {
                buf.push('<');
            }
        } else {
            buf.push(c);
        }
    }
    push_buf(&mut buf, &mut out);
    out
}

/// True when `tag` is a non-empty generator syntax token like `<lora:name:1.0>` or
/// `<embedding:foo>`. Requires `len > 2` so `"<>"` and `"<3"` return `false`.
pub fn is_prompt_syntax_token(tag: &str) -> bool {
    let t = tag.trim();
    t.len() > 2 && t.starts_with('<') && t.ends_with('>')
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn normalize_path_handles_slashes_unc_and_extended_prefixes() {
        assert_eq!(
            normalize_path(r"C:\ComfyUI\output\a.png"),
            "C:/ComfyUI/output/a.png"
        );
        assert_eq!(
            normalize_path(r"\\?\C:\ComfyUI\output\a.png"),
            "C:/ComfyUI/output/a.png"
        );
        assert_eq!(
            normalize_path(r"\\?\UNC\nas\share\folder\a.png"),
            "//nas/share/folder/a.png"
        );
        assert_eq!(
            normalize_path(r"\\?\Unc\nas\share\a.png"),
            "//nas/share/a.png"
        );
        assert_eq!(normalize_path(r"\\?\uNc\nas\share\"), "//nas/share/");
        assert_eq!(
            normalize_path("//nas/share//sub///img.webp"),
            "//nas/share/sub/img.webp"
        );
        assert_eq!(normalize_path("C:///out//a.png"), "C:/out/a.png");
        assert_eq!(normalize_path("/"), "/");
        assert_eq!(normalize_path("//"), "//");
        assert_eq!(normalize_path(""), "");
    }

    #[test]
    fn normalize_path_handles_bare_and_extra_slash_unc_extended_prefixes() {
        assert_eq!(normalize_path("//?/UNC"), "//");
        assert_eq!(normalize_path(r"\\?\UNC"), "//");
        assert_eq!(normalize_path("//?/unc"), "//");
        assert_eq!(normalize_path("//?/UNC/"), "//");
        assert_eq!(normalize_path(r"\\?\UNC\\\"), "//");
        assert_eq!(normalize_path("//?/UNC//server/share"), "//server/share");
        assert_eq!(normalize_path(r"\\?\UNC\\nas\share"), "//nas/share");
        assert_eq!(
            normalize_path("//?/uNc///nas//share//sub///a.png"),
            "//nas/share/sub/a.png"
        );
        // Distinct non-UNC prefix starting with `UNC_` is not treated as UNC.
        assert_eq!(normalize_path(r"\\?\UNC_drive\a.png"), "UNC_drive/a.png");
        assert!(is_root_scope(&normalize_path(r"\\?\UNC")));
        assert_eq!(normalize_folder_scope("//?/UNC"), "//");
        assert_eq!(
            normalize_folder_scope(r"\\?\UNC\\nas\share\"),
            "//nas/share"
        );
    }

    #[test]
    fn normalize_folder_scope_preserves_roots_and_trims_children() {
        assert_eq!(normalize_folder_scope("C:/"), "C:/");
        assert_eq!(normalize_folder_scope(r"C:\"), "C:/");
        assert_eq!(normalize_folder_scope("C:"), "C:/");
        assert_eq!(normalize_folder_scope(r"\\?\C:\"), "C:/");
        assert_eq!(normalize_folder_scope("/"), "/");
        assert_eq!(normalize_folder_scope("//"), "//");
        assert_eq!(normalize_folder_scope("//nas/share/"), "//nas/share");
        assert_eq!(normalize_folder_scope(r"\\?\UNC\nas\share\"), "//nas/share");
        assert_eq!(normalize_folder_scope(r"C:\out\day\"), "C:/out/day");
        assert_eq!(normalize_folder_scope("/photos/"), "/photos");
    }

    #[test]
    fn is_root_scope_recognizes_roots() {
        assert!(is_root_scope("/"));
        assert!(is_root_scope("//"));
        assert!(is_root_scope("C:/"));
        assert!(is_root_scope("z:/"));
        assert!(!is_root_scope("C:"));
        assert!(!is_root_scope("C:/out"));
        assert!(!is_root_scope("//nas/share"));
    }

    #[test]
    fn scope_bounds_handles_roots_and_siblings() {
        assert_eq!(
            scope_bounds("C:/"),
            ("C:/".into(), "C:/".into(), "C:0".into())
        );
        assert_eq!(scope_bounds("/"), ("/".into(), "/".into(), "0".into()));
        assert_eq!(
            scope_bounds("//nas/share/"),
            (
                "//nas/share".into(),
                "//nas/share/".into(),
                "//nas/share0".into()
            )
        );
        assert_eq!(
            scope_bounds("C:/out/day/"),
            (
                "C:/out/day".into(),
                "C:/out/day/".into(),
                "C:/out/day0".into()
            )
        );
        let (exact, lo, hi) = scope_bounds("");
        assert_eq!(exact, "");
        assert_eq!(lo, "\u{1}");
        assert_eq!(hi, "\u{0}");
        assert!(lo > hi);
    }

    #[test]
    fn parent_folder_scope_preserves_drive_and_unix_roots() {
        assert_eq!(parent_folder_scope("C:/a.png"), "C:/");
        assert_eq!(parent_folder_scope("/a.png"), "/");
        assert_eq!(parent_folder_scope("C:/out/sub/a.png"), "C:/out/sub");
        assert_eq!(parent_folder_scope("//nas/share/a.png"), "//nas/share");
    }

    #[test]
    fn validate_path_blocks_traversal_and_outside_root() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("root");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("sub/a.png"), b"ok").unwrap();
        std::fs::write(outside.join("secret.png"), b"no").unwrap();

        assert!(validate_path(&root, &root.join("sub/a.png")).is_ok());
        // Missing child inside root is permitted (e.g. Undo target)
        assert!(validate_path(&root, &root.join("new_dir/restored.png")).is_ok());
        // Outside root or traversal is blocked
        assert!(validate_path(&root, &outside.join("secret.png")).is_err());
        assert!(validate_path(&root, &root.join("../outside/secret.png")).is_err());
    }

    #[test]
    fn check_picked_file_rejects_missing_dir_and_system_dirs() {
        let dir = tempdir().unwrap();
        let f = dir.path().join("test.png");
        std::fs::write(&f, b"png").unwrap();

        assert!(check_picked_file(&f).is_ok());
        assert!(check_picked_file(dir.path()).is_err());
        assert!(check_picked_file(&dir.path().join("missing.png")).is_err());

        if let Some(sys) = system_dirs().first() {
            if let Ok(entries) = std::fs::read_dir(sys) {
                if let Some(file) = entries
                    .flatten()
                    .find(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
                {
                    assert!(check_picked_file(&file.path()).is_err());
                }
            }
        }
    }

    #[test]
    fn split_prompt_tags_keeps_less_than_three_and_emoticon_literal() {
        let tags = split_prompt_tags("1girl, <3, smile <lora:foo:1.0>, >_<");
        assert_eq!(
            tags,
            vec!["1girl", "<3", "smile", "<lora:foo:1.0>", ">_<"]
        );

        let unclosed_before_newline = split_prompt_tags("1girl, <3\n>_<");
        assert_eq!(unclosed_before_newline, vec!["1girl", "<3", ">_<"]);

        let glued = split_prompt_tags(
            "1girl, white sports bra<lora:cutesexy(taken2212)-@yjcg:1.0> <lora:kisaki:1.0>",
        );
        assert_eq!(
            glued,
            vec![
                "1girl",
                "white sports bra",
                "<lora:cutesexy(taken2212)-@yjcg:1.0>",
                "<lora:kisaki:1.0>"
            ]
        );
    }

    #[test]
    fn split_prompt_tags_preserves_comma_inside_angle_tokens_and_guards_heart() {
        assert_eq!(
            split_prompt_tags("1girl, <lora:foo,bar:1.0>, smile"),
            vec!["1girl", "<lora:foo,bar:1.0>", "smile"]
        );
        assert_eq!(
            split_prompt_tags("1girl, <3, smile, >_<"),
            vec!["1girl", "<3", "smile", ">_<"]
        );
        assert_eq!(
            split_prompt_tags("1girl, <3, <lora:foo,bar:1.0>, smile"),
            vec!["1girl", "<3", "<lora:foo,bar:1.0>", "smile"]
        );
        assert_eq!(
            isolate_angle_tokens("1girl, <3, <lora:foo,bar:1.0>, >_<"),
            "1girl, <3, ,<lora:foo,bar:1.0>,, >_<"
        );
        assert_eq!(
            split_prompt_tags("1girl, <3!, smile, >_<"),
            vec!["1girl", "<3!", "smile", ">_<"]
        );
        assert_eq!(
            isolate_angle_tokens("1girl, <3!, smile, >_<"),
            "1girl, <3!, smile, >_<"
        );
        assert_eq!(
            split_prompt_tags("1girl, <lora:a\0b:1.0>, smile"),
            vec!["1girl", "<lora:a", "b:1.0>", "smile"]
        );
        assert_eq!(
            isolate_angle_tokens("1girl, <lora:a\0b:1.0>, smile"),
            "1girl, <lora:a\0b:1.0>, smile"
        );
    }

    #[test]
    fn prompt_syntax_token_checks_delimiters_and_length() {
        assert!(is_prompt_syntax_token("<lora:foo:1.0>"));
        assert!(is_prompt_syntax_token(" <embedding:bar> "));
        assert!(!is_prompt_syntax_token("<3"));
        assert!(!is_prompt_syntax_token(">_<"));
        assert!(!is_prompt_syntax_token("<>"));
        assert!(!is_prompt_syntax_token("1girl"));
    }

    #[test]
    fn remove_unbalanced_braces_trims_exposed_whitespace_between_outer_braces() {
        let balanced = remove_unbalanced_braces("{{tag}, tag}}, a { b } }");
        assert_eq!(balanced, "{{tag}, tag}}, a { b");
        assert_eq!(
            balanced.matches('{').count(),
            balanced.matches('}').count()
        );
        assert_eq!(remove_unbalanced_braces("{ { a { b }"), "a { b }");
        assert_eq!(remove_unbalanced_braces("  { { tag }  "), "{ tag }");
        assert_eq!(remove_unbalanced_braces("  "), "");
        assert_eq!(
            remove_unbalanced_braces("\u{feff}{ { tag }\u{feff}"),
            "{ tag }"
        );
        assert_eq!(
            remove_unbalanced_braces("{ \u{0085} { tag }"),
            "\u{0085} { tag }"
        );
    }
}
