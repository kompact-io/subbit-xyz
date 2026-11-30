//! Canary's own config, loaded through `subbit-config`: a committed scenario as the base,
//! keys from the secrets overlay, and where to reach the provider and the chain from env.
//! Everything the provider says (its key, close period, catalog) comes from its terms.

use std::collections::BTreeMap;

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::consumer::Persona;

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    /// The network canary's Floe endpoint serves (Floe does not say). The provider's terms
    /// must name the same one.
    pub network: subbit_l2_dto::Network,
    /// Floe gRPC endpoint, for canary's own L1 work.
    pub floe_endpoint: String,
    /// The provider's gate: its terms and its L2 routes.
    pub gate_url: String,
    /// The index consumers follow their channels through.
    pub index_url: String,
    /// Hex-encoded 32-byte root seed every consumer key is derived from.
    pub l2_seed_hex: String,
    /// Hex-encoded 32-byte signing key of the funded wallet that pays for every `Open`.
    pub wallet_skey: String,
    /// Private `/metrics` listener. Absent, none is opened.
    #[serde(default)]
    pub telemetry: Option<TelemetryConfig>,
    #[serde(flatten)]
    pub scenario: Scenario,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TelemetryConfig {
    /// e.g. `127.0.0.1:9825`
    pub listen: std::net::SocketAddr,
}

/// What this run does: who turns up, how they behave, and the bounds it runs under.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Scenario {
    /// What kinds of consumer exist: each a distribution over deposit, dialect, adds and
    /// L2 behaviour. Which one a consumer is comes from `[spawn].mix`.
    pub personas: BTreeMap<String, Persona>,
    /// Who turns up, and how fast.
    pub spawn: crate::spawn::Config,
    /// Last round in which consumers are spawned. After it, spawning stops and consumers
    /// finish on their own schedules. Set very large (e.g. `u64::MAX`) for an endurance
    /// run that only stops when killed.
    pub max_rounds: u64,
    /// Rounds after `max_rounds` that unfinished consumers get to wind down before every
    /// spend loop is killed and what is left is tidied.
    pub drain_grace_rounds: u64,
    /// A round is one pass of the loop; it takes at least this long (it takes longer when
    /// its chain step does).
    pub round_secs: u64,
    /// Seconds to wait past the earliest legal `Elapse` before a consumer asks for it.
    pub elapse_margin_secs: u64,
    /// Fail the run if any consumer ever stages `Elapse`.
    pub require_claim_win: bool,
    /// Consumer indices below this are this run's keys, for `status`, `tidy` and the
    /// check that no channel of ours is already on chain.
    pub scan_consumers: usize,
    /// Most of canary's own txs in the mempool at once: the consumers' choice, not the
    /// provider's (`subbit_tx::lifecycle::Config::max_in_flight`).
    pub max_in_flight: usize,

    // --- L2 agent (every consumer's spend loop) ---
    /// Seconds a rejected spend makes an agent wait before retrying, on top of its
    /// `pace`. Keeps a `pace = 0` agent from flooding gate with 402s while its
    /// channel's `Open` is still clearing finality.
    pub reject_backoff_secs: u64,
    /// Consecutive counted rejections (stale IOU/auth, rate-limited, transport --
    /// not `InsufficientFunds`) before an agent gives up for good.
    pub failure_cap: u32,

    // --- orchestrator round loop ---
    /// Elapsed time an agent may report active with zero new events (a hung spend, not
    /// a rejected one) before the orchestrator kills it. Wall time, not a round count --
    /// see `orchestrator::Limits::agent_stall_timeout`.
    pub agent_stall_timeout_secs: u64,
    /// Whole-run bound on the lifecycle loop, against a stuck chain. Also bounds `tidy`.
    pub max_loop_time_secs: u64,
    /// Backstop on one chain step (a batched `Open`, one round's `flush`). Waiting on a tx is
    /// the `Mule`'s, bounded by `Policy::DEFAULT`; this only catches a hang past that.
    pub chain_step_timeout_secs: u64,
    /// Rounds the cumulative accepted-spend count may stay flat while a consumer is spending
    /// before canary warns `l2_flat` and fails the run. 0 turns the guard off.
    pub l2_flat_rounds: u64,

    // --- chain ---
    /// Per-attempt bound on one discovery call; see `chain::retry_transient!`.
    pub discovery_call_timeout_secs: u64,
    /// Total elapsed retry budget for a discovery call before aborting the run.
    pub discovery_give_up_after_secs: u64,

    // --- watching a run from subbit-app ---
    /// Mirror the canary's console store (keyring of every consumer, index URL) to this
    /// file as the run goes. Point it at `packages/app/dev-store.json` and use the app's
    /// "Load test store". Holds signing keys in the clear: dev only.
    pub app_store: Option<String>,
    /// HTTP Floe URL written into that store (the canary itself uses gRPC).
    pub app_floe_url: String,
}

impl Default for Scenario {
    fn default() -> Self {
        Self {
            personas: BTreeMap::new(),
            spawn: crate::spawn::Config::default(),
            max_rounds: 60,
            drain_grace_rounds: 60,
            round_secs: 5,
            elapse_margin_secs: 120,
            require_claim_win: false,
            scan_consumers: 256,
            max_in_flight: subbit_tx::lifecycle::MAX_IN_FLIGHT,
            app_store: None,
            app_floe_url: "https://floe.kompact.io".to_string(),

            reject_backoff_secs: 5,
            failure_cap: 60,

            // Three minutes, like every wait on the chain (`Policy::DEFAULT`): clear of a
            // quiet-but-healthy agent's own pace/backoff, well under chain_step_timeout.
            agent_stall_timeout_secs: 180,
            // 40 minutes. A guess, not derived: a bounded run takes about `max_rounds` rounds
            // plus the close period and the `Elapse` margin before everything can end, and each
            // chain step is bounded by `Policy::DEFAULT`. Re-measure against a real run.
            max_loop_time_secs: 2400,
            // A backstop, not a patience. The `Mule` gives every tx up after
            // `Policy::DEFAULT`'s three minutes and `submit` rebuilds at most a bounded number
            // of times, so a flush still going after this means something hung.
            chain_step_timeout_secs: 400,
            l2_flat_rounds: 10,

            // Confirmed live: with no bound here at all, one hung call stalled a run for
            // ~20min with zero output.
            discovery_call_timeout_secs: 60,
            // Three minutes, like every other wait on the chain (`Policy::DEFAULT`): reads
            // should not outlast a tx.
            discovery_give_up_after_secs: 180,
        }
    }
}

impl Config {
    pub fn load(sources: &subbit_config::Sources<'_>) -> anyhow::Result<Self> {
        sources.load().context("loading canary config")
    }

    pub fn l2_seed(&self) -> anyhow::Result<[u8; 32]> {
        decode_32(&self.l2_seed_hex, "l2_seed_hex")
    }

    pub fn wallet_skey(&self) -> anyhow::Result<[u8; 32]> {
        decode_32(&self.wallet_skey, "wallet_skey")
    }
}

impl Scenario {
    pub fn chain_settings(&self) -> crate::chain::Settings {
        crate::chain::Settings {
            discovery_call_timeout: std::time::Duration::from_secs(
                self.discovery_call_timeout_secs,
            ),
            discovery_give_up_after: std::time::Duration::from_secs(
                self.discovery_give_up_after_secs,
            ),
            max_in_flight: self.max_in_flight,
        }
    }

    pub fn limits(&self) -> crate::orchestrator::Limits {
        crate::orchestrator::Limits {
            max_rounds: self.max_rounds,
            drain_grace_rounds: self.drain_grace_rounds,
            round: std::time::Duration::from_secs(self.round_secs),
            elapse_margin: subbit_core::Duration::from_secs(self.elapse_margin_secs),
            agent_stall_timeout: std::time::Duration::from_secs(self.agent_stall_timeout_secs),
            max_loop_time: std::time::Duration::from_secs(self.max_loop_time_secs),
            chain_step_timeout: std::time::Duration::from_secs(self.chain_step_timeout_secs),
            l2_flat_rounds: self.l2_flat_rounds,
        }
    }

    /// The run-wide agent knobs every consumer's `AgentConfig` carries.
    pub fn agent_tuning(&self) -> crate::consumer::AgentTuning {
        crate::consumer::AgentTuning {
            reject_backoff: std::time::Duration::from_secs(self.reject_backoff_secs),
            failure_cap: self.failure_cap,
        }
    }
}

fn decode_32(value: &str, name: &str) -> anyhow::Result<[u8; 32]> {
    hex::decode(value.trim())
        .with_context(|| format!("{name} is not valid hex"))?
        .try_into()
        .map_err(|_| anyhow::anyhow!("{name} must decode to 32 bytes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_scenario_round_trips() {
        let text = toml::to_string_pretty(&Scenario::default()).unwrap();
        toml::from_str::<Scenario>(&text).unwrap();
    }
}
