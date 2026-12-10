//! Dumb http client of the gate. Knows nothing about what a header is:
//! callers decide which headers go out and which of the reply's
//! headers matter, this just relays bytes both ways.
use http::HeaderMap;
use std::{net::SocketAddr, time::Duration};
pub use subbit_gate_dto::Spent;

pub enum Outcome {
    /// The full response header map, unfiltered: the caller picks out
    /// whichever headers it actually cares about.
    Ok(HeaderMap),
    /// `headers`: as `Ok`'s, unfiltered - some dialects carry a real
    /// corrective/challenge shape here even on failure (x402's
    /// `PAYMENT-REQUIRED`), not just in `body` (vanilla's own CBOR
    /// error envelope).
    Ko {
        status: u16,
        headers: HeaderMap,
        body: Option<Vec<u8>>,
        error: Error,
    },
}

/// Why a call came back [`Outcome::Ko`]: for the caller's logs.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("gate unreachable: {0}")]
    Transport(#[from] reqwest::Error),
    /// Not 2xx or 4xx: relayed as 502, headers and body dropped.
    #[error("gate answered {0}, out of spec")]
    OutOfSpec(u16),
    #[error("gate refused with {0}")]
    Refused(u16),
}

/// A spend the gate accepted: the dialect-neutral [`Spent`] for the
/// gated application, and the gate's reply headers (the dialect's own,
/// unfiltered) for it to relay to the consumer.
#[derive(Debug)]
pub struct Admitted {
    pub spent: Spent,
    pub headers: HeaderMap,
}

/// A spend the gate did not accept: relay `status`, `headers` and `body`
/// to the consumer as they are. Also what a gate that cannot be reached
/// or answers out of spec comes back as (502, nothing else).
#[derive(Debug)]
pub struct Refused {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Option<Vec<u8>>,
}

/// Opaque: the underlying transport failure, if any, is never meaningful
/// to callers of [`Client::terms`] -- they only care whether it failed.
#[derive(Debug)]
pub struct TermsError;

#[derive(Clone)]
pub struct Client {
    addr: SocketAddr,
    http: reqwest::Client,
}

impl Client {
    pub fn new(addr: SocketAddr, timeout: Duration) -> reqwest::Result<Self> {
        Ok(Self {
            addr,
            http: reqwest::Client::builder().timeout(timeout).build()?,
        })
    }

    pub async fn spend(&self, path: &str, headers: &HeaderMap) -> Outcome {
        self.call("spend", path, headers).await
    }

    /// Spend, for an application that gates its own routes: it learns no
    /// dialect, only who paid and where their channel stands
    /// ([`Spent`]). The dialect's own reply headers come back too, for
    /// the application to relay to the consumer untouched.
    pub async fn spend_checked(
        &self,
        path: &str,
        headers: &HeaderMap,
    ) -> Result<Admitted, Box<Refused>> {
        // Ask for CBOR whatever the caller passed: it decodes only that.
        let mut headers = headers.clone();
        headers.insert(
            http::header::ACCEPT,
            http::HeaderValue::from_static(subbit_gate_dto::CBOR_CONTENT_TYPE),
        );
        let resp = match self.request("spend", path, &headers).send().await {
            Ok(resp) => resp,
            Err(_) => return Err(Refused::bad_gateway().into()),
        };
        let status = resp.status();
        if status.is_client_error() {
            let headers = resp.headers().clone();
            let body = resp.bytes().await.ok().map(|b| b.to_vec());
            return Err(Box::new(Refused {
                status: status.as_u16(),
                headers,
                body,
            }));
        }
        if !status.is_success() {
            return Err(Refused::bad_gateway().into());
        }
        let headers = resp.headers().clone();
        let body = resp
            .bytes()
            .await
            .map_err(|_| Box::new(Refused::bad_gateway()))?;
        // A gate that accepted the spend but sent no readable `Spent` is out
        // of spec: the application cannot serve without knowing who paid.
        let spent = minicbor::decode(&body).map_err(|_| Box::new(Refused::bad_gateway()))?;
        Ok(Admitted { spent, headers })
    }

    pub async fn refund(&self, path: &str, headers: &HeaderMap) -> Outcome {
        self.call("refund", path, headers).await
    }

    /// Status + raw body of a plain, headerless `GET /v1/terms`: the
    /// caller relays the body verbatim, so this doesn't fit `Outcome`.
    pub async fn terms(&self) -> Result<(u16, Vec<u8>), TermsError> {
        let url = format!("http://{}/v1/terms", self.addr);
        let resp = self.http.get(&url).send().await.map_err(|_| TermsError)?;
        let status = resp.status().as_u16();
        let body = resp.bytes().await.map_err(|_| TermsError)?.to_vec();
        Ok((status, body))
    }

    fn request(&self, action: &str, path: &str, headers: &HeaderMap) -> reqwest::RequestBuilder {
        let path = path.strip_prefix('/').unwrap_or(path);
        let url = format!("http://{}/v1/{action}/{path}", self.addr);
        let mut req = self.http.get(&url);
        for (name, value) in headers {
            req = req.header(name, value);
        }
        req
    }

    async fn call(&self, action: &str, path: &str, headers: &HeaderMap) -> Outcome {
        match self.request(action, path, headers).send().await {
            Ok(resp) => Self::interpret(resp).await,
            Err(e) => Outcome::Ko {
                status: 502,
                headers: HeaderMap::new(),
                body: None,
                error: e.into(),
            },
        }
    }

    // 2xx -> Ok(headers); 4xx -> Ko with that status + headers + body; anything else -> Ko 502, headers/body dropped (out-of-spec response isn't trusted).
    async fn interpret(resp: reqwest::Response) -> Outcome {
        let status = resp.status();
        if !status.is_success() && !status.is_client_error() {
            return Outcome::Ko {
                status: 502,
                headers: HeaderMap::new(),
                body: None,
                error: Error::OutOfSpec(status.as_u16()),
            };
        }
        if status.is_client_error() {
            let headers = resp.headers().clone();
            let body = resp.bytes().await.ok().map(|b| b.to_vec());
            return Outcome::Ko {
                status: status.as_u16(),
                headers,
                body,
                error: Error::Refused(status.as_u16()),
            };
        }
        Outcome::Ok(resp.headers().clone())
    }
}

impl Refused {
    fn bad_gateway() -> Self {
        Self {
            status: 502,
            headers: HeaderMap::new(),
            body: None,
        }
    }
}

/// What to tell the gate once the application has answered, as the
/// headers of a [`Client::refund`] call; `None` when the quote stands and
/// there is nothing to refund.
///
/// `paid` is the caller's payment headers, as sent to the spend. `reconcile`
/// is [`Spent::reconcile`]. `request` and `response` are the consumer's
/// request headers and the application's response headers: their lengths and
/// any `SUBBIT_COST` are what the gate prices.
///
/// A request that was not `served` reports nothing but `paid`, and the gate
/// returns the whole quote. A served one on a route whose price depends on
/// what is served reports both lengths and the cost; the gate returns the
/// overshoot.
pub fn report(
    paid: &HeaderMap,
    reconcile: bool,
    served: bool,
    request: &HeaderMap,
    response: &HeaderMap,
) -> Option<HeaderMap> {
    let mut report = paid.clone();
    if !served {
        return Some(report);
    }
    if !reconcile {
        return None;
    }
    if let Some(len) = request_length(request) {
        report.insert(header_name(subbit_gate_dto::REQUEST_LENGTH_HEADER), len);
    }
    if let Some(len) = response.get(http::header::CONTENT_LENGTH) {
        report.insert(http::header::CONTENT_LENGTH, len.clone());
    }
    if let Some(cost) = response.get(subbit_gate_dto::COST_HEADER) {
        report.insert(header_name(subbit_gate_dto::COST_HEADER), cost.clone());
    }
    Some(report)
}

/// No `Content-Length` and no `Transfer-Encoding` is an empty body. A chunked
/// one has no length to report (out of scope, see docs/design/gate.md).
fn request_length(request: &HeaderMap) -> Option<http::HeaderValue> {
    match request.get(http::header::CONTENT_LENGTH) {
        Some(len) => Some(len.clone()),
        None if request.contains_key(http::header::TRANSFER_ENCODING) => None,
        None => Some(http::HeaderValue::from_static("0")),
    }
}

fn header_name(name: &str) -> http::HeaderName {
    http::HeaderName::from_bytes(name.as_bytes()).expect("a valid header name")
}

#[cfg(test)]
mod tests {
    use super::*;
    use subbit_core::{Iou, Signature, Tag, VerifyingKey};
    use subbit_l2_dto::{ChannelId, ChannelStatus};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn spent() -> Spent {
        Spent {
            channel_id: ChannelId {
                iou_key: VerifyingKey::from([1u8; 32]),
                tag: Tag::from(b"t".to_vec()),
            },
            status: ChannelStatus {
                iou: Iou::new(7_000, Signature::from([0u8; 64])),
                spendable: Some(3_000),
                uncommitted: Some(0),
            },
            reconcile: true,
        }
    }

    /// One-shot fake gate: answers the first request with `status`,
    /// `extra` header lines and `body`; returns the request it saw.
    async fn fake_gate(
        status: &'static str,
        extra: &'static str,
        body: Vec<u8>,
    ) -> (SocketAddr, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let head = format!(
                "HTTP/1.1 {status}\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(&body).await.unwrap();
            String::from_utf8_lossy(&buf[..n]).to_lowercase()
        });
        (addr, task)
    }

    fn client(addr: SocketAddr) -> Client {
        Client::new(addr, Duration::from_secs(2)).unwrap()
    }

    #[tokio::test]
    async fn accepted_spend_yields_spent_and_dialect_headers() {
        let (addr, seen) = fake_gate(
            "200 OK",
            "subbit: abc\r\n",
            minicbor::to_vec(spent()).unwrap(),
        )
        .await;
        let mut asked = HeaderMap::new();
        asked.insert("subbit", "req".parse().unwrap());
        asked.insert(http::header::ACCEPT, "application/json".parse().unwrap());

        let admitted = client(addr).spend_checked("/p", &asked).await.unwrap();
        assert_eq!(admitted.spent, spent());
        assert_eq!(admitted.headers.get("subbit").unwrap(), "abc");

        let request = seen.await.unwrap();
        assert!(request.starts_with("get /v1/spend/p"));
        assert!(request.contains("accept: application/cbor"));
        assert!(!request.contains("application/json"));
    }

    #[tokio::test]
    async fn refusal_is_relayed() {
        let (addr, _) = fake_gate("402 Payment Required", "subbit: no\r\n", b"why".to_vec()).await;
        let refused = client(addr)
            .spend_checked("/p", &HeaderMap::new())
            .await
            .unwrap_err();
        assert_eq!(refused.status, 402);
        assert_eq!(refused.headers.get("subbit").unwrap(), "no");
        assert_eq!(refused.body.as_deref(), Some(&b"why"[..]));
    }

    #[tokio::test]
    async fn accepted_without_a_readable_spent_is_a_bad_gateway() {
        let (addr, _) = fake_gate("200 OK", "", b"nonsense".to_vec()).await;
        let refused = client(addr)
            .spend_checked("/p", &HeaderMap::new())
            .await
            .unwrap_err();
        assert_eq!(refused.status, 502);
    }

    #[tokio::test]
    async fn unreachable_gate_is_a_bad_gateway() {
        let addr = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap()
        };
        let refused = client(addr)
            .spend_checked("/p", &HeaderMap::new())
            .await
            .unwrap_err();
        assert_eq!(refused.status, 502);
    }

    fn auth() -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("subbit", http::HeaderValue::from_static("stamp"));
        h
    }

    fn request(length: Option<&'static str>) -> HeaderMap {
        let mut h = auth();
        if let Some(length) = length {
            h.insert(
                http::header::CONTENT_LENGTH,
                http::HeaderValue::from_static(length),
            );
        }
        h
    }

    fn response() -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(
            http::header::CONTENT_LENGTH,
            http::HeaderValue::from_static("42"),
        );
        h.insert(
            subbit_gate_dto::COST_HEADER,
            http::HeaderValue::from_static("7"),
        );
        h
    }

    #[test]
    fn a_flat_success_keeps_its_quote() {
        assert!(report(&auth(), false, true, &request(Some("3")), &response()).is_none());
    }

    #[test]
    fn a_reconciled_success_reports_both_lengths_and_the_cost() {
        let r = report(&auth(), true, true, &request(Some("3")), &response()).unwrap();
        assert_eq!(r.get("subbit").unwrap(), "stamp");
        assert_eq!(r.get(subbit_gate_dto::REQUEST_LENGTH_HEADER).unwrap(), "3");
        assert_eq!(r.get(http::header::CONTENT_LENGTH).unwrap(), "42");
        assert_eq!(r.get(subbit_gate_dto::COST_HEADER).unwrap(), "7");
    }

    #[test]
    fn a_request_without_a_length_reports_an_empty_body_unless_chunked() {
        let r = report(&auth(), true, true, &request(None), &response()).unwrap();
        assert_eq!(r.get(subbit_gate_dto::REQUEST_LENGTH_HEADER).unwrap(), "0");

        let mut chunked = request(None);
        chunked.insert(
            http::header::TRANSFER_ENCODING,
            http::HeaderValue::from_static("chunked"),
        );
        let r = report(&auth(), true, true, &chunked, &response()).unwrap();
        assert!(r.get(subbit_gate_dto::REQUEST_LENGTH_HEADER).is_none());
    }

    #[test]
    fn a_request_not_served_reports_nothing_so_the_whole_quote_returns() {
        for reconcile in [false, true] {
            let r = report(&auth(), reconcile, false, &request(Some("3")), &response()).unwrap();
            assert_eq!(r, auth());
        }
    }
}
