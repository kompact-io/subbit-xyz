//! reqwest middleware for vanilla: `subbit` header out, response envelope back.
//! Requests overlap up to the stamp's `max_in_flight`.

use http::Extensions;
use reqwest::header::HeaderValue;
use reqwest::{Request, Response, ResponseBuilderExt};
use reqwest_middleware::{Error as MwError, Middleware, Next, Result as MwResult};

use crate::Cache;
use crate::catalog::MissPolicy;
use crate::dialect::vanilla::{self, HEADER};
use crate::reqwest::{ChargeOutcome, Shared, charge_outcome};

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

    /// Persist this before graceful teardown.
    pub fn cache(&self) -> Cache {
        self.shared.lock().cache().clone()
    }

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
        let charge = {
            let mut stamp = self.shared.lock();
            stamp
                .resolve_charge(req.url().path(), &self.policy)
                .map_err(|e| MwError::Middleware(e.into()))?
        };
        let cost = match charge_outcome(charge, req.url().path())
            .map_err(|e| MwError::Middleware(e.into()))?
        {
            ChargeOutcome::Unpriced => return next.run(req, extensions).await,
            ChargeOutcome::Priced(cost) => cost,
        };
        // From here `pending` owns the ticket.
        let (pending, envelope) = self
            .shared
            .issue(|stamp| vanilla::try_request(stamp, cost))
            .await;
        let value = HeaderValue::from_str(&envelope).map_err(|e| MwError::Middleware(e.into()))?;
        req.headers_mut().insert(HEADER, value);
        let resp = next.run(req, extensions).await?;

        // Success: envelope in the header, body belongs to the app. Failure: envelope in
        // the body (see `subbit-gate`'s `respond`), so the response must be rebuilt.
        if resp.status().is_success() {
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
