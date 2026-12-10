//! Stage -> build -> sign -> submit -> final in one call. Every decision is the
//! `Lifecycle`'s; this supplies the console's keys, validity window and logging.
//! See docs/design/submit-lifecycle.md.

use cardano_sdk::{Hash, Transaction, transaction::state::ReadyForSigning};
use subbit_tx::lifecycle::Event;
use subbit_tx::queue::BuildError;
use subbit_wallet::{Clock, Note, Until, Wallet};

use crate::{Ctx, Error, Landing};

/// `Empty` includes "everything staged is not yet legal": to a caller, an empty queue.
fn queue_error(e: BuildError) -> Error {
    match e {
        BuildError::Empty => Error::NothingStaged,
        other => Error::Queue(other.to_string()),
    }
}

fn drive_error(e: subbit_wallet::drive::Error) -> Error {
    match e {
        subbit_wallet::drive::Error::Build(e) => queue_error(e),
        subbit_wallet::drive::Error::Wallet(m) => Error::Wallet(m),
    }
}

/// One line for a person watching a submit (the app's Queue and Log, the CLI);
/// `None` for what only a trace wants. `final_at`: confirmations to final.
pub fn progress_line(event: &Event, final_at: u64) -> Option<String> {
    let s = |id: &Hash<32>| crate::fmt_short(&id.to_string());
    Some(match event {
        Event::Built { id, .. } => format!("{}: built; sign it if your wallet asks", s(id)),
        Event::Accepted { id } => format!("{}: sent, waiting for a block", s(id)),
        Event::Rebroadcast { id } => format!("{}: sent again", s(id)),
        Event::Busy { id, .. } => format!("{}: the node is busy, trying again", s(id)),
        Event::NotYetValid { id, wait } => format!(
            "{}: not valid yet, waiting {}",
            s(id),
            crate::fmt::duration(wait.as_millis() as u64)
        ),
        Event::InBlock { id, depth, .. } => {
            format!("{}: in a block, {depth}/{final_at} confirmations", s(id))
        }
        Event::Final { id } => format!("{}: final", s(id)),
        Event::RolledBack { id } => format!("{}: its block was rolled back, waiting again", s(id)),
        Event::Refused { id, message, .. } => format!("{}: refused: {message}", s(id)),
        Event::Oversize { id, .. } => format!("{}: too big, splitting it", s(id)),
        Event::Orphaned { id, .. } => format!("{}: dropped by the node, watching for it", s(id)),
        Event::Abandoned { id } => format!("{}: did not land, building again", s(id)),
        Event::Dead { id, .. } => format!("{}: another tx got there first, building again", s(id)),
        Event::Scrapped { .. } | Event::MissingInput { .. } | Event::StillThere { .. } => {
            return None;
        }
    })
}

/// Fresh Floe snapshot, reference script, then `submit`.
pub async fn sync_and_submit<W: Wallet, B: floe_client::Backend>(
    wallet: &mut W,
    backend: &mut B,
    clock: &Clock,
    ctx: &mut Ctx,
    progress: &mut impl FnMut(String),
) -> Result<Hash<32>, Error> {
    // Fail before doing I/O if a private-network store lacks its profile.
    ctx.config().network_id()?;
    progress("syncing with Floe".to_string());
    ctx.refresh(backend).await?;
    if let Err(not_found) = ctx.resolve_reference() {
        // A self-hosted reference script sits at the wallet's address, which
        // the validator search never sees.
        let utxos = wallet
            .utxos(None)
            .await
            .map_err(|e| Error::Wallet(e.to_string()))?
            .unwrap_or_default();
        ctx.resolve_reference_among(&utxos).map_err(|_| not_found)?;
    }
    submit(wallet, backend, clock, ctx, progress).await
}

/// Sends everything staged, as many txs as it takes, and follows each until
/// final, dead or refused. Returns the last tx that went final.
///
/// `Error::NothingStaged` if nothing was staged or nothing went final (a want
/// whose channel moved waits on a later view). A node refusal is
/// `Error::Wallet` and doesn't stop the other txs being followed.
#[tracing::instrument(skip_all, err(Display))]
pub async fn submit<W: Wallet, B: floe_client::Backend>(
    wallet: &mut W,
    backend: &mut B,
    clock: &Clock,
    ctx: &mut Ctx,
    progress: &mut impl FnMut(String),
) -> Result<Hash<32>, Error> {
    let change_address = wallet
        .change_address()
        .await
        .map_err(|e| Error::Wallet(e.to_string()))?;
    ctx.queue_set_change_address(change_address);

    if !ctx.queue_has_staged() && !ctx.queue_in_flight() {
        return Err(Error::NothingStaged);
    }
    ctx.apply_lifecycle_config();
    let final_at = ctx.config().finality_depth;

    let mut last_final: Option<Hash<32>> = None;
    let mut refused: Option<String> = None;
    let mut landed = Vec::new();
    let mut observe_failing = false;

    let horizon = ctx
        .lifecycle_mut()
        .queue()
        .settings()
        .network_parameters()
        .forecast_horizon;
    // Lent to the driver (`sign` reads `ctx`'s keys); put back whatever it returns.
    let mut lifecycle = std::mem::take(ctx.lifecycle_mut());
    let result = subbit_wallet::drive(
        &mut lifecycle,
        wallet,
        backend,
        clock,
        Until::Idle,
        || crate::time::pick_bounds(horizon),
        |tx| sign(ctx, tx),
        |n| {
            if let Note::Event(event) = &n
                && let Some(line) = progress_line(event, final_at)
            {
                progress(line);
            }
            log(
                n,
                &mut last_final,
                &mut refused,
                &mut landed,
                &mut observe_failing,
            )
        },
    )
    .await;
    *ctx.lifecycle_mut() = lifecycle;
    ctx.record_landed(landed);

    result.map_err(drive_error)?;
    if let Some(message) = refused {
        return Err(Error::Wallet(message));
    }
    last_final.ok_or(Error::NothingStaged)
}

/// Every required signatory the `Keyring` holds a key for; the driver adds the wallet's own.
fn sign(ctx: &Ctx, tx: &mut Transaction<ReadyForSigning>) {
    for vkh in tx.specified_signatories().collect::<Vec<_>>() {
        if let Some(key) = ctx
            .keyring_signing_key_for_consumer(vkh)
            .or_else(|| ctx.keyring_signing_key_for_provider(vkh))
        {
            tx.sign(&key);
        }
    }
}

/// `observe_failing`: Floe sightings are failing. The driver reports no clean sighting, so
/// recovery shows as the first event only a sighting produces (`InBlock`, `Final`).
fn log(
    note: Note,
    last_final: &mut Option<Hash<32>>,
    refused: &mut Option<String>,
    landed: &mut Vec<Landing>,
    observe_failing: &mut bool,
) {
    match note {
        Note::ObserveFailed(message) if *observe_failing => {
            tracing::debug!(error = %message, "observe_failed")
        }
        Note::ObserveFailed(message) => {
            *observe_failing = true;
            tracing::warn!(error = %message, "observe_failed");
        }
        Note::Event(event) => {
            if *observe_failing && matches!(event, Event::InBlock { .. } | Event::Final { .. }) {
                *observe_failing = false;
                tracing::info!("observe_recovered");
            }
            match &event {
                Event::Final { id } => *last_final = Some(*id),
                Event::Refused { message, .. } => {
                    refused.get_or_insert_with(|| message.clone());
                }
                Event::InBlock {
                    id,
                    height,
                    footprint,
                    ..
                } => landed.push(Landing::Landed(subbit_tx::lifecycle::Landed {
                    id: *id,
                    height: *height,
                    footprint: *footprint,
                })),
                Event::RolledBack { id } => landed.push(Landing::RolledBack(*id)),
                _ => {}
            }
            event.emit();
        }
    }
}

/// Against a fake node: real txs, a scripted wallet landing what it accepts on a
/// `testing::Ledger` the driver also observes, and a manual clock.
#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet, VecDeque};
    use std::rc::Rc;

    use cardano_sdk::{
        Address, Credential, Hash, Input, NetworkId, Output, Signature, SigningKey, Transaction,
        Value, VerificationKey, address::kind, transaction::state,
    };
    use subbit_core::{Duration, Hash28, Tag, VerifyingKey};
    use subbit_l1_dto::{Asset, Constants, Stage};
    use subbit_tx::NetworkParameters;
    use subbit_tx::queue::{BuildConfig, Queue};
    use subbit_tx::step::Want;
    use subbit_tx::{Channel, Variables};
    use subbit_wallet::testing::Ledger;
    use subbit_wallet::{Classify, Clock, Wallet};

    use super::submit;
    use crate::{Ctx, Error};

    #[derive(Debug, thiserror::Error)]
    #[error("{0}")]
    struct NodeError(String);

    impl Classify for NodeError {
        fn rejection(&self) -> floe_client::Rejection {
            subbit_floe::classify_message(&self.0)
        }
    }

    const DUPLICATE: &str = "rejected by amaru: Transaction is a duplicate";
    const FULL: &str = "rejected by amaru: Mempool is full";

    #[derive(Default)]
    struct Node {
        fuel: BTreeMap<Input, Output>,
        /// Answers for successive submits of an unseen tx; accepted once exhausted.
        answers: VecDeque<Result<(), String>>,
        accepted: Vec<Hash<32>>,
        /// Inputs another tx spends first: our next tx spending one is taken but
        /// never lands, and the ledger shows it dead.
        stolen: Vec<Input>,
        /// Accepted but not yet landed: remaining rechecks before each lands.
        waiting: BTreeMap<Hash<32>, (usize, Vec<Input>, Vec<Output>)>,
        land_after: usize,
        known: BTreeSet<Hash<32>>,
        /// Calls to `utxos`: a loop that never ends fails here, not by hanging.
        polls: usize,
    }

    const THIEF: [u8; 32] = [7u8; 32];

    /// An accepted tx lands on the ledger after `Node::land_after` rechecks.
    struct FakeWallet {
        node: Rc<RefCell<Node>>,
        ledger: Ledger,
        key: SigningKey,
    }

    impl FakeWallet {
        fn land(&self, node: &mut Node, id: Hash<32>, inputs: Vec<Input>, outputs: Vec<Output>) {
            for i in &inputs {
                node.fuel.remove(i);
            }
            let mine = address(&self.key);
            for (ix, o) in outputs.iter().enumerate() {
                if *o.address() == mine {
                    node.fuel.insert(Input::new(id, ix as u64), o.clone());
                }
            }
            self.ledger.land(id, inputs, outputs.len() as u64);
        }
    }

    impl Wallet for FakeWallet {
        type Error = NodeError;
        async fn network_id(&self) -> Result<NetworkId, NodeError> {
            Ok(network_id())
        }
        async fn change_address(&self) -> Result<Address<kind::Any>, NodeError> {
            Ok(address(&self.key))
        }
        async fn utxos(
            &mut self,
            _: Option<Value<u64>>,
        ) -> Result<Option<BTreeMap<Input, Output>>, NodeError> {
            // A block per look.
            self.ledger.block();
            let mut node = self.node.borrow_mut();
            node.polls += 1;
            assert!(node.polls < 100_000, "submit does not end");
            Ok(Some(node.fuel.clone()))
        }
        async fn sign_tx(
            &self,
            tx: &Transaction<state::ReadyForSigning>,
        ) -> Result<(VerificationKey, Signature), NodeError> {
            Ok((self.key.to_verification_key(), self.key.sign(tx.id())))
        }
        async fn submit(
            &mut self,
            tx: &Transaction<state::ReadyForSigning>,
        ) -> Result<Hash<32>, NodeError> {
            let id = tx.id();
            let mut node = self.node.borrow_mut();
            if node.known.contains(&id) {
                let due = match node.waiting.get_mut(&id) {
                    Some((left, ..)) => {
                        *left = left.saturating_sub(1);
                        *left == 0
                    }
                    None => false,
                };
                if due {
                    let (_, inputs, outputs) = node.waiting.remove(&id).unwrap();
                    self.land(&mut node, id, inputs, outputs);
                }
                return Err(NodeError(DUPLICATE.into()));
            }
            if let Some(Err(m)) = node.answers.pop_front() {
                return Err(NodeError(m));
            }
            let inputs: Vec<Input> = tx.inputs().collect();
            let outputs: Vec<Output> = tx.outputs().collect();
            node.known.insert(id);
            let stolen: Vec<Input> = std::mem::take(&mut node.stolen);
            let (hit, kept): (Vec<_>, Vec<_>) =
                stolen.into_iter().partition(|i| inputs.contains(i));
            node.stolen = kept;
            if !hit.is_empty() {
                self.ledger.land(Hash::<32>::from(THIEF), hit, 1);
                return Ok(id);
            }
            node.accepted.push(id);
            if node.land_after == 0 {
                self.land(&mut node, id, inputs, outputs);
            } else {
                let left = node.land_after;
                node.waiting.insert(id, (left, inputs, outputs));
            }
            Ok(id)
        }
    }

    fn network_id() -> NetworkId {
        NetworkParameters::for_network("preprod")
            .unwrap()
            .network_id
    }

    fn key() -> SigningKey {
        SigningKey::from([42u8; 32])
    }

    fn vkh(key: &SigningKey) -> Hash<28> {
        Hash::<28>::new(key.to_verification_key())
    }

    fn address(key: &SigningKey) -> Address<kind::Any> {
        Address::new(network_id(), Credential::from_key(vkh(key))).into()
    }

    /// The wallet is consumer, so its one witness covers every `Add`.
    fn channel(i: u16) -> (Input, Channel) {
        let consumer = Hash28::from(<[u8; 28]>::from(vkh(&key())));
        let constants = Constants::new(
            Tag::from(i.to_be_bytes().to_vec()),
            Asset::Lovelace,
            VerifyingKey::from([1u8; 32]),
            consumer,
            consumer,
            Duration::from_secs(900),
        );
        let mut bytes = [0u8; 32];
        bytes[0] = 1;
        bytes[1..3].copy_from_slice(&i.to_be_bytes());
        let channel = Channel::new(
            constants,
            Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
        );
        (Input::new(Hash::<32>::from(bytes), 0), channel)
    }

    fn output_for(channel: &Channel) -> Output {
        let address: Address<kind::Any> = subbit_tx::validator::address(network_id(), None).into();
        let bytes = minicbor::to_vec(channel.datum()).expect("encode datum");
        let data: cardano_sdk::PlutusData =
            minicbor_old::decode(&bytes).expect("datum round-trips into PlutusData");
        Output::new(address, channel.buffered_value()).with_datum(data)
    }

    struct Fixture {
        ctx: Ctx,
        wallet: FakeWallet,
        ledger: Ledger,
        clock: Clock,
        node: Rc<RefCell<Node>>,
    }

    impl Fixture {
        /// Must end: a hang fails the test.
        async fn submit(&mut self) -> Result<Hash<32>, Error> {
            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                submit(
                    &mut self.wallet,
                    &mut self.ledger,
                    &self.clock,
                    &mut self.ctx,
                    &mut |_| {},
                ),
            )
            .await
            .expect("submit ends")
        }

        fn accepted(&self) -> usize {
            self.node.borrow().accepted.len()
        }

        fn answers(&self, answers: impl IntoIterator<Item = Result<(), String>>) {
            self.node.borrow_mut().answers.extend(answers);
        }

        fn assert_done(&self) {
            assert!(!self.ctx.queue_has_staged(), "nothing left staged");
            assert!(!self.ctx.queue_in_flight(), "nothing left in flight");
            assert!(self.ctx.queue_pending_keytags().is_empty());
        }
    }

    fn fixture(channels: u16, build_config: BuildConfig) -> Fixture {
        let mut queue = Queue::new(
            NetworkParameters::for_network("preprod").unwrap(),
            build_config,
        );
        queue
            .settings_mut()
            .set_reference_utxo(
                Input::new(Hash::<32>::from([99u8; 32]), 0),
                Output::new(address(&key()), Value::new(20_000_000))
                    .with_plutus_script(subbit_tx::VALIDATOR.script.clone()),
            )
            .unwrap();
        let chans: Vec<(Input, Channel)> = (0..channels).map(channel).collect();
        queue
            .add_utxos(
                chans
                    .iter()
                    .map(|(i, c)| (i.clone(), output_for(c)))
                    .collect(),
            )
            .unwrap();
        let mut ctx = Ctx::test_with_queue(queue);
        for (_, c) in &chans {
            ctx.queue_propose_by_id(c.keytag(), Want::Add { amount: 1_000_000 })
                .unwrap();
        }
        let ledger = Ledger::default();
        ledger.create(chans.iter().map(|(i, _)| i.clone()));
        let node = Rc::new(RefCell::new(Node::default()));
        for n in 0..40u8 {
            let input = Input::new(Hash::<32>::from([200u8; 32]), n as u64);
            node.borrow_mut().fuel.insert(
                input.clone(),
                Output::new(address(&key()), Value::new(50_000_000)),
            );
            ledger.create([input]);
        }
        let wallet = FakeWallet {
            node: node.clone(),
            ledger: ledger.clone(),
            key: key(),
        };
        Fixture {
            ctx,
            wallet,
            ledger,
            clock: Clock::manual(),
            node,
        }
    }

    /// Wants bigger than one tx all go out in one `submit`.
    #[tokio::test]
    async fn a_node_that_takes_everything_gets_everything() {
        let mut f = fixture(100, BuildConfig::default());
        f.submit().await.expect("submit");
        assert!(f.accepted() > 1, "100 Adds need more than one tx");
        f.assert_done();
        let landed = f.ctx.take_landed();
        let ids: BTreeSet<_> = landed
            .iter()
            .map(|l| match l {
                crate::Landing::Landed(l) => l.id,
                crate::Landing::RolledBack(id) => panic!("no rollback here: {id}"),
            })
            .collect();
        assert_eq!(ids.len(), f.accepted());
        assert_eq!(landed.len(), f.accepted());
        assert!(f.ctx.take_landed().is_empty(), "taken");
    }

    /// A full mempool holds the tx back until there is room; all lands in one call.
    #[tokio::test]
    async fn a_full_mempool_holds_the_rest_back_until_there_is_room() {
        let mut f = fixture(100, BuildConfig::default());
        f.answers([Err(FULL.into()), Err(FULL.into()), Err(FULL.into())]);
        f.submit().await.expect("backpressure is not an error");
        assert!(f.accepted() > 1);
        f.assert_done();
    }

    /// Another tx spends a channel under a keytag-staged want (a claim `Sub`).
    /// Ours dies; the want is held, `submit` returns rather than spinning, and
    /// once a refresh shows the channel's next utxo the want is built against it.
    #[tokio::test]
    async fn a_want_whose_channel_moved_waits_for_its_next_utxo() {
        let mut f = fixture(1, BuildConfig::default());
        let (spent_input, chan) = channel(0);
        f.node.borrow_mut().stolen.push(spent_input.clone());

        let first = f.submit().await;
        assert!(matches!(first, Err(Error::NothingStaged)), "{first:?}");
        assert_eq!(f.accepted(), 0, "nothing of ours landed");
        assert!(f.ctx.queue_has_staged(), "the Add is held, not dropped");
        assert!(f.ctx.queue_pending_keytags().contains(&chan.keytag()));
        assert!(!f.ctx.queue_in_flight());

        let moved = Input::new(Hash::<32>::from(THIEF), 0);
        f.ctx
            .test_edit(|q| q.replace_utxos([(moved, output_for(&chan))].into_iter().collect()))
            .unwrap();
        f.submit().await.expect("submit");
        assert_eq!(f.accepted(), 1, "the Add went out against the new utxo");
        f.assert_done();
    }

    /// The node measures the signed tx over its ceiling: work is re-picked smaller
    /// and all of it lands in the same call.
    #[tokio::test]
    async fn an_oversize_tx_is_picked_again_smaller() {
        let mut f = fixture(100, BuildConfig::default());
        f.answers([Err(
            "rejected by amaru: transaction too large: provided 17300 bytes, maximum 16384 bytes"
                .into(),
        )]);
        f.submit().await.expect("submit");
        assert!(f.accepted() > 1);
        f.assert_done();
    }

    /// A tx the node took doesn't land for many rechecks: still followed to landing.
    #[tokio::test]
    async fn a_slow_tx_is_still_followed_and_lands() {
        let mut f = fixture(3, BuildConfig::default());
        f.node.borrow_mut().land_after = 40;
        f.submit().await.expect("submit");
        assert!(f.accepted() >= 1);
        assert!(f.node.borrow().waiting.is_empty(), "everything landed");
        f.assert_done();
    }

    /// The node refuses one tx for a reason it does not explain: that is the call's error,
    /// and every other tx is still sent and followed.
    #[tokio::test]
    async fn a_refusal_is_an_error_and_strands_nothing() {
        let mut f = fixture(100, BuildConfig::default());
        f.answers([Ok(()), Err("rejected by amaru: no reason given".into())]);
        let err = f.submit().await.expect_err("one tx was refused");
        assert!(
            matches!(&err, Error::Wallet(m) if m.contains("no reason given")),
            "{err}"
        );
        assert!(f.accepted() >= 1, "the others went out");
        assert!(!f.ctx.queue_in_flight(), "and landed");
        assert!(f.node.borrow().waiting.is_empty());
        let _ = &f.ledger;
    }
}
