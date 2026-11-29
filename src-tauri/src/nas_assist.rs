//! Thin Tauri adapter for NAS-assisted folder browsing and the `nasimg:` custom protocol.

#[allow(unused_imports)]
pub use comfy_core::nas_assist::{
    dimensions, follow_changes, forget_mapping, list, list_blocking, metadata_blocking, original,
    thumbnail, tree, FolderNode,
};

/// The `nasimg:` protocol the page loads originals of NAS folders from.
pub async fn serve_original(uri_path: &str) -> tauri::http::Response<Vec<u8>> {
    let resp = comfy_core::nas_assist::fetch_original_for_uri(uri_path).await;
    tauri::http::Response::builder()
        .status(resp.status)
        .header("Content-Type", resp.content_type)
        // The crop tool draws originals onto a canvas.
        .header("Access-Control-Allow-Origin", "*")
        .header("Cache-Control", "private, max-age=300")
        .body(resp.body)
        .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()))
}
