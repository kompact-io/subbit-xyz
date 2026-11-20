//! Vanilla's HTTP status for a failed reply: one code per [`Error`], so a
//! client, a reverse proxy or a log reader can tell what went wrong without
//! decoding the CBOR body (which still carries the full typed envelope, and
//! stays the source of truth). x402 deliberately has no such mapping: it
//! answers every payment failure with a 402, see `dialect::x402`.

use crate::Error;

/// The HTTP status code vanilla sends for a failed reply carrying `err`.
pub fn http_status(err: Error) -> u16 {
    match err {
        // Gate-side failure we can't classify further.
        Error::Other => 500,
        // No such channel (yet, or any more).
        Error::NoChannel => 404,
        // Channel closed: refused, and it won't come back.
        Error::Inactive => 403,
        // Missing/expired/bad liveness proof.
        Error::OldAuth | Error::InvalidAuth => 401,
        // Payment is needed and not (yet) sufficient: the one genuine 402s.
        Error::NoIou | Error::InsufficientFunds => 402,
        // Amount no longer newer than what's committed: state conflict.
        Error::OldIou => 409,
        // Bad signature.
        Error::InvalidIou => 400,
        Error::RateLimited => 429,
        Error::MutualNotSupported => 501,
    }
}

/// Best-effort inverse for a reply whose body didn't decode (a proxy's own
/// error page, say). Only statuses that name a cause unambiguously on their
/// own are recovered; the rest are `None`.
pub fn error_from_status(status: u16) -> Option<Error> {
    match status {
        429 => Some(Error::RateLimited),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limited_is_429_and_round_trips() {
        assert_eq!(http_status(Error::RateLimited), 429);
        assert_eq!(error_from_status(429), Some(Error::RateLimited));
    }

    #[test]
    fn every_error_is_a_failure_status() {
        for err in [
            Error::Other,
            Error::NoChannel,
            Error::Inactive,
            Error::OldAuth,
            Error::InvalidAuth,
            Error::NoIou,
            Error::OldIou,
            Error::InvalidIou,
            Error::InsufficientFunds,
            Error::RateLimited,
            Error::MutualNotSupported,
        ] {
            assert!((400..600).contains(&http_status(err)), "{err:?}");
        }
    }
}
