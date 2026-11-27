//! Build -> sign -> submit, draining the queue across as many transactions as it takes.
//!
//! This module only builds. Whether a submitted tx can still land, and for how long to
//! keep trying, is the `Mule`'s: it classifies every attempt the same way and answers
//! with a [`Resolution`], which [`settle`] is the one place to act on.

use cardano_sdk::{Hash, Signature, VerificationKey};
use subbit_wallet::{Mule, Resolution, Wallet};

use crate::{Ctx, Error};

/// How many times one call may put work back to be rebuilt without having made progress:
/// a tx that died with nothing dropped (a fuel input spent elsewhere), or one too big for
/// the chain. A dead tx that dropped a stale intent is not counted: it shrank the queue,
/// and the queue is finite, so it cannot loop. A bound on non-progress, not a patience:
/// how long a tx is waited on is the `Mule`'s `Policy`.
const MAX_REBUILDS: u32 = 20;

/// `attempt` shrunk to a size the rejection can accept. Where the backend named the
/// protocol ceiling it is trusted (with a small safety margin); otherwise halve.
fn back_off(attempt: usize, limit: Option<u64>) -> usize {
    match limit {
        Some(expected) => {
            let margined = (expected as u128 * 95 / 100) as usize;
            margined.clamp(1, attempt.saturating_sub(1).max(1))
        }
        None => (attempt / 2).max(1),
    }
}

/// The whole consumer submit flow: fresh Floe snapshot, reference script,
/// then `submit`. A UI needs only this one call.
pub async fn sync_and_submit<W: Wallet, B: floe_client::Backend>(
    wallet: &mut Mule<W, B>,
    backend: &mut impl floe_client::Backend,
    ctx: &mut Ctx,
) -> Result<Hash<32>, Error> {
    ctx.refresh(backend).await?;
    if let Err(not_found) = ctx.resolve_reference() {
        // A reference script the wallet hosts for itself (`upload_reference_script`'s
        // default) sits at the wallet's own address, which the search over the
        // validator's address never sees. Look where `teardown` looks: its own utxos.
        let utxos = wallet
            .utxos(None)
            .await
            .map_err(|e| Error::Wallet(e.to_string()))?
            .unwrap_or_default();
        ctx.resolve_reference_among(&utxos).map_err(|_| not_found)?;
    }
    submit(wallet, ctx).await
}

/// Submits what is staged, as many txs as the node will take, and follows each to its
/// resolution. A full mempool is backpressure: the tx it refused goes back to the queue
/// with everything not yet sent, for a later call. `Error::MempoolFull` only when not even
/// the first tx got in.
#[tracing::instrument(skip(wallet, ctx), ret(Debug), err(Debug))]
pub async fn submit<W: Wallet, B: floe_client::Backend>(
    wallet: &mut Mule<W, B>,
    ctx: &mut Ctx,
) -> Result<Hash<32>, Error> {
    let change_address = wallet
        .change_address()
        .await
        .map_err(|e| Error::Wallet(e.to_string()))?;
    ctx.queue_set_change_address(change_address);

    if !ctx.queue_has_staged() {
        return Err(Error::NothingStaged);
    }

    // The drain loop shrinks `max_tx_size` to back off a size rejection; that budget is
    // this call's own and must not leak into the next one, whichever way this exits.
    let original_max_tx_size = ctx.queue_build_config().max_tx_size;
    let result = drain(wallet, ctx, original_max_tx_size).await;
    let mut config = ctx.queue_build_config().clone();
    config.max_tx_size = original_max_tx_size;
    ctx.queue_set_build_config(config);
    result
}

/// Submits until nothing is left to submit or the node has no room, then follows every tx
/// to its resolution.
///
/// Txs are fired without waiting on each other: `build()` already moves a picked batch into
/// the queue's own `in_flight`, so the next `pick`/`build`/`submit` can go out at once and
/// several saturated txs can land in the same or adjacent blocks. What each submit already
/// settled is acted on straight away; the rest is waited for together, at the end of the
/// pass. Whatever ends a pass -- nothing left, a full mempool, or an error -- every tx it
/// sent is followed and settled first, so none is left in flight behind the caller.
async fn drain<W: Wallet, B: floe_client::Backend>(
    wallet: &mut Mule<W, B>,
    ctx: &mut Ctx,
    original_max_tx_size: usize,
) -> Result<Hash<32>, Error> {
    let mut rebuilds = 0u32;
    let mut last: Option<Hash<32>> = None;
    loop {
        let mut in_flight: Vec<Hash<32>> = Vec::new();
        let pass = submit_pass(
            wallet,
            ctx,
            original_max_tx_size,
            &mut rebuilds,
            &mut in_flight,
            &mut last,
        )
        .await;
        let resolved = if in_flight.is_empty() {
            Vec::new()
        } else {
            wallet.await_resolved(&in_flight).await
        };
        let settled = settle(ctx, resolved, original_max_tx_size, &mut rebuilds);
        let busy = pass?;
        let requeued = settled?.requeued;
        // Another pass only for what these resolutions put back (a death, a size
        // rejection), and not while the node is full. The pass itself ended with nothing it
        // could pick: whatever else is staged (an `Elapse` not yet legal, a want waiting
        // for its channel's next utxo) waits for a later call, or this would spin.
        if busy || !requeued || !ctx.queue_has_staged() {
            return last.ok_or(if busy {
                Error::MempoolFull
            } else {
                Error::NothingStaged
            });
        }
    }
}

/// Builds and submits one tx after another while anything is staged. Returns whether it
/// stopped because the node's mempool is full. Every tx the node took and that has not
/// already resolved is pushed onto `in_flight`, for the caller to follow.
async fn submit_pass<W: Wallet, B: floe_client::Backend>(
    wallet: &mut Mule<W, B>,
    ctx: &mut Ctx,
    original_max_tx_size: usize,
    rebuilds: &mut u32,
    in_flight: &mut Vec<Hash<32>>,
    last: &mut Option<Hash<32>>,
) -> Result<bool, Error> {
    while ctx.queue_has_staged() {
        let id = match build_sign_submit(wallet, ctx).await {
            Ok(id) => id,
            // Staged but nothing pickable now (an `Elapse` not yet legal, say): the pass is
            // done, not failed.
            Err(Error::NothingStaged) => break,
            Err(e) => return Err(e),
        };
        let resolved = wallet.take_resolved();
        in_flight.retain(|i| !resolved.iter().any(|(r, _)| r == i));
        let gone = resolved.iter().any(|(r, _)| *r == id);
        let settled = settle(ctx, resolved, original_max_tx_size, rebuilds)?;
        if settled.busy {
            // Only a first submit resolves `Busy`, so it is this tx, already back in the
            // queue. Send nothing more until the mempool drains.
            return Ok(true);
        }
        if !gone {
            in_flight.push(id);
            *last = Some(id);
        }
    }
    Ok(false)
}

/// Picks, builds, signs and submits one tx. The `Mule` tracks it from here.
async fn build_sign_submit<W: Wallet, B: floe_client::Backend>(
    wallet: &mut Mule<W, B>,
    ctx: &mut Ctx,
) -> Result<Hash<32>, Error> {
    let fuel = wallet
        .utxos(None)
        .await
        .map_err(|e| Error::Wallet(e.to_string()))?
        .ok_or_else(|| Error::Wallet("wallet reported no coverable utxos".to_string()))?;

    tracing::info!(
        fuel_utxos = fuel.len(),
        fuel_lovelace = fuel.values().map(|o| o.value().lovelace()).sum::<u64>(),
        "wallet fuel for next batch"
    );
    ctx.queue_pick(crate::time::pick_bounds())?;
    let opens = ctx.queue_picked_opens().len();
    let wills = ctx.queue_picked_wills().len();
    let mut tx = match ctx.queue_build(&fuel) {
        Ok(tx) => tx,
        Err(e) => {
            ctx.queue_unpick();
            return Err(e);
        }
    };
    let id = tx.id();

    let mut wallet_witness: Option<(VerificationKey, Signature)> = None;
    let mut sign_failure = None;
    for vkh in tx.specified_signatories().collect::<Vec<_>>() {
        if let Some(local_key) = ctx
            .keyring_signing_key_for_consumer(vkh)
            .or_else(|| ctx.keyring_signing_key_for_provider(vkh))
        {
            tx.sign(&local_key);
            continue;
        }
        if wallet_witness.is_none() {
            wallet_witness = Some(match wallet.sign_tx(&tx).await {
                Ok(witness) => witness,
                Err(e) => {
                    ctx.queue_rollback(id);
                    return Err(Error::Wallet(e.to_string()));
                }
            });
        }
        let (vkey, sig) = wallet_witness.expect("just set above if it was None");
        if Hash::<28>::new(vkey) != vkh {
            sign_failure = Some(Error::Wallet(format!(
                "no known key covers required signatory {vkh} (neither this console's \
                 Keyring nor the connected submit wallet)"
            )));
            break;
        }
        tx.add_witness(vkey, sig);
    }
    if let Some(e) = sign_failure {
        ctx.queue_rollback(id);
        return Err(e);
    }

    let (vkey, sig) = match wallet_witness {
        Some(witness) => witness,
        None => match wallet.sign_tx(&tx).await {
            Ok(witness) => witness,
            Err(e) => {
                ctx.queue_rollback(id);
                return Err(Error::Wallet(e.to_string()));
            }
        },
    };
    tx.add_witness(vkey, sig);

    let hash = wallet.submit(&tx).await.map_err(|e| {
        ctx.queue_rollback(id);
        Error::Wallet(e.to_string())
    })?;
    tracing::info!(%hash, opens, wills, "batch submitted");
    Ok(hash)
}

/// What acting on some resolutions left to do.
#[derive(Debug, Default)]
struct Settled {
    /// Work went back in the queue that needs another tx built now.
    requeued: bool,
    /// The node had no room: back in the queue, but for a later call.
    busy: bool,
}

/// The one place a [`Resolution`] is acted on.
fn settle(
    ctx: &mut Ctx,
    resolved: Vec<(Hash<32>, Resolution)>,
    original_max_tx_size: usize,
    rebuilds: &mut u32,
) -> Result<Settled, Error> {
    let mut settled = Settled::default();
    for (id, resolution) in resolved {
        match resolution {
            Resolution::Landed => {
                ctx.queue_finalize(id);
                let mut config = ctx.queue_build_config().clone();
                config.max_tx_size = original_max_tx_size;
                ctx.queue_set_build_config(config);
            }
            // Inputs were spent by another tx (a concurrent claim, say), so this one can never
            // land. Its picks go back. The spent utxos leave the view: a want pinned to one is
            // dropped, while a want staged against its channel waits for the channel's next
            // utxo (see `Queue::forget_spent`). The spender did something else to the
            // channel, not what the want asked for, so that want is not done.
            Resolution::Dead { inputs } => {
                ctx.queue_rollback(id);
                let forgotten = ctx.queue_forget_spent(&inputs);
                tracing::warn!(
                    %id,
                    ?inputs,
                    channels = forgotten.channels,
                    dropped = forgotten.dropped.len(),
                    "tx can no longer land, rebuilding the rest"
                );
                // Only a fuel race rebuilds the same picks; a death that took a channel out
                // of the view shrinks what is pickable, so it cannot repeat forever.
                if forgotten.channels == 0 {
                    spend_rebuild(rebuilds, "inputs spent by another tx")?;
                }
                // Never return early here: the rest of `resolved` (a landed tx, say) still
                // has to be acted on.
                settled.requeued |= ctx.queue_has_staged();
            }
            // Too big for the chain: pick less. `Queue::pick` drops whichever candidate is
            // least urgent, per its own shared ranking.
            Resolution::Oversize { limit } => {
                ctx.queue_rollback(id);
                spend_rebuild(rebuilds, "tx too big")?;
                let mut config = ctx.queue_build_config().clone();
                if config.max_tx_size <= 1 {
                    return Err(Error::Wallet(format!(
                        "tx {id} is too big even with a single candidate"
                    )));
                }
                let next_max = back_off(config.max_tx_size, limit);
                tracing::warn!(%id, ?limit, previous_max = config.max_tx_size, next_max, "backing off");
                config.max_tx_size = next_max;
                ctx.queue_set_build_config(config);
                settled.requeued = true;
            }
            Resolution::Refused(message) => {
                ctx.queue_rollback(id);
                return Err(Error::Wallet(message));
            }
            // No room at the node, so never accepted: put its picks back for a later call.
            Resolution::Busy => {
                ctx.queue_rollback(id);
                tracing::info!(%id, "mempool full, holding the rest for a later submit");
                settled.busy = true;
            }
            // Landing is unknown, not false: left in flight, with no rollback.
            Resolution::TimedOut => {
                return Err(Error::Wallet(format!("tx {id} did not land: TimedOut")));
            }
        }
    }
    Ok(settled)
}

fn spend_rebuild(rebuilds: &mut u32, why: &str) -> Result<(), Error> {
    *rebuilds += 1;
    if *rebuilds > MAX_REBUILDS {
        return Err(Error::Wallet(format!(
            "gave up after {MAX_REBUILDS} rebuilds ({why})"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn back_off_trusts_the_reported_ceiling_directly() {
        assert_eq!(back_off(16_384, Some(16_384)), 15_564);
    }

    #[test]
    fn back_off_halves_when_no_ceiling_is_named() {
        assert_eq!(back_off(40, None), 20);
    }

    #[test]
    fn back_off_never_grows_or_reaches_zero() {
        assert_eq!(back_off(10, Some(1_000_000)), 9);
        assert_eq!(back_off(1, None), 1);
    }

    use crate::admin::tests::{ctx_with_channels, keytag, opened};
    use cardano_sdk::Input;
    use subbit_tx::step::Want;

    /// The input `ctx_with_channels` gives its `i`th channel.
    fn input(i: u8) -> Input {
        Input::new(Hash::<32>::from([i; 32]), 0)
    }

    fn dead(i: u8, inputs: Vec<Input>) -> (Hash<32>, Resolution) {
        (
            Hash::<32>::from([200 + i; 32]),
            Resolution::Dead {
                inputs: inputs.into_iter().collect(),
            },
        )
    }

    /// A claim batch that spends many channels at once kills our txs on them one at a time.
    /// Each death takes a channel's spent utxo out of the view (its want is held for the
    /// channel's next utxo, not dropped), so the call is making progress and must not give
    /// up, however many there are.
    #[test]
    fn dead_txs_on_moved_channels_never_exhaust_the_rebuild_budget() {
        let n = MAX_REBUILDS as u8 + 10;
        // Channels 0..n get a Close each; channel n gets an Add nothing ever kills, so the
        // queue never empties out from under the loop.
        let mut ctx = ctx_with_channels((0..=n).map(|i| (i + 1, opened(5_000_000))).collect());
        for i in 0..n {
            ctx.queue_propose_by_id(keytag(i + 1), Want::Close).unwrap();
        }
        ctx.queue_propose_by_id(keytag(n + 1), Want::Add { amount: 1 })
            .unwrap();

        let mut rebuilds = 0;
        for i in 0..n {
            let requeued = settle(&mut ctx, vec![dead(i, vec![input(i)])], 1, &mut rebuilds)
                .expect("a death that moved a channel costs nothing")
                .requeued;
            assert!(requeued);
        }
        assert_eq!(rebuilds, 0);
        // Every Close is still wanted, waiting for its channel's next utxo.
        let pending = ctx.queue_pending_keytags();
        assert!((0..=n).all(|i| pending.contains(&keytag(i + 1))));
        assert!(!ctx.queue_view().actions.is_empty());
    }

    /// A death that drops nothing (a fuel input spent elsewhere) rebuilds the same work: that
    /// is the loop the budget exists to stop.
    #[test]
    fn dead_txs_that_drop_nothing_still_exhaust_the_rebuild_budget() {
        let mut ctx = ctx_with_channels(vec![(1, opened(5_000_000))]);
        ctx.queue_propose_by_id(keytag(1), Want::Close).unwrap();
        let fuel = Input::new(Hash::<32>::from([99u8; 32]), 0);

        let mut rebuilds = 0;
        for i in 0..MAX_REBUILDS as u8 {
            settle(
                &mut ctx,
                vec![dead(i, vec![fuel.clone()])],
                1,
                &mut rebuilds,
            )
            .expect("within budget");
        }
        let err = settle(&mut ctx, vec![dead(0, vec![fuel])], 1, &mut rebuilds)
            .expect_err("one past the budget");
        assert!(err.to_string().contains("gave up after"), "{err}");
    }
}

/// `drain` end to end against a fake node: real txs built from real channels, a scripted
/// wallet that answers each submit, and `testing::Spent` as the chain the `Mule` observes.
/// No network, and a manual clock, so every wait is instant.
#[cfg(test)]
mod drain_tests {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, VecDeque};
    use std::rc::Rc;

    use cardano_sdk::cbor::ToCbor;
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
    use subbit_wallet::testing::Spent;
    use subbit_wallet::{Classify, Clock, Mule, Policy, Resolution, Wallet};

    use super::{settle, submit};
    use crate::{Ctx, Error};

    #[derive(Debug, thiserror::Error)]
    #[error("{0}")]
    struct NodeError(String);

    impl Classify for NodeError {
        fn rejection(&self) -> subbit_floe::Rejection {
            subbit_floe::classify_message(&self.0)
        }
    }

    /// What the fake node has seen and will say.
    #[derive(Default)]
    struct Node {
        fuel: BTreeMap<Input, Output>,
        /// Answers for successive submits; accepted once exhausted.
        answers: VecDeque<Result<(), String>>,
        /// Txs the node took, in order.
        accepted: Vec<Hash<32>>,
        /// Inputs another tx spends first (a claim `Sub`, say): the next tx of ours that
        /// spends one is taken but never lands, and the `Mule` sees it die.
        stolen: Vec<Input>,
    }

    /// The tx that spends a `Node::stolen` input first.
    const THIEF: [u8; 32] = [7u8; 32];

    /// A wallet over the fake node. An accepted tx lands at once: its inputs are recorded as
    /// spent by it, which is how the `Mule` sees it land.
    struct FakeWallet {
        node: Rc<RefCell<Node>>,
        spent: Spent,
        key: SigningKey,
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
            Ok(Some(self.node.borrow().fuel.clone()))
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
            let mut node = self.node.borrow_mut();
            if let Some(Err(m)) = node.answers.pop_front() {
                return Err(NodeError(m));
            }
            let inputs: Vec<Input> = tx.inputs().collect();
            let stolen: Vec<Input> = std::mem::take(&mut node.stolen);
            let (hit, kept): (Vec<_>, Vec<_>) =
                stolen.into_iter().partition(|i| inputs.contains(i));
            node.stolen = kept;
            if !hit.is_empty() {
                self.spent.spend_all(hit, Hash::<32>::from(THIEF));
                return Ok(tx.id());
            }
            for i in &inputs {
                node.fuel.remove(i);
            }
            self.spent.spend_all(inputs, tx.id());
            node.accepted.push(tx.id());
            Ok(tx.id())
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

    /// The `i`th test channel: its own tag, the wallet as consumer (so the wallet's one
    /// witness covers every `Add`), at a distinct input.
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
        mule: Mule<FakeWallet, Spent>,
        node: Rc<RefCell<Node>>,
    }

    /// `channels` channels, each with an `Add` staged, and plenty of fuel.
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
        let node = Rc::new(RefCell::new(Node::default()));
        for n in 0..40u8 {
            node.borrow_mut().fuel.insert(
                Input::new(Hash::<32>::from([200u8; 32]), n as u64),
                Output::new(address(&key()), Value::new(50_000_000)),
            );
        }
        let spent = Spent::default();
        let wallet = FakeWallet {
            node: node.clone(),
            spent: spent.clone(),
            key: key(),
        };
        let mule = Mule::new(wallet, spent, Policy::DEFAULT, Clock::manual());
        Fixture { ctx, mule, node }
    }

    /// Wants-only work bigger than one tx all goes out in one `submit` when the node takes
    /// everything. (It used to stop after the first tx once no `Open` was left.)
    #[tokio::test]
    async fn a_node_that_takes_everything_gets_everything() {
        let mut f = fixture(100, BuildConfig::default());
        submit(&mut f.mule, &mut f.ctx).await.expect("submit");
        assert!(
            f.node.borrow().accepted.len() > 1,
            "100 Adds need more than one tx"
        );
        assert!(!f.ctx.queue_has_staged(), "nothing left staged");
        assert!(!f.ctx.queue_in_flight(), "nothing left in flight");
    }

    /// A full mempool holds back the refused tx and everything after it; what the node took
    /// lands and leaves the queue.
    #[tokio::test]
    async fn a_full_mempool_holds_the_rest_back() {
        let mut f = fixture(100, BuildConfig::default());
        f.node
            .borrow_mut()
            .answers
            .extend([Ok(()), Err("rejected by amaru: Mempool is full".into())]);
        submit(&mut f.mule, &mut f.ctx)
            .await
            .expect("backpressure is not an error once a tx got in");
        assert_eq!(f.node.borrow().accepted.len(), 1);
        assert!(f.ctx.queue_has_staged(), "the rest stays staged");
        assert!(!f.ctx.queue_in_flight(), "the accepted tx was finalized");

        // Not even the first tx gets in: nothing submitted, everything still staged.
        f.node
            .borrow_mut()
            .answers
            .push_back(Err("rejected by amaru: Mempool is full".into()));
        let err = submit(&mut f.mule, &mut f.ctx)
            .await
            .expect_err("nothing got in");
        assert!(matches!(err, Error::MempoolFull), "{err}");
        assert!(f.ctx.queue_has_staged());
        assert!(!f.ctx.queue_in_flight());
    }

    /// Two txs in flight; one dies, dropping the last staged intent, and the other lands.
    /// Every resolution is acted on: the landed one is finalized, not left in flight.
    #[tokio::test]
    async fn a_death_that_empties_the_queue_still_finalizes_the_rest() {
        // One `Add` per tx: a budget under two wills' worth.
        let mut f = fixture(2, BuildConfig::default());
        f.ctx.queue_set_change_address(address(&key()));
        let fuel = f.node.borrow().fuel.clone();
        let one_will = {
            let mut probe = fixture(1, BuildConfig::default()).ctx;
            probe.queue_set_change_address(address(&key()));
            probe.queue_pick(crate::time::pick_bounds()).unwrap();
            let size = probe.queue_build(&fuel).unwrap().to_cbor().len();
            size + 100
        };
        let mut config = f.ctx.queue_build_config().clone();
        config.max_tx_size = one_will;
        f.ctx.queue_set_build_config(config);

        let mut built = Vec::new();
        for _ in 0..2 {
            f.ctx.queue_pick(crate::time::pick_bounds()).unwrap();
            let will_input = f.ctx.queue_picked_wills().keys().next().unwrap().clone();
            let tx = f.ctx.queue_build(&fuel).unwrap();
            built.push((tx.id(), will_input));
        }
        assert!(!f.ctx.queue_has_staged() && f.ctx.queue_in_flight());

        let (dead_id, dead_input) = built[0].clone();
        let (landed_id, _) = built[1].clone();
        let resolved = vec![
            (
                dead_id,
                Resolution::Dead {
                    inputs: [dead_input].into_iter().collect(),
                },
            ),
            (landed_id, Resolution::Landed),
        ];
        let mut rebuilds = 0;
        let _ = settle(&mut f.ctx, resolved, 16_384, &mut rebuilds);
        assert!(
            !f.ctx.queue_in_flight(),
            "the landed tx must be finalized, not stranded in flight"
        );
    }

    /// Another tx spends a channel under a want staged by keytag (a claim `Sub` landing
    /// first). Our tx dies, but the want is about the channel, not that utxo: it is held,
    /// still pending, and `submit` returns rather than spinning on something it can't pick
    /// yet. Once a refresh shows the channel's next utxo, the want is built against it.
    #[tokio::test]
    async fn a_want_whose_channel_moved_waits_for_its_next_utxo() {
        let mut f = fixture(1, BuildConfig::default());
        let (spent_input, chan) = channel(0);
        f.node.borrow_mut().stolen.push(spent_input.clone());

        let first = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            submit(&mut f.mule, &mut f.ctx),
        )
        .await
        .expect("submit returns instead of spinning on the held want");
        assert!(
            first.is_ok() || matches!(first, Err(Error::NothingStaged)),
            "{first:?}"
        );
        assert!(
            f.node.borrow().accepted.is_empty(),
            "nothing of ours landed"
        );
        assert!(f.ctx.queue_has_staged(), "the Add is held, not dropped");
        assert!(f.ctx.queue_pending_keytags().contains(&chan.keytag()));
        assert!(!f.ctx.queue_in_flight());

        // The refresh: the channel lives on at the thief's output.
        let moved = Input::new(Hash::<32>::from(THIEF), 0);
        f.ctx
            .test_queue_mut()
            .replace_utxos([(moved.clone(), output_for(&chan))].into_iter().collect())
            .unwrap();
        submit(&mut f.mule, &mut f.ctx).await.expect("submit");
        let node = f.node.borrow();
        assert_eq!(
            node.accepted.len(),
            1,
            "the Add went out against the new utxo"
        );
        assert!(!f.ctx.queue_has_staged());
        assert!(!f.ctx.queue_in_flight());
    }
}
