//! The claim poller's counters, health signal and `/metrics` body.
//! See `docs/design/observability.md`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cardano_sdk::Hash;
use serde::Deserialize;
use subbit_telemetry::{Heartbeat, Line, Render};
use subbit_tx::lifecycle::Landed;

/// How many landed txs `/landed` remembers: the most recent, oldest dropped first. At a
/// batch every few seconds that is many hours, longer than any scraper's gap.
pub const LANDED_RING: usize = 20_000;

#[derive(Default)]
pub struct Metrics {
    ticks_ok: Line,
    ticks_err: Line,
    /// Last tick's duration, millis. A gauge, not a histogram.
    tick_millis: Line,
    proposed_sub: Line,
    proposed_settle: Line,
    submitted: Line,
    landed: Line,
    dead: Line,
    rebroadcast_ok: Line,
    rebroadcast_duplicate: Line,
    rebroadcast_err: Line,
    /// In-flight batches after the last tick.
    pending: Line,
    /// Channels of ours in Floe's view after the last tick.
    channels: Line,
    /// Landings (a rollback does not take one back: see `rolled_back`).
    landed_txs: Line,
    landed_bytes: Line,
    landed_steps: Line,
    landed_mem: Line,
    landed_fee: Line,
    rolled_back: Line,
    /// Floe's tip at the lifecycle's last sighting.
    tip: Line,
    /// The latest landings, for `/landed`. A rolled-back one is removed.
    recent: Mutex<VecDeque<Landed>>,
    /// Beats on every tick that ran to the end, claims or not.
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

    pub fn proposed(&self, want: &subbit_tx::step::Want) {
        match want {
            subbit_tx::step::Want::Sub { .. } => self.proposed_sub.inc(),
            subbit_tx::step::Want::Settle { .. } => self.proposed_settle.inc(),
            _ => {}
        }
    }

    pub fn submitted(&self) {
        self.submitted.inc();
    }

    pub fn landed(&self) {
        self.landed.inc();
    }

    pub fn dead(&self) {
        self.dead.inc();
    }

    pub fn rebroadcast(&self, outcome: Rebroadcast) {
        match outcome {
            Rebroadcast::Ok => self.rebroadcast_ok.inc(),
            Rebroadcast::Duplicate => self.rebroadcast_duplicate.inc(),
            Rebroadcast::Err => self.rebroadcast_err.inc(),
        }
    }

    /// A tx of ours was seen in a block.
    pub fn in_block(&self, landed: Landed) {
        let f = landed.footprint;
        self.landed_txs.inc();
        self.landed_bytes.add(f.size as u64);
        self.landed_steps.add(f.steps);
        self.landed_mem.add(f.mem);
        self.landed_fee.add(f.fee);
        let mut recent = self.recent.lock().expect("landed ring poisoned");
        if recent.len() == LANDED_RING {
            recent.pop_front();
        }
        recent.push_back(landed);
    }

    /// The block holding `id` was rolled back: it is no longer landed.
    pub fn rolled_back(&self, id: Hash<32>) {
        self.rolled_back.inc();
        self.recent
            .lock()
            .expect("landed ring poisoned")
            .retain(|l| l.id != id);
    }

    pub fn tip(&self, height: u64) {
        self.tip.set(height);
    }

    /// The remembered landings at `since_height` or above, oldest first.
    pub fn landed_since(&self, since_height: u64) -> Vec<Landed> {
        self.recent
            .lock()
            .expect("landed ring poisoned")
            .iter()
            .filter(|l| l.height >= since_height)
            .copied()
            .collect()
    }

    pub fn observe(&self, pending: usize, channels: usize) {
        self.pending.set(pending as u64);
        self.channels.set(channels as u64);
    }

    pub fn render(&self) -> String {
        let mut out = Render::new();
        out.gauge(
            "subbit_claim_build_info",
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
            "subbit_claim_ticks_total",
            "Poll ticks by result.",
            [
                (&[("result", "ok")][..], self.ticks_ok.get()),
                (&[("result", "err")][..], self.ticks_err.get()),
            ],
        );
        out.gauge(
            "subbit_claim_tick_duration_millis",
            "Duration of the last tick.",
            [(&[][..], self.tick_millis.get())],
        );
        // Absent until the first completed tick, rather than a sentinel.
        out.gauge(
            "subbit_claim_last_ok_age_seconds",
            "Seconds since the last completed tick.",
            self.last_ok.age().map(|a| (&[][..], a.as_secs())),
        );
        out.counter(
            "subbit_claim_proposed_total",
            "Claim steps proposed into a batch, by kind.",
            [
                (&[("kind", "sub")][..], self.proposed_sub.get()),
                (&[("kind", "settle")][..], self.proposed_settle.get()),
            ],
        );
        out.counter(
            "subbit_claim_batches_total",
            "Claim batches by what happened to them.",
            [
                (&[("event", "submitted")][..], self.submitted.get()),
                (&[("event", "landed")][..], self.landed.get()),
                (&[("event", "dead")][..], self.dead.get()),
            ],
        );
        out.counter(
            "subbit_claim_rebroadcasts_total",
            "Rebroadcasts of in-flight batches, by result.",
            [
                (&[("result", "ok")][..], self.rebroadcast_ok.get()),
                (
                    &[("result", "duplicate")][..],
                    self.rebroadcast_duplicate.get(),
                ),
                (&[("result", "err")][..], self.rebroadcast_err.get()),
            ],
        );
        out.gauge(
            "subbit_claim_pending_batches",
            "Submitted batches not yet landed or dead.",
            [(&[][..], self.pending.get())],
        );
        out.gauge(
            "subbit_claim_channels",
            "This provider's channels in Floe's view.",
            [(&[][..], self.channels.get())],
        );
        for (name, help, line) in [
            (
                "subbit_claim_landed_txs_total",
                "Txs of ours seen in a block (rollbacks not subtracted).",
                &self.landed_txs,
            ),
            (
                "subbit_claim_landed_bytes_total",
                "Bytes of the txs of ours seen in a block.",
                &self.landed_bytes,
            ),
            (
                "subbit_claim_landed_steps_total",
                "Execution steps declared by the txs of ours seen in a block.",
                &self.landed_steps,
            ),
            (
                "subbit_claim_landed_mem_total",
                "Execution memory declared by the txs of ours seen in a block.",
                &self.landed_mem,
            ),
            (
                "subbit_claim_landed_fee_lovelace_total",
                "Fees paid by the txs of ours seen in a block.",
                &self.landed_fee,
            ),
            (
                "subbit_claim_rolled_back_txs_total",
                "Txs of ours whose block was rolled back.",
                &self.rolled_back,
            ),
        ] {
            out.counter(name, help, [(&[][..], line.get())]);
        }
        out.gauge(
            "subbit_claim_tip_height",
            "Floe's tip at the lifecycle's last sighting (0 before the first).",
            [(&[][..], self.tip.get())],
        );
        out.finish()
    }
}

/// `GET /landed?since_height=N`: the remembered landings at height `N` or above, as JSON
/// [`Landed`] records (`{"id","height","size","steps","mem","fee"}`), oldest first. Private,
/// like `/metrics`: mount it on the telemetry listener.
pub fn landed_router(metrics: Arc<Metrics>) -> axum::Router {
    #[derive(Deserialize)]
    struct Since {
        #[serde(default)]
        since_height: u64,
    }
    axum::Router::new().route(
        "/landed",
        axum::routing::get(
            move |axum::extract::Query(since): axum::extract::Query<Since>| {
                let metrics = Arc::clone(&metrics);
                async move { axum::Json(metrics.landed_since(since.since_height)) }
            },
        ),
    )
}

#[cfg(test)]
mod tests {
    use subbit_tx::lifecycle::Footprint;

    use super::*;

    fn landed(byte: u8, height: u64) -> Landed {
        Landed {
            id: Hash::from([byte; 32]),
            height,
            footprint: Footprint {
                size: 1000,
                steps: 7,
                mem: 3,
                fee: 200,
            },
        }
    }

    #[test]
    fn landed_since_filters_and_a_rollback_retracts() {
        let m = Metrics::default();
        m.in_block(landed(1, 10));
        m.in_block(landed(2, 11));
        m.in_block(landed(3, 12));
        m.rolled_back(Hash::from([2; 32]));
        let ids: Vec<_> = m.landed_since(11).iter().map(|l| l.height).collect();
        assert_eq!(ids, vec![12]);
        assert_eq!(m.landed_since(0).len(), 2);
        let body = m.render();
        assert!(body.contains("subbit_claim_landed_txs_total 3"), "{body}");
        assert!(
            body.contains("subbit_claim_landed_bytes_total 3000"),
            "{body}"
        );
        assert!(
            body.contains("subbit_claim_rolled_back_txs_total 1"),
            "{body}"
        );
    }

    #[test]
    fn the_ring_drops_the_oldest() {
        let m = Metrics::default();
        for h in 0..(LANDED_RING as u64 + 5) {
            m.in_block(landed(0, h));
        }
        let all = m.landed_since(0);
        assert_eq!(all.len(), LANDED_RING);
        assert_eq!(all[0].height, 5);
    }

    #[test]
    fn landed_serializes_flat() {
        let json = serde_json::to_value(landed(1, 10)).unwrap();
        let keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys.len(), 6, "{json}");
        for k in ["id", "height", "size", "steps", "mem", "fee"] {
            assert!(json.get(k).is_some(), "{k} missing: {json}");
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Rebroadcast {
    Ok,
    Duplicate,
    Err,
}
