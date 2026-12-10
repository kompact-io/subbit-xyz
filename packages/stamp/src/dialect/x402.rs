//! x402 wire framing: `PAYMENT-SIGNATURE` out, `PAYMENT-REQUIRED`/`PAYMENT-RESPONSE`
//! in, all base64 JSON; the gate side is `subbit-gate`'s `dialect::x402`.
//!
//! A non-2xx reply is either a settlement failure (`PAYMENT-RESPONSE`) or a challenge
//! (`PAYMENT-REQUIRED`, with the channel status in `extra` when corrective).
//! `request` needs `accepted` terms, learned only from a prior challenge via `response`.
//! Ticket conventions as in `dialect::vanilla`.

use base64::Engine;
use subbit_l2_dto::ChannelStatus;
use subbit_l2_dto::Error as CoreError;
use subbit_l2_dto::dialect::x402::{
    KnownExtra, Payload, Request, Require, Response, SCHEME, SubbitAccept, SubbitExtra, core_error,
    from_settlement_response,
};

use crate::Stamp;
use crate::stamp::{ReplyError, ResponseError, Ticket, Wait};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermsDecision {
    Accept,
    /// `accepted_cache` stays as it was: bare, or the old terms.
    Reject,
}

/// Like `catalog::MissPolicy`, any closure is one. `previous` is `None` on first terms.
pub trait TermsPolicy: Send + Sync {
    fn on_terms(&self, accept: &SubbitAccept, previous: Option<&SubbitAccept>) -> TermsDecision;
}

impl<F> TermsPolicy for F
where
    F: Fn(&SubbitAccept, Option<&SubbitAccept>) -> TermsDecision + Send + Sync,
{
    fn on_terms(&self, accept: &SubbitAccept, previous: Option<&SubbitAccept>) -> TermsDecision {
        self(accept, previous)
    }
}

pub fn accept_always(_accept: &SubbitAccept, _previous: Option<&SubbitAccept>) -> TermsDecision {
    TermsDecision::Accept
}

/// The safe default: a mid-session change of terms (say a price rise) is not followed.
pub fn accept_once(_accept: &SubbitAccept, previous: Option<&SubbitAccept>) -> TermsDecision {
    match previous {
        None => TermsDecision::Accept,
        Some(_) => TermsDecision::Reject,
    }
}

pub static PAYMENT_SIGNATURE_HEADER: &str = "PAYMENT-SIGNATURE";
pub static PAYMENT_REQUIRED_HEADER: &str = "PAYMENT-REQUIRED";
pub static PAYMENT_RESPONSE_HEADER: &str = "PAYMENT-RESPONSE";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("failed to decode response header")]
    Decode,
    #[error("server error: {0:?}")]
    Protocol(CoreError),
    #[error(transparent)]
    Core(#[from] ResponseError),
}

/// Standard padded base64.
pub fn request(stamp: &mut Stamp, cost: u64, accepted: SubbitAccept) -> String {
    envelope(stamp.next_request(cost), accepted)
}

pub fn try_request(
    stamp: &mut Stamp,
    cost: u64,
    accepted: SubbitAccept,
) -> Result<(Ticket, String), Wait> {
    let (ticket, payload) = stamp.try_request(cost)?;
    Ok((ticket, envelope(payload, accepted)))
}

fn envelope(payload: Payload, accepted: SubbitAccept) -> String {
    let envelope = Request {
        x402_version: 2,
        resource: None,
        accepted,
        payload,
        extensions: None,
    };
    let bytes = serde_json::to_vec(&envelope).expect("Request always encodes to JSON");
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// `settlement` (`PAYMENT-RESPONSE`) wins over `required` (`PAYMENT-REQUIRED`).
/// `accepted_cache` is updated whenever `terms` approves a challenge's accept, even
/// though a challenge is always an `Err`.
pub fn response(
    stamp: &mut Stamp,
    accepted_cache: &mut Option<SubbitAccept>,
    terms: &dyn TermsPolicy,
    settlement: Option<&[u8]>,
    required: Option<&[u8]>,
) -> Result<(), Error> {
    let ticket = stamp.oldest_ticket();
    response_for(stamp, ticket, accepted_cache, terms, settlement, required)
}

/// `ticket` is `None` for a bare request. Neither header, or an undecodable one,
/// settles the ticket as unknown.
pub fn response_for(
    stamp: &mut Stamp,
    ticket: Option<Ticket>,
    accepted_cache: &mut Option<SubbitAccept>,
    terms: &dyn TermsPolicy,
    settlement: Option<&[u8]>,
    required: Option<&[u8]>,
) -> Result<(), Error> {
    let result = if let Some(bytes) = settlement {
        decode(bytes).and_then(|r| apply_settlement(stamp, ticket, r))
    } else if let Some(bytes) = required {
        decode(bytes).and_then(|r| apply_required(stamp, ticket, accepted_cache, terms, r))
    } else {
        Err(Error::Decode)
    };
    if let (Err(Error::Decode), Some(ticket)) = (&result, ticket) {
        stamp.settle_unknown(ticket);
    }
    result
}

fn decode<T: serde::de::DeserializeOwned>(base64_json: &[u8]) -> Result<T, Error> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(base64_json)
        .map_err(|_| Error::Decode)?;
    serde_json::from_slice(&bytes).map_err(|_| Error::Decode)
}

fn apply_settlement(
    stamp: &mut Stamp,
    ticket: Option<Ticket>,
    resp: Response,
) -> Result<(), Error> {
    Ok(stamp.apply_reply_for(ticket, from_settlement_response(&resp))?)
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

fn apply_required(
    stamp: &mut Stamp,
    ticket: Option<Ticket>,
    accepted_cache: &mut Option<SubbitAccept>,
    terms: &dyn TermsPolicy,
    required: Require,
) -> Result<(), Error> {
    // A challenge means not served: hand back any charge.
    stamp.settle_refused(ticket);
    let accept = required.accepts.into_iter().find(|a| a.scheme == SCHEME);
    if let Some(accept) = &accept
        && terms.on_terms(accept, accepted_cache.as_ref()) == TermsDecision::Accept
    {
        *accepted_cache = Some(accept.clone());
    }
    // Status is fact, not a term: adopted whether or not `terms` approved.
    if let Some(status) = accept.as_ref().and_then(channel_status) {
        stamp.apply_status_for(ticket, status, None)?;
    }
    // Same `errorReason` vocabulary as `PAYMENT-RESPONSE`; absent on first contact.
    let err = required
        .error
        .as_deref()
        .map(core_error)
        .unwrap_or(CoreError::Other);
    Err(Error::Protocol(err))
}

fn channel_status(accept: &SubbitAccept) -> Option<ChannelStatus> {
    match &accept.extra {
        SubbitExtra::Known(KnownExtra::SubbitV1 { channel_status, .. }) => channel_status.clone(),
        SubbitExtra::Unknown(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::SigningKey;
    use subbit_core::{Duration, Hash28, Instant, Tag};
    use subbit_l2_dto::ChannelStatus;
    use subbit_l2_dto::dialect::x402::{SubbitAccept, to_settlement_response};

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

    fn terms() -> subbit_l2_dto::Terms {
        subbit_l2_dto::Terms {
            network: subbit_l2_dto::Network::Preprod,
            script: Hash28::from([1u8; 28]),
            asset: subbit_l2_dto::Asset::Lovelace,
            provider: Hash28::from([2u8; 28]),
            close_period: Duration::from_secs(900),
            confirmation_depth: 3,
            min_iou_amount: 5_000,
            catalog: subbit_l2_dto::Catalog {
                resources: std::collections::BTreeMap::from([(
                    "/{*rest}".to_string(),
                    subbit_l2_dto::ResourceInfo {
                        cost: subbit_l2_dto::Cost::Flat(0),
                        description: "Access to a metered resource".to_string(),
                        mime_type: "application/octet-stream".to_string(),
                        max_timeout_seconds: 60,
                        service_name: None,
                        tags: None,
                        icon_url: None,
                    },
                )]),
            },
            reference_script: None,
        }
    }

    fn subbit_accept(channel_status: Option<ChannelStatus>) -> SubbitAccept {
        SubbitAccept::new(&terms(), "1000".to_string(), 60, channel_status)
    }

    fn encode<T: serde::Serialize>(value: &T) -> Vec<u8> {
        let json = serde_json::to_vec(value).unwrap();
        base64::engine::general_purpose::STANDARD
            .encode(json)
            .into_bytes()
    }

    #[test]
    fn request_produces_a_base64_json_payment_signature_envelope() {
        let mut stamp = stamp();
        let accepted = subbit_accept(None);
        let envelope = request(&mut stamp, 50, accepted);
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&envelope)
            .unwrap();
        let decoded: Request = serde_json::from_slice(&bytes).unwrap();
        assert!(matches!(
            decoded.payload,
            Payload::ById {
                commit: subbit_l2_dto::Commit::Iou(_),
                ..
            }
        ));
        assert_eq!(decoded.accepted.amount, "1000");
    }

    #[test]
    fn response_applies_a_successful_status_and_mac() {
        let mut stamp = stamp();
        let mut accepted = None;
        let body = encode(&to_settlement_response(
            subbit_l2_dto::Response {
                success: true,
                error: None,
                status: subbit_l2_dto::dialect::x402::SubbitExtension {
                    channel: Some(status_for(&stamp, 7_000, Some(3_000))),
                    mac: None,
                },
            },
            "keytag-1".to_string(),
            "cardano:preprod".to_string(),
        ));
        response(&mut stamp, &mut accepted, &accept_always, Some(&body), None).unwrap();
        assert_eq!(stamp.committed(), Some(7_000));
    }

    #[test]
    fn response_clears_the_cached_mac_on_invalid_auth() {
        let mut stamp = stamp();
        let mut accepted = None;
        let mac = subbit_l2_dto::MacTtl {
            body: subbit_l2_dto::KeyTagTtl {
                key: subbit_core::VerifyingKey::from([9u8; 32]),
                tag: Tag::from(b"t".to_vec()),
                expires_at: Instant::from_secs(60),
            },
            sig: subbit_core::MacSig::from([0u8; 20]),
        };
        let ok_body = encode(&to_settlement_response(
            subbit_l2_dto::Response {
                success: true,
                error: None,
                status: subbit_l2_dto::dialect::x402::SubbitExtension {
                    channel: Some(status_for(&stamp, 100, Some(100))),
                    mac: Some(mac),
                },
            },
            "keytag-1".to_string(),
            "cardano:preprod".to_string(),
        ));
        response(
            &mut stamp,
            &mut accepted,
            &accept_always,
            Some(&ok_body),
            None,
        )
        .unwrap();
        assert!(matches!(stamp.auth(), subbit_l2_dto::PopMacTtl::Mac(_)));

        let failure_body = encode(&to_settlement_response(
            subbit_l2_dto::Response {
                success: false,
                error: Some(subbit_l2_dto::Error::InvalidAuth),
                status: subbit_l2_dto::dialect::x402::SubbitExtension {
                    channel: None,
                    mac: None,
                },
            },
            String::new(),
            "cardano:preprod".to_string(),
        ));
        let _ = response(
            &mut stamp,
            &mut accepted,
            &accept_always,
            Some(&failure_body),
            None,
        );
        assert!(matches!(stamp.auth(), subbit_l2_dto::PopMacTtl::Pop(_)));
    }

    #[test]
    fn response_surfaces_a_failure_with_no_status_as_protocol_error() {
        let mut stamp = stamp();
        let mut accepted = None;
        let body = encode(&to_settlement_response(
            subbit_l2_dto::Response {
                success: false,
                error: Some(subbit_l2_dto::Error::InvalidIou),
                status: subbit_l2_dto::dialect::x402::SubbitExtension {
                    channel: None,
                    mac: None,
                },
            },
            String::new(),
            "cardano:preprod".to_string(),
        ));
        let err =
            response(&mut stamp, &mut accepted, &accept_always, Some(&body), None).unwrap_err();
        assert!(matches!(err, Error::Protocol(CoreError::InvalidIou)));
        assert_eq!(stamp.committed(), None);
    }

    #[test]
    fn response_still_commits_the_status_carried_by_a_capacity_failure() {
        let mut stamp = stamp();
        let mut accepted = None;
        let body = encode(&to_settlement_response(
            subbit_l2_dto::Response {
                success: false,
                error: Some(subbit_l2_dto::Error::InsufficientFunds),
                status: subbit_l2_dto::dialect::x402::SubbitExtension {
                    channel: Some(status_for(&stamp, 7_000, Some(0))),
                    mac: None,
                },
            },
            String::new(),
            "cardano:preprod".to_string(),
        ));
        let err =
            response(&mut stamp, &mut accepted, &accept_always, Some(&body), None).unwrap_err();
        assert!(matches!(err, Error::Protocol(_)));
        assert_eq!(stamp.committed(), Some(7_000));
    }

    #[test]
    fn response_applies_the_corrective_status_carried_by_a_required_header() {
        let mut stamp = stamp();
        let mut accepted = None;
        let required = Require {
            x402_version: 2,
            error: Some("cumulative mismatch".to_string()),
            resource: subbit_l2_dto::dialect::x402::spec::ResourceInfo {
                url: "https://example.com/resource".to_string(),
                description: None,
                mime_type: None,
                service_name: None,
                tags: None,
                icon_url: None,
            },
            accepts: vec![subbit_accept(Some(status_for(&stamp, 7_000, Some(3_000))))],
            extensions: None,
        };
        let body = encode(&required);
        let err =
            response(&mut stamp, &mut accepted, &accept_always, None, Some(&body)).unwrap_err();
        // Not in the binding's vocabulary: falls back to `Other`.
        assert!(matches!(err, Error::Protocol(CoreError::Other)));
        assert_eq!(stamp.committed(), Some(7_000));
        assert!(accepted.is_some());
    }

    #[test]
    fn response_decodes_a_typed_error_off_a_required_header() {
        let mut stamp = stamp();
        let mut accepted = None;
        let required = Require {
            x402_version: 2,
            error: Some(subbit_l2_dto::dialect::x402::error_reason(
                &CoreError::InsufficientFunds,
            )),
            resource: subbit_l2_dto::dialect::x402::spec::ResourceInfo {
                url: "https://example.com/resource".to_string(),
                description: None,
                mime_type: None,
                service_name: None,
                tags: None,
                icon_url: None,
            },
            accepts: vec![subbit_accept(Some(status_for(&stamp, 7_000, Some(3_000))))],
            extensions: None,
        };
        let body = encode(&required);
        let err =
            response(&mut stamp, &mut accepted, &accept_always, None, Some(&body)).unwrap_err();
        assert!(matches!(err, Error::Protocol(CoreError::InsufficientFunds)));
        assert_eq!(stamp.committed(), Some(7_000));
    }

    #[test]
    fn response_treats_an_initial_challenge_with_no_status_as_an_error_only() {
        let mut stamp = stamp();
        let mut accepted = None;
        let required = Require {
            x402_version: 2,
            error: Some("PAYMENT-SIGNATURE header is required".to_string()),
            resource: subbit_l2_dto::dialect::x402::spec::ResourceInfo {
                url: "https://example.com/resource".to_string(),
                description: None,
                mime_type: None,
                service_name: None,
                tags: None,
                icon_url: None,
            },
            accepts: vec![subbit_accept(None)],
            extensions: None,
        };
        let body = encode(&required);
        let err =
            response(&mut stamp, &mut accepted, &accept_always, None, Some(&body)).unwrap_err();
        assert!(matches!(err, Error::Protocol(_)));
        assert_eq!(stamp.committed(), None);
        assert!(accepted.is_some());
    }

    #[test]
    fn response_rejects_garbage_as_a_decode_error() {
        let mut stamp = stamp();
        let mut accepted = None;
        let err = response(
            &mut stamp,
            &mut accepted,
            &accept_always,
            Some(b"not base64 json at all"),
            None,
        )
        .unwrap_err();
        assert!(matches!(err, Error::Decode));
    }

    fn required_naming(accept: SubbitAccept) -> Require {
        Require {
            x402_version: 2,
            error: Some("payment required".to_string()),
            resource: subbit_l2_dto::dialect::x402::spec::ResourceInfo {
                url: "https://example.com/resource".to_string(),
                description: None,
                mime_type: None,
                service_name: None,
                tags: None,
                icon_url: None,
            },
            accepts: vec![accept],
            extensions: None,
        }
    }

    #[test]
    fn accept_once_learns_the_first_terms_it_ever_sees() {
        let mut stamp = stamp();
        let mut accepted = None;
        let body = encode(&required_naming(subbit_accept(None)));
        response(&mut stamp, &mut accepted, &accept_once, None, Some(&body)).unwrap_err();
        assert!(accepted.is_some());
    }

    #[test]
    fn accept_once_rejects_a_later_challenge_naming_different_terms() {
        let mut stamp = stamp();
        let mut accepted = None;
        let first = encode(&required_naming(subbit_accept(None)));
        response(&mut stamp, &mut accepted, &accept_once, None, Some(&first)).unwrap_err();
        let first_accepted = accepted.clone();

        let mut raised = subbit_accept(None);
        raised.amount = "999999".to_string();
        let second = encode(&required_naming(raised));
        response(&mut stamp, &mut accepted, &accept_once, None, Some(&second)).unwrap_err();

        assert_eq!(accepted.map(|a| a.amount), first_accepted.map(|a| a.amount));
    }

    /// A challenge never goes through `apply_reply`, yet must still hand the charge back.
    #[test]
    fn a_challenge_hands_back_the_charge_of_the_request_it_answers() {
        let mut stamp = stamp();
        let mut accepted = None;
        let envelope = request(&mut stamp, 30, subbit_accept(None));
        assert!(!envelope.is_empty());
        assert_eq!((stamp.committed(), stamp.spent()), (Some(30), 30));

        let required = Require {
            x402_version: 2,
            error: None,
            resource: subbit_l2_dto::dialect::x402::spec::ResourceInfo {
                url: "https://example.com/resource".to_string(),
                description: None,
                mime_type: None,
                service_name: None,
                tags: None,
                icon_url: None,
            },
            accepts: vec![subbit_accept(None)],
            extensions: None,
        };
        let err = response(
            &mut stamp,
            &mut accepted,
            &accept_always,
            None,
            Some(&encode(&required)),
        )
        .unwrap_err();
        assert!(matches!(err, Error::Protocol(_)));
        assert_eq!((stamp.committed(), stamp.spent()), (Some(30), 0));
    }

    #[test]
    fn a_challenge_without_a_ticket_leaves_other_requests_charges_alone() {
        let mut stamp = stamp();
        let mut accepted = None;
        let (paid, _) = try_request(&mut stamp, 30, subbit_accept(None)).unwrap();
        let required = Require {
            x402_version: 2,
            error: None,
            resource: subbit_l2_dto::dialect::x402::spec::ResourceInfo {
                url: "https://example.com/resource".to_string(),
                description: None,
                mime_type: None,
                service_name: None,
                tags: None,
                icon_url: None,
            },
            accepts: vec![subbit_accept(None)],
            extensions: None,
        };
        let body = encode(&required);
        for _ in 0..2 {
            response_for(
                &mut stamp,
                None,
                &mut accepted,
                &accept_always,
                None,
                Some(&body),
            )
            .unwrap_err();
        }
        assert!(accepted.is_some());
        assert_eq!(stamp.spent(), 30);
        assert_eq!(stamp.oldest_ticket(), Some(paid));
    }
}
