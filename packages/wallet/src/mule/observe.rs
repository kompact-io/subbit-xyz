//! How the `Mule` learns what happened to a tx's inputs: Floe's exact-key
//! `ReadUtxos`, whose `spent_by` names the spending tx.

use std::collections::{BTreeMap, BTreeSet};

use cardano_sdk::{Hash, Input};
use floe_client::Backend;
use floe_dto_http::query::ReadUtxosRequest;

/// What the backend can say about one input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputStatus {
    /// Present and unspent.
    Live,
    /// Spent, and by which tx. Positive evidence: this settles landed vs dead.
    SpentBy(Hash<32>),
    /// Not in the backend's view at all. Weaker evidence than `SpentBy`.
    Unknown,
}

/// `ReadUtxos` is never paginated; keep each request modest.
const CHUNK: usize = 200;

/// Status of every input asked about. Give the backend its own connection:
/// the wallet's is busy being `&mut`.
pub(super) async fn status<B: Backend>(
    backend: &mut B,
    inputs: &BTreeSet<Input>,
) -> Result<BTreeMap<Input, InputStatus>, floe_client::Error> {
    let all: Vec<&Input> = inputs.iter().collect();
    let mut out: BTreeMap<Input, InputStatus> = inputs
        .iter()
        .map(|i| (i.clone(), InputStatus::Unknown))
        .collect();
    for chunk in all.chunks(CHUNK) {
        let resp = backend
            .read_utxos(ReadUtxosRequest {
                keys: chunk.iter().map(|i| subbit_floe::to_txo_ref(i)).collect(),
            })
            .await?;
        for u in &resp.items {
            let status = match u.spent_by {
                Some(by) => InputStatus::SpentBy(Hash::<32>::from(by)),
                None => InputStatus::Live,
            };
            out.insert(subbit_floe::to_input(&u.txo_ref), status);
        }
    }
    Ok(out)
}
