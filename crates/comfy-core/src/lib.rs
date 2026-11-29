//! Shared domain core for ComfyView.
//!
//! Populated in Milestone 1.1 with paths/tokens, logging, secrets, unified settings,
//! SQLite v3 DB, scanner, metadata parsing, thumbnails, and image operations.

pub mod compare;
pub mod convert;
pub mod crop;
pub mod db;
pub mod logging;
pub mod metadata;
pub mod nsfw;
pub mod paths;
pub mod secrets;
pub mod settings;
pub mod shrink;
pub mod thumbnails;
pub mod types;

pub use paths::{
    check_picked_file, check_under_root, is_prompt_syntax_token, is_root_scope,
    normalize_folder_scope, normalize_path, parent_folder_scope, remove_unbalanced_braces,
    resolve_even_if_missing, scope_bounds, split_prompt_tags, validate_path,
};
pub use types::{ImageInfo, ImageMetadata, SortMethod};
