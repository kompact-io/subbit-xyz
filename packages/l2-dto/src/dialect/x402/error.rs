//! x402's `errorReason` is an open string (v2 spec §5.3/§5.4, §9) that schemes may
//! extend. Ours are `PREFIX` + the `Error` variant in snake case, a bijection.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct X402Error(pub Error);

const PREFIX: &str = "invalid_batch_settlement_cardano_subbit_";

impl X402Error {
    /// The one place the suffixes are written down.
    const ALL: [(Error, &'static str); 11] = [
        (Error::Other, "other"),
        (Error::NoChannel, "no_channel"),
        (Error::Inactive, "inactive"),
        (Error::OldAuth, "old_auth"),
        (Error::InvalidAuth, "invalid_auth"),
        (Error::NoIou, "no_iou"),
        (Error::OldIou, "old_iou"),
        (Error::InvalidIou, "invalid_iou"),
        (Error::InsufficientFunds, "insufficient_funds"),
        (Error::RateLimited, "rate_limited"),
        (Error::MutualNotSupported, "mutual_not_supported"),
    ];
}

impl fmt::Display for X402Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (_, suffix) = Self::ALL
            .iter()
            .find(|(err, _)| *err == self.0)
            .expect("ALL covers every Error variant");
        write!(f, "{PREFIX}{suffix}")
    }
}

impl FromStr for X402Error {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let suffix = s.strip_prefix(PREFIX).ok_or(())?;
        Self::ALL
            .iter()
            .find(|(_, name)| *name == suffix)
            .map(|(err, _)| X402Error(*err))
            .ok_or(())
    }
}

impl Serialize for X402Error {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for X402Error {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse()
            .map_err(|()| serde::de::Error::custom(format!("unrecognized x402 error code: {s:?}")))
    }
}

pub fn error_reason(err: &Error) -> String {
    X402Error(*err).to_string()
}

/// An unrecognized code is `Error::Other`.
pub fn core_error(reason: &str) -> Error {
    reason
        .parse::<X402Error>()
        .map(|x| x.0)
        .unwrap_or(Error::Other)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Adding an `Error` variant is a compile error here until `ALL` covers it.
    #[test]
    fn all_covers_every_variant() {
        for err in X402Error::ALL.map(|(e, _)| e) {
            match err {
                Error::Other
                | Error::NoChannel
                | Error::Inactive
                | Error::OldAuth
                | Error::InvalidAuth
                | Error::NoIou
                | Error::OldIou
                | Error::InvalidIou
                | Error::InsufficientFunds
                | Error::RateLimited
                | Error::MutualNotSupported => {}
            }
        }
        assert_eq!(X402Error::ALL.len(), 11);
    }

    #[test]
    fn codes_are_prefix_plus_snake_case_variant() {
        assert_eq!(
            error_reason(&Error::OldIou),
            "invalid_batch_settlement_cardano_subbit_old_iou"
        );
        assert_eq!(core_error("insufficient_funds"), Error::Other);
    }

    #[test]
    fn every_error_round_trips_exactly_through_the_wire_string() {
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
            assert_eq!(core_error(&error_reason(&err)), err);
        }
    }
}
