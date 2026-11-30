//! Live run telemetry. Every `metrics_interval_secs` canary scrapes the spawned gate's,
//! index's and claim's `/metrics`, claim's `/landed`, samples `/proc` for all four
//! processes, folds in its own landed txs, derives the dashboard's numbers
//! ([`derive`], pure) and appends one JSONL line to `metrics_log`:
//!
//! ```text
//! {"ts": <unix secs>, "metrics": {<gate's map, unchanged>} | "error": "<gate scrape>",
//!  "index": {...} | {"error": ...}, "claim": {...} | {"error": ...},
//!  "proc": {"<name>": {"pid","ticks","rss_kb","threads","fds"} | {"pid","error"},
//!           "loadavg": [1, 5, 15] | {"error": ...}},
//!  "landed": [{"who": "canary"|"claim", "id", "height", "size", "steps", "mem", "fee"}],
//!  "retracted": ["<tx id>"], "derived": <derive::Snapshot>}
//! ```
//!
//! `landed`/`retracted` hold only what changed since the previous line. With
//! `dashboard_listen` set, the same snapshots are served (see [`server`]).

pub mod derive;
mod procfs;
mod prom;
mod server;

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use derive::{CanaryChange, ClaimLanded, State, Tick};
use subbit_console::Landing;

pub use prom::scrape;

/// What the orchestrator tells the telemetry loop: canary's own landed txs (drained from its
/// console after every flush), the tip its lifecycle last saw, and how many consumers are
/// live.
#[derive(Default)]
pub struct Feed {
    live_consumers: AtomicU64,
    canary_tip: AtomicU64,
    landings: Mutex<Vec<Landing>>,
}

impl Feed {
    pub fn set_live(&self, n: usize) {
        self.live_consumers.store(n as u64, Ordering::Relaxed);
    }

    pub fn set_tip(&self, tip: u64) {
        self.canary_tip.fetch_max(tip, Ordering::Relaxed);
    }

    pub fn push(&self, landings: Vec<Landing>) {
        self.landings
            .lock()
            .expect("feed poisoned")
            .extend(landings);
    }

    fn take(&self) -> Vec<Landing> {
        std::mem::take(&mut *self.landings.lock().expect("feed poisoned"))
    }
}

/// Where the spawned processes are reached and sampled.
pub struct Targets {
    pub gate_metrics: String,
    pub index_metrics: String,
    /// Claim's telemetry listener, `http://host:port` (`/metrics`, `/landed`).
    pub claim_base: String,
    /// `(name, pid)` of each process to sample; canary itself is added here.
    pub pids: Vec<(&'static str, u32)>,
}

pub struct Settings {
    pub interval: Duration,
    pub metrics_log: Option<PathBuf>,
    pub dashboard: Option<SocketAddr>,
}

/// Starts the loop (and the dashboard, if asked for). Runs for the life of the process. Only
/// a log that cannot be opened or a dashboard address that cannot be bound is an error.
pub async fn spawn(feed: Arc<Feed>, targets: Targets, settings: Settings) -> anyhow::Result<()> {
    let state = Arc::new(Mutex::new(State::default()));
    let mut file = match &settings.metrics_log {
        Some(path) => Some(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .with_context(|| format!("opening metrics_log {}", path.display()))?,
        ),
        None => None,
    };
    if let Some(addr) = settings.dashboard {
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .with_context(|| format!("binding dashboard_listen {addr}"))?;
        println!("canary: dashboard at http://{addr}/");
        let router = server::router(Arc::clone(&state), settings.interval);
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, router).await {
                println!("canary: dashboard server exited: {e}");
            }
        });
    }
    let mut pids = targets.pids.clone();
    pids.push(("canary", std::process::id()));
    let clk_tck = procfs::clk_tck();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(settings.interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            let since = state
                .lock()
                .expect("telemetry state poisoned")
                .claim_since();
            let landed_url = format!("{}/landed?since_height={since}", targets.claim_base);
            let claim_metrics = format!("{}/metrics", targets.claim_base);
            let (gate, index, claim, claim_landed) = tokio::join!(
                scrape(&client, &targets.gate_metrics),
                scrape(&client, &targets.index_metrics),
                scrape(&client, &claim_metrics),
                fetch_landed(&client, &landed_url),
            );
            let procs: Vec<_> = pids
                .iter()
                .map(|(n, pid)| (*n, *pid, procfs::sample(*pid)))
                .collect();
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0.0, |d| d.as_secs_f64());
            let tick = Tick {
                ts,
                gate: gate.map_err(|e| format!("{e:#}")),
                index: index.map_err(|e| format!("{e:#}")),
                claim: claim.map_err(|e| format!("{e:#}")),
                claim_landed: claim_landed
                    .map(|records| ClaimLanded { since, records })
                    .map_err(|e| format!("{e:#}")),
                canary: feed
                    .take()
                    .into_iter()
                    .map(|l| match l {
                        Landing::Landed(l) => CanaryChange::Landed(l),
                        Landing::RolledBack(id) => CanaryChange::RolledBack(id),
                    })
                    .collect(),
                canary_tip: feed.canary_tip.load(Ordering::Relaxed),
                procs: procs
                    .iter()
                    .map(|(n, _, s)| (n.to_string(), s.clone()))
                    .collect(),
                loadavg: procfs::loadavg(),
                clk_tck,
                live_consumers: feed.live_consumers.load(Ordering::Relaxed),
            };
            let raw = raw_record(&tick, &procs);
            let observed = state
                .lock()
                .expect("telemetry state poisoned")
                .observe(tick);
            if let Some(file) = file.as_mut() {
                let mut record = raw;
                record["landed"] = serde_json::json!(observed.landed);
                record["retracted"] = serde_json::json!(observed.retracted);
                record["derived"] = serde_json::json!(observed.snapshot);
                if let Err(e) = writeln!(file, "{record}") {
                    println!("canary: metrics_log write failed: {e}");
                }
            }
        }
    });
    Ok(())
}

async fn fetch_landed(
    client: &reqwest::Client,
    url: &str,
) -> anyhow::Result<Vec<subbit_tx::lifecycle::Landed>> {
    Ok(client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

/// The JSONL line's scraped half: `ts` and `metrics` exactly as before, then the rest.
fn raw_record(
    tick: &Tick,
    procs: &[(&'static str, u32, Result<derive::ProcSample, String>)],
) -> serde_json::Value {
    use serde_json::json;
    let or_error = |r: &Result<derive::Prom, String>| match r {
        Ok(m) => json!(m),
        Err(e) => json!({ "error": e }),
    };
    let mut record = json!({ "ts": tick.ts as u64 });
    match &tick.gate {
        Ok(m) => record["metrics"] = json!(m),
        Err(e) => record["error"] = json!(e),
    }
    record["index"] = or_error(&tick.index);
    record["claim"] = or_error(&tick.claim);
    let mut proc = serde_json::Map::new();
    for (name, pid, sample) in procs {
        let mut entry = match sample {
            Ok(s) => json!(s),
            Err(e) => json!({ "error": e }),
        };
        entry["pid"] = json!(pid);
        proc.insert(name.to_string(), entry);
    }
    proc.insert(
        "loadavg".into(),
        match &tick.loadavg {
            Ok(l) => json!(l),
            Err(e) => json!({ "error": e }),
        },
    );
    record["proc"] = serde_json::Value::Object(proc);
    record
}
