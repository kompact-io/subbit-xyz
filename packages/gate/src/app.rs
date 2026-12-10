//! HTTP boundary only; logic lives on `Ctx` and `dialect`. In the library
//! so benches can mount the real router in-process.

use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response as AxumResponse},
    routing::get,
};

use crate::{Ctx, config::HealthConfig, wire::Wire};

#[derive(Clone)]
pub struct AppState {
    pub ctx: Arc<Ctx>,
    pub health: HealthConfig,
}

impl AppState {
    pub fn new(ctx: Arc<Ctx>, health: HealthConfig) -> Self {
        Self { ctx, health }
    }
}

impl subbit_telemetry::Ready for AppState {
    fn ready(&self) -> Result<(), String> {
        self.ctx.ready(self.health.max_index_staleness)
    }
}

/// Private listener. Renders on a blocking thread: the channel scan reads
/// the whole table.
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

/// One path per verb; `Ctx` picks the dialect from headers. `/health/*`
/// is public and touches no db.
pub fn router(state: AppState) -> Router {
    let v1 = Router::<AppState>::new()
        .route("/spend/{*path}", get(handle_spend))
        .route("/refund/{*path}", get(handle_refund))
        .route("/terms", get(handle_terms))
        .nest(
            "/a",
            Router::<AppState>::new()
                .route("/ious", get(handle_ious))
                .route("/channels", get(handle_channels)),
        );

    Router::<AppState>::new()
        .nest("/v1", v1)
        .route(subbit_l2_dto::WELL_KNOWN_PATH, get(handle_terms))
        .with_state(state.clone())
        .merge(subbit_telemetry::health_router(
            state,
            subbit_build_info::version_line!(),
        ))
}

/// Runs inline on the tokio worker, not `spawn_blocking`: a cached-MAC
/// spend costs less than the blocking-pool handoff (76% of busy CPU when
/// profiled; inline gave 1.3-1.6x req/s). Worst case (fresh ed25519 per
/// request) is equal throughput, worse p90 at 1024 clients.
async fn handle_spend(
    State(state): State<AppState>,
    Path(path): Path<String>,
    headers: HeaderMap,
) -> AxumResponse {
    into_axum_response(state.ctx.handle_spend(&headers, &matchit_path(&path)))
}

async fn handle_refund(
    State(state): State<AppState>,
    Path(path): Path<String>,
    headers: HeaderMap,
) -> AxumResponse {
    into_axum_response(state.ctx.handle_refund(&headers, &matchit_path(&path)))
}

/// Axum strips the wildcard's leading `/`; matchit needs it.
fn matchit_path(path: &str) -> String {
    format!("/{path}")
}

/// CORS-open: separately hosted apps fetch terms from the browser.
/// Nothing else the gate serves is.
async fn handle_terms(State(state): State<AppState>) -> AxumResponse {
    cors_open(axum::Json(state.ctx.terms().clone()).into_response())
}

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

fn into_axum_response(wire: Wire) -> AxumResponse {
    let mut response = (wire.status, wire.body).into_response();
    for (name, value) in wire.headers {
        response.headers_mut().insert(name, value);
    }
    response
}

/// Both 500, logged once in `cbor_response`.
#[derive(Debug, thiserror::Error)]
enum ReadError {
    #[error("db: {0}")]
    Db(#[from] subbit_l2_dto::Error),
    #[error("encode: {0}")]
    Encode(#[from] minicbor::encode::Error<std::convert::Infallible>),
}

fn read_ious(state: &AppState) -> Result<Vec<u8>, ReadError> {
    Ok(minicbor::to_vec(state.ctx.ious()?)?)
}

fn read_channels(state: &AppState) -> Result<Vec<u8>, ReadError> {
    Ok(minicbor::to_vec(state.ctx.channel_summaries()?)?)
}

fn cbor_response(what: &'static str, result: Result<Vec<u8>, ReadError>) -> AxumResponse {
    match result {
        Ok(body) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/cbor")],
            body,
        )
            .into_response(),
        Err(e) => {
            tracing::error!(what, error = %e, "read_failed");
            (StatusCode::INTERNAL_SERVER_ERROR, format!("err: {e}")).into_response()
        }
    }
}

async fn handle_ious(State(state): State<AppState>) -> AxumResponse {
    cbor_response("ious", read_ious(&state))
}

async fn handle_channels(State(state): State<AppState>) -> AxumResponse {
    cbor_response("channels", read_channels(&state))
}
