//! `cargo xtask build` and `cargo xtask canary`: build canary and its sibling binaries, and
//! put the dashboard's uPlot beside them (see [`crate::uplot`]).

use std::env;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;

use anyhow::{Context, Result};
use clap::{ArgAction, Args};

use crate::proc::Run;
use crate::{cargo, run, uplot, workspace_root};

const PACKAGE_BINS: &[(&str, &str)] = &[
    ("subbit-canary", "canary"),
    ("subbit-gate", "subbit-gate"),
    ("subbit-index", "lineage-index"),
    ("subbit-claim", "subbit-claim"),
];

pub struct Built {
    pub profile: &'static str,
    pub binaries: Vec<(&'static str, PathBuf)>,
}

impl Built {
    /// Builds, under `taskset -c <build cpus>` if a canary run is live and pinning is on.
    pub fn for_host(args: &BuildArgs) -> Result<Self> {
        let pin = if args.cpus.pin {
            run::Live::find(&workspace_root())?.map(|live| {
                println!(
                    "cargo xtask: a canary run is live ({live}); building on cpus {}",
                    args.cpus.build
                );
                args.cpus.build.as_str()
            })
        } else {
            None
        };
        Self::cargo_build(args.release, pin)
    }

    fn cargo_build(release: bool, pin: Option<&str>) -> Result<Self> {
        let root = workspace_root();
        let mut cmd = match pin {
            Some(cpus) => {
                let mut cmd = Command::new("taskset");
                cmd.arg("-c").arg(cpus).arg(cargo());
                cmd
            }
            None => Command::new(cargo()),
        };
        cmd.current_dir(&root)
            .arg("build")
            .arg("--manifest-path")
            .arg(root.join("Cargo.toml"));
        if release {
            cmd.arg("--release");
        }
        for (package, bin) in PACKAGE_BINS {
            cmd.arg("-p").arg(package).arg("--bin").arg(bin);
        }
        cmd.run()?;

        let profile = if release { "release" } else { "debug" };
        let dir = target_dir()?.join(profile);
        let binaries = PACKAGE_BINS
            .iter()
            .map(|(_, name)| {
                (
                    *name,
                    dir.join(format!("{name}{}", env::consts::EXE_SUFFIX)),
                )
            })
            .collect();
        uplot::vendor(&root, &dir)?;

        Ok(Self { profile, binaries })
    }

    pub fn canary(&self) -> Canary {
        Canary(self.binaries[0].1.clone())
    }

    pub fn print(&self) {
        let dir = self.binaries[0]
            .1
            .parent()
            .expect("binary paths always have a parent")
            .display();
        println!(
            "cargo xtask: built {} profile binaries in {}",
            self.profile, dir
        );
        for (name, path) in &self.binaries {
            println!("  {name}: {}", path.display());
        }
    }
}

/// A built canary binary.
pub struct Canary(PathBuf);

impl Canary {
    /// Where `build --release` puts canary, without building.
    pub fn release() -> Result<Self> {
        let path = target_dir()?
            .join("release")
            .join(format!("canary{}", env::consts::EXE_SUFFIX));
        anyhow::ensure!(path.is_file(), "no release canary at {}", path.display());
        Ok(Self(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Replaces this process with canary.
    pub fn exec(&self, args: &[String]) -> Result<()> {
        Command::new(&self.0).args(args).replace()
    }
}

/// A `taskset -c` cpu list, e.g. `0-1` or `4,6-11`.
#[derive(Debug, Clone)]
pub struct CpuList(String);

impl CpuList {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for CpuList {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, String> {
        if !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_digit() || c == ',' || c == '-')
        {
            Ok(Self(s.to_string()))
        } else {
            Err(format!("`{s}` is not a cpu list (e.g. 0-1 or 4,6-11)"))
        }
    }
}

impl fmt::Display for CpuList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<OsStr> for CpuList {
    fn as_ref(&self) -> &OsStr {
        self.0.as_ref()
    }
}

const DEFAULT_PROVIDER_CPUS: &str = "0-1";
const DEFAULT_CANARY_CPUS: &str = "4-11";
const DEFAULT_BUILD_CPUS: &str = "2-3";

/// Where each kind of process runs while a canary run is live. Linux; the defaults suit the
/// bench laptop.
#[derive(Debug, Clone, Args)]
pub struct Cpus {
    /// Gate, index and claim, pinned by scripts/canary/pin.sh.
    #[arg(long = "provider-cpus", value_name = "LIST", default_value = DEFAULT_PROVIDER_CPUS)]
    pub provider: CpuList,
    /// Canary itself.
    #[arg(long = "canary-cpus", value_name = "LIST", default_value = DEFAULT_CANARY_CPUS)]
    pub canary: CpuList,
    /// Cargo builds while a canary run is live.
    #[arg(long = "build-cpus", value_name = "LIST", default_value = DEFAULT_BUILD_CPUS)]
    pub build: CpuList,
    /// No pinning at all.
    #[arg(long = "no-pin", action = ArgAction::SetFalse)]
    pub pin: bool,
}

impl Default for Cpus {
    fn default() -> Self {
        let list = |s: &str| CpuList::from_str(s).expect("default cpu lists are valid");
        Self {
            provider: list(DEFAULT_PROVIDER_CPUS),
            canary: list(DEFAULT_CANARY_CPUS),
            build: list(DEFAULT_BUILD_CPUS),
            pin: true,
        }
    }
}

#[derive(Debug, Default, Args)]
pub struct BuildArgs {
    /// Build the release profile.
    #[arg(long)]
    pub release: bool,
    #[command(flatten)]
    pub cpus: Cpus,
}

#[derive(Debug, Args)]
pub struct CanaryArgs {
    #[command(flatten)]
    pub build: BuildArgs,
    /// Arguments for canary itself, after `--`.
    #[arg(last = true, value_name = "CANARY ARGS")]
    pub canary_args: Vec<String>,
}

/// Cargo's target dir. The `cargo xtask` alias builds xtask into `<target>/<profile>/` with
/// the same cargo config and env as the builds it runs, so this is where those land too.
fn target_dir() -> Result<PathBuf> {
    let exe = env::current_exe().context("locating xtask")?;
    exe.parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .context("xtask is not in a cargo target dir")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_lists() {
        assert!("0-1".parse::<CpuList>().is_ok());
        assert!("4,6-11".parse::<CpuList>().is_ok());
        assert!("".parse::<CpuList>().is_err());
        assert!("a-b".parse::<CpuList>().is_err());
        let _ = Cpus::default(); // the default lists parse
    }
}
