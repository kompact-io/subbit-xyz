//! Sans-io: what is in flight, when each tx is next due, what an observation
//! resolves. `at` is a `Duration` since a caller-chosen epoch; `T` is what the
//! caller needs to resubmit.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use cardano_sdk::{Hash, Input};
use subbit_floe::Overrun;

use super::observe::InputStatus;
use super::policy::Policy;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    Landed,
    /// Inputs spent by another tx, or stayed absent. `inputs` are the culprits, so the
    /// builder knows which intents to drop.
    Dead {
        inputs: BTreeSet<Input>,
    },
    /// `Policy::give_up_after` elapsed with neither.
    TimedOut,
    /// Too big or over the script budget. `bytes` is set when the backend named the size
    /// and ceiling.
    Oversize {
        bytes: Option<Overrun>,
    },
    Refused(String),
    /// Full mempool on first submit: never accepted, no longer tracked. Backpressure: the
    /// caller holds it and what would follow until a later call.
    Busy,
}

/// How a resolution reads in a log line or an error: inputs as `<tx>#<ix>`, never `Debug`'s
/// `Hash(Hash<32>("..."))`.
impl std::fmt::Display for Resolution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Resolution::Landed => f.write_str("landed"),
            Resolution::Dead { inputs } => {
                f.write_str("dead, inputs spent: [")?;
                for (i, input) in inputs.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{}#{}", input.transaction_id(), input.output_index())?;
                }
                f.write_str("]")
            }
            Resolution::TimedOut => f.write_str("timed out"),
            Resolution::Oversize { bytes: None } => f.write_str("oversize"),
            Resolution::Oversize {
                bytes: Some(Overrun { supplied, limit }),
            } => write!(f, "oversize ({supplied} > {limit} bytes)"),
            Resolution::Refused(message) => write!(f, "refused: {message}"),
            Resolution::Busy => f.write_str("busy"),
        }
    }
}

/// What a resubmission of a tracked tx came back as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Accepted,
    AlreadyKnown,
    /// Evidence: observe now.
    MissingInput,
    NotYetValid(Duration),
    Unavailable,
    /// Full mempool. Ends a tx never accepted (`Resolution::Busy`); an accepted one is
    /// retried like `Unavailable`.
    Busy,
    Terminal(Resolution),
}

#[derive(Debug, Clone, Default)]
pub struct Observation {
    pub landed: BTreeSet<Hash<32>>,
    /// An input not asked about is absent here and never presumed missing.
    pub status: BTreeMap<Input, InputStatus>,
}

#[derive(Debug, Clone)]
struct Entry<T> {
    payload: T,
    inputs: BTreeSet<Input>,
    tracked_at: Duration,
    next_resubmit: Duration,
    already_known: u32,
    /// The backend has taken it at least once (`Accepted` or `AlreadyKnown`).
    accepted: bool,
    absent_observations: u8,
}

#[derive(Debug, Clone)]
pub struct Tracker<T> {
    policy: Policy,
    txs: BTreeMap<Hash<32>, Entry<T>>,
    observe_attempt: u32,
    next_observe: Duration,
}

impl<T> Tracker<T> {
    pub fn new(policy: Policy) -> Self {
        Self {
            policy,
            txs: BTreeMap::new(),
            observe_attempt: 0,
            next_observe: Duration::ZERO,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.txs.is_empty()
    }

    pub fn len(&self) -> usize {
        self.txs.len()
    }

    pub fn ids(&self) -> impl Iterator<Item = Hash<32>> + '_ {
        self.txs.keys().copied()
    }

    pub fn contains(&self, id: &Hash<32>) -> bool {
        self.txs.contains_key(id)
    }

    pub fn get(&self, id: &Hash<32>) -> Option<&T> {
        self.txs.get(id).map(|e| &e.payload)
    }

    /// Collateral included.
    pub fn inputs(&self) -> BTreeSet<Input> {
        self.txs
            .values()
            .flat_map(|e| e.inputs.iter().cloned())
            .collect()
    }

    pub fn track(&mut self, id: Hash<32>, payload: T, inputs: BTreeSet<Input>, at: Duration) {
        self.txs.insert(
            id,
            Entry {
                payload,
                inputs,
                tracked_at: at,
                next_resubmit: at + self.policy.resubmit.delay(0),
                already_known: 0,
                accepted: false,
                absent_observations: 0,
            },
        );
        // Something new to watch: look sooner rather than at a grown interval.
        self.observe_attempt = 0;
        self.next_observe = at + self.policy.poll.delay(0);
    }

    pub fn due_resubmits(&self, at: Duration) -> Vec<Hash<32>> {
        self.txs
            .iter()
            .filter(|(_, e)| at >= e.next_resubmit)
            .map(|(id, _)| *id)
            .collect()
    }

    /// A terminal outcome resolves the tx on the spot.
    pub fn resubmitted(
        &mut self,
        id: &Hash<32>,
        outcome: Outcome,
        at: Duration,
    ) -> Option<Resolution> {
        let e = self.txs.get_mut(id)?;
        match outcome {
            Outcome::AlreadyKnown => {
                e.accepted = true;
                e.already_known = e.already_known.saturating_add(1);
                e.next_resubmit = at + self.policy.already_known.delay(e.already_known);
            }
            Outcome::Busy if !e.accepted => {
                self.txs.remove(id);
                return Some(Resolution::Busy);
            }
            Outcome::Accepted => {
                e.accepted = true;
                e.already_known = 0;
                e.next_resubmit = at + self.policy.resubmit.delay(0);
            }
            Outcome::Unavailable | Outcome::Busy => {
                e.already_known = 0;
                e.next_resubmit = at + self.policy.resubmit.delay(0);
            }
            Outcome::NotYetValid(wait) => {
                e.next_resubmit = at + wait;
            }
            Outcome::Terminal(resolution) => {
                self.txs.remove(id);
                return Some(resolution);
            }
            Outcome::MissingInput => {
                e.next_resubmit = at + self.policy.resubmit.delay(0);
                self.next_observe = at;
            }
        }
        None
    }

    pub fn observe_due(&self, at: Duration) -> bool {
        !self.txs.is_empty() && at >= self.next_observe
    }

    pub fn observe(&mut self, obs: &Observation, at: Duration) -> Vec<(Hash<32>, Resolution)> {
        let mut resolved = Vec::new();
        for id in self.txs.keys().copied().collect::<Vec<_>>() {
            let Some(e) = self.txs.get_mut(&id) else {
                continue;
            };
            let inputs_where = |keep: &dyn Fn(&InputStatus) -> bool| -> BTreeSet<Input> {
                e.inputs
                    .iter()
                    .filter(|i| obs.status.get(*i).is_some_and(keep))
                    .cloned()
                    .collect()
            };
            let spent_by_us = !inputs_where(&|s| *s == InputStatus::SpentBy(id)).is_empty();
            let spent_by_other =
                inputs_where(&|s| matches!(s, InputStatus::SpentBy(by) if *by != id));
            let absent = inputs_where(&|s| *s == InputStatus::Unknown);

            let resolution = if obs.landed.contains(&id) || spent_by_us {
                Some(Resolution::Landed)
            } else if !spent_by_other.is_empty() {
                Some(Resolution::Dead {
                    inputs: spent_by_other,
                })
            } else if !absent.is_empty() {
                e.absent_observations = e.absent_observations.saturating_add(1);
                (e.absent_observations >= self.policy.dead_after)
                    .then_some(Resolution::Dead { inputs: absent })
            } else {
                e.absent_observations = 0;
                None
            };
            if let Some(r) = resolution {
                self.txs.remove(&id);
                resolved.push((id, r));
            }
        }
        self.observe_attempt = self.observe_attempt.saturating_add(1);
        self.next_observe = at + self.policy.poll.delay(self.observe_attempt);
        resolved.extend(self.expire(at));
        resolved
    }

    pub fn expire(&mut self, at: Duration) -> Vec<(Hash<32>, Resolution)> {
        let Some(limit) = self.policy.give_up_after else {
            return Vec::new();
        };
        let expired: Vec<_> = self
            .txs
            .iter()
            .filter(|(_, e)| at.saturating_sub(e.tracked_at) >= limit)
            .map(|(id, _)| *id)
            .collect();
        for id in &expired {
            self.txs.remove(id);
        }
        expired
            .into_iter()
            .map(|id| (id, Resolution::TimedOut))
            .collect()
    }

    pub fn next_wakeup(&self) -> Option<Duration> {
        let mut t = self
            .txs
            .values()
            .map(|e| {
                let deadline = self.policy.give_up_after.map(|g| e.tracked_at + g);
                deadline.map_or(e.next_resubmit, |d| d.min(e.next_resubmit))
            })
            .min()?;
        t = t.min(self.next_observe);
        Some(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(seed: u8, ix: u64) -> Input {
        Input::new(Hash::<32>::from([seed; 32]), ix)
    }
    fn id(seed: u8) -> Hash<32> {
        Hash::<32>::from([seed; 32])
    }
    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }
    fn tracker() -> Tracker<()> {
        let mut t = Tracker::new(Policy::DEFAULT);
        t.track(id(1), (), BTreeSet::from([input(2, 0), input(3, 0)]), s(0));
        t
    }
    fn obs(pairs: &[(Input, InputStatus)]) -> Observation {
        Observation {
            landed: BTreeSet::new(),
            status: pairs.iter().cloned().collect(),
        }
    }

    #[test]
    fn blocks_every_input_while_tracked() {
        assert_eq!(
            tracker().inputs(),
            BTreeSet::from([input(2, 0), input(3, 0)])
        );
    }

    #[test]
    fn all_live_stays_tracked() {
        let mut t = tracker();
        let o = obs(&[
            (input(2, 0), InputStatus::Live),
            (input(3, 0), InputStatus::Live),
        ]);
        assert!(t.observe(&o, s(5)).is_empty());
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn a_landed_report_wins_over_spent_inputs() {
        let mut t = tracker();
        let mut o = obs(&[(input(2, 0), InputStatus::Unknown)]);
        o.landed.insert(id(1));
        assert_eq!(t.observe(&o, s(5)), vec![(id(1), Resolution::Landed)]);
        assert!(t.is_empty() && t.inputs().is_empty());
    }

    #[test]
    fn an_input_spent_by_the_tx_itself_means_landed() {
        let mut t = tracker();
        let o = obs(&[(input(2, 0), InputStatus::SpentBy(id(1)))]);
        assert_eq!(t.observe(&o, s(5)), vec![(id(1), Resolution::Landed)]);
    }

    #[test]
    fn an_input_spent_by_another_tx_is_dead_at_once() {
        let mut t = tracker();
        let o = obs(&[(input(3, 0), InputStatus::SpentBy(id(9)))]);
        assert_eq!(
            t.observe(&o, s(5)),
            vec![(
                id(1),
                Resolution::Dead {
                    inputs: BTreeSet::from([input(3, 0)])
                }
            )]
        );
    }

    /// Absence is weaker evidence than a positive spend: needs `dead_after`.
    #[test]
    fn an_absent_input_needs_two_observations() {
        let mut t = tracker();
        let o = obs(&[(input(3, 0), InputStatus::Unknown)]);
        assert!(t.observe(&o, s(5)).is_empty());
        assert_eq!(
            t.observe(&o, s(10)),
            vec![(
                id(1),
                Resolution::Dead {
                    inputs: BTreeSet::from([input(3, 0)])
                }
            )]
        );
    }

    #[test]
    fn seeing_it_live_again_resets_the_absence_count() {
        let mut t = tracker();
        let gone = obs(&[(input(3, 0), InputStatus::Unknown)]);
        let live = obs(&[(input(3, 0), InputStatus::Live)]);
        assert!(t.observe(&gone, s(5)).is_empty());
        assert!(t.observe(&live, s(10)).is_empty());
        assert!(t.observe(&gone, s(15)).is_empty());
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn an_unreported_input_is_never_presumed_missing() {
        let mut t = tracker();
        for n in 0..5 {
            assert!(t.observe(&Observation::default(), s(n)).is_empty());
        }
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn times_out_after_the_deadline() {
        let mut t = tracker();
        let limit = Policy::DEFAULT.give_up_after.unwrap();
        assert!(t.expire(limit - s(1)).is_empty());
        assert_eq!(t.expire(limit), vec![(id(1), Resolution::TimedOut)]);
    }

    #[test]
    fn no_deadline_never_times_out() {
        let mut t = Tracker::new(Policy::service(s(5)));
        t.track(id(1), (), BTreeSet::from([input(2, 0)]), s(0));
        assert!(t.expire(s(1_000_000)).is_empty());
    }

    #[test]
    fn resubmits_are_due_after_the_interval() {
        let t = tracker();
        assert!(t.due_resubmits(s(19)).is_empty());
        assert_eq!(t.due_resubmits(s(20)), vec![id(1)]);
    }

    /// A full mempool ends a tx the backend never took (the caller holds it back), but
    /// one it already took is only tried again later.
    #[test]
    fn busy_ends_a_tx_never_accepted_and_delays_one_that_was() {
        let mut t = Tracker::new(Policy::DEFAULT);
        t.track(id(1), (), BTreeSet::from([input(2, 0)]), s(0));
        assert_eq!(
            t.resubmitted(&id(1), Outcome::Busy, s(0)),
            Some(Resolution::Busy)
        );
        assert_eq!(t.len(), 0);

        t.track(id(2), (), BTreeSet::from([input(3, 0)]), s(0));
        assert_eq!(t.resubmitted(&id(2), Outcome::Accepted, s(0)), None);
        assert_eq!(t.resubmitted(&id(2), Outcome::Busy, s(20)), None);
        assert_eq!(t.len(), 1);
        assert_eq!(t.due_resubmits(s(40)), vec![id(2)]);
    }

    #[test]
    fn already_known_backs_off_and_a_clean_resubmit_resets_it() {
        // `DEFAULT` does not grow this wait; a policy that does (a long-lived service) does.
        let mut t = Tracker::new(Policy::service(s(20)));
        t.track(id(1), (), BTreeSet::from([input(2, 0), input(3, 0)]), s(0));
        t.resubmitted(&id(1), Outcome::AlreadyKnown, s(20)); // 40s
        assert!(t.due_resubmits(s(59)).is_empty());
        assert_eq!(t.due_resubmits(s(60)), vec![id(1)]);
        t.resubmitted(&id(1), Outcome::AlreadyKnown, s(60)); // 80s
        assert!(t.due_resubmits(s(139)).is_empty());
        assert_eq!(t.due_resubmits(s(140)), vec![id(1)]);
        t.resubmitted(&id(1), Outcome::Accepted, s(140)); // back to 20s
        assert_eq!(t.due_resubmits(s(160)), vec![id(1)]);
    }

    #[test]
    fn a_missing_input_rejection_forces_an_observation() {
        let mut t = tracker();
        t.observe(&Observation::default(), s(5)); // pushes next_observe out
        assert!(!t.observe_due(s(6)));
        t.resubmitted(&id(1), Outcome::MissingInput, s(6));
        assert!(t.observe_due(s(6)));
    }

    #[test]
    fn next_wakeup_is_the_earliest_due_time() {
        let t = tracker();
        assert_eq!(t.next_wakeup(), Some(s(2))); // first observe, before the 20s resubmit
        assert_eq!(Tracker::<()>::new(Policy::DEFAULT).next_wakeup(), None);
    }
}
