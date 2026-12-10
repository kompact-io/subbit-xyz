//! `subbit-gate-setup`'s logic: writing a provider's base configs and checking a config dir
//! (docs/design/deploy.md, "Config"). Each config comes from its own crate's constructor;
//! this module joins their inputs and knows only the file layout.

pub mod check;
pub mod keys;
pub mod write;

use std::path::{Path, PathBuf};

use cardano_sdk::{Address, address::kind};
use figment::Figment;
use figment::providers::Serialized;
use serde::Serialize;
use serde::de::DeserializeOwned;
use subbit_claim::keyring::KeyHex;
use subbit_core::Hash28;

pub use check::{Summary, check};
pub use keys::{Action, Found, KeyPlan, KeyPlans, Planned, Source};
pub use write::{Change, Defaults, Inputs, Offer, Plan};

pub type ClaimConfig = subbit_claim::config::Config;
pub type IndexConfig = subbit_index::Config;

/// A secret's dotted key in its service's config, and its file under the config dir.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Secret {
    pub key: &'static str,
    pub file: &'static str,
}

pub const GATE_MAC: Secret = Secret {
    key: "mac_key",
    file: "secrets/gate-mac.key",
};
pub const CLAIM_WALLET: Secret = Secret {
    key: "wallet_key",
    file: "secrets/claim-wallet.key",
};
pub const PROVIDER: Secret = Secret {
    key: "keyring.keys.provider",
    file: "secrets/provider.key",
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    Index,
    Gate,
    Claim,
}

impl Service {
    pub const ALL: [Service; 3] = [Service::Index, Service::Gate, Service::Claim];

    pub fn name(self) -> &'static str {
        match self {
            Service::Index => "index",
            Service::Gate => "gate",
            Service::Claim => "claim",
        }
    }

    pub fn file(self) -> String {
        format!("{}.toml", self.name())
    }

    fn wiring(self) -> &'static [&'static str] {
        match self {
            Service::Index => IndexConfig::WIRING,
            Service::Gate => crate::Config::WIRING,
            Service::Claim => ClaimConfig::WIRING,
        }
    }

    fn secrets(self) -> &'static [Secret] {
        match self {
            Service::Index => &[],
            Service::Gate => &[GATE_MAC],
            Service::Claim => &[CLAIM_WALLET, PROVIDER],
        }
    }

    /// Keys, besides secrets, that `setup` sets from its inputs over what a file holds.
    fn joined(self) -> &'static [&'static str] {
        match self {
            Service::Index => &["cardano"],
            Service::Gate => &[
                "terms.network",
                "terms.script",
                "terms.provider",
                "terms.close_period",
                "terms.confirmation_depth",
                "terms.min_iou_amount",
            ],
            Service::Claim => &["network", "floe", "ref_script_host", "change_address"],
        }
    }

    /// The wiring keys at their type's default values: stand-ins for the deployer's env.
    fn placeholders(self) -> toml::Table {
        let defaults = match self {
            Service::Index => toml::Table::try_from(IndexConfig::default()),
            Service::Gate => toml::Table::try_from(crate::Config::default()),
            Service::Claim => toml::Table::try_from(ClaimConfig::default()),
        }
        .expect("a default config serializes");
        let mut out = toml::Table::new();
        for key in self.wiring() {
            if let Some(value) = get(&defaults, key) {
                set(&mut out, key, value.clone());
            }
        }
        out
    }

    /// The service's config from `layers`, base first, merged as the service merges its
    /// files, over placeholder wiring.
    pub fn load<T: DeserializeOwned>(self, layers: &[PathBuf]) -> Result<T, subbit_config::Error> {
        Figment::from(Serialized::defaults(self.placeholders()))
            .merge(subbit_config::files(layers))
            .extract()
            .map_err(Into::into)
    }
}

pub fn validator() -> Hash28 {
    Hash28::from(<[u8; 28]>::from(subbit_tx::VALIDATOR.hash))
}

/// A provider key's hash: the gate's `terms.provider`.
pub fn provider_hash(key: [u8; 32]) -> Hash28 {
    Hash28::from(<[u8; 28]>::from(KeyHex::from(key).vkh()))
}

/// The address a claim wallet key gives on `network`: the one to fund.
pub fn wallet_address(network: cardano_sdk::Network, key: [u8; 32]) -> Address<kind::Any> {
    ClaimConfig::wallet_address_of(network, key.into())
}

/// The gate's name for claim's network.
pub fn l2_network(network: cardano_sdk::Network) -> subbit_l2_dto::Network {
    if network.magic() == 42 {
        return subbit_l2_dto::Network::Devnet;
    }
    match cardano_sdk::PublicNetwork::try_from(network).expect("public network") {
        cardano_sdk::PublicNetwork::Mainnet => subbit_l2_dto::Network::Mainnet,
        cardano_sdk::PublicNetwork::Preprod => subbit_l2_dto::Network::Preprod,
        cardano_sdk::PublicNetwork::Preview => subbit_l2_dto::Network::Preview,
    }
}

fn get<'a>(table: &'a toml::Table, key: &str) -> Option<&'a toml::Value> {
    let (head, rest) = match key.split_once('.') {
        Some((head, rest)) => (head, Some(rest)),
        None => (key, None),
    };
    match (table.get(head)?, rest) {
        (value, None) => Some(value),
        (toml::Value::Table(inner), Some(rest)) => get(inner, rest),
        _ => None,
    }
}

fn set(table: &mut toml::Table, key: &str, value: toml::Value) {
    match key.split_once('.') {
        None => {
            table.insert(key.to_string(), value);
        }
        Some((head, rest)) => {
            let entry = table
                .entry(head)
                .or_insert_with(|| toml::Value::Table(toml::Table::new()));
            if let toml::Value::Table(inner) = entry {
                set(inner, rest, value);
            }
        }
    }
}

fn remove(table: &mut toml::Table, key: &str) -> Option<toml::Value> {
    match key.split_once('.') {
        None => table.remove(key),
        Some((head, rest)) => match table.get_mut(head)? {
            toml::Value::Table(inner) => remove(inner, rest),
            _ => None,
        },
    }
}

/// Each `<name>_file` ref in `table`, at any depth, as (dotted `<name>`, path).
fn file_refs(table: &toml::Table) -> Vec<(String, String)> {
    fn walk(table: &toml::Table, at: &str, out: &mut Vec<(String, String)>) {
        for (key, value) in table {
            match (key.strip_suffix(subbit_config::FILE_SUFFIX), value) {
                (Some(name), toml::Value::String(path)) if !name.is_empty() => {
                    out.push((format!("{at}{name}"), path.clone()));
                }
                (_, toml::Value::Table(inner)) => walk(inner, &format!("{at}{key}."), out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(table, "", &mut out);
    out
}

/// The file as raw TOML, `_file` refs unresolved; `None` if there is no file.
fn read_raw(path: &Path) -> Result<Option<toml::Table>, Error> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path).map_err(|source| Error::Read {
        path: path.to_path_buf(),
        source,
    })?;
    let table = toml::from_str(&text).map_err(|e| Error::Parse {
        path: path.to_path_buf(),
        source: Box::new(e),
    })?;
    Ok(Some(table))
}

/// Why planning or applying `setup` failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("reading {}: {source}", path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("parsing {}: {source}", path.display())]
    Parse {
        path: PathBuf,
        source: Box<toml::de::Error>,
    },
    #[error("{}: `{key}`: {source}", path.display())]
    Value {
        path: PathBuf,
        key: String,
        source: Box<toml::de::Error>,
    },
    #[error("{}: no key to keep", path.display())]
    NoKeyToKeep { path: PathBuf },
    #[error("cannot keep {0}")]
    UnusableKey(String),
    #[error(transparent)]
    Key(#[from] subbit_config::key::Error),
    #[error("writing {}: {source}", path.display())]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error(
        "{}: `{name}{}` is {file}, not {expected}: move the key there first",
        path.display(),
        subbit_config::FILE_SUFFIX
    )]
    SecretRefElsewhere {
        path: PathBuf,
        name: String,
        file: String,
        expected: &'static str,
    },
    #[error("{}: `{key}` is not the key planned for {file}: put it there first", path.display())]
    SecretMismatch {
        path: PathBuf,
        key: &'static str,
        file: &'static str,
    },
    #[error("{}: {source}", path.display())]
    Merge {
        path: PathBuf,
        source: Box<figment::Error>,
    },
    #[error(transparent)]
    Serialize(#[from] toml::ser::Error),
    #[error(transparent)]
    Template(#[from] subbit_config::TemplateError),
}
