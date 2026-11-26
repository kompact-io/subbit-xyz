//! A consumer's on-chain life as a state machine: open, live, done. It asks for what the
//! chain step should do each round and holds no L2, no clock, no I/O -- so it is tested
//! on its own.

use subbit_l1_dto::{Asset, Constants};

use super::l1::L1;
use super::{OpenSpec, Request, Settings, Terms, View};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// `Open` requested, channel not yet seen. Re-requested every round until one lands;
    /// after that, only once `open_patience_rounds` pass with still no channel in view.
    Opening { landed: Option<u64> },
    /// Channel seen; `since` is the round the `Add` schedule counts from.
    Live { since: u64 },
    /// Channel concluded.
    Done,
}

pub(super) struct Lifecycle {
    pub(super) settings: Settings,
    terms: Terms,
    l1: L1,
    state: State,
}

impl Lifecycle {
    pub(super) fn new(settings: Settings, terms: Terms, l1: L1) -> Self {
        Self {
            settings,
            terms,
            l1,
            state: State::Opening { landed: None },
        }
    }

    /// This consumer's request for `round`, given what the chain shows for it. `Open` is
    /// only ever asked for with no channel; `Want`s only with one.
    pub(super) fn run(&mut self, round: u64, view: View<'_>) -> Option<Request> {
        match view {
            View::NoChannel => match self.state {
                State::Live { .. } => {
                    self.state = State::Done;
                    None
                }
                State::Opening { landed } => {
                    let waiting = landed
                        .is_some_and(|l| round < l.saturating_add(self.terms.open_patience_rounds));
                    (!waiting).then(|| Request::Open(self.open_spec()))
                }
                State::Done => None,
            },
            View::Channel(can) => {
                if matches!(self.state, State::Opening { .. }) {
                    self.state = State::Live { since: round };
                }
                match self.state {
                    State::Live { since } => self
                        .l1
                        .want(round.saturating_sub(since), can)
                        .map(Request::Want),
                    _ => None,
                }
            }
        }
    }

    /// The orchestrator's flush carrying this consumer's `Open` landed in `round`. Until the
    /// channel shows up, the `Open` is not asked for again (see `Terms::open_patience_rounds`).
    pub(super) fn open_landed(&mut self, round: u64) {
        if let State::Opening { landed } = &mut self.state {
            *landed = Some(round);
        }
    }

    /// The channel has been seen and not yet concluded.
    pub(super) fn is_live(&self) -> bool {
        matches!(self.state, State::Live { .. })
    }

    /// Channel concluded: nothing more to ask of the chain.
    pub(super) fn is_concluded(&self) -> bool {
        self.state == State::Done
    }

    fn open_spec(&self) -> OpenSpec {
        let id = &self.settings.identity;
        OpenSpec {
            constants: Constants::new(
                id.tag.clone(),
                Asset::Lovelace,
                id.iou_key,
                id.vkh,
                self.terms.provider,
                self.terms.close_period,
            ),
            deposit: self.settings.deposit,
        }
    }
}

#[cfg(test)]
mod tests {
    use subbit_core::{Duration, Hash28, Tag};
    use subbit_tx::step::{Can, Want};

    use super::super::{Dialect, Identity};
    use super::*;

    fn lifecycle(add_amounts: Vec<u64>) -> Lifecycle {
        Lifecycle::new(
            Settings {
                index: 0,
                identity: Identity::derive([1u8; 32], Tag::from(b"t".to_vec())),
                deposit: 0,
                dialect: Dialect::Vanilla,
            },
            Terms {
                provider: Hash28::from([7u8; 28]),
                close_period: Duration::from_secs(60),
                open_patience_rounds: 5,
            },
            L1::new(add_amounts),
        )
    }

    #[test]
    fn opening_is_re_requested_until_a_channel_appears() {
        let mut c = lifecycle(Vec::new());
        for r in 0..3 {
            assert!(matches!(c.run(r, View::NoChannel), Some(Request::Open(_))));
        }
        let can = [Can::Add];
        assert!(c.run(3, View::Channel(&can)).is_none());
        assert!(c.is_live());
        assert!(!c.is_concluded());
    }

    #[test]
    fn a_live_consumer_with_no_channel_is_done() {
        let mut c = lifecycle(Vec::new());
        c.run(0, View::Channel(&[Can::End]));
        assert!(!c.is_concluded());
        assert!(c.run(2, View::NoChannel).is_none());
        assert!(c.is_concluded());
        assert!(c.run(3, View::NoChannel).is_none());
    }

    #[test]
    fn the_add_schedule_counts_from_when_the_channel_landed() {
        let mut c = lifecycle(vec![10]);
        // Landed in round 5: add #0 fires then, not at round 0.
        let can = [Can::Add];
        assert!(matches!(
            c.run(5, View::Channel(&can)),
            Some(Request::Want(Want::Add { amount: 10 }))
        ));
    }

    /// The view of the chain lags, so a consumer whose `Open` landed must not ask again
    /// straight away: that would open a second channel. It asks again only after the
    /// patience runs out, and a flush that did not land is retried at once.
    #[test]
    fn a_landed_open_is_not_re_requested_until_patience_runs_out() {
        let mut c = lifecycle(Vec::new()); // `open_patience_rounds: 5`
        let asks =
            |c: &mut Lifecycle, r: u64| matches!(c.run(r, View::NoChannel), Some(Request::Open(_)));
        // Not landed (a failed flush): asked for again every round.
        assert!(asks(&mut c, 0));
        assert!(asks(&mut c, 1));
        // Landed in round 1: quiet through round 5, asks again from round 6.
        c.open_landed(1);
        for r in 2..=5 {
            assert!(!asks(&mut c, r), "round {r}");
        }
        assert!(asks(&mut c, 6));
        // And once its channel is in view the wait no longer matters.
        let can = [Can::Add];
        c.open_landed(6);
        assert!(c.run(7, View::Channel(&can)).is_none());
        assert!(!c.is_concluded());
    }
}
