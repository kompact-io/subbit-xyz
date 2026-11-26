use subbit_core::Hash28;
use subbit_l1_dto::Constants;

use crate::Line;

#[cfg(feature = "json")]
use serde::{Deserialize, Serialize};

/// `Constants` plus the delegation (stake) credential hash: the
/// validator enforces that both are equal between an input and its
/// continuing output under a normal (non-mutual) spend.
///
/// Just the hash, not a Key/Script-tagged credential: address
/// decomposition from Floe's wire data doesn't preserve that
/// distinction either (see `floe_client::shelley_hashes`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
pub struct ConstantsExt {
    #[cfg_attr(feature = "cbor", n(0))]
    pub constants: Constants,
    #[cfg_attr(feature = "cbor", n(1))]
    pub delegation: Option<Hash28>,
}

/// A channel with no lines is treated as Terminated. Re-activation
/// requires intervention.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
pub struct Channel {
    #[cfg_attr(feature = "cbor", n(0))]
    pub constants_ext: ConstantsExt,
    #[cfg_attr(feature = "cbor", n(1))]
    pub lines: Vec<Line>,
}
