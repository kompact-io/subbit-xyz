use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use tokio::time::{Duration as TokioDuration, interval};
use tracing::{info, warn};

use subbit_index::lineage::build_channels;
use subbit_index::metrics::Metrics;
use subbit_index::{Config, Gate};

pub fn write_config(config: &Config, path: &Path) -> anyhow::Result<()> {
    std::fs::write(path, toml::to_string_pretty(config)?)?;
    Ok(())
}

#[derive(Parser)]
#[command(
    name = "lineage-index",
    about = "Reconstructs full channel lineage from Floe and posts it to /v1/a/index (mimic-aware)",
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
    /// Run the lineage poller
    Run,
}

/// Why a tick did not post. Each is a `warn` and a retry next tick;
/// readiness goes 503 once they persist past two poll intervals.
#[derive(Debug, thiserror::Error)]
enum TickError {
    #[error("building lineage output: {0}")]
    Build(floe_client::Error),
    #[error("posting to gate: {0}")]
    Post(#[from] subbit_index::gate::Error),
}

struct Poller {
    floe: floe_client::grpc::Client,
    spec: subbit_floe::ChannelSpec,
    gate: Gate,
    metrics: Arc<Metrics>,
}

impl Poller {
    #[tracing::instrument(skip(self))]
    async fn tick(&mut self, tick: u64) -> Result<(), TickError> {
        let output = build_channels(&mut self.floe, &self.spec)
            .await
            .map_err(TickError::Build)?;
        self.metrics.observe(&output);
        info!(
            count = output.channels.len(),
            tip_height = output.tip.height,
            "posting lineage output"
        );
        let posted = self.gate.send_output(&output).await;
        self.metrics.posted(posted.is_ok());
        let result = posted?;
        info!(status = result.status, "posted");
        Ok(())
    }
}

/// Readiness: the last good tick is younger than two poll intervals.
#[derive(Clone)]
struct Ready {
    metrics: Arc<Metrics>,
    max_age: Duration,
}

impl subbit_telemetry::Ready for Ready {
    fn ready(&self) -> Result<(), String> {
        self.metrics.last_ok.check("last good tick", self.max_age)
    }
}

impl Cli {
    async fn run(self) -> anyhow::Result<()> {
        let sources = self
            .config
            .into_sources(Path::new("./subbit-lineage-index-config.toml"));

        if let Command::Init = self.command {
            write_config(&Config::default(), sources.base)?;
            println!("wrote demo config to {}", sources.base.display());
            return Ok(());
        }

        let config: Config = sources.load()?;
        let metrics = Arc::new(Metrics::default());
        let poll_interval = Duration::from_secs(config.poll_interval_secs);

        if let Some(telemetry) = &config.telemetry {
            let listen = telemetry
                .listen
                .parse()
                .map_err(|e| anyhow::anyhow!("telemetry.listen {:?}: {e}", telemetry.listen))?;
            let ready = Ready {
                metrics: Arc::clone(&metrics),
                max_age: poll_interval * 2,
            };
            let render_metrics = Arc::clone(&metrics);
            let router = subbit_telemetry::health_router(ready).merge(
                subbit_telemetry::metrics_router(move || render_metrics.render()),
            );
            tokio::spawn(async move {
                if let Err(e) = subbit_telemetry::serve(listen, router).await {
                    tracing::error!(error = %e, "telemetry listener exited");
                }
            });
        }

        config.cardano.check()?;
        let mut poller = Poller {
            floe: floe_client::grpc::Client::connect(&config.cardano.endpoint).await?,
            spec: config.cardano.spec(),
            gate: Gate::new(config.gate.clone()),
            metrics,
        };
        let mut ticker = interval(TokioDuration::from_secs(config.poll_interval_secs));
        let mut n = 0u64;
        loop {
            ticker.tick().await;
            n += 1;
            let started = Instant::now();
            match poller.tick(n).await {
                Ok(()) => poller.metrics.tick_ok(started.elapsed()),
                Err(e) => {
                    poller.metrics.tick_err(started.elapsed());
                    warn!(tick = n, error = %e, "tick failed, will retry next tick");
                }
            }
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    subbit_telemetry::init_tracing("info");
    Cli::parse().run().await
}
