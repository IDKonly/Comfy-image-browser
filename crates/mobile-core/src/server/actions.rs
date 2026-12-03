use super::listing::path_key;
use super::roots::{authorize_path_blocking, ensure_roots_async};
use super::{FeedHost, SharedState};
use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub(super) struct UndoTarget {
    current: String,
    restore_to: String,
}

pub(super) const UNDO_RECORDS_CAP: usize = 512;

/// Bounded FIFO map of recent Keep/Trash moves so Undo resolves exact collision-renamed `_1`
/// destinations without guessing.
#[derive(Default, Debug)]
pub(super) struct UndoRecords {
    pub(super) map: HashMap<(String, String), UndoTarget>,
    pub(super) order: VecDeque<(String, String)>,
}

impl UndoRecords {
    fn record(&mut self, orig_path: &str, action: &str, current: String, restore_to: String) {
        let key = (path_key(orig_path), action.to_string());
        if self.map.contains_key(&key) {
            self.order.retain(|k| k != &key);
        } else {
            while self.map.len() >= UNDO_RECORDS_CAP {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.map.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(
            key,
            UndoTarget {
                current,
                restore_to,
            },
        );
    }

    fn peek(&self, orig_path: &str, prev_action: &str) -> Option<UndoTarget> {
        self.map
            .get(&(path_key(orig_path), prev_action.to_string()))
            .cloned()
    }

    fn remove(&mut self, orig_path: &str, prev_action: &str) {
        let key = (path_key(orig_path), prev_action.to_string());
        if self.map.remove(&key).is_some() {
            self.order.retain(|k| k != &key);
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionRequest {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub paths: Option<Vec<String>>,
    pub action: String,
    #[serde(default)]
    pub prev_action: Option<String>,
}

pub(super) fn bucket_kind(folder_name: &str) -> Option<&'static str> {
    match folder_name.to_ascii_lowercase().as_str() {
        "_keep" => Some("keep"),
        "_trash" => Some("trash"),
        _ => None,
    }
}

pub(super) fn in_bucket(p: &Path) -> Option<(&'static str, PathBuf)> {
    let bucket = p.parent()?;
    let kind = bucket_kind(&bucket.file_name()?.to_string_lossy())?;
    Some((kind, bucket.parent()?.to_path_buf()))
}

pub(super) fn moved_to(original: &Path, action: Option<&str>) -> Result<PathBuf, String> {
    let name = original.file_name().ok_or("Invalid path for undo")?;
    let parent = original.parent().ok_or("Invalid path for undo")?;
    match (in_bucket(original), action) {
        (None, Some("keep")) => Ok(parent.join("_Keep").join(name)),
        (None, Some("trash")) => Ok(parent.join("_Trash").join(name)),
        (Some(("trash", home)), Some("keep")) => Ok(home.join(name)),
        (Some(("keep", home)), Some("trash")) => Ok(home.join("_Trash").join(name)),
        (Some(("trash", _)), Some("trash")) => {
            Err("Deleted permanently; there is nothing to undo".to_string())
        }
        (Some(_), Some("keep")) => Err("It was not moved; there is nothing to undo".to_string()),
        _ => Err("Missing or invalid prevAction for undo".to_string()),
    }
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BatchResult {
    pub done: Vec<String>,
    pub failed: Vec<BatchFailure>,
}

#[derive(Serialize)]
pub struct BatchFailure {
    pub path: String,
    pub error: String,
}

pub(super) fn apply_action_inner(
    state: Option<&SharedState>,
    authorized: &dyn Fn(&Path) -> bool,
    host: &dyn FeedHost,
    path_str: &str,
    action: &str,
    prev_action: Option<&str>,
) -> Result<(), (StatusCode, String)> {
    let original = PathBuf::from(path_str);

    let recorded_undo = if action == "undo" {
        if let (Some(st), Some(prev)) = (state, prev_action) {
            st.lock().unwrap().undo_records.peek(path_str, prev)
        } else {
            None
        }
    } else {
        None
    };

    let undo_current = if action == "undo" {
        if let Some(ref rec) = recorded_undo {
            Some(PathBuf::from(&rec.current))
        } else {
            Some(moved_to(&original, prev_action).map_err(|e| (StatusCode::BAD_REQUEST, e))?)
        }
    } else {
        None
    };

    let auth_path: &Path = undo_current.as_deref().unwrap_or(&original);
    if !authorized(auth_path) {
        log::warn!(
            "Access denied for action: {:?} with path: {:?}",
            action,
            auth_path
        );
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }

    log::info!("Executing mobile action: {} on {:?}", action, original);
    let home_of = |home: &Path| {
        original
            .file_name()
            .map(|n| home.join(n).to_string_lossy().to_string())
    };
    let result = match (action, in_bucket(&original)) {
        ("keep", Some(("trash", home))) => match home_of(&home) {
            Some(back) => {
                let landed = host.undo(&back, path_str);
                if let (Ok(ref dest), Some(st)) = (&landed, state) {
                    st.lock().unwrap().undo_records.record(
                        path_str,
                        "keep",
                        dest.clone(),
                        path_str.to_string(),
                    );
                }
                landed.map(|_| ())
            }
            None => Err("Invalid filename".to_string()),
        },
        ("keep", Some(_)) => Ok(()),
        ("trash", Some(("keep", home))) => match home_of(&home) {
            Some(back) => {
                let res = host
                    .undo(&back, path_str)
                    .and_then(|landed| host.trash(&landed));
                if let (Ok(Some(dest)), Some(st)) = (&res, state) {
                    st.lock().unwrap().undo_records.record(
                        path_str,
                        "trash",
                        dest.clone(),
                        path_str.to_string(),
                    );
                }
                res.map(|_| ())
            }
            None => Err("Invalid filename".to_string()),
        },
        ("keep", None) => {
            let res = host.keep(path_str);
            if let (Ok(Some(dest)), Some(st)) = (&res, state) {
                st.lock().unwrap().undo_records.record(
                    path_str,
                    "keep",
                    dest.clone(),
                    path_str.to_string(),
                );
            }
            res.map(|_| ())
        }
        ("trash", _) => {
            let res = host.trash(path_str);
            if let (Ok(Some(dest)), Some(st)) = (&res, state) {
                st.lock().unwrap().undo_records.record(
                    path_str,
                    "trash",
                    dest.clone(),
                    path_str.to_string(),
                );
            }
            res.map(|_| ())
        }
        ("skip", _) => Ok(()),
        ("undo", bucket) => {
            let current = undo_current.expect("undo_current set for undo action");
            let current_str = current.to_string_lossy().to_string();
            let restore_to = recorded_undo
                .as_ref()
                .map(|r| r.restore_to.as_str())
                .unwrap_or(path_str);
            let res = match bucket {
                Some(("trash", _)) => host.trash(&current_str).map(|_| ()),
                _ => host.undo(restore_to, &current_str).map(|_| ()),
            };
            if res.is_ok() {
                if let (Some(st), Some(prev)) = (state, prev_action) {
                    st.lock().unwrap().undo_records.remove(path_str, prev);
                }
            }
            res
        }
        _ => return Err((StatusCode::BAD_REQUEST, "Invalid action".to_string())),
    };
    result.map_err(|e| {
        log::error!("Action failed: {}", e);
        (StatusCode::INTERNAL_SERVER_ERROR, e)
    })
}

pub fn apply_batch(
    state: Option<&SharedState>,
    authorized: &dyn Fn(&Path) -> bool,
    host: &dyn FeedHost,
    paths: Vec<String>,
    action: &str,
    prev_action: Option<&str>,
) -> BatchResult {
    let mut out = BatchResult::default();
    for p in paths {
        match apply_action_inner(state, authorized, host, &p, action, prev_action) {
            Ok(()) => out.done.push(p),
            Err((_, error)) => out.failed.push(BatchFailure { path: p, error }),
        }
    }
    out
}

pub(super) async fn post_action_handler(
    State(state): State<SharedState>,
    Json(payload): Json<ActionRequest>,
) -> impl IntoResponse {
    let resolved_roots = ensure_roots_async(&state).await;
    let host = { state.lock().unwrap().host.clone() };
    let Some(host) = host else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Server host not available",
        )
            .into_response();
    };

    let state_clone = state.clone();
    let res = tokio::task::spawn_blocking(move || {
        let prev = payload.prev_action.as_deref();
        let authorized = |p: &Path| authorize_path_blocking(p, &resolved_roots);
        if let Some(paths) = payload.paths {
            return Json(apply_batch(
                Some(&state_clone),
                &authorized,
                host.as_ref(),
                paths,
                &payload.action,
                prev,
            ))
            .into_response();
        }
        let Some(path) = payload.path else {
            return (StatusCode::BAD_REQUEST, "Missing path").into_response();
        };
        match apply_action_inner(
            Some(&state_clone),
            &authorized,
            host.as_ref(),
            &path,
            &payload.action,
            prev,
        ) {
            Ok(()) => (StatusCode::OK, "Action processed").into_response(),
            Err((code, e)) => (code, e).into_response(),
        }
    })
    .await;

    match res {
        Ok(resp) => resp,
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}
