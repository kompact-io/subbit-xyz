//! What `subbit-gate` and the application it gates say to each other
//! (not the consumer wire: that is `subbit-l2-dto`). The application never
//! sees a dialect: it gets a [`Spent`] and sets [`COST_HEADER`] for `ByClaim`.
//! See docs/design/gate.md (app-facing API).

mod spent;
pub use spent::Spent;

/// `ByClaim`'s cost header, set by the gated application on its response.
/// Fixed, not configurable, so every hop agrees without being told.
pub const COST_HEADER: &str = "SUBBIT_COST";

pub const CBOR_CONTENT_TYPE: &str = "application/cbor";
#[cfg(feature = "serde")]
pub const JSON_CONTENT_TYPE: &str = "application/json";
