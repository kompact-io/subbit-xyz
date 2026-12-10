use std::net::AddrParseError;
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use tokio::time::{MissedTickBehavior, interval};
use tracing::{debug, info, warn};

use subbit_index::ingest::{Ingest, Tick};
use subbit_index::metrics::Metrics;
use subbit_index::server::{Ready, router};
use subbit_index::state::IndexState;
use subbit_index::{CardanoError, Config};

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
    /// Run the lineage poller and server
    Run,
}

/// A still-failing tick re-warns every this many ticks (5 min at the default 30s poll).
const STILL_FAILING_EVERY: u64 = 10;

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error(transparent)]
    Config(#[from] subbit_config::Error),
    #[error(transparent)]
    Cardano(#[from] CardanoError),
    #[error("{field} {value:?}: {source}")]
    Addr {
        field: &'static str,
        value: String,
        source: AddrParseError,
    },
}

fn parse_addr(field: &'static str, value: &str) -> Result<std::net::SocketAddr, Error> {
    value.parse().map_err(|source| Error::Addr {
        field,
        value: value.to_string(),
        source,
    })
}

impl Cli {
    async fn run(self) -> Result<(), Error> {
        let sources = self
            .config
            .into_sources(Path::new("./subbit-index-config.toml"), "SUBBIT_INDEX_");

        let config: Config = sources.load()?;
        config.cardano.check()?;
        let metrics = Arc::new(Metrics::default());
        let state = Arc::new(RwLock::new(IndexState::new(
            config.cardano.spec(),
            config.state_config(),
        )));
        let poll_interval = Duration::from_secs(config.poll_interval_secs);

        if let Some(telemetry) = &config.telemetry {
            let listen = parse_addr("telemetry.listen", &telemetry.listen)?;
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
                    tracing::error!(error = %e, "telemetry_listener_exited");
                }
            });
        }

        let listen = parse_addr("listen", &config.listen)?;
        let app = router(
            Arc::clone(&state) as Arc<dyn subbit_index::server::Source>,
            Arc::clone(&metrics),
        );
        tokio::spawn(async move {
            if let Err(e) = subbit_telemetry::serve(listen, app).await {
                tracing::error!(error = %e, "listener_exited");
            }
        });
        info!(addr = %listen, "started");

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
        // Consecutive failed ticks: logs fire on the ok/failing transitions.
        let mut failures = 0u64;
        // Logged once per streak of prunes that find no cutoff.
        let mut cutoff_missing = false;
        loop {
            ticker.tick().await;
            n += 1;
            let started = Instant::now();
            match ingest.tick().await {
                Ok(outcome) => {
                    metrics.tick_ok(started.elapsed());
                    if failures > 0 {
                        info!(tick = n, failures, "tick_recovered");
                        failures = 0;
                    }
                    // `ingest` logs `rebuilt` itself.
                    if outcome == Tick::Delta {
                        debug!(tick = n, "delta_applied");
                    }
                    // Storage follows Floe's pruning; only the server prunes.
                    if last_prune.is_none_or(|t| t.elapsed() >= prune_interval) {
                        last_prune = Some(Instant::now());
                        let found = ingest.prune().await.is_some();
                        if !found && !cutoff_missing {
                            info!(tick = n, "prune_cutoff_missing");
                        } else if !found {
                            debug!(tick = n, "prune_cutoff_missing");
                        }
                        cutoff_missing = !found;
                    }
                }
                Err(e) => {
                    metrics.tick_err(started.elapsed());
                    failures += 1;
                    if failures == 1 {
                        warn!(tick = n, error = %e, "tick_failed");
                    } else if failures.is_multiple_of(STILL_FAILING_EVERY) {
                        warn!(tick = n, failures, error = %e, "tick_still_failing");
                    } else {
                        debug!(tick = n, failures, error = %e, "tick_failed");
                    }
                }
            }
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    subbit_telemetry::init_tracing("info");
    match Cli::parse().run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %e, "startup_failed");
            ExitCode::FAILURE
        }
    }
}
