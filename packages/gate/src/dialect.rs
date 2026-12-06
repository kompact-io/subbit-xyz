//! One module per wire dialect: recognize, decode to `Request`, encode
//! results as a `Wire`. `Ctx` walks the configured dialects; nothing here
//! knows about `Ctx`.

use http::HeaderMap;
use subbit_l2_dto::{ChannelStatus, Error, MacTtl, Request, Terms};

use crate::{Keytag, catalog::ResourceInfo, wire::Wire};

#[cfg(feature = "vanilla")]
pub mod vanilla;
#[cfg(feature = "x402")]
pub mod x402;

/// What `Ctx` resolves for one request (`Ctx::quote`); dialects read what
/// they need (vanilla: nothing). `resource_url` is x402's `resource` form
/// (see `Ctx::resource_url`), not the local path used for catalog lookups.
#[derive(Clone)]
pub struct Quote<'a> {
    pub resource_url: String,
    pub cost: u64,
    pub terms: &'a Terms,
    pub resource: ResourceInfo,
}

/// `Ctx` walks these in priority order: the first that `recognizes` the
/// headers wins; if none, the first configured one sends the challenge.
pub trait Dialect: Send + Sync {
    fn name(&self) -> &'static str;

    /// Marker present; says nothing about whether `decode` succeeds.
    fn recognizes(&self, headers: &HeaderMap) -> bool;

    /// A dialect that echoes the accepted terms (x402's `accepted`) must
    /// reject an echo that doesn't match `quote`.
    fn decode(&self, headers: &HeaderMap, quote: Quote) -> Result<Request, Wire>;

    /// "Payment required": nothing recognizable was sent.
    fn challenge(&self, quote: Quote) -> Wire;

    /// `keytag` serves as the settlement identifier where a dialect needs
    /// one (x402 `batch-settlement` requires it non-empty).
    fn spend_ok(
        &self,
        quote: Quote,
        keytag: &Keytag,
        status: ChannelStatus,
        mac: Option<MacTtl>,
    ) -> Wire;

    fn refund_ok(&self, quote: Quote, keytag: &Keytag, status: ChannelStatus) -> Wire;

    /// `current` (absent for `NoChannel`, `Inactive`, `Other`) must reach
    /// the client so it can resync.
    fn error(&self, err: Error, quote: Quote, current: Option<ChannelStatus>) -> Wire;
}
