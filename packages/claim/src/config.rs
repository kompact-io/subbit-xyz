use cardano_sdk::{Address, Hash, Network, NetworkId, SigningKey, address::kind};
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
    /// Required for private magic-42 claims; public networks never read this file.
    #[serde(default)]
    pub devnet_profile: Option<std::path::PathBuf>,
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
    #[serde(default = "defaults::poll_interval_secs")]
    pub poll_interval_secs: u64,
    /// See `decide::DecisionConfig`.
    #[serde(default = "defaults::min_total")]
    pub min_total: u64,
    #[serde(default = "defaults::min_single")]
    pub min_single: u64,
    #[serde(default = "defaults::panic_settle_ms")]
    pub panic_settle_ms: u64,
    #[serde(default = "build_config")]
    pub build_config: subbit_tx::queue::BuildConfig,
    /// Resubmit interval for our mempool txs: Floe has no mempool query, so resubmitting
    /// is how we learn the node still holds them. See `subbit_tx::lifecycle`.
    #[serde(default = "defaults::wait_interval_secs")]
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

/// What `subbit-claim fuel` reads: a subset of [`Config`]'s keys, so the serving-only
/// ones (`server_endpoint`, ...) are not required to print the wallet.
#[derive(Debug, Clone, Deserialize)]
pub struct FuelConfig {
    pub network: Network,
    pub wallet_key: KeyHex,
    #[serde(default = "build_config")]
    pub build_config: subbit_tx::queue::BuildConfig,
}

impl FuelConfig {
    pub fn wallet_address(&self) -> Address<kind::Any> {
        Config::wallet_address_of(self.network, self.wallet_key.clone())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum NetworkParametersError {
    #[error("network magic 42 requires `devnet_profile`")]
    MissingDevnetProfile,
    #[error("could not load devnet profile {path:?}")]
    DevnetProfile {
        path: std::path::PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("`devnet_profile` is only valid for network magic 42")]
    UnexpectedDevnetProfile,
    #[error("unsupported Claim network {0}")]
    UnsupportedNetwork(Network),
}

impl Default for Config {
    fn default() -> Self {
        Self {
            floe: Default::default(),
            network: Network::PREPROD,
            devnet_profile: None,
            wallet_key: [0; 32].into(),
            ref_script_host: None,
            change_address: None,
            keyring: Default::default(),
            server_endpoint: Url::parse("http://127.0.0.1:7822/v1/a/channels")
                .expect("static URL always parses"),
            poll_interval_secs: defaults::poll_interval_secs(),
            min_total: defaults::min_total(),
            min_single: defaults::min_single(),
            panic_settle_ms: defaults::panic_settle_ms(),
            build_config: build_config(),
            wait_interval_secs: defaults::wait_interval_secs(),
            max_in_flight: MAX_IN_FLIGHT,
            telemetry: None,
        }
    }
}

impl Config {
    /// Keys the deployer sets, as env; never written to a config file (docs/design/deploy.md).
    pub const WIRING: &[&str] = &["server_endpoint", "telemetry"];

    /// What the provider joins across services; the rest defaults, wiring at placeholders.
    pub fn new(
        network: Network,
        floe_endpoint: String,
        wallet_key: KeyHex,
        provider_key: KeyHex,
        ref_script_host: Option<Address<kind::Shelley>>,
        change_address: Option<Address<kind::Shelley>>,
    ) -> Self {
        Self {
            floe: crate::floe::Config {
                endpoint: floe_endpoint,
            },
            network,
            wallet_key,
            ref_script_host,
            change_address,
            keyring: crate::keyring::Config {
                keys: [(crate::keyring::PROVIDER.to_string(), provider_key)].into(),
            },
            ..Default::default()
        }
    }

    /// This service's own wallet, to fund.
    pub fn wallet_address(&self) -> Address<kind::Any> {
        Self::wallet_address_of(self.network, self.wallet_key.clone())
    }

    /// The wallet address `wallet_key` gives on `network`.
    pub fn wallet_address_of(network: Network, wallet_key: KeyHex) -> Address<kind::Any> {
        let key = SigningKey::from(wallet_key);
        subbit_wallet::derive_address(
            NetworkId::from(network),
            &subbit_wallet::credential_of(key.to_verification_key()),
            None,
        )
    }

    /// The provider key's hash: the gate's `terms.provider`. `None` without that key.
    pub fn provider_vkh(&self) -> Option<Hash<28>> {
        self.keyring
            .keys
            .get(crate::keyring::PROVIDER)
            .map(KeyHex::vkh)
    }

    pub fn network_parameters(
        &self,
    ) -> Result<subbit_tx::NetworkParameters, NetworkParametersError> {
        if self.network.magic() == 42 {
            let path = self
                .devnet_profile
                .as_ref()
                .ok_or(NetworkParametersError::MissingDevnetProfile)?;
            return subbit_tx::NetworkParameters::from_devnet_file(path).map_err(|source| {
                NetworkParametersError::DevnetProfile {
                    path: path.clone(),
                    source,
                }
            });
        }
        if self.devnet_profile.is_some() {
            return Err(NetworkParametersError::UnexpectedDevnetProfile);
        }
        let public = cardano_sdk::PublicNetwork::try_from(self.network)
            .map_err(|_| NetworkParametersError::UnsupportedNetwork(self.network))?;
        Ok(subbit_tx::NetworkParameters::for_public(public))
    }
}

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

/// Tuning defaults: serde's for an absent key, and `Config::default`'s.
mod defaults {
    pub fn poll_interval_secs() -> u64 {
        30
    }
    pub fn min_total() -> u64 {
        1_000_000
    }
    pub fn min_single() -> u64 {
        100_000
    }
    pub fn panic_settle_ms() -> u64 {
        5 * 60 * 1000
    }
    pub fn wait_interval_secs() -> u64 {
        10
    }
}

#[cfg(test)]
mod tests {
    use super::{Config, NetworkParametersError};

    #[test]
    fn magic_42_requires_a_devnet_profile() {
        let config = Config {
            network: cardano_sdk::Network::new(42),
            ..Config::default()
        };
        assert!(matches!(
            config.network_parameters(),
            Err(NetworkParametersError::MissingDevnetProfile)
        ));
    }

    #[test]
    fn public_network_parameters_remain_the_existing_snapshot() {
        let config = Config::default();
        assert_eq!(
            config.network_parameters().unwrap().network_id,
            cardano_sdk::NetworkId::from(cardano_sdk::Network::PREPROD)
        );
    }
}
