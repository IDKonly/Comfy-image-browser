//! Prompt wildcard, recombination, taxonomy, ComfyUI HTTP, and ML worker bridge.

pub mod bootstrap;
pub mod comfy_http;
pub mod composer;
pub mod ml_bridge;
pub mod nsfw;
pub mod pipeline;
pub mod post_process;
pub mod recombine;
pub mod tagdict;
pub mod taxonomy;
pub mod traits;
pub mod v3_monitor;
pub mod v3_store;
pub mod workshop;

pub use comfy_core::normalize_path;

pub use bootstrap::{
    crc32, extract_zip_to_dir, format_bytes, inspect_environment, load_manifest,
    probe_dir_writable, resolve_python_runtime, resolve_release_base_url, sha256_bytes,
    sha256_file, validate_zip_entry_path, BootstrapInstallResult, BootstrapInstaller,
    ComposerEnvironmentStatus, Crc32Hasher, InstallTarget, PackDescriptor, PackShard,
    ReleasePackManifest, ResolvedPython, RuntimeProvenance, RuntimeTier, Sha256Hasher,
};
pub use comfy_http::{comfy_send, comfy_status, ComfySendOptions, ComfySendResult, ComfyStatus};
pub use composer::{
    resolve_effective_bans, screen_prompt_tags, screen_prompt_tags_with_dict, AiComposerService,
    ComfySendRequest, ComposerConfig, ComposerMonitorSnapshot, PostProcessedProduceResponse,
    ProduceRequest, ProduceResponse, PromptScreenResult, ResetToBaseResult, RollbackResult,
    ScreenedOutfit, SortedFolderMarkResult,
};
pub use ml_bridge::{MlProgressEvent, MlWorkerClient, MlWorkerConfig};
pub use pipeline::{
    run_workshop_batch, LaneCounts, SeparationMode, WorkshopBatchConfig, WorkshopBatchRequest,
    WorkshopBatchResult,
};
pub use post_process::{
    format_weighted_tag, post_process_prompts, unwrap_weighted_tag, ComposerPostProcessOptions,
    DirectionMixRatio, CAMERA_SHOT_CATALOG, DEFAULT_CAMERA_SHOTS,
};
pub use taxonomy::{classify_prompts, classify_registers, TaxonomyPreset, TaxonomyResult};
pub use traits::{
    DefaultMetadataSource, EngineError, ExtractedMetadata, FnProgress, MetadataSource,
    NoopProgress, ProgressSink,
};
pub use v3_monitor::MonitorSnapshot;
pub use v3_store::RetrainStatus;
pub use workshop::{
    compute_reach, effective_exact_bans, effective_partial_bans, effective_workshop_bans,
    filter_and_sort_tags, normalize_tag, EffectiveWorkshopBans, TagSortMode, WildcardFilter,
    WorkshopFilter,
};

#[cfg(test)]
pub(crate) fn bind_test_loopback_listener() -> tokio::net::TcpListener {
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    tokio::net::TcpListener::from_std(std_listener).unwrap()
}

#[cfg(test)]
mod tests {
    use super::normalize_path;

    #[test]
    fn links_comfy_core_helpers() {
        assert_eq!(
            normalize_path(r"D:\prompts\test.txt"),
            "D:/prompts/test.txt"
        );
    }
}
