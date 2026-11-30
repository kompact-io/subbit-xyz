//! Spawns the `lineage-index` binary.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::Context;
use tokio::process::Child;

use crate::process::spawn_with_config;

/// How long the index may take to finish its first build (a cold walk of the chain).
const READY_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const READY_POLL: Duration = Duration::from_secs(2);
const READY_LOG_EVERY: Duration = Duration::from_secs(30);

pub(crate) struct Process {
    _child: Child,
    _dir: tempfile::TempDir,
    addr: SocketAddr,
    telemetry: SocketAddr,
    pid: u32,
}

impl Process {
    /// Spawns the index on a free loopback port (overriding `config.listen`), then waits
    /// for its first build: until then it answers 503 to every query.
    pub(crate) async fn spawn(mut config: subbit_index::Config) -> anyhow::Result<Self> {
        let addr = super::gate::free_local_addr()?;
        config.listen = addr.to_string();
        let telemetry = super::gate::free_local_addr()?;
        config.telemetry = Some(subbit_index::TelemetryConfig {
            listen: telemetry.to_string(),
        });
        println!("canary: index metrics at http://{telemetry}/metrics");
        let dir = tempfile::tempdir()?;
        let mut child = spawn_with_config(&dir, "lineage-index", &config, &["run"])?;
        wait_ready(&mut child, telemetry).await?;
        let pid = super::pid(&child)?;
        Ok(Self {
            _child: child,
            _dir: dir,
            addr,
            telemetry,
            pid,
        })
    }

    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    pub(crate) fn metrics_url(&self) -> String {
        format!("http://{}/metrics", self.telemetry)
    }

    /// Where `POST /query/search-channels` is served from.
    pub(crate) fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

/// Polls the telemetry listener's `/health/ready` until it answers 200 (first build done
/// and a recent good tick). Bails early if the child exits.
async fn wait_ready(child: &mut Child, telemetry: SocketAddr) -> anyhow::Result<()> {
    let url = format!("http://{telemetry}/health/ready");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?;
    let start = Instant::now();
    let mut last_log = start;
    loop {
        if let Some(status) = child.try_wait().context("polling lineage-index")? {
            anyhow::bail!("lineage-index exited before becoming ready: {status}");
        }
        let last_reason = match client.get(&url).send().await {
            Ok(resp) if resp.status().is_success() => {
                println!("canary: index ready after {}s", start.elapsed().as_secs());
                return Ok(());
            }
            Ok(resp) => {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                format!("{status}: {}", body.trim())
            }
            Err(e) => e.to_string(),
        };
        if start.elapsed() > READY_TIMEOUT {
            anyhow::bail!(
                "lineage-index not ready after {}s (last: {last_reason})",
                READY_TIMEOUT.as_secs()
            );
        }
        if last_log.elapsed() >= READY_LOG_EVERY {
            println!(
                "canary: waiting for index ({}s, {last_reason})",
                start.elapsed().as_secs()
            );
            last_log = Instant::now();
        }
        tokio::time::sleep(READY_POLL).await;
    }
}
