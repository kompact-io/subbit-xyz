//! The vanilla reqwest middleware with a window of four, against a stand-in gate that
//! answers in whatever order its delays dictate.
//!
//! The stand-in is a terminal middleware, not an HTTP server: `subbit-gate` needs a
//! built binary or a hand-assembled `Ctx` to run, which a test of this crate should not.
//! It does what gate does per channel: keeps the newest IOU, rejects an older one
//! (`OldIou`), and charges a spend only if the runway covers it.

#![cfg(all(feature = "reqwest", feature = "vanilla"))]

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

const COST: u64 = 10;
const WINDOW: usize = 4;

fn id() -> Id {
    Id::new(SigningKey::from_bytes(&[7; 32]), Tag::from(b"t".to_vec()))
}

#[derive(Default)]
struct Gate {
    held: u64,
    spent: u64,
    served: usize,
    old_ious: usize,
    insufficient: usize,
    /// IOU requests between arriving and answered, and the most ever at once.
    ious_out: usize,
    max_ious_out: usize,
    out: usize,
    max_out: usize,
}

struct StandIn {
    gate: Mutex<Gate>,
    tick: AtomicU64,
    arrived: AtomicUsize,
}

impl StandIn {
    fn jitter(&self) -> Duration {
        // xorshift on a shared counter: arbitrary but reproducible delays.
        let mut x = self.tick.fetch_add(0x9E37_79B9, Ordering::Relaxed) | 1;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        Duration::from_micros(x % 3_000)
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
        let carries_iou = matches!(
            envelope,
            Envelope::ById {
                commit: Commit::Iou(_),
                ..
            }
        );
        {
            let mut g = self.gate.lock().unwrap();
            g.out += 1;
            g.max_out = g.max_out.max(g.out);
            if carries_iou {
                g.ious_out += 1;
                g.max_ious_out = g.max_ious_out.max(g.ious_out);
            }
        }
        // Every 17th request is lost on the way: a transport error, no reply.
        let n = self.arrived.fetch_add(1, Ordering::Relaxed);
        tokio::time::sleep(self.jitter()).await;
        let lost = n % 17 == 16;
        let reply = {
            let mut g = self.gate.lock().unwrap();
            g.out -= 1;
            if carries_iou {
                g.ious_out -= 1;
            }
            if lost {
                None
            } else {
                Some(process(&mut g, &envelope))
            }
        };
        tokio::time::sleep(self.jitter()).await;
        let Some(reply) = reply else {
            return Err(reqwest_middleware::Error::Middleware(
                std::io::Error::other("lost").into(),
            ));
        };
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
    if let Envelope::ById {
        commit: Commit::Iou(iou),
        ..
    } = envelope
    {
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
        resources: vec![(
            "/{*rest}".to_string(),
            ResourceInfo {
                cost: Cost::ByRequest(COST),
                description: String::new(),
                mime_type: String::new(),
                max_timeout_seconds: 60,
                service_name: None,
                tags: None,
                icon_url: None,
            },
        )],
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_of_four_pipelines_one_consumer() {
    let mut stamp = Stamp::new(id(), CoreDuration::from_secs(60))
        .with_max_in_flight(WINDOW)
        .unwrap();
    stamp.set_catalog(catalog_of_ten()).unwrap();
    let middle = Arc::new(Middle::new(stamp, catalog::reject));
    let gate = Arc::new(StandIn {
        gate: Mutex::new(Gate::default()),
        tick: AtomicU64::new(1),
        arrived: AtomicUsize::new(0),
    });
    struct Forward<T>(Arc<T>);
    #[async_trait::async_trait]
    impl<T: Middleware> Middleware for Forward<T> {
        async fn handle(&self, r: Request, e: &mut Extensions, n: Next<'_>) -> MwResult<Response> {
            self.0.handle(r, e, n).await
        }
    }
    let client = ClientBuilder::new(reqwest::Client::new())
        .with(Forward(middle.clone()))
        .with(Forward(gate.clone()))
        .build();

    const REQUESTS: usize = 120;
    let mut tasks = Vec::new();
    for i in 0..REQUESTS {
        let client = client.clone();
        tasks.push(tokio::spawn(async move {
            client
                .get(format!("http://gate.test/v1/spend/{i}"))
                .send()
                .await
                .map(|r| r.status().as_u16())
        }));
    }
    let mut ok = 0;
    for t in tasks {
        if let Ok(200) = t.await.unwrap() {
            ok += 1;
        }
    }

    // Nothing leaked, however each request ended.
    let cache = middle.cache();
    assert!(
        cache.in_flight().is_empty(),
        "tickets leaked: {:?}",
        cache.in_flight()
    );

    {
        let g = gate.gate.lock().unwrap();
        assert!(
            g.max_out >= 2,
            "requests really overlapped (max {})",
            g.max_out
        );
        assert!(g.max_out <= WINDOW, "window exceeded: {}", g.max_out);
        assert!(g.max_ious_out <= 1, "two IOUs in flight at once");
        assert_eq!(g.old_ious, 0, "an IOU arrived out of order");
        assert_eq!(g.served, ok, "every served request reached its caller");
        assert!(
            ok > REQUESTS / 2,
            "most requests are served: {ok} of {REQUESTS}"
        );
        // Whatever the reordering and the lost requests, the stamp never believes it has
        // spent less than the gate has charged.
        assert!(
            cache.spent() >= g.spent,
            "stamp spent {} < gate spent {}",
            cache.spent(),
            g.spent
        );
    }

    // And it recovers: one more request, alone, resyncs it exactly.
    for _ in 0..3 {
        // A lost request would leave the stamp one-at-a-time until a reply; retry.
        let status = client
            .get("http://gate.test/v1/spend/last")
            .send()
            .await
            .map(|r| r.status().as_u16());
        if let Ok(200) = status {
            break;
        }
    }
    let cache = middle.cache();
    let g = gate.gate.lock().unwrap();
    assert_eq!(cache.spent(), g.spent);
    assert!(!cache.needs_resync());
}
