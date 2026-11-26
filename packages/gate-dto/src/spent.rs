use minicbor::{Decode, Encode};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};
use subbit_l2_dto::{ChannelId, ChannelStatus};

/// A spend the gate accepted, in a dialect-neutral shape: who paid, where
/// their channel stands now, and whether the application owes the gate a
/// report of what it served.
///
/// CBOR via minicbor; JSON via serde (the `serde` feature).
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Spent {
    /// Verified by the gate: the application may key on it without
    /// checking anything itself.
    #[n(0)]
    pub channel_id: ChannelId,
    #[n(1)]
    pub status: ChannelStatus,
    /// The route's price depends on what is served (`ByEgress`, `ByClaim`):
    /// once the response is ready, refund with its `Content-Length` and any
    /// `SUBBIT_COST`, and the gate returns what the quote overshoots. When
    /// false the quote stands, and a refund call would return all of it.
    #[n(2)]
    pub reconcile: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use subbit_core::{Iou, Signature, Tag, VerifyingKey};

    fn spent() -> Spent {
        Spent {
            channel_id: ChannelId {
                iou_key: VerifyingKey::from([1u8; 32]),
                tag: Tag::from(b"t".to_vec()),
            },
            status: ChannelStatus {
                iou: Iou::new(7_000, Signature::from([0u8; 64])),
                spendable: Some(3_000),
                uncommitted: Some(0),
            },
            reconcile: true,
        }
    }

    #[test]
    fn roundtrips_over_cbor() {
        let s = spent();
        let bytes = minicbor::to_vec(&s).unwrap();
        assert_eq!(minicbor::decode::<Spent>(&bytes).unwrap(), s);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn roundtrips_over_json() {
        let s = spent();
        let bytes = serde_json::to_vec(&s).unwrap();
        assert_eq!(serde_json::from_slice::<Spent>(&bytes).unwrap(), s);
    }
}
