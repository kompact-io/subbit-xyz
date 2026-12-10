use serde::{Deserialize, Serialize};
use subbit_core::Hash28;
use subbit_floe::ChannelSpec;

/// All three are compiled in with the `server` feature.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FloeScheme {
    #[default]
    Grpc,
    HttpJson,
    HttpCbor,
}

#[derive(Debug, thiserror::Error)]
pub enum CardanoError {
    #[error("cardano.validator_hash is unset (all zero)")]
    ValidatorHashUnset,
    #[cfg(feature = "server")]
    #[error("connecting to floe ({scheme:?} {endpoint}): {source}")]
    Connect {
        scheme: FloeScheme,
        endpoint: String,
        source: Box<floe_client::Error>,
    },
}

/// `validator_hash` and `min_ada_buffer` are required: this crate has no
/// opinion on which validator it indexes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cardano {
    /// `grpc`: host:port or URL (`http://127.0.0.1:50051`); `http-*`: host:port
    /// of Floe's http listener.
    pub endpoint: String,
    #[serde(default)]
    pub scheme: FloeScheme,
    pub validator_hash: Hash28,
    pub min_ada_buffer: u64,
}

impl Cardano {
    pub fn spec(&self) -> ChannelSpec {
        ChannelSpec {
            validator_hash: <[u8; 28]>::from(self.validator_hash),
            min_ada_buffer: self.min_ada_buffer,
        }
    }

    /// A config left at the demo placeholder fails at startup instead of
    /// silently finding nothing.
    pub fn check(&self) -> Result<(), CardanoError> {
        if self.validator_hash == Hash28::from([0; 28]) {
            return Err(CardanoError::ValidatorHashUnset);
        }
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
    pub listen: String,
    #[serde(default = "default_poll_interval_secs")]
    pub poll_interval_secs: u64,
    /// Blocks behind the tip that lines are trimmed to and clients can resume
    /// from (storage follows `floe_k`). Must be >= every consumer's
    /// `finality_depth` (the gate refuses to start otherwise). Default 2160,
    /// Cardano's `k`: nothing deeper can roll back.
    #[serde(default = "default_retained_depth")]
    pub retained_depth: u64,
    /// Blocks behind the tip each delta fetch restarts from, so a rollback no
    /// deeper is absorbed without a full rebuild. Default 10: well beyond the
    /// 1-3 block rollbacks seen in practice, and cheap.
    #[serde(default = "default_reorg_margin")]
    pub reorg_margin: u64,
    /// Soft: pages end on a block boundary.
    #[serde(default = "default_max_page_size")]
    pub max_page_size: u32,
    /// Floe's prune depth (its `--k`, blocks); the index drops what Floe has
    /// pruned. Must be >= Floe's actual `k` (else creation points Floe still
    /// serves are forgotten and relearnt every tick); more only prunes less.
    #[serde(default = "default_floe_k")]
    pub floe_k: u64,
    /// A prune is O(state), and Floe's window moves one block per ~20s.
    #[serde(default = "default_prune_interval_secs")]
    pub prune_interval_secs: u64,
    /// `/health/*` and `/metrics`; separate from `listen` as it is internal.
    #[serde(default)]
    pub telemetry: Option<TelemetryConfig>,
}

fn default_poll_interval_secs() -> u64 {
    30
}

fn default_retained_depth() -> u64 {
    2160
}

fn default_reorg_margin() -> u64 {
    10
}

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
    pub listen: String,
}

impl Config {
    /// Keys the deployer sets, as env; never written to a config file (docs/design/deploy.md).
    pub const WIRING: &[&str] = &["listen", "telemetry"];

    /// What the provider joins across services; the rest defaults, wiring at placeholders.
    pub fn new(floe_endpoint: String, validator_hash: Hash28, min_ada_buffer: u64) -> Self {
        Self {
            cardano: Cardano {
                endpoint: floe_endpoint,
                // The endpoint is shared with claim, which speaks only gRPC.
                scheme: FloeScheme::Grpc,
                validator_hash,
                min_ada_buffer,
            },
            ..Default::default()
        }
    }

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
            poll_interval_secs: default_poll_interval_secs(),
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
    /// gRPC retries until the endpoint listens (up to 30s); http does no I/O.
    pub async fn connect(&self) -> Result<floe_client::AnyClient, CardanoError> {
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
            .map_err(|source| CardanoError::Connect {
                scheme: self.scheme,
                endpoint: self.endpoint.clone(),
                source: Box::new(source),
            })
    }
}
