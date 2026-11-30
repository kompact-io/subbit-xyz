//! Canary's own config, loaded through `subbit-config`.

use std::path::Path;

use anyhow::Context;
use cardano_sdk::{Address, address::kind};
use serde::{Deserialize, Serialize};
use subbit_core::Duration;

use std::collections::BTreeMap;

use crate::consumer::Persona;
use crate::identity::Identity;
use crate::provider;

/// Field names intentionally mirror the existing unprefixed env vars
/// (`L2_SEED_HEX`, `WALLET_SKEY`) so the default empty env prefix keeps
/// reading them directly.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Hex-encoded 32-byte root seed.
    pub l2_seed_hex: String,
    /// Hex-encoded 32-byte signing key of an already-funded preprod wallet.
    pub wallet_skey: String,
    /// Floe gRPC endpoint.
    pub floe_endpoint: String,
    /// Base unit cost for the demo catalog.
    pub unit_cost: u64,
    /// Block depth the spawned server requires before treating a lineage item as backing.
    /// Also the depth at which the canary's own L1 txs count as final.
    pub finality_depth: u64,
    /// Most of our txs in the mempool at once, for the canary's own L1 steps and for the
    /// spawned `subbit-claim` alike (`subbit_tx::lifecycle::Config::max_in_flight`).
    pub max_in_flight: usize,
    /// Provider close period.
    pub close_period_secs: u64,
    /// What kinds of consumer exist: each a distribution over deposit, dialect, adds and
    /// L2 behaviour. Which one a consumer is comes from `[spawn].mix`.
    pub personas: BTreeMap<String, Persona>,
    /// Who turns up, and how fast.
    pub spawn: crate::spawn::Config,
    /// Append one telemetry line per tick to this file (JSONL): gate's `/metrics` under
    /// `metrics`, as always, plus index, claim, process samples, landed txs and the derived
    /// numbers (see `telemetry`). Unset: the numbers are still kept for the dashboard.
    pub metrics_log: Option<String>,
    /// Seconds between telemetry ticks (scrapes, process samples, derived snapshots).
    pub metrics_interval_secs: u64,
    /// Serve the live dashboard here (e.g. `"127.0.0.1:9900"`). Unset: no dashboard.
    pub dashboard_listen: Option<String>,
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
    /// Seconds to wait past the earliest legal `Elapse` before the consumer asks for it.
    pub elapse_margin_secs: u64,
    /// Fail the run if any consumer ever stages `Elapse`.
    pub require_claim_win: bool,
    /// Upper bound on consumer *index* to scan for `--status`/`--tidy`.
    pub scan_consumers: usize,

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
    /// Whole-run bound on the lifecycle loop, against a stuck chain.
    pub max_loop_time_secs: u64,
    /// Backstop on one chain step (a batched `Open`, one round's `flush`). Waiting on a tx is
    /// the `Mule`'s, bounded by `Policy::DEFAULT`; this only catches a hang past that.
    pub chain_step_timeout_secs: u64,
    /// Rounds the cumulative accepted-spend count may stay flat while a consumer is spending
    /// before canary prints `L2 FLAT` and fails the run. 0 turns the guard off.
    pub l2_flat_rounds: u64,

    // --- chain / wallets ---
    /// Lovelace fronted to the spawned `subbit-claim`'s own fee/collateral wallet. Its
    /// claims are paid to the canary wallet, never back into this one, so this is the
    /// run's whole claim fee bill plus the collateral; the leftover is swept back by `tidy`.
    pub claim_fee_lovelace: u64,
    /// The spawned `subbit-claim`'s `min_total`: a `Sub` batch is only proposed when the
    /// channels in it owe at least this much in all. `Settle` ignores it.
    pub claim_min_total_lovelace: u64,
    /// The spawned `subbit-claim`'s `min_single`: a channel joins a `Sub` batch only when
    /// it owes at least this much. `Settle` ignores it.
    pub claim_min_single_lovelace: u64,
    /// Per-attempt bound on one discovery call; see `chain::retry_transient!`.
    pub discovery_call_timeout_secs: u64,
    /// Total elapsed retry budget for a discovery call before aborting the run.
    pub discovery_give_up_after_secs: u64,
    /// Utxos swept per tx when reclaiming the claim wallet (`tidy`).
    pub reclaim_max_inputs_per_tx: usize,
    /// Lovelace left behind per reclaim sweep. Must stay above
    /// `subbit_tx::queue::BuildConfig::min_collateral_value` (4 ADA) -- the sweep runs
    /// mid-run, not just at teardown, and a margin at/below that floor permanently
    /// strands `subbit-claim`'s own collateral (confirmed live with the old 1 ADA default).
    pub reclaim_margin_lovelace: u64,

    // --- watching a run from subbit-app ---
    /// Mirror the canary's console store (keyring of every consumer + the provider, index
    /// URL) to this file as the run goes. Point it at `packages/app/dev-store.json` and use
    /// the app's "Load test store". Holds signing keys in the clear: dev only.
    pub app_store: Option<String>,
    /// HTTP Floe URL written into that store (the canary itself uses gRPC).
    pub app_floe_url: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            l2_seed_hex: "00".repeat(32),
            wallet_skey: "00".repeat(32),
            floe_endpoint: "https://grpc.floe.kompact.io".to_string(),
            unit_cost: 100,
            finality_depth: 1,
            max_in_flight: subbit_tx::lifecycle::MAX_IN_FLIGHT,
            close_period_secs: 60,
            personas: BTreeMap::new(),
            spawn: crate::spawn::Config::default(),
            metrics_log: None,
            metrics_interval_secs: 15,
            dashboard_listen: None,
            max_rounds: 60,
            drain_grace_rounds: 60,
            round_secs: 5,
            elapse_margin_secs: 120,
            require_claim_win: false,
            scan_consumers: 256,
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

            claim_fee_lovelace: 50_000_000,
            // 10 ADA per batch, 0.7 ADA per channel: enough per tx to be worth its fee.
            claim_min_total_lovelace: 10_000_000,
            claim_min_single_lovelace: 700_000,
            // Confirmed live: with no bound here at all, one hung call stalled a run for
            // ~20min with zero output.
            discovery_call_timeout_secs: 60,
            // Three minutes, like every other wait on the chain (`Policy::DEFAULT`): reads
            // should not outlast a tx.
            discovery_give_up_after_secs: 180,
            // Generous headroom under `default_max_tx_size` for plain (datum-free) inputs --
            // each costs ~40B, so even 150 (~6KB) leaves room for the one output, witness, fee.
            reclaim_max_inputs_per_tx: 150,
            // 1 ADA above BuildConfig::min_collateral_value's 4 ADA default.
            reclaim_margin_lovelace: 5_000_000,
        }
    }
}

impl Config {
    pub fn load(sources: &subbit_config::Sources<'_>) -> anyhow::Result<Self> {
        sources.load().context("loading canary config")
    }

    pub fn write_default(path: &Path) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let text = toml::to_string_pretty(&Self::default())?;
        std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
    }

    pub fn l2_seed(&self) -> anyhow::Result<[u8; 32]> {
        decode_32(&self.l2_seed_hex, "L2_SEED_HEX")
    }

    pub fn wallet_skey(&self) -> anyhow::Result<[u8; 32]> {
        decode_32(&self.wallet_skey, "WALLET_SKEY")
    }

    pub fn chain_settings(&self) -> crate::chain::Settings {
        crate::chain::Settings {
            discovery_call_timeout: std::time::Duration::from_secs(
                self.discovery_call_timeout_secs,
            ),
            discovery_give_up_after: std::time::Duration::from_secs(
                self.discovery_give_up_after_secs,
            ),
            reclaim_max_inputs_per_tx: self.reclaim_max_inputs_per_tx,
            reclaim_margin_lovelace: self.reclaim_margin_lovelace,
            finality_depth: self.finality_depth,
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

    /// Builds the provider's own config from this run's settings and identities. The main
    /// wallet hosts the reference script and receives what `subbit-claim` claims.
    pub fn provider_config(
        &self,
        provider_identity: Identity,
        claim_wallet: Identity,
        main_wallet: Address<kind::Shelley>,
    ) -> provider::Config {
        provider::Config {
            provider_identity,
            claim_wallet,
            ref_script_host: main_wallet.clone(),
            claim_change_address: main_wallet,
            unit_cost: self.unit_cost,
            close_period: Duration::from_secs(self.close_period_secs),
            finality_depth: self.finality_depth,
            floe_endpoint: self.floe_endpoint.clone(),
            max_in_flight: self.max_in_flight,
            claim_min_total: self.claim_min_total_lovelace,
            claim_min_single: self.claim_min_single_lovelace,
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

    /// The shipped staggered config parses under the current schema.
    #[test]
    fn the_staggered_config_parses() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../_configs/canary-staggered.toml"
        ))
        .unwrap();
        let config: Config = toml::from_str(&text).unwrap();
        assert_eq!(config.spawn.target_live, 400);
        assert!(config.personas.contains_key("alice"));
        for (name, p) in &config.personas {
            p.validate(name).unwrap();
        }
    }

    /// The pipelined firehose config parses, and its personas pipeline as intended.
    #[test]
    fn the_pipelined_firehose_config_parses() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../_configs/canary-firehose-pipelined.toml"
        ))
        .unwrap();
        let config: Config = toml::from_str(&text).unwrap();
        for (name, p) in &config.personas {
            p.validate(name).unwrap();
        }
        let window = |n: &str| config.personas[n].pipeline;
        assert_eq!(window("pipelined_x402").1, 8);
        assert_eq!(window("baseline_vanilla").1, 1);
    }

    #[test]
    fn the_default_config_round_trips() {
        let text = toml::to_string_pretty(&Config::default()).unwrap();
        toml::from_str::<Config>(&text).unwrap();
    }
}
