//! The spend loop, window of four, through the real vanilla stamp (standard mode) against a
//! stand-in gate answering in delay order, as in `subbit-stamp`'s `pipelined_vanilla` test,
//! and closing the channel once it has served `REQUESTS`.
//! Checks the consumer really overlaps, and its tally's `spent` reconciles with the charges.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ed25519_dalek::SigningKey;
use http::Extensions;
use reqwest::{Request, Response};
use reqwest_middleware::{ClientBuilder, Middleware, Next, Result as MwResult};
use subbit_core::{Duration as CoreDuration, Tag, base64};
use subbit_l2_dto::{
    Catalog, ChannelStatus, Commit, Cost, Error as CoreError, Request as Envelope, ResourceInfo,
    Response as Reply, Status,
};
use subbit_stamp::catalog;
use subbit_stamp::dialect::vanilla::HEADER;
use subbit_stamp::reqwest::vanilla::Stamp as Middle;
use subbit_stamp::{Id, Stamp};

use super::*;
use crate::consumer::behaviour::{Span, Spec, only};
use rand::SeedableRng;

const COST: u64 = 10;
const WINDOW: usize = 4;
const REQUESTS: u64 = 60;

fn id() -> Id {
    Id::new(SigningKey::from_bytes(&[9; 32]), Tag::from(b"t".to_vec()))
}

#[derive(Default)]
struct Gate {
    held: u64,
    spent: u64,
    served: u64,
    old_ious: u64,
    insufficient: u64,
    inactive: u64,
    out: usize,
    max_out: usize,
}

struct StandIn {
    gate: Mutex<Gate>,
    tick: AtomicU64,
}

impl StandIn {
    fn jitter(&self) -> Duration {
        let mut x = self.tick.fetch_add(0x9E37_79B9, Ordering::Relaxed) | 1;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        Duration::from_micros(x % 3_000)
    }
}

fn commit_of(envelope: &Envelope) -> Option<&Commit> {
    match envelope {
        Envelope::ById { commit, .. } => Some(commit),
        Envelope::ByPopMac { commit, .. } => commit.as_ref(),
    }
}

#[async_trait::async_trait]
impl Middleware for StandIn {
    async fn handle(&self, req: Request, _: &mut Extensions, _: Next<'_>) -> MwResult<Response> {
        let header = req
            .headers()
            .get(HEADER)
            .expect("metered")
            .to_str()
            .unwrap();
        let envelope: Envelope = base64::from_base64(header).unwrap();
        {
            let mut g = self.gate.lock().unwrap();
            g.out += 1;
            g.max_out = g.max_out.max(g.out);
        }
        tokio::time::sleep(self.jitter()).await;
        let reply = {
            let mut g = self.gate.lock().unwrap();
            g.out -= 1;
            process(&mut g, &envelope)
        };
        tokio::time::sleep(self.jitter()).await;
        let builder = http::Response::builder();
        let http_resp = if reply.success {
            builder
                .status(200)
                .header(HEADER, base64::to_base64(&reply))
                .body(Vec::new())
        } else {
            builder.status(402).body(minicbor::to_vec(&reply).unwrap())
        };
        Ok(Response::from(http_resp.unwrap()))
    }
}

fn process(g: &mut Gate, envelope: &Envelope) -> Reply {
    // The channel closes under the loop once it has had its fill.
    if g.served == REQUESTS {
        g.inactive += 1;
        return reply(g, Some(CoreError::Inactive));
    }
    if let Some(Commit::Iou(iou)) = commit_of(envelope) {
        if iou.amount() > g.held {
            g.held = iou.amount();
        } else {
            g.old_ious += 1;
            return reply(g, Some(CoreError::OldIou));
        }
    }
    if g.held - g.spent >= COST {
        g.spent += COST;
        g.served += 1;
        reply(g, None)
    } else {
        g.insufficient += 1;
        reply(g, Some(CoreError::InsufficientFunds))
    }
}

fn reply(g: &Gate, error: Option<CoreError>) -> Reply {
    Reply {
        success: error.is_none(),
        error,
        status: Status {
            channel: (g.held > 0).then(|| ChannelStatus {
                iou: id().iou(g.held),
                spendable: Some(g.held - g.spent),
                uncommitted: None,
            }),
            mac: None,
        },
    }
}

fn catalog_of_ten() -> Catalog {
    Catalog {
        resources: std::collections::BTreeMap::from([(
            "/{*rest}".to_string(),
            ResourceInfo {
                cost: Cost::Flat(COST),
                description: String::new(),
                mime_type: String::new(),
                max_timeout_seconds: 60,
                service_name: None,
                tags: None,
                icon_url: None,
            },
        )]),
    }
}

struct Forward<T>(Arc<T>);

#[async_trait::async_trait]
impl<T: Middleware> Middleware for Forward<T> {
    async fn handle(&self, r: Request, e: &mut Extensions, n: Next<'_>) -> MwResult<Response> {
        self.0.handle(r, e, n).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pipelined_loop_overlaps_requests_and_reconciles_exactly() {
    let mut stamp = Stamp::new(id(), CoreDuration::from_secs(60))
        .with_max_in_flight(WINDOW)
        .unwrap();
    stamp.set_catalog(catalog_of_ten()).unwrap();
    let middle = Arc::new(Middle::new(stamp, catalog::reject));
    let gate = Arc::new(StandIn {
        gate: Mutex::new(Gate::default()),
        tick: AtomicU64::new(1),
    });
    let client = ClientBuilder::new(reqwest::Client::new())
        .with(Forward(middle.clone()))
        .with(Forward(gate.clone()))
        .build();

    let last = std::sync::Mutex::new((Tally::default(), None));
    let (_close_tx, close_rx) = watch::channel(false);
    let spend = {
        let client = client.clone();
        let middle = Arc::clone(&middle);
        move |_| {
            let client = client.clone();
            let middle = Arc::clone(&middle);
            async move {
                let result = match client.get("http://gate.test/v1/spend/x").send().await {
                    Ok(r) if r.status().is_success() => Ok(()),
                    Ok(_) => Err(Reject::Other),
                    Err(reqwest_middleware::Error::Middleware(e)) => match e.downcast_ref() {
                        Some(subbit_stamp::dialect::vanilla::Error::Protocol(core)) => {
                            Err(Reject::from(*core))
                        }
                        _ => Err(Reject::Transport),
                    },
                    Err(_) => Err(Reject::Transport),
                };
                let cache = middle.cache();
                Outcome {
                    result,
                    committed: cache.committed().unwrap_or(0),
                    spent: cache.spent(),
                    overlap: cache.in_flight().len() as u64 + 1,
                }
            }
        }
    };
    run_loop(
        spend,
        |_| COST,
        WINDOW,
        Spec::Paced {
            every_ms: Span::fixed(0),
        }
        .build(&only('i'), rand::rngs::StdRng::seed_from_u64(1)),
        Tuning {
            reject_backoff: Duration::from_millis(5),
            failure_cap: 3,
        },
        close_rx,
        |ctx, stopped| {
            let mut l = last.lock().unwrap();
            l.0 = ctx.tally.clone();
            if stopped.is_some() {
                l.1 = stopped;
            }
        },
    )
    .await;

    let (tally, stopped) = last.into_inner().unwrap();
    let g = gate.gate.lock().unwrap();
    assert_eq!(stopped, Some(StopReason::Closed));
    assert!(g.max_out >= 2, "requests really overlapped: {}", g.max_out);
    assert!(g.max_out <= WINDOW, "window exceeded: {}", g.max_out);
    assert!(
        tally.peak_in_flight > 1,
        "observed concurrency {}",
        tally.peak_in_flight
    );
    assert_eq!(g.old_ious, 0, "an IOU arrived out of order");
    assert_eq!(g.insufficient, 0);
    // Only the requests still in flight when the channel closed were refused.
    assert_eq!(tally.errors.keys().collect::<Vec<_>>(), [&Reject::Inactive]);
    assert_eq!(tally.errors[&Reject::Inactive], g.inactive);
    assert!(g.inactive <= WINDOW as u64);
    // Exact reconciliation: the consumer's served count and spent are the gate's.
    assert_eq!(tally.ious, g.served);
    assert_eq!(tally.spent, g.spent);
    assert_eq!(tally.spent, REQUESTS * COST);
    assert!(middle.cache().in_flight().is_empty());
}
