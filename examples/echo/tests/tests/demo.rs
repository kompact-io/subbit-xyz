//! End-to-end: the real `subbit-gate`, `echo-server`, `echo-proxy` and `echo-client`
//! binaries, across both wire dialects and all three cost models.

mod support;

use subbit_examples_echo_client::config::{Config as ClientConfig, Dialect};
use subbit_l2_dto::{Bytes, Catalog, Cost, PerKib, ResourceInfo};
use subbit_stamp::local;
use support::{EchoProxy, EchoServer, SubbitGate};

const BACKING: u64 = 10_000;
const FLAT_COST: u64 = 5;
/// 1 per KiB each way, up to 4 KiB each: quote 1 + 4 + 4.
const PER_KIB: PerKib = PerKib {
    per_kib: 1,
    max_bytes: 4_096,
};
const BYTES: Bytes = Bytes {
    base: 1,
    ingress: Some(PER_KIB),
    egress: Some(PER_KIB),
};

/// One route per cost model, named after it: `Flat` the default, `Bytes` and `Custom` overrides.
fn demo_catalog() -> Catalog {
    let resource_info = |cost: Cost| ResourceInfo {
        cost,
        description: "Echo demo resource".to_string(),
        mime_type: "text/plain".to_string(),
        max_timeout_seconds: 60,
        service_name: None,
        tags: None,
        icon_url: None,
    };
    Catalog {
        resources: std::collections::BTreeMap::from([
            ("/{*rest}".to_string(), resource_info(Cost::Flat(FLAT_COST))),
            ("/echo/bytes".to_string(), resource_info(Cost::Bytes(BYTES))),
            ("/echo/custom".to_string(), resource_info(Cost::Custom(50))),
        ]),
    }
}

fn gate_config(vanilla: bool, x402: bool) -> subbit_gate::Config {
    let mut config = subbit_gate::Config::default();
    config.dialects.vanilla = vanilla;
    config.dialects.x402 = x402;
    config.terms.catalog = demo_catalog();
    config
}

fn client_config(
    dialect: Dialect,
    base_url: String,
    seed: [u8; 32],
    tag: &[u8],
    cache: std::path::PathBuf,
) -> ClientConfig {
    ClientConfig {
        base_url,
        dialect,
        subbit: Some(local::Config {
            cache,
            stamp: subbit_stamp::Config::new(
                subbit_stamp::id::Config {
                    signing_key: subbit_core::Secret::new(seed),
                    tag: subbit_core::Tag::from(tag.to_vec()),
                },
                subbit_core::Duration::from_secs(3600),
            ),
            catalog: demo_catalog(),
            auto_write: true,
        }),
    }
}

fn write_client_config(config: &ClientConfig) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("echo-client-config.toml");
    std::fs::write(&path, toml::to_string_pretty(config).unwrap()).unwrap();
    (dir, path)
}

#[tokio::test]
async fn vanilla_demonstrates_all_three_cost_models() {
    let seed = [11u8; 32];
    let tag = b"echo-demo-vanilla";

    let gate = SubbitGate::spawn(gate_config(true, false)).await;
    let echo = EchoServer::spawn().await;
    let proxy = EchoProxy::spawn(echo.addr(), gate.addr()).await;
    gate.deposit(seed, tag, BACKING).await;

    let config = client_config(
        Dialect::Vanilla,
        format!("http://{}", proxy.addr()),
        seed,
        tag,
        tempfile_path("vanilla"),
    );
    let (_dir, config_path) = write_client_config(&config);

    // Same stamp and channel, three cost models: one `echo-client` process per send, as in
    // real use.
    let flat = support::echo_client_send(&config_path, "/echo/flat", "\"flat\"")
        .await
        .expect("flat request");
    assert_eq!(flat, "\"flat\"");

    let egress = support::echo_client_send(&config_path, "/echo/bytes", "\"eg\"")
        .await
        .expect("egress request");
    assert_eq!(egress, "\"eg\"");

    let claim =
        support::echo_client_send(&config_path, "/echo/custom", "\"a longer claimed body\"")
            .await
            .expect("claim request");
    assert_eq!(claim, "\"a longer claimed body\"");
}

#[tokio::test]
async fn x402_demonstrates_all_three_cost_models() {
    let seed = [12u8; 32];
    let tag = b"echo-demo-x402";

    // x402 only: with both dialects configured x402 answers the fallback challenge anyway
    // (see `Ctx::configured_dialects`), but pinning it keeps this test off that ordering.
    let gate = SubbitGate::spawn(gate_config(false, true)).await;
    let echo = EchoServer::spawn().await;
    let proxy = EchoProxy::spawn(echo.addr(), gate.addr()).await;
    gate.deposit(seed, tag, BACKING).await;

    let config = client_config(
        Dialect::X402,
        format!("http://{}", proxy.addr()),
        seed,
        tag,
        tempfile_path("x402"),
    );
    let (_dir, config_path) = write_client_config(&config);

    let flat = support::echo_client_send(&config_path, "/echo/flat", "\"flat\"")
        .await
        .expect("flat request");
    assert_eq!(flat, "\"flat\"");

    let egress = support::echo_client_send(&config_path, "/echo/bytes", "\"eg\"")
        .await
        .expect("egress request");
    assert_eq!(egress, "\"eg\"");

    let claim =
        support::echo_client_send(&config_path, "/echo/custom", "\"a longer claimed body\"")
            .await
            .expect("claim request");
    assert_eq!(claim, "\"a longer claimed body\"");
}

fn tempfile_path(label: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "subbit-echo-demo-{label}-{}.cbor",
        std::process::id()
    ))
}

/// A separately hosted app (the console) reads terms from the browser, through the proxy.
#[tokio::test]
async fn proxied_terms_are_cors_open() {
    let gate = SubbitGate::spawn(gate_config(true, false)).await;
    let echo = EchoServer::spawn().await;
    let proxy = EchoProxy::spawn(echo.addr(), gate.addr()).await;
    for path in ["/.well-known/subbit", "/v1/terms"] {
        let response = reqwest::get(format!("http://{}{path}", proxy.addr()))
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "{path}");
        assert_eq!(
            response.headers()["access-control-allow-origin"],
            "*",
            "{path}"
        );
    }
}

/// The proxy reports what was served, so the gate keeps only its cost: the request's length on
/// a bytes route, nothing for a response that is not a 2xx.
#[tokio::test]
async fn the_gate_keeps_only_what_was_served() {
    let seed = [13u8; 32];
    let tag = b"echo-demo-report";

    let gate = SubbitGate::spawn(gate_config(true, false)).await;
    let echo = EchoServer::spawn().await;
    let proxy = EchoProxy::spawn(echo.addr(), gate.addr()).await;
    gate.deposit(seed, tag, BACKING).await;

    let config = client_config(
        Dialect::Vanilla,
        format!("http://{}", proxy.addr()),
        seed,
        tag,
        tempfile_path("report"),
    );
    let (_dir, config_path) = write_client_config(&config);

    // 3000 bytes each way: 1 + 3 + 3 = 7 of a quote of 9.
    let body = format!("\"{}\"", "a".repeat(2_998));
    let echoed = support::echo_client_send(&config_path, "/echo/bytes", &body)
        .await
        .expect("bytes request");
    assert_eq!(echoed, body);

    // The server has no such route: a 404, refunded in full.
    support::echo_client_send(&config_path, "/echo/missing", "\"x\"")
        .await
        .expect_err("a 404 is an error");

    // A flat request's reply resyncs the stamp's `spent` from the gate's.
    support::echo_client_send(&config_path, "/echo/flat", "\"flat\"")
        .await
        .expect("flat request");
    let stamp = config.subbit.as_ref().unwrap().build().unwrap();
    assert_eq!(stamp.spent(), 7 + FLAT_COST);
}
