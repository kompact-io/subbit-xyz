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
pub use config::Config;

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
    ReferenceSource, SigningKeyHex, WalletView, Whitelist, discover_history,
};

mod channels;
pub use channels::{
    Brief, ChannelRow, ConstantsLines, Divergence, LineRow, LineView, LineageView, Match,
    ProviderMatch, Status, is_final,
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

mod sleep;

mod time;

mod ctx;
pub use ctx::{ActionRow, Ctx, OpenRequest, OpenRow, ProviderRow, QueueView};

mod admin;

pub use admin::{ClaimOutcome, ClaimRow};

pub mod ui;
