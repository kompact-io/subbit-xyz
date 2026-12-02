use minicbor::{Decode, Encode};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// Mutual close tx: the consumer builds, signs and sends it (paying fee and min ada);
/// the provider validates, co-signs, broadcasts, and treats the channel as inactive.
///
/// Before co-signing, the provider requires:
///
/// - first output pays its unclaimed amount to the address derived from its key (no
///   stake, no datum, no script).
/// - the channel is an input.
/// - no inputs belong to the provider (check UTxOs at tip against its payment
///   credential).
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Mutual {
    #[n(0)]
    #[cbor(with = "minicbor::bytes")]
    #[cfg_attr(feature = "serde", serde(with = "subbit_core::hex_bytes"))]
    pub transaction: Vec<u8>,
}
