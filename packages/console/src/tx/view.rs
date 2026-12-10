//! The Tx tab's view: queue, in flight, history. See docs/design/console.md.

use cardano_sdk::Hash;
use subbit_tx::lifecycle::{TxStage, TxState};
use subbit_tx::queue::Queue;

use super::history::{Outcome, TxRecord, TxStep, steps_of};
use crate::{ActionRow, Assets, Display, OpenRow};

/// What is staged.
#[derive(Debug, Clone, serde::Serialize)]
pub struct QueueSection {
    pub open_rows: Vec<OpenRow>,
    /// Add, Close, Elapse, End, Sub, Settle.
    pub actions: Vec<ActionRow>,
    pub ready: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TxStepRow {
    pub keytag: String,
    pub step: String,
    pub amount_text: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TxRow {
    pub id: String,
    /// `next_in_line`, `mempool`, `block`, `orphan`, `final` or `refused`.
    pub stage: &'static str,
    pub state_text: String,
    /// "final after N more blocks"; never a ratio.
    pub progress_text: Option<String>,
    pub steps: Vec<TxStepRow>,
    /// Absent while next in line or refused: not on chain.
    pub tx_url: Option<String>,
    /// History only. Raw, alongside its text.
    pub at_ms: Option<u64>,
    pub at_text: Option<String>,
    /// Why the node refused it.
    pub message: Option<String>,
}

/// One channel's txs, for its page.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ChannelTxs {
    /// A step for it is staged.
    pub queued: bool,
    /// In flight, then history.
    pub txs: Vec<TxRow>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TxView {
    pub queue: QueueSection,
    pub in_flight: Vec<TxRow>,
    pub history: Vec<TxRow>,
}

/// Display context for rows.
pub(crate) struct Rows<'a> {
    pub assets: &'a Assets,
    pub display: &'a Display,
    pub network: &'a str,
    pub finality_depth: u64,
    /// Lifecycle's tip or the lineage view's, whichever is higher.
    pub tip: u64,
    pub tz_offset_min: i32,
}

/// "final after 1 more block": `depth` blocks on top so far, at least one more while not final.
pub(crate) fn final_after(depth: u64, finality_depth: u64) -> String {
    let n = finality_depth.saturating_sub(depth).max(1);
    format!(
        "final after {n} more block{}",
        if n == 1 { "" } else { "s" }
    )
}

impl Rows<'_> {
    pub fn view<'h>(
        &self,
        section: QueueSection,
        queue: &Queue,
        held: &[TxState],
        history: impl Iterator<Item = &'h TxRecord>,
    ) -> TxView {
        TxView {
            queue: section,
            in_flight: held
                .iter()
                .map(|t| self.in_flight(t, &steps_of(&t.batch, queue)))
                .collect(),
            history: history.map(|r| self.record(r)).collect(),
        }
    }

    fn steps(&self, steps: &[TxStep]) -> Vec<TxStepRow> {
        steps
            .iter()
            .map(|s| TxStepRow {
                keytag: s.keytag.clone(),
                step: s.step.clone(),
                amount_text: s.amount.map(|n| match &s.asset {
                    Some(asset) => crate::fmt::amount(&self.assets.class(asset), n),
                    None => n.to_string(),
                }),
            })
            .collect()
    }

    fn url(&self, id: &Hash<32>) -> Option<String> {
        self.display.explorer.tx_url(self.network, &id.to_string())
    }

    pub fn in_flight(&self, tx: &TxState, steps: &[TxStep]) -> TxRow {
        let (stage, state_text, progress_text, on_chain) = match tx.stage {
            TxStage::NextInLine { signed: false } => {
                ("next_in_line", "Built, waiting to be signed", None, false)
            }
            TxStage::NextInLine { signed: true } => {
                ("next_in_line", "Signed, sending", None, false)
            }
            TxStage::Mempool => (
                "mempool",
                "In the mempool",
                Some("waiting for a block".to_string()),
                true,
            ),
            TxStage::Block { height } => {
                let depth = self.tip.saturating_sub(height);
                (
                    "block",
                    "In a block",
                    Some(final_after(depth, self.finality_depth)),
                    true,
                )
            }
            TxStage::Orphan => ("orphan", "Dropped by the node, watching", None, true),
        };
        TxRow {
            id: tx.id.to_string(),
            stage,
            state_text: state_text.to_string(),
            progress_text,
            steps: self.steps(steps),
            tx_url: on_chain.then(|| self.url(&tx.id)).flatten(),
            at_ms: None,
            at_text: None,
            message: None,
        }
    }

    pub fn record(&self, r: &TxRecord) -> TxRow {
        let (stage, state_text, message) = match &r.outcome {
            Outcome::Final => ("final", "Final", None),
            Outcome::Refused { message } => ("refused", "Refused", Some(message.clone())),
        };
        TxRow {
            id: r.id.to_string(),
            stage,
            state_text: state_text.to_string(),
            progress_text: None,
            steps: self.steps(&r.steps),
            tx_url: matches!(r.outcome, Outcome::Final)
                .then(|| self.url(&r.id))
                .flatten(),
            at_ms: Some(r.at_ms),
            at_text: Some(crate::fmt::datetime(r.at_ms, self.tz_offset_min)),
            message,
        }
    }
}
