//! Console-wide settings shared by every UI.

use cardano_sdk::{NetworkId, PublicNetwork};
use subbit_tx::NetworkParameters;

use crate::Error;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Config {
    pub floe_url: String,
    /// `subbit-index` base URL; empty until set (no public default).
    #[serde(default)]
    pub index_url: String,
    /// Floe doesn't report which network it serves, so it's said here.
    pub network: String,
    /// Per-run parameters, not a public network snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) devnet: Option<Devnet>,
    /// Off by default: reveals `Sub`/`Settle`/`Claim` (`admin.rs`).
    #[serde(default)]
    pub provider_mode: bool,
    #[serde(default)]
    pub display: Display,
    /// How many of our txs may sit in the node's mempool at once.
    #[serde(default = "default_max_in_flight")]
    pub max_in_flight: usize,
    /// Blocks on top of a tx's own before it counts as final.
    #[serde(default = "default_finality_depth")]
    pub finality_depth: u64,
}

pub(crate) const DEVNET_NETWORK: &str = "testnet_42";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Devnet {
    pub(crate) scope: String,
    pub(crate) parameters: NetworkParameters,
}

impl Devnet {
    /// A devnet seed's `profile.json`. Its chain start is the scope: every launch is a
    /// fresh chain, so each one syncs from scratch.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_profile_file(path: &std::path::Path) -> Result<Self, Error> {
        let parameters = NetworkParameters::from_devnet_file(path)
            .map_err(|e| Error::Network(format!("devnet profile {}: {e}", path.display())))?;
        let start = u64::from(parameters.protocol_parameters.start_time());
        Ok(Self {
            scope: start.to_string(),
            parameters,
        })
    }
}

fn default_max_in_flight() -> usize {
    subbit_tx::lifecycle::MAX_IN_FLIGHT
}

fn default_finality_depth() -> u64 {
    1
}

/// Every field defaults, so an old store loads.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Display {
    /// Default unless a channel overrides; hex if false.
    pub tags_as_text: bool,
    /// Max decimals for an amount (`fmt::number`).
    pub precision: u8,
    pub notation: crate::fmt::Notation,
    pub time: crate::fmt::TimeStyle,
    /// Fold runs of the same step (many `Sub`s in a row) into one row.
    pub group_repeats: bool,
    pub state: StateStyle,
    /// Channels shown per page (0: all).
    pub page_size: u32,
    /// Fallback when the provider's terms don't say.
    pub confirmation_depth: u32,
    pub explorer: Explorer,
    /// Seconds between polls (a Refresh plus the wallet funds); 0 is off. One of
    /// [`Display::POLL_CHOICES`] from the view, any value loads.
    pub poll_secs: u32,
}

impl Display {
    /// What the view offers for `poll_secs`.
    pub const POLL_CHOICES: [u32; 5] = [0, 15, 30, 60, 300];
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Explorer {
    None,
    #[default]
    Cexplorer,
    Cardanoscan,
    Adastat,
}

impl Explorer {
    /// `network`: `mainnet`, `preprod` or `preview`; `None` for no explorer or another network.
    pub fn tx_url(self, network: &str, tx: &str) -> Option<String> {
        let sub = match network {
            "mainnet" => "",
            "preprod" => "preprod.",
            "preview" => "preview.",
            _ => return None,
        };
        match self {
            Explorer::None => None,
            Explorer::Cexplorer => Some(format!("https://{sub}cexplorer.io/tx/{tx}")),
            Explorer::Cardanoscan => Some(format!("https://{sub}cardanoscan.io/transaction/{tx}")),
            Explorer::Adastat => Some(format!("https://{sub}adastat.net/transactions/{tx}")),
        }
    }
}

#[cfg(test)]
mod explorer_tests {
    use super::Explorer;

    #[test]
    fn tx_urls_follow_the_network() {
        let tx = "ab";
        assert_eq!(
            Explorer::Cexplorer.tx_url("preprod", tx).as_deref(),
            Some("https://preprod.cexplorer.io/tx/ab")
        );
        assert_eq!(
            Explorer::Cardanoscan.tx_url("mainnet", tx).as_deref(),
            Some("https://cardanoscan.io/transaction/ab")
        );
        assert_eq!(
            Explorer::Adastat.tx_url("preview", tx).as_deref(),
            Some("https://preview.adastat.net/transactions/ab")
        );
        assert_eq!(Explorer::None.tx_url("mainnet", tx), None);
        assert_eq!(Explorer::Cexplorer.tx_url("sanchonet", tx), None);
    }
}

/// The parts of a channel's state shown in the table, e.g.
/// `Opened 2.239 ₳ · 20.91 sub · elapse in 4m` with everything on, `●`
/// with only a short stage.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct StateStyle {
    /// The stage as its timeline symbol (`●`) rather than its name (`Opened`).
    pub short_stage: bool,
    pub funds: bool,
    pub subbed: bool,
    pub currency: bool,
    /// For a live closed channel, when the consumer may elapse.
    pub elapse: bool,
}

impl Default for StateStyle {
    fn default() -> Self {
        Self {
            short_stage: false,
            funds: true,
            subbed: true,
            currency: true,
            elapse: true,
        }
    }
}

impl Default for Display {
    fn default() -> Self {
        Self {
            tags_as_text: false,
            precision: 4,
            notation: crate::fmt::Notation::Plain,
            time: crate::fmt::TimeStyle::Auto,
            group_repeats: true,
            state: StateStyle::default(),
            page_size: 50,
            confirmation_depth: 10,
            explorer: Explorer::default(),
            poll_secs: 30,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            floe_url: "https://floe.kompact.io".to_string(),
            index_url: String::new(),
            network: "preprod".to_string(),
            devnet: None,
            provider_mode: false,
            display: Display::default(),
            max_in_flight: default_max_in_flight(),
            finality_depth: default_finality_depth(),
        }
    }
}

impl Config {
    pub fn network_id(&self) -> Result<NetworkId, Error> {
        if self.network == DEVNET_NETWORK {
            return self
                .network_parameters()
                .map(|parameters| parameters.network_id);
        }
        PublicNetwork::try_from(self.network.as_str())
            .map(NetworkId::from)
            .map_err(|e| Error::Network(e.to_string()))
    }

    pub fn network_parameters(&self) -> Result<NetworkParameters, Error> {
        if self.network == DEVNET_NETWORK {
            return self
                .devnet
                .as_ref()
                .map(|profile| profile.parameters.clone())
                .ok_or_else(|| Error::Network("magic-42 devnet profile is missing".into()));
        }
        NetworkParameters::for_network(&self.network).map_err(|e| Error::Network(e.to_string()))
    }

    /// `cip30_network_id`: 0 = testnet, 1 = mainnet.
    pub fn matches_wallet_network(&self, cip30_network_id: u8) -> bool {
        (self.network == "mainnet") == (cip30_network_id == 1)
    }
}

impl Config {
    pub(crate) fn l2_network(&self) -> subbit_l2_dto::Network {
        match self.network.as_str() {
            "mainnet" => subbit_l2_dto::Network::Mainnet,
            "preview" => subbit_l2_dto::Network::Preview,
            DEVNET_NETWORK => subbit_l2_dto::Network::Devnet,
            _ => subbit_l2_dto::Network::Preprod,
        }
    }
}
