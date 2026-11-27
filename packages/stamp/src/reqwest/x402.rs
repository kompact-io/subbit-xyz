//! reqwest middleware for x402, v2: injects a `PAYMENT-SIGNATURE`
//! request header (costed via `Stamp::resolve_charge`, see `catalog`)
//! on the way out, once terms have been learned from a prior
//! `PAYMENT-REQUIRED` and approved by `TermsPolicy`; applies
//! whichever of `PAYMENT-RESPONSE`/`PAYMENT-REQUIRED` the reply
//! carries on the way back. Gated behind `reqwest` + `x402`.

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

/// `reqwest_middleware::Middleware` that injects a request envelope
/// (via `dialect::x402::request`, costed by `stamp`'s own catalog,
/// falling back to `policy: P` on a miss) once `accepted` has been
/// learned -- itself gated by `terms: T`, see
/// `dialect::x402::TermsPolicy` -- and applies the response header on
/// the way back. The very first request against a fresh `Stamp` (or
/// after terms change) carries no payment at all: there's nothing to
/// pay under yet, so it goes out bare, and the resulting
/// `PAYMENT-REQUIRED` challenge is what teaches `accepted` for the
/// caller's own retry.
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
        // --- inject on request, only once terms are known ---
        // Requests that start before terms are known each go out bare, and each gets its
        // own challenge: bare means no ticket and no charge, so nothing is shared between
        // them but `accepted` (see the reply below).
        let accepted = self.accepted.lock().unwrap().clone();
        // Owns the ticket of a paid request: any early return, or this future being
        // dropped, settles it as unknown.
        let mut pending = None;
        if let Some(accepted) = accepted {
            // See `reqwest::vanilla::Stamp::handle`'s own doc comment
            // on why a rejected miss here is a caller-visible error,
            // not a panic.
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
            // May wait for an outstanding request.
            let (p, envelope) = self
                .shared
                .issue(|stamp| x402::try_request(stamp, cost, accepted.clone()))
                .await;
            pending = Some(p);
            let value =
                HeaderValue::from_str(&envelope).map_err(|e| MwError::Middleware(e.into()))?;
            req.headers_mut().insert(PAYMENT_SIGNATURE_HEADER, value);
        }
        // --- send ---
        let resp = next.run(req, extensions).await?;

        // --- extract on response ---
        // Both x402 headers are read before the body is consumed:
        // nothing x402-specific rides in the body, see
        // `transports-v2/http.md`'s own "Response Body".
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
