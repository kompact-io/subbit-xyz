//! L2 wire types shared by both dialects, plus the feature-gated dialects.
//! Wire shapes only: the compiled `subbit_cost::Catalog` is deliberately not re-exported.

pub use subbit_cost::dto::{Bytes, Catalog, Cost, PerKib, ResourceInfo};

mod channel_id;
pub use channel_id::ChannelId;

mod channel_status;
pub use channel_status::ChannelStatus;

mod mutual;
pub use mutual::Mutual;

mod output_ref;
pub use output_ref::OutputRef;

mod pop_mac_ttl;
pub use pop_mac_ttl::{KeyTagTtl, MacTtl, PopMacTtl, PopTtl};

mod request;
pub use request::{Commit, Request};

mod response;
pub use response::{Response, Status};

mod error;
pub use error::Error;

mod network;
pub use network::{Network, UnknownNetwork};

pub use subbit_core::Asset;

mod terms;
pub use terms::{Terms, WELL_KNOWN_PATH};

pub mod dialect;
