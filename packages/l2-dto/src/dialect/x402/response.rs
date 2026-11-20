pub type Response = super::spec::SettlementResponse<SubbitExtension>;

pub type SubbitExtension = crate::Status;

/// Subbit's neutral `Response` as x402's `SettlementResponse` (the
/// `PAYMENT-RESPONSE` body). `success` is copied, `error` becomes the
/// `errorReason` code, and `status` -- which x402 has no field of its own
/// for -- rides whole in `extensions`. `transaction` is `batch-settlement`'s
/// commitment identifier; no `payer`, Subbit identifies the payer by `Keytag`.
pub fn to_settlement_response(
    response: crate::Response,
    transaction: String,
    network: String,
) -> Response {
    let error_reason = response.error.as_ref().map(super::error_reason);
    Response {
        success: response.success,
        error_reason,
        payer: None,
        transaction,
        network,
        amount: None,
        extensions: Some(response.status),
    }
}

/// The inverse of [`to_settlement_response`], for everything Subbit's
/// `Response` carries: `to_settlement_response` then this gives back the
/// original (`transaction`/`network` are x402's own and have no home in it).
/// An unrecognized `errorReason` reads as `Error::Other`; absent `extensions`
/// read as an empty `Status`.
pub fn from_settlement_response(response: &Response) -> crate::Response {
    crate::Response {
        success: response.success,
        error: response.error_reason.as_deref().map(super::core_error),
        status: response.extensions.clone().unwrap_or(crate::Status {
            channel: None,
            mac: None,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChannelStatus, Error, MacTtl};
    use subbit_core::{Iou, Signature};

    fn status() -> ChannelStatus {
        ChannelStatus {
            iou: Iou::new(7_000, Signature::from([0u8; 64])),
            spendable: Some(3_000),
            uncommitted: Some(0),
        }
    }

    #[test]
    fn success_carries_status_in_extensions() {
        let response = to_settlement_response(
            crate::Response {
                success: true,
                error: None,
                status: SubbitExtension {
                    channel: Some(status()),
                    mac: None,
                },
            },
            "keytag-123".to_string(),
            "cardano:preprod".to_string(),
        );
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(json["success"], true);
        assert_eq!(json["transaction"], "keytag-123");
        assert!(json["extensions"]["channel"].is_object());
        assert_eq!(
            from_settlement_response(&response).status.channel,
            Some(status())
        );
    }

    #[test]
    fn pop_authenticated_pop_mac_gets_a_mac_back() {
        let mac = MacTtl {
            body: crate::KeyTagTtl {
                key: subbit_core::VerifyingKey::from([1u8; 32]),
                tag: subbit_core::Tag::from(b"t".to_vec()),
                expires_at: subbit_core::Instant::from_secs(60),
            },
            sig: subbit_core::MacSig::from([0u8; 20]),
        };
        let response = to_settlement_response(
            crate::Response {
                success: true,
                error: None,
                status: SubbitExtension {
                    channel: None,
                    mac: Some(mac),
                },
            },
            "keytag-123".to_string(),
            "cardano:preprod".to_string(),
        );
        let json = serde_json::to_value(&response).unwrap();
        assert!(json["extensions"]["mac"].is_object());
        assert!(from_settlement_response(&response).status.mac.is_some());
    }

    #[test]
    fn failure_carries_no_transaction_when_nothing_was_committed() {
        let response = to_settlement_response(
            crate::Response {
                success: false,
                error: Some(Error::InvalidAuth),
                status: SubbitExtension {
                    channel: None,
                    mac: None,
                },
            },
            String::new(),
            "cardano:preprod".to_string(),
        );
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(
            json["errorReason"],
            "invalid_batch_settlement_cardano_subbit_invalid_auth"
        );
        assert_eq!(json["transaction"], "");
    }

    #[test]
    fn exceeds_capacity_failure_still_carries_status() {
        let response = to_settlement_response(
            crate::Response {
                success: false,
                error: Some(Error::InsufficientFunds),
                status: SubbitExtension {
                    channel: Some(status()),
                    mac: None,
                },
            },
            String::new(),
            "cardano:preprod".to_string(),
        );
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(json["success"], false);
        assert!(json["extensions"]["channel"].is_object());
    }

    #[test]
    fn from_settlement_response_inverts_to_settlement_response() {
        for error in [
            None,
            Some(Error::OldIou),
            Some(Error::InsufficientFunds),
            Some(Error::Other),
        ] {
            let original = crate::Response {
                success: error.is_none(),
                error,
                status: SubbitExtension {
                    channel: Some(status()),
                    mac: None,
                },
            };
            let wire = to_settlement_response(original.clone(), String::new(), "n".into());
            assert_eq!(from_settlement_response(&wire), original);
        }
    }

    #[test]
    fn absent_extensions_read_as_an_empty_status() {
        let response = Response {
            success: true,
            error_reason: None,
            payer: None,
            transaction: "keytag-123".to_string(),
            network: "cardano:preprod".to_string(),
            amount: None,
            extensions: None,
        };
        let neutral = from_settlement_response(&response);
        assert_eq!(neutral.status.channel, None);
        assert_eq!(neutral.status.mac, None);
    }
}
