//! Claim's Floe calls: `subbit-floe` helpers, with the subbit specifics
//! (`VALIDATOR`, `MIN_ADA_BUFFER`) supplied from `subbit-tx`. Re-exported so
//! existing `subbit_claim::floe::*` paths keep working.

use cardano_sdk::{Input, Output};
use floe_client::Backend;
use floe_dto_http::query::Utxo;
use subbit_floe::{ChannelSpec, parse_channel};
use subbit_tx::{Channel, MIN_ADA_BUFFER, VALIDATOR, Variables};

pub use floe_client::grpc::Client;
pub use subbit_floe::{ChannelError, OutputError, to_input, to_input_output, to_output};

/// Floe's gRPC address, e.g. `http://127.0.0.1:50051`. The transport is this
/// service's own choice (gRPC), not `subbit-floe`'s.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Config {
    pub endpoint: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            endpoint: "http://127.0.0.1:50051".to_string(),
        }
    }
}

impl Config {
    pub async fn connect(&self) -> floe_client::Result<Client> {
        Client::connect(&self.endpoint).await
    }
}

pub fn spec() -> ChannelSpec {
    ChannelSpec {
        validator_hash: <[u8; 28]>::from(VALIDATOR.hash),
        min_ada_buffer: MIN_ADA_BUFFER,
    }
}

/// Every live channel utxo, whatever stake credential it delegates to.
pub async fn search_all(client: &mut impl Backend) -> floe_client::Result<Vec<Utxo>> {
    subbit_floe::search_live(client, spec().validator_hash, None).await
}

pub async fn search_by_pay_hash(
    client: &mut impl Backend,
    pay_hash: [u8; 28],
    stake_hash: Option<[u8; 28]>,
) -> floe_client::Result<Vec<Utxo>> {
    subbit_floe::search_live(client, pay_hash, stake_hash).await
}

pub fn channel_from_utxo(utxo: &Utxo) -> Result<Channel, ChannelError> {
    let p = parse_channel(utxo, &spec())?;
    Ok(Channel::new(p.constants, Variables::new(p.amount, p.stage)))
}

/// The subbit validator's reference script among the live utxos at `host_pay_hash`.
pub async fn find_ref_script(
    client: &mut impl Backend,
    host_pay_hash: [u8; 28],
) -> floe_client::Result<Option<(Input, Output)>> {
    subbit_floe::find_ref_script(client, host_pay_hash, &VALIDATOR.script).await
}
