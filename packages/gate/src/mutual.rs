//! Cooperative close: check, co-sign and submit a transaction the consumer
//! already built. Nothing here constructs a transaction.

use crate::Keytag;

/// An implementation must verify the close transaction (first output pays
/// the provider's unredeemed share, no stake/datum/script; keytag is an
/// input; and above all **no** input from the provider's own wallet), then
/// co-sign and broadcast it.
pub trait MutualService: Send + Sync {
    fn close(&self, keytag: &Keytag, transaction: &[u8]) -> Result<(), MutualError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MutualError {
    #[error("mutual close not supported")]
    NotSupported,
}

/// Placeholder used by `Ctx::from_config`: no implementation exists yet.
#[derive(Debug, Default)]
pub struct Unsupported;

impl MutualService for Unsupported {
    fn close(&self, _keytag: &Keytag, _transaction: &[u8]) -> Result<(), MutualError> {
        Err(MutualError::NotSupported)
    }
}
