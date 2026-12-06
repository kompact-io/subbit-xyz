//! A plain `reqwest` client with no `[subbit]` configured, otherwise one wrapped in
//! `subbit_stamp`'s metering middleware under the configured dialect.

use std::sync::Arc;

use anyhow::Context;
use http::Extensions;
use reqwest::{Request, Response, Url};
use reqwest_middleware::{
    ClientBuilder, ClientWithMiddleware, Middleware, Next, Result as MwResult,
};
use subbit_stamp::catalog;
use subbit_stamp::dialect::x402::{self as x402_dialect, TermsDecision};
use subbit_stamp::local;
use subbit_stamp::reqwest::vanilla::Stamp as VanillaMiddleware;
use subbit_stamp::reqwest::x402::Stamp as X402Middleware;

use crate::config::{Config, Dialect};

/// No consent loop here: a catalog miss is a hard failure.
type Policy = fn(&str) -> catalog::MissDecision;
const POLICY: Policy = catalog::reject;

/// Accept x402's first challenge, never a later change to it.
type Terms = fn(
    &subbit_l2_dto::dialect::x402::SubbitAccept,
    Option<&subbit_l2_dto::dialect::x402::SubbitAccept>,
) -> TermsDecision;
const TERMS: Terms = x402_dialect::accept_once;

pub enum Client {
    Plain(ClientWithMiddleware),
    Vanilla {
        client: ClientWithMiddleware,
        // Kept outside the client too, to read `.cache()` back after a request.
        stamp: Arc<VanillaMiddleware<Policy>>,
        cache_path: std::path::PathBuf,
    },
    X402 {
        client: ClientWithMiddleware,
        stamp: Arc<X402Middleware<Policy, Terms>>,
        cache_path: std::path::PathBuf,
    },
}

impl Client {
    pub fn build(config: &Config) -> anyhow::Result<Self> {
        let Some(subbit) = &config.subbit else {
            return Ok(Self::Plain(
                ClientBuilder::new(reqwest::Client::new()).build(),
            ));
        };
        // The stamp `local::Local` wraps, catalog loaded, wired into the chosen dialect's
        // middleware instead.
        let stamp = subbit.build().context("failed to build stamp")?;
        match config.dialect {
            Dialect::Vanilla => {
                let stamp = Arc::new(VanillaMiddleware::new(stamp, POLICY));
                let client = ClientBuilder::new(reqwest::Client::new())
                    .with(ForwardVanilla(stamp.clone()))
                    .build();
                Ok(Self::Vanilla {
                    client,
                    stamp,
                    cache_path: subbit.cache.clone(),
                })
            }
            Dialect::X402 => {
                let stamp = Arc::new(X402Middleware::new(stamp, POLICY, TERMS));
                let client = ClientBuilder::new(reqwest::Client::new())
                    .with(ForwardX402(stamp.clone()))
                    .build();
                Ok(Self::X402 {
                    client,
                    stamp,
                    cache_path: subbit.cache.clone(),
                })
            }
        }
    }

    /// Persists the stamp's spend-state cache afterwards, if metered.
    pub async fn echo(&self, base_url: &Url, path: &str, body: Vec<u8>) -> anyhow::Result<String> {
        let url = base_url.join(path.trim_start_matches('/'))?;
        let resp = if matches!(self, Self::X402 { .. }) {
            // x402's first request on an unpaid path always returns a bare 402, surfaced as a
            // middleware error: expected, so retry once now the terms are learned.
            match self.post(url.clone(), body.clone()).await {
                Ok(resp) => Ok(resp),
                Err(_first_discovers_terms) => self.post(url, body).await,
            }
        } else {
            self.post(url, body).await
        };
        // Whatever the outcome: the stamp may have minted an IOU the gate now holds.
        self.persist_cache()?;
        let text = resp?
            .error_for_status()
            .context("server returned an error status")?
            .text()
            .await?;
        Ok(text)
    }

    async fn post(&self, url: Url, body: Vec<u8>) -> reqwest_middleware::Result<Response> {
        self.inner().post(url).body(body).send().await
    }

    fn inner(&self) -> &ClientWithMiddleware {
        match self {
            Self::Plain(c) => c,
            Self::Vanilla { client, .. } => client,
            Self::X402 { client, .. } => client,
        }
    }

    fn persist_cache(&self) -> anyhow::Result<()> {
        match self {
            Self::Plain(_) => Ok(()),
            Self::Vanilla {
                stamp, cache_path, ..
            } => local::write_cache(cache_path, &stamp.cache()).map_err(Into::into),
            Self::X402 {
                stamp, cache_path, ..
            } => local::write_cache(cache_path, &stamp.cache()).map_err(Into::into),
        }
    }
}

struct ForwardVanilla(Arc<VanillaMiddleware<Policy>>);

#[async_trait::async_trait]
impl Middleware for ForwardVanilla {
    async fn handle(
        &self,
        req: Request,
        extensions: &mut Extensions,
        next: Next<'_>,
    ) -> MwResult<Response> {
        self.0.handle(req, extensions, next).await
    }
}

struct ForwardX402(Arc<X402Middleware<Policy, Terms>>);

#[async_trait::async_trait]
impl Middleware for ForwardX402 {
    async fn handle(
        &self,
        req: Request,
        extensions: &mut Extensions,
        next: Next<'_>,
    ) -> MwResult<Response> {
        self.0.handle(req, extensions, next).await
    }
}
