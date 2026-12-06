use super::actions::bucket_kind;
use super::listing::{
    acquire_feed_watcher, as_listed, cached_listing, normalize_folder_key, path_key, truthy,
    with_dimensions, FeedQuery, ImageEntry, ImageInfoResponse, ImageQuery, ImagesPage, ImagesQuery,
    InfoQuery, Order, SfwCtx, SubfoldersQuery, ThumbQuery, DEFAULT_PAGE, MAX_PAGE,
};
use super::roots::{authorize_path, ensure_roots_async};
use super::{FeedEvent, FeedHost, MobileState, SharedState, BENCH_HTML};
use crate::nsfw::NsfwMatcher;
use axum::{
    body::Body,
    extract::{Query, State},
    http::StatusCode,
    response::sse::{Event, KeepAlive, Sse},
    response::{Html, IntoResponse, Response},
    Json,
};
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::HashMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;
use tokio_util::io::ReaderStream;

pub(super) async fn root_handler(State(state): State<SharedState>) -> Html<Cow<'static, str>> {
    if let Some(page) = BENCH_HTML
        .get()
        .and_then(|p| std::fs::read_to_string(p).ok())
    {
        return Html(page.into());
    }
    let html = state.lock().unwrap().index_html.clone();
    Html(html)
}

pub(super) async fn get_state_handler(State(state): State<SharedState>) -> Json<MobileState> {
    let gs = state.lock().unwrap();
    Json(gs.state.clone())
}

pub(super) async fn get_subfolders_handler(
    State(state): State<SharedState>,
    Query(query): Query<SubfoldersQuery>,
) -> impl IntoResponse {
    let path_buf = PathBuf::from(&query.path);
    let resolved_roots = ensure_roots_async(&state).await;
    if !authorize_path(path_buf.clone(), resolved_roots).await {
        log::warn!("Access denied for subfolders: {:?}", path_buf);
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }

    let res = tokio::task::spawn_blocking(move || {
        let mut folders = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&path_buf) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    let name = p
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    if !name.starts_with('.') {
                        folders.push(serde_json::json!({
                            "path": p.to_string_lossy(),
                            "name": name
                        }));
                    }
                }
            }
        }
        let is_bucket =
            |v: &serde_json::Value| bucket_kind(v["name"].as_str().unwrap_or("")).is_some();
        folders.sort_by(|a, b| {
            is_bucket(a).cmp(&is_bucket(b)).then_with(|| {
                a["name"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(b["name"].as_str().unwrap_or(""))
            })
        });
        folders
    })
    .await;

    match res {
        Ok(folders) => Json(folders).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub(super) fn filter_entries_by_query(
    entries: &[ImageEntry],
    raw_q: &str,
    folder: &str,
    host: Option<&dyn FeedHost>,
) -> Vec<ImageEntry> {
    let mut pos_terms = Vec::new();
    let mut neg_terms = Vec::new();
    for part in raw_q.split(',') {
        let t = part.trim().to_lowercase();
        if t.is_empty() {
            continue;
        }
        if let Some(neg) = t.strip_prefix('-') {
            let neg = neg.trim();
            if !neg.is_empty() {
                neg_terms.push(neg.to_string());
            }
        } else {
            pos_terms.push(t);
        }
    }
    if pos_terms.is_empty() && neg_terms.is_empty() {
        return entries.to_vec();
    }

    let mut indexed = HashMap::new();
    if let Some(h) = host {
        let scope = comfy_core::normalize_folder_scope(folder);
        for (p, prompt) in h.folder_prompts(&scope) {
            let base = Path::new(&p)
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if !base.is_empty() {
                indexed.insert(base, prompt.map(|s| s.to_lowercase()));
            }
        }
    }

    entries
        .par_iter()
        .filter_map(|entry| {
            let lower_name = entry.name.to_lowercase();
            // Short-circuit: a negative match in the filename always excludes the entry.
            if neg_terms.iter().any(|t| lower_name.contains(t)) {
                return None;
            }
            // Short-circuit: if there are no negative terms and all positive terms match the
            // filename, avoid any metadata read from disk.
            if neg_terms.is_empty() && pos_terms.iter().all(|t| lower_name.contains(t)) {
                return Some(entry.clone());
            }

            let prompt_lower = if let Some(p) = indexed.get(&lower_name) {
                p.clone()
            } else if let Some(h) = host {
                h.read_metadata(Path::new(&entry.path))
                    .ok()
                    .and_then(|m| m.prompt)
                    .map(|s| s.to_lowercase())
            } else {
                None
            };
            let p_str = prompt_lower.as_deref().unwrap_or("");
            let matches_pos = pos_terms
                .iter()
                .all(|t| lower_name.contains(t) || p_str.contains(t));
            let matches_neg = neg_terms
                .iter()
                .any(|t| lower_name.contains(t) || p_str.contains(t));
            if matches_pos && !matches_neg {
                Some(entry.clone())
            } else {
                None
            }
        })
        .collect()
}

pub(super) async fn get_images_handler(
    State(state): State<SharedState>,
    Query(query): Query<ImagesQuery>,
) -> impl IntoResponse {
    let folder = query.folder.clone();

    let resolved_roots = ensure_roots_async(&state).await;
    let (nsfw_tags, host) = {
        let gs = state.lock().unwrap();
        (gs.settings.nsfw_tags.clone(), gs.host.clone())
    };
    if !authorize_path(PathBuf::from(&folder), resolved_roots).await {
        log::warn!("Access denied for images: {:?}", folder);
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }

    let sfw_mode = truthy(&query.sfw);
    let order = Order::parse(query.sort.as_deref());
    let tail = truthy(&query.tail);
    let limit = query.limit.unwrap_or(DEFAULT_PAGE).min(MAX_PAGE);
    let offset_req = query.offset.unwrap_or(0);
    let locate = query.locate.clone();
    let after = query.after.clone();
    let before = query.before.clone();
    let search_q = query.q.clone().unwrap_or_default();

    let sfw_key = sfw_mode.then(|| {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        nsfw_tags.hash(&mut h);
        h.finish()
    });

    let page = tokio::task::spawn_blocking(move || {
        let host_for_sfw = host.clone();
        let (listing, base_index) =
            cached_listing(&folder, order, sfw_key, host.as_deref(), || {
                if !sfw_mode {
                    return None;
                }
                let matcher = NsfwMatcher::new(&nsfw_tags);
                if matcher.is_empty() {
                    return None;
                }
                let mut indexed = HashMap::new();
                if let Some(host) = &host_for_sfw {
                    let scope = comfy_core::normalize_folder_scope(&folder);
                    for (p, prompt) in host.folder_prompts(&scope) {
                        let base = Path::new(&p)
                            .file_name()
                            .map(|n| n.to_string_lossy().to_lowercase())
                            .unwrap_or_default();
                        if !base.is_empty() {
                            indexed.insert(base, prompt);
                        }
                    }
                }
                Some(SfwCtx { matcher, indexed })
            });

        let filtered_entries: Cow<'_, [ImageEntry]> = if search_q.trim().is_empty() {
            Cow::Borrowed(&listing.entries)
        } else {
            Cow::Owned(filter_entries_by_query(
                &listing.entries,
                &search_q,
                &folder,
                host.as_deref(),
            ))
        };
        let filtered_index: Cow<'_, HashMap<String, usize>> = if search_q.trim().is_empty() {
            Cow::Borrowed(&base_index)
        } else {
            Cow::Owned(
                filtered_entries
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (path_key(&e.path), i))
                    .collect(),
            )
        };

        let total = filtered_entries.len();

        let find = |want: &str| filtered_index.get(&path_key(want)).copied();
        let locate_index = locate.as_deref().and_then(find);
        let after_index = after.as_deref().and_then(find);
        let before_index = before.as_deref().and_then(find);

        let (offset, end) = if tail {
            (total.saturating_sub(limit), total)
        } else if let Some(i) = locate_index {
            let o = i.saturating_sub(2);
            (o, o.saturating_add(limit).min(total))
        } else if let Some(i) = after_index {
            let o = (i + 1).min(total);
            (o, o.saturating_add(limit).min(total))
        } else if let Some(i) = before_index {
            let e = i.min(total);
            (e.saturating_sub(limit), e)
        } else {
            let o = offset_req.min(total);
            (o, o.saturating_add(limit).min(total))
        };

        let asked_for_anchor = after.is_some() || before.is_some();
        ImagesPage {
            total,
            offset,
            images: with_dimensions(&filtered_entries[offset..end]),
            locate_index,
            has_more: end < total,
            anchor_found: !asked_for_anchor || after_index.is_some() || before_index.is_some(),
            hidden_nsfw: listing.hidden_nsfw,
            hidden_unknown: listing.hidden_unknown,
        }
    })
    .await;

    match page {
        Ok(page) => Json(page).into_response(),
        Err(e) => {
            log::error!("Failed to list images: {}", e);
            (StatusCode::INTERNAL_SERVER_ERROR, "Failed to list folder").into_response()
        }
    }
}

pub(super) async fn get_info_handler(
    State(state): State<SharedState>,
    Query(query): Query<InfoQuery>,
) -> Response {
    let path_buf = PathBuf::from(&query.path);
    let resolved_roots = ensure_roots_async(&state).await;
    let host = { state.lock().unwrap().host.clone() };
    if !authorize_path(path_buf.clone(), resolved_roots).await {
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }

    let res = tokio::task::spawn_blocking(move || {
        let mut meta = host
            .as_ref()
            .and_then(|h| h.read_metadata(&path_buf).ok())
            .unwrap_or_default();
        if meta.prompt.is_none() {
            if let (Some(h), Some(parent), Some(fname)) = (
                host.as_ref(),
                path_buf.parent().map(|p| p.to_string_lossy().to_string()),
                path_buf
                    .file_name()
                    .map(|n| n.to_string_lossy().to_lowercase()),
            ) {
                let scope = comfy_core::normalize_folder_scope(&parent);
                for (p, indexed_prompt) in h.folder_prompts(&scope) {
                    let base = Path::new(&p)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    if base == fname && indexed_prompt.is_some() {
                        meta.prompt = indexed_prompt;
                        break;
                    }
                }
            }
        }
        let (w, h) = image::image_dimensions(&path_buf)
            .map(|(w, h)| (Some(w), Some(h)))
            .unwrap_or((None, None));
        ImageInfoResponse {
            prompt: meta.prompt,
            enhanced_prompt: meta.enhanced_prompt,
            negative_prompt: meta.negative_prompt,
            steps: meta.steps,
            sampler: meta.sampler,
            cfg: meta.cfg,
            seed: meta.seed,
            model: meta.model,
            w,
            h,
        }
    })
    .await;

    match res {
        Ok(info) => Json(info).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// Sanitize a filename for an HTTP `Content-Disposition` `filename="..."` fallback so control
/// characters (`\r`, `\n`, `\0`, etc.), quotes, backslashes, and semicolons can never cause header
/// errors or injection.
pub fn sanitize_header_filename(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() && !matches!(c, '"' | '\\' | ';') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub(super) async fn get_image_handler(
    State(state): State<SharedState>,
    Query(query): Query<ImageQuery>,
) -> Response {
    let path_buf = PathBuf::from(&query.path);
    let resolved_roots = ensure_roots_async(&state).await;
    if !authorize_path(path_buf.clone(), resolved_roots).await {
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }

    let file = match tokio::fs::File::open(&path_buf).await {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return (StatusCode::NOT_FOUND, "Image not found").into_response()
        }
        Err(_) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to read image").into_response()
        }
    };

    let len_opt = file.metadata().await.ok().map(|m| m.len());
    let lower_path = query.path.to_lowercase();
    let mime = if lower_path.ends_with(".png") {
        "image/png"
    } else if lower_path.ends_with(".webp") {
        "image/webp"
    } else {
        "image/jpeg"
    };

    let mut builder = Response::builder().header(axum::http::header::CONTENT_TYPE, mime);
    if let Some(len) = len_opt {
        builder = builder.header(axum::http::header::CONTENT_LENGTH, len.to_string());
    }
    if truthy(&query.dl) {
        let name = path_buf
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "image".into());
        let encoded: String =
            percent_encoding::utf8_percent_encode(&name, percent_encoding::NON_ALPHANUMERIC)
                .to_string();
        let ascii = sanitize_header_filename(&name);
        builder = builder.header(
            axum::http::header::CONTENT_DISPOSITION,
            format!(
                "attachment; filename=\"{}\"; filename*=UTF-8''{}",
                ascii, encoded
            ),
        );
    }

    let stream = ReaderStream::new(file);
    builder.body(Body::from_stream(stream)).unwrap_or_else(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to build response",
        )
            .into_response()
    })
}

pub(super) const THUMB_SIZE: u32 = 384;

pub(super) fn thumb_permits() -> &'static tokio::sync::Semaphore {
    static PERMITS: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    PERMITS.get_or_init(|| tokio::sync::Semaphore::new(4))
}

pub(super) async fn get_thumb_handler(
    State(state): State<SharedState>,
    Query(query): Query<ThumbQuery>,
) -> Response {
    let resolved_roots = ensure_roots_async(&state).await;
    let host = { state.lock().unwrap().host.clone() };
    if !authorize_path(PathBuf::from(&query.path), resolved_roots).await {
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }

    let Some(host) = host else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Server host not available",
        )
            .into_response();
    };

    let Ok(_permit) = thumb_permits().acquire().await else {
        return (StatusCode::SERVICE_UNAVAILABLE, "Shutting down").into_response();
    };
    let path = query.path.clone();
    let size = query.size.unwrap_or(THUMB_SIZE).clamp(64, 2048);
    let data = tokio::task::spawn_blocking(move || {
        host.thumbnail_file(&path, size)
            .and_then(|p| std::fs::read(p).map_err(|e| e.to_string()))
    })
    .await;

    match data {
        Ok(Ok(bytes)) => Response::builder()
            .header(axum::http::header::CONTENT_TYPE, "image/jpeg")
            .header(
                axum::http::header::CACHE_CONTROL,
                "private, max-age=31536000, immutable",
            )
            .body(Body::from(bytes))
            .unwrap_or_else(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to build response",
                )
                    .into_response()
            }),
        Ok(Err(e)) => {
            log::warn!("Thumbnail failed for {:?}: {}", query.path, e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to make thumbnail",
            )
                .into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub(super) async fn get_feed_handler(
    State(state): State<SharedState>,
    Query(query): Query<FeedQuery>,
) -> impl IntoResponse {
    let folder = query.folder.clone();
    let resolved_roots = ensure_roots_async(&state).await;
    if !authorize_path(PathBuf::from(&folder), resolved_roots).await {
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }

    let normalized = normalize_folder_key(&folder);
    let Some(subscription) = acquire_feed_watcher(&state, &normalized) else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to watch folder").into_response();
    };
    let sfw_mode = truthy(&query.sfw);
    let rx = { state.lock().unwrap().feed_tx.subscribe() };

    let stream = BroadcastStream::new(rx).filter_map(move |res| match res {
        Ok(ev) if ev.folder == subscription.folder => {
            if sfw_mode && ev.nsfw {
                return None;
            }
            let path = as_listed(&folder, &ev.path, &ev.folder);
            let ev = FeedEvent { path, ..ev };
            match Event::default().event("new-image").json_data(&ev) {
                Ok(e) => Some(Ok::<Event, Infallible>(e)),
                Err(_) => None,
            }
        }
        Err(tokio_stream::wrappers::errors::BroadcastStreamRecvError::Lagged(n)) => {
            log::warn!("Live feed subscriber lagged, {} event(s) dropped", n);
            None
        }
        _ => None,
    });

    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}
