use thiserror::Error as ThisError;

/// Statuses are typed, never flattened into a message.
#[derive(Debug, ThisError)]
pub enum Error {
    /// 410: no sent point qualifies; the client must restart from origin.
    #[error("index: no point qualifies (410 Gone)")]
    Gone,
    /// 503: the index has not finished its first build.
    #[error("index not ready (503)")]
    NotReady,
    /// Any other non-2xx status.
    #[error("index returned http {code}: {body}")]
    Status { code: u16, body: String },
    /// Connection / request / body-read failure.
    #[error("transport error: {0}")]
    Transport(String),
    /// Request could not be encoded.
    #[error("encoding {format} request: {message}")]
    Encode {
        format: &'static str,
        message: String,
    },
    /// 2xx body could not be decoded.
    #[error("decoding {format} response: {message}")]
    Decode {
        format: &'static str,
        message: String,
    },
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// Classify a non-2xx status. `body` is lossily rendered as text.
    pub fn from_status(code: u16, body: &[u8]) -> Self {
        match code {
            410 => Self::Gone,
            503 => Self::NotReady,
            _ => Self::Status {
                code,
                body: String::from_utf8_lossy(body).into_owned(),
            },
        }
    }
}
