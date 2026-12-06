use std::net::SocketAddr;

use http::{HeaderMap, HeaderName};
use pingora::prelude::*;
use serde::{Deserialize, Serialize};
pub use subbit_gate_client::{Admitted, Client, Refused, TermsError};

#[derive(Serialize, Deserialize)]
pub struct Config {
    pub gate: SocketAddr,
    #[serde(default = "Config::default_timeout_ms")]
    pub timeout_ms: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            gate: "0.0.0.0:7822".parse().unwrap(),
            timeout_ms: Self::default_timeout_ms(),
        }
    }
}

impl Config {
    fn default_timeout_ms() -> u64 {
        200
    }

    pub fn into_client(self) -> Client {
        Client::new(self.gate, std::time::Duration::from_millis(self.timeout_ms))
            .expect("bad subbit gate-client config")
    }
}

/// Vanilla's `subbit`, x402's `PAYMENT-SIGNATURE`: forwarded, never decoded.
const REQUEST_HEADER_NAMES: &[&str] = &["subbit", "PAYMENT-SIGNATURE"];

const RESPONSE_HEADER_NAMES: &[&str] = &["subbit", "PAYMENT-REQUIRED", "PAYMENT-RESPONSE"];

fn select(headers: &HeaderMap, names: &[&str]) -> HeaderMap {
    let mut out = HeaderMap::new();
    for name in names {
        if let Some(value) = headers.get(*name) {
            out.insert(
                name.parse::<HeaderName>().expect("valid header name"),
                value.clone(),
            );
        }
    }
    out
}

/// Forwarded to `subbit-gate` for a spend, and reused unchanged for that request's refund.
pub fn auth_headers(headers: &HeaderMap) -> HeaderMap {
    select(headers, REQUEST_HEADER_NAMES)
}

pub fn relay_headers(headers: &HeaderMap) -> HeaderMap {
    select(headers, RESPONSE_HEADER_NAMES)
}

/// `/v1/terms` and the conventional `/.well-known/subbit`: relayed verbatim, unmetered.
pub fn is_terms_path(path: &str) -> bool {
    path == "/v1/terms" || path == "/.well-known/subbit"
}

pub async fn terms(client: &Client) -> Result<(u16, Vec<u8>), TermsError> {
    client.terms().await
}

/// Hands the auth headers back so the caller can reuse them for the refund.
pub async fn check(
    client: &Client,
    session: &Session,
) -> (HeaderMap, Result<Admitted, Box<Refused>>) {
    let path = session.req_header().uri.path();
    let headers = auth_headers(&session.req_header().headers);
    let admitted = client.spend_checked(path, &headers).await;
    (headers, admitted)
}
