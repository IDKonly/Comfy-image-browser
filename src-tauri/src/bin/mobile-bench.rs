//! The phone page against the real mobile server, without the desktop app: for measuring the grid
//! (listing, thumbnail generation, page memory) on a folder of realistic size.
//!
//! `cargo run --release --bin mobile-bench -- <folder> [--port 4883] [--generate 1500 [--flat]] [--html <file>]`
//!
//! `--generate N` first fills `<folder>` with N synthetic PNGs at SDXL output sizes (skipping
//! files already there); with `--flat` they are single-colour (a few KB each, real pixel sizes),
//! for folders of tens of thousands where only listing and layout are being measured. `--html` serves the page from that file on every load instead of the copy
//! compiled in, so page edits need only a reload. Keep/Trash need the app's database, so they fail in this harness.

use std::path::Path;

const SIZES: [(u32, u32); 6] = [(832, 1216), (1152, 896), (1024, 1024), (768, 1344), (832, 1216), (1216, 832)];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let folder = args.first().cloned().expect("usage: mobile-bench <folder> [--port N] [--generate N]");
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).and_then(|v| v.parse::<u32>().ok());
    let port = flag("--port").unwrap_or(4883) as u16;

    if let Some(n) = flag("--generate") {
        std::fs::create_dir_all(&folder).expect("create folder");
        generate(Path::new(&folder), n, args.iter().any(|a| a == "--flat"));
    }
    let folder = std::fs::canonicalize(&folder).expect("folder").to_string_lossy().trim_start_matches(r"\\?\").to_string();
    println!("mobile-bench: serving {} on http://127.0.0.1:{}", folder, port);
    let html = args.iter().position(|a| a == "--html").and_then(|i| args.get(i + 1)).map(std::path::PathBuf::from);
    tauri_app_lib::run_mobile_bench(folder, port, html);
}

/// Smooth colour fields with a little grain: compresses like a real render (around a megabyte),
/// not like flat colour (tiny) or pure noise (huge), so decode and thumbnail costs are realistic.
fn generate(dir: &Path, n: u32, flat: bool) {
    let threads = std::thread::available_parallelism().map(|p| p.get()).unwrap_or(4) as u32;
    std::thread::scope(|s| {
        for t in 0..threads {
            s.spawn(move || {
                let mut i = t;
                while i < n {
                    let path = dir.join(format!("bench_{:05}.png", i));
                    if !path.exists() {
                        let (w, h) = SIZES[(i as usize) % SIZES.len()];
                        let (fx, fy, hue) = (1.0 + (i % 7) as f32, 1.0 + (i % 5) as f32, (i * 37 % 255) as f32);
                        let mut seed = i.wrapping_mul(2654435761).max(1);
                        let img = if flat {
                            image::RgbImage::from_pixel(w, h, image::Rgb([(hue as u8), 90, 160]))
                        } else { image::RgbImage::from_fn(w, h, |x, y| {
                            seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5;
                            let grain = (seed % 9) as f32 - 4.0;
                            let u = x as f32 / w as f32 * fx * 3.1;
                            let v = y as f32 / h as f32 * fy * 3.1;
                            let c = |k: f32| (128.0 + 90.0 * (u + k).sin() * (v - k).cos() + grain).clamp(0.0, 255.0) as u8;
                            image::Rgb([c(hue / 40.0), c(1.3), c(2.6 + hue / 90.0)])
                        }) };
                        img.save(&path).expect("write png");
                    }
                    i += threads;
                }
            });
        }
    });
    println!("mobile-bench: {} images in {}", n, dir.display());
}
