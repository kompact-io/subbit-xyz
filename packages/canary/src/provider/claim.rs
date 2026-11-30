//! Spawns the `subbit-claim` binary.

use std::net::SocketAddr;

use tokio::process::Child;

use crate::process::spawn_with_config;

pub(crate) struct Process {
    _child: Child,
    _dir: tempfile::TempDir,
    pid: u32,
    telemetry: SocketAddr,
}

impl Process {
    /// Spawns the claim with its telemetry on a free loopback port (overriding
    /// `config.telemetry`) and prints the metrics URL.
    pub(crate) async fn spawn(mut config: subbit_claim::config::Config) -> anyhow::Result<Self> {
        let telemetry = super::gate::free_local_addr()?;
        config.telemetry = Some(subbit_claim::config::TelemetryConfig {
            listen: telemetry.to_string(),
        });
        println!("canary: claim metrics at http://{telemetry}/metrics");
        let dir = tempfile::tempdir()?;
        let child = spawn_with_config(&dir, "subbit-claim", &config, &["run"])?;
        let pid = super::pid(&child)?;
        Ok(Self {
            _child: child,
            _dir: dir,
            pid,
            telemetry,
        })
    }

    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    /// The telemetry listener, serving `/metrics` and `/landed`.
    pub(crate) fn telemetry_url(&self) -> String {
        format!("http://{}", self.telemetry)
    }
}
