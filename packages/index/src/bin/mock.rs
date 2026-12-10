use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use subbit_index::metrics::Metrics;
use subbit_index::server::{Fixed, router};
use subbit_index_dto_http::{Point, SearchChannelsResponse};

/// Mock index server: answers every `POST /query/search-channels` with
/// one fixed page (an empty, ready index by default).
#[derive(Parser)]
struct Args {
    /// Address to serve on.
    #[arg(long, default_value = "127.0.0.1:7823")]
    listen: SocketAddr,
    /// JSON file holding the `SearchChannelsResponse` to serve.
    #[arg(long)]
    response: Option<PathBuf>,
}

fn empty_response() -> SearchChannelsResponse {
    let tip = Point {
        slot: 1,
        hash: [0u8; 32].into(),
        height: 1,
    };
    SearchChannelsResponse {
        intersect: None,
        items: vec![],
        point: tip,
        more: false,
        ledger_tip: tip,
        retained_depth: 2160,
    }
}

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("reading {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("parsing {path}: {source}")]
    Parse {
        path: String,
        source: serde_json::Error,
    },
    #[error("serving: {0}")]
    Serve(#[from] std::io::Error),
}

fn read_response(path: &std::path::Path) -> Result<SearchChannelsResponse, Error> {
    let path_str = || path.display().to_string();
    let bytes = std::fs::read(path).map_err(|source| Error::Read {
        path: path_str(),
        source,
    })?;
    serde_json::from_slice(&bytes).map_err(|source| Error::Parse {
        path: path_str(),
        source,
    })
}

impl Args {
    async fn run(self) -> Result<(), Error> {
        let response = match &self.response {
            Some(path) => read_response(path)?,
            None => empty_response(),
        };
        let app = router(Arc::new(Fixed(response)), Arc::new(Metrics::default()));
        tracing::info!(addr = %self.listen, "started");
        subbit_telemetry::serve(self.listen, app).await?;
        Ok(())
    }
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    subbit_telemetry::init_tracing("info");
    match Args::parse().run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %e, "exited");
            std::process::ExitCode::FAILURE
        }
    }
}
