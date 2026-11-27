//! A consumer's on-chain life as a state machine: open, live, done. It asks for what the
//! chain step should do and holds no L2, no clock, no I/O -- so it is tested on its own.
//!
//! It is only asked while it has nothing in the chain queue, so being asked with no channel
//! in view means its `Open` disappeared (dropped, or rolled back) and it asks again.

use subbit_l1_dto::{Asset, Constants};

use super::l1::{L1, Seen, Spend};
use super::{OpenSpec, Request, Settings, Terms, View};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Channel not yet seen: `Open` is asked for whenever this consumer is asked.
    Opening,
    /// Channel seen and not yet concluded.
    Live,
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
            state: State::Opening,
        }
    }

    /// This consumer's request, given what the chain shows for it and what its L2 loop has
    /// spent. `Open` is only ever asked for with no channel; `Want`s only with one.
    pub(super) fn run(&mut self, view: View<'_>, spend: Spend) -> Option<Request> {
        match view {
            View::NoChannel => match self.state {
                State::Live => {
                    self.state = State::Done;
                    None
                }
                State::Opening => Some(Request::Open(self.open_spec())),
                State::Done => None,
            },
            View::Channel { can, funded } => {
                if self.state == State::Opening {
                    self.state = State::Live;
                }
                match self.state {
                    State::Live => self.l1.want(Seen { can, funded }, spend).map(Request::Want),
                    _ => None,
                }
            }
        }
    }

    /// The channel has been seen and not yet concluded.
    pub(super) fn is_live(&self) -> bool {
        self.state == State::Live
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

    const IDLE: Spend = Spend {
        spent: 0,
        stopped: false,
    };

    fn lifecycle(add_amounts: Vec<u64>) -> Lifecycle {
        Lifecycle::new(
            Settings {
                index: 0,
                identity: Identity::derive([1u8; 32], Tag::from(b"t".to_vec())),
                deposit: 100,
                dialect: Dialect::Vanilla,
            },
            Terms {
                provider: Hash28::from([7u8; 28]),
                close_period: Duration::from_secs(60),
            },
            L1::new(100, add_amounts, 10),
        )
    }

    fn channel(can: &[Can], funded: u64) -> View<'_> {
        View::Channel { can, funded }
    }

    #[test]
    fn opening_is_asked_for_until_a_channel_appears() {
        let mut c = lifecycle(Vec::new());
        for _ in 0..3 {
            assert!(matches!(
                c.run(View::NoChannel, IDLE),
                Some(Request::Open(_))
            ));
        }
        assert!(c.run(channel(&[Can::Add], 100), IDLE).is_none());
        assert!(c.is_live());
        assert!(!c.is_concluded());
    }

    #[test]
    fn a_live_consumer_with_no_channel_is_done() {
        let mut c = lifecycle(Vec::new());
        c.run(channel(&[Can::End], 0), IDLE);
        assert!(!c.is_concluded());
        assert!(c.run(View::NoChannel, IDLE).is_none());
        assert!(c.is_concluded());
        assert!(c.run(View::NoChannel, IDLE).is_none());
    }

    #[test]
    fn a_live_channel_adds_once_its_balance_runs_low() {
        let mut c = lifecycle(vec![50]);
        let low = Spend {
            spent: 95,
            stopped: false,
        };
        assert!(matches!(
            c.run(channel(&[Can::Add], 100), low),
            Some(Request::Want(Want::Add { amount: 50 }))
        ));
    }
}
