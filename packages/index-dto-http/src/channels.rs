use crate::{Channel, Point};

#[cfg(feature = "json")]
use serde::{Deserialize, Serialize};

/// Snapshot of the index service's full view at a given chain tip.
///
/// Snapshot mode: a channel (identified by its `constants_ext`) missing
/// from `channels` is implied Terminated.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
pub struct Channels {
    #[cfg_attr(feature = "cbor", n(0))]
    pub tip: Point,
    #[cfg_attr(feature = "cbor", n(1))]
    pub channels: Vec<Channel>,
}
