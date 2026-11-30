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
    pub const ALL: [Self; 12] = [
        Reject::InsufficientFunds,
        Reject::Inactive,
        Reject::NoChannel,
        Reject::OldAuth,
        Reject::InvalidAuth,
        Reject::NoIou,
        Reject::OldIou,
        Reject::InvalidIou,
        Reject::RateLimited,
        Reject::MutualNotSupported,
        Reject::Other,
        Reject::Transport,
    ];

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
    /// The consumer staged its L1 `Close`: the loop stops issuing and ends once its in-flight
    /// requests are done.
    Closing,
}

impl StopReason {
    pub fn name(self) -> &'static str {
        match self {
            StopReason::Cutoff => "cutoff",
            StopReason::Closed => "closed",
            StopReason::Completed => "completed",
            StopReason::Unsupported => "unsupported",
            StopReason::TooManyFailures => "too_many_failures",
            StopReason::Closing => "closing",
        }
    }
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
    /// The most requests seen outstanding at once. 1 for a consumer that never overlaps.
    pub peak_in_flight: u64,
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

    /// As `record`, for a consumer with several requests in flight, where the stamp's own
    /// `spent` is only an upper bound until it is quiet: `spent` is instead the sum of the
    /// costs of the requests served, a fact the consumer has exactly. `committed` only grows,
    /// whatever order replies are read in.
    pub fn record_served(&mut self, outcome: Result<(), Reject>, committed: u64, cost: u64) {
        match outcome {
            Ok(()) => {
                self.ious += 1;
                self.spent += cost;
            }
            Err(reject) => *self.errors.entry(reject).or_default() += 1,
        }
        self.committed = self.committed.max(committed);
    }

    /// Notes `n` requests outstanding at once.
    pub fn observe_in_flight(&mut self, n: u64) {
        self.peak_in_flight = self.peak_in_flight.max(n);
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
        self.peak_in_flight = self.peak_in_flight.max(other.peak_in_flight);
        for (reject, n) in &other.errors {
            *self.errors.entry(*reject).or_default() += n;
        }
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
    fn served_costs_sum_whatever_order_replies_come_in() {
        let mut t = Tally::default();
        // Replies read out of order: the later IOU first.
        t.record_served(Ok(()), 90, 10);
        t.record_served(Err(Reject::OldIou), 60, 10);
        t.record_served(Ok(()), 70, 10);
        assert_eq!((t.ious, t.spent, t.committed), (2, 20, 90));
        assert_eq!(t.errors[&Reject::OldIou], 1);
    }

    #[test]
    fn the_peak_is_a_max_even_when_merged() {
        let mut a = Tally::default();
        a.observe_in_flight(3);
        a.observe_in_flight(2);
        let mut b = Tally::default();
        b.observe_in_flight(8);
        a.merge(&b);
        assert_eq!(a.peak_in_flight, 8);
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
        assert!(rejects.iter().all(|r| Reject::ALL.contains(r)));
    }
}
