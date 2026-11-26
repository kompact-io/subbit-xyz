use crate::point::{OutputReference, Point};

#[cfg(feature = "json")]
use serde::{Deserialize, Serialize};

/// A variant of channel stage relevant to choosing a Backing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
pub enum Stagish {
    /// Potential Channel backing.
    #[cfg_attr(feature = "cbor", n(0))]
    Opened {
        #[cfg_attr(feature = "cbor", n(0))]
        amount: u64,
        #[cfg_attr(feature = "cbor", n(1))]
        subbed: u64,
    },
    /// Channel (line) closed, not yet settled: what it holds, what the
    /// provider had subbed by then, and when the consumer may `Elapse`
    /// (POSIX milliseconds), as the datum says.
    #[cfg_attr(feature = "cbor", n(1))]
    Closed {
        #[cfg_attr(feature = "cbor", n(0))]
        amount: u64,
        #[cfg_attr(feature = "cbor", n(1))]
        subbed: u64,
        #[cfg_attr(feature = "cbor", n(2))]
        elapse_at: u64,
    },
    /// Channel (line) settled on-chain -- the legitimate end of the
    /// line, nothing left to do.
    #[cfg_attr(feature = "cbor", n(3))]
    Settled,
    /// Line ended legitimately: a Closed/Settled tip was spent with no
    /// continuing output.
    #[cfg_attr(feature = "cbor", n(4))]
    Ended,
    /// Channel (line) terminated other than by close (a mutual spend, or
    /// an item dropped for violating well-formedness).
    #[cfg_attr(feature = "cbor", n(2))]
    Terminated,
}

/// One TxO on a lineage.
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

/// A sequence of TxOs related by lineage (parent -> child via continuing
/// output). An empty Line is treated as Terminated.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
#[cfg_attr(feature = "cbor", cbor(transparent))]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "json", serde(transparent))]
pub struct Line(#[cfg_attr(feature = "cbor", n(0))] pub Vec<Item>);
