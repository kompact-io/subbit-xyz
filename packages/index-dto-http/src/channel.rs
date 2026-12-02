use subbit_core::Hash28;
use subbit_l1_dto::Constants;

use crate::Line;

#[cfg(feature = "json")]
use serde::{Deserialize, Serialize};

/// `Constants` plus the stake credential hash: the validator keeps both
/// equal across a normal (non-mutual) continuing spend. Hash only, not
/// Key/Script-tagged.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
pub struct ConstantsExt {
    #[cfg_attr(feature = "cbor", n(0))]
    pub constants: Constants,
    #[cfg_attr(feature = "cbor", n(1))]
    pub delegation: Option<Hash28>,
}

/// No lines means Terminated; re-activation requires intervention.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
pub struct Channel {
    #[cfg_attr(feature = "cbor", n(0))]
    pub constants_ext: ConstantsExt,
    #[cfg_attr(feature = "cbor", n(1))]
    pub lines: Vec<Line>,
}
