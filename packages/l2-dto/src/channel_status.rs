use minicbor::{Decode, Encode};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct ChannelStatus {
    /// Latest IOU. A client behind it verifies the signature and syncs from it.
    #[n(0)]
    pub iou: subbit_core::Iou,
    /// `None` if no backing: no matching UTxO, bad datum, too shallow, or otherwise
    /// inactive.
    #[n(1)]
    pub spendable: Option<u64>,

    /// Backing not yet committed. `None`: no backing. `0`: fully committed.
    #[n(2)]
    pub uncommitted: Option<u64>,
}
