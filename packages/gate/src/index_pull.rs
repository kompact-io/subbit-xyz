//! Pull index deltas into a `Follower` view, recompute decisions that could
//! have changed, store them (`Ctx::apply_decisions`). Stop-serving rules
//! live on `Ctx`: a failed tick never beats the heartbeat.
//!
//! Recomputed per tick, by keytag (one keytag can cover several channels):
//! - every keytag in `SyncReport::changed`, including removals (an empty
//!   keytag decides `None`/`[]`);
//! - when the tip advanced, every keytag with an item younger than
//!   `finality_depth` at the previous tip: maturity changes decisions with
//!   no new data. O(provider channels).
//!
//! After any failure the change set may be lost, so the next good tick
//! recomputes every keytag, old and new.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use subbit_index_client::{Backend, Follower, SyncReport, sync};
use subbit_index_dto_http::{Channel as IndexChannel, ConstantsExt};

use crate::{
    Ctx, Keytag, db,
    index_output::{self, ProviderFilter},
};

#[derive(Debug, thiserror::Error)]
pub enum TickError {
    #[error("index sync: {0}")]
    Sync(#[from] subbit_index_client::Error),
    #[error(
        "index retains {retained} blocks of history, less than finality_depth {finality_depth}"
    )]
    RetainedTooShallow { retained: u64, finality_depth: u64 },
    #[error("applying decisions: {0}")]
    Apply(#[from] db::Error),
}

#[derive(Debug, Default)]
pub struct Tick {
    pub report: SyncReport,
    pub recomputed: BTreeSet<Keytag>,
}

pub struct Puller {
    ctx: Arc<Ctx>,
    filter: ProviderFilter,
    follower: Follower,
    max_items: Option<u32>,
    by_keytag: BTreeMap<Keytag, BTreeSet<ConstantsExt>>,
    applied_tip_height: Option<u64>,
    /// Recompute everything on the next successful tick.
    dirty: bool,
}

impl Puller {
    pub fn new(ctx: Arc<Ctx>, max_items: Option<u32>) -> Self {
        Self {
            filter: ctx.provider_filter(),
            ctx,
            follower: Follower::new(),
            max_items,
            by_keytag: BTreeMap::new(),
            applied_tip_height: None,
            dirty: false,
        }
    }

    /// One pull and apply. On `Err` the last good view and decisions
    /// stay; the heartbeat is not beaten.
    pub async fn tick(&mut self, backend: &mut impl Backend) -> Result<Tick, TickError> {
        let report = match sync(&mut self.follower, backend, self.max_items).await {
            Ok(report) => report,
            Err(e) => {
                self.dirty = true;
                return Err(e.into());
            }
        };
        if report.reset {
            tracing::warn!(
                pages = report.pages,
                "index said Gone: dropped the view and resynced from origin"
            );
        }
        let Some(tip) = self.follower.ledger_tip().copied() else {
            return Ok(Tick {
                report,
                recomputed: BTreeSet::new(),
            });
        };
        let retained = self.follower.retained_depth();
        let finality_depth = self.ctx.finality_depth();
        if retained < finality_depth {
            tracing::error!(
                retained,
                finality_depth,
                "index retains less history than finality_depth: not serving"
            );
            self.ctx.set_index_halted(true);
            self.dirty = true;
            return Err(TickError::RetainedTooShallow {
                retained,
                finality_depth,
            });
        }
        self.ctx.set_index_halted(false);

        let recomputed = self.keytags_to_recompute(&report, tip.height, finality_depth);
        let view = self.follower.view();
        let groups: Vec<(Keytag, Vec<&IndexChannel>)> = recomputed
            .iter()
            .map(|keytag| {
                let channels = self
                    .by_keytag
                    .get(keytag)
                    .into_iter()
                    .flatten()
                    .filter_map(|key| view.get(key))
                    .collect();
                (keytag.clone(), channels)
            })
            .collect();
        if let Err(e) = self.ctx.apply_decisions(tip.height, &groups) {
            self.dirty = true;
            return Err(e.into());
        }
        self.dirty = false;
        self.applied_tip_height = Some(tip.height);
        Ok(Tick { report, recomputed })
    }

    fn keytags_to_recompute(
        &mut self,
        report: &SyncReport,
        tip_height: u64,
        finality_depth: u64,
    ) -> BTreeSet<Keytag> {
        let view = self.follower.view();
        let mut keytags = BTreeSet::new();
        if self.dirty {
            keytags.extend(self.by_keytag.keys().cloned());
            self.by_keytag.clear();
            for key in view.keys().filter(|k| self.filter.matches(&k.constants)) {
                let keytag = index_output::keytag_of(&key.constants);
                keytags.insert(keytag.clone());
                self.by_keytag
                    .entry(keytag)
                    .or_default()
                    .insert(key.clone());
            }
            return keytags;
        }
        for key in &report.changed {
            if !self.filter.matches(&key.constants) {
                continue;
            }
            let keytag = index_output::keytag_of(&key.constants);
            keytags.insert(keytag.clone());
            if view.contains_key(key) {
                self.by_keytag
                    .entry(keytag)
                    .or_default()
                    .insert(key.clone());
            } else if let Some(keys) = self.by_keytag.get_mut(&keytag) {
                keys.remove(key);
                if keys.is_empty() {
                    self.by_keytag.remove(&keytag);
                }
            }
        }
        if let Some(before) = self.applied_tip_height.filter(|&b| b != tip_height) {
            for (keytag, keys) in &self.by_keytag {
                let immature =
                    keys.iter().filter_map(|key| view.get(key)).any(|channel| {
                        channel.lines.iter().flat_map(|line| &line.0).any(|item| {
                            before.saturating_sub(item.created_at.height) < finality_depth
                        })
                    });
                if immature {
                    keytags.insert(keytag.clone());
                }
            }
        }
        keytags
    }
}

/// Failures are retried at the same pace; `Ctx` stops serving on its own.
#[cfg(feature = "main")]
pub async fn run(
    ctx: Arc<Ctx>,
    mut backend: impl Backend,
    poll_interval: std::time::Duration,
    max_items: Option<u32>,
) {
    let mut puller = Puller::new(ctx, max_items);
    let mut interval = tokio::time::interval(poll_interval);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        match puller.tick(&mut backend).await {
            Ok(tick) => tracing::debug!(
                pages = tick.report.pages,
                changed = tick.report.changed.len(),
                recomputed = tick.recomputed.len(),
                "index tick"
            ),
            Err(e) => tracing::warn!(error = %e, "index tick failed"),
        }
    }
}

#[cfg(test)]
mod tests;
