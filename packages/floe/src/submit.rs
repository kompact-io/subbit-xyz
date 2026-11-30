//! The Floe side of getting a tx on chain, in `cardano_sdk` terms: converting
//! Floe's DTOs ([`convert`]) and reading a submit rejection ([`reject`]).
//! Tracking, retry and backoff live in `subbit-wallet`'s `Mule`, which
//! uses these.

mod convert;
mod reject;
mod sight;

pub use convert::{
    OutputError, find_ref_script, live_map, out_ref_to_input, to_input, to_input_output, to_output,
    to_txo_ref,
};
pub use reject::{OutRef, Overrun, Rejection, classify, classify_message, classify_other};
pub use sight::{Seen, Sighting, sight};
