//! Workspace tasks: `cargo xtask <command>`; `cargo xtask --help` for the list.

mod build;
mod proc;
mod run;
mod text;
mod uplot;

use std::env;
use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

/// Workspace tasks.
#[derive(Parser)]
#[command(bin_name = "cargo xtask")]
struct Cli {
    #[command(subcommand)]
    task: Task,
}

#[derive(Subcommand)]
enum Task {
    /// Build canary and its sibling binaries (gate, index, claim).
    ///
    /// While a canary run is live, cargo runs under `taskset -c <build-cpus>`. Every build
    /// also copies the pinned uPlot (canary's dashboard charts) to
    /// target/<profile>/dashboard-vendor/, downloading it once into .cache/ (curl, tar).
    Build(build::BuildArgs),
    /// `build`, then run canary with the arguments after `--`.
    Canary(build::CanaryArgs),
    /// Start, watch, stop and tidy live canary runs.
    #[command(subcommand)]
    Run(run::RunCommand),
}

fn main() -> Result<()> {
    let after = format!(
        "RUNDIR defaults to `_runs/current`.\nenv: RUST_LOG for canary defaults to `{}`.",
        run::DEFAULT_RUST_LOG
    );
    let matches = Cli::command()
        .mut_subcommand("run", |r| r.after_help(after))
        .get_matches();
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());

    match cli.task {
        Task::Build(args) => {
            build::Built::for_host(&args)?.print();
            Ok(())
        }
        Task::Canary(args) => {
            let built = build::Built::for_host(&args.build)?;
            built.print();
            built.canary().exec(&args.canary_args)
        }
        Task::Run(cmd) => run::main(cmd),
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask must live directly under the workspace root")
        .to_path_buf()
}

fn cargo() -> String {
    env::var("CARGO").unwrap_or_else(|_| "cargo".to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn cli_is_well_formed() {
        use clap::CommandFactory;
        super::Cli::command().debug_assert();
    }
}
