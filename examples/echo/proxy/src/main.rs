use clap::Parser;

mod cli;
mod config;
mod proxy;
mod static_assets;

#[cfg(feature = "subbit")]
mod subbit;

use cli::Cli;

fn main() {
    subbit_telemetry::init_tracing("info");
    Cli::parse().run();
}
