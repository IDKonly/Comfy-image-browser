//! Shared domain core for ComfyView.
//!
//! Populated in Milestone 1.1 with paths/tokens, logging, secrets, unified settings,
//! SQLite v3 DB, scanner, metadata parsing, thumbnails, and image operations.

pub mod clipboard;
pub mod compare;
pub mod convert;
pub mod crop;
pub mod db;
pub mod file_ops;
pub mod folder_browser;
pub mod folder_index;
pub mod logging;
pub mod metadata;
pub mod nas_assist;
pub mod nas_client;
pub mod nsfw;
pub mod paths;
pub mod scanner;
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
pub use types::{FolderNode, ImageInfo, ImageMetadata, SortMethod};
