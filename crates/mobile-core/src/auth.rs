//! Unified authentication for `crates/mobile-core` (desktop server & `nas-feed`).
//!
//! With a password set, every request requires either a derived `cv_session` cookie (from the
//! `POST /login` form) or an `Authorization: Bearer <password>` header. The cookie value is
//! derived via `HMAC-SHA256(key = per_install_32_byte_secret, msg = b"cv-session-v2:" || password)`
//! so neither the plaintext password nor a static offline-crackable constant is ever exposed.
//!
//! Failed guesses are slowed (1s) and rate-limited atomically under a single mutex lock per client
//! IP bucket (with bounded LRU-like eviction) so concurrent bursts cannot bypass the cap and one
//! bad IP cannot lock out unrelated LAN clients.

use axum::{
    body::Body,
    extract::{ConnectInfo, Request, State},
    http::{header, Method, StatusCode},
    middleware::Next,
    response::{Html, IntoResponse, Response},
    Router,
};
use comfy_core::secrets::SecretStore;
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha2::Sha256;
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

const COOKIE: &str = "cv_session";
pub const FAILURE_WINDOW: Duration = Duration::from_secs(60);
pub const MAX_FAILURES: usize = 10;
const FAILURE_DELAY: Duration = Duration::from_secs(1);
const MAX_TRACKED_IPS: usize = 1024;

pub struct Auth {
    /// The password and the session key derived from it; `None` when the server is open.
    secret: RwLock<Option<(String, String)>>,
    /// Per-installation 32-byte secret used as the HMAC key for `cv_session`.
    session_secret: [u8; 32],
    /// Per-IP recent failure timestamps (`None` when `ConnectInfo` is unavailable).
    failures: Mutex<HashMap<Option<IpAddr>, VecDeque<Instant>>>,
}

fn random_session_secret() -> [u8; 32] {
    let mut buf = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    if buf.iter().all(|&b| b == 0) {
        buf[0] = 1;
    }
    buf
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{:02x}", b);
    }
    out
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    let s = hex.trim();
    if s.len() != 64 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, chunk) in s.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let pair = std::str::from_utf8(chunk).ok()?;
        out[i] = u8::from_str_radix(pair, 16).ok()?;
    }
    if out.iter().all(|&b| b == 0) {
        return None;
    }
    Some(out)
}

/// Derive the `cv_session` cookie token from a 32-byte installation secret and the password.
pub fn session_key(session_secret: &[u8; 32], password: &str) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(session_secret).expect("HMAC takes any key length");
    mac.update(b"cv-session-v2:");
    mac.update(password.as_bytes());
    encode_hex(&mac.finalize().into_bytes())
}

/// Constant-time string comparison.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

/// Extract a field from an `application/x-www-form-urlencoded` body.
fn form_field(body: &str, key: &str) -> Option<String> {
    body.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| {
            percent_encoding::percent_decode_str(&v.replace('+', " "))
                .decode_utf8_lossy()
                .to_string()
        })
    })
}

fn prune_bucket(bucket: &mut VecDeque<Instant>, now: Instant) {
    while bucket
        .front()
        .is_some_and(|t| now.duration_since(*t) >= FAILURE_WINDOW)
    {
        bucket.pop_front();
    }
}

impl Auth {
    /// Construct an `Auth` instance with an ephemeral random 32-byte session secret.
    pub fn new(password: Option<String>) -> Self {
        Self::new_with_secret(password, random_session_secret())
    }

    /// Construct an `Auth` instance with an explicit 32-byte session secret.
    pub fn new_with_secret(password: Option<String>, session_secret: [u8; 32]) -> Self {
        let auth = Self {
            secret: RwLock::new(None),
            session_secret,
            failures: Mutex::new(HashMap::new()),
        };
        auth.set(password);
        auth
    }

    /// Load mobile password and persistent 32-byte session secret from `SecretStore`
    /// (generating and persisting a fresh session secret on first use).
    pub fn from_secret_store(store: &SecretStore) -> Result<Self, String> {
        let password = store.get_mobile_password()?;
        let session_secret = match store.get_mobile_session_secret()? {
            Some(raw) => match decode_hex_32(&raw) {
                Some(sec) => sec,
                None => {
                    let sec = random_session_secret();
                    store.set_mobile_session_secret(&encode_hex(&sec))?;
                    sec
                }
            },
            None => {
                let sec = random_session_secret();
                store.set_mobile_session_secret(&encode_hex(&sec))?;
                sec
            }
        };
        Ok(Self::new_with_secret(password, session_secret))
    }

    /// Load or create a persistent 32-byte session secret in `secret_path` (e.g.
    /// `FEED_DATA/session.secret`) for standalone deployments like `nas-feed`.
    pub fn with_secret_file(password: Option<String>, secret_path: &Path) -> Result<Self, String> {
        let existing = if secret_path.exists() {
            match std::fs::read(secret_path) {
                Ok(bytes) if bytes.len() == 32 && !bytes.iter().all(|&b| b == 0) => {
                    let mut arr = [0u8; 32];
                    arr.copy_from_slice(&bytes);
                    Some(arr)
                }
                Ok(bytes) => std::str::from_utf8(&bytes).ok().and_then(decode_hex_32),
                Err(e) => {
                    return Err(format!(
                        "Failed to read session secret {}: {}",
                        secret_path.display(),
                        e
                    ))
                }
            }
        } else {
            None
        };

        let session_secret = match existing {
            Some(sec) => sec,
            None => {
                let sec = random_session_secret();
                if let Some(parent) = secret_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                }
                let nonce: u32 = rand::random();
                let tmp =
                    secret_path.with_extension(format!("tmp.{}.{}", std::process::id(), nonce));
                let hex = encode_hex(&sec);
                {
                    let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
                    }
                    f.write_all(hex.as_bytes()).map_err(|e| e.to_string())?;
                    f.sync_all().map_err(|e| e.to_string())?;
                }
                std::fs::rename(&tmp, secret_path).map_err(|e| {
                    let _ = std::fs::remove_file(&tmp);
                    e.to_string()
                })?;
                sec
            }
        };

        Ok(Self::new_with_secret(password, session_secret))
    }

    /// Update the mobile password in `SecretStore` and in this live `Auth` instance.
    pub fn set_in_store(&self, store: &SecretStore, password: &str) -> Result<(), String> {
        store.set_mobile_password(password)?;
        if password.is_empty() {
            self.set(None);
        } else {
            self.set(Some(password.to_string()));
        }
        Ok(())
    }

    /// Change the password (`None` or empty string removes it); takes effect from the next request.
    pub fn set(&self, password: Option<String>) {
        let secret = password.filter(|p| !p.is_empty()).map(|p| {
            let key = session_key(&self.session_secret, &p);
            (p, key)
        });
        *self.secret.write().unwrap() = secret;
    }

    pub fn is_set(&self) -> bool {
        self.secret.read().unwrap().is_some()
    }

    pub fn session_token(&self) -> Option<String> {
        self.secret.read().unwrap().as_ref().map(|(_, s)| s.clone())
    }

    /// Atomically check rate limit, verify `given` against `password`, and record a failure if
    /// wrong — all under a single mutex lock acquisition to prevent TOCTOU burst bypasses.
    /// Returns `None` if this client IP bucket is currently locked out.
    pub fn try_auth(
        &self,
        ip: Option<IpAddr>,
        password: &str,
        given: &str,
        now: Instant,
    ) -> Option<bool> {
        let mut map = self.failures.lock().unwrap();
        if let Some(bucket) = map.get_mut(&ip) {
            prune_bucket(bucket, now);
            if bucket.len() >= MAX_FAILURES {
                return None;
            }
        }
        let ok = same(given, password);
        if !ok {
            if !map.contains_key(&ip) && map.len() >= MAX_TRACKED_IPS {
                map.retain(|_, b| {
                    prune_bucket(b, now);
                    !b.is_empty()
                });
                if map.len() >= MAX_TRACKED_IPS {
                    if let Some(oldest_key) = map
                        .iter()
                        .min_by_key(|(_, b)| b.back().copied().unwrap_or(now))
                        .map(|(k, _)| *k)
                    {
                        map.remove(&oldest_key);
                    }
                }
            }
            map.entry(ip).or_default().push_back(now);
        }
        Some(ok)
    }

    /// Check `given` against `password` for `ip`, sleeping `FAILURE_DELAY` on wrong guesses after
    /// releasing the lock. Returns `None` when locked out.
    pub async fn check(&self, ip: Option<IpAddr>, password: &str, given: &str) -> Option<bool> {
        let res = self.try_auth(ip, password, given, Instant::now());
        if res == Some(false) {
            tokio::time::sleep(FAILURE_DELAY).await;
        }
        res
    }
}

fn bearer(req: &Request) -> Option<String> {
    req.headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|t| t.trim().to_string())
}

fn cookie(req: &Request) -> Option<String> {
    req.headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| {
            c.trim()
                .strip_prefix(&format!("{}=", COOKIE))
                .map(str::to_string)
        })
}

fn too_many() -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        Html(login_page(Some(
            "Too many wrong passwords. Try again in a minute.",
        ))),
    )
        .into_response()
}

pub async fn require_login(State(auth): State<Arc<Auth>>, req: Request, next: Next) -> Response {
    // Read once and let go: the lock is never held across an await.
    let Some((password, session)) = auth.secret.read().unwrap().clone() else {
        return next.run(req).await;
    };
    if cookie(&req).is_some_and(|c| same(&c, &session)) {
        return next.run(req).await;
    }
    let ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());
    if let Some(given) = bearer(&req) {
        return match auth.check(ip, &password, &given).await {
            Some(true) => next.run(req).await,
            Some(false) => (StatusCode::UNAUTHORIZED, "Wrong password").into_response(),
            None => (StatusCode::TOO_MANY_REQUESTS, "Too many wrong passwords").into_response(),
        };
    }
    match (req.method().clone(), req.uri().path()) {
        (Method::POST, "/login") => {
            let body = axum::body::to_bytes(req.into_body(), 4096)
                .await
                .unwrap_or_default();
            let given = form_field(&String::from_utf8_lossy(&body), "password").unwrap_or_default();
            match auth.check(ip, &password, &given).await {
                Some(true) => Response::builder()
                    .status(StatusCode::SEE_OTHER)
                    .header(header::LOCATION, "/")
                    .header(
                        header::SET_COOKIE,
                        format!(
                            "{}={}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Lax",
                            COOKIE, session
                        ),
                    )
                    .body(Body::empty())
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
                Some(false) => (
                    StatusCode::UNAUTHORIZED,
                    Html(login_page(Some("Wrong password."))),
                )
                    .into_response(),
                None => too_many(),
            }
        }
        (_, "/") => (StatusCode::UNAUTHORIZED, Html(login_page(None))).into_response(),
        _ => (StatusCode::UNAUTHORIZED, "Unauthorized").into_response(),
    }
}

/// Wrap `app` behind the login middleware.
pub fn behind_login(app: Router, auth: Arc<Auth>) -> Router {
    app.layer(axum::middleware::from_fn_with_state(auth, require_login))
}

fn login_page(note: Option<&str>) -> String {
    let note = note
        .map(|n| format!(r#"<p class="err">{}</p>"#, n))
        .unwrap_or_default();
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>ComfyView</title>
<style>
body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#0a0a0a;color:#eee;font:16px system-ui,sans-serif}}
form{{display:flex;flex-direction:column;gap:12px;width:min(320px,90vw)}}
input,button{{font:inherit;padding:12px;border-radius:10px;border:1px solid #333;background:#161616;color:#eee}}
button{{background:#2563eb;border-color:#2563eb;font-weight:700}}
.err{{color:#f87171;margin:0}}
</style></head><body>
<form method="post" action="/login">
<h2 style="margin:0">ComfyView</h2>{}
<input name="password" type="password" placeholder="Password" autofocus autocomplete="current-password">
<button type="submit">Sign in</button>
</form></body></html>"#,
        note
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use comfy_core::secrets::MemoryKeyringBackend;
    use std::net::Ipv4Addr;

    #[test]
    fn form_fields_are_decoded() {
        assert_eq!(
            form_field("password=a%2Bb&x=1", "password").as_deref(),
            Some("a+b")
        );
        assert_eq!(
            form_field("x=1&password=a+b", "password").as_deref(),
            Some("a b")
        );
        assert_eq!(form_field("passwords=1", "password"), None);
    }

    #[test]
    fn comparison_needs_the_whole_value() {
        assert!(same("abc", "abc"));
        assert!(!same("abc", "abd"));
        assert!(!same("ab", "abc"));
    }

    #[test]
    fn the_cookie_holds_a_derived_key_not_the_password_and_depends_on_secret() {
        let s1 = [7u8; 32];
        let s2 = [9u8; 32];
        let a = session_key(&s1, "hunter2");
        assert_eq!(a, session_key(&s1, "hunter2"));
        assert_ne!(a, session_key(&s1, "hunter3"));
        assert_ne!(
            a,
            session_key(&s2, "hunter2"),
            "different install secrets produce different tokens"
        );
        assert!(!a.contains("hunter2"));
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn an_empty_password_is_no_password() {
        let auth = Auth::new(Some(String::new()));
        assert!(!auth.is_set());
        auth.set(Some("pw".into()));
        assert!(auth.is_set());
        auth.set(Some(String::new()));
        assert!(!auth.is_set());
        auth.set(None);
        assert!(!auth.is_set());
    }

    #[test]
    fn failures_lock_for_the_window_then_expire() {
        let auth = Auth::new(Some("pw".into()));
        let t0 = Instant::now();
        let ip = Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)));
        for _ in 0..MAX_FAILURES - 1 {
            assert_eq!(auth.try_auth(ip, "pw", "wrong", t0), Some(false));
        }
        // One more miss hits the cap; next check is locked out even with the right password.
        assert_eq!(auth.try_auth(ip, "pw", "wrong", t0), Some(false));
        assert_eq!(
            auth.try_auth(ip, "pw", "pw", t0 + Duration::from_secs(59)),
            None
        );
        assert_eq!(
            auth.try_auth(ip, "pw", "pw", t0 + FAILURE_WINDOW),
            Some(true),
            "old failures age out"
        );
    }

    #[test]
    fn concurrent_wrong_guesses_cannot_bypass_max_failures_toctou() {
        let auth = Arc::new(Auth::new(Some("pw".into())));
        let ip = Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)));
        let t0 = Instant::now();
        let mut handles = Vec::new();
        for _ in 0..32 {
            let a = Arc::clone(&auth);
            handles.push(std::thread::spawn(move || a.try_auth(ip, "pw", "bad", t0)));
        }
        let results: Vec<Option<bool>> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let misses = results.iter().filter(|&&r| r == Some(false)).count();
        let locked = results.iter().filter(|&&r| r.is_none()).count();
        assert_eq!(misses, MAX_FAILURES);
        assert_eq!(locked, 32 - MAX_FAILURES);
    }

    #[test]
    fn per_ip_rate_limit_prevents_cross_client_dos() {
        let auth = Auth::new(Some("pw".into()));
        let t0 = Instant::now();
        let attacker = Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 99)));
        let legit = Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)));
        for _ in 0..MAX_FAILURES {
            assert_eq!(auth.try_auth(attacker, "pw", "bad", t0), Some(false));
        }
        assert_eq!(auth.try_auth(attacker, "pw", "pw", t0), None);
        assert_eq!(auth.try_auth(legit, "pw", "pw", t0), Some(true));
    }

    #[test]
    fn secret_store_and_secret_file_persist_session_secrets() {
        let backend = Arc::new(MemoryKeyringBackend::new());
        let store = SecretStore::with_backend(backend);
        let a1 = Auth::from_secret_store(&store).unwrap();
        assert!(!a1.is_set());
        a1.set_in_store(&store, "secret-pw").unwrap();
        assert!(a1.is_set());
        let a2 = Auth::from_secret_store(&store).unwrap();
        assert_eq!(a1.session_token(), a2.session_token());

        let dir = tempfile::tempdir().unwrap();
        let sec_path = dir.path().join("session.secret");
        let f1 = Auth::with_secret_file(Some("pw".into()), &sec_path).unwrap();
        let f2 = Auth::with_secret_file(Some("pw".into()), &sec_path).unwrap();
        assert_eq!(f1.session_token(), f2.session_token());
        assert!(sec_path.exists());
    }
}
