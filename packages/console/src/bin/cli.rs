//! Native CLI entry; `run` has already reported any error.
fn main() {
    // Interactive: only warnings and errors reach stderr unless `RUST_LOG` says otherwise.
    subbit_telemetry::init_tracing("warn");
    if subbit_console::ui::cli::run().is_err() {
        std::process::exit(1);
    }
}
