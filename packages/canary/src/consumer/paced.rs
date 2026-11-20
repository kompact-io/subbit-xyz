//! Our only behaviour so far: connectivity/totals, plus the same catalog route hit
//! every `pace` (`pace = Duration::ZERO` is the "firehose" case -- not a separate mode,
//! just this field's zero), plus an optional cutoff that stops a wave, resumable a
//! limited number of times via `next()`.
//!
//! No functions-as-config here -- hardcoded constants only (no variable
//! increment, no randomness). If/when a persona needs either, that's the
//! point to revisit this, not to pre-build it now.

use std::time::{Duration, Instant};

use super::fsm::{Action, Event, Fsm, Phase, Status, StopReason, Verdict, classify, transition};

/// Default for `Paced::reject_backoff` (see `with_reject_backoff`); what every test
/// and a `Paced::new` without the builder gets. The run-wide value comes from
/// `config::Config::reject_backoff_secs`, same default.
pub const REJECT_BACKOFF: Duration = Duration::from_secs(5);

/// A time-based cutoff: either a budget measured from when the current
/// wave started, or a fixed wall-clock deadline.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // variants are exercised by tests; production only uses a subset
pub enum TimeCutoff {
    Relative(Duration),
    Absolute(Instant),
}

/// Same shape as `TimeCutoff`, for the amount spent instead.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // see `TimeCutoff`
pub enum AmountCutoff {
    Relative(u64),
    Absolute(u64),
}

pub struct Paced {
    phase: Phase,
    /// `Some` while this agent is (or is about to be) returning `Action::Stop` -- a
    /// terminal reason once `phase == End`, or `Cutoff` while a wave is parked.
    /// Cleared by the restart `next()` arms. See `Status::stop_reason`.
    stop_reason: Option<StopReason>,
    funds_total: u64,
    ious_total: u64,
    events_total: u64,

    /// Unbroken run of `Verdict::Failure` events (see `fsm::classify`'s table for
    /// what counts). Reset to 0 by `Accepted`; untouched by `Await`.
    consecutive_failures: u32,
    /// `None` = never give up on failures (every test, and the default here).
    failure_cap: Option<u32>,

    /// The one catalog route this agent always pays -- see `Action::Pay`'s own doc.
    level: char,
    pace: Duration,
    /// How long a rejected request makes this agent wait before trying again --
    /// applied on top of whatever `due_at` `pace` already set, never instead of it.
    /// Independent of `pace` itself: at `pace = Duration::ZERO` (every persona by
    /// default) there's otherwise nothing to stop a rejected request from being
    /// retried on the very next `poll`, which is what a preprod run showed as a
    /// sustained ~2.8k req/s flood of 402s against `subbit-gate` while a channel's
    /// `Open` was still clearing `finality_depth` -- see `canary-results.md`.
    reject_backoff: Duration,
    due_at: Option<Instant>,
    /// The `now` most recently handed to `poll` -- `handle_event` has no `now` of its
    /// own (see `Fsm::handle_event`'s signature), so a rejection's backoff is measured
    /// from here instead.
    last_poll_at: Instant,

    time_cutoff: Option<TimeCutoff>,
    amount_cutoff: Option<AmountCutoff>,
    /// Baseline the `Relative` cutoffs are measured against. Moved
    /// forward by `next()` -- that's the whole mechanism for "resumable."
    wave_started_at: Instant,
    wave_start_funds: u64,
    /// Set by `next()`, consumed by the following `poll` (which is when
    /// `now` is actually available to become the new `wave_started_at`).
    pending_restart: bool,
    /// How many more times `next()` may revive a cutoff-stopped wave.
    /// Once it hits 0, `next()` is a permanent no-op and the cutoff, once
    /// tripped, stays tripped forever.
    restarts_left: u32,
}

impl Paced {
    pub fn new(now: Instant, level: char, pace: Duration, restarts: u32) -> Self {
        Self {
            phase: Phase::Waiting,
            stop_reason: None,
            funds_total: 0,
            ious_total: 0,
            events_total: 0,
            consecutive_failures: 0,
            failure_cap: None,
            level,
            pace,
            reject_backoff: REJECT_BACKOFF,
            due_at: None,
            last_poll_at: now,
            time_cutoff: None,
            amount_cutoff: None,
            wave_started_at: now,
            wave_start_funds: 0,
            pending_restart: false,
            restarts_left: restarts,
        }
    }

    #[cfg(test)]
    pub fn with_time_cutoff(mut self, cutoff: TimeCutoff) -> Self {
        self.time_cutoff = Some(cutoff);
        self
    }

    pub fn with_amount_cutoff(mut self, cutoff: AmountCutoff) -> Self {
        self.amount_cutoff = Some(cutoff);
        self
    }

    /// Overrides the post-rejection backoff (default `REJECT_BACKOFF`).
    pub fn with_reject_backoff(mut self, backoff: Duration) -> Self {
        self.reject_backoff = backoff;
        self
    }

    /// Stop for good (`StopReason::TooManyFailures`) once this many `Verdict::Failure`
    /// events arrive with no `Accepted` in between. At `reject_backoff` spacing, `cap`
    /// is also roughly how many multiples of that the agent tolerates being wedged.
    pub fn with_failure_cap(mut self, cap: u32) -> Self {
        self.failure_cap = Some(cap);
        self
    }

    fn stop(&mut self, reason: StopReason) {
        self.stop_reason = Some(reason);
        self.phase = Phase::End;
    }

    /// `reject_backoff` from the last `poll`, never pulling an existing `due_at` in.
    fn back_off(&mut self) {
        let backoff_due = self.last_poll_at + self.reject_backoff;
        self.due_at = Some(match self.due_at {
            Some(due) => due.max(backoff_due),
            None => backoff_due,
        });
    }

    /// OR across whichever cutoffs are set -- whichever is reached first
    /// stops the wave. No AND support: that's not a case we have yet.
    fn cutoff_reached(&self, now: Instant) -> bool {
        let time_hit = match self.time_cutoff {
            Some(TimeCutoff::Relative(budget)) => now >= self.wave_started_at + budget,
            Some(TimeCutoff::Absolute(deadline)) => now >= deadline,
            None => false,
        };
        let amount_hit = match self.amount_cutoff {
            Some(AmountCutoff::Relative(budget)) => {
                self.funds_total - self.wave_start_funds >= budget
            }
            Some(AmountCutoff::Absolute(threshold)) => self.funds_total >= threshold,
            None => false,
        };
        time_hit || amount_hit
    }
}

impl Fsm for Paced {
    fn poll(&mut self, now: Instant) -> Action {
        self.last_poll_at = now;
        if self.pending_restart {
            self.wave_started_at = now;
            self.wave_start_funds = self.funds_total;
            self.due_at = None;
            self.pending_restart = false;
            // Only a parked wave is revivable; a terminal reason stays put.
            if self.stop_reason == Some(StopReason::Cutoff) {
                self.stop_reason = None;
            }
        }
        if self.phase == Phase::End {
            return Action::Stop;
        }
        if self.cutoff_reached(now) {
            self.stop_reason = Some(StopReason::Cutoff);
            return Action::Stop;
        }
        match self.due_at {
            Some(due) if now < due => Action::Wait(due),
            _ => {
                if !self.pace.is_zero() {
                    self.due_at = Some(now + self.pace);
                }
                Action::Pay(self.level)
            }
        }
    }

    /// The per-cause decision itself is `fsm::classify`'s; this only acts on it.
    fn handle_event(&mut self, event: Event) {
        self.events_total = self.events_total.saturating_add(1);
        let verdict = classify(event, self.ious_total > 0);
        match verdict {
            Verdict::Accepted(amount) => {
                self.funds_total = self.funds_total.saturating_add(amount);
                self.ious_total = self.ious_total.saturating_add(1);
                self.consecutive_failures = 0;
            }
            // Retriable, but not for free: back off so a channel that isn't
            // spendable yet (pre-`Open`-finality, or an `Add` still landing) doesn't
            // get hammered on every next `poll` -- the only thing that otherwise
            // stops that at `pace = Duration::ZERO` is a cutoff, which most personas
            // don't set. Not counted: resolving it is L1's job, on L1's schedule.
            Verdict::Await => self.back_off(),
            // Same backoff, but counted: these are documented as self-correcting on
            // *this agent's* own next attempt (stamp resync-on-rejection, liveness
            // refresh; x402's legitimate challenge/response never reaches here at
            // all, it's absorbed inside `AnyStamp::spend`'s retry-once logic). An
            // unbroken run of them past `failure_cap` means they aren't actually
            // self-correcting, and retrying forever only hides that.
            Verdict::Failure => {
                self.back_off();
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                if self
                    .failure_cap
                    .is_some_and(|cap| self.consecutive_failures >= cap)
                {
                    self.stop(StopReason::TooManyFailures);
                    return;
                }
            }
            Verdict::Stop(reason) => {
                self.stop(reason);
                return;
            }
        }
        self.phase = transition(self.phase, verdict);
    }

    fn status(&self) -> Status {
        Status {
            phase: self.phase,
            stop_reason: self.stop_reason,
            funds_total: self.funds_total,
            ious_total: self.ious_total,
            events_total: self.events_total,
        }
    }

    fn next(&mut self) {
        if self.restarts_left > 0 {
            self.restarts_left -= 1;
            self.pending_restart = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consumer::driver::drive;

    /// Every test drives against this one fixed route; `respond` below echoes a fixed
    /// test amount (`10`) on acceptance, entirely decoupled from `level` itself -- the
    /// amount is never derived from the level, same as the `Agent` (see
    /// `fsm::Event::Accepted`'s own doc).
    const LEVEL: char = 'i';
    fn respond(_level: char) -> Event {
        Event::Accepted(10)
    }

    #[test]
    fn pace_zero_is_the_firehose_case_poll_never_waits() {
        let t0 = Instant::now();
        let mut f = Paced::new(t0, LEVEL, Duration::ZERO, 0);
        let (pays, _) = drive(&mut f, t0, respond, 9);
        assert_eq!(pays, 9);
        assert_eq!(f.status().funds_total, 90);
    }

    #[test]
    fn a_rejection_backs_off_even_at_pace_zero() {
        let t0 = Instant::now();
        let mut f = Paced::new(t0, LEVEL, Duration::ZERO, 0);
        assert_eq!(f.poll(t0), Action::Pay(LEVEL));
        f.handle_event(Event::InsufficientFunds);
        // Unlike a `pace`-driven `Wait`, this one isn't optional: at `pace =
        // Duration::ZERO` there's nothing else that would ever stop an immediate
        // retry on the very next `poll`.
        assert_eq!(f.poll(t0), Action::Wait(t0 + REJECT_BACKOFF));
        assert_eq!(f.poll(t0 + REJECT_BACKOFF), Action::Pay(LEVEL));
    }

    #[test]
    fn a_counted_failure_backs_off_even_at_pace_zero() {
        // Mirrors `a_rejection_backs_off_even_at_pace_zero`, but for the
        // `Verdict::Failure` causes -- the regression test for the
        // firehose-throughput bug: these used to fall through to a no-op, so an
        // agent retrying a stale `OldIou` spend at `pace = Duration::ZERO` would
        // spin at full speed forever instead of backing off.
        for event in [
            Event::OldIou,
            Event::RateLimited,
            Event::Other,
            Event::Transport,
        ] {
            let t0 = Instant::now();
            let mut f = Paced::new(t0, LEVEL, Duration::ZERO, 0);
            assert_eq!(f.poll(t0), Action::Pay(LEVEL));
            f.handle_event(event);
            assert_eq!(f.poll(t0), Action::Wait(t0 + REJECT_BACKOFF), "{event:?}");
            assert_eq!(f.poll(t0 + REJECT_BACKOFF), Action::Pay(LEVEL), "{event:?}");
            assert_eq!(f.status().stop_reason, None);
        }
    }

    #[test]
    fn reject_backoff_is_overridable() {
        let t0 = Instant::now();
        let backoff = Duration::from_millis(1);
        let mut f = Paced::new(t0, LEVEL, Duration::ZERO, 0).with_reject_backoff(backoff);
        assert_eq!(f.poll(t0), Action::Pay(LEVEL));
        f.handle_event(Event::InsufficientFunds);
        assert_eq!(f.poll(t0), Action::Wait(t0 + backoff));
    }

    #[test]
    fn failures_stop_for_good_at_the_cap_and_accepted_resets_the_count() {
        let t0 = Instant::now();
        let mut f = Paced::new(t0, LEVEL, Duration::ZERO, 5).with_failure_cap(3);
        f.handle_event(Event::OldIou);
        f.handle_event(Event::OldIou);
        f.handle_event(Event::Accepted(10)); // resets: the run above never reached 3
        f.handle_event(Event::OldIou);
        f.handle_event(Event::OldIou);
        assert_eq!(f.status().phase, Phase::Running);
        assert_eq!(f.status().stop_reason, None);
        f.handle_event(Event::Transport); // third in a row
        assert_eq!(f.status().phase, Phase::End);
        assert_eq!(f.status().stop_reason, Some(StopReason::TooManyFailures));
        assert_eq!(f.poll(t0), Action::Stop);
        f.next();
        assert_eq!(f.poll(t0), Action::Stop); // terminal, not a revivable cutoff
    }

    #[test]
    fn insufficient_funds_never_counts_toward_the_cap() {
        let t0 = Instant::now();
        let mut f = Paced::new(t0, LEVEL, Duration::ZERO, 0).with_failure_cap(1);
        for _ in 0..10 {
            f.handle_event(Event::InsufficientFunds);
        }
        assert_eq!(f.status().phase, Phase::Waiting);
        assert_eq!(f.status().stop_reason, None);
    }

    #[test]
    fn no_channel_awaits_before_first_acceptance_then_means_completed() {
        let t0 = Instant::now();
        let mut f = Paced::new(t0, LEVEL, Duration::ZERO, 5);
        f.handle_event(Event::NoChannel); // pre-`Open` indexing lag
        assert_eq!(f.status().phase, Phase::Waiting);
        assert_eq!(f.poll(t0 + REJECT_BACKOFF), Action::Pay(LEVEL));
        f.handle_event(Event::Accepted(10));
        f.handle_event(Event::NoChannel); // channel was live, now gone
        assert_eq!(f.status().phase, Phase::End);
        assert_eq!(f.status().stop_reason, Some(StopReason::Completed));
        assert_eq!(f.poll(t0), Action::Stop);
    }

    #[test]
    fn mutual_not_supported_stops_immediately() {
        let t0 = Instant::now();
        let mut f = Paced::new(t0, LEVEL, Duration::ZERO, 5);
        f.handle_event(Event::MutualNotSupported);
        assert_eq!(f.status().stop_reason, Some(StopReason::Unsupported));
        assert_eq!(f.poll(t0), Action::Stop);
    }

    #[test]
    fn a_parked_cutoff_reports_as_such_and_clears_on_restart() {
        let t0 = Instant::now();
        let mut f =
            Paced::new(t0, LEVEL, Duration::ZERO, 1).with_amount_cutoff(AmountCutoff::Relative(10));
        assert_eq!(f.poll(t0), Action::Pay(LEVEL));
        f.handle_event(Event::Accepted(10));
        assert_eq!(f.poll(t0), Action::Stop);
        assert_eq!(f.status().phase, Phase::Running);
        assert_eq!(f.status().stop_reason, Some(StopReason::Cutoff));
        f.next();
        assert_eq!(f.poll(t0), Action::Pay(LEVEL));
        assert_eq!(f.status().stop_reason, None);
    }

    #[test]
    fn a_rejection_backoff_never_shortens_an_already_longer_pace_wait() {
        let t0 = Instant::now();
        let pace = REJECT_BACKOFF * 4;
        let mut f = Paced::new(t0, LEVEL, pace, 0);
        assert_eq!(f.poll(t0), Action::Pay(LEVEL));
        // `poll` already staged `due_at = t0 + pace` for the next dispatch (`pace`
        // governs spacing between attempts regardless of outcome); a rejection must
        // not pull that back in to the shorter backoff.
        f.handle_event(Event::NoChannel);
        assert_eq!(f.poll(t0), Action::Wait(t0 + pace));
    }

    #[test]
    fn a_positive_pace_alternates_wait_and_pay() {
        let t0 = Instant::now();
        let pace = Duration::from_millis(5);
        let mut f = Paced::new(t0, LEVEL, pace, 0);
        // 5 driver steps = Pay, Wait, Pay, Wait, Pay -- 3 pays, 2 waits.
        let (pays, now) = drive(&mut f, t0, respond, 5);
        assert_eq!(pays, 3);
        assert_eq!(f.status().funds_total, 30);
        assert_eq!(now, t0 + pace * 2);
    }

    #[test]
    fn a_relative_amount_cutoff_stops_the_wave() {
        let t0 = Instant::now();
        let mut f =
            Paced::new(t0, LEVEL, Duration::ZERO, 0).with_amount_cutoff(AmountCutoff::Relative(25));
        let (pays, _) = drive(&mut f, t0, respond, 10);
        assert_eq!(pays, 3); // 10, 10, 10 -- cutoff checked before paying, not clamped
        assert_eq!(f.status().funds_total, 30);
    }

    #[test]
    fn an_absolute_time_cutoff_stops_the_wave() {
        let t0 = Instant::now();
        let deadline = t0 + Duration::from_millis(1);
        let mut f = Paced::new(t0, LEVEL, Duration::ZERO, 0)
            .with_time_cutoff(TimeCutoff::Absolute(deadline));
        assert_eq!(f.poll(t0), Action::Pay(LEVEL));
        f.handle_event(Event::Accepted(10));
        assert_eq!(f.poll(deadline), Action::Stop);
    }

    #[test]
    fn a_relative_time_cutoff_stops_the_wave_after_a_budget_elapses() {
        let t0 = Instant::now();
        let budget = Duration::from_millis(10);
        let mut f =
            Paced::new(t0, LEVEL, Duration::ZERO, 0).with_time_cutoff(TimeCutoff::Relative(budget));
        assert_eq!(f.poll(t0), Action::Pay(LEVEL));
        f.handle_event(Event::Accepted(10));
        assert_eq!(f.poll(t0 + budget), Action::Stop);
    }

    #[test]
    fn an_absolute_amount_cutoff_stops_the_wave_at_the_lifetime_total() {
        let t0 = Instant::now();
        let mut f =
            Paced::new(t0, LEVEL, Duration::ZERO, 0).with_amount_cutoff(AmountCutoff::Absolute(20));
        let (pays, _) = drive(&mut f, t0, respond, 10);
        assert_eq!(pays, 2);
        assert_eq!(f.status().funds_total, 20);
    }

    #[test]
    fn next_is_a_no_op_with_zero_restarts() {
        let t0 = Instant::now();
        let mut f =
            Paced::new(t0, LEVEL, Duration::ZERO, 0).with_amount_cutoff(AmountCutoff::Relative(10));
        assert_eq!(f.poll(t0), Action::Pay(LEVEL));
        f.handle_event(Event::Accepted(10));
        assert_eq!(f.poll(t0), Action::Stop);
        f.next();
        assert_eq!(f.poll(t0), Action::Stop); // no restarts left, stays stopped
    }

    #[test]
    fn next_restarts_a_cutoff_wave_up_to_the_allowed_count() {
        let t0 = Instant::now();
        let mut f =
            Paced::new(t0, LEVEL, Duration::ZERO, 2).with_amount_cutoff(AmountCutoff::Relative(10));

        // Wave 1.
        assert_eq!(f.poll(t0), Action::Pay(LEVEL));
        f.handle_event(Event::Accepted(10));
        assert_eq!(f.poll(t0), Action::Stop);

        // Restart 1 of 2.
        f.next();
        assert_eq!(f.poll(t0), Action::Pay(LEVEL));
        f.handle_event(Event::Accepted(10));
        assert_eq!(f.status().funds_total, 20); // lifetime total keeps accumulating
        assert_eq!(f.poll(t0), Action::Stop);

        // Restart 2 of 2.
        f.next();
        assert_eq!(f.poll(t0), Action::Pay(LEVEL));
        f.handle_event(Event::Accepted(10));
        assert_eq!(f.poll(t0), Action::Stop);

        // Restarts exhausted: next() is now permanently a no-op.
        f.next();
        assert_eq!(f.poll(t0), Action::Stop);
    }

    #[test]
    fn inactive_stops_permanently_regardless_of_restarts_left() {
        let t0 = Instant::now();
        let mut f = Paced::new(t0, LEVEL, Duration::ZERO, 5);
        f.handle_event(Event::Inactive);
        assert_eq!(f.poll(t0), Action::Stop);
        f.next();
        assert_eq!(f.poll(t0), Action::Stop);
    }
}
