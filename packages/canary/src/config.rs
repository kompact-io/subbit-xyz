//! Canary's own config, loaded through `subbit-config`.

use std::path::Path;

use anyhow::Context;
use cardano_sdk::{Address, address::kind};
use serde::{Deserialize, Serialize};
use subbit_core::Duration;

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
    pub finality_depth: u64,
    /// Provider close period.
    pub close_period_secs: u64,
    /// One roster line, `<name>[:<modifier>]=<count>` -- e.g. `alice=5`, `richy:x402=3`.
    pub personas: Vec<String>,
    /// Fixed lovelace target each `:burst` persona commits to.
    pub burst_target_lovelace: Option<u64>,
    /// Each consumer opens in a round drawn uniformly from `[0, start_window_rounds)`
    /// (counted from when it is built); 0 opens everyone in the first round.
    pub start_window_rounds: u64,
    /// Keep at least this many consumers not yet concluded by building new ones, each
    /// starting within `start_window_rounds`. 0 never spawns (a bounded run).
    pub spawn_threshold: usize,
    /// Append the spawned gate's `/metrics` to this file, one JSON object per scrape
    /// (JSONL). Unset: gate is not scraped at all, and nothing is printed.
    pub metrics_log: Option<String>,
    /// Seconds between gate scrapes when `metrics_log` is set.
    pub metrics_interval_secs: u64,
    /// Resume an interrupted run from this round instead of round 0.
    pub resume: u64,
    /// Hard cap on active rounds before every consumer's agent is killed. Set this to a
    /// very large value (e.g. `u64::MAX`) for an endurance run that should only ever stop
    /// by being killed, not by a round budget -- see
    /// `docs/design/canary-perpetual-run.md`.
    pub max_rounds: u64,
    /// Upper bound on the slow-poll phase before forcing a round.
    pub round_poll_upper_bound_secs: u64,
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
    /// Bound on one chain step (a batched `Open`, one round's `flush`).
    pub chain_step_timeout_secs: u64,
    /// How often, during a long active run, to sweep the spawned `subbit-claim`'s
    /// leftover balance back to the canary wallet -- without this, an endurance run
    /// (see `docs/design/canary-perpetual-run.md`) would only ever get this at
    /// teardown, leaving the claim wallet to accumulate (or, if `claim_fee_lovelace`
    /// wasn't generous enough, starve) over a run that may never tear down. A flat
    /// interval, not a balance check: `Chain` has no balance-query capability today,
    /// and adding one was explicitly deferred -- so this is a guess, same honesty as
    /// this struct's other unmeasured chain-timing constants. Revisit if a real run
    /// shows the claim wallet starving or oversweeping.
    pub claim_refund_interval_secs: u64,

    // --- chain / wallets ---
    /// Lovelace fronted to the spawned `subbit-claim`'s own fee/collateral wallet.
    pub claim_fee_lovelace: u64,
    /// Per-attempt bound on one discovery call; see `chain::retry_transient!`.
    pub discovery_call_timeout_secs: u64,
    /// Total elapsed retry budget for a discovery call before aborting the run. Must
    /// clear live-observed amaru lag (past 7 minutes) with headroom.
    pub discovery_give_up_after_secs: u64,
    /// Utxos swept per tx when reclaiming the claim wallet (`tidy`).
    pub reclaim_max_inputs_per_tx: usize,
    /// Lovelace left behind per reclaim sweep. Must stay above
    /// `subbit_tx::queue::BuildConfig::min_collateral_value` (4 ADA) -- the sweep runs
    /// mid-run, not just at teardown, and a margin at/below that floor permanently
    /// strands `subbit-claim`'s own collateral (confirmed live with the old 1 ADA default).
    pub reclaim_margin_lovelace: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            l2_seed_hex: "00".repeat(32),
            wallet_skey: "00".repeat(32),
            floe_endpoint: "https://grpc.floe.kompact.io".to_string(),
            unit_cost: 100,
            finality_depth: 1,
            close_period_secs: 60,
            personas: Vec::new(),
            burst_target_lovelace: None,
            start_window_rounds: 0,
            spawn_threshold: 0,
            metrics_log: None,
            metrics_interval_secs: 15,
            resume: 0,
            max_rounds: 60,
            round_poll_upper_bound_secs: 5,
            elapse_margin_secs: 120,
            require_claim_win: false,
            scan_consumers: 256,

            reject_backoff_secs: 5,
            failure_cap: 60,

            // 3 minutes -- same magnitude as `subbit_console::tx::submit`'s own
            // `DEFAULT_TX_TIMEOUT` (180s), the closest analogue for "how long before one
            // 3 minutes -- same magnitude as submit's own DEFAULT_TX_TIMEOUT. Clear of a
            // quiet-but-healthy agent's own pace/backoff, well under chain_step_timeout.
            agent_stall_timeout_secs: 180,
            // Must stay well above `subbit_console::tx::submit`'s own validity-window span
            // (now fixed there, not tunable from here) plus close_period (~240s before
            // Elapse is even reachable), plus landing time under load (observed 790-845s for
            // a 40-consumer batch). Left at 2400s rather than re-derived from either figure,
            // which predate this and haven't been re-measured against it.
            max_loop_time_secs: 2400,
            // Without this, a genuinely hung chain step blocks the loop silently until
            // `max_loop_time` trips. This is a *round*-level bound, deliberately separate from
            // (and much larger than) the *per-tx* timeout inside `subbit_console::tx::submit`
            // (`DEFAULT_TX_TIMEOUT`, 180s): a round can wait on several sub-txs sequentially
            // under heavy batching, and that aggregate concurrency/block-level cost is this
            // field's concern, not the per-tx one's. Must stay well above genuine round
            // landing latency, though: confirmed live at 120s as a false positive (a
            // severity-40 `Open` timed out here yet all 40 channels landed anyway), and at
            // 790-845s for a 40-consumer batch's worth of sequential sub-tx landings. Set well
            // above that observed figure rather than just above it -- amaru's own
            // confirmation-view lag isn't itself bounded. (Historically this field's value was
            // picked to merely exceed `submit`'s own since-removed ~18-minute per-tx budget,
            // which was never a principled reason for *this* number -- the two concerns are
            // independent and should be re-measured independently, not kept in lockstep.)
            // NB: submit's own VALIDATION_LAG_GIVE_UP_AFTER (10min) alone eats 2/3 of this
            // on one lag episode -- tight if a round ever needs two back-to-back.
            chain_step_timeout_secs: 900,
            // 30 minutes. A guess (see this field's own doc) -- sized to be comfortably
            // more frequent than `claim_fee_lovelace` realistically drains at modest L2
            // usage, not derived from a measured drain rate.
            claim_refund_interval_secs: 1800,

            claim_fee_lovelace: 5_000_000,
            // Confirmed live: with no bound here at all, one hung call stalled a run for
            // ~20min with zero output.
            discovery_call_timeout_secs: 60,
            // 10 minutes -- clears submit's own live-observed "past 7 minutes" amaru lag
            // with headroom.
            discovery_give_up_after_secs: 600,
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
        }
    }

    pub fn limits(&self) -> crate::orchestrator::Limits {
        crate::orchestrator::Limits {
            max_rounds: self.max_rounds,
            round_poll_upper_bound: std::time::Duration::from_secs(
                self.round_poll_upper_bound_secs,
            ),
            agent_stall_timeout: std::time::Duration::from_secs(self.agent_stall_timeout_secs),
            max_loop_time: std::time::Duration::from_secs(self.max_loop_time_secs),
            chain_step_timeout: std::time::Duration::from_secs(self.chain_step_timeout_secs),
            claim_refund_interval: std::time::Duration::from_secs(self.claim_refund_interval_secs),
        }
    }

    /// The run-wide agent knobs every consumer's `AgentConfig` carries.
    pub fn agent_tuning(&self) -> crate::consumer::AgentTuning {
        crate::consumer::AgentTuning {
            reject_backoff: std::time::Duration::from_secs(self.reject_backoff_secs),
            failure_cap: self.failure_cap,
        }
    }

    /// Builds the provider's own config from this run's settings and identities.
    pub fn provider_config(
        &self,
        provider_identity: Identity,
        claim_wallet: Identity,
        ref_script_host: Address<kind::Shelley>,
    ) -> provider::Config {
        provider::Config {
            provider_identity,
            claim_wallet,
            ref_script_host,
            unit_cost: self.unit_cost,
            close_period: Duration::from_secs(self.close_period_secs),
            finality_depth: self.finality_depth,
            floe_endpoint: self.floe_endpoint.clone(),
        }
    }
}

fn decode_32(value: &str, name: &str) -> anyhow::Result<[u8; 32]> {
    hex::decode(value.trim())
        .with_context(|| format!("{name} is not valid hex"))?
        .try_into()
        .map_err(|_| anyhow::anyhow!("{name} must decode to 32 bytes"))
}
