mod catalog;
mod chain;
mod config;
mod consumer;
mod identity;
mod orchestrator;
mod process;
mod provider;
mod reconcile;
mod spawn;
mod status;
mod telemetry;
mod tidy;
mod time;

use std::path::Path;

use anyhow::Context;
use clap::{Parser, Subcommand};

use consumer::Terms;
use orchestrator::Orchestrator;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    sources: subbit_config::Args,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write a starter config to --config and exit.
    Init,
    /// Run the scenario.
    Run,
    /// Print current status (channels, stages, _etc_).
    Status,
    /// Abandon the current scenario and tear down every channel.
    Tidy,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();

    // Debug-mode signing is ~50-60x slower -- throughput numbers from a debug run are meaningless.
    if cfg!(debug_assertions) {
        eprintln!(
            "canary: WARNING -- debug build, throughput numbers are meaningless. Use --release."
        );
    }

    let cli = Cli::parse();

    let mut sources = cli
        .sources
        .into_sources(Path::new("subbit-canary-config.toml"));
    // The existing `L2_SEED_HEX`/`WALLET_SKEY` env vars are unprefixed.
    sources.env_prefix = Some(sources.env_prefix.unwrap_or(""));

    if matches!(cli.command, Command::Init) {
        config::Config::write_default(sources.base)?;
        println!("wrote starter config to {}", sources.base.display());
        return Ok(());
    }

    let config = config::Config::load(&sources)?;
    let command = cli.command;

    let l2_seed = config.l2_seed()?;
    let signing_key = config.wallet_skey()?;

    println!("canary: building preprod chain session (Floe, wallet)");
    let mut chain = chain::Chain::build_preprod(
        config.floe_endpoint.clone(),
        signing_key,
        config.chain_settings(),
    )
    .await?;
    if let Some(path) = &config.app_store {
        println!("canary: mirroring console store to {path} (for subbit-app)");
        chain.set_store_mirror(chain::StoreMirror {
            path: path.into(),
            floe_url: config.app_floe_url.clone(),
        });
    }
    // Ctrl-C just abandons the run: dropping `dispatch`'s future drops the `Provider`, whose
    // spawned gate/index/claim processes are `kill_on_drop`. Nothing is tidied -- run `tidy`.
    tokio::select! {
        r = dispatch(config, command, l2_seed, chain) => r,
        _ = tokio::signal::ctrl_c() => {
            println!("canary: interrupted -- spawned processes torn down, nothing tidied");
            Ok(())
        }
    }
}

/// Picks `tidy`/`status`/the default `orchestrator::run`.
async fn dispatch(
    config: config::Config,
    command: Command,
    l2_seed: [u8; 32],
    mut chain: chain::Chain,
) -> anyhow::Result<()> {
    if matches!(command, Command::Status) {
        return status::run(l2_seed, config.scan_consumers, chain).await;
    }

    let provider_identity = identity::Identity::from_seed(identity::provider_seed(&l2_seed));
    chain.register("provider", provider_identity.seed(), chain::Role::Provider)?;
    let claim_wallet = identity::Identity::from_seed(identity::claim_wallet_seed(&l2_seed));
    chain.register("claim-wallet", claim_wallet.seed(), chain::Role::Consumer)?;
    let terms = Terms {
        provider: provider_identity.hash28,
        close_period: subbit_core::Duration::from_secs(config.close_period_secs),
    };

    if matches!(command, Command::Tidy) {
        let mut identities = Vec::with_capacity(config.scan_consumers);
        for i in 0..config.scan_consumers {
            let seed = identity::consumer_seed(&l2_seed, i);
            chain.register(format!("consumer-{i}"), seed, chain::Role::Consumer)?;
            identities.push(consumer::Identity::derive(
                seed,
                identity::tag_for(&l2_seed, i),
            ));
        }
        let identities: Vec<&consumer::Identity> = identities.iter().collect();
        let mut orchestrator = Orchestrator::new(
            chain,
            Vec::new(),
            config.limits(),
            config.floe_endpoint,
            claim_wallet,
            // Nobody reads it: `tidy` runs no telemetry.
            std::sync::Arc::default(),
        );
        return orchestrator.tidy(&identities).await;
    }

    // subbit-claim pays its own fees/collateral, so its wallet is funded before it's spawned.
    chain
        .fund_address(
            claim_wallet.address(chain.network_id()),
            config.claim_fee_lovelace,
        )
        .await
        .context("funding the spawned subbit-claim's own wallet")?;

    let provider_config = config.provider_config(
        provider_identity,
        claim_wallet,
        chain.change_address_shelley(),
    );
    let provider = provider::Provider::spawn(provider_config).await?;
    chain.set_index_url(provider.index_url());
    // Always on during a run: the numbers are kept in memory even with neither a log nor a
    // dashboard, which costs four scrapes per interval.
    let feed = std::sync::Arc::new(telemetry::Feed::default());
    let dashboard = config
        .dashboard_listen
        .as_deref()
        .map(|addr| {
            addr.parse()
                .with_context(|| format!("dashboard_listen {addr:?}"))
        })
        .transpose()?;
    telemetry::spawn(
        std::sync::Arc::clone(&feed),
        provider.telemetry_targets(),
        telemetry::Settings {
            interval: std::time::Duration::from_secs(config.metrics_interval_secs),
            metrics_log: config.metrics_log.as_ref().map(Into::into),
            dashboard,
        },
    )
    .await?;
    let spawner = spawn::Spawner::new(
        &l2_seed,
        config.spawn.clone(),
        config.personas.clone(),
        provider.base_url(),
        config.agent_tuning(),
        terms,
    )?;
    let mut orchestrator = Orchestrator::new(
        chain,
        Vec::new(),
        config.limits(),
        config.floe_endpoint,
        claim_wallet,
        feed,
    );
    orchestrator
        .run(spawner, provider, config.require_claim_win)
        .await
}
