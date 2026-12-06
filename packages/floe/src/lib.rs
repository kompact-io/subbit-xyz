//! Shared Floe helpers. Callers use `floe_client::Backend` and Floe's DTOs
//! directly; nothing here wraps them or picks a transport.
//!
//! - **search**: `SearchUtxos` pagination.
//! - **submit** (feature `submit`): Floe DTO -> `cardano_sdk`, rejection
//!   classification. Tracking and retry are `subbit-wallet`'s.
//! - **channel** (feature `subbit`): Floe utxo -> channel data.
//! - **network** (feature `network`): Kompact's public endpoints.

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

/// Kompact's public Floe gRPC endpoint for `network`, where there is one.
#[cfg(feature = "network")]
pub fn public_endpoint(network: cardano_sdk::Network) -> Option<&'static str> {
    match network {
        cardano_sdk::Network::Preprod => Some("https://grpc.floe.kompact.io"),
        cardano_sdk::Network::Preview | cardano_sdk::Network::Mainnet => None,
    }
}
