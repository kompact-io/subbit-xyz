//! The index's counters, health signal and `/metrics` body.
//! See `docs/design/observability.md`.

use std::time::Duration;

use subbit_telemetry::{Heartbeat, Line, Render};

use crate::state::{IndexState, PruneStats};

/// Why a tick rebuilt everything instead of applying a delta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebuildReason {
    /// No state yet (startup), or the checkpoint is the origin.
    Initial,
    /// Floe said the checkpoint was rolled back (409).
    RolledBack,
    /// Floe said the checkpoint is too old or unknown (410).
    TooOld,
    /// The delta contradicted the cache.
    Inconsistent,
}

impl RebuildReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Initial => "initial",
            Self::RolledBack => "rolled_back",
            Self::TooOld => "too_old",
            Self::Inconsistent => "inconsistent",
        }
    }
}

/// How a `SearchChannels` request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchOutcome {
    Ok,
    Gone,
    NotReady,
    BadRequest,
}

#[derive(Default)]
pub struct Metrics {
    ticks_ok: Line,
    ticks_err: Line,
    /// Last tick's duration, millis. A gauge, not a histogram.
    tick_millis: Line,
    rebuild_initial: Line,
    rebuild_rolled_back: Line,
    rebuild_too_old: Line,
    rebuild_inconsistent: Line,
    delta_ticks: Line,
    /// Rows in the last delta fetch.
    delta_size: Line,
    delta_rows_total: Line,
    read_tx: Line,
    partitions: Line,
    known_points: Line,
    items: Line,
    spends: Line,
    pruned_items: Line,
    tip_height: Line,
    search_ok: Line,
    search_gone: Line,
    search_not_ready: Line,
    search_bad_request: Line,
    /// Channels in the last / all served pages (sum / count = mean).
    page_items_last: Line,
    page_items_total: Line,
    /// Beats on every successful tick.
    pub last_ok: Heartbeat,
}

impl Metrics {
    pub fn tick_ok(&self, took: Duration) {
        self.ticks_ok.inc();
        self.tick_millis.set(took.as_millis() as u64);
        self.last_ok.beat();
    }

    pub fn tick_err(&self, took: Duration) {
        self.ticks_err.inc();
        self.tick_millis.set(took.as_millis() as u64);
    }

    pub fn rebuilt(&self, reason: RebuildReason) {
        match reason {
            RebuildReason::Initial => self.rebuild_initial.inc(),
            RebuildReason::RolledBack => self.rebuild_rolled_back.inc(),
            RebuildReason::TooOld => self.rebuild_too_old.inc(),
            RebuildReason::Inconsistent => self.rebuild_inconsistent.inc(),
        }
    }

    /// A delta fetch of `rows` utxos was applied.
    pub fn delta(&self, rows: usize) {
        self.delta_ticks.inc();
        self.delta_size.set(rows as u64);
        self.delta_rows_total.add(rows as u64);
    }

    pub fn read_txs(&self, n: usize) {
        self.read_tx.add(n as u64);
    }

    /// Gauges for the state after an applied tick or prune.
    pub fn state(&self, state: &IndexState) {
        self.partitions.set(state.partition_count() as u64);
        self.known_points.set(state.known_point_count() as u64);
        self.items.set(state.item_count() as u64);
        self.spends.set(state.spend_count() as u64);
        self.tip_height
            .set(state.ledger_tip().map_or(0, |t| t.height));
    }

    /// A storage prune was applied.
    pub fn pruned(&self, stats: &PruneStats) {
        self.pruned_items.add(stats.items as u64);
    }

    pub fn search(&self, outcome: SearchOutcome) {
        match outcome {
            SearchOutcome::Ok => self.search_ok.inc(),
            SearchOutcome::Gone => self.search_gone.inc(),
            SearchOutcome::NotReady => self.search_not_ready.inc(),
            SearchOutcome::BadRequest => self.search_bad_request.inc(),
        }
    }

    pub fn page(&self, items: usize) {
        self.page_items_last.set(items as u64);
        self.page_items_total.add(items as u64);
    }

    pub fn render(&self) -> String {
        let mut out = Render::new();
        out.gauge(
            "subbit_index_build_info",
            "Build identity.",
            [(
                &[
                    ("version", env!("CARGO_PKG_VERSION")),
                    ("git_hash", option_env!("GIT_HASH").unwrap_or("unknown")),
                ][..],
                1,
            )],
        );
        out.counter(
            "subbit_index_ticks_total",
            "Poll ticks by result.",
            [
                (&[("result", "ok")][..], self.ticks_ok.get()),
                (&[("result", "err")][..], self.ticks_err.get()),
            ],
        );
        out.gauge(
            "subbit_index_tick_duration_millis",
            "Duration of the last tick.",
            [(&[][..], self.tick_millis.get())],
        );
        // Absent until the first successful tick, rather than a sentinel.
        out.gauge(
            "subbit_index_last_ok_age_seconds",
            "Seconds since the last successful tick.",
            self.last_ok.age().map(|a| (&[][..], a.as_secs())),
        );
        out.counter(
            "subbit_index_rebuilds_total",
            "Full rebuilds from Floe, by reason.",
            [
                (&[("reason", "initial")][..], self.rebuild_initial.get()),
                (
                    &[("reason", "rolled_back")][..],
                    self.rebuild_rolled_back.get(),
                ),
                (&[("reason", "too_old")][..], self.rebuild_too_old.get()),
                (
                    &[("reason", "inconsistent")][..],
                    self.rebuild_inconsistent.get(),
                ),
            ],
        );
        out.counter(
            "subbit_index_delta_ticks_total",
            "Ticks applied as a delta.",
            [(&[][..], self.delta_ticks.get())],
        );
        out.gauge(
            "subbit_index_delta_size",
            "Utxo rows in the last delta fetch.",
            [(&[][..], self.delta_size.get())],
        );
        out.counter(
            "subbit_index_delta_rows_total",
            "Utxo rows fetched in deltas.",
            [(&[][..], self.delta_rows_total.get())],
        );
        out.counter(
            "subbit_index_read_tx_total",
            "ReadTx calls to Floe (spending-tx blocks).",
            [(&[][..], self.read_tx.get())],
        );
        out.gauge(
            "subbit_index_partitions",
            "Cached (constants, delegation) partitions.",
            [(&[][..], self.partitions.get())],
        );
        out.gauge(
            "subbit_index_known_points",
            "Blocks holding a channel item or end-marker.",
            [(&[][..], self.known_points.get())],
        );
        out.gauge(
            "subbit_index_items",
            "Cached channel items, spent or not.",
            [(&[][..], self.items.get())],
        );
        out.gauge(
            "subbit_index_spends",
            "Cached spending-tx blocks (for end-markers).",
            [(&[][..], self.spends.get())],
        );
        out.counter(
            "subbit_index_pruned_items_total",
            "Items dropped by storage pruning (spent before Floe's cutoff).",
            [(&[][..], self.pruned_items.get())],
        );
        out.gauge(
            "subbit_index_tip_height",
            "Ledger tip height of the last applied tick.",
            [(&[][..], self.tip_height.get())],
        );
        out.counter(
            "subbit_index_search_requests_total",
            "SearchChannels requests by outcome.",
            [
                (&[("outcome", "ok")][..], self.search_ok.get()),
                (&[("outcome", "gone")][..], self.search_gone.get()),
                (&[("outcome", "not_ready")][..], self.search_not_ready.get()),
                (
                    &[("outcome", "bad_request")][..],
                    self.search_bad_request.get(),
                ),
            ],
        );
        out.gauge(
            "subbit_index_page_items",
            "Channels in the last served page.",
            [(&[][..], self.page_items_last.get())],
        );
        out.counter(
            "subbit_index_page_items_total",
            "Channels served across all pages.",
            [(&[][..], self.page_items_total.get())],
        );
        out.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_reports_rebuilds_and_searches() {
        let m = Metrics::default();
        m.rebuilt(RebuildReason::RolledBack);
        m.search(SearchOutcome::Gone);
        m.page(3);
        m.delta(7);
        let body = m.render();
        assert!(body.contains("subbit_index_rebuilds_total{reason=\"rolled_back\"} 1\n"));
        assert!(body.contains("subbit_index_search_requests_total{outcome=\"gone\"} 1\n"));
        assert!(body.contains("subbit_index_page_items 3\n"));
        assert!(body.contains("subbit_index_delta_size 7\n"));
    }
}
