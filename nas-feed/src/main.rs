//! ComfyView's mobile feed as a standalone server, for a NAS (Synology Container Manager) or any
//! Linux box.

mod assist;
mod host;
mod upload;

use axum::{
    extract::DefaultBodyLimit,
    routing::{get, post},
    Router,
};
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
    let env = |k: &str| {
        std::env::var(k)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let roots: Vec<String> = env("FEED_ROOTS")
        .ok_or("FEED_ROOTS is not set (the folders to serve, e.g. /photos)")?
        .split(',')
        .map(|r| comfy_core::normalize_folder_scope(r.trim()))
        .filter(|r| !r.is_empty())
        .map(|r| {
            let p = PathBuf::from(&r);
            if !p.is_dir() {
                return Err(format!("FEED_ROOTS: {} is not a folder", r));
            }
            p.canonicalize()
                .map(|c| comfy_core::normalize_path(&c.to_string_lossy()))
                .map_err(|e| format!("{}: {}", r, e))
        })
        .collect::<Result<_, _>>()?;
    if roots.is_empty() {
        return Err("FEED_ROOTS names no folder".into());
    }
    let port = match env("FEED_PORT") {
        Some(p) => p
            .parse()
            .map_err(|_| format!("FEED_PORT: {} is not a port", p))?,
        None => 4882,
    };
    let nsfw_tags = match env("FEED_NSFW_TAGS") {
        Some(t) => t
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        None => comfy_core::nsfw::default_nsfw_tags(),
    };
    Ok(Config {
        roots,
        port,
        password: env("FEED_PASSWORD").or_else(|| env("FEED_TOKEN")),
        data: env("FEED_DATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data")),
        nsfw_tags,
    })
}

fn build_app(
    state: mobile_core::SharedState,
    uploads: Router,
    assist: Router,
    auth: Arc<mobile_core::Auth>,
) -> Router {
    let app = mobile_core::router(state).merge(uploads).merge(assist);
    let app = mobile_core::behind_login(app, auth);
    mobile_core::behind_host_guard(app, false)
}

fn bind_non_inheritable_listener(addr: SocketAddr) -> std::io::Result<tokio::net::TcpListener> {
    // Use `std::net::TcpListener::bind` (which sets `WSA_FLAG_NO_HANDLE_INHERIT` atomically
    // on Windows) instead of `tokio::net::TcpListener::bind` so child processes cannot inherit
    // the listening socket handle.
    let std_listener = std::net::TcpListener::bind(addr)?;
    std_listener.set_nonblocking(true)?;
    tokio::net::TcpListener::from_std(std_listener)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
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
    let auth = match mobile_core::Auth::with_secret_file(
        cfg.password.clone(),
        &cfg.data.join("session.secret"),
    ) {
        Ok(a) => Arc::new(a),
        Err(e) => {
            eprintln!("nas-feed: session secret: {}", e);
            std::process::exit(2);
        }
    };

    let state: mobile_core::SharedState =
        Arc::new(Mutex::new(mobile_core::GlobalMobileState::new(
            mobile_core::MobileServerSettings {
                enabled: true,
                port: cfg.port,
                local_only: false,
                authorized_folders: cfg.roots.clone(),
                nsfw_tags: cfg.nsfw_tags.clone(),
            },
            mobile_core::MobileState {
                recent_folders: Vec::new(),
                authorized_folders: cfg.roots.clone(),
            },
            Some(host),
        )));

    let uploads = Router::new()
        .route("/api/upload", post(upload::upload_handler))
        .layer(DefaultBodyLimit::disable())
        .with_state(Arc::new(upload::UploadCtx::new(cfg.roots.clone())));
    let assist = Router::new()
        .route("/api/list", get(assist::list_handler))
        .route("/api/meta", post(assist::meta_handler))
        .route("/api/dims", post(assist::dims_handler))
        .route("/api/changes", get(assist::changes_handler))
        .route("/api/tree", get(assist::tree_handler))
        .with_state(Arc::new(assist::AssistCtx::new(cfg.roots)));
    let app = build_app(state, uploads, assist, auth);

    let addr = SocketAddr::from(([0, 0, 0, 0], cfg.port));
    log::info!(
        "nas-feed {} serving on {} ({})",
        env!("CARGO_PKG_VERSION"),
        addr,
        if cfg.password.is_some() {
            "password required"
        } else {
            "no password: open to the network (host-guarded)"
        }
    );
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async move {
        let listener = match bind_non_inheritable_listener(addr) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("nas-feed: can't listen on {}: {}", addr, e);
                std::process::exit(1);
            }
        };
        if let Err(e) = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown_signal())
        .await
        {
            log::error!("Server error: {}", e);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn host_guard_blocks_dns_rebinding_even_when_password_is_unset() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("photos");
        std::fs::create_dir_all(&root).unwrap();
        let root_str = comfy_core::normalize_path(&root.to_string_lossy());
        let host = Arc::new(host::NasHost::open(&tmp.path().join("prompts.db")).unwrap());
        let auth = Arc::new(
            mobile_core::Auth::with_secret_file(None, &tmp.path().join("session.secret")).unwrap(),
        );
        assert!(!auth.is_set());

        let state: mobile_core::SharedState =
            Arc::new(Mutex::new(mobile_core::GlobalMobileState::new(
                mobile_core::MobileServerSettings {
                    enabled: true,
                    port: 0,
                    local_only: false,
                    authorized_folders: vec![root_str.clone()],
                    nsfw_tags: Vec::new(),
                },
                mobile_core::MobileState {
                    recent_folders: Vec::new(),
                    authorized_folders: vec![root_str.clone()],
                },
                Some(host),
            )));
        let uploads = Router::new()
            .route("/api/upload", post(upload::upload_handler))
            .with_state(Arc::new(upload::UploadCtx::new(vec![root_str.clone()])));
        let assist = Router::new()
            .route("/api/list", get(assist::list_handler))
            .with_state(Arc::new(assist::AssistCtx::new(vec![root_str])));
        let app = build_app(state, uploads, assist, auth);

        let evil = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/state")
                    .header(axum::http::header::HOST, "evil.example.com:4882")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(evil.status(), StatusCode::FORBIDDEN);

        let local = app
            .oneshot(
                Request::builder()
                    .uri("/api/state")
                    .header(axum::http::header::HOST, "192.168.1.50:4882")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(local.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn bind_non_inheritable_listener_serves_api_state_over_http() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("photos");
        std::fs::create_dir_all(&root).unwrap();
        let root_str = comfy_core::normalize_path(&root.to_string_lossy());
        let host = Arc::new(host::NasHost::open(&tmp.path().join("prompts.db")).unwrap());
        let auth = Arc::new(
            mobile_core::Auth::with_secret_file(None, &tmp.path().join("session.secret")).unwrap(),
        );

        let state: mobile_core::SharedState =
            Arc::new(Mutex::new(mobile_core::GlobalMobileState::new(
                mobile_core::MobileServerSettings {
                    enabled: true,
                    port: 0,
                    local_only: true,
                    authorized_folders: vec![root_str.clone()],
                    nsfw_tags: Vec::new(),
                },
                mobile_core::MobileState {
                    recent_folders: Vec::new(),
                    authorized_folders: vec![root_str.clone()],
                },
                Some(host),
            )));
        let uploads = Router::new()
            .route("/api/upload", post(upload::upload_handler))
            .with_state(Arc::new(upload::UploadCtx::new(vec![root_str.clone()])));
        let assist = Router::new()
            .route("/api/list", get(assist::list_handler))
            .with_state(Arc::new(assist::AssistCtx::new(vec![root_str.clone()])));
        let app = build_app(state, uploads, assist, auth);

        let listener =
            bind_non_inheritable_listener(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
        let bound_addr = listener.local_addr().unwrap();
        assert_ne!(bound_addr.port(), 0);

        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let server_task = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
        });

        let resp = reqwest::Client::new()
            .get(format!("http://{bound_addr}/api/state"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["authorizedFolders"], serde_json::json!([root_str]));

        let _ = shutdown_tx.send(());
        server_task.await.unwrap().unwrap();
    }
}
