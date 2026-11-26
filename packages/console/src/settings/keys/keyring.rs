//! Console's own keyring, parallel to -- not shared with, not upstreamed
//! from -- `subbit-claim`'s `src/keyring.rs`/`subbit-cli`'s
//! `src/cmd/keyring.rs`. See plan-subbit-console.md section E.
//!
//! Each labelled entry carries two independent role flags, `is_consumer`
//! and `is_iou`: a single ed25519 keypair can legitimately serve as
//! `Constants.consumer` (hashed to a vkh, Cardano-style) and/or
//! `Constants.iou_key` (used as-is) for different channels, since both
//! are the same underlying cryptographic primitive, just used two
//! different ways (see `docs/adrs/x402.md`'s keytag note, and plan
//! section E's resolution on why a wallet's own vkh is `consumer`-only,
//! never `iou_key`). `Keyring::consumers`/`Keyring::iou_keys` are the
//! "populated by the keyring" half of `crate::Consumers`/`crate::
//! IouKeys`'s own `effective` views -- see those modules' docs.

use std::collections::BTreeMap;
use std::str::FromStr;

use cardano_sdk::Hash;
use ed25519_dalek::SigningKey;

use subbit_core::{Hash28, VerifyingKey};

use crate::{Consumers, Error, IouKeys};

/// On-disk/wire shape for a held signing key: hex-encoded 32-byte
/// ed25519 seed, the exact shape `subbit_stamp::account::Config::
/// signing_key` expects -- a Keyring entry is directly exportable as a
/// Stamp `Config` once paired with a tag (see plan section E's "Export
/// to Stamp is insisted on, not optional").
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SigningKeyHex(#[serde(with = "hex::serde")] [u8; 32]);

impl SigningKeyHex {
    /// From entropy the host supplied -- the engine never draws its own.
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self(seed)
    }

    pub fn to_bytes(&self) -> [u8; 32] {
        self.0
    }

    pub fn verifying_key(&self) -> VerifyingKey {
        let sk = SigningKey::from_bytes(&self.0);
        VerifyingKey::from(sk.verifying_key().to_bytes())
    }

    /// This key's `Constants.consumer`-shaped identity: a Cardano-style
    /// payment-key hash (blake2b-224) of the verifying key, *not* the
    /// raw verifying key itself -- `cardano_sdk::Hash::<28>::new` hashes
    /// whatever bytes it's given, the same way `claim`/`session`'s own
    /// keyrings derive a vkh from a signing key.
    pub fn consumer_hash(&self) -> Hash28 {
        Hash28::from(<[u8; 28]>::from(Hash::<28>::new(self.verifying_key())))
    }
}

impl From<[u8; 32]> for SigningKeyHex {
    fn from(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl FromStr for SigningKeyHex {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        let bytes = hex::decode(s)?;
        let bytes: [u8; 32] = bytes
            .try_into()
            .map_err(|_| Error::Key("signing key must be 32 bytes".to_string()))?;
        Ok(Self(bytes))
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Entry {
    key: SigningKeyHex,
    is_consumer: bool,
    is_iou: bool,
    /// Flags this key as usable to sign a provider-required `Will`
    /// (`Sub`/`Settle` -- see `subbit_tx::step::Will::signer`). Console was
    /// originally consumer-only; this role exists purely so an admin
    /// caller (`admin.rs`, gated behind the `admin` feature) can stage
    /// *and* actually sign those, without forcing a provider identity into
    /// the `is_consumer` namespace it doesn't belong in. `#[serde(default)]`
    /// so a `Ctx` persisted before this field existed still deserializes
    /// (as `false`).
    #[serde(default)]
    is_provider: bool,
    /// `key`'s verifying key and consumer hash, derived once. A derivation
    /// is an ed25519 scalar multiplication, and every lookup by key
    /// (labels, "is it mine", "can I sign") walks the whole keyring: with
    /// hundreds of keys and thousands of channels, re-deriving per lookup
    /// cost minutes per render.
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

    /// Checked against by `Consumers::insert`/`IouKeys::insert` so a
    /// label can't exist as both a keyring-derived and an independent
    /// entry in the same namespace at once.
    pub fn is_consumer_label(&self, label: &str) -> bool {
        self.entries.get(label).is_some_and(|e| e.is_consumer)
    }

    pub fn is_iou_label(&self, label: &str) -> bool {
        self.entries.get(label).is_some_and(|e| e.is_iou)
    }

    /// Every `is_consumer`-flagged entry's label + derived vkh -- the
    /// "populated by the keyring" half of `Consumers::effective`.
    pub fn consumers(&self) -> impl Iterator<Item = (&String, Hash28)> {
        self.entries
            .iter()
            .filter(|(_, e)| e.is_consumer)
            .map(|(label, e)| (label, e.consumer_hash()))
    }

    /// Every `is_iou`-flagged entry's label + verifying key -- the
    /// "populated by the keyring" half of `IouKeys::effective`.
    /// Derives (and caches) the keys of up to `max` entries not derived yet;
    /// returns whether all are. Lets a host spread the one-off cost (an ed25519
    /// scalar multiplication per entry, hundreds of entries) over idle time
    /// instead of paying it in the first render.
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

    pub fn iou_keys(&self) -> impl Iterator<Item = (&String, VerifyingKey)> {
        self.entries
            .iter()
            .filter(|(_, e)| e.is_iou)
            .map(|(label, e)| (label, e.verifying_key()))
    }

    /// Stores an existing signing key under `label`, flagged for the
    /// `consumer`/`iou_key` roles given. Rejects a label or a key value
    /// already held here, *and* a flagged role whose derived identity
    /// already exists as an independent `consumers`/`iou_keys` entry --
    /// the full "no duplicate keys and/or labels" invariant, checked
    /// eagerly here rather than left for `Consumers`/`IouKeys` to
    /// discover later.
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

    /// Test-only: a distinct deterministic key per call. Production keys
    /// come from host entropy via `Ctx::keyring_generate`.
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

    /// The held signing key whose derived `consumer_hash()` matches
    /// `vkh`, if any -- `submit`'s own witness-aggregation step uses
    /// this to sign a required signatory this console already holds
    /// locally, without needing the connected submit wallet's key to
    /// cover it too (see `ui::wasm::submit`'s own doc).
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

    /// The held signing key whose derived `consumer_hash()` matches
    /// `vkh`, if any, and is flagged `is_provider` -- `submit`'s own
    /// witness-aggregation step uses this the same way it uses
    /// `signing_key_for_consumer`, just for a `Sub`/`Settle` Will's
    /// provider-required signatory instead of a consumer one. The hash
    /// itself is the same derivation either way (a vkh is a vkh); only
    /// the role flag distinguishes which namespace a held key is being
    /// used as.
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
        // Mint a key via a throwaway keyring, never actually registered
        // in the real one, just to learn its derived vkh -- then
        // register that vkh independently, simulating a prior import
        // that the real keyring's own insert now collides with.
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
