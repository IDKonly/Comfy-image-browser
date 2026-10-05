//! The keep/drop study, as a page in the browser: read the library, make a round, read it back.
//!
//! Run it with `cargo run --release --bin preference-lab`, or `tools/preference-lab.bat`.

fn main() {
    tauri_app_lib::run_preference_lab();
}
