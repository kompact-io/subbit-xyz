use minicbor::{Decode, Encode};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// Dialect-agnostic. Vanilla sends it as-is; x402 maps it via
/// [`crate::dialect::x402::X402Error`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode, thiserror::Error)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Error {
    #[n(0)]
    #[error("other")]
    Other,
    /// UTxO at tip too shallow, bad datum, or wrong currency.
    #[n(1)]
    #[error("no channel")]
    NoChannel,
    /// Sticky once the provider has seen the close, even if it rolls back.
    #[n(2)]
    #[error("inactive channel")]
    Inactive,
    #[n(3)]
    #[error("old auth")]
    OldAuth,
    #[n(4)]
    #[error("invalid auth")]
    InvalidAuth,
    /// An initial IOU may be required even for a free request.
    #[n(5)]
    #[error("channel has no iou")]
    NoIou,
    /// Amount must strictly exceed what's already committed.
    #[n(6)]
    #[error("iou is old")]
    OldIou,
    #[n(7)]
    #[error("iou invalid")]
    InvalidIou,
    #[n(8)]
    #[error("cost exceeds what is spendable (deactivated, insufficient funds, _etc_)")]
    InsufficientFunds,
    #[n(9)]
    #[error("rate limited")]
    RateLimited,
    #[n(10)]
    #[error("mutual close not supported")]
    MutualNotSupported,
}
