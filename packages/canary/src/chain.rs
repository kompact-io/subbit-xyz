//! Consumer-side L1 actions via `subbit_console::Ctx` + `submit`/`upload_reference_script`/
//! `send_payment` over a `subbit_wallet::Embedded` wallet.

use subbit_console::{Ctx, SigningKeyHex, Status};
use subbit_tx::{VALIDATOR, step::Want};
use subbit_wallet::{Clock, Embedded, Mule, Policy, Resolution};

type Backend = floe_client::grpc::Client;

/// Tracked to landing under `Policy::DEFAULT`, like every other caller.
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

fn credential_hash28(credential: &cardano_sdk::Credential) -> [u8; 28] {
    <[u8; 28]>::from(credential.select(|h| h, |h| h))
}

/// Defaults are `config::Scenario`'s.
#[derive(Debug, Clone, Copy)]
pub struct Settings {
    /// Must stay well under `discovery_give_up_after`.
    pub discovery_call_timeout: std::time::Duration,
    pub discovery_give_up_after: std::time::Duration,
    pub max_in_flight: usize,
}

/// Uncapped, a few doublings would spend the whole `discovery_give_up_after` budget asleep.
const DISCOVERY_BACKOFF_CAP: std::time::Duration = std::time::Duration::from_secs(20);

/// `$call` is an un-awaited future, awaited under `tokio::time::timeout` so a hang gets the
/// same retry/backoff as an `Err` (a hang once stalled a run ~20min). Budgeted by elapsed
/// time, not attempts: how long a call hangs is unrelated to a backoff curve's iterations.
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
                        error = format!("{e:#}"),
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        give_up_after_ms = give_up_after.as_millis() as u64,
                        delay_ms = delay.as_millis() as u64,
                        "discovery_retrying"
                    );
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(DISCOVERY_BACKOFF_CAP);
                }
                Ok(Err(e)) => return Err(e.into()),
                Err(_) if started.elapsed() < give_up_after => {
                    tracing::warn!(
                        call_timeout_ms = call_timeout.as_millis() as u64,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        give_up_after_ms = give_up_after.as_millis() as u64,
                        delay_ms = delay.as_millis() as u64,
                        "discovery_hung"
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
    /// Kept as a `kind::Shelley` address.
    funding_credential: cardano_sdk::Credential,
    discovery: Backend,
    /// The console's name for it (`Ctx` config).
    network: String,
    parameters: subbit_tx::NetworkParameters,
    settings: Settings,
    /// See [`Chain::mirror_store`].
    store_mirror: Option<StoreMirror>,
    /// The funding wallet as of the last `refresh`.
    funds: Funds,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Funds {
    pub lovelace: u64,
    pub utxos: usize,
}

pub struct StoreMirror {
    pub path: std::path::PathBuf,
    pub floe_url: String,
}

impl Chain {
    /// Connects to `floe_endpoint`, which serves `network`, and uploads a reference script if
    /// none is tracked yet.
    pub async fn build(
        network: subbit_l2_dto::Network,
        devnet_profile: Option<&std::path::Path>,
        floe_endpoint: String,
        signing_key: [u8; 32],
        settings: Settings,
    ) -> anyhow::Result<Self> {
        let mut ctx = Ctx::default();
        match (network, devnet_profile) {
            (subbit_l2_dto::Network::Devnet, Some(path)) => {
                let profile = subbit_console::Devnet::from_profile_file(path)
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                ctx.config_set_devnet(floe_endpoint.clone(), String::new(), profile);
            }
            (subbit_l2_dto::Network::Devnet, None) => {
                anyhow::bail!("network `devnet` needs `devnet_profile`")
            }
            (_, Some(_)) => anyhow::bail!("`devnet_profile` is only for network `devnet`"),
            (public, None) => ctx
                .config_set_floe(floe_endpoint.clone(), public.to_string())
                .map_err(|e| anyhow::anyhow!("{e}"))?,
        }
        let parameters = ctx
            .config()
            .network_parameters()
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let network = ctx.config().network.clone();
        let network_id = parameters.network_id;
        let signing_key_typed = cardano_sdk::SigningKey::from(signing_key);
        let funding_credential =
            subbit_wallet::wallet::embedded::credential_of(signing_key_typed.to_verification_key());
        let wallet = tracked(&floe_endpoint, signing_key_typed, network_id).await?;
        let discovery = Backend::connect(&floe_endpoint).await?;
        ctx.config_set_max_in_flight(settings.max_in_flight);
        let mut chain = Self {
            ctx,
            wallet,
            funding_credential,
            discovery,
            network,
            parameters,
            settings,
            store_mirror: None,
            funds: Funds::default(),
        };
        chain.refresh().await?;
        if chain.ctx.queue_reference_utxo().is_none() {
            tracing::info!("ref_script_upload");
            let hash =
                subbit_console::upload_reference_script(&mut chain.wallet, &chain.parameters, None)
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

    /// Rewrites the console store to `mirror.path` whenever the keyring or index URL changes, so
    /// subbit-app can load it ("Load test store") and watch the run.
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
            ctx.config_set_floe(mirror.floe_url.clone(), self.network.clone())
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let json = serde_json::to_string(&ctx)?;
            let tmp = mirror.path.with_extension("json.tmp");
            std::fs::write(&tmp, json)?;
            std::fs::rename(&tmp, &mirror.path)?;
            Ok(())
        };
        if let Err(e) = write() {
            tracing::warn!(
                path = %mirror.path.display(),
                error = format!("{e:#}"),
                "store_mirror_failed"
            );
        }
    }

    pub fn register(&mut self, label: impl Into<String>, seed: [u8; 32]) -> anyhow::Result<()> {
        self.ctx
            .keyring_add(label.into(), SigningKeyHex::from(seed), true, false, false)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        self.mirror_store();
        Ok(())
    }

    /// Plus the funding wallet's own reference-script utxo.
    #[tracing::instrument(skip_all)]
    pub async fn refresh(&mut self) -> anyhow::Result<()> {
        let pay_hash: [u8; 28] = <[u8; 28]>::from(VALIDATOR.hash);
        let call_timeout = self.settings.discovery_call_timeout;
        let give_up_after = self.settings.discovery_give_up_after;
        let (items, _) = retry_transient!(
            call_timeout,
            give_up_after,
            floe_client::search_live(&mut self.discovery, pay_hash, None)
        );
        self.ctx.queue_refresh_txos(&self.network, items);
        // A want whose utxo moved or whose channel ended is dead; say so, then forget it.
        let evicted = self.ctx.queue_evict_invalid();
        if !evicted.is_empty() {
            tracing::debug!(count = evicted.len(), "stale_wants_evicted");
        }

        let funding_pay_hash = credential_hash28(&self.funding_credential);
        let (funding_utxos, _) = retry_transient!(
            call_timeout,
            give_up_after,
            floe_client::search_live(&mut self.discovery, funding_pay_hash, None)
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

    pub fn funds(&self) -> Funds {
        self.funds
    }

    pub fn channels(&self) -> &std::collections::BTreeMap<cardano_sdk::Input, subbit_tx::Channel> {
        self.ctx.queue_txos()
    }

    /// Computed once so a caller scanning many consumers filters one `Vec` rather than
    /// re-deriving `is_mine` per consumer (O(consumers² · channels)).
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

    /// `true` if accepted.
    pub fn want(&mut self, input: cardano_sdk::Input, want: Want) -> bool {
        self.ctx.queue_propose(input, want).is_ok()
    }

    /// Re-resolves the utxo backing `keytag`'s channel at pick time, so it survives that utxo
    /// moving before this flush (e.g. a concurrent `subbit-claim` Sub/Settle). `true` if accepted.
    pub fn want_by_id(&mut self, keytag: impl Into<String>, want: Want) -> bool {
        self.ctx.queue_propose_by_id(keytag, want).is_ok()
    }

    /// Submits every currently staged Open/Will and follows each tx until it is final, dead
    /// or refused (`subbit_console::submit`, over the `Ctx`'s one lifecycle), then refreshes.
    pub async fn flush(&mut self) -> anyhow::Result<()> {
        if !self.ctx.queue_has_staged() && !self.ctx.queue_in_flight() {
            return Ok(());
        }
        // `NothingStaged` means nothing went final this flush: what is staged waits on a later
        // view (a concurrent `subbit-claim` step moved its channel). Not a failure; whether a tx
        // can still land is the lifecycle's call.
        let clock = self.wallet.clock().clone();
        match subbit_console::submit(
            self.wallet.wallet_mut(),
            &mut self.discovery,
            &clock,
            &mut self.ctx,
            0,
            &mut |_| {},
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

    pub fn has_staged(&self) -> bool {
        self.ctx.queue_has_staged()
    }

    pub fn staged_opens(&self) -> usize {
        self.ctx.queue_opens().len()
    }

    /// Submitted by the next `flush`; staging the same channel again replaces it.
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

    /// Tops `address` up to `utxos` plain utxos (no datum, script or assets) of at least
    /// `lovelace` each, paying what it is short in one tx from the funding wallet and
    /// waiting for it to land. Returns how many it paid.
    pub async fn fund(
        &mut self,
        address: cardano_sdk::Address<cardano_sdk::address::kind::Shelley>,
        utxos: usize,
        lovelace: u64,
    ) -> anyhow::Result<usize> {
        let pay_hash = <[u8; 28]>::from(address.payment().select(|h| h, |h| h));
        let call_timeout = self.settings.discovery_call_timeout;
        let give_up_after = self.settings.discovery_give_up_after;
        let (live, _) = retry_transient!(
            call_timeout,
            give_up_after,
            floe_client::search_live(&mut self.discovery, pay_hash, None)
        );
        let have = live
            .iter()
            .filter(|u| {
                u.output.datum.is_none()
                    && u.output.script.is_none()
                    && u.output.assets.is_empty()
                    && u.output.coin >= lovelace
            })
            .count();
        let paying = utxos.saturating_sub(have);
        tracing::info!(%address, have, want = utxos, utxo_lovelace = lovelace, paying, "fund");
        if paying == 0 {
            return Ok(0);
        }
        let hash = subbit_console::send_payments(
            &mut self.wallet,
            &self.parameters,
            vec![(address.into(), lovelace); paying],
        )
        .await?;
        self.wait_for_landing(hash).await?;
        Ok(paying)
    }

    /// Follows `hash` to resolution; anything but landing is an error.
    async fn wait_for_landing(&mut self, hash: cardano_sdk::Hash<32>) -> anyhow::Result<()> {
        match self.wallet.await_resolved(&[hash]).await.as_slice() {
            [(_, Resolution::Landed)] => Ok(()),
            [(_, resolution)] => anyhow::bail!("tx {hash} did not land: {resolution}"),
            other => unreachable!("one tx awaited, {} resolutions", other.len()),
        }
    }
}
