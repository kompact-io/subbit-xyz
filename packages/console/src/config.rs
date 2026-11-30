//! Console-wide settings every UI shares (so the CLI and the web app
//! can't drift): which Floe, which index, which network, whether provider-admin
//! actions are shown at all, and how things are shown (`Display`).

use cardano_sdk::{Network, NetworkId};

use crate::Error;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Config {
    /// Floe doesn't report which network it serves, so it's said here.
    pub floe_url: String,
    /// `subbit-index`'s base URL: where channel lineage is pulled from.
    /// Empty until set (there is no public default).
    #[serde(default)]
    pub index_url: String,
    pub network: String,
    /// Off by default: reveals `Sub`/`Settle`/`Claim` (`admin.rs`).
    #[serde(default)]
    pub provider_mode: bool,
    /// How things are shown: tags, numbers, times, grouping.
    #[serde(default)]
    pub display: Display,
    /// How many of our txs may sit in the node's mempool at once.
    #[serde(default = "default_max_in_flight")]
    pub max_in_flight: usize,
    /// Blocks on top of a tx's own before it counts as final.
    #[serde(default = "default_finality_depth")]
    pub finality_depth: u64,
}

fn default_max_in_flight() -> usize {
    subbit_tx::lifecycle::MAX_IN_FLIGHT
}

fn default_finality_depth() -> u64 {
    1
}

/// How the console shows things, in one place so every view renders the
/// same way. Every field defaults, so an old store loads.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Display {
    /// How tags are shown unless a channel says otherwise
    /// (`channels::meta::Extras::tag_as_text`): text, best effort
    /// (`tag::display`), or exact hex (the default).
    pub tags_as_text: bool,
    /// At most this many decimals for an amount (`fmt::number`), in any asset.
    pub precision: u8,
    pub notation: crate::fmt::Notation,
    pub time: crate::fmt::TimeStyle,
    /// Fold runs of the same step (many `Sub`s in a row) into one row.
    pub group_repeats: bool,
    /// What a channel's state says in the table.
    pub state: StateStyle,
    /// Channels shown per page (0: all).
    pub page_size: u32,
    /// Confirmations before a step counts as final, for channels whose
    /// provider's terms don't say.
    pub confirmation_depth: u32,
    /// Where a txo links to (`Explorer::tx_url`).
    pub explorer: Explorer,
}

/// A block explorer to link transactions to, on the configured network.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Explorer {
    /// No links.
    None,
    #[default]
    Cexplorer,
    Cardanoscan,
    Adastat,
}

impl Explorer {
    /// The page for transaction `tx` (hex) on `network` (`mainnet`,
    /// `preprod`, `preview`); `None` for no explorer or another network.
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
    /// The funds the channel holds.
    pub funds: bool,
    /// What the provider has subbed so far.
    pub subbed: bool,
    /// The asset's symbol after amounts.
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
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            floe_url: "https://floe.kompact.io".to_string(),
            index_url: String::new(),
            network: "preprod".to_string(),
            provider_mode: false,
            display: Display::default(),
            max_in_flight: default_max_in_flight(),
            finality_depth: default_finality_depth(),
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
