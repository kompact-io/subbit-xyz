//! reqwest middleware for vanilla: injects a `subbit` request
//! envelope (costed via `Stamp::resolve_charge`, see `catalog`) on
//! the way out, applies the response envelope on the way back. Gated
//! behind `reqwest` + `vanilla`.
//!
//! Requests through one middleware may overlap, up to the stamp's `max_in_flight` (see
//! `Stamp::with_max_in_flight`, default 1: a second request waits for the first). The
//! stamp's lock is held only for short sync steps, never across a send.

use http::Extensions;
use reqwest::header::HeaderValue;
use reqwest::{Request, Response, ResponseBuilderExt};
use reqwest_middleware::{Error as MwError, Middleware, Next, Result as MwResult};

use crate::Cache;
use crate::catalog::MissPolicy;
use crate::dialect::vanilla::{self, HEADER};
use crate::reqwest::{ChargeOutcome, Shared, charge_outcome};

/// `reqwest_middleware::Middleware` that injects a request envelope
/// (via `dialect::vanilla::try_request`, costed by `stamp`'s own catalog,
/// see `Stamp::resolve_charge`, falling back to `policy: P` on a
/// miss) and applies the response envelope on the way back.
///
/// A request that gets no protocol reply (transport error, timeout, a dropped future)
/// settles as unknown, see `Stamp::settle_unknown`.
pub struct Stamp<P> {
    shared: Shared,
    policy: P,
}

impl<P: MissPolicy> Stamp<P> {
    pub fn new(stamp: crate::Stamp, policy: P) -> Self {
        Self {
            shared: Shared::new(stamp),
            policy,
        }
    }

    // On (before) graceful teardown, persist cache.
    pub fn cache(&self) -> Cache {
        self.shared.lock().cache().clone()
    }

    /// Hand back ownership, e.g. to retrieve `stamp.cache()` one last time
    /// after the client is done and dropped.
    pub fn into_stamp(self) -> crate::Stamp {
        self.shared.into_stamp()
    }
}

#[async_trait::async_trait]
impl<P: MissPolicy + 'static> Middleware for Stamp<P> {
    async fn handle(
        &self,
        mut req: Request,
        extensions: &mut Extensions,
        next: Next<'_>,
    ) -> MwResult<Response> {
        // --- inject on request ---
        let charge = {
            let mut stamp = self.shared.lock();
            stamp
                .resolve_charge(req.url().path(), &self.policy)
                .map_err(|e| MwError::Middleware(e.into()))?
        };
        let cost = match charge_outcome(charge, req.url().path())
            .map_err(|e| MwError::Middleware(e.into()))?
        {
            // Send as-is, no payment envelope at all: nothing for the
            // server to echo back, so skip straight to returning its
            // reply untouched.
            ChargeOutcome::Unpriced => return next.run(req, extensions).await,
            ChargeOutcome::Priced(cost) => cost,
        };
        // May wait for an outstanding request. From here the `Pending` owns the ticket:
        // any early return, or this future being dropped, settles it as unknown.
        let (pending, envelope) = self
            .shared
            .issue(|stamp| vanilla::try_request(stamp, cost))
            .await;
        let value = HeaderValue::from_str(&envelope).map_err(|e| MwError::Middleware(e.into()))?;
        req.headers_mut().insert(HEADER, value);
        // --- send ---
        let resp = next.run(req, extensions).await?;

        // --- extract on response ---
        // On success the envelope rides in the `subbit` header, the body
        // is spoken for by whatever this request is metering. On failure
        // it rides in the body instead (see `subbit-gate`'s `respond`),
        // so reading it means consuming and reconstructing the response.
        if resp.status().is_success() {
            // No header: no protocol reply, so `pending` drops and settles as unknown.
            if let Some(header_value) = resp.headers().get(HEADER)
                && let Ok(s) = header_value.to_str()
                && let Err(e) =
                    pending.finish(|stamp, ticket| vanilla::response_for(stamp, Some(ticket), s))
            {
                return Err(MwError::Middleware(e.into()));
            }
            return Ok(resp);
        }

        let status = resp.status();
        let url = resp.url().clone();
        let headers = resp.headers().clone();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| MwError::Middleware(e.into()))?;
        if let Err(e) = pending.finish(|stamp, ticket| {
            vanilla::response_failure_for(stamp, Some(ticket), status.as_u16(), &bytes)
        }) {
            return Err(MwError::Middleware(e.into()));
        }
        let mut builder = http::Response::builder().status(status).url(url);
        *builder.headers_mut().expect("builder has no error yet") = headers;
        let http_resp = builder
            .body(bytes)
            .map_err(|e| MwError::Middleware(e.into()))?;
        Ok(Response::from(http_resp))
    }
}
