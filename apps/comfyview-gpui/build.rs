fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Windows MSVC defaults the main-thread stack to 1 MiB, which unoptimized debug GPUI
    // frames can exceed during shell/overlay initialization. Reserve 8 MiB (matching
    // Linux/macOS default) so both debug and release binaries launch reliably.
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os == "windows" && target_env == "msvc" {
        println!("cargo:rustc-link-arg-bin=comfyview-gpui=/STACK:8388608");
    }
}
