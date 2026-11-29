//! Prompt wildcard, recombination, taxonomy, ComfyUI HTTP, and ML worker bridge.
//!
//! Populated in Milestone 1.2; depends on `comfy-core` for shared path and token helpers.

pub use comfy_core::normalize_path;

#[cfg(test)]
mod tests {
    use super::normalize_path;

    #[test]
    fn links_comfy_core_helpers() {
        assert_eq!(normalize_path(r"D:\prompts\test.txt"), "D:/prompts/test.txt");
    }
}
