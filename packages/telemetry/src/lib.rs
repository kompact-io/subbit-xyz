//! Shared observability plumbing for the subbit services: one tracing
//! subscriber, lock-free counters, a Prometheus text renderer, and the
//! health/metrics routers. See `docs/design/observability.md`.
//!
//! Nothing here is specific to any service, and nothing here depends
//! on one: `subbit-index` must stay free of `subbit-gate`.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

#[cfg(feature = "http")]
pub use http::*;

// ---------------------------------------------------------------------------
// Tracing
// ---------------------------------------------------------------------------

/// Install the process-wide subscriber. `RUST_LOG` sets the filter,
/// `default` applies when it is unset. `LOG_FORMAT=json` switches the
/// line format for log shippers. Writes to stderr.
pub fn init_tracing(default: &str) {
    let filter =
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| default.into());
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    if std::env::var("LOG_FORMAT").is_ok_and(|f| f.eq_ignore_ascii_case("json")) {
        builder.json().init();
    } else {
        builder.init();
    }
}

// ---------------------------------------------------------------------------
// Counters
// ---------------------------------------------------------------------------

/// A counter on its own cache line. The only thing a hot path may
/// touch: `inc`/`add` are one relaxed `fetch_add`, no lock, no hash.
#[derive(Debug, Default)]
#[repr(align(64))]
pub struct Line(AtomicU64);

impl Line {
    pub const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    #[inline]
    pub fn inc(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn add(&self, n: u64) {
        self.0.fetch_add(n, Ordering::Relaxed);
    }

    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    /// For gauges stored as a `Line`.
    pub fn set(&self, n: u64) {
        self.0.store(n, Ordering::Relaxed);
    }
}

/// When something last succeeded, as millis since `start`. One store
/// on success, one load on a health check. `None` until the first beat.
#[derive(Debug)]
pub struct Heartbeat {
    start: Instant,
    last_millis: AtomicU64,
}

impl Default for Heartbeat {
    fn default() -> Self {
        Self::new()
    }
}

impl Heartbeat {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
            last_millis: AtomicU64::new(0),
        }
    }

    pub fn beat(&self) {
        let millis = self.start.elapsed().as_millis() as u64 + 1;
        self.last_millis.store(millis, Ordering::Relaxed);
    }

    /// Time since the last `beat`, `None` if it never happened.
    pub fn age(&self) -> Option<Duration> {
        match self.last_millis.load(Ordering::Relaxed) {
            0 => None,
            millis => Some(
                self.start
                    .elapsed()
                    .saturating_sub(Duration::from_millis(millis - 1)),
            ),
        }
    }

    /// `Ok` if beaten within `max_age`.
    pub fn check(&self, what: &str, max_age: Duration) -> Result<(), String> {
        match self.age() {
            None => Err(format!("{what}: never")),
            Some(age) if age > max_age => Err(format!("{what}: {}s ago", age.as_secs())),
            Some(_) => Ok(()),
        }
    }
}

// ---------------------------------------------------------------------------
// Prometheus text exposition
// ---------------------------------------------------------------------------

/// Builds one `/metrics` body. Label values are escaped; names are not
/// checked, keep them `[a-z_]`.
#[derive(Default)]
pub struct Render(String);

/// One `(labels, value)` series of a metric.
pub type Series<'a> = (&'a [(&'a str, &'a str)], u64);

impl Render {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn counter<'a>(
        &mut self,
        name: &str,
        help: &str,
        series: impl IntoIterator<Item = Series<'a>>,
    ) -> &mut Self {
        self.metric("counter", name, help, series)
    }

    pub fn gauge<'a>(
        &mut self,
        name: &str,
        help: &str,
        series: impl IntoIterator<Item = Series<'a>>,
    ) -> &mut Self {
        self.metric("gauge", name, help, series)
    }

    fn metric<'a>(
        &mut self,
        kind: &str,
        name: &str,
        help: &str,
        series: impl IntoIterator<Item = Series<'a>>,
    ) -> &mut Self {
        use std::fmt::Write;
        let _ = writeln!(self.0, "# HELP {name} {help}");
        let _ = writeln!(self.0, "# TYPE {name} {kind}");
        for (labels, value) in series {
            self.0.push_str(name);
            if !labels.is_empty() {
                self.0.push('{');
                for (i, (k, v)) in labels.iter().enumerate() {
                    if i > 0 {
                        self.0.push(',');
                    }
                    let _ = write!(self.0, "{k}=\"");
                    for c in v.chars() {
                        match c {
                            '\\' => self.0.push_str("\\\\"),
                            '"' => self.0.push_str("\\\""),
                            '\n' => self.0.push_str("\\n"),
                            c => self.0.push(c),
                        }
                    }
                    self.0.push('"');
                }
                self.0.push('}');
            }
            let _ = writeln!(self.0, " {value}");
        }
        self
    }

    pub fn finish(self) -> String {
        self.0
    }
}

pub const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

// ---------------------------------------------------------------------------
// Routers
// ---------------------------------------------------------------------------

#[cfg(feature = "http")]
mod http {
    use std::net::SocketAddr;

    use axum::{
        Router,
        http::{StatusCode, header},
        response::{IntoResponse, Response},
        routing::get,
    };

    /// What a service checks before claiming readiness. Must be O(1):
    /// no db, no network.
    pub trait Ready: Send + Sync + 'static {
        fn ready(&self) -> Result<(), String>;
    }

    /// `GET /health/live` (200 while the process serves) and
    /// `GET /health/ready` (200, or 503 with a one-line reason).
    /// Public: the bodies carry nothing but `ok` or that reason.
    pub fn health_router<R: Ready + Clone>(ready: R) -> Router {
        Router::new()
            .route("/health/live", get(|| async { "ok" }))
            .route(
                "/health/ready",
                get(move || {
                    let ready = ready.clone();
                    async move {
                        match ready.ready() {
                            Ok(()) => (StatusCode::OK, "ok".to_string()),
                            Err(reason) => (StatusCode::SERVICE_UNAVAILABLE, reason),
                        }
                    }
                }),
            )
    }

    /// `GET /metrics`, rendered by `render` on every scrape. Private:
    /// mount it on its own listener, never on the public one.
    pub fn metrics_router<F>(render: F) -> Router
    where
        F: Fn() -> String + Clone + Send + Sync + 'static,
    {
        Router::new().route(
            "/metrics",
            get(move || {
                let render = render.clone();
                async move { metrics_response(render()) }
            }),
        )
    }

    pub fn metrics_response(body: String) -> Response {
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, super::PROMETHEUS_CONTENT_TYPE)],
            body,
        )
            .into_response()
    }

    /// Bind and serve `router` on `listen` until the process exits.
    pub async fn serve(listen: SocketAddr, router: Router) -> std::io::Result<()> {
        let listener = tokio::net::TcpListener::bind(listen).await?;
        tracing::info!(%listen, "telemetry listening");
        axum::serve(listener, router).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_escapes_label_values_and_omits_empty_braces() {
        let mut render = Render::new();
        render.counter(
            "requests_total",
            "Requests.",
            [
                (&[("verb", "spend"), ("reason", "a\"b")][..], 3),
                (&[][..], 7),
            ],
        );
        assert_eq!(
            render.finish(),
            "# HELP requests_total Requests.\n\
             # TYPE requests_total counter\n\
             requests_total{verb=\"spend\",reason=\"a\\\"b\"} 3\n\
             requests_total 7\n"
        );
    }

    #[test]
    fn heartbeat_is_never_until_beaten() {
        let heartbeat = Heartbeat::new();
        assert!(heartbeat.age().is_none());
        assert!(heartbeat.check("tick", Duration::from_secs(1)).is_err());
        heartbeat.beat();
        assert!(
            heartbeat
                .age()
                .is_some_and(|age| age < Duration::from_secs(1))
        );
        assert!(heartbeat.check("tick", Duration::from_secs(1)).is_ok());
    }
}
