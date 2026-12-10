//! Spawns consumers when due, runs the round loop that stages their requests, and winds
//! them down. Consumers own their behaviour; this only asks what each wants and submits it.

use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant as StdInstant};

use anyhow::Context;
use subbit_core::{Duration, Hash28};

use subbit_tx::step::{Can, Want};

use crate::chain::Chain;
use crate::consumer::{Consumer, Dialect, Request, Tally, View};
use crate::metrics::{FlushOutcome, Metrics};
use crate::reconcile::{FlatGuard, StepCounts};
use crate::spawn::Spawner;

/// Values and rationale live with their defaults in `config::Scenario`.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_rounds: u64,
    pub drain_grace_rounds: u64,
    pub round: StdDuration,
    pub elapse_margin: Duration,
    pub agent_stall_timeout: StdDuration,
    pub max_loop_time: StdDuration,
    pub chain_step_timeout: StdDuration,
    pub l2_flat_rounds: u64,
}

#[derive(Clone, Default)]
struct Group {
    consumers: usize,
    tally: Tally,
}

#[derive(Clone, Default)]
pub struct Totals {
    vanilla: Group,
    x402: Group,
}

impl Totals {
    fn ious(&self) -> u64 {
        self.vanilla.tally.ious + self.x402.tally.ious
    }

    pub fn consumers(&self) -> usize {
        self.vanilla.consumers + self.x402.consumers
    }

    pub fn tally(&self, dialect: Dialect) -> &Tally {
        match dialect {
            Dialect::Vanilla => &self.vanilla.tally,
            Dialect::X402 => &self.x402.tally,
        }
    }

    fn add(&mut self, consumer: &Consumer) {
        let g = match consumer.settings().dialect {
            Dialect::Vanilla => &mut self.vanilla,
            Dialect::X402 => &mut self.x402,
        };
        g.consumers += 1;
        g.tally.merge(&consumer.tally());
    }
}

pub struct Orchestrator {
    chain: Chain,
    consumers: Vec<Consumer>,
    retired: Totals,
    limits: Limits,
    provider: Hash28,
    steps: StepCounts,
    /// See `reconcile::FlatGuard`.
    flat: FlatGuard,
    metrics: Arc<Metrics>,
}

/// On-chain `amount` plus everything subbed out: only an `Add` raises it.
fn funded(variables: &subbit_tx::Variables) -> u64 {
    use subbit_l1_dto::Stage;
    let subbed = match variables.stage() {
        Stage::Opened { subbed } | Stage::Closed { subbed, .. } => *subbed,
        Stage::Settled => 0,
    };
    variables.amount().saturating_add(subbed)
}

type Seen = (u64, bool);

fn seen(variables: &subbit_tx::Variables) -> Seen {
    use subbit_l1_dto::Stage;
    let closed = !matches!(variables.stage(), Stage::Opened { .. });
    (funded(variables), closed)
}

fn seen_of(
    index: &std::collections::HashMap<String, Vec<&subbit_console::Status>>,
    keytag: &str,
) -> Vec<Seen> {
    index
        .get(keytag)
        .map(|rows| rows.iter().map(|r| seen(&r.variables)).collect())
        .unwrap_or_default()
}

/// Leaving the queue is not enough: a step dropped as stale (channel moved, tx died)
/// leaves it too, and the consumer is asked again.
fn took_effect(kind: &str, before: &[Seen], after: &[Seen]) -> bool {
    let top = |rows: &[Seen]| rows.iter().map(|r| r.0).max();
    match kind {
        "Open" => !after.is_empty(),
        "Add" => top(after) > top(before),
        "Close" => after.is_empty() || after.iter().all(|r| r.1),
        "End" | "Elapse" => after.is_empty(),
        // Sub/Settle are `subbit-claim`'s, never a consumer's.
        _ => true,
    }
}

/// Withholds an `Elapse` until it is legal, so a consumer never needs a clock.
fn offered(can: &[Can], now: subbit_core::Instant, margin: Duration) -> Vec<Can> {
    can.iter()
        .filter(|c| !matches!(c, Can::Elapse { after } if now <= *after + margin))
        .cloned()
        .collect()
}

impl Orchestrator {
    pub fn new(chain: Chain, limits: Limits, provider: Hash28, metrics: Arc<Metrics>) -> Self {
        Self {
            chain,
            consumers: Vec::new(),
            retired: Totals::default(),
            limits,
            provider,
            steps: StepCounts::default(),
            flat: FlatGuard::new(limits.l2_flat_rounds),
            metrics,
        }
    }

    pub async fn run(&mut self, spawner: Spawner, require_claim_win: bool) -> anyhow::Result<()> {
        let elapsed = self.run_until_done(spawner).await?;
        // Whatever outlived the drain grace has its channel taken to its end.
        let left: Vec<&crate::consumer::Identity> = self
            .consumers
            .iter()
            .map(|c| &c.settings().identity)
            .collect();
        if !left.is_empty() {
            crate::tidy::tidy(&mut self.chain, &left, self.provider, &self.limits).await?;
            self.drain_landed();
        }
        anyhow::ensure!(
            !(require_claim_win && elapsed > 0),
            "claim-win invariant failed: {elapsed} consumer Elapse want(s) were reached \
             before subbit-claim settled"
        );
        self.steps.report();
        if let Some(failure) = self.flat.failure() {
            anyhow::bail!("{failure}");
        }
        Ok(())
    }

    /// Returns how many it spawned.
    async fn spawn_due(&mut self, spawner: &mut Spawner) -> anyhow::Result<usize> {
        let unfinished = self.consumers.iter().filter(|c| !c.is_concluded()).count();
        let due = spawner.due(unfinished);
        for _ in 0..due {
            let (consumer, seed) = spawner.build().await.context("spawning a consumer")?;
            let label = format!("consumer-{}", consumer.settings().index);
            self.chain
                .register(label, seed)
                .context("registering a spawned consumer")?;
            self.consumers.push(consumer);
        }
        Ok(due)
    }

    fn observe(&self, rounds: u64) {
        let mut totals = self.retired.clone();
        for consumer in &self.consumers {
            totals.add(consumer);
        }
        self.metrics
            .observe(rounds, self.consumers.len(), &totals, &self.steps);
    }

    /// Nothing reads it; drained so it does not grow for the length of the run.
    fn drain_landed(&mut self) {
        self.chain.take_landed();
    }

    fn reap(&mut self) {
        let mut i = 0;
        while i < self.consumers.len() {
            if self.consumers[i].is_concluded() {
                let mut consumer = self.consumers.swap_remove(i);
                consumer.finish("channel concluded");
                self.retired.add(&consumer);
            } else {
                i += 1;
            }
        }
    }

    /// Spawning stops after `limits.max_rounds`; anything left `drain_grace_rounds` later has
    /// its spend loop killed and its channel tidied. Returns how many `Elapse`s were staged.
    async fn run_until_done(&mut self, mut spawner: Spawner) -> anyhow::Result<u64> {
        let limits = self.limits;
        let start = StdInstant::now();
        let mut round = 0u64;
        let mut elapse_staged = 0u64;
        let mut next_round_at: Option<tokio::time::Instant> = None;
        // (keytag, kind, the channel as seen when staged), not yet judged landed or dropped.
        let mut awaiting: Vec<(String, &'static str, Vec<Seen>)> = Vec::new();

        loop {
            anyhow::ensure!(
                start.elapsed() < limits.max_loop_time,
                "lifecycle loop exceeded {:?} without every channel completing",
                limits.max_loop_time
            );

            if let Some(at) = next_round_at {
                tokio::time::sleep_until(at).await;
            }
            next_round_at = Some(tokio::time::Instant::now() + limits.round);

            self.chain
                .refresh()
                .await
                .context("refreshing tracked channels")?;

            let spawning = round <= limits.max_rounds && !spawner.exhausted();
            let spawned = if spawning {
                self.spawn_due(&mut spawner).await?
            } else {
                0
            };

            let dashboard = self.chain.dashboard();
            let index = Chain::index(&dashboard);
            let rows_of = |keytag: &str| index.get(keytag).map(Vec::as_slice).unwrap_or(&[]);

            // A consumer with a step still in the queue (unpicked, rolled back, or in flight) is
            // skipped: the queue resubmits it, and asking again could only duplicate it.
            let pending = self.chain.pending();

            // A step is judged once it has left the queue, against this round's fresh view rather
            // than its flush's refresh: Floe's search can trail the wallet's landing by seconds.
            let (settled, still): (Vec<_>, Vec<_>) = std::mem::take(&mut awaiting)
                .into_iter()
                .partition(|(keytag, _, _)| !pending.contains(keytag));
            awaiting = still;
            let (landed, dropped): (Vec<_>, Vec<_>) =
                settled.into_iter().partition(|(keytag, kind, before)| {
                    took_effect(kind, before, &seen_of(&index, keytag))
                });
            self.steps
                .landed(&landed.iter().map(|(_, kind, _)| *kind).collect::<Vec<_>>());
            let steps_dropped = dropped.len();
            self.steps.dropped(steps_dropped);

            let now = crate::time::now();
            let mut wants = Vec::new();
            let mut staged: Vec<(String, &'static str)> = Vec::new();
            for consumer in self.consumers.iter_mut() {
                let keytag = consumer.settings().identity.keytag();
                if pending.contains(&keytag) {
                    continue;
                }
                let rows = rows_of(&keytag);
                if rows.is_empty() {
                    if let Some(Request::Open(spec)) = consumer.run(View::NoChannel) {
                        self.chain.stage_open(&spec.constants, spec.deposit);
                        staged.push((keytag, "Open"));
                    }
                    continue;
                }
                for row in rows {
                    let can = offered(&row.can, now, limits.elapse_margin);
                    let view = View::Channel {
                        can: &can,
                        funded: funded(&row.variables),
                    };
                    if let Some(Request::Want(want)) = consumer.run(view) {
                        wants.push((keytag.clone(), want));
                    }
                }
            }

            if !spawning && self.consumers.iter().all(Consumer::is_concluded) {
                for consumer in self.consumers.iter_mut() {
                    consumer.finish("channel concluded");
                }
                self.observe(round + 1);
                break;
            }

            let chain_start = StdInstant::now();
            for (keytag, want) in wants {
                let kind = want.label();
                if matches!(&want, Want::Elapse) {
                    elapse_staged += 1;
                }
                // Staged by channel identity, not utxo, so it follows the channel when a concurrent
                // `subbit-claim` Sub/Settle moves it (see `Queue::forget_spent`).
                if self.chain.want_by_id(keytag.clone(), want) {
                    staged.push((keytag, kind));
                }
            }
            let submitted = staged.len();
            if self.chain.has_staged() {
                let opens = self.chain.staged_opens();
                let carried = pending.len();
                let kinds: Vec<&'static str> = staged.iter().map(|s| s.1).collect();
                self.steps.staged(&kinds);
                let flush_started = StdInstant::now();
                let flushed =
                    tokio::time::timeout(limits.chain_step_timeout, self.chain.flush()).await;
                let took = flush_started.elapsed();
                let (outcome, error) = match &flushed {
                    Ok(Ok(())) => (FlushOutcome::Ok, None),
                    Ok(Err(e)) => (FlushOutcome::Failed, Some(format!("{e:#}"))),
                    Err(_) => (FlushOutcome::Timeout, None),
                };
                self.metrics.flushed(outcome, took);
                report_flush(round, submitted, opens, carried, outcome, took, error);
                // A failed submit puts its steps back in the queue for the next flush, so only a
                // flush with no `Open` in it is fatal.
                match flushed {
                    Err(_) if opens == 0 => anyhow::bail!(
                        "round {round}: flush timed out after {:?} (chain step hung)",
                        limits.chain_step_timeout
                    ),
                    Ok(Err(e)) if opens == 0 => {
                        return Err(e).context("batched lifecycle step");
                    }
                    _ => {}
                }
                awaiting.extend(
                    staged
                        .iter()
                        .map(|(keytag, kind)| (keytag.clone(), *kind, seen_of(&index, keytag))),
                );
            }
            self.drain_landed();
            let chain_elapsed = chain_start.elapsed();

            // Spend loops run independently of the chain step; polled here only for reporting and
            // the stall backstop.
            let mut live_ious = 0u64;
            let mut spending = false;
            for consumer in self.consumers.iter_mut() {
                live_ious += consumer.tally().ious;
                spending |= consumer.spending();
                consumer.tick(limits.agent_stall_timeout);
            }
            let cumulative_ious = self.retired.ious() + live_ious;

            if cumulative_ious > 0 || submitted > 0 || steps_dropped > 0 || spawned > 0 {
                tracing::info!(
                    round,
                    live = self.consumers.len(),
                    spawned,
                    spends = live_ious,
                    spends_total = cumulative_ious,
                    steps_submitted = submitted,
                    steps_dropped,
                    elapsed_ms = chain_elapsed.as_millis() as u64,
                    "round"
                );
            }
            if let Some(flat) = self.flat.observe(round, cumulative_ious, spending) {
                tracing::warn!(
                    round,
                    spends_total = cumulative_ious,
                    rounds = flat,
                    "l2_flat"
                );
            }

            self.reap();
            self.observe(round + 1);

            let last = limits.max_rounds.saturating_add(limits.drain_grace_rounds);
            match round.checked_add(1) {
                Some(next) if next <= last => {
                    if next == limits.max_rounds.saturating_add(1) {
                        tracing::info!(round, "draining");
                    }
                    round = next;
                }
                _ => {
                    tracing::warn!(round, "drain_grace_exhausted");
                    for consumer in self.consumers.iter_mut() {
                        consumer.finish("drain grace exhausted");
                    }
                    break;
                }
            }
        }
        Ok(elapse_staged)
    }
}

fn report_flush(
    round: u64,
    steps: usize,
    opens_queued: usize,
    carried: usize,
    outcome: FlushOutcome,
    took: StdDuration,
    error: Option<String>,
) {
    let elapsed_ms = took.as_millis() as u64;
    let outcome_name = outcome.name();
    if outcome == FlushOutcome::Ok {
        tracing::info!(
            round,
            steps,
            opens_queued,
            carried,
            outcome = outcome_name,
            elapsed_ms,
            "flush"
        );
    } else {
        tracing::warn!(
            round,
            steps,
            opens_queued,
            carried,
            outcome = outcome_name,
            elapsed_ms,
            error,
            "flush"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::took_effect;

    const OPEN: (u64, bool) = (10, false);

    #[test]
    fn an_add_shows_only_as_more_funding() {
        assert!(took_effect("Add", &[OPEN], &[(15, false)]));
        // A concurrent Sub moves the utxo but not `funded`: the Add was dropped.
        assert!(!took_effect("Add", &[OPEN], &[OPEN]));
    }

    #[test]
    fn open_close_and_end_show_as_the_channel_changes_shape() {
        assert!(took_effect("Open", &[], &[OPEN]));
        assert!(!took_effect("Open", &[], &[]));
        assert!(took_effect("Close", &[OPEN], &[(10, true)]));
        assert!(!took_effect("Close", &[OPEN], &[OPEN]));
        assert!(took_effect("End", &[(10, true)], &[]));
        assert!(!took_effect("End", &[(10, true)], &[(10, true)]));
    }
}
