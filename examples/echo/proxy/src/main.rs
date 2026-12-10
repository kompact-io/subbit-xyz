use std::process::ExitCode;

use clap::Parser;

mod cli;
mod config;
mod proxy;
mod static_assets;

#[cfg(feature = "subbit")]
mod subbit;

use cli::Cli;

fn main() -> ExitCode {
    subbit_telemetry::init_tracing("info");
    match Cli::parse().run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %e, "startup_failed");
            ExitCode::FAILURE
        }
    }
}
