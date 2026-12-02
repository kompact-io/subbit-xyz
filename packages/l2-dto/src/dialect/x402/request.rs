use super::require::SubbitAccept;
use super::spec;

/// x402's name for the wrapped request.
pub type Payload = crate::Request;

pub type Request = spec::PaymentPayload<SubbitAccept, Payload>;
