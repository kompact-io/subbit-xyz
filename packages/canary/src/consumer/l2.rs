//! A consumer's L2 side: one spend loop driven by a `Behaviour`, wrapped in the guards
//! every behaviour shares. The loop records every outcome in a `Tally` and publishes it
//! after each one; nothing else about it is visible from outside.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use super::any_stamp::{AnyStamp, Dialect, SpendError};
use super::behaviour::{Action, Behaviour, Ctx};
use super::tally::{Reject, StopReason, Tally};

/// Run-wide knobs, the same for every consumer.
#[derive(Debug, Clone, Copy)]
pub struct Tuning {
    /// How long any rejected spend makes the loop wait, on top of whatever the behaviour
    /// asks. Without it a flat-out behaviour floods gate with 402s while `Open` is still
    /// clearing finality.
    pub reject_backoff: Duration,
    /// Consecutive counted failures before the loop gives up for good.
    pub failure_cap: u32,
}

/// What one rejection means for the loop.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// Retry later; something else (L1's `Add`, an `Open` still landing) resolves it, so
    /// it may take arbitrarily long and is never counted against the failure cap.
    Await,
    /// Retry later, but count it: expected to self-correct on the next attempt.
    Failure,
    Stop(StopReason),
}

/// The one place every rejection is matched by name.
fn classify(reject: Reject, ever_accepted: bool) -> Verdict {
    match reject {
        Reject::InsufficientFunds => Verdict::Await,
        Reject::NoChannel if ever_accepted => Verdict::Stop(StopReason::Completed),
        Reject::NoChannel => Verdict::Await,
        Reject::Inactive => Verdict::Stop(StopReason::Closed),
        Reject::MutualNotSupported => Verdict::Stop(StopReason::Unsupported),
        Reject::OldAuth
        | Reject::InvalidAuth
        | Reject::NoIou
        | Reject::OldIou
        | Reject::InvalidIou
        | Reject::RateLimited
        | Reject::Other
        | Reject::Transport => Verdict::Failure,
    }
}

/// One spend's result, with the stamp's own view of its funds as of that reply.
pub(crate) struct Outcome {
    pub result: Result<(), Reject>,
    pub committed: u64,
    pub spent: u64,
}

/// Runs `behaviour` until a guard stops it, or `closing` goes true (the consumer wants its
/// L1 `Close`): a request in flight finishes first, and its outcome is published. `publish`
/// sees the context after every outcome and, last, the reason the loop ended.
async fn run_loop<F, Fut>(
    mut spend: F,
    mut behaviour: Box<dyn Behaviour>,
    tuning: Tuning,
    amount_cutoff: Option<u64>,
    mut closing: watch::Receiver<bool>,
    publish: impl Fn(&Ctx, Option<StopReason>),
) where
    F: FnMut(char) -> Fut,
    Fut: Future<Output = Outcome>,
{
    let started = Instant::now();
    let mut ctx = Ctx {
        tally: Tally::default(),
        streak: 0,
        elapsed: Duration::ZERO,
    };
    let stop = loop {
        if *closing.borrow() {
            break StopReason::Closing;
        }
        ctx.elapsed = started.elapsed();
        if amount_cutoff.is_some_and(|cutoff| ctx.tally.spent >= cutoff) {
            break StopReason::Cutoff;
        }
        match behaviour.decide(&ctx) {
            Action::Wait(d) => sleep_unless_closing(d, &mut closing).await,
            Action::Spend(level) => {
                let outcome = spend(level).await;
                let ever_accepted = ctx.tally.ious > 0;
                ctx.tally
                    .record(outcome.result, outcome.committed, outcome.spent);
                publish(&ctx, None);
                let Err(reject) = outcome.result else {
                    ctx.streak = 0;
                    continue;
                };
                match classify(reject, ever_accepted) {
                    Verdict::Stop(reason) => break reason,
                    Verdict::Failure => {
                        ctx.streak += 1;
                        if ctx.streak >= tuning.failure_cap {
                            break StopReason::TooManyFailures;
                        }
                    }
                    Verdict::Await => {}
                }
                sleep_unless_closing(tuning.reject_backoff, &mut closing).await;
            }
        }
    };
    publish(&ctx, Some(stop));
}

/// Sleeps `d`, or until `closing` goes true.
async fn sleep_unless_closing(d: Duration, closing: &mut watch::Receiver<bool>) {
    tokio::select! {
        () = tokio::time::sleep(d) => {}
        _ = closing.wait_for(|c| *c) => {}
    }
}

#[derive(Default)]
struct Snapshot {
    tally: Tally,
    stopped: Option<StopReason>,
}

/// Everything needed to start the loop, held until the channel is seen.
struct Pending {
    behaviour: Box<dyn Behaviour>,
    tuning: Tuning,
    amount_cutoff: Option<u64>,
}

pub struct L2 {
    stamp: Arc<AnyStamp>,
    shared: Arc<Mutex<Snapshot>>,
    pending: Option<Pending>,
    closing: watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl L2 {
    /// Connects the stamp (the `/v1/terms` fetch) but spends nothing yet.
    pub async fn connect(
        seed: &[u8; 32],
        tag: &[u8],
        dialect: Dialect,
        provider_base_url: String,
        behaviour: Box<dyn Behaviour>,
        tuning: Tuning,
        amount_cutoff: Option<u64>,
    ) -> anyhow::Result<Self> {
        let stamp = AnyStamp::init(seed, tag, dialect, provider_base_url).await?;
        Ok(Self {
            stamp: Arc::new(stamp),
            shared: Arc::default(),
            pending: Some(Pending {
                behaviour,
                tuning,
                amount_cutoff,
            }),
            closing: watch::channel(false).0,
            task: None,
        })
    }

    /// Starts the spend loop. A no-op once started.
    pub fn start(&mut self) {
        let Some(p) = self.pending.take() else { return };
        let stamp = Arc::clone(&self.stamp);
        let shared = Arc::clone(&self.shared);
        let spend = move |level| {
            let stamp = Arc::clone(&stamp);
            async move {
                let result = stamp.spend(level).await.map_err(|e| match e {
                    SpendError::Protocol(core) => Reject::from(core),
                    SpendError::Other => Reject::Transport,
                });
                let (committed, spent) = stamp.funds();
                Outcome {
                    result,
                    committed,
                    spent,
                }
            }
        };
        let publish = move |ctx: &Ctx, stopped: Option<StopReason>| {
            let mut s = shared.lock().unwrap();
            s.tally = ctx.tally.clone();
            if stopped.is_some() {
                s.stopped = stopped;
            }
        };
        self.task = Some(tokio::spawn(run_loop(
            spend,
            p.behaviour,
            p.tuning,
            p.amount_cutoff,
            self.closing.subscribe(),
            publish,
        )));
    }

    /// Whether the loop was ever started.
    pub fn started(&self) -> bool {
        self.task.is_some()
    }

    /// Asks the loop to stop gracefully: the request in flight finishes and the final tally
    /// is published with `StopReason::Closing`. A no-op if it is not running (or already
    /// stopped), and idempotent.
    pub fn close(&self) {
        self.closing.send_replace(true);
    }

    /// Running now: started, not stopped, not asked to close.
    pub fn spending(&self) -> bool {
        self.started() && self.stopped().is_none() && !*self.closing.borrow()
    }

    pub fn kill(&self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }

    pub fn tally(&self) -> Tally {
        self.shared.lock().unwrap().tally.clone()
    }

    pub fn stopped(&self) -> Option<StopReason> {
        self.shared.lock().unwrap().stopped
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::consumer::behaviour::{Span, Spec};
    use rand::SeedableRng;

    const TUNING: Tuning = Tuning {
        reject_backoff: Duration::from_millis(30),
        failure_cap: 3,
    };

    fn flat_out() -> Box<dyn Behaviour> {
        Spec::Paced {
            every_ms: Span(0, 0),
        }
        .build(vec!['i'], rand::rngs::StdRng::seed_from_u64(1))
    }

    /// Runs the loop against scripted outcomes; returns the final tally and stop reason.
    async fn drive(
        script: Vec<Result<u64, Reject>>,
        tuning: Tuning,
        cutoff: Option<u64>,
    ) -> (Tally, Option<StopReason>, Duration) {
        drive_closing(script, tuning, cutoff, None).await
    }

    /// As `drive`, but the close signal goes up during the `close_during`th request (1-based),
    /// so that request is the one in flight when it arrives.
    async fn drive_closing(
        script: Vec<Result<u64, Reject>>,
        tuning: Tuning,
        cutoff: Option<u64>,
        close_during: Option<usize>,
    ) -> (Tally, Option<StopReason>, Duration) {
        let (close_tx, close_rx) = watch::channel(false);
        let calls = RefCell::new(0usize);
        let script = RefCell::new(script.into_iter());
        // The stamp's view: every accepted amount is committed and spent.
        let funds = RefCell::new((0u64, 0u64));
        let last = RefCell::new((Tally::default(), None));
        let t0 = Instant::now();
        run_loop(
            |_| {
                let next = script.borrow_mut().next().expect("script ran out");
                *calls.borrow_mut() += 1;
                if Some(*calls.borrow()) == close_during {
                    close_tx.send_replace(true);
                }
                let (committed, spent) = {
                    let mut f = funds.borrow_mut();
                    if let Ok(amount) = next {
                        f.1 += amount;
                        f.0 = f.1;
                    }
                    *f
                };
                async move {
                    Outcome {
                        result: next.map(|_| ()),
                        committed,
                        spent,
                    }
                }
            },
            flat_out(),
            tuning,
            cutoff,
            close_rx,
            |ctx, stopped| {
                let mut l = last.borrow_mut();
                l.0 = ctx.tally.clone();
                if stopped.is_some() {
                    l.1 = stopped;
                }
            },
        )
        .await;
        let (tally, stopped) = last.into_inner();
        (tally, stopped, t0.elapsed())
    }

    #[test]
    fn no_channel_awaits_before_first_acceptance_and_completes_after() {
        assert_eq!(classify(Reject::NoChannel, false), Verdict::Await);
        assert_eq!(
            classify(Reject::NoChannel, true),
            Verdict::Stop(StopReason::Completed)
        );
    }

    #[test]
    fn permanent_causes_stop_and_self_correcting_ones_count() {
        for ever in [false, true] {
            assert_eq!(
                classify(Reject::Inactive, ever),
                Verdict::Stop(StopReason::Closed)
            );
            assert_eq!(
                classify(Reject::MutualNotSupported, ever),
                Verdict::Stop(StopReason::Unsupported)
            );
            assert_eq!(classify(Reject::InsufficientFunds, ever), Verdict::Await);
            for r in [
                Reject::OldAuth,
                Reject::InvalidAuth,
                Reject::NoIou,
                Reject::OldIou,
                Reject::InvalidIou,
                Reject::RateLimited,
                Reject::Other,
                Reject::Transport,
            ] {
                assert_eq!(classify(r, ever), Verdict::Failure, "{r:?}");
            }
        }
    }

    #[tokio::test]
    async fn a_rejection_backs_off_even_when_flat_out() {
        // Two awaited rejections, then the channel closes: two backoffs must have elapsed.
        let (tally, stopped, took) = drive(
            vec![
                Err(Reject::NoChannel),
                Err(Reject::NoChannel),
                Err(Reject::Inactive),
            ],
            TUNING,
            None,
        )
        .await;
        assert_eq!(stopped, Some(StopReason::Closed));
        assert_eq!(tally.errors[&Reject::NoChannel], 2);
        assert!(took >= TUNING.reject_backoff * 2, "{took:?}");
    }

    #[tokio::test]
    async fn awaited_rejections_never_hit_the_failure_cap() {
        let mut script = vec![Err(Reject::NoChannel); 10];
        script.push(Err(Reject::Inactive));
        let tuning = Tuning {
            reject_backoff: Duration::ZERO,
            ..TUNING
        };
        let (_, stopped, _) = drive(script, tuning, None).await;
        assert_eq!(stopped, Some(StopReason::Closed));
    }

    #[tokio::test]
    async fn failures_stop_at_the_cap_and_a_success_resets_the_streak() {
        let tuning = Tuning {
            reject_backoff: Duration::ZERO,
            ..TUNING
        };
        let (_, stopped, _) = drive(
            vec![
                Err(Reject::OldIou),
                Err(Reject::OldIou),
                Ok(1),
                Err(Reject::OldIou),
                Err(Reject::OldIou),
                Err(Reject::OldIou),
            ],
            tuning,
            None,
        )
        .await;
        assert_eq!(stopped, Some(StopReason::TooManyFailures));
    }

    #[tokio::test]
    async fn the_amount_cutoff_stops_the_loop() {
        let (tally, stopped, _) = drive(vec![Ok(10), Ok(10), Ok(10)], TUNING, Some(20)).await;
        assert_eq!(stopped, Some(StopReason::Cutoff));
        assert_eq!((tally.ious, tally.spent), (2, 20));
    }

    #[tokio::test]
    async fn the_close_signal_stops_the_loop_after_the_request_in_flight() {
        // The signal arrives during request 3; its outcome is still recorded, and the
        // script has more in it (a 4th request would be a spend after Close).
        let (tally, stopped, _) = drive_closing(vec![Ok(10); 6], TUNING, None, Some(3)).await;
        assert_eq!(stopped, Some(StopReason::Closing));
        assert_eq!((tally.ious, tally.spent), (3, 30));
    }

    #[tokio::test]
    async fn the_close_signal_interrupts_a_backoff_wait() {
        let tuning = Tuning {
            reject_backoff: Duration::from_secs(60),
            ..TUNING
        };
        let (tally, stopped, took) =
            drive_closing(vec![Err(Reject::NoChannel)], tuning, None, Some(1)).await;
        assert_eq!(stopped, Some(StopReason::Closing));
        assert_eq!(tally.errors[&Reject::NoChannel], 1);
        assert!(took < Duration::from_secs(5), "{took:?}");
    }

    #[tokio::test]
    async fn no_channel_after_a_success_completes() {
        let (_, stopped, _) = drive(vec![Ok(1), Err(Reject::NoChannel)], TUNING, None).await;
        assert_eq!(stopped, Some(StopReason::Completed));
    }
}
