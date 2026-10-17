//! An optional password for the mobile server — the scheme the NAS feed already uses
//! (`nas-feed/src/auth.rs`). With one set, every request needs it: as a session cookie, which the
//! phone gets from a small sign-in form once, or as a bearer header. The page itself works
//! unchanged, since its fetches, images and live feed are same-origin and carry the cookie.
//!
//! Without one, the server is open to whoever can reach it — fine on this PC alone, not on a
//! network shared with others: Trash in `_Trash` deletes for good. The password lives in the OS
//! keychain, like the other secrets; the cookie holds a key derived from it, never the password,
//! and changing it signs every phone out. Failed attempts are slowed (1s each) and capped (10 a
//! minute), which puts a guessable password out of reach of guessing.

use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, Method, StatusCode},
    middleware::Next,
    response::{Html, IntoResponse, Response},
};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

const KEYRING_SERVICE: &str = "com.comfyview.app";
const KEYRING_ENTRY: &str = "mobile_server_password";
const COOKIE: &str = "cv_session";
const FAILURE_WINDOW: Duration = Duration::from_secs(60);
const MAX_FAILURES: usize = 10;
const FAILURE_DELAY: Duration = Duration::from_secs(1);

pub struct Auth {
    /// The password and the session key derived from it; None when the server is open.
    secret: RwLock<Option<(String, String)>>,
    failures: Mutex<VecDeque<Instant>>,
}

/// The session key for `password`: HMAC-SHA256 keyed with the password, hex.
fn session_key(password: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(password.as_bytes()).expect("HMAC takes any key length");
    mac.update(b"comfyview mobile session v1");
    mac.finalize().into_bytes().iter().map(|b| format!("{:02x}", b)).collect()
}

/// Compare without stopping at the first difference.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A field of an `application/x-www-form-urlencoded` body.
fn form_field(body: &str, key: &str) -> Option<String> {
    body.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| percent_encoding::percent_decode_str(&v.replace('+', " ")).decode_utf8_lossy().to_string())
    })
}

impl Auth {
    pub fn new(password: Option<String>) -> Auth {
        let auth = Auth { secret: RwLock::new(None), failures: Mutex::new(VecDeque::new()) };
        auth.set(password);
        auth
    }

    /// Change the password (None: no password); takes effect from the next request.
    pub fn set(&self, password: Option<String>) {
        let secret = password.filter(|p| !p.is_empty()).map(|p| {
            let key = session_key(&p);
            (p, key)
        });
        *self.secret.write().unwrap() = secret;
    }

    pub fn is_set(&self) -> bool {
        self.secret.read().unwrap().is_some()
    }

    /// Whether failures have used up the window as of `now`.
    fn locked(&self, now: Instant) -> bool {
        let mut f = self.failures.lock().unwrap();
        while f.front().is_some_and(|t| now.duration_since(*t) >= FAILURE_WINDOW) {
            f.pop_front();
        }
        f.len() >= MAX_FAILURES
    }

    fn record_failure(&self, now: Instant) {
        self.failures.lock().unwrap().push_back(now);
    }

    /// Check `given` against `password`, counting a miss. `None` when locked out.
    async fn check(&self, password: &str, given: &str) -> Option<bool> {
        if self.locked(Instant::now()) {
            return None;
        }
        let ok = same(given, password);
        if !ok {
            self.record_failure(Instant::now());
            tokio::time::sleep(FAILURE_DELAY).await;
        }
        Some(ok)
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
        .find_map(|c| c.trim().strip_prefix(&format!("{}=", COOKIE)).map(str::to_string))
}

fn too_many() -> Response {
    (StatusCode::TOO_MANY_REQUESTS, Html(login_page(Some("Too many wrong passwords. Try again in a minute.")))).into_response()
}

pub async fn require_login(State(auth): State<Arc<Auth>>, req: Request, next: Next) -> Response {
    // Read once and let go: the lock is never held across an await.
    let Some((password, session)) = auth.secret.read().unwrap().clone() else {
        return next.run(req).await;
    };
    if cookie(&req).is_some_and(|c| same(&c, &session)) {
        return next.run(req).await;
    }
    if let Some(given) = bearer(&req) {
        return match auth.check(&password, &given).await {
            Some(true) => next.run(req).await,
            Some(false) => (StatusCode::UNAUTHORIZED, "Wrong password").into_response(),
            None => (StatusCode::TOO_MANY_REQUESTS, "Too many wrong passwords").into_response(),
        };
    }
    match (req.method().clone(), req.uri().path()) {
        (Method::POST, "/login") => {
            let body = axum::body::to_bytes(req.into_body(), 4096).await.unwrap_or_default();
            let given = form_field(&String::from_utf8_lossy(&body), "password").unwrap_or_default();
            match auth.check(&password, &given).await {
                Some(true) => Response::builder()
                    .status(StatusCode::SEE_OTHER)
                    .header(header::LOCATION, "/")
                    .header(
                        header::SET_COOKIE,
                        format!("{}={}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Lax", COOKIE, session),
                    )
                    .body(Body::empty())
                    .unwrap(),
                Some(false) => (StatusCode::UNAUTHORIZED, Html(login_page(Some("Wrong password.")))).into_response(),
                None => too_many(),
            }
        }
        (_, "/") => (StatusCode::UNAUTHORIZED, Html(login_page(None))).into_response(),
        _ => (StatusCode::UNAUTHORIZED, "Unauthorized").into_response(),
    }
}

fn login_page(note: Option<&str>) -> String {
    let note = note.map(|n| format!(r#"<p class="err">{}</p>"#, n)).unwrap_or_default();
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

// ─── The app's password ───────────────────────────────────────────────────────

fn entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_ENTRY).map_err(|e| e.to_string())
}

fn stored_password() -> Option<String> {
    match entry().and_then(|e| e.get_password().map_err(|err| err.to_string())) {
        Ok(p) if !p.is_empty() => Some(p),
        _ => None,
    }
}

/// The gate the app's mobile server runs behind, loaded from the keychain on first use.
pub fn global() -> Arc<Auth> {
    static GLOBAL: OnceLock<Arc<Auth>> = OnceLock::new();
    GLOBAL.get_or_init(|| Arc::new(Auth::new(stored_password()))).clone()
}

/// Whether the mobile server asks for a password.
#[tauri::command]
pub fn mobile_password_set() -> bool {
    global().is_set()
}

/// Set the mobile server's password; an empty one removes it. Applies to the running server at
/// once, and signs phones out when it changes.
#[tauri::command]
pub fn set_mobile_password(password: String) -> Result<(), String> {
    let entry = entry()?;
    if password.is_empty() {
        match entry.delete_password() {
            Ok(()) | Err(keyring::Error::NoEntry) => {}
            Err(e) => return Err(e.to_string()),
        }
        global().set(None);
    } else {
        entry.set_password(&password).map_err(|e| e.to_string())?;
        global().set(Some(password));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_fields_are_decoded() {
        assert_eq!(form_field("password=a%2Bb&x=1", "password").as_deref(), Some("a+b"));
        assert_eq!(form_field("x=1&password=a+b", "password").as_deref(), Some("a b"));
        assert_eq!(form_field("passwords=1", "password"), None);
    }

    #[test]
    fn the_cookie_holds_a_derived_key_not_the_password() {
        let a = session_key("hunter2");
        assert_eq!(a, session_key("hunter2"), "stable, so phones stay signed in across restarts");
        assert_ne!(a, session_key("hunter3"), "a new password signs everyone out");
        assert!(!a.contains("hunter2"));
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn an_empty_password_is_no_password() {
        let auth = Auth::new(Some(String::new()));
        assert!(!auth.is_set());
        auth.set(Some("pw".into()));
        assert!(auth.is_set());
        auth.set(None);
        assert!(!auth.is_set());
    }

    #[test]
    fn failures_lock_for_the_window_then_expire() {
        let auth = Auth::new(Some("pw".into()));
        let t0 = Instant::now();
        for _ in 0..MAX_FAILURES - 1 {
            auth.record_failure(t0);
        }
        assert!(!auth.locked(t0));
        auth.record_failure(t0);
        assert!(auth.locked(t0 + Duration::from_secs(59)));
        assert!(!auth.locked(t0 + FAILURE_WINDOW), "old failures age out");
    }
}
