use std::net::SocketAddr;
use std::sync::Arc;

use clap::{Parser, Subcommand};

use subbit_gate::{
    Config, Ctx,
    app::{self, AppState},
    index_pull,
};

#[derive(Parser, Debug)]
#[command(
    name = "subbit-gate",
    about = "Manage server side L2 ops. Runs as a 'sidecar'",
    version = subbit_build_info::version_line!(),
)]
struct Cli {
    #[command(flatten)]
    config: subbit_config::Args,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Write a starter config.toml (default values) to --config and exit
    Init {
        /// Overwrite the file if it already exists
        #[arg(long)]
        force: bool,
    },
    /// Run the server
    Serve {
        /// Address to bind the HTTP server on
        #[arg(long, default_value = "127.0.0.1:7822")]
        listen: SocketAddr,
    },
}

impl Command {
    async fn run(self, sources: subbit_config::Sources<'_>) -> anyhow::Result<()> {
        if let Command::Init { force } = self {
            return Self::init(sources.base, force);
        }
        let config: Config = sources.load()?;
        match self {
            Command::Init { .. } => unreachable!(),
            Command::Serve { listen } => Self::serve(config, listen).await,
        }
    }

    fn init(base: &std::path::Path, force: bool) -> anyhow::Result<()> {
        if base.exists() && !force {
            anyhow::bail!(
                "{} already exists, pass --force to overwrite",
                base.display()
            );
        }
        write_config(base)?;
        println!("wrote starter config to {}", base.display());
        Ok(())
    }

    /// The public listener always; the private metrics listener only
    /// when `config.metrics` is set. Either one ending ends the process.
    async fn serve(mut config: Config, listen: SocketAddr) -> anyhow::Result<()> {
        let metrics = config.metrics.take();
        let health = config.health;
        let index = config.index.clone();
        let ctx = Arc::new(Ctx::from_config(config)?);
        if let Some(source) = index {
            let client = subbit_index_client::http::cbor::Client::new(&source.url)
                .map_err(|e| anyhow::anyhow!("index.url {:?}: {e}", source.url))?;
            tracing::info!(url = %source.url, "pulling channels from index");
            tokio::spawn(index_pull::run(
                ctx.clone(),
                client,
                source.poll_interval,
                source.max_items,
            ));
        }
        let state = AppState::new(ctx, health);
        let app = app::router(state.clone());
        let listener = tokio::net::TcpListener::bind(listen).await?;
        tracing::info!(%listen, metrics = metrics.is_some(), "Starting");
        let public = axum::serve(listener, app);
        match metrics {
            None => public.await?,
            Some(metrics) => {
                let metrics_listen: SocketAddr = metrics
                    .listen
                    .parse()
                    .map_err(|e| anyhow::anyhow!("metrics.listen {:?}: {e}", metrics.listen))?;
                let private = subbit_telemetry::serve(
                    metrics_listen,
                    app::metrics_router(state, metrics.channel_scan_interval),
                );
                tokio::try_join!(public, private)?;
            }
        }
        Ok(())
    }
}

fn init_tracing() {
    #[cfg(feature = "console")]
    {
        // Diagnostic only -- see `results-ii.md`.
        // Needs `RUSTFLAGS="--cfg tokio_unstable"` to actually emit the
        // task-level events tokio-console reads; without it this layer
        // is wired in but silent.
        console_subscriber::init();
        return;
    }
    #[cfg(not(feature = "console"))]
    subbit_telemetry::init_tracing("info");
}

/// Built by hand rather than `#[tokio::main]` so worker-thread count
/// is overridable at runtime (`TOKIO_WORKER_THREADS`), without a
/// rebuild -- needed to sweep it while diagnosing a throughput
/// ceiling (see `benches/worker_threads.rs`). Unset, this matches
/// `#[tokio::main]`'s own default (one worker per core).
fn build_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    if let Some(n) = std::env::var("TOKIO_WORKER_THREADS")
        .ok()
        .and_then(|n| n.parse::<usize>().ok())
    {
        builder.worker_threads(n);
    }
    builder.enable_all().build()
}

fn main() -> anyhow::Result<()> {
    init_tracing();
    let cli = Cli::parse();
    let sources = cli
        .config
        .into_sources(std::path::Path::new("subbit-gate-config.toml"));
    build_runtime()?.block_on(cli.command.run(sources))
}

// Config io
fn write_config(path: &std::path::Path) -> anyhow::Result<()> {
    let toml = toml::to_string_pretty(&Config::default())
        .map_err(|e| anyhow::anyhow!("serializing default config: {e}"))?;
    std::fs::write(path, toml)
        .map_err(|e| anyhow::anyhow!("writing config {}: {e}", path.display()))?;
    Ok(())
}
