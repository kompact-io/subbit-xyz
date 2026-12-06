use minicbor::{Decode, Encode};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use subbit_core::{Tag, VerifyingKey};

/// The L2 channel identifier (`Keytag` elsewhere). Not unique at the L1: never assume
/// otherwise (docs/adrs/tag.md).
#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct ChannelId {
    #[n(0)]
    pub iou_key: VerifyingKey,
    #[n(1)]
    pub tag: Tag,
}
