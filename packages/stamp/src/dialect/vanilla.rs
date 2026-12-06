//! Vanilla wire framing: base64 CBOR in the `subbit` header; the gate side is
//! `subbit-gate`'s `dialect::vanilla`.
//!
//! Sequential callers use the un-suffixed fns: no tickets, a reply settles the oldest
//! outstanding request, a new request abandons any unanswered one. Pipelining callers
//! use `try_request` and the `*_for` fns, passing each [`Ticket`] back with its reply.

use subbit_core::base64::{from_base64, to_base64};
use subbit_l2_dto::{Error as CoreError, dialect::vanilla::Response};

use crate::Stamp;
use crate::stamp::{ReplyError, ResponseError, Ticket, Wait};

pub static HEADER: &str = "subbit";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("failed to decode response envelope")]
    Decode,
    #[error("server error: {0:?}")]
    Protocol(CoreError),
    #[error(transparent)]
    Core(#[from] ResponseError),
}

pub fn request(stamp: &mut Stamp, cost: u64) -> String {
    to_base64(&stamp.next_request(cost))
}

pub fn try_request(stamp: &mut Stamp, cost: u64) -> Result<(Ticket, String), Wait> {
    let (ticket, request) = stamp.try_request(cost)?;
    Ok((ticket, to_base64(&request)))
}

/// For the `subbit` header of a successful reply.
pub fn response(stamp: &mut Stamp, envelope: &str) -> Result<(), Error> {
    let ticket = stamp.oldest_ticket();
    response_for(stamp, ticket, envelope)
}

/// An undecodable reply settles the ticket as unknown.
pub fn response_for(
    stamp: &mut Stamp,
    ticket: Option<Ticket>,
    envelope: &str,
) -> Result<(), Error> {
    match from_base64::<Response>(envelope) {
        Ok(result) => apply(stamp, ticket, result),
        Err(_) => Err(undecodable(stamp, ticket)),
    }
}

/// For a raw CBOR envelope in the body of a failed reply.
pub fn response_bytes(stamp: &mut Stamp, bytes: &[u8]) -> Result<(), Error> {
    let ticket = stamp.oldest_ticket();
    response_bytes_for(stamp, ticket, bytes)
}

pub fn response_bytes_for(
    stamp: &mut Stamp,
    ticket: Option<Ticket>,
    bytes: &[u8],
) -> Result<(), Error> {
    match minicbor::decode::<Response>(bytes) {
        Ok(result) => apply(stamp, ticket, result),
        Err(_) => Err(undecodable(stamp, ticket)),
    }
}

/// An undecodable body (say a reverse proxy's error page) is classified off `status`
/// where it names a cause (`429` is `RateLimited`), else `Decode`.
pub fn response_failure(stamp: &mut Stamp, status: u16, bytes: &[u8]) -> Result<(), Error> {
    let ticket = stamp.oldest_ticket();
    response_failure_for(stamp, ticket, status, bytes)
}

/// An undecodable body settles the ticket as unknown, whatever `status` names.
pub fn response_failure_for(
    stamp: &mut Stamp,
    ticket: Option<Ticket>,
    status: u16,
    bytes: &[u8],
) -> Result<(), Error> {
    match response_bytes_for(stamp, ticket, bytes) {
        Err(Error::Decode) => Err(subbit_l2_dto::dialect::vanilla::error_from_status(status)
            .map_or(Error::Decode, Error::Protocol)),
        other => other,
    }
}

fn apply(stamp: &mut Stamp, ticket: Option<Ticket>, result: Response) -> Result<(), Error> {
    Ok(stamp.apply_reply_for(ticket, result)?)
}

fn undecodable(stamp: &mut Stamp, ticket: Option<Ticket>) -> Error {
    if let Some(ticket) = ticket {
        stamp.settle_unknown(ticket);
    }
    Error::Decode
}

impl From<ReplyError> for Error {
    fn from(e: ReplyError) -> Self {
        match e {
            ReplyError::Decode => Error::Decode,
            ReplyError::Protocol(err) => Error::Protocol(err),
            ReplyError::Core(e) => Error::Core(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::SigningKey;
    use subbit_core::{Duration, Tag};
    use subbit_l2_dto::{ChannelStatus, Status};

    use super::*;
    use crate::Id;

    fn stamp() -> Stamp {
        let account = Id::new(SigningKey::from_bytes(&[1u8; 32]), Tag::from(b"t".to_vec()));
        Stamp::new(account, Duration::from_secs(60))
    }

    fn status_for(stamp: &Stamp, amount: u64, spendable: Option<u64>) -> ChannelStatus {
        ChannelStatus {
            iou: stamp.id().iou(amount),
            spendable,
            uncommitted: None,
        }
    }

    #[test]
    fn request_produces_a_payload_the_server_can_decode() {
        let mut stamp = stamp();
        let envelope = request(&mut stamp, 50);
        let decoded: subbit_l2_dto::Request = subbit_core::base64::from_base64(&envelope).unwrap();
        assert!(matches!(
            decoded,
            subbit_l2_dto::Request::ById {
                commit: subbit_l2_dto::Commit::Iou(_),
                ..
            }
        ));
    }

    fn success(status: ChannelStatus) -> Response {
        Response {
            success: true,
            error: None,
            status: Status {
                channel: Some(status),
                mac: None,
            },
        }
    }

    #[test]
    fn response_applies_a_successful_status() {
        let mut stamp = stamp();
        let result = success(status_for(&stamp, 7_000, Some(3_000)));
        let envelope = subbit_core::base64::to_base64(&result);
        response(&mut stamp, &envelope).unwrap();
        assert_eq!(stamp.committed(), Some(7_000));
    }

    #[test]
    fn an_undecodable_429_is_rate_limited() {
        let mut stamp = stamp();
        let err = response_failure(&mut stamp, 429, b"slow down").unwrap_err();
        assert!(matches!(err, Error::Protocol(CoreError::RateLimited)));
        let err = response_failure(&mut stamp, 502, b"bad gateway").unwrap_err();
        assert!(matches!(err, Error::Decode));
    }

    #[test]
    fn response_bytes_applies_a_successful_status() {
        let mut stamp = stamp();
        let result = success(status_for(&stamp, 7_000, Some(3_000)));
        let bytes = minicbor::to_vec(&result).unwrap();
        response_bytes(&mut stamp, &bytes).unwrap();
        assert_eq!(stamp.committed(), Some(7_000));
    }

    #[test]
    fn response_resyncs_committed_from_an_old_iou_rejection() {
        // A rejection's status is adopted, so the next mint is not the same stale amount.
        let mut stamp = stamp();
        let result = Response {
            success: false,
            error: Some(CoreError::OldIou),
            status: Status {
                channel: Some(status_for(&stamp, 7_000, Some(3_000))),
                mac: None,
            },
        };
        let envelope = subbit_core::base64::to_base64(&result);
        let err = response(&mut stamp, &envelope).unwrap_err();
        assert!(matches!(err, Error::Protocol(CoreError::OldIou)));
        assert_eq!(stamp.committed(), Some(7_000));
    }

    #[test]
    fn response_rejects_garbage_as_a_decode_error() {
        let mut stamp = stamp();
        let err = response(&mut stamp, "not valid base64url cbor!!").unwrap_err();
        assert!(matches!(err, Error::Decode));
    }
}
