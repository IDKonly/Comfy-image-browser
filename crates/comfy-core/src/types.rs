//! Core domain types shared across ComfyView crates.

use serde::{Deserialize, Serialize};

/// Summary record of a discovered image file.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ImageInfo {
    pub path: String,
    pub name: String,
    pub mtime: u64,
    pub size: u64,
}

/// One subfolder (or drive root) in the folder picker tree.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FolderNode {
    pub path: String,
    pub name: String,
    /// Images directly inside.
    pub images: usize,
    pub has_children: bool,
}

/// Library sort ordering.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortMethod {
    Newest,
    Oldest,
    NameAsc,
    NameDesc,
}

/// Extracted prompt and generation parameters for an image.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct ImageMetadata {
    pub prompt: Option<String>,
    /// What the sampler was actually conditioned on, when a prompt enhancer rewrote the
    /// prompt on the way there. `prompt` stays the user's own input, so the pair is what
    /// makes "show me what TIPO added" answerable.
    pub enhanced_prompt: Option<String>,
    pub negative_prompt: Option<String>,
    pub steps: Option<u32>,
    pub sampler: Option<String>,
    pub cfg: Option<f32>,
    pub seed: Option<u64>,
    pub model: Option<String>,
    pub raw: String,
}

impl ImageMetadata {
    /// Any field the graph could still supply.
    pub fn has_gaps(&self) -> bool {
        self.prompt.is_none()
            || self.negative_prompt.is_none()
            || self.model.is_none()
            || self.steps.is_none()
            || self.cfg.is_none()
            || self.seed.is_none()
            || self.sampler.is_none()
    }

    /// Fill empty fields from `other`, never overwriting what the primary source reported.
    pub fn fill_gaps_from(&mut self, other: ImageMetadata) {
        if self.prompt.is_none() {
            self.prompt = other.prompt;
        }
        if self.enhanced_prompt.is_none() {
            self.enhanced_prompt = other.enhanced_prompt;
        }
        if self.negative_prompt.is_none() {
            self.negative_prompt = other.negative_prompt;
        }
        if self.model.is_none() {
            self.model = other.model;
        }
        if self.steps.is_none() {
            self.steps = other.steps;
        }
        if self.cfg.is_none() {
            self.cfg = other.cfg;
        }
        if self.seed.is_none() {
            self.seed = other.seed;
        }
        if self.sampler.is_none() {
            self.sampler = other.sampler;
        }
    }
}
