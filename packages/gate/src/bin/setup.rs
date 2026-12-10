//! A thin skin over `subbit_gate::setup`: flags, prompts, output.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use cardano_sdk::{Address, Network, address::kind};
use clap::{Parser, Subcommand};
use dialoguer::{Confirm, Input, Select};
use subbit_core::Duration;
use subbit_gate::setup::{
    self, Action, Change, Defaults, Found, Inputs, KeyPlan, KeyPlans, Offer, Plan, Planned, Secret,
    Source,
};

#[derive(Parser)]
#[command(
    name = "subbit-gate-setup",
    about = "Write and check a provider's base configs: {index,gate,claim}.toml and secrets/",
    version = subbit_build_info::version_line!(),
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write or update the base in <DIR>: a walkthrough on a terminal, else flags and defaults
    Setup(SetupArgs),
    /// Check <DIR>'s base, under overlays, as the services load it
    Check {
        dir: PathBuf,
        /// A dir of files of the same names layered over the base; repeatable, last wins
        #[arg(long)]
        overlay: Vec<PathBuf>,
        /// Print the summary as JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Args)]
struct SetupArgs {
    dir: PathBuf,
    /// preprod, preview or mainnet
    #[arg(long, value_parser = parse_network)]
    network: Option<Network>,
    /// Floe gRPC endpoint
    #[arg(long)]
    floe: Option<String>,
    /// Hosts the validator's reference script [default: claim's wallet]
    #[arg(long)]
    ref_script_host: Option<Address<kind::Shelley>>,
    /// Receives what claim claims [default: claim's wallet]
    #[arg(long)]
    change_address: Option<Address<kind::Shelley>>,
    /// Gate `terms.close_period`: seconds (`900`, `900s`) or milliseconds (`900000ms`)
    #[arg(long, value_parser = parse_close_period)]
    close_period: Option<Duration>,
    /// Gate `terms.confirmation_depth`, in blocks
    #[arg(long)]
    confirmation_depth: Option<u32>,
    /// Gate `terms.min_iou_amount`, in lovelace
    #[arg(long)]
    min_iou_amount: Option<u64>,
    /// No walkthrough: flags, else existing values, else defaults; keeps keys, generates
    /// missing ones
    #[arg(long)]
    defaults: bool,
}

const NETWORKS: [Network; 3] = [Network::PREPROD, Network::PREVIEW, Network::MAINNET];

fn parse_network(s: &str) -> Result<Network, String> {
    s.parse::<Network>().map_err(|e| e.to_string())
}

fn parse_address(s: &str) -> Result<Address<kind::Shelley>, String> {
    s.parse::<Address<kind::Shelley>>()
        .map_err(|e| e.to_string())
}

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error(transparent)]
    Setup(#[from] setup::Error),
    #[error("prompt: {0}")]
    Prompt(#[from] dialoguer::Error),
    #[error("no default Floe endpoint on {0}: pass --floe")]
    NoFloe(Network),
    /// A prompt's answer its validator passed but its parser refused.
    #[error("{0}")]
    Invalid(String),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

fn parse_close_period(s: &str) -> Result<Duration, String> {
    let bad = |_| format!("`{s}`: not seconds (`900`, `900s`) or milliseconds (`900000ms`)");
    let s = s.trim();
    match s.strip_suffix("ms") {
        Some(ms) => ms.parse().map(Duration::from_millis).map_err(bad),
        None => s
            .strip_suffix('s')
            .unwrap_or(s)
            .parse()
            .map(Duration::from_secs)
            .map_err(bad),
    }
}

/// As [`parse_close_period`] reads it, exactly.
fn show_close_period(d: Duration) -> String {
    match d.subsec_millis() {
        0 => format!("{}s", d.as_secs()),
        _ => format!("{}ms", d.as_millis()),
    }
}

fn parse_key(s: &str) -> Result<[u8; 32], String> {
    subbit_config::key::parse(s).ok_or_else(|| "not 32 bytes of hex".to_string())
}

/// Scripted `setup` logs; the walkthrough and `check` print.
fn main() -> ExitCode {
    let command = Cli::parse().command;
    let logs = matches!(&command, Command::Setup(args) if !interactive(args));
    if logs {
        subbit_telemetry::init_tracing("info");
    }
    match run(command) {
        Ok(code) => code,
        Err(e) if logs => {
            tracing::error!(error = %e, "setup_failed");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("Error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn interactive(args: &SetupArgs) -> bool {
    !args.defaults && std::io::stdin().is_terminal()
}

fn run(command: Command) -> Result<ExitCode, Error> {
    match command {
        Command::Setup(args) => {
            let known = Defaults::load(&args.dir)?;
            let interactive = interactive(&args);
            let plan = match interactive {
                true => match walkthrough(&args, &known)? {
                    Some(plan) => plan,
                    None => {
                        println!("Nothing written.");
                        return Ok(ExitCode::SUCCESS);
                    }
                },
                false => {
                    let (inputs, plan) = scripted(&args, &known)?;
                    tracing::info!(
                        dir = %args.dir.display(),
                        network = %inputs.network,
                        "provider_configs_writing"
                    );
                    plan
                }
            };
            plan.apply()?;
            let result = setup::check(&args.dir, &[]);
            if interactive {
                println!();
                report(result, false)
            } else {
                Ok(log_setup(result))
            }
        }
        Command::Check { dir, overlay, json } => report(setup::check(&dir, &overlay), json),
    }
}

fn scripted(args: &SetupArgs, known: &Defaults) -> Result<(Inputs, Plan), Error> {
    let network = args.network.unwrap_or(known.network());
    let floe = args
        .floe
        .clone()
        .or(known.floe(network))
        .ok_or(Error::NoFloe(network))?;
    let offer = known.offer();
    let inputs = Inputs {
        network,
        floe,
        ref_script_host: args.ref_script_host.clone().or(known.ref_script_host()),
        change_address: args.change_address.clone().or(known.change_address()),
        offer: Offer {
            close_period: args.close_period.unwrap_or(offer.close_period),
            confirmation_depth: args.confirmation_depth.unwrap_or(offer.confirmation_depth),
            min_iou_amount: args.min_iou_amount.unwrap_or(offer.min_iou_amount),
        },
    };
    let plan = Plan::new(&args.dir, KeyPlans::keep_or_generate(&args.dir)?, &inputs)?;
    Ok((inputs, plan))
}

/// The plan, once confirmed; `None` if declined.
fn walkthrough(args: &SetupArgs, known: &Defaults) -> Result<Option<Plan>, Error> {
    let dir = &args.dir;
    println!(
        "Writes the provider's base in {}:\n\
         \x20 index.toml, gate.toml, claim.toml, and secrets/*.key.\n\
         Listeners and URLs are not in these files: they are the deployer's, as env.\n\
         Tuning stays at the code's defaults; a scenario dir overrides it.\n\
         Nothing is written until you confirm the review at the end.",
        dir.display()
    );

    heading(
        "Network",
        "The Cardano network every service runs on: claim's `network`, gate's `terms.network`.",
    );
    let network = match args.network {
        Some(network) => given("network", network),
        None => {
            let default = NETWORKS.iter().position(|n| *n == known.network());
            NETWORKS[Select::new()
                .with_prompt("Network")
                .items(NETWORKS)
                .default(default.unwrap_or(0))
                .interact()?]
        }
    };

    heading(
        "Floe endpoint",
        "The Floe gRPC endpoint index and claim read the chain from.",
    );
    let floe = match &args.floe {
        Some(floe) => given("Floe endpoint", floe.clone()),
        None => {
            let mut input = Input::<String>::new().with_prompt("Floe endpoint");
            if let Some(default) = known.floe(network) {
                input = input.default(default);
            }
            input.interact_text()?
        }
    };

    let mut planned = KeyPlans::ORDER
        .into_iter()
        .map(|secret| ask_key(dir, secret, network))
        .collect::<Result<Vec<_>, Error>>()?
        .into_iter();
    let (Some(gate_mac), Some(provider), Some(claim_wallet)) =
        (planned.next(), planned.next(), planned.next())
    else {
        unreachable!("one plan per secret in KeyPlans::ORDER");
    };
    let keys = KeyPlans {
        gate_mac,
        provider,
        claim_wallet,
    };

    let wallet = setup::wallet_address(network, *keys.claim_wallet.key.expose()).to_string();
    heading(
        "Reference script host",
        "Where claim puts the validator's reference script.",
    );
    let ref_script_host = match &args.ref_script_host {
        Some(addr) => Some(given("reference script host", addr.clone())),
        None => ask_address("Reference script host", &wallet, known.ref_script_host())?,
    };
    heading("Change address", "Where claim sends what it claims.");
    let change_address = match &args.change_address {
        Some(addr) => Some(given("change address", addr.clone())),
        None => ask_address("Change address", &wallet, known.change_address())?,
    };

    let offer = ask_offer(args, known.offer())?;
    heading(
        "Catalog",
        "Gate's `terms.catalog`: the routes it charges for. Edit it in the TOML: the base \
         gate.toml's [terms.catalog], or a scenario's.",
    );
    for (path, info) in &known.catalog().resources {
        println!("  {path}  {:?}", info.cost);
    }

    let inputs = Inputs {
        network,
        floe,
        ref_script_host,
        change_address,
        offer,
    };
    let plan = Plan::new(dir, keys, &inputs)?;
    review(dir, &inputs, &plan);
    match Confirm::new()
        .with_prompt("Write this?")
        .default(true)
        .interact()?
    {
        true => Ok(Some(plan)),
        false => Ok(None),
    }
}

fn heading(title: &str, about: &str) {
    println!("\n{title}\n  {about}");
}

fn given<T: std::fmt::Display>(label: &str, value: T) -> T {
    println!("  {label}: {value} (flag)");
    value
}

struct About {
    title: &'static str,
    about: &'static str,
    /// What replacing the key costs.
    replacing: &'static str,
}

fn about(secret: Secret) -> About {
    match secret {
        setup::GATE_MAC => About {
            title: "Gate MAC key",
            about: "Keys the gate's auth-token MACs. Only the gate uses it.",
            replacing: "Replacing it invalidates every auth token the gate has issued.",
        },
        setup::PROVIDER => About {
            title: "Provider key",
            about: "Signs Sub/Settle (claim). Its hash is the gate's `terms.provider`: the key \
                    consumers open channels to.",
            replacing: "Replacing it orphans every channel opened to the old key.",
        },
        _ => About {
            title: "Claim wallet key",
            about: "Pays claim's fees and collateral: fund its address.",
            replacing: "Replacing it leaves any funds at the old key's address.",
        },
    }
}

/// What a key means outside its file, if anything.
fn implies(secret: Secret, key: [u8; 32], network: Network) -> Option<String> {
    match secret {
        setup::PROVIDER => Some(format!("hash {}", setup::provider_hash(key))),
        setup::CLAIM_WALLET => Some(format!("address {}", setup::wallet_address(network, key))),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum KeyChoice {
    Keep,
    Generate,
    Enter,
}

impl KeyChoice {
    fn label(self) -> &'static str {
        match self {
            KeyChoice::Keep => "Keep existing",
            KeyChoice::Generate => "Generate new",
            KeyChoice::Enter => "Enter a key",
        }
    }
}

fn ask_key(dir: &Path, secret: Secret, network: Network) -> Result<Planned, Error> {
    let About {
        title,
        about,
        replacing,
    } = about(secret);
    heading(&format!("{title} ({})", secret.file), about);
    let found = Found::read(&dir.join(secret.file));
    let choices: &[KeyChoice] = match &found {
        Found::Key(key) => {
            if let Some(implied) = implies(secret, *key.expose(), network) {
                println!("  existing: {implied}");
            }
            &[KeyChoice::Keep, KeyChoice::Generate, KeyChoice::Enter]
        }
        Found::Missing => &[KeyChoice::Generate, KeyChoice::Enter],
        Found::Unusable(why) => {
            println!("  {why}: it can't be kept, and is moved aside on writing");
            &[KeyChoice::Generate, KeyChoice::Enter]
        }
    };
    let choice = choices[Select::new()
        .with_prompt(title)
        .items(choices.iter().map(|c| c.label()))
        .default(0)
        .interact()?];
    let plan = match choice {
        KeyChoice::Keep => KeyPlan::Keep,
        KeyChoice::Generate => KeyPlan::Generate,
        KeyChoice::Enter => {
            let text = Input::<String>::new()
                .with_prompt("Key (32 bytes, hex)")
                .validate_with(|s: &String| parse_key(s).map(drop))
                .interact_text()?;
            KeyPlan::Import(subbit_core::Secret::new(
                parse_key(&text).map_err(Error::Invalid)?,
            ))
        }
    };
    let planned = Planned::new(dir, secret, &found, plan)?;
    if plan != KeyPlan::Keep
        && let Some(implied) = implies(secret, *planned.key.expose(), network)
    {
        println!("  new: {implied}");
    }
    if planned.replaces_key {
        println!("  {replacing}");
        let replace = Confirm::new()
            .with_prompt(format!("Replace {}?", secret.file))
            .default(false)
            .interact()?;
        if !replace {
            return Ok(Planned::new(dir, secret, &found, KeyPlan::Keep)?);
        }
    }
    Ok(planned)
}

/// `None`: claim's own wallet, at `wallet`.
fn ask_address(
    label: &str,
    wallet: &str,
    existing: Option<Address<kind::Shelley>>,
) -> Result<Option<Address<kind::Shelley>>, Error> {
    let mut items = vec![format!("Claim's own wallet ({wallet})")];
    if let Some(existing) = &existing {
        items.push(format!("Keep existing ({existing})"));
    }
    items.push("Enter an address".to_string());
    let default = items.len() - 2;
    let i = Select::new()
        .with_prompt(label)
        .items(&items)
        .default(default)
        .interact()?;
    match (i, existing) {
        (0, _) => Ok(None),
        (1, Some(existing)) => Ok(Some(existing)),
        _ => {
            let text = Input::<String>::new()
                .with_prompt(label)
                .validate_with(|s: &String| parse_address(s).map(drop))
                .interact_text()?;
            Ok(Some(parse_address(&text).map_err(Error::Invalid)?))
        }
    }
}

fn ask_offer(args: &SetupArgs, known: Offer) -> Result<Offer, Error> {
    heading(
        "Close period",
        "Gate's `terms.close_period`: how long a consumer's close waits for the provider to \
         settle.",
    );
    let close_period = match args.close_period {
        Some(d) => {
            given("close period", show_close_period(d));
            d
        }
        None => parse_close_period(
            &Input::<String>::new()
                .with_prompt("Close period")
                .default(show_close_period(known.close_period))
                .validate_with(|s: &String| parse_close_period(s).map(drop))
                .interact_text()?,
        )
        .map_err(Error::Invalid)?,
    };
    heading(
        "Confirmation depth",
        "Gate's `terms.confirmation_depth`: blocks before the provider treats a channel's \
         UTxO as settled.",
    );
    let confirmation_depth = match args.confirmation_depth {
        Some(n) => given("confirmation depth", n),
        None => Input::new()
            .with_prompt("Confirmation depth")
            .default(known.confirmation_depth)
            .interact_text()?,
    };
    heading(
        "Minimum IOU",
        "Gate's `terms.min_iou_amount`: the least first IOU a channel opens with, in \
         lovelace; keeps out dust channels.",
    );
    let min_iou_amount = match args.min_iou_amount {
        Some(n) => given("minimum IOU", n),
        None => Input::new()
            .with_prompt("Minimum IOU")
            .default(known.min_iou_amount)
            .interact_text()?,
    };
    Ok(Offer {
        close_period,
        confirmation_depth,
        min_iou_amount,
    })
}

/// What `plan` writes, and what it means.
fn review(dir: &Path, inputs: &Inputs, plan: &Plan) {
    let wallet = setup::wallet_address(inputs.network, *plan.keys.claim_wallet.key.expose());
    let or_wallet = |addr: &Option<Address<kind::Shelley>>| match addr {
        Some(addr) => addr.to_string(),
        None => format!("claim's wallet ({wallet})"),
    };
    let rows = [
        ("network", inputs.network.to_string()),
        ("Floe endpoint", inputs.floe.clone()),
        ("reference script host", or_wallet(&inputs.ref_script_host)),
        ("change address", or_wallet(&inputs.change_address)),
        ("close period", show_close_period(inputs.offer.close_period)),
        (
            "confirmation depth",
            inputs.offer.confirmation_depth.to_string(),
        ),
        ("minimum IOU", inputs.offer.min_iou_amount.to_string()),
        ("validator", setup::validator().to_string()),
        (
            "provider",
            setup::provider_hash(*plan.keys.provider.key.expose()).to_string(),
        ),
        ("claim wallet", format!("{wallet} (fund it)")),
    ];
    println!("\nReview");
    for (label, value) in rows {
        println!("  {label:<22} {value}");
    }
    println!("\nIn {}", dir.display());
    for planned in plan.keys.iter() {
        let path = planned.secret.file;
        let source = |s: &Source| match s {
            Source::Generated => "generate",
            Source::Imported => "import",
        };
        match &planned.action {
            Action::Keep => println!("  keep     {path}"),
            Action::Write(s) => println!("  {:<8} {path}", source(s)),
            Action::Replace { source: s, backup } => println!(
                "  replace  {path} ({}; old moved to {})",
                source(s),
                backup.strip_prefix(dir).unwrap_or(backup).display()
            ),
        }
    }
    for file in &plan.files {
        let verb = match file.change {
            Change::Create => "write",
            Change::Update => "update",
            Change::Unchanged => "same",
        };
        println!("  {verb:<8} {}", file.service.file());
    }
}

fn print_summary(summary: &setup::Summary) {
    println!("provider (terms.provider): {}", summary.provider);
    println!(
        "claim wallet ({}), fund it: {}",
        summary.network, summary.claim_wallet_address
    );
}

fn log_setup(result: Result<setup::Summary, Vec<String>>) -> ExitCode {
    match result {
        Ok(summary) => {
            tracing::info!(
                provider = %summary.provider,
                claim_wallet = %summary.claim_wallet_address,
                "provider_configs_ready"
            );
            ExitCode::SUCCESS
        }
        Err(failures) => {
            for failure in failures {
                tracing::error!(error = %failure, "setup_failed");
            }
            ExitCode::FAILURE
        }
    }
}

fn report(result: Result<setup::Summary, Vec<String>>, json: bool) -> Result<ExitCode, Error> {
    match result {
        Ok(summary) if json => println!("{}", serde_json::to_string(&summary)?),
        Ok(summary) => print_summary(&summary),
        Err(failures) => {
            for failure in failures {
                eprintln!("FAIL {failure}");
            }
            return Ok(ExitCode::FAILURE);
        }
    }
    Ok(ExitCode::SUCCESS)
}
