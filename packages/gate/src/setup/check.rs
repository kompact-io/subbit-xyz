//! `check`: each service's layered config, and what must agree across them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{ClaimConfig, IndexConfig, Service, file_refs, get, l2_network, read_raw, validator};

/// What a deploy needs to know of a config dir that passes.
#[derive(Debug, Serialize)]
pub struct Summary {
    pub network: String,
    pub floe: String,
    pub validator: String,
    pub provider: String,
    pub claim_wallet_address: String,
    /// The secret files each service's layered config refers to, absolute.
    pub secrets: BTreeMap<Service, Vec<PathBuf>>,
}

pub struct Configs {
    pub index: IndexConfig,
    pub gate: crate::Config,
    pub claim: ClaimConfig,
}

/// `dir`'s base under each overlay's files in turn: the summary, or every failure.
pub fn check(dir: &Path, overlays: &[PathBuf]) -> Result<Summary, Vec<String>> {
    let mut failures = Vec::new();
    let mut secrets = BTreeMap::new();
    let mut layers = BTreeMap::new();
    for service in Service::ALL {
        let base = absolute(&dir.join(service.file()));
        if !base.exists() {
            failures.push(format!("{}: missing", base.display()));
        }
        let files: Vec<PathBuf> = std::iter::once(base)
            .chain(overlays.iter().map(|o| absolute(&o.join(service.file()))))
            .collect();
        match layer_secrets(service, &files) {
            Ok(paths) => {
                secrets.insert(service, paths);
            }
            Err(e) => failures.extend(e),
        }
        layers.insert(service, files);
    }
    let load_failed =
        |service: Service, e: subbit_config::Error| format!("{}: {e}", service.name());
    let index = Service::Index
        .load::<IndexConfig>(&layers[&Service::Index])
        .map_err(|e| failures.push(load_failed(Service::Index, e)));
    let gate = Service::Gate
        .load::<crate::Config>(&layers[&Service::Gate])
        .map_err(|e| failures.push(load_failed(Service::Gate, e)));
    let claim = Service::Claim
        .load::<ClaimConfig>(&layers[&Service::Claim])
        .map_err(|e| failures.push(load_failed(Service::Claim, e)));
    let (Ok(index), Ok(gate), Ok(claim)) = (index, gate, claim) else {
        return Err(failures);
    };
    let configs = Configs { index, gate, claim };
    failures.extend(invariants(&configs));
    if !failures.is_empty() {
        return Err(failures);
    }
    Ok(Summary {
        network: configs.claim.network.to_string(),
        floe: configs.claim.floe.endpoint.clone(),
        validator: validator().to_string(),
        provider: configs.gate.terms.provider.to_string(),
        claim_wallet_address: configs.claim.wallet_address().to_string(),
        secrets,
    })
}

/// Every cross-file failure in `configs`.
pub fn invariants(configs: &Configs) -> Vec<String> {
    let Configs { index, gate, claim } = configs;
    let mut failures = Vec::new();
    let mut ensure = |ok: bool, failure: String| {
        if !ok {
            failures.push(failure);
        }
    };
    ensure(
        l2_network(claim.network) == gate.terms.network,
        format!(
            "network: claim `network` is {}, gate `terms.network` is {:?}",
            claim.network, gate.terms.network
        ),
    );
    ensure(
        index.cardano.endpoint == claim.floe.endpoint,
        format!(
            "floe: index `cardano.endpoint` is {}, claim `floe.endpoint` is {}",
            index.cardano.endpoint, claim.floe.endpoint
        ),
    );
    // Mainnet or a testnet: the address can't tell preprod from preview.
    let network_id = cardano_sdk::NetworkId::from(claim.network);
    for (key, address) in [
        ("ref_script_host", &claim.ref_script_host),
        ("change_address", &claim.change_address),
    ] {
        if let Some(address) = address {
            ensure(
                address.network_id() == network_id,
                format!(
                    "network: claim `{key}` {address} is not a {} address",
                    claim.network
                ),
            );
        }
    }
    let validator = validator();
    ensure(
        index.cardano.validator_hash == validator,
        format!(
            "validator: index `cardano.validator_hash` is {}, subbit_tx::VALIDATOR is {validator}",
            index.cardano.validator_hash
        ),
    );
    ensure(
        gate.terms.script == validator,
        format!(
            "validator: gate `terms.script` is {}, subbit_tx::VALIDATOR is {validator}",
            gate.terms.script
        ),
    );
    ensure(
        index.cardano.min_ada_buffer == subbit_tx::MIN_ADA_BUFFER,
        format!(
            "validator: index `cardano.min_ada_buffer` is {}, subbit_tx::MIN_ADA_BUFFER is {}",
            index.cardano.min_ada_buffer,
            subbit_tx::MIN_ADA_BUFFER
        ),
    );
    match claim.provider_vkh() {
        None => ensure(
            false,
            "provider: claim has no `keyring.keys.provider`".to_string(),
        ),
        Some(vkh) => {
            let vkh = subbit_core::Hash28::from(<[u8; 28]>::from(vkh));
            ensure(
                gate.terms.provider == vkh,
                format!(
                    "provider: gate `terms.provider` is {}, claim's provider key hashes to {vkh}",
                    gate.terms.provider
                ),
            );
        }
    }
    ensure(
        gate.finality_depth <= index.retained_depth,
        format!(
            "depth: gate `finality_depth` {} is above index `retained_depth` {}",
            gate.finality_depth, index.retained_depth
        ),
    );
    failures
}

/// The secret files `service`'s layers refer to, a later layer's key replacing an earlier
/// one's; also fails on wiring set in a file.
fn layer_secrets(service: Service, files: &[PathBuf]) -> Result<Vec<PathBuf>, Vec<String>> {
    let mut failures = Vec::new();
    let mut refs: BTreeMap<String, Option<PathBuf>> = BTreeMap::new();
    for file in files {
        let table = match read_raw(file) {
            Ok(Some(table)) => table,
            Ok(None) => continue,
            Err(e) => {
                failures.push(e.to_string());
                continue;
            }
        };
        for key in service.wiring() {
            if get(&table, key).is_some() {
                failures.push(format!(
                    "{}: `{key}` is wiring, the deployer's to set as env",
                    file.display()
                ));
            }
        }
        let dir = file.parent().unwrap_or(Path::new("/"));
        for (name, path) in refs.iter_mut() {
            if get(&table, name).is_some() {
                *path = None;
            }
        }
        for (name, path) in file_refs(&table) {
            refs.insert(name, Some(dir.join(path)));
        }
    }
    match failures.is_empty() {
        true => Ok(refs.into_values().flatten().collect()),
        false => Err(failures),
    }
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use cardano_sdk::Network;
    use subbit_claim::keyring::KeyHex;
    use subbit_core::Hash28;

    use super::*;

    fn consistent() -> Configs {
        let provider_key = KeyHex::from([7; 32]);
        let provider = Hash28::from(<[u8; 28]>::from(provider_key.vkh()));
        let floe = "http://floe".to_string();
        Configs {
            index: IndexConfig::new(floe.clone(), validator(), subbit_tx::MIN_ADA_BUFFER),
            gate: crate::Config::new(
                subbit_l2_dto::Network::Preview,
                validator(),
                provider,
                [1; 32].into(),
            ),
            claim: ClaimConfig::new(
                Network::PREVIEW,
                floe,
                [2; 32].into(),
                provider_key,
                None,
                None,
            ),
        }
    }

    fn fails(change: impl FnOnce(&mut Configs), prefix: &str) {
        let mut configs = consistent();
        change(&mut configs);
        let failures = invariants(&configs);
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(failures[0].starts_with(prefix), "{failures:?}");
    }

    #[test]
    fn consistent_configs_pass() {
        assert_eq!(invariants(&consistent()), Vec::<String>::new());
    }

    #[test]
    fn each_mismatch_is_reported() {
        let other = Hash28::from([9; 28]);
        fails(|c| c.claim.network = Network::PREPROD, "network:");
        fails(|c| c.claim.floe.endpoint = "http://other".into(), "floe:");
        fails(
            |c| c.index.cardano.validator_hash = other,
            "validator: index",
        );
        fails(|c| c.gate.terms.script = other, "validator: gate");
        fails(
            |c| c.index.cardano.min_ada_buffer += 1,
            "validator: index `cardano.min_ada_buffer`",
        );
        fails(|c| c.gate.terms.provider = other, "provider:");
        fails(|c| c.claim.keyring.keys.clear(), "provider: claim has no");
        fails(
            |c| c.gate.finality_depth = c.index.retained_depth + 1,
            "depth:",
        );
        let mainnet = ClaimConfig::wallet_address_of(Network::MAINNET, [1; 32].into())
            .to_string()
            .parse()
            .unwrap();
        fails(
            |c| c.claim.change_address = Some(mainnet),
            "network: claim `change_address`",
        );
    }

    #[test]
    fn every_failure_is_reported() {
        let mut configs = consistent();
        configs.claim.network = Network::MAINNET;
        configs.gate.finality_depth = u64::MAX;
        assert_eq!(invariants(&configs).len(), 2);
    }
}
