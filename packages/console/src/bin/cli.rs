//! Native CLI entry; `run` has already reported any error.
fn main() {
    if subbit_console::ui::cli::run().is_err() {
        std::process::exit(1);
    }
}
