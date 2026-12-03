//! The claim service: polls this provider's channels and turns IOUs into `Sub`/`Settle`
//! txs through one lifelong [`Lifecycle`]. See docs/design/submit-lifecycle.md.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use anyhow::Context;
use cardano_sdk::{Hash, SigningKey};
use clap::{Parser, Subcommand};
use subbit_tx::{
    Bounds,
    lifecycle::{self, Event, Lifecycle},
    queue::Queue,
};
use subbit_wallet::{Clock, Embedded, Note, Until, Wallet, drive};
use tracing::{debug, info, warn};

use subbit_claim::client::Client;
use subbit_claim::config::Config;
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
    /// Write a demo config (TOML) to start from
    Init,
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
    Search(anyhow::Error),
    #[error("fetching channel summaries: {0}")]
    Summaries(#[from] subbit_claim::client::Error),
    #[error("staging channel utxos: {0}")]
    Stage(anyhow::Error),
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

        // Includes channels a sent tx spends: the lifecycle must still know them.
        let outputs: BTreeMap<_, _> = utxos
            .iter()
            .filter_map(|utxo| floe::to_input_output(utxo).ok())
            .filter(|(input, _)| all_channels.contains_key(input))
            .collect();
        let (staged, events) = stage::refresh(&mut self.lifecycle, outputs);
        self.report(events);
        let staged = staged.map_err(|e| TickError::Stage(e.into()));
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
            debug!(pending = self.lifecycle.in_flight(), "nothing to claim");
        } else {
            info!(
                count = wants.len(),
                pending = self.lifecycle.in_flight(),
                "staging claims"
            );
            for (_, want) in &wants {
                self.metrics.proposed(want);
            }
            let (skipped, events) = stage::propose(&mut self.lifecycle, wants);
            self.report(events);
            for (input, e) in skipped {
                warn!(%input, error = ?e, "a claim candidate no longer validates, skipping it");
            }
        }

        Ok(())
    }

    /// Until the next tick is due. Runs after every tick, failed or not, so sent txs are
    /// still followed.
    async fn drive(&mut self) {
        let until = Until::Deadline(self.clock.now() + self.poll_interval);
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
                    warn!(error = ?e, "signing claim batch failed");
                }
            },
            |note| report_note(metrics, note),
        )
        .await
        {
            warn!(error = %e, "driving the lifecycle failed, it is kept and continues next tick");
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
        Note::ObserveFailed(message) => warn!(
            %message,
            "observing in-flight claim batches failed, leaving them pending"
        ),
    }
}

fn report_event(metrics: &Metrics, event: Event) {
    match event {
        Event::Accepted { id } => {
            metrics.submitted();
            info!(%id, "claim batch accepted; following it until final");
        }
        Event::InBlock {
            id,
            height,
            depth,
            footprint,
        } => {
            metrics.in_block(lifecycle::Landed {
                id,
                height,
                footprint,
            });
            debug!(
                %id, height, depth, size = footprint.size, steps = footprint.steps,
                mem = footprint.mem, fee = footprint.fee, "claim batch in a block"
            );
        }
        Event::RolledBack { id } => {
            metrics.rolled_back(id);
            warn!(%id, "the block holding a claim batch was rolled back; following it again");
        }
        Event::Final { id } => {
            metrics.landed();
            info!(%id, "claim batch final");
        }
        Event::Dead { id, inputs, .. } => {
            metrics.dead();
            warn!(
                %id, inputs = %lifecycle::log_inputs(&inputs),
                "claim batch can no longer land -- an input (channel or fuel) was spent by \
                 another tx; its claims are staged again"
            );
        }
        Event::Abandoned { id } => {
            metrics.dead();
            warn!(%id, "claim batch left the mempool and never landed; staged again");
        }
        Event::Refused { id, message, .. } => {
            metrics.dead();
            warn!(%id, %message, "claim batch refused by the node; its claims are dropped");
        }
        Event::StillThere { id } => {
            metrics.rebroadcast(Rebroadcast::Duplicate);
            debug!(%id, "rebroadcast: the node still holds the claim batch");
        }
        Event::Rebroadcast { id } => {
            metrics.rebroadcast(Rebroadcast::Ok);
            info!(%id, "claim batch had dropped out of the mempool and went back in");
        }
        // Backpressure, not a fault.
        Event::Busy { id, message } => {
            info!(%id, %message, "node busy or unreachable -- submitting the claim batch again later")
        }
        Event::Scrapped { id, why } => {
            warn!(%id, why = %why.log(), "next-in-line claim batch scrapped; its claims are staged again")
        }
        Event::Orphaned { id, message } => warn!(
            %id, %message,
            "claim batch is out of the mempool and the node will not take it back"
        ),
        other => debug!(event = %other.log(), "lifecycle"),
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
    async fn run(self) -> anyhow::Result<()> {
        let sources = self
            .config
            .into_sources(Path::new("./subbit-claim-config.toml"), "SUBBIT_CLAIM_");

        if let Command::Init = self.command {
            Config::write_default(sources.first())?;
            println!("wrote demo config to {}", sources.first().display());
            return Ok(());
        }

        let config: Config = sources.load()?;
        let network_parameters = config.network_parameters();
        let network_id = network_parameters.network_id;

        if let Command::Fuel = self.command {
            let key: SigningKey = config.wallet_key.clone().into();
            let address = subbit_wallet::derive_address(
                network_id,
                &subbit_wallet::credential_of(key.to_verification_key()),
                None,
            );
            println!(
                "{}",
                serde_json::json!({
                    "address": address.to_string(),
                    "utxos": config.build_config.fuel_utxos,
                    "lovelace": config.build_config.fuel_lovelace(),
                })
            );
            return Ok(());
        }

        let wallet_signing_key: SigningKey = config.wallet_key.clone().into();
        let wallet_pay_hash =
            <[u8; 28]>::from(Hash::<28>::new(wallet_signing_key.to_verification_key()));

        let keyring = config.keyring.clone().build();
        anyhow::ensure!(
            !keyring.vkhs().is_empty(),
            "no signing keys configured -- subbit-claim needs at least the provider's own key"
        );

        // One connection each: the client is `&mut`.
        let mut floe = config.floe.connect().await.context("connecting to Floe")?;
        let backend = config.floe.connect().await.context("connecting to Floe")?;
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

        let host_pay_hash = match &config.ref_script_host {
            Some(host) => <[u8; 28]>::from(host.payment().select(|h| h, |h| h)),
            None => wallet_pay_hash,
        };
        let ref_script = floe::find_ref_script(&mut floe, host_pay_hash)
            .await
            .context("looking up subbit validator reference script")?
            .context(
                "no subbit validator reference script tracked yet -- upload one first (e.g. `subbit-console reference upload`)",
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
                }))
                .merge(subbit_claim::metrics::landed_router(Arc::clone(&metrics)));
            tokio::spawn(async move {
                if let Err(e) = subbit_telemetry::serve(listen, router).await {
                    tracing::error!(error = %e, "telemetry listener exited");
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
                .context("reference utxo rejected")?;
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
        };

        // No timer here: each tick drives the lifecycle until the next one is due.
        let mut n = 0u64;
        loop {
            n += 1;
            let started = Instant::now();
            match claimer.tick(n).await {
                Ok(()) => claimer.metrics.tick_ok(started.elapsed()),
                Err(e) => {
                    claimer.metrics.tick_err(started.elapsed());
                    warn!(tick = n, error = %e, "tick failed, will retry next tick");
                }
            }
            claimer.drive().await;
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    subbit_telemetry::init_tracing("info");
    Cli::parse().run().await
}
