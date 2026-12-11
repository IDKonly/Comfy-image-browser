//! Local folder tree browsing: drives and subfolders with image counts.

use std::path::Path;
#[cfg(any(windows, test))]
use std::time::{Duration, Instant};

use rayon::prelude::*;

pub use crate::types::FolderNode;

#[cfg(windows)]
const SLOW_DRIVE_PROBE_TIMEOUT: Duration = Duration::from_millis(400);

fn is_image(p: &Path) -> bool {
    p.extension()
        .map(|e| {
            matches!(
                e.to_string_lossy().to_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp"
            )
        })
        .unwrap_or(false)
}

/// Folders nobody opens to look at pictures: dot folders and Windows' own.
fn hidden(name: &str) -> bool {
    name.starts_with('.')
        || name.starts_with('$')
        || name.eq_ignore_ascii_case("System Volume Information")
}

fn inspect_subdir(e: std::fs::DirEntry) -> FolderNode {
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
        path: crate::paths::normalize_path(&e.path().to_string_lossy()),
        name: e.file_name().to_string_lossy().to_string(),
        images,
        has_children,
    }
}

/// The subfolders of `dir`, each with its image count and whether it has subfolders of its own.
pub fn local_subfolders(dir: &Path) -> Vec<FolderNode> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let dirs: Vec<std::fs::DirEntry> = entries
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter(|e| !hidden(&e.file_name().to_string_lossy()))
        .collect();
    let mut out: Vec<FolderNode> = if dirs.len() >= 4 {
        dirs.into_par_iter().map(inspect_subdir).collect()
    } else {
        dirs.into_iter().map(inspect_subdir).collect()
    };
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

/// Run detached parallel probes with a bounded wall-clock deadline so offline network/optical
/// drives never hang callers.
#[cfg(any(windows, test))]
fn probe_parallel_bounded<T, F>(items: Vec<(u8, T)>, timeout: Duration, probe: F) -> Vec<(u8, T)>
where
    T: Send + 'static,
    F: Fn(&T) -> bool + Send + Sync + Clone + 'static,
{
    if items.is_empty() {
        return Vec::new();
    }
    let total = items.len();
    let (tx, rx) = std::sync::mpsc::channel();
    for (idx, item) in items {
        let tx = tx.clone();
        let probe = probe.clone();
        std::thread::spawn(move || {
            let ok = probe(&item);
            let _ = tx.send((idx, item, ok));
        });
    }
    drop(tx);

    let deadline = Instant::now() + timeout;
    let mut found = Vec::new();
    let mut received = 0;
    while received < total {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        match rx.recv_timeout(remaining) {
            Ok((idx, item, ok)) => {
                received += 1;
                if ok {
                    found.push((idx, item));
                }
            }
            Err(_) => break,
        }
    }
    found
}

/// The available drives as tree roots.
///
/// On Windows, uses `GetLogicalDrives` + `GetDriveTypeW`: `DRIVE_FIXED` and `DRIVE_RAMDISK`
/// are verified synchronously, while `DRIVE_REMOTE` / `DRIVE_REMOVABLE` / `DRIVE_CDROM` are
/// probed in parallel detached threads with a bounded timeout (~400ms) so offline drives never hang.
pub fn drives() -> Vec<FolderNode> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
        // WinBase.h drive type constants
        const DRIVE_UNKNOWN: u32 = 0;
        const DRIVE_NO_ROOT_DIR: u32 = 1;
        const DRIVE_FIXED: u32 = 3;
        const DRIVE_RAMDISK: u32 = 6;

        let mask = unsafe { GetLogicalDrives() };
        let mut ready: Vec<(u8, String)> = Vec::new();
        let mut slow_probes: Vec<(u8, String)> = Vec::new();

        for bit in 0u8..26 {
            if mask & (1u32 << bit) == 0 {
                continue;
            }
            let letter = (b'A' + bit) as char;
            let root = format!("{letter}:/");
            let wide: [u16; 4] = [letter as u16, ':' as u16, '\\' as u16, 0];
            let dtype = unsafe { GetDriveTypeW(wide.as_ptr()) };
            if dtype == DRIVE_UNKNOWN || dtype == DRIVE_NO_ROOT_DIR {
                continue;
            }
            if dtype == DRIVE_FIXED || dtype == DRIVE_RAMDISK {
                if Path::new(&root).is_dir() {
                    ready.push((bit, root));
                }
            } else {
                slow_probes.push((bit, root));
            }
        }

        ready.extend(probe_parallel_bounded(
            slow_probes,
            SLOW_DRIVE_PROBE_TIMEOUT,
            |root| Path::new(root).is_dir(),
        ));
        ready.sort_by_key(|(bit, _)| *bit);
        ready
            .into_iter()
            .map(|(_, root)| FolderNode {
                name: root.trim_end_matches('/').to_string(),
                path: root,
                images: 0,
                has_children: true,
            })
            .collect()
    }
    #[cfg(not(windows))]
    {
        if Path::new("/").is_dir() {
            vec![FolderNode {
                name: "/".to_string(),
                path: "/".to_string(),
                images: 0,
                has_children: true,
            }]
        } else {
            Vec::new()
        }
    }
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
            image::RgbImage::new(2, 2)
                .save_with_format(root.join(f), image::ImageFormat::Png)
                .unwrap();
        }
        std::fs::write(root.join("b/notes.txt"), b"x").unwrap();
        let nodes = local_subfolders(root);
        let summary: Vec<_> = nodes
            .iter()
            .map(|n| (n.name.as_str(), n.images, n.has_children))
            .collect();
        assert_eq!(summary, [("A", 0, false), ("b", 2, true)]);
        assert!(
            !nodes[1].path.contains('\\'),
            "forward slashes, like the rest of the app"
        );
    }

    #[test]
    fn drives_include_the_system_drive() {
        let d = drives();
        #[cfg(windows)]
        assert!(
            d.iter().any(|n| n.path.eq_ignore_ascii_case("C:/")),
            "{:?}",
            d
        );
        #[cfg(not(windows))]
        assert!(d.iter().any(|n| n.path == "/"), "{:?}", d);
    }

    #[test]
    fn bounded_probe_does_not_hang_on_offline_probe() {
        let start = Instant::now();
        let res = probe_parallel_bounded(
            vec![(0, "fast".to_string()), (1, "hang".to_string())],
            Duration::from_millis(150),
            |name| {
                if name == "hang" {
                    std::thread::sleep(Duration::from_secs(6));
                }
                true
            },
        );
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "probe hung for {elapsed:?}"
        );
        assert_eq!(res, vec![(0, "fast".to_string())]);
    }

    #[test]
    fn subfolders_parallel_threshold_preserves_order_and_counts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for d in ["zeta", "Alpha", "beta/nested", "delta", "gamma", "epsilon"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for f in ["Alpha/1.png", "beta/2.jpg", "beta/3.webp", "zeta/4.png"] {
            image::RgbImage::new(2, 2)
                .save_with_format(root.join(f), image::ImageFormat::Png)
                .unwrap();
        }
        let nodes = local_subfolders(root);
        let summary: Vec<_> = nodes
            .iter()
            .map(|n| (n.name.as_str(), n.images, n.has_children))
            .collect();
        assert_eq!(
            summary,
            [
                ("Alpha", 1, false),
                ("beta", 2, true),
                ("delta", 0, false),
                ("epsilon", 0, false),
                ("gamma", 0, false),
                ("zeta", 1, false),
            ]
        );
    }
}
