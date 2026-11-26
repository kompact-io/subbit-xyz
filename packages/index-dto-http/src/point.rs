use subbit_core::Hash32;

#[cfg(feature = "json")]
use serde::{Deserialize, Serialize};

/// A position on chain: block slot, hash, and height.
///
/// `height` (not just `slot`) matters downstream: the server's
/// settled-depth check (README's "Downstream" section) counts block
/// depth, not slot distance -- slots per block vary, so the two aren't
/// interchangeable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
pub struct Point {
    #[cfg_attr(feature = "cbor", n(0))]
    pub slot: u64,
    #[cfg_attr(feature = "cbor", n(1))]
    pub hash: Hash32,
    #[cfg_attr(feature = "cbor", n(2))]
    pub height: u64,
}

/// Reference to a TxO: the hash of the transaction that produced it, and
/// its output index within that transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
pub struct OutputReference {
    #[cfg_attr(feature = "cbor", n(0))]
    pub tx_hash: Hash32,
    #[cfg_attr(feature = "cbor", n(1))]
    pub index: u64,
}
