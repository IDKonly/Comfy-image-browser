//! "Move to NAS": send images to a standalone feed server (`nas-feed/`, e.g. on a Synology) and
//! remove them here once the server has confirmed every byte.
//!
//! Non-secret address & drive mapping live in `settings.json`; only the token lives in OS Keychain.

use crate::db::DbState;
use crate::scanner::WatcherState;
use comfy_core::secrets::SecretStore;
use comfy_core::settings::SettingsStore;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};
use tauri::{Emitter, Manager};

static STORES: OnceLock<(Arc<SettingsStore>, Arc<SecretStore>)> = OnceLock::new();

pub fn init_stores(settings: Arc<SettingsStore>, secrets: Arc<SecretStore>) {
    let _ = STORES.set((settings, secrets));
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct NasConfig {
    /// e.g. `http://192.168.50.48:4882`
    pub url: String,
    pub token: String,
    /// A folder of the server's as this PC sees it through a network drive
    /// (e.g. `Z:/home/02_Media_Vault/Photos/comfy`), and the same folder on the server
    /// (`/images`). Folders opened below `local_root` are read through the server; see
    /// `nas_assist`. Both empty: no mapping.
    #[serde(default)]
    pub local_root: String,
    #[serde(default)]
    pub remote_root: String,
}

pub(crate) fn load_config() -> NasConfig {
    if let Some((settings, secrets)) = STORES.get() {
        let snap = settings.get();
        let token = if snap.migrated_sources.backend_legacy_v1 {
            secrets
                .get_secret(comfy_core::secrets::ENTRY_NAS_TOKEN)
                .ok()
                .flatten()
                .unwrap_or_default()
        } else {
            secrets.get_nas_token().ok().flatten().unwrap_or_default()
        };
        return NasConfig {
            url: snap.nas.url,
            token,
            local_root: snap.nas.local_root,
            remote_root: snap.nas.remote_root,
        };
    }
    let secrets = SecretStore::os();
    let legacy = secrets.read_legacy_nas_config().ok().flatten().unwrap_or_default();
    let token = secrets.get_nas_token().ok().flatten().unwrap_or(legacy.token);
    NasConfig {
        url: legacy.url,
        token,
        local_root: legacy.local_root,
        remote_root: legacy.remote_root,
    }
}

#[tauri::command]
pub async fn nas_load_config() -> Result<NasConfig, String> {
    tokio::task::spawn_blocking(|| Ok(load_config()))
        .await
        .map_err(|e| e.to_string())?
}

/// Save non-secret NAS fields (`url`, `local_root`, `remote_root`) to `settings.json` and
/// store only `token` in OS Keychain. Blank token clears only the secret entry, never wiping
/// the configured drive mapping.
#[tauri::command]
pub async fn nas_save_config(app: tauri::AppHandle, config: NasConfig) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let url = config.url.trim().trim_end_matches('/').to_string();
        let token = config.token.trim().to_string();
        let local_root = comfy_core::normalize_folder_scope(config.local_root.trim());
        let remote_root = comfy_core::normalize_folder_scope(config.remote_root.trim());

        app.state::<Arc<SettingsStore>>()
            .update_nas_mapping(url, local_root, remote_root)?;
        app.state::<Arc<SecretStore>>().set_nas_token(&token)?;
        crate::nas_assist::forget_mapping();
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The configured server, ready to send requests to.
#[derive(Clone)]
pub(crate) struct Server {
    pub(crate) base: String,
    token: String,
    client: reqwest::Client,
}

impl Server {
    pub(crate) fn configured() -> Result<Server, String> {
        let cfg = load_config();
        let base = cfg.url.trim_end_matches('/').to_string();
        if base.is_empty() {
            return Err("No NAS server set (Settings → NAS server)".into());
        }
        if !base.starts_with("http://") && !base.starts_with("https://") {
            return Err(format!("NAS address must start with http:// or https:// ({})", base));
        }
        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Server { base, token: cfg.token, client })
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> Server {
        Server { base: "http://127.0.0.1:9".into(), token: String::new(), client: reqwest::Client::new() }
    }

    pub(crate) fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let r = self.client.request(method, format!("{}{}", self.base, path));
        if self.token.is_empty() { r } else { r.bearer_auth(&self.token) }
    }

    /// The response if it succeeded, else its status and text as an error.
    pub(crate) async fn send(&self, req: reqwest::RequestBuilder) -> Result<reqwest::Response, String> {
        let res = req.send().await.map_err(|e| {
            if e.is_connect() || e.is_timeout() {
                format!("Can't reach the NAS server at {}", self.base)
            } else {
                e.to_string()
            }
        })?;
        match res.status() {
            s if s.is_success() => Ok(res),
            reqwest::StatusCode::UNAUTHORIZED => Err("The NAS server rejected the password (Settings → NAS Server)".into()),
            reqwest::StatusCode::TOO_MANY_REQUESTS => Err("The NAS server rejected the password: too many wrong tries, wait a minute".into()),
            s => Err(format!("{}: {}", s, res.text().await.unwrap_or_default())),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerState {
    authorized_folders: Vec<String>,
}

/// The server's top folders. Doubles as the connection test.
#[tauri::command]
pub async fn nas_roots() -> Result<Vec<String>, String> {
    let s = Server::configured()?;
    let req = s.request(reqwest::Method::GET, "/api/state").timeout(std::time::Duration::from_secs(10));
    let state: ServerState = s.send(req).await?.json().await.map_err(|e| format!("Not a ComfyView feed server? {}", e))?;
    Ok(state.authorized_folders)
}

#[derive(Serialize, Deserialize)]
pub struct NasFolder {
    pub path: String,
    pub name: String,
}

#[tauri::command]
pub async fn nas_subfolders(path: String) -> Result<Vec<NasFolder>, String> {
    let s = Server::configured()?;
    let req = s
        .request(reqwest::Method::GET, "/api/subfolders")
        .query(&[("path", path.as_str())])
        .timeout(std::time::Duration::from_secs(10));
    s.send(req).await?.json().await.map_err(|e| e.to_string())
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Progress {
    done: usize,
    total: usize,
    path: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NasMoved {
    pub from: String,
    pub to: String,
}

#[derive(Serialize)]
pub struct NasFailed {
    pub path: String,
    pub error: String,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct NasMoveResult {
    pub moved: Vec<NasMoved>,
    pub failed: Vec<NasFailed>,
}

#[derive(Deserialize)]
struct Uploaded {
    path: String,
    size: u64,
}

/// Upload one file into `folder` on the server, keeping its name (or the next free one) and mtime.
async fn upload(s: &Server, path: &str, folder: &str) -> Result<String, String> {
    let p = std::path::Path::new(path);
    let name = p.file_name().ok_or("Invalid filename")?.to_string_lossy().to_string();
    let meta = tokio::fs::metadata(p).await.map_err(|e| e.to_string())?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64);
    let bytes = tokio::fs::read(p).await.map_err(|e| e.to_string())?;
    let len = bytes.len() as u64;

    let mut query = vec![("folder", folder.to_string()), ("name", name)];
    if let Some(m) = mtime {
        query.push(("mtime", m.to_string()));
    }
    let req = s
        .request(reqwest::Method::POST, "/api/upload")
        .query(&query)
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .body(bytes);
    let up: Uploaded = s.send(req).await?.json().await.map_err(|e| e.to_string())?;
    if up.size != len {
        return Err(format!("The server stored {} of {} bytes", up.size, len));
    }
    Ok(up.path)
}

/// Upload each of `paths` into `folder` (an absolute folder on the server, created if missing),
/// one at a time, and — when `delete_local` — remove each local file as soon as its upload is
/// confirmed. One failure doesn't stop the rest; the answer says which went where.
#[tauri::command]
pub async fn nas_move(
    app: tauri::AppHandle,
    db_state: tauri::State<'_, DbState>,
    watcher_state: tauri::State<'_, WatcherState>,
    paths: Vec<String>,
    folder: String,
    delete_local: bool,
) -> Result<NasMoveResult, String> {
    crate::file_ops::validate_paths(&paths, &watcher_state)?;
    let s = Server::configured()?;
    let total = paths.len();
    let mut out = NasMoveResult::default();
    for (i, path) in paths.into_iter().enumerate() {
        let _ = app.emit("nas-move-progress", Progress { done: i, total, path: path.clone() });
        match upload(&s, &path, &folder).await {
            Ok(to) => {
                if delete_local {
                    if let Err(e) = std::fs::remove_file(&path) {
                        // Safe on the NAS, but still here too: report it, and keep it listed.
                        log::warn!("[nas] uploaded {} as {} but couldn't remove it: {}", path, to, e);
                        out.failed.push(NasFailed { path, error: format!("Copied to the NAS, but the local file stayed: {}", e) });
                        continue;
                    }
                    let _ = db_state.write(|db| db.delete_image(&path).map_err(|e| e.to_string()));
                }
                log::info!("[nas] {} -> {}", path, to);
                out.moved.push(NasMoved { from: path, to });
            }
            Err(error) => {
                log::warn!("[nas] {} failed: {}", path, error);
                // Unreachable or refused: every other file would fail the same way.
                let fatal = error.starts_with("Can't reach") || error.contains("rejected the password");
                out.failed.push(NasFailed { path, error: error.clone() });
                if fatal {
                    break;
                }
            }
        }
    }
    let _ = app.emit("nas-move-progress", Progress { done: total, total, path: String::new() });
    Ok(out)
}
