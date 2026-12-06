use serde::{Deserialize, Serialize};
use subbit_core::Duration;

use crate::id;

/// Serialized form only; `Stamp::from_parts` resolves it into a live `Id`.
#[derive(Debug, Clone, Serialize, Deserialize, minicbor::Encode, minicbor::Decode)]
pub struct Config {
    #[n(0)]
    pub id: id::Config,
    #[n(1)]
    pub ttl_relative: Duration,
}

impl Config {
    pub fn new(id: id::Config, ttl_relative: Duration) -> Self {
        Self { id, ttl_relative }
    }
}
