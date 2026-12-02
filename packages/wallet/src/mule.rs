//! Tx submission followed to resolution. [`Tracker`] is the sans-io core;
//! [`Mule`] drives it.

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
