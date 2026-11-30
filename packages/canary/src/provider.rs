//! `Provider`: the three sibling processes a provider actually is -- `gate`, `index`,
//! `claim` -- orchestrated together as one unit with one combined lifetime.

mod claim;
mod gate;
mod index;

use anyhow::Context;
use cardano_sdk::{Address, address::kind};
use subbit_core::Duration;

use crate::identity::Identity;

/// Everything needed to build the provider's three child-process configs.
pub struct Config {
    pub(crate) provider_identity: Identity,
    pub(crate) claim_wallet: Identity,
    pub(crate) ref_script_host: Address<kind::Shelley>,
    /// Where `subbit-claim` sends its change, Sub/Settle proceeds included. Its own wallet
    /// keeps only the fuel utxos it pays itself (nothing to sweep back mid-run).
    pub(crate) claim_change_address: Address<kind::Shelley>,
    pub(crate) unit_cost: u64,
    pub(crate) close_period: Duration,
    pub(crate) finality_depth: u64,
    pub(crate) floe_endpoint: String,
    /// `subbit-claim`'s `max_in_flight`.
    pub(crate) max_in_flight: usize,
    /// `subbit-claim`'s `min_total`: the least a `Sub` batch must claim.
    pub(crate) claim_min_total: u64,
    /// `subbit-claim`'s `min_single`: the least one channel must owe to join a batch.
    pub(crate) claim_min_single: u64,
}

impl Config {
    /// The `subbit-gate` config for this run's demo `Terms`.
    pub fn gate(&self) -> subbit_gate::Config {
        let mut config = subbit_gate::Config::default();
        config.terms.provider = self.provider_identity.hash28;
        config.terms.asset = subbit_l2_dto::Asset::Lovelace;
        config.terms.close_period = self.close_period;
        config.terms.script =
            subbit_core::Hash28::from(<[u8; 28]>::from(subbit_tx::VALIDATOR.hash));
        config.terms.catalog = crate::catalog::dto(self.unit_cost);
        config.finality_depth = self.finality_depth;
        // Latency investigation (results-ii.md): the defaults' cumulative
        // thresholds are tiny relative to ADA amounts, so they --
        // not the 1s/30s timers -- are what's actually triggering
        // flush/checkpoint under canary's load. Bumped to ADA
        // scale to let the timers dominate instead and see if that
        // changes the measured L2 latency.
        config.db.buffer.max_pending = 10_000_000; // 10 ADA
        config.db.buffer.max_buffer_interval = std::time::Duration::from_secs(1);
        config.db.exposure.single_write_threshold = 1_000_000; // 1 ADA
        config.db.exposure.max_cumulative_exposure = 10_000_000; // 10 ADA
        config.db.exposure.max_checkpoint_interval = std::time::Duration::from_secs(1);
        config
    }

    /// The `lineage-index` config. `listen` is a placeholder: the spawn picks a free port.
    pub fn index(&self) -> anyhow::Result<subbit_index::Config> {
        Ok(subbit_index::Config {
            cardano: subbit_index::Cardano {
                endpoint: self.floe_endpoint.clone(),
                validator_hash: subbit_core::Hash28::from(<[u8; 28]>::from(
                    subbit_tx::VALIDATOR.hash,
                )),
                min_ada_buffer: subbit_tx::MIN_ADA_BUFFER,
                ..Default::default()
            },
            listen: "127.0.0.1:0".to_string(),
            // Short poll so the scenario doesn't sit idle waiting on it.
            poll_interval_secs: 5,
            telemetry: None,
            ..Default::default()
        })
    }

    /// The `subbit-claim` config for a running gate at `base_url`.
    pub fn claim(&self, base_url: &str) -> anyhow::Result<subbit_claim::config::Config> {
        let mut keys = std::collections::BTreeMap::new();
        keys.insert(
            "provider".to_string(),
            subbit_claim::keyring::KeyHex::from(self.provider_identity.seed()),
        );
        Ok(subbit_claim::config::Config {
            floe: subbit_claim::floe::Config {
                endpoint: self.floe_endpoint.clone(),
            },
            network: cardano_sdk::Network::Preprod,
            wallet_key: subbit_claim::keyring::KeyHex::from(self.claim_wallet.seed()),
            ref_script_host: Some(self.ref_script_host.clone()),
            change_address: Some(self.claim_change_address.clone()),
            keyring: subbit_claim::keyring::Config { keys },
            server_endpoint: format!("{base_url}/v1/a/channels").parse()?,
            // Short poll + generous waits -- the scenario, not a
            // deployment economizing on request volume.
            poll_interval_secs: 5,
            min_total: self.claim_min_total,
            min_single: self.claim_min_single,
            panic_settle_ms: 3_600_000,
            build_config: subbit_claim::config::build_config(),
            wait_interval_secs: 10,
            max_in_flight: self.max_in_flight,
            telemetry: None,
        })
    }
}

pub struct Provider {
    gate: gate::Process,
    index: index::Process,
    claim: claim::Process,
}

/// A spawned child's pid. A child just spawned has one until it is reaped, which only
/// `wait` does.
fn pid(child: &tokio::process::Child) -> anyhow::Result<u32> {
    child.id().context("spawned child has no pid")
}

impl Provider {
    /// Spawns `lineage-index` first, then `subbit-gate` pulling from it, then
    /// `subbit-claim` against the gate.
    /// `config.claim_wallet` must already be funded on-chain.
    pub async fn spawn(config: Config) -> anyhow::Result<Self> {
        println!("canary: spawning the lineage-index binary");
        let index = index::Process::spawn(config.index()?)
            .await
            .context("spawning lineage-index")?;

        println!("canary: spawning the subbit-gate binary");
        let mut gate_config = config.gate();
        gate_config.index = Some(subbit_gate::config::IndexSource::new(index.base_url()));
        let gate = gate::Process::spawn(gate_config)
            .await
            .context("spawning subbit-gate")?;
        let base_url = gate.base_url();

        println!("canary: spawning the subbit-claim binary");
        let claim = claim::Process::spawn(config.claim(&base_url)?)
            .await
            .context("spawning subbit-claim")?;

        Ok(Self { gate, index, claim })
    }

    pub fn base_url(&self) -> String {
        self.gate.base_url()
    }

    /// Base URL of the index's `POST /query/search-channels`: the gate pulls from it, and
    /// the consumers' console `Ctx` reads lineage from it.
    pub fn index_url(&self) -> String {
        self.index.base_url()
    }

    /// `subbit-gate`'s own private `/metrics` endpoint (Prometheus-style request
    /// outcome/reason counters -- `packages/gate/src/metrics.rs`), not the
    /// request-serving `base_url`.
    pub fn metrics_url(&self) -> String {
        self.gate.metrics_url()
    }

    /// Where the telemetry loop scrapes and samples each of the three processes.
    pub fn telemetry_targets(&self) -> crate::telemetry::Targets {
        crate::telemetry::Targets {
            gate_metrics: self.gate.metrics_url(),
            index_metrics: self.index.metrics_url(),
            claim_base: self.claim.telemetry_url(),
            pids: vec![
                ("gate", self.gate.pid()),
                ("index", self.index.pid()),
                ("claim", self.claim.pid()),
            ],
        }
    }
}
