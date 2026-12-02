//! Read-only client for `subbit-gate`'s `GET /v1/a/channels`. Claim never writes
//! `is_active`.

use std::collections::BTreeMap;

use subbit_index_dto_http::OutputReference;
use url::Url;

use crate::keytag::Keytag;

/// Mirrors `subbit_gate::channel::Backing`'s wire shape.
#[derive(Debug, Clone, minicbor::Decode)]
pub struct Backing {
    #[n(0)]
    pub amount: u64,
    #[n(1)]
    pub subbed: u64,
}

/// Mirrors `subbit_gate::ChannelSummary`'s wire shape, to avoid depending on gate.
#[derive(Debug, Clone, minicbor::Decode)]
pub struct ChannelSummary {
    #[n(0)]
    pub is_active: bool,
    #[n(1)]
    pub iou: Option<subbit_core::Iou>,
    /// See `subbit_gate::index_output`.
    #[n(2)]
    pub safe_to_settle: Vec<OutputReference>,
    /// `None`: the index found no open line backing this channel.
    #[n(3)]
    pub backing: Option<Backing>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Request(#[from] reqwest::Error),
    #[error("decode: {0}")]
    Decode(#[from] minicbor::decode::Error),
}

pub struct Client {
    endpoint: Url,
    http: reqwest::Client,
}

impl Client {
    pub fn new(endpoint: Url) -> Self {
        Self {
            endpoint,
            http: reqwest::Client::new(),
        }
    }

    pub async fn channel_summaries(&self) -> Result<BTreeMap<Keytag, ChannelSummary>, Error> {
        let bytes = self
            .http
            .get(self.endpoint.clone())
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?;
        Ok(minicbor::decode(&bytes)?)
    }
}
