mod catalog;
mod chain;
mod config;
mod consumer;
mod identity;
mod init;
mod metrics;
mod orchestrator;
mod reconcile;
mod spawn;
mod status;
mod tidy;
mod time;

use std::path::Path;
use std::sync::Arc;

use clap::{Parser, Subcommand};

use consumer::Terms;
use metrics::Metrics;
use orchestrator::Orchestrator;
use status::Census;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    sources: subbit_config::Args,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write `<DIR>/canary.toml`'s identity (network, Floe, key refs) and the keys, keeping
    /// the rest of the file. Needs no config.
    Init {
        dir: std::path::PathBuf,
        /// preprod, preview or mainnet [default: the file's, else preprod]
        #[arg(long, value_parser = parse_network)]
        network: Option<cardano_sdk::Network>,
        /// Floe gRPC endpoint [default: the file's, else the network's public one]
        #[arg(long)]
        floe: Option<String>,
    },
    /// Run the scenario.
    Run,
    /// Report which channels on chain are this run's, by stage.
    Status,
    /// Take every channel of this run's keys to its end.
    Tidy,
    /// Top `address` up to `utxos` plain utxos of at least `lovelace` each, from canary's
    /// wallet (e.g. claim's fuel, as `subbit-claim fuel` states it). Needs no gate.
    Fund {
        #[arg(long)]
        address: cardano_sdk::Address<cardano_sdk::address::kind::Shelley>,
        #[arg(long)]
        utxos: usize,
        #[arg(long)]
        lovelace: u64,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    subbit_telemetry::init_tracing("info");
    let cli = Cli::parse();
    if let Command::Init { dir, network, floe } = &cli.command {
        let out = init::init(dir, *network, floe.clone())?;
        for (path, outcome) in &out.keys {
            let verb = match outcome {
                subbit_config::key::Outcome::Kept => "kept ",
                subbit_config::key::Outcome::Wrote => "wrote",
            };
            println!("{verb}  {}", path.display());
        }
        println!("wrote  {}", out.path.display());
        println!(
            "canary wallet ({}), fund it: it pays for every Open and fuels claim:\n  {}",
            out.network, out.wallet_address
        );
        return Ok(());
    }
    let metrics = Arc::new(Metrics::default());

    // Interrupting abandons the run: nothing is tidied.
    let result = tokio::select! {
        r = run(cli, Arc::clone(&metrics)) => r.map(|()| "done"),
        _ = tokio::signal::ctrl_c() => Ok("interrupted"),
    };
    match &result {
        Ok(reason) => tracing::info!(
            reason,
            rounds = metrics.rounds(),
            consumers = metrics.consumers(),
            spends_total = metrics.spends_total(),
            "stopped"
        ),
        Err(e) => tracing::error!(
            reason = "failed",
            rounds = metrics.rounds(),
            consumers = metrics.consumers(),
            spends_total = metrics.spends_total(),
            error = format!("{e:#}"),
            "stopped"
        ),
    }
    result.map(drop)
}

async fn run(cli: Cli, metrics: Arc<Metrics>) -> anyhow::Result<()> {
    let sources = cli
        .sources
        .into_sources(Path::new("subbit-canary-config.toml"), "SUBBIT_CANARY_");
    let config = config::Config::load(&sources)?;
    let listen = config.telemetry.as_ref().map(|t| t.listen);
    tokio::select! {
        r = dispatch(config, cli.command, Arc::clone(&metrics)) => r,
        Err(e) = serve_metrics(listen, metrics) => Err(e),
    }
}

/// Returns only on failure.
async fn serve_metrics(
    listen: Option<std::net::SocketAddr>,
    metrics: Arc<Metrics>,
) -> anyhow::Result<std::convert::Infallible> {
    let Some(listen) = listen else {
        return std::future::pending().await;
    };
    let router = subbit_telemetry::metrics_router(move || metrics.render());
    subbit_telemetry::serve(listen, router)
        .await
        .map_err(|e| anyhow::anyhow!("metrics listener on {listen}: {e}"))?;
    anyhow::bail!("metrics listener on {listen} exited")
}

async fn dispatch(
    config: config::Config,
    command: Command,
    metrics: Arc<Metrics>,
) -> anyhow::Result<()> {
    let l2_seed = config.l2_seed()?;
    let signing_key = config.wallet_skey()?;
    let scenario = config.scenario;

    let mut chain = chain::Chain::build(
        config.network,
        config.devnet_profile.as_deref(),
        config.floe_endpoint,
        signing_key,
        scenario.chain_settings(),
    )
    .await?;
    if let Command::Fund {
        address,
        utxos,
        lovelace,
    } = command
    {
        chain.fund(address, utxos, lovelace).await?;
        return Ok(());
    }
    let terms = Terms::fetch(&config.gate_url, config.network).await?;
    chain.set_index_url(config.index_url);
    if let Some(path) = &scenario.app_store {
        chain.set_store_mirror(chain::StoreMirror {
            path: path.into(),
            floe_url: scenario.app_floe_url.clone(),
        });
    }
    let funds = chain.funds();
    tracing::info!(
        build = subbit_build_info::version_line!(),
        network = %config.network,
        provider = %terms.provider,
        close_period_ms = terms.close_period.as_millis() as u64,
        consumers_planned = scenario.spawn.total,
        main_lovelace = funds.lovelace,
        main_utxos = funds.utxos,
        debug = cfg!(debug_assertions),
        app_store = scenario.app_store.as_deref(),
        "started"
    );
    // Debug-mode signing is ~50-60x slower: throughput from a debug build means nothing.
    if cfg!(debug_assertions) {
        tracing::warn!("debug_build");
    }

    let census = Census::take(
        &mut chain,
        &l2_seed,
        scenario.scan_consumers,
        terms.provider,
    )
    .await?;
    census.report();
    match command {
        Command::Init { .. } => unreachable!("handled before any config is loaded"),
        Command::Fund { .. } => unreachable!("handled before the terms are fetched"),
        Command::Status => Ok(()),
        Command::Tidy => {
            let mut identities = Vec::with_capacity(scenario.scan_consumers);
            for i in 0..scenario.scan_consumers {
                let seed = identity::consumer_seed(&l2_seed, i);
                chain.register(format!("consumer-{i}"), seed)?;
                identities.push(consumer::Identity::derive(
                    seed,
                    identity::tag_for(&l2_seed, i),
                ));
            }
            let identities: Vec<&consumer::Identity> = identities.iter().collect();
            tidy::tidy(&mut chain, &identities, terms.provider, &scenario.limits()).await
        }
        Command::Run => {
            anyhow::ensure!(
                census.ours.is_empty(),
                "{} channel(s) on chain already belong to this run's keys",
                census.ours.len()
            );
            let spawner = spawn::Spawner::new(
                &l2_seed,
                scenario.spawn.clone(),
                scenario.personas.clone(),
                config.gate_url,
                scenario.agent_tuning(),
                terms,
            )?;
            Orchestrator::new(chain, scenario.limits(), terms.provider, metrics)
                .run(spawner, scenario.require_claim_win)
                .await
        }
    }
}

fn parse_network(s: &str) -> Result<cardano_sdk::Network, String> {
    s.parse::<cardano_sdk::PublicNetwork>()
        .map(cardano_sdk::Network::from)
        .map_err(|e| e.to_string())
}
