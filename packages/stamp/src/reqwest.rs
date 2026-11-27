#[cfg(feature = "vanilla")]
pub mod vanilla;
#[cfg(feature = "x402")]
pub mod x402;

/// Shared by every reqwest middleware's `handle`: turns a resolved
/// [`crate::catalog::Charge`] into either the cost to envelope the
/// request with, or an early outcome (a caller-visible rejection, or
/// "send unmetered and skip straight to the reply") the caller
/// returns directly.
#[cfg(any(feature = "vanilla", feature = "x402"))]
pub(crate) enum ChargeOutcome {
    /// No payment envelope: forward the request as-is.
    Unpriced,
    /// Pay this amount.
    Priced(u64),
}

/// Typed errors this module can raise, kept separate from `anyhow` so
/// a caller inspecting `reqwest_middleware::Error::Middleware`'s
/// inner value (via `downcast_ref`) sees a real type -- `anyhow` is
/// only ever the wire this crosses into `reqwest_middleware`'s own
/// trait signature, never the error's native shape.
#[cfg(any(feature = "vanilla", feature = "x402"))]
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("rejected: no cost known for {path} and the miss policy declined to proceed")]
    Rejected { path: String },
}

#[cfg(any(feature = "vanilla", feature = "x402"))]
pub(crate) fn charge_outcome(
    charge: crate::catalog::Charge,
    path: &str,
) -> Result<ChargeOutcome, Error> {
    use crate::catalog::Charge;
    match charge {
        // `policy` had its say and still declined: a caller concern (a
        // different policy, or a middleware layered in front of this
        // one), never a panic.
        Charge::Reject => Err(Error::Rejected {
            path: path.to_string(),
        }),
        Charge::Unpriced => Ok(ChargeOutcome::Unpriced),
        Charge::Priced(cost) => Ok(ChargeOutcome::Priced(cost)),
    }
}

/// What both middlewares share: the stamp behind a `Mutex` that is only ever held for a
/// short sync step, never across a send, and a `Notify` that wakes requests waiting for
/// an outstanding one to settle.
#[cfg(any(feature = "vanilla", feature = "x402"))]
pub(crate) struct Shared {
    stamp: std::sync::Mutex<crate::Stamp>,
    settled: tokio::sync::Notify,
}

/// An outstanding request's claim on the stamp. However it ends, it settles its ticket:
/// [`Pending::finish`] with the reply, or on drop (a transport error, an early return, a
/// future cancelled mid-flight) as unknown. Either way waiting requests are woken.
#[cfg(any(feature = "vanilla", feature = "x402"))]
pub(crate) struct Pending<'a> {
    shared: &'a Shared,
    ticket: crate::stamp::Ticket,
}

#[cfg(any(feature = "vanilla", feature = "x402"))]
impl Shared {
    pub(crate) fn new(stamp: crate::Stamp) -> Self {
        Self {
            stamp: std::sync::Mutex::new(stamp),
            settled: tokio::sync::Notify::new(),
        }
    }

    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, crate::Stamp> {
        self.stamp.lock().unwrap()
    }

    pub(crate) fn into_stamp(self) -> crate::Stamp {
        self.stamp.into_inner().unwrap()
    }

    /// Builds a request with `build` (one short sync step on the stamp), waiting for an
    /// outstanding request to settle for as long as the stamp says it must. Waiting is
    /// cancel safe: nothing is charged until `build` succeeds, and the `Pending` it hands
    /// back owns the ticket from that same step.
    pub(crate) async fn issue<T>(
        &self,
        mut build: impl FnMut(
            &mut crate::Stamp,
        ) -> Result<(crate::stamp::Ticket, T), crate::stamp::Wait>,
    ) -> (Pending<'_>, T) {
        loop {
            // Register for a wake-up before looking, so a settle between the look and
            // the wait is not lost.
            let mut notified = std::pin::pin!(self.settled.notified());
            notified.as_mut().enable();
            let attempt = {
                let mut stamp = self.lock();
                build(&mut stamp)
            };
            match attempt {
                Ok((ticket, value)) => {
                    let pending = Pending {
                        shared: self,
                        ticket,
                    };
                    return (pending, value);
                }
                Err(_) => notified.await,
            }
        }
    }
}

#[cfg(any(feature = "vanilla", feature = "x402"))]
impl Pending<'_> {
    /// Settles the ticket with the reply: `apply` is one short sync step on the stamp.
    pub(crate) fn finish<R>(
        self,
        apply: impl FnOnce(&mut crate::Stamp, crate::stamp::Ticket) -> R,
    ) -> R {
        // Dropping `self` afterwards settles whatever `apply` left outstanding (a reply
        // that was not a protocol reply) as unknown, and wakes the waiters.
        let mut stamp = self.shared.lock();
        apply(&mut stamp, self.ticket)
    }
}

#[cfg(any(feature = "vanilla", feature = "x402"))]
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        // Settling is idempotent, so this is a no-op after `finish`. A poisoned lock
        // still gets its ticket settled: leaking it would wedge every waiter.
        let mut stamp = self
            .shared
            .stamp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        stamp.settle_unknown(self.ticket);
        drop(stamp);
        self.shared.settled.notify_waiters();
    }
}

#[cfg(all(test, any(feature = "vanilla", feature = "x402")))]
mod tests {
    use std::time::Duration;

    use ed25519_dalek::SigningKey;
    use subbit_core::Tag;
    use tokio::time::timeout;

    use super::*;
    use crate::{Id, Stamp};

    fn shared(window: usize) -> Shared {
        let id = Id::new(SigningKey::from_bytes(&[1; 32]), Tag::from(b"t".to_vec()));
        let stamp = Stamp::new(id, subbit_core::Duration::from_secs(60))
            .with_max_in_flight(window)
            .unwrap();
        Shared::new(stamp)
    }

    fn issue(shared: &Shared, cost: u64) -> impl Future<Output = (Pending<'_>, ())> {
        shared.issue(move |s| s.try_request(cost).map(|(t, _)| (t, ())))
    }

    /// A request over the window waits, and is woken when the one in its way settles,
    /// here by being dropped without a reply (a transport error).
    #[tokio::test]
    async fn a_waiting_request_wakes_when_a_ticket_drops() {
        let shared = shared(1);
        let (first, ()) = issue(&shared, 10).await;
        let mut second = Box::pin(issue(&shared, 10));
        assert!(
            timeout(Duration::from_millis(50), &mut second)
                .await
                .is_err(),
            "must wait while the window is full"
        );
        assert_eq!(shared.lock().in_flight(), 1);
        drop(first);
        let (second, ()) = timeout(Duration::from_secs(5), &mut second)
            .await
            .expect("woken by the settle");
        assert!(shared.lock().needs_resync());
        drop(second);
        assert_eq!(shared.lock().in_flight(), 0);
    }

    /// A waiter whose future is dropped charged nothing, and leaks nothing.
    #[tokio::test]
    async fn a_cancelled_wait_leaves_no_ticket() {
        let shared = shared(1);
        let (first, ()) = issue(&shared, 10).await;
        let spent = shared.lock().spent();
        assert!(
            timeout(Duration::from_millis(30), issue(&shared, 10))
                .await
                .is_err()
        );
        assert_eq!(shared.lock().in_flight(), 1);
        assert_eq!(shared.lock().spent(), spent);
        drop(first);
        assert_eq!(shared.lock().in_flight(), 0);
    }

    /// A request that gets its reply settles it through `finish`, and wakes the waiter.
    #[tokio::test]
    async fn finishing_a_ticket_wakes_a_waiter() {
        let shared = shared(1);
        let (first, ()) = issue(&shared, 10).await;
        let waiter = issue(&shared, 10);
        let finisher = async {
            tokio::task::yield_now().await;
            first.finish(|stamp, ticket| {
                // Not a protocol reply: settles as unknown.
                stamp.settle_unknown(ticket)
            });
        };
        let ((second, ()), ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(waiter, finisher)
        })
        .await
        .expect("no deadlock");
        drop(second);
    }

    #[test]
    fn a_poisoned_lock_still_settles_the_ticket() {
        let shared = std::sync::Arc::new(shared(1));
        let mut stamp = shared.lock();
        let (ticket, _) = stamp.try_request(10).unwrap();
        drop(stamp);
        let pending = Pending {
            shared: &shared,
            ticket,
        };
        let s2 = shared.clone();
        let _ = std::thread::spawn(move || {
            let _g = s2.lock();
            panic!("poison");
        })
        .join();
        drop(pending);
        let stamp = shared
            .stamp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(stamp.in_flight(), 0);
    }
}
