//! Deterministic consumer identity derivation from the root seed (`l2_seed_hex`).

use subbit_console::SigningKeyHex;
use subbit_core::{Hash28, Tag};

/// `Constants.consumer`'s Cardano key hash for `seed`.
pub fn hash28_from_seed(seed: &[u8; 32]) -> Hash28 {
    SigningKeyHex::from(*seed).consumer_hash()
}

/// Derives a labelled 32-byte seed from one root seed.
pub fn derive_seed(base: &[u8; 32], label: &str) -> [u8; 32] {
    *blake3::hash(&[base.as_slice(), label.as_bytes()].concat()).as_bytes()
}

/// Consumer `i`'s identity. `i` is a run-wide index that is never reused, so every
/// channel gets a fresh seed (and so a fresh `iou_key`).
pub fn consumer_seed(l2_seed: &[u8; 32], i: usize) -> [u8; 32] {
    derive_seed(l2_seed, &format!("consumer-{i}"))
}

/// Consumer `i`'s on-chain channel tag, namespaced by `l2_seed`.
pub fn tag_for(l2_seed: &[u8; 32], i: usize) -> Tag {
    Tag::from(format!("{}{i}", hex::encode(&l2_seed[..2])).into_bytes())
}
