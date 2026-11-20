//! Orchestrates scenarios.

use std::time::{Duration as StdDuration, Instant as StdInstant};

use anyhow::Context;
use subbit_tx::step::{Can, Want};

use crate::chain::{Chain, Role};
use crate::consumer::{AgentStatus, Consumer, Dialect, Request, Roster, StopReason, View};
use crate::identity::Identity;
use crate::provider::Provider;
use crate::time::Round;

/// Every bound/cadence the round loop runs under. Values and their rationale live with
/// their defaults in `config::Config`; this is just what `Orchestrator` carries.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Hard cap on active rounds before every consumer's `Agent` is killed and the
    /// whole run switches over to `Round::Tidying` regardless of any seat's own
    /// schedule. Irrelevant to a `new_tidy` build, which starts in `Round::Tidying`.
    /// Set to a very large value for an endurance run that should only stop when killed.
    pub max_rounds: u64,
    /// How long the slow-poll phase waits before forcing the next round --
    /// irrelevant to a `new_tidy` build (see `max_rounds`).
    pub round_poll_upper_bound: StdDuration,
    /// Elapsed time an agent may report active with zero new events (a hung spend
    /// future, not a rejected one -- `failure_cap` already covers rejections) before
    /// it's killed. Checked once per round, but measured in wall time, not a round
    /// count: a round's length varies with its own chain step, so a round count would
    /// be an elastic time budget that could exceed `max_loop_time` itself.
    pub agent_stall_timeout: StdDuration,
    /// Whole-run bound on `run_until_done`, against a stuck chain.
    pub max_loop_time: StdDuration,
    /// Bound on a single chain step (a batched `Open`, or one round's `flush`),
    /// independent of `max_loop_time`'s whole-run budget -- so a hung
    /// `submit`/`wait_for_landing` surfaces promptly instead of silently eating the
    /// whole budget.
    pub chain_step_timeout: StdDuration,
    /// How often an active run sweeps the claim wallet's leftover balance back to the
    /// canary wallet, independent of the final teardown sweep `reclaim_claim_wallet`
    /// always does. See `Config::claim_refund_interval_secs`'s own doc for why this is a
    /// flat interval rather than a balance check.
    pub claim_refund_interval: StdDuration,
}

/// Per-consumer memory for the agent-stall backstop (`Limits::agent_stall_timeout`),
/// plus one-shot reporting of a terminal `StopReason`.
#[derive(Clone, Copy)]
struct AgentWatch {
    last_events: Option<u64>,
    last_progress: StdInstant,
    reported: Option<StopReason>,
    killed: bool,
}

impl Default for AgentWatch {
    fn default() -> Self {
        Self {
            last_events: None,
            last_progress: StdInstant::now(),
            reported: None,
            killed: false,
        }
    }
}

impl AgentWatch {
    fn observe(
        &mut self,
        idx: usize,
        status: &AgentStatus,
        consumer: &Consumer,
        agent_stall_timeout: StdDuration,
    ) {
        if let Some(reason) = status.stop_reason.filter(|r| r.is_terminal()) {
            if self.reported != Some(reason) {
                println!(
                    "canary: consumer #{idx}: agent stopped ({reason:?}) after {} spend(s), {} event(s)",
                    status.ious_total, status.events_total
                );
                self.reported = Some(reason);
            }
            return;
        }
        // Parked on a cutoff (`Some(Cutoff)`) is idle by design, not a stall; and
        // there's nothing left to watch once killed.
        if self.killed || status.stop_reason.is_some() {
            self.last_events = Some(status.events_total);
            self.last_progress = StdInstant::now();
            return;
        }
        match self.last_events {
            Some(last) if last == status.events_total => {}
            _ => {
                self.last_events = Some(status.events_total);
                self.last_progress = StdInstant::now();
            }
        }
        if self.last_progress.elapsed() >= agent_stall_timeout {
            println!(
                "canary: consumer #{idx}: agent reports active but produced no event for \
                 {agent_stall_timeout:?} (stuck at {} event(s), {} spend(s)) -- killing it",
                status.events_total, status.ious_total
            );
            consumer.kill_agent();
            self.killed = true;
        }
    }
}

/// Keeps the consumer population topped up during an active run.
pub struct Spawner {
    pub roster: Roster,
    /// Spawn whenever fewer than this many consumers aren't `Done`.
    pub threshold: usize,
}

/// Off-chain totals for one dialect.
#[derive(Clone, Copy, Default)]
struct Tally {
    consumers: usize,
    spent: u64,
    committed: u64,
}

/// Off-chain totals by dialect, kept for consumers already reaped.
#[derive(Clone, Default)]
struct L2Tally {
    vanilla: Tally,
    x402: Tally,
}

impl L2Tally {
    fn add(&mut self, consumer: &Consumer) {
        let (Some(dialect), Some(status)) = (consumer.settings().dialect, consumer.status()) else {
            return;
        };
        let t = match dialect {
            Dialect::Vanilla => &mut self.vanilla,
            Dialect::X402 => &mut self.x402,
        };
        t.consumers += 1;
        t.spent += status.spent;
        t.committed += status.committed.unwrap_or(0);
    }
}

pub struct Orchestrator {
    chain: Chain,
    /// Held only so the provider's child processes live as long as the run does.
    _provider: Option<Provider>,
    /// Not-yet-reaped consumers; each carries its own `Open`.
    consumers: Vec<Consumer>,
    /// Same length/order as `consumers`.
    watch: Vec<AgentWatch>,
    retired: L2Tally,
    spawner: Option<Spawner>,
    resume_round: u64,
    limits: Limits,
    /// `None` only for a tidy-only build (`tidy()` never calls `run()`).
    floe_endpoint: Option<String>,
    /// A separately-funded wallet for the spawned `subbit-claim` process's own fee/collateral.
    claim_wallet: Option<Identity>,
    /// `true` only for a tidy-only build: `run_until_done` then forces a `Settle` itself
    /// (via `chain::Chain::stage_settle`, the provider-admin action) for any `Closed` channel,
    /// rather than waiting out `Elapse`'s own close-period margin. A normal `run()` never does
    /// this -- the spawned `subbit-claim` owns every claim there (see `simplify.md`'s own
    /// note on why `tidy` alone can't just ask it to).
    admin_settle: bool,
    /// Test-only invariant: the live claim service must settle every closed channel
    /// before the consumer can stage its own unilateral `Elapse`.
    require_claim_win: bool,
}

impl Orchestrator {
    /// Every consumer heads to `Elapse` on its own once its `Close` lands (`L1::want`'s
    /// standard behaviour), racing `subbit-claim`'s `Settle` rather than waiting for it.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        chain: Chain,
        provider: Provider,
        consumers: Vec<Consumer>,
        spawner: Option<Spawner>,
        resume_round: u64,
        limits: Limits,
        floe_endpoint: String,
        claim_wallet: Identity,
        require_claim_win: bool,
    ) -> Self {
        Self {
            chain,
            _provider: Some(provider),
            watch: vec![AgentWatch::default(); consumers.len()],
            consumers,
            retired: L2Tally::default(),
            spawner,
            resume_round,
            limits,
            floe_endpoint: Some(floe_endpoint),
            claim_wallet: Some(claim_wallet),
            admin_settle: false,
            require_claim_win,
        }
    }

    /// Tidy-only build: `tidy()` never needs a `Provider`, and its placeholder
    /// consumers (no `AgentConfig`) never have an `Agent`. It starts in `Round::Tidying`,
    /// so `limits.max_rounds`/`round_poll_upper_bound` are irrelevant.
    pub fn new_tidy(
        chain: Chain,
        consumers: Vec<Consumer>,
        limits: Limits,
        floe_endpoint: String,
        claim_wallet: Identity,
    ) -> Self {
        Self {
            chain,
            _provider: None,
            watch: vec![AgentWatch::default(); consumers.len()],
            consumers,
            retired: L2Tally::default(),
            spawner: None,
            resume_round: 0,
            limits,
            floe_endpoint: Some(floe_endpoint),
            claim_wallet: Some(claim_wallet),
            admin_settle: true,
            require_claim_win: false,
        }
    }

    /// Verifies the chain has no duplicate-identity channels, and any existing channel is still
    /// `Opened` (resumable) unless `--resume` is set. `Err` means `tidy` should run first.
    pub fn check(&self) -> anyhow::Result<()> {
        let dashboard = self.chain.dashboard();
        for (i, consumer) in self.consumers.iter().enumerate() {
            let id = &consumer.settings().identity;
            if let Some((_, can)) =
                Chain::can_for_consumer(&dashboard, &id.iou_key, id.tag.as_ref(), &id.vkh)?
            {
                anyhow::ensure!(
                    self.resume_round > 0 || is_resumable(&can),
                    "consumer {i}'s existing channel (tag {:?}) is past Opened already",
                    id.tag
                );
            }
        }
        Ok(())
    }

    /// Drives every consumer straight into `Round::Tidying` from the first pass (no
    /// slow-poll phase -- there's only one thing left to ask), then runs the same loop
    /// `run` does until nothing's left, then sweeps whatever's left in the claim wallet
    /// back to the main wallet.
    pub async fn tidy(&mut self) -> anyhow::Result<()> {
        self.run_until_done(Round::Tidying).await?;
        println!("canary: tidy complete -- no recognized channels left");
        self.reclaim_claim_wallet().await?;
        Ok(())
    }

    /// No-op unless this build actually carries a claim wallet and Floe endpoint (both are
    /// only ever `None` for a `new_tidy` build predating this reclaim step).
    async fn reclaim_claim_wallet(&mut self) -> anyhow::Result<()> {
        let (Some(floe_endpoint), Some(claim_wallet)) =
            (self.floe_endpoint.clone(), self.claim_wallet)
        else {
            return Ok(());
        };
        let batches = self
            .chain
            .reclaim_wallet(&floe_endpoint, claim_wallet.seed())
            .await
            .context("reclaiming the claim wallet's leftover balance")?;
        match batches {
            0 => println!("canary: claim wallet had nothing worth reclaiming"),
            n => println!("canary: reclaimed the claim wallet's leftover balance ({n} tx(s))"),
        }
        Ok(())
    }

    /// Drives the full lifecycle. Every consumer opens its own channel when its round
    /// comes, so there's no separate open phase.
    pub async fn run(&mut self) -> anyhow::Result<()> {
        // FIXME: each Agent is always built fresh, unaware of resume_round -- only L1's
        // own schedule resumes correctly. Not an issue while --resume is unused.
        self.run_until_done(Round::Active(self.resume_round))
            .await?;
        println!("canary: full lifecycle complete");
        self.print_l2_summary();
        Ok(())
    }

    /// Builds new consumers (starting at or after `round`) until `spawner.threshold` of
    /// them aren't concluded. A failure is logged and retried next round.
    async fn spawn_consumers(&mut self, round: u64) {
        let Some(spawner) = &mut self.spawner else {
            return;
        };
        let mut active = self.consumers.iter().filter(|c| !c.is_concluded()).count();
        while active < spawner.threshold {
            let (consumer, identity) = match spawner.roster.next(round).await {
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
            self.watch.push(AgentWatch::default());
            active += 1;
        }
    }

    /// Drops concluded consumers, folding their off-chain totals into `retired`.
    fn reap(&mut self) {
        let mut i = 0;
        while i < self.consumers.len() {
            if self.consumers[i].is_concluded() {
                let consumer = self.consumers.swap_remove(i);
                self.watch.swap_remove(i);
                consumer.kill_agent();
                self.retired.add(&consumer);
            } else {
                i += 1;
            }
        }
    }

    /// One pass per round: slow-poll (skipped once `Round::Tidying`, and on the first
    /// pass), refresh, spawn, ask every consumer for its request against the chain's
    /// view of it, stage them all, flush once, then `next()` every consumer
    /// unconditionally -- the coupling that keeps `next()` from ever firing on an
    /// independent cadence. `limits.max_rounds` bounds the active phase; once exceeded,
    /// every `Agent` is killed and `round` becomes `Round::Tidying` for good. Bounded
    /// overall by `limits.max_loop_time` against a stuck chain.
    async fn run_until_done(&mut self, start_round: Round) -> anyhow::Result<()> {
        let limits = self.limits;
        let start = StdInstant::now();
        let mut round = start_round;
        let mut elapse_staged = 0u64;
        let mut last_refund = StdInstant::now();
        let mut first_pass = true;
        if let Round::Active(r) = round
            && r > 0
        {
            println!("canary: resuming main loop at round {r}");
        }

        loop {
            anyhow::ensure!(
                start.elapsed() < limits.max_loop_time,
                "lifecycle loop exceeded {:?} without every channel completing",
                limits.max_loop_time
            );

            // No smarter round-due signal yet (see `plan-canary-orchestrator-triggers.md`'s
            // own open question 1) -- just the upper bound itself. Skipped on the first
            // pass so round 0's `Open`s go out immediately.
            // Tidying polls at the same cadence (it used to spin on `refresh` with no pause
            // while waiting on close-period margins).
            if !first_pass {
                tokio::time::sleep(limits.round_poll_upper_bound).await;
            }
            first_pass = false;

            self.chain
                .refresh()
                .await
                .context("refreshing tracked channels")?;

            if let Round::Active(r) = round {
                self.spawn_consumers(r).await;
            }

            let dashboard = self.chain.dashboard();
            let index = Chain::index(&dashboard);
            let rows_of = |keytag: &str| index.get(keytag).map(Vec::as_slice).unwrap_or(&[]);

            // Admin-only (`tidy` builds): force a `Settle` for any `Closed` channel right away
            // -- `Stage::Settled => vec![Can::End]` (`packages/tx/src/channel.rs`) means this
            // turns an otherwise-long `Elapse` wait (the full close-period margin) into an
            // immediate `End` next round, rather than the consumer's own `exit_want` having to
            // wait it out. Staged here, submitted below alongside this round's other requests.
            let mut staged_settles = 0usize;
            // Inputs an admin `Settle` was staged against this round: the consumer's own want
            // for the same channel (typically a long-wait `Elapse`) must not be staged over it.
            let mut settled_inputs = std::collections::BTreeSet::new();
            if self.admin_settle {
                for consumer in &self.consumers {
                    let identity = &consumer.settings().identity;
                    let keytag = identity.keytag();
                    for row in rows_of(&keytag) {
                        if !row.can.iter().any(|c| matches!(c, Can::Settle { .. })) {
                            continue;
                        }
                        let iou = match consumer.status().and_then(|s| s.committed_iou) {
                            Some(iou) => iou,
                            // A `tidy` placeholder has no `Agent` to supply one -- sign a
                            // zero-gain IOU for the channel's own on-chain `subbed`
                            // instead, entirely offline (see `Identity::sign_iou`).
                            None => {
                                let Some(channel) = self.chain.channels().get(&row.input) else {
                                    continue;
                                };
                                let subbed = match channel.variables().stage() {
                                    subbit_l1_dto::Stage::Closed { subbed, .. } => *subbed,
                                    _ => continue,
                                };
                                identity.sign_iou(subbed)
                            }
                        };
                        match self.chain.stage_settle(&keytag, iou) {
                            Ok(()) => {
                                staged_settles += 1;
                                settled_inputs.insert(row.input.clone());
                            }
                            Err(e) => println!(
                                "canary: tidy: admin settle failed for a consumer (will retry next round): {e:#}"
                            ),
                        }
                    }
                }
            }

            // Every consumer decides for itself: an `Open` when it has no channel yet,
            // a `Want` against each channel it has.
            let now = crate::time::now();
            let mut wants = Vec::new();
            let mut opens = 0usize;
            for consumer in self.consumers.iter_mut() {
                let keytag = consumer.settings().identity.keytag();
                let rows = rows_of(&keytag);
                if rows.is_empty() {
                    if let Some(Request::Open(spec)) = consumer.run(round, View::NoChannel, now) {
                        self.chain.stage_open(&spec.constants, spec.deposit);
                        opens += 1;
                    }
                    continue;
                }
                for row in rows {
                    if settled_inputs.contains(&row.input) {
                        continue;
                    }
                    if let Some(Request::Want(want)) =
                        consumer.run(round, View::Channel(&row.can), now)
                    {
                        wants.push((row.input.clone(), keytag.clone(), want));
                    }
                }
            }

            let spawning = self.spawner.is_some() && matches!(round, Round::Active(_));
            if !spawning && self.consumers.iter().all(|c| c.is_done(round)) {
                break;
            }

            if matches!(round, Round::Tidying)
                && wants.is_empty()
                && opens == 0
                && staged_settles == 0
            {
                let waiting: Vec<usize> = self
                    .consumers
                    .iter()
                    .filter(|c| !c.is_done(round))
                    .map(|c| c.settings().index)
                    .collect();
                println!(
                    "canary: tidying: nothing to submit, waiting on {} consumer(s) {waiting:?} \
                     ({:?} elapsed)",
                    waiting.len(),
                    start.elapsed()
                );
            }

            let chain_start = StdInstant::now();
            let mut submitted = opens;
            let mut targeted_inputs = Vec::new();
            for (input, keytag, want) in wants {
                if matches!(&want, Want::Elapse) {
                    elapse_staged += 1;
                }
                // An `Add` is staged by the channel's own identity, not a
                // frozen input -- robust to that channel's own utxo moving
                // underneath it between this round's refresh and this
                // flush/submit (e.g. a concurrent `subbit-claim` Sub/Settle
                // landing on the same channel). Everything else keeps the
                // exact-input pairing it always had.
                let accepted = if matches!(want, Want::Add { .. }) {
                    self.chain.want_by_id(keytag, want)
                } else {
                    self.chain.want(input.clone(), want)
                };
                if accepted {
                    submitted += 1;
                    targeted_inputs.push(input);
                }
            }
            if submitted > 0 || staged_settles > 0 {
                // A failed `Open` is re-requested by its consumer next round, so only a
                // round with nothing but wants/settles treats a flush failure as fatal.
                println!(
                    "canary: round {round:?}: flush start ({opens} open(s), {} want(s), \
                     {staged_settles} settle(s))",
                    submitted - opens
                );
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
                                "canary: round {round:?}: still flushing after {:?} (timeout {:?})",
                                flush_started.elapsed(),
                                limits.chain_step_timeout
                            ),
                        }
                    }
                };
                println!(
                    "canary: round {round:?}: flush done in {:?}",
                    flush_started.elapsed()
                );
                match flushed {
                    Err(_) if opens == 0 => anyhow::bail!(
                        "round {round:?}: flush timed out after {:?} (chain step hung)",
                        limits.chain_step_timeout
                    ),
                    Err(_) => println!(
                        "canary: round {round:?}: flush timed out after {:?} (Opens will be \
                         re-requested)",
                        limits.chain_step_timeout
                    ),
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        // `flush`'s own `wait_for_landing` only ever watches the one hash it
                        // itself submitted -- it can't notice a *different* tx (an earlier
                        // retry the client wrongly treated as rejected, or a genuinely
                        // competing step) consuming the same channel input and landing the
                        // intended effect anyway. Re-check directly: if every input this
                        // round targeted is already gone, the step's effect already happened
                        // on-chain under some other tx -- resolved, not a failure. Mirrors
                        // `subbit-claim`'s `Mule` dead-input detection.
                        self.chain.refresh().await.context(
                            "refreshing to check for contention after a lifecycle-step error",
                        )?;
                        let live_channels = self.chain.channels();
                        let contended = targeted_inputs
                            .iter()
                            .filter(|i| !live_channels.contains_key(i))
                            .count();
                        if contended == 0 && opens == 0 {
                            return Err(e).context("batched lifecycle step");
                        }
                        println!(
                            "canary: round {round:?}: batched lifecycle step didn't confirm \
                             landing under its own tx ({contended}/{} targeted input(s) already \
                             spent by something else, {opens} Open(s) to re-request): {e:#}",
                            targeted_inputs.len(),
                        );
                    }
                }
            }
            let chain_elapsed = chain_start.elapsed();

            // Each seat's L2 agent runs on its own, independent of this round's chain step
            // -- queried here only to report it and for the per-agent stall backstop
            // (see `AgentWatch`).
            let mut total_ious = 0u64;
            for (consumer, watch) in self.consumers.iter().zip(self.watch.iter_mut()) {
                let Some(status) = consumer.status() else {
                    continue;
                };
                total_ious += status.ious_total;
                watch.observe(
                    consumer.settings().index,
                    &status,
                    consumer,
                    limits.agent_stall_timeout,
                );
            }

            report_round(round, total_ious, submitted, chain_elapsed);

            // Only during an active run, never mid-`Tidying` -- that path already gets its
            // own unconditional reclaim at the very end (`tidy`'s own call). A failed sweep
            // is logged, not propagated: a transient chain hiccup shouldn't abort an
            // otherwise-healthy endurance run.
            if matches!(round, Round::Active(_))
                && last_refund.elapsed() >= limits.claim_refund_interval
            {
                last_refund = StdInstant::now();
                if let Err(e) = self.reclaim_claim_wallet().await {
                    println!(
                        "canary: periodic claim-wallet refund failed (will retry next \
                         interval): {e:#}"
                    );
                }
            }

            // Unconditionally, for every consumer -- cheap/safe on one that wasn't actually
            // parked. Only ever fires right after this round's own drain.
            for consumer in &self.consumers {
                consumer.next();
            }

            self.reap();

            round = match round {
                Round::Active(r) => match r.checked_add(1) {
                    Some(next_round) if next_round <= limits.max_rounds => {
                        Round::Active(next_round)
                    }
                    _ => {
                        self.force_tidy(&format!("round budget ({}) exhausted", limits.max_rounds))
                    }
                },
                Round::Tidying => Round::Tidying,
            };
        }
        if self.require_claim_win && elapse_staged > 0 {
            anyhow::bail!(
                "claim-win invariant failed: {elapse_staged} consumer Elapse want(s) were \
                 reached before subbit-claim settled"
            );
        }
        Ok(())
    }

    /// Kills every agent and switches to `Round::Tidying` for good, once the round budget
    /// runs out.
    fn force_tidy(&self, reason: &str) -> Round {
        println!("canary: {reason} -- killing every agent and tidying");
        for consumer in &self.consumers {
            consumer.kill_agent();
        }
        Round::Tidying
    }

    /// Off-chain L2 totals, by dialect.
    fn print_l2_summary(&self) {
        let mut tally = self.retired.clone();
        for consumer in &self.consumers {
            tally.add(consumer);
        }
        let rows = [("Vanilla", tally.vanilla), ("X402", tally.x402)];
        let count: usize = rows.iter().map(|(_, t)| t.consumers).sum();
        let spent: u64 = rows.iter().map(|(_, t)| t.spent).sum();
        let committed: u64 = rows.iter().map(|(_, t)| t.committed).sum();
        println!(
            "canary: L2 summary -- {count} consumer(s), total spent={spent} total committed={committed}"
        );
        for (name, t) in rows {
            println!(
                "canary: L2 summary -- {name}: {} consumer(s), spent={} committed={}",
                t.consumers, t.spent, t.committed
            );
        }
    }
}

/// The one stage `check` knows how to resume.
fn is_resumable(can: &[Can]) -> bool {
    can.iter()
        .any(|c| matches!(c, Can::Add | Can::Sub { .. } | Can::Close))
}

/// One line per pass, skipped when nothing happened. `total_ious` is every consumer
/// agent's current reported `ious_total`, queried fresh this round -- observational
/// only, since each agent runs on its own schedule, unrelated to this round's chain
/// step (`chain_elapsed`).
fn report_round(round: Round, total_ious: u64, submitted: usize, chain_elapsed: StdDuration) {
    if total_ious == 0 && submitted == 0 {
        return;
    }
    let round = match round {
        Round::Active(r) => r.to_string(),
        Round::Tidying => "tidying".to_string(),
    };
    println!(
        "canary: round {round}: {total_ious} total spend(s) observed, {submitted} chain step(s) submitted in {chain_elapsed:?}"
    );
}
