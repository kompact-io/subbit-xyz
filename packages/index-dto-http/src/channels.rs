use crate::{Channel, Point};

#[cfg(feature = "json")]
use serde::{Deserialize, Serialize};

/// The index's full view at `tip`. A channel (keyed by `constants_ext`)
/// missing from `channels` is Terminated.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
pub struct Channels {
    #[cfg_attr(feature = "cbor", n(0))]
    pub tip: Point,
    #[cfg_attr(feature = "cbor", n(1))]
    pub channels: Vec<Channel>,
}
