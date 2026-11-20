//! `Mule`: a decorator over a [`Wallet`] that tracks what it submits.
//!
//! - `utxos` leaves out inputs an unresolved tx already spends, so fuel can't
//!   be double-picked between consecutive submissions;
//! - `submit` tracks the tx, treating "the backend already has it" as success;
//! - [`Mule::step`] resubmits what's due and observes what happened, and
//!   [`Mule::await_resolved`] loops that until the txs resolve.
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
    /// A due resubmission went out and was accepted.
    Resubmitted(Hash<32>),
    /// The backend already has it; the next attempt is pushed out.
    AlreadyKnown(Hash<32>),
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
}

impl<W: Wallet, B: Backend> Mule<W, B> {
    pub fn new(wallet: W, backend: B, policy: Policy, clock: Clock) -> Self {
        Self {
            wallet,
            backend,
            clock,
            tracker: Tracker::new(policy),
        }
    }

    pub fn wallet(&self) -> &W {
        &self.wallet
    }

    pub fn wallet_mut(&mut self) -> &mut W {
        &mut self.wallet
    }

    /// Everything unresolved txs spend. `utxos` already leaves these out of
    /// fuel; callers staging other inputs (channels) should leave them out too.
    pub fn in_flight_inputs(&self) -> BTreeSet<Input> {
        self.tracker.inputs()
    }

    pub fn tracker(&self) -> &Tracker<Transaction<ReadyForSigning>> {
        &self.tracker
    }

    /// One pass: resubmit what's due, then observe if it's time.
    pub async fn step(&mut self) -> StepReport {
        let mut report = StepReport::default();
        let at = self.clock.now();

        for id in self.tracker.due_resubmits(at) {
            let Some(tx) = self.tracker.get(&id) else {
                continue;
            };
            let (outcome, event) = match self.wallet.submit(tx).await {
                Ok(_) => (Outcome::Accepted, Event::Resubmitted(id)),
                Err(e) => match e.rejection() {
                    Rejection::AlreadyKnown => (Outcome::AlreadyKnown, Event::AlreadyKnown(id)),
                    rejection => (
                        if matches!(rejection, Rejection::MissingInput(_)) {
                            Outcome::MissingInput
                        } else {
                            Outcome::Failed
                        },
                        Event::ResubmitFailed {
                            id,
                            rejection,
                            message: e.to_string(),
                        },
                    ),
                },
            };
            self.tracker.resubmitted(&id, outcome, at);
            report.events.push(event);
        }

        if self.tracker.observe_due(at) {
            let inputs = self.tracker.inputs();
            match observe::status(&mut self.backend, &inputs).await {
                Ok(status) => {
                    let obs = Observation {
                        landed: BTreeSet::new(),
                        status,
                    };
                    report.resolved = self.tracker.observe(&obs, at);
                }
                Err(e) => {
                    report.events.push(Event::ObserveFailed(e.to_string()));
                    report.resolved = self.tracker.expire(at);
                }
            }
        } else {
            report.resolved = self.tracker.expire(at);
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

    async fn submit(&mut self, tx: &Transaction<ReadyForSigning>) -> Result<Hash<32>, Self::Error> {
        let id = tx.id();
        match self.wallet.submit(tx).await {
            Ok(_) => {}
            // The backend already has this exact tx: it is in flight, which is
            // what tracking it means. Not an error.
            Err(e) if e.rejection() == Rejection::AlreadyKnown => {}
            Err(e) => return Err(e),
        }
        let inputs = tx.inputs().chain(tx.collaterals()).collect();
        self.tracker.track(id, tx.clone(), inputs, self.clock.now());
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
    async fn any_other_first_submit_error_is_returned_untracked() {
        let (mut sub, chain, _spent, _clock, tx) = setup(Policy::DEFAULT);
        chain
            .borrow_mut()
            .submits
            .push_back(Err("MaxTxSizeUTxO".into()));
        assert!(sub.submit(&tx).await.is_err());
        assert!(sub.tracker().is_empty());
    }

    #[tokio::test]
    async fn a_spend_by_another_tx_is_dead_at_once() {
        let (mut sub, _chain, spent, clock, tx) = setup(Policy::DEFAULT);
        sub.submit(&tx).await.unwrap();
        spent.spend(fuel(), Hash::<32>::from([7u8; 32]));
        clock.advance(Duration::from_secs(5));
        let report = sub.step().await;
        assert_eq!(report.resolved, vec![(tx.id(), Resolution::Dead)]);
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
        let (mut sub, chain, _spent, clock, tx) = setup(Policy::DEFAULT);
        sub.submit(&tx).await.unwrap();
        assert_eq!(chain.borrow().submitted, 1);

        clock.advance(Duration::from_secs(20));
        let r = sub.step().await;
        assert_eq!(r.events, vec![Event::Resubmitted(tx.id())]);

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
        let (mut sub, _chain, _spent, _clock, tx) = setup(Policy::QUICK);
        sub.submit(&tx).await.unwrap(); // everything stays Live
        let done = sub.await_resolved(&[tx.id()]).await;
        assert_eq!(done, vec![(tx.id(), Resolution::TimedOut)]);
    }
}
