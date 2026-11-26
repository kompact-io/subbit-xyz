//! HTTP boundary: axum extractors in, `Ctx`'s dialect-agnostic
//! business logic (`Ctx::handle_spend`/`Ctx::handle_refund`) does
//! everything else, `into_axum_response` turns what it returns back
//! into a real HTTP response. Dialect selection, catalog/cost
//! lookups, and wire framing all live on `Ctx` and
//! `subbit_gate::dialect`, not here.
//!
//! Lives in the library (not `main.rs`) so a bench can mount the
//! real, unmodified router in-process -- see
//! `benches/worker_threads.rs`.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response as AxumResponse},
    routing::{get, post},
};
use tokio::sync::Semaphore;

use crate::{Backing, Ctx, Keytag, config::HealthConfig, wire::Wire};

#[derive(Clone)]
pub struct AppState {
    pub ctx: Arc<Ctx>,
    pub health: HealthConfig,
    /// Caps how many `handle_spend`/`handle_refund` calls run on
    /// `spawn_blocking` OS threads at once. Profiling (back-of-envelope
    /// calc in `results.md`) found tokio's blocking pool otherwise
    /// grows to 200+ OS threads at concurrency=160 on a 12-core host --
    /// real oversubscription, measured (not theorized): CPU time
    /// spreads almost perfectly evenly across all of them (top 5
    /// busiest threads = ~7% of total CPU), and the same process
    /// burns the same ~630%/700% CPU budget for roughly half the
    /// throughput once a run's been going a while, vs. a fresh start --
    /// a growing-thread-population cost, not a fixed per-request one.
    /// Bounding concurrent blocking work to roughly core count is the
    /// direct fix for that specific mechanism.
    pub blocking_limit: Arc<Semaphore>,
}

impl AppState {
    pub fn new(ctx: Arc<Ctx>, health: HealthConfig) -> Self {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        Self {
            ctx,
            health,
            blocking_limit: Arc::new(Semaphore::new(cores)),
        }
    }
}

impl subbit_telemetry::Ready for AppState {
    fn ready(&self) -> Result<(), String> {
        self.ctx.ready(self.health.max_index_staleness)
    }
}

/// The private `GET /metrics` router, for its own listener (see
/// `Config::metrics`). The render runs on a blocking thread: the
/// channel scan it may trigger reads the whole table.
pub fn metrics_router(state: AppState, channel_scan_interval: Duration) -> Router {
    Router::new().route(
        "/metrics",
        get(move || {
            let ctx = state.ctx.clone();
            async move {
                let body =
                    tokio::task::spawn_blocking(move || ctx.render_metrics(channel_scan_interval))
                        .await
                        .unwrap_or_else(|_| panic!("render_metrics panicked"));
                subbit_telemetry::metrics_response(body)
            }
        }),
    )
}

/// One shared resource-guard path per verb, not a route tree per
/// dialect: `Ctx::handle_spend`/`Ctx::handle_refund` each select a
/// dialect from headers themselves. Admin routes are dialect-
/// independent and always mounted. `/health/*` is public and free of
/// db access (`Ctx::ready`).
pub fn router(state: AppState) -> Router {
    let v1 = Router::<AppState>::new()
        .route("/spend/{*path}", get(handle_spend))
        .route("/refund/{*path}", get(handle_refund))
        .route("/terms", get(handle_terms))
        .nest(
            "/a",
            Router::<AppState>::new()
                // TODO :: Deprecate in favour of index
                .route("/backings", post(handle_backings))
                .route("/ious", get(handle_ious))
                .route("/channels", get(handle_channels)),
        );

    Router::<AppState>::new()
        .nest("/v1", v1)
        // Same handler as `/v1/terms`, under the conventional
        // discovery path too, so a consumer can hit either without
        // a proxy translating between them.
        .route(subbit_l2_dto::WELL_KNOWN_PATH, get(handle_terms))
        .with_state(state.clone())
        .merge(subbit_telemetry::health_router(
            state,
            subbit_build_info::version_line!(),
        ))
}

async fn handle_spend(
    State(state): State<AppState>,
    Path(path): Path<String>,
    headers: HeaderMap,
) -> AxumResponse {
    run_spend_blocking(
        state,
        path,
        "handle_spend",
        move |ctx, headers, path| ctx.handle_spend(headers, path),
        headers,
    )
    .await
}

async fn handle_refund(
    State(state): State<AppState>,
    Path(path): Path<String>,
    headers: HeaderMap,
) -> AxumResponse {
    run_spend_blocking(
        state,
        path,
        "handle_refund",
        move |ctx, headers, path| ctx.handle_refund(headers, path),
        headers,
    )
    .await
}

/// Run on `spawn_blocking` rather than called inline.
///
/// `Ctx::handle_spend`/ `Ctx::handle_refund` are synchronous and
/// tokio's async worker pool is small and fixed (roughly core count).
/// An inline call blocks the worker from servicing any other task for
/// the call's duration.
///
/// `benches/worker_threads.rs`'s Test B measured this as a real,
/// consistent ~40% throughput improvement. Not measured IRL.
///
/// but should be a "free" win.
async fn run_spend_blocking(
    state: AppState,
    path: String,
    panic_label: &'static str,
    f: impl FnOnce(&Ctx, &HeaderMap, &str) -> Wire + Send + 'static,
    headers: HeaderMap,
) -> AxumResponse {
    let permit = state
        .blocking_limit
        .clone()
        .acquire_owned()
        .await
        .expect("blocking_limit semaphore never closes");
    let ctx = state.ctx;
    // Glue axum reportde path with what matchit requires (must start with `/`)
    let path = format!("/{path}");
    into_axum_response(
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            f(&ctx, &headers, &path)
        })
        .await
        .unwrap_or_else(|_| panic!("{panic_label} panicked")),
    )
}

/// Plain JSON `Terms`, no headers required, no envelope: a consumer
/// needs this before it can even address a resource.
///
/// Terms are public, read-only discovery data that separately hosted
/// apps (the console, other consumers) fetch from the browser, so they
/// are CORS-open to any origin. Nothing else the gate serves is.
async fn handle_terms(State(state): State<AppState>) -> AxumResponse {
    cors_open(axum::Json(state.ctx.terms().clone()).into_response())
}

/// Let any origin read `response` from a browser.
fn cors_open(mut response: AxumResponse) -> AxumResponse {
    response.headers_mut().insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        axum::http::HeaderValue::from_static("*"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cors_open_allows_any_origin() {
        let response = cors_open(axum::Json("x").into_response());
        assert_eq!(
            response
                .headers()
                .get("access-control-allow-origin")
                .unwrap(),
            "*"
        );
    }
}

/// The one place a dialect-agnostic `Wire` becomes a real axum
/// response. Mechanical: nothing here decides *what* the response is.
fn into_axum_response(wire: Wire) -> AxumResponse {
    let mut response = (wire.status, wire.body).into_response();
    for (name, value) in wire.headers {
        response.headers_mut().insert(name, value);
    }
    response
}

/// Distinguishes a malformed request (400) from a real server-side
/// failure (500) while still letting `#[instrument(err)]` log either
/// uniformly -- the two `handle_*` bodies below just match on variant.
#[derive(Debug, thiserror::Error)]
enum AdminError {
    #[error("decode: {0}")]
    Decode(#[from] minicbor::decode::Error),
    #[error("apply: {0}")]
    Apply(#[from] crate::db::Error),
}

impl AdminError {
    fn status(&self) -> StatusCode {
        match self {
            Self::Decode(_) => StatusCode::BAD_REQUEST,
            Self::Apply(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

#[tracing::instrument(skip_all, fields(count), err(Debug))]
fn decode_and_apply_backings(state: &AppState, body: &Bytes) -> Result<usize, AdminError> {
    let backings = minicbor::decode::<BTreeMap<Keytag, Option<Backing>>>(body)?;
    let count = backings.len();
    tracing::Span::current().record("count", count);
    state.ctx.apply_backings(backings)?;
    Ok(count)
}

async fn handle_backings(State(state): State<AppState>, body: Bytes) -> AxumResponse {
    match decode_and_apply_backings(&state, &body) {
        Err(e) => (e.status(), format!("err: {}", e)).into_response(),
        Ok(_) => StatusCode::OK.into_response(),
    }
}

/// Admin read failures: both are server-side, both 500, both logged
/// by `#[instrument(err)]` on the readers below.
#[derive(Debug, thiserror::Error)]
enum ReadError {
    #[error("db: {0}")]
    Db(#[from] subbit_l2_dto::Error),
    #[error("encode: {0}")]
    Encode(#[from] minicbor::encode::Error<std::convert::Infallible>),
}

#[tracing::instrument(skip_all, err(Debug))]
fn read_ious(state: &AppState) -> Result<Vec<u8>, ReadError> {
    Ok(minicbor::to_vec(state.ctx.ious()?)?)
}

#[tracing::instrument(skip_all, err(Debug))]
fn read_channels(state: &AppState) -> Result<Vec<u8>, ReadError> {
    Ok(minicbor::to_vec(state.ctx.channel_summaries()?)?)
}

fn cbor_response(result: Result<Vec<u8>, ReadError>) -> AxumResponse {
    match result {
        Ok(body) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/cbor")],
            body,
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("err: {e}")).into_response(),
    }
}

async fn handle_ious(State(state): State<AppState>) -> AxumResponse {
    cbor_response(read_ious(&state))
}

async fn handle_channels(State(state): State<AppState>) -> AxumResponse {
    cbor_response(read_channels(&state))
}
