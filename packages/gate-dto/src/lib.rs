//! What `subbit-gate` and the application it gates say to each other.
//!
//! Not the consumer wire (that is `subbit-l2-dto`, dialect by dialect).
//! A gated application never learns a dialect: it hands the gate the
//! consumer's request headers and gets back a [`Spent`], the same shape
//! whatever dialect the consumer spoke. It also sets [`COST_HEADER`] on
//! its own response to say what a `ByClaim` request actually cost.
//!
//! [`Spent`] travels as CBOR (minicbor, always) or JSON (serde, behind
//! the `serde` feature), by content type.

mod spent;
pub use spent::Spent;

/// `ByClaim`'s cost header: set by the gated application on its own
/// response, read by whatever meters it. Fixed rather than
/// provider-configurable, so every hop agrees on it without being told.
/// Not for consumers.
pub const COST_HEADER: &str = "SUBBIT_COST";

/// Content type of [`Spent`] as CBOR.
pub const CBOR_CONTENT_TYPE: &str = "application/cbor";
/// Content type of [`Spent`] as JSON.
#[cfg(feature = "serde")]
pub const JSON_CONTENT_TYPE: &str = "application/json";
