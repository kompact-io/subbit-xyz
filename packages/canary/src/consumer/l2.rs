//! A consumer's L2 side: one spend loop driven by a `Behaviour`, wrapped in the guards
//! every behaviour shares. The loop records every outcome in a `Tally` and publishes it
//! after each one; nothing else about it is visible from outside.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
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
    /// The stamp's `spent`: exact for a consumer with one request in flight, only an upper
    /// bound for a pipelined one (which reads `Flight`'s served costs instead).
    pub spent: u64,
    /// Requests the stamp had outstanding as this one ended, itself included: what actually
    /// overlapped, as opposed to what the loop issued.
    pub overlap: u64,
}

/// Whether the loop may issue another request.
#[derive(Debug, PartialEq, Eq)]
enum Room {
    Open,
    /// The window is full: wait for a request to end.
    Full,
    /// Spent plus what is in flight already reaches the cutoff. Nothing more is issued; if
    /// the in-flight requests all land the cutoff is met, and if some are rejected there is
    /// room again.
    Cutoff,
}

/// The requests the loop has issued and not yet seen end.
#[derive(Debug)]
struct Flight {
    window: usize,
    cutoff: Option<u64>,
    outstanding: usize,
    /// What the outstanding requests would cost if every one were served.
    cost: u64,
}

impl Flight {
    fn new(window: usize, cutoff: Option<u64>) -> Self {
        Self {
            window: window.max(1),
            cutoff,
            outstanding: 0,
            cost: 0,
        }
    }

    /// `spent` is what the consumer has had served so far.
    fn room(&self, spent: u64) -> Room {
        if self
            .cutoff
            .is_some_and(|cutoff| spent.saturating_add(self.cost) >= cutoff)
        {
            Room::Cutoff
        } else if self.outstanding >= self.window {
            Room::Full
        } else {
            Room::Open
        }
    }

    fn issued(&mut self, cost: u64) {
        self.outstanding += 1;
        self.cost += cost;
    }

    fn ended(&mut self, cost: u64) {
        self.outstanding -= 1;
        self.cost -= cost;
    }
}

/// Runs `behaviour` until a guard stops it, or `closing` goes true (the consumer wants its
/// L1 `Close`). It keeps up to `window` spends in flight: each `Spend` the behaviour decides
/// issues one request, and a `Wait` delays the next issue, never one in flight. Once a guard
/// fires, or `closing` does, nothing more is issued and the requests in flight finish, each
/// outcome recorded and published, before the loop ends. `publish` sees the context after
/// every outcome and, last, the reason the loop ended; the first reason to fire is the one
/// reported.
///
/// Outcomes are handled in completion order. `window == 1` is the plain one-at-a-time loop.
#[allow(clippy::too_many_arguments)]
async fn run_loop<F, Fut>(
    mut spend: F,
    cost_of: impl Fn(char) -> u64,
    window: usize,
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
    let mut flight = Flight::new(window, amount_cutoff);
    let mut running = FuturesUnordered::new();
    let mut stop: Option<StopReason> = None;
    // No request is issued before this: a behaviour's `Wait`, or a rejection's backoff.
    let mut not_before = tokio::time::Instant::now();
    let reason = loop {
        if stop.is_none() && *closing.borrow() {
            stop = Some(StopReason::Closing);
        }
        ctx.elapsed = started.elapsed();
        let room = flight.room(ctx.tally.spent);
        if stop.is_none() && room == Room::Cutoff && flight.outstanding == 0 {
            stop = Some(StopReason::Cutoff);
        }
        if let Some(reason) = stop
            && running.is_empty()
        {
            break reason;
        }
        let may_issue = stop.is_none() && room == Room::Open;
        let now = tokio::time::Instant::now();
        if may_issue && now >= not_before {
            match behaviour.decide(&ctx) {
                Action::Wait(d) => not_before = now + d,
                Action::Spend(level) => {
                    let cost = cost_of(level);
                    flight.issued(cost);
                    ctx.tally.observe_in_flight(flight.outstanding as u64);
                    let request = spend(level);
                    running.push(async move { (cost, request.await) });
                }
            }
            continue;
        }
        tokio::select! {
            Some((cost, outcome)) = running.next(), if !running.is_empty() => {
                flight.ended(cost);
                let ever_accepted = ctx.tally.ious > 0;
                if window > 1 {
                    ctx.tally.record_served(outcome.result, outcome.committed, cost);
                } else {
                    ctx.tally.record(outcome.result, outcome.committed, outcome.spent);
                }
                ctx.tally.observe_in_flight(outcome.overlap);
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
    stopped: Option<StopReason>,
}

/// Everything needed to start the loop, held until the channel is seen.
struct Pending {
    behaviour: Box<dyn Behaviour>,
    tuning: Tuning,
    amount_cutoff: Option<u64>,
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
        amount_cutoff: Option<u64>,
        window: usize,
    ) -> anyhow::Result<Self> {
        let stamp = AnyStamp::init(seed, tag, dialect, provider_base_url, window).await?;
        Ok(Self {
            stamp: Arc::new(stamp),
            shared: Arc::default(),
            pending: Some(Pending {
                behaviour,
                tuning,
                amount_cutoff,
                window,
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
            p.amount_cutoff,
            self.closing.subscribe(),
            publish,
        )));
    }

    /// Whether the loop was ever started.
    pub fn started(&self) -> bool {
        self.task.is_some()
    }

    /// Asks the loop to stop gracefully: the requests in flight finish and the final tally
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
mod pipelined;

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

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
                        overlap: 1,
                    }
                }
            },
            |_| 1,
            1,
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

    /// What a pipelined run did, beyond its tally.
    struct Run {
        tally: Tally,
        stopped: Option<StopReason>,
        /// The most requests actually pending at once.
        max_active: usize,
        /// When each request was issued, from the start.
        issued_at: Vec<Duration>,
    }

    /// Runs a flat-out loop with `window`, `delay_ms` and the result `script` giving what the
    /// `n`th request does (1-based; past the script it is served after 1ms). A request costs 1.
    /// `close_after`, if set, raises the close signal that long after the start.
    async fn drive_window(
        window: usize,
        cutoff: Option<u64>,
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
            cutoff,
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

    #[test]
    fn flight_stops_issuing_at_the_window_and_at_the_cutoff() {
        let mut f = Flight::new(3, Some(10));
        assert_eq!(f.room(0), Room::Open);
        f.issued(2);
        f.issued(2);
        assert_eq!(f.room(0), Room::Open);
        f.issued(2);
        assert_eq!(f.room(0), Room::Full);
        f.ended(2);
        assert_eq!(f.room(0), Room::Open);
        // Spent 4, 4 more in flight: 8 < 10, still room; one more request reaches 10.
        assert_eq!(f.room(4), Room::Open);
        f.issued(2);
        assert_eq!(f.room(4), Room::Cutoff);
        // A rejection frees what it had in flight: back under the cutoff.
        f.ended(2);
        assert_eq!(f.room(4), Room::Open);
        // No cutoff, no Cutoff.
        assert_eq!(Flight::new(1, None).room(u64::MAX), Room::Open);
    }

    #[tokio::test]
    async fn a_window_keeps_that_many_requests_in_flight_and_the_cutoff_never_overshoots() {
        let run = drive_window(4, Some(40), TUNING, |_| (20, Ok(())), None).await;
        assert_eq!(run.stopped, Some(StopReason::Cutoff));
        assert_eq!(run.max_active, 4);
        assert_eq!(run.tally.peak_in_flight, 4);
        // In flight counts toward the cutoff: exactly 40 were issued, none beyond.
        assert_eq!((run.tally.ious, run.tally.spent), (40, 40));
    }

    #[tokio::test]
    async fn a_window_of_one_is_one_at_a_time() {
        let run = drive_window(
            1,
            None,
            TUNING,
            |n| (2, if n < 5 { Ok(()) } else { Err(Reject::Inactive) }),
            None,
        )
        .await;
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
            Some(6),
            tuning,
            |n| match n {
                1 => (5, Err(Reject::NoChannel)),
                2 | 3 => (60, Ok(())),
                _ => (1, Ok(())),
            },
            None,
        )
        .await;
        assert_eq!(run.stopped, Some(StopReason::Cutoff));
        assert_eq!(run.tally.errors[&Reject::NoChannel], 1);
        // The slow ones completed and were counted, plus the later ones; the rejected
        // request no longer counts toward the cutoff, so one more was issued for it.
        assert_eq!(run.tally.ious, 6);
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
        let run = drive_window(3, None, tuning, |_| (5, Err(Reject::OldIou)), None).await;
        assert_eq!(run.stopped, Some(StopReason::TooManyFailures));
        assert!(run.tally.errors[&Reject::OldIou] >= 3);
        assert_eq!(
            run.tally.errors[&Reject::OldIou],
            run.issued_at.len() as u64
        );
        // The fast failure and the slow success: the success lands last and resets the streak,
        // so two fast failures then a late success never reach a cap of 3 ...
        let run = drive_window(
            3,
            Some(6),
            tuning,
            |n| match n {
                1 | 2 => (5, Err(Reject::OldIou)),
                3 => (30, Ok(())),
                _ => (1, Ok(())),
            },
            None,
        )
        .await;
        assert_eq!(run.stopped, Some(StopReason::Cutoff));
    }

    #[tokio::test]
    async fn the_first_stop_wins_and_the_rest_in_flight_are_still_counted() {
        let tuning = Tuning {
            reject_backoff: Duration::ZERO,
            ..TUNING
        };
        let run = drive_window(
            4,
            None,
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
        let run = drive_window(
            4,
            None,
            TUNING,
            |_| (60, Ok(())),
            Some(Duration::from_millis(20)),
        )
        .await;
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
