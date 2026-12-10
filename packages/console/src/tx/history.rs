//! What a tx carried and how it ended, kept in the store (newest [`HISTORY_CAP`]).
//! Only txs that went final or were refused; scraps and rollbacks re-enter the queue.

use cardano_sdk::Hash;
use subbit_core::Asset;
use subbit_tx::queue::{Batch, Queue, Ref};
use subbit_tx::step::Want;

pub const HISTORY_CAP: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Outcome {
    Final,
    /// The node's reason.
    Refused {
        message: String,
    },
}

/// One step a tx carried, on a channel (`keytag`, or the raw utxo if the channel was gone).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TxStep {
    pub keytag: String,
    /// `Want::label`, or `open`.
    pub step: String,
    pub amount: Option<u64>,
    /// Unknown when the channel was gone.
    pub asset: Option<Asset>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TxRecord {
    pub id: Hash<32>,
    pub steps: Vec<TxStep>,
    pub outcome: Outcome,
    /// Wall clock at the end.
    pub at_ms: u64,
}

impl TxRecord {
    pub(crate) fn new(id: Hash<32>, steps: Vec<TxStep>, outcome: Outcome) -> Self {
        Self {
            id,
            steps,
            outcome,
            at_ms: crate::time::now().as_millis() as u64,
        }
    }
}

/// Resolved against `queue`'s channels now: once a tx is final they are forgotten.
pub(crate) fn steps_of(batch: &Batch, queue: &Queue) -> Vec<TxStep> {
    let channels = queue.channels();
    let wants = batch.wants().iter().map(|(r, want)| {
        let channel = match r {
            Ref::ById(keytag) => channels.values().find(|c| &c.keytag() == keytag),
            Ref::ByInput(input) => channels.get(input),
        };
        let keytag = match (r, channel) {
            (Ref::ById(keytag), _) => keytag.clone(),
            (_, Some(c)) => c.keytag(),
            (Ref::ByInput(input), None) => input.to_string(),
        };
        let amount = match want {
            Want::Add { amount } => Some(*amount),
            Want::Sub { iou } | Want::Settle { iou } => Some(iou.amount()),
            _ => None,
        };
        TxStep {
            keytag,
            step: want.label().to_string(),
            amount,
            asset: channel.map(|c| c.constants().asset().clone()),
        }
    });
    let opens = batch.opens().iter().map(|(keytag, open)| {
        let c = open.channel();
        TxStep {
            keytag: keytag.clone(),
            step: "open".to_string(),
            amount: Some(c.variables().amount()),
            asset: Some(c.constants().asset().clone()),
        }
    });
    wants.chain(opens).collect()
}
