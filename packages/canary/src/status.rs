//! Read-only census of the validator address: which channels are this run's, by stage. A
//! channel is this run's when its consumer is one of the run's consumer keys and its
//! provider is the provider whose terms the run follows.

use std::collections::BTreeSet;

use anyhow::Context;
use subbit_core::Hash28;
use subbit_l1_dto::Stage;

use crate::chain::Chain;
use crate::identity;

/// Every utxo at the validator address, and which of them are this run's.
pub struct Census {
    pub total: usize,
    pub ours: Vec<subbit_tx::Channel>,
}

impl Census {
    /// Refreshes `chain` and counts the channels of consumers `0..scan_consumers` of
    /// `l2_seed` with `provider`.
    pub async fn take(
        chain: &mut Chain,
        l2_seed: &[u8; 32],
        scan_consumers: usize,
        provider: Hash28,
    ) -> anyhow::Result<Self> {
        let consumers: BTreeSet<Hash28> = (0..scan_consumers)
            .map(|i| identity::hash28_from_seed(&identity::consumer_seed(l2_seed, i)))
            .collect();
        chain
            .refresh()
            .await
            .context("refreshing tracked channels")?;
        let channels = chain.channels();
        let ours = channels
            .values()
            .filter(|c| {
                consumers.contains(c.constants().consumer())
                    && *c.constants().provider() == provider
            })
            .cloned()
            .collect();
        Ok(Self {
            total: channels.len(),
            ours,
        })
    }

    pub fn print(&self) {
        let (mut opened, mut closed, mut settled) = (0, 0, 0);
        for channel in &self.ours {
            match channel.variables().stage() {
                Stage::Opened { .. } => opened += 1,
                Stage::Closed { .. } => closed += 1,
                Stage::Settled => settled += 1,
            }
        }
        println!(
            "canary status: {} utxo(s) at the validator address, belong {} (opened {opened}, \
             closed {closed}, settled {settled}), unrecognized {}",
            self.total,
            self.ours.len(),
            self.total - self.ours.len()
        );
    }
}
