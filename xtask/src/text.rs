//! Pure text and JSON extraction for `cargo xtask run`: no files, no processes.

use serde_json::Value;

/// Log lines `run status` counts as alerts (the same set as `scripts/canary/watch2.sh`, less
/// its `spawning stopped`, which is routine).
pub const ALERT_PATTERNS: &[&str] = &[
    "panicked",
    "gave up after",
    "TooManyFailures",
    "L2 FLAT",
    "aborted",
    "Error:",
];

/// From `canary status` output: how many channels belong to this run's keys.
pub fn belong_count(status_output: &str) -> Option<u64> {
    status_output.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("canary status: ")?;
        let (n, tail) = rest.split_once(' ')?;
        tail.starts_with("belong to this run's keys")
            .then(|| n.parse().ok())
            .flatten()
    })
}

/// Whether `canary tidy` output asks for another `tidy`.
pub fn tidy_says_again(tidy_output: &str) -> bool {
    tidy_output.contains("run `tidy` again")
}

pub fn is_alert(line: &str) -> bool {
    ALERT_PATTERNS.iter().any(|p| line.contains(p))
}

pub fn is_round_line(line: &str) -> bool {
    line.starts_with("canary: round ")
}

/// The `derived` object of the last JSONL line in `text` that has one. Lines that do not parse
/// (a partly written last line, say) are skipped.
pub fn last_derived(text: &str) -> Option<Value> {
    text.lines().rev().find_map(|line| {
        if !line.contains("\"derived\"") {
            return None;
        }
        let mut record: Value = serde_json::from_str(line).ok()?;
        let derived = record.get_mut("derived")?.take();
        (!derived.is_null()).then_some(derived)
    })
}

/// The lines `run status` prints for a derived snapshot (`telemetry::derive::Snapshot`).
pub fn summarize_derived(d: &Value) -> Vec<String> {
    let num = |v: &Value, ptr: &str| match v.pointer(ptr) {
        Some(Value::Number(n)) if n.is_f64() => format!("{:.2}", n.as_f64().unwrap_or_default()),
        Some(Value::Null) | None => "-".into(),
        Some(other) => other.to_string(),
    };
    let pct = |ptr: &str| {
        d.pointer(ptr)
            .and_then(Value::as_f64)
            .map_or_else(|| "-".into(), |f| format!("{:.1}%", f * 100.0))
    };

    let mut out = vec![
        format!(
            "L2: {} spends/s (window), {} live consumers",
            num(d, "/l2/spends_per_s_window"),
            num(d, "/l2/live_consumers"),
        ),
        format!(
            "L1 window: {} txs/block, with_3 {}, steps share mean {} p90 {}",
            num(d, "/l1/window/txs_per_block/total"),
            pct("/l1/window/with_3"),
            pct("/l1/window/steps_share/mean"),
            pct("/l1/window/steps_share/p90"),
        ),
        format!("claim pending: {}", num(d, "/l1/claim/pending")),
    ];
    if let Some(procs) = d.get("procs").and_then(Value::as_object) {
        for (name, p) in procs {
            out.push(format!(
                "proc {name}: cpu {}%, rss {} MB",
                num(p, "/cpu_pct"),
                num(p, "/rss_mb"),
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_status_count() {
        let out = "canary status: 12 utxo(s) at the validator address\n\
                   canary status: 3 belong to this run's keys (9 unrecognized -- not this run's)\n\
                   canary status:   Opened:  3\n";
        assert_eq!(belong_count(out), Some(3));
        assert_eq!(
            belong_count("canary status: 0 belong to this run's keys (0 ...)"),
            Some(0)
        );
        assert_eq!(belong_count("nothing here"), None);
    }

    #[test]
    fn tidy_again() {
        assert!(tidy_says_again(
            "Error: 2 channel(s) still on chain after 8 flushes; run `tidy` again"
        ));
        assert!(!tidy_says_again(
            "canary: tidy complete -- no recognized channels left"
        ));
    }

    #[test]
    fn alerts_and_rounds() {
        assert!(is_alert("thread 'main' panicked at x"));
        assert!(is_alert("canary: L2 FLAT for 10 rounds"));
        assert!(!is_alert("canary: round 3: spawning stopped, draining"));
        assert!(is_round_line(
            "canary: round 3: 10 spend(s) by live consumers"
        ));
        assert!(!is_round_line("  canary: roundabout"));
    }

    #[test]
    fn derived_snapshot() {
        let text = concat!(
            r#"{"ts":1,"derived":{"l2":{"spends_per_s_window":1.0}}}"#,
            "\n",
            r#"{"ts":2,"derived":{"ts":2.0,"l1":{"tip":5,"window":{"txs_per_block":{"canary":1.0,"claim":0.5,"total":1.5},"with_3":0.25,"steps_share":{"mean":0.1,"p50":0.12,"p90":0.3,"max":0.4}},"claim":{"pending":2.0,"submitted":0.0,"landed":1.0,"dead":0.0}},"l2":{"spends_per_s_window":12.345,"live_consumers":8},"procs":{"gate":{"cpu_pct":40.5,"rss_mb":30.25,"threads":4,"fds":9},"canary":{"cpu_pct":null,"rss_mb":100.0,"threads":4,"fds":9}}}}"#,
            "\n",
            r#"{"ts":3,"metrics":{}}"#,
            "\n",
            r#"{"ts":4,"derived":{"l2":"#,
        );
        let d = last_derived(text).unwrap();
        assert_eq!(d["ts"], 2.0);
        let lines = summarize_derived(&d);
        assert_eq!(
            lines,
            [
                "L2: 12.35 spends/s (window), 8 live consumers",
                "L1 window: 1.50 txs/block, with_3 25.0%, steps share mean 10.0% p90 30.0%",
                "claim pending: 2.00",
                "proc canary: cpu -%, rss 100.00 MB",
                "proc gate: cpu 40.50%, rss 30.25 MB",
            ]
        );
        assert_eq!(last_derived(r#"{"ts":1,"derived":null}"#), None);
        let empty = summarize_derived(&serde_json::json!({"l1": {"window": null}}));
        assert_eq!(
            empty[1],
            "L1 window: - txs/block, with_3 -, steps share mean - p90 -"
        );
    }
}
