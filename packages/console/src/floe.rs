//! Floe wire-DTO -> `cardano_sdk` conversion now lives in `subbit-floe`
//! (shared with `subbit-claim`); re-exported so `crate::floe::*` paths hold.
//! Pure data conversions only, so this stays wasm32-buildable.

pub use subbit_floe::{to_input, to_input_output};
