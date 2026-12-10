//! CBOR `Request`/`Response`, base64 in a single `subbit` header.

use http::{HeaderName, HeaderValue, StatusCode, header};
use subbit_l2_dto::{
    ChannelStatus, Error, MacTtl, Status,
    dialect::vanilla::{Request, Response, http_status},
};

use crate::{
    Keytag,
    dialect::{Dialect, Quote},
    wire::{self, Wire},
};

const REQUEST_HEADER_NAME: &str = "subbit";
const RESPONSE_HEADER_NAME: &str = "subbit";

pub struct Vanilla;

impl Dialect for Vanilla {
    fn name(&self) -> &'static str {
        "vanilla"
    }

    fn recognizes(&self, headers: &http::HeaderMap) -> bool {
        wire::has_header(headers, REQUEST_HEADER_NAME)
    }

    fn decode(
        &self,
        headers: &http::HeaderMap,
        _quote: Quote,
    ) -> Result<subbit_l2_dto::Request, Wire> {
        headers
            .get(REQUEST_HEADER_NAME)
            .and_then(|v| v.to_str().ok())
            .and_then(|raw| subbit_core::base64::from_base64::<Request>(raw).ok())
            .ok_or_else(|| wire::invalid_header_wire(REQUEST_HEADER_NAME))
    }

    fn challenge(&self, _quote: Quote) -> Wire {
        wire::missing_header_wire(REQUEST_HEADER_NAME)
    }

    fn spend_ok(
        &self,
        _quote: Quote,
        _keytag: &Keytag,
        status: ChannelStatus,
        mac: Option<MacTtl>,
    ) -> Wire {
        encode(Response {
            success: true,
            error: None,
            status: Status {
                channel: Some(status),
                mac,
            },
        })
    }

    fn refund_ok(&self, _quote: Quote, _keytag: &Keytag, status: ChannelStatus) -> Wire {
        encode(Response {
            success: true,
            error: None,
            status: Status {
                channel: Some(status),
                mac: None,
            },
        })
    }

    /// `current` rides in `status.channel`, as on success.
    fn error(&self, err: Error, _quote: Quote, current: Option<ChannelStatus>) -> Wire {
        encode(Response {
            success: false,
            error: Some(err),
            status: Status {
                channel: current,
                mac: None,
            },
        })
    }
}

/// Success: the body belongs to the metered resource, so the envelope
/// rides in the `subbit` header. Failure: plain CBOR in the body.
fn encode(response: Response) -> Wire {
    // A failure with no error is gate's own bug.
    let status_code = if response.success {
        StatusCode::OK
    } else {
        let err = response.error.unwrap_or(Error::Other);
        StatusCode::from_u16(http_status(err)).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
    };
    if response.success {
        match HeaderValue::from_str(&subbit_core::base64::to_base64(&response)) {
            Ok(value) => Wire::new(status_code, Vec::new())
                .with_header(HeaderName::from_static(RESPONSE_HEADER_NAME), value),
            Err(_) => Wire::new(StatusCode::INTERNAL_SERVER_ERROR, Vec::new()),
        }
    } else {
        match minicbor::to_vec(&response) {
            Ok(bytes) => Wire::new(status_code, bytes).with_header(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/cbor"),
            ),
            Err(_) => Wire::new(StatusCode::INTERNAL_SERVER_ERROR, Vec::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use subbit_core::{Duration, Signature, Tag, VerifyingKey};
    use subbit_l2_dto::{
        Asset, ChannelId, Commit, KeyTagTtl, Network, PopMacTtl, PopTtl, Request, Terms,
    };

    use super::*;
    use crate::{
        Ctx, Keytag,
        catalog::{Catalog, CatalogDto},
        crypto::mac,
        db::Db,
        now,
    };

    fn catalog_dto(cost: subbit_l2_dto::Cost) -> CatalogDto {
        CatalogDto {
            resources: std::collections::BTreeMap::from([(
                "/{*rest}".to_string(),
                subbit_l2_dto::ResourceInfo {
                    cost,
                    description: "Access to a metered resource".to_string(),
                    mime_type: "application/octet-stream".to_string(),
                    max_timeout_seconds: 60,
                    service_name: None,
                    tags: None,
                    icon_url: None,
                },
            )]),
        }
    }

    const PER_KIB: subbit_l2_dto::PerKib = subbit_l2_dto::PerKib {
        per_kib: 1,
        max_bytes: 10_240,
    };

    /// Quote 5 + 10 = 15.
    fn egress_cost() -> subbit_l2_dto::Cost {
        subbit_l2_dto::Cost::Bytes(subbit_l2_dto::Bytes {
            base: 5,
            ingress: None,
            egress: Some(PER_KIB),
        })
    }

    /// Quote 5 + 10 = 15.
    fn ingress_cost() -> subbit_l2_dto::Cost {
        subbit_l2_dto::Cost::Bytes(subbit_l2_dto::Bytes {
            base: 5,
            ingress: Some(PER_KIB),
            egress: None,
        })
    }

    fn test_terms() -> Terms {
        Terms {
            network: Network::Preprod,
            script: subbit_core::Hash28::from([0u8; 28]),
            asset: Asset::Lovelace,
            provider: subbit_core::Hash28::from([0u8; 28]),
            close_period: Duration::from_secs(900),
            confirmation_depth: 3,
            min_iou_amount: 0,
            catalog: catalog_dto(subbit_l2_dto::Cost::Flat(0)),
            reference_script: None,
        }
    }

    fn ctx() -> Ctx {
        let catalog = Catalog::new(catalog_dto(subbit_l2_dto::Cost::Flat(10))).unwrap();
        ctx_with_catalog(catalog)
    }

    fn ctx_with_catalog(catalog: Catalog) -> Ctx {
        let path = tempfile::NamedTempFile::new().unwrap();
        let db = Arc::new(
            Db::open(crate::db::Config {
                db_path: path.path().to_string_lossy().to_string(),
                ..Default::default()
            })
            .unwrap(),
        );
        let mac = Arc::new(mac::Mac::new(mac::Key::default()));
        Ctx::new(
            db,
            mac,
            Arc::new(catalog),
            Arc::new(test_terms()),
            Arc::new(crate::mutual::Unsupported),
            vec![Arc::new(Vanilla)],
            None,
            10,
        )
    }

    fn pop_auth(key: VerifyingKey, sk: &[u8; 64], tag: Tag) -> PopMacTtl {
        let body = KeyTagTtl {
            key,
            tag,
            expires_at: now() + Duration::from_secs(60),
        };
        let sig = Signature::from(cryptoxide::ed25519::signature(&body.tbs(), sk));
        PopMacTtl::Pop(PopTtl { body, sig })
    }

    /// A liveness-only payload: `auth` present, nothing new claimed.
    fn auth_only(key: VerifyingKey, sk: &[u8; 64], tag: Tag) -> Request {
        Request::ByPopMac {
            auth: pop_auth(key, sk, tag),
            commit: None,
        }
    }

    fn headers_for(payload: &Request) -> http::HeaderMap {
        let mut headers = http::HeaderMap::new();
        headers.insert(
            http::HeaderName::from_static(REQUEST_HEADER_NAME),
            http::HeaderValue::from_str(&subbit_core::base64::to_base64(payload)).unwrap(),
        );
        headers
    }

    fn decode_wire(wire: &Wire) -> Response {
        let header_value = wire
            .headers
            .iter()
            .find(|(name, _)| name.as_str() == RESPONSE_HEADER_NAME)
            .map(|(_, value)| value.to_str().unwrap());
        match header_value {
            Some(raw) => subbit_core::base64::from_base64(raw).unwrap(),
            None => minicbor::decode(&wire.body).unwrap(),
        }
    }

    #[test]
    fn spend_deducts_cost_and_issues_a_mac_for_pop() {
        let ctx = ctx();
        let (sk, pk) = cryptoxide::ed25519::keypair(&[1u8; 32]);
        let key = VerifyingKey::from(pk);
        let tag = Tag::from(b"t".to_vec());
        ctx.seed_channel_for_test(&Keytag::new(key, tag.clone()), 100);

        let payload = auth_only(key, &sk, tag);
        let wire = ctx.handle_spend(&headers_for(&payload), "/resource");
        assert_eq!(wire.status, StatusCode::OK);
        let response = decode_wire(&wire);
        assert_eq!(response.status.channel.unwrap().spendable, Some(90));
        assert!(response.status.mac.is_some());
    }

    #[test]
    fn spend_body_is_a_neutral_spent() {
        let ctx = ctx();
        let (sk, pk) = cryptoxide::ed25519::keypair(&[1u8; 32]);
        let key = VerifyingKey::from(pk);
        let tag = Tag::from(b"t".to_vec());
        ctx.seed_channel_for_test(&Keytag::new(key, tag.clone()), 100);

        let payload = auth_only(key, &sk, tag.clone());
        let wire = ctx.handle_spend(&headers_for(&payload), "/resource");
        let spent: subbit_gate_dto::Spent = minicbor::decode(&wire.body).unwrap();
        assert_eq!(spent.channel_id, ChannelId { iou_key: key, tag });
        assert_eq!(spent.status.spendable, Some(90));
        // A flat price: the quote stands, nothing to report afterwards.
        assert!(!spent.reconcile);
    }

    #[test]
    fn spend_asks_for_a_report_when_the_price_depends_on_what_is_served() {
        for cost in [
            egress_cost(),
            ingress_cost(),
            subbit_l2_dto::Cost::Custom(20),
        ] {
            let catalog = crate::catalog::Catalog::new(catalog_dto(cost)).unwrap();
            let ctx = ctx_with_catalog(catalog);
            let (sk, pk) = cryptoxide::ed25519::keypair(&[1u8; 32]);
            let key = VerifyingKey::from(pk);
            let tag = Tag::from(b"t".to_vec());
            ctx.seed_channel_for_test(&Keytag::new(key, tag.clone()), 100);

            let payload = auth_only(key, &sk, tag);
            let wire = ctx.handle_spend(&headers_for(&payload), "/resource");
            let spent: subbit_gate_dto::Spent = minicbor::decode(&wire.body).unwrap();
            assert!(spent.reconcile);
        }
    }

    #[test]
    fn spend_accepts_an_iou_payload_too() {
        let ctx = ctx();
        let (sk, pk) = cryptoxide::ed25519::keypair(&[3u8; 32]);
        let key = VerifyingKey::from(pk);
        let tag = Tag::from(b"t".to_vec());
        ctx.seed_channel_for_test(&Keytag::new(key, tag.clone()), 100);

        let tbs = subbit_core::TagTbs::new(tag.clone(), 120).to_vec();
        let signature = Signature::from(cryptoxide::ed25519::signature(&tbs, &sk));
        let payload = Request::ById {
            channel_id: ChannelId {
                iou_key: key,
                tag: tag.clone(),
            },
            commit: Commit::Iou(subbit_core::Iou::new(120, signature)),
        };

        let wire = ctx.handle_spend(&headers_for(&payload), "/resource");
        let response = decode_wire(&wire);
        assert_eq!(response.status.channel.unwrap().spendable, Some(110));
    }

    #[test]
    fn old_iou_rejection_still_carries_the_real_current_status() {
        // `OldIou` must carry `status.channel`, or the client can't resync.
        let ctx = ctx();
        let (sk, pk) = cryptoxide::ed25519::keypair(&[5u8; 32]);
        let key = VerifyingKey::from(pk);
        let tag = Tag::from(b"t".to_vec());
        ctx.seed_channel_for_test(&Keytag::new(key, tag.clone()), 100);

        let tbs = subbit_core::TagTbs::new(tag.clone(), 100).to_vec();
        let signature = Signature::from(cryptoxide::ed25519::signature(&tbs, &sk));
        let payload = Request::ById {
            channel_id: ChannelId {
                iou_key: key,
                tag: tag.clone(),
            },
            commit: Commit::Iou(subbit_core::Iou::new(100, signature)),
        };

        let wire = ctx.handle_spend(&headers_for(&payload), "/resource");
        assert_eq!(wire.status, StatusCode::CONFLICT);
        let response = decode_wire(&wire);
        assert_eq!(response.error, Some(subbit_l2_dto::Error::OldIou));
        let status = response
            .status
            .channel
            .expect("a backed channel's rejection should still carry its real current status");
        assert_eq!(status.iou.amount(), 100);
    }

    #[test]
    fn every_failure_status_matches_its_error() {
        let failed = |err| {
            encode(Response {
                success: false,
                error: Some(err),
                status: Status {
                    channel: None,
                    mac: None,
                },
            })
        };
        for err in [
            Error::RateLimited,
            Error::NoChannel,
            Error::OldAuth,
            Error::Other,
        ] {
            let wire = failed(err);
            assert_eq!(wire.status.as_u16(), http_status(err), "{err:?}");
            assert_eq!(decode_wire(&wire).error, Some(err));
        }
        assert_eq!(
            failed(Error::RateLimited).status,
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[test]
    fn missing_header_is_payment_required() {
        let ctx = ctx();
        let wire = ctx.handle_spend(&http::HeaderMap::new(), "/resource");
        assert_eq!(wire.status, StatusCode::PAYMENT_REQUIRED);
    }

    #[test]
    fn refund_gives_back_spent_amount() {
        let ctx = ctx();
        let (sk, pk) = cryptoxide::ed25519::keypair(&[2u8; 32]);
        let key = VerifyingKey::from(pk);
        let tag = Tag::from(b"t".to_vec());
        ctx.seed_channel_for_test(&Keytag::new(key, tag.clone()), 100);
        let payload = auth_only(key, &sk, tag.clone());
        ctx.handle_spend(&headers_for(&payload), "/resource");

        let payload = auth_only(key, &sk, tag);
        let wire = ctx.handle_refund(&headers_for(&payload), "/resource");
        let response = decode_wire(&wire);
        assert_eq!(response.status.channel.unwrap().spendable, Some(100));
    }

    #[test]
    fn refund_gives_back_only_the_unused_portion_of_an_egress_quote() {
        let catalog = crate::catalog::Catalog::new(catalog_dto(egress_cost())).unwrap();
        let ctx = ctx_with_catalog(catalog);
        let (sk, pk) = cryptoxide::ed25519::keypair(&[9u8; 32]);
        let key = VerifyingKey::from(pk);
        let tag = Tag::from(b"t".to_vec());
        ctx.seed_channel_for_test(&Keytag::new(key, tag.clone()), 100);

        // Quote: 5 + 1*ceil(10240/1024) = 15, billed in full by spend.
        let payload = auth_only(key, &sk, tag.clone());
        ctx.handle_spend(&headers_for(&payload), "/resource");

        // Real response was 1 KiB: actual cost 5 + 1*1 = 6, so 9 comes back.
        let payload = auth_only(key, &sk, tag);
        let mut headers = headers_for(&payload);
        headers.insert(http::header::CONTENT_LENGTH, "1024".parse().unwrap());
        let wire = ctx.handle_refund(&headers, "/resource");
        let response = decode_wire(&wire);
        assert_eq!(response.status.channel.unwrap().spendable, Some(100 - 6));
    }

    #[test]
    fn refund_prices_the_reported_request_length_on_an_ingress_route() {
        let catalog = crate::catalog::Catalog::new(catalog_dto(ingress_cost())).unwrap();
        let ctx = ctx_with_catalog(catalog);
        let (sk, pk) = cryptoxide::ed25519::keypair(&[13u8; 32]);
        let key = VerifyingKey::from(pk);
        let tag = Tag::from(b"t".to_vec());
        ctx.seed_channel_for_test(&Keytag::new(key, tag.clone()), 100);

        let payload = auth_only(key, &sk, tag.clone());
        ctx.handle_spend(&headers_for(&payload), "/resource");

        // A 2 KiB request: actual 5 + 2 = 7 of the 15 quote. The response length is unpriced.
        let payload = auth_only(key, &sk, tag);
        let mut headers = headers_for(&payload);
        headers.insert(
            subbit_gate_dto::REQUEST_LENGTH_HEADER,
            "2048".parse().unwrap(),
        );
        headers.insert(http::header::CONTENT_LENGTH, "9999".parse().unwrap());
        let wire = ctx.handle_refund(&headers, "/resource");
        let response = decode_wire(&wire);
        assert_eq!(response.status.channel.unwrap().spendable, Some(100 - 7));
    }

    #[test]
    fn refund_with_no_input_gives_back_the_full_quote() {
        let catalog = crate::catalog::Catalog::new(catalog_dto(egress_cost())).unwrap();
        let ctx = ctx_with_catalog(catalog);
        let (sk, pk) = cryptoxide::ed25519::keypair(&[10u8; 32]);
        let key = VerifyingKey::from(pk);
        let tag = Tag::from(b"t".to_vec());
        ctx.seed_channel_for_test(&Keytag::new(key, tag.clone()), 100);

        let payload = auth_only(key, &sk, tag.clone());
        ctx.handle_spend(&headers_for(&payload), "/resource");

        // Nothing was served at all: full quote (15) comes back.
        let payload = auth_only(key, &sk, tag);
        let wire = ctx.handle_refund(&headers_for(&payload), "/resource");
        let response = decode_wire(&wire);
        assert_eq!(response.status.channel.unwrap().spendable, Some(100));
    }

    #[test]
    fn concurrent_pop_first_requests_each_get_a_working_mac() {
        // Pipelined first requests: the client has no Mac yet, so every
        // in-flight request carries a Pop. Each must succeed and each
        // returned Mac must authenticate a follow-up.
        const N: usize = 16;
        let ctx = ctx();
        let (sk, pk) = cryptoxide::ed25519::keypair(&[11u8; 32]);
        let key = VerifyingKey::from(pk);
        let tag = Tag::from(b"t".to_vec());
        ctx.seed_channel_for_test(&Keytag::new(key, tag.clone()), 1_000);

        let barrier = std::sync::Barrier::new(N);
        let macs: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..N)
                .map(|_| {
                    s.spawn(|| {
                        let payload = auth_only(key, &sk, tag.clone());
                        let headers = headers_for(&payload);
                        barrier.wait();
                        let wire = ctx.handle_spend(&headers, "/resource");
                        assert_eq!(wire.status, StatusCode::OK);
                        decode_wire(&wire).status.mac.expect("a Pop earns a Mac")
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });

        for mac in macs {
            let payload = Request::ByPopMac {
                auth: PopMacTtl::Mac(mac),
                commit: None,
            };
            let wire = ctx.handle_spend(&headers_for(&payload), "/resource");
            assert_eq!(wire.status, StatusCode::OK);
        }
        // 2N requests at 10 each.
        let status = ctx.status(&Keytag::new(key, tag)).unwrap();
        assert_eq!(status.spendable, Some(1_000 - 2 * N as u64 * 10));
    }
}
