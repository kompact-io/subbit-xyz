use axum::{Router, http::HeaderValue, response::IntoResponse, routing::post};
use clap::Parser;

#[derive(Parser)]
struct Cli {
    #[arg(long, env = "ECHO_SERVER_ADDR", default_value = "0.0.0.0")]
    addr: String,
    #[arg(long, env = "ECHO_SERVER_PORT", default_value_t = 3246)]
    port: u16,
}

async fn run(addr: String, port: u16) {
    let bind = format!("{addr}:{port}");
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .expect("bind failed");
    let app = Router::new()
        .route("/echo/flat", post(echo))
        .route("/echo/bytes", post(echo))
        .route("/echo/custom", post(echo_custom));
    tracing::info!(addr = %bind, "started");
    axum::serve(listener, app).await.expect("server error");
}

async fn echo(body: axum::body::Bytes) -> axum::body::Bytes {
    tracing::debug!(body_len = body.len(), "request_received");
    tracing::debug!(status = 200, body_len = body.len(), "response_sent");
    body
}

/// Reports a claimed cost, standing in for a provider's own usage metric (e.g. AI tokens):
/// what `Cost::Custom` is for.
async fn echo_custom(body: axum::body::Bytes) -> axum::response::Response {
    tracing::debug!(body_len = body.len(), "request_received");
    let claimed = 1 + body.len() as u64 / 4;
    tracing::debug!(
        status = 200,
        body_len = body.len(),
        claimed,
        "response_sent"
    );
    let mut resp = body.into_response();
    resp.headers_mut().insert(
        subbit_gate_dto::COST_HEADER,
        HeaderValue::from_str(&claimed.to_string()).expect("digits are valid header bytes"),
    );
    resp
}

#[tokio::main]
async fn main() {
    subbit_telemetry::init_tracing("info");
    let cli = Cli::parse();
    run(cli.addr, cli.port).await;
}
