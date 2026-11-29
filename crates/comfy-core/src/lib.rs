//! Shared domain core for ComfyView.
//!
//! Populated in Milestone 1.1 with unified settings, secrets, SQLite v3 DB,
//! scanner, metadata parsing, thumbnails, and image operations.

/// Canonicalize path separators to forward slashes while preserving drive/UNC roots.
pub fn normalize_path(path: &str) -> String {
    path.replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::normalize_path;

    #[test]
    fn normalize_path_converts_backslashes() {
        assert_eq!(normalize_path(r"C:\ComfyUI\output\a.png"), "C:/ComfyUI/output/a.png");
        assert_eq!(normalize_path("//nas/share/img.webp"), "//nas/share/img.webp");
    }
}
