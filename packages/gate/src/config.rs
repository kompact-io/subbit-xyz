use minicbor::{Decode, Encode};
use serde::{Deserialize, Serialize};
use subbit_l2_dto::{Asset, Catalog, Cost, Network, ResourceInfo, Terms};

use crate::{crypto::mac, db, limiter};

#[derive(Debug, Clone, Serialize, Deserialize, Encode, Decode)]
pub struct Config {
    /// HMAC
    #[n(0)]
    pub mac_key: mac::Key,

    /// Not yet consumed -- see the comment in `Ctx::from_config`.
    #[n(1)]
    pub limiter: limiter::Config,

    #[n(2)]
    pub db: db::Config,

    /// Which dialects' routes to mount.
    #[n(3)]
    pub dialects: Dialects,

    /// What this provider requires before serving a request: which
    /// validator script it accepts, the channel-open terms, and its
    /// `Catalog` (cost, and per-resource info for dialects that need
    /// it, x402's `description`/`mimeType`/`maxTimeoutSeconds`/etc.).
    /// Dialect-agnostic (`subbit_l2_dto::Terms`'s own doc comment):
    /// vanilla serves this from `.well-known/subbit` (`app::router`);
    /// x402 embeds it in every 402.
    #[n(4)]
    pub terms: Terms,

    /// This provider's own public URL (scheme and host, no trailing
    /// slash), if it has one. x402's `resource` field wants a fully
    /// qualified URL; without this, it falls back to the bare local
    /// path instead.
    #[n(5)]
    pub public_base_url: Option<String>,

    /// Block depth a lineage item must clear, relative to the index
    /// service's reported tip, before `index_output::choose_backings`
    /// will treat it as a backing candidate (the README's "Downstream"
    /// section calls this "settled", but that word's already taken by
    /// `Stage::Settled` -- "finality depth" here instead). Guards
    /// against backing a channel off a just-added, still-rollback-able
    /// top-up. At providers' discretion.
    #[n(6)]
    pub finality_depth: u64,

    /// Private `/metrics` listener. Absent, nothing is served and no
    /// channel scan ever runs. Bind it to loopback or a cluster-
    /// internal interface; it is not meant to be reachable publicly.
    #[n(7)]
    #[serde(default)]
    pub metrics: Option<MetricsConfig>,

    /// Public `/health/*` thresholds.
    #[n(8)]
    #[serde(default)]
    pub health: HealthConfig,

    /// Where to pull channel lineage from (a `subbit-index` server).
    /// Absent: nothing is pulled and the gate does not wait for an
    /// index (backings then arrive only through the deprecated naive
    /// `/v1/a/backings` route). Present: the gate refuses spends and
    /// reports not-ready until the first successful pull, and again
    /// whenever the last successful pull is older than
    /// `health.max_index_staleness` (or the index retains less history
    /// than `finality_depth`).
    #[n(9)]
    #[serde(default)]
    pub index: Option<IndexSource>,

    /// Public listener address, e.g. `127.0.0.1:7822`.
    #[n(10)]
    #[serde(default = "Config::default_listen")]
    pub listen: String,
}

/// A `subbit-index` server this gate follows.
#[derive(Debug, Clone, Serialize, Deserialize, Encode, Decode)]
pub struct IndexSource {
    /// Base URL, e.g. `http://127.0.0.1:7823` (the index's `listen`).
    #[n(0)]
    pub url: String,
    /// Pause between pulls. Default 5s; keep it well below
    /// `health.max_index_staleness`.
    #[n(1)]
    #[serde(default = "IndexSource::default_poll_interval")]
    pub poll_interval: std::time::Duration,
    /// Soft page size asked of the index (it clamps to its own
    /// maximum). Absent: the index's default.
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
    /// Address for the metrics listener, e.g. `127.0.0.1:9822`.
    #[n(0)]
    pub listen: String,
    /// Minimum time between full channel scans (the one expensive
    /// gauge). A scrape inside the interval reuses the last result.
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
    /// `/health/ready` fails once the last applied lineage report is
    /// older than this. A gate that has not heard from its index cannot
    /// back new channels.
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

/// Which wire dialects this server answers. Both on by default; either
/// or both may be turned off. With both off the server still runs,
/// serving only the admin routes.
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
                // A starter value only, written out to `config.toml`
                // by `init` for a provider to edit: `Catalog` has no
                // hardcoded fallback of its own, an unregistered path
                // simply has no entry rather than silently using this.
                catalog: Catalog {
                    resources: vec![(
                        "/{*rest}".to_string(),
                        ResourceInfo {
                            cost: Cost::ByRequest(0),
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
            finality_depth: 10,
            metrics: None,
            health: HealthConfig::default(),
            index: None,
            listen: Self::default_listen(),
        }
    }
}

impl Config {
    fn default_listen() -> String {
        "127.0.0.1:7822".to_string()
    }
}
