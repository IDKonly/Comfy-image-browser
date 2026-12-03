//! "Move to NAS": send images to a standalone feed server (`nas-feed/`, e.g. on a Synology) and
//! remove them here once the server has confirmed every byte.
//!
//! Non-secret address & drive mapping live in `settings.json`; only the token lives in OS Keychain.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};

use crate::db::DbState;
use crate::paths::{check_under_root, normalize_folder_scope};
use crate::secrets::{SecretStore, ENTRY_NAS_TOKEN};
use crate::settings::SettingsStore;

static STORES: OnceLock<(Arc<SettingsStore>, Arc<SecretStore>)> = OnceLock::new();

pub fn init_stores(settings: Arc<SettingsStore>, secrets: Arc<SecretStore>) {
    let _ = STORES.set((settings, secrets));
}

fn shared_http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    match CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .build()
            .map_err(|e| e.to_string())
    }) {
        Ok(c) => Ok(c),
        Err(e) => Err(e.clone()),
    }
}

/// Validate and normalize a NAS server base URL.
///
/// Empty strings are returned as `""` (allowing the user to clear the configured server).
/// Non-empty strings must start with `http://` or `https://` (case-insensitive) and carry a
/// non-empty host.
pub fn validate_nas_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let (scheme, rest) = if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("http://") {
        ("http://", &trimmed[7..])
    } else if trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://") {
        ("https://", &trimmed[8..])
    } else {
        return Err(format!(
            "NAS address must start with http:// or https:// ({})",
            trimmed
        ));
    };

    if rest.is_empty() || rest.starts_with('/') {
        return Err(format!(
            "NAS address must include a host after {} ({})",
            scheme, trimmed
        ));
    }

    let candidate = format!("{}{}", scheme, rest);
    let url = reqwest::Url::parse(&candidate)
        .map_err(|e| format!("Invalid NAS address ({}): {}", trimmed, e))?;
    if !(url.scheme() == "http" || url.scheme() == "https")
        || !url.host_str().is_some_and(|h| !h.is_empty())
    {
        return Err(format!(
            "NAS address must include a host after {} ({})",
            scheme, trimmed
        ));
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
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

pub fn load_config() -> NasConfig {
    if let Some((settings, secrets)) = STORES.get() {
        let snap = settings.get();
        let token = if snap.migrated_sources.backend_legacy_v1 {
            secrets
                .get_secret(ENTRY_NAS_TOKEN)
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
    let legacy = secrets
        .read_legacy_nas_config()
        .ok()
        .flatten()
        .unwrap_or_default();
    let token = secrets
        .get_nas_token()
        .ok()
        .flatten()
        .unwrap_or(legacy.token);
    NasConfig {
        url: legacy.url,
        token,
        local_root: legacy.local_root,
        remote_root: legacy.remote_root,
    }
}

/// Save non-secret NAS fields (`url`, `local_root`, `remote_root`) to `settings.json` and
/// store only `token` in OS Keychain. Blank token clears only the secret entry, never wiping
/// the configured drive mapping.
pub fn save_config(
    settings: &SettingsStore,
    secrets: &SecretStore,
    config: NasConfig,
) -> Result<(), String> {
    let url = validate_nas_url(&config.url)?;
    let token = config.token.trim().to_string();
    let local_root = normalize_folder_scope(config.local_root.trim());
    let remote_root = normalize_folder_scope(config.remote_root.trim());

    settings.update_nas_mapping(url, local_root, remote_root)?;
    secrets.set_nas_token(&token)?;
    crate::nas_assist::forget_mapping();
    Ok(())
}

/// The configured server, ready to send requests to.
#[derive(Clone)]
pub struct Server {
    pub base: String,
    token: String,
    client: reqwest::Client,
}

impl Server {
    pub fn configured() -> Result<Server, String> {
        let cfg = load_config();
        let base = validate_nas_url(&cfg.url)?;
        if base.is_empty() {
            return Err("No NAS server set (Settings → NAS server)".into());
        }
        let client = shared_http_client()?.clone();
        Ok(Server {
            base,
            token: cfg.token,
            client,
        })
    }

    pub async fn configured_async() -> Result<Server, String> {
        tokio::task::spawn_blocking(Self::configured)
            .await
            .map_err(|e| e.to_string())?
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> Server {
        Server {
            base: "http://127.0.0.1:9".into(),
            token: String::new(),
            client: reqwest::Client::new(),
        }
    }

    pub fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let r = self
            .client
            .request(method, format!("{}{}", self.base, path));
        if self.token.is_empty() {
            r
        } else {
            r.bearer_auth(&self.token)
        }
    }

    /// The response if it succeeded, else its status and text as an error.
    pub async fn send(&self, req: reqwest::RequestBuilder) -> Result<reqwest::Response, String> {
        let res = req.send().await.map_err(|e| {
            if e.is_connect() || e.is_timeout() {
                format!("Can't reach the NAS server at {}", self.base)
            } else {
                e.to_string()
            }
        })?;
        match res.status() {
            s if s.is_success() => Ok(res),
            reqwest::StatusCode::UNAUTHORIZED => {
                Err("The NAS server rejected the password (Settings → NAS Server)".into())
            }
            reqwest::StatusCode::TOO_MANY_REQUESTS => Err(
                "The NAS server rejected the password: too many wrong tries, wait a minute".into(),
            ),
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
pub async fn nas_roots() -> Result<Vec<String>, String> {
    let s = Server::configured_async().await?;
    let req = s
        .request(reqwest::Method::GET, "/api/state")
        .timeout(std::time::Duration::from_secs(10));
    let state: ServerState = s
        .send(req)
        .await?
        .json()
        .await
        .map_err(|e| format!("Not a ComfyView feed server? {}", e))?;
    Ok(state.authorized_folders)
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct NasFolder {
    pub path: String,
    pub name: String,
}

pub async fn nas_subfolders(path: &str) -> Result<Vec<NasFolder>, String> {
    let s = Server::configured_async().await?;
    let req = s
        .request(reqwest::Method::GET, "/api/subfolders")
        .query(&[("path", path)])
        .timeout(std::time::Duration::from_secs(10));
    s.send(req).await?.json().await.map_err(|e| e.to_string())
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct NasMoveProgress {
    pub done: usize,
    pub total: usize,
    pub path: String,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NasMoved {
    pub from: String,
    pub to: String,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct NasFailed {
    pub path: String,
    pub error: String,
}

#[derive(Serialize, Default, Debug, Clone, PartialEq, Eq)]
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
    let p = Path::new(path);
    let name = p
        .file_name()
        .ok_or("Invalid filename")?
        .to_string_lossy()
        .to_string();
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

/// Upload each of `paths` into `folder` using an already-configured [`Server`], invoking
/// `on_progress` and `on_deleted` (called after `tokio::fs::remove_file` succeeds when
/// `delete_local` is true).
pub async fn nas_move_with_server<F, D, Fut>(
    server: &Server,
    paths: Vec<String>,
    folder: &str,
    delete_local: bool,
    mut on_progress: F,
    mut on_deleted: D,
) -> NasMoveResult
where
    F: FnMut(NasMoveProgress),
    D: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let total = paths.len();
    let mut out = NasMoveResult::default();
    for (i, path) in paths.into_iter().enumerate() {
        on_progress(NasMoveProgress {
            done: i,
            total,
            path: path.clone(),
        });
        match upload(server, &path, folder).await {
            Ok(to) => {
                if delete_local {
                    if let Err(e) = tokio::fs::remove_file(&path).await {
                        log::warn!(
                            "[nas] uploaded {} as {} but couldn't remove it: {}",
                            path,
                            to,
                            e
                        );
                        out.failed.push(NasFailed {
                            path,
                            error: format!("Copied to the NAS, but the local file stayed: {}", e),
                        });
                        continue;
                    }
                    on_deleted(path.clone()).await;
                }
                log::info!("[nas] {} -> {}", path, to);
                out.moved.push(NasMoved { from: path, to });
            }
            Err(error) => {
                log::warn!("[nas] {} failed: {}", path, error);
                let fatal =
                    error.starts_with("Can't reach") || error.contains("rejected the password");
                out.failed.push(NasFailed {
                    path,
                    error: error.clone(),
                });
                if fatal {
                    break;
                }
            }
        }
    }
    on_progress(NasMoveProgress {
        done: total,
        total,
        path: String::new(),
    });
    out
}

/// Upload each of `paths` into `folder`, optionally confined under `open_root`, and remove from
/// disk + `db_state` when `delete_local` is true.
pub async fn nas_move<F>(
    db_state: Arc<DbState>,
    open_root: Option<PathBuf>,
    paths: Vec<String>,
    folder: String,
    delete_local: bool,
    on_progress: F,
) -> Result<NasMoveResult, String>
where
    F: FnMut(NasMoveProgress),
{
    let paths_for_check = paths.clone();
    let server = tokio::task::spawn_blocking(move || {
        if let Some(root) = open_root {
            let resolved_root = root
                .canonicalize()
                .map_err(|e| format!("Invalid root path: {}", e))?;
            for p in &paths_for_check {
                check_under_root(p, &resolved_root)?;
            }
        }
        Server::configured()
    })
    .await
    .map_err(|e| e.to_string())??;

    Ok(nas_move_with_server(
        &server,
        paths,
        &folder,
        delete_local,
        on_progress,
        |deleted_path| {
            let db = Arc::clone(&db_state);
            async move {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = db
                        .write(|conn| conn.delete_image(&deleted_path).map_err(|e| e.to_string()));
                })
                .await;
            }
        },
    )
    .await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::MemoryKeyringBackend;
    use tempfile::tempdir;

    #[test]
    fn validate_nas_url_accepts_http_https_and_rejects_bad_schemes_or_missing_hosts() {
        assert_eq!(validate_nas_url("").unwrap(), "");
        assert_eq!(validate_nas_url("   ").unwrap(), "");
        assert_eq!(
            validate_nas_url("http://192.168.50.48:4882/").unwrap(),
            "http://192.168.50.48:4882"
        );
        assert_eq!(
            validate_nas_url("  HTTPS://nas.local/base/ ").unwrap(),
            "https://nas.local/base"
        );
        assert_eq!(
            validate_nas_url("HTTP://10.0.0.5:4882").unwrap(),
            "http://10.0.0.5:4882"
        );

        for bad in [
            "ftp://nas.local:21",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "192.168.50.48:4882",
            "http://",
            "https:///",
            "http:///foo",
            "http://   /foo",
            "http://?query",
            "http://bad host/a",
            "http://nas:notaport",
        ] {
            assert!(validate_nas_url(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn save_config_validates_url_and_persists_mapping_without_leaking_token_to_disk() {
        let dir = tempdir().unwrap();
        let secrets = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
        let settings = SettingsStore::load_or_init(dir.path(), &[], &secrets).unwrap();

        let err = save_config(
            &settings,
            &secrets,
            NasConfig {
                url: "ftp://bad.local".into(),
                token: "tok".into(),
                local_root: "Z:/pics".into(),
                remote_root: "/pics".into(),
            },
        )
        .unwrap_err();
        assert!(err.contains("http://"), "{err}");

        save_config(
            &settings,
            &secrets,
            NasConfig {
                url: "HTTPS://nas.example:4882/".into(),
                token: "secret-tok".into(),
                local_root: r"Z:\pics\".into(),
                remote_root: "/pics/".into(),
            },
        )
        .unwrap();

        let snap = settings.get();
        assert_eq!(snap.nas.url, "https://nas.example:4882");
        assert_eq!(snap.nas.local_root, "Z:/pics");
        assert_eq!(snap.nas.remote_root, "/pics");
        assert_eq!(
            secrets.get_nas_token().unwrap().as_deref(),
            Some("secret-tok")
        );
    }
}
