//! Shared Axum mobile feed server, authentication, and NSFW keyword matching.
//!
//! Used by both the desktop app and standalone `nas-feed`.

pub mod auth;
pub mod server;

pub use auth::{behind_login, require_login, Auth};
pub use comfy_core::normalize_path;
pub use comfy_core::nsfw::{self, default_nsfw_tags, NsfwMatcher};
pub use server::{
    behind_host_guard, get_local_ip, host_allowed, is_under_resolved_roots, is_under_roots,
    normalize_folder_key, resolve_roots, router, serve, AuthorizedRoots, FeedHost,
    GlobalMobileState, MobileServerController, MobileServerSettings, MobileServerStatus,
    MobileState, SharedState, DEFAULT_INDEX_HTML,
};

#[cfg(test)]
mod tests {
    use super::normalize_path;

    #[test]
    fn links_comfy_core_helpers() {
        assert_eq!(normalize_path(r"E:\feed\folder"), "E:/feed/folder");
    }
}
