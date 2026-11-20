use serde::{Deserialize, Serialize};
use subbit_core::Hash28;
use subbit_floe::ChannelSpec;
use url::Url;

/// Where the chain is and what a subbit channel is on it. Both
/// `validator_hash` and `min_ada_buffer` are required: this crate has no
/// opinion on which validator it indexes, so nothing here can default them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cardano {
    /// Floe's gRPC address, e.g. `http://127.0.0.1:50051`.
    pub endpoint: String,
    /// Payment-credential hash of the subbit validator.
    pub validator_hash: Hash28,
    /// Lovelace held back from a lovelace channel's amount.
    pub min_ada_buffer: u64,
}

impl Cardano {
    pub fn spec(&self) -> ChannelSpec {
        ChannelSpec {
            validator_hash: <[u8; 28]>::from(self.validator_hash),
            min_ada_buffer: self.min_ada_buffer,
        }
    }

    /// Rejects an unset (all-zero) validator hash, so a config left at the
    /// demo placeholder fails at startup instead of silently finding nothing.
    pub fn check(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.validator_hash != Hash28::from([0; 28]),
            "cardano.validator_hash is unset (all zero)"
        );
        Ok(())
    }
}

impl Default for Cardano {
    /// Demo-config placeholder only; `check` refuses it.
    fn default() -> Self {
        Self {
            endpoint: "http://127.0.0.1:50051".to_string(),
            validator_hash: Hash28::from([0; 28]),
            min_ada_buffer: 2_000_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub cardano: Cardano,
    /// Gate admin index endpoint
    pub gate: Url,
    pub poll_interval_secs: u64,
    /// `/health/*` and `/metrics` listener. Absent, none is opened.
    /// This service has no public surface, so the two share one
    /// listener; keep it internal.
    #[serde(default)]
    pub telemetry: Option<TelemetryConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryConfig {
    /// e.g. `127.0.0.1:9823`
    pub listen: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            cardano: Default::default(),
            gate: Url::parse("http://127.0.0.1:7822/v1/a/index").expect("static URL always parses"),
            poll_interval_secs: 30,
            telemetry: None,
        }
    }
}
