//! Vanilla's wire framing: `subbit-core`'s own base64 CBOR
//! convention, carried in the `subbit` header. The provider-side
//! equivalent of this module is `subbit-gate`'s `dialect::vanilla`.
//!
//! Two ways to drive it. A caller with one request outstanding at a time ([`request`],
//! [`response`], [`response_bytes`], [`response_failure`]) never names a ticket: a reply
//! settles the oldest outstanding request, and a new request abandons any that never got
//! one. A pipelining caller ([`try_request`], [`response_for`], ...) carries the
//! [`Ticket`] of each request and hands it back with its reply.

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

/// Base64 request envelope committing `stamp`'s next claim. Send it
/// yourself (native reqwest, JS fetch, ...); hand the reply to
/// [`response`]/[`response_bytes`].
///
/// For a caller with one request outstanding at a time: any request still outstanding
/// is settled as unknown first (see [`Stamp::settle_unknown`]).
pub fn request(stamp: &mut Stamp, cost: u64) -> String {
    to_base64(&stamp.next_request(cost))
}

/// As [`request`], for a pipelining caller: the envelope with the ticket to hand back
/// with its reply, or why it must wait (see [`Stamp::try_request`]).
pub fn try_request(stamp: &mut Stamp, cost: u64) -> Result<(Ticket, String), Wait> {
    let (ticket, request) = stamp.try_request(cost)?;
    Ok((ticket, to_base64(&request)))
}

/// Parse, verify, and apply a base64 response envelope from the
/// server. On success the envelope rides in the `subbit` header, use
/// this.
pub fn response(stamp: &mut Stamp, envelope: &str) -> Result<(), Error> {
    let ticket = stamp.oldest_ticket();
    response_for(stamp, ticket, envelope)
}

/// As [`response`], for the reply to `ticket`. A reply that does not decode settles
/// the ticket as unknown.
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

/// As `response`, but for the envelope's raw CBOR bytes rather than its
/// base64 text. On failure, the envelope rides in the response body,
/// use this: a body has no need for base64's text-safety, so the
/// server sends it as plain bytes.
pub fn response_bytes(stamp: &mut Stamp, bytes: &[u8]) -> Result<(), Error> {
    let ticket = stamp.oldest_ticket();
    response_bytes_for(stamp, ticket, bytes)
}

/// As [`response_bytes`], for the reply to `ticket`.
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

/// As `response_bytes`, for a failed reply whose HTTP `status` is known. A body
/// that doesn't decode (a reverse proxy's own error page, say) is classified
/// off `status` where that names a cause on its own (`429` is `RateLimited`);
/// otherwise it is still a `Decode` error.
pub fn response_failure(stamp: &mut Stamp, status: u16, bytes: &[u8]) -> Result<(), Error> {
    let ticket = stamp.oldest_ticket();
    response_failure_for(stamp, ticket, status, bytes)
}

/// As [`response_failure`], for the reply to `ticket`. A body that doesn't decode is not
/// a protocol reply: the ticket settles as unknown, whatever `status` names.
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
        // Parity with x402's own
        // `response_still_commits_the_status_carried_by_a_capacity_failure`:
        // a rejection that still carries the channel's real current status
        // (now true of `OldIou` too, see `Vanilla::error`'s gate-side own
        // doc) must be adopted, not discarded, so the next mint is sized
        // off gate's truth instead of repeating the same stale amount.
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
