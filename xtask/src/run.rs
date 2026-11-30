//! `cargo xtask run ...`: start, watch, stop and tidy live canary runs, one run dir each under
//! `_runs/`. Linux only: it leans on `/proc` and `taskset`.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use clap::{ArgAction, Args, Subcommand};

use crate::build::{BuildArgs, Built, Canary, Cpus};
use crate::proc::{self, Run, Signal};
use crate::text;
use crate::workspace_root;

pub const DEFAULT_RUST_LOG: &str = "warn,subbit_console::tx::submit=info,subbit_claim=info";
const RUNS: &str = "_runs";
const CURRENT: &str = "current";
const STOP_WAIT: Duration = Duration::from_secs(120);
const WATCH_STALL_SECS: &str = "900";
const PIN_SCRIPT: &str = "scripts/canary/pin.sh";

/// `cargo xtask run`. RUNDIR defaults to `_runs/current`.
#[derive(Debug, Subcommand)]
pub enum RunCommand {
    /// Release build, then launch canary detached in a new run dir.
    ///
    /// The run dir `_runs/<UTC yyyymmddTHHMM>-<name>/` holds run.toml (the config, mode
    /// 0600), run.log, metrics.jsonl, notes.txt, canary.pid and pin.pid; `_runs/current`
    /// points at the newest. Refuses while a run is live, or when `canary status` finds
    /// channels of this config's keys. Canary runs in its own process group, so closing the
    /// terminal does not stop it. METRICS_LOG is always set to <rundir>/metrics.jsonl.
    Start(StartArgs),
    /// Alive or not, round, alerts, and the latest derived telemetry snapshot.
    Status { rundir: Option<PathBuf> },
    /// SIGINT canary, wait for it to exit (120 s), then `status`, `tidy`, `status`.
    Stop(StopArgs),
    /// `tidy` and `status` for a run dir's run.toml or a config (no run may be live).
    Tidy {
        #[arg(value_name = "RUNDIR|CONFIG")]
        target: PathBuf,
    },
    /// `scripts/canary/watch2.sh <rundir> 900`.
    Watch { rundir: Option<PathBuf> },
}

pub fn main(cmd: RunCommand) -> Result<()> {
    anyhow::ensure!(cfg!(target_os = "linux"), "needs Linux (/proc, taskset)");
    match cmd {
        RunCommand::Start(args) => start(args),
        RunCommand::Status { rundir } => status(&RunDir::resolve(rundir)?),
        RunCommand::Stop(args) => stop(args),
        RunCommand::Tidy { target } => tidy(target),
        RunCommand::Watch { rundir } => watch(&RunDir::resolve(rundir)?),
    }
}

// ---------------------------------------------------------------------------------------------
// Arguments

#[derive(Debug, Args)]
pub struct StartArgs {
    /// The canary config.
    #[arg(value_name = "CONFIG")]
    config: PathBuf,
    /// The run's name in its dir name; defaults to the config's file stem.
    #[arg(long)]
    name: Option<RunName>,
    #[command(flatten)]
    cpus: Cpus,
}

/// A run name: letters, digits, `-`, `_` or `.`.
#[derive(Debug, Clone)]
struct RunName(String);

impl FromStr for RunName {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, String> {
        if !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        {
            Ok(Self(s.to_string()))
        } else {
            Err(format!("`{s}`: use letters, digits, `-`, `_` or `.`"))
        }
    }
}

#[derive(Debug, Args)]
pub struct StopArgs {
    rundir: Option<PathBuf>,
    /// Skip the `tidy` after canary exits.
    #[arg(long = "no-tidy", action = ArgAction::SetFalse)]
    tidy: bool,
}

// ---------------------------------------------------------------------------------------------
// Run dir

/// One run's directory under `_runs/`, and the files xtask and canary keep in it.
pub struct RunDir(PathBuf);

impl RunDir {
    const CONFIG: &str = "run.toml";
    const LOG: &str = "run.log";
    const METRICS: &str = "metrics.jsonl";
    const NOTES: &str = "notes.txt";
    const CANARY_PID: &str = "canary.pid";
    const PIN_PID: &str = "pin.pid";
    const PIN_LOG: &str = "pin.log";

    /// `<rundir>` or `_runs/current`, symlinks resolved; it must hold a config.
    fn resolve(arg: Option<PathBuf>) -> Result<Self> {
        let dir = arg.unwrap_or_else(|| workspace_root().join(RUNS).join(CURRENT));
        let dir = dir
            .canonicalize()
            .with_context(|| format!("no run dir at {}", dir.display()))?;
        let run = Self(dir);
        anyhow::ensure!(
            run.config().is_file(),
            "{run} is not a run dir (no {})",
            Self::CONFIG
        );
        Ok(run)
    }

    /// A new, empty `_runs/<UTC yyyymmddTHHMM>-<name>/`.
    fn create(root: &Path, name: &str) -> Result<Self> {
        let dir = root
            .join(RUNS)
            .join(format!("{}-{name}", utc("%Y%m%dT%H%M")));
        anyhow::ensure!(!dir.exists(), "{} already exists", dir.display());
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        Ok(Self(dir))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn config(&self) -> PathBuf {
        self.file(Self::CONFIG)
    }

    fn log(&self) -> PathBuf {
        self.file(Self::LOG)
    }

    fn canary_pid(&self) -> Option<u32> {
        read_pid(&self.file(Self::CANARY_PID))
    }

    fn pin_pid(&self) -> Option<u32> {
        read_pid(&self.file(Self::PIN_PID))
    }

    /// Writes the config to a new file only its owner can read.
    fn write_config(&self, text: &str) -> Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let path = self.config();
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("creating {}", path.display()))?;
        f.write_all(text.as_bytes())?;
        Ok(())
    }

    fn append_notes(&self, text: &str) -> Result<()> {
        let path = self.file(Self::NOTES);
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut f| f.write_all(text.as_bytes()))
            .with_context(|| format!("writing {}", path.display()))
    }

    /// Points `_runs/current` here.
    fn make_current(&self) -> Result<()> {
        let current = self.0.parent().expect("run dir has a parent").join(CURRENT);
        if current.symlink_metadata().is_ok() {
            fs::remove_file(&current).with_context(|| format!("removing {}", current.display()))?;
        }
        std::os::unix::fs::symlink(self.0.file_name().expect("run dir has a name"), &current)
            .with_context(|| format!("linking {}", current.display()))
    }

    /// The env every canary invocation of a run gets: `METRICS_LOG` into the run dir (canary's
    /// config loader merges unprefixed env vars over the TOML).
    fn canary_env(&self, cmd: &mut Command) {
        cmd.env("METRICS_LOG", self.file(Self::METRICS));
    }

    /// `[taskset -c <cpus>] canary --config <config> run`, detached. taskset execs in place,
    /// so the spawned pid is canary's; it is also written to the run dir.
    fn launch_canary(&self, root: &Path, canary: &Canary, cpus: &Cpus) -> Result<u32> {
        let mut cmd = if cpus.pin {
            let mut cmd = Command::new("taskset");
            cmd.args(["-c", cpus.canary.as_str()]).arg(canary.path());
            cmd
        } else {
            Command::new(canary.path())
        };
        cmd.arg("--config")
            .arg(self.config())
            .arg("run")
            .current_dir(root)
            .env("RUST_LOG", rust_log());
        self.canary_env(&mut cmd);
        let mut child = cmd.detach(&self.log())?;
        let pid = child.id();
        fs::write(self.file(Self::CANARY_PID), format!("{pid}\n"))?;
        std::thread::sleep(Duration::from_secs(1));
        if let Some(status) = child.try_wait()? {
            bail!(
                "canary exited at once ({status}); see {}",
                self.log().display()
            );
        }
        Ok(pid)
    }

    /// The pin script on this run dir, detached; it exits by itself once canary is gone.
    fn launch_pin(&self, root: &Path, cpus: &Cpus) -> Result<u32> {
        let child = Command::new(root.join(PIN_SCRIPT))
            .arg(&self.0)
            .env("PROVIDER_CPUS", &cpus.provider)
            .env("CANARY_CPUS", &cpus.canary)
            .current_dir(root)
            .detach(&self.file(Self::PIN_LOG))?;
        let pid = child.id();
        fs::write(self.file(Self::PIN_PID), format!("{pid}\n"))?;
        Ok(pid)
    }
}

impl fmt::Display for RunDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.display().fmt(f)
    }
}

fn read_pid(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn is_canary(pid: u32) -> bool {
    proc::is_named(pid, "canary")
}

/// The pin script runs as `bash .../pin.sh`, so it is found by its command line.
fn is_pin(pid: u32) -> bool {
    proc::cmdline_contains(pid, PIN_SCRIPT)
}

// ---------------------------------------------------------------------------------------------
// Liveness

/// A live canary process.
pub enum Live {
    /// Started by `run start`, from this run dir.
    Run { dir: RunDir, pid: u32 },
    /// Some other process named `canary`.
    Stray { pid: u32 },
}

impl Live {
    /// The first live canary: a run dir's canary pid that is alive and is canary, or failing
    /// that any process named `canary`.
    pub fn find(root: &Path) -> Result<Option<Self>> {
        if let Ok(entries) = fs::read_dir(root.join(RUNS)) {
            for entry in entries.flatten() {
                let dir = RunDir(entry.path());
                if dir.0.file_name().is_some_and(|n| n == CURRENT) {
                    continue;
                }
                if let Some(pid) = dir.canary_pid()
                    && is_canary(pid)
                {
                    return Ok(Some(Self::Run { dir, pid }));
                }
            }
        }
        let stray = proc::pids_named("canary")?.into_iter().next();
        Ok(stray.map(|pid| Self::Stray { pid }))
    }
}

impl fmt::Display for Live {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Live::Run { dir, pid } => write!(f, "pid {pid}, {dir}"),
            Live::Stray { pid } => write!(f, "pid {pid}, outside any run dir"),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// start

fn start(args: StartArgs) -> Result<()> {
    let root = workspace_root();
    if let Some(l) = Live::find(&root)? {
        bail!("a canary run is live ({l})");
    }
    let config_text = fs::read_to_string(&args.config)
        .with_context(|| format!("reading {}", args.config.display()))?;
    let config: toml::Table = toml::from_str(&config_text)
        .with_context(|| format!("parsing {}", args.config.display()))?;
    let dashboard = config.get("dashboard_listen").and_then(|v| v.as_str());
    let name = match args.name {
        Some(n) => n.0,
        None => args
            .config
            .file_stem()
            .context("config path has no file name")?
            .to_string_lossy()
            .into_owned(),
    };

    let built = Built::for_host(&BuildArgs {
        release: true,
        cpus: args.cpus.clone(),
    })?;
    built.print();
    let canary = built.canary();

    let run = RunDir::create(&root, &name)?;
    if let Err(e) = prepare(&root, &run, &canary, &config_text, &built, &args.cpus) {
        // Nothing launched: do not leave a stray copy of the config behind.
        let _ = fs::remove_dir_all(&run.0);
        return Err(e);
    }

    let canary_pid = run.launch_canary(&root, &canary, &args.cpus)?;
    let pin_pid = if args.cpus.pin {
        Some(run.launch_pin(&root, &args.cpus)?)
    } else {
        None
    };
    run.make_current()?;

    println!("cargo xtask: canary pid {canary_pid} running in {run}");
    if let Some(pid) = pin_pid {
        println!("cargo xtask: pinning pid {pid}");
    }
    if let Some(addr) = dashboard {
        println!("cargo xtask: dashboard http://{addr}/");
    }
    Ok(())
}

/// Everything before launch: the config, preflight `status`, wallet totals, notes.
fn prepare(
    root: &Path,
    run: &RunDir,
    canary: &Canary,
    config_text: &str,
    built: &Built,
    cpus: &Cpus,
) -> Result<()> {
    run.write_config(config_text)?;

    let (ok, out) = canary.run(&run.config(), Some(run), "status")?;
    anyhow::ensure!(ok, "preflight status failed");
    match text::belong_count(&out) {
        Some(0) => {}
        Some(n) => bail!("{n} channel(s) on chain belong to this config's keys"),
        None => bail!("preflight: no channel count in status output"),
    }

    let mut wallets = String::new();
    for which in ["main", "claim"] {
        let out = Command::new(root.join("scripts/canary/wallet.sh"))
            .arg(run.config())
            .arg(which)
            .current_dir(root)
            .output_text()?;
        // wallet.sh's grep also lets through compiler warnings that mention `wallet::`.
        for line in out
            .lines()
            .filter(|l| l.contains("wallet: <addr>") || l.contains(" total: "))
        {
            println!("{line}");
            wallets.push_str(&format!("  {line}\n"));
        }
    }

    let commit = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(root)
        .output_text()?;
    let changed = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(root)
        .output_text()?
        .lines()
        .count();
    let tree = if changed == 0 {
        "clean".to_string()
    } else {
        format!("dirty, {changed} changed path(s)")
    };
    let mut notes = format!(
        "start: {}\ncommit: {commit} ({tree})\nbinaries:\n",
        utc(ISO)
    );
    for (name, path) in &built.binaries {
        let mtime = mtime(path)
            .and_then(|t| jiff::Timestamp::try_from(t).ok())
            .map_or_else(|| "-".into(), |t| t.strftime(ISO).to_string());
        notes.push_str(&format!("  {name}: {} ({mtime})\n", path.display()));
    }
    if cpus.pin {
        notes.push_str(&format!(
            "cpus: providers {}, canary {}, builds {}\n",
            cpus.provider, cpus.canary, cpus.build
        ));
    } else {
        notes.push_str("cpus: not pinned\n");
    }
    notes.push_str(&format!("RUST_LOG: {}\n", rust_log()));
    notes.push_str(&format!("wallets before:\n{wallets}"));
    run.append_notes(&notes)
}

// ---------------------------------------------------------------------------------------------
// status

fn status(run: &RunDir) -> Result<()> {
    println!("run: {run}");
    let now = SystemTime::now();
    let state = match run.canary_pid() {
        Some(pid) if is_canary(pid) => {
            let up = mtime(&run.file(RunDir::CANARY_PID))
                .and_then(|s| now.duration_since(s).ok())
                .map_or_else(|| "-".into(), |d| fmt_secs(d.as_secs()));
            format!("alive, pid {pid}, up {up}")
        }
        Some(pid) => format!("not running (pid {pid})"),
        None => "never started".into(),
    };
    println!("canary: {state}");
    let pin = match run.pin_pid() {
        Some(p) if is_pin(p) => format!("running, pid {p}"),
        Some(_) => "exited".into(),
        None => "not started".into(),
    };
    println!("pinning: {pin}");

    let log = run.log();
    if let Some(m) = mtime(&log) {
        let age = now.duration_since(m).unwrap_or_default().as_secs();
        println!("log: last write {} ago", fmt_secs(age));
    }
    let (round, alerts, alert_count) = scan_log(&log)?;
    println!("round: {}", round.as_deref().unwrap_or("-"));
    println!("alerts: {alert_count}");
    for a in &alerts {
        println!("  {a}");
    }

    match read_tail_derived(&run.file(RunDir::METRICS))? {
        Some(d) => {
            let ts = d.get("ts").and_then(|v| v.as_f64());
            let age = ts.map(|ts| {
                let now = now
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs_f64();
                fmt_secs((now - ts).max(0.0) as u64)
            });
            println!(
                "telemetry ({} ago):",
                age.unwrap_or_else(|| "unknown time".into())
            );
            for line in text::summarize_derived(&d) {
                println!("  {line}");
            }
        }
        None => println!("telemetry: none yet"),
    }
    Ok(())
}

/// The last round line, the last few alert lines and how many alert lines there are.
fn scan_log(log: &Path) -> Result<(Option<String>, Vec<String>, usize)> {
    const SHOW: usize = 5;
    let Ok(file) = File::open(log) else {
        return Ok((None, Vec::new(), 0));
    };
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    let mut round = None;
    let mut alerts = std::collections::VecDeque::new();
    let mut count = 0;
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.trim_end();
        if text::is_round_line(line) {
            round = Some(truncate(line, 300));
        }
        if text::is_alert(line) {
            count += 1;
            if alerts.len() == SHOW {
                alerts.pop_front();
            }
            alerts.push_back(truncate(line, 300));
        }
    }
    Ok((round, alerts.into(), count))
}

fn truncate(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}...", &s[..i]),
        None => s.to_string(),
    }
}

/// The last derived snapshot in the metrics log, reading back from the end in growing chunks
/// so a long run's file is not read whole.
fn read_tail_derived(path: &Path) -> Result<Option<serde_json::Value>> {
    let Ok(mut file) = File::open(path) else {
        return Ok(None);
    };
    let len = file.metadata()?.len();
    let mut chunk = 256 * 1024;
    loop {
        let from = len.saturating_sub(chunk);
        file.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let text = String::from_utf8_lossy(&bytes);
        // The first line of a partial chunk is cut; `last_derived` skips what does not parse.
        if let Some(d) = text::last_derived(&text) {
            return Ok(Some(d));
        }
        if from == 0 {
            return Ok(None);
        }
        chunk *= 4;
    }
}

fn fmt_secs(s: u64) -> String {
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 {
        format!("{h}h{m:02}m{s:02}s")
    } else if m > 0 {
        format!("{m}m{s:02}s")
    } else {
        format!("{s}s")
    }
}

fn mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

// ---------------------------------------------------------------------------------------------
// stop, tidy, watch

fn stop(args: StopArgs) -> Result<()> {
    let run = RunDir::resolve(args.rundir)?;
    let mut notes = format!("stop: {}\n", utc(ISO));
    match run.canary_pid() {
        Some(pid) if is_canary(pid) => {
            println!("cargo xtask: SIGINT to canary pid {pid}");
            proc::signal(pid, Signal::INT)?;
            notes.push_str(&format!("  SIGINT to canary pid {pid}\n"));
            let t0 = Instant::now();
            while is_canary(pid) {
                if t0.elapsed() > STOP_WAIT {
                    run.append_notes(&notes)?;
                    bail!(
                        "canary pid {pid} still running {} s after SIGINT",
                        STOP_WAIT.as_secs()
                    );
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            println!("cargo xtask: canary exited after {:.0?}", t0.elapsed());
            notes.push_str(&format!("  canary exited after {:.0?}\n", t0.elapsed()));
        }
        _ => {
            println!("cargo xtask: canary is not running");
            notes.push_str("  canary was not running\n");
        }
    }
    if let Some(p) = run.pin_pid()
        && is_pin(p)
    {
        println!("cargo xtask: stopping pinning pid {p}");
        proc::signal(p, Signal::TERM)?;
        notes.push_str(&format!("  stopped pinning pid {p}\n"));
    }

    let canary = Canary::release()?;
    let config = run.config();
    let (_, out) = canary.run(&config, Some(&run), "status")?;
    record_status(&out, &mut notes);
    let result = if args.tidy {
        tidy_and_status(&canary, &config, Some(&run), &mut notes)
    } else {
        notes.push_str("  not tidied\n");
        Ok(())
    };
    run.append_notes(&notes)?;
    result
}

fn tidy(target: PathBuf) -> Result<()> {
    if let Some(l) = Live::find(&workspace_root())? {
        bail!("a canary run is live ({l}); stop it before tidying");
    }
    let (config, run) = if target.is_dir() {
        let run = RunDir::resolve(Some(target))?;
        (run.config(), Some(run))
    } else {
        anyhow::ensure!(target.is_file(), "{} does not exist", target.display());
        (target, None)
    };
    let built = Built::for_host(&BuildArgs {
        release: true,
        ..BuildArgs::default()
    })?;
    let mut notes = format!("tidy: {}\n", utc(ISO));
    let result = tidy_and_status(&built.canary(), &config, run.as_ref(), &mut notes);
    if let Some(run) = &run {
        run.append_notes(&notes)?;
    }
    result
}

/// `tidy` (once more if it asks), then `status`, recording both in `notes`.
fn tidy_and_status(
    canary: &Canary,
    config: &Path,
    run: Option<&RunDir>,
    notes: &mut String,
) -> Result<()> {
    let mut tidied = false;
    for attempt in 1..=2 {
        let (ok, out) = canary.run(config, run, "tidy")?;
        tidied = ok;
        notes.push_str(&format!(
            "  tidy #{attempt}: {}\n",
            if ok { "ok" } else { "failed" }
        ));
        let lines: Vec<&str> = out.lines().filter(|l| l.contains("tidy")).collect();
        for line in &lines[lines.len().saturating_sub(3)..] {
            notes.push_str(&format!("    {}\n", truncate(line, 300)));
        }
        if !text::tidy_says_again(&out) {
            break;
        }
        println!("cargo xtask: tidy asked to be run again");
    }
    let (_, out) = canary.run(config, run, "status")?;
    record_status(&out, notes);
    report_status(&out, tidied)
}

fn record_status(out: &str, notes: &mut String) {
    for line in out.lines().filter(|l| l.starts_with("canary status:")) {
        notes.push_str(&format!("  {line}\n"));
    }
}

fn report_status(status_out: &str, tidied: bool) -> Result<()> {
    match text::belong_count(status_out) {
        Some(0) if tidied => {
            println!("cargo xtask: tidy done, no channels of this run left");
            Ok(())
        }
        Some(n) => bail!("{n} channel(s) of this run still on chain"),
        None => bail!("no channel count in status output"),
    }
}

fn watch(run: &RunDir) -> Result<()> {
    Command::new(workspace_root().join("scripts/canary/watch2.sh"))
        .arg(&run.0)
        .arg(WATCH_STALL_SECS)
        .replace()
}

impl Canary {
    /// Runs `canary --config <config> <sub>` with its output echoed; whether it succeeded, and
    /// its output. `run`: the run's env, if any.
    fn run(&self, config: &Path, run: Option<&RunDir>, sub: &str) -> Result<(bool, String)> {
        let mut cmd = Command::new(self.path());
        cmd.arg("--config")
            .arg(config)
            .arg(sub)
            .current_dir(workspace_root())
            .env("RUST_LOG", rust_log());
        if let Some(run) = run {
            run.canary_env(&mut cmd);
        }
        cmd.tee()
    }
}

// ---------------------------------------------------------------------------------------------
// Helpers

fn rust_log() -> String {
    std::env::var("RUST_LOG").unwrap_or_else(|_| DEFAULT_RUST_LOG.to_string())
}

const ISO: &str = "%Y-%m-%dT%H:%M:%SZ";

fn utc(format: &str) -> String {
    jiff::Timestamp::now().strftime(format).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_names() {
        assert!("smoke-a_1.x".parse::<RunName>().is_ok());
        assert!("".parse::<RunName>().is_err());
        assert!("a/b".parse::<RunName>().is_err());
    }

    #[test]
    fn formats_durations() {
        assert_eq!(fmt_secs(5), "5s");
        assert_eq!(fmt_secs(65), "1m05s");
        assert_eq!(fmt_secs(3723), "1h02m03s");
    }

    #[test]
    fn truncates_on_char_boundary() {
        assert_eq!(truncate("abc", 5), "abc");
        assert_eq!(truncate("ééé", 2), "éé...");
    }
}
