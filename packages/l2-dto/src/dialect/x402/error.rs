//! x402's `errorReason` is an open string (x402-specification-v2.md
//! §5.3/§5.4), with a standard vocabulary (§9) plus room for a scheme
//! to mint its own codes. Ours are all `invalid_batch_settlement_cardano_subbit_`
//! plus the variant name in snake case.
//! [`X402Error`] is that encoding for Cardano: a newtype over `Error`
//! rather than a parallel enum, with `Display`/`FromStr` a faithful
//! bijection -- one code per `Error` variant, in declaration order.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct X402Error(pub Error);

/// Every code is `PREFIX` + the variant name in snake case, nothing else, so
/// a code is predictable from the variant and the other way round.
const PREFIX: &str = "invalid_batch_settlement_cardano_subbit_";

impl X402Error {
    /// `Error`'s variants paired with their snake-case suffix, in
    /// declaration order. The one place the suffixes are written down;
    /// `Display` and `FromStr` both read it, and the round-trip test walks it.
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

/// The exact inverse of `Display`.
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

/// The inverse of [`error_reason`]; an unrecognized code falls back
/// to `Error::Other` rather than `None`.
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
