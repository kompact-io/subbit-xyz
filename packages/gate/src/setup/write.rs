//! `setup`: each base config from its constructor, under what the file already holds, under
//! the joined inputs. Planned in full, files and keys, before anything is written.

use std::path::{Path, PathBuf};

use cardano_sdk::{Address, Network, address::kind};
use figment::Figment;
use figment::providers::Serialized;
use serde::Serialize;
use serde::de::DeserializeOwned;
use subbit_core::Duration;
use subbit_l2_dto::Catalog;

use super::{
    ClaimConfig, Error, IndexConfig, KeyPlans, Service, file_refs, get, l2_network, provider_hash,
    read_raw, remove, set, validator,
};

const HEADER: &str = "\
# Written by `subbit-gate-setup setup`: a re-run keeps values, not comments. Wiring
# (listeners, URLs, the db path) is the deployer's, as env.

";

/// The gate's offer: its `terms` that are the provider's to choose, besides the catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Offer {
    pub close_period: Duration,
    pub confirmation_depth: u32,
    pub min_iou_amount: u64,
}

impl Default for Offer {
    fn default() -> Self {
        let terms = crate::Config::default().terms;
        Self {
            close_period: terms.close_period,
            confirmation_depth: terms.confirmation_depth,
            min_iou_amount: terms.min_iou_amount,
        }
    }
}

/// What `setup` asks for, besides keys.
#[derive(Debug, Clone)]
pub struct Inputs {
    pub network: Network,
    pub floe: String,
    /// `None`: claim's own wallet.
    pub ref_script_host: Option<Address<kind::Shelley>>,
    /// `None`: claim's own wallet.
    pub change_address: Option<Address<kind::Shelley>>,
    pub offer: Offer,
}

/// The prompts' defaults: what the dir's TOMLs say, read raw (secret refs unresolved, so
/// no key need exist), else the built-in ones.
#[derive(Debug, Clone)]
pub struct Defaults {
    network: Option<Network>,
    floe: Option<String>,
    ref_script_host: Option<Address<kind::Shelley>>,
    change_address: Option<Address<kind::Shelley>>,
    offer: Offer,
    catalog: Catalog,
}

impl Defaults {
    pub fn load(dir: &Path) -> Result<Self, Error> {
        let claim = Raw::read(dir, Service::Claim)?;
        let gate = Raw::read(dir, Service::Gate)?;
        let builtin = Offer::default();
        Ok(Self {
            network: claim.value("network")?,
            floe: claim.value("floe.endpoint")?,
            ref_script_host: claim.value("ref_script_host")?,
            change_address: claim.value("change_address")?,
            offer: Offer {
                close_period: gate
                    .value("terms.close_period")?
                    .unwrap_or(builtin.close_period),
                confirmation_depth: gate
                    .value("terms.confirmation_depth")?
                    .unwrap_or(builtin.confirmation_depth),
                min_iou_amount: gate
                    .value("terms.min_iou_amount")?
                    .unwrap_or(builtin.min_iou_amount),
            },
            catalog: gate
                .value("terms.catalog")?
                .unwrap_or_else(|| crate::Config::default().terms.catalog),
        })
    }

    pub fn network(&self) -> Network {
        self.network.unwrap_or(Network::PREPROD)
    }

    /// The existing endpoint if it serves `network`, else Kompact's public one, if any.
    pub fn floe(&self, network: Network) -> Option<String> {
        match (&self.floe, self.network) {
            (Some(floe), Some(existing)) if existing == network => Some(floe.clone()),
            _ => cardano_sdk::PublicNetwork::try_from(network)
                .ok()
                .and_then(subbit_floe::public_endpoint)
                .map(str::to_string),
        }
    }

    pub fn ref_script_host(&self) -> Option<Address<kind::Shelley>> {
        self.ref_script_host.clone()
    }

    pub fn change_address(&self) -> Option<Address<kind::Shelley>> {
        self.change_address.clone()
    }

    pub fn offer(&self) -> Offer {
        self.offer
    }

    /// The base `gate.toml`'s catalog, else the built-in starter; not set by `setup`.
    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }
}

/// A service's file as raw TOML; empty if there is none.
struct Raw {
    path: PathBuf,
    table: toml::Table,
}

impl Raw {
    fn read(dir: &Path, service: Service) -> Result<Self, Error> {
        let path = dir.join(service.file());
        let table = read_raw(&path)?.unwrap_or_default();
        Ok(Self { path, table })
    }

    fn value<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, Error> {
        get(&self.table, key)
            .map(|value| {
                value.clone().try_into().map_err(|e| Error::Value {
                    path: self.path.clone(),
                    key: key.to_string(),
                    source: Box::new(e),
                })
            })
            .transpose()
    }
}

/// What applying a plan does to a config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Create,
    Update,
    Unchanged,
}

#[derive(Debug, Clone)]
pub struct ConfigFile {
    pub service: Service,
    pub path: PathBuf,
    pub change: Change,
    text: String,
}

/// Everything `setup` will write under a dir: keys first, then `{index,gate,claim}.toml`.
#[derive(Debug, Clone)]
pub struct Plan {
    pub keys: KeyPlans,
    pub files: Vec<ConfigFile>,
}

impl Plan {
    /// Renders each config in memory; fails on what the files hold that the inputs can't
    /// replace.
    pub fn new(dir: &Path, keys: KeyPlans, inputs: &Inputs) -> Result<Self, Error> {
        let validator = validator();
        let mut gate = crate::Config::new(
            l2_network(inputs.network),
            validator,
            provider_hash(*keys.provider.key.expose()),
            keys.gate_mac.key.into_inner().into(),
        );
        gate.terms.close_period = inputs.offer.close_period;
        gate.terms.confirmation_depth = inputs.offer.confirmation_depth;
        gate.terms.min_iou_amount = inputs.offer.min_iou_amount;
        let files = vec![
            ConfigFile::new(
                dir,
                Service::Index,
                &IndexConfig::new(inputs.floe.clone(), validator, subbit_tx::MIN_ADA_BUFFER),
            )?,
            ConfigFile::new(dir, Service::Gate, &gate)?,
            ConfigFile::new(
                dir,
                Service::Claim,
                &ClaimConfig::new(
                    inputs.network,
                    inputs.floe.clone(),
                    keys.claim_wallet.key.into_inner().into(),
                    keys.provider.key.into_inner().into(),
                    inputs.ref_script_host.clone(),
                    inputs.change_address.clone(),
                ),
            )?,
        ];
        Ok(Self { keys, files })
    }

    pub fn apply(&self) -> Result<(), Error> {
        self.keys.apply()?;
        for file in &self.files {
            if file.change != Change::Unchanged {
                std::fs::write(&file.path, &file.text).map_err(|source| Error::Write {
                    path: file.path.clone(),
                    source,
                })?;
            }
        }
        Ok(())
    }
}

impl ConfigFile {
    /// `fresh` under the file's own values under `fresh`'s joined keys and secrets; without
    /// wiring, secrets as refs.
    fn new<T: Serialize + DeserializeOwned + Default>(
        dir: &Path,
        service: Service,
        fresh: &T,
    ) -> Result<Self, Error> {
        let path = dir.join(service.file());
        let raw = read_raw(&path)?;
        let fresh_table = toml::Table::try_from(fresh)?;
        let joined = service
            .joined()
            .iter()
            .copied()
            .chain(service.secrets().iter().map(|s| s.key));
        let mut top = toml::Table::new();
        for key in joined {
            if let Some(value) = get(&fresh_table, key) {
                set(&mut top, key, value.clone());
            }
        }

        // Refs dropped: ours are rewritten from the plan's keys, any other kept as it was.
        let mut existing = raw.clone().unwrap_or_default();
        let refs_found = file_refs(&existing);
        for (name, file) in &refs_found {
            if let Some(secret) = service.secrets().iter().find(|s| s.key == name)
                && file != secret.file
            {
                return Err(Error::SecretRefElsewhere {
                    path,
                    name: name.clone(),
                    file: file.clone(),
                    expected: secret.file,
                });
            }
            remove(
                &mut existing,
                &format!("{name}{}", subbit_config::FILE_SUFFIX),
            );
        }
        for secret in service.secrets() {
            if let (Some(old), Some(new)) =
                (get(&existing, secret.key), get(&fresh_table, secret.key))
            {
                let same = old
                    .as_str()
                    .zip(new.as_str())
                    .is_some_and(|(old, new)| old.eq_ignore_ascii_case(new));
                if !same {
                    return Err(Error::SecretMismatch {
                        path,
                        key: secret.key,
                        file: secret.file,
                    });
                }
            }
        }
        let merged: T = Figment::from(Serialized::defaults(fresh))
            .merge(Serialized::defaults(existing))
            .merge(Serialized::defaults(top))
            .extract()
            .map_err(|e| Error::Merge {
                path: path.clone(),
                source: Box::new(e),
            })?;

        let mut out = toml::Table::try_from(&merged)?;
        for key in service.wiring() {
            remove(&mut out, key);
        }
        prune_defaults::<T>(service, &mut out, &toml::Table::try_from(T::default())?);
        let mut refs: Vec<(String, String)> = service
            .secrets()
            .iter()
            .map(|s| (s.key.to_string(), s.file.to_string()))
            .collect();
        for (name, file) in refs_found {
            if !refs.iter().any(|(key, _)| *key == name) {
                refs.push((name, file));
            }
        }
        let refs: Vec<(&str, &str)> = refs.iter().map(|(k, f)| (k.as_str(), f.as_str())).collect();
        let text = format!("{HEADER}{}", subbit_config::template(&out, &refs)?);
        let change = match raw {
            None => Change::Create,
            Some(_) if std::fs::read_to_string(&path).is_ok_and(|old| old == text) => {
                Change::Unchanged
            }
            Some(_) => Change::Update,
        };
        Ok(Self {
            service,
            path,
            change,
            text,
        })
    }
}

/// Drops each value equal to the type's default, unless the type requires it, whole
/// tables first: a file holds only what differs, so a changed default in code reaches it.
fn prune_defaults<T: DeserializeOwned>(
    service: Service,
    out: &mut toml::Table,
    default: &toml::Table,
) {
    let loads = |table: &toml::Table| {
        Figment::from(Serialized::defaults(service.placeholders()))
            .merge(Serialized::defaults(table))
            .extract::<T>()
            .is_ok()
    };
    let mut pending: Vec<String> = default.keys().cloned().collect();
    while let Some(key) = pending.pop() {
        let Some(value) = get(default, &key) else {
            continue;
        };
        if get(out, &key) == Some(value) {
            let mut candidate = out.clone();
            remove(&mut candidate, &key);
            drop_empty(&mut candidate);
            if loads(&candidate) {
                *out = candidate;
                continue;
            }
        }
        if let toml::Value::Table(inner) = value {
            pending.extend(inner.keys().map(|k| format!("{key}.{k}")));
        }
    }
}

fn drop_empty(table: &mut toml::Table) {
    table.retain(|_, value| match value {
        toml::Value::Table(inner) => {
            drop_empty(inner);
            !inner.is_empty()
        }
        _ => true,
    });
}
