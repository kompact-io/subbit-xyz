//! Embedded wallet key/delegation state: free functions over the in-memory
//! `subbit_wallet::Store`. No I/O; the live `Embedded` is built by the skins.

use std::str::FromStr;

use cardano_sdk::{Credential, LeakableSigningKey, NetworkId, address::kind};

use crate::Error;

pub use subbit_wallet::Store;

/// Never key material (see `reveal`).
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct View {
    pub has_key: bool,
    pub has_delegation: bool,
}

pub fn view(store: &Store) -> View {
    View {
        has_key: !store.is_empty(),
        has_delegation: store.delegation.is_some(),
    }
}

/// Shown once, like `Keyring::generate`.
pub fn generate(store: &mut Store, seed: [u8; 32]) -> LeakableSigningKey {
    let key = LeakableSigningKey::from_str(&hex::encode(seed)).expect("any 32 bytes is a key");
    store.signing_key = Some(key.clone());
    key
}

pub fn import(store: &mut Store, hex: &str) -> Result<(), Error> {
    let key = LeakableSigningKey::from_str(hex).map_err(|e| Error::Key(e.to_string()))?;
    store.signing_key = Some(key);
    Ok(())
}

pub fn set_delegation(store: &mut Store, credential: Credential) {
    store.delegation = Some(credential);
}

pub fn clear_delegation(store: &mut Store) {
    store.delegation = None;
}

pub fn scrub(store: &mut Store) {
    store.scrub();
}

/// For backup; `None` if no key is configured. Distinct from `view` so this
/// sensitive call site is easy to grep for.
pub fn reveal(store: &Store) -> Option<LeakableSigningKey> {
    store.signing_key.clone()
}

/// Pure derivation; `None` if no key is configured.
pub fn address(store: &Store, network: NetworkId) -> Option<cardano_sdk::Address<kind::Any>> {
    let key = store.signing_key.as_ref()?.clone().into_signing_key();
    let credential = subbit_wallet::credential_of(key.to_verification_key());
    Some(subbit_wallet::derive_address(
        network,
        &credential,
        store.delegation.as_ref(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_then_import_round_trips_the_same_key() {
        let mut store = Store::default();
        assert!(!view(&store).has_key);

        let key = generate(&mut store, [7u8; 32]);
        assert!(view(&store).has_key);

        let mut other = Store::default();
        import(&mut other, &subbit_wallet::reveal_hex(&key)).unwrap();
        assert_eq!(store.signing_key.is_some(), other.signing_key.is_some());
        assert_eq!(
            reveal(&store).map(|k| subbit_wallet::reveal_hex(&k)),
            reveal(&other).map(|k| subbit_wallet::reveal_hex(&k)),
        );
    }

    #[test]
    fn import_rejects_garbage_hex() {
        let mut store = Store::default();
        assert!(import(&mut store, "not hex").is_err());
        assert!(!view(&store).has_key);
    }

    #[test]
    fn scrub_clears_key_and_delegation() {
        let mut store = Store::default();
        generate(&mut store, [9u8; 32]);
        set_delegation(
            &mut store,
            Credential::from_key(cardano_sdk::Hash::<28>::from([1u8; 28])),
        );
        assert!(view(&store).has_key && view(&store).has_delegation);

        scrub(&mut store);
        let v = view(&store);
        assert!(!v.has_key && !v.has_delegation);
    }

    #[test]
    fn address_is_none_until_a_key_exists() {
        let mut store = Store::default();
        assert!(address(&store, NetworkId::from(cardano_sdk::PublicNetwork::Preprod)).is_none());
        generate(&mut store, [9u8; 32]);
        assert!(address(&store, NetworkId::from(cardano_sdk::PublicNetwork::Preprod)).is_some());
    }
}
