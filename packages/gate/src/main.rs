use std::net::{AddrParseError, SocketAddr};
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};

use subbit_gate::{
    Config, Ctx,
    app::{self, AppState},
    ctx::FromConfigError,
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
    /// Run the server
    Serve,
}

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("config: {0}")]
    Config(#[from] subbit_config::Error),
    #[error("{field} {value:?}: {source}")]
    Addr {
        field: &'static str,
        value: String,
        source: AddrParseError,
    },
    #[error(transparent)]
    Ctx(#[from] FromConfigError),
    #[error("index.url {url:?}: {source}")]
    IndexUrl {
        url: String,
        source: subbit_index_client::Error,
    },
    #[error("runtime: {0}")]
    Runtime(std::io::Error),
    #[error("bind {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        source: std::io::Error,
    },
    #[error("serve: {0}")]
    Serve(std::io::Error),
}

fn addr(field: &'static str, value: &str) -> Result<SocketAddr, Error> {
    value.parse().map_err(|source| Error::Addr {
        field,
        value: value.to_string(),
        source,
    })
}

impl Command {
    async fn run(self, sources: subbit_config::Sources<'_>) -> Result<(), Error> {
        let config: Config = sources.load()?;
        match self {
            Command::Serve => Self::serve(config).await,
        }
    }

    /// Either listener ending ends the process.
    async fn serve(mut config: Config) -> Result<(), Error> {
        let listen = addr("listen", &config.listen)?;
        let metrics = config.metrics.take();
        let metrics_listen = metrics
            .as_ref()
            .map(|m| addr("metrics.listen", &m.listen))
            .transpose()?;
        let health = config.health;
        let index = config.index.clone();
        let ctx = Arc::new(Ctx::from_config(config)?);
        if let Some(source) = index {
            let client = subbit_index_client::http::cbor::Client::new(&source.url).map_err(
                |source_err| Error::IndexUrl {
                    url: source.url.clone(),
                    source: source_err,
                },
            )?;
            tracing::info!(url = %source.url, "index_pull_started");
            tokio::spawn(index_pull::run(
                ctx.clone(),
                client,
                source.poll_interval,
                source.max_items,
            ));
        }
        let state = AppState::new(ctx, health);
        let app = app::router(state.clone());
        let listener = tokio::net::TcpListener::bind(listen)
            .await
            .map_err(|source| Error::Bind {
                addr: listen,
                source,
            })?;
        tracing::info!(
            addr = %listen,
            metrics_addr = metrics_listen.map(tracing::field::display),
            "started"
        );
        let public = axum::serve(listener, app);
        match (metrics, metrics_listen) {
            (Some(metrics), Some(metrics_listen)) => {
                let private = subbit_telemetry::serve(
                    metrics_listen,
                    app::metrics_router(state, metrics.channel_scan_interval),
                );
                tokio::try_join!(public, private).map_err(Error::Serve)?;
            }
            _ => public.await.map_err(Error::Serve)?,
        }
        Ok(())
    }
}

fn init_tracing() {
    #[cfg(feature = "console")]
    {
        // Silent unless built with `RUSTFLAGS="--cfg tokio_unstable"`.
        console_subscriber::init();
    }
    #[cfg(not(feature = "console"))]
    {
        subbit_telemetry::init_tracing("info");
    }
}

/// Not `#[tokio::main]`, so `TOKIO_WORKER_THREADS` can override the worker
/// count without a rebuild (see `benches/worker_threads.rs`).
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

fn main() -> ExitCode {
    init_tracing();
    let cli = Cli::parse();
    let sources = cli.config.into_sources(
        std::path::Path::new("subbit-gate-config.toml"),
        "SUBBIT_GATE_",
    );
    let result = build_runtime()
        .map_err(Error::Runtime)
        .and_then(|rt| rt.block_on(cli.command.run(sources)));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %e, "startup_failed");
            ExitCode::FAILURE
        }
    }
}
