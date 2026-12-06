use crate::point::{OutputReference, Point};

#[cfg(feature = "json")]
use serde::{Deserialize, Serialize};

/// Channel stage, as far as choosing a Backing needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
pub enum Stagish {
    #[cfg_attr(feature = "cbor", n(0))]
    Opened {
        #[cfg_attr(feature = "cbor", n(0))]
        amount: u64,
        #[cfg_attr(feature = "cbor", n(1))]
        subbed: u64,
    },
    /// Closed, not settled. `elapse_at`: when the consumer may `Elapse`
    /// (POSIX ms).
    #[cfg_attr(feature = "cbor", n(1))]
    Closed {
        #[cfg_attr(feature = "cbor", n(0))]
        amount: u64,
        #[cfg_attr(feature = "cbor", n(1))]
        subbed: u64,
        #[cfg_attr(feature = "cbor", n(2))]
        elapse_at: u64,
    },
    #[cfg_attr(feature = "cbor", n(3))]
    Settled,
    /// A Closed/Settled tip was spent with no continuing output.
    #[cfg_attr(feature = "cbor", n(4))]
    Ended,
    /// Ended other than by close: a mutual spend, or an item dropped as
    /// ill-formed.
    #[cfg_attr(feature = "cbor", n(2))]
    Terminated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
pub struct Item {
    #[cfg_attr(feature = "cbor", n(0))]
    pub created_at: Point,
    #[cfg_attr(feature = "cbor", n(1))]
    pub txo_ref: OutputReference,
    #[cfg_attr(feature = "cbor", n(2))]
    pub stage: Stagish,
}

/// TxOs linked parent -> child by continuing output. Empty means Terminated.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
#[cfg_attr(feature = "cbor", cbor(transparent))]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "json", serde(transparent))]
pub struct Line(#[cfg_attr(feature = "cbor", n(0))] pub Vec<Item>);
