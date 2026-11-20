//! One top-level `Error` for all of `subbit-console`'s own Rust logic
//! (Keyring, Consumers, IouKeys, Providers, Queue) -- see
//! plan-subbit-console.md section H. Never unwound into a panic:
//! `ui::wasm` maps every variant into a `JsError` at the boundary.
//! Storage errors (a missing/corrupt file, a failed `localStorage`
//! call) are each `ui` adapter's own concern, not represented here --
//! `ui::cli` maps `std::io::Error` via `Io`/`serde_json::Error` via
//! `Json` already covers the file case; `ui::wasm` builds a `JsError`
//! directly for its own `localStorage` failures, since this crate's
//! own `Error` doesn't need to know `localStorage` exists.
//!
//! No `anyhow` anywhere in this crate -- every fallible lib-side call
//! site returns this typed `Error` (a foreign error gets
//! `.to_string()`'d into whichever variant fits, same as
//! `Wallet`/`Queue` above), so a caller always gets something it can
//! match on, including the `cli` feature's own binary.

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("label {0:?} already in use")]
    LabelTaken(String),
    #[error("key already registered under label {0:?}")]
    KeyTaken(String),
    #[error("no entry under label {0:?}")]
    LabelNotFound(String),
    #[error("invalid hex: {0}")]
    Hex(#[from] hex::FromHexError),
    #[error("invalid key: {0}")]
    Key(String),
    #[error("invalid network: {0}")]
    Network(String),
    #[error("{0}")]
    Queue(String),
    /// Distinct from `Queue`: the queue was (or became, mid-`submit`, once a
    /// stale intent racing a concurrent step got dropped) genuinely empty --
    /// not a failure, just nothing left to do. Kept as its own variant rather
    /// than a `Queue(String)` payload so a caller can match on it directly
    /// instead of string-comparing messages (see this module's own doc).
    #[error("{0}")]
    Tag(String),
    #[error("{0}")]
    Amount(String),
    #[error("nothing fetched yet -- refresh from Floe first")]
    NotFetched,
    #[error("provider mode is off (Settings)")]
    ProviderModeOff,
    #[error("floe: {0}")]
    Floe(String),
    #[error("http: {0}")]
    Http(String),
    #[error("{0}")]
    Asset(String),
    #[error("nothing queued to submit")]
    NothingStaged,
    #[error("{0}")]
    Wallet(String),
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
