use subbit_core::Hash32;

#[cfg(feature = "json")]
use serde::{Deserialize, Serialize};

/// `height` is needed alongside `slot`: settled depth counts blocks, not
/// slots (see the index README, "Downstream").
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

/// `<height>@<slot>/<hash>`.
impl std::fmt::Display for Point {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}/{}", self.height, self.slot, self.hash)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
pub struct OutputReference {
    #[cfg_attr(feature = "cbor", n(0))]
    pub tx_hash: Hash32,
    #[cfg_attr(feature = "cbor", n(1))]
    pub index: u64,
}
