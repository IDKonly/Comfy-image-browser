//! The keep/drop study, as a page in the browser: read the library, make a round, read it back.
//!
//! Run it with `cargo run --release --bin preference-lab`, or `experiments/preference-lab/preference-lab.bat`.

mod lab_cli;
mod preference_lab;

fn main() {
    preference_lab::run();
}
