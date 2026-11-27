//! Gate's counters and their `/metrics` rendering. See
//! `docs/design/observability.md` for the overhead budget: anything
//! `Ctx`'s request path touches here is one relaxed atomic add.

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use subbit_l2_dto::Error;
use subbit_telemetry::{Heartbeat, Line, Render};

use crate::{Db, ctx::Outcome, db::ChannelCounts};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Spend = 0,
    Refund = 1,
}

impl Verb {
    const ALL: [Verb; 2] = [Verb::Spend, Verb::Refund];

    fn label(self) -> &'static str {
        match self {
            Verb::Spend => "spend",
            Verb::Refund => "refund",
        }
    }
}

/// One slot per way a request can end. `outcome` is the coarse class,
/// `reason` the specific one; both are labels on `requests_total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kind(usize);

impl Kind {
    const LABELS: [(&'static str, &'static str); 14] = [
        ("ok", "ok"),
        ("challenge", "no_dialect"),
        ("decode", "decode"),
        ("failed", "other"),
        ("rejected", "no_channel"),
        ("rejected", "inactive"),
        ("rejected", "old_auth"),
        ("rejected", "invalid_auth"),
        ("rejected", "no_iou"),
        ("rejected", "old_iou"),
        ("rejected", "invalid_iou"),
        ("rejected", "insufficient_funds"),
        ("rejected", "rate_limited"),
        ("rejected", "mutual_not_supported"),
    ];
    const COUNT: usize = Self::LABELS.len();

    pub(crate) fn of(outcome: &Outcome) -> Self {
        Kind(match outcome {
            Outcome::Ok(_) => 0,
            Outcome::Challenge(_) => 1,
            Outcome::Decode(_) => 2,
            Outcome::Failed(_) => 3,
            Outcome::Rejected(err, _) => match err {
                Error::Other => 3,
                Error::NoChannel => 4,
                Error::Inactive => 5,
                Error::OldAuth => 6,
                Error::InvalidAuth => 7,
                Error::NoIou => 8,
                Error::OldIou => 9,
                Error::InvalidIou => 10,
                Error::InsufficientFunds => 11,
                Error::RateLimited => 12,
                Error::MutualNotSupported => 13,
            },
        })
    }

    pub fn outcome(self) -> &'static str {
        Self::LABELS[self.0].0
    }

    pub fn reason(self) -> &'static str {
        Self::LABELS[self.0].1
    }
}

#[cfg(all(test, feature = "vanilla"))]
mod tests {
    use std::sync::Arc;

    use http::HeaderMap;

    use super::*;
    use crate::{Config, Ctx, catalog::Catalog, crypto::mac, dialect::vanilla::Vanilla};

    fn ctx() -> (tempfile::NamedTempFile, Ctx) {
        let file = tempfile::NamedTempFile::new().unwrap();
        let config = Config::default();
        let db = Arc::new(
            Db::open(crate::db::Config {
                db_path: file.path().to_string_lossy().to_string(),
                ..Default::default()
            })
            .unwrap(),
        );
        let catalog = Catalog::new(config.terms.catalog.clone()).unwrap();
        let ctx = Ctx::new(
            db,
            Arc::new(mac::Mac::new(mac::Key::default())),
            Arc::new(catalog),
            Arc::new(config.terms),
            Arc::new(crate::mutual::Unsupported),
            vec![Arc::new(Vanilla)],
            None,
            10,
        );
        (file, ctx)
    }

    #[test]
    fn ready_only_after_an_index_batch_applied() {
        let (_file, ctx) = ctx();
        let max = Duration::from_secs(60);
        assert!(ctx.ready(max).is_err());
        ctx.apply_decisions(0, &[]).unwrap();
        assert!(ctx.ready(max).is_ok());
        assert_eq!(ctx.metrics().index_batches.get(), 1);
    }

    #[test]
    fn requests_are_counted_by_outcome_and_rendered() {
        let (_file, ctx) = ctx();
        // No `subbit` header: no dialect recognises it, a challenge.
        ctx.handle_spend(&HeaderMap::new(), "/x");
        ctx.handle_spend(&HeaderMap::new(), "/x");
        ctx.handle_refund(&HeaderMap::new(), "/x");

        let body = ctx.render_metrics(Duration::from_secs(30));
        assert!(body.contains(
            "subbit_gate_requests_total{verb=\"spend\",outcome=\"challenge\",reason=\"no_dialect\"} 2\n"
        ));
        assert!(body.contains(
            "subbit_gate_requests_total{verb=\"refund\",outcome=\"challenge\",reason=\"no_dialect\"} 1\n"
        ));
        assert!(body.contains(
            "subbit_gate_requests_total{verb=\"spend\",outcome=\"ok\",reason=\"ok\"} 0\n"
        ));
        assert!(body.contains("subbit_gate_dialect_requests_total{dialect=\"vanilla\"} 0\n"));
        assert!(body.contains("subbit_gate_channels{active=\"true\",backed=\"true\"} 0\n"));
        assert!(body.contains("subbit_gate_flushes_total{durability=\"none\",result=\"ok\"} 0\n"));
    }
}

/// More configured dialects than this are counted under the last slot.
pub const MAX_DIALECTS: usize = 4;

pub struct Metrics {
    requests: [[Line; Kind::COUNT]; 2],
    dialect: [Line; MAX_DIALECTS],
    ious: Line,
    iou_funds: Line,
    spent: Line,
    refunded: Line,
    index_batches: Line,
    /// Beats on every applied index batch; readiness reads it.
    pub index_applied: Heartbeat,
    /// The last channel scan, reused until `scan_interval` passes.
    scan: Mutex<Option<(Instant, ChannelCounts)>>,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            requests: Default::default(),
            dialect: Default::default(),
            ious: Line::new(),
            iou_funds: Line::new(),
            spent: Line::new(),
            refunded: Line::new(),
            index_batches: Line::new(),
            index_applied: Heartbeat::new(),
            scan: Mutex::new(None),
        }
    }
}

impl Metrics {
    #[inline]
    pub fn request(&self, verb: Verb, kind: Kind) {
        self.requests[verb as usize][kind.0].inc();
    }

    #[inline]
    pub fn dialect(&self, index: usize) {
        self.dialect[index.min(MAX_DIALECTS - 1)].inc();
    }

    #[inline]
    pub fn iou(&self, delta: u64) {
        self.ious.inc();
        self.iou_funds.add(delta);
    }

    #[inline]
    pub fn spent(&self, cost: u64) {
        self.spent.add(cost);
    }

    #[inline]
    pub fn refunded(&self, amount: u64) {
        self.refunded.add(amount);
    }

    /// Test-only: `(ious, iou_funds, spent, refunded)`.
    #[cfg(test)]
    pub(crate) fn funds_for_test(&self) -> (u64, u64, u64, u64) {
        (
            self.ious.get(),
            self.iou_funds.get(),
            self.spent.get(),
            self.refunded.get(),
        )
    }

    pub fn index_applied(&self) {
        self.index_batches.inc();
        self.index_applied.beat();
    }

    /// The channel scan is the one expensive gauge: a full table read.
    /// At most one per `interval`; a scrape inside it reuses the last.
    /// Runs on the scraping thread, so callers run it off the runtime.
    fn channel_counts(&self, db: &Db, interval: Duration) -> Option<ChannelCounts> {
        let mut scan = self.scan.lock().unwrap();
        if let Some((at, counts)) = scan.as_ref()
            && at.elapsed() < interval
        {
            return Some(*counts);
        }
        match db.scan_channels() {
            Ok(counts) => {
                *scan = Some((Instant::now(), counts));
                Some(counts)
            }
            Err(e) => {
                tracing::warn!(error = %e, "channel scan failed");
                scan.as_ref().map(|(_, counts)| *counts)
            }
        }
    }

    pub fn render(&self, db: &Db, dialects: &[&str], scan_interval: Duration) -> String {
        let mut out = Render::new();
        out.gauge(
            "subbit_gate_build_info",
            "Build identity.",
            [(
                &[
                    ("version", env!("CARGO_PKG_VERSION")),
                    ("git_hash", option_env!("GIT_HASH").unwrap_or("unknown")),
                ][..],
                1,
            )],
        );

        let mut requests = Vec::with_capacity(Verb::ALL.len() * Kind::COUNT);
        for verb in Verb::ALL {
            for (i, (outcome, reason)) in Kind::LABELS.iter().enumerate() {
                requests.push((
                    [
                        ("verb", verb.label()),
                        ("outcome", *outcome),
                        ("reason", *reason),
                    ],
                    self.requests[verb as usize][i].get(),
                ));
            }
        }
        out.counter(
            "subbit_gate_requests_total",
            "Spend/refund requests by how they ended.",
            requests.iter().map(|(l, v)| (&l[..], *v)),
        );

        let dialects: Vec<_> = dialects
            .iter()
            .take(MAX_DIALECTS)
            .enumerate()
            .map(|(i, name)| ([("dialect", *name)], self.dialect[i].get()))
            .collect();
        out.counter(
            "subbit_gate_dialect_requests_total",
            "Requests a dialect recognised, by dialect.",
            dialects.iter().map(|(l, v)| (&l[..], *v)),
        );

        out.counter(
            "subbit_gate_ious_total",
            "IOUs accepted.",
            [(&[][..], self.ious.get())],
        );
        out.counter(
            "subbit_gate_iou_funds_total",
            "Sum of committed increases over accepted IOUs.",
            [(&[][..], self.iou_funds.get())],
        );
        out.counter(
            "subbit_gate_spent_funds_total",
            "Sum of costs charged by successful spends.",
            [(&[][..], self.spent.get())],
        );
        out.counter(
            "subbit_gate_refunded_funds_total",
            "Sum of amounts credited by successful refunds.",
            [(&[][..], self.refunded.get())],
        );
        out.counter(
            "subbit_gate_index_batches_total",
            "Lineage reports applied.",
            [(&[][..], self.index_batches.get())],
        );
        // Absent until the first report is applied, rather than a sentinel.
        out.gauge(
            "subbit_gate_index_age_seconds",
            "Seconds since the last lineage report was applied.",
            self.index_applied.age().map(|a| (&[][..], a.as_secs())),
        );

        let stats = db.stats();
        let flushes = [
            (
                [("durability", "none"), ("result", "ok")],
                stats.flushes_none_ok.get(),
            ),
            (
                [("durability", "none"), ("result", "err")],
                stats.flushes_none_err.get(),
            ),
            (
                [("durability", "immediate"), ("result", "ok")],
                stats.flushes_immediate_ok.get(),
            ),
            (
                [("durability", "immediate"), ("result", "err")],
                stats.flushes_immediate_err.get(),
            ),
        ];
        out.counter(
            "subbit_gate_flushes_total",
            "Buffer drains into redb, by durability and result.",
            flushes.iter().map(|(l, v)| (&l[..], *v)),
        );
        out.gauge(
            "subbit_gate_exposure_at_risk",
            "Exposure accumulated since the last checkpoint.",
            [(&[][..], db.exposure_at_risk())],
        );
        out.gauge(
            "subbit_gate_buffer_pending",
            "Pending amount in the write buffer.",
            [(&[][..], db.buffer_pending())],
        );
        out.gauge(
            "subbit_gate_buffer_entries",
            "Channels in the live buffer generation.",
            [(&[][..], db.buffer_entries() as u64)],
        );
        out.gauge(
            "subbit_gate_buffer_draining",
            "1 while a generation is mid-commit.",
            [(&[][..], db.buffer_draining() as u64)],
        );

        if let Some(counts) = self.channel_counts(db, scan_interval) {
            let channels = [
                (
                    [("active", "true"), ("backed", "true")],
                    counts.active_backed,
                ),
                (
                    [("active", "true"), ("backed", "false")],
                    counts.active_unbacked,
                ),
                (
                    [("active", "false"), ("backed", "true")],
                    counts.inactive_backed,
                ),
                (
                    [("active", "false"), ("backed", "false")],
                    counts.inactive_unbacked,
                ),
            ];
            out.gauge(
                "subbit_gate_channels",
                "Channels known to this gate, by state.",
                channels.iter().map(|(l, v)| (&l[..], *v)),
            );
            out.gauge(
                "subbit_gate_channels_settleable",
                "Channels with at least one safe-to-settle output.",
                [(&[][..], counts.settleable)],
            );
            out.gauge(
                "subbit_gate_channels_committed_funds",
                "Sum of latest committed IOU amounts.",
                [(&[][..], counts.committed)],
            );
            out.gauge(
                "subbit_gate_channels_spent_funds",
                "Sum of spent amounts.",
                [(&[][..], counts.spent)],
            );
        }

        out.finish()
    }
}
