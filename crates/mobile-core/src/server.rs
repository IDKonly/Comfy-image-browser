mod actions;
mod handlers;
mod listing;
mod roots;
#[cfg(test)]
mod tests;

pub use actions::{apply_batch, ActionRequest, BatchFailure, BatchResult};
pub use handlers::sanitize_header_filename;
pub use listing::{
    normalize_folder_key, FeedQuery, FeedSubscription, ImageEntry, ImageInfoResponse, ImageQuery,
    ImagesPage, ImagesQuery, InfoQuery, SubfoldersQuery, ThumbQuery,
};
pub use roots::{
    behind_host_guard, host_allowed, is_under_resolved_roots, is_under_roots, resolve_roots,
    AuthorizedRoots,
};

use actions::{post_action_handler, UndoRecords};
use handlers::{
    get_feed_handler, get_image_handler, get_images_handler, get_info_handler, get_state_handler,
    get_subfolders_handler, get_thumb_handler, root_handler,
};
use roots::{
    canonicalize_root_blocking, resolve_roots_async_with, resolve_roots_with_map,
    CANONICALIZE_REMOTE_TIMEOUT,
};

use crate::auth::{behind_login, Auth};
use axum::{
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, oneshot};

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
