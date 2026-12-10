//! Core logic engine of subbit console.
//!
//! One engine (`Ctx`), loosely coupled to its host. The host supplies only:
//!
//! - persistent storage (a file, `localStorage`)
//! - fetch (Floe, a provider's terms)
//! - entropy (keys and tags are built from bytes the host draws)
//! - ui / rendering
//!
//! Everything else is the same across hosts: keys and identities, providers
//! and their terms, asset classes (symbol + decimals), the queue of opens and
//! actions, channel lineage and finality, tags and typed amounts (`fmt`,
//! `tag`), per-channel extras (`channels::meta`), provider-mode claims
//! (`admin`), and building, signing and submitting (`tx`).

mod config;
pub use config::{Config, Devnet, Display};

mod fmt;
pub use fmt::{
    ago as fmt_ago, amount as fmt_amount, duration as fmt_duration, parse_amount,
    short as fmt_short,
};

mod tag;
pub use tag::{display as tag_text, parse as parse_tag};

mod error;
pub use error::Error;

mod settings;
pub use settings::{
    AssetClass, Assets, Consumers, IouKeys, Keyring, ManualTerms, ProviderEntry, Providers,
    ReferenceSource, SigningKeyHex, WalletView, Whitelist, discover_live, read_unspent,
};

mod channels;
pub use channels::list::{
    Column, Group, GroupKind, Hidden, InFlight, ListCtx, ListRow, Need, Scope,
};
pub use channels::{
    Brief, ChannelDetail, ChannelList, ChannelQuery, ChannelRow, ConstantsLines, Divergence,
    LineRow, LineView, LineageView, Match, ProviderMatch, Status, Step, StepView, Timeline,
    TimelineEntry, is_final,
    meta::{ChannelMeta, Extras},
    reconcile, statuses,
};

mod tx;
pub use tx::{
    send_payment, send_payments, submit, sweep, sync_and_submit, teardown_reference_script,
    upload_reference_script,
};

mod floe;

mod logs;
pub use logs::{Entry, Level, Logs};

#[cfg(any(feature = "cli", target_arch = "wasm32"))]
mod sleep;

mod time;

mod ctx;
mod refresh;
pub use ctx::{ActionRow, Ctx, Landing, LineageSource, OpenRequest, OpenRow, ProviderRow};
pub use refresh::{BATCH_CHANNELS, Batch, Progress, RefreshJob, SyncConfig, Syncer};
pub use tx::{
    ChannelTxs, HISTORY_CAP, Outcome, QueueSection, SubmitProgress, TxRecord, TxRow, TxStep,
    TxStepRow, TxView,
};

mod admin;

pub use admin::{ClaimOutcome, ClaimRow};

pub mod ui;
