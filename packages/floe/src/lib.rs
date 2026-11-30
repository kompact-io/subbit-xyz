//! Helpers for using Floe from subbit crates. Downstream code uses
//! `floe_client::Backend` and Floe's own DTOs directly -- nothing here wraps
//! them, and no transport is chosen here. What lives here is what every
//! consumer used to copy. Everything public is re-exported from this root.
//!
//! - **search** (always): the `SearchUtxos` pagination loops.
//! - **submit** (feature `submit`): everything to do with getting a tx on
//!   chain with `cardano_sdk` types -- Floe DTO conversion and classifying a
//!   rejection (amaru's own wording). Tracking and retry are `subbit-wallet`'s.
//! - **channel** (feature `subbit`): Floe utxo -> channel data, with no
//!   `cardano-sdk` and no `subbit-tx`.

mod search;

pub use search::{SearchError, search_history, search_live, search_since};

#[cfg(feature = "submit")]
mod submit;
#[cfg(feature = "submit")]
pub use submit::{
    OutRef, OutputError, Overrun, Rejection, Seen, Sighting, classify, classify_message,
    classify_other, find_ref_script, live_map, out_ref_to_input, sight, to_input, to_input_output,
    to_output, to_txo_ref,
};

#[cfg(feature = "subbit")]
mod channel;
#[cfg(feature = "subbit")]
pub use channel::{ChannelError, ChannelSpec, ParsedChannel, parse_channel};
