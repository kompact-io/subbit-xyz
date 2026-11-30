use std::path::Path;

use anyhow::{Context, Result, bail};
use cardano_sdk::{Network, NetworkId, ProtocolParameters, address::kind};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::keyring::KeyHex;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Floe gRPC backend -- this service's only chain backend (both for
    /// deciding what to claim and for building/submitting/confirming the
    /// actual transaction).
    pub floe: crate::floe::Config,
    /// Which network's protocol parameters to use -- see
    /// `Self::network_parameters`. Floe doesn't serve protocol
    /// parameters (nor a chain tip authoritative enough to derive them
    /// from), so this is a hardcoded per-network snapshot; if a hard
    /// fork changes them, this needs a manual bump (and a redeploy).
    pub network: Network,
    /// The wallet's own signing key: pays tx fees, supplies collateral,
    /// receives change, and provides the tx-level witness. Distinct
    /// from `keyring`, which only signs `specified_signatories` (the
    /// provider identity authorizing Sub/Settle) -- in principle the
    /// same key could serve both roles, but the two concerns are kept
    /// separate here the same way they always have been.
    pub wallet_key: KeyHex,
    /// Where the subbit validator's reference script lives, if not at
    /// the wallet's own address (the default assumption).
    pub ref_script_host: Option<cardano_sdk::Address<kind::Shelley>>,
    /// Where change goes: everything a batch does not keep, Sub/Settle proceeds included
    /// (typically the provider's main wallet). Absent, it comes back to this service's
    /// own wallet. Either way the wallet keeps `build_config.fuel_utxos` fuel utxos for
    /// itself, paid out of what its batches claim.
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
    /// How `Queue::pick` batches claims per submitted transaction --
    /// a measured byte budget (`max_tx_size`, see `subbit_tx::
    /// accounting::Accounting`), not the flat per-kind headcount this
    /// used to be (`step_chunk: usize`, matching `Basket::
    /// MAX_OPENS_PER_TX`'s old reasoning). Also carries collateral/
    /// fee-buffer policy -- see `subbit_tx::queue::BuildConfig`. Defaults to
    /// [`build_config`]: this service pays its own fees, so it keeps several fuel utxos
    /// and can have that many batches in flight.
    #[serde(default = "build_config")]
    pub build_config: subbit_tx::queue::BuildConfig,
    /// How often the one lifecycle submits a tx of ours that sits in the mempool again, to
    /// learn whether the node still holds it (Floe has no mempool query). A tx is followed
    /// until Floe shows it final or its inputs are spent; see `subbit_tx::lifecycle`.
    pub wait_interval_secs: u64,
    /// Most claim batches in the mempool at once: the lifecycle builds the next one only
    /// below this. Keep it under what the node's mempool holds (amaru: about 11 full-size
    /// txs); other services need room too. What the cap holds back stays staged, and a
    /// fresher decision for a channel replaces it. Settles go first: `Queue::pick` ranks
    /// them ahead of Subs. Defaults to `subbit_tx::lifecycle::MAX_IN_FLIGHT`.
    #[serde(default = "max_in_flight")]
    pub max_in_flight: usize,
    /// `/health/*` and `/metrics` listener. Absent, none is opened.
    /// This service has no public surface, so the two share one
    /// listener; keep it internal.
    #[serde(default)]
    pub telemetry: Option<TelemetryConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryConfig {
    /// e.g. `127.0.0.1:9824`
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
        let text = toml::to_string_pretty(&Self::default())?;
        std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
    }

    /// Protocol parameters + network id, straight from `self.network`'s
    /// hardcoded snapshot -- see `Self::network`'s own doc.
    pub fn network_parameters(&self) -> subbit_tx::NetworkParameters {
        subbit_tx::NetworkParameters {
            network_id: NetworkId::from(self.network),
            protocol_parameters: ProtocolParameters::from(self.network),
        }
    }
}

/// How many claim batches can be in flight at once: each locks the fuel utxo it spends
/// until it lands, so the wallet keeps this many, paying itself new ones out of what its
/// batches claim when it is short.
pub const FUEL_UTXOS: usize = 4;

/// `subbit-claim`'s batching and fuel policy: the shared defaults, keeping [`FUEL_UTXOS`]
/// fuel utxos.
pub fn build_config() -> subbit_tx::queue::BuildConfig {
    subbit_tx::queue::BuildConfig {
        fuel_utxos: FUEL_UTXOS,
        ..Default::default()
    }
}

/// Default [`Config::max_in_flight`]: the lifecycle's own default, about half of what
/// amaru's mempool holds.
pub use subbit_tx::lifecycle::MAX_IN_FLIGHT;

fn max_in_flight() -> usize {
    MAX_IN_FLIGHT
}
