//! The lineage poller's counters, health signal and `/metrics` body.
//! See `docs/design/observability.md`.

use std::time::Duration;

use subbit_index_dto::{Channels, Stagish};
use subbit_telemetry::{Heartbeat, Line, Render};

#[derive(Default)]
pub struct Metrics {
    ticks_ok: Line,
    ticks_err: Line,
    posted_ok: Line,
    posted_err: Line,
    /// Last tick's duration, millis. A gauge, not a histogram.
    tick_millis: Line,
    /// Lines at the last reconstruction, by tip stage.
    lines_opened: Line,
    lines_closed: Line,
    lines_settled: Line,
    lines_terminated: Line,
    channels: Line,
    tip_height: Line,
    /// Beats on every tick that posted successfully.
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

    pub fn posted(&self, ok: bool) {
        if ok {
            self.posted_ok.inc()
        } else {
            self.posted_err.inc()
        }
    }

    /// Fold the report about to be posted. One pass over data already
    /// in memory.
    pub fn observe(&self, channels: &Channels) {
        let (mut opened, mut closed, mut settled, mut terminated) = (0, 0, 0, 0);
        for line in channels.channels.iter().flat_map(|c| c.lines.iter()) {
            match line.0.last().map(|item| &item.stage) {
                Some(Stagish::Opened { .. }) => opened += 1,
                Some(Stagish::Closed) => closed += 1,
                Some(Stagish::Settled) => settled += 1,
                Some(Stagish::Terminated) | None => terminated += 1,
            }
        }
        self.lines_opened.set(opened);
        self.lines_closed.set(closed);
        self.lines_settled.set(settled);
        self.lines_terminated.set(terminated);
        self.channels.set(channels.channels.len() as u64);
        self.tip_height.set(channels.tip.height);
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
        out.counter(
            "subbit_index_posts_total",
            "Reports posted to the gate, by result.",
            [
                (&[("result", "ok")][..], self.posted_ok.get()),
                (&[("result", "err")][..], self.posted_err.get()),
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
        out.gauge(
            "subbit_index_lines",
            "Lines at the last reconstruction, by tip stage.",
            [
                (&[("stage", "opened")][..], self.lines_opened.get()),
                (&[("stage", "closed")][..], self.lines_closed.get()),
                (&[("stage", "settled")][..], self.lines_settled.get()),
                (&[("stage", "terminated")][..], self.lines_terminated.get()),
            ],
        );
        out.gauge(
            "subbit_index_channels",
            "Channels at the last reconstruction.",
            [(&[][..], self.channels.get())],
        );
        out.gauge(
            "subbit_index_tip_height",
            "Chain tip height of the last reconstruction.",
            [(&[][..], self.tip_height.get())],
        );
        out.finish()
    }
}

#[cfg(test)]
mod tests {
    use subbit_core::{Duration as CoreDuration, Hash28, Tag, VerifyingKey};
    use subbit_index_dto::{Channel, ConstantsExt, Item, Line as DtoLine, OutputReference, Point};
    use subbit_l1_dto::{Asset, Constants};

    use super::*;

    fn point() -> Point {
        Point {
            slot: 1,
            hash: [0u8; 32].into(),
            height: 7,
        }
    }

    fn item(stage: Stagish) -> Item {
        Item {
            created_at: point(),
            txo_ref: OutputReference {
                tx_hash: [0u8; 32].into(),
                index: 0,
            },
            stage,
        }
    }

    #[test]
    fn observe_counts_lines_by_tip_stage() {
        let constants = Constants::new(
            Tag::from(b"t".as_slice()),
            Asset::Lovelace,
            VerifyingKey::from([0u8; 32]),
            Hash28::from([0u8; 28]),
            Hash28::from([0u8; 28]),
            CoreDuration::from_millis(0),
        );
        let channels = Channels {
            tip: point(),
            channels: vec![Channel {
                constants_ext: ConstantsExt {
                    constants,
                    delegation: None,
                },
                lines: vec![
                    DtoLine(vec![
                        item(Stagish::Opened {
                            amount: 1,
                            subbed: 0,
                        }),
                        item(Stagish::Closed),
                    ]),
                    DtoLine(vec![item(Stagish::Settled)]),
                    DtoLine(vec![]),
                ],
            }],
        };
        let metrics = Metrics::default();
        metrics.observe(&channels);
        let body = metrics.render();
        assert!(body.contains("subbit_index_lines{stage=\"opened\"} 0\n"));
        assert!(body.contains("subbit_index_lines{stage=\"closed\"} 1\n"));
        assert!(body.contains("subbit_index_lines{stage=\"settled\"} 1\n"));
        assert!(body.contains("subbit_index_lines{stage=\"terminated\"} 1\n"));
        assert!(body.contains("subbit_index_channels 1\n"));
        assert!(body.contains("subbit_index_tip_height 7\n"));
    }
}
