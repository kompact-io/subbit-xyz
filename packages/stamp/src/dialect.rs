//! One feature-gated wire adapter per dialect over the same `Stamp`, mirroring
//! `subbit-gate`'s `dialect::{vanilla,x402}`. Dialects never reach into each other.

#[cfg(feature = "vanilla")]
pub mod vanilla;
#[cfg(feature = "x402")]
pub mod x402;
