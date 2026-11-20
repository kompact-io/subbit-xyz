//! Consumer-side L1 actions via `subbit_console::Ctx` + `submit`/`upload_reference_script`/
//! `send_payment` over a `subbit_wallet::Embedded` wallet.

use anyhow::Context;
use subbit_console::{Ctx, SigningKeyHex, Status};
use subbit_core::Hash28;
use subbit_tx::{
    VALIDATOR,
    step::{Can, Want},
};
use subbit_wallet::{Clock, Embedded, Mule, Policy, Resolution};

type Backend = floe_client::grpc::Client;

/// A wallet whose submissions are tracked to landing. Canary is not latency-sensitive, so
/// it uses the patient policy.
type TrackedWallet = Mule<Embedded<Backend>, Backend>;

async fn tracked(
    floe_endpoint: &str,
    signing_key: cardano_sdk::SigningKey,
    network_id: cardano_sdk::NetworkId,
) -> anyhow::Result<TrackedWallet> {
    let wallet = Embedded::new(
        Backend::connect(floe_endpoint).await?,
        signing_key,
        network_id,
        None,
    );
    Ok(Mule::new(
        wallet,
        Backend::connect(floe_endpoint).await?,
        Policy::PATIENT,
        Clock::tokio(),
    ))
}

/// Collapses a credential (key or script) to its raw hash bytes.
fn credential_hash28(credential: &cardano_sdk::Credential) -> [u8; 28] {
    <[u8; 28]>::from(credential.select(|h| h, |h| h))
}

/// The tuning knobs `Chain` carries; defaults are `config::Config`'s own.
#[derive(Debug, Clone, Copy)]
pub struct Settings {
    /// Per-attempt bound inside `retry_transient!`; must stay well under
    /// `discovery_give_up_after`.
    pub discovery_call_timeout: std::time::Duration,
    /// Total elapsed time `retry_transient!` retries one discovery call before giving up.
    pub discovery_give_up_after: std::time::Duration,
    pub reclaim_max_inputs_per_tx: usize,
    pub reclaim_margin_lovelace: u64,
}

/// Caps the doubling backoff below -- uncapped, a few doublings would eat the whole
/// `discovery_give_up_after` budget sleeping rather than retrying.
const DISCOVERY_BACKOFF_CAP: std::time::Duration = std::time::Duration::from_secs(20);

/// `$call` is an *un-awaited* future: this macro awaits it inside a
/// `tokio::time::timeout`, so a hang gets the same retry/backoff as an `Err` -- without
/// this, `Chain::refresh` could hang indefinitely (confirmed live: ~20min, no output).
/// Budgeted by elapsed time (`$give_up_after`), not attempt count: duration of a lag has
/// no relation to how many iterations a backoff curve produces in that time.
macro_rules! retry_transient {
    ($call_timeout:expr, $give_up_after:expr, $call:expr) => {{
        let call_timeout: std::time::Duration = $call_timeout;
        let give_up_after: std::time::Duration = $give_up_after;
        let started = std::time::Instant::now();
        let mut delay = std::time::Duration::from_secs(2);
        loop {
            match tokio::time::timeout(call_timeout, $call).await {
                Ok(Ok(value)) => break value,
                Ok(Err(e)) if started.elapsed() < give_up_after => {
                    tracing::warn!(
                        error = %e, elapsed = ?started.elapsed(), ?give_up_after, ?delay,
                        "transient discovery error, retrying"
                    );
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(DISCOVERY_BACKOFF_CAP);
                }
                Ok(Err(e)) => return Err(e.into()),
                Err(_) if started.elapsed() < give_up_after => {
                    tracing::warn!(
                        ?call_timeout, elapsed = ?started.elapsed(), ?give_up_after, ?delay,
                        "discovery call hung, retrying"
                    );
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(DISCOVERY_BACKOFF_CAP);
                }
                Err(_) => {
                    return Err(anyhow::anyhow!(
                        "discovery call kept hanging past {call_timeout:?} for the whole \
                         {give_up_after:?} retry budget"
                    ));
                }
            }
        }
    }};
}

/// Which keyring namespace `Chain::register` flags an identity under --
/// `Consumer` for every consumer (and the claim wallet, which
/// only ever needs to sign its own fuel inputs), `Provider` for the one
/// provider identity, so `Chain::stage_settle`'s admin Will can actually
/// find a local key covering its required signer.
pub enum Role {
    Consumer,
    Provider,
}

pub struct Chain {
    ctx: Ctx,
    wallet: TrackedWallet,
    /// The funding wallet's own payment credential, kept as a `kind::Shelley` address.
    funding_credential: cardano_sdk::Credential,
    discovery: Backend,
    network: &'static str,
    network_id: cardano_sdk::NetworkId,
    settings: Settings,
}

impl Chain {
    /// Connects to `floe_endpoint` and uploads a reference script if none is tracked yet.
    pub async fn build_preprod(
        floe_endpoint: String,
        signing_key: [u8; 32],
        settings: Settings,
    ) -> anyhow::Result<Self> {
        let network_id = cardano_sdk::NetworkId::from(cardano_sdk::Network::Preprod);
        let signing_key_typed = cardano_sdk::SigningKey::from(signing_key);
        let funding_credential =
            subbit_wallet::wallet::embedded::credential_of(signing_key_typed.to_verification_key());
        let wallet = tracked(&floe_endpoint, signing_key_typed, network_id).await?;
        let discovery = Backend::connect(&floe_endpoint).await?;
        let mut chain = Self {
            ctx: Ctx::default(),
            wallet,
            funding_credential,
            discovery,
            network: "preprod",
            network_id,
            settings,
        };
        chain.refresh().await?;
        if chain.ctx.queue_reference_utxo().is_none() {
            println!("canary: uploading subbit validator as a reference script");
            let hash =
                subbit_console::upload_reference_script(&mut chain.wallet, chain.network, None)
                    .await?;
            chain.wait_for_landing(hash).await?;
            chain.refresh().await?;
            anyhow::ensure!(
                chain.ctx.queue_reference_utxo().is_some(),
                "reference script upload confirmed but still isn't recognized -- check \
                 VALIDATOR.hash matches what was actually uploaded"
            );
        }
        Ok(chain)
    }

    /// Registers `seed`'s derived identity as a keyring entry under `label`, flagged
    /// `is_consumer` or `is_provider` per `role` -- never both, since no canary identity is
    /// ever genuinely both at once.
    pub fn register(
        &mut self,
        label: impl Into<String>,
        seed: [u8; 32],
        role: Role,
    ) -> anyhow::Result<()> {
        let (is_consumer, is_provider) = match role {
            Role::Consumer => (true, false),
            Role::Provider => (false, true),
        };
        self.ctx
            .keyring_add(
                label.into(),
                SigningKeyHex::from(seed),
                is_consumer,
                false,
                is_provider,
            )
            .map_err(|e| anyhow::anyhow!("{e}"))
    }

    /// Admin-only: stages a `Settle` for `keytag` using an already-signed `iou` -- the one
    /// chain action canary performs directly as the provider, rather than via the spawned
    /// `subbit-claim`. Used by `tidy`'s own sweep, which can't rely on `subbit-claim`/
    /// `subbit-gate`'s IOU record (ephemeral, per-run -- see `simplify.md`) once those
    /// processes have already exited. Submitting is the caller's job, same as `want`/`flush`.
    pub fn stage_settle(&mut self, keytag: &str, iou: subbit_core::Iou) -> anyhow::Result<()> {
        self.ctx
            .settle(keytag, None, iou.amount(), *iou.signature())
            .map(|_| ())
            .map_err(|e| anyhow::anyhow!("{e}"))
    }

    /// Re-reads the validator address's live txos, plus the funding wallet's own reference-script utxo.
    #[tracing::instrument(skip(self), err(Debug))]
    pub async fn refresh(&mut self) -> anyhow::Result<()> {
        let pay_hash: [u8; 28] = <[u8; 28]>::from(VALIDATOR.hash);
        let call_timeout = self.settings.discovery_call_timeout;
        let give_up_after = self.settings.discovery_give_up_after;
        let items = retry_transient!(
            call_timeout,
            give_up_after,
            subbit_floe::search_live(&mut self.discovery, pay_hash, None)
        );
        self.ctx.queue_refresh_txos(self.network, items);

        let funding_pay_hash = credential_hash28(&self.funding_credential);
        let funding_utxos = retry_transient!(
            call_timeout,
            give_up_after,
            subbit_floe::search_live(&mut self.discovery, funding_pay_hash, None)
        );
        match funding_utxos
            .into_iter()
            .find(|u| u.output.script.is_some())
        {
            Some(utxo) => self
                .ctx
                .queue_set_reference_utxo(utxo)
                .map_err(|e| anyhow::anyhow!("{e}"))?,
            None => self.ctx.queue_clear_reference_utxo(),
        }
        Ok(())
    }

    /// Every txo currently known at the validator address.
    pub fn channels(&self) -> &std::collections::BTreeMap<cardano_sdk::Input, subbit_tx::Channel> {
        self.ctx.queue_txos()
    }

    pub fn network_id(&self) -> cardano_sdk::NetworkId {
        self.network_id
    }

    /// The main funding wallet's own `kind::Shelley`-typed address.
    pub fn change_address_shelley(
        &self,
    ) -> cardano_sdk::Address<cardano_sdk::address::kind::Shelley> {
        cardano_sdk::Address::new(self.network_id, self.funding_credential.clone())
    }

    /// One-off plain payment from the main funding wallet.
    pub async fn fund_address(
        &mut self,
        address: cardano_sdk::Address<cardano_sdk::address::kind::Any>,
        lovelace: u64,
    ) -> anyhow::Result<cardano_sdk::Hash<32>> {
        let hash =
            subbit_console::send_payment(&mut self.wallet, self.network, address, lovelace).await?;
        self.wait_for_landing(hash).await?;
        Ok(hash)
    }

    /// `fund_address`'s reverse: sweeps whatever lovelace `wallet_seed`'s own address
    /// currently holds back into the main funding wallet, signed by `wallet_seed` itself
    /// (`Chain`'s own wallet has no spending authority over it). Opens a fresh connection to
    /// `floe_endpoint` to build that one-off signer -- `Chain`'s own `wallet`/`discovery`
    /// connections are tied to its own signing key. Batches across as many transactions as
    /// it takes (`Settings::reclaim_max_inputs_per_tx` utxos at a time) -- a long-running deployment's claim
    /// wallet can easily accumulate far more utxos (one change output per Sub/Settle batch)
    /// than fit in a single tx. Returns how many sweep transactions it took, `0` if there
    /// was nothing worth reclaiming.
    pub async fn reclaim_wallet(
        &mut self,
        floe_endpoint: &str,
        wallet_seed: [u8; 32],
    ) -> anyhow::Result<usize> {
        let signing_key = cardano_sdk::SigningKey::from(wallet_seed);
        let mut wallet = tracked(floe_endpoint, signing_key, self.network_id).await?;
        let target = self.change_address_shelley().into();
        Ok(subbit_console::sweep(
            &mut wallet,
            self.network,
            target,
            self.settings.reclaim_max_inputs_per_tx,
            self.settings.reclaim_margin_lovelace,
        )
        .await?)
    }

    /// Every channel currently known, as seen by `can_for_consumer`/`index`
    /// below -- computed once per call so a caller scanning many consumers (`check`,
    /// `open_pending`, `run_until_done`'s own round loop) doesn't recompute the whole
    /// dashboard (which re-derives `is_mine` against every registered consumer/iou-key)
    /// once per consumer. That used to make those scans O(consumers^2 * channels);
    /// computing it once up front and filtering the same `Vec` per consumer is
    /// O(consumers * channels).
    pub fn dashboard(&self) -> Vec<Status> {
        self.ctx.dashboard()
    }

    /// The one channel matching `(iou_key, tag, consumer)` exactly, within an
    /// already-fetched `dashboard` (see `Self::dashboard`).
    pub fn can_for_consumer(
        dashboard: &[Status],
        iou_key: &subbit_core::VerifyingKey,
        tag: &[u8],
        consumer: &Hash28,
    ) -> anyhow::Result<Option<(cardano_sdk::Input, Vec<Can>)>> {
        let matches: Vec<_> = dashboard
            .iter()
            .filter(|s| {
                s.constants.iou_key() == iou_key
                    && s.constants.tag().as_ref() == tag
                    && s.constants.consumer() == consumer
            })
            .collect();
        match matches.len() {
            0 => Ok(None),
            1 => Ok(Some((matches[0].input.clone(), matches[0].can.clone()))),
            _ => anyhow::bail!("more than one channel matches this exact (iou_key, tag, consumer)"),
        }
    }

    /// `dashboard` rows grouped by channel identity (`Constants::keytag`), so a
    /// consumer finds its channel(s) without scanning. More than one only for `tidy`.
    pub fn index(dashboard: &[Status]) -> std::collections::HashMap<String, Vec<&Status>> {
        let mut by_keytag: std::collections::HashMap<String, Vec<&Status>> = Default::default();
        for s in dashboard {
            by_keytag.entry(s.constants.keytag()).or_default().push(s);
        }
        by_keytag
    }

    /// Stages `want` against `input` -- `true` if it was accepted.
    pub fn want(&mut self, input: cardano_sdk::Input, want: Want) -> bool {
        self.ctx.queue_propose(input, want).is_ok()
    }

    /// Stages `want` against whichever utxo currently backs the channel
    /// identified by `keytag` -- re-resolved fresh at pick time, robust to
    /// that channel's own utxo moving underneath it between this round's
    /// `refresh` and this flush/submit (e.g. a concurrent `subbit-claim`
    /// Sub/Settle landing on the same channel). `true` if accepted.
    pub fn want_by_id(&mut self, keytag: impl Into<String>, want: Want) -> bool {
        self.ctx.queue_propose_by_id(keytag, want).is_ok()
    }

    /// Submits every currently staged Open/Will, batched/retried, then refreshes.
    pub async fn flush(&mut self) -> anyhow::Result<()> {
        if !self.ctx.queue_has_staged() {
            return Ok(());
        }
        // Snapshot what this flush is about to target *before* `submit` consumes/rolls
        // back the queue -- a Will's existing channel input, or (for an Open) the
        // consumer identity its new channel would be keyed by, since there's no input
        // to pin on yet. `submit`'s own internal landing wait only ever watches the one
        // hash it itself submitted -- it has no way to notice a genuinely contending tx
        // (for a Will: most likely `subbit-claim`'s own concurrent `Sub`/`Settle` on the
        // same channel, expected to happen, not a bug to prevent; for an Open: this
        // flush's own earlier sub-tx in the same batch, since `submit`'s drain loop
        // fires several sub-txs back-to-back before waiting on any of them) landing the
        // *effect* under a different hash entirely. `subbit-claim` already handles this
        // for its own submissions via `subbit_wallet::Mule`'s dead-input detection
        // (`packages/claim/src/pending.rs`) -- this mirrors that: report, drop the now-
        // stale intent (nothing more to do -- `submit` already rolled back its own
        // attempt on error), and let the *next* flush's fresh `refresh`/`want` re-pick
        // and resubmit, rather than treating "my tx didn't land under its own hash" as
        // proof the operation never happened.
        let targeted_channel_inputs: std::collections::BTreeSet<cardano_sdk::Input> =
            self.ctx.queue_wills().keys().cloned().collect();
        let targeted_opens: Vec<(String, subbit_core::VerifyingKey, subbit_core::Tag, Hash28)> =
            self.ctx
                .queue_opens()
                .iter()
                .map(|(keytag, open)| {
                    let c = open.channel().constants();
                    (keytag.clone(), *c.iou_key(), c.tag().clone(), *c.consumer())
                })
                .collect();
        // `NothingStaged` can surface *mid-submit* too, not just from the empty-queue
        // check above: a staged want can turn out stale (its channel moved under it,
        // racing a concurrent step) and get dropped once `submit` is already underway,
        // leaving nothing left to actually send. That's the race resolving itself, not
        // a failure -- same as the precondition above, just discovered later.
        if let Err(e) = subbit_console::submit(&mut self.wallet, &mut self.ctx).await
            && !matches!(e, subbit_console::Error::NothingStaged)
        {
            self.refresh()
                .await
                .context("refreshing to check for contention after a lifecycle-step error")?;
            let live = self.channels();
            let contended: Vec<cardano_sdk::Input> = targeted_channel_inputs
                .iter()
                .filter(|i| !live.contains_key(i))
                .cloned()
                .collect();
            let dashboard = self.dashboard();
            let landed_opens: Vec<String> = targeted_opens
                .iter()
                .filter(|(_, iou_key, tag, consumer)| {
                    Self::can_for_consumer(&dashboard, iou_key, tag.as_ref(), consumer)
                        .ok()
                        .flatten()
                        .is_some()
                })
                .map(|(keytag, ..)| keytag.clone())
                .collect();
            if contended.is_empty() && landed_opens.is_empty() {
                return Err(e.into());
            }
            println!(
                "canary: a lifecycle step didn't confirm landing under its own tx, but \
                     {}/{} targeted channel input(s) were already spent by something else, and \
                     {}/{} targeted Open(s) already exist on-chain under some other tx \
                     (most likely this flush's own earlier sub-tx, or subbit-claim's own \
                     concurrent activity) -- treating this step's effect as resolved rather \
                     than erroring ({e:#})",
                contended.len(),
                targeted_channel_inputs.len(),
                landed_opens.len(),
                targeted_opens.len(),
            );
            // `submit` errored out before ever calling `ctx.queue_finalize` for this
            // attempt, so these wants/opens are still sitting in the queue, now stale
            // (their own input is confirmed gone, or the channel they'd create already
            // exists). Left alone, the *next* `flush` would re-pick them and
            // `Queue::pick`/`build` would legitimately find nothing eligible, or try to
            // open a channel that already exists -- drop them explicitly, same as
            // `submit`'s own stale-intent-drop branch does for a rejection caught before
            // the landing wait.
            for input in &contended {
                self.ctx.queue_drop_intent(input);
            }
            for keytag in &landed_opens {
                self.ctx.queue_drop_open(keytag);
            }
        }
        self.refresh().await
    }

    /// Stages an `Open` of `amount`; submitted by the next `flush`. Staging the same
    /// channel again just replaces it.
    pub fn stage_open(&mut self, constants: &subbit_l1_dto::Constants, amount: u64) {
        self.ctx.queue_add_open(
            constants.tag().clone(),
            constants.asset().clone(),
            *constants.iou_key(),
            *constants.consumer(),
            *constants.provider(),
            *constants.close_period(),
            None,
            amount,
        );
    }

    /// Follows `hash` to resolution; anything but landing is an error.
    async fn wait_for_landing(&mut self, hash: cardano_sdk::Hash<32>) -> anyhow::Result<()> {
        match self.wallet.await_resolved(&[hash]).await.as_slice() {
            [(_, Resolution::Landed)] => Ok(()),
            other => anyhow::bail!("tx {hash} did not land: {other:?}"),
        }
    }
}
