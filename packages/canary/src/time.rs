//! Shared wall-clock source for validity-interval bounds, and `Round`

use subbit_core::Instant;

pub(crate) fn now() -> Instant {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock before unix epoch")
        .as_millis() as u64;
    Instant::from_millis(ms)
}

// Scenario's notion of time
//
// `Active`'s counter is `u64`, not a smaller width, so an endurance run (per
// `docs/design/canary-perpetual-run.md`) can set `Limits::max_rounds` to a value that's
// effectively unbounded without the loop ever wrapping -- a bounded experiment still works
// unchanged by setting a finite `max_rounds`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Round {
    Tidying,
    Active(u64),
}

impl Round {
    /// This round counted from `since`; `Tidying` is unchanged.
    pub(crate) fn local(self, since: u64) -> Self {
        match self {
            Round::Active(r) => Round::Active(r.saturating_sub(since)),
            Round::Tidying => Round::Tidying,
        }
    }
}
