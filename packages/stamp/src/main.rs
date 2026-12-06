//! Local test client, no network I/O: builds and applies envelopes you carry yourself.

use std::path::Path;

use clap::{Parser, Subcommand};
use subbit_stamp::local::{Config, Local};

#[derive(Parser)]
#[command(
    name = "subbit-stamp",
    about = "Manage client side L2 ops",
    version = subbit_build_info::version_line!(),
)]
struct Cli {
    #[command(flatten)]
    sources: subbit_config::Args,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Write a starter config to file.
    Init,
    /// Print the current status.
    Status,
    /// Build a request envelope for spending against a URL path.
    Request {
        path: String,
        /// Print as `{"subbit": "..."}` instead of raw base64.
        #[arg(long)]
        json: bool,
    },
    /// Apply a base64 response envelope.
    Response { body: String },
}

fn main() {
    let cli = Cli::parse();
    let sources = cli
        .sources
        .into_sources(Path::new("subbit-stamp-config.toml"), "SUBBIT_STAMP_");

    if let Cmd::Init = cli.cmd {
        let toml = toml::to_string_pretty(&Config::default()).expect("serialize config");
        std::fs::write(sources.first(), toml).expect("write config");
        println!("wrote {}", sources.first().display());
        return;
    }

    let config: Config = sources.load().expect("failed to load config");

    match cli.cmd {
        Cmd::Init => unreachable!(),
        Cmd::Status => {
            let spender = Local::build(&config).expect("build stamp");
            println!(
                "{}",
                serde_json::to_string_pretty(&spender.status()).expect("serialize status")
            );
        }
        Cmd::Request { path, json } => {
            let mut spender = Local::build(&config).expect("build stamp");
            // No interactive consent here, so a catalog miss is a hard failure.
            let envelope = spender
                .request(&path, &subbit_stamp::catalog::reject)
                .expect("request envelope");
            if json {
                let header = subbit_stamp::dialect::vanilla::HEADER;
                println!("{}", serde_json::json!({ header: envelope }));
            } else {
                println!("{envelope}");
            }
        }
        Cmd::Response { body } => {
            let mut spender = Local::build(&config).expect("build stamp");
            match spender.respond(&body) {
                Ok(()) => println!("()"),
                Err(e) => eprintln!("error: {e}"),
            }
        }
    }
}
