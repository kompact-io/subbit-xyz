//! UI skins over `Ctx`: each parses its own input, does its own host I/O and
//! renders. `cli` is feature-gated; `wasm` is gated by `target_arch` since it
//! only compiles for wasm32.

#[cfg(feature = "cli")]
pub mod cli;

#[cfg(target_arch = "wasm32")]
pub mod wasm;
