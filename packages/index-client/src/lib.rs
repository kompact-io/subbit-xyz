//! Client for `subbit-index`'s `SearchChannels` API.
//!
//! - [`Follower`]: incremental state, no I/O.
//! - [`Backend`]: transport; [`http`] implements it (JSON/CBOR, native/wasm32).
//! - [`sync`]: async driver over the two. Never sleeps; the caller schedules ticks.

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
