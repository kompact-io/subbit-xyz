//! The claim service: polls this provider's channels and turns IOUs into `Sub`/`Settle`
//! txs through one lifelong [`Lifecycle`]. See docs/design/submit-lifecycle.md.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use cardano_sdk::{Hash, SigningKey};
use clap::{Parser, Subcommand};
use subbit_tx::{
    Bounds,
    lifecycle::{self, Event, Lifecycle},
    queue,
    queue::Queue,
};
use subbit_wallet::{Clock, Embedded, Note, Until, Wallet, drive};
use tracing::{debug, error, info, warn};

use subbit_claim::client::Client;
use subbit_claim::config::{Config, FuelConfig, NetworkParametersError};
use subbit_claim::decide::{self, DecisionConfig};
use subbit_claim::floe;
use subbit_claim::keyring::Keyring;
use subbit_claim::keytag::is_ours;
use subbit_claim::metrics::{Metrics, Rebroadcast};
use subbit_claim::stage;

type FloeClient = floe_client::grpc::Client;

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
    /// Run the claiming poller
    Run,
    /// Print this service's own wallet address and the fuel it keeps there, as one JSON
    /// line: `{"address", "utxos", "lovelace"}`. `utxos` plain utxos of at least `lovelace`
    /// each let it build (and collateralise) that many batches at once. Reads only the
    /// config: no chain access.
    Fuel,
}

fn now() -> subbit_core::Instant {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock before unix epoch")
        .as_millis() as u64;
    subbit_core::Instant::from_millis(ms)
}

/// Warned and retried next tick; readiness fails after two poll intervals. A tx that
/// does not go out is the lifecycle's to report, not a tick failure.
#[derive(Debug, thiserror::Error)]
enum TickError {
    #[error("searching Floe: {0}")]
    Search(#[from] floe_client::Error),
    #[error("fetching channel summaries: {0}")]
    Summaries(#[from] subbit_claim::client::Error),
    #[error("staging channel utxos: {0}")]
    Stage(#[from] queue::Error),
}

/// Startup only: once running, failures are the tick's or the lifecycle's.
#[derive(Debug, thiserror::Error)]
enum RunError {
    #[error("loading config: {0}")]
    Config(#[from] subbit_config::Error),
    #[error(transparent)]
    NetworkParameters(#[from] NetworkParametersError),
    #[error("no signing keys configured -- subbit-claim needs at least the provider's own key")]
    NoSigningKeys,
    #[error("connecting to Floe: {0}")]
    Connect(floe_client::Error),
    #[error("reading the wallet's change address: {0}")]
    ChangeAddress(#[from] subbit_wallet::wallet::embedded::Error),
    #[error("looking up subbit validator reference script: {0}")]
    RefScriptLookup(floe_client::Error),
    #[error(
        "no subbit validator reference script tracked yet -- upload one first (e.g. `subbit-console reference upload`)"
    )]
    NoRefScript,
    #[error("reference utxo rejected: {0}")]
    ReferenceUtxo(queue::Error),
    #[error("telemetry.listen {listen:?}: {source}")]
    TelemetryListen {
        listen: String,
        source: std::net::AddrParseError,
    },
}

struct Claimer {
    /// Channel search.
    floe: FloeClient,
    /// The driver's view of what we sent.
    backend: FloeClient,
    client: Client,
    keyring: Keyring,
    wallet: Embedded<FloeClient>,
    clock: Clock,
    /// Never replaced per tick.
    lifecycle: Lifecycle,
    decision_cfg: DecisionConfig,
    poll_interval: StdDuration,
    metrics: Arc<Metrics>,
    /// The last tick failed: the next failure is DEBUG, the next success `tick_recovered`.
    failing: bool,
    /// The same for `drive`: `drive_failed` once, then DEBUG until `drive_recovered`.
    drive_failing: bool,
}

impl Claimer {
    #[tracing::instrument(level = "debug", skip_all, fields(tick = tick))]
    async fn tick(&mut self, tick: u64) -> Result<(), TickError> {
        let utxos = floe::search_all(&mut self.floe).await?;
        let all_channels: BTreeMap<_, _> = utxos
            .iter()
            .filter_map(|utxo| {
                let channel = floe::channel_from_utxo(utxo).ok()?;
                is_ours(channel.constants(), &self.keyring)
                    .then(|| (floe::to_input(&utxo.txo_ref), channel))
            })
            .collect();

        // Includes channels a sent tx spends: the lifecycle must still know them.
        let outputs: BTreeMap<_, _> = utxos
            .iter()
            .filter_map(|utxo| floe::to_input_output(utxo).ok())
            .filter(|(input, _)| all_channels.contains_key(input))
            .collect();
        let (staged, events) = stage::refresh(&mut self.lifecycle, outputs);
        self.report(events);
        let staged = staged.map_err(TickError::Stage);
        self.metrics
            .observe(self.lifecycle.in_flight(), all_channels.len());
        staged?;

        // A channel a sent tx spends is not decided again until that tx resolves.
        let locked = self.lifecycle.locked();
        let channels: BTreeMap<_, _> = all_channels
            .into_iter()
            .filter(|(input, _)| !locked.contains(input))
            .collect();

        let summaries = self.client.channel_summaries().await?;
        let wants = decide::decide(&channels, &summaries, &self.decision_cfg, now());
        if wants.is_empty() {
            debug!(in_flight = self.lifecycle.in_flight(), "nothing_to_claim");
        } else {
            debug!(
                count = wants.len(),
                in_flight = self.lifecycle.in_flight(),
                "claims_staged"
            );
            for (_, want) in &wants {
                self.metrics.proposed(want);
            }
            let (skipped, events) = stage::propose(&mut self.lifecycle, wants);
            self.report(events);
            for (input, e) in skipped {
                warn!(input = %lifecycle::log_input(&input), error = %e, "claim_skipped");
            }
        }

        Ok(())
    }

    /// Until the next tick is due, a failed drive included: else the loop re-ticks at once
    /// and hammers Floe and Gate. Runs after every tick, failed or not, so sent txs are
    /// still followed.
    async fn drive(&mut self) {
        let deadline = self.clock.now() + self.poll_interval;
        let until = Until::Deadline(deadline);
        let keyring = &self.keyring;
        let metrics = &self.metrics;
        if let Err(e) = drive(
            &mut self.lifecycle,
            &mut self.wallet,
            &mut self.backend,
            &self.clock,
            until,
            Bounds::default,
            |tx| {
                if let Err(e) = keyring.sign(tx) {
                    warn!(error = %e, "sign_failed");
                }
            },
            |note, _| report_note(metrics, note),
        )
        .await
        {
            if std::mem::replace(&mut self.drive_failing, true) {
                debug!(error = %e, "drive_failed");
            } else {
                warn!(error = %e, "drive_failed");
            }
            self.clock
                .sleep(deadline.saturating_sub(self.clock.now()))
                .await;
        } else if std::mem::take(&mut self.drive_failing) {
            info!("drive_recovered");
        }
        self.metrics.observe(
            self.lifecycle.in_flight(),
            self.lifecycle.queue().channels().len(),
        );
        self.metrics.tip(self.lifecycle.tip());
    }

    fn report(&self, events: Vec<Event>) {
        for event in events {
            report_event(&self.metrics, event);
        }
    }
}

fn report_note(metrics: &Metrics, note: Note) {
    match note {
        Note::Event(event) => report_event(metrics, event),
        // Floe being down shows as `tick_failed`; this repeats every poll.
        Note::ObserveFailed(message) => debug!(error = %message, "observe_failed"),
    }
}

fn report_event(metrics: &Metrics, event: Event) {
    event.emit();
    match event {
        Event::Accepted { .. } => metrics.submitted(),
        Event::InBlock {
            id,
            height,
            footprint,
            ..
        } => metrics.in_block(lifecycle::Landed {
            id,
            height,
            footprint,
        }),
        Event::RolledBack { id } => metrics.rolled_back(id),
        Event::Final { .. } => metrics.landed(),
        Event::Dead { .. } | Event::Abandoned { .. } | Event::Refused { .. } => metrics.dead(),
        Event::StillThere { .. } => metrics.rebroadcast(Rebroadcast::Duplicate),
        Event::Rebroadcast { .. } => metrics.rebroadcast(Rebroadcast::Ok),
        _ => {}
    }
}

/// Ready while the last completed tick is younger than `max_age`.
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
    async fn run(self) -> Result<(), RunError> {
        let sources = self
            .config
            .into_sources(Path::new("./subbit-claim-config.toml"), "SUBBIT_CLAIM_");

        if let Command::Fuel = self.command {
            let config: FuelConfig = sources.load()?;
            println!(
                "{}",
                serde_json::json!({
                    "address": config.wallet_address().to_string(),
                    "utxos": config.build_config.fuel_utxos,
                    "lovelace": config.build_config.fuel_lovelace(),
                })
            );
            return Ok(());
        }

        let config: Config = sources.load()?;
        let network_parameters = config.network_parameters()?;
        let network_id = network_parameters.network_id;

        let wallet_signing_key: SigningKey = config.wallet_key.clone().into();
        let wallet_pay_hash =
            <[u8; 28]>::from(Hash::<28>::new(wallet_signing_key.to_verification_key()));

        let keyring = config.keyring.clone().build();
        if keyring.vkhs().is_empty() {
            return Err(RunError::NoSigningKeys);
        }

        // One connection each: the client is `&mut`.
        let mut floe = config.floe.connect().await.map_err(RunError::Connect)?;
        let backend = config.floe.connect().await.map_err(RunError::Connect)?;
        let wallet = Embedded::new(
            config.floe.connect().await.map_err(RunError::Connect)?,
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

        let host_pay_hash = match &config.ref_script_host {
            Some(host) => <[u8; 28]>::from(host.payment().select(|h| h, |h| h)),
            None => wallet_pay_hash,
        };
        let ref_script = floe::find_ref_script(&mut floe, host_pay_hash)
            .await
            .map_err(RunError::RefScriptLookup)?
            .ok_or(RunError::NoRefScript)?;

        let metrics = Arc::new(Metrics::default());
        let poll_interval = StdDuration::from_secs(config.poll_interval_secs);
        if let Some(telemetry) = &config.telemetry {
            let listen = telemetry
                .listen
                .parse()
                .map_err(|source| RunError::TelemetryListen {
                    listen: telemetry.listen.clone(),
                    source,
                })?;
            let ready = Ready {
                metrics: Arc::clone(&metrics),
                max_age: poll_interval * 2,
            };
            let render_metrics = Arc::clone(&metrics);
            let router = subbit_telemetry::health_router(ready, subbit_build_info::version_line!())
                .merge(subbit_telemetry::metrics_router(move || {
                    render_metrics.render()
                }))
                .merge(subbit_claim::metrics::landed_router(Arc::clone(&metrics)));
            tokio::spawn(async move {
                if let Err(e) = subbit_telemetry::serve(listen, router).await {
                    error!(error = %e, "telemetry_failed");
                }
            });
        }

        let lifecycle = {
            let mut queue = Queue::new(network_parameters, config.build_config.clone());
            queue.settings_mut().set_change_address(change_address);
            queue.settings_mut().set_fuel_address(fuel_address);
            queue
                .settings_mut()
                .set_reference_utxo(ref_script.0, ref_script.1)
                .map_err(RunError::ReferenceUtxo)?;
            Lifecycle::new(
                queue,
                lifecycle::Config {
                    max_in_flight: config.max_in_flight,
                    recheck: StdDuration::from_secs(config.wait_interval_secs),
                    ..Default::default()
                },
            )
        };

        let mut claimer = Claimer {
            floe,
            backend,
            client: Client::new(config.server_endpoint.clone()),
            keyring,
            wallet,
            clock: Clock::tokio(),
            lifecycle,
            decision_cfg: DecisionConfig {
                min_total: config.min_total,
                min_single: config.min_single,
                panic_settle: subbit_core::Duration::from_millis(config.panic_settle_ms),
            },
            poll_interval,
            metrics,
            failing: false,
            drive_failing: false,
        };

        // No timer here: each tick drives the lifecycle until the next one is due.
        let mut n = 0u64;
        loop {
            n += 1;
            let started = Instant::now();
            match claimer.tick(n).await {
                Ok(()) => {
                    claimer.metrics.tick_ok(started.elapsed());
                    if std::mem::take(&mut claimer.failing) {
                        info!(tick = n, "tick_recovered");
                    }
                }
                Err(e) => {
                    claimer.metrics.tick_err(started.elapsed());
                    if std::mem::replace(&mut claimer.failing, true) {
                        debug!(tick = n, error = %e, "tick_failed");
                    } else {
                        warn!(tick = n, error = %e, "tick_failed");
                    }
                }
            }
            claimer.drive().await;
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    subbit_telemetry::init_tracing("info");
    match Cli::parse().run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!(error = %e, "startup_failed");
            ExitCode::FAILURE
        }
    }
}
