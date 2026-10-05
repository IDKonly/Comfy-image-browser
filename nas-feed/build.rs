fn main() {
    // The shared modules under src-tauri/src leave out their Tauri commands and the desktop
    // index under this cfg.
    println!("cargo::rustc-check-cfg=cfg(feed_standalone)");
    println!("cargo:rustc-cfg=feed_standalone");
    for f in ["mobile_server.rs", "mobile_index.html", "metadata.rs", "nsfw.rs", "thumbnails.rs"] {
        println!("cargo:rerun-if-changed=../src-tauri/src/{}", f);
    }
}
