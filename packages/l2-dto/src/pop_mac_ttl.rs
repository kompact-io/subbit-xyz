use minicbor::{Decode, Encode};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use subbit_core::{Instant, MacSig, Signature, Tag, VerifyingKey, tbs};

/// What a `Pop` or `Mac` proves live possession of. An `Iou`'s rising amount is its
/// freshness; this has none, so it carries an expiry.
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct KeyTagTtl {
    #[n(0)]
    pub key: VerifyingKey,
    #[n(1)]
    pub tag: Tag,
    #[n(2)]
    pub expires_at: Instant,
}

impl KeyTagTtl {
    /// The domain-tagged bytes `PopTtl`/`MacTtl` sign, not the bare encoding.
    pub fn tbs(&self) -> Vec<u8> {
        tbs::subbit(self)
    }
}

/// Proof of possession (Ed25519).
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct PopTtl {
    #[n(0)]
    pub body: KeyTagTtl,
    #[n(1)]
    pub sig: Signature,
}

/// Server-issued after a `Pop`, so later requests skip the Ed25519 check.
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct MacTtl {
    #[n(0)]
    pub body: KeyTagTtl,
    #[n(1)]
    pub sig: MacSig,
}

/// The `iou_key` also signs IOUs, so an `Iou` signature must never pass as a `Pop` or
/// the reverse. `PopTtl`/`MacTtl` stay concrete structs, not a shared generic, so that
/// scrutiny happens once, here.
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum PopMacTtl {
    #[n(0)]
    Pop(#[n(0)] PopTtl),
    #[n(1)]
    Mac(#[n(0)] MacTtl),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_tag_ttl() -> KeyTagTtl {
        KeyTagTtl {
            key: VerifyingKey::from([1u8; 32]),
            tag: Tag::from(b"t".to_vec()),
            expires_at: Instant::from_secs(0),
        }
    }

    #[test]
    fn pop_roundtrips() {
        let pop = PopMacTtl::Pop(PopTtl {
            body: key_tag_ttl(),
            sig: Signature::from([0u8; 64]),
        });
        let bytes = minicbor::to_vec(&pop).expect("encode failed");
        let decoded: PopMacTtl = minicbor::decode(&bytes).expect("decode failed");
        assert_eq!(pop, decoded);
    }

    #[test]
    fn mac_roundtrips() {
        let mac = PopMacTtl::Mac(MacTtl {
            body: key_tag_ttl(),
            sig: MacSig::from([0u8; 20]),
        });
        let bytes = minicbor::to_vec(&mac).expect("encode failed");
        let decoded: PopMacTtl = minicbor::decode(&bytes).expect("decode failed");
        assert_eq!(mac, decoded);
    }
}
