use minicbor::{Decode, Encode};
use serde::{Deserialize, Serialize};
use subbit_l2_dto::{Asset, Catalog, Cost, Network, ResourceInfo, Terms};

use crate::{crypto::mac, db, limiter};

#[derive(Debug, Clone, Serialize, Deserialize, Encode, Decode)]
pub struct Config {
    #[n(0)]
    pub mac_key: mac::Key,

    /// Not yet consumed -- see the comment in `Ctx::from_config`.
    #[n(1)]
    #[serde(default)]
    pub limiter: limiter::Config,

    #[n(2)]
    pub db: db::Config,

    /// Which dialects' routes to mount.
    #[n(3)]
    #[serde(default)]
    pub dialects: Dialects,

    /// Served at `.well-known/subbit`; x402 embeds it in every 402.
    #[n(4)]
    pub terms: Terms,

    /// Scheme and host, no trailing slash. Absent, x402's `resource` falls
    /// back to the bare local path.
    #[n(5)]
    pub public_base_url: Option<String>,

    /// Blocks below the index tip before a lineage item can back a channel
    /// (`index_output::choose_backings`); guards against rollback.
    #[n(6)]
    #[serde(default = "Config::default_finality_depth")]
    pub finality_depth: u64,

    /// Private `/metrics` listener; never expose publicly. Absent, no
    /// channel scan runs.
    #[n(7)]
    #[serde(default)]
    pub metrics: Option<MetricsConfig>,

    #[n(8)]
    #[serde(default)]
    pub health: HealthConfig,

    /// Absent: no channel ever gets a backing. Present: spends are refused
    /// and readiness fails until the first pull, and whenever the last pull
    /// is older than `health.max_index_staleness` (or the index retains less
    /// history than `finality_depth`).
    #[n(9)]
    #[serde(default)]
    pub index: Option<IndexSource>,

    #[n(10)]
    #[serde(default = "Config::default_listen")]
    pub listen: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Encode, Decode)]
pub struct IndexSource {
    #[n(0)]
    pub url: String,
    /// Keep well below `health.max_index_staleness`.
    #[n(1)]
    #[serde(default = "IndexSource::default_poll_interval")]
    pub poll_interval: std::time::Duration,
    /// Soft page size; the index clamps it.
    #[n(2)]
    #[serde(default)]
    pub max_items: Option<u32>,
}

impl IndexSource {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            poll_interval: Self::default_poll_interval(),
            max_items: None,
        }
    }

    fn default_poll_interval() -> std::time::Duration {
        std::time::Duration::from_secs(5)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Encode, Decode)]
pub struct MetricsConfig {
    #[n(0)]
    pub listen: String,
    /// Minimum time between full channel scans; scrapes in between reuse
    /// the last result.
    #[n(1)]
    #[serde(default = "MetricsConfig::default_channel_scan_interval")]
    pub channel_scan_interval: std::time::Duration,
}

impl MetricsConfig {
    fn default_channel_scan_interval() -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Encode, Decode)]
pub struct HealthConfig {
    /// `/health/ready` fails once the last lineage report is older.
    #[n(0)]
    pub max_index_staleness: std::time::Duration,
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            max_index_staleness: std::time::Duration::from_secs(300),
        }
    }
}

/// With both off the server still runs, serving only admin routes.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Encode, Decode, PartialEq, Eq)]
pub struct Dialects {
    #[n(0)]
    pub vanilla: bool,
    #[n(1)]
    pub x402: bool,
}

impl Default for Dialects {
    fn default() -> Self {
        Self {
            vanilla: true,
            x402: true,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mac_key: Default::default(),
            limiter: Default::default(),
            db: Default::default(),
            dialects: Default::default(),
            terms: Terms {
                network: Network::Preprod,
                script: subbit_core::Hash28::from([0u8; 28]),
                asset: Asset::Lovelace,
                provider: subbit_core::Hash28::from([0u8; 28]),
                close_period: subbit_core::Duration::from_secs(900),
                confirmation_depth: 3,
                min_iou_amount: 0,
                // A starter: `Catalog` has no fallback.
                catalog: Catalog {
                    resources: vec![(
                        "/{*rest}".to_string(),
                        ResourceInfo {
                            cost: Cost::Flat(0),
                            description: "Access to a metered resource".to_string(),
                            mime_type: "application/octet-stream".to_string(),
                            max_timeout_seconds: 60,
                            service_name: None,
                            tags: None,
                            icon_url: None,
                        },
                    )],
                },
                reference_script: None,
            },
            public_base_url: None,
            finality_depth: Self::default_finality_depth(),
            metrics: None,
            health: HealthConfig::default(),
            index: None,
            listen: Self::default_listen(),
        }
    }
}

impl Config {
    /// Keys the deployer sets, as env; never written to a config file (docs/design/deploy.md).
    pub const WIRING: &[&str] = &["listen", "metrics", "index", "db.db_path"];

    /// What the provider joins across services; the rest defaults, wiring at placeholders.
    pub fn new(
        network: Network,
        script: subbit_core::Hash28,
        provider: subbit_core::Hash28,
        mac_key: mac::Key,
    ) -> Self {
        let default = Self::default();
        Self {
            mac_key,
            terms: Terms {
                network,
                script,
                provider,
                ..default.terms
            },
            ..default
        }
    }

    fn default_listen() -> String {
        "127.0.0.1:7822".to_string()
    }

    fn default_finality_depth() -> u64 {
        10
    }
}
