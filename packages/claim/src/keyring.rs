//! Signs a built tx for its `specified_signatories` (aka `required_signers`).
//! A deliberate copy, to keep the `cardano-*` wallet crates out of claim's dependencies.

use std::collections::BTreeMap;

use cardano_sdk::{Hash, SigningKey, Transaction, transaction::state::ReadyForSigning};

/// FIXME: derives `Debug`/`Serialize`, so the key can leak.
#[derive(
    Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct KeyHex(#[serde(with = "hex::serde")] [u8; 32]);

impl KeyHex {
    pub fn vkh(&self) -> Hash<28> {
        Hash::<28>::new(SigningKey::from(self.0).to_verification_key())
    }
}

/// The `keys` label of the provider's own key, the one `terms.provider` names.
pub const PROVIDER: &str = "provider";

impl From<KeyHex> for SigningKey {
    fn from(value: KeyHex) -> Self {
        SigningKey::from(value.0)
    }
}

impl From<[u8; 32]> for KeyHex {
    fn from(value: [u8; 32]) -> Self {
        KeyHex(value)
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Config {
    pub keys: BTreeMap<String, KeyHex>,
}

impl Config {
    pub fn build(self) -> Keyring {
        Keyring::new(self.keys.into_values().map(|k| k.into()))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no signing key for {0:?}")]
    KeyNotRecognized(Hash<28>),
}

pub struct Keyring {
    keys: BTreeMap<Hash<28>, SigningKey>,
}

impl Keyring {
    pub fn new(keys: impl IntoIterator<Item = SigningKey>) -> Self {
        let keys = keys
            .into_iter()
            .map(|k| (Hash::<28>::new(k.to_verification_key()), k))
            .collect();
        Self { keys }
    }

    pub fn vkhs(&self) -> Vec<Hash<28>> {
        self.keys.keys().cloned().collect()
    }

    fn signing_key(&self, vkh: &Hash<28>) -> Result<&SigningKey, Error> {
        self.keys.get(vkh).ok_or(Error::KeyNotRecognized(*vkh))
    }

    pub fn sign(&self, tx: &mut Transaction<ReadyForSigning>) -> Result<(), Error> {
        for vkh in tx.specified_signatories().collect::<Vec<_>>() {
            tx.sign(self.signing_key(&vkh)?);
        }
        Ok(())
    }
}
