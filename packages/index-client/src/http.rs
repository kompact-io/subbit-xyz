//! HTTP schemes over a per-target transport (reqwest native, gloo-net
//! wasm32), each independently usable on either target.

#[cfg(feature = "http-cbor")]
pub mod cbor;
mod common;
#[cfg(feature = "http-json")]
pub mod json;

use crate::{Backend, Result};
use subbit_index_dto_http::{SearchChannelsRequest, SearchChannelsResponse};

pub use common::base_url;

/// Runtime pick between the compiled-in wire formats.
#[derive(Clone)]
pub enum AnyHttpClient {
    #[cfg(feature = "http-json")]
    Json(json::Client),
    #[cfg(feature = "http-cbor")]
    Cbor(cbor::Client),
}

impl Backend for AnyHttpClient {
    #[allow(unused_variables)]
    async fn search_channels(
        &mut self,
        req: SearchChannelsRequest,
    ) -> Result<SearchChannelsResponse> {
        match self {
            #[cfg(feature = "http-json")]
            Self::Json(c) => c.search_channels(req).await,
            #[cfg(feature = "http-cbor")]
            Self::Cbor(c) => c.search_channels(req).await,
            #[allow(unreachable_patterns)]
            _ => unreachable!("no http-json/http-cbor feature compiled in"),
        }
    }
}
