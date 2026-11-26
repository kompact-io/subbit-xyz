//! Client for `subbit-index`'s `SearchChannels` API.
//!
//! - [`Follower`]: pure, runtime-agnostic incremental state (no I/O).
//! - [`Backend`]: the transport trait; [`http`] implements it over JSON
//!   and CBOR (reqwest on native, gloo-net on wasm32).
//! - [`sync`]: a thin async driver tying the two together. It never
//!   sleeps; the caller schedules ticks.

mod backend;
mod error;
mod follower;
mod sync;

pub use backend::Backend;
pub use error::{Error, Result};
pub use follower::{Applied, Delta, Follower};
pub use sync::{SyncReport, sync, sync_pages};

#[cfg(any(feature = "http-json", feature = "http-cbor"))]
pub mod http;

pub use subbit_index_dto_http as dto;

#[cfg(test)]
mod testutil;
