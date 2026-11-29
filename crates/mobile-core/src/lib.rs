//! Shared Axum mobile feed server and authentication.
//!
//! Populated in Milestone 1.3; depends on `comfy-core`.

pub use comfy_core::normalize_path;

#[cfg(test)]
mod tests {
    use super::normalize_path;

    #[test]
    fn links_comfy_core_helpers() {
        assert_eq!(normalize_path(r"E:\feed\folder"), "E:/feed/folder");
    }
}
