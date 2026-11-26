//! Periodically scrapes the spawned `subbit-gate`'s own `/metrics` endpoint and
//! appends each scrape to a JSONL file, kept out of canary's stdout so the round
//! log stays readable. Gate's real request-level counters (outcome/reason
//! breakdown, per-verb spend/refund counts: `packages/gate/src/metrics.rs`) are
//! otherwise invisible during a run.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Spawns a background poll loop against `metrics_url` every `interval`, appending
/// one line per scrape: `{"ts": <unix secs>, "metrics": {"<name{labels}>": value}}`,
/// or `{"ts": ..., "error": "..."}` when the scrape fails. Detached: runs for the
/// life of the process.
pub fn spawn(metrics_url: String, interval: Duration, path: PathBuf) {
    tokio::spawn(async move {
        let mut file = match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            Ok(f) => f,
            Err(e) => {
                println!("canary: gate metrics: can't open {}: {e}", path.display());
                return;
            }
        };
        let client = reqwest::Client::new();
        loop {
            tokio::time::sleep(interval).await;
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let record = match scrape(&client, &metrics_url).await {
                Ok(metrics) => serde_json::json!({ "ts": ts, "metrics": metrics }),
                Err(e) => serde_json::json!({ "ts": ts, "error": format!("{e:#}") }),
            };
            if let Err(e) = writeln!(file, "{record}") {
                println!("canary: gate metrics: write failed: {e}");
            }
        }
    });
}

pub(crate) async fn scrape(
    client: &reqwest::Client,
    url: &str,
) -> anyhow::Result<BTreeMap<String, serde_json::Value>> {
    let body = client.get(url).send().await?.text().await?;
    let mut metrics = BTreeMap::new();
    for line in body.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // `name{labels} value` -- the value is after the last space.
        let Some((name, value)) = line.rsplit_once(' ') else {
            continue;
        };
        let value = value.parse::<f64>().map_or_else(
            |_| serde_json::Value::String(value.into()),
            |v| serde_json::json!(v),
        );
        metrics.insert(name.to_string(), value);
    }
    Ok(metrics)
}
