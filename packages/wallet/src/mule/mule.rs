//! `Mule`: a decorator over a [`Wallet`] that tracks what it submits.
//!
//! Every submission goes one way. [`submit`](Wallet::submit) tracks the tx and makes
//! its first attempt with the same function every later attempt uses, so a rejection
//! means the same thing whether it came first or fifth:
//!
//! - what the backend says is classified once ([`Rejection`]), and becomes an
//!   [`Outcome`] the [`Tracker`] acts on;
//! - whether a tx can still land is decided only from what the chain shows (the status
//!   of its inputs), never from the caller's own view;
//! - how long to keep trying is the [`Policy`]'s alone.
//!
//! What comes out is a [`Resolution`]: `Landed`, `Dead`, `TimedOut`, or a terminal
//! rejection the caller must act on by building a different tx. Callers read them from
//! [`step`](Mule::step), [`await_resolved`](Mule::await_resolved) or
//! [`take_resolved`](Mule::take_resolved); each is delivered once.
//!
//! `utxos` leaves out inputs an unresolved tx already spends, so fuel can't be
//! double-picked between consecutive submissions.
//!
//! Time and sleeping come from a [`Clock`] the caller supplies, so this is the same
//! code on tokio and in a browser.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use cardano_sdk::{
    Address, Hash, Input, NetworkId, Output, Signature, Transaction, Value, VerificationKey,
    address::kind, transaction::state::ReadyForSigning,
};
use floe_client::Backend;
use subbit_floe::Rejection;

use super::clock::Clock;
use super::observe;
use super::policy::Policy;
use super::tracker::{Observation, Outcome, Resolution, Tracker};
use crate::Wallet;
use crate::wallet::Classify;

/// What happened during one [`Mule::step`], for the caller to log or count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// An attempt went out and was accepted.
    Resubmitted(Hash<32>),
    /// The backend already has it; the next attempt is pushed out.
    AlreadyKnown(Hash<32>),
    /// An attempt came back rejected. `rejection` says what, if anything, cures it.
    ResubmitFailed {
        id: Hash<32>,
        rejection: Rejection,
        message: String,
    },
    /// Nothing was learned this step (the backend errored); state is untouched.
    ObserveFailed(String),
}

#[derive(Debug, Clone, Default)]
pub struct StepReport {
    pub events: Vec<Event>,
    pub resolved: Vec<(Hash<32>, Resolution)>,
}

/// `backend` is the `Mule`'s own view of the chain, for watching inputs: give
/// it its own connection, since the wallet's is busy being `&mut`.
pub struct Mule<W: Wallet, B: Backend> {
    wallet: W,
    backend: B,
    clock: Clock,
    tracker: Tracker<Transaction<ReadyForSigning>>,
    /// What a `submit` learned and nobody has read yet: handed on by the next `step`, or
    /// taken by [`take_resolved`](Self::take_resolved).
    undelivered: StepReport,
}

impl<W: Wallet, B: Backend> Mule<W, B> {
    pub fn new(wallet: W, backend: B, policy: Policy, clock: Clock) -> Self {
        Self {
            wallet,
            backend,
            clock,
            tracker: Tracker::new(policy),
            undelivered: StepReport::default(),
        }
    }

    pub fn wallet(&self) -> &W {
        &self.wallet
    }

    pub fn wallet_mut(&mut self) -> &mut W {
        &mut self.wallet
    }

    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    /// Everything unresolved txs spend. `utxos` already leaves these out of
    /// fuel; callers staging other inputs (channels) should leave them out too.
    pub fn in_flight_inputs(&self) -> BTreeSet<Input> {
        self.tracker.inputs()
    }

    pub fn tracker(&self) -> &Tracker<Transaction<ReadyForSigning>> {
        &self.tracker
    }

    /// Resolutions a `submit` produced that no `step` has handed on yet. A caller that
    /// builds and submits in a loop reads these after each submit, to react at once.
    pub fn take_resolved(&mut self) -> Vec<(Hash<32>, Resolution)> {
        std::mem::take(&mut self.undelivered.resolved)
    }

    /// The one place an attempt is made and classified: the first submit of a tx, and
    /// every resubmit after it.
    async fn attempt(&mut self, id: Hash<32>, at: Duration, report: &mut StepReport) {
        let Some(tx) = self.tracker.get(&id) else {
            return;
        };
        let (outcome, event) = match self.wallet.submit(tx).await {
            Ok(_) => (Outcome::Accepted, Event::Resubmitted(id)),
            Err(e) => {
                let rejection = e.rejection();
                let message = e.to_string();
                let outcome = match &rejection {
                    Rejection::AlreadyKnown => Outcome::AlreadyKnown,
                    Rejection::MissingInput(_) => Outcome::MissingInput,
                    Rejection::NotYetValid { wait } => Outcome::NotYetValid(*wait),
                    Rejection::Oversize { bytes } => {
                        Outcome::Terminal(Resolution::Oversize { bytes: *bytes })
                    }
                    Rejection::Refused => Outcome::Terminal(Resolution::Refused(message.clone())),
                    Rejection::Unavailable => Outcome::Unavailable,
                    Rejection::Busy => Outcome::Busy,
                };
                let event = match rejection {
                    Rejection::AlreadyKnown => Event::AlreadyKnown(id),
                    rejection => Event::ResubmitFailed {
                        id,
                        rejection,
                        message,
                    },
                };
                (outcome, event)
            }
        };
        if let Some(resolution) = self.tracker.resubmitted(&id, outcome, at) {
            report.resolved.push((id, resolution));
        }
        report.events.push(event);
    }

    /// Asks the chain about every tracked input and resolves what that settles.
    async fn observe(&mut self, at: Duration, report: &mut StepReport) {
        let inputs = self.tracker.inputs();
        match observe::status(&mut self.backend, &inputs).await {
            Ok(status) => {
                let obs = Observation {
                    landed: BTreeSet::new(),
                    status,
                };
                report.resolved.extend(self.tracker.observe(&obs, at));
            }
            Err(e) => {
                report.events.push(Event::ObserveFailed(e.to_string()));
                report.resolved.extend(self.tracker.expire(at));
            }
        }
    }

    /// One pass: attempt what's due, then observe if it's time.
    pub async fn step(&mut self) -> StepReport {
        let mut report = std::mem::take(&mut self.undelivered);
        let at = self.clock.now();

        for id in self.tracker.due_resubmits(at) {
            self.attempt(id, at, &mut report).await;
        }

        if self.tracker.observe_due(at) {
            self.observe(at, &mut report).await;
        } else {
            report.resolved.extend(self.tracker.expire(at));
        }
        report
    }

    /// Drives [`step`](Self::step), sleeping between, until every tx in
    /// `ids` has resolved. Returns their resolutions. (With `give_up_after:
    /// None` and a tx that never resolves, this never returns.)
    pub async fn await_resolved(&mut self, ids: &[Hash<32>]) -> Vec<(Hash<32>, Resolution)> {
        let mut pending: BTreeSet<Hash<32>> = ids.iter().copied().collect();
        let mut done = Vec::new();
        while !pending.is_empty() {
            let report = self.step().await;
            for (id, r) in report.resolved {
                if pending.remove(&id) {
                    done.push((id, r));
                }
            }
            if pending.is_empty() {
                break;
            }
            // A tx we are asked to wait on but aren't tracking is not coming back.
            pending.retain(|id| self.tracker.contains(id));
            let now = self.clock.now();
            let wait = self
                .tracker
                .next_wakeup()
                .map_or(Duration::from_secs(1), |t| t.saturating_sub(now))
                .max(Duration::from_millis(100));
            self.clock.sleep(wait).await;
        }
        done
    }
}

impl<W: Wallet, B: Backend> Wallet for Mule<W, B> {
    type Error = W::Error;

    async fn network_id(&self) -> Result<NetworkId, Self::Error> {
        self.wallet.network_id().await
    }

    async fn change_address(&self) -> Result<Address<kind::Any>, Self::Error> {
        self.wallet.change_address().await
    }

    async fn utxos(
        &mut self,
        value: Option<Value<u64>>,
    ) -> Result<Option<BTreeMap<Input, Output>>, Self::Error> {
        let Some(mut all) = self.wallet.utxos(None).await? else {
            return Ok(None);
        };
        let blocked = self.tracker.inputs();
        all.retain(|i, _| !blocked.contains(i));
        let Some(target) = value else {
            return Ok(Some(all));
        };
        let entries: Vec<(Input, Output)> = all.into_iter().collect();
        Ok(
            Value::cover(&target, &entries, |pair: &(Input, Output)| pair.1.value())
                .map(|selection| selection.inputs.into_iter().cloned().collect()),
        )
    }

    async fn sign_tx(
        &self,
        tx: &Transaction<ReadyForSigning>,
    ) -> Result<(VerificationKey, Signature), Self::Error> {
        self.wallet.sign_tx(tx).await
    }

    /// Tracks `tx` and makes its first attempt. Never fails: whatever the backend says is
    /// recorded, and what it means for the tx comes out as a [`Resolution`].
    async fn submit(&mut self, tx: &Transaction<ReadyForSigning>) -> Result<Hash<32>, Self::Error> {
        let id = tx.id();
        let at = self.clock.now();
        let inputs = tx.inputs().chain(tx.collaterals()).collect();
        self.tracker.track(id, tx.clone(), inputs, at);
        // The first attempt is the same operation as every later one. Its tx is due now.
        let mut report = StepReport::default();
        self.attempt(id, at, &mut report).await;
        // A `MissingInput` asks to be observed now: that is how a spent input is told
        // from one that is merely not visible yet.
        if self.tracker.observe_due(at) {
            self.observe(at, &mut report).await;
        }
        self.undelivered.events.append(&mut report.events);
        self.undelivered.resolved.append(&mut report.resolved);
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    use cardano_sdk::{
        ChangeStrategy, Credential, ProtocolParameters, Transaction, Value, address::kind,
    };

    use super::*;
    use crate::testing::Spent;

    #[derive(Debug, thiserror::Error)]
    #[error("{0}")]
    struct MockError(String);

    impl Classify for MockError {
        fn rejection(&self) -> Rejection {
            subbit_floe::classify_message(&self.0)
        }
    }

    #[derive(Default)]
    struct Chain {
        utxos: BTreeMap<Input, Output>,
        /// Scripted results for successive `submit` calls; `Ok` once exhausted.
        submits: VecDeque<Result<(), String>>,
        submitted: usize,
    }

    struct MockWallet {
        chain: Rc<RefCell<Chain>>,
        address: Address<kind::Any>,
    }

    impl Wallet for MockWallet {
        type Error = MockError;
        async fn network_id(&self) -> Result<NetworkId, Self::Error> {
            Ok(NetworkId::from(cardano_sdk::Network::Preprod))
        }
        async fn change_address(&self) -> Result<Address<kind::Any>, Self::Error> {
            Ok(self.address.clone())
        }
        async fn utxos(
            &mut self,
            _value: Option<Value<u64>>,
        ) -> Result<Option<BTreeMap<Input, Output>>, Self::Error> {
            Ok(Some(self.chain.borrow().utxos.clone()))
        }
        async fn sign_tx(
            &self,
            _tx: &Transaction<ReadyForSigning>,
        ) -> Result<(VerificationKey, Signature), Self::Error> {
            unimplemented!("never signs")
        }
        async fn submit(
            &mut self,
            tx: &Transaction<ReadyForSigning>,
        ) -> Result<Hash<32>, Self::Error> {
            let mut c = self.chain.borrow_mut();
            c.submitted += 1;
            match c.submits.pop_front().unwrap_or(Ok(())) {
                Ok(()) => Ok(tx.id()),
                Err(m) => Err(MockError(m)),
            }
        }
    }

    fn address() -> Address<kind::Any> {
        Address::new(
            NetworkId::from(cardano_sdk::Network::Preprod),
            Credential::from_key(Hash::<28>::from([9u8; 28])),
        )
        .into()
    }

    fn fuel() -> Input {
        Input::new(Hash::<32>::from([4u8; 32]), 0)
    }

    type TestMule = Mule<MockWallet, Spent>;

    fn setup(
        policy: Policy,
    ) -> (
        TestMule,
        Rc<RefCell<Chain>>,
        Spent,
        Clock,
        Transaction<ReadyForSigning>,
    ) {
        let chain = Rc::new(RefCell::new(Chain::default()));
        chain
            .borrow_mut()
            .utxos
            .insert(fuel(), Output::new(address(), Value::new(50_000_000)));
        let utxos = chain.borrow().utxos.clone();
        let tx = Transaction::build(&ProtocolParameters::preprod(), &utxos, |tx| {
            tx.with_inputs(utxos.keys().map(|i| (i.clone(), None)))
                .with_change_strategy(ChangeStrategy::as_last_output(address()))
                .ok()
        })
        .unwrap();
        let clock = Clock::manual();
        let spent = Spent::default();
        let wallet = MockWallet {
            chain: chain.clone(),
            address: address(),
        };
        let mule = Mule::new(wallet, spent.clone(), policy, clock.clone());
        (mule, chain, spent, clock, tx)
    }

    #[tokio::test]
    async fn in_flight_inputs_are_left_out_of_utxos() {
        let (mut sub, _chain, _spent, _clock, tx) = setup(Policy::DEFAULT);
        assert!(
            sub.utxos(None)
                .await
                .unwrap()
                .unwrap()
                .contains_key(&fuel())
        );
        sub.submit(&tx).await.unwrap();
        assert!(sub.utxos(None).await.unwrap().unwrap().is_empty());
        assert!(sub.in_flight_inputs().contains(&fuel()));
    }

    #[tokio::test]
    async fn an_already_known_first_submit_is_tracked_not_an_error() {
        let (mut sub, chain, _spent, _clock, tx) = setup(Policy::DEFAULT);
        chain
            .borrow_mut()
            .submits
            .push_back(Err("rejected by amaru: Transaction is a duplicate".into()));
        assert_eq!(sub.submit(&tx).await.unwrap(), tx.id());
        assert!(sub.tracker().contains(&tx.id()));
    }

    #[tokio::test]
    async fn a_spend_by_another_tx_is_dead_at_once() {
        let (mut sub, _chain, spent, clock, tx) = setup(Policy::DEFAULT);
        sub.submit(&tx).await.unwrap();
        spent.spend(fuel(), Hash::<32>::from([7u8; 32]));
        clock.advance(Duration::from_secs(5));
        let report = sub.step().await;
        assert_eq!(
            report.resolved,
            vec![(
                tx.id(),
                Resolution::Dead {
                    inputs: BTreeSet::from([fuel()])
                }
            )]
        );
    }

    #[tokio::test]
    async fn a_spend_by_the_tx_itself_is_landed() {
        let (mut sub, _chain, spent, clock, tx) = setup(Policy::DEFAULT);
        sub.submit(&tx).await.unwrap();
        spent.spend(fuel(), tx.id());
        clock.advance(Duration::from_secs(5));
        let report = sub.step().await;
        assert_eq!(report.resolved, vec![(tx.id(), Resolution::Landed)]);
        assert!(sub.in_flight_inputs().is_empty());
    }

    #[tokio::test]
    async fn await_resolved_follows_a_landing() {
        let (mut sub, _chain, spent, _clock, tx) = setup(Policy::DEFAULT);
        sub.submit(&tx).await.unwrap();
        spent.spend(fuel(), tx.id());
        let done = sub.await_resolved(&[tx.id()]).await;
        assert_eq!(done, vec![(tx.id(), Resolution::Landed)]);
    }

    #[tokio::test]
    async fn resubmits_when_due_and_backs_off_when_already_known() {
        // A policy that grows the wait after a duplicate report; `DEFAULT` keeps it at 20s.
        let policy = Policy {
            already_known: super::super::Backoff::doubling(
                Duration::from_secs(20),
                Duration::from_secs(80),
            ),
            ..Policy::DEFAULT
        };
        let (mut sub, chain, _spent, clock, tx) = setup(policy);
        sub.submit(&tx).await.unwrap();
        assert_eq!(chain.borrow().submitted, 1);

        clock.advance(Duration::from_secs(20));
        let r = sub.step().await;
        // The first attempt's event rides along once, then the resubmit's own.
        assert_eq!(
            r.events,
            vec![Event::Resubmitted(tx.id()), Event::Resubmitted(tx.id())]
        );

        chain
            .borrow_mut()
            .submits
            .push_back(Err("Transaction is a duplicate".into()));
        clock.advance(Duration::from_secs(20));
        let r = sub.step().await;
        assert!(r.events.contains(&Event::AlreadyKnown(tx.id())));

        // Backed off: not due again after another base interval.
        clock.advance(Duration::from_secs(20));
        let r = sub.step().await;
        assert!(!r.events.iter().any(|e| matches!(e, Event::Resubmitted(_))));
    }

    #[tokio::test]
    async fn gives_up_when_nothing_resolves() {
        let (mut sub, _chain, _spent, _clock, tx) = setup(Policy::DEFAULT);
        sub.submit(&tx).await.unwrap(); // everything stays Live
        let done = sub.await_resolved(&[tx.id()]).await;
        assert_eq!(done, vec![(tx.id(), Resolution::TimedOut)]);
    }

    /// amaru's wording for an input it does not know, naming the test's fuel input.
    fn missing(input: &Input) -> String {
        assert_eq!(input, &fuel());
        format!(
            "rejected by amaru: failed to hydrate validation context: unknown (but required) \
             transaction input or reference input: {}",
            subbit_floe::OutRef {
                tx_hash: [4u8; 32],
                index: 0
            }
        )
    }

    /// A first submit that is refused for a reason waiting cannot cure resolves at once,
    /// and is not tracked: the caller must build a different tx.
    #[tokio::test]
    async fn a_first_submit_the_backend_refuses_resolves_without_being_tracked() {
        let (mut sub, chain, _spent, _clock, tx) = setup(Policy::DEFAULT);
        chain
            .borrow_mut()
            .submits
            .push_back(Err("rejected by amaru: script failed".into()));
        assert_eq!(sub.submit(&tx).await.unwrap(), tx.id());
        let resolved = sub.take_resolved();
        assert!(matches!(
            resolved.as_slice(),
            [(id, Resolution::Refused(_))] if *id == tx.id()
        ));
        assert!(sub.tracker().is_empty());
    }

    #[tokio::test]
    async fn a_first_submit_that_is_too_big_resolves_oversize() {
        let (mut sub, chain, _spent, _clock, tx) = setup(Policy::DEFAULT);
        chain.borrow_mut().submits.push_back(Err(
            "MaxTxSizeUTxO Mismatch {supplied: 20000, expected: 16384}".into(),
        ));
        sub.submit(&tx).await.unwrap();
        assert_eq!(
            sub.take_resolved(),
            vec![(
                tx.id(),
                Resolution::Oversize {
                    bytes: Some(subbit_floe::Overrun {
                        supplied: 20_000,
                        limit: 16_384,
                    })
                }
            )]
        );
        assert!(sub.tracker().is_empty());
    }

    /// The regression behind a 10-minute stall: an input spent by another tx makes the
    /// backend say "unknown input", exactly as one it has not seen yet would. Only the
    /// chain can tell them apart, and it is asked at once, on the first submit.
    #[tokio::test]
    async fn a_first_submit_missing_a_spent_input_is_dead_at_once() {
        let (mut sub, chain, spent, _clock, tx) = setup(Policy::DEFAULT);
        spent.spend(fuel(), Hash::<32>::from([7u8; 32]));
        chain.borrow_mut().submits.push_back(Err(missing(&fuel())));
        sub.submit(&tx).await.unwrap();
        assert_eq!(
            sub.take_resolved(),
            vec![(
                tx.id(),
                Resolution::Dead {
                    inputs: BTreeSet::from([fuel()])
                }
            )]
        );
        assert!(sub.in_flight_inputs().is_empty());
    }

    /// ...and an input the chain still shows as unspent is lag: keep trying, bounded only
    /// by the `Policy`.
    #[tokio::test]
    async fn a_first_submit_missing_a_live_input_is_waited_on_until_the_policy_gives_up() {
        let (mut sub, chain, _spent, _clock, tx) = setup(Policy::DEFAULT);
        chain.borrow_mut().submits.push_back(Err(missing(&fuel())));
        sub.submit(&tx).await.unwrap();
        assert!(sub.take_resolved().is_empty());
        assert!(sub.tracker().contains(&tx.id()));
        let done = sub.await_resolved(&[tx.id()]).await;
        assert_eq!(done, vec![(tx.id(), Resolution::TimedOut)]);
    }

    /// The same rejection means the same thing on a resubmit as on the first attempt.
    #[tokio::test]
    async fn a_resubmit_is_classified_exactly_like_a_first_submit() {
        let (mut sub, chain, spent, clock, tx) = setup(Policy::DEFAULT);
        sub.submit(&tx).await.unwrap();
        assert!(sub.take_resolved().is_empty());
        spent.spend(fuel(), Hash::<32>::from([7u8; 32]));
        chain.borrow_mut().submits.push_back(Err(missing(&fuel())));
        clock.advance(Duration::from_secs(20));
        let report = sub.step().await;
        assert_eq!(
            report.resolved,
            vec![(
                tx.id(),
                Resolution::Dead {
                    inputs: BTreeSet::from([fuel()])
                }
            )]
        );
    }

    /// A validity interval that has not opened is waited out, not retried at the usual pace.
    #[tokio::test]
    async fn a_tx_that_is_not_yet_valid_waits_for_its_interval() {
        let (mut sub, chain, _spent, clock, tx) = setup(Policy::DEFAULT);
        chain.borrow_mut().submits.push_back(Err(
            "rejected by amaru: current slot 100 not within transaction validity interval [140, +\u{221e})"
                .into(),
        ));
        sub.submit(&tx).await.unwrap();
        assert_eq!(chain.borrow().submitted, 1);
        clock.advance(Duration::from_secs(40));
        sub.step().await;
        assert_eq!(chain.borrow().submitted, 1, "still inside the wait");
        clock.advance(Duration::from_secs(6));
        sub.step().await;
        assert_eq!(chain.borrow().submitted, 2);
    }

    /// What a `submit` learned is handed on once: by `take_resolved`, or the next `step`.
    #[tokio::test]
    async fn a_resolution_is_delivered_once() {
        let (mut sub, chain, _spent, _clock, tx) = setup(Policy::DEFAULT);
        chain
            .borrow_mut()
            .submits
            .push_back(Err("rejected by amaru: script failed".into()));
        sub.submit(&tx).await.unwrap();
        let report = sub.step().await;
        assert_eq!(report.resolved.len(), 1);
        assert!(sub.take_resolved().is_empty());
    }
}
