//! What Floe shows about some utxos: whether each exists, at which block height it was
//! created, whether it is spent and by which tx, and Floe's ledger tip. One exact-key
//! `ReadUtxos` (chunked) answers all of it, so a tx's fate (landed, how deep, or dead because
//! another tx spent one of its inputs) is read from the chain in one go.

use std::collections::{BTreeMap, BTreeSet};

use cardano_sdk::{Hash, Input};
use floe_client::Backend;
use floe_dto_http::query::ReadUtxosRequest;

use super::convert::{to_input, to_txo_ref};

/// One utxo, as Floe shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// Created in the block at `height`, unspent.
    Live { height: u64 },
    /// Created at `height`, spent by `by`. Positive evidence: settles landed vs dead.
    Spent { height: u64, by: Hash<32> },
    /// Not in Floe's view: not created (yet), or rolled back. Weaker evidence than `Spent`.
    Absent,
}

impl Seen {
    /// The creation height of a utxo that exists.
    pub fn height(&self) -> Option<u64> {
        match self {
            Seen::Live { height } | Seen::Spent { height, .. } => Some(*height),
            Seen::Absent => None,
        }
    }
}

/// What one look at the chain showed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sighting {
    /// Floe's ledger tip height (the lowest any chunk reported, so a depth is never
    /// overstated).
    pub tip: u64,
    /// Every utxo asked about; one Floe does not have is `Absent`.
    pub utxos: BTreeMap<Input, Seen>,
}

/// `ReadUtxos` is never paginated; keep each request modest.
const CHUNK: usize = 200;

/// Reads every utxo in `utxos`. Give the backend its own connection when the wallet holds one.
pub async fn sight<B: Backend>(
    backend: &mut B,
    utxos: &BTreeSet<Input>,
) -> Result<Sighting, floe_client::Error> {
    let mut sighting = Sighting {
        tip: u64::MAX,
        utxos: utxos.iter().map(|i| (i.clone(), Seen::Absent)).collect(),
    };
    let all: Vec<&Input> = utxos.iter().collect();
    for chunk in all.chunks(CHUNK) {
        let resp = backend
            .read_utxos(ReadUtxosRequest {
                keys: chunk.iter().map(|i| to_txo_ref(i)).collect(),
            })
            .await?;
        sighting.tip = sighting.tip.min(resp.ledger_tip.height);
        for u in &resp.items {
            let height = u.block_ref.height;
            let seen = match u.spent_by {
                Some(by) => Seen::Spent {
                    height,
                    by: Hash::<32>::from(by),
                },
                None => Seen::Live { height },
            };
            sighting.utxos.insert(to_input(&u.txo_ref), seen);
        }
    }
    if sighting.tip == u64::MAX {
        // Nothing asked, so no tip learned yet: an empty read still reports it.
        let resp = backend
            .read_utxos(ReadUtxosRequest { keys: Vec::new() })
            .await?;
        sighting.tip = resp.ledger_tip.height;
    }
    Ok(sighting)
}
