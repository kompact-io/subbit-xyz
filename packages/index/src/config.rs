use serde::{Deserialize, Serialize};
use subbit_core::Hash28;
use subbit_floe::ChannelSpec;

/// The wire scheme to speak to Floe. Chosen by config; all three are
/// compiled in with the `server` feature.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FloeScheme {
    #[default]
    Grpc,
    HttpJson,
    HttpCbor,
}

/// Where the chain is and what a subbit channel is on it. Both
/// `validator_hash` and `min_ada_buffer` are required: this crate has no
/// opinion on which validator it indexes, so nothing here can default them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cardano {
    /// Floe's address: for `grpc`, a host:port or URL such as
    /// `http://127.0.0.1:50051`; for `http-json` / `http-cbor`, the
    /// host:port of Floe's http listener.
    pub endpoint: String,
    /// Which wire scheme to dial `endpoint` with.
    #[serde(default)]
    pub scheme: FloeScheme,
    /// Payment-credential hash of the subbit validator.
    pub validator_hash: Hash28,
    /// Lovelace held back from a lovelace channel's amount.
    pub min_ada_buffer: u64,
}

impl Cardano {
    pub fn spec(&self) -> ChannelSpec {
        ChannelSpec {
            validator_hash: <[u8; 28]>::from(self.validator_hash),
            min_ada_buffer: self.min_ada_buffer,
        }
    }

    /// Rejects an unset (all-zero) validator hash, so a config left at the
    /// demo placeholder fails at startup instead of silently finding nothing.
    pub fn check(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.validator_hash != Hash28::from([0; 28]),
            "cardano.validator_hash is unset (all zero)"
        );
        Ok(())
    }
}

impl Default for Cardano {
    /// Demo-config placeholder only; `check` refuses it.
    fn default() -> Self {
        Self {
            endpoint: "http://127.0.0.1:50051".to_string(),
            scheme: FloeScheme::Grpc,
            validator_hash: Hash28::from([0; 28]),
            min_ada_buffer: 2_000_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub cardano: Cardano,
    /// Address `POST /query/search-channels` is served on, e.g.
    /// `127.0.0.1:7823`. Consumers (the gate, the console) pull from it.
    pub listen: String,
    pub poll_interval_secs: u64,
    /// Blocks behind the ledger tip the index serves (lines are trimmed to
    /// it, `trim_line`; storage follows `floe_k` instead) and can resume
    /// clients from. Must be at least every consumer's `finality_depth`
    /// (the gate's default is 10, and it refuses to start with a larger
    /// one). Default 2160, Cardano's security parameter `k`: nothing
    /// deeper can be rolled back, so no consumer needs more.
    #[serde(default = "default_retained_depth")]
    pub retained_depth: u64,
    /// Blocks behind the ledger tip at which each delta fetch restarts.
    /// Every tick re-reads the last `reorg_margin` blocks, so a rollback
    /// no deeper than this is absorbed without a full rebuild; a deeper
    /// one makes Floe answer 409 and the index rebuilds from scratch
    /// (correct, just slower). Default 10: well beyond the 1-3 block
    /// rollbacks seen in practice, and cheap, as a delta is the unspent
    /// set plus a few blocks of spends. Floe's own retention bounds it
    /// above.
    #[serde(default = "default_reorg_margin")]
    pub reorg_margin: u64,
    /// Upper clamp on channels per response page (soft: pages end on a
    /// block boundary).
    #[serde(default = "default_max_page_size")]
    pub max_page_size: u32,
    /// Floe's prune depth (its `--k`, in blocks): the index drops what
    /// Floe has pruned (`IndexState::prune`), at Floe's cutoff `tip -
    /// floe_k`, so it never holds more than a fresh rebuild would.
    /// A stand-in until Floe reports its cutoff itself. Must not be less
    /// than Floe's actual `k` (the index would forget creation points Floe
    /// still serves, and relearn them every tick); more only prunes less.
    /// Default 32_400, Floe's default.
    #[serde(default = "default_floe_k")]
    pub floe_k: u64,
    /// Seconds between storage prunes (the first follows the first
    /// successful tick). Default 600: a prune is O(state), and Floe's
    /// window moves one block per ~20s.
    #[serde(default = "default_prune_interval_secs")]
    pub prune_interval_secs: u64,
    /// `/health/*` and `/metrics` listener. Absent, none is opened.
    /// Kept separate from `listen`: it is internal.
    #[serde(default)]
    pub telemetry: Option<TelemetryConfig>,
}

fn default_retained_depth() -> u64 {
    2160
}

fn default_reorg_margin() -> u64 {
    10
}

/// Floe's default `--k`.
pub const DEFAULT_FLOE_K: u64 = 32_400;

fn default_floe_k() -> u64 {
    DEFAULT_FLOE_K
}

fn default_prune_interval_secs() -> u64 {
    600
}

fn default_max_page_size() -> u32 {
    1000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryConfig {
    /// e.g. `127.0.0.1:9823`
    pub listen: String,
}

impl Config {
    pub fn state_config(&self) -> crate::state::StateConfig {
        crate::state::StateConfig {
            retained_depth: self.retained_depth,
            reorg_margin: self.reorg_margin,
            max_page_size: self.max_page_size,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            cardano: Default::default(),
            listen: "127.0.0.1:7823".to_string(),
            poll_interval_secs: 30,
            retained_depth: default_retained_depth(),
            reorg_margin: default_reorg_margin(),
            max_page_size: default_max_page_size(),
            floe_k: default_floe_k(),
            prune_interval_secs: default_prune_interval_secs(),
            telemetry: None,
        }
    }
}

#[cfg(feature = "server")]
impl Cardano {
    /// Connects to Floe over the configured scheme. gRPC retries until
    /// the endpoint is listening (up to 30s); http does no I/O here.
    pub async fn connect(&self) -> anyhow::Result<floe_client::AnyClient> {
        use floe_client::{Scheme, SchemeArgs};
        let (scheme, args) = match self.scheme {
            FloeScheme::Grpc => (
                Scheme::Grpc,
                SchemeArgs {
                    grpc: Some(self.endpoint.clone()),
                    ..Default::default()
                },
            ),
            FloeScheme::HttpJson => (
                Scheme::HttpJson,
                SchemeArgs {
                    http: Some(self.endpoint.clone()),
                    http_json: true,
                    ..Default::default()
                },
            ),
            FloeScheme::HttpCbor => (
                Scheme::HttpCbor,
                SchemeArgs {
                    http: Some(self.endpoint.clone()),
                    http_cbor: true,
                    ..Default::default()
                },
            ),
        };
        floe_client::connect(scheme, &args, std::time::Duration::from_secs(30))
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "connecting to floe ({:?} {}): {e}",
                    self.scheme,
                    self.endpoint
                )
            })
    }
}
