//! Cost resolution, shared by provider and consumer. `dto::Catalog` is inert
//! wire data; the top-level `Catalog` is the matchit resolver built from it.
//! What to do when nothing matches is the caller's problem.

pub mod dto;

mod catalog;
pub use catalog::{Catalog, CatalogError};
