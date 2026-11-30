//! Consumer-side L1 actions via `subbit_console::Ctx` + `submit`/`upload_reference_script`/
//! `send_payment` over a `subbit_wallet::Embedded` wallet.

use subbit_console::{Ctx, SigningKeyHex, Status};
use subbit_tx::{VALIDATOR, step::Want};
use subbit_wallet::{Clock, Embedded, Mule, Policy, Resolution};

type Backend = floe_client::grpc::Client;

/// A wallet whose submissions are tracked to landing, under `Policy::DEFAULT` like
/// every other caller.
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
        Policy::DEFAULT,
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
    /// Most of the canary's own txs in the mempool at once.
    pub max_in_flight: usize,
}

/// Caps the doubling backoff below -- uncapped, a few doublings would eat the whole
/// `discovery_give_up_after` budget sleeping rather than retrying.
const DISCOVERY_BACKOFF_CAP: std::time::Duration = std::time::Duration::from_secs(20);

/// `$call` is an *un-awaited* future: this macro awaits it inside a
/// `tokio::time::timeout`, so a hang gets the same retry/backoff as an `Err` -- without
/// this, `Chain::refresh` could hang indefinitely (confirmed live: ~20min, no output).
/// Budgeted by elapsed time (`$give_up_after`), not attempt count: how long a call hangs has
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

pub struct Chain {
    ctx: Ctx,
    wallet: TrackedWallet,
    /// The funding wallet's own payment credential, kept as a `kind::Shelley` address.
    funding_credential: cardano_sdk::Credential,
    discovery: Backend,
    network: &'static str,
    settings: Settings,
    /// See [`Chain::mirror_store`].
    store_mirror: Option<StoreMirror>,
    /// The funding wallet as of the last `refresh`.
    funds: Funds,
}

/// What the funding wallet holds.
#[derive(Debug, Clone, Copy, Default)]
pub struct Funds {
    pub lovelace: u64,
    pub utxos: usize,
}

/// Where, and with which browser-reachable Floe URL, to mirror the console store.
pub struct StoreMirror {
    pub path: std::path::PathBuf,
    /// HTTP Floe URL for the app (the canary itself talks gRPC).
    pub floe_url: String,
}

impl Chain {
    /// Connects to `floe_endpoint`, which serves `network`, and uploads a reference script if
    /// none is tracked yet.
    pub async fn build(
        network: subbit_l2_dto::Network,
        floe_endpoint: String,
        signing_key: [u8; 32],
        settings: Settings,
    ) -> anyhow::Result<Self> {
        let (network, cardano_network) = match network {
            subbit_l2_dto::Network::Mainnet => ("mainnet", cardano_sdk::Network::Mainnet),
            subbit_l2_dto::Network::Preprod => ("preprod", cardano_sdk::Network::Preprod),
            subbit_l2_dto::Network::Preview => ("preview", cardano_sdk::Network::Preview),
        };
        let network_id = cardano_sdk::NetworkId::from(cardano_network);
        let signing_key_typed = cardano_sdk::SigningKey::from(signing_key);
        let funding_credential =
            subbit_wallet::wallet::embedded::credential_of(signing_key_typed.to_verification_key());
        let wallet = tracked(&floe_endpoint, signing_key_typed, network_id).await?;
        let discovery = Backend::connect(&floe_endpoint).await?;
        let mut ctx = Ctx::default();
        ctx.config_set_max_in_flight(settings.max_in_flight);
        let mut chain = Self {
            ctx,
            wallet,
            funding_credential,
            discovery,
            network,
            settings,
            store_mirror: None,
            funds: Funds::default(),
        };
        chain.refresh().await?;
        if chain.ctx.queue_reference_utxo().is_none() {
            tracing::info!("ref_script_upload");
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

    /// Points the consumers' `Ctx` at the provider's index, the same instance the gate
    /// pulls from.
    pub fn set_index_url(&mut self, url: String) {
        self.ctx.config_set_index(url);
        self.mirror_store();
    }

    /// From now on, rewrite the console store to `mirror.path` whenever the keyring or the
    /// index URL changes, so subbit-app can load it ("Load test store") and watch the run.
    pub fn set_store_mirror(&mut self, mirror: StoreMirror) {
        self.store_mirror = Some(mirror);
        self.mirror_store();
    }

    /// Best effort: a failed write only warns, it never stops the run. Holds signing keys in
    /// the clear -- dev only.
    fn mirror_store(&self) {
        let Some(mirror) = &self.store_mirror else {
            return;
        };
        let write = || -> anyhow::Result<()> {
            let mut ctx = self.ctx.clone();
            ctx.config_set_floe(mirror.floe_url.clone(), self.network.to_string())
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let json = serde_json::to_string(&ctx)?;
            let tmp = mirror.path.with_extension("json.tmp");
            std::fs::write(&tmp, json)?;
            std::fs::rename(&tmp, &mirror.path)?;
            Ok(())
        };
        if let Err(e) = write() {
            tracing::warn!(
                "mirroring console store to {}: {e:#}",
                mirror.path.display()
            );
        }
    }

    /// Registers `seed`'s derived identity as a consumer keyring entry under `label`.
    pub fn register(&mut self, label: impl Into<String>, seed: [u8; 32]) -> anyhow::Result<()> {
        self.ctx
            .keyring_add(label.into(), SigningKeyHex::from(seed), true, false, false)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        self.mirror_store();
        Ok(())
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
        // A want whose utxo moved or whose channel ended is dead; say so, then forget it.
        let evicted = self.ctx.queue_evict_invalid();
        if !evicted.is_empty() {
            tracing::debug!(count = evicted.len(), "evicted stale wants after a refresh");
        }

        let funding_pay_hash = credential_hash28(&self.funding_credential);
        let funding_utxos = retry_transient!(
            call_timeout,
            give_up_after,
            subbit_floe::search_live(&mut self.discovery, funding_pay_hash, None)
        );
        self.funds = Funds {
            lovelace: funding_utxos.iter().map(|u| u.output.coin).sum(),
            utxos: funding_utxos.len(),
        };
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

    /// The funding wallet as of the last `refresh`.
    pub fn funds(&self) -> Funds {
        self.funds
    }

    /// Every txo currently known at the validator address.
    pub fn channels(&self) -> &std::collections::BTreeMap<cardano_sdk::Input, subbit_tx::Channel> {
        self.ctx.queue_txos()
    }

    /// Every channel currently known, as seen by `index` below -- computed once per
    /// call so a caller scanning many consumers doesn't recompute the whole
    /// dashboard (which re-derives `is_mine` against every registered consumer/iou-key)
    /// once per consumer. That used to make those scans O(consumers^2 * channels);
    /// computing it once up front and filtering the same `Vec` per consumer is
    /// O(consumers * channels).
    pub fn dashboard(&self) -> Vec<Status> {
        self.ctx.dashboard()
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

    /// Submits every currently staged Open/Will and follows each tx until it is final, dead
    /// or refused (`subbit_console::submit`, over the `Ctx`'s one lifecycle), then refreshes.
    pub async fn flush(&mut self) -> anyhow::Result<()> {
        if !self.ctx.queue_has_staged() && !self.ctx.queue_in_flight() {
            return Ok(());
        }
        // `NothingStaged`: nothing went final this flush. What is staged waits on a later view
        // (a want whose channel a concurrent `subbit-claim` step moved): the race resolving
        // itself, not a failure. Whether a tx can still land is the lifecycle's to decide,
        // from the chain: nothing here second-guesses it.
        let clock = self.wallet.clock().clone();
        match subbit_console::submit(
            self.wallet.wallet_mut(),
            &mut self.discovery,
            &clock,
            &mut self.ctx,
        )
        .await
        {
            Ok(_) | Err(subbit_console::Error::NothingStaged) => {}
            Err(e) => return Err(e.into()),
        }
        self.refresh().await
    }

    /// Our txs seen landing (or rolling back) since the last call.
    pub fn take_landed(&mut self) -> Vec<subbit_console::Landing> {
        self.ctx.take_landed()
    }

    /// Keytags of the channels with a step still in the queue (staged, picked or in
    /// flight), whether staged this round or left over from an earlier flush.
    pub fn pending(&self) -> std::collections::BTreeSet<String> {
        self.ctx.queue_pending_keytags()
    }

    /// Anything left in the queue for the next `flush` to submit.
    pub fn has_staged(&self) -> bool {
        self.ctx.queue_has_staged()
    }

    /// `Open`s waiting in the queue.
    pub fn staged_opens(&self) -> usize {
        self.ctx.queue_opens().len()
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
