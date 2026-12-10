use std::{
    collections::VecDeque,
    future::Future,
    pin::pin,
    task::{Context, Poll, Waker},
    time::Duration,
};

use subbit_core::{Hash28, Hash32, Tag, VerifyingKey};
use subbit_index_client::{Error as ClientError, Result as ClientResult};
use subbit_index_dto_http::{
    Channel as IndexChannel, ConstantsExt, Item, Line, OutputReference, Point,
    SearchChannelsRequest, SearchChannelsResponse, Stagish,
};
use subbit_l1_dto::{Asset, Constants};

use super::*;
use crate::{Backing, Config, Db, catalog::Catalog, crypto::mac, dialect::vanilla::Vanilla};

fn block_on<F: Future>(f: F) -> F::Output {
    let mut cx = Context::from_waker(Waker::noop());
    let mut f = pin!(f);
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

/// Replays queued responses; never pends.
#[derive(Default)]
struct Fake(VecDeque<ClientResult<SearchChannelsResponse>>);

impl Backend for Fake {
    async fn search_channels(
        &mut self,
        _req: SearchChannelsRequest,
    ) -> ClientResult<SearchChannelsResponse> {
        self.0.pop_front().expect("unexpected request")
    }
}

fn point(height: u64) -> Point {
    let mut h = [0u8; 32];
    h[..8].copy_from_slice(&height.to_be_bytes());
    Point {
        slot: height * 10,
        hash: Hash32::from(h),
        height,
    }
}

/// Our provider's channel (default `Config` terms) distinguished by tag `n`.
fn key(n: u8) -> ConstantsExt {
    ConstantsExt {
        constants: Constants::new(
            Tag::from([n].as_slice()),
            Asset::Lovelace,
            VerifyingKey::from([0u8; 32]),
            Hash28::from([0u8; 28]),
            Hash28::from([0u8; 28]),
            subbit_core::Duration::from_secs(900),
        ),
        delegation: None,
    }
}

fn keytag(n: u8) -> Keytag {
    index_output::keytag_of(&key(n).constants)
}

fn opened(height: u64, amount: u64) -> Item {
    let mut h = [0u8; 32];
    h[..8].copy_from_slice(&height.to_be_bytes());
    Item {
        created_at: point(height),
        txo_ref: OutputReference {
            tx_hash: Hash32::from(h),
            index: 0,
        },
        stage: Stagish::Opened { amount, subbed: 0 },
    }
}

fn channel(n: u8, items: Vec<Item>) -> IndexChannel {
    IndexChannel {
        constants_ext: key(n),
        lines: vec![Line(items)],
    }
}

fn resp(
    intersect: Option<Point>,
    items: Vec<IndexChannel>,
    at: u64,
    tip: u64,
    depth: u64,
) -> ClientResult<SearchChannelsResponse> {
    Ok(SearchChannelsResponse {
        intersect,
        items,
        point: point(at),
        more: false,
        ledger_tip: point(tip),
        retained_depth: depth,
    })
}

fn gate(max_staleness: Duration) -> (tempfile::NamedTempFile, Arc<Ctx>) {
    let file = tempfile::NamedTempFile::new().unwrap();
    let config = Config::default();
    let db = Arc::new(
        Db::open(crate::db::Config {
            db_path: file.path().to_string_lossy().to_string(),
            ..Default::default()
        })
        .unwrap(),
    );
    let catalog = Catalog::new(config.terms.catalog.clone()).unwrap();
    let ctx = Ctx::new(
        db,
        Arc::new(mac::Mac::new(mac::Key::default())),
        Arc::new(catalog),
        Arc::new(config.terms),
        Arc::new(crate::mutual::Unsupported),
        vec![Arc::new(Vanilla)],
        None,
        10,
    )
    .with_index_source(max_staleness);
    (file, Arc::new(ctx))
}

fn backing(ctx: &Ctx, n: u8) -> Option<Backing> {
    ctx.channels()
        .unwrap()
        .get(&keytag(n))
        .and_then(|c| c.backing().cloned())
}

fn tick(
    p: &mut Puller,
    responses: Vec<ClientResult<SearchChannelsResponse>>,
) -> Result<Tick, TickError> {
    let mut fake = Fake(responses.into());
    let out = block_on(p.tick(&mut fake));
    assert!(fake.0.is_empty(), "unused responses");
    out
}

const LONG: Duration = Duration::from_secs(60);

#[test]
fn first_sync_applies_backings_and_only_changes_rewrite() {
    let (_f, ctx) = gate(LONG);
    let mut p = Puller::new(ctx.clone(), None);
    assert!(ctx.ready(LONG).is_err());

    let t = tick(
        &mut p,
        vec![resp(
            None,
            vec![
                channel(1, vec![opened(50, 500)]),
                channel(2, vec![opened(55, 700)]),
            ],
            55,
            100,
            100,
        )],
    )
    .unwrap();
    assert_eq!(t.recomputed, BTreeSet::from([keytag(1), keytag(2)]));
    assert_eq!(backing(&ctx, 1), Some(Backing::new(500, 0)));
    assert_eq!(backing(&ctx, 2), Some(Backing::new(700, 0)));
    assert!(ctx.ready(LONG).is_ok());

    // Channel 1 gains an immature item; channel 2 is untouched and mature.
    let t = tick(
        &mut p,
        vec![resp(
            Some(point(55)),
            vec![channel(1, vec![opened(50, 500), opened(100, 900)])],
            100,
            101,
            100,
        )],
    )
    .unwrap();
    assert_eq!(t.recomputed, BTreeSet::from([keytag(1)]));
    assert_eq!(backing(&ctx, 1), Some(Backing::new(500, 0)));
}

#[test]
fn maturity_promotes_a_backing_with_no_new_data() {
    let (_f, ctx) = gate(LONG);
    let mut p = Puller::new(ctx.clone(), None);
    tick(
        &mut p,
        vec![resp(
            None,
            vec![channel(1, vec![opened(100, 900)])],
            100,
            101,
            100,
        )],
    )
    .unwrap();
    assert_eq!(backing(&ctx, 1), None, "1 block deep, finality_depth 10");

    // Tip advances, nothing else: still immature, still recomputed.
    let t = tick(&mut p, vec![resp(Some(point(100)), vec![], 100, 105, 100)]).unwrap();
    assert!(t.report.changed.is_empty());
    assert_eq!(backing(&ctx, 1), None);

    let t = tick(&mut p, vec![resp(Some(point(100)), vec![], 100, 110, 100)]).unwrap();
    assert!(t.report.changed.is_empty());
    assert_eq!(t.recomputed, BTreeSet::from([keytag(1)]));
    assert_eq!(backing(&ctx, 1), Some(Backing::new(900, 0)));

    // Mature and quiet: nothing to recompute any more.
    let t = tick(&mut p, vec![resp(Some(point(100)), vec![], 100, 120, 100)]).unwrap();
    assert!(t.recomputed.is_empty());
}

#[test]
fn truncation_removes_a_channel_and_clears_its_backing() {
    let (_f, ctx) = gate(LONG);
    let mut p = Puller::new(ctx.clone(), None);
    tick(
        &mut p,
        vec![resp(
            None,
            vec![
                channel(1, vec![opened(50, 500), opened(60, 900)]),
                channel(2, vec![opened(60, 700)]),
            ],
            60,
            100,
            100,
        )],
    )
    .unwrap();
    assert_eq!(backing(&ctx, 1), Some(Backing::new(900, 0)));
    assert_eq!(backing(&ctx, 2), Some(Backing::new(700, 0)));

    // Rollback to block 50: channel 2 vanishes, channel 1 loses its
    // newer item.
    let t = tick(&mut p, vec![resp(Some(point(50)), vec![], 50, 101, 100)]).unwrap();
    assert!(t.report.truncated);
    assert_eq!(t.recomputed, BTreeSet::from([keytag(1), keytag(2)]));
    assert_eq!(backing(&ctx, 1), Some(Backing::new(500, 0)));
    assert_eq!(backing(&ctx, 2), None);
}

#[test]
fn a_shallow_index_halts_serving_until_it_is_deep_enough() {
    let (_f, ctx) = gate(LONG);
    let mut p = Puller::new(ctx.clone(), None);
    let err = tick(
        &mut p,
        vec![resp(
            None,
            vec![channel(1, vec![opened(50, 500)])],
            50,
            100,
            5,
        )],
    )
    .unwrap_err();
    assert!(matches!(
        err,
        TickError::RetainedTooShallow {
            retained: 5,
            finality_depth: 10
        }
    ));
    assert_eq!(backing(&ctx, 1), None, "decisions not applied");
    assert!(ctx.ready(LONG).is_err());

    // Same view, now deep enough: applied in full although the follower
    // reports nothing changed.
    tick(&mut p, vec![resp(Some(point(50)), vec![], 50, 101, 100)]).unwrap();
    assert_eq!(backing(&ctx, 1), Some(Backing::new(500, 0)));
    assert!(ctx.ready(LONG).is_ok());

    // And a later shallow report halts again, immediately, even though
    // the last good tick is fresh.
    tick(&mut p, vec![resp(Some(point(50)), vec![], 50, 102, 3)]).unwrap_err();
    assert!(ctx.ready(LONG).is_err());
}

#[test]
fn sync_errors_keep_the_view_and_staleness_stops_serving() {
    let stale = Duration::from_millis(100);
    let (_f, ctx) = gate(stale);
    let mut p = Puller::new(ctx.clone(), None);
    tick(
        &mut p,
        vec![resp(
            None,
            vec![channel(1, vec![opened(50, 500)])],
            50,
            100,
            100,
        )],
    )
    .unwrap();
    assert!(ctx.ready(stale).is_ok());
    assert!(
        ctx.handle_spend(&http::HeaderMap::new(), "/x").status
            != http::StatusCode::SERVICE_UNAVAILABLE
    );

    tick(&mut p, vec![Err(ClientError::Transport("down".into()))]).unwrap_err();
    // Last-known decisions stay while within the staleness bound...
    assert_eq!(backing(&ctx, 1), Some(Backing::new(500, 0)));
    assert!(ctx.ready(stale).is_ok());
    std::thread::sleep(stale + Duration::from_millis(50));
    // ...and beyond it, neither readiness nor spends.
    assert!(ctx.ready(stale).is_err());
    let wire = ctx.handle_spend(&http::HeaderMap::new(), "/x");
    assert_eq!(wire.status, http::StatusCode::SERVICE_UNAVAILABLE);
    let wire = ctx.handle_refund(&http::HeaderMap::new(), "/x");
    assert_eq!(wire.status, http::StatusCode::SERVICE_UNAVAILABLE);

    // Recovery: next good tick serves again.
    tick(&mut p, vec![resp(Some(point(50)), vec![], 50, 101, 100)]).unwrap();
    assert!(ctx.ready(stale).is_ok());

    let body = ctx.render_metrics(Duration::from_secs(30));
    for verb in ["spend", "refund"] {
        assert!(body.contains(&format!(
            "subbit_gate_requests_total{{verb=\"{verb}\",outcome=\"failed\",reason=\"index_not_serving\"}} 1\n"
        )));
    }
}

#[test]
fn watch_reports_serving_transitions_only() {
    let stale = Duration::from_millis(100);
    let (_f, ctx) = gate(stale);
    let mut p = Puller::new(ctx.clone(), None);
    let mut w = Watch::default();
    let down = || vec![Err(ClientError::Transport("down".into()))];
    let up = |tip| vec![resp(Some(point(50)), vec![], 50, tip, 100)];

    // First observation always reports, here "not serving" (never applied).
    let t = tick(&mut p, down());
    assert_eq!(w.observe(&t, ctx.serving()), Some(false));
    let t = tick(&mut p, down());
    assert_eq!(w.observe(&t, ctx.serving()), None);

    let t = tick(&mut p, up(100));
    assert_eq!(w.observe(&t, ctx.serving()), Some(true));
    let t = tick(&mut p, up(101));
    assert_eq!(w.observe(&t, ctx.serving()), None);

    // Failing ticks within the staleness bound still serve.
    let t = tick(&mut p, down());
    assert_eq!(w.observe(&t, ctx.serving()), None);
    std::thread::sleep(stale + Duration::from_millis(50));
    let t = tick(&mut p, down());
    assert_eq!(w.observe(&t, ctx.serving()), Some(false));
    let t = tick(&mut p, up(102));
    assert_eq!(w.observe(&t, ctx.serving()), Some(true));
}

#[test]
fn gone_resets_and_resyncs_from_origin() {
    let (_f, ctx) = gate(LONG);
    let mut p = Puller::new(ctx.clone(), None);
    tick(
        &mut p,
        vec![resp(
            None,
            vec![channel(1, vec![opened(50, 500)])],
            50,
            100,
            100,
        )],
    )
    .unwrap();
    let t = tick(
        &mut p,
        vec![
            Err(ClientError::Gone),
            resp(None, vec![channel(2, vec![opened(50, 800)])], 50, 101, 100),
        ],
    )
    .unwrap();
    assert!(t.report.reset);
    assert_eq!(t.recomputed, BTreeSet::from([keytag(1), keytag(2)]));
    assert_eq!(backing(&ctx, 1), None);
    assert_eq!(backing(&ctx, 2), Some(Backing::new(800, 0)));
}
