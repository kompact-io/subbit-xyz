//! Sans-io. `Fsm` is the minimal trait the driver knows about -- it makes
//! no assumption about behaviour at all. `Paced` (in `paced.rs`) is
//! currently the only impl.

use std::time::Instant;

use subbit_l2_dto::Error as CoreError;

/// The outcome of one dispatch. `Accepted`'s amount is the observed delta in the
/// server-confirmed committed total (see `Agent::classified_spend`) -- never a value
/// this crate invents or echoes back itself.
///
/// One variant per `CoreError` cause, deliberately -- an impl decides *per cause*
/// whether to await, stop, or count a failure (see [`classify`]), so collapsing
/// causes into a catch-all here would hide exactly the distinctions it needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Accepted(u64),
    /// An `Add` landing fixes it; L1's job, not this agent's.
    InsufficientFunds,
    /// Gate observed the on-chain `Close`.
    Inactive,
    /// Gate has no such channel: not indexed yet (pre-`Open`), or gone (post-`End`).
    NoChannel,
    OldAuth,
    InvalidAuth,
    NoIou,
    OldIou,
    InvalidIou,
    RateLimited,
    /// Gate doesn't speak the dialect this agent does.
    MutualNotSupported,
    /// Gate's own unclassified rejection (`CoreError::Other`).
    Other,
    /// Never got a classifiable answer at all: transport failure, non-protocol HTTP
    /// status, undecodable body (`any_stamp::SpendError::Other`).
    Transport,
}

impl From<CoreError> for Event {
    fn from(err: CoreError) -> Self {
        match err {
            CoreError::InsufficientFunds => Event::InsufficientFunds,
            CoreError::Inactive => Event::Inactive,
            CoreError::NoChannel => Event::NoChannel,
            CoreError::OldAuth => Event::OldAuth,
            CoreError::InvalidAuth => Event::InvalidAuth,
            CoreError::NoIou => Event::NoIou,
            CoreError::OldIou => Event::OldIou,
            CoreError::InvalidIou => Event::InvalidIou,
            CoreError::RateLimited => Event::RateLimited,
            CoreError::MutualNotSupported => Event::MutualNotSupported,
            CoreError::Other => Event::Other,
        }
    }
}

/// Deliberately *not* one variant per rejection cause -- `NoChannel` and a
/// post-rejection backoff are different reasons to be waiting, but
/// identical in every way any impl acts on them. *Why* an agent is in `End`
/// is `Status::stop_reason`'s job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Waiting,
    Running,
    /// Terminal, sticky.
    End,
}

/// Why an agent isn't paying. Every variant but `Cutoff` is terminal (`Phase::End`);
/// `Cutoff` is a parked wave, revivable by `Fsm::next`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// A time/amount cutoff tripped. Not a failure, not terminal.
    Cutoff,
    /// `Inactive`: gate saw the on-chain `Close`.
    Closed,
    /// `NoChannel` *after* having been accepted at least once: the channel was live and
    /// now gate has no record of it, so it's been completed/swept under this agent.
    Completed,
    /// `MutualNotSupported`: a structural dialect mismatch no retry ever fixes.
    Unsupported,
    /// Too many consecutive retriable rejections that never actually self-corrected.
    TooManyFailures,
}

impl StopReason {
    pub fn is_terminal(self) -> bool {
        !matches!(self, StopReason::Cutoff)
    }
}

/// How an impl should react to one `Event`. The per-cause table lives in
/// [`classify`]; this is its output vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    Accepted(u64),
    /// Retry later. Doesn't count as a failure: something *else* (L1's `Add`) is
    /// expected to resolve it, and may legitimately take a long time to.
    Await,
    /// Retry later, but count it: this cause is documented as self-correcting on the
    /// agent's own next attempt (stamp resync, liveness refresh, x402 handshake), so a
    /// long unbroken run of them means it isn't actually self-correcting.
    Failure,
    Stop(StopReason),
}

/// The one place every `Event` cause is matched by name -- adding a `CoreError`
/// variant is a compile error here until someone decides what it means.
///
/// | event                                                   | verdict                      |
/// |---------------------------------------------------------|------------------------------|
/// | `Accepted`                                              | `Accepted`                   |
/// | `InsufficientFunds`                                     | `Await`                      |
/// | `NoChannel`, never accepted                             | `Await` (pre-`Open` lag)     |
/// | `NoChannel`, accepted before                            | `Stop(Completed)`            |
/// | `Inactive`                                              | `Stop(Closed)`               |
/// | `MutualNotSupported`                                    | `Stop(Unsupported)`          |
/// | `OldAuth` `InvalidAuth` `NoIou` `OldIou` `InvalidIou`   | `Failure`                    |
/// | `RateLimited` `Other` `Transport`                       | `Failure`                    |
pub(crate) fn classify(event: Event, ever_accepted: bool) -> Verdict {
    match event {
        Event::Accepted(amount) => Verdict::Accepted(amount),
        Event::InsufficientFunds => Verdict::Await,
        Event::NoChannel if ever_accepted => Verdict::Stop(StopReason::Completed),
        Event::NoChannel => Verdict::Await,
        Event::Inactive => Verdict::Stop(StopReason::Closed),
        Event::MutualNotSupported => Verdict::Stop(StopReason::Unsupported),
        Event::OldAuth
        | Event::InvalidAuth
        | Event::NoIou
        | Event::OldIou
        | Event::InvalidIou
        | Event::RateLimited
        | Event::Other
        | Event::Transport => Verdict::Failure,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Fire one spend request against this catalog route (e.g. `'i'` for
    /// `roman/i`) -- the FSM picks *which* route, never an amount; the
    /// cost is whatever the shared catalog (`crate::catalog`) declares for
    /// it, resolved independently by both sides. See `Event::Accepted`'s
    /// own doc.
    Pay(char),
    /// Call `poll` again no earlier than this instant.
    Wait(Instant),
    Stop,
}

/// What `Orchestrator` may read off a spawned agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub phase: Phase,
    /// `Some` whenever the agent's last `poll` was/will be `Action::Stop`; `None`
    /// while it's actively paying or backing off between attempts.
    pub stop_reason: Option<StopReason>,
    pub funds_total: u64,
    pub ious_total: u64,
    /// Every `handle_event` call, accepted or not. A liveness signal for whoever
    /// drives this: flat across polls while `stop_reason` is `None` means dispatches
    /// are being issued but nothing is ever coming back.
    pub events_total: u64,
}

/// Everything driven in this system implements this. `next()` defaults to
/// a no-op. It arrives independent of any dispatch, never through
/// `handle_event` -- see `paced.rs`'s own history for why.
pub trait Fsm {
    fn poll(&mut self, now: Instant) -> Action;
    fn handle_event(&mut self, event: Event);
    fn status(&self) -> Status;

    fn next(&mut self) {}
}

/// | from       | verdict             | to        |
/// |------------|---------------------|-----------|
/// | any        | `Stop(_)`           | `End`     |
/// | `Waiting`  | `Accepted`          | `Running` |
/// | `Running`  | `Await`             | `Waiting` |
/// | `End`      | *(anything)*        | `End`     |
///
/// Everything else not listed leaves the phase where it was.
pub(crate) fn transition(phase: Phase, verdict: Verdict) -> Phase {
    match (phase, verdict) {
        (_, Verdict::Stop(_)) | (Phase::End, _) => Phase::End,
        (Phase::Waiting, Verdict::Accepted(_)) => Phase::Running,
        (Phase::Running, Verdict::Await) => Phase::Waiting,
        (unchanged, _) => unchanged,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transition_moves_waiting_to_running_on_accepted() {
        assert_eq!(
            transition(Phase::Waiting, Verdict::Accepted(5)),
            Phase::Running
        );
    }

    #[test]
    fn transition_moves_running_to_waiting_on_await() {
        assert_eq!(transition(Phase::Running, Verdict::Await), Phase::Waiting);
    }

    #[test]
    fn transition_leaves_phase_alone_on_a_counted_failure() {
        assert_eq!(transition(Phase::Running, Verdict::Failure), Phase::Running);
        assert_eq!(transition(Phase::Waiting, Verdict::Failure), Phase::Waiting);
    }

    #[test]
    fn transition_to_end_on_stop_is_sticky() {
        for phase in [Phase::Waiting, Phase::Running, Phase::End] {
            assert_eq!(
                transition(phase, Verdict::Stop(StopReason::Closed)),
                Phase::End
            );
        }
        assert_eq!(transition(Phase::End, Verdict::Accepted(1)), Phase::End);
    }

    #[test]
    fn every_core_error_maps_to_its_own_event() {
        let cases = [
            (CoreError::InsufficientFunds, Event::InsufficientFunds),
            (CoreError::Inactive, Event::Inactive),
            (CoreError::NoChannel, Event::NoChannel),
            (CoreError::OldAuth, Event::OldAuth),
            (CoreError::InvalidAuth, Event::InvalidAuth),
            (CoreError::NoIou, Event::NoIou),
            (CoreError::OldIou, Event::OldIou),
            (CoreError::InvalidIou, Event::InvalidIou),
            (CoreError::RateLimited, Event::RateLimited),
            (CoreError::MutualNotSupported, Event::MutualNotSupported),
            (CoreError::Other, Event::Other),
        ];
        for (err, event) in cases {
            assert_eq!(Event::from(err), event);
        }
    }

    #[test]
    fn no_channel_awaits_before_first_acceptance_and_completes_after() {
        assert_eq!(classify(Event::NoChannel, false), Verdict::Await);
        assert_eq!(
            classify(Event::NoChannel, true),
            Verdict::Stop(StopReason::Completed)
        );
    }

    #[test]
    fn insufficient_funds_is_awaited_not_counted() {
        for ever_accepted in [false, true] {
            assert_eq!(
                classify(Event::InsufficientFunds, ever_accepted),
                Verdict::Await
            );
        }
    }

    #[test]
    fn permanent_causes_stop_regardless_of_history() {
        for ever_accepted in [false, true] {
            assert_eq!(
                classify(Event::Inactive, ever_accepted),
                Verdict::Stop(StopReason::Closed)
            );
            assert_eq!(
                classify(Event::MutualNotSupported, ever_accepted),
                Verdict::Stop(StopReason::Unsupported)
            );
        }
    }

    #[test]
    fn self_correcting_causes_are_counted_failures() {
        for event in [
            Event::OldAuth,
            Event::InvalidAuth,
            Event::NoIou,
            Event::OldIou,
            Event::InvalidIou,
            Event::RateLimited,
            Event::Other,
            Event::Transport,
        ] {
            assert_eq!(classify(event, true), Verdict::Failure, "{event:?}");
        }
    }

    #[test]
    fn only_cutoff_is_non_terminal() {
        assert!(!StopReason::Cutoff.is_terminal());
        for reason in [
            StopReason::Closed,
            StopReason::Completed,
            StopReason::Unsupported,
            StopReason::TooManyFailures,
        ] {
            assert!(reason.is_terminal(), "{reason:?}");
        }
    }
}
