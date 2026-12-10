//! Hand-rolled envelope over plain `reqwest` vs `subbit_stamp` +
//! `reqwest_middleware` (as canary uses), same server, request shape and
//! signer: only the client stack differs. Measured: the stack is not slower.
//!
//! Run with: `cargo bench --bench stamp_overhead -p subbit-gate`

use std::time::{Duration, Instant};

use ed25519_dalek::{Signer, SigningKey};
use reqwest_middleware::ClientBuilder;
use subbit_core::{Duration as CoreDuration, Signature, Tag, VerifyingKey};
use subbit_gate::{Config, now};
use subbit_l2_dto::{Cost, KeyTagTtl, PopMacTtl, PopTtl, Request, Terms};
use subbit_stamp::catalog;
use subbit_stamp::reqwest::vanilla::Stamp as VanillaMiddleware;

#[path = "support/mod.rs"]
mod support;
use support::Server;

const REQUESTS: usize = 300;
const PRIME_COMMIT: u64 = u64::MAX / 2;

fn main() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(run());
}

async fn run() {
    let mut config = Config::default();
    config
        .terms
        .catalog
        .resources
        .values_mut()
        .next()
        .expect("one resource")
        .cost = Cost::Flat(1);
    let server = Server::spawn(config).await;
    let client = reqwest::Client::new();

    let seed_a = [11u8; 32];
    let seed_b = [22u8; 32];
    let tag_a = Tag::from(b"overhead-a".to_vec());
    let tag_b = Tag::from(b"overhead-b".to_vec());
    let key_a = VerifyingKey::from(SigningKey::from_bytes(&seed_a).verifying_key().to_bytes());
    let key_b = VerifyingKey::from(SigningKey::from_bytes(&seed_b).verifying_key().to_bytes());

    // Only A is primed: B's `Stamp` sends its own `Iou` from zero, and an
    // out-of-band prime would desync its view of `committed`.
    server
        .back([(key_a, tag_a.clone()), (key_b, tag_b.clone())], u64::MAX)
        .await;
    prime_liveness(&client, &server.base_url(), key_a, tag_a.clone(), &seed_a).await;

    let url = format!("{}/v1/spend/overhead", server.base_url());

    // Row A: hand-rolled envelope, plain reqwest.
    let mut hand_rolled = Vec::with_capacity(REQUESTS);
    for _ in 0..REQUESTS {
        let body = KeyTagTtl {
            key: key_a,
            tag: tag_a.clone(),
            expires_at: now() + CoreDuration::from_secs(3600),
        };
        let sig = Signature::from(SigningKey::from_bytes(&seed_a).sign(&body.tbs()).to_bytes());
        let payload = Request::ByPopMac {
            auth: PopMacTtl::Pop(PopTtl { body, sig }),
            commit: None,
        };
        let header =
            http::HeaderValue::from_str(&subbit_core::base64::to_base64(&payload)).unwrap();
        let start = Instant::now();
        let resp = client
            .get(&url)
            .header("subbit", header)
            .send()
            .await
            .expect("send");
        assert!(
            resp.status().is_success(),
            "hand-rolled request failed: {}",
            resp.status()
        );
        hand_rolled.push(start.elapsed());
    }
    report(
        "hand-rolled (plain reqwest, no middleware crate)",
        &hand_rolled,
    );

    // Row B: subbit_stamp + reqwest_middleware.
    let terms: Terms = reqwest::get(format!("{}/v1/terms", server.base_url()))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let account = subbit_stamp::Id::new(SigningKey::from_bytes(&seed_b), tag_b.clone());
    let mut stamp = subbit_stamp::Stamp::new(account, subbit_core::Duration::from_secs(3600));
    stamp.set_catalog(terms.catalog).unwrap();
    let middleware = VanillaMiddleware::new(stamp, catalog::reject);
    let stamp_client = ClientBuilder::new(reqwest::Client::new())
        .with(middleware)
        .build();

    let mut via_stamp = Vec::with_capacity(REQUESTS);
    for _ in 0..REQUESTS {
        let start = Instant::now();
        let resp = stamp_client.get(&url).send().await.expect("send");
        assert!(
            resp.status().is_success(),
            "stamp-stack request failed: {}",
            resp.status()
        );
        via_stamp.push(start.elapsed());
    }
    report(
        "subbit_stamp + reqwest_middleware (canary's real stack)",
        &via_stamp,
    );
}

fn report(label: &str, samples: &[Duration]) {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let total: Duration = sorted.iter().sum();
    let avg = total / sorted.len() as u32;
    let pct = |p: f64| sorted[((sorted.len() as f64 * p) as usize).min(sorted.len() - 1)];
    println!(
        "stamp_overhead: {label:<55} avg={avg:>8.1?} p50={:>8.1?} p99={:>8.1?}",
        pct(0.50),
        pct(0.99),
    );
}

async fn prime_liveness(
    client: &reqwest::Client,
    base_url: &str,
    key: VerifyingKey,
    tag: Tag,
    seed: &[u8; 32],
) {
    let tbs = subbit_core::TagTbs::new(tag.clone(), PRIME_COMMIT).to_vec();
    let sig = Signature::from(SigningKey::from_bytes(seed).sign(&tbs).to_bytes());
    let payload = Request::ById {
        channel_id: subbit_l2_dto::ChannelId {
            iou_key: key,
            tag: tag.clone(),
        },
        commit: subbit_l2_dto::Commit::Iou(subbit_core::Iou::new(PRIME_COMMIT, sig)),
    };
    let header = http::HeaderValue::from_str(&subbit_core::base64::to_base64(&payload)).unwrap();
    client
        .get(format!("{base_url}/v1/spend/overhead"))
        .header("subbit", header)
        .send()
        .await
        .expect("priming spend")
        .error_for_status()
        .expect("priming spend status");
}
