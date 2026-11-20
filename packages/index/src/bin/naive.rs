use std::path::Path;

use clap::{Parser, Subcommand};
use tokio::time::{Duration as TokioDuration, interval};
use tracing::{info, warn};

use subbit_index::gate::Gate;
use subbit_index::naive::{Config, rows_from_utxos};

/// Naive client: polls chain state and posts every matching channel's
/// current (keytag -> backing) every tick. Closed channels post as
/// `Backing: None`.
#[derive(Parser)]
#[command(
    name = "naive-index",
    about = "Submits whatever it sees at tip as backing (after filter)",
    version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("GIT_HASH"), ")"),
)]
struct Cli {
    #[command(flatten)]
    config: subbit_config::Args,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write a demo config (TOML) to start from
    Init,
    /// Run the naive poller
    Run,
}

impl Cli {
    async fn run(self) -> anyhow::Result<()> {
        let sources = self
            .config
            .into_sources(Path::new("./subbit-naive-index-config.toml"));

        if let Command::Init = self.command {
            Config::write_default(sources.base)?;
            println!("wrote demo config to {}", sources.base.display());
            return Ok(());
        }

        let config: Config = sources.load()?;
        config.cardano.check()?;
        let mut cardano = floe_client::grpc::Client::connect(&config.cardano.endpoint).await?;
        let client = Gate::new(config.endpoint.clone());
        let mut ticker = interval(TokioDuration::from_secs(config.poll_interval_secs));
        loop {
            ticker.tick().await;

            let utxos =
                subbit_floe::search_live(&mut cardano, config.cardano.spec().validator_hash, None)
                    .await?;
            let rows = rows_from_utxos(&utxos, &config);
            info!(count = rows.len(), "posting naive rows");
            match client.send(rows).await {
                Ok(result) => info!(status = result.status, "posted"),
                Err(e) => warn!(error = %e, "send failed, will retry next tick"),
            }
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    subbit_telemetry::init_tracing("info");
    Cli::parse().run().await
}
