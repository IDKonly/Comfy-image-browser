#[allow(unused_imports)]
pub use comfy_core::compare::{
    folder_b_prefix, pair_by_prompt, summarize_graph, CompareCache, PairingResult, PromptPair,
    WorkflowNode, WorkflowSummary,
};

pub struct CompareCacheState(pub std::sync::Arc<CompareCache>);

#[tauri::command]
pub async fn get_workflow_summary(path: String) -> Result<WorkflowSummary, String> {
    tokio::task::spawn_blocking(move || comfy_core::compare::get_workflow_summary(&path))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn pair_images_by_prompt(
    app: tauri::AppHandle,
    paths_a: Vec<String>,
    paths_b: Vec<String>,
    folder_b: Option<String>,
    threshold: f32,
) -> Result<PairingResult, String> {
    use tauri::Manager;
    tokio::task::spawn_blocking(move || {
        let db = app.state::<crate::db::DbState>();
        let cache = app.state::<CompareCacheState>();
        comfy_core::compare::pair_images_by_prompt(
            &db,
            &paths_a,
            &paths_b,
            folder_b.as_deref(),
            threshold,
            Some(&cache.0),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}
