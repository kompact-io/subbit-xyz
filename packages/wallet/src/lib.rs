//! `Wallet` trait with one implementor (`Embedded`), and the `Mule` decorator
//! that follows submissions to resolution. Any `Wallet` whose `Error: Classify`
//! can be mule'd.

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
pub use store::Store;
#[cfg(feature = "serde")]
pub use store::reveal_hex;
pub use wallet::embedded::{Embedded, credential_of, derive_address};
pub use wallet::witness::{self, decode_single_vkey_witness};
pub use wallet::{Classify, Wallet};
