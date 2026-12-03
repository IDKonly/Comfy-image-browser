use crate::auth::{behind_login, Auth};
use crate::nsfw::NsfwMatcher;
use axum::{
    body::Body,
    extract::{Query, State},
    http::StatusCode,
    response::sse::{Event, KeepAlive, Sse},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use notify::{EventKind, RecursiveMode, Watcher};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, oneshot};
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;
use tokio_util::io::ReaderStream;

/// Embedded mobile web UI HTML, bundled directly inside `mobile-core` (zero `src-tauri` dependency).
pub const DEFAULT_INDEX_HTML: &str = include_str!("mobile_index.html");

static HANDLE_GEN: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct MobileServerSettings {
    pub enabled: bool,
    pub port: u16,
    pub local_only: bool,
    pub authorized_folders: Vec<String>,
    /// NSFW keywords used to hide images from the feed when SFW mode is on. `serde(default)`
    /// keeps older front-ends deserializing cleanly.
    #[serde(default)]
    pub nsfw_tags: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct MobileState {
    pub recent_folders: Vec<String>,
    pub authorized_folders: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MobileServerStatus {
    pub running: bool,
    pub bound_port: Option<u16>,
    pub local_only: bool,
    pub url: Option<String>,
    pub last_error: Option<String>,
}

pub struct ServerHandle {
    pub shutdown_tx: oneshot::Sender<()>,
    pub bound_addr: SocketAddr,
    pub generation: u64,
}

/// A new image observed by the live-feed watcher. `folder` is the normalized folder key
/// the event belongs to, so each SSE subscriber can ignore events for other folders.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedEvent {
    pub folder: String,
    pub path: String,
    pub name: String,
    /// Epoch millis, so the client can order live arrivals the same way `sort=mtime` does.
    pub mtime: u64,
    /// Pixel size, so a live arrival takes its real shape in the grid straight away.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub w: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h: Option<u32>,
    /// SFW verdict decided once at discovery time. Not sent to the client.
    #[serde(skip)]
    pub nsfw: bool,
}

/// A folder watcher plus the number of `/api/feed` streams currently relying on it.
pub struct FeedWatch {
    /// Held alive for RAII watch lifetime; dropped when `subscribers` hits zero.
    pub watcher: notify::RecommendedWatcher,
    pub subscribers: usize,
}

/// Pre-canonicalized authorized root paths, refreshed automatically if the source folder lists
/// change, avoiding per-request `canonicalize()` syscalls.
#[derive(Clone, Debug, Default)]
pub struct AuthorizedRoots {
    source_keys: Vec<String>,
    resolved: Vec<PathBuf>,
    resolved_by_key: HashMap<String, PathBuf>,
}

impl AuthorizedRoots {
    pub fn from_roots<'a>(roots: impl Iterator<Item = &'a String>) -> Self {
        let source_keys: Vec<String> = roots.cloned().collect();
        let (resolved, resolved_by_key) = resolve_roots_with_map(source_keys.iter(), None);
        Self {
            source_keys,
            resolved,
            resolved_by_key,
        }
    }

    pub fn resolved(&self) -> &[PathBuf] {
        &self.resolved
    }

    fn retain_keys(&mut self, next_keys: &[String]) {
        let keep: HashSet<&str> = next_keys.iter().map(String::as_str).collect();
        self.resolved_by_key
            .retain(|k, _| keep.contains(k.as_str()));
        let mut retained = Vec::new();
        let mut seen = HashSet::new();
        for key in next_keys {
            if let Some(p) = self.resolved_by_key.get(key) {
                if seen.insert(p.clone()) {
                    retained.push(p.clone());
                }
            }
        }
        self.resolved = retained;
        self.source_keys = next_keys
            .iter()
            .filter(|k| self.resolved_by_key.contains_key(*k))
            .cloned()
            .collect();
    }

    fn apply_resolved(
        &mut self,
        source_keys: Vec<String>,
        resolved: Vec<PathBuf>,
        resolved_by_key: HashMap<String, PathBuf>,
    ) {
        self.source_keys = source_keys;
        self.resolved = resolved;
        self.resolved_by_key = resolved_by_key;
    }
}

#[derive(Clone, Debug)]
struct UndoTarget {
    current: String,
    restore_to: String,
}

const UNDO_RECORDS_CAP: usize = 512;

/// Bounded FIFO map of recent Keep/Trash moves so Undo resolves exact collision-renamed `_1`
/// destinations without guessing.
#[derive(Default, Debug)]
struct UndoRecords {
    map: HashMap<(String, String), UndoTarget>,
    order: VecDeque<(String, String)>,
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

pub struct GlobalMobileState {
    pub settings: MobileServerSettings,
    pub state: MobileState,
    pub handle: Option<ServerHandle>,
    pub status: MobileServerStatus,
    pub host: Option<Arc<dyn FeedHost>>,
    pub feed_tx: broadcast::Sender<FeedEvent>,
    pub feed_watchers: HashMap<String, FeedWatch>,
    pub index_html: Cow<'static, str>,
    pub authorized_roots: AuthorizedRoots,
    undo_records: UndoRecords,
}

impl GlobalMobileState {
    pub fn new(
        settings: MobileServerSettings,
        state: MobileState,
        host: Option<Arc<dyn FeedHost>>,
    ) -> Self {
        let authorized_roots = AuthorizedRoots::from_roots(
            settings
                .authorized_folders
                .iter()
                .chain(state.recent_folders.iter()),
        );
        Self {
            settings,
            state,
            handle: None,
            status: MobileServerStatus::default(),
            host,
            feed_tx: broadcast::channel(256).0,
            feed_watchers: HashMap::new(),
            index_html: Cow::Borrowed(DEFAULT_INDEX_HTML),
            authorized_roots,
            undo_records: UndoRecords::default(),
        }
    }

    pub fn refresh_roots(&mut self) {
        let next_keys: Vec<String> = self
            .settings
            .authorized_folders
            .iter()
            .chain(self.state.recent_folders.iter())
            .cloned()
            .collect();
        let (resolved, resolved_by_key) =
            resolve_roots_with_map(next_keys.iter(), Some(&self.authorized_roots));
        self.authorized_roots
            .apply_resolved(next_keys, resolved, resolved_by_key);
    }
}

pub type SharedState = Arc<Mutex<GlobalMobileState>>;

/// Host abstraction implemented by desktop (`src-tauri` / `comfyview-gpui`) and standalone `nas-feed`.
pub trait FeedHost: Send + Sync {
    /// Prompts already known for the images directly in `folder`, keyed by path.
    fn folder_prompts(&self, folder: &str) -> HashMap<String, Option<String>>;
    /// Move `path` into `_Keep`. Returns `Ok(Some(dest))` if moved, `Ok(None)` if absent/no-op.
    fn keep(&self, path: &str) -> Result<Option<String>, String>;
    /// Move `path` into `_Trash` (`Ok(Some(dest))`), or delete permanently if already in `_Trash` (`Ok(None)`).
    fn trash(&self, path: &str) -> Result<Option<String>, String>;
    /// Move a kept/trashed file at `current` back to `original`, returning the actual destination path.
    fn undo(&self, original: &str, current: &str) -> Result<String, String>;
    /// Read metadata for a single image on disk.
    fn read_metadata(&self, path: &Path) -> Result<comfy_core::types::ImageMetadata, String> {
        let _ = path;
        Err("Metadata reader unavailable".to_string())
    }
    /// Return path to a cached JPEG thumbnail for `path` at `size`.
    fn thumbnail_file(&self, path: &str, size: u32) -> Result<PathBuf, String> {
        let _ = (path, size);
        Err("Thumbnail generator unavailable".to_string())
    }
}

/// Serializes server start/stop/restart lifecycle so bind failures never leave a stale
/// `gs.handle` or report a bogus URL, and restarts await socket release before rebinding.
pub struct MobileServerController {
    state: SharedState,
    op_lock: tokio::sync::Mutex<()>,
    done_rx: Mutex<Option<oneshot::Receiver<()>>>,
}

impl MobileServerController {
    pub fn new(state: SharedState) -> Self {
        Self {
            state,
            op_lock: tokio::sync::Mutex::new(()),
            done_rx: Mutex::new(None),
        }
    }

    pub fn state(&self) -> &SharedState {
        &self.state
    }

    pub fn status(&self) -> MobileServerStatus {
        self.state.lock().unwrap().status.clone()
    }

    pub async fn stop(&self) -> MobileServerStatus {
        let _guard = self.op_lock.lock().await;
        self.stop_locked().await;
        self.status()
    }

    async fn stop_locked(&self) {
        let shutdown_tx = {
            let mut gs = self.state.lock().unwrap();
            gs.handle.take().map(|h| h.shutdown_tx)
        };
        if let Some(tx) = shutdown_tx {
            let _ = tx.send(());
        }
        let rx = self.done_rx.lock().unwrap().take();
        if let Some(rx) = rx {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), rx).await;
        }
        let mut gs = self.state.lock().unwrap();
        gs.handle = None;
        gs.status.running = false;
        gs.status.bound_port = None;
        gs.status.url = None;
    }

    pub async fn apply_settings(
        &self,
        settings: MobileServerSettings,
        recent_folders: Vec<String>,
        auth: Option<Arc<Auth>>,
    ) -> Result<MobileServerStatus, String> {
        self.apply_settings_with_resolver(
            settings,
            recent_folders,
            auth,
            CANONICALIZE_REMOTE_TIMEOUT,
            canonicalize_root_blocking,
        )
        .await
    }

    async fn apply_settings_with_resolver<F>(
        &self,
        settings: MobileServerSettings,
        recent_folders: Vec<String>,
        auth: Option<Arc<Auth>>,
        remote_timeout: std::time::Duration,
        canonicalize_fn: F,
    ) -> Result<MobileServerStatus, String>
    where
        F: Fn(&Path) -> Option<PathBuf> + Send + Sync + Clone + 'static,
    {
        let _guard = self.op_lock.lock().await;

        let next_keys: Vec<String> = settings
            .authorized_folders
            .iter()
            .chain(recent_folders.iter())
            .cloned()
            .collect();

        let (stop_or_restart, already_running_same, prev_roots, needs_resolve) = {
            let mut gs = self.state.lock().unwrap();
            let same_endpoint =
                gs.settings.port == settings.port && gs.settings.local_only == settings.local_only;
            let was_running = gs.handle.is_some();
            gs.settings = settings.clone();
            gs.state.recent_folders = recent_folders;
            gs.state.authorized_folders = settings.authorized_folders.clone();
            let needs_resolve = gs.authorized_roots.source_keys != next_keys;
            let prev = if needs_resolve {
                let prev = gs.authorized_roots.clone();
                gs.authorized_roots.retain_keys(&next_keys);
                Some(prev)
            } else {
                None
            };
            if !settings.enabled {
                (was_running, false, prev, needs_resolve)
            } else if was_running && same_endpoint {
                (false, true, prev, needs_resolve)
            } else {
                (was_running, false, prev, needs_resolve)
            }
        };

        if needs_resolve {
            let (resolved, resolved_by_key) = resolve_roots_async_with(
                &next_keys,
                prev_roots.as_ref(),
                remote_timeout,
                canonicalize_fn,
            )
            .await;
            let mut gs = self.state.lock().unwrap();
            let current_keys: Vec<String> = gs
                .settings
                .authorized_folders
                .iter()
                .chain(gs.state.recent_folders.iter())
                .cloned()
                .collect();
            if current_keys == next_keys {
                gs.authorized_roots
                    .apply_resolved(next_keys, resolved, resolved_by_key);
            }
        }

        if stop_or_restart {
            self.stop_locked().await;
        }

        if !settings.enabled {
            let mut gs = self.state.lock().unwrap();
            gs.status = MobileServerStatus {
                running: false,
                bound_port: None,
                local_only: settings.local_only,
                url: None,
                last_error: None,
            };
            return Ok(gs.status.clone());
        }

        if already_running_same {
            return Ok(self.status());
        }

        let (listener, bound_addr) = match bind_listener(settings.local_only, settings.port).await {
            Ok(res) => res,
            Err(err) => {
                let mut gs = self.state.lock().unwrap();
                gs.handle = None;
                gs.status = MobileServerStatus {
                    running: false,
                    bound_port: None,
                    local_only: settings.local_only,
                    url: None,
                    last_error: Some(err.clone()),
                };
                return Err(err);
            }
        };

        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let (done_tx, done_rx) = oneshot::channel();
        let generation = HANDLE_GEN.fetch_add(1, Ordering::Relaxed);
        let status = MobileServerStatus {
            running: true,
            bound_port: Some(bound_addr.port()),
            local_only: settings.local_only,
            url: compute_access_url(bound_addr.port(), settings.local_only),
            last_error: None,
        };
        {
            let mut gs = self.state.lock().unwrap();
            gs.handle = Some(ServerHandle {
                shutdown_tx,
                bound_addr,
                generation,
            });
            gs.status = status.clone();
        }
        *self.done_rx.lock().unwrap() = Some(done_rx);

        let app = build_app(self.state.clone(), auth, settings.local_only);
        let state_for_task = self.state.clone();
        tokio::spawn(async move {
            let _cleanup = HandleCleanupGuard {
                state: state_for_task,
                generation,
                done_tx: Some(done_tx),
            };
            let server = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
                log::info!("Mobile server shutting down");
            });
            if let Err(e) = server.await {
                log::error!("Server error: {}", e);
            }
        });

        Ok(status)
    }
}

struct HandleCleanupGuard {
    state: SharedState,
    generation: u64,
    done_tx: Option<oneshot::Sender<()>>,
}

impl Drop for HandleCleanupGuard {
    fn drop(&mut self) {
        if let Ok(mut gs) = self.state.lock() {
            if gs
                .handle
                .as_ref()
                .is_some_and(|h| h.generation == self.generation)
            {
                gs.handle = None;
                gs.status.running = false;
                gs.status.bound_port = None;
                gs.status.url = None;
            }
        }
        if let Some(tx) = self.done_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn bind_listener(
    local_only: bool,
    port: u16,
) -> Result<(tokio::net::TcpListener, SocketAddr), String> {
    let addr = if local_only {
        SocketAddr::from(([127, 0, 0, 1], port))
    } else {
        SocketAddr::from(([0, 0, 0, 0], port))
    };
    log::info!("Mobile server starting on {}", addr);
    // Use `std::net::TcpListener::bind` (which sets `WSA_FLAG_NO_HANDLE_INHERIT` atomically
    // on Windows) instead of `tokio::net::TcpListener::bind` (`mio` uses `socket()` without
    // `NO_HANDLE_INHERIT`) so child processes spawned while serving cannot inherit the listener.
    let std_listener = std::net::TcpListener::bind(addr)
        .map_err(|e| format!("Failed to bind to {}: {}", addr, e))?;
    std_listener
        .set_nonblocking(true)
        .map_err(|e| format!("Failed to set nonblocking on {}: {}", addr, e))?;
    let listener = tokio::net::TcpListener::from_std(std_listener)
        .map_err(|e| format!("Failed to adopt listener for {}: {}", addr, e))?;
    let bound_addr = listener.local_addr().unwrap_or(addr);
    Ok((listener, bound_addr))
}

fn compute_access_url(port: u16, local_only: bool) -> Option<String> {
    if local_only {
        Some(format!("http://127.0.0.1:{}", port))
    } else {
        get_local_ip().map(|ip| format!("http://{}:{}", ip, port))
    }
}

pub fn get_local_ip() -> Option<String> {
    use std::net::UdpSocket;
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    socket.local_addr().ok().map(|addr| addr.ip().to_string())
}

fn build_app(shared_state: SharedState, auth: Option<Arc<Auth>>, local_only: bool) -> Router {
    let mut app = router(shared_state);
    if let Some(auth) = auth {
        app = behind_login(app, auth);
    }
    behind_host_guard(app, local_only)
}

/// Start and run the mobile server until shut down. Sets `gs.handle` ONLY after `TcpListener::bind`
/// succeeds and clears it via a `Drop` guard on exit.
pub async fn serve(shared_state: SharedState, auth: Option<Arc<Auth>>) -> Result<(), String> {
    let settings = {
        let gs = shared_state.lock().unwrap();
        if gs.handle.is_some() {
            return Ok(());
        }
        gs.settings.clone()
    };

    if !settings.enabled {
        return Ok(());
    }

    let (listener, bound_addr) = match bind_listener(settings.local_only, settings.port).await {
        Ok(res) => res,
        Err(err) => {
            if let Ok(mut gs) = shared_state.lock() {
                if gs.handle.is_none() {
                    gs.status = MobileServerStatus {
                        running: false,
                        bound_port: None,
                        local_only: settings.local_only,
                        url: None,
                        last_error: Some(err.clone()),
                    };
                }
            }
            return Err(err);
        }
    };
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let generation = HANDLE_GEN.fetch_add(1, Ordering::Relaxed);
    {
        let mut gs = shared_state.lock().unwrap();
        if gs.handle.is_some() {
            return Ok(());
        }
        gs.handle = Some(ServerHandle {
            shutdown_tx,
            bound_addr,
            generation,
        });
        gs.status = MobileServerStatus {
            running: true,
            bound_port: Some(bound_addr.port()),
            local_only: settings.local_only,
            url: compute_access_url(bound_addr.port(), settings.local_only),
            last_error: None,
        };
    }

    let _cleanup = HandleCleanupGuard {
        state: shared_state.clone(),
        generation,
        done_tx: None,
    };

    let app = build_app(shared_state, auth, settings.local_only);
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = shutdown_rx.await;
        log::info!("Mobile server shutting down");
    })
    .await
    .map_err(|e| format!("Server error: {}", e))
}

/// Query flags arrive as strings; treat the usual truthy spellings as set.
fn truthy(v: &Option<String>) -> bool {
    matches!(v.as_deref(), Some("1") | Some("true"))
}

#[derive(Deserialize)]
pub struct SubfoldersQuery {
    pub path: String,
}

#[derive(Deserialize)]
pub struct ImagesQuery {
    pub folder: String,
    #[serde(default)]
    pub sfw: Option<String>,
    #[serde(default)]
    pub sort: Option<String>,
    #[serde(default)]
    pub offset: Option<usize>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub tail: Option<String>,
    #[serde(default)]
    pub locate: Option<String>,
    #[serde(default)]
    pub after: Option<String>,
    #[serde(default)]
    pub before: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
}

#[derive(Deserialize)]
pub struct InfoQuery {
    pub path: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct ImageInfoResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enhanced_prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub negative_prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sampler: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cfg: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub w: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h: Option<u32>,
}

#[derive(Deserialize)]
pub struct ImageQuery {
    pub path: String,
    #[serde(default)]
    pub dl: Option<String>,
}

#[derive(Deserialize)]
pub struct ThumbQuery {
    pub path: String,
    #[serde(default)]
    pub size: Option<u32>,
}

#[derive(Deserialize)]
pub struct FeedQuery {
    pub folder: String,
    #[serde(default)]
    pub sfw: Option<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ImageEntry {
    pub path: String,
    pub name: String,
    pub mtime: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub w: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h: Option<u32>,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ImagesPage {
    pub total: usize,
    pub offset: usize,
    pub images: Vec<ImageEntry>,
    pub locate_index: Option<usize>,
    pub has_more: bool,
    pub anchor_found: bool,
    pub hidden_nsfw: usize,
    pub hidden_unknown: usize,
}

const DEFAULT_PAGE: usize = 60;
const MAX_PAGE: usize = 500;
const SFW_PARSE_BUDGET: usize = 150;
const SFW_PARSE_GIVE_UP: usize = 600;

/// Normalize a folder key consistently across caches, SSE watchers, and host lookups.
pub fn normalize_folder_key(folder: &str) -> String {
    let scope = comfy_core::normalize_folder_scope(folder);
    if cfg!(windows) {
        scope.to_lowercase()
    } else {
        scope
    }
}

fn is_image_ext(p: &Path) -> bool {
    p.extension()
        .map(|e| {
            let e = e.to_string_lossy().to_lowercase();
            e == "png" || e == "jpg" || e == "jpeg" || e == "webp"
        })
        .unwrap_or(false)
}

fn strip_root<'a>(p_norm: &'a str, root_norm: &str) -> &'a str {
    let scope = comfy_core::normalize_folder_scope(root_norm);
    if scope.is_empty() {
        return p_norm;
    }
    if scope == "/" {
        return p_norm.strip_prefix('/').unwrap_or(p_norm);
    }
    let root = scope.strip_suffix('/').unwrap_or(&scope);
    let cut = root.len();
    if p_norm.len() > cut
        && p_norm.as_bytes()[cut] == b'/'
        && p_norm[..cut].eq_ignore_ascii_case(root)
    {
        &p_norm[cut + 1..]
    } else {
        p_norm
    }
}

fn is_feed_image(p: &Path, root_norm: &str) -> bool {
    if !is_image_ext(p) {
        return false;
    }
    let p_norm = p.to_string_lossy().replace('\\', "/");
    !strip_root(&p_norm, root_norm)
        .split('/')
        .any(|s| s.starts_with('_') || s.starts_with('.'))
}

fn mtime_millis(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

enum Verdict {
    Sfw,
    Nsfw,
    Unknown,
}

struct SfwCtx {
    matcher: NsfwMatcher,
    indexed: HashMap<String, Option<String>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Order {
    NameAsc,
    NameDesc,
    MtimeAsc,
    MtimeDesc,
}

impl Order {
    fn parse(sort: Option<&str>) -> Order {
        match sort {
            Some("mtime") => Order::MtimeAsc,
            Some("mtime_desc") => Order::MtimeDesc,
            Some("name_desc") => Order::NameDesc,
            _ => Order::NameAsc,
        }
    }
}

struct Listing {
    entries: Vec<ImageEntry>,
    hidden_nsfw: usize,
    hidden_unknown: usize,
}

struct CachedListing {
    folder_key: String,
    order: Order,
    sfw_key: Option<u64>,
    dir_mtime: Option<std::time::SystemTime>,
    listed_at: std::time::SystemTime,
    at: std::time::Instant,
    listing: Arc<Listing>,
    index: Arc<HashMap<String, usize>>,
}

const LISTING_TTL: std::time::Duration = std::time::Duration::from_secs(30);
const LISTING_TTL_UNJUDGED: std::time::Duration = std::time::Duration::from_secs(3);
const LISTING_CACHE_SLOTS: usize = 4;
const LISTING_SETTLE: std::time::Duration = std::time::Duration::from_secs(2);

fn listing_cache() -> &'static Mutex<Vec<CachedListing>> {
    static CACHE: std::sync::OnceLock<Mutex<Vec<CachedListing>>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

fn path_key(p: &str) -> String {
    p.replace('\\', "/").to_lowercase()
}

fn cached_listing(
    folder: &str,
    order: Order,
    sfw_key: Option<u64>,
    host: Option<&dyn FeedHost>,
    sfw: impl FnOnce() -> Option<SfwCtx>,
) -> (Arc<Listing>, Arc<HashMap<String, usize>>) {
    let folder_key = normalize_folder_key(folder);
    let fs_folder = comfy_core::normalize_folder_scope(folder);
    let dir_mtime = std::fs::metadata(&fs_folder)
        .and_then(|m| m.modified())
        .ok();
    let settled = dir_mtime
        .and_then(|t| std::time::SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age >= LISTING_SETTLE);
    if settled {
        let cache = listing_cache().lock().unwrap();
        if let Some(c) = cache
            .iter()
            .find(|c| c.folder_key == folder_key && c.order == order && c.sfw_key == sfw_key)
        {
            let ttl = if c.listing.hidden_unknown > 0 {
                LISTING_TTL_UNJUDGED
            } else {
                LISTING_TTL
            };
            let listed_after_change = dir_mtime
                .and_then(|t| c.listed_at.duration_since(t).ok())
                .is_some_and(|gap| gap >= std::time::Duration::from_secs(1));
            if c.dir_mtime == dir_mtime && listed_after_change && c.at.elapsed() < ttl {
                return (c.listing.clone(), c.index.clone());
            }
        }
    }
    let ctx = sfw();
    let listed_at = std::time::SystemTime::now();
    let listing = Arc::new(list_folder_images(folder, order, ctx.as_ref(), host));
    let index: Arc<HashMap<String, usize>> = Arc::new(
        listing
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| (path_key(&e.path), i))
            .collect(),
    );
    let mut cache = listing_cache().lock().unwrap();
    cache.retain(|c| !(c.folder_key == folder_key && c.order == order && c.sfw_key == sfw_key));
    cache.push(CachedListing {
        folder_key,
        order,
        sfw_key,
        dir_mtime,
        listed_at,
        at: std::time::Instant::now(),
        listing: listing.clone(),
        index: index.clone(),
    });
    if cache.len() > LISTING_CACHE_SLOTS {
        cache.remove(0);
    }
    (listing, index)
}

fn list_folder_images(
    folder: &str,
    order: Order,
    sfw: Option<&SfwCtx>,
    host: Option<&dyn FeedHost>,
) -> Listing {
    let mut candidates: Vec<(ImageEntry, String)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(folder) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !is_image_ext(&p) {
                continue;
            }
            let name = match p.file_name() {
                Some(n) => n.to_string_lossy().to_string(),
                None => continue,
            };
            let mtime = entry.metadata().as_ref().map(mtime_millis).unwrap_or(0);
            let lower = name.to_lowercase();
            candidates.push((
                ImageEntry {
                    path: p.to_string_lossy().to_string(),
                    name,
                    mtime,
                    w: None,
                    h: None,
                },
                lower,
            ));
        }
    }

    match order {
        Order::MtimeAsc => {
            candidates.sort_by(|a, b| a.0.mtime.cmp(&b.0.mtime).then_with(|| a.1.cmp(&b.1)))
        }
        Order::MtimeDesc => {
            candidates.sort_by(|a, b| b.0.mtime.cmp(&a.0.mtime).then_with(|| b.1.cmp(&a.1)))
        }
        Order::NameAsc => candidates.sort_by(|a, b| a.0.name.cmp(&b.0.name)),
        Order::NameDesc => candidates.sort_by(|a, b| b.0.name.cmp(&a.0.name)),
    }

    let Some(ctx) = sfw else {
        return Listing {
            entries: candidates.into_iter().map(|(e, _)| e).collect(),
            hidden_nsfw: 0,
            hidden_unknown: 0,
        };
    };

    let unindexed = candidates
        .iter()
        .filter(|(_, l)| !ctx.indexed.contains_key(l))
        .count();
    let budget = if unindexed > SFW_PARSE_GIVE_UP {
        0
    } else {
        SFW_PARSE_BUDGET
    };
    if budget == 0 && unindexed > 0 {
        log::warn!(
            "SFW mode: {} of {} images in {} are not indexed; hiding them unjudged",
            unindexed,
            candidates.len(),
            folder
        );
    }

    // Identify candidates that need an on-demand metadata read (within `budget`) and read them in
    // parallel using Rayon instead of sequential disk reads.
    let mut disk_targets: Vec<(usize, &str)> = Vec::new();
    let mut initial_verdicts: Vec<Option<Verdict>> = Vec::with_capacity(candidates.len());
    for (idx, (entry, lower)) in candidates.iter().enumerate() {
        if ctx.matcher.is_nsfw(None, Some(lower)) {
            initial_verdicts.push(Some(Verdict::Nsfw));
        } else if let Some(prompt) = ctx.indexed.get(lower) {
            initial_verdicts.push(Some(if ctx.matcher.is_nsfw(prompt.as_deref(), None) {
                Verdict::Nsfw
            } else {
                Verdict::Sfw
            }));
        } else if disk_targets.len() < budget && host.is_some() {
            disk_targets.push((idx, entry.path.as_str()));
            initial_verdicts.push(None);
        } else {
            initial_verdicts.push(Some(Verdict::Unknown));
        }
    }

    if let Some(h) = host {
        let disk_verdicts: Vec<(usize, Verdict)> = disk_targets
            .par_iter()
            .map(|&(idx, path)| {
                let v = match h.read_metadata(Path::new(path)) {
                    Ok(meta) => {
                        if ctx.matcher.is_nsfw(meta.prompt.as_deref(), None) {
                            Verdict::Nsfw
                        } else {
                            Verdict::Sfw
                        }
                    }
                    Err(_) => Verdict::Unknown,
                };
                (idx, v)
            })
            .collect();
        for (idx, v) in disk_verdicts {
            initial_verdicts[idx] = Some(v);
        }
    }

    let mut out = Listing {
        entries: Vec::new(),
        hidden_nsfw: 0,
        hidden_unknown: 0,
    };
    for ((entry, _), verdict) in candidates.into_iter().zip(initial_verdicts) {
        match verdict.unwrap_or(Verdict::Unknown) {
            Verdict::Sfw => out.entries.push(entry),
            Verdict::Nsfw => out.hidden_nsfw += 1,
            Verdict::Unknown => out.hidden_unknown += 1,
        }
    }
    out
}

fn judge_live_file(
    nsfw_tags: &[String],
    host: Option<&dyn FeedHost>,
    path: &Path,
    name: &str,
) -> bool {
    let matcher = NsfwMatcher::new(nsfw_tags);
    if matcher.is_empty() {
        return false;
    }
    if matcher.is_nsfw(None, Some(&name.to_lowercase())) {
        return true;
    }
    let Some(h) = host else {
        return true;
    };
    match h.read_metadata(path) {
        Ok(meta) => matcher.is_nsfw(meta.prompt.as_deref(), None),
        Err(e) => {
            log::debug!(
                "Live feed: can't read metadata of {:?} ({}); treating as NSFW",
                path,
                e
            );
            true
        }
    }
}

async fn wait_for_file_complete(path: PathBuf) -> bool {
    let start_time = tokio::time::Instant::now();
    let max_duration = tokio::time::Duration::from_secs(10);
    let mut last_size: u64 = 0;
    let mut stable_count = 0;

    loop {
        if start_time.elapsed() > max_duration {
            log::warn!("Timeout waiting for file to complete: {:?}", path);
            return false;
        }

        if let Ok(metadata) = tokio::fs::metadata(&path).await {
            let size = metadata.len();
            if size > 0 {
                if size == last_size {
                    stable_count += 1;
                } else {
                    last_size = size;
                    stable_count = 0;
                }

                if stable_count >= 2 && is_image_complete(&path).await {
                    return true;
                }
            }
        }

        tokio::time::sleep(tokio::time::Duration::from_millis(75)).await;
    }
}

async fn is_image_complete(path: &Path) -> bool {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return false;
    };
    let Ok(metadata) = file.metadata().await else {
        return false;
    };
    let len = metadata.len();
    if len < 12 {
        return false;
    }

    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    if ext == "png" {
        if file.seek(std::io::SeekFrom::End(-12)).await.is_err() {
            return false;
        }
        let mut buf = [0u8; 12];
        if file.read_exact(&mut buf).await.is_err() {
            return false;
        }
        return &buf[4..8] == b"IEND";
    } else if ext == "jpg" || ext == "jpeg" {
        if file.seek(std::io::SeekFrom::End(-2)).await.is_err() {
            return false;
        }
        let mut buf = [0u8; 2];
        if file.read_exact(&mut buf).await.is_err() {
            return false;
        }
        return buf == [0xFF, 0xD9];
    } else if ext == "webp" {
        let mut buf = [0u8; 12];
        if file.read_exact(&mut buf).await.is_err() {
            return false;
        }
        if &buf[0..4] == b"RIFF" && &buf[8..12] == b"WEBP" {
            let riff_size = u32::from_le_bytes(buf[4..8].try_into().unwrap()) as u64;
            return len >= riff_size + 8;
        }
    }

    true
}

pub struct FeedSubscription {
    state: SharedState,
    folder: String,
}

impl Drop for FeedSubscription {
    fn drop(&mut self) {
        let mut gs = self.state.lock().unwrap();
        if let Some(w) = gs.feed_watchers.get_mut(&self.folder) {
            w.subscribers = w.subscribers.saturating_sub(1);
            if w.subscribers == 0 {
                gs.feed_watchers.remove(&self.folder);
                log::info!("Live feed stopped watching {}", self.folder);
            }
        }
    }
}

const RECENT_DEDUP_CAP: usize = 1024;

#[derive(Default)]
struct WatcherDeduper {
    inflight: HashSet<String>,
    recent: HashMap<String, (u64, u64)>,
    order: VecDeque<String>,
}

impl WatcherDeduper {
    fn begin(&mut self, key: &str) -> bool {
        self.inflight.insert(key.to_string())
    }

    fn finish_inflight(&mut self, key: &str) {
        self.inflight.remove(key);
    }

    fn should_emit(&mut self, key: &str, mtime: u64, size: u64) -> bool {
        if self.recent.get(key) == Some(&(mtime, size)) {
            return false;
        }
        if !self.recent.contains_key(key) {
            if self.order.len() >= RECENT_DEDUP_CAP {
                if let Some(oldest) = self.order.pop_front() {
                    self.recent.remove(&oldest);
                }
            }
            self.order.push_back(key.to_string());
        }
        self.recent.insert(key.to_string(), (mtime, size));
        true
    }
}

struct InflightGuard {
    deduper: Arc<Mutex<WatcherDeduper>>,
    key: String,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        if let Ok(mut d) = self.deduper.lock() {
            d.finish_inflight(&self.key);
        }
    }
}

fn acquire_feed_watcher(state: &SharedState, folder_norm: &str) -> Option<FeedSubscription> {
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(h) => h,
        Err(e) => {
            log::error!("Failed to get tokio runtime handle for feed watcher: {}", e);
            return None;
        }
    };

    let claim = || FeedSubscription {
        state: Arc::clone(state),
        folder: folder_norm.to_string(),
    };

    let tx = {
        let mut gs = state.lock().unwrap();
        if let Some(w) = gs.feed_watchers.get_mut(folder_norm) {
            w.subscribers += 1;
            return Some(claim());
        }
        gs.feed_tx.clone()
    };

    let root = folder_norm.to_string();
    let weak_state = Arc::downgrade(state);
    let deduper = Arc::new(Mutex::new(WatcherDeduper::default()));
    let mut watcher = match notify::RecommendedWatcher::new(
        move |res: notify::Result<notify::Event>| {
            let event = match res {
                Ok(e) => e,
                Err(_) => return,
            };
            if !matches!(event.kind, EventKind::Create(_) | EventKind::Modify(_)) {
                return;
            }
            for p in event.paths {
                if !is_feed_image(&p, &root) {
                    continue;
                }
                let key = path_key(&p.to_string_lossy());
                if !deduper.lock().unwrap().begin(&key) {
                    continue;
                }
                let tx = tx.clone();
                let root = root.clone();
                let weak_state = weak_state.clone();
                let path_buf = p.clone();
                let deduper_task = Arc::clone(&deduper);
                handle.spawn(async move {
                    let _inflight = InflightGuard {
                        deduper: Arc::clone(&deduper_task),
                        key: key.clone(),
                    };
                    if !wait_for_file_complete(path_buf.clone()).await {
                        return;
                    }
                    let meta = match tokio::fs::metadata(&path_buf).await {
                        Ok(m) => m,
                        Err(_) => return,
                    };
                    let mtime = mtime_millis(&meta);
                    let size = meta.len();

                    let name = path_buf
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let (nsfw_tags, host) = match weak_state.upgrade() {
                        Some(s) => {
                            let gs = s.lock().unwrap();
                            (gs.settings.nsfw_tags.clone(), gs.host.clone())
                        }
                        None => return,
                    };
                    let (judged, (w, h)) = {
                        let path_buf = path_buf.clone();
                        let name = name.clone();
                        tokio::task::spawn_blocking(move || {
                            let j = judge_live_file(&nsfw_tags, host.as_deref(), &path_buf, &name);
                            let dims = image::image_dimensions(&path_buf)
                                .map(|(w, h)| (Some(w), Some(h)))
                                .unwrap_or((None, None));
                            (j, dims)
                        })
                        .await
                        .unwrap_or((true, (None, None)))
                    };

                    if !deduper_task.lock().unwrap().should_emit(&key, mtime, size) {
                        return;
                    }

                    let path = path_buf.to_string_lossy().replace('\\', "/");
                    log::debug!(
                        "Live feed event ready: {} (nsfw={}, {} subscribers)",
                        path,
                        judged,
                        tx.receiver_count()
                    );
                    let _ = tx.send(FeedEvent {
                        folder: root,
                        path,
                        name,
                        mtime,
                        w,
                        h,
                        nsfw: judged,
                    });
                });
            }
        },
        notify::Config::default(),
    ) {
        Ok(w) => w,
        Err(e) => {
            log::warn!("Failed to create feed watcher: {}", e);
            return None;
        }
    };

    let watch_target: String = if std::path::MAIN_SEPARATOR == '\\' {
        folder_norm.replace('/', "\\")
    } else {
        folder_norm.to_string()
    };
    if let Err(e) = watcher.watch(Path::new(&watch_target), RecursiveMode::Recursive) {
        log::warn!("Failed to watch feed folder {}: {}", watch_target, e);
        return None;
    }
    log::info!("Live feed watching {} (recursive)", watch_target);

    let mut gs = state.lock().unwrap();
    match gs.feed_watchers.entry(folder_norm.to_string()) {
        std::collections::hash_map::Entry::Occupied(mut e) => e.get_mut().subscribers += 1,
        std::collections::hash_map::Entry::Vacant(e) => {
            e.insert(FeedWatch {
                watcher,
                subscribers: 1,
            });
        }
    }
    Some(claim())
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

const CANONICALIZE_REMOTE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(400);

fn is_device_namespace_path(path: &Path) -> bool {
    let raw_str = path.to_string_lossy();
    let has_backslash = raw_str.contains('\\');
    let raw = raw_str.replace('\\', "/");
    let trimmed = raw.trim_start_matches('/');
    let trimmed_lower = trimmed.to_ascii_lowercase();

    let is_nt_object_name = trimmed == "??"
        || trimmed.starts_with("??/")
        || trimmed_lower == "device"
        || trimmed_lower.starts_with("device/")
        || trimmed_lower == "dosdevices"
        || trimmed_lower.starts_with("dosdevices/");

    // On Windows, `/device/...`, `//device/...`, `///device/...`, `\Device\...`, etc. are all
    // NT object / device-namespace paths. On non-Windows (POSIX), a single leading `/` like
    // `/device/photos` is a valid local directory, whereas `//device/...`, `///...`, or
    // backslash-prefixed `\Device\...` / `\??\...` are Windows device-namespace forms.
    if raw.starts_with('/')
        && is_nt_object_name
        && (cfg!(windows) || raw.starts_with("//") || has_backslash)
    {
        return true;
    }

    if !raw.starts_with("//") {
        return false;
    }
    if trimmed == "." || trimmed.starts_with("./") || trimmed == "?" {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix("?/") {
        if raw.starts_with("///") {
            return true;
        }
        let b = rest.as_bytes();
        let is_ascii_drive = b.len() >= 2
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b.len() == 2 || b[2] == b'/');
        let is_unc = rest.eq_ignore_ascii_case("UNC")
            || rest
                .get(..4)
                .is_some_and(|p| p.eq_ignore_ascii_case("UNC/"));
        return !is_ascii_drive && !is_unc;
    }
    false
}

fn is_unc_like_path(path: &Path) -> bool {
    if is_device_namespace_path(path) {
        return true;
    }
    let raw = path.to_string_lossy().replace('\\', "/");
    if raw.starts_with("///") {
        return true;
    }
    if raw
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("//?/unc"))
        && (raw.len() == 7 || raw.as_bytes()[7] == b'/')
    {
        return true;
    }
    comfy_core::normalize_path(&raw).starts_with("//")
}

fn unc_server_share(path: &Path) -> Option<(String, String)> {
    if is_device_namespace_path(path) {
        return None;
    }
    let norm = comfy_core::normalize_path(&path.to_string_lossy());
    let rest = norm.strip_prefix("//")?;
    let mut parts = rest.split('/');
    let server = parts.next().filter(|s| !s.is_empty())?;
    let share = parts.next().filter(|s| !s.is_empty())?;
    Some((server.to_ascii_lowercase(), share.to_ascii_lowercase()))
}

fn safe_normalized_unc_fallback(root: &str) -> Option<PathBuf> {
    let p = Path::new(root);
    if is_device_namespace_path(p) || unc_server_share(p).is_none() {
        return None;
    }
    let norm = comfy_core::normalize_folder_scope(root);
    let rest = norm.strip_prefix("//")?;
    if cfg!(windows) {
        Some(PathBuf::from(format!(
            r"\\?\UNC\{}",
            rest.replace('/', r"\")
        )))
    } else {
        Some(PathBuf::from(norm))
    }
}

fn canonicalize_root_blocking(path: &Path) -> Option<PathBuf> {
    if is_device_namespace_path(path) {
        return None;
    }
    path.canonicalize().ok()
}

fn passes_lexical_root_precheck(path: &Path, resolved_roots: &[PathBuf]) -> bool {
    if resolved_roots.is_empty() {
        return false;
    }
    if is_device_namespace_path(path) {
        let norm_target = comfy_core::normalize_path(&path.to_string_lossy());
        return resolved_roots.iter().any(|r| {
            if !is_device_namespace_path(r) {
                return false;
            }
            let norm_root = comfy_core::normalize_path(&r.to_string_lossy());
            let trimmed_root = norm_root.trim_end_matches('/');
            !trimmed_root.is_empty()
                && (norm_target == norm_root
                    || norm_target.starts_with(&format!("{trimmed_root}/")))
        });
    }
    if is_unc_like_path(path) {
        let Some(target_share) = unc_server_share(path) else {
            return false;
        };
        return resolved_roots
            .iter()
            .filter_map(|r| unc_server_share(r))
            .any(|root_share| root_share == target_share);
    }
    true
}

fn resolve_roots_with_map<'a>(
    roots: impl Iterator<Item = &'a String>,
    prev: Option<&AuthorizedRoots>,
) -> (Vec<PathBuf>, HashMap<String, PathBuf>) {
    let keys: Vec<String> = roots.cloned().collect();
    let mut resolved_by_key: HashMap<String, PathBuf> = HashMap::new();
    let mut remote_rxs: Vec<(String, std::sync::mpsc::Receiver<Option<PathBuf>>)> = Vec::new();
    let mut seen_keys = HashSet::new();

    for key in &keys {
        if !seen_keys.insert(key.clone()) {
            continue;
        }
        let p = Path::new(key);
        if is_device_namespace_path(p) {
            continue;
        }
        if is_unc_like_path(p) {
            let key_clone = key.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(canonicalize_root_blocking(Path::new(&key_clone)));
            });
            remote_rxs.push((key.clone(), rx));
        } else if let Some(canon) = canonicalize_root_blocking(p) {
            resolved_by_key.insert(key.clone(), canon);
        }
    }

    if !remote_rxs.is_empty() {
        let deadline = std::time::Instant::now() + CANONICALIZE_REMOTE_TIMEOUT;
        for (key, rx) in remote_rxs {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            match rx.recv_timeout(remaining) {
                Ok(Some(canon)) => {
                    resolved_by_key.insert(key, canon);
                }
                Ok(None) => {}
                Err(_) => {
                    if let Some(fallback) = prev
                        .and_then(|p| p.resolved_by_key.get(&key).cloned())
                        .or_else(|| safe_normalized_unc_fallback(&key))
                    {
                        resolved_by_key.insert(key, fallback);
                    }
                }
            }
        }
    }

    let mut resolved = Vec::new();
    let mut seen_paths = HashSet::new();
    for key in &keys {
        if let Some(p) = resolved_by_key.get(key) {
            if seen_paths.insert(p.clone()) {
                resolved.push(p.clone());
            }
        }
    }
    (resolved, resolved_by_key)
}

async fn resolve_roots_async_with<F>(
    keys: &[String],
    prev: Option<&AuthorizedRoots>,
    remote_timeout: std::time::Duration,
    canonicalize_fn: F,
) -> (Vec<PathBuf>, HashMap<String, PathBuf>)
where
    F: Fn(&Path) -> Option<PathBuf> + Send + Sync + Clone + 'static,
{
    let mut unique_keys = Vec::new();
    let mut seen = HashSet::new();
    for key in keys {
        if seen.insert(key.clone()) {
            unique_keys.push(key.clone());
        }
    }

    let prev_map = prev.map(|p| p.resolved_by_key.clone()).unwrap_or_default();
    let futs = unique_keys.into_iter().map(|key| {
        let canon_fn = canonicalize_fn.clone();
        let prev_entry = prev_map.get(&key).cloned();
        async move {
            let p = Path::new(&key);
            if is_device_namespace_path(p) {
                return (key, None);
            }
            let is_remote = is_unc_like_path(p);
            let key_for_task = key.clone();
            let resolved = if is_remote {
                // Run blocking remote/SMB `canonicalize()` on a detached OS thread rather than
                // Tokio's `spawn_blocking` pool so `Runtime::drop` never stalls 21s on shutdown.
                let (tx, rx) = oneshot::channel();
                std::thread::spawn(move || {
                    let _ = tx.send(canon_fn(Path::new(&key_for_task)));
                });
                match tokio::time::timeout(remote_timeout, rx).await {
                    Ok(Ok(res)) => res,
                    Ok(Err(_)) | Err(_) => {
                        prev_entry.or_else(|| safe_normalized_unc_fallback(&key))
                    }
                }
            } else {
                tokio::task::spawn_blocking(move || canon_fn(Path::new(&key_for_task)))
                    .await
                    .ok()
                    .flatten()
            };
            (key, resolved)
        }
    });

    let results = futures_util::future::join_all(futs).await;
    let mut resolved_by_key = HashMap::new();
    for (key, res) in results {
        if let Some(path) = res {
            resolved_by_key.insert(key, path);
        }
    }

    let mut resolved = Vec::new();
    let mut seen_paths = HashSet::new();
    for key in keys {
        if let Some(p) = resolved_by_key.get(key) {
            if seen_paths.insert(p.clone()) {
                resolved.push(p.clone());
            }
        }
    }
    (resolved, resolved_by_key)
}

async fn ensure_roots_async(state: &SharedState) -> Vec<PathBuf> {
    let (next_keys, prev_roots) = {
        let gs = state.lock().unwrap();
        let next_keys: Vec<String> = gs
            .settings
            .authorized_folders
            .iter()
            .chain(gs.state.recent_folders.iter())
            .cloned()
            .collect();
        if gs.authorized_roots.source_keys == next_keys {
            return gs.authorized_roots.resolved.clone();
        }
        (next_keys, gs.authorized_roots.clone())
    };

    let (resolved, resolved_by_key) = resolve_roots_async_with(
        &next_keys,
        Some(&prev_roots),
        CANONICALIZE_REMOTE_TIMEOUT,
        canonicalize_root_blocking,
    )
    .await;

    let mut gs = state.lock().unwrap();
    let current_keys: Vec<String> = gs
        .settings
        .authorized_folders
        .iter()
        .chain(gs.state.recent_folders.iter())
        .cloned()
        .collect();
    if current_keys == next_keys {
        gs.authorized_roots
            .apply_resolved(next_keys, resolved.clone(), resolved_by_key);
    }
    resolved
}

/// Resolve and canonicalize a list of folder root strings once.
pub fn resolve_roots<'a>(roots: impl Iterator<Item = &'a String>) -> Vec<PathBuf> {
    resolve_roots_with_map(roots, None).0
}

/// Check whether `path` lies under any already-canonicalized root in `resolved_roots`.
pub fn is_under_resolved_roots(path: &Path, resolved_roots: &[PathBuf]) -> bool {
    if !passes_lexical_root_precheck(path, resolved_roots) {
        return false;
    }
    let target = if is_unc_like_path(path) {
        let p = path.to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(p.canonicalize().ok());
        });
        let Ok(Some(t)) = rx.recv_timeout(CANONICALIZE_REMOTE_TIMEOUT) else {
            return false;
        };
        t
    } else {
        let Ok(t) = path.canonicalize() else {
            return false;
        };
        t
    };
    resolved_roots.iter().any(|r| target.starts_with(r))
}

/// Check whether `path` lies under any root string (prefer `is_under_resolved_roots` on hot paths).
pub fn is_under_roots<'a>(path: &Path, roots: impl Iterator<Item = &'a String>) -> bool {
    let resolved = resolve_roots(roots);
    is_under_resolved_roots(path, &resolved)
}

async fn authorize_path(path: PathBuf, resolved_roots: Vec<PathBuf>) -> bool {
    if !passes_lexical_root_precheck(&path, &resolved_roots) {
        return false;
    }
    if is_unc_like_path(&path) {
        let (tx, rx) = oneshot::channel();
        std::thread::spawn(move || {
            let ok = path
                .canonicalize()
                .ok()
                .is_some_and(|target| resolved_roots.iter().any(|r| target.starts_with(r)));
            let _ = tx.send(ok);
        });
        return tokio::time::timeout(CANONICALIZE_REMOTE_TIMEOUT, rx)
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or(false);
    }
    tokio::task::spawn_blocking(move || is_under_resolved_roots(&path, &resolved_roots))
        .await
        .unwrap_or(false)
}

fn authorize_path_blocking(path: &Path, resolved_roots: &[PathBuf]) -> bool {
    if !passes_lexical_root_precheck(path, resolved_roots) {
        return false;
    }
    if is_unc_like_path(path) {
        let path = path.to_path_buf();
        let roots = resolved_roots.to_vec();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(is_under_resolved_roots(&path, &roots));
        });
        return rx
            .recv_timeout(CANONICALIZE_REMOTE_TIMEOUT)
            .unwrap_or(false);
    }
    is_under_resolved_roots(path, resolved_roots)
}

const LOCAL_NAME_SUFFIXES: [&str; 7] = [
    ".local",
    ".lan",
    ".home",
    ".home.arpa",
    ".internal",
    ".localdomain",
    ".ts.net",
];

pub fn host_allowed(host: Option<&str>, local_only: bool) -> bool {
    let Some(host) = host else { return true };
    let host = host.trim().to_ascii_lowercase();
    let name = if let Some(rest) = host.strip_prefix('[') {
        match rest.split_once(']') {
            Some((addr, suffix)) => {
                let valid_suffix = suffix.is_empty()
                    || suffix
                        .strip_prefix(':')
                        .is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
                if !valid_suffix {
                    return false;
                }
                addr.to_string()
            }
            None => return false,
        }
    } else {
        match host.rsplit_once(':') {
            Some((name, port)) if port.chars().all(|c| c.is_ascii_digit()) => name.to_string(),
            Some(_) => return false,
            None => host.clone(),
        }
    };
    let name = name.trim_end_matches('.');
    if let Ok(ip) = name.parse::<std::net::IpAddr>() {
        return !local_only || ip.is_loopback();
    }
    if name == "localhost" || name.ends_with(".localhost") || name.ends_with(".ts.net") {
        return true;
    }
    !local_only
        && !name.is_empty()
        && (!name.contains('.') || LOCAL_NAME_SUFFIXES.iter().any(|s| name.ends_with(s)))
}

async fn host_guard(
    local_only: bool,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let host = req
        .headers()
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    if !host_allowed(host.as_deref(), local_only) {
        log::warn!("Mobile server: refused a request for host {:?}", host);
        return (StatusCode::FORBIDDEN, "Unknown host").into_response();
    }
    next.run(req).await
}

/// Wrap `app` with the DNS-rebinding `Host` header check outermost.
pub fn behind_host_guard(app: Router, local_only: bool) -> Router {
    app.layer(axum::middleware::from_fn(
        move |req: axum::extract::Request, next: axum::middleware::Next| {
            host_guard(local_only, req, next)
        },
    ))
}

pub fn router(shared_state: SharedState) -> Router {
    Router::new()
        .route("/", get(root_handler))
        .route("/api/state", get(get_state_handler))
        .route("/api/subfolders", get(get_subfolders_handler))
        .route("/api/images", get(get_images_handler))
        .route("/api/image", get(get_image_handler))
        .route("/api/info", get(get_info_handler))
        .route("/api/thumb", get(get_thumb_handler))
        .route("/api/feed", get(get_feed_handler))
        .route("/api/action", post(post_action_handler))
        .with_state(shared_state)
}

/// Dev harness (`--bin mobile-bench`): standalone server without login.
pub fn run_bench(folder: String, port: u16, html: Option<PathBuf>) {
    if let Some(h) = html {
        let _ = BENCH_HTML.set(h);
    }
    let state: SharedState = Arc::new(Mutex::new(GlobalMobileState::new(
        MobileServerSettings {
            enabled: true,
            port,
            local_only: true,
            authorized_folders: vec![folder.clone()],
            nsfw_tags: Vec::new(),
        },
        MobileState {
            recent_folders: Vec::new(),
            authorized_folders: vec![folder],
        },
        None,
    )));
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    if let Err(e) = rt.block_on(serve(state, None)) {
        log::error!("Bench server failed: {}", e);
    }
}

static BENCH_HTML: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

async fn root_handler(State(state): State<SharedState>) -> Html<Cow<'static, str>> {
    if let Some(page) = BENCH_HTML
        .get()
        .and_then(|p| std::fs::read_to_string(p).ok())
    {
        return Html(page.into());
    }
    let html = state.lock().unwrap().index_html.clone();
    Html(html)
}

async fn get_state_handler(State(state): State<SharedState>) -> Json<MobileState> {
    let gs = state.lock().unwrap();
    Json(gs.state.clone())
}

async fn get_subfolders_handler(
    State(state): State<SharedState>,
    Query(query): Query<SubfoldersQuery>,
) -> impl IntoResponse {
    let path_buf = PathBuf::from(&query.path);
    let resolved_roots = ensure_roots_async(&state).await;
    if !authorize_path(path_buf.clone(), resolved_roots).await {
        log::warn!("Access denied for subfolders: {:?}", path_buf);
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }

    let res = tokio::task::spawn_blocking(move || {
        let mut folders = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&path_buf) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    let name = p
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    if !name.starts_with('.') {
                        folders.push(serde_json::json!({
                            "path": p.to_string_lossy(),
                            "name": name
                        }));
                    }
                }
            }
        }
        let is_bucket =
            |v: &serde_json::Value| bucket_kind(v["name"].as_str().unwrap_or("")).is_some();
        folders.sort_by(|a, b| {
            is_bucket(a).cmp(&is_bucket(b)).then_with(|| {
                a["name"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(b["name"].as_str().unwrap_or(""))
            })
        });
        folders
    })
    .await;

    match res {
        Ok(folders) => Json(folders).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

fn filter_entries_by_query(
    entries: &[ImageEntry],
    raw_q: &str,
    folder: &str,
    host: Option<&dyn FeedHost>,
) -> Vec<ImageEntry> {
    let mut pos_terms = Vec::new();
    let mut neg_terms = Vec::new();
    for part in raw_q.split(',') {
        let t = part.trim().to_lowercase();
        if t.is_empty() {
            continue;
        }
        if let Some(neg) = t.strip_prefix('-') {
            let neg = neg.trim();
            if !neg.is_empty() {
                neg_terms.push(neg.to_string());
            }
        } else {
            pos_terms.push(t);
        }
    }
    if pos_terms.is_empty() && neg_terms.is_empty() {
        return entries.to_vec();
    }

    let mut indexed = HashMap::new();
    if let Some(h) = host {
        let scope = comfy_core::normalize_folder_scope(folder);
        for (p, prompt) in h.folder_prompts(&scope) {
            let base = Path::new(&p)
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if !base.is_empty() {
                indexed.insert(base, prompt.map(|s| s.to_lowercase()));
            }
        }
    }

    entries
        .par_iter()
        .filter_map(|entry| {
            let lower_name = entry.name.to_lowercase();
            // Short-circuit: a negative match in the filename always excludes the entry.
            if neg_terms.iter().any(|t| lower_name.contains(t)) {
                return None;
            }
            // Short-circuit: if there are no negative terms and all positive terms match the
            // filename, avoid any metadata read from disk.
            if neg_terms.is_empty() && pos_terms.iter().all(|t| lower_name.contains(t)) {
                return Some(entry.clone());
            }

            let prompt_lower = if let Some(p) = indexed.get(&lower_name) {
                p.clone()
            } else if let Some(h) = host {
                h.read_metadata(Path::new(&entry.path))
                    .ok()
                    .and_then(|m| m.prompt)
                    .map(|s| s.to_lowercase())
            } else {
                None
            };
            let p_str = prompt_lower.as_deref().unwrap_or("");
            let matches_pos = pos_terms
                .iter()
                .all(|t| lower_name.contains(t) || p_str.contains(t));
            let matches_neg = neg_terms
                .iter()
                .any(|t| lower_name.contains(t) || p_str.contains(t));
            if matches_pos && !matches_neg {
                Some(entry.clone())
            } else {
                None
            }
        })
        .collect()
}

async fn get_images_handler(
    State(state): State<SharedState>,
    Query(query): Query<ImagesQuery>,
) -> impl IntoResponse {
    let folder = query.folder.clone();

    let resolved_roots = ensure_roots_async(&state).await;
    let (nsfw_tags, host) = {
        let gs = state.lock().unwrap();
        (gs.settings.nsfw_tags.clone(), gs.host.clone())
    };
    if !authorize_path(PathBuf::from(&folder), resolved_roots).await {
        log::warn!("Access denied for images: {:?}", folder);
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }

    let sfw_mode = truthy(&query.sfw);
    let order = Order::parse(query.sort.as_deref());
    let tail = truthy(&query.tail);
    let limit = query.limit.unwrap_or(DEFAULT_PAGE).min(MAX_PAGE);
    let offset_req = query.offset.unwrap_or(0);
    let locate = query.locate.clone();
    let after = query.after.clone();
    let before = query.before.clone();
    let search_q = query.q.clone().unwrap_or_default();

    let sfw_key = sfw_mode.then(|| {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        nsfw_tags.hash(&mut h);
        h.finish()
    });

    let page = tokio::task::spawn_blocking(move || {
        let host_for_sfw = host.clone();
        let (listing, base_index) =
            cached_listing(&folder, order, sfw_key, host.as_deref(), || {
                if !sfw_mode {
                    return None;
                }
                let matcher = NsfwMatcher::new(&nsfw_tags);
                if matcher.is_empty() {
                    return None;
                }
                let mut indexed = HashMap::new();
                if let Some(host) = &host_for_sfw {
                    let scope = comfy_core::normalize_folder_scope(&folder);
                    for (p, prompt) in host.folder_prompts(&scope) {
                        let base = Path::new(&p)
                            .file_name()
                            .map(|n| n.to_string_lossy().to_lowercase())
                            .unwrap_or_default();
                        if !base.is_empty() {
                            indexed.insert(base, prompt);
                        }
                    }
                }
                Some(SfwCtx { matcher, indexed })
            });

        let filtered_entries: Cow<'_, [ImageEntry]> = if search_q.trim().is_empty() {
            Cow::Borrowed(&listing.entries)
        } else {
            Cow::Owned(filter_entries_by_query(
                &listing.entries,
                &search_q,
                &folder,
                host.as_deref(),
            ))
        };
        let filtered_index: Cow<'_, HashMap<String, usize>> = if search_q.trim().is_empty() {
            Cow::Borrowed(&base_index)
        } else {
            Cow::Owned(
                filtered_entries
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (path_key(&e.path), i))
                    .collect(),
            )
        };

        let total = filtered_entries.len();

        let find = |want: &str| filtered_index.get(&path_key(want)).copied();
        let locate_index = locate.as_deref().and_then(find);
        let after_index = after.as_deref().and_then(find);
        let before_index = before.as_deref().and_then(find);

        let (offset, end) = if tail {
            (total.saturating_sub(limit), total)
        } else if let Some(i) = locate_index {
            let o = i.saturating_sub(2);
            (o, o.saturating_add(limit).min(total))
        } else if let Some(i) = after_index {
            let o = (i + 1).min(total);
            (o, o.saturating_add(limit).min(total))
        } else if let Some(i) = before_index {
            let e = i.min(total);
            (e.saturating_sub(limit), e)
        } else {
            let o = offset_req.min(total);
            (o, o.saturating_add(limit).min(total))
        };

        let asked_for_anchor = after.is_some() || before.is_some();
        ImagesPage {
            total,
            offset,
            images: with_dimensions(&filtered_entries[offset..end]),
            locate_index,
            has_more: end < total,
            anchor_found: !asked_for_anchor || after_index.is_some() || before_index.is_some(),
            hidden_nsfw: listing.hidden_nsfw,
            hidden_unknown: listing.hidden_unknown,
        }
    })
    .await;

    match page {
        Ok(page) => Json(page).into_response(),
        Err(e) => {
            log::error!("Failed to list images: {}", e);
            (StatusCode::INTERNAL_SERVER_ERROR, "Failed to list folder").into_response()
        }
    }
}

async fn get_info_handler(
    State(state): State<SharedState>,
    Query(query): Query<InfoQuery>,
) -> Response {
    let path_buf = PathBuf::from(&query.path);
    let resolved_roots = ensure_roots_async(&state).await;
    let host = { state.lock().unwrap().host.clone() };
    if !authorize_path(path_buf.clone(), resolved_roots).await {
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }

    let res = tokio::task::spawn_blocking(move || {
        let mut meta = host
            .as_ref()
            .and_then(|h| h.read_metadata(&path_buf).ok())
            .unwrap_or_default();
        if meta.prompt.is_none() {
            if let (Some(h), Some(parent), Some(fname)) = (
                host.as_ref(),
                path_buf.parent().map(|p| p.to_string_lossy().to_string()),
                path_buf
                    .file_name()
                    .map(|n| n.to_string_lossy().to_lowercase()),
            ) {
                let scope = comfy_core::normalize_folder_scope(&parent);
                for (p, indexed_prompt) in h.folder_prompts(&scope) {
                    let base = Path::new(&p)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    if base == fname && indexed_prompt.is_some() {
                        meta.prompt = indexed_prompt;
                        break;
                    }
                }
            }
        }
        let (w, h) = image::image_dimensions(&path_buf)
            .map(|(w, h)| (Some(w), Some(h)))
            .unwrap_or((None, None));
        ImageInfoResponse {
            prompt: meta.prompt,
            enhanced_prompt: meta.enhanced_prompt,
            negative_prompt: meta.negative_prompt,
            steps: meta.steps,
            sampler: meta.sampler,
            cfg: meta.cfg,
            seed: meta.seed,
            model: meta.model,
            w,
            h,
        }
    })
    .await;

    match res {
        Ok(info) => Json(info).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// Sanitize a filename for an HTTP `Content-Disposition` `filename="..."` fallback so control
/// characters (`\r`, `\n`, `\0`, etc.), quotes, backslashes, and semicolons can never cause header
/// errors or injection.
pub fn sanitize_header_filename(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() && !matches!(c, '"' | '\\' | ';') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

async fn get_image_handler(
    State(state): State<SharedState>,
    Query(query): Query<ImageQuery>,
) -> Response {
    let path_buf = PathBuf::from(&query.path);
    let resolved_roots = ensure_roots_async(&state).await;
    if !authorize_path(path_buf.clone(), resolved_roots).await {
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }

    let file = match tokio::fs::File::open(&path_buf).await {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return (StatusCode::NOT_FOUND, "Image not found").into_response()
        }
        Err(_) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to read image").into_response()
        }
    };

    let len_opt = file.metadata().await.ok().map(|m| m.len());
    let lower_path = query.path.to_lowercase();
    let mime = if lower_path.ends_with(".png") {
        "image/png"
    } else if lower_path.ends_with(".webp") {
        "image/webp"
    } else {
        "image/jpeg"
    };

    let mut builder = Response::builder().header(axum::http::header::CONTENT_TYPE, mime);
    if let Some(len) = len_opt {
        builder = builder.header(axum::http::header::CONTENT_LENGTH, len.to_string());
    }
    if truthy(&query.dl) {
        let name = path_buf
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "image".into());
        let encoded: String =
            percent_encoding::utf8_percent_encode(&name, percent_encoding::NON_ALPHANUMERIC)
                .to_string();
        let ascii = sanitize_header_filename(&name);
        builder = builder.header(
            axum::http::header::CONTENT_DISPOSITION,
            format!(
                "attachment; filename=\"{}\"; filename*=UTF-8''{}",
                ascii, encoded
            ),
        );
    }

    let stream = ReaderStream::new(file);
    builder.body(Body::from_stream(stream)).unwrap_or_else(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to build response",
        )
            .into_response()
    })
}

const THUMB_SIZE: u32 = 384;

fn thumb_permits() -> &'static tokio::sync::Semaphore {
    static PERMITS: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    PERMITS.get_or_init(|| tokio::sync::Semaphore::new(4))
}

async fn get_thumb_handler(
    State(state): State<SharedState>,
    Query(query): Query<ThumbQuery>,
) -> Response {
    let resolved_roots = ensure_roots_async(&state).await;
    let host = { state.lock().unwrap().host.clone() };
    if !authorize_path(PathBuf::from(&query.path), resolved_roots).await {
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }

    let Some(host) = host else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Server host not available",
        )
            .into_response();
    };

    let Ok(_permit) = thumb_permits().acquire().await else {
        return (StatusCode::SERVICE_UNAVAILABLE, "Shutting down").into_response();
    };
    let path = query.path.clone();
    let size = query.size.unwrap_or(THUMB_SIZE).clamp(64, 2048);
    let data = tokio::task::spawn_blocking(move || {
        host.thumbnail_file(&path, size)
            .and_then(|p| std::fs::read(p).map_err(|e| e.to_string()))
    })
    .await;

    match data {
        Ok(Ok(bytes)) => Response::builder()
            .header(axum::http::header::CONTENT_TYPE, "image/jpeg")
            .header(
                axum::http::header::CACHE_CONTROL,
                "private, max-age=31536000, immutable",
            )
            .body(Body::from(bytes))
            .unwrap_or_else(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to build response",
                )
                    .into_response()
            }),
        Ok(Err(e)) => {
            log::warn!("Thumbnail failed for {:?}: {}", query.path, e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to make thumbnail",
            )
                .into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

fn with_dimensions(entries: &[ImageEntry]) -> Vec<ImageEntry> {
    entries
        .par_iter()
        .map(|e| {
            let (w, h) = match image::image_dimensions(&e.path) {
                Ok((w, h)) => (Some(w), Some(h)),
                Err(_) => (None, None),
            };
            ImageEntry { w, h, ..e.clone() }
        })
        .collect()
}

fn as_listed(folder: &str, path_norm: &str, root_norm: &str) -> String {
    let rel = strip_root(path_norm, root_norm);
    if rel.len() == path_norm.len() {
        return path_norm.to_string();
    }
    let rel = if std::path::MAIN_SEPARATOR == '\\' {
        rel.replace('/', "\\")
    } else {
        rel.to_string()
    };
    Path::new(folder).join(rel).to_string_lossy().to_string()
}

async fn get_feed_handler(
    State(state): State<SharedState>,
    Query(query): Query<FeedQuery>,
) -> impl IntoResponse {
    let folder = query.folder.clone();
    let resolved_roots = ensure_roots_async(&state).await;
    if !authorize_path(PathBuf::from(&folder), resolved_roots).await {
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }

    let normalized = normalize_folder_key(&folder);
    let Some(subscription) = acquire_feed_watcher(&state, &normalized) else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to watch folder").into_response();
    };
    let sfw_mode = truthy(&query.sfw);
    let rx = { state.lock().unwrap().feed_tx.subscribe() };

    let stream = BroadcastStream::new(rx).filter_map(move |res| match res {
        Ok(ev) if ev.folder == subscription.folder => {
            if sfw_mode && ev.nsfw {
                return None;
            }
            let path = as_listed(&folder, &ev.path, &ev.folder);
            let ev = FeedEvent { path, ..ev };
            match Event::default().event("new-image").json_data(&ev) {
                Ok(e) => Some(Ok::<Event, Infallible>(e)),
                Err(_) => None,
            }
        }
        Err(tokio_stream::wrappers::errors::BroadcastStreamRecvError::Lagged(n)) => {
            log::warn!("Live feed subscriber lagged, {} event(s) dropped", n);
            None
        }
        _ => None,
    });

    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

fn bucket_kind(folder_name: &str) -> Option<&'static str> {
    match folder_name.to_ascii_lowercase().as_str() {
        "_keep" => Some("keep"),
        "_trash" => Some("trash"),
        _ => None,
    }
}

fn in_bucket(p: &Path) -> Option<(&'static str, PathBuf)> {
    let bucket = p.parent()?;
    let kind = bucket_kind(&bucket.file_name()?.to_string_lossy())?;
    Some((kind, bucket.parent()?.to_path_buf()))
}

fn moved_to(original: &Path, action: Option<&str>) -> Result<PathBuf, String> {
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

fn apply_action_inner(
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

async fn post_action_handler(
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tower::ServiceExt;

    struct DiskTestHost {
        prompts: HashMap<String, Option<String>>,
    }

    impl DiskTestHost {
        fn new() -> Self {
            Self {
                prompts: HashMap::new(),
            }
        }
        fn with_prompts(prompts: HashMap<String, Option<String>>) -> Self {
            Self { prompts }
        }
    }

    fn unique_dest_test(dir: &Path, file_name: &std::ffi::OsStr) -> PathBuf {
        let candidate = dir.join(file_name);
        if !candidate.exists() {
            return candidate;
        }
        let name = Path::new(file_name);
        let stem = name
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let ext = name.extension().map(|e| e.to_string_lossy().to_string());
        (1..)
            .map(|i| match &ext {
                Some(e) => dir.join(format!("{}_{}.{}", stem, i, e)),
                None => dir.join(format!("{}_{}", stem, i)),
            })
            .find(|c| !c.exists())
            .unwrap()
    }

    fn move_into_bucket_test(dir: &Path, src: &Path) -> Result<PathBuf, String> {
        let name = src.file_name().ok_or("Invalid filename")?;
        let dest = dir.join(name);
        if dest.exists() {
            fs::rename(&dest, unique_dest_test(dir, name)).map_err(|e| e.to_string())?;
        }
        fs::rename(src, &dest).map_err(|e| e.to_string())?;
        Ok(dest)
    }

    impl FeedHost for DiskTestHost {
        fn folder_prompts(&self, _folder: &str) -> HashMap<String, Option<String>> {
            self.prompts.clone()
        }
        fn keep(&self, path: &str) -> Result<Option<String>, String> {
            let p = Path::new(path);
            if !p.exists() {
                return Ok(None);
            }
            let dir = p.parent().ok_or("No parent")?.join("_Keep");
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let dest = move_into_bucket_test(&dir, p)?;
            Ok(Some(comfy_core::normalize_path(&dest.to_string_lossy())))
        }
        fn trash(&self, path: &str) -> Result<Option<String>, String> {
            let p = Path::new(path);
            if !p.exists() {
                return Ok(None);
            }
            let parent = p.parent().ok_or("No parent")?;
            let in_trash = parent
                .file_name()
                .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("_trash"));
            if in_trash {
                fs::remove_file(p).map_err(|e| e.to_string())?;
                return Ok(None);
            }
            let dir = parent.join("_Trash");
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let dest = move_into_bucket_test(&dir, p)?;
            Ok(Some(comfy_core::normalize_path(&dest.to_string_lossy())))
        }
        fn undo(&self, original: &str, current: &str) -> Result<String, String> {
            let src = Path::new(current);
            if !src.exists() {
                return Err("Source file for undo does not exist".to_string());
            }
            let mut dst = PathBuf::from(original);
            let parent = dst.parent().ok_or("No parent")?.to_path_buf();
            fs::create_dir_all(&parent).map_err(|e| e.to_string())?;
            if dst.exists() {
                let name = dst.file_name().ok_or("Invalid filename")?.to_os_string();
                dst = unique_dest_test(&parent, &name);
            }
            fs::rename(src, &dst).map_err(|e| e.to_string())?;
            Ok(comfy_core::normalize_path(&dst.to_string_lossy()))
        }
        fn read_metadata(&self, path: &Path) -> Result<comfy_core::types::ImageMetadata, String> {
            // Read simple sidecar `<path>.prompt` for test metadata verification.
            let sidecar = PathBuf::from(format!("{}.prompt", path.display()));
            let prompt = fs::read_to_string(sidecar).ok();
            Ok(comfy_core::types::ImageMetadata {
                prompt,
                ..Default::default()
            })
        }
        fn thumbnail_file(&self, path: &str, _size: u32) -> Result<PathBuf, String> {
            let src = Path::new(path);
            if !src.exists() {
                return Err("File not found".to_string());
            }
            let thumb = src.with_extension("thumb.jpg");
            let img = image::open(src).map_err(|e| e.to_string())?;
            let rgb = image::DynamicImage::ImageRgb8(img.thumbnail(64, 64).to_rgb8());
            rgb.save_with_format(&thumb, image::ImageFormat::Jpeg)
                .map_err(|e| e.to_string())?;
            Ok(thumb)
        }
    }

    fn png(p: &Path, w: u32, h: u32) {
        image::RgbImage::new(w, h).save(p).unwrap();
    }

    fn test_server_state(folder: &Path) -> SharedState {
        let folder_norm = comfy_core::normalize_folder_scope(&folder.to_string_lossy());
        Arc::new(Mutex::new(GlobalMobileState::new(
            MobileServerSettings {
                enabled: true,
                port: 0,
                local_only: false,
                authorized_folders: vec![folder_norm.clone()],
                nsfw_tags: Vec::new(),
            },
            MobileState {
                recent_folders: Vec::new(),
                authorized_folders: vec![folder_norm],
            },
            Some(Arc::new(DiskTestHost::new())),
        )))
    }

    #[test]
    fn feed_image_ignores_the_watch_roots_own_path() {
        assert!(is_feed_image(
            Path::new("D:/AI/_comfy/output/a.png"),
            "D:/AI/_comfy/output"
        ));
        assert!(is_feed_image(
            Path::new("C:/Users/me/.comfy/out/a.png"),
            "C:/Users/me/.comfy/out"
        ));
        assert!(is_feed_image(
            Path::new(r"d:\AI\_comfy\output\a.png"),
            "D:/AI/_comfy/output"
        ));
    }

    #[test]
    fn feed_image_still_skips_buckets_below_the_root() {
        assert!(!is_feed_image(Path::new("D:/out/_Trash/a.png"), "D:/out"));
        assert!(!is_feed_image(Path::new("D:/out/_Keep/a.png"), "D:/out"));
        assert!(!is_feed_image(Path::new("D:/out/.cache/a.png"), "D:/out"));
        assert!(is_feed_image(Path::new("D:/out/batch1/a.png"), "D:/out"));
    }

    #[test]
    fn feed_image_requires_an_image_extension() {
        assert!(!is_feed_image(Path::new("D:/out/a.txt"), "D:/out"));
        assert!(!is_feed_image(Path::new("D:/out/a.png.tmp"), "D:/out"));
        assert!(is_feed_image(Path::new("D:/out/a.WEBP"), "D:/out"));
    }

    #[test]
    fn action_request_takes_one_path_or_a_batch() {
        let one: ActionRequest =
            serde_json::from_str(r#"{"path":"D:/o/a.png","action":"keep"}"#).unwrap();
        assert_eq!(one.path.as_deref(), Some("D:/o/a.png"));
        assert!(one.paths.is_none());

        let batch: ActionRequest = serde_json::from_str(
            r#"{"paths":["D:/o/a.png","D:/o/b.png"],"action":"undo","prevAction":"trash"}"#,
        )
        .unwrap();
        assert!(batch.path.is_none());
        assert_eq!(batch.paths.unwrap().len(), 2);
        assert_eq!(batch.prev_action.as_deref(), Some("trash"));
    }

    #[test]
    fn undo_looks_in_the_bucket_the_action_used() {
        let o = Path::new("D:/o/a.png");
        assert_eq!(
            moved_to(o, Some("keep")).unwrap(),
            Path::new("D:/o/_Keep/a.png")
        );
        assert_eq!(
            moved_to(o, Some("trash")).unwrap(),
            Path::new("D:/o/_Trash/a.png")
        );
        assert!(moved_to(o, None).is_err());
        assert!(moved_to(o, Some("skip")).is_err());
        assert_eq!(
            moved_to(Path::new("D:/o/_Trash/a.png"), Some("keep")).unwrap(),
            Path::new("D:/o/a.png")
        );
        assert_eq!(
            moved_to(Path::new("D:/o/_keep/a.png"), Some("trash")).unwrap(),
            Path::new("D:/o/_Trash/a.png")
        );
        assert!(moved_to(Path::new("D:/o/_Trash/a.png"), Some("trash")).is_err());
    }

    #[test]
    fn dimensions_are_read_for_the_served_slice() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.png");
        png(&a, 8, 12);
        let entry = |p: &Path| ImageEntry {
            path: p.to_string_lossy().to_string(),
            name: "x".into(),
            mtime: 0,
            w: None,
            h: None,
        };
        let out = with_dimensions(&[entry(&a), entry(&dir.path().join("missing.png"))]);
        assert_eq!((out[0].w, out[0].h), (Some(8), Some(12)));
        assert_eq!((out[1].w, out[1].h), (None, None));
        assert!(!serde_json::to_string(&out[1]).unwrap().contains("\"w\""));
    }

    #[test]
    fn batch_actions_move_files_and_undo_restores_them() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("out");
        fs::create_dir_all(&dir).unwrap();
        let file = |n: &str| {
            let p = dir.join(n);
            png(&p, 4, 4);
            p.to_string_lossy().to_string()
        };
        let (a, b, c) = (file("a.png"), file("b.png"), file("c.png"));
        let outside_dir = tempfile::tempdir().unwrap();
        let outside = outside_dir.path().join("outside.png");
        png(&outside, 4, 4);

        let state = test_server_state(&dir);
        let host = DiskTestHost::new();
        let roots = [dir.to_string_lossy().to_string()];
        let authorized = |p: &Path| is_under_roots(p, roots.iter());

        let r = apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![a.clone(), outside.to_string_lossy().to_string()],
            "trash",
            None,
        );
        assert_eq!(r.done, vec![a.clone()]);
        assert_eq!(r.failed.len(), 1);
        assert!(dir.join("_Trash/a.png").exists() && !dir.join("a.png").exists());
        assert!(outside.exists());

        let r = apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![b.clone(), c.clone()],
            "keep",
            None,
        );
        assert_eq!(r.done.len(), 2);
        assert!(r.failed.is_empty());

        let r = apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![b.clone(), c.clone()],
            "undo",
            Some("keep"),
        );
        assert_eq!(r.done.len(), 2);
        let r = apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![a.clone(), b.clone()],
            "undo",
            Some("trash"),
        );
        assert_eq!(r.done, vec![a.clone()]);
        assert_eq!(r.failed.len(), 1);
        for p in [&a, &b, &c] {
            assert!(Path::new(p).exists(), "{} back in place", p);
        }
    }

    #[test]
    fn bucket_review_restores_deletes_and_undoes() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("out");
        for b in ["_Trash", "_Keep"] {
            fs::create_dir_all(dir.join(b)).unwrap();
        }
        let file = |rel: &str| {
            let p = dir.join(rel);
            png(&p, 4, 4);
            p.to_string_lossy().to_string()
        };
        let (t1, t2, k1) = (
            file("_Trash/t1.png"),
            file("_Trash/t2.png"),
            file("_Keep/k1.png"),
        );
        let state = test_server_state(&dir);
        let host = DiskTestHost::new();
        let roots = [dir.to_string_lossy().to_string()];
        let authorized = |p: &Path| is_under_roots(p, roots.iter());

        assert_eq!(
            apply_batch(
                Some(&state),
                &authorized,
                &host,
                vec![t1.clone()],
                "keep",
                None
            )
            .done
            .len(),
            1
        );
        assert!(dir.join("t1.png").exists() && !dir.join("_Trash/t1.png").exists());
        assert_eq!(
            apply_batch(
                Some(&state),
                &authorized,
                &host,
                vec![t1.clone()],
                "undo",
                Some("keep")
            )
            .done
            .len(),
            1
        );
        assert!(dir.join("_Trash/t1.png").exists() && !dir.join("t1.png").exists());

        assert_eq!(
            apply_batch(
                Some(&state),
                &authorized,
                &host,
                vec![t2.clone()],
                "trash",
                None
            )
            .done
            .len(),
            1
        );
        assert!(!dir.join("_Trash/t2.png").exists());
        let r = apply_batch(
            Some(&state),
            &authorized,
            &host,
            vec![t2.clone()],
            "undo",
            Some("trash"),
        );
        assert!(r.done.is_empty() && r.failed[0].error.contains("permanently"));

        assert_eq!(
            apply_batch(
                Some(&state),
                &authorized,
                &host,
                vec![k1.clone()],
                "trash",
                None
            )
            .done
            .len(),
            1
        );
        assert!(
            dir.join("_Trash/k1.png").exists()
                && !dir.join("_Keep/_Trash").exists()
                && !dir.join("k1.png").exists()
        );
        assert_eq!(
            apply_batch(
                Some(&state),
                &authorized,
                &host,
                vec![k1.clone()],
                "undo",
                Some("trash")
            )
            .done
            .len(),
            1
        );
        assert!(dir.join("_Keep/k1.png").exists() && !dir.join("_Trash/k1.png").exists());

        assert_eq!(
            apply_batch(
                Some(&state),
                &authorized,
                &host,
                vec![k1.clone()],
                "keep",
                None
            )
            .done
            .len(),
            1
        );
        assert!(dir.join("_Keep/k1.png").exists() && !dir.join("_Keep/_Keep").exists());
    }

    #[test]
    fn undo_after_collision_rename_never_clobbers_existing_original() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("out");
        for b in ["_Trash", "_Keep"] {
            fs::create_dir_all(dir.join(b)).unwrap();
        }
        // Existing untouched original a.png in home + colliding _Trash/a.png
        let home_a = dir.join("a.png");
        let trash_a = dir.join("_Trash/a.png");
        png(&home_a, 10, 10);
        png(&trash_a, 2, 2);

        let state = test_server_state(&dir);
        let host = DiskTestHost::new();
        let roots = [dir.to_string_lossy().to_string()];
        let authorized = |p: &Path| is_under_roots(p, roots.iter());

        // 1. Keep _Trash/a.png -> collides with home/a.png, lands at home/a_1.png
        let t_str = trash_a.to_string_lossy().to_string();
        assert_eq!(
            apply_batch(
                Some(&state),
                &authorized,
                &host,
                vec![t_str.clone()],
                "keep",
                None
            )
            .done
            .len(),
            1
        );
        assert!(home_a.exists());
        assert!(dir.join("a_1.png").exists());
        assert_eq!(image::image_dimensions(&home_a).unwrap(), (10, 10));

        // 2. Undo that keep -> MUST move a_1.png back to _Trash, leaving untouched 10x10 a.png alone!
        assert_eq!(
            apply_batch(
                Some(&state),
                &authorized,
                &host,
                vec![t_str],
                "undo",
                Some("keep")
            )
            .done
            .len(),
            1
        );
        assert!(home_a.exists());
        assert_eq!(image::image_dimensions(&home_a).unwrap(), (10, 10));
        assert!(!dir.join("a_1.png").exists());
        assert!(dir.join("_Trash/a_1.png").exists());

        // 3. Reviewing _Keep: trash _Keep/b.png while both b.png and _Trash/b.png already exist
        let home_b = dir.join("b.png");
        let trash_b = dir.join("_Trash/b.png");
        let keep_b = dir.join("_Keep/b.png");
        png(&home_b, 12, 12);
        png(&trash_b, 14, 14);
        png(&keep_b, 3, 3);
        let k_str = keep_b.to_string_lossy().to_string();

        assert_eq!(
            apply_batch(
                Some(&state),
                &authorized,
                &host,
                vec![k_str.clone()],
                "trash",
                None
            )
            .done
            .len(),
            1
        );
        assert!(!keep_b.exists());
        assert!(dir.join("_Trash/b_1.png").exists());
        assert_eq!(image::image_dimensions(&trash_b).unwrap(), (14, 14));

        // Undo -> MUST restore _Trash/b_1.png back to _Keep/b.png and leave _Trash/b.png untouched!
        assert_eq!(
            apply_batch(
                Some(&state),
                &authorized,
                &host,
                vec![k_str],
                "undo",
                Some("trash")
            )
            .done
            .len(),
            1
        );
        assert!(keep_b.exists());
        assert_eq!(image::image_dimensions(&keep_b).unwrap(), (3, 3));
        assert!(!dir.join("_Trash/b_1.png").exists());
        assert!(trash_b.exists());
        assert_eq!(image::image_dimensions(&trash_b).unwrap(), (14, 14));
    }

    #[test]
    fn undo_records_stays_synced_after_remove_and_rerecord_at_capacity() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("out");
        for b in ["_Trash", "_Keep"] {
            fs::create_dir_all(dir.join(b)).unwrap();
        }
        let home_target = dir.join("target.png");
        let trash_target = dir.join("_Trash/target.png");
        png(&home_target, 10, 10);
        png(&trash_target, 2, 2);

        let state = test_server_state(&dir);
        let host = DiskTestHost::new();
        let roots = [dir.to_string_lossy().to_string()];
        let authorized = |p: &Path| is_under_roots(p, roots.iter());
        let target_str = trash_target.to_string_lossy().to_string();

        // 1. Keep _Trash/target.png -> collides with home/target.png, lands at home/target_1.png.
        assert_eq!(
            apply_batch(
                Some(&state),
                &authorized,
                &host,
                vec![target_str.clone()],
                "keep",
                None
            )
            .done
            .len(),
            1
        );
        assert!(dir.join("target_1.png").exists());

        // 2. Undo -> removes key from UndoRecords (must also remove from order).
        assert_eq!(
            apply_batch(
                Some(&state),
                &authorized,
                &host,
                vec![target_str.clone()],
                "undo",
                Some("keep")
            )
            .done
            .len(),
            1
        );
        assert!(!dir.join("target_1.png").exists());
        assert_eq!(image::image_dimensions(&home_target).unwrap(), (10, 10));

        // 3. Recreate _Trash/target.png and keep again -> lands at home/target_1.png.
        png(&trash_target, 2, 2);
        assert_eq!(
            apply_batch(
                Some(&state),
                &authorized,
                &host,
                vec![target_str.clone()],
                "keep",
                None
            )
            .done
            .len(),
            1
        );
        assert!(dir.join("target_1.png").exists());

        // 4. Perform 511 unrelated keeps (total live entries = 512 == UNDO_RECORDS_CAP).
        let mut tiny_png = Vec::new();
        image::RgbImage::new(2, 2)
            .write_to(
                &mut std::io::Cursor::new(&mut tiny_png),
                image::ImageFormat::Png,
            )
            .unwrap();
        let unrelated: Vec<String> = (0..(UNDO_RECORDS_CAP - 1))
            .map(|i| {
                let p = dir.join(format!("x_{i}.png"));
                fs::write(&p, &tiny_png).unwrap();
                p.to_string_lossy().to_string()
            })
            .collect();
        assert_eq!(
            apply_batch(Some(&state), &authorized, &host, unrelated, "keep", None)
                .done
                .len(),
            UNDO_RECORDS_CAP - 1
        );
        {
            let gs = state.lock().unwrap();
            assert_eq!(gs.undo_records.map.len(), UNDO_RECORDS_CAP);
            assert_eq!(gs.undo_records.order.len(), UNDO_RECORDS_CAP);
        }

        // 5. Undo _Trash/target.png -> must still restore home/target_1.png and leave home/target.png untouched.
        assert_eq!(
            apply_batch(
                Some(&state),
                &authorized,
                &host,
                vec![target_str],
                "undo",
                Some("keep")
            )
            .done
            .len(),
            1
        );
        assert!(home_target.exists());
        assert_eq!(image::image_dimensions(&home_target).unwrap(), (10, 10));
        assert!(!dir.join("target_1.png").exists());
        assert!(dir.join("_Trash/target_1.png").exists());
    }

    #[test]
    fn listing_cache_sees_files_come_and_go_and_normalizes_folder_keys() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().to_string_lossy().to_string();
        let folder_slash = format!("{}/", folder.replace('\\', "/"));
        let names = |f: &str| {
            let (l, index) = cached_listing(f, Order::NameAsc, None, None, || None);
            assert_eq!(index.len(), l.entries.len());
            l.entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>()
        };
        png(&dir.path().join("a.png"), 2, 2);
        assert_eq!(names(&folder), vec!["a.png"]);
        assert_eq!(names(&folder_slash), vec!["a.png"]);
        png(&dir.path().join("b.png"), 2, 2);
        assert_eq!(names(&folder), vec!["a.png", "b.png"]);
        fs::rename(dir.path().join("b.png"), dir.path().join("c.png")).unwrap();
        assert_eq!(names(&folder), vec!["a.png", "c.png"]);
        fs::remove_file(dir.path().join("a.png")).unwrap();
        assert_eq!(names(&folder), vec!["c.png"]);
        let (_, index) = cached_listing(&folder, Order::NameAsc, None, None, || None);
        assert_eq!(
            index.get(&path_key(&dir.path().join("C.PNG").to_string_lossy())),
            Some(&0)
        );
    }

    #[test]
    fn listings_come_in_the_order_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
        for (name, secs) in [("a.png", 10), ("b.png", 0), ("c.png", 10)] {
            let p = dir.path().join(name);
            png(&p, 2, 2);
            let f = fs::File::options().write(true).open(&p).unwrap();
            f.set_modified(base + std::time::Duration::from_secs(secs))
                .unwrap();
        }
        let folder = dir.path().to_string_lossy().to_string();
        let names = |sort: &str| {
            list_folder_images(&folder, Order::parse(Some(sort)), None, None)
                .entries
                .into_iter()
                .map(|e| e.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("mtime"), ["b.png", "a.png", "c.png"]);
        assert_eq!(names("mtime_desc"), ["c.png", "a.png", "b.png"]);
        assert_eq!(names("name"), ["a.png", "b.png", "c.png"]);
        assert_eq!(names("name_desc"), ["c.png", "b.png", "a.png"]);
        assert_eq!(Order::parse(None), Order::NameAsc);
        assert_eq!(Order::parse(Some("size")), Order::NameAsc);
    }

    #[test]
    fn live_paths_are_spelled_like_the_listing() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("sub")).unwrap();
        png(&dir.path().join("a.png"), 2, 2);
        let native = dir.path().to_string_lossy().to_string();
        let root_norm = native.replace('\\', "/");
        for folder in [native.clone(), root_norm.clone()] {
            let listed = list_folder_images(&folder, Order::NameAsc, None, None).entries[0]
                .path
                .clone();
            let live = format!("{}/a.png", root_norm);
            assert_eq!(as_listed(&folder, &live, &root_norm), listed);
        }
        let sub = as_listed(&native, &format!("{}/sub/b.png", root_norm), &root_norm);
        assert_eq!(Path::new(&sub), dir.path().join("sub").join("b.png"));
        assert_eq!(
            as_listed(&native, "Z:/elsewhere/c.png", &root_norm),
            "Z:/elsewhere/c.png"
        );
    }

    #[test]
    fn strip_root_falls_back_to_the_whole_path() {
        assert_eq!(
            strip_root("D:/other/_Trash/a.png", "D:/out"),
            "D:/other/_Trash/a.png"
        );
        assert_eq!(
            strip_root("D:/outtakes/a.png", "D:/out"),
            "D:/outtakes/a.png"
        );
        assert_eq!(strip_root("D:/out/a.png", "D:/out/"), "a.png");
    }

    #[test]
    fn hosts_a_phone_or_this_pc_would_use_are_allowed() {
        for h in [
            "localhost:4882",
            "127.0.0.1:4882",
            "[::1]:4882",
            "[::1]",
            "localhost",
            "LOCALHOST:4882",
        ] {
            assert!(host_allowed(Some(h), true), "{h}");
            assert!(host_allowed(Some(h), false), "{h}");
        }
        for h in [
            "192.168.50.10:4882",
            "100.121.189.6:4882",
            "desktop-abc:4882",
            "pc.local:4882",
            "pc.tail1234.ts.net",
        ] {
            assert!(host_allowed(Some(h), false), "{h}");
        }
        assert!(host_allowed(Some("pc.tail1234.ts.net"), true));
        assert!(host_allowed(None, true));
    }

    #[test]
    fn a_public_name_pointed_at_this_pc_is_refused() {
        for h in [
            "evil.example.com:4882",
            "attacker.com",
            "127.0.0.1.nip.io:4882",
            "localhost.evil.com",
            "a:b:c",
            "[::1]evil:4882",
            "[::1]:",
            "[::1]:abc",
        ] {
            assert!(!host_allowed(Some(h), false), "{h}");
            assert!(!host_allowed(Some(h), true), "{h}");
        }
        assert!(!host_allowed(Some("192.168.50.10:4882"), true));
        assert!(!host_allowed(Some("desktop-abc"), true));
    }

    #[tokio::test]
    async fn the_server_checks_the_host_and_the_password_and_shares_nothing_cross_origin() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Arc::new(Auth::new(Some("pw".to_string())));
        let app = behind_host_guard(
            behind_login(router(test_server_state(dir.path())), auth),
            false,
        );
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap()
        });
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();

        let rebound = client
            .get(format!("{base}/api/state"))
            .header(reqwest::header::HOST, "evil.example.com")
            .send()
            .await
            .unwrap();
        assert_eq!(rebound.status(), 403);

        assert_eq!(
            client
                .get(format!("{base}/api/state"))
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
        let page = client.get(format!("{base}/")).send().await.unwrap();
        assert_eq!(page.status(), 401);
        assert!(page.text().await.unwrap().contains(r#"action="/login""#));

        let wrong = client
            .post(format!("{base}/login"))
            .header("content-type", "application/x-www-form-urlencoded")
            .body("password=nope")
            .send()
            .await
            .unwrap();
        assert_eq!(wrong.status(), 401);
        let signed_in = client
            .post(format!("{base}/login"))
            .header("content-type", "application/x-www-form-urlencoded")
            .body("password=pw")
            .send()
            .await
            .unwrap();
        assert_eq!(signed_in.status(), 303);
        let cookie = signed_in
            .headers()
            .get(reqwest::header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        assert!(!cookie.contains("pw"));

        let state = client
            .get(format!("{base}/api/state"))
            .header(reqwest::header::COOKIE, &cookie)
            .header(reqwest::header::ORIGIN, "http://evil.example.com")
            .send()
            .await
            .unwrap();
        assert_eq!(state.status(), 200);
        assert!(state
            .headers()
            .get(reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none());

        let preflight = client
            .request(reqwest::Method::OPTIONS, format!("{base}/api/action"))
            .header(reqwest::header::ORIGIN, "http://evil.example.com")
            .header(reqwest::header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
            .send()
            .await
            .unwrap();
        assert!(preflight
            .headers()
            .get(reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none());
    }

    #[test]
    fn query_filter_matches_prompts_and_exclusions() {
        let entries = vec![
            ImageEntry {
                path: "D:/out/a.png".into(),
                name: "a.png".into(),
                mtime: 1,
                w: None,
                h: None,
            },
            ImageEntry {
                path: "D:/out/b.png".into(),
                name: "b.png".into(),
                mtime: 2,
                w: None,
                h: None,
            },
            ImageEntry {
                path: "D:/out/c_sunset.png".into(),
                name: "c_sunset.png".into(),
                mtime: 3,
                w: None,
                h: None,
            },
        ];
        let mut map = HashMap::new();
        map.insert(
            "D:/out/a.png".into(),
            Some("1girl, blue eyes, smile".into()),
        );
        map.insert(
            "D:/out/b.png".into(),
            Some("1girl, red eyes, monochrome".into()),
        );
        map.insert(
            "D:/out/c_sunset.png".into(),
            Some("scenery, outdoors".into()),
        );
        let host = DiskTestHost::with_prompts(map);

        let res = filter_entries_by_query(&entries, "1girl, -monochrome", "D:/out", Some(&host));
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].name, "a.png");

        let by_name = filter_entries_by_query(&entries, "sunset", "D:/out", Some(&host));
        assert_eq!(by_name.len(), 1);
        assert_eq!(by_name[0].name, "c_sunset.png");
    }

    #[test]
    fn unindexed_search_is_not_truncated_at_150_images() {
        let dir = tempfile::tempdir().unwrap();
        let host = DiskTestHost::new();
        let mut entries = Vec::with_capacity(200);
        for i in 0..200 {
            let p = dir.path().join(format!("img_{:03}.png", i));
            fs::write(&p, b"x").unwrap();
            if i == 195 {
                fs::write(
                    PathBuf::from(format!("{}.prompt", p.display())),
                    "rare_dragon_needle, masterpiece",
                )
                .unwrap();
            }
            entries.push(ImageEntry {
                path: p.to_string_lossy().to_string(),
                name: format!("img_{:03}.png", i),
                mtime: i as u64,
                w: None,
                h: None,
            });
        }

        let res = filter_entries_by_query(
            &entries,
            "rare_dragon_needle",
            &dir.path().to_string_lossy(),
            Some(&host),
        );
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].name, "img_195.png");
    }

    #[tokio::test]
    async fn info_endpoint_returns_dimensions_and_prompt_and_guards_access() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let img_path = dir.path().join("sample.png");
        let out_path = outside.path().join("secret.png");
        png(&img_path, 16, 24);
        png(&out_path, 8, 8);

        let state = test_server_state(dir.path());
        {
            let mut map = HashMap::new();
            map.insert(
                img_path.to_string_lossy().to_string(),
                Some("masterpiece, 1girl, silver hair".into()),
            );
            state.lock().unwrap().host = Some(Arc::new(DiskTestHost::with_prompts(map)));
        }

        let app = router(state);
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::new();

        let forbidden = client
            .get(format!("{base}/api/info"))
            .query(&[("path", out_path.to_string_lossy().as_ref())])
            .send()
            .await
            .unwrap();
        assert_eq!(forbidden.status(), 403);

        let ok = client
            .get(format!("{base}/api/info"))
            .query(&[("path", img_path.to_string_lossy().as_ref())])
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), 200);
        let info: ImageInfoResponse = ok.json().await.unwrap();
        assert_eq!(info.w, Some(16));
        assert_eq!(info.h, Some(24));
        assert_eq!(
            info.prompt.as_deref(),
            Some("masterpiece, 1girl, silver hair")
        );
    }

    #[tokio::test]
    async fn image_download_streams_and_sanitizes_control_chars_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        // Also verify non-ASCII Korean filename + sanitize_header_filename on control chars.
        let img_path = dir.path().join("한글_그림.png");
        png(&img_path, 4, 4);
        let expected = fs::read(&img_path).unwrap();

        let state = test_server_state(dir.path());
        let app = router(state);
        let resp = app
            .oneshot(
                axum::http::Request::builder()
                    .uri(format!(
                        "/api/image?path={}&dl=1",
                        percent_encoding::utf8_percent_encode(
                            &img_path.to_string_lossy(),
                            percent_encoding::NON_ALPHANUMERIC
                        )
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let cd = resp
            .headers()
            .get(axum::http::header::CONTENT_DISPOSITION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(cd.contains("filename*=UTF-8''"));
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(bytes.as_ref(), expected.as_slice());

        // Header sanitizer strips \r, \n, \0, quotes, backslash, semicolon
        let sanitized = sanitize_header_filename("evil\r\n\0\";\\.png");
        assert!(!sanitized.chars().any(|c| c.is_ascii_control()));
        assert!(!sanitized.contains('"'));
        assert!(!sanitized.contains('\\'));
        assert!(!sanitized.contains(';'));
    }

    #[tokio::test]
    async fn controller_recovers_from_bind_failure_and_restarts_cleanly_on_same_port() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_server_state(dir.path());
        let controller = MobileServerController::new(state.clone());

        // Occupy a port to force a bind failure.
        let blocker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let busy_port = blocker.local_addr().unwrap().port();
        let folder = dir.path().to_string_lossy().replace('\\', "/");

        let err = controller
            .apply_settings(
                MobileServerSettings {
                    enabled: true,
                    port: busy_port,
                    local_only: true,
                    authorized_folders: vec![folder.clone()],
                    nsfw_tags: Vec::new(),
                },
                Vec::new(),
                None,
            )
            .await;
        assert!(err.is_err());
        let st = controller.status();
        assert!(!st.running);
        assert!(st.url.is_none());
        assert!(state.lock().unwrap().handle.is_none());

        drop(blocker);

        // Now binding the exact same port must succeed immediately.
        let ok = controller
            .apply_settings(
                MobileServerSettings {
                    enabled: true,
                    port: busy_port,
                    local_only: true,
                    authorized_folders: vec![folder.clone()],
                    nsfw_tags: Vec::new(),
                },
                Vec::new(),
                None,
            )
            .await
            .unwrap();
        assert!(ok.running);
        assert_eq!(ok.bound_port, Some(busy_port));
        assert!(ok.url.is_some());

        // Rapid restart (toggling local_only/port -> same port) must await shutdown and not race.
        let restarted = controller
            .apply_settings(
                MobileServerSettings {
                    enabled: true,
                    port: busy_port,
                    local_only: false,
                    authorized_folders: vec![folder.clone()],
                    nsfw_tags: Vec::new(),
                },
                Vec::new(),
                None,
            )
            .await
            .unwrap();
        assert!(restarted.running);

        let stopped = controller.stop().await;
        assert!(!stopped.running);
        assert!(stopped.url.is_none());
        assert!(state.lock().unwrap().handle.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_serve_on_same_port_never_clobbers_active_server() {
        for _ in 0..3 {
            let dir = tempfile::tempdir().unwrap();
            let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = probe.local_addr().unwrap().port();
            drop(probe);

            let state = test_server_state(dir.path());
            {
                let mut gs = state.lock().unwrap();
                gs.settings.port = port;
                gs.settings.local_only = true;
            }

            let barrier = Arc::new(tokio::sync::Barrier::new(2));
            let mut t1 = tokio::spawn({
                let st = state.clone();
                let b = barrier.clone();
                async move {
                    b.wait().await;
                    serve(st, None).await
                }
            });
            let mut t2 = tokio::spawn({
                let st = state.clone();
                let b = barrier.clone();
                async move {
                    b.wait().await;
                    serve(st, None).await
                }
            });

            // Wait for the losing task to exit (either Ok(()) on entry/re-check or Err(bind_err)),
            // while the active server continues running.
            let survivor = tokio::select! {
                res = &mut t1 => {
                    let _ = res.unwrap();
                    t2
                }
                res = &mut t2 => {
                    let _ = res.unwrap();
                    t1
                }
            };

            // Give the winning task a moment to populate gs.handle if the loser exited during bind.
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                if state.lock().unwrap().handle.is_some()
                    || survivor.is_finished()
                    || tokio::time::Instant::now() >= deadline
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }

            let shutdown_tx = {
                let mut gs = state.lock().unwrap();
                assert!(gs.handle.is_some(), "active handle was clobbered");
                assert!(
                    gs.status.running,
                    "active server status.running was clobbered"
                );
                assert_eq!(gs.status.bound_port, Some(port));
                assert!(
                    gs.status.last_error.is_none(),
                    "losing serve() overwrote active status.last_error: {:?}",
                    gs.status.last_error
                );
                gs.handle.take().unwrap().shutdown_tx
            };
            let _ = shutdown_tx.send(());
            assert_eq!(survivor.await.unwrap(), Ok(()));
        }
    }

    #[test]
    fn watcher_deduper_unit_suppresses_inflight_and_same_mtime_size() {
        let mut d = WatcherDeduper::default();
        assert!(d.begin("d:/out/a.png"));
        assert!(
            !d.begin("d:/out/a.png"),
            "duplicate while inflight is suppressed"
        );
        d.finish_inflight("d:/out/a.png");

        assert!(d.should_emit("d:/out/a.png", 1000, 42));
        assert!(
            !d.should_emit("d:/out/a.png", 1000, 42),
            "same (mtime, size) suppressed"
        );
        assert!(
            d.should_emit("d:/out/a.png", 1001, 42),
            "updated mtime emits again"
        );
    }

    #[tokio::test]
    async fn watcher_deduper_suppresses_duplicate_bursts() {
        let dir = tempfile::tempdir().unwrap();
        let watch_dir = dir
            .path()
            .canonicalize()
            .unwrap_or_else(|_| dir.path().to_path_buf());
        let state = test_server_state(&watch_dir);
        let folder_norm = normalize_folder_key(&watch_dir.to_string_lossy());
        let _sub = acquire_feed_watcher(&state, &folder_norm).expect("watcher started");
        let mut rx = state.lock().unwrap().feed_tx.subscribe();

        let p = watch_dir.join("burst.png");
        let tmp = watch_dir.join("burst.tmp");
        let img = image::DynamicImage::ImageRgb8(image::RgbImage::new(6, 6));
        img.save_with_format(&tmp, image::ImageFormat::Png).unwrap();
        fs::rename(&tmp, &p).unwrap();

        // Wait for the first event, then confirm no duplicate arrives within 500ms.
        let ev = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("expected live feed event")
            .unwrap();
        assert_eq!(ev.name, "burst.png");
        assert_eq!((ev.w, ev.h), (Some(6), Some(6)));

        let second = tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv()).await;
        assert!(second.is_err(), "duplicate SSE event should be suppressed");
    }

    #[tokio::test]
    async fn thumb_and_subfolders_endpoints_work_and_enforce_root_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("alpha")).unwrap();
        fs::create_dir_all(dir.path().join("_Keep")).unwrap();
        fs::create_dir_all(dir.path().join(".hidden")).unwrap();
        let img = dir.path().join("pic.png");
        let out_img = outside.path().join("secret.png");
        png(&img, 16, 16);
        png(&out_img, 8, 8);

        let app = router(test_server_state(dir.path()));

        // Subfolders: alpha before _Keep, .hidden excluded
        let sub_resp = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri(format!(
                        "/api/subfolders?path={}",
                        percent_encoding::utf8_percent_encode(
                            &dir.path().to_string_lossy(),
                            percent_encoding::NON_ALPHANUMERIC
                        )
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sub_resp.status(), StatusCode::OK);
        let subs: Vec<serde_json::Value> = serde_json::from_slice(
            &axum::body::to_bytes(sub_resp.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let names: Vec<&str> = subs.iter().filter_map(|v| v["name"].as_str()).collect();
        assert_eq!(names, vec!["alpha", "_Keep"]);

        // Thumbnail: 200 JPEG for authorized image, 403 for outside image
        let thumb_ok = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri(format!(
                        "/api/thumb?path={}&size=128",
                        percent_encoding::utf8_percent_encode(
                            &img.to_string_lossy(),
                            percent_encoding::NON_ALPHANUMERIC
                        )
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(thumb_ok.status(), StatusCode::OK);
        assert_eq!(
            thumb_ok
                .headers()
                .get(axum::http::header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap(),
            "image/jpeg"
        );

        let thumb_denied = app
            .oneshot(
                axum::http::Request::builder()
                    .uri(format!(
                        "/api/thumb?path={}",
                        percent_encoding::utf8_percent_encode(
                            &out_img.to_string_lossy(),
                            percent_encoding::NON_ALPHANUMERIC
                        )
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(thumb_denied.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn sfw_listing_hides_unreadable_corrupt_files_as_unknown() {
        struct CorruptRejectingHost;
        impl FeedHost for CorruptRejectingHost {
            fn folder_prompts(&self, _folder: &str) -> HashMap<String, Option<String>> {
                HashMap::new()
            }
            fn keep(&self, _path: &str) -> Result<Option<String>, String> {
                Ok(None)
            }
            fn trash(&self, _path: &str) -> Result<Option<String>, String> {
                Ok(None)
            }
            fn undo(&self, _original: &str, _current: &str) -> Result<String, String> {
                Err("unsupported".into())
            }
            fn read_metadata(
                &self,
                path: &Path,
            ) -> Result<comfy_core::types::ImageMetadata, String> {
                comfy_core::metadata::read_metadata_verified(path)
            }
            fn thumbnail_file(&self, _path: &str, _size: u32) -> Result<PathBuf, String> {
                Err("unsupported".into())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("clean.png");
        png(&good, 4, 4);

        let corrupt = dir.path().join("corrupt.png");
        let mut bad_bytes = fs::read(&good).unwrap();
        bad_bytes[32] ^= 0xFF;
        fs::write(&corrupt, &bad_bytes).unwrap();

        let host = CorruptRejectingHost;
        let sfw = SfwCtx {
            matcher: NsfwMatcher::new(&["nsfw".to_string()]),
            indexed: HashMap::new(),
        };
        let listing = list_folder_images(
            &dir.path().to_string_lossy(),
            Order::NameAsc,
            Some(&sfw),
            Some(&host),
        );
        let visible: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(visible, vec!["clean.png"]);
        assert_eq!(listing.hidden_nsfw, 0);
        assert_eq!(listing.hidden_unknown, 1);
    }

    #[test]
    fn offline_unc_path_is_rejected_lexically_in_under_100ms_when_roots_are_local_or_empty() {
        let dir = tempfile::tempdir().unwrap();
        let canonical_local = dir.path().canonicalize().unwrap();

        assert!(is_device_namespace_path(Path::new(
            r"\\?\GLOBALROOT\Device\Mup\198.51.100.247\offline_share"
        )));
        assert!(is_device_namespace_path(Path::new(
            "//?/GLOBALROOT/Device/Mup/198.51.100.246/offline_share"
        )));
        assert!(is_device_namespace_path(Path::new(
            r"\\?\Volume{00000000-0000-0000-0000-000000000000}\offline"
        )));
        assert!(is_device_namespace_path(Path::new(r"\\?\Pipe\offline")));
        assert!(is_device_namespace_path(Path::new(
            r"\\?\HarddiskVolume1\offline"
        )));
        assert!(is_device_namespace_path(Path::new("//?")));
        assert!(is_device_namespace_path(Path::new("//?/")));
        assert!(is_device_namespace_path(Path::new(
            r"\??\GLOBALROOT\Device\Mup\203.0.113.81\offline_share"
        )));
        assert!(is_device_namespace_path(Path::new(
            r"\??\GLOBALROOT\Device\LanmanRedirector\198.51.100.104\share"
        )));
        assert!(is_device_namespace_path(Path::new(
            r"\??\UNC\203.0.113.83\offline_share"
        )));
        assert!(is_device_namespace_path(Path::new(
            r"///??/GLOBALROOT/Device/Mup/203.0.113.99/offline_share"
        )));
        assert!(is_device_namespace_path(Path::new(
            r"\Device\Mup\203.0.113.98\offline_share"
        )));
        assert!(is_device_namespace_path(Path::new(
            "//device/Mup/203.0.113.98/offline_share"
        )));
        assert!(is_device_namespace_path(Path::new(
            r"\\Device\Mup\203.0.113.98\offline_share"
        )));
        assert!(is_device_namespace_path(Path::new(
            r"\DosDevices\UNC\203.0.113.97\offline_share"
        )));
        assert!(is_device_namespace_path(Path::new(
            "//dosdevices/UNC/203.0.113.97/offline_share"
        )));
        assert!(is_device_namespace_path(Path::new(
            r"\\DosDevices\UNC\203.0.113.97\offline_share"
        )));
        assert!(is_device_namespace_path(Path::new(
            r"///?/UNC/203.0.113.96/offline_share"
        )));
        assert!(is_device_namespace_path(Path::new(
            r"///./UNC/203.0.113.95/offline_share"
        )));
        assert!(!is_device_namespace_path(Path::new(r"\\?\C:")));
        assert!(!is_device_namespace_path(Path::new(r"\\?\C:\dir\a.png")));
        assert!(!is_device_namespace_path(Path::new("//?/C:/dir/a.png")));
        assert!(!is_device_namespace_path(Path::new(r"C:\dir\a.png")));
        assert!(!is_device_namespace_path(Path::new("C:/dir/a.png")));
        assert!(!is_device_namespace_path(Path::new(r"\\?\UNC\nas\share")));
        assert!(!is_device_namespace_path(Path::new(r"\\?\Unc\nas\share")));

        let t0 = std::time::Instant::now();
        for p in [
            "//192.0.2.254/offline_share",
            r"\\192.0.2.254\offline_share\sub\img.png",
            "//192.0.2.254",
            r"\\?\Unc\192.0.2.254\offline_share",
            r"\\.\UNC\192.0.2.254\offline_share",
            r"\\.\PhysicalDrive0",
            r"\\?\GLOBALROOT\Device\Mup\198.51.100.247\offline_share",
            "//?/GLOBALROOT/Device/Mup/198.51.100.246/offline_share",
            r"\\?\Volume{00000000-0000-0000-0000-000000000000}\offline",
            r"\\?\Pipe\offline",
            r"\\?\UNC",
            r"\\?\UNC\\198.51.100.245\offline_share",
            r"\??\GLOBALROOT\Device\Mup\203.0.113.81\offline_share",
            r"\??\GLOBALROOT\Device\LanmanRedirector\198.51.100.104\share",
            r"\??\UNC\203.0.113.83\offline_share",
            r"///??/GLOBALROOT/Device/Mup/203.0.113.99/offline_share",
            r"\Device\Mup\203.0.113.98\offline_share",
            r"\DosDevices\UNC\203.0.113.97\offline_share",
            r"///?/UNC/203.0.113.96/offline_share",
            r"////203.0.113.95/offline_share",
        ] {
            assert!(
                !is_under_resolved_roots(Path::new(p), &[]),
                "empty roots: {p}"
            );
            assert!(
                !is_under_resolved_roots(Path::new(p), std::slice::from_ref(&canonical_local)),
                "local root: {p}"
            );
        }
        assert!(is_under_resolved_roots(
            &canonical_local,
            std::slice::from_ref(&canonical_local)
        ));
        let local_fwd = comfy_core::normalize_path(&dir.path().to_string_lossy());
        assert!(is_under_resolved_roots(
            Path::new(&local_fwd),
            std::slice::from_ref(&canonical_local)
        ));
        assert!(is_under_resolved_roots(
            dir.path(),
            std::slice::from_ref(&canonical_local)
        ));
        let unc_root = [PathBuf::from(r"\\?\UNC\nas\share")];
        assert!(passes_lexical_root_precheck(
            Path::new(r"\\nas\share\sub\a.png"),
            &unc_root
        ));
        assert!(passes_lexical_root_precheck(
            Path::new("//nas/share/sub/a.png"),
            &unc_root
        ));
        assert!(passes_lexical_root_precheck(
            Path::new(r"\\?\UNC\nas\share\sub\a.png"),
            &unc_root
        ));
        assert!(!passes_lexical_root_precheck(
            Path::new(r"\??\UNC\nas\share\sub\a.png"),
            &unc_root
        ));
        assert!(!passes_lexical_root_precheck(
            Path::new(r"///?/UNC/nas/share/sub/a.png"),
            &unc_root
        ));
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(100),
            "UNC/device-namespace rejection stalled for {:?}",
            t0.elapsed()
        );
    }

    #[tokio::test]
    async fn subfolders_endpoint_rejects_offline_unc_with_403_without_blocking() {
        use futures_util::FutureExt;

        let dir = tempfile::tempdir().unwrap();
        let state = test_server_state(dir.path());
        let resolved_roots = {
            let gs = state.lock().unwrap();
            gs.authorized_roots.resolved().to_vec()
        };
        let app = router(state);

        for raw_path in [
            "//192.0.2.254/offline_share",
            "//?/Unc/198.51.100.254/offline_share",
            "//./UNC/198.51.100.254/offline_share",
            r"\\?\GLOBALROOT\Device\Mup\198.51.100.247\offline_share",
            "//?/GLOBALROOT/Device/Mup/198.51.100.246/offline_share",
            r"\\?\Volume{00000000-0000-0000-0000-000000000000}\offline",
            r"\??\GLOBALROOT\Device\Mup\203.0.113.81\offline_share",
            r"\??\GLOBALROOT\Device\LanmanRedirector\198.51.100.104\share",
            r"\??\UNC\203.0.113.83\offline_share",
            r"///??/GLOBALROOT/Device/Mup/203.0.113.99/offline_share",
            r"\Device\Mup\203.0.113.98\offline_share",
            "//device/Mup/203.0.113.98/offline_share",
            "//dosdevices/UNC/203.0.113.97/offline_share",
        ] {
            // Deterministic non-blocking guarantee: lexical precheck rejects before any
            // `spawn_blocking` / `canonicalize()` syscall, and `authorize_path` resolves
            // on its very first poll (`now_or_never()`).
            assert!(
                !passes_lexical_root_precheck(Path::new(raw_path), &resolved_roots),
                "lexical precheck must reject offline/device path: {raw_path}"
            );
            assert_eq!(
                authorize_path(PathBuf::from(raw_path), resolved_roots.clone()).now_or_never(),
                Some(false),
                "authorize_path must not yield/block on: {raw_path}"
            );

            let encoded =
                percent_encoding::utf8_percent_encode(raw_path, percent_encoding::NON_ALPHANUMERIC);
            let uri = format!("/api/subfolders?path={encoded}");
            let resp = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .uri(&uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .now_or_never()
                .expect("handler must resolve immediately with 403 without yielding to I/O")
                .unwrap();
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "raw_path={raw_path}");
        }
    }

    #[test]
    fn device_namespace_rules_cover_double_slash_and_scope_posix_paths() {
        assert!(is_device_namespace_path(Path::new("//device/Mup/share")));
        assert!(is_device_namespace_path(Path::new(r"\\device\Mup\share")));
        assert!(is_device_namespace_path(Path::new(
            "//dosdevices/UNC/nas/s"
        )));
        assert!(is_device_namespace_path(Path::new(
            r"\\dosdevices\UNC\nas\s"
        )));
        assert!(is_device_namespace_path(Path::new("//??/GLOBALROOT/x")));
        assert!(is_device_namespace_path(Path::new(r"\Device\Mup\share")));
        assert!(is_device_namespace_path(Path::new(r"\DosDevices\UNC\s")));

        #[cfg(windows)]
        {
            assert!(is_device_namespace_path(Path::new("/device/Mup/share")));
            assert!(is_device_namespace_path(Path::new("/dosdevices/UNC/s")));
        }
        #[cfg(not(windows))]
        {
            assert!(!is_device_namespace_path(Path::new("/device/renders")));
            assert!(!is_device_namespace_path(Path::new("/dosdevices/renders")));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn apply_settings_with_unreachable_unc_never_stalls_status_or_mutex() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_server_state(dir.path());
        let existing_key = "//nas/existing_share".to_string();
        let existing_resolved = dir.path().canonicalize().unwrap();
        {
            let mut gs = state.lock().unwrap();
            gs.authorized_roots
                .resolved_by_key
                .insert(existing_key.clone(), existing_resolved.clone());
            gs.authorized_roots.resolved.push(existing_resolved.clone());
            gs.authorized_roots.source_keys.push(existing_key.clone());
        }

        let controller = Arc::new(MobileServerController::new(state.clone()));
        let offline_unc = r"\\192.0.2.254\offline_share".to_string();

        // Part 1: Simulate a canonicalize() call that blocks inside `spawn_blocking` until
        // released (simulating Windows's 21s SMB TCP timeout), verifying:
        // - `controller.status()` returns immediately while `apply_settings` is in flight,
        // - `apply_settings` finishes within bounded `remote_timeout`,
        // - prior resolved root is preserved and new unreachable UNC gets safe normalized fallback.
        let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(Some(release_rx)));
        let entered_clone = entered.clone();
        let release_rx_clone = release_rx.clone();

        let ctrl_task = controller.clone();
        let existing_for_task = existing_key.clone();
        let offline_for_task = offline_unc.clone();
        let apply_fut = tokio::spawn(async move {
            ctrl_task
                .apply_settings_with_resolver(
                    MobileServerSettings {
                        enabled: false,
                        port: 0,
                        local_only: true,
                        authorized_folders: vec![existing_for_task, offline_for_task],
                        nsfw_tags: Vec::new(),
                    },
                    Vec::new(),
                    None,
                    std::time::Duration::from_millis(120),
                    move |p| {
                        if is_unc_like_path(p) {
                            entered_clone.store(true, std::sync::atomic::Ordering::Release);
                            if let Some(rx) = release_rx_clone.lock().unwrap().take() {
                                let _ = rx.recv_timeout(std::time::Duration::from_secs(5));
                            }
                            return None;
                        }
                        p.canonicalize().ok()
                    },
                )
                .await
        });

        while !entered.load(std::sync::atomic::Ordering::Acquire) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(
            !apply_fut.is_finished(),
            "apply_settings must still be waiting on bounded UNC timeout"
        );
        // Mutex MUST NOT be held while `spawn_blocking` canonicalizes UNC roots.
        let _lock_check = state
            .try_lock()
            .expect("GlobalMobileState mutex must be free");
        drop(_lock_check);
        let st_while_inflight = controller.status();
        assert!(!st_while_inflight.running);

        let apply_res = apply_fut.await.unwrap().unwrap();
        assert!(!apply_res.running);
        let _ = release_tx.send(());

        {
            let gs = state.lock().unwrap();
            let resolved = gs.authorized_roots.resolved();
            assert!(
                resolved.contains(&existing_resolved),
                "prior resolved root should be preserved on timeout: {resolved:?}"
            );
            let expected_fallback = safe_normalized_unc_fallback(&offline_unc).unwrap();
            assert!(
                resolved.contains(&expected_fallback),
                "unreachable UNC should fall back to safe normalized path {expected_fallback:?}: {resolved:?}"
            );
        }

        // Part 2: Real `apply_settings` with unreachable `\\192.0.2.254\offline_share`
        // completes in bounded time (well under Windows's 21s SMB timeout).
        let t_real = std::time::Instant::now();
        let real_res = controller
            .apply_settings(
                MobileServerSettings {
                    enabled: false,
                    port: 0,
                    local_only: true,
                    authorized_folders: vec![
                        dir.path().to_string_lossy().to_string(),
                        r"\\192.0.2.254\offline_share_2".to_string(),
                    ],
                    nsfw_tags: Vec::new(),
                },
                Vec::new(),
                None,
            )
            .await
            .unwrap();
        assert!(!real_res.running);
        assert!(
            t_real.elapsed() < std::time::Duration::from_secs(3),
            "real apply_settings on offline UNC stalled for {:?}",
            t_real.elapsed()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_frees_bound_port_even_when_child_spawned_while_listening() {
        struct ChildGuard(Option<std::process::Child>);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                if let Some(mut child) = self.0.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let state = test_server_state(dir.path());
        let controller = MobileServerController::new(state);
        let folder = dir.path().to_string_lossy().replace('\\', "/");

        let status = controller
            .apply_settings(
                MobileServerSettings {
                    enabled: true,
                    port: 0,
                    local_only: true,
                    authorized_folders: vec![folder],
                    nsfw_tags: Vec::new(),
                },
                Vec::new(),
                None,
            )
            .await
            .unwrap();
        assert!(status.running);
        let port = status.bound_port.expect("ephemeral bound port");
        let addr = SocketAddr::from(([127, 0, 0, 1], port));

        // Verify the server is live before spawning the child process.
        {
            let client = reqwest::Client::builder()
                .pool_max_idle_per_host(0)
                .no_proxy()
                .build()
                .unwrap();
            let resp = client
                .get(format!("http://{addr}/api/state"))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
        }

        // Spawn a long-lived child with piped stdout (which forces `bInheritHandles = TRUE`
        // on Windows `CreateProcessW`) while the mobile listener is active.
        #[cfg(windows)]
        let mut cmd = {
            let mut c = std::process::Command::new("ping");
            c.args(["-n", "30", "127.0.0.1"]);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = std::process::Command::new("sleep");
            c.arg("15");
            c
        };
        let child = cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn long-lived child process");
        let mut guard = ChildGuard(Some(child));

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            guard.0.as_mut().unwrap().try_wait().unwrap().is_none(),
            "child process must still be alive before controller.stop()"
        );

        let stopped = controller.stop().await;
        assert!(!stopped.running);
        assert!(stopped.bound_port.is_none());

        // Child must still be alive while we verify the port is completely closed & rebindable.
        assert!(
            guard.0.as_mut().unwrap().try_wait().unwrap().is_none(),
            "child process must still be alive after controller.stop()"
        );

        let connect_err = tokio::task::spawn_blocking(move || {
            let err =
                std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(5))
                    .expect_err(
                        "port must refuse connections after controller.stop() even with live child",
                    );
            let rebind = std::net::TcpListener::bind(addr)
                .expect("bound port must be rebindable immediately while child is still alive");
            drop(rebind);
            err
        })
        .await
        .unwrap();
        assert_eq!(
            connect_err.kind(),
            std::io::ErrorKind::ConnectionRefused,
            "unexpected connect error kind: {connect_err:?}"
        );
    }
}
