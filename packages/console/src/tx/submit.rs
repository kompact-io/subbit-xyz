//! Build -> sign -> aggregate witnesses -> submit, with retry/backoff
//! on known chain rejections, draining the queue across as many
//! transactions as it takes.

use std::time::Duration;

use cardano_sdk::{Hash, Signature, VerificationKey};
use subbit_floe::missing_input as parse_missing_input;
use subbit_wallet::{Mule, Resolution, Wallet};

use crate::{Ctx, Error};

/// Bound on how many "missing input" rejections a single `submit()` call will
/// absorb (either by dropping a genuinely stale intent, or by waiting out a
/// validation-context lag -- see below) before giving up with a hard error.
const MAX_STALE_INTENT_RETRIES: u32 = 20;
/// Short pause before re-picking after dropping a stale intent, giving the
/// node's validation context a chance to catch up with the wallet's view --
/// mirrors `too_early_wait`'s existing "wait, don't just hammer" treatment
/// for slot-validity rejections in this same loop.
const STALE_INTENT_BACKOFF: Duration = Duration::from_secs(3);
/// Separate, more patient bound for a validation-context-lag retry (see
/// `missing_input`'s own branch below) -- distinct from
/// `MAX_STALE_INTENT_RETRIES` because a real stale-intent race is a one-off
/// that either drops cleanly or isn't the right diagnosis, whereas a lag is
/// systemic (every candidate in a large batch can hit it at once, observed
/// live on a 200-channel `Close`) and was seen to resolve itself only after
/// several minutes, not several seconds -- see
/// `docs/design/canary-200-close-stall.md`. Gated on elapsed wait time, not a
/// retry count: what this is actually waiting out is a block landing, so the
/// budget should be expressed the same way -- a count only ever meant
/// "however long the backoff curve below happens to add up to for N
/// iterations," which doesn't reason about the thing actually being waited
/// on. Live-observed lag has run past 7 minutes; must clear that with headroom (an
/// earlier 5-minute value didn't, and could trip on a normal lag episode).
const VALIDATION_LAG_GIVE_UP_AFTER: Duration = Duration::from_secs(10 * 60);
const VALIDATION_LAG_BACKOFF_CAP: Duration = Duration::from_secs(20);

/// Backoff for the `retries`-th validation-context-lag retry: doubles from
/// `STALE_INTENT_BACKOFF`, capped at `VALIDATION_LAG_BACKOFF_CAP` so a long
/// lag is waited out patiently without ever fully flatlining into a busy
/// loop. Still a guess at the right cadence, not a measured one -- flagged,
/// not derived, same as this crate's other unmeasured chain-timing
/// constants.
fn validation_lag_backoff(retries: u32) -> Duration {
    STALE_INTENT_BACKOFF
        .saturating_mul(1 << retries.min(4))
        .min(VALIDATION_LAG_BACKOFF_CAP)
}

/// Whether a `missing_input` rejection still has retry budget left, given which of the
/// two independent budgets its own branch would draw down. Each path must be checked
/// against its own budget -- checking the other one (which that path never draws down)
/// would let it through forever once that other budget happens to sit under its cap.
fn missing_input_budget_ok(
    is_lag: bool,
    stale_intent_retries: u32,
    validation_lag_elapsed: Duration,
) -> bool {
    if is_lag {
        validation_lag_elapsed < VALIDATION_LAG_GIVE_UP_AFTER
    } else {
        stale_intent_retries < MAX_STALE_INTENT_RETRIES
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
    ctx.resolve_reference()?;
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
    let result = drain(wallet, ctx).await;
    let mut config = ctx.queue_build_config().clone();
    config.max_tx_size = original_max_tx_size;
    ctx.queue_set_build_config(config);
    result
}

async fn drain<W: Wallet, B: floe_client::Backend>(
    wallet: &mut Mule<W, B>,
    ctx: &mut Ctx,
) -> Result<Hash<32>, Error> {
    let original_max_tx_size = ctx.queue_build_config().max_tx_size;
    let mut too_early_retries = 0u32;
    let mut stale_intent_retries = 0u32;
    let mut validation_lag_retries = 0u32;
    let mut validation_lag_elapsed = Duration::ZERO;
    // Every tx this call has fired off, not yet waited on -- `build()` already moves a
    // picked batch into the queue's own `in_flight` the moment it succeeds (see its own
    // doc), so the next `pick`/`build`/`submit` can go out immediately rather than
    // waiting for this one to land first. Mirrors `subbit-claim`'s own rebroadcast loop
    // (`packages/claim/src/main.rs`), which never waits between ticks either -- letting
    // several saturated txs queue up back-to-back is what lets them land in the same or
    // adjacent blocks, instead of one tx per block purely from self-imposed serialization.
    // `submit`'s own contract (block until every staged want is confirmed, return one
    // hash) doesn't change -- only *when* the waiting happens: batched at the end below,
    // not interleaved between every single pick. The `Mule` keeps the signed tx, so
    // only the ids are held here.
    let mut in_flight: Vec<Hash<32>> = Vec::new();

    let hash = loop {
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
        let attempted_opens = ctx.queue_picked_opens().len();
        let attempted_wills = ctx.queue_picked_wills().len();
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

        // --- 3. submit ---------------------------------------------------
        match wallet.submit(&tx).await {
            Ok(hash) => {
                tracing::info!(
                    %hash,
                    opens = attempted_opens,
                    wills = attempted_wills,
                    "batch landed"
                );
                let mut config = ctx.queue_build_config().clone();
                config.max_tx_size = original_max_tx_size;
                ctx.queue_set_build_config(config);
                too_early_retries = 0;
                in_flight.push(hash);
                if ctx.queue_opens().is_empty() {
                    break hash;
                }
            }
            Err(submit_err) => {
                let message = submit_err.to_string();

                // (A rejection that amaru already has this exact tx never reaches here: the
                // `Mule` treats it as in flight and tracks it.)
                ctx.queue_rollback(id);

                if let Some((stale, is_lag)) = missing_input(&message)
                    .filter(|input| ctx.queue_wills().contains_key(input))
                    .map(|input| {
                        let is_lag = ctx.queue_txos().contains_key(&input);
                        (input, is_lag)
                    })
                    .filter(|(_, is_lag)| {
                        missing_input_budget_ok(
                            *is_lag,
                            stale_intent_retries,
                            validation_lag_elapsed,
                        )
                    })
                {
                    if is_lag {
                        // Our own last-refreshed chain view still carries this input as a
                        // live channel -- amaru rejecting it as missing means its own
                        // validation-context hasn't caught up to a just-landed utxo yet,
                        // not that something else actually spent it. Dropping it here
                        // would accomplish nothing (it'd just restage on the next
                        // refresh): retry the exact same, unmodified queue instead, the
                        // same "wait, don't drop" treatment `too_early_wait` already gets
                        // for a slot-validity rejection. See
                        // `docs/design/canary-200-close-stall.md`.
                        validation_lag_retries += 1;
                        tracing::warn!(
                            %message, %stale, validation_lag_retries,
                            "submit rejected as missing, but still live in our own tracked \
                             view -- treating as a validation-context lag, retrying unchanged"
                        );
                        let backoff = validation_lag_backoff(validation_lag_retries);
                        crate::sleep::sleep(backoff).await;
                        validation_lag_elapsed += backoff;
                    } else {
                        stale_intent_retries += 1;
                        tracing::warn!(
                            %message, %stale, stale_intent_retries,
                            "submit rejected, dropping stale intent and retrying"
                        );
                        ctx.queue_drop_intent(&stale);
                        if !ctx.queue_has_staged() {
                            // The dropped intent was the only thing staged -- the race that
                            // staled it already resolved everything this call meant to do.
                            return Err(Error::NothingStaged);
                        }
                        crate::sleep::sleep(STALE_INTENT_BACKOFF).await;
                    }
                } else if too_early_retries < 10
                    && let Some(wait) = too_early_wait(&message)
                {
                    too_early_retries += 1;
                    tracing::warn!(%message, ?wait, too_early_retries, "submit rejected, waiting and retrying");
                    crate::sleep::sleep(wait).await;
                } else if is_size_rejection(&message)
                    && ctx.queue_build_config().max_tx_size > 1
                    && ctx.queue_has_staged()
                {
                    // Shrinking the budget and re-picking (next loop iteration) drops
                    // whichever candidate is least urgent -- an Open, or (absent any) the
                    // lowest-priority Will -- per `Queue::pick`'s own shared ranking
                    // (`will_priority`/`OPEN_PRIORITY`). Gating this on Opens alone would
                    // leave a Wills-only batch with no recovery from a real chain rejection.
                    let mut config = ctx.queue_build_config().clone();
                    let next_max = back_off(config.max_tx_size, &message);
                    tracing::warn!(
                        %message,
                        previous_max = config.max_tx_size,
                        next_max,
                        "submit rejected, backing off and retrying"
                    );
                    config.max_tx_size = next_max;
                    ctx.queue_set_build_config(config);
                } else {
                    return Err(Error::Wallet(message));
                }
            }
        }
    };

    // Everything above fired without waiting; now follow them all to resolution (the
    // `Mule` resubmits, observes and applies its `Policy`). Deliberately no
    // finalize/rollback unless a tx positively landed: otherwise landing is unknown, not
    // false -- left in flight.
    for (id, resolution) in wallet.await_resolved(&in_flight).await {
        match resolution {
            Resolution::Landed => {
                ctx.queue_finalize(id);
            }
            other => {
                return Err(Error::Wallet(format!("tx {id} did not land: {other:?}")));
            }
        }
    }
    Ok(hash)
}

/// `attempt` is now the same unit (bytes) as the rejection's own
/// `supplied`/`expected` -- a `MaxTxSizeUTxO` rejection names the
/// real protocol ceiling directly (`expected`), so it's trusted
/// outright (with a small safety margin) rather than scaled
/// proportionally against the previous attempt the way a flat
/// Opens-count cap once had to be.
fn back_off(attempt: usize, message: &str) -> usize {
    if let Some((supplied, expected)) = parse_max_tx_size_mismatch(message)
        && expected < supplied
    {
        let margined = (expected as u128 * 95 / 100) as usize;
        return margined.clamp(1, attempt.saturating_sub(1).max(1));
    }
    (attempt / 2).max(1)
}

use subbit_floe::parse_u64_after;

/// A rejection's missing input, as a `cardano_sdk::Input`.
fn missing_input(message: &str) -> Option<cardano_sdk::Input> {
    parse_missing_input(message).map(|r| subbit_floe::out_ref_to_input(&r))
}

/// Two known rejection wordings for the same `MaxTxSizeUTxO` mismatch --
/// `supplied: N, expected: N` and amaru's own `provided N bytes, maximum N bytes`
/// (confirmed live against preprod; the one `back_off`'s own smart-shrink actually
/// needs to recognize, or it falls back to blind halving on every real rejection).
fn parse_max_tx_size_mismatch(message: &str) -> Option<(u64, u64)> {
    if let (Some(supplied), Some(expected)) = (
        parse_u64_after(message, "supplied: "),
        parse_u64_after(message, "expected: "),
    ) {
        return Some((supplied, expected));
    }
    Some((
        parse_u64_after(message, "provided ")?,
        parse_u64_after(message, "maximum ")?,
    ))
}

/// A rejection that shrinking the batch can actually cure: the tx itself was too
/// big, or its scripts overran the per-tx ExUnits budget. Anything else (validity
/// interval, bad inputs, script failure) is not fixed by picking less.
fn is_size_rejection(message: &str) -> bool {
    parse_max_tx_size_mismatch(message).is_some()
        || message.contains("MaxTxSize")
        || message.contains("ExUnits")
        || message.contains("OutOfEx")
}

/// How long to wait for a validity interval whose lower bound is still ahead of the
/// chain. `None` if the interval isn't simply early: an upper bound at or below the
/// lower bound (two wills with disjoint windows), or already behind the chain, can never
/// become valid by waiting.
fn too_early_wait(message: &str) -> Option<Duration> {
    let current = parse_u64_after(message, "current slot ")?;
    let needed = parse_u64_after(message, "validity interval [")?;
    if needed <= current {
        return None;
    }
    let upper = message
        .find("validity interval [")
        .and_then(|start| message[start..].find(", ").map(|i| start + i + 2))
        .and_then(|start| parse_u64_after(&message[start..], ""));
    if upper.is_some_and(|upper| upper <= needed) {
        return None;
    }
    Some(Duration::from_secs(needed - current + 5))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn back_off_trusts_the_reported_ceiling_directly() {
        let message = "MaxTxSizeUTxO Mismatch {supplied: 20000, expected: 16384}";
        assert_eq!(back_off(16_384, message), 15_564);
    }

    /// amaru's own wording for the exact same rejection -- confirmed live against
    /// preprod -- which `parse_max_tx_size_mismatch`'s original pattern never matched,
    /// silently falling back to blind halving on every real rejection.
    #[test]
    fn back_off_recognizes_amarus_own_wording() {
        let message = "transaction too large: provided 16500 bytes, maximum 16384 bytes";
        assert_eq!(back_off(16_384, message), 15_564);
    }

    #[test]
    fn back_off_halves_on_an_unrecognized_rejection() {
        let message = "some other ledger rejection";
        assert_eq!(back_off(40, message), 20);
    }

    #[test]
    fn validation_lag_backoff_doubles_then_caps() {
        assert_eq!(validation_lag_backoff(0), Duration::from_secs(3));
        assert_eq!(validation_lag_backoff(1), Duration::from_secs(6));
        assert_eq!(validation_lag_backoff(2), Duration::from_secs(12));
        assert_eq!(validation_lag_backoff(3), VALIDATION_LAG_BACKOFF_CAP);
        assert_eq!(validation_lag_backoff(10), VALIDATION_LAG_BACKOFF_CAP);
    }

    #[test]
    fn missing_input_budget_tracks_only_its_own_budget() {
        // A lag retry stays open past MAX_STALE_INTENT_RETRIES as long as its own
        // elapsed-time budget has headroom -- the unrelated stale-intent counter
        // (never incremented on this path) must not gate it either way.
        assert!(missing_input_budget_ok(
            true,
            MAX_STALE_INTENT_RETRIES,
            VALIDATION_LAG_GIVE_UP_AFTER - Duration::from_secs(1)
        ));
        // ...but it must stop once its own budget is exhausted, even though the
        // stale-intent counter sits at zero -- this is exactly the bug an `||` of
        // the two unrelated budgets would miss.
        assert!(!missing_input_budget_ok(
            true,
            0,
            VALIDATION_LAG_GIVE_UP_AFTER
        ));
        // Symmetric for the stale-intent path against the lag budget.
        assert!(missing_input_budget_ok(
            false,
            MAX_STALE_INTENT_RETRIES - 1,
            VALIDATION_LAG_GIVE_UP_AFTER
        ));
        assert!(!missing_input_budget_ok(
            false,
            MAX_STALE_INTENT_RETRIES,
            Duration::ZERO
        ));
    }

    #[test]
    fn missing_input_parses_hash_and_index() {
        let hash_hex = "11".repeat(32);
        let message = format!(
            "bad inputs UTxO: transaction input or reference input: {hash_hex}#3 is missing"
        );
        let input = missing_input(&message).expect("should parse");
        assert_eq!(input.output_index(), 3);
    }

    #[test]
    fn too_early_wait_adds_five_second_buffer() {
        let message = "current slot 100 not within transaction validity interval [140, +\u{221e})";
        assert_eq!(too_early_wait(message), Some(Duration::from_secs(45)));
    }

    #[test]
    fn too_early_wait_still_waits_on_a_finite_but_feasible_upper() {
        let message = "current slot 100 not within transaction validity interval [140, 200)";
        assert_eq!(too_early_wait(message), Some(Duration::from_secs(45)));
    }

    /// Observed live: a `Close`'s upper batched with an `Elapse`'s later lower.
    #[test]
    fn too_early_wait_refuses_an_inverted_interval() {
        let message = "current slot 138813459 not within transaction validity interval [138813793, 138813643)";
        assert_eq!(too_early_wait(message), None);
    }

    #[test]
    fn too_early_wait_refuses_an_expired_interval() {
        let message = "current slot 138813746 not within transaction validity interval [-\u{221e}, 138813643)";
        assert_eq!(too_early_wait(message), None);
    }

    #[test]
    fn only_size_rejections_shrink_the_batch() {
        assert!(is_size_rejection(
            "transaction too large: provided 16500 bytes, maximum 16384 bytes"
        ));
        assert!(is_size_rejection(
            "MaxTxSizeUTxO Mismatch {supplied: 20000, expected: 16384}"
        ));
        assert!(is_size_rejection("ExUnitsTooBigUTxO"));
        assert!(!is_size_rejection(
            "current slot 138813746 not within transaction validity interval [-\u{221e}, 138813643)"
        ));
        assert!(!is_size_rejection("some other ledger rejection"));
    }
}
