use thiserror::Error as ThisError;

/// Statuses are typed, never flattened into a message.
#[derive(Debug, ThisError)]
pub enum Error {
    /// The client must restart from origin.
    #[error("index: no point qualifies (410 Gone)")]
    Gone,
    /// The index has not finished its first build.
    #[error("index not ready (503)")]
    NotReady,
    #[error("index returned http {code}: {body}")]
    Status { code: u16, body: String },
    #[error("transport error: {0}")]
    Transport(String),
    #[error("encoding {format} request: {message}")]
    Encode {
        format: &'static str,
        message: String,
    },
    #[error("decoding {format} response: {message}")]
    Decode {
        format: &'static str,
        message: String,
    },
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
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
