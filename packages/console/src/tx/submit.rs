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

/// Submits until nothing is left to submit, then follows every tx to its resolution.
///
/// Txs are fired without waiting on each other: `build()` already moves a picked batch into
/// the queue's own `in_flight`, so the next `pick`/`build`/`submit` can go out at once and
/// several saturated txs can land in the same or adjacent blocks. What each submit already
/// settled is acted on straight away; the rest is waited for together, at the end.
async fn drain<W: Wallet, B: floe_client::Backend>(
    wallet: &mut Mule<W, B>,
    ctx: &mut Ctx,
    original_max_tx_size: usize,
) -> Result<Hash<32>, Error> {
    let mut rebuilds = 0u32;
    let mut in_flight: Vec<Hash<32>> = Vec::new();
    loop {
        let last = loop {
            let id = build_sign_submit(wallet, ctx).await?;
            in_flight.push(id);
            let requeued = settle(
                ctx,
                wallet.take_resolved(),
                original_max_tx_size,
                &mut rebuilds,
            )?;
            if ctx.queue_opens().is_empty() && !requeued {
                break id;
            }
        };
        let resolved = wallet.await_resolved(&in_flight).await;
        in_flight.clear();
        if !settle(ctx, resolved, original_max_tx_size, &mut rebuilds)? {
            return Ok(last);
        }
    }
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

/// The one place a [`Resolution`] is acted on. Returns whether it put work back in the
/// queue, which means another tx has to be built.
fn settle(
    ctx: &mut Ctx,
    resolved: Vec<(Hash<32>, Resolution)>,
    original_max_tx_size: usize,
    rebuilds: &mut u32,
) -> Result<bool, Error> {
    let mut requeued = false;
    for (id, resolution) in resolved {
        match resolution {
            Resolution::Landed => {
                ctx.queue_finalize(id);
                let mut config = ctx.queue_build_config().clone();
                config.max_tx_size = original_max_tx_size;
                ctx.queue_set_build_config(config);
            }
            // Inputs were spent by someone else (a concurrent claim, say), so this tx can
            // never land. Put its picks back, minus any intent whose input is gone: that
            // race already did what the intent meant to.
            Resolution::Dead { inputs } => {
                ctx.queue_rollback(id);
                // `drop_intent` finds whichever want maps to the input, bounds or not, and is
                // a no-op for a fuel input: a rebuild re-reads the wallet's own utxos.
                let mut dropped = false;
                for input in &inputs {
                    dropped |= ctx.queue_drop_intent(input);
                }
                tracing::warn!(%id, ?inputs, dropped, "tx can no longer land, rebuilding");
                if !dropped {
                    spend_rebuild(rebuilds, "inputs spent by another tx")?;
                }
                if dropped && !ctx.queue_has_staged() {
                    // The dropped intent was the only thing staged: the race that staled it
                    // already resolved everything this call meant to do.
                    return Err(Error::NothingStaged);
                }
                requeued = true;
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
                requeued = true;
            }
            Resolution::Refused(message) => {
                ctx.queue_rollback(id);
                return Err(Error::Wallet(message));
            }
            // Landing is unknown, not false: left in flight, with no rollback.
            Resolution::TimedOut => {
                return Err(Error::Wallet(format!("tx {id} did not land: TimedOut")));
            }
        }
    }
    Ok(requeued)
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
    /// Each death drops the stale intent, so the call is making progress and must not give
    /// up, however many there are.
    #[test]
    fn dead_txs_that_drop_stale_intents_never_exhaust_the_rebuild_budget() {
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
                .expect("a rebuild that dropped an intent costs nothing");
            assert!(requeued);
        }
        assert_eq!(rebuilds, 0);
        let left = ctx.queue_view().actions;
        assert_eq!((left.len(), left[0].action), (1, "Add"));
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
