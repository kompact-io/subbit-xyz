mod catalog;
mod chain;
mod config;
mod consumer;
mod identity;
mod orchestrator;
mod reconcile;
mod spawn;
mod status;
mod tidy;
mod time;

use std::path::Path;

use clap::{Parser, Subcommand};

use consumer::Terms;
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
    /// Run the scenario.
    Run,
    /// Print which channels on chain are this run's, by stage.
    Status,
    /// Take every channel of this run's keys to its end.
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
        eprintln!("canary: WARNING -- debug build, throughput numbers are meaningless");
    }

    let cli = Cli::parse();
    let sources = cli
        .sources
        .into_sources(Path::new("subbit-canary-config.toml"));
    let config = config::Config::load(&sources)?;

    // Interrupting abandons the run: nothing is tidied.
    tokio::select! {
        r = dispatch(config, cli.command) => r,
        _ = tokio::signal::ctrl_c() => {
            println!("canary: interrupted -- nothing tidied");
            Ok(())
        }
    }
}

async fn dispatch(config: config::Config, command: Command) -> anyhow::Result<()> {
    let l2_seed = config.l2_seed()?;
    let signing_key = config.wallet_skey()?;
    let scenario = config.scenario;

    let terms = Terms::fetch(&config.gate_url, config.network).await?;
    println!(
        "canary: provider {} on {:?}, close period {:?}",
        terms.provider, config.network, terms.close_period
    );

    println!("canary: building chain session (Floe, wallet)");
    let mut chain = chain::Chain::build(
        config.network,
        config.floe_endpoint,
        signing_key,
        scenario.chain_settings(),
    )
    .await?;
    chain.set_index_url(config.index_url);
    if let Some(path) = &scenario.app_store {
        println!("canary: mirroring console store to {path} (for subbit-app)");
        chain.set_store_mirror(chain::StoreMirror {
            path: path.into(),
            floe_url: scenario.app_floe_url.clone(),
        });
    }

    let census = Census::take(
        &mut chain,
        &l2_seed,
        scenario.scan_consumers,
        terms.provider,
    )
    .await?;
    match command {
        Command::Status => {
            census.print();
            Ok(())
        }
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
            Orchestrator::new(chain, scenario.limits(), terms.provider)
                .run(spawner, scenario.require_claim_win)
                .await
        }
    }
}
