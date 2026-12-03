use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use tokio::time::{MissedTickBehavior, interval};
use tracing::{info, warn};

use subbit_index::Config;
use subbit_index::ingest::{Ingest, Tick};
use subbit_index::metrics::Metrics;
use subbit_index::server::{Ready, router};
use subbit_index::state::IndexState;

pub fn write_config(config: &Config, path: &Path) -> anyhow::Result<()> {
    std::fs::write(path, toml::to_string_pretty(config)?)?;
    Ok(())
}

#[derive(Parser)]
#[command(
    name = "subbit-index",
    about = "In-memory cache over Floe: reconstructs channel lineage and serves it at /query/search-channels",
    version = subbit_build_info::version_line!(),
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
    /// Run the lineage poller and server
    Run,
}

impl Cli {
    async fn run(self) -> anyhow::Result<()> {
        let sources = self
            .config
            .into_sources(Path::new("./subbit-index-config.toml"), "SUBBIT_INDEX_");

        if let Command::Init = self.command {
            write_config(&Config::default(), sources.first())?;
            println!("wrote demo config to {}", sources.first().display());
            return Ok(());
        }

        let config: Config = sources.load()?;
        config.cardano.check()?;
        let metrics = Arc::new(Metrics::default());
        let state = Arc::new(RwLock::new(IndexState::new(
            config.cardano.spec(),
            config.state_config(),
        )));
        let poll_interval = Duration::from_secs(config.poll_interval_secs);

        if let Some(telemetry) = &config.telemetry {
            let listen = telemetry
                .listen
                .parse()
                .map_err(|e| anyhow::anyhow!("telemetry.listen {:?}: {e}", telemetry.listen))?;
            let ready = Ready {
                state: Arc::clone(&state),
                metrics: Arc::clone(&metrics),
                max_age: poll_interval * 2,
            };
            let render_metrics = Arc::clone(&metrics);
            let app = subbit_telemetry::health_router(ready, subbit_build_info::version_line!())
                .merge(subbit_telemetry::metrics_router(move || {
                    render_metrics.render()
                }));
            tokio::spawn(async move {
                if let Err(e) = subbit_telemetry::serve(listen, app).await {
                    tracing::error!(error = %e, "telemetry listener exited");
                }
            });
        }

        let listen = config
            .listen
            .parse()
            .map_err(|e| anyhow::anyhow!("listen {:?}: {e}", config.listen))?;
        let app = router(
            Arc::clone(&state) as Arc<dyn subbit_index::server::Source>,
            Arc::clone(&metrics),
        );
        tokio::spawn(async move {
            if let Err(e) = subbit_telemetry::serve(listen, app).await {
                tracing::error!(error = %e, "search listener exited");
            }
        });
        info!(%listen, "serving /query/search-channels");

        let mut ingest = Ingest::new(
            config.cardano.connect().await?,
            config.cardano.spec(),
            state,
            Arc::clone(&metrics),
        )
        .with_fork(Clone::clone)
        .with_floe_k(config.floe_k);
        let prune_interval = Duration::from_secs(config.prune_interval_secs);
        let mut last_prune: Option<Instant> = None;
        let mut ticker = interval(poll_interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut n = 0u64;
        loop {
            ticker.tick().await;
            n += 1;
            let started = Instant::now();
            match ingest.tick().await {
                Ok(outcome) => {
                    metrics.tick_ok(started.elapsed());
                    match outcome {
                        Tick::Delta => info!(tick = n, "delta applied"),
                        Tick::Rebuilt(r) => info!(tick = n, reason = r.as_str(), "rebuilt"),
                    }
                    // Storage follows Floe's pruning; only the server prunes.
                    if last_prune.is_none_or(|t| t.elapsed() >= prune_interval) {
                        last_prune = Some(Instant::now());
                        if ingest.prune().await.is_none() {
                            info!(tick = n, "no prune cutoff yet: no known point floe_k deep");
                        }
                    }
                }
                Err(e) => {
                    metrics.tick_err(started.elapsed());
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
