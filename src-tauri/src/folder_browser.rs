//! The Open Folder dialog's tree: drives, then subfolders with how many images each holds.
//! Below the NAS mapping the server lists them (one request instead of a directory read per
//! subfolder through the network drive); everywhere else they are read here.

use crate::nas_assist::FolderNode;
use std::path::Path;

fn is_image(p: &Path) -> bool {
    p.extension()
        .map(|e| matches!(e.to_string_lossy().to_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp"))
        .unwrap_or(false)
}

/// Folders nobody opens to look at pictures: dot folders and Windows' own.
fn hidden(name: &str) -> bool {
    name.starts_with('.') || name.starts_with('$') || name.eq_ignore_ascii_case("System Volume Information")
}

/// The subfolders of `dir`, each with its image count and whether it has subfolders of its own.
fn local_subfolders(dir: &Path) -> Vec<FolderNode> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<FolderNode> = entries
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter(|e| !hidden(&e.file_name().to_string_lossy()))
        .map(|e| {
            let (mut images, mut has_children) = (0, false);
            if let Ok(inner) = std::fs::read_dir(e.path()) {
                for f in inner.flatten() {
                    match f.file_type() {
                        Ok(t) if t.is_dir() => has_children |= !hidden(&f.file_name().to_string_lossy()),
                        Ok(t) if t.is_file() && is_image(&f.path()) => images += 1,
                        _ => {}
                    }
                }
            }
            FolderNode {
                path: e.path().to_string_lossy().replace('\\', "/"),
                name: e.file_name().to_string_lossy().to_string(),
                images,
                has_children,
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

/// The drives there are, as tree roots.
fn drives() -> Vec<FolderNode> {
    (b'A'..=b'Z')
        .map(|l| format!("{}:/", l as char))
        .filter(|root| Path::new(root).is_dir())
        .map(|root| FolderNode { name: root.trim_end_matches('/').to_string(), path: root, images: 0, has_children: true })
        .collect()
}

/// `path`'s subfolders, or the drives when `path` is absent.
#[tauri::command]
pub async fn folder_tree(path: Option<String>) -> Result<Vec<FolderNode>, String> {
    let Some(path) = path else {
        return tauri::async_runtime::spawn_blocking(drives).await.map_err(|e| e.to_string());
    };
    match crate::nas_assist::tree(&path).await {
        Some(Ok(nodes)) => return Ok(nodes),
        Some(Err(e)) => log::warn!("[nas] folder tree of {} from the server failed ({}); reading the drive", path, e),
        None => {}
    }
    tauri::async_runtime::spawn_blocking(move || local_subfolders(Path::new(&path)))
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subfolders_count_their_images_and_skip_system_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for d in ["b/deeper", "A", ".git", "$RECYCLE.BIN"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for f in ["b/1.png", "b/2.JPG", "b/deeper/3.webp"] {
            image::RgbImage::new(2, 2).save_with_format(root.join(f), image::ImageFormat::Png).unwrap();
        }
        std::fs::write(root.join("b/notes.txt"), b"x").unwrap();
        let nodes = local_subfolders(root);
        let summary: Vec<_> = nodes.iter().map(|n| (n.name.as_str(), n.images, n.has_children)).collect();
        assert_eq!(summary, [("A", 0, false), ("b", 2, true)]);
        assert!(!nodes[1].path.contains('\\'), "forward slashes, like the rest of the app");
    }

    #[test]
    fn drives_include_the_system_drive() {
        let d = drives();
        assert!(d.iter().any(|n| n.path.eq_ignore_ascii_case("C:/")), "{:?}", d);
    }
}
