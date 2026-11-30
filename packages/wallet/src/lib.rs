//! `subbit-wallet`: a `Wallet` trait, one implementor (`Embedded`: keys
//! supplied by the caller via `Store`, chain I/O via a `floe_client::Backend`),
//! and `mule`: a `Mule` decorator that tracks what a wallet submits and
//! follows it to resolution (landed, dead, timed out) with configurable retry
//! and backoff. The `Mule` watches inputs through a Floe `Backend` of its own;
//! sleeping between steps is the caller's, so it runs on tokio or in a browser.
//!
//! Any `Wallet` can be mule'd, so long as its `Error` implements `Classify`
//! (how that error reads as a submit rejection).

pub mod drive;
pub mod mule;
pub mod store;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod wallet;

pub use drive::{Note, Until, drive};
pub use mule::{
    Backoff, Clock, Event, InputStatus, Mule, Observation, Outcome, Policy, Resolution, Sleep,
    StepReport, Tracker,
};
pub use store::{Store, reveal_hex};
pub use wallet::embedded::{Embedded, credential_of, derive_address};
pub use wallet::witness::{self, decode_single_vkey_witness};
pub use wallet::{Classify, Wallet};
