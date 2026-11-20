use std::sync::Arc;

use subbit_core::{Duration, Hash28, Instant, Tag, VerifyingKey};
use subbit_l1_dto::{Asset, Constants};
use subbit_tx::step::{Can, Want};

use crate::identity::hash28_from_seed;
use crate::time::Round;

mod agent;
mod any_stamp;
mod driver;
mod fsm;
mod l1;
mod paced;
mod persona;
mod roster;

pub use agent::{Config as AgentConfig, Status as AgentStatus, Tuning as AgentTuning};
pub use any_stamp::Dialect;
pub use fsm::StopReason;
pub(crate) use roster::{Roster, identity_for};

use agent::Agent;
use l1::L1;

// FIXME : move to ./consumer/identity.rs
pub struct Identity {
    pub tag: Tag,
    pub vkh: Hash28,
    pub iou_key: VerifyingKey,
    signing_key: ed25519_dalek::SigningKey,
}

impl Identity {
    fn derive(seed: [u8; 32], tag: Tag) -> Self {
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&seed);
        Self {
            vkh: hash28_from_seed(&seed),
            iou_key: VerifyingKey::from(signing_key.verifying_key().to_bytes()),
            tag,
            signing_key,
        }
    }

    /// Signs an IOU for `amount` entirely offline -- no live `Agent`/gate
    /// connection needed, just this consumer's own key. Used by admin-
    /// forced `Settle` (`Orchestrator`'s `admin_settle`) as a fallback
    /// when there's no connected `Agent` to supply a live
    /// `committed_iou` (a `tidy` placeholder consumer never has one):
    /// signing `amount` equal to the channel's own already-on-chain
    /// `subbed` is a legitimate zero-gain `Settle` (`Variables::settle`
    /// accepts an unchanged amount as a `Closed -> Settled`
    /// transition in its own right), keeping that pathway available
    /// instead of silently falling through to the consumer's own
    /// unilateral `Elapse`.
    pub fn sign_iou(&self, amount: u64) -> subbit_core::Iou {
        subbit_stamp::Id::new(self.signing_key.clone(), self.tag.clone()).iou(amount)
    }

    pub fn keytag(&self) -> String {
        self.iou_key.to_string() + &self.tag.to_string()
    }
}

pub struct Settings {
    /// Run-wide, never reused.
    pub index: usize,
    pub identity: Identity,
    pub deposit: u64,
    pub dialect: Option<Dialect>,
}

/// Run-wide terms every consumer's `Open` is built against.
#[derive(Debug, Clone, Copy)]
pub struct Terms {
    pub provider: Hash28,
    pub close_period: Duration,
    pub elapse_margin: Duration,
}

/// What a consumer asks of this round's chain step.
#[derive(Debug)]
pub enum Request {
    /// Open this consumer's own channel.
    Open(OpenSpec),
    Want(Want),
}

#[derive(Debug)]
pub struct OpenSpec {
    pub constants: Constants,
    pub deposit: u64,
}

/// What the chain shows for one consumer this round.
#[derive(Debug, Clone, Copy)]
pub enum View<'a> {
    NoChannel,
    Channel(&'a [Can]),
}

/// A consumer's place in its own lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Waiting for round `start`.
    Pending { start: u64 },
    /// `Open` requested, channel not yet seen. Re-requested every round (idempotent).
    Opening,
    /// Channel seen; `since` is the round `L1`'s schedule counts from.
    Live { since: u64 },
    /// Channel concluded.
    Done,
}

pub struct Consumer {
    settings: Settings,
    terms: Terms,
    l1: L1,
    state: State,
    agent: Option<Arc<Agent>>,
    agent_handle: Option<tokio::task::JoinHandle<()>>,
}

impl Consumer {
    /// Builds the consumer. Nothing runs until it goes `Live`: the agent is connected
    /// here but only spawned then.
    pub async fn init(
        index: usize,
        seed: [u8; 32],
        tag: Tag,
        start: u64,
        agent: Option<AgentConfig>,
        terms: Terms,
    ) -> anyhow::Result<Self> {
        let identity = Identity::derive(seed, tag.clone());
        let (deposit, dialect, add_amounts, agent) = match agent {
            Some(config) => {
                let deposit = config.behavior.deposit;
                let dialect = config.behavior.dialect;
                let add_amounts = config.behavior.add_amounts.clone();
                let agent = Agent::init(seed, tag, config).await?;
                (deposit, Some(dialect), add_amounts, Some(agent))
            }
            None => (0, None, Vec::new(), None),
        };
        Ok(Self {
            settings: Settings {
                index,
                identity,
                deposit,
                dialect,
            },
            terms,
            l1: L1::with_elapse_margin(add_amounts, terms.elapse_margin),
            state: State::Pending { start },
            agent,
            agent_handle: None,
        })
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// This consumer's request for `round`, given what the chain shows for it.
    /// `Open` is only ever asked for with no channel; `Want`s only with one.
    pub fn run(&mut self, round: Round, view: View<'_>, now: Instant) -> Option<Request> {
        match view {
            View::NoChannel => match self.state {
                State::Live { .. } => {
                    self.state = State::Done;
                    None
                }
                State::Pending { start } if matches!(round, Round::Active(r) if r >= start) => {
                    self.state = State::Opening;
                    Some(Request::Open(self.open_spec()))
                }
                State::Opening => Some(Request::Open(self.open_spec())),
                State::Pending { .. } | State::Done => None,
            },
            View::Channel(can) => {
                let r = match round {
                    Round::Active(r) => r,
                    Round::Tidying => 0,
                };
                match self.state {
                    State::Pending { .. } => self.go_live(round, 0), // resumed
                    State::Opening => self.go_live(round, r),
                    State::Live { .. } | State::Done => {}
                }
                match self.state {
                    State::Live { since } => self
                        .l1
                        .want(Round::local(round, since), can, now)
                        .map(Request::Want),
                    _ => None,
                }
            }
        }
    }

    /// Channel concluded.
    pub fn is_concluded(&self) -> bool {
        self.state == State::Done
    }

    /// Nothing more to ask of the chain: concluded, or never started and never will.
    pub fn is_done(&self, round: Round) -> bool {
        match self.state {
            State::Done => true,
            State::Pending { .. } => round == Round::Tidying,
            State::Opening | State::Live { .. } => false,
        }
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

    /// Spawns the agent unless the run is already tidying (agents are killed then).
    fn go_live(&mut self, round: Round, since: u64) {
        self.state = State::Live { since };
        if let (Some(agent), None, Round::Active(_)) = (&self.agent, &self.agent_handle, round) {
            self.agent_handle = Some(tokio::spawn(Arc::clone(agent).run()));
        }
    }

    /// Nudges this seat's `Agent` to resume a cutoff-stopped wave. No-op with no `Agent`.
    pub fn next(&self) {
        if let Some(agent) = &self.agent {
            agent.next();
        }
    }

    /// This seat's current off-chain status, drilling down into its `Agent` -- `None` for
    /// a seat with no `Agent` (a `tidy` placeholder).
    pub fn status(&self) -> Option<AgentStatus> {
        self.agent.as_ref().map(|a| a.status())
    }

    /// Aborts this seat's spawned `Agent` task only -- touches nothing on `L1`.
    pub fn kill_agent(&self) {
        if let Some(handle) = &self.agent_handle {
            handle.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terms() -> Terms {
        Terms {
            provider: Hash28::from([7u8; 28]),
            close_period: Duration::from_secs(60),
            elapse_margin: Duration::from_secs(120),
        }
    }

    async fn consumer(start: u64) -> Consumer {
        let tag = Tag::from(b"t".to_vec());
        Consumer::init(0, [1u8; 32], tag, start, None, terms())
            .await
            .unwrap()
    }

    fn at(r: u64) -> Instant {
        Instant::from_millis(r)
    }

    #[tokio::test]
    async fn nothing_is_asked_before_start() {
        let mut c = consumer(3).await;
        for r in 0..3 {
            assert!(c.run(Round::Active(r), View::NoChannel, at(0)).is_none());
        }
        assert!(matches!(
            c.run(Round::Active(3), View::NoChannel, at(0)),
            Some(Request::Open(_))
        ));
    }

    #[tokio::test]
    async fn opening_is_re_requested_until_a_channel_appears() {
        let mut c = consumer(0).await;
        for r in 0..3 {
            assert!(matches!(
                c.run(Round::Active(r), View::NoChannel, at(0)),
                Some(Request::Open(_))
            ));
        }
        let can = [Can::Add];
        assert!(
            c.run(Round::Active(3), View::Channel(&can), at(0))
                .is_none()
        );
        assert!(!c.is_done(Round::Active(3)));
    }

    #[tokio::test]
    async fn a_live_consumer_with_no_channel_is_done() {
        let mut c = consumer(0).await;
        c.run(Round::Active(0), View::NoChannel, at(0));
        c.run(Round::Active(1), View::Channel(&[Can::End]), at(0));
        assert!(!c.is_concluded());
        assert!(c.run(Round::Active(2), View::NoChannel, at(0)).is_none());
        assert!(c.is_concluded());
        assert!(c.run(Round::Active(3), View::NoChannel, at(0)).is_none());
    }

    #[tokio::test]
    async fn tidying_never_starts_a_pending_consumer() {
        let mut c = consumer(0).await;
        assert!(c.run(Round::Tidying, View::NoChannel, at(0)).is_none());
        assert!(c.is_done(Round::Tidying));
        assert!(!c.is_done(Round::Active(0)));
    }

    #[tokio::test]
    async fn the_add_schedule_counts_from_when_the_channel_landed() {
        let tag = Tag::from(b"t".to_vec());
        let mut c = Consumer::init(0, [1u8; 32], tag, 0, None, terms())
            .await
            .unwrap();
        c.l1 = L1::with_elapse_margin(vec![10], Duration::from_secs(120));
        c.run(Round::Active(0), View::NoChannel, at(0));
        // Landed in round 5: add #0 fires then, not at round 0.
        let can = [Can::Add];
        assert_eq!(
            c.run(Round::Active(5), View::Channel(&can), at(0))
                .map(|r| match r {
                    Request::Want(w) => w,
                    Request::Open(_) => panic!("unexpected open"),
                }),
            Some(Want::Add { amount: 10 })
        );
    }
}
