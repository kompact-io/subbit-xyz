//! What a consumer's L2 loop observed, as plain counts. Monotonic: whoever wants a
//! per-round figure diffs two snapshots.

use std::collections::BTreeMap;

use subbit_l2_dto::Error as CoreError;

/// Why gate (or the transport) turned a spend down. Named after gate's own
/// `reason` metric labels so a tally lines up with what gate observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reject {
    InsufficientFunds,
    Inactive,
    NoChannel,
    OldAuth,
    InvalidAuth,
    NoIou,
    OldIou,
    InvalidIou,
    RateLimited,
    MutualNotSupported,
    Other,
    /// Never got a classifiable answer at all.
    Transport,
}

impl Reject {
    pub fn name(self) -> &'static str {
        match self {
            Reject::InsufficientFunds => "insufficient_funds",
            Reject::Inactive => "inactive",
            Reject::NoChannel => "no_channel",
            Reject::OldAuth => "old_auth",
            Reject::InvalidAuth => "invalid_auth",
            Reject::NoIou => "no_iou",
            Reject::OldIou => "old_iou",
            Reject::InvalidIou => "invalid_iou",
            Reject::RateLimited => "rate_limited",
            Reject::MutualNotSupported => "mutual_not_supported",
            Reject::Other => "other",
            Reject::Transport => "transport",
        }
    }
}

impl From<CoreError> for Reject {
    fn from(err: CoreError) -> Self {
        match err {
            CoreError::InsufficientFunds => Reject::InsufficientFunds,
            CoreError::Inactive => Reject::Inactive,
            CoreError::NoChannel => Reject::NoChannel,
            CoreError::OldAuth => Reject::OldAuth,
            CoreError::InvalidAuth => Reject::InvalidAuth,
            CoreError::NoIou => Reject::NoIou,
            CoreError::OldIou => Reject::OldIou,
            CoreError::InvalidIou => Reject::InvalidIou,
            CoreError::RateLimited => Reject::RateLimited,
            CoreError::MutualNotSupported => Reject::MutualNotSupported,
            CoreError::Other => Reject::Other,
        }
    }
}

/// Why a consumer's L2 loop ended. Always terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// The amount cutoff was reached.
    Cutoff,
    /// `Inactive`: gate saw the on-chain `Close`.
    Closed,
    /// `NoChannel` after having been accepted: the channel is gone.
    Completed,
    /// `MutualNotSupported`: a dialect mismatch no retry fixes.
    Unsupported,
    /// Too many consecutive counted failures.
    TooManyFailures,
    /// The consumer staged its L1 `Close`: the loop stops once its in-flight request is done.
    Closing,
}

/// What a consumer's spend loop has observed, in the stamp's and gate's own vocabulary:
/// `ious` is the accepted count (gate's `ious_total`); `committed` and `spent` are the
/// stamp's own view of its channel as of the latest reply (gate's `iou_funds` and
/// `spent_funds`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tally {
    /// Accepted spends.
    pub ious: u64,
    /// The latest IOU amount the stamp holds.
    pub committed: u64,
    /// What the stamp believes it has spent.
    pub spent: u64,
    pub errors: BTreeMap<Reject, u64>,
}

impl Tally {
    /// Counts one outcome, and takes the stamp's view of its funds as of that reply.
    pub fn record(&mut self, outcome: Result<(), Reject>, committed: u64, spent: u64) {
        match outcome {
            Ok(()) => self.ious += 1,
            Err(reject) => *self.errors.entry(reject).or_default() += 1,
        }
        self.committed = committed;
        self.spent = spent;
    }

    /// Funds still spendable under the latest IOU.
    #[allow(dead_code)] // for behaviours to read; none does yet
    pub fn spendable(&self) -> u64 {
        self.committed.saturating_sub(self.spent)
    }

    pub fn ko(&self) -> u64 {
        self.errors.values().sum()
    }

    /// Every spend attempt, accepted or not.
    pub fn events(&self) -> u64 {
        self.ious + self.ko()
    }

    /// Adds `other` in, for totals over many consumers.
    pub fn merge(&mut self, other: &Tally) {
        self.ious += other.ious;
        self.committed = self.committed.saturating_add(other.committed);
        self.spent = self.spent.saturating_add(other.spent);
        for (reject, n) in &other.errors {
            *self.errors.entry(*reject).or_default() += n;
        }
    }
}

impl std::fmt::Display for Tally {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ok={} committed={} spent={} ko={}",
            self.ious,
            self.committed,
            self.spent,
            self.ko()
        )?;
        for (reject, n) in &self.errors {
            write!(f, " {}={n}", reject.name())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_and_merge_add_up() {
        let mut a = Tally::default();
        a.record(Ok(()), 10, 10);
        a.record(Err(Reject::NoChannel), 10, 10);
        let mut b = Tally::default();
        b.record(Ok(()), 5, 5);
        b.record(Err(Reject::NoChannel), 5, 5);
        b.record(Err(Reject::OldIou), 5, 5);
        a.merge(&b);
        assert_eq!((a.ious, a.committed, a.spent), (2, 15, 15));
        assert_eq!((a.ko(), a.events()), (3, 5));
        assert_eq!(a.errors[&Reject::NoChannel], 2);
    }

    #[test]
    fn the_funds_are_the_latest_view_not_a_running_sum() {
        let mut t = Tally::default();
        t.record(Ok(()), 100, 70);
        t.record(Err(Reject::InsufficientFunds), 100, 100);
        assert_eq!((t.committed, t.spent, t.spendable()), (100, 100, 0));
    }

    #[test]
    fn every_core_error_maps_to_its_own_reject() {
        use std::collections::BTreeSet;
        let all = [
            CoreError::InsufficientFunds,
            CoreError::Inactive,
            CoreError::NoChannel,
            CoreError::OldAuth,
            CoreError::InvalidAuth,
            CoreError::NoIou,
            CoreError::OldIou,
            CoreError::InvalidIou,
            CoreError::RateLimited,
            CoreError::MutualNotSupported,
            CoreError::Other,
        ];
        let rejects: BTreeSet<_> = all.into_iter().map(Reject::from).collect();
        assert_eq!(rejects.len(), all.len());
    }
}
