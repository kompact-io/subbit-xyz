//! Retry and backoff configuration. Plain data: no clock, no randomness.

use std::time::Duration;

/// `delay(n) = min(cap, base * factor^n)`. Deterministic: jitter, if wanted,
/// is the caller's to add.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    pub base: Duration,
    pub factor: u32,
    pub cap: Duration,
}

impl Backoff {
    pub const fn fixed(every: Duration) -> Self {
        Self {
            base: every,
            factor: 1,
            cap: every,
        }
    }

    pub const fn doubling(base: Duration, cap: Duration) -> Self {
        Self {
            base,
            factor: 2,
            cap,
        }
    }

    pub fn delay(&self, attempt: u32) -> Duration {
        let mut d = self.base;
        for _ in 0..attempt {
            d = d.saturating_mul(self.factor.max(1));
            if d >= self.cap {
                return self.cap;
            }
        }
        d.min(self.cap)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// How often to observe (landed? inputs spent?), grown while nothing changes.
    pub poll: Backoff,
    /// How often to resubmit a tx the backend accepted but hasn't confirmed.
    pub resubmit: Backoff,
    /// The wait after the backend reports it already has the tx (it is in the
    /// mempool; hammering it only adds load). Grows per consecutive report.
    pub already_known: Backoff,
    /// Consecutive observations with an input absent (not positively spent)
    /// before a tx is called dead. A positive `SpentBy(other)` is conclusive at
    /// once.
    pub dead_after: u8,
    /// Per-tx ceiling before `TimedOut`. `None` waits indefinitely.
    pub give_up_after: Option<Duration>,
}

const fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

impl Policy {
    /// Patient enough for ordinary preprod variance (~18 minutes).
    pub const DEFAULT: Self = Self {
        poll: Backoff::doubling(secs(2), secs(30)),
        resubmit: Backoff::fixed(secs(20)),
        already_known: Backoff::doubling(secs(20), secs(640)),
        dead_after: 2,
        give_up_after: Some(secs(18 * 60)),
    };

    /// For cleanup paths with nothing else to do (~38 minutes).
    pub const PATIENT: Self = Self {
        give_up_after: Some(secs(38 * 60)),
        ..Self::DEFAULT
    };

    /// For a request handler or round loop blocked on one tx: minutes, not a
    /// quarter hour.
    pub const QUICK: Self = Self {
        give_up_after: Some(secs(3 * 60)),
        ..Self::DEFAULT
    };

    /// A long-lived service: never gives up on its own.
    pub const fn service(resubmit_every: Duration) -> Self {
        Self {
            resubmit: Backoff::fixed(resubmit_every),
            already_known: Backoff {
                base: resubmit_every,
                factor: 2,
                cap: resubmit_every.saturating_mul(32),
            },
            give_up_after: None,
            ..Self::DEFAULT
        }
    }
}

impl Default for Policy {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubling_grows_then_caps() {
        let b = Backoff::doubling(secs(2), secs(30));
        let ds: Vec<_> = (0..6).map(|n| b.delay(n).as_secs()).collect();
        assert_eq!(ds, [2, 4, 8, 16, 30, 30]);
    }

    #[test]
    fn fixed_never_grows() {
        let b = Backoff::fixed(secs(20));
        assert_eq!(b.delay(0), secs(20));
        assert_eq!(b.delay(50), secs(20));
    }
}
