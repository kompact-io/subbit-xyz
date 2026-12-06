//! Vanilla's HTTP status per [`Error`], so proxies and logs can tell failures apart
//! without decoding the CBOR body, which stays the source of truth. x402 deliberately
//! answers every payment failure with 402.

use crate::Error;

pub fn http_status(err: Error) -> u16 {
    match err {
        Error::Other => 500,
        Error::NoChannel => 404,
        Error::Inactive => 403,
        Error::OldAuth | Error::InvalidAuth => 401,
        Error::NoIou | Error::InsufficientFunds => 402,
        Error::OldIou => 409,
        Error::InvalidIou => 400,
        Error::RateLimited => 429,
        Error::MutualNotSupported => 501,
    }
}

/// Best-effort inverse for an undecodable body (say a proxy's error page): only
/// unambiguous statuses map.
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
