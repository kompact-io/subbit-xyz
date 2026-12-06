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

impl Args {
    async fn run(self) -> anyhow::Result<()> {
        let response = match &self.response {
            Some(path) => serde_json::from_slice(&std::fs::read(path)?)?,
            None => empty_response(),
        };
        let app = router(Arc::new(Fixed(response)), Arc::new(Metrics::default()));
        println!("mock-index serving on {}", self.listen);
        subbit_telemetry::serve(self.listen, app).await?;
        Ok(())
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    subbit_telemetry::init_tracing("info");
    Args::parse().run().await
}
