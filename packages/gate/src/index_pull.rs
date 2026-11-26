//! The gate's side of the index: pull `SearchChannels` deltas into an
//! in-memory view (`subbit_index_client::Follower`), recompute the
//! decisions that could have changed, and store them (`Ctx::apply_decisions`).
//!
//! `Puller::tick` is one pull-and-apply; [`run`] (feature `main`) just
//! calls it every `poll_interval`. The stop-serving rules live on `Ctx`
//! (`Ctx::ready`/`Ctx::serving`, fed by the heartbeat `apply_decisions`
//! beats and by `Ctx::set_index_halted`): a failed tick never beats, so
//! staleness takes over.
//!
//! # What gets recomputed
//!
//! Decisions are per `Keytag`, and one keytag can cover several index
//! channels (`index_output::choose_backings`), so the unit is a keytag
//! and the input is every view channel with that keytag
//! (`Puller::by_keytag`, kept incrementally, provider-matching channels
//! only). Per tick:
//!
//! - the keytag of every `ConstantsExt` in `SyncReport::changed`
//!   (including ones removed by truncation: their keytag may now have no
//!   channels, which decides `None`/`[]`);
//! - when the ledger tip advanced, the keytag of every channel with an
//!   item still younger than `finality_depth` at the previously applied
//!   tip (so it may have crossed, or not yet): maturity
//!   is local, so those can change decision without any new data. This
//!   scans `by_keytag` (this provider's channels only, items per line
//!   already trimmed by the index) once per tick, O(provider channels).
//!
//! After any failure (sync error, retained-depth halt, db error) the
//! change set may have been lost, so the next successful tick recomputes
//! every keytag it knows of (old and new).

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

/// What a successful tick did.
#[derive(Debug, Default)]
pub struct Tick {
    pub report: SyncReport,
    /// The keytags whose decisions were recomputed and written.
    pub recomputed: BTreeSet<Keytag>,
}

pub struct Puller {
    ctx: Arc<Ctx>,
    filter: ProviderFilter,
    follower: Follower,
    max_items: Option<u32>,
    /// This provider's channels in `follower.view()`, by keytag.
    by_keytag: BTreeMap<Keytag, BTreeSet<ConstantsExt>>,
    /// Tip height at the last fully applied tick.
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
        // An item can change the decision only by crossing `finality_depth`
        // between the last applied tip and this one, so "still young at
        // the last applied tip" covers both crossing and not-yet.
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

/// Pull forever, one tick per `poll_interval`. Failures are logged and
/// retried at the same pace; `Ctx` stops serving on its own when they
/// persist (staleness) or when the index retains too little.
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
