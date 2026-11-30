//! Spawns the `subbit-gate` binary.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::bail;
use tokio::process::Child;

use crate::process::spawn_with_config;

pub(crate) struct Process {
    _child: Child,
    _dir: tempfile::TempDir,
    addr: SocketAddr,
    metrics_addr: SocketAddr,
    pid: u32,
}

impl Process {
    pub(crate) async fn spawn(mut config: subbit_gate::Config) -> anyhow::Result<Self> {
        let addr = free_local_addr()?;
        let addr_arg = addr.to_string();
        // Reserved the same way as `addr` -- bind to find a free port, then let
        // the spawned gate rebind it (per `MetricsConfig::listen`'s own doc:
        // private, not meant to be reached publicly, loopback here is correct).
        let metrics_addr = free_local_addr()?;
        config.metrics = Some(subbit_gate::config::MetricsConfig {
            listen: metrics_addr.to_string(),
            channel_scan_interval: Duration::from_secs(30),
        });
        // Created ahead of spawn_with_config so db_path can point inside it too.
        let dir = tempfile::tempdir()?;
        config.db.db_path = dir.path().join("db.redb").to_string_lossy().into_owned();
        let child = spawn_with_config(
            &dir,
            "subbit-gate",
            &config,
            &["serve", "--listen", &addr_arg],
        )?;

        wait_ready(addr).await?;
        let pid = super::pid(&child)?;

        Ok(Self {
            _child: child,
            _dir: dir,
            addr,
            metrics_addr,
            pid,
        })
    }

    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    pub(crate) fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub(crate) fn metrics_url(&self) -> String {
        format!("http://{}/metrics", self.metrics_addr)
    }
}

pub(crate) fn free_local_addr() -> anyhow::Result<SocketAddr> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?)
}

async fn wait_ready(addr: SocketAddr) -> anyhow::Result<()> {
    let url = format!("http://{addr}/v1/a/ious");
    let client = reqwest::Client::new();
    for _ in 0..100 {
        if client.get(&url).send().await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bail!("server at {addr} did not become ready in time")
}
