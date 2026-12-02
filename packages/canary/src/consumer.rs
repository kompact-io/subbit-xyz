use anyhow::Context;
use subbit_core::{Duration, Hash28, Tag, VerifyingKey};
use subbit_l1_dto::Constants;
use subbit_tx::step::{Can, Want};

use crate::identity::hash28_from_seed;

mod any_stamp;
mod behaviour;
mod l1;
mod l2;
mod lifecycle;
mod persona;
mod tally;

pub use any_stamp::Dialect;
#[cfg(test)]
pub(crate) use behaviour::Span;
pub use l2::Tuning as AgentTuning;
pub use persona::{Persona, Plan};
pub use tally::{Reject, Tally};

use l1::L1;
use l2::L2;
use lifecycle::Lifecycle;

/// Derived from the consumer's seed.
pub struct Identity {
    pub tag: Tag,
    pub vkh: Hash28,
    pub iou_key: VerifyingKey,
}

impl Identity {
    pub fn derive(seed: [u8; 32], tag: Tag) -> Self {
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&seed);
        Self {
            vkh: hash28_from_seed(&seed),
            iou_key: VerifyingKey::from(signing_key.verifying_key().to_bytes()),
            tag,
        }
    }

    pub fn keytag(&self) -> String {
        self.iou_key.to_string() + &self.tag.to_string()
    }
}

pub struct Settings {
    /// Run-wide, never reused.
    pub index: usize,
    pub identity: Identity,
    pub deposit: u64,
    pub dialect: Dialect,
}

/// The provider's own terms, read from its gate; every `Open` is built against them.
#[derive(Debug, Clone, Copy)]
pub struct Terms {
    pub provider: Hash28,
    pub close_period: Duration,
}

impl Terms {
    /// Accepted only if canary can open under them: its own validator, network, and lovelace.
    pub async fn fetch(gate_url: &str, network: subbit_l2_dto::Network) -> anyhow::Result<Self> {
        let url = format!("{gate_url}/v1/terms");
        let terms: subbit_l2_dto::Terms = reqwest::get(&url)
            .await
            .and_then(reqwest::Response::error_for_status)
            .with_context(|| format!("fetching {url}"))?
            .json()
            .await
            .with_context(|| format!("parsing {url}"))?;
        Self::accept(terms, network)
    }

    fn accept(
        terms: subbit_l2_dto::Terms,
        network: subbit_l2_dto::Network,
    ) -> anyhow::Result<Self> {
        let script = Hash28::from(<[u8; 28]>::from(subbit_tx::VALIDATOR.hash));
        anyhow::ensure!(
            terms.script == script,
            "provider's script {} is not this build's validator {script}",
            terms.script
        );
        anyhow::ensure!(
            terms.network == network,
            "provider is on {:?}, canary on {network:?}",
            terms.network
        );
        anyhow::ensure!(
            terms.asset == subbit_l2_dto::Asset::Lovelace,
            "provider asks for {:?}; canary opens lovelace channels only",
            terms.asset
        );
        Ok(Self {
            provider: terms.provider,
            close_period: terms.close_period,
        })
    }
}

#[derive(Debug)]
pub enum Request {
    Open(OpenSpec),
    Want(Want),
}

#[derive(Debug)]
pub struct OpenSpec {
    pub constants: Constants,
    pub deposit: u64,
}

/// `Can`s arrive already clock-gated by the orchestrator, so a consumer needs no clock.
#[derive(Debug, Clone, Copy)]
pub enum View<'a> {
    NoChannel,
    Channel { can: &'a [Can], funded: u64 },
}

/// See `Consumer::tick`.
struct Stall {
    last_events: u64,
    last_progress: std::time::Instant,
    reported: bool,
    killed: bool,
}

/// One simulated user: its on-chain `Lifecycle` and off-chain spend loop (`L2`). Knows time
/// only as rounds.
pub struct Consumer {
    life: Lifecycle,
    l2: L2,
    stall: Stall,
}

impl Consumer {
    /// Connects its L2 stamp; spends nothing until its channel is seen.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn(
        index: usize,
        seed: [u8; 32],
        tag: Tag,
        plan: Plan,
        provider_base_url: String,
        tuning: AgentTuning,
        terms: Terms,
    ) -> anyhow::Result<Self> {
        let l2 = L2::connect(
            &seed,
            tag.as_ref(),
            plan.dialect,
            provider_base_url,
            plan.behaviour,
            tuning,
            plan.amount_cutoff,
            plan.window,
        )
        .await?;
        let settings = Settings {
            index,
            identity: Identity::derive(seed, tag),
            deposit: plan.deposit,
            dialect: plan.dialect,
        };
        Ok(Self {
            life: Lifecycle::new(
                settings,
                terms,
                L1::new(plan.deposit, plan.add_amounts, plan.add_below),
            ),
            l2,
            stall: Stall::new(),
        })
    }

    pub fn settings(&self) -> &Settings {
        &self.life.settings
    }

    /// Spending starts the round its channel is first seen. Only asked while nothing of its is
    /// queued, so being asked again means its last step disappeared (stale or rolled back).
    pub fn run(&mut self, view: View<'_>) -> Option<Request> {
        let was_live = self.life.is_live();
        let spend = l1::Spend {
            spent: self.l2.tally().spent,
            stopped: self.l2.stopped().is_some(),
        };
        let request = self.life.run(view, spend);
        if !was_live && self.life.is_live() {
            self.l2.start();
        }
        // Close means done: stop spending, whatever adds are still pending.
        if matches!(request, Some(Request::Want(Want::Close))) {
            self.l2.close();
        }
        request
    }

    pub fn is_concluded(&self) -> bool {
        self.life.is_concluded()
    }

    pub fn tally(&self) -> Tally {
        self.l2.tally()
    }

    pub fn spending(&self) -> bool {
        self.l2.spending()
    }

    /// Once per round: reports a stopped loop once, and kills one with no event for
    /// `stall_timeout` (a hung spend; the failure cap covers rejections).
    pub fn tick(&mut self, stall_timeout: std::time::Duration) {
        // The loop has not started while the channel is still opening: nothing to watch.
        if !self.life.is_live() && !self.life.is_concluded() {
            self.stall.last_progress = std::time::Instant::now();
            return;
        }
        let l2 = &self.l2;
        let idx = self.life.settings.index;
        let tally = l2.tally();
        if l2.stopped().is_some() {
            self.report_end("");
            return;
        }
        if self.stall.killed {
            return;
        }
        let events = tally.events();
        if events != self.stall.last_events {
            self.stall.last_events = events;
            self.stall.last_progress = std::time::Instant::now();
        }
        if self.stall.last_progress.elapsed() >= stall_timeout {
            tracing::warn!(
                index = idx,
                events,
                timeout_s = stall_timeout.as_secs_f64(),
                "stalled"
            );
            l2.kill();
            self.stall.killed = true;
        }
    }
}

impl Consumer {
    /// Kills the spend loop and ensures exactly one `ended` is reported: the loop's stop reason,
    /// else `why`, else that it never ran (the abort pre-empts the loop's last publish).
    pub fn finish(&mut self, why: &str) {
        self.l2.kill();
        self.report_end(why);
    }

    fn report_end(&mut self, why: &str) {
        if self.stall.reported {
            return;
        }
        self.stall.reported = true;
        let idx = self.life.settings.index;
        let tally = self.l2.tally();
        let (reason, why) = match (self.l2.stopped(), self.l2.started()) {
            (Some(reason), _) => (reason.name(), None),
            (None, true) => ("killed", Some(why)),
            (None, false) => ("never_ran", Some(why)),
        };
        tracing::info!(
            index = idx,
            transition = "ended",
            reason,
            why,
            ok = tally.ious,
            ko = tally.ko(),
            committed = tally.committed,
            spent = tally.spent,
            peak_in_flight = tally.peak_in_flight,
            "consumer"
        );
    }
}

impl Stall {
    fn new() -> Self {
        Self {
            last_events: 0,
            last_progress: std::time::Instant::now(),
            reported: false,
            killed: false,
        }
    }
}
