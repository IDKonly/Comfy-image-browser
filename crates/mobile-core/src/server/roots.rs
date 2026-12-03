use super::SharedState;
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Router,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use tokio::sync::oneshot;

/// Pre-canonicalized authorized root paths, refreshed automatically if the source folder lists
/// change, avoiding per-request `canonicalize()` syscalls.
#[derive(Clone, Debug, Default)]
pub struct AuthorizedRoots {
    pub(super) source_keys: Vec<String>,
    pub(super) resolved: Vec<PathBuf>,
    pub(super) resolved_by_key: HashMap<String, PathBuf>,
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

    pub(super) fn retain_keys(&mut self, next_keys: &[String]) {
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

    pub(super) fn apply_resolved(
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

pub(super) const CANONICALIZE_REMOTE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_millis(400);

pub(super) fn is_device_namespace_path(path: &Path) -> bool {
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

pub(super) fn is_unc_like_path(path: &Path) -> bool {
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

pub(super) fn unc_server_share(path: &Path) -> Option<(String, String)> {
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

pub(super) fn safe_normalized_unc_fallback(root: &str) -> Option<PathBuf> {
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

pub(super) fn canonicalize_root_blocking(path: &Path) -> Option<PathBuf> {
    if is_device_namespace_path(path) {
        return None;
    }
    path.canonicalize().ok()
}

pub(super) fn passes_lexical_root_precheck(path: &Path, resolved_roots: &[PathBuf]) -> bool {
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

pub(super) fn resolve_roots_with_map<'a>(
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

pub(super) async fn resolve_roots_async_with<F>(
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

pub(super) async fn ensure_roots_async(state: &SharedState) -> Vec<PathBuf> {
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

pub(super) async fn authorize_path(path: PathBuf, resolved_roots: Vec<PathBuf>) -> bool {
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

pub(super) fn authorize_path_blocking(path: &Path, resolved_roots: &[PathBuf]) -> bool {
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

pub(super) async fn host_guard(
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
