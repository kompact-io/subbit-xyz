//! The claim poller's counters, health signal and `/metrics` body.
//! See `docs/design/observability.md`.

use std::time::Duration;

use subbit_telemetry::{Heartbeat, Line, Render};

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
        out.finish()
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Rebroadcast {
    Ok,
    Duplicate,
    Err,
}
