//! The index's query API. Every query is POST, the body in the same
//! negotiated format (JSON or CBOR) as the response.

use crate::{Channel, Point};

#[cfg(feature = "json")]
use serde::{Deserialize, Serialize};

pub const SEARCH_CHANNELS_PATH: &str = "/query/search-channels";
/// GET, empty 204: reachability only, for clients that can't POST a query (a browser
/// probe). Readiness is the telemetry port's `/health`.
pub const PING_PATH: &str = "/ping";

/// Channels changed since the client's last cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
pub struct SearchChannelsRequest {
    /// The client's recent cursors, newest first. Empty means from origin.
    #[cfg_attr(feature = "cbor", n(0))]
    pub points: Vec<Point>,
    /// Clamped by the server's `max_page_size`.
    #[cfg_attr(feature = "cbor", n(1))]
    pub max_items: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "json", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
pub struct SearchChannelsResponse {
    /// Where the index resumed from; `None` is origin.
    #[cfg_attr(feature = "cbor", n(0))]
    pub intersect: Option<Point>,
    /// Each changed channel's full current lines, trimmed.
    #[cfg_attr(feature = "cbor", n(1))]
    pub items: Vec<Channel>,
    /// Last block included: the client's newest cursor.
    #[cfg_attr(feature = "cbor", n(2))]
    pub point: Point,
    #[cfg_attr(feature = "cbor", n(3))]
    pub more: bool,
    #[cfg_attr(feature = "cbor", n(4))]
    pub ledger_tip: Point,
    /// Blocks behind `ledger_tip` the index can still resume from.
    #[cfg_attr(feature = "cbor", n(5))]
    pub retained_depth: u64,
}
