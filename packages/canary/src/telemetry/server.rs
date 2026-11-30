//! The dashboard: one static page, its vendored chart library, and two JSON routes over the
//! telemetry state.
//!
//! - `GET /`: the page (`dashboard.html`, embedded).
//! - `GET /vendor/uPlot.iife.min.js`, `GET /vendor/uPlot.min.css`: uPlot, read once at startup
//!   from `dashboard-vendor/` next to the canary binary (`cargo xtask build` puts it there).
//!   Missing: these 404 and the page says so; canary runs regardless.
//! - `GET /api/snapshots?since=<unix secs>`: `{"interval_secs", "snapshots": [Snapshot]}`,
//!   the derived snapshots newer than `since` (all kept, without it).
//! - `GET /api/blocks?since_height=<n>`: `[BlockRow]`, our txs per block at `n` or above.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::Query;
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;

use super::derive::State;

const PAGE: &str = include_str!("dashboard.html");

/// The directory, beside the canary binary, that `cargo xtask build` copies uPlot into.
const VENDOR_DIR: &str = "dashboard-vendor";
const VENDOR_FILES: [(&str, &str); 2] = [
    ("uPlot.iife.min.js", "text/javascript; charset=utf-8"),
    ("uPlot.min.css", "text/css; charset=utf-8"),
];

#[derive(Deserialize)]
struct Since {
    #[serde(default)]
    since: f64,
}

#[derive(Deserialize)]
struct SinceHeight {
    #[serde(default)]
    since_height: u64,
}

pub fn router(state: Arc<Mutex<State>>, interval: Duration) -> Router {
    let vendor = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(VENDOR_DIR)));
    router_with(state, interval, vendor.as_deref())
}

fn router_with(state: Arc<Mutex<State>>, interval: Duration, vendor: Option<&Path>) -> Router {
    let snapshots = Arc::clone(&state);
    let mut router = Router::new()
        .route("/", get(|| async { Html(PAGE) }))
        .route(
            "/api/snapshots",
            get(move |Query(q): Query<Since>| {
                let state = Arc::clone(&snapshots);
                async move {
                    let snapshots = state
                        .lock()
                        .expect("telemetry state poisoned")
                        .snapshots_since(q.since);
                    Json(serde_json::json!({
                        "interval_secs": interval.as_secs_f64(),
                        "snapshots": snapshots,
                    }))
                }
            }),
        )
        .route(
            "/api/blocks",
            get(move |Query(q): Query<SinceHeight>| {
                let state = Arc::clone(&state);
                async move {
                    Json(
                        state
                            .lock()
                            .expect("telemetry state poisoned")
                            .blocks_since(q.since_height),
                    )
                }
            }),
        );
    for (name, content_type) in VENDOR_FILES {
        let path = vendor.map(|dir| dir.join(name));
        let body = path
            .as_deref()
            .and_then(|p| std::fs::read(p).ok())
            .map(Bytes::from);
        if body.is_none() {
            let at = path.unwrap_or_else(|| PathBuf::from(VENDOR_DIR).join(name));
            println!(
                "canary: dashboard: {} not found; charts are off (build with `cargo xtask build`)",
                at.display()
            );
        }
        router = router.route(
            &format!("/vendor/{name}"),
            get(move || {
                let body = body.clone();
                async move {
                    match body {
                        Some(body) => {
                            ([(header::CONTENT_TYPE, content_type)], body).into_response()
                        }
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }),
        );
    }
    router
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn get(base: &str, path: &str) -> (u16, Option<String>, String) {
        let r = reqwest::get(format!("{base}{path}")).await.unwrap();
        let status = r.status().as_u16();
        let ct = r
            .headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_string());
        (status, ct, r.text().await.unwrap())
    }

    #[tokio::test]
    async fn serves_vendor_files_present_and_404s_missing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("uPlot.iife.min.js"), "var uPlot;").unwrap();
        let router = router_with(
            Arc::new(Mutex::new(State::default())),
            Duration::from_secs(15),
            Some(dir.path()),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        let (status, ct, body) = get(&base, "/vendor/uPlot.iife.min.js").await;
        assert_eq!(status, 200);
        assert_eq!(ct.as_deref(), Some("text/javascript; charset=utf-8"));
        assert_eq!(body, "var uPlot;");
        assert_eq!(get(&base, "/vendor/uPlot.min.css").await.0, 404);
        let (status, _, page) = get(&base, "/").await;
        assert_eq!(status, 200);
        assert!(page.contains("vendor/uPlot.iife.min.js"));
    }
}
