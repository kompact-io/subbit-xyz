//! The `Mule`'s time: a monotonic offset from creation (so it works on wasm32,
//! where `std::time::Instant` panics, and native alike) plus how to wait.
//! Waiting is the one thing that differs between tokio and a browser, so the
//! caller supplies it once, here, as a plain function -- no runtime type
//! parameter leaks into `Mule`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// A future that completes after a wait. `Send` on native so a `Mule` can live
/// in a spawned task; a browser's timers are not, and need not be.
#[cfg(not(target_arch = "wasm32"))]
pub type Sleep = Pin<Box<dyn Future<Output = ()> + Send>>;
#[cfg(target_arch = "wasm32")]
pub type Sleep = Pin<Box<dyn Future<Output = ()>>>;

#[cfg(not(target_arch = "wasm32"))]
type SleepFn = Arc<dyn Fn(Duration) -> Sleep + Send + Sync>;
#[cfg(target_arch = "wasm32")]
type SleepFn = Arc<dyn Fn(Duration) -> Sleep>;

#[derive(Clone)]
pub struct Clock {
    time: Time,
    sleep: Option<SleepFn>,
}

#[derive(Clone)]
enum Time {
    Real(web_time::Instant),
    Manual(Arc<AtomicU64>),
}

impl Clock {
    /// The real clock, waiting with `sleep` (e.g. `|d| Box::pin(tokio::time::sleep(d))`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn real(sleep: impl Fn(Duration) -> Sleep + Send + Sync + 'static) -> Self {
        Self {
            time: Time::Real(web_time::Instant::now()),
            sleep: Some(Arc::new(sleep)),
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn real(sleep: impl Fn(Duration) -> Sleep + 'static) -> Self {
        Self {
            time: Time::Real(web_time::Instant::now()),
            sleep: Some(Arc::new(sleep)),
        }
    }

    /// The real clock, sleeping with tokio.
    #[cfg(all(feature = "tokio", not(target_arch = "wasm32")))]
    pub fn tokio() -> Self {
        Self::real(|d| Box::pin(tokio::time::sleep(d)))
    }

    /// A clock that moves only when [`advance`](Self::advance)d, and whose
    /// sleeping advances it. For tests; clones share the same time.
    pub fn manual() -> Self {
        Self {
            time: Time::Manual(Arc::new(AtomicU64::new(0))),
            sleep: None,
        }
    }

    pub fn now(&self) -> Duration {
        match &self.time {
            Time::Real(start) => start.elapsed(),
            Time::Manual(ns) => Duration::from_nanos(ns.load(Ordering::SeqCst)),
        }
    }

    /// Moves a manual clock forward; does nothing to a real one.
    pub fn advance(&self, d: Duration) {
        if let Time::Manual(ns) = &self.time {
            ns.fetch_add(d.as_nanos() as u64, Ordering::SeqCst);
        }
    }

    pub async fn sleep(&self, d: Duration) {
        match &self.sleep {
            Some(sleep) => sleep(d).await,
            None => self.advance(d),
        }
    }
}
