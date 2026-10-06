//! Optional password (`FEED_PASSWORD`; `FEED_TOKEN` is the older name for the same thing). With
//! one set, every request needs it — as a bearer header (the desktop app) or a session cookie
//! (the phone). The phone signs in once on a small form; the page then works unchanged, since its
//! fetches, images and live-feed stream are same-origin and carry the cookie.
//!
//! The cookie holds a key derived from the password, never the password itself, and changing the
//! password signs every phone out. The form is POSTed, so the password stays out of URLs and
//! history. Failed attempts are slowed (1 s each) and capped (10 a minute, across all clients:
//! behind Docker and the NAS's Tailscale package the client address isn't reliable), which puts a
//! guessable password out of reach of guessing.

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
use std::sync::Mutex;
use std::time::{Duration, Instant};

const COOKIE: &str = "cv_session";
const FAILURE_WINDOW: Duration = Duration::from_secs(60);
const MAX_FAILURES: usize = 10;
const FAILURE_DELAY: Duration = Duration::from_secs(1);

pub struct Auth {
    password: Option<String>,
    /// What a signed-in phone's cookie holds.
    session: String,
    failures: Mutex<VecDeque<Instant>>,
}

/// The session key for `password`: HMAC-SHA256 keyed with the password, hex.
fn session_key(password: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(password.as_bytes()).expect("HMAC takes any key length");
    mac.update(b"comfy-feed session v1");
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
        let session = password.as_deref().map(session_key).unwrap_or_default();
        Auth { password, session, failures: Mutex::new(VecDeque::new()) }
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

    /// Check `given` as the password, counting a miss. `None` when locked out.
    async fn check(&self, given: &str) -> Option<bool> {
        if self.locked(Instant::now()) {
            return None;
        }
        let ok = self.password.as_deref().is_some_and(|p| same(given, p));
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

pub async fn require_login(State(auth): State<std::sync::Arc<Auth>>, req: Request, next: Next) -> Response {
    if auth.password.is_none() {
        return next.run(req).await;
    }
    if cookie(&req).is_some_and(|c| same(&c, &auth.session)) {
        return next.run(req).await;
    }
    if let Some(given) = bearer(&req) {
        return match auth.check(&given).await {
            Some(true) => next.run(req).await,
            Some(false) => (StatusCode::UNAUTHORIZED, "Wrong password").into_response(),
            None => (StatusCode::TOO_MANY_REQUESTS, "Too many wrong passwords").into_response(),
        };
    }
    match (req.method().clone(), req.uri().path()) {
        (Method::POST, "/login") => {
            let body = axum::body::to_bytes(req.into_body(), 4096).await.unwrap_or_default();
            let given = form_field(&String::from_utf8_lossy(&body), "password").unwrap_or_default();
            match auth.check(&given).await {
                Some(true) => Response::builder()
                    .status(StatusCode::SEE_OTHER)
                    .header(header::LOCATION, "/")
                    .header(
                        header::SET_COOKIE,
                        format!("{}={}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Lax", COOKIE, auth.session),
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
    fn comparison_needs_the_whole_value() {
        assert!(same("abc", "abc"));
        assert!(!same("abc", "abd"));
        assert!(!same("ab", "abc"));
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

    #[tokio::test]
    async fn locked_out_even_with_the_right_password() {
        let auth = Auth::new(Some("pw".into()));
        for _ in 0..MAX_FAILURES {
            auth.record_failure(Instant::now());
        }
        assert_eq!(auth.check("pw").await, None);
    }
}
