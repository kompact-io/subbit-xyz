//! reqwest middleware for x402 v2.

use std::sync::Mutex;

use http::Extensions;
use reqwest::header::HeaderValue;
use reqwest::{Request, Response, ResponseBuilderExt};
use reqwest_middleware::{Error as MwError, Middleware, Next, Result as MwResult};
use subbit_l2_dto::dialect::x402::SubbitAccept;

use crate::Cache;
use crate::catalog::MissPolicy;
use crate::dialect::x402::{
    self, PAYMENT_REQUIRED_HEADER, PAYMENT_RESPONSE_HEADER, PAYMENT_SIGNATURE_HEADER, TermsPolicy,
};
use crate::reqwest::{ChargeOutcome, Shared, charge_outcome};

/// Pays only once `accepted` is learned. Until then (fresh stamp, or terms changed)
/// requests go out bare; the `PAYMENT-REQUIRED` challenge, if `terms` approves it,
/// teaches `accepted` for the caller's retry.
pub struct Stamp<P, T> {
    shared: Shared,
    accepted: Mutex<Option<SubbitAccept>>,
    policy: P,
    terms: T,
}

impl<P: MissPolicy, T: TermsPolicy> Stamp<P, T> {
    pub fn new(stamp: crate::Stamp, policy: P, terms: T) -> Self {
        Self {
            shared: Shared::new(stamp),
            accepted: Mutex::new(None),
            policy,
            terms,
        }
    }

    pub fn cache(&self) -> Cache {
        self.shared.lock().cache().clone()
    }

    pub fn into_stamp(self) -> crate::Stamp {
        self.shared.into_stamp()
    }
}

#[async_trait::async_trait]
impl<P: MissPolicy + 'static, T: TermsPolicy + 'static> Middleware for Stamp<P, T> {
    async fn handle(
        &self,
        mut req: Request,
        extensions: &mut Extensions,
        next: Next<'_>,
    ) -> MwResult<Response> {
        // A bare request has no ticket and no charge; concurrent bare requests share only
        // `accepted`.
        let accepted = self.accepted.lock().unwrap().clone();
        let mut pending = None;
        if let Some(accepted) = accepted {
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
            let (p, envelope) = self
                .shared
                .issue(|stamp| x402::try_request(stamp, cost, accepted.clone()))
                .await;
            pending = Some(p);
            let value =
                HeaderValue::from_str(&envelope).map_err(|e| MwError::Middleware(e.into()))?;
            req.headers_mut().insert(PAYMENT_SIGNATURE_HEADER, value);
        }
        let resp = next.run(req, extensions).await?;

        // Nothing x402-specific rides in the body (x402 `transports-v2/http.md`).
        let status = resp.status();
        let url = resp.url().clone();
        let headers = resp.headers().clone();
        let settlement = header_bytes(&headers, PAYMENT_RESPONSE_HEADER);
        let required = header_bytes(&headers, PAYMENT_REQUIRED_HEADER);
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| MwError::Middleware(e.into()))?;
        // Lock order is always stamp, then accepted; the request side never holds both.
        let apply = |stamp: &mut crate::Stamp, ticket| {
            let mut accepted = self.accepted.lock().unwrap();
            x402::response_for(
                stamp,
                ticket,
                &mut accepted,
                &self.terms,
                settlement.as_deref(),
                required.as_deref(),
            )
        };
        let result = match pending {
            Some(pending) => pending.finish(|stamp, ticket| apply(stamp, Some(ticket))),
            None => apply(&mut self.shared.lock(), None),
        };
        if let Err(e) = result {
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

fn header_bytes(headers: &reqwest::header::HeaderMap, name: &str) -> Option<Vec<u8>> {
    headers
        .get(name)?
        .to_str()
        .ok()
        .map(|s| s.as_bytes().to_vec())
}
