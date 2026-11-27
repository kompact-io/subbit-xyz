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
    /// No channel with this row id in the synced view.
    #[error("unknown channel {0} (refresh first)")]
    UnknownChannel(String),
    #[error("display settings: {0}")]
    Display(String),
    #[error("nothing fetched yet -- refresh from Floe first")]
    NotFetched,
    #[error("provider mode is off (Settings)")]
    ProviderModeOff,
    #[error("floe: {0}")]
    Floe(String),
    #[error("index: {0}")]
    Index(String),
    /// `Ctx::refresh_begin` while an earlier refresh has not been finished.
    #[error("a refresh is already running")]
    RefreshBusy,
    /// The source (index, Floe or network) was changed while a refresh ran,
    /// so its result was dropped.
    #[error("settings changed during the refresh; its result was dropped")]
    RefreshStale,
    /// The queue cannot change while a submit works on its copy of it
    /// (`Ctx::submit_begin`); it would be overwritten when the submit ends.
    #[error("a submit is in progress; try again when it ends")]
    SubmitBusy,
    #[error("http: {0}")]
    Http(String),
    #[error("{0}")]
    Asset(String),
    #[error("nothing queued to submit")]
    NothingStaged,
    /// The node's mempool had no room for even the first tx: nothing was submitted and
    /// everything is still staged. Backpressure: submit again later.
    #[error("node mempool full, nothing submitted (still staged)")]
    MempoolFull,
    #[error("{0}")]
    Wallet(String),
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
