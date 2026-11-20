//! Subbit console via default native UI.
//!
//! `run` has already reported any error (human or `--json`).
fn main() {
    if subbit_console::ui::cli::run().is_err() {
        std::process::exit(1);
    }
}
