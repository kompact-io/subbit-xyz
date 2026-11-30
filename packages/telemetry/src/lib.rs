//! Shared observability plumbing for the subbit services: one tracing
//! subscriber, lock-free counters, a Prometheus text renderer, and the
//! health/metrics routers. See `docs/design/observability.md`.
//!
//! Nothing here is specific to any service, and nothing here depends
//! on one: `subbit-index` must stay free of `subbit-gate`.

use std::{
    fmt::Display,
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

/// One `(labels, value)` series of a metric. The value is a number: `u64` for
/// counts, `f64` where the unit is fractional (seconds).
pub type Series<'a, V> = (&'a [(&'a str, &'a str)], V);

impl Render {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn counter<'a, V: Display>(
        &mut self,
        name: &str,
        help: &str,
        series: impl IntoIterator<Item = Series<'a, V>>,
    ) -> &mut Self {
        self.metric("counter", name, help, series)
    }

    pub fn gauge<'a, V: Display>(
        &mut self,
        name: &str,
        help: &str,
        series: impl IntoIterator<Item = Series<'a, V>>,
    ) -> &mut Self {
        self.metric("gauge", name, help, series)
    }

    fn metric<'a, V: Display>(
        &mut self,
        kind: &str,
        name: &str,
        help: &str,
        series: impl IntoIterator<Item = Series<'a, V>>,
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

    /// The standard Prometheus process series, read from `/proc/self` now.
    /// Linux only: elsewhere, or when `/proc` can't be read, nothing.
    pub fn process(&mut self) -> &mut Self {
        #[cfg(target_os = "linux")]
        if let Some(process) = process::Process::read() {
            process.render(self);
        }
        self
    }

    pub fn finish(self) -> String {
        self.0
    }
}

pub const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

// ---------------------------------------------------------------------------
// Process series
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod process {
    use super::Render;

    /// The unit of `/proc`'s times. Linux fixes USER_HZ at 100 for userspace
    /// (prometheus/procfs assumes the same).
    const USER_HZ: f64 = 100.0;

    #[derive(Debug, PartialEq)]
    pub struct Process {
        cpu_seconds: f64,
        resident_bytes: u64,
        open_fds: u64,
        threads: u64,
        start_time_seconds: f64,
    }

    impl Process {
        pub fn read() -> Option<Self> {
            let read = |path| std::fs::read_to_string(path).ok();
            let open_fds = std::fs::read_dir("/proc/self/fd").ok()?.count() as u64;
            Self::parse(
                &read("/proc/self/stat")?,
                &read("/proc/self/status")?,
                &read("/proc/stat")?,
                open_fds,
            )
        }

        /// From `/proc/self/stat`, `/proc/self/status` and `/proc/stat`. The
        /// command name (stat's field 2) may hold spaces and parentheses, so
        /// fields count from after its last `)`.
        fn parse(stat: &str, status: &str, proc_stat: &str, open_fds: u64) -> Option<Self> {
            let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
            // `fields[0]` is field 3, `state`.
            let field = |n: usize| fields.get(n - 3)?.parse::<u64>().ok();
            let rss_kb: u64 = status
                .lines()
                .find_map(|l| l.strip_prefix("VmRSS:"))?
                .trim()
                .trim_end_matches("kB")
                .trim()
                .parse()
                .ok()?;
            let btime: u64 = proc_stat
                .lines()
                .find_map(|l| l.strip_prefix("btime "))?
                .trim()
                .parse()
                .ok()?;
            Some(Self {
                cpu_seconds: (field(14)? + field(15)?) as f64 / USER_HZ,
                resident_bytes: rss_kb * 1024,
                open_fds,
                threads: field(20)?,
                start_time_seconds: btime as f64 + field(22)? as f64 / USER_HZ,
            })
        }

        pub fn render(&self, out: &mut Render) {
            out.counter(
                "process_cpu_seconds_total",
                "Total user and system CPU time spent in seconds.",
                [(&[][..], self.cpu_seconds)],
            )
            .gauge(
                "process_resident_memory_bytes",
                "Resident memory size in bytes.",
                [(&[][..], self.resident_bytes)],
            )
            .gauge(
                "process_open_fds",
                "Number of open file descriptors.",
                [(&[][..], self.open_fds)],
            )
            .gauge(
                "process_threads",
                "Number of OS threads in the process.",
                [(&[][..], self.threads)],
            )
            .gauge(
                "process_start_time_seconds",
                "Start time of the process since unix epoch in seconds.",
                [(&[][..], self.start_time_seconds)],
            );
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn parses_proc_samples() {
            let stat = "4242 (subbit gate) (x)) S 1 4242 4242 0 -1 4194560 2000 0 0 0 \
                        150 55 0 0 20 0 12 0 5038707 100000000 5000 18446744073709551615";
            let status = "Name:\tgate\nVmPeak:\t  999 kB\nVmRSS:\t   51234 kB\nThreads:\t12\n";
            let proc_stat = "cpu  1 2 3 4\nintr 5\nctxt 6\nbtime 1796023023\nprocesses 7\n";
            assert_eq!(
                Process::parse(stat, status, proc_stat, 9),
                Some(Process {
                    cpu_seconds: 2.05,
                    resident_bytes: 51234 * 1024,
                    open_fds: 9,
                    threads: 12,
                    start_time_seconds: 1796023023.0 + 50387.07,
                })
            );
        }

        #[test]
        fn renders_this_process() {
            let mut out = Render::new();
            out.process();
            let body = out.finish();
            for name in [
                "process_cpu_seconds_total ",
                "process_resident_memory_bytes ",
                "process_open_fds ",
                "process_threads ",
                "process_start_time_seconds ",
            ] {
                assert!(body.contains(name), "{name} missing from:\n{body}");
            }
        }
    }
}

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
    /// `GET /health/ready` (200, or 503 with a one-line reason), both
    /// JSON: `{"status":"ok","build":..}`, or
    /// `{"status":"unready","reason":..,"build":..}`. `build` is the
    /// caller's `subbit_build_info::version_line!()`. Public: the bodies
    /// carry nothing but the status, that reason and the build.
    pub fn health_router<R: Ready + Clone>(ready: R, build: &'static str) -> Router {
        Router::new()
            .route(
                "/health/live",
                get(move || async move { health(StatusCode::OK, build, None) }),
            )
            .route(
                "/health/ready",
                get(move || {
                    let ready = ready.clone();
                    async move {
                        match ready.ready() {
                            Ok(()) => health(StatusCode::OK, build, None),
                            Err(reason) => {
                                health(StatusCode::SERVICE_UNAVAILABLE, build, Some(reason))
                            }
                        }
                    }
                }),
            )
    }

    fn health(status: StatusCode, build: &str, reason: Option<String>) -> Response {
        let body = match reason {
            None => serde_json::json!({ "status": "ok", "build": build }),
            Some(reason) => {
                serde_json::json!({ "status": "unready", "reason": reason, "build": build })
            }
        };
        (
            status,
            [(header::CONTENT_TYPE, "application/json")],
            body.to_string(),
        )
            .into_response()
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

    /// A `/metrics` response: the service's `body`, then the process series
    /// (`Render::process`), so every service reports its own CPU and memory.
    pub fn metrics_response(body: String) -> Response {
        let mut out = super::Render(body);
        out.process();
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, super::PROMETHEUS_CONTENT_TYPE)],
            out.finish(),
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

    #[cfg(feature = "http")]
    mod health {
        use super::*;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        #[derive(Clone)]
        struct Fixed(Result<(), String>);
        impl Ready for Fixed {
            fn ready(&self) -> Result<(), String> {
                self.0.clone()
            }
        }

        /// Status line and body of `GET path`, over a real socket.
        async fn get(ready: Fixed, path: &str) -> (String, serde_json::Value) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let app = health_router(ready, "1.2.3 (abc1234)");
            tokio::spawn(async move { axum::serve(listener, app).await });
            let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
            let request = format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            let (head, body) = response.split_once("\r\n\r\n").unwrap();
            let status = head.lines().next().unwrap().to_string();
            (status, serde_json::from_str(body).unwrap())
        }

        #[tokio::test]
        async fn live_and_ready_report_the_build() {
            for path in ["/health/live", "/health/ready"] {
                let (status, body) = get(Fixed(Ok(())), path).await;
                assert!(status.contains("200"), "{path}: {status}");
                assert_eq!(
                    body,
                    serde_json::json!({ "status": "ok", "build": "1.2.3 (abc1234)" })
                );
            }
        }

        #[tokio::test]
        async fn unready_gives_the_reason_and_the_build() {
            let (status, body) = get(Fixed(Err("stale".into())), "/health/ready").await;
            assert!(status.contains("503"), "{status}");
            assert_eq!(
                body,
                serde_json::json!({ "status": "unready", "reason": "stale", "build": "1.2.3 (abc1234)" })
            );
        }
    }
}
