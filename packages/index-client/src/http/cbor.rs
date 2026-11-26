//! `application/cbor` scheme.

use super::common;
use crate::{Backend, Error, Result};
use subbit_index_dto_http::{SEARCH_CHANNELS_PATH, SearchChannelsRequest, SearchChannelsResponse};

const CONTENT_TYPE: &str = "application/cbor";

#[derive(Clone)]
pub struct Client {
    http: common::Client,
    base: String,
}

impl Client {
    pub fn new(base_url: &str) -> Result<Self> {
        Ok(Self {
            http: common::Client::new()?,
            base: common::base_url(base_url),
        })
    }
}

impl Backend for Client {
    async fn search_channels(
        &mut self,
        req: SearchChannelsRequest,
    ) -> Result<SearchChannelsResponse> {
        let body = minicbor::to_vec(&req).map_err(|e| Error::Encode {
            format: "cbor",
            message: e.to_string(),
        })?;
        let (status, body) = self
            .http
            .post(&self.base, SEARCH_CHANNELS_PATH, &body, CONTENT_TYPE)
            .await?;
        if !(200..300).contains(&status) {
            return Err(Error::from_status(status, &body));
        }
        minicbor::decode(&body).map_err(|e| Error::Decode {
            format: "cbor",
            message: e.to_string(),
        })
    }
}
