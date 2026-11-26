//! The shape a reverse proxy in front of `subbit-gate` actually
//! needs to speak: a status, some headers, a body, nothing `axum`-
//! specific. Every `dialect::Dialect` builds one of these (its own
//! doc comment has the specifics of when/why); `main.rs`'s
//! `into_axum_response` is the only place one becomes a real
//! `axum::response::Response`. Fronting `Ctx` with anything other
//! than axum means replacing that one translation, nothing here or
//! in `dialect` changes.

use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};

#[derive(Debug, Clone)]
pub struct Wire {
    pub status: StatusCode,
    pub headers: Vec<(HeaderName, HeaderValue)>,
    pub body: Vec<u8>,
}

impl Wire {
    pub fn new(status: StatusCode, body: Vec<u8>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body,
        }
    }

    pub fn text(status: StatusCode, message: impl Into<String>) -> Self {
        Self::new(status, message.into().into_bytes())
    }

    pub fn with_header(mut self, name: HeaderName, value: HeaderValue) -> Self {
        self.headers.push((name, value));
        self
    }

    /// What `Ctx` hands back when no dialect is configured at all:
    /// the one case with no dialect left to ask for its own shape.
    pub fn no_supported_dialect() -> Self {
        Self::text(StatusCode::BAD_REQUEST, "no supported dialect")
    }
}

/// Does `headers` carry a non-empty value for `name` at all? Shared by
/// every dialect's own `recognizes`, not dialect-specific itself.
pub fn has_header(headers: &HeaderMap, name: &str) -> bool {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| !v.is_empty())
}

/// A dialect with no real "payment required" shape of its own (no
/// discovery/challenge step, just a header it expects) answers a
/// missing header with this; one with no real decode-error shape of
/// its own answers an unparseable header with the other. Shared text,
/// not a `Dialect` method, since neither needs anything dialect
/// specific beyond the header's own name.
pub fn missing_header_wire(name: &str) -> Wire {
    Wire::text(
        StatusCode::PAYMENT_REQUIRED,
        format!("missing {name} header"),
    )
}

pub fn invalid_header_wire(name: &str) -> Wire {
    Wire::text(StatusCode::BAD_REQUEST, format!("invalid {name} header"))
}

/// Attach a dialect-neutral [`Spent`] to a successful spend's `wire`,
/// as its body: JSON when `headers`' `Accept` asks for it, CBOR
/// otherwise. The dialect's own headers stay untouched (the gated app
/// relays those to the consumer, never this body).
pub fn with_spent(
    mut wire: Wire,
    keytag: &crate::Keytag,
    status: &subbit_l2_dto::ChannelStatus,
    reconcile: bool,
    headers: &HeaderMap,
) -> Wire {
    let (iou_key, tag) = keytag.clone().split();
    let spent = subbit_gate_dto::Spent {
        channel_id: subbit_l2_dto::ChannelId { iou_key, tag },
        status: status.clone(),
        reconcile,
    };
    let json = headers
        .get(http::header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|accept| accept.contains(subbit_gate_dto::JSON_CONTENT_TYPE));
    let (content_type, body) = if json {
        (
            subbit_gate_dto::JSON_CONTENT_TYPE,
            serde_json::to_vec(&spent).ok(),
        )
    } else {
        (
            subbit_gate_dto::CBOR_CONTENT_TYPE,
            minicbor::to_vec(&spent).ok(),
        )
    };
    match body {
        Some(body) => {
            wire.body = body;
            wire.with_header(
                http::header::CONTENT_TYPE,
                HeaderValue::from_static(content_type),
            )
        }
        // Encoding a `Spent` cannot fail in practice; if it somehow did, the
        // dialect's own reply is still a valid success.
        None => wire,
    }
}

#[cfg(test)]
mod spent_tests {
    use super::*;
    use subbit_core::{Iou, Signature, Tag, VerifyingKey};
    use subbit_gate_dto::Spent;
    use subbit_l2_dto::ChannelStatus;

    fn keytag() -> crate::Keytag {
        crate::Keytag::new(VerifyingKey::from([1u8; 32]), Tag::from(b"t".to_vec()))
    }

    fn status() -> ChannelStatus {
        ChannelStatus {
            iou: Iou::new(7_000, Signature::from([0u8; 64])),
            spendable: Some(3_000),
            uncommitted: Some(0),
        }
    }

    fn base() -> Wire {
        Wire::new(StatusCode::OK, Vec::new()).with_header(
            HeaderName::from_static("subbit"),
            HeaderValue::from_static("x"),
        )
    }

    fn accept(value: Option<&'static str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(v) = value {
            headers.insert(http::header::ACCEPT, HeaderValue::from_static(v));
        }
        headers
    }

    fn expected() -> Spent {
        let (iou_key, tag) = keytag().split();
        Spent {
            channel_id: subbit_l2_dto::ChannelId { iou_key, tag },
            status: status(),
            reconcile: true,
        }
    }

    #[test]
    fn cbor_by_default_and_keeps_dialect_headers() {
        let wire = with_spent(base(), &keytag(), &status(), true, &accept(None));
        assert_eq!(minicbor::decode::<Spent>(&wire.body).unwrap(), expected());
        assert!(wire.headers.iter().any(|(n, _)| n == "subbit"));
        assert!(
            wire.headers
                .iter()
                .any(|(n, v)| n == http::header::CONTENT_TYPE && v == "application/cbor")
        );
    }

    #[test]
    fn json_when_asked() {
        let wire = with_spent(
            base(),
            &keytag(),
            &status(),
            true,
            &accept(Some("application/json")),
        );
        assert_eq!(
            serde_json::from_slice::<Spent>(&wire.body).unwrap(),
            expected()
        );
        assert!(
            wire.headers
                .iter()
                .any(|(n, v)| n == http::header::CONTENT_TYPE && v == "application/json")
        );
    }
}
