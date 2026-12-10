//! Subbit-side Floe helpers. Callers use `floe_client` (its `Backend`,
//! searches, `sight` and `Rejection`) and Floe's DTOs directly; nothing here
//! wraps them or picks a transport.
//!
//! - **submit** (feature `submit`): Floe DTO -> `cardano_sdk`, and reading a
//!   rejection from wording Floe never saw (a CIP-30 wallet's error).
//! - **channel** (feature `subbit`): Floe utxo -> channel data.
//! - **network** (feature `network`): Kompact's public endpoints.

#[cfg(feature = "submit")]
mod submit;
#[cfg(feature = "submit")]
pub use submit::{
    OutputError, classify_message, find_ref_script, live_map, not_yet_valid_wait, to_input,
    to_input_output, to_output, to_txo_ref,
};

#[cfg(feature = "subbit")]
mod channel;
#[cfg(feature = "subbit")]
pub use channel::{ChannelError, ChannelSpec, ParsedChannel, parse_channel};

/// Kompact's public Floe gRPC endpoint for `network`, where there is one.
#[cfg(feature = "network")]
pub fn public_endpoint(network: cardano_sdk::PublicNetwork) -> Option<&'static str> {
    match network {
        cardano_sdk::PublicNetwork::Preprod => Some("https://grpc.floe.kompact.io"),
        cardano_sdk::PublicNetwork::Preview | cardano_sdk::PublicNetwork::Mainnet => None,
    }
}
