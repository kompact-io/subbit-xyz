//! Subbit's native dialect: crate-root types re-exported unwrapped, plus HTTP statuses.

mod terms;
pub use terms::Terms;

mod request;
pub use request::Request;

mod response;
pub use response::Response;

mod status;
pub use status::{error_from_status, http_status};
