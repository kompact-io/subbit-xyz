use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use anyhow::Context;
use cardano_sdk::{Address, Hash, Input, Output, SigningKey, address::kind};
use clap::{Parser, Subcommand};
use subbit_tx::{
    Bounds, NetworkParameters,
    queue::{BuildConfig, BuildError, Queue},
};
use subbit_wallet::{Clock, Embedded, Event, Mule, Policy, Resolution, Wallet};
use tokio::time::{Duration as TokioDuration, interval};
use tracing::{debug, info, warn};

use subbit_claim::client::Client;
use subbit_claim::config::Config;
use subbit_claim::decide::{self, DecisionConfig};
use subbit_claim::floe;
use subbit_claim::keyring::Keyring;
use subbit_claim::keytag::is_ours;
use subbit_claim::metrics::{Metrics, Rebroadcast};

type FloeClient = floe_client::grpc::Client;

type ClaimMule = Mule<Embedded<FloeClient>, FloeClient>;

#[derive(Parser)]
#[command(
    name = "subbit-claim",
    about = "Provider tx service: Sub/Settle against this provider's own channels",
    version = subbit_build_info::version_line!(),
)]
struct Cli {
    #[command(flatten)]
    config: subbit_config::Args,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write a demo config (TOML) to start from
    Init,
    /// Run the claiming poller
    Run,
}

fn now() -> subbit_core::Instant {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock before unix epoch")
        .as_millis() as u64;
    subbit_core::Instant::from_millis(ms)
}

/// Why a tick stopped before deciding. Each is a `warn` and a retry
/// next tick; readiness goes 503 once they persist past two poll
/// intervals. Failures inside the batch loop are not tick failures:
/// the tick did its job, one batch did not go out.
#[derive(Debug, thiserror::Error)]
enum TickError {
    #[error("searching Floe: {0}")]
    Search(anyhow::Error),
    #[error("fetching channel summaries: {0}")]
    Summaries(#[from] subbit_claim::client::Error),
    #[error("reference utxo rejected: {0}")]
    RefUtxo(anyhow::Error),
    #[error("staging channel utxos: {0}")]
    Stage(anyhow::Error),
}

struct Claimer {
    floe: FloeClient,
    client: Client,
    keyring: Keyring,
    sub: ClaimMule,
    /// Where change goes, Sub/Settle proceeds included: `Config::change_address`, or
    /// this service's own wallet.
    change_address: Address<kind::Any>,
    /// This service's own wallet, kept topped up with fuel utxos.
    fuel_address: Address<kind::Any>,
    ref_script: (Input, Output),
    network_parameters: NetworkParameters,
    build_config: BuildConfig,
    decision_cfg: DecisionConfig,
    metrics: Arc<Metrics>,
}

impl Claimer {
    #[tracing::instrument(skip(self))]
    async fn tick(&mut self, tick: u64) -> Result<(), TickError> {
        let utxos = floe::search_all(&mut self.floe)
            .await
            .map_err(|e| TickError::Search(e.into()))?;
        let all_channels: BTreeMap<_, _> = utxos
            .iter()
            .filter_map(|utxo| {
                let channel = floe::channel_from_utxo(utxo).ok()?;
                is_ours(channel.constants(), &self.keyring)
                    .then(|| (floe::to_input(&utxo.txo_ref), channel))
            })
            .collect();

        self.follow_in_flight().await;
        self.metrics
            .observe(self.sub.tracker().len(), all_channels.len());

        // Anything an in-flight tx already spends must not be re-proposed
        // until that tx either lands or is dead. (Fuel is left out by the
        // submitter's own `utxos`.)
        let blocked = self.sub.in_flight_inputs();
        let channels: BTreeMap<_, _> = all_channels
            .into_iter()
            .filter(|(input, _)| !blocked.contains(input))
            .collect();

        let summaries = self.client.channel_summaries().await?;

        let wants = decide::decide(&channels, &summaries, &self.decision_cfg, now());
        if wants.is_empty() {
            debug!(pending = self.sub.tracker().len(), "nothing to claim");
            return Ok(());
        }
        info!(
            count = wants.len(),
            pending = self.sub.tracker().len(),
            "submitting claims"
        );

        let channel_outputs: BTreeMap<_, _> = utxos
            .iter()
            .filter_map(|utxo| floe::to_input_output(utxo).ok())
            .filter(|(input, _)| channels.contains_key(input))
            .collect();

        let mut queue = Queue::new(self.network_parameters.clone(), self.build_config.clone());
        queue
            .settings_mut()
            .set_change_address(self.change_address.clone());
        queue
            .settings_mut()
            .set_fuel_address(self.fuel_address.clone());
        queue
            .settings_mut()
            .set_reference_utxo(self.ref_script.0.clone(), self.ref_script.1.clone())
            .map_err(|e| TickError::RefUtxo(e.into()))?;
        queue
            .add_utxos(channel_outputs)
            .map_err(|e| TickError::Stage(e.into()))?;
        for (input, want) in wants {
            self.metrics.proposed(&want);
            if let Err(e) = queue.propose(input.clone(), want) {
                warn!(%input, error = ?e, "a claim candidate no longer validates, skipping it");
            }
        }

        self.submit_batches(&mut queue).await;
        Ok(())
    }

    /// Resubmit what is due and observe what happened to earlier batches. All
    /// of the retry, backoff and dead-detection policy lives in the submitter;
    /// this only turns what it reports into metrics and logs.
    async fn follow_in_flight(&mut self) {
        let report = self.sub.step().await;
        for event in report.events {
            match event {
                Event::Resubmitted(id) => {
                    self.metrics.rebroadcast(Rebroadcast::Ok);
                    info!(%id, "rebroadcast in-flight claim batch");
                }
                Event::AlreadyKnown(id) => {
                    self.metrics.rebroadcast(Rebroadcast::Duplicate);
                    debug!(
                        %id,
                        "rebroadcast rejected as a duplicate -- already landed or still \
                         pending under amaru's own view, backing off"
                    );
                }
                Event::ResubmitFailed {
                    id,
                    rejection,
                    message,
                } => {
                    self.metrics.rebroadcast(Rebroadcast::Err);
                    warn!(
                        %id, ?rejection, %message,
                        "rebroadcasting an in-flight claim batch failed, will retry"
                    );
                }
                Event::ObserveFailed(message) => warn!(
                    %message,
                    "observing in-flight claim batches failed, leaving them pending"
                ),
            }
        }
        self.report_resolved(&report.resolved);
    }

    /// Turns what the submitter resolved into metrics and logs. The one reading of a
    /// [`Resolution`], whether it came from a tick or straight from a submit.
    fn report_resolved(&self, resolved: &[(Hash<32>, Resolution)]) {
        for (id, resolution) in resolved {
            match resolution {
                Resolution::Landed => {
                    self.metrics.landed();
                    info!(%id, "in-flight claim batch confirmed");
                }
                Resolution::Dead { .. } | Resolution::TimedOut => {
                    self.metrics.dead();
                    warn!(
                        %id, ?resolution,
                        "claim batch can no longer land -- one of its inputs (channel or \
                         fuel) was spent by another tx; freeing its inputs for a fresh \
                         attempt"
                    );
                }
                Resolution::Oversize { .. } | Resolution::Refused(_) => {
                    self.metrics.dead();
                    warn!(
                        %id, ?resolution,
                        "claim batch was refused as built; it is staged again next tick"
                    );
                }
                // Backpressure, not a fault: the node's mempool is full. The batch goes
                // back to the queue and this tick submits nothing more.
                Resolution::Busy => info!(
                    %id,
                    "mempool full -- holding this claim batch for a later tick"
                ),
            }
        }
    }

    /// One submitted tx per `Queue::pick` -- drained by its own
    /// measured byte budget (`config.build_config.max_tx_size`), not a
    /// fixed-count chunk -- until nothing more is staged or something
    /// fails. A successful submission is tracked by the submitter rather
    /// than waited on here, so the next tick can keep following it
    /// while also making progress on other channels. Any failure
    /// just warns and stops this tick's batching.
    async fn submit_batches(&mut self, queue: &mut Queue) {
        loop {
            // `subbit-claim` only ever stages `Sub`/`Settle` -- neither looks at `bounds` at
            // all (only `Close`/`Elapse` do, see `Queue::pick`'s own doc), so there's no
            // real window to supply here.
            if let Err(e) = queue.pick(Bounds::default()) {
                if !matches!(e, BuildError::Empty) {
                    warn!(error = ?e, "picking a claim batch failed, will retry next tick");
                }
                break;
            }

            // The submitter leaves out inputs an in-flight batch already spends.
            let fuel: BTreeMap<_, _> = match self.sub.utxos(None).await {
                Ok(utxos) => utxos.unwrap_or_default(),
                Err(e) => {
                    warn!(error = ?e, "refetching fee-wallet utxos failed, will retry next tick");
                    queue.unpick();
                    break;
                }
            };

            let mut built = match queue.build(&fuel) {
                Ok(tx) => tx,
                // Backpressure, not a fault: the wallet's collateral-sized utxo(s) are locked
                // by our own in-flight batches (typically right after a sweep left just one)
                // and come back as change when those land.
                Err(BuildError::NoCollateral { min }) => {
                    info!(
                        min,
                        pending = self.sub.tracker().len(),
                        "no free collateral utxo -- waiting for an in-flight batch to land"
                    );
                    queue.unpick();
                    break;
                }
                Err(e) => {
                    warn!(error = ?e, "building claim batch failed, will retry next tick");
                    queue.unpick();
                    break;
                }
            };
            let id = built.id();

            if let Err(e) = self.keyring.sign(&mut built) {
                warn!(error = ?e, "signing claim batch failed, will retry next tick");
                queue.rollback(id);
                break;
            }
            match self.sub.sign_tx(&built).await {
                Ok((vkey, sig)) => built.add_witness(vkey, sig),
                Err(e) => {
                    warn!(error = ?e, "wallet signing claim batch failed, will retry next tick");
                    queue.rollback(id);
                    break;
                }
            };

            match self.sub.submit(&built).await {
                Ok(submitted) => {
                    // The first attempt is classified like every later one, so it may
                    // already have resolved: a batch that can never land goes back, not
                    // forward.
                    let resolved = self.sub.take_resolved();
                    self.report_resolved(&resolved);
                    if resolved
                        .iter()
                        .any(|(rid, r)| *rid == submitted && !matches!(r, Resolution::Landed))
                    {
                        queue.rollback(id);
                        break;
                    }
                    self.metrics.submitted();
                    info!(%submitted, "claim batch submitted; tracking until it lands");
                    queue.finalize(submitted);
                }
                Err(e) => {
                    warn!(error = ?e, "submitting claim batch failed, will retry next tick");
                    queue.rollback(id);
                    break;
                }
            }
        }
    }
}

/// Readiness: the last completed tick is younger than two poll intervals.
#[derive(Clone)]
struct Ready {
    metrics: Arc<Metrics>,
    max_age: StdDuration,
}

impl subbit_telemetry::Ready for Ready {
    fn ready(&self) -> Result<(), String> {
        self.metrics
            .last_ok
            .check("last completed tick", self.max_age)
    }
}

impl Cli {
    async fn run(self) -> anyhow::Result<()> {
        let sources = self
            .config
            .into_sources(Path::new("./subbit-claim-config.toml"));

        if let Command::Init = self.command {
            Config::write_default(sources.base)?;
            println!("wrote demo config to {}", sources.base.display());
            return Ok(());
        }

        let config: Config = sources.load()?;
        let network_parameters = config.network_parameters();
        let network_id = network_parameters.network_id;

        let wallet_signing_key: SigningKey = config.wallet_key.clone().into();
        let wallet_pay_hash =
            <[u8; 28]>::from(Hash::<28>::new(wallet_signing_key.to_verification_key()));

        let keyring = config.keyring.clone().build();
        anyhow::ensure!(
            !keyring.vkhs().is_empty(),
            "no signing keys configured -- subbit-claim needs at least the provider's own key"
        );

        // Separate connections: the client is `&mut`, and the wallet, the
        // spent-input check and channel search each hold theirs.
        let mut floe = config.floe.connect().await.context("connecting to Floe")?;
        let wallet = Embedded::new(
            config.floe.connect().await.context("connecting to Floe")?,
            wallet_signing_key,
            network_id,
            None,
        );
        let fuel_address = wallet.change_address().await?;
        let change_address = config
            .change_address
            .clone()
            .map(Into::into)
            .unwrap_or_else(|| fuel_address.clone());
        let sub = Mule::new(
            wallet,
            config.floe.connect().await.context("connecting to Floe")?,
            Policy::service(StdDuration::from_secs(config.wait_interval_secs)),
            Clock::tokio(),
        );

        let host_pay_hash = match &config.ref_script_host {
            Some(host) => <[u8; 28]>::from(host.payment().select(|h| h, |h| h)),
            None => wallet_pay_hash,
        };
        let ref_script = floe::find_ref_script(&mut floe, host_pay_hash)
            .await
            .context("looking up subbit validator reference script")?
            .context(
                "no subbit validator reference script tracked yet -- upload one first (e.g. via subbit-cli)",
            )?;

        let metrics = Arc::new(Metrics::default());
        let poll_interval = StdDuration::from_secs(config.poll_interval_secs);
        if let Some(telemetry) = &config.telemetry {
            let listen = telemetry
                .listen
                .parse()
                .map_err(|e| anyhow::anyhow!("telemetry.listen {:?}: {e}", telemetry.listen))?;
            let ready = Ready {
                metrics: Arc::clone(&metrics),
                max_age: poll_interval * 2,
            };
            let render_metrics = Arc::clone(&metrics);
            let router = subbit_telemetry::health_router(ready, subbit_build_info::version_line!())
                .merge(subbit_telemetry::metrics_router(move || {
                    render_metrics.render()
                }));
            tokio::spawn(async move {
                if let Err(e) = subbit_telemetry::serve(listen, router).await {
                    tracing::error!(error = %e, "telemetry listener exited");
                }
            });
        }

        let mut claimer = Claimer {
            floe,
            client: Client::new(config.server_endpoint.clone()),
            keyring,
            sub,
            change_address,
            fuel_address,
            ref_script,
            network_parameters,
            build_config: config.build_config.clone(),
            decision_cfg: DecisionConfig {
                min_total: config.min_total,
                min_single: config.min_single,
                panic_settle: subbit_core::Duration::from_millis(config.panic_settle_ms),
            },
            metrics,
        };

        let mut ticker = interval(TokioDuration::from_secs(config.poll_interval_secs));
        let mut n = 0u64;
        loop {
            ticker.tick().await;
            n += 1;
            let started = Instant::now();
            match claimer.tick(n).await {
                Ok(()) => claimer.metrics.tick_ok(started.elapsed()),
                Err(e) => {
                    claimer.metrics.tick_err(started.elapsed());
                    warn!(tick = n, error = %e, "tick failed, will retry next tick");
                }
            }
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    subbit_telemetry::init_tracing("info");
    Cli::parse().run().await
}
