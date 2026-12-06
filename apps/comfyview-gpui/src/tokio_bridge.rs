//! PoC Item 4: `smol` (GPUI) + `tokio` (Axum) runtime coexistence without deadlock or panic.

use std::future::Future;
use std::net::{SocketAddr, TcpStream};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use gpui_kit::{App, AsyncApp, Context, Entity, Task};
use serde::{Deserialize, Serialize};

use crate::PocItemStatus;

/// Snapshot of live GPUI UI state returned across the `tokio` <-> `smol`/GPUI bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PocUiSnapshot {
    pub frame_count: u64,
    pub items_count: usize,
    pub lru_entries: usize,
}

/// JSON response returned by `GET /health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub tokio_handle_active: bool,
    pub server_thread: String,
}

/// JSON response returned by `GET /api/poc-status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PocStatusResponse {
    pub frame_count: u64,
    pub items_count: usize,
    pub lru_entries: usize,
    pub tokio_handle_active: bool,
    pub server_thread: String,
}

/// JSON response returned by `POST /api/poc-echo`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PocEchoResponse {
    pub echo: serde_json::Value,
    pub sequence: u64,
    pub tokio_handle_active: bool,
    pub server_thread: String,
}

/// Request sent from an Axum (Tokio) handler to the GPUI foreground pump task.
pub struct BridgeQuery {
    reply_tx: tokio::sync::oneshot::Sender<PocUiSnapshot>,
}

impl BridgeQuery {
    /// Deliver the GPUI foreground snapshot back to the awaiting Tokio handler.
    pub fn reply(self, snapshot: PocUiSnapshot) -> std::result::Result<(), PocUiSnapshot> {
        self.reply_tx.send(snapshot)
    }
}

/// Quantitative latency and correctness metrics from `verify_roundtrip_async` / `run_live_bridge_roundtrip`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoundtripMetrics {
    pub addr: String,
    pub total_requests: usize,
    pub sequential_count: usize,
    pub concurrent_count: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub health_ok: bool,
    pub echo_ok: bool,
    pub echo_sequence: u64,
    pub min_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
    pub first_frame_count: u64,
    pub last_frame_count: u64,
    pub server_threads: Vec<String>,
    pub all_ok: bool,
    pub error: Option<String>,
}

struct BridgeRouterState {
    query_tx: async_channel::Sender<BridgeQuery>,
    echo_seq: AtomicU64,
}

/// Async shutdown hook executed during [`AppTokioRuntime::shutdown`] in LIFO order
/// (e.g. stopping `MobileServerController` and `AiComposerService` before tearing down Tokio).
pub type AsyncShutdownHook =
    Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + 'static>;

/// Shared multi-thread Tokio runtime (`comfyview-tokio`) bridging background async services
/// (`mobile-core`, `prompt-engine` AI Composer, scan/bridge streams) to GPUI's `smol` foreground.
pub struct AppTokioRuntime {
    rt: Option<tokio::runtime::Runtime>,
    shutdown_hooks: Mutex<Vec<(String, AsyncShutdownHook)>>,
    is_shutdown: AtomicBool,
}

impl AppTokioRuntime {
    /// Build a new dedicated multi-thread Tokio runtime named `"comfyview-tokio"`.
    pub fn new() -> Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .thread_name("comfyview-tokio")
            .enable_all()
            .build()
            .context("failed to build dedicated comfyview-tokio runtime")?;
        Ok(Self {
            rt: Some(rt),
            shutdown_hooks: Mutex::new(Vec::new()),
            is_shutdown: AtomicBool::new(false),
        })
    }

    /// Borrow the Tokio runtime handle while active.
    pub fn runtime_handle(&self) -> Option<&tokio::runtime::Handle> {
        self.rt.as_ref().map(|rt| rt.handle())
    }

    /// Spawn a future onto the `"comfyview-tokio"` runtime.
    pub fn spawn_on_tokio<F>(&self, fut: F) -> Result<tokio::task::JoinHandle<F::Output>>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let handle = self
            .runtime_handle()
            .context("AppTokioRuntime has already shut down")?;
        Ok(handle.spawn(fut))
    }

    /// Spawn a future onto `"comfyview-tokio"` and bridge its single output back to GPUI (`smol`)
    /// over a bounded `async-channel`, returning `Err` if the runtime has already shut down.
    pub fn spawn_tokio_result<F>(&self, fut: F) -> Result<async_channel::Receiver<F::Output>>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let (tx, rx) = async_channel::bounded::<F::Output>(1);
        self.spawn_on_tokio(async move {
            let output = fut.await;
            let _ = tx.send(output).await;
        })?;
        Ok(rx)
    }

    /// Register an async shutdown hook (executed in LIFO order during [`Self::shutdown`]).
    pub fn register_shutdown_hook(&self, name: impl Into<String>, hook: AsyncShutdownHook) {
        if let Ok(mut guard) = self.shutdown_hooks.lock() {
            guard.push((name.into(), hook));
        }
    }

    /// Create a bounded `async-channel` pair for streaming events from Tokio to GPUI (`smol`).
    pub fn bridge_stream<T: Send + 'static>(
        &self,
        capacity: usize,
    ) -> (async_channel::Sender<T>, async_channel::Receiver<T>) {
        async_channel::bounded(capacity.max(1))
    }

    /// Returns whether [`Self::shutdown`] has already run.
    pub fn is_shutdown(&self) -> bool {
        self.is_shutdown.load(Ordering::Acquire)
    }

    /// Run all registered shutdown hooks within `timeout`, then shut down the Tokio runtime.
    /// Safe to call multiple times or from inside another Tokio runtime context.
    pub fn shutdown(&mut self, timeout: Duration) {
        if self.is_shutdown.swap(true, Ordering::AcqRel) {
            return;
        }
        let Some(rt) = self.rt.take() else {
            return;
        };
        let hooks: Vec<(String, AsyncShutdownHook)> = self
            .shutdown_hooks
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default();

        shutdown_runtime_with_hooks(rt, hooks, timeout);
    }
}

impl Drop for AppTokioRuntime {
    fn drop(&mut self) {
        self.shutdown(Duration::from_secs(2));
    }
}

/// Spawn a GPUI foreground (`smol`) task draining events from `rx` into `entity` via `on_event`.
pub fn spawn_gpui_event_pump<T, V, F>(
    rx: async_channel::Receiver<T>,
    entity: &Entity<V>,
    cx: &App,
    mut on_event: F,
) -> Task<()>
where
    T: Send + 'static,
    V: 'static,
    F: FnMut(T, &mut V, &mut Context<V>) + 'static,
{
    let weak_entity = entity.downgrade();
    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Ok(item) = rx.recv().await {
            if weak_entity
                .update(cx, |state, cx| on_event(item, state, cx))
                .is_err()
            {
                break;
            }
        }
    })
}

fn shutdown_runtime_with_hooks(
    rt: tokio::runtime::Runtime,
    mut hooks: Vec<(String, AsyncShutdownHook)>,
    timeout: Duration,
) {
    let perform_shutdown = move || {
        if !hooks.is_empty() {
            let per_hook_timeout = timeout;
            rt.block_on(async move {
                while let Some((name, hook)) = hooks.pop() {
                    let fut_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(hook));
                    match fut_res {
                        Ok(fut) => {
                            let mut handle = tokio::spawn(fut);
                            match tokio::time::timeout(per_hook_timeout, &mut handle).await {
                                Ok(Ok(())) => {}
                                Ok(Err(join_err)) => {
                                    if join_err.is_panic() {
                                        log::error!(
                                            "AppTokioRuntime shutdown hook '{name}' panicked: {join_err}"
                                        );
                                    } else {
                                        log::warn!(
                                            "AppTokioRuntime shutdown hook '{name}' cancelled: {join_err}"
                                        );
                                    }
                                }
                                Err(_) => {
                                    handle.abort();
                                    let _ = tokio::time::timeout(
                                        Duration::from_millis(100),
                                        &mut handle,
                                    )
                                    .await;
                                    log::warn!(
                                        "AppTokioRuntime shutdown hook '{name}' timed out after {per_hook_timeout:?}"
                                    );
                                }
                            }
                        }
                        Err(_) => {
                            log::error!(
                                "AppTokioRuntime shutdown hook '{name}' panicked during creation"
                            );
                        }
                    }
                }
            });
        }
        rt.shutdown_timeout(timeout);
    };

    // Never drop a Tokio Runtime or call block_on from inside a Tokio async context.
    if tokio::runtime::Handle::try_current().is_ok() {
        match std::thread::Builder::new()
            .name("comfyview-tokio-shutdown".to_string())
            .spawn(perform_shutdown)
        {
            Ok(join) => {
                if let Err(panic_payload) = join.join() {
                    if !std::thread::panicking() {
                        std::panic::resume_unwind(panic_payload);
                    }
                    log::error!("AppTokioRuntime shutdown helper thread panicked during unwind");
                }
            }
            Err(err) => {
                log::error!("failed to spawn AppTokioRuntime shutdown helper thread: {err}");
            }
        }
    } else {
        perform_shutdown();
    }
}

/// Owns an isolated multi-thread Tokio runtime running Axum on `127.0.0.1:0`,
/// bridged to GPUI's foreground executor via `async_channel` + `oneshot`.
pub struct TokioBridge {
    runtime: AppTokioRuntime,
    bound_addr: SocketAddr,
    query_rx: async_channel::Receiver<BridgeQuery>,
}

impl TokioBridge {
    /// Start the dedicated Tokio runtime (`comfyview-tokio`), bind `127.0.0.1:0`,
    /// and begin serving Axum routes.
    pub fn start() -> Result<Self> {
        let runtime = AppTokioRuntime::new()?;
        let (query_tx, query_rx) = runtime.bridge_stream::<BridgeQuery>(512);
        let shared_state = Arc::new(BridgeRouterState {
            query_tx,
            echo_seq: AtomicU64::new(0),
        });

        let app = Router::new()
            .route("/health", get(health_handler))
            .route("/api/poc-status", get(poc_status_handler))
            .route("/api/poc-echo", post(poc_echo_handler))
            .with_state(shared_state);

        let rt_handle = runtime
            .runtime_handle()
            .context("AppTokioRuntime missing handle")?;
        // Use `std::net::TcpListener::bind` (which sets `WSA_FLAG_NO_HANDLE_INHERIT` atomically
        // on Windows) instead of `tokio::net::TcpListener::bind` (`mio` uses `socket()` without
        // `NO_HANDLE_INHERIT`) so concurrent `Command::spawn` calls cannot inherit the listener.
        let std_listener = std::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .context("failed to bind std TcpListener on 127.0.0.1:0")?;
        std_listener
            .set_nonblocking(true)
            .context("failed to set TcpListener nonblocking")?;
        let listener = {
            let _enter = rt_handle.enter();
            tokio::net::TcpListener::from_std(std_listener)
                .context("failed to adopt TcpListener into Tokio runtime")?
        };
        let bound_addr = listener
            .local_addr()
            .context("failed to read bound TcpListener address")?;

        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let server_task = runtime.spawn_on_tokio(async move {
            let server = axum::serve(listener, app).with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            });
            if let Err(err) = server.await {
                log::error!("TokioBridge axum server exited with error: {err}");
            }
        })?;

        runtime.register_shutdown_hook(
            "poc-axum-server",
            Box::new(move || {
                Box::pin(async move {
                    let _ = shutdown_tx.send(());
                    let mut task = server_task;
                    if tokio::time::timeout(Duration::from_millis(1500), &mut task)
                        .await
                        .is_err()
                    {
                        task.abort();
                        let _ = tokio::time::timeout(Duration::from_millis(250), &mut task).await;
                        log::warn!("TokioBridge server task did not finish within 1.5s; aborted");
                    }
                })
            }),
        );

        Ok(Self {
            runtime,
            bound_addr,
            query_rx,
        })
    }

    /// Borrow the underlying generalized [`AppTokioRuntime`].
    pub fn app_runtime(&self) -> &AppTokioRuntime {
        &self.runtime
    }

    /// Returns the actual bound loopback socket address (`127.0.0.1:<port>`).
    pub fn bound_addr(&self) -> SocketAddr {
        self.bound_addr
    }

    /// Returns a handle to the bridge's Tokio runtime while active.
    pub fn handle(&self) -> Option<&tokio::runtime::Handle> {
        self.runtime.runtime_handle()
    }

    /// Returns a clone of the `async_channel::Receiver<BridgeQuery>` for GPUI foreground pumps.
    pub fn recv_queries(&self) -> async_channel::Receiver<BridgeQuery> {
        self.query_rx.clone()
    }

    /// Returns whether `shutdown` has already run.
    pub fn is_shutdown(&self) -> bool {
        self.runtime.is_shutdown()
    }

    /// Gracefully shut down the Axum server, close the query channel, and tear down
    /// the Tokio runtime within `timeout`. Safe to call multiple times.
    pub fn shutdown(&mut self, timeout: Duration) {
        if self.is_shutdown() {
            return;
        }
        // Close and drain queued queries so any waiting `/api/poc-status` request
        // wakes immediately rather than hanging until its 2s timeout.
        self.query_rx.close();
        while self.query_rx.try_recv().is_ok() {}
        self.runtime.shutdown(timeout);
    }
}

impl Drop for TokioBridge {
    fn drop(&mut self) {
        self.shutdown(Duration::from_secs(2));
    }
}

/// Attach a GPUI foreground listener (`cx.spawn`) that drains `BridgeQuery` requests
/// on the GPUI main thread and answers them from `entity` without blocking Tokio or Win32.
pub fn attach_bridge_listener<V, F>(
    bridge: &TokioBridge,
    entity: &Entity<V>,
    cx: &App,
    mut snapshot_fn: F,
) -> Task<()>
where
    V: 'static,
    F: FnMut(&mut V, &mut Context<V>) -> PocUiSnapshot + 'static,
{
    spawn_gpui_event_pump(
        bridge.recv_queries(),
        entity,
        cx,
        move |query, state, cx| {
            let snapshot = snapshot_fn(state, cx);
            let _ = query.reply(snapshot);
        },
    )
}

async fn health_handler() -> (StatusCode, Json<HealthResponse>) {
    let tokio_handle_active = tokio::runtime::Handle::try_current().is_ok();
    let server_thread = current_thread_name();
    (
        StatusCode::OK,
        Json(HealthResponse {
            status: "ok".to_string(),
            tokio_handle_active,
            server_thread,
        }),
    )
}

async fn poc_status_handler(
    State(state): State<Arc<BridgeRouterState>>,
) -> std::result::Result<(StatusCode, Json<PocStatusResponse>), (StatusCode, String)> {
    let tokio_handle_active = tokio::runtime::Handle::try_current().is_ok();
    let server_thread = current_thread_name();

    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel::<PocUiSnapshot>();
    let query = BridgeQuery { reply_tx };

    state.query_tx.send(query).await.map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "GPUI bridge query channel closed".to_string(),
        )
    })?;

    let snapshot = tokio::time::timeout(Duration::from_secs(2), reply_rx)
        .await
        .map_err(|_| {
            (
                StatusCode::GATEWAY_TIMEOUT,
                "timed out waiting for GPUI foreground snapshot".to_string(),
            )
        })?
        .map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "GPUI foreground responder dropped query".to_string(),
            )
        })?;

    Ok((
        StatusCode::OK,
        Json(PocStatusResponse {
            frame_count: snapshot.frame_count,
            items_count: snapshot.items_count,
            lru_entries: snapshot.lru_entries,
            tokio_handle_active,
            server_thread,
        }),
    ))
}

async fn poc_echo_handler(
    State(state): State<Arc<BridgeRouterState>>,
    Json(payload): Json<serde_json::Value>,
) -> std::result::Result<(StatusCode, Json<PocEchoResponse>), (StatusCode, String)> {
    let tokio_handle_active = tokio::runtime::Handle::try_current().is_ok();
    if !tokio_handle_active {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "tokio::runtime::Handle::try_current() returned Err".to_string(),
        ));
    }

    let sequence = state.echo_seq.fetch_add(1, Ordering::Relaxed) + 1;
    let server_thread = current_thread_name();
    Ok((
        StatusCode::OK,
        Json(PocEchoResponse {
            echo: payload,
            sequence,
            tokio_handle_active,
            server_thread,
        }),
    ))
}

fn current_thread_name() -> String {
    std::thread::current()
        .name()
        .unwrap_or("unnamed")
        .to_string()
}

/// Execute `/health`, `/api/poc-echo`, and sequential + concurrent `/api/poc-status`
/// HTTP roundtrips against `addr`, returning latency percentiles and verification flags.
pub async fn verify_roundtrip_async(addr: SocketAddr, requests: usize) -> Result<RoundtripMetrics> {
    anyhow::ensure!(requests > 0, "requests must be > 0");

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .pool_max_idle_per_host(0)
        .no_proxy()
        .build()
        .context("build reqwest Client")?;

    let base_url = format!("http://{addr}");

    // 1. Verify GET /health
    let health_resp = client
        .get(format!("{base_url}/health"))
        .send()
        .await
        .context("GET /health request failed")?;
    let health_status = health_resp.status();
    let health_body: HealthResponse = health_resp
        .json()
        .await
        .context("decode /health JSON response")?;
    let health_ok = health_status == reqwest::StatusCode::OK
        && health_body.status == "ok"
        && health_body.tokio_handle_active;

    // 2. Verify POST /api/poc-echo
    let echo_payload = serde_json::json!({
        "probe": "comfyview-gpui-poc",
        "items": [1, 2, 3],
    });
    let echo_resp = client
        .post(format!("{base_url}/api/poc-echo"))
        .json(&echo_payload)
        .send()
        .await
        .context("POST /api/poc-echo request failed")?;
    let echo_status = echo_resp.status();
    let echo_body: PocEchoResponse = echo_resp
        .json()
        .await
        .context("decode /api/poc-echo JSON response")?;
    let echo_ok = echo_status == reqwest::StatusCode::OK
        && echo_body.echo == echo_payload
        && echo_body.sequence >= 1
        && echo_body.tokio_handle_active;

    // 3. Measure sequential + concurrent GET /api/poc-status roundtrips
    let sequential_count = (requests / 2).max(1);
    let concurrent_count = requests.saturating_sub(sequential_count);

    let mut latencies_ms = Vec::with_capacity(requests);
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let mut first_frame_count = u64::MAX;
    let mut last_frame_count = 0u64;
    let mut server_threads = Vec::new();
    let mut first_error: Option<String> = None;

    for _ in 0..sequential_count {
        let started = Instant::now();
        match fetch_poc_status(&client, &base_url).await {
            Ok(body) => {
                let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
                latencies_ms.push(elapsed_ms);
                if body.tokio_handle_active {
                    succeeded += 1;
                } else {
                    failed += 1;
                    if first_error.is_none() {
                        first_error = Some("tokio_handle_active was false".to_string());
                    }
                }
                first_frame_count = first_frame_count.min(body.frame_count);
                last_frame_count = last_frame_count.max(body.frame_count);
                if !server_threads.contains(&body.server_thread) {
                    server_threads.push(body.server_thread);
                }
            }
            Err(err) => {
                failed += 1;
                if first_error.is_none() {
                    first_error = Some(err.to_string());
                }
            }
        }
    }

    if concurrent_count > 0 {
        let mut tasks = Vec::with_capacity(concurrent_count);
        for _ in 0..concurrent_count {
            let client = client.clone();
            let base_url = base_url.clone();
            tasks.push(tokio::spawn(async move {
                let started = Instant::now();
                let res = fetch_poc_status(&client, &base_url).await;
                let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
                (elapsed_ms, res)
            }));
        }

        for handle in tasks {
            match handle.await {
                Ok((elapsed_ms, Ok(body))) => {
                    latencies_ms.push(elapsed_ms);
                    if body.tokio_handle_active {
                        succeeded += 1;
                    } else {
                        failed += 1;
                        if first_error.is_none() {
                            first_error = Some("tokio_handle_active was false".to_string());
                        }
                    }
                    first_frame_count = first_frame_count.min(body.frame_count);
                    last_frame_count = last_frame_count.max(body.frame_count);
                    if !server_threads.contains(&body.server_thread) {
                        server_threads.push(body.server_thread);
                    }
                }
                Ok((_, Err(err))) => {
                    failed += 1;
                    if first_error.is_none() {
                        first_error = Some(err.to_string());
                    }
                }
                Err(join_err) => {
                    failed += 1;
                    if first_error.is_none() {
                        first_error = Some(join_err.to_string());
                    }
                }
            }
        }
    }

    if first_frame_count == u64::MAX {
        first_frame_count = 0;
    }

    latencies_ms.sort_by(|a, b| a.total_cmp(b));
    let min_ms = latencies_ms.first().copied().unwrap_or(0.0);
    let p50_ms = percentile_sorted(&latencies_ms, 0.50);
    let p95_ms = percentile_sorted(&latencies_ms, 0.95);
    let max_ms = latencies_ms.last().copied().unwrap_or(0.0);

    let all_ok = health_ok && echo_ok && failed == 0 && succeeded == requests;

    Ok(RoundtripMetrics {
        addr: addr.to_string(),
        total_requests: requests,
        sequential_count,
        concurrent_count,
        succeeded,
        failed,
        health_ok,
        echo_ok,
        echo_sequence: echo_body.sequence,
        min_ms,
        p50_ms,
        p95_ms,
        max_ms,
        first_frame_count,
        last_frame_count,
        server_threads,
        all_ok,
        error: first_error,
    })
}

async fn fetch_poc_status(client: &reqwest::Client, base_url: &str) -> Result<PocStatusResponse> {
    let resp = client
        .get(format!("{base_url}/api/poc-status"))
        .send()
        .await
        .context("GET /api/poc-status send failed")?;
    let status = resp.status();
    if status != reqwest::StatusCode::OK {
        let body = resp.text().await.unwrap_or_default();
        anyhow::bail!("GET /api/poc-status returned {status}: {body}");
    }
    resp.json::<PocStatusResponse>()
        .await
        .context("decode /api/poc-status JSON")
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Synchronously execute `count` live HTTP roundtrips against `addr` on a dedicated
/// client Tokio runtime (isolated from both GPUI and the server runtime).
pub fn run_live_bridge_roundtrip(addr: SocketAddr, count: usize) -> RoundtripMetrics {
    let client_rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("comfyview-roundtrip-client")
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            return failed_metrics(
                addr,
                count,
                format!("failed to build client runtime: {err}"),
            );
        }
    };

    let metrics = match client_rt.block_on(verify_roundtrip_async(addr, count)) {
        Ok(metrics) => metrics,
        Err(err) => failed_metrics(addr, count, err.to_string()),
    };
    client_rt.shutdown_timeout(Duration::from_secs(2));
    metrics
}

fn failed_metrics(addr: SocketAddr, count: usize, error: String) -> RoundtripMetrics {
    RoundtripMetrics {
        addr: addr.to_string(),
        total_requests: count,
        sequential_count: 0,
        concurrent_count: 0,
        succeeded: 0,
        failed: count,
        health_ok: false,
        echo_ok: false,
        echo_sequence: 0,
        min_ms: 0.0,
        p50_ms: 0.0,
        p95_ms: 0.0,
        max_ms: 0.0,
        first_frame_count: 0,
        last_frame_count: 0,
        server_threads: Vec::new(),
        all_ok: false,
        error: Some(error),
    }
}

/// Check whether TCP connections to `addr` are refused (confirming listener shutdown).
pub fn assert_port_closed(addr: SocketAddr) -> bool {
    match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
        Ok(_) => false,
        Err(err) => err.kind() == std::io::ErrorKind::ConnectionRefused,
    }
}

/// Execute a genuine standalone verification of `TokioBridge` roundtrip and clean shutdown.
pub fn verify_stub() -> PocItemStatus {
    let mut bridge = match TokioBridge::start() {
        Ok(b) => b,
        Err(err) => {
            return PocItemStatus::fail(
                4,
                "smol_tokio_bridge",
                format!("TokioBridge::start failed: {err}"),
                serde_json::json!({}),
            );
        }
    };

    let addr = bridge.bound_addr();
    let rx = bridge.recv_queries();
    let responder = std::thread::Builder::new()
        .name("comfyview-bridge-pump".to_string())
        .spawn(move || {
            let mut frame = 0u64;
            while let Ok(query) = rx.recv_blocking() {
                frame += 1;
                let _ = query.reply(PocUiSnapshot {
                    frame_count: frame,
                    items_count: 10_000,
                    lru_entries: 128,
                });
            }
        });

    let metrics = run_live_bridge_roundtrip(addr, 16);
    bridge.shutdown(Duration::from_secs(2));
    if let Ok(handle) = responder {
        let _ = handle.join();
    }
    let port_closed = assert_port_closed(addr);

    if metrics.all_ok && port_closed {
        PocItemStatus::pass(
            4,
            "smol_tokio_bridge",
            format!(
                "TokioBridge bound {addr}, {}/{} roundtrips OK (p50={:.2}ms p95={:.2}ms max={:.2}ms), shutdown released port",
                metrics.succeeded, metrics.total_requests, metrics.p50_ms, metrics.p95_ms, metrics.max_ms
            ),
            serde_json::json!({
                "metrics": metrics,
                "port_closed": port_closed,
            }),
        )
    } else {
        PocItemStatus::fail(
            4,
            "smol_tokio_bridge",
            format!(
                "TokioBridge verification failed (all_ok={}, port_closed={}, error={:?})",
                metrics.all_ok, port_closed, metrics.error
            ),
            serde_json::json!({
                "metrics": metrics,
                "port_closed": port_closed,
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{AppContext as _, TestAppContext};
    use std::io::ErrorKind;

    struct PocBridgeUiState {
        frame_count: u64,
        items_count: usize,
        lru_entries: usize,
    }

    #[gpui_kit::test]
    async fn gpui_tokio_bridge_roundtrip_and_shutdown(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();

        let ui_entity = cx.update(|cx| {
            cx.new(|_| PocBridgeUiState {
                frame_count: 0,
                items_count: 12_345,
                lru_entries: 96,
            })
        });

        let mut bridge = TokioBridge::start().expect("start TokioBridge");
        let addr = bridge.bound_addr();

        let listener_task = cx.update(|cx| {
            attach_bridge_listener(&bridge, &ui_entity, cx, |state, cx| {
                state.frame_count += 1;
                cx.notify();
                PocUiSnapshot {
                    frame_count: state.frame_count,
                    items_count: state.items_count,
                    lru_entries: state.lru_entries,
                }
            })
        });

        // Drive live HTTP requests from a separate OS/client-Tokio thread while
        // GPUI's foreground executor services BridgeQuery messages on the main thread.
        let (done_tx, done_rx) = async_channel::bounded::<RoundtripMetrics>(1);
        let client_thread = std::thread::Builder::new()
            .name("test-http-client".to_string())
            .spawn(move || {
                let metrics = run_live_bridge_roundtrip(addr, 24);
                let _ = done_tx.send_blocking(metrics);
            })
            .expect("spawn client thread");

        let metrics = done_rx.recv().await.expect("receive RoundtripMetrics");
        client_thread.join().expect("join client thread");

        assert!(
            metrics.all_ok,
            "expected all HTTP roundtrips to succeed, got: {metrics:?}"
        );
        assert!(metrics.health_ok);
        assert!(metrics.echo_ok);
        assert_eq!(metrics.echo_sequence, 1);
        assert_eq!(metrics.succeeded, 24);
        assert_eq!(metrics.failed, 0);
        assert!(metrics.first_frame_count >= 1);
        assert!(metrics.last_frame_count >= 24);
        assert!(
            metrics
                .server_threads
                .iter()
                .any(|name| name.starts_with("comfyview-tokio")),
            "expected Axum handler to execute on comfyview-tokio thread, got {:?}",
            metrics.server_threads
        );

        let observed_frames = ui_entity.read_with(cx, |state, _| state.frame_count);
        assert_eq!(observed_frames, 24);

        // Clean shutdown must release the TCP listener port and allow listener_task to exit.
        bridge.shutdown(Duration::from_secs(3));
        assert!(bridge.is_shutdown());
        listener_task.await;

        let connect_err = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
            .expect_err("port must refuse connections after TokioBridge::shutdown");
        assert_eq!(connect_err.kind(), ErrorKind::ConnectionRefused);
    }

    #[gpui_kit::test]
    async fn gpui_tokio_bridge_concurrent_burst_and_drop_cleanup(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();

        let ui_entity = cx.update(|cx| {
            cx.new(|_| PocBridgeUiState {
                frame_count: 100,
                items_count: 50_000,
                lru_entries: 256,
            })
        });

        let bridge = TokioBridge::start().expect("start TokioBridge");
        let addr = bridge.bound_addr();

        let listener_task = cx.update(|cx| {
            attach_bridge_listener(&bridge, &ui_entity, cx, |state, _cx| {
                state.frame_count += 1;
                PocUiSnapshot {
                    frame_count: state.frame_count,
                    items_count: state.items_count,
                    lru_entries: state.lru_entries,
                }
            })
        });

        let (done_tx, done_rx) = async_channel::bounded::<Result<Vec<PocStatusResponse>>>(1);
        let client_thread = std::thread::Builder::new()
            .name("test-concurrent-burst".to_string())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(4)
                    .enable_all()
                    .build()
                    .expect("build burst client runtime");
                let res = rt.block_on(async move {
                    let client = reqwest::Client::builder()
                        .timeout(Duration::from_secs(5))
                        .pool_max_idle_per_host(0)
                        .no_proxy()
                        .build()?;
                    let url = format!("http://{addr}/api/poc-status");
                    let mut handles = Vec::with_capacity(32);
                    for _ in 0..32 {
                        let client = client.clone();
                        let url = url.clone();
                        handles.push(tokio::spawn(async move {
                            let resp = client.get(&url).send().await?;
                            anyhow::ensure!(resp.status() == reqwest::StatusCode::OK);
                            Ok::<_, anyhow::Error>(resp.json::<PocStatusResponse>().await?)
                        }));
                    }
                    let mut out = Vec::with_capacity(32);
                    for h in handles {
                        out.push(h.await??);
                    }
                    Ok(out)
                });
                rt.shutdown_timeout(Duration::from_secs(2));
                let _ = done_tx.send_blocking(res);
            })
            .expect("spawn burst thread");

        let responses = done_rx
            .recv()
            .await
            .expect("burst channel")
            .expect("all 32 concurrent /api/poc-status requests succeed");
        client_thread.join().expect("join burst thread");

        assert_eq!(responses.len(), 32);
        assert!(responses.iter().all(|r| r.tokio_handle_active));
        assert!(responses.iter().all(|r| r.items_count == 50_000));
        let max_frame = responses.iter().map(|r| r.frame_count).max().unwrap_or(0);
        assert_eq!(max_frame, 132);

        // Verify Drop alone performs clean shutdown and unblocks listener_task.
        drop(bridge);
        listener_task.await;

        let connect_err = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
            .expect_err("port must refuse connections after Drop");
        assert_eq!(connect_err.kind(), ErrorKind::ConnectionRefused);
    }

    #[test]
    fn tokio_bridge_without_listener_returns_service_unavailable_when_channel_closed() {
        let mut bridge = TokioBridge::start().expect("start TokioBridge");
        let addr = bridge.bound_addr();

        // /health and /api/poc-echo work independently of the GPUI foreground pump.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("client runtime");
        rt.block_on(async {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .pool_max_idle_per_host(0)
                .no_proxy()
                .build()
                .expect("client");

            let health = client
                .get(format!("http://{addr}/health"))
                .send()
                .await
                .expect("GET /health");
            assert_eq!(health.status(), reqwest::StatusCode::OK);

            let echo = client
                .post(format!("http://{addr}/api/poc-echo"))
                .json(&serde_json::json!({"ok": true}))
                .send()
                .await
                .expect("POST /api/poc-echo");
            assert_eq!(echo.status(), reqwest::StatusCode::OK);

            // Closing the receiver simulates the GPUI foreground pump shutting down:
            // /api/poc-status must return 503 immediately without hanging.
            bridge.recv_queries().close();
            let status = client
                .get(format!("http://{addr}/api/poc-status"))
                .send()
                .await
                .expect("GET /api/poc-status after channel close");
            assert_eq!(status.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
        });
        rt.shutdown_timeout(Duration::from_secs(2));

        bridge.shutdown(Duration::from_secs(2));
        // Second shutdown call must be a safe no-op.
        bridge.shutdown(Duration::from_secs(2));
        assert!(assert_port_closed(addr));
    }

    #[test]
    fn tokio_bridge_drop_inside_tokio_runtime_does_not_panic() {
        let bridge = TokioBridge::start().expect("start TokioBridge");
        let addr = bridge.bound_addr();

        let outer_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("outer runtime");

        outer_rt.block_on(async move {
            drop(bridge);
        });

        assert!(assert_port_closed(addr));
    }

    #[test]
    fn verify_stub_passes_end_to_end() {
        let status = verify_stub();
        assert!(status.passed, "verify_stub failed: {status:?}");
        assert_eq!(status.id, 4);
    }

    #[gpui_kit::test]
    async fn app_tokio_runtime_spawns_pumps_events_and_runs_lifo_shutdown_hooks(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();

        struct CounterState {
            events: Vec<String>,
        }

        let entity = cx.update(|cx| cx.new(|_| CounterState { events: Vec::new() }));
        let mut rt = AppTokioRuntime::new().expect("create AppTokioRuntime");
        let (tx, rx) = rt.bridge_stream::<String>(16);

        let pump = cx.update(|cx| {
            spawn_gpui_event_pump(rx, &entity, cx, |msg, state, cx| {
                state.events.push(msg);
                cx.notify();
            })
        });

        let join = rt
            .spawn_on_tokio(async move {
                let name = std::thread::current()
                    .name()
                    .unwrap_or("unnamed")
                    .to_string();
                let _ = tx.send(name).await;
            })
            .expect("spawn_on_tokio");

        let _ = rt.runtime_handle().expect("handle").block_on(join);
        pump.await;

        let events = entity.read_with(cx, |s, _| s.events.clone());
        assert!(
            events.iter().any(|t| t.starts_with("comfyview-tokio")),
            "expected comfyview-tokio worker thread, got {events:?}"
        );

        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let o1 = Arc::clone(&order);
        rt.register_shutdown_hook(
            "first",
            Box::new(move || {
                Box::pin(async move {
                    o1.lock().unwrap().push("first");
                })
            }),
        );
        let o2 = Arc::clone(&order);
        rt.register_shutdown_hook(
            "second",
            Box::new(move || {
                Box::pin(async move {
                    o2.lock().unwrap().push("second");
                })
            }),
        );

        rt.shutdown(Duration::from_secs(2));
        assert!(rt.is_shutdown());
        assert!(rt.runtime_handle().is_none());
        assert_eq!(*order.lock().unwrap(), vec!["second", "first"]);
    }

    #[test]
    fn app_tokio_runtime_drop_inside_tokio_runtime_does_not_panic() {
        let rt = AppTokioRuntime::new().expect("create AppTokioRuntime");
        let ran_hook = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran_hook);
        rt.register_shutdown_hook(
            "drop-hook",
            Box::new(move || {
                Box::pin(async move {
                    flag.store(true, Ordering::Release);
                })
            }),
        );

        let outer = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("outer runtime");
        outer.block_on(async move {
            drop(rt);
        });
        assert!(ran_hook.load(Ordering::Acquire));
    }

    #[test]
    fn app_tokio_runtime_panicking_lifo_hook_does_not_skip_remaining_hooks() {
        let mut rt = AppTokioRuntime::new().expect("create AppTokioRuntime");
        let hook1_ran = Arc::new(AtomicBool::new(false));
        let hook1_flag = Arc::clone(&hook1_ran);

        // Hook #1 (registered first -> runs last in LIFO)
        rt.register_shutdown_hook(
            "hook-1-cleanup",
            Box::new(move || {
                Box::pin(async move {
                    hook1_flag.store(true, Ordering::Release);
                })
            }),
        );

        // Hook #2 (panics inside spawned future)
        rt.register_shutdown_hook(
            "hook-2-async-panic",
            Box::new(|| {
                Box::pin(async move {
                    panic!("simulated async shutdown hook panic");
                })
            }),
        );

        // Hook #3 (panics synchronously before returning future)
        rt.register_shutdown_hook(
            "hook-3-sync-panic",
            Box::new(|| {
                panic!("simulated sync shutdown hook panic");
            }),
        );

        rt.shutdown(Duration::from_secs(2));
        assert!(rt.is_shutdown());
        assert!(
            hook1_ran.load(Ordering::Acquire),
            "hook #1 must still execute cleanly after hook #2/#3 panic"
        );
    }

    #[gpui_kit::test]
    async fn app_tokio_runtime_spawn_tokio_result_executes_on_tokio_thread(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();

        let mut rt = AppTokioRuntime::new().expect("create AppTokioRuntime");
        let rx = rt
            .spawn_tokio_result(async move {
                let has_tokio = tokio::runtime::Handle::try_current().is_ok();
                let thread = std::thread::current()
                    .name()
                    .unwrap_or("unnamed")
                    .to_string();
                (has_tokio, thread)
            })
            .expect("spawn_tokio_result");

        let (has_tokio, thread) = rx.recv().await.expect("receive result from tokio");
        assert!(has_tokio);
        assert!(
            thread.starts_with("comfyview-tokio"),
            "expected comfyview-tokio thread, got {thread}"
        );

        rt.shutdown(Duration::from_secs(2));
        assert!(rt.spawn_tokio_result(async { 1usize }).is_err());
    }
}
