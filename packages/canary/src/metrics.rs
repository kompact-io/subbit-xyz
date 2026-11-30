//! Canary's own counters and its private `/metrics` body. The orchestrator sets them from its
//! monotonic run totals once per round, and on every flush. See `docs/design/observability.md`.

use std::time::Duration;

use subbit_telemetry::{Line, Render};

use crate::consumer::{Dialect, Reject};
use crate::orchestrator::Totals;
use crate::reconcile::{STEP_KINDS, StepCounts};

/// How a round's flush ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlushOutcome {
    Ok,
    Failed,
    Timeout,
}

impl FlushOutcome {
    pub const ALL: [Self; 3] = [Self::Ok, Self::Failed, Self::Timeout];

    pub fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
        }
    }
}

#[derive(Default)]
pub struct Metrics {
    /// Rounds run so far.
    rounds: Line,
    /// Not-yet-reaped consumers after the last round.
    live: Line,
    spawned: Line,
    /// By `Dialect::ALL`.
    spends: [Line; Dialect::ALL.len()],
    /// By `Reject::ALL`.
    rejections: [Line; Reject::ALL.len()],
    /// By `STEP_KINDS`.
    steps_staged: [Line; STEP_KINDS.len()],
    steps_landed: [Line; STEP_KINDS.len()],
    steps_dropped: Line,
    /// By `FlushOutcome::ALL`.
    flushes: [Line; FlushOutcome::ALL.len()],
    flush_millis: Line,
}

impl Metrics {
    /// The run so far: `rounds` run, `live` consumers not yet reaped, and the totals over
    /// every consumer ever spawned.
    pub fn observe(&self, rounds: u64, live: usize, totals: &Totals, steps: &StepCounts) {
        self.rounds.set(rounds);
        self.live.set(live as u64);
        self.spawned.set(totals.consumers() as u64);
        for (line, dialect) in self.spends.iter().zip(Dialect::ALL) {
            line.set(totals.tally(dialect).ious);
        }
        for (line, reject) in self.rejections.iter().zip(Reject::ALL) {
            let n = Dialect::ALL
                .iter()
                .filter_map(|d| totals.tally(*d).errors.get(&reject))
                .sum();
            line.set(n);
        }
        for (i, kind) in STEP_KINDS.iter().enumerate() {
            let (staged, landed) = steps.of(kind);
            self.steps_staged[i].set(staged);
            self.steps_landed[i].set(landed);
        }
        self.steps_dropped.set(steps.dropped_total());
    }

    pub fn flushed(&self, outcome: FlushOutcome, took: Duration) {
        let i = FlushOutcome::ALL
            .iter()
            .position(|o| *o == outcome)
            .expect("ALL lists every outcome");
        self.flushes[i].inc();
        self.flush_millis.add(took.as_millis() as u64);
    }

    pub fn rounds(&self) -> u64 {
        self.rounds.get()
    }

    pub fn consumers(&self) -> u64 {
        self.spawned.get()
    }

    pub fn spends_total(&self) -> u64 {
        self.spends.iter().map(Line::get).sum()
    }

    pub fn render(&self) -> String {
        let mut out = Render::new();
        out.counter(
            "canary_rounds_total",
            "Rounds run.",
            [(&[][..], self.rounds.get())],
        );
        out.gauge(
            "canary_live_consumers",
            "Consumers not yet reaped.",
            [(&[][..], self.live.get())],
        );
        out.counter(
            "canary_consumers_spawned_total",
            "Consumers spawned.",
            [(&[][..], self.spawned.get())],
        );
        let labels = Dialect::ALL.map(|d| [("dialect", d.name())]);
        out.counter(
            "canary_spends_total",
            "Spends gate accepted, by dialect.",
            labels
                .iter()
                .zip(&self.spends)
                .map(|(l, line)| (&l[..], line.get())),
        );
        let labels = Reject::ALL.map(|r| [("kind", r.name())]);
        out.counter(
            "canary_rejections_total",
            "Spends turned down, by reason.",
            labels
                .iter()
                .zip(&self.rejections)
                .map(|(l, line)| (&l[..], line.get())),
        );
        let labels = STEP_KINDS.map(|k| [("kind", k)]);
        out.counter(
            "canary_steps_staged_total",
            "L1 steps staged, by kind.",
            labels
                .iter()
                .zip(&self.steps_staged)
                .map(|(l, line)| (&l[..], line.get())),
        );
        out.counter(
            "canary_steps_landed_total",
            "Staged L1 steps seen on chain, by kind.",
            labels
                .iter()
                .zip(&self.steps_landed)
                .map(|(l, line)| (&l[..], line.get())),
        );
        out.counter(
            "canary_steps_dropped_total",
            "Staged L1 steps that left the queue without showing on chain.",
            [(&[][..], self.steps_dropped.get())],
        );
        let labels = FlushOutcome::ALL.map(|o| [("outcome", o.name())]);
        out.counter(
            "canary_flushes_total",
            "Round flushes, by outcome.",
            labels
                .iter()
                .zip(&self.flushes)
                .map(|(l, line)| (&l[..], line.get())),
        );
        out.counter(
            "canary_flush_millis_total",
            "Wall time spent flushing.",
            [(&[][..], self.flush_millis.get())],
        );
        out.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_names_every_series() {
        let m = Metrics::default();
        m.flushed(FlushOutcome::Timeout, Duration::from_millis(1500));
        let body = m.render();
        for needle in [
            "canary_rounds_total 0",
            "canary_spends_total{dialect=\"x402\"} 0",
            "canary_rejections_total{kind=\"old_iou\"} 0",
            "canary_steps_landed_total{kind=\"Open\"} 0",
            "canary_flushes_total{outcome=\"timeout\"} 1",
            "canary_flush_millis_total 1500",
        ] {
            assert!(body.contains(needle), "{needle} missing:\n{body}");
        }
    }
}
