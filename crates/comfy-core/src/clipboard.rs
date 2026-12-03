//! OS clipboard helpers for copying decoded image pixels.

use std::borrow::Cow;
use std::path::Path;

use arboard::{Clipboard, ImageData};

/// Copy an image file's pixels onto the OS clipboard so it can be pasted into other apps.
///
/// Validates `target` against `root` (when provided) and ensures it is a plain file outside
/// system directories before decoding to RGBA and writing to the OS clipboard.
pub fn copy_image_to_clipboard(root: Option<&Path>, target: &Path) -> Result<(), String> {
    let resolved = match root {
        Some(r) => crate::paths::validate_path(r, target)?,
        None => target.to_path_buf(),
    };
    let checked = crate::paths::check_picked_file(&resolved)?;
    let img = image::open(&checked).map_err(|e| format!("Failed to open image: {}", e))?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    let image_data = ImageData {
        width: width as usize,
        height: height as usize,
        bytes: Cow::from(rgba.as_raw()),
    };
    let mut clipboard = Clipboard::new().map_err(|e| e.to_string())?;
    clipboard.set_image(image_data).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn rejects_outside_root_traversal_missing_dir_and_system_files() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("root");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let outside_img = outside.join("secret.png");
        image::RgbImage::new(2, 2)
            .save_with_format(&outside_img, image::ImageFormat::Png)
            .unwrap();

        // Outside root
        let err = copy_image_to_clipboard(Some(&root), &outside_img).unwrap_err();
        assert!(err.contains("Access denied"), "unexpected err: {err}");

        // Traversal via ..
        let err =
            copy_image_to_clipboard(Some(&root), &root.join("../outside/secret.png")).unwrap_err();
        assert!(err.contains("Access denied"), "unexpected err: {err}");

        // Missing file inside root
        let err = copy_image_to_clipboard(Some(&root), &root.join("missing.png")).unwrap_err();
        assert!(err.contains("Not found"), "unexpected err: {err}");

        // Directory inside root
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let err = copy_image_to_clipboard(Some(&root), &sub).unwrap_err();
        assert!(err.contains("Not a file"), "unexpected err: {err}");

        // System directory file (without root restriction)
        #[cfg(windows)]
        let system =
            std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("notepad.exe");
        #[cfg(not(windows))]
        let system = std::path::PathBuf::from("/etc/hosts");
        if system.exists() {
            let err = copy_image_to_clipboard(None, &system).unwrap_err();
            assert!(err.contains("system folder"), "unexpected err: {err}");
        }
    }
}
