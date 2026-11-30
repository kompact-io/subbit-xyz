//! Every number the dashboard shows, worked out from what one telemetry tick gathered. Pure:
//! the caller does the scraping and the clock, and hands each tick in as a [`Tick`].
//!
//! L1 numbers come from our own record of landed txs (canary's and `subbit-claim`'s), not
//! from the chain: our txs are nearly all of the blocks we use on preprod, so our footprint
//! in a block approximates its fill. It is named "our share" for that reason.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use cardano_sdk::Hash;
use serde::Serialize;
use subbit_tx::lifecycle::Landed;

/// Preprod's `maxBlockExecutionUnits.steps`. Not in `cardano_sdk::ProtocolParameters`, so a
/// constant; mainnet's is the same.
pub const MAX_BLOCK_STEPS: u64 = 20_000_000_000;
/// Preprod's `maxBlockExecutionUnits.memory`.
pub const MAX_BLOCK_MEM: u64 = 62_000_000;
/// Preprod's `maxBlockBodySize`.
pub const MAX_BLOCK_BYTES: u64 = 90_112;
/// Preprod's `maxTxSize` (the queue's own copy of it).
pub const MAX_TX_BYTES: u64 = subbit_tx::queue::MAX_TX_SIZE as u64;

/// The sliding window the "now" numbers are taken over.
pub const WINDOW_SECS: f64 = 15.0 * 60.0;
/// Derived snapshots kept for the dashboard: about 41 h at the default 15 s interval.
pub const HISTORY: usize = 10_000;

/// A scraped `/metrics` body: `name{labels}` to value, as `prom::scrape` returns it.
pub type Prom = BTreeMap<String, serde_json::Value>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Who {
    Canary,
    Claim,
}

/// A landed tx and whose it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Tagged {
    pub who: Who,
    #[serde(flatten)]
    pub landed: Landed,
}

/// One process's `/proc` reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ProcSample {
    /// utime + stime, in clock ticks.
    pub ticks: u64,
    pub rss_kb: u64,
    pub threads: u64,
    pub fds: u64,
}

/// What canary's own console saw since the last tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanaryChange {
    Landed(Landed),
    RolledBack(Hash<32>),
}

/// `subbit-claim`'s `/landed?since_height=since` answer: every landing it remembers at
/// `since` or above. One of ours at `since` or above it no longer lists was rolled back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimLanded {
    pub since: u64,
    pub records: Vec<Landed>,
}

/// Everything one tick gathered. A failed scrape or read is its error, not a missing tick.
#[derive(Debug, Clone)]
pub struct Tick {
    /// Unix seconds.
    pub ts: f64,
    pub gate: Result<Prom, String>,
    pub index: Result<Prom, String>,
    pub claim: Result<Prom, String>,
    pub claim_landed: Result<ClaimLanded, String>,
    pub canary: Vec<CanaryChange>,
    /// Floe's tip at canary's own lifecycle's last sighting (0 before the first).
    pub canary_tip: u64,
    pub procs: BTreeMap<String, Result<ProcSample, String>>,
    pub loadavg: Result<[f64; 3], String>,
    /// `sysconf(_SC_CLK_TCK)`.
    pub clk_tck: f64,
    pub live_consumers: u64,
}

/// Our txs in one block.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct BlockRow {
    pub height: u64,
    pub canary_txs: u64,
    pub claim_txs: u64,
    pub bytes: u64,
    pub steps: u64,
    pub mem: u64,
    pub fee: u64,
}

impl BlockRow {
    fn txs(&self) -> u64 {
        self.canary_txs + self.claim_txs
    }

    fn apply(&mut self, t: &Tagged, sign: i8) {
        let f = t.landed.footprint;
        let step = |v: &mut u64, by: u64| {
            *v = if sign > 0 {
                *v + by
            } else {
                v.saturating_sub(by)
            }
        };
        match t.who {
            Who::Canary => step(&mut self.canary_txs, 1),
            Who::Claim => step(&mut self.claim_txs, 1),
        }
        step(&mut self.bytes, f.size as u64);
        step(&mut self.steps, f.steps);
        step(&mut self.mem, f.mem);
        step(&mut self.fee, f.fee);
    }
}

/// Mean and percentiles of a per-block or per-tx fraction.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Dist {
    pub mean: f64,
    pub p50: f64,
    pub p90: f64,
    pub max: f64,
}

impl Dist {
    /// `None` for no values.
    pub fn of(mut values: Vec<f64>) -> Option<Self> {
        if values.is_empty() {
            return None;
        }
        values.sort_by(f64::total_cmp);
        let n = values.len();
        // Nearest rank.
        let rank = |q: f64| values[((q * n as f64).ceil() as usize).clamp(1, n) - 1];
        Some(Self {
            mean: values.iter().sum::<f64>() / n as f64,
            p50: rank(0.5),
            p90: rank(0.9),
            max: values[n - 1],
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct ByWho<T> {
    pub canary: T,
    pub claim: T,
}

/// Our share of the blocks `(from_height, to_height]`, empty ones included.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Blocks {
    pub from_height: u64,
    pub to_height: u64,
    pub blocks: u64,
    pub txs: ByWho<u64>,
    pub txs_per_block: TxsPerBlock,
    /// Fraction of the blocks holding at least one / three of our txs.
    pub with_1: f64,
    pub with_3: f64,
    /// Our steps, bytes and memory per block over the block maximum. `None`: no blocks.
    pub steps_share: Option<Dist>,
    pub bytes_share: Option<Dist>,
    pub mem_share: Option<Dist>,
    /// Our txs' size over the max tx size. `None`: no txs.
    pub tx_size_share: Option<Dist>,
    pub fees_lovelace: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct TxsPerBlock {
    pub canary: f64,
    pub claim: f64,
    pub total: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct ClaimBatches {
    pub pending: f64,
    pub submitted: f64,
    pub landed: f64,
    pub dead: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct L1 {
    /// The tip the block ranges end at: the higher of claim's and canary's last sighting.
    pub tip: u64,
    pub window: Option<Blocks>,
    pub run: Option<Blocks>,
    /// Fees of every landed tx of ours this run, over gate's accepted spends.
    pub fee_per_spend: Option<f64>,
    pub claim: Option<ClaimBatches>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct L2 {
    /// Accepted spends per second since the previous tick.
    pub spends_per_s: Option<f64>,
    /// ... over the window.
    pub spends_per_s_window: Option<f64>,
    pub accepted_total: Option<f64>,
    /// Rejected spends per second since the previous tick, by gate's reason.
    pub rejections_per_s: BTreeMap<String, f64>,
    pub rejections_total: BTreeMap<String, f64>,
    pub committed_funds: Option<f64>,
    pub spent_funds: Option<f64>,
    /// Seconds since gate last applied a lineage report.
    pub gate_index_age_s: Option<f64>,
    /// Seconds since the index's last completed tick.
    pub index_last_ok_age_s: Option<f64>,
    pub live_consumers: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Proc {
    /// Of one core, since the previous tick. `None` on the first reading.
    pub cpu_pct: Option<f64>,
    pub rss_mb: f64,
    pub threads: u64,
    pub fds: u64,
}

/// One tick's derived numbers: what the dashboard draws and the JSONL's `derived`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snapshot {
    pub ts: f64,
    pub l1: L1,
    pub l2: L2,
    pub procs: BTreeMap<String, Proc>,
    pub loadavg: Option<[f64; 3]>,
    /// Each source that failed this tick, with why.
    pub errors: BTreeMap<String, String>,
}

/// What a tick changed in the landed-tx record, for the JSONL.
#[derive(Debug, Clone, PartialEq)]
pub struct Observed {
    pub snapshot: Snapshot,
    pub landed: Vec<Tagged>,
    pub retracted: Vec<Hash<32>>,
}

/// The counters a rate is taken from, kept per tick over the window.
#[derive(Debug, Clone)]
struct Point {
    ts: f64,
    tip: u64,
    accepted: Option<f64>,
}

/// The running record: landed txs, blocks, recent points and the snapshot history.
#[derive(Debug, Default)]
pub struct State {
    txs: BTreeMap<Hash<32>, Tagged>,
    blocks: BTreeMap<u64, BlockRow>,
    /// The tip when the run was first seen to have one: the run's blocks start above it.
    start_height: Option<u64>,
    tip: u64,
    points: VecDeque<Point>,
    prev: Option<Prev>,
    history: VecDeque<Snapshot>,
}

/// The previous tick, for per-interval rates.
#[derive(Debug, Clone)]
struct Prev {
    ts: f64,
    accepted: Option<f64>,
    rejected: BTreeMap<String, f64>,
    procs: BTreeMap<String, u64>,
}

impl State {
    /// The highest height claim's next `/landed` should start from: a few blocks under the
    /// tip, so a rollback of a recent claim tx shows as its absence.
    pub fn claim_since(&self) -> u64 {
        self.tip.saturating_sub(CLAIM_RESCAN_BLOCKS)
    }

    pub fn snapshots_since(&self, ts: f64) -> Vec<Snapshot> {
        self.history.iter().filter(|s| s.ts > ts).cloned().collect()
    }

    pub fn blocks_since(&self, height: u64) -> Vec<BlockRow> {
        self.blocks.range(height..).map(|(_, b)| *b).collect()
    }

    fn insert(&mut self, t: Tagged, landed: &mut Vec<Tagged>) {
        match self.txs.get(&t.landed.id) {
            Some(old) if *old == t => return,
            // Seen again at another height (it rolled back and landed again).
            Some(_) => {
                self.remove(t.landed.id);
            }
            None => {}
        }
        self.blocks
            .entry(t.landed.height)
            .or_insert(BlockRow {
                height: t.landed.height,
                ..BlockRow::default()
            })
            .apply(&t, 1);
        self.txs.insert(t.landed.id, t);
        landed.push(t);
    }

    fn remove(&mut self, id: Hash<32>) -> bool {
        let Some(t) = self.txs.remove(&id) else {
            return false;
        };
        if let Some(row) = self.blocks.get_mut(&t.landed.height) {
            row.apply(&t, -1);
            if row.txs() == 0 {
                self.blocks.remove(&t.landed.height);
            }
        }
        true
    }

    pub fn observe(&mut self, tick: Tick) -> Observed {
        let mut errors = BTreeMap::new();
        let mut landed = Vec::new();
        let mut retracted = Vec::new();

        for change in tick.canary.iter().cloned() {
            match change {
                CanaryChange::Landed(l) => self.insert(
                    Tagged {
                        who: Who::Canary,
                        landed: l,
                    },
                    &mut landed,
                ),
                CanaryChange::RolledBack(id) => {
                    if self.remove(id) {
                        retracted.push(id);
                    }
                }
            }
        }
        match &tick.claim_landed {
            Ok(answer) => {
                let listed: BTreeSet<Hash<32>> = answer.records.iter().map(|l| l.id).collect();
                let gone: Vec<Hash<32>> = self
                    .txs
                    .values()
                    .filter(|t| {
                        t.who == Who::Claim
                            && t.landed.height >= answer.since
                            && !listed.contains(&t.landed.id)
                    })
                    .map(|t| t.landed.id)
                    .collect();
                for id in gone {
                    self.remove(id);
                    retracted.push(id);
                }
                for l in &answer.records {
                    self.insert(
                        Tagged {
                            who: Who::Claim,
                            landed: *l,
                        },
                        &mut landed,
                    );
                }
            }
            Err(e) => {
                errors.insert("claim_landed".into(), e.clone());
            }
        }

        let gate = ok_or_note(&tick.gate, "gate", &mut errors);
        let index = ok_or_note(&tick.index, "index", &mut errors);
        let claim = ok_or_note(&tick.claim, "claim", &mut errors);

        let claim_tip = claim.and_then(|c| value(c, "subbit_claim_tip_height"));
        let tip = (claim_tip.unwrap_or(0.0) as u64).max(tick.canary_tip);
        self.tip = self.tip.max(tip);
        if self.start_height.is_none() && self.tip > 0 {
            self.start_height = Some(self.tip);
        }

        let accepted = gate.map(|g| gate_spends(g, "ok").values().sum::<f64>());
        let rejected = gate.map(|g| gate_spends(g, "rejected")).unwrap_or_default();

        // Window points: drop all but the newest one at or before the window's start.
        self.points.push_back(Point {
            ts: tick.ts,
            tip: self.tip,
            accepted,
        });
        while self.points.len() > 1 && self.points[1].ts <= tick.ts - WINDOW_SECS {
            self.points.pop_front();
        }
        let oldest = self.points.front().expect("pushed above").clone();

        let l1 = self.l1(&oldest, claim, accepted);
        let prev = self.prev.take();
        let dt = prev.as_ref().map(|p| tick.ts - p.ts).filter(|dt| *dt > 0.0);
        let per_s = |now: f64, then: f64, dt: f64| (now - then).max(0.0) / dt;

        let spends_per_s = match (&prev, accepted, dt) {
            (
                Some(Prev {
                    accepted: Some(then),
                    ..
                }),
                Some(now),
                Some(dt),
            ) => Some(per_s(now, *then, dt)),
            _ => None,
        };
        let window_dt = tick.ts - oldest.ts;
        let spends_per_s_window = match (oldest.accepted, accepted) {
            (Some(then), Some(now)) if window_dt > 0.0 => Some(per_s(now, then, window_dt)),
            _ => None,
        };
        let rejections_per_s = match (&prev, dt) {
            (Some(p), Some(dt)) if gate.is_some() => rejected
                .iter()
                .map(|(reason, now)| {
                    let then = p.rejected.get(reason).copied().unwrap_or(0.0);
                    (reason.clone(), per_s(*now, then, dt))
                })
                .collect(),
            _ => BTreeMap::new(),
        };

        let l2 = L2 {
            spends_per_s,
            spends_per_s_window,
            accepted_total: accepted,
            rejections_per_s,
            rejections_total: rejected.clone(),
            committed_funds: gate.and_then(|g| value(g, "subbit_gate_iou_funds_total")),
            spent_funds: gate.and_then(|g| value(g, "subbit_gate_spent_funds_total")),
            gate_index_age_s: gate.and_then(|g| value(g, "subbit_gate_index_age_seconds")),
            index_last_ok_age_s: index.and_then(|i| value(i, "subbit_index_last_ok_age_seconds")),
            live_consumers: tick.live_consumers,
        };

        let mut procs = BTreeMap::new();
        let mut proc_ticks = BTreeMap::new();
        for (name, sample) in &tick.procs {
            match sample {
                Ok(s) => {
                    let cpu_pct = match (&prev, dt) {
                        (Some(p), Some(dt)) => p.procs.get(name).map(|then| {
                            s.ticks.saturating_sub(*then) as f64 / tick.clk_tck / dt * 100.0
                        }),
                        _ => None,
                    };
                    procs.insert(
                        name.clone(),
                        Proc {
                            cpu_pct,
                            rss_mb: s.rss_kb as f64 / 1024.0,
                            threads: s.threads,
                            fds: s.fds,
                        },
                    );
                    proc_ticks.insert(name.clone(), s.ticks);
                }
                Err(e) => {
                    errors.insert(format!("proc.{name}"), e.clone());
                }
            }
        }
        let loadavg = match &tick.loadavg {
            Ok(l) => Some(*l),
            Err(e) => {
                errors.insert("loadavg".into(), e.clone());
                None
            }
        };

        self.prev = Some(Prev {
            ts: tick.ts,
            accepted,
            rejected,
            procs: proc_ticks,
        });

        let snapshot = Snapshot {
            ts: tick.ts,
            l1,
            l2,
            procs,
            loadavg,
            errors,
        };
        if self.history.len() == HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(snapshot.clone());
        Observed {
            snapshot,
            landed,
            retracted,
        }
    }

    fn l1(&self, oldest: &Point, claim: Option<&Prom>, accepted: Option<f64>) -> L1 {
        let run = self.start_height.map(|start| {
            // A tx seen before the first tip (its block at or under it) still counts.
            let lowest = self
                .blocks
                .keys()
                .next()
                .map_or(start, |h| h.saturating_sub(1));
            self.blocks_in(start.min(lowest), self.tip)
        });
        let window = self.start_height.map(|start| {
            let from = if oldest.tip == 0 { start } else { oldest.tip };
            self.blocks_in(from, self.tip)
        });
        let fees: u64 = self.txs.values().map(|t| t.landed.footprint.fee).sum();
        let fee_per_spend = accepted.filter(|a| *a > 0.0).map(|a| fees as f64 / a);
        let claim = claim.map(|c| ClaimBatches {
            pending: value(c, "subbit_claim_pending_batches").unwrap_or(0.0),
            submitted: value(c, r#"subbit_claim_batches_total{event="submitted"}"#).unwrap_or(0.0),
            landed: value(c, r#"subbit_claim_batches_total{event="landed"}"#).unwrap_or(0.0),
            dead: value(c, r#"subbit_claim_batches_total{event="dead"}"#).unwrap_or(0.0),
        });
        L1 {
            tip: self.tip,
            window,
            run,
            fee_per_spend,
            claim,
        }
    }

    /// Our share of the blocks `(from, to]`.
    fn blocks_in(&self, from: u64, to: u64) -> Blocks {
        let n = to.saturating_sub(from);
        let rows: Vec<&BlockRow> = if n == 0 {
            Vec::new()
        } else {
            self.blocks.range(from + 1..=to).map(|(_, r)| r).collect()
        };
        let empty = n.saturating_sub(rows.len() as u64) as usize;
        let share = |of: fn(&BlockRow) -> u64, max: u64| {
            let mut v: Vec<f64> = rows.iter().map(|r| of(r) as f64 / max as f64).collect();
            v.extend(std::iter::repeat_n(0.0, empty));
            Dist::of(v)
        };
        let txs = ByWho {
            canary: rows.iter().map(|r| r.canary_txs).sum(),
            claim: rows.iter().map(|r| r.claim_txs).sum(),
        };
        let per = |x: u64| if n == 0 { 0.0 } else { x as f64 / n as f64 };
        let frac = |min: u64| per(rows.iter().filter(|r| r.txs() >= min).count() as u64);
        let sizes = self
            .txs
            .values()
            .filter(|t| t.landed.height > from && t.landed.height <= to)
            .map(|t| t.landed.footprint.size as f64 / MAX_TX_BYTES as f64)
            .collect();
        Blocks {
            from_height: from,
            to_height: to,
            blocks: n,
            txs,
            txs_per_block: TxsPerBlock {
                canary: per(txs.canary),
                claim: per(txs.claim),
                total: per(txs.canary + txs.claim),
            },
            with_1: frac(1),
            with_3: frac(3),
            steps_share: share(|r| r.steps, MAX_BLOCK_STEPS),
            bytes_share: share(|r| r.bytes, MAX_BLOCK_BYTES),
            mem_share: share(|r| r.mem, MAX_BLOCK_MEM),
            tx_size_share: Dist::of(sizes),
            fees_lovelace: rows.iter().map(|r| r.fee).sum(),
        }
    }
}

/// Blocks under the tip re-read from claim each tick: deeper than any rollback we expect.
const CLAIM_RESCAN_BLOCKS: u64 = 20;

fn ok_or_note<'a>(
    r: &'a Result<Prom, String>,
    source: &str,
    errors: &mut BTreeMap<String, String>,
) -> Option<&'a Prom> {
    match r {
        Ok(p) => Some(p),
        Err(e) => {
            errors.insert(source.into(), e.clone());
            None
        }
    }
}

fn value(p: &Prom, name: &str) -> Option<f64> {
    p.get(name).and_then(serde_json::Value::as_f64)
}

/// Gate's spend requests with `outcome`, summed by `reason`.
fn gate_spends(p: &Prom, outcome: &str) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    for (name, v) in p {
        let Some(labels) = name
            .strip_prefix("subbit_gate_requests_total{")
            .and_then(|s| s.strip_suffix('}'))
        else {
            continue;
        };
        let label = |key: &str| {
            labels
                .split(',')
                .find_map(|l| l.strip_prefix(key)?.strip_prefix("=\"")?.strip_suffix('"'))
        };
        if label("verb") != Some("spend") || label("outcome") != Some(outcome) {
            continue;
        }
        let reason = label("reason").unwrap_or("").to_string();
        *out.entry(reason).or_insert(0.0) += v.as_f64().unwrap_or(0.0);
    }
    out
}

#[cfg(test)]
mod tests {
    use subbit_tx::lifecycle::Footprint;

    use super::*;

    fn landed(id: u8, height: u64, steps: u64, size: usize) -> Landed {
        Landed {
            id: Hash::from([id; 32]),
            height,
            footprint: Footprint {
                size,
                steps,
                mem: steps / 1000,
                fee: 300_000,
            },
        }
    }

    fn prom(pairs: &[(&str, f64)]) -> Prom {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), serde_json::json!(v)))
            .collect()
    }

    fn gate(ok: f64, no_channel: f64) -> Prom {
        prom(&[
            (
                r#"subbit_gate_requests_total{verb="spend",outcome="ok",reason="ok"}"#,
                ok,
            ),
            (
                r#"subbit_gate_requests_total{verb="spend",outcome="rejected",reason="no_channel"}"#,
                no_channel,
            ),
            (
                r#"subbit_gate_requests_total{verb="refund",outcome="rejected",reason="no_channel"}"#,
                99.0,
            ),
            ("subbit_gate_iou_funds_total", 1000.0),
            ("subbit_gate_spent_funds_total", 900.0),
            ("subbit_gate_index_age_seconds", 3.0),
        ])
    }

    fn claim(tip: f64) -> Prom {
        prom(&[
            ("subbit_claim_tip_height", tip),
            ("subbit_claim_pending_batches", 2.0),
            (r#"subbit_claim_batches_total{event="submitted"}"#, 5.0),
        ])
    }

    fn tick(ts: f64, tip: f64, ok: f64) -> Tick {
        Tick {
            ts,
            gate: Ok(gate(ok, ok / 10.0)),
            index: Ok(prom(&[("subbit_index_last_ok_age_seconds", 1.0)])),
            claim: Ok(claim(tip)),
            claim_landed: Ok(ClaimLanded {
                since: 0,
                records: Vec::new(),
            }),
            canary: Vec::new(),
            canary_tip: 0,
            procs: [(
                "gate".to_string(),
                Ok(ProcSample {
                    ticks: (ts * 50.0) as u64,
                    rss_kb: 2048,
                    threads: 9,
                    fds: 30,
                }),
            )]
            .into(),
            loadavg: Ok([1.0, 0.5, 0.25]),
            clk_tck: 100.0,
            live_consumers: 7,
        }
    }

    #[test]
    fn dist_nearest_rank() {
        let d = Dist::of((1..=10).map(f64::from).collect()).unwrap();
        assert_eq!((d.p50, d.p90, d.max, d.mean), (5.0, 9.0, 10.0, 5.5));
        assert!(Dist::of(Vec::new()).is_none());
    }

    #[test]
    fn rates_cpu_and_l2_from_successive_ticks() {
        let mut s = State::default();
        let first = s.observe(tick(1000.0, 100.0, 0.0)).snapshot;
        assert_eq!(first.l2.spends_per_s, None);
        assert_eq!(first.procs["gate"].cpu_pct, None);
        let second = s.observe(tick(1015.0, 100.0, 150.0)).snapshot;
        assert_eq!(second.l2.spends_per_s, Some(10.0));
        assert_eq!(second.l2.spends_per_s_window, Some(10.0));
        assert_eq!(
            second.l2.rejections_per_s["no_channel"], 1.0,
            "refunds not counted"
        );
        assert_eq!(second.l2.committed_funds, Some(1000.0));
        assert_eq!(second.l2.gate_index_age_s, Some(3.0));
        assert_eq!(second.l2.index_last_ok_age_s, Some(1.0));
        assert_eq!(second.l2.live_consumers, 7);
        // 50 ticks/s at 100 ticks/s per core: half a core.
        assert_eq!(second.procs["gate"].cpu_pct, Some(50.0));
        assert_eq!(second.procs["gate"].rss_mb, 2.0);
        assert_eq!(second.l1.claim.unwrap().pending, 2.0);
    }

    #[test]
    fn our_share_of_blocks_counts_empty_blocks() {
        let mut s = State::default();
        s.observe(tick(0.0, 100.0, 0.0));
        let mut t = tick(15.0, 104.0, 0.0);
        // Block 101: two canary txs; 103: one claim tx; 102 and 104 empty.
        t.canary = vec![
            CanaryChange::Landed(landed(1, 101, 4_000_000_000, 8192)),
            CanaryChange::Landed(landed(2, 101, 2_000_000_000, 8192)),
        ];
        t.claim_landed = Ok(ClaimLanded {
            since: 0,
            records: vec![landed(3, 103, 10_000_000_000, 16384)],
        });
        let o = s.observe(t);
        assert_eq!(o.landed.len(), 3);
        let run = o.snapshot.l1.run.unwrap();
        assert_eq!((run.from_height, run.to_height, run.blocks), (100, 104, 4));
        assert_eq!((run.txs.canary, run.txs.claim), (2, 1));
        assert_eq!(run.txs_per_block.total, 0.75);
        assert_eq!((run.with_1, run.with_3), (0.5, 0.0));
        let steps = run.steps_share.unwrap();
        // Shares 0.3, 0.5, 0, 0.
        assert!((steps.mean - 0.2).abs() < 1e-9, "{steps:?}");
        assert_eq!((steps.p50, steps.p90, steps.max), (0.0, 0.5, 0.5));
        assert_eq!(run.tx_size_share.unwrap().p50, 0.5);
        assert_eq!(run.fees_lovelace, 900_000);
        assert_eq!(
            s.blocks_since(0)
                .iter()
                .map(|b| b.height)
                .collect::<Vec<_>>(),
            vec![101, 103]
        );
    }

    #[test]
    fn rollbacks_retract_and_claim_records_dedupe() {
        let mut s = State::default();
        s.observe(tick(0.0, 100.0, 0.0));
        let mut t = tick(15.0, 105.0, 0.0);
        t.canary = vec![CanaryChange::Landed(landed(1, 101, 1, 100))];
        t.claim_landed = Ok(ClaimLanded {
            since: 0,
            records: vec![landed(3, 102, 1, 100), landed(4, 104, 1, 100)],
        });
        s.observe(t);

        // Claim lists 102 again (no change) but no longer 104: rolled back. Canary's own
        // tx is rolled back too.
        let mut t = tick(30.0, 105.0, 0.0);
        t.canary = vec![CanaryChange::RolledBack(Hash::from([1; 32]))];
        t.claim_landed = Ok(ClaimLanded {
            since: 100,
            records: vec![landed(3, 102, 1, 100)],
        });
        let o = s.observe(t);
        assert!(o.landed.is_empty(), "a record seen before is not new");
        assert_eq!(o.retracted.len(), 2);
        assert_eq!(
            s.blocks_since(0)
                .iter()
                .map(|b| b.height)
                .collect::<Vec<_>>(),
            vec![102]
        );
    }

    #[test]
    fn the_window_starts_at_the_tip_fifteen_minutes_back() {
        let mut s = State::default();
        s.observe(tick(0.0, 100.0, 0.0));
        s.observe(tick(600.0, 130.0, 0.0));
        s.observe(tick(1200.0, 160.0, 0.0));
        let o = s.observe(tick(1500.0, 175.0, 0.0));
        let w = o.snapshot.l1.window.unwrap();
        // Newest point at or before 1500 - 900 = 600 is tip 130.
        assert_eq!((w.from_height, w.to_height), (130, 175));
        assert_eq!(o.snapshot.l1.run.unwrap().from_height, 100);
    }

    #[test]
    fn failed_scrapes_are_errors_not_zeros() {
        let mut s = State::default();
        let mut t = tick(0.0, 0.0, 0.0);
        t.gate = Err("connection refused".into());
        t.procs
            .insert("claim".into(), Err("no such process".into()));
        let snap = s.observe(t).snapshot;
        assert_eq!(snap.errors["gate"], "connection refused");
        assert!(snap.errors.contains_key("proc.claim"));
        assert_eq!(snap.l2.accepted_total, None);
        assert!(snap.l1.run.is_none(), "no tip yet: no blocks");
        assert_eq!(s.claim_since(), 0);
    }
}
