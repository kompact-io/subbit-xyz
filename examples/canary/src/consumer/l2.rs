//! A consumer's L2 side: one spend loop driven by a `Behaviour`, wrapped in shared guards.
//! Every outcome is recorded in a `Tally` and published.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use tokio::sync::watch;

use super::any_stamp::{AnyStamp, Dialect, SpendError};
use super::behaviour::{Action, Behaviour, Ctx};
use super::tally::{Reject, StopReason, Tally};

#[derive(Debug, Clone, Copy)]
pub struct Tuning {
    pub reject_backoff: Duration,
    pub failure_cap: u32,
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// Resolved elsewhere (L1's `Add`, an `Open` landing): may take arbitrarily long, so never
    /// counted against the failure cap.
    Await,
    /// Counted: expected to self-correct on the next attempt.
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

/// With the stamp's own view of its funds as of that reply.
pub(crate) struct Outcome {
    pub result: Result<(), Reject>,
    pub committed: u64,
    /// The stamp's `spent`: exact for a consumer with one request in flight, only an upper
    /// bound for a pipelined one (which sums its served costs instead).
    pub spent: u64,
    /// Outstanding at the stamp as this one ended, itself included: actual overlap, not what
    /// the loop issued.
    pub overlap: u64,
}

/// Runs until a guard fires or `closing` goes true (the consumer wants its L1 `Close`),
/// keeping up to `window` spends in flight; a `Wait` delays the next issue, never one in
/// flight. Once stopping, nothing more is issued and in-flight requests finish, each recorded
/// and published. `publish` sees the context after every outcome and, last, the first stop
/// reason to fire. Outcomes are handled in completion order.
#[allow(clippy::too_many_arguments)]
async fn run_loop<F, Fut>(
    mut spend: F,
    cost_of: impl Fn(char) -> u64,
    window: usize,
    mut behaviour: Box<dyn Behaviour>,
    tuning: Tuning,
    mut closing: watch::Receiver<bool>,
    publish: impl Fn(&Ctx, Option<StopReason>),
) where
    F: FnMut(char) -> Fut,
    Fut: Future<Output = Outcome>,
{
    let window = window.max(1);
    let started = Instant::now();
    let mut ctx = Ctx {
        tally: Tally::default(),
        streak: 0,
        spending_for: Duration::ZERO,
        insufficient_funds: false,
    };
    let mut running = FuturesUnordered::new();
    let mut stop: Option<StopReason> = None;
    // No request is issued before this: a behaviour's `Wait`, or a rejection's backoff.
    let mut not_before = tokio::time::Instant::now();
    let reason = loop {
        if stop.is_none() && *closing.borrow() {
            stop = Some(StopReason::Closing);
        }
        ctx.spending_for = started.elapsed();
        if let Some(reason) = stop
            && running.is_empty()
        {
            break reason;
        }
        let may_issue = stop.is_none() && running.len() < window;
        let now = tokio::time::Instant::now();
        if may_issue && now >= not_before {
            match behaviour.decide(&ctx) {
                Action::Wait(d) => not_before = now + d,
                Action::Spend(level) => {
                    let cost = cost_of(level);
                    let request = spend(level);
                    running.push(async move { (cost, request.await) });
                    ctx.tally.observe_in_flight(running.len() as u64);
                }
            }
            continue;
        }
        tokio::select! {
            Some((cost, outcome)) = running.next(), if !running.is_empty() => {
                let ever_accepted = ctx.tally.ious > 0;
                if window > 1 {
                    ctx.tally.record_served(outcome.result, outcome.committed, cost);
                } else {
                    ctx.tally.record(outcome.result, outcome.committed, outcome.spent);
                }
                ctx.tally.observe_in_flight(outcome.overlap);
                ctx.insufficient_funds = outcome.result == Err(Reject::InsufficientFunds);
                publish(&ctx, None);
                let Err(reject) = outcome.result else {
                    ctx.streak = 0;
                    continue;
                };
                match classify(reject, ever_accepted) {
                    Verdict::Stop(reason) => {
                        stop.get_or_insert(reason);
                    }
                    Verdict::Failure => {
                        ctx.streak += 1;
                        if ctx.streak >= tuning.failure_cap {
                            stop.get_or_insert(StopReason::TooManyFailures);
                        }
                    }
                    Verdict::Await => {}
                }
                // Pauses issuing only; whatever is in flight carries on.
                not_before = not_before.max(tokio::time::Instant::now() + tuning.reject_backoff);
            }
            () = tokio::time::sleep_until(not_before), if may_issue => {}
            _ = closing.wait_for(|c| *c), if stop.is_none() => {}
        }
    };
    publish(&ctx, Some(reason));
}

#[derive(Default)]
struct Snapshot {
    tally: Tally,
    insufficient_funds: bool,
    stopped: Option<StopReason>,
}

/// Everything needed to start the loop, held until the channel is seen.
struct Pending {
    behaviour: Box<dyn Behaviour>,
    tuning: Tuning,
    window: usize,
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
    #[allow(clippy::too_many_arguments)]
    pub async fn connect(
        seed: &[u8; 32],
        tag: &[u8],
        dialect: Dialect,
        provider_base_url: String,
        behaviour: Box<dyn Behaviour>,
        tuning: Tuning,
        window: usize,
    ) -> anyhow::Result<Self> {
        let stamp = AnyStamp::init(seed, tag, dialect, provider_base_url, window).await?;
        Ok(Self {
            stamp: Arc::new(stamp),
            shared: Arc::default(),
            pending: Some(Pending {
                behaviour,
                tuning,
                window,
            }),
            closing: watch::channel(false).0,
            task: None,
        })
    }

    /// No-op once started.
    pub fn start(&mut self) {
        let Some(p) = self.pending.take() else { return };
        let stamp = Arc::clone(&self.stamp);
        let shared = Arc::clone(&self.shared);
        let costs = Arc::clone(&stamp);
        let spend = move |level| {
            let stamp = Arc::clone(&stamp);
            async move {
                let result = stamp.spend(level).await.map_err(|e| match e {
                    SpendError::Protocol(core) => Reject::from(core),
                    SpendError::Other => Reject::Transport,
                });
                let cache = stamp.cache();
                Outcome {
                    result,
                    committed: cache.committed().unwrap_or(0),
                    spent: cache.spent(),
                    // This request has settled, so it is no longer in the cache.
                    overlap: cache.in_flight().len() as u64 + 1,
                }
            }
        };
        let publish = move |ctx: &Ctx, stopped: Option<StopReason>| {
            let mut s = shared.lock().unwrap();
            s.tally = ctx.tally.clone();
            s.insufficient_funds = ctx.insufficient_funds;
            if stopped.is_some() {
                s.stopped = stopped;
            }
        };
        self.task = Some(tokio::spawn(run_loop(
            spend,
            move |level| costs.cost(level),
            p.window,
            p.behaviour,
            p.tuning,
            self.closing.subscribe(),
            publish,
        )));
    }

    pub fn started(&self) -> bool {
        self.task.is_some()
    }

    /// Graceful: in-flight requests finish and the final tally is published with
    /// `StopReason::Closing`. Idempotent; no-op when not running.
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

    /// The latest outcome was `InsufficientFunds`: a fact for L1, which tops up or closes.
    pub fn insufficient_funds(&self) -> bool {
        self.shared.lock().unwrap().insufficient_funds
    }
}

#[cfg(test)]
mod pipelined;

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use super::*;
    use crate::consumer::behaviour::{Span, Spec, only};
    use rand::SeedableRng;

    const TUNING: Tuning = Tuning {
        reject_backoff: Duration::from_millis(30),
        failure_cap: 3,
    };

    fn flat_out() -> Box<dyn Behaviour> {
        Spec::Paced {
            every_ms: Span::fixed(0),
        }
        .build(&only('i'), rand::rngs::StdRng::seed_from_u64(1))
    }

    struct Driven {
        tally: Tally,
        stopped: Option<StopReason>,
        took: Duration,
        /// `insufficient_funds` as published after each outcome.
        insufficient: Vec<bool>,
    }

    async fn drive(script: Vec<Result<u64, Reject>>, tuning: Tuning) -> Driven {
        drive_closing(script, tuning, None).await
    }

    /// As `drive`, but the close signal goes up during the `close_during`th request (1-based),
    /// so that request is the one in flight when it arrives.
    async fn drive_closing(
        script: Vec<Result<u64, Reject>>,
        tuning: Tuning,
        close_during: Option<usize>,
    ) -> Driven {
        let (close_tx, close_rx) = watch::channel(false);
        let calls = RefCell::new(0usize);
        let script = RefCell::new(script.into_iter());
        // The stamp's view: every accepted amount is committed and spent.
        let funds = RefCell::new((0u64, 0u64));
        let last = RefCell::new((Tally::default(), None));
        let insufficient = RefCell::new(Vec::new());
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
                        overlap: 1,
                    }
                }
            },
            |_| 1,
            1,
            flat_out(),
            tuning,
            close_rx,
            |ctx, stopped| {
                let mut l = last.borrow_mut();
                l.0 = ctx.tally.clone();
                if stopped.is_some() {
                    l.1 = stopped;
                } else {
                    insufficient.borrow_mut().push(ctx.insufficient_funds);
                }
            },
        )
        .await;
        let (tally, stopped) = last.into_inner();
        Driven {
            tally,
            stopped,
            took: t0.elapsed(),
            insufficient: insufficient.into_inner(),
        }
    }

    struct Run {
        tally: Tally,
        stopped: Option<StopReason>,
        max_active: usize,
        issued_at: Vec<Duration>,
    }

    /// Runs a flat-out loop with `window`, the `script` giving what the `n`th request does
    /// (1-based): its delay in ms and its result. A request costs 1. `close_after`, if set,
    /// raises the close signal that long after the start.
    async fn drive_window(
        window: usize,
        tuning: Tuning,
        script: impl Fn(usize) -> (u64, Result<(), Reject>),
        close_after: Option<Duration>,
    ) -> Run {
        let (close_tx, close_rx) = watch::channel(false);
        let calls = Cell::new(0usize);
        let active = Rc::new(Cell::new(0usize));
        let max_active = Rc::new(Cell::new(0usize));
        let issued_at = RefCell::new(Vec::new());
        let last = RefCell::new((Tally::default(), None));
        let t0 = Instant::now();
        let looped = run_loop(
            |_| {
                calls.set(calls.get() + 1);
                issued_at.borrow_mut().push(t0.elapsed());
                let (ms, result) = script(calls.get());
                let (active, max_active) = (Rc::clone(&active), Rc::clone(&max_active));
                active.set(active.get() + 1);
                max_active.set(max_active.get().max(active.get()));
                async move {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    active.set(active.get() - 1);
                    Outcome {
                        result,
                        committed: 0,
                        // Deliberately wrong: a pipelined loop must not trust it.
                        spent: u64::MAX,
                        overlap: 1,
                    }
                }
            },
            |_| 1,
            window,
            flat_out(),
            tuning,
            close_rx,
            |ctx, stopped| {
                let mut l = last.borrow_mut();
                l.0 = ctx.tally.clone();
                if stopped.is_some() {
                    l.1 = stopped;
                }
            },
        );
        let closer = async {
            if let Some(after) = close_after {
                tokio::time::sleep(after).await;
                close_tx.send_replace(true);
            }
        };
        tokio::join!(looped, closer);
        let (tally, stopped) = last.into_inner();
        Run {
            tally,
            stopped,
            max_active: max_active.get(),
            issued_at: issued_at.into_inner(),
        }
    }

    /// Served up to the `n`th request, `Inactive` after: the channel closes under the loop.
    fn served_until(n: usize, ms: u64) -> impl Fn(usize) -> (u64, Result<(), Reject>) {
        move |i| {
            (
                ms,
                if i <= n {
                    Ok(())
                } else {
                    Err(Reject::Inactive)
                },
            )
        }
    }

    #[tokio::test]
    async fn a_window_keeps_that_many_requests_in_flight() {
        let run = drive_window(4, TUNING, served_until(40, 20), None).await;
        assert_eq!(run.stopped, Some(StopReason::Closed));
        assert_eq!(run.max_active, 4);
        assert_eq!(run.tally.peak_in_flight, 4);
        assert_eq!((run.tally.ious, run.tally.spent), (40, 40));
    }

    #[tokio::test]
    async fn a_window_of_one_is_one_at_a_time() {
        let run = drive_window(1, TUNING, served_until(4, 2), None).await;
        assert_eq!(run.stopped, Some(StopReason::Closed));
        assert_eq!(run.max_active, 1);
        assert_eq!(run.tally.peak_in_flight, 1);
        assert_eq!(run.tally.ious, 4);
    }

    #[tokio::test]
    async fn a_rejection_pauses_issuing_but_not_the_requests_in_flight() {
        let tuning = Tuning {
            reject_backoff: Duration::from_millis(200),
            ..TUNING
        };
        // Request 1 is rejected quickly; 2 and 3 are slow and still served.
        let run = drive_window(
            3,
            tuning,
            |n| match n {
                1 => (5, Err(Reject::NoChannel)),
                2 | 3 => (60, Ok(())),
                4..=6 => (1, Ok(())),
                _ => (1, Err(Reject::Inactive)),
            },
            None,
        )
        .await;
        assert_eq!(run.stopped, Some(StopReason::Closed));
        assert_eq!(run.tally.errors[&Reject::NoChannel], 1);
        assert_eq!(run.tally.ious, 5);
        // Three went out at once; the fourth waited out the backoff after the rejection.
        assert!(run.issued_at[2] < Duration::from_millis(50));
        assert!(
            run.issued_at[3] >= Duration::from_millis(150),
            "{:?}",
            run.issued_at
        );
    }

    #[tokio::test]
    async fn failures_count_in_completion_order_and_a_success_resets() {
        let tuning = Tuning {
            reject_backoff: Duration::ZERO,
            ..TUNING
        };
        // Failures all counted as they complete; the cap stops further issuing, and every
        // request already issued is still recorded.
        let run = drive_window(3, tuning, |_| (5, Err(Reject::OldIou)), None).await;
        assert_eq!(run.stopped, Some(StopReason::TooManyFailures));
        assert!(run.tally.errors[&Reject::OldIou] >= 3);
        assert_eq!(
            run.tally.errors[&Reject::OldIou],
            run.issued_at.len() as u64
        );
        // Two fast failures, then successes: a cap of 3 is never reached.
        let run = drive_window(
            3,
            tuning,
            |n| match n {
                1 | 2 => (5, Err(Reject::OldIou)),
                3 => (30, Ok(())),
                4..=6 => (1, Ok(())),
                _ => (1, Err(Reject::Inactive)),
            },
            None,
        )
        .await;
        assert_eq!(run.stopped, Some(StopReason::Closed));
    }

    #[tokio::test]
    async fn the_first_stop_wins_and_the_rest_in_flight_are_still_counted() {
        let tuning = Tuning {
            reject_backoff: Duration::ZERO,
            ..TUNING
        };
        let run = drive_window(
            4,
            tuning,
            |n| match n {
                1 => (5, Err(Reject::Inactive)),
                _ => (40, Ok(())),
            },
            None,
        )
        .await;
        assert_eq!(run.stopped, Some(StopReason::Closed));
        assert_eq!((run.tally.ious, run.tally.spent), (3, 3));
        assert_eq!(run.issued_at.len(), 4, "nothing issued after the stop");
    }

    #[tokio::test]
    async fn close_lets_every_request_in_flight_finish() {
        let run = drive_window(4, TUNING, |_| (60, Ok(())), Some(Duration::from_millis(20))).await;
        assert_eq!(run.stopped, Some(StopReason::Closing));
        assert_eq!(run.issued_at.len(), 4);
        assert_eq!((run.tally.ious, run.tally.spent), (4, 4));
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
        let run = drive(
            vec![
                Err(Reject::NoChannel),
                Err(Reject::NoChannel),
                Err(Reject::Inactive),
            ],
            TUNING,
        )
        .await;
        assert_eq!(run.stopped, Some(StopReason::Closed));
        assert_eq!(run.tally.errors[&Reject::NoChannel], 2);
        assert!(run.took >= TUNING.reject_backoff * 2, "{:?}", run.took);
    }

    #[tokio::test]
    async fn awaited_rejections_never_hit_the_failure_cap() {
        let mut script = vec![Err(Reject::NoChannel); 5];
        script.extend(vec![Err(Reject::InsufficientFunds); 5]);
        script.push(Err(Reject::Inactive));
        let tuning = Tuning {
            reject_backoff: Duration::ZERO,
            ..TUNING
        };
        assert_eq!(
            drive(script, tuning).await.stopped,
            Some(StopReason::Closed)
        );
    }

    /// The loop never ends itself for lack of funds: it reports the latest outcome and keeps
    /// trying, so an `Add` landing lets it carry on.
    #[tokio::test]
    async fn insufficient_funds_is_published_until_a_spend_is_served() {
        let tuning = Tuning {
            reject_backoff: Duration::ZERO,
            ..TUNING
        };
        let run = drive(
            vec![
                Ok(1),
                Err(Reject::InsufficientFunds),
                Err(Reject::InsufficientFunds),
                Ok(1),
                Err(Reject::Inactive),
            ],
            tuning,
        )
        .await;
        assert_eq!(run.insufficient, vec![false, true, true, false, false]);
        assert_eq!(run.stopped, Some(StopReason::Closed));
        assert_eq!(run.tally.ious, 2);
    }

    #[tokio::test]
    async fn failures_stop_at_the_cap_and_a_success_resets_the_streak() {
        let tuning = Tuning {
            reject_backoff: Duration::ZERO,
            ..TUNING
        };
        let run = drive(
            vec![
                Err(Reject::OldIou),
                Err(Reject::OldIou),
                Ok(1),
                Err(Reject::OldIou),
                Err(Reject::OldIou),
                Err(Reject::OldIou),
            ],
            tuning,
        )
        .await;
        assert_eq!(run.stopped, Some(StopReason::TooManyFailures));
    }

    #[tokio::test]
    async fn the_close_signal_stops_the_loop_after_the_request_in_flight() {
        // The signal arrives during request 3; its outcome is still recorded, and the
        // script has more in it (a 4th request would be a spend after Close).
        let run = drive_closing(vec![Ok(10); 6], TUNING, Some(3)).await;
        assert_eq!(run.stopped, Some(StopReason::Closing));
        assert_eq!((run.tally.ious, run.tally.spent), (3, 30));
    }

    #[tokio::test]
    async fn the_close_signal_interrupts_a_backoff_wait() {
        let tuning = Tuning {
            reject_backoff: Duration::from_secs(60),
            ..TUNING
        };
        let run = drive_closing(vec![Err(Reject::NoChannel)], tuning, Some(1)).await;
        assert_eq!(run.stopped, Some(StopReason::Closing));
        assert_eq!(run.tally.errors[&Reject::NoChannel], 1);
        assert!(run.took < Duration::from_secs(5), "{:?}", run.took);
    }

    #[tokio::test]
    async fn no_channel_after_a_success_completes() {
        let run = drive(vec![Ok(1), Err(Reject::NoChannel)], TUNING).await;
        assert_eq!(run.stopped, Some(StopReason::Completed));
    }
}
