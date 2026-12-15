//! `canary init`: canary's identity in `canary.toml` (network, Floe, key refs) and its keys.
//! The gate and index URLs are wiring, from env.

use std::path::{Path, PathBuf};

use anyhow::Context;
use cardano_sdk::{Network, NetworkId, SigningKey};
use subbit_config::key::Outcome;

const SEED: &str = "secrets/canary-seed.key";
const WALLET: &str = "secrets/canary-wallet.key";

#[derive(Debug)]
pub struct Initialized {
    pub path: PathBuf,
    pub keys: Vec<(PathBuf, Outcome)>,
    pub network: Network,
    pub wallet_address: String,
}

/// Writes `dir/canary.toml`'s identity, keeping everything else in it, and the keys it
/// refers to. Unset, `network` and `floe` keep the file's values, else preprod and its
/// public Floe.
pub fn init(
    dir: &Path,
    network: Option<Network>,
    floe: Option<String>,
) -> anyhow::Result<Initialized> {
    let path = dir.join("canary.toml");
    let existing: Option<toml::Table> = match path.exists() {
        false => None,
        true => Some(
            toml::from_str(&std::fs::read_to_string(&path)?)
                .with_context(|| format!("parsing {}", path.display()))?,
        ),
    };
    let existing_network = existing
        .as_ref()
        .and_then(|t| {
            t.get("network")?
                .as_str()
                .map(|s| s.parse::<cardano_sdk::PublicNetwork>().map(Network::from))
        })
        .transpose()
        .with_context(|| format!("{}: `network`", path.display()))?;
    let network = network.or(existing_network).unwrap_or(Network::PREPROD);
    let floe = match floe {
        Some(floe) => floe,
        None => existing
            .as_ref()
            .filter(|_| existing_network == Some(network))
            .and_then(|t| t.get("floe_endpoint")?.as_str().map(str::to_string))
            .or_else(|| {
                cardano_sdk::PublicNetwork::try_from(network)
                    .ok()
                    .and_then(subbit_floe::public_endpoint)
                    .map(str::to_string)
            })
            .ok_or_else(|| anyhow::anyhow!("no Floe endpoint known for {network}: pass --floe"))?,
    };

    let mut keys = Vec::new();
    for file in [SEED, WALLET] {
        let key_path = dir.join(file);
        let (_, outcome) = subbit_config::key::ensure(&key_path)?;
        keys.push((key_path, outcome));
    }
    let wallet = subbit_config::key::read(&dir.join(WALLET))?;

    let text = match existing {
        None => template(network, &floe)?,
        Some(mut table) => {
            table.insert(
                "network".into(),
                toml::Value::try_from(l2_network(network))?,
            );
            table.insert("floe_endpoint".into(), floe.into());
            table.insert("l2_seed_hex_file".into(), SEED.into());
            table.insert("wallet_skey_file".into(), WALLET.into());
            toml::to_string_pretty(&table)?
        }
    };
    std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;

    let key = SigningKey::from(wallet);
    let wallet_address = subbit_wallet::derive_address(
        NetworkId::from(network),
        &subbit_wallet::credential_of(key.to_verification_key()),
        None,
    )
    .to_string();
    Ok(Initialized {
        path,
        keys,
        network,
        wallet_address,
    })
}

fn template(network: Network, floe: &str) -> anyhow::Result<String> {
    let network = toml::Value::try_from(l2_network(network))?;
    let floe = toml::Value::from(floe);
    Ok(format!(
        "\
# canary: who canary is. A scenario (`canary.toml` in a scenario dir) says what it does;
# env adds the gate URL, the index URL and the metrics listener.

# Floe does not say which network it serves; the gate's terms must name the same one.
network = {network}
# Floe gRPC, for canary's own L1 work.
floe_endpoint = {floe}

# Every consumer key (and so every keytag) is derived from this seed. A new one loses track
# of channels opened under the old one: tidy first.
l2_seed_hex_file = \"{SEED}\"
# The funded wallet that pays for every `Open` and tops claim up.
wallet_skey_file = \"{WALLET}\"
"
    ))
}

fn l2_network(network: Network) -> subbit_l2_dto::Network {
    match cardano_sdk::PublicNetwork::try_from(network).expect("public network") {
        cardano_sdk::PublicNetwork::Mainnet => subbit_l2_dto::Network::Mainnet,
        cardano_sdk::PublicNetwork::Preprod => subbit_l2_dto::Network::Preprod,
        cardano_sdk::PublicNetwork::Preview => subbit_l2_dto::Network::Preview,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("canary-init-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_fresh_dir_gets_identity_and_keys() {
        let d = dir("fresh");
        let out = init(&d, None, None).unwrap();
        assert_eq!(out.network, Network::PREPROD);
        assert!(out.keys.iter().all(|(_, o)| *o == Outcome::Wrote));
        assert!(out.wallet_address.starts_with("addr_test1"));
        let table: toml::Table =
            toml::from_str(&std::fs::read_to_string(&out.path).unwrap()).unwrap();
        assert_eq!(table["network"].as_str(), Some("Preprod"));
        assert_eq!(
            table["floe_endpoint"].as_str(),
            Some("https://grpc.floe.kompact.io")
        );
        assert_eq!(table["l2_seed_hex_file"].as_str(), Some(SEED));
        assert_eq!(table["wallet_skey_file"].as_str(), Some(WALLET));
    }

    #[test]
    fn canary_loads_it_with_its_wiring() {
        let d = dir("loads");
        let out = init(&d, None, None).unwrap();
        let wiring = figment::providers::Serialized::defaults(std::collections::BTreeMap::from([
            ("gate_url", "http://gate"),
            ("index_url", "http://index"),
        ]));
        let config: crate::config::Config = subbit_config::files(&[&out.path])
            .merge(wiring)
            .extract()
            .unwrap();
        assert_eq!(config.network, subbit_l2_dto::Network::Preprod);
        let shown = format!("{config:?}");
        for key in [config.l2_seed().unwrap(), config.wallet_skey().unwrap()] {
            assert!(!shown.contains(&hex::encode(key)));
        }
    }

    #[test]
    fn a_rerun_keeps_keys_and_the_rest() {
        let d = dir("rerun");
        let first = init(&d, None, None).unwrap();
        let path = d.join("canary.toml");
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("{text}round_secs = 7\n")).unwrap();
        let second = init(&d, None, Some("http://floe:1".into())).unwrap();
        assert_eq!(first.wallet_address, second.wallet_address);
        assert!(second.keys.iter().all(|(_, o)| *o == Outcome::Kept));
        let table: toml::Table = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(table["round_secs"].as_integer(), Some(7));
        assert_eq!(table["floe_endpoint"].as_str(), Some("http://floe:1"));
    }

    #[test]
    fn a_network_without_a_public_floe_needs_one() {
        let d = dir("preview");
        let err = init(&d, Some(Network::PREVIEW), None).unwrap_err();
        assert!(err.to_string().contains("--floe"), "{err}");
    }
}
