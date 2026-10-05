//! Optional access token. With `FEED_TOKEN` set, every request needs it — as a bearer header
//! (the desktop app) or as a cookie (the phone). The phone gets the cookie once, from a small
//! login form or by opening `/?token=…`, and the page then works unchanged: its fetches, images
//! and live-feed stream are all same-origin and carry the cookie.

use axum::{
    extract::{Request, State},
    http::{header, StatusCode},
    middleware::Next,
    response::{Html, IntoResponse, Response},
};
use std::sync::Arc;

const COOKIE: &str = "cv_token";

/// Compare without stopping at the first difference.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| {
            percent_encoding::percent_decode_str(&v.replace('+', " ")).decode_utf8_lossy().to_string()
        })
    })
}

fn presented(req: &Request) -> Option<String> {
    let h = req.headers();
    if let Some(t) = h
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    {
        return Some(t.trim().to_string());
    }
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(&format!("{}=", COOKIE)).map(|v| {
            percent_encoding::percent_decode_str(v).decode_utf8_lossy().to_string()
        }))
}

pub async fn require_token(State(token): State<Arc<Option<String>>>, req: Request, next: Next) -> Response {
    let Some(token) = token.as_deref() else {
        return next.run(req).await;
    };
    if presented(&req).is_some_and(|t| same(&t, token)) {
        return next.run(req).await;
    }
    if req.uri().path() != "/" {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }
    match req.uri().query().and_then(|q| query_param(q, "token")) {
        Some(t) if same(&t, token) => {
            let value = percent_encoding::utf8_percent_encode(&t, percent_encoding::NON_ALPHANUMERIC);
            Response::builder()
                .status(StatusCode::SEE_OTHER)
                .header(header::LOCATION, "/")
                .header(
                    header::SET_COOKIE,
                    format!("{}={}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Lax", COOKIE, value),
                )
                .body(axum::body::Body::empty())
                .unwrap()
        }
        attempt => (StatusCode::UNAUTHORIZED, Html(login_page(attempt.is_some()))).into_response(),
    }
}

fn login_page(wrong: bool) -> String {
    let note = if wrong { r#"<p class="err">Wrong token.</p>"# } else { "" };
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
<form method="get" action="/">
<h2 style="margin:0">ComfyView</h2>{}
<input name="token" type="password" placeholder="Access token" autofocus autocomplete="current-password">
<button type="submit">Open</button>
</form></body></html>"#,
        note
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_tokens_are_decoded() {
        assert_eq!(query_param("token=a%2Bb&x=1", "token").as_deref(), Some("a+b"));
        assert_eq!(query_param("x=1&token=a+b", "token").as_deref(), Some("a b"));
        assert_eq!(query_param("tokens=1", "token"), None);
    }

    #[test]
    fn comparison_needs_the_whole_token() {
        assert!(same("abc", "abc"));
        assert!(!same("abc", "abd"));
        assert!(!same("ab", "abc"));
    }
}
