//! Thin async Tauri command wrappers over `prompt_engine::AiComposerService`.
//!
//! Pure-Rust store/monitor/ComfyUI HTTP calls incur zero Python startup; GPU ML inference
//! and retraining share the resident JSON-RPC worker with idle VRAM unload and Job Object
//! cancellation.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use prompt_engine::traits::ProgressSink;
use prompt_engine::{
    AiComposerService, ComfySendRequest, ComfySendResult, ComfyStatus, ComposerConfig,
    ComposerMonitorSnapshot, ProduceRequest, RetrainStatus, RollbackResult,
    SortedFolderMarkResult,
};
use serde::Serialize;
use serde_json::Value;
use tauri::{Emitter, State, Window};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Serialize)]
struct StageProgressPayload {
    pct: f64,
    stage: String,
}

struct TauriComposerProgress(Window);

impl ProgressSink for TauriComposerProgress {
    fn emit_progress(&self, event: &str, pct: f64, stage: &str) {
        if event == "v3-produce-progress" {
            if let Some(dev) = stage.strip_prefix("DEVICE ") {
                let dev = dev.trim();
                if !dev.is_empty() {
                    let _ = self.0.emit("v3-produce-device", dev);
                }
            } else {
                let _ = self.0.emit("v3-produce-progress", pct);
            }
        } else {
            let _ = self.0.emit(
                event,
                StageProgressPayload {
                    pct,
                    stage: stage.to_string(),
                },
            );
        }
    }
}

pub struct AiComposerState {
    app_data_dir: PathBuf,
    inner: tokio::sync::Mutex<(Option<String>, Arc<AiComposerService>)>,
    active_tokens: Mutex<Vec<(u64, CancellationToken)>>,
    next_token_id: AtomicU64,
}

struct ActiveCancelGuard<'a> {
    state: &'a AiComposerState,
    id: u64,
}

impl Drop for ActiveCancelGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut tokens) = self.state.active_tokens.lock() {
            tokens.retain(|(id, _)| *id != self.id);
        }
    }
}

fn normalize_python(python: Option<String>) -> Option<String> {
    python
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

impl AiComposerState {
    pub fn new(app_data_dir: PathBuf) -> Self {
        let initial = Arc::new(AiComposerService::new(ComposerConfig {
            app_data_dir: app_data_dir.clone(),
            ..Default::default()
        }));
        Self {
            app_data_dir,
            inner: tokio::sync::Mutex::new((None, initial)),
            active_tokens: Mutex::new(Vec::new()),
            next_token_id: AtomicU64::new(1),
        }
    }

    pub async fn current_service(&self) -> Arc<AiComposerService> {
        let guard = self.inner.lock().await;
        Arc::clone(&guard.1)
    }

    pub async fn service_for(&self, python: Option<String>) -> Arc<AiComposerService> {
        let norm = normalize_python(python);
        let (old, current) = {
            let mut guard = self.inner.lock().await;
            if guard.0 == norm {
                return Arc::clone(&guard.1);
            }
            let next = Arc::new(AiComposerService::new(ComposerConfig {
                app_data_dir: self.app_data_dir.clone(),
                python_override: norm.clone(),
                ..Default::default()
            }));
            let old = std::mem::replace(&mut guard.1, Arc::clone(&next));
            guard.0 = norm;
            (old, next)
        };
        let _ = old.shutdown_ml().await;
        current
    }

    fn begin_cancel(&self) -> (CancellationToken, ActiveCancelGuard<'_>) {
        let id = self.next_token_id.fetch_add(1, Ordering::Relaxed);
        let token = CancellationToken::new();
        if let Ok(mut tokens) = self.active_tokens.lock() {
            tokens.push((id, token.clone()));
        }
        (token, ActiveCancelGuard { state: self, id })
    }

    fn cancel_all_tokens(&self) {
        if let Ok(mut tokens) = self.active_tokens.lock() {
            for (_, tok) in tokens.drain(..) {
                tok.cancel();
            }
        }
    }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn v3_produce(
    window: Window,
    state: State<'_, AiComposerState>,
    count: u32,
    pair_share: f64,
    explore: Option<f64>,
    anti_near: Option<bool>,
    character: Option<String>,
    must: Option<String>,
    ban: Option<String>,
    boost: Option<String>,
    python: Option<String>,
) -> Result<Vec<String>, String> {
    let service = state.service_for(python).await;
    let (cancel, _guard) = state.begin_cancel();
    let sink = TauriComposerProgress(window);
    let req = ProduceRequest {
        count: count.max(1) as usize,
        pair_share: pair_share.clamp(0.0, 1.0),
        explore: explore.unwrap_or(0.15).clamp(0.0, 0.5),
        anti_near: anti_near.unwrap_or(true),
        character: character.unwrap_or_default(),
        must: must.unwrap_or_default(),
        ban: ban.unwrap_or_default(),
        boost: boost.unwrap_or_default(),
        ..Default::default()
    };
    let res = service
        .produce(req, Some(&sink), cancel)
        .await
        .map_err(String::from)?;
    Ok(res.prompts)
}

#[tauri::command]
pub async fn v3_retrain_status(
    state: State<'_, AiComposerState>,
    python: Option<String>,
) -> Result<RetrainStatus, String> {
    let _ = python;
    state
        .current_service()
        .await
        .retrain_status()
        .await
        .map_err(String::from)
}

#[tauri::command]
pub async fn v3_mark_sorted_folder(
    state: State<'_, AiComposerState>,
    folder: String,
    done: bool,
    python: Option<String>,
) -> Result<SortedFolderMarkResult, String> {
    let _ = python;
    state
        .current_service()
        .await
        .mark_sorted_folder(&folder, done)
        .await
        .map_err(String::from)
}

#[tauri::command]
pub async fn v3_retrain_run(
    window: Window,
    state: State<'_, AiComposerState>,
    device: Option<String>,
    python: Option<String>,
) -> Result<Value, String> {
    let service = state.service_for(python).await;
    let (cancel, _guard) = state.begin_cancel();
    let sink = TauriComposerProgress(window);
    service
        .retrain_run(device.as_deref().unwrap_or("auto"), Some(&sink), cancel)
        .await
        .map_err(String::from)
}

#[tauri::command]
pub async fn v3_retrain_rollback(
    state: State<'_, AiComposerState>,
    snapshot: String,
    python: Option<String>,
) -> Result<RollbackResult, String> {
    let _ = python;
    state
        .current_service()
        .await
        .retrain_rollback(&snapshot)
        .await
        .map_err(String::from)
}

#[tauri::command]
pub async fn v3_comfy_status(
    state: State<'_, AiComposerState>,
    url: Option<String>,
    python: Option<String>,
) -> Result<ComfyStatus, String> {
    let _ = python;
    state
        .current_service()
        .await
        .comfy_status(url.as_deref().unwrap_or(""))
        .await
        .map_err(String::from)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn v3_comfy_send(
    window: Window,
    state: State<'_, AiComposerState>,
    prompts: Vec<String>,
    url: Option<String>,
    template: Option<String>,
    subfolder: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    python: Option<String>,
) -> Result<ComfySendResult, String> {
    let _ = python;
    let service = state.current_service().await;
    let (cancel, _guard) = state.begin_cancel();
    let sink = TauriComposerProgress(window);
    let req = ComfySendRequest {
        prompts,
        url: url.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        template: template
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
        subfolder: subfolder
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        width: width.filter(|&w| w > 0),
        height: height.filter(|&h| h > 0),
        seed_base: None,
        unload_ml_vram: None,
    };
    service
        .comfy_send(req, Some(&sink), cancel)
        .await
        .map_err(String::from)
}

#[tauri::command]
pub async fn v3_cancel(state: State<'_, AiComposerState>) -> Result<(), String> {
    state.cancel_all_tokens();
    state
        .current_service()
        .await
        .cancel_active_ml()
        .await
        .map_err(String::from)
}

#[tauri::command]
pub async fn v3_unload_vram(state: State<'_, AiComposerState>) -> Result<Value, String> {
    state
        .current_service()
        .await
        .unload_vram()
        .await
        .map_err(String::from)
}

#[tauri::command]
pub async fn v3_ml_status(state: State<'_, AiComposerState>) -> Result<Value, String> {
    state
        .current_service()
        .await
        .ml_status()
        .await
        .map_err(String::from)
}

#[tauri::command]
pub async fn v3_monitor_snapshot(
    state: State<'_, AiComposerState>,
) -> Result<ComposerMonitorSnapshot, String> {
    state
        .current_service()
        .await
        .monitor_snapshot()
        .await
        .map_err(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn composer_state_caches_by_normalized_python_and_cancels_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let state = AiComposerState::new(dir.path().to_path_buf());

        let s_default = state.current_service().await;
        let s_blank = state.service_for(Some("   ".into())).await;
        assert!(Arc::ptr_eq(&s_default, &s_blank));

        let s_custom = state.service_for(Some(" C:/py/python.exe ".into())).await;
        assert!(!Arc::ptr_eq(&s_default, &s_custom));
        assert_eq!(
            s_custom.config().python_override.as_deref(),
            Some("C:/py/python.exe")
        );

        let (tok, guard) = state.begin_cancel();
        assert!(!tok.is_cancelled());
        state.cancel_all_tokens();
        assert!(tok.is_cancelled());
        drop(guard);

        let ml = state.current_service().await.ml_status().await.unwrap();
        assert_eq!(ml["running"], false);
        let unloaded = state.current_service().await.unload_vram().await.unwrap();
        assert_eq!(unloaded["unloaded"], true);
    }
}
