//! The x402 v2 dialect. `spec` is x402's generic vocabulary; the rest instantiates it
//! for Subbit. Binary fields are hex.

pub mod spec;

mod error;
pub use error::{X402Error, core_error, error_reason};

mod require;
pub use require::{KnownExtra, Require, SCHEME, SubbitAccept, SubbitExtra};

mod request;
pub use request::{Payload, Request};

mod response;
pub use response::{Response, SubbitExtension, from_settlement_response, to_settlement_response};
