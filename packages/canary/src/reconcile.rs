//! Lines up what the orchestrator staged against what landed (a step staged that never
//! landed is the point), and guards against an L2 that has stopped accepting spends.

use std::collections::BTreeMap;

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
