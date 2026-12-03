use std::path::Path;

use anyhow::{Context, Result, bail};
use cardano_sdk::{Network, NetworkId, ProtocolParameters, address::kind};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::keyring::KeyHex;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// The only chain backend.
    pub floe: crate::floe::Config,
    /// Floe serves no protocol parameters, so a hardcoded per-network snapshot is used:
    /// a hard fork that changes them needs a bump and redeploy.
    pub network: Network,
    /// Pays fees, supplies collateral, witnesses the tx. Separate from `keyring`, the
    /// provider identity that signs `specified_signatories`.
    pub wallet_key: KeyHex,
    /// Defaults to the wallet's own address.
    pub ref_script_host: Option<cardano_sdk::Address<kind::Shelley>>,
    /// Where proceeds go, typically the provider's main wallet; defaults to this
    /// service's wallet. The wallet keeps `build_config.fuel_utxos` regardless.
    #[serde(default)]
    pub change_address: Option<cardano_sdk::Address<kind::Shelley>>,
    pub keyring: crate::keyring::Config,
    /// `subbit-gate`'s `GET /v1/a/channels` endpoint.
    pub server_endpoint: Url,
    pub poll_interval_secs: u64,
    /// See `decide::DecisionConfig`.
    pub min_total: u64,
    pub min_single: u64,
    pub panic_settle_ms: u64,
    #[serde(default = "build_config")]
    pub build_config: subbit_tx::queue::BuildConfig,
    /// Resubmit interval for our mempool txs: Floe has no mempool query, so resubmitting
    /// is how we learn the node still holds them. See `subbit_tx::lifecycle`.
    pub wait_interval_secs: u64,
    /// Cap on claim batches in the mempool. Keep under the node's mempool (amaru: about
    /// 11 full-size txs) to leave room for other services.
    #[serde(default = "max_in_flight")]
    pub max_in_flight: usize,
    /// `/health/*` and `/metrics` on one listener; keep it internal. Absent: none.
    #[serde(default)]
    pub telemetry: Option<TelemetryConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryConfig {
    pub listen: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            floe: Default::default(),
            network: Network::Preprod,
            wallet_key: [0; 32].into(),
            ref_script_host: None,
            change_address: None,
            keyring: Default::default(),
            server_endpoint: Url::parse("http://127.0.0.1:7822/v1/a/channels")
                .expect("static URL always parses"),
            poll_interval_secs: 30,
            min_total: 1_000_000,
            min_single: 100_000,
            panic_settle_ms: 5 * 60 * 1000,
            build_config: build_config(),
            wait_interval_secs: 10,
            max_in_flight: MAX_IN_FLIGHT,
            telemetry: None,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            bail!(
                "no config at {}; run `init --config {}` to scaffold one",
                path.display(),
                path.display()
            );
        }
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn write_default(path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let text = subbit_config::template(&Self::default(), SECRET_FILES)?;
        std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
    }

    pub fn network_parameters(&self) -> subbit_tx::NetworkParameters {
        subbit_tx::NetworkParameters {
            network_id: NetworkId::from(self.network),
            protocol_parameters: ProtocolParameters::from(self.network),
        }
    }
}

/// Where a starter config (`init`) points each secret, relative to the config.
pub const SECRET_FILES: &[(&str, &str)] = &[
    ("wallet_key", "secrets/claim-wallet.key"),
    ("keyring.keys.provider", "secrets/provider.key"),
];

/// Each in-flight batch locks one fuel utxo until it lands, so this bounds concurrent
/// batches. Topped up out of claimed proceeds.
pub const FUEL_UTXOS: usize = 4;

pub fn build_config() -> subbit_tx::queue::BuildConfig {
    subbit_tx::queue::BuildConfig {
        fuel_utxos: FUEL_UTXOS,
        ..Default::default()
    }
}

pub use subbit_tx::lifecycle::MAX_IN_FLIGHT;

fn max_in_flight() -> usize {
    MAX_IN_FLIGHT
}
