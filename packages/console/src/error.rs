//! One typed `Error` for the crate's logic; no `anyhow`. Host storage errors
//! are each `ui` skin's concern; `ui::wasm` maps every variant to a `JsError`.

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
    /// The queue was (or became, once a stale intent was dropped mid-submit)
    /// empty: nothing to do, not a failure. Own variant so callers can match.
    #[error("{0}")]
    Tag(String),
    #[error("{0}")]
    Amount(String),
    #[error("unknown channel {0} (refresh first)")]
    UnknownChannel(String),
    #[error("display settings: {0}")]
    Display(String),
    #[error("unknown tx {0}")]
    UnknownTx(String),
    #[error("nothing fetched yet -- refresh from Floe first")]
    NotFetched,
    #[error("provider mode is off (Settings)")]
    ProviderModeOff,
    #[error("floe: {0}")]
    Floe(String),
    #[error("index: {0}")]
    Index(String),
    #[error("a refresh is already running")]
    RefreshBusy,
    #[error("settings changed during the refresh; its result was dropped")]
    RefreshStale,
    /// The submit would overwrite the change when it ends (`Ctx::submit_begin`).
    #[error("a submit is in progress; try again when it ends")]
    SubmitBusy,
    #[error("http: {0}")]
    Http(String),
    #[error("{0}")]
    Asset(String),
    #[error("nothing queued to submit")]
    NothingStaged,
    /// Mempool had no room for even the first tx; everything is still staged.
    #[error("node mempool full, nothing submitted (still staged)")]
    MempoolFull,
    #[error("{0}")]
    Wallet(String),
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
