//! How the `Mule` learns what happened to a tx's inputs: Floe's `sight`, whose
//! `Spent` names the spending tx.

use std::collections::{BTreeMap, BTreeSet};

use cardano_sdk::{Hash, Input};
use floe_client::{Backend, Seen};
use subbit_floe::{to_input, to_txo_ref};

/// What the backend can say about one input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputStatus {
    Live,
    /// Positive evidence: settles landed vs dead.
    SpentBy(Hash<32>),
    /// Weaker evidence than `SpentBy`.
    Unknown,
}

pub(super) async fn status<B: Backend>(
    backend: &mut B,
    inputs: &BTreeSet<Input>,
) -> Result<BTreeMap<Input, InputStatus>, floe_client::Error> {
    let sighting = floe_client::sight(backend, inputs.iter().map(to_txo_ref)).await?;
    Ok(sighting
        .utxos
        .iter()
        .map(|(txo_ref, seen)| {
            let status = match seen {
                Seen::Live { .. } => InputStatus::Live,
                Seen::Spent { by, .. } => InputStatus::SpentBy(Hash::from(*by)),
                Seen::Absent => InputStatus::Unknown,
            };
            (to_input(txo_ref), status)
        })
        .collect())
}
