//! Request/response types for the index's query API.
//!
//! Every route is POST: the request travels as a body in the same
//! negotiated wire format (JSON or CBOR) as the response.

use crate::{Channel, Point};

#[cfg(feature = "json")]
use serde::{Deserialize, Serialize};

/// Route for [`SearchChannelsRequest`] / [`SearchChannelsResponse`].
pub const SEARCH_CHANNELS_PATH: &str = "/query/search-channels";

/// Ask for the channels that changed since the client's last cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
pub struct SearchChannelsRequest {
    /// The client's recent cursors, newest first. Empty means from origin.
    #[cfg_attr(feature = "cbor", n(0))]
    pub points: Vec<Point>,
    /// Soft page-size limit; clamped by the server's `max_page_size`.
    #[cfg_attr(feature = "cbor", n(1))]
    pub max_items: Option<u32>,
}

/// One page of changed channels.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
pub struct SearchChannelsResponse {
    /// The point the index resumed from. `None` means from origin.
    #[cfg_attr(feature = "cbor", n(0))]
    pub intersect: Option<Point>,
    /// Each changed channel's full current lines, trimmed.
    #[cfg_attr(feature = "cbor", n(1))]
    pub items: Vec<Channel>,
    /// The last block included; the client records it as its newest cursor.
    #[cfg_attr(feature = "cbor", n(2))]
    pub point: Point,
    /// More pages remain after `point`.
    #[cfg_attr(feature = "cbor", n(3))]
    pub more: bool,
    /// The index's ledger tip when the response was built.
    #[cfg_attr(feature = "cbor", n(4))]
    pub ledger_tip: Point,
    /// How many blocks behind `ledger_tip` the index retains and can
    /// resume from.
    #[cfg_attr(feature = "cbor", n(5))]
    pub retained_depth: u64,
}
