//! ComfyView's mobile feed as a standalone server, for a NAS (Synology Container Manager) or any
//! Linux box. It is the desktop app's own mobile server — the page and its API compiled from the
//! same files — over folders given at start-up, plus an upload endpoint the desktop app uses to
//! move images here.
//!
//! Configuration (environment):
//!   FEED_ROOTS      folders to serve, separated by `,` (required), e.g. `/photos`
//!   FEED_PORT       port to listen on (default 4882)
//!   FEED_PASSWORD   password for the page and the desktop app; unset = open to anyone who
//!                   can reach the port (FEED_TOKEN is the older name, used when this is unset)
//!   FEED_DATA       where the prompt cache lives (default `/data`)
//!   FEED_NSFW_TAGS  comma-separated keywords for SFW mode (default: the app's built-in list)
//!   TMPDIR          thumbnail cache location (`<TMPDIR>/comfyview_v4_cache`)

#[allow(dead_code)]
#[path = "../../src-tauri/src/metadata.rs"]
mod metadata;
#[allow(dead_code)]
#[path = "../../src-tauri/src/mobile_server.rs"]
mod mobile_server;
#[allow(dead_code)]
#[path = "../../src-tauri/src/nsfw.rs"]
mod nsfw;
#[allow(dead_code)]
#[path = "../../src-tauri/src/thumbnails.rs"]
mod thumbnails;

mod assist;
mod auth;
mod host;
mod upload;

use axum::{extract::DefaultBodyLimit, middleware, routing::{get, post}, Router};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

struct Config {
    roots: Vec<String>,
    port: u16,
    password: Option<String>,
    data: PathBuf,
    nsfw_tags: Vec<String>,
}

fn config() -> Result<Config, String> {
    let env = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    let roots: Vec<String> = env("FEED_ROOTS")
        .ok_or("FEED_ROOTS is not set (the folders to serve, e.g. /photos)")?
        .split(',')
        .map(|r| r.trim().trim_end_matches('/'))
        .filter(|r| !r.is_empty())
        .map(|r| {
            let p = PathBuf::from(r);
            if !p.is_dir() {
                return Err(format!("FEED_ROOTS: {} is not a folder", r));
            }
            // Canonical, so the page's paths and the upload checks agree with what the
            // server's own authorization (which canonicalizes) accepts.
            p.canonicalize().map(|c| c.to_string_lossy().to_string()).map_err(|e| format!("{}: {}", r, e))
        })
        .collect::<Result<_, _>>()?;
    if roots.is_empty() {
        return Err("FEED_ROOTS names no folder".into());
    }
    let port = match env("FEED_PORT") {
        Some(p) => p.parse().map_err(|_| format!("FEED_PORT: {} is not a port", p))?,
        None => 4882,
    };
    let nsfw_tags = match env("FEED_NSFW_TAGS") {
        Some(t) => t.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        None => nsfw::default_nsfw_tags(),
    };
    Ok(Config {
        roots,
        port,
        password: env("FEED_PASSWORD").or_else(|| env("FEED_TOKEN")),
        data: env("FEED_DATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/data")),
        nsfw_tags,
    })
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
    log::info!("Shutting down");
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let cfg = match config() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("nas-feed: {}", e);
            std::process::exit(2);
        }
    };
    if let Err(e) = std::fs::create_dir_all(&cfg.data) {
        eprintln!("nas-feed: can't create {}: {}", cfg.data.display(), e);
        std::process::exit(2);
    }
    let host = match host::NasHost::open(&cfg.data.join("prompts.db")) {
        Ok(h) => Arc::new(h),
        Err(e) => {
            eprintln!("nas-feed: prompt cache: {}", e);
            std::process::exit(2);
        }
    };

    let state: mobile_server::SharedState = Arc::new(Mutex::new(mobile_server::GlobalMobileState {
        settings: mobile_server::MobileServerSettings {
            enabled: true,
            port: cfg.port,
            local_only: false,
            authorized_folders: cfg.roots.clone(),
            nsfw_tags: cfg.nsfw_tags.clone(),
        },
        state: mobile_server::MobileState { recent_folders: Vec::new(), authorized_folders: cfg.roots.clone() },
        handle: None,
        host: Some(host),
        feed_tx: tokio::sync::broadcast::channel(256).0,
        feed_watchers: std::collections::HashMap::new(),
    }));

    let uploads = Router::new()
        .route("/api/upload", post(upload::upload_handler))
        .layer(DefaultBodyLimit::disable())
        .with_state(Arc::new(upload::UploadCtx { roots: cfg.roots.clone() }));
    // For the desktop app opening these folders through a network drive.
    let assist = Router::new()
        .route("/api/list", get(assist::list_handler))
        .route("/api/meta", post(assist::meta_handler))
        .route("/api/dims", post(assist::dims_handler))
        .route("/api/changes", get(assist::changes_handler))
        .route("/api/tree", get(assist::tree_handler))
        .with_state(Arc::new(assist::AssistCtx { roots: cfg.roots.clone() }));
    let app = mobile_server::router(state)
        .merge(uploads)
        .merge(assist)
        .layer(middleware::from_fn_with_state(Arc::new(auth::Auth::new(cfg.password.clone())), auth::require_login));

    let addr = SocketAddr::from(([0, 0, 0, 0], cfg.port));
    log::info!(
        "nas-feed {} serving {:?} on {} ({})",
        env!("CARGO_PKG_VERSION"),
        cfg.roots,
        addr,
        if cfg.password.is_some() { "password required" } else { "no password: open to the network" }
    );
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async move {
        let listener = match tokio::net::TcpListener::bind(addr).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("nas-feed: can't listen on {}: {}", addr, e);
                std::process::exit(1);
            }
        };
        if let Err(e) = axum::serve(listener, app).with_graceful_shutdown(shutdown_signal()).await {
            log::error!("Server error: {}", e);
        }
    });
}
