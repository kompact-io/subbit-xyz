//! `POST /query/search-channels`, json or cbor, over any [`Source`].
//!
//! Status codes follow Floe: 410 none of the client's points usable, 503
//! before the first build, 400 undecodable body, 415 / 406 unsupported
//! `Content-Type` / `Accept`. Paging bounds responses, so axum's default
//! body limit suffices.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use subbit_index_dto_http::{
    PING_PATH, SEARCH_CHANNELS_PATH, SearchChannelsRequest, SearchChannelsResponse,
};

use crate::metrics::{Metrics, SearchOutcome};
use crate::state::{IndexState, SearchError};

const JSON: &str = "application/json";
const CBOR: &str = "application/cbor";

pub trait Source: Send + Sync + 'static {
    fn search(&self, req: &SearchChannelsRequest) -> Result<SearchChannelsResponse, SearchError>;
}

impl Source for RwLock<IndexState> {
    fn search(&self, req: &SearchChannelsRequest) -> Result<SearchChannelsResponse, SearchError> {
        self.read().expect("state lock").search(req)
    }
}

/// The mock server.
pub struct Fixed(pub SearchChannelsResponse);

impl Source for Fixed {
    fn search(&self, _: &SearchChannelsRequest) -> Result<SearchChannelsResponse, SearchError> {
        Ok(self.0.clone())
    }
}

#[derive(Clone)]
struct App {
    source: Arc<dyn Source>,
    metrics: Arc<Metrics>,
}

pub fn router(source: Arc<dyn Source>, metrics: Arc<Metrics>) -> Router {
    Router::new()
        .route(
            SEARCH_CHANNELS_PATH,
            post(search_channels).options(cors_preflight),
        )
        .route(PING_PATH, get(|| async { StatusCode::NO_CONTENT }))
        .layer(axum::middleware::map_response(cors_open))
        .with_state(App { source, metrics })
}

/// Public chain data, so CORS-open to any origin: the browser console reads
/// it directly. A json/cbor POST is not "simple", so it is preflighted.
async fn cors_preflight() -> Response {
    (
        [
            (header::ACCESS_CONTROL_ALLOW_METHODS, "POST, OPTIONS"),
            (header::ACCESS_CONTROL_ALLOW_HEADERS, "content-type, accept"),
            (header::ACCESS_CONTROL_MAX_AGE, "86400"),
        ],
        StatusCode::NO_CONTENT,
    )
        .into_response()
}

async fn cors_open(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        header::HeaderValue::from_static("*"),
    );
    response
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Codec {
    Json,
    Cbor,
}

impl Codec {
    fn mime(self) -> &'static str {
        match self {
            Codec::Json => JSON,
            Codec::Cbor => CBOR,
        }
    }

    fn from_mime(m: &str) -> Option<Self> {
        match m {
            JSON => Some(Codec::Json),
            CBOR => Some(Codec::Cbor),
            _ => None,
        }
    }
}

fn media_type(value: &str) -> &str {
    value.split(';').next().unwrap_or("").trim()
}

/// First supported `Accept` entry; `*/*` or no header means the request's codec.
fn negotiate(headers: &HeaderMap, request: Codec) -> Option<Codec> {
    let Some(accept) = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()) else {
        return Some(request);
    };
    for entry in accept.split(',') {
        let mime = media_type(entry);
        if mime == "*/*" || mime == "application/*" {
            return Some(request);
        }
        if let Some(c) = Codec::from_mime(mime) {
            return Some(c);
        }
    }
    None
}

fn status(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, msg.into()).into_response()
}

async fn search_channels(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    let bad = |app: &App, code, msg: String| {
        app.metrics.search(SearchOutcome::BadRequest);
        status(code, msg)
    };
    let Some(request_codec) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| Codec::from_mime(media_type(v)))
    else {
        return bad(
            &app,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            format!("Content-Type must be {JSON} or {CBOR}"),
        );
    };
    let Some(response_codec) = negotiate(&headers, request_codec) else {
        return bad(
            &app,
            StatusCode::NOT_ACCEPTABLE,
            format!("Accept must allow {JSON} or {CBOR}"),
        );
    };
    let decoded = match request_codec {
        Codec::Json => {
            serde_json::from_slice::<SearchChannelsRequest>(&body).map_err(|e| e.to_string())
        }
        Codec::Cbor => minicbor::decode::<SearchChannelsRequest>(&body).map_err(|e| e.to_string()),
    };
    let request = match decoded {
        Ok(r) => r,
        Err(e) => {
            return bad(
                &app,
                StatusCode::BAD_REQUEST,
                format!("bad request body: {e}"),
            );
        }
    };
    match app.source.search(&request) {
        Ok(resp) => {
            let encoded = match response_codec {
                Codec::Json => serde_json::to_vec(&resp).map_err(|e| e.to_string()),
                Codec::Cbor => minicbor::to_vec(&resp).map_err(|e| e.to_string()),
            };
            match encoded {
                Ok(bytes) => {
                    app.metrics.search(SearchOutcome::Ok);
                    app.metrics.page(resp.items.len());
                    ([(header::CONTENT_TYPE, response_codec.mime())], bytes).into_response()
                }
                Err(e) => status(StatusCode::INTERNAL_SERVER_ERROR, format!("encoding: {e}")),
            }
        }
        Err(SearchError::Gone) => {
            app.metrics.search(SearchOutcome::Gone);
            status(StatusCode::GONE, SearchError::Gone.to_string())
        }
        Err(SearchError::NotReady) => {
            app.metrics.search(SearchOutcome::NotReady);
            status(
                StatusCode::SERVICE_UNAVAILABLE,
                SearchError::NotReady.to_string(),
            )
        }
    }
}

/// First build done and last good tick younger than `max_age`.
#[derive(Clone)]
pub struct Ready {
    pub state: Arc<RwLock<IndexState>>,
    pub metrics: Arc<Metrics>,
    pub max_age: Duration,
}

impl subbit_telemetry::Ready for Ready {
    fn ready(&self) -> Result<(), String> {
        if !self.state.read().expect("state lock").is_ready() {
            return Err("no first build yet".to_string());
        }
        self.metrics.last_ok.check("last good tick", self.max_age)
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::Request;
    use subbit_index_dto_http::Point;
    use tower::ServiceExt;

    use super::*;

    fn point(h: u64) -> Point {
        Point {
            slot: h * 10,
            hash: [h as u8; 32].into(),
            height: h,
        }
    }

    fn response() -> SearchChannelsResponse {
        SearchChannelsResponse {
            intersect: None,
            items: vec![],
            point: point(5),
            more: false,
            ledger_tip: point(9),
            retained_depth: 100,
        }
    }

    fn request() -> SearchChannelsRequest {
        SearchChannelsRequest {
            points: vec![point(3)],
            max_items: Some(10),
        }
    }

    struct Failing(SearchError);
    impl Source for Failing {
        fn search(&self, _: &SearchChannelsRequest) -> Result<SearchChannelsResponse, SearchError> {
            Err(self.0)
        }
    }

    async fn call(
        source: impl Source,
        content_type: Option<&str>,
        accept: Option<&str>,
        body: Vec<u8>,
    ) -> (StatusCode, Option<String>, Vec<u8>) {
        let mut req = Request::post(SEARCH_CHANNELS_PATH);
        if let Some(c) = content_type {
            req = req.header(header::CONTENT_TYPE, c);
        }
        if let Some(a) = accept {
            req = req.header(header::ACCEPT, a);
        }
        let resp = router(Arc::new(source), Arc::new(Metrics::default()))
            .oneshot(req.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .map(|v| v.to_str().unwrap().to_string());
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec();
        (status, ct, bytes)
    }

    #[tokio::test]
    async fn json_round_trip() {
        let body = serde_json::to_vec(&request()).unwrap();
        let (s, ct, bytes) = call(Fixed(response()), Some(JSON), None, body).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(ct.as_deref(), Some(JSON));
        let got: SearchChannelsResponse = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(got, response());
    }

    #[tokio::test]
    async fn cors_open_to_browsers() {
        let app = || router(Arc::new(Fixed(response())), Arc::new(Metrics::default()));
        let pre = app()
            .oneshot(
                Request::options(SEARCH_CHANNELS_PATH)
                    .header(header::ORIGIN, "http://localhost:5173")
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(pre.status().is_success());
        let h = pre.headers();
        assert_eq!(h[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        assert!(
            h[header::ACCESS_CONTROL_ALLOW_HEADERS]
                .to_str()
                .unwrap()
                .contains("content-type")
        );
        let body = serde_json::to_vec(&request()).unwrap();
        let resp = app()
            .oneshot(
                Request::post(SEARCH_CHANNELS_PATH)
                    .header(header::CONTENT_TYPE, JSON)
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
    }

    #[tokio::test]
    async fn ping_answers_a_get() {
        let resp = router(Arc::new(Fixed(response())), Arc::new(Metrics::default()))
            .oneshot(Request::get(PING_PATH).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        assert_eq!(resp.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
    }

    #[tokio::test]
    async fn cbor_round_trip() {
        let body = minicbor::to_vec(request()).unwrap();
        let (s, ct, bytes) = call(Fixed(response()), Some(CBOR), None, body).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(ct.as_deref(), Some(CBOR));
        let got: SearchChannelsResponse = minicbor::decode(&bytes).unwrap();
        assert_eq!(got, response());
    }

    #[tokio::test]
    async fn accept_overrides_request_codec() {
        let body = serde_json::to_vec(&request()).unwrap();
        let (s, ct, bytes) = call(
            Fixed(response()),
            Some("application/json; charset=utf-8"),
            Some(CBOR),
            body,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(ct.as_deref(), Some(CBOR));
        assert_eq!(
            minicbor::decode::<SearchChannelsResponse>(&bytes).unwrap(),
            response()
        );
    }

    #[tokio::test]
    async fn gone_and_not_ready() {
        let body = serde_json::to_vec(&request()).unwrap();
        let (s, ..) = call(Failing(SearchError::Gone), Some(JSON), None, body.clone()).await;
        assert_eq!(s, StatusCode::GONE);
        let (s, ..) = call(Failing(SearchError::NotReady), Some(JSON), None, body).await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn bad_bodies_and_types() {
        let (s, ..) = call(Fixed(response()), Some(JSON), None, b"{nope".to_vec()).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, ..) = call(Fixed(response()), Some(CBOR), None, vec![0xff]).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, ..) = call(Fixed(response()), Some("text/plain"), None, vec![]).await;
        assert_eq!(s, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let (s, ..) = call(Fixed(response()), None, None, vec![]).await;
        assert_eq!(s, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let body = serde_json::to_vec(&request()).unwrap();
        let (s, ..) = call(Fixed(response()), Some(JSON), Some("text/html"), body).await;
        assert_eq!(s, StatusCode::NOT_ACCEPTABLE);
    }
}
