//! Spawns consumers when they are due, runs the round loop that stages their requests,
//! and winds them down. A consumer owns its own behaviour; this only brings it up, asks
//! what it wants each round, and submits it.

use std::time::{Duration as StdDuration, Instant as StdInstant};

use anyhow::Context;
use subbit_core::Duration;

use subbit_tx::step::{Can, Want};

use crate::chain::{Chain, Role};
use crate::consumer::{Consumer, Dialect, Request, Tally, View};
use crate::identity::Identity;
use crate::provider::Provider;
use crate::reconcile::{self, FlatGuard, GateSpends, StepCounts};
use crate::spawn::Spawner;
use crate::telemetry::Feed;

/// Every bound/cadence the round loop runs under. Values and their rationale live with
/// their defaults in `config::Config`.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Last round in which consumers are spawned. After it spawning stops and consumers
    /// finish on their own schedules.
    pub max_rounds: u64,
    /// Rounds past `max_rounds` before every spend loop is killed and what is left is
    /// tidied.
    pub drain_grace_rounds: u64,
    /// A round takes at least this long.
    pub round: StdDuration,
    /// How far past the earliest legal `Elapse` to wait before a consumer is offered it.
    pub elapse_margin: Duration,
    /// Wall time a spend loop may report no event before it is killed.
    pub agent_stall_timeout: StdDuration,
    /// Whole-run bound on the loop, against a stuck chain.
    pub max_loop_time: StdDuration,
    /// Bound on a single chain step (a batched `Open`, or one round's `flush`).
    pub chain_step_timeout: StdDuration,
    /// Rounds of no accepted spends, with a consumer spending, that fail the run (0 = off).
    pub l2_flat_rounds: u64,
}

/// Off-chain totals for one dialect.
#[derive(Clone, Default)]
struct Group {
    consumers: usize,
    tally: Tally,
}

/// Off-chain totals by dialect, kept for consumers already reaped.
#[derive(Clone, Default)]
struct Totals {
    vanilla: Group,
    x402: Group,
}

impl Totals {
    /// Accepted spends of the consumers already folded in.
    fn ious(&self) -> u64 {
        self.vanilla.tally.ious + self.x402.tally.ious
    }
}

impl Totals {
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
    /// Not-yet-reaped consumers.
    consumers: Vec<Consumer>,
    retired: Totals,
    limits: Limits,
    floe_endpoint: String,
    /// A separately-funded wallet for the spawned `subbit-claim` process's own fee/collateral.
    claim_wallet: Identity,
    /// What was staged against what landed, by step kind.
    steps: StepCounts,
    /// Dead-L2 detector (see `reconcile::FlatGuard`).
    flat: FlatGuard,
    /// What the telemetry loop learns from the round loop: landings, tip, live count.
    feed: std::sync::Arc<Feed>,
}

/// Everything ever paid into a channel: its on-chain `amount` plus what has been subbed
/// out of it. Only an `Add` raises it.
fn funded(variables: &subbit_tx::Variables) -> u64 {
    use subbit_l1_dto::Stage;
    let subbed = match variables.stage() {
        Stage::Opened { subbed } | Stage::Closed { subbed, .. } => *subbed,
        Stage::Settled => 0,
    };
    variables.amount().saturating_add(subbed)
}

/// What the step counts read off one live channel row: its `funded` and whether it is
/// closed.
type Seen = (u64, bool);

fn seen(variables: &subbit_tx::Variables) -> Seen {
    use subbit_l1_dto::Stage;
    let closed = !matches!(variables.stage(), Stage::Opened { .. });
    (funded(variables), closed)
}

/// `keytag`'s live channel rows in `index`, as the step counts read them.
fn seen_of(
    index: &std::collections::HashMap<String, Vec<&subbit_console::Status>>,
    keytag: &str,
) -> Vec<Seen> {
    index
        .get(keytag)
        .map(|rows| rows.iter().map(|r| seen(&r.variables)).collect())
        .unwrap_or_default()
}

/// Whether a step of `kind` shows on chain, from the consumer's live channel rows before
/// and after the flush. Leaving the queue is not enough: a step dropped as stale (its
/// channel moved, or its tx died) leaves it too, and the consumer is asked again.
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

/// The `Can`s a consumer may act on now: an `Elapse` is withheld until it is legal, so a
/// consumer never needs a clock.
fn offered(can: &[Can], now: subbit_core::Instant, margin: Duration) -> Vec<Can> {
    can.iter()
        .filter(|c| !matches!(c, Can::Elapse { after } if now <= *after + margin))
        .cloned()
        .collect()
}

impl Orchestrator {
    pub fn new(
        chain: Chain,
        consumers: Vec<Consumer>,
        limits: Limits,
        floe_endpoint: String,
        claim_wallet: Identity,
        feed: std::sync::Arc<Feed>,
    ) -> Self {
        Self {
            chain,
            consumers,
            retired: Totals::default(),
            limits,
            floe_endpoint,
            claim_wallet,
            steps: StepCounts::default(),
            flat: FlatGuard::new(limits.l2_flat_rounds),
            feed,
        }
    }

    /// Closes, settles and ends every channel of `identities` (see `crate::tidy`), then
    /// sweeps the claim wallet back to the main wallet.
    pub async fn tidy(&mut self, identities: &[&crate::consumer::Identity]) -> anyhow::Result<()> {
        crate::tidy::tidy(&mut self.chain, identities, self.limits.chain_step_timeout).await?;
        self.reclaim_claim_wallet().await
    }

    async fn reclaim_claim_wallet(&mut self) -> anyhow::Result<()> {
        let batches = self
            .chain
            .reclaim_wallet(&self.floe_endpoint, self.claim_wallet.seed())
            .await
            .context("reclaiming the claim wallet's leftover balance")?;
        match batches {
            0 => println!("canary: claim wallet had nothing worth reclaiming"),
            n => println!("canary: reclaimed the claim wallet's leftover balance ({n} tx(s))"),
        }
        Ok(())
    }

    /// Spawns consumers as they come due, runs them all to completion, then tidies up.
    /// `provider` is held so its child processes live as long as the run does, and is
    /// scraped once at the end to reconcile what gate saw against what consumers did.
    pub async fn run(
        &mut self,
        spawner: Spawner,
        provider: Provider,
        require_claim_win: bool,
    ) -> anyhow::Result<()> {
        let elapsed = self.run_until_done(spawner).await?;
        // Whatever outlived the drain grace has its channel taken to its end.
        let left: Vec<&crate::consumer::Identity> = self
            .consumers
            .iter()
            .map(|c| &c.settings().identity)
            .collect();
        if !left.is_empty() {
            crate::tidy::tidy(&mut self.chain, &left, self.limits.chain_step_timeout).await?;
            self.report_landed();
        }
        anyhow::ensure!(
            !(require_claim_win && elapsed > 0),
            "claim-win invariant failed: {elapsed} consumer Elapse want(s) were reached \
             before subbit-claim settled"
        );
        println!("canary: full lifecycle complete");
        let scraped =
            crate::telemetry::scrape(&reqwest::Client::new(), &provider.metrics_url()).await;
        let gate = match scraped {
            Ok(metrics) => Some(GateSpends::from_scrape(&metrics)),
            Err(e) => {
                println!("canary: final gate scrape failed, nothing to reconcile: {e:#}");
                None
            }
        };
        self.print_summary(gate.as_ref());
        if let Some(failure) = self.flat.failure() {
            println!("canary: FAILED -- {failure}");
            anyhow::bail!("{failure}");
        }
        Ok(())
    }

    /// Builds whatever the spawner says is due, registering each with the chain. A failure
    /// is logged and retried next round.
    async fn spawn_due(&mut self, spawner: &mut Spawner) {
        let unfinished = self.consumers.iter().filter(|c| !c.is_concluded()).count();
        for _ in 0..spawner.due(unfinished) {
            let (consumer, identity) = match spawner.build().await {
                Ok(built) => built,
                Err(e) => {
                    println!("canary: spawning a consumer failed (will retry next round): {e:#}");
                    return;
                }
            };
            let label = format!("consumer-{}", consumer.settings().index);
            if let Err(e) = self.chain.register(label, identity.seed(), Role::Consumer) {
                println!("canary: registering a spawned consumer failed: {e:#}");
                return;
            }
            self.consumers.push(consumer);
        }
    }

    /// Hands telemetry what the chain saw land since the last call, and its tip.
    fn report_landed(&mut self) {
        self.feed.push(self.chain.take_landed());
        self.feed.set_tip(self.chain.tip());
    }

    /// Drops concluded consumers, folding their off-chain totals into `retired`.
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

    /// One pass per round: wait out the round's remaining time, refresh, spawn what is due,
    /// ask every consumer for its request against the chain's view of it, stage them all,
    /// flush once, then tick and reap. Spawning stops after `limits.max_rounds`; consumers
    /// then finish on their own, and anything left `drain_grace_rounds` later has its
    /// spend loop killed and its channel tidied. Returns how many `Elapse`s consumers staged.
    async fn run_until_done(&mut self, mut spawner: Spawner) -> anyhow::Result<u64> {
        let limits = self.limits;
        let start = StdInstant::now();
        let mut round = 0u64;
        let mut elapse_staged = 0u64;
        let mut next_round_at: Option<tokio::time::Instant> = None;
        // Staged steps not yet judged landed or dropped: (keytag, kind, the channel as
        // seen when the step was staged).
        let mut awaiting: Vec<(String, &'static str, Vec<Seen>)> = Vec::new();

        loop {
            anyhow::ensure!(
                start.elapsed() < limits.max_loop_time,
                "lifecycle loop exceeded {:?} without every channel completing",
                limits.max_loop_time
            );

            // A round lasts at least `limits.round`, from when the previous one began.
            if let Some(at) = next_round_at {
                tokio::time::sleep_until(at).await;
            }
            next_round_at = Some(tokio::time::Instant::now() + limits.round);

            self.chain
                .refresh()
                .await
                .context("refreshing tracked channels")?;

            let spawning = round <= limits.max_rounds && !spawner.exhausted();
            if spawning {
                self.spawn_due(&mut spawner).await;
            }

            let dashboard = self.chain.dashboard();
            let index = Chain::index(&dashboard);
            let rows_of = |keytag: &str| index.get(keytag).map(Vec::as_slice).unwrap_or(&[]);

            // Every consumer decides for itself: an `Open` when it has no channel yet, a
            // `Want` against each channel it has. A consumer with a step still in the queue
            // (left over from an earlier flush: unpicked, rolled back, or in flight) is
            // skipped: the queue resubmits it, and asking again could only duplicate it.
            let pending = self.chain.pending();

            // For the step counts only: a step from an earlier flush is judged once it has
            // left the queue, against this round's fresh view rather than the refresh at the
            // end of its flush (Floe's search can trail the landing the wallet saw by a few
            // seconds). It landed if it shows on chain; otherwise it was dropped as stale,
            // and its consumer is asked again.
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
            if !dropped.is_empty() {
                println!(
                    "canary: round {round}: {} step(s) left the queue without showing on chain \
                     (stale; asked again)",
                    dropped.len()
                );
            }

            let now = crate::time::now();
            let mut wants = Vec::new();
            // This round's newly staged steps: (keytag, kind).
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
                break;
            }

            let chain_start = StdInstant::now();
            for (keytag, want) in wants {
                let kind = want.label();
                if matches!(&want, Want::Elapse) {
                    elapse_staged += 1;
                }
                // A consumer's want is about its channel, not the utxo it saw: staged by
                // the channel's identity, it follows the channel when a concurrent
                // `subbit-claim` Sub/Settle moves it, before this flush or while its tx is
                // in flight (see `Queue::forget_spent`).
                if self.chain.want_by_id(keytag.clone(), want) {
                    staged.push((keytag, kind));
                }
            }
            let submitted = staged.len();
            if self.chain.has_staged() {
                // A failed submit puts its steps back in the queue and the next flush
                // retries them, so only a flush with no `Open` in it is fatal.
                let opens = self.chain.staged_opens();
                let carried = pending.len();
                println!(
                    "canary: round {round}: flush start ({submitted} new step(s), {opens} \
                     open(s) queued, {carried} channel(s) carried over)"
                );
                let kinds: Vec<&'static str> = staged.iter().map(|s| s.1).collect();
                self.steps.staged(&kinds);
                let flush_started = StdInstant::now();
                let flushed = {
                    let flush = tokio::time::timeout(limits.chain_step_timeout, self.chain.flush());
                    tokio::pin!(flush);
                    let mut beat = tokio::time::interval(StdDuration::from_secs(30));
                    beat.tick().await;
                    loop {
                        tokio::select! {
                            r = &mut flush => break r,
                            _ = beat.tick() => println!(
                                "canary: round {round}: still flushing after {:?} (timeout {:?})",
                                flush_started.elapsed(),
                                limits.chain_step_timeout
                            ),
                        }
                    }
                };
                println!(
                    "canary: round {round}: flush done in {:?}",
                    flush_started.elapsed()
                );
                match flushed {
                    Err(_) if opens == 0 => anyhow::bail!(
                        "round {round}: flush timed out after {:?} (chain step hung)",
                        limits.chain_step_timeout
                    ),
                    Err(_) => println!(
                        "canary: round {round}: flush timed out after {:?} (queued steps \
                         carry over)",
                        limits.chain_step_timeout
                    ),
                    Ok(Ok(())) => {}
                    Ok(Err(e)) if opens == 0 => {
                        return Err(e).context("batched lifecycle step");
                    }
                    Ok(Err(e)) => println!(
                        "canary: round {round}: batched lifecycle step failed (queued steps \
                         carry over): {e:#}"
                    ),
                }
                // Judged at a later round's refresh (see `awaiting` above).
                awaiting.extend(
                    staged
                        .iter()
                        .map(|(keytag, kind)| (keytag.clone(), *kind, seen_of(&index, keytag))),
                );
            }
            self.report_landed();
            let chain_elapsed = chain_start.elapsed();

            // Each consumer's spend loop runs on its own, independent of this round's chain
            // step -- polled here only for reporting and the stall backstop.
            let mut live_ious = 0u64;
            let mut spending = false;
            for consumer in self.consumers.iter_mut() {
                live_ious += consumer.tally().ious;
                spending |= consumer.spending();
                consumer.tick(limits.agent_stall_timeout);
            }
            // Finished consumers are in `retired`, so this only ever rises.
            let cumulative_ious = self.retired.ious() + live_ious;

            report_round(round, live_ious, cumulative_ious, submitted, chain_elapsed);
            if let Some(flat) = self.flat.observe(round, cumulative_ious, spending) {
                println!(
                    "canary: L2 FLAT: accepted spends stuck at {cumulative_ious} for {flat} \n                     round(s) while a consumer is spending -- is gate still accepting \n                     (index feed, 413s)?"
                );
            }

            self.reap();
            self.feed
                .set_live(self.consumers.iter().filter(|c| !c.is_concluded()).count());

            let last = limits.max_rounds.saturating_add(limits.drain_grace_rounds);
            match round.checked_add(1) {
                Some(next) if next <= last => {
                    if next == limits.max_rounds.saturating_add(1) {
                        println!("canary: round {round}: spawning stopped, draining");
                    }
                    round = next;
                }
                _ => {
                    println!("canary: drain grace exhausted -- killing every spend loop");
                    for consumer in self.consumers.iter_mut() {
                        consumer.finish("drain grace exhausted");
                    }
                    break;
                }
            }
        }
        Ok(elapse_staged)
    }

    /// Off-chain totals, by dialect.
    fn print_summary(&self, gate: Option<&GateSpends>) {
        let mut totals = self.retired.clone();
        for consumer in &self.consumers {
            totals.add(consumer);
        }
        let mut all = Tally::default();
        let mut count = 0;
        for (name, g) in [("Vanilla", &totals.vanilla), ("X402", &totals.x402)] {
            println!(
                "canary: summary -- {name}: {} consumer(s), {}",
                g.consumers, g.tally
            );
            all.merge(&g.tally);
            count += g.consumers;
        }
        println!("canary: summary -- {count} consumer(s), {all}");
        for line in self.steps.report() {
            println!("canary: L1 steps -- {line}");
        }
        if let Some(gate) = gate {
            for line in reconcile::spend_report(&all, gate) {
                println!("canary: L2 vs gate -- {line}");
            }
        }
    }
}

/// One line per pass, skipped when nothing happened.
fn report_round(
    round: u64,
    live_ious: u64,
    cumulative_ious: u64,
    submitted: usize,
    chain_elapsed: StdDuration,
) {
    if cumulative_ious == 0 && submitted == 0 {
        return;
    }
    println!(
        "canary: round {round}: {live_ious} spend(s) by live consumers, {cumulative_ious} cumulative, {submitted} chain step(s) submitted in {chain_elapsed:?}"
    );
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
