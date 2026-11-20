//! Console-wide settings every UI shares (so the CLI and the web app
//! can't drift): which Floe, which network, and whether provider-admin
//! actions are shown at all.

use cardano_sdk::{Network, NetworkId};

use crate::Error;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Config {
    /// Floe doesn't report which network it serves, so it's said here.
    pub floe_url: String,
    pub network: String,
    /// Off by default: reveals `Sub`/`Settle`/`Claim` (`admin.rs`).
    #[serde(default)]
    pub provider_mode: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            floe_url: "https://floe.kompact.io".to_string(),
            network: "preprod".to_string(),
            provider_mode: false,
        }
    }
}

impl Config {
    pub fn network_id(&self) -> Result<NetworkId, Error> {
        Network::try_from(self.network.as_str())
            .map(NetworkId::from)
            .map_err(|e| Error::Network(e.to_string()))
    }

    /// CIP-30 `getNetworkId()`: 0 = testnet, 1 = mainnet.
    pub fn matches_wallet_network(&self, cip30_network_id: u8) -> bool {
        (self.network == "mainnet") == (cip30_network_id == 1)
    }
}

impl Config {
    pub(crate) fn l2_network(&self) -> subbit_l2_dto::Network {
        match self.network.as_str() {
            "mainnet" => subbit_l2_dto::Network::Mainnet,
            "preview" => subbit_l2_dto::Network::Preview,
            _ => subbit_l2_dto::Network::Preprod,
        }
    }
}
