//! Console's keyring. Each entry has independent `is_consumer` (hashed to a
//! vkh) and `is_iou` (raw key) flags: one ed25519 keypair can serve either
//! role. `consumers`/`iou_keys` are the keyring half of the `effective` views.

use std::collections::BTreeMap;
use std::str::FromStr;

use cardano_sdk::Hash;
use ed25519_dalek::SigningKey;

use subbit_core::{Hash28, Secret, VerifyingKey};

use crate::{Consumers, Error, IouKeys};

/// Hex 32-byte ed25519 seed, the shape `subbit_stamp::account::Config::signing_key`
/// expects, so an entry exports directly to Stamp.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SigningKeyHex(#[serde(with = "hex::serde")] Secret<[u8; 32]>);

impl SigningKeyHex {
    /// The engine never draws its own entropy.
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self(Secret::new(seed))
    }

    pub fn to_bytes(&self) -> [u8; 32] {
        *self.0.expose()
    }

    pub fn verifying_key(&self) -> VerifyingKey {
        let sk = SigningKey::from_bytes(self.0.expose());
        VerifyingKey::from(sk.verifying_key().to_bytes())
    }

    /// blake2b-224 of the verifying key (a vkh), not the raw key.
    pub fn consumer_hash(&self) -> Hash28 {
        Hash28::from(<[u8; 28]>::from(Hash::<28>::new(self.verifying_key())))
    }
}

impl From<[u8; 32]> for SigningKeyHex {
    fn from(bytes: [u8; 32]) -> Self {
        Self(Secret::new(bytes))
    }
}

impl FromStr for SigningKeyHex {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        let bytes = hex::decode(s)?;
        let bytes: [u8; 32] = bytes
            .try_into()
            .map_err(|_| Error::Key("signing key must be 32 bytes".to_string()))?;
        Ok(Self(Secret::new(bytes)))
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Entry {
    key: SigningKeyHex,
    is_consumer: bool,
    is_iou: bool,
    /// Usable to sign a provider-required `Will` (`Sub`/`Settle`), kept apart
    /// from `is_consumer`. Defaulted so older stores load.
    #[serde(default)]
    is_provider: bool,
    /// Derived once: each derivation is a scalar multiplication and every
    /// lookup walks the keyring; re-deriving cost minutes per render at
    /// hundreds of keys and thousands of channels.
    #[serde(skip)]
    derived: std::sync::OnceLock<(VerifyingKey, Hash28)>,
}

impl Entry {
    fn new(key: SigningKeyHex, is_consumer: bool, is_iou: bool, is_provider: bool) -> Self {
        Self {
            key,
            is_consumer,
            is_iou,
            is_provider,
            derived: std::sync::OnceLock::new(),
        }
    }

    fn verifying_key(&self) -> VerifyingKey {
        self.derived().0
    }

    fn consumer_hash(&self) -> Hash28 {
        self.derived().1
    }

    fn derived(&self) -> &(VerifyingKey, Hash28) {
        self.derived
            .get_or_init(|| (self.key.verifying_key(), self.key.consumer_hash()))
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Keyring {
    entries: BTreeMap<String, Entry>,
}

impl Keyring {
    fn label_holding(&self, key: &SigningKeyHex) -> Option<&String> {
        self.entries
            .iter()
            .find(|(_, e)| &e.key == key)
            .map(|(label, _)| label)
    }

    /// So a label can't be both keyring-derived and independent in one namespace.
    pub fn is_consumer_label(&self, label: &str) -> bool {
        self.entries.get(label).is_some_and(|e| e.is_consumer)
    }

    pub fn is_iou_label(&self, label: &str) -> bool {
        self.entries.get(label).is_some_and(|e| e.is_iou)
    }

    /// The keyring half of `Consumers::effective`.
    pub fn consumers(&self) -> impl Iterator<Item = (&String, Hash28)> {
        self.entries
            .iter()
            .filter(|(_, e)| e.is_consumer)
            .map(|(label, e)| (label, e.consumer_hash()))
    }

    /// Derives (and caches) up to `max` not-yet-derived entries; returns whether
    /// all are. Lets a host spread the ed25519 cost over idle time.
    pub fn warm(&self, max: usize) -> bool {
        let mut cold = self.entries.values().filter(|e| e.derived.get().is_none());
        for e in cold.by_ref().take(max) {
            e.derived();
        }
        cold.next().is_none()
    }

    /// The consumer vkhs this keyring can sign for (`signing_key_for_consumer`).
    pub fn consumer_signers(&self) -> impl Iterator<Item = Hash28> + '_ {
        self.entries
            .values()
            .filter(|e| e.is_consumer)
            .map(|e| e.consumer_hash())
    }

    /// The provider vkhs this keyring can sign for (`signing_key_for_provider`).
    pub fn provider_signers(&self) -> impl Iterator<Item = Hash28> + '_ {
        self.entries
            .values()
            .filter(|e| e.is_provider)
            .map(|e| e.consumer_hash())
    }

    /// The keyring half of `IouKeys::effective`.
    pub fn iou_keys(&self) -> impl Iterator<Item = (&String, VerifyingKey)> {
        self.entries
            .iter()
            .filter(|(_, e)| e.is_iou)
            .map(|(label, e)| (label, e.verifying_key()))
    }

    /// Rejects a label or key already held here, and a flagged role whose
    /// identity already exists as an independent `consumers`/`iou_keys` entry.
    #[allow(clippy::too_many_arguments)]
    pub fn insert(
        &mut self,
        label: String,
        key: SigningKeyHex,
        is_consumer: bool,
        is_iou: bool,
        is_provider: bool,
        consumers: &Consumers,
        iou_keys: &IouKeys,
    ) -> Result<(), Error> {
        if self.entries.contains_key(&label) {
            return Err(Error::LabelTaken(label));
        }
        if let Some(existing) = self.label_holding(&key) {
            return Err(Error::KeyTaken(existing.clone()));
        }
        if is_consumer && consumers.contains(&key.consumer_hash()) {
            return Err(Error::KeyTaken(label));
        }
        if is_iou && iou_keys.contains(&key.verifying_key()) {
            return Err(Error::KeyTaken(label));
        }
        self.entries
            .insert(label, Entry::new(key, is_consumer, is_iou, is_provider));
        Ok(())
    }

    /// Test-only; production keys come from host entropy.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn generate(
        &mut self,
        label: String,
        is_consumer: bool,
        is_iou: bool,
        is_provider: bool,
        consumers: &Consumers,
        iou_keys: &IouKeys,
    ) -> Result<SigningKeyHex, Error> {
        use std::sync::atomic::{AtomicU8, Ordering};
        static N: AtomicU8 = AtomicU8::new(1);
        let mut seed = [0u8; 32];
        seed[0] = N.fetch_add(1, Ordering::Relaxed);
        let key = SigningKeyHex::from_seed(seed);
        self.insert(
            label,
            key.clone(),
            is_consumer,
            is_iou,
            is_provider,
            consumers,
            iou_keys,
        )?;
        Ok(key)
    }

    pub fn remove(&mut self, label: &str) -> Option<SigningKeyHex> {
        self.entries.remove(label).map(|e| e.key)
    }

    pub fn get(&self, label: &str) -> Option<&SigningKeyHex> {
        self.entries.get(label).map(|e| &e.key)
    }

    /// Lets `submit` sign a required signatory held locally, without the
    /// connected wallet.
    pub fn signing_key_for_consumer(
        &self,
        vkh: cardano_sdk::Hash<28>,
    ) -> Option<cardano_sdk::SigningKey> {
        let target = Hash28::from(<[u8; 28]>::from(vkh));
        self.entries
            .values()
            .find(|e| e.is_consumer && e.consumer_hash() == target)
            .map(|e| cardano_sdk::SigningKey::from(e.key.to_bytes()))
    }

    /// As `signing_key_for_consumer`, but only for keys flagged `is_provider`
    /// (a `Sub`/`Settle` signatory).
    pub fn signing_key_for_provider(
        &self,
        vkh: cardano_sdk::Hash<28>,
    ) -> Option<cardano_sdk::SigningKey> {
        let target = Hash28::from(<[u8; 28]>::from(vkh));
        self.entries
            .values()
            .find(|e| e.is_provider && e.consumer_hash() == target)
            .map(|e| cardano_sdk::SigningKey::from(e.key.to_bytes()))
    }

    /// The signing key behind an IOU key, for a stamp setup.
    pub fn signing_key_for_iou(&self, key: &VerifyingKey) -> Option<&SigningKeyHex> {
        self.entries
            .values()
            .find(|e| e.is_iou && &e.verifying_key() == key)
            .map(|e| &e.key)
    }

    pub fn labels(&self) -> impl Iterator<Item = &String> {
        self.entries.keys()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &SigningKeyHex)> {
        self.entries.iter().map(|(label, e)| (label, &e.key))
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_hides_keys_but_the_store_keeps_hex() {
        let mut keyring = Keyring::default();
        let (none, none_ious) = (Consumers::default(), IouKeys::default());
        let key = SigningKeyHex::from_seed([0xAB; 32]);
        keyring
            .insert("k".into(), key, true, true, false, &none, &none_ious)
            .unwrap();
        let key_hex = "ab".repeat(32);

        let shown = format!("{keyring:?}");
        assert!(shown.contains("SigningKeyHex(<redacted>)"));
        assert!(!shown.contains(&key_hex) && !shown.contains("171"));

        let json = serde_json::to_string(&keyring).unwrap();
        assert!(json.contains(&format!("\"{key_hex}\"")));
        let back: Keyring = serde_json::from_str(&json).unwrap();
        assert_eq!(back.entries["k"].key.to_bytes(), [0xAB; 32]);
    }

    #[test]
    fn signing_key_for_iou_finds_only_iou_flagged_keys() {
        let mut keyring = Keyring::default();
        let (none, none_ious) = (Consumers::default(), IouKeys::default());
        let iou = SigningKeyHex::from_seed([1; 32]);
        let consumer = SigningKeyHex::from_seed([2; 32]);
        keyring
            .insert(
                "i".into(),
                iou.clone(),
                false,
                true,
                false,
                &none,
                &none_ious,
            )
            .unwrap();
        keyring
            .insert(
                "c".into(),
                consumer.clone(),
                true,
                false,
                false,
                &none,
                &none_ious,
            )
            .unwrap();
        assert_eq!(
            keyring.signing_key_for_iou(&iou.verifying_key()),
            Some(&iou)
        );
        assert_eq!(keyring.signing_key_for_iou(&consumer.verifying_key()), None);
    }

    #[test]
    fn duplicate_label_is_rejected() {
        let mut keyring = Keyring::default();
        keyring
            .generate(
                "alice".to_string(),
                false,
                false,
                false,
                &Consumers::default(),
                &IouKeys::default(),
            )
            .unwrap();
        assert!(matches!(
            keyring.generate(
                "alice".to_string(),
                false,
                false,
                false,
                &Consumers::default(),
                &IouKeys::default()
            ),
            Err(Error::LabelTaken(label)) if label == "alice"
        ));
    }

    #[test]
    fn duplicate_key_value_is_rejected_under_a_different_label() {
        let mut keyring = Keyring::default();
        let key = keyring
            .generate(
                "alice".to_string(),
                false,
                false,
                false,
                &Consumers::default(),
                &IouKeys::default(),
            )
            .unwrap();
        assert!(matches!(
            keyring.insert(
                "bob".to_string(),
                key,
                false,
                false,
                false,
                &Consumers::default(),
                &IouKeys::default()
            ),
            Err(Error::KeyTaken(label)) if label == "alice"
        ));
    }

    #[test]
    fn flagged_consumer_colliding_with_an_independent_entry_is_rejected() {
        // Learn a key's vkh via a throwaway keyring, register it independently,
        // then the real keyring's insert must collide.
        let key = Keyring::default()
            .generate(
                "scratch".to_string(),
                false,
                false,
                false,
                &Consumers::default(),
                &IouKeys::default(),
            )
            .unwrap();
        let mut consumers = Consumers::default();
        let empty_keyring = Keyring::default();
        consumers
            .insert("existing".to_string(), key.consumer_hash(), &empty_keyring)
            .unwrap();

        let mut keyring = Keyring::default();
        assert!(matches!(
            keyring.insert(
                "alice".to_string(),
                key,
                true,
                false,
                false,
                &consumers,
                &IouKeys::default()
            ),
            Err(Error::KeyTaken(label)) if label == "alice"
        ));
    }

    #[test]
    fn consumers_and_iou_keys_are_populated_from_flagged_entries() {
        let mut keyring = Keyring::default();
        let key = keyring
            .generate(
                "alice".to_string(),
                true,
                true,
                false,
                &Consumers::default(),
                &IouKeys::default(),
            )
            .unwrap();

        assert_eq!(
            keyring.consumers().collect::<Vec<_>>(),
            vec![(&"alice".to_string(), key.consumer_hash())]
        );
        assert_eq!(
            keyring.iou_keys().collect::<Vec<_>>(),
            vec![(&"alice".to_string(), key.verifying_key())]
        );
    }

    #[test]
    fn unflagged_entry_populates_neither() {
        let mut keyring = Keyring::default();
        keyring
            .generate(
                "alice".to_string(),
                false,
                false,
                false,
                &Consumers::default(),
                &IouKeys::default(),
            )
            .unwrap();

        assert_eq!(keyring.consumers().count(), 0);
        assert_eq!(keyring.iou_keys().count(), 0);
    }

    #[test]
    fn signing_key_hex_roundtrips_through_hex() {
        let mut keyring = Keyring::default();
        let key = keyring
            .generate(
                "alice".to_string(),
                false,
                false,
                false,
                &Consumers::default(),
                &IouKeys::default(),
            )
            .unwrap();
        let hex = key.to_bytes();
        let parsed = SigningKeyHex::from(hex);
        assert_eq!(parsed, key);
    }
}
