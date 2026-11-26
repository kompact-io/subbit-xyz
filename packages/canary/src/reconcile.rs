//! Lines up what consumers say they did against what gate says it saw, and what the
//! orchestrator staged against what landed. Differences are the point: a request lost
//! in flight, a rejection gate counted that no consumer saw, a step staged that never
//! landed.

use std::collections::BTreeMap;

use crate::consumer::Tally;

/// What gate counted for `verb="spend"`, from its `/metrics`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct GateSpends {
    pub ok: u64,
    /// By reason (gate's `reason` label, which `Reject::name` mirrors).
    pub rejected: BTreeMap<String, u64>,
    /// x402 handshakes: a first request answered with terms. The client absorbs these, so
    /// no consumer ever counts one.
    pub challenges: u64,
    /// `iou_funds_total`: what gate holds as committed.
    pub committed: u64,
    /// `spent_funds_total`.
    pub spent: u64,
}

impl GateSpends {
    /// Reads gate's counters out of a scrape (see `metrics_poll::scrape`).
    pub fn from_scrape(metrics: &BTreeMap<String, serde_json::Value>) -> Self {
        let mut out = Self::default();
        for (name, value) in metrics {
            let n = value.as_f64().unwrap_or(0.0) as u64;
            match name.as_str() {
                "subbit_gate_spent_funds_total" => {
                    out.spent = n;
                    continue;
                }
                "subbit_gate_iou_funds_total" => {
                    out.committed = n;
                    continue;
                }
                _ => {}
            }
            let Some(labels) = name
                .strip_prefix("subbit_gate_requests_total{")
                .and_then(|s| s.strip_suffix('}'))
            else {
                continue;
            };
            if !labels.contains("verb=\"spend\"") {
                continue;
            }
            let reason = labels
                .split(',')
                .find_map(|l| l.strip_prefix("reason=\""))
                .and_then(|r| r.strip_suffix('"'))
                .unwrap_or("");
            if labels.contains("outcome=\"ok\"") {
                out.ok += n;
            } else if labels.contains("outcome=\"challenge\"") {
                out.challenges += n;
            } else if n > 0 {
                *out.rejected.entry(reason.to_string()).or_default() += n;
            }
        }
        out
    }
}

/// One line per quantity either side saw, with the difference (gate minus consumers).
pub fn spend_report(consumers: &Tally, gate: &GateSpends) -> Vec<String> {
    let mut rows: Vec<(String, u64, u64)> = vec![
        ("ok".into(), consumers.ious, gate.ok),
        ("committed".into(), consumers.committed, gate.committed),
        ("spent".into(), consumers.spent, gate.spent),
    ];
    let mut reasons: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for (reject, n) in &consumers.errors {
        reasons.entry(reject.name().into()).or_default().0 = *n;
    }
    for (reason, n) in &gate.rejected {
        reasons.entry(reason.clone()).or_default().1 = *n;
    }
    rows.extend(reasons.into_iter().map(|(r, (c, g))| (r, c, g)));
    let mut lines: Vec<String> = rows
        .into_iter()
        .filter(|(_, c, g)| c + g > 0)
        .map(|(name, c, g)| {
            let delta = g as i128 - c as i128;
            format!("{name:<22} consumers={c:<12} gate={g:<12} delta={delta:+}")
        })
        .collect();
    if gate.challenges > 0 {
        lines.push(format!(
            "{:<22} gate={} (x402 handshakes, not counted by consumers)",
            "challenge", gate.challenges
        ));
    }
    lines
}

/// What the orchestrator staged versus what landed, by step kind.
#[derive(Debug, Default, Clone)]
pub struct StepCounts {
    staged: BTreeMap<&'static str, u64>,
    landed: BTreeMap<&'static str, u64>,
}

impl StepCounts {
    pub fn staged(&mut self, kinds: &[&'static str]) {
        for k in kinds {
            *self.staged.entry(k).or_default() += 1;
        }
    }

    /// The flush that carried `kinds` confirmed.
    pub fn landed(&mut self, kinds: &[&'static str]) {
        for k in kinds {
            *self.landed.entry(k).or_default() += 1;
        }
    }

    pub fn report(&self) -> Vec<String> {
        self.staged
            .iter()
            .map(|(k, s)| {
                let l = self.landed.get(k).copied().unwrap_or(0);
                format!("{k:<8} staged={s:<8} landed={l:<8} not-landed={}", s - l)
            })
            .collect()
    }
}

/// Watches the run-wide count of accepted spends for a dead L2 (a gate that stopped accepting
/// while consumers were still spending). Pure: the orchestrator feeds it once per round.
#[derive(Debug, Clone, Default)]
pub struct FlatGuard {
    /// Rounds without progress that trip the guard; 0 turns it off.
    limit: u64,
    last: u64,
    flat: u64,
    /// First round it tripped, and the longest flat stretch seen.
    tripped: Option<(u64, u64)>,
}

impl FlatGuard {
    pub fn new(limit: u64) -> Self {
        Self {
            limit,
            ..Self::default()
        }
    }

    /// One round: `ok` is the cumulative accepted spends (finished consumers included) and
    /// `spending` whether any consumer's L2 is live and not closing. A round with nobody
    /// spending is not evidence either way and resets the streak. Returns the current flat
    /// streak while it is at or past the limit.
    pub fn observe(&mut self, round: u64, ok: u64, spending: bool) -> Option<u64> {
        if ok > self.last || !spending {
            self.flat = 0;
        } else {
            self.flat += 1;
        }
        self.last = self.last.max(ok);
        if self.limit == 0 || self.flat < self.limit {
            return None;
        }
        let (_, longest) = self.tripped.get_or_insert((round, 0));
        *longest = (*longest).max(self.flat);
        Some(self.flat)
    }

    /// The failure line for the end of the run, if the guard ever tripped.
    pub fn failure(&self) -> Option<String> {
        self.tripped.map(|(first, longest)| {
            format!(
                "L2 FLAT: accepted spends did not rise for {longest} consecutive round(s) \
                 (first from round {first}) while consumers were spending"
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consumer::Tally;

    #[test]
    fn flat_guard_trips_after_the_limit_and_only_while_spending() {
        let mut g = FlatGuard::new(3);
        assert_eq!(g.observe(0, 5, true), None);
        // Flat for rounds 1, 2: not yet.
        assert_eq!(g.observe(1, 5, true), None);
        assert_eq!(g.observe(2, 5, true), None);
        assert_eq!(g.observe(3, 5, true), Some(3));
        assert_eq!(g.observe(4, 5, true), Some(4));
        assert!(g.failure().unwrap().contains("4 consecutive"));
        assert!(g.failure().unwrap().contains("from round 3"));
        // Progress resets it.
        assert_eq!(g.observe(5, 6, true), None);
        assert_eq!(g.observe(6, 6, true), None);
    }

    #[test]
    fn flat_guard_ignores_rounds_nobody_is_spending() {
        let mut g = FlatGuard::new(2);
        for r in 0..10 {
            assert_eq!(g.observe(r, 7, false), None);
        }
        assert_eq!(g.failure(), None);
        // One spending round after the idle ones is not enough on its own.
        assert_eq!(g.observe(10, 7, true), None);
        assert_eq!(g.observe(11, 7, true), Some(2));
    }

    #[test]
    fn flat_guard_is_off_at_zero_and_a_quiet_run_never_fails() {
        let mut g = FlatGuard::new(0);
        for r in 0..50 {
            assert_eq!(g.observe(r, 0, true), None);
        }
        assert_eq!(g.failure(), None);
    }

    fn scrape(pairs: &[(&str, f64)]) -> BTreeMap<String, serde_json::Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), serde_json::json!(v)))
            .collect()
    }

    #[test]
    fn gate_spends_are_read_from_a_scrape() {
        let m = scrape(&[
            (
                r#"subbit_gate_requests_total{verb="spend",outcome="ok",reason="ok"}"#,
                10.0,
            ),
            (
                r#"subbit_gate_requests_total{verb="spend",outcome="rejected",reason="no_channel"}"#,
                3.0,
            ),
            (
                r#"subbit_gate_requests_total{verb="spend",outcome="rejected",reason="old_iou"}"#,
                0.0,
            ),
            (
                r#"subbit_gate_requests_total{verb="spend",outcome="challenge",reason="no_dialect"}"#,
                2.0,
            ),
            (
                r#"subbit_gate_requests_total{verb="refund",outcome="ok",reason="ok"}"#,
                99.0,
            ),
            ("subbit_gate_spent_funds_total", 500.0),
            ("subbit_gate_iou_funds_total", 600.0),
        ]);
        let g = GateSpends::from_scrape(&m);
        assert_eq!(
            (g.ok, g.challenges, g.spent, g.committed),
            (10, 2, 500, 600)
        );
        assert_eq!(g.rejected, BTreeMap::from([("no_channel".to_string(), 3)]));
    }

    #[test]
    fn the_report_shows_the_difference_and_hides_empty_rows() {
        let mut t = Tally::default();
        t.record(Ok(()), 100, 100);
        t.record(Err(crate::consumer::Reject::NoChannel), 100, 100);
        let g = GateSpends {
            ok: 2,
            rejected: BTreeMap::from([("no_channel".to_string(), 1)]),
            challenges: 0,
            committed: 100,
            spent: 100,
        };
        let lines = spend_report(&t, &g);
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("ok") && l.ends_with("delta=+1"))
        );
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("no_channel") && l.ends_with("delta=+0"))
        );
        assert!(!lines.iter().any(|l| l.starts_with("old_iou")));
    }

    #[test]
    fn step_counts_report_what_never_landed() {
        let mut c = StepCounts::default();
        c.staged(&["Open", "Open", "Add"]);
        c.landed(&["Open", "Add"]);
        let lines = c.report();
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("Open") && l.ends_with("not-landed=1"))
        );
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("Add") && l.ends_with("not-landed=0"))
        );
    }
}
