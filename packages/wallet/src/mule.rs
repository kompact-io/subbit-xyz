//! The `Mule`: stubborn, persistent tx submission and failure handling.
//! Submits through a wallet and follows the tx to resolution.
//!
//! - [`Tracker`]: the sans-io core (what is in flight, what is due, what an
//!   observation resolves).
//! - [`Policy`]/[`Backoff`]: retry configuration, plain data.
//! - [`Mule`]: a `Wallet` decorator driving the above, watching inputs through
//!   a Floe `Backend` of its own.
//! - [`Clock`]: its monotonic time and how to sleep, supplied by the caller.

mod clock;
#[allow(clippy::module_inception)]
mod mule;
mod observe;
mod policy;
mod tracker;

pub use clock::{Clock, Sleep};
pub use mule::{Event, Mule, StepReport};
pub use observe::InputStatus;
pub use policy::{Backoff, Policy};
pub use tracker::{Observation, Outcome, Resolution, Tracker};
