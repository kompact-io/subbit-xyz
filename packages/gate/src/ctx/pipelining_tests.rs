//! Protocol-level concurrency: many threads drive `Ctx::spend` and
//! `Ctx::refund` on shared channels, under a default write buffer and a
//! tiny one (so flushes and `draining` happen mid-test).

use std::{
    sync::{
        Arc, Barrier,
        atomic::{AtomicU64, Ordering},
    },
    thread,
};

use subbit_core::{Duration, Iou, Signature, Tag, VerifyingKey};
use subbit_l2_dto::{Asset, Error, Network, Terms};

use crate::{
    Ctx, Keytag,
    catalog::{Catalog, CatalogDto},
    crypto::mac,
    db::{self, BufferConfig, Db},
};

fn buffers() -> [(&'static str, BufferConfig); 2] {
    [
        ("default", BufferConfig::default()),
        (
            "tiny",
            BufferConfig {
                max_pending: 25,
                ..BufferConfig::default()
            },
        ),
    ]
}

fn ctx_with(buffer: BufferConfig) -> Ctx {
    let file = tempfile::NamedTempFile::new().unwrap();
    let db = Arc::new(
        Db::open(db::Config {
            db_path: file.path().to_string_lossy().to_string(),
            buffer,
            ..Default::default()
        })
        .unwrap(),
    );
    Ctx::new(
        db,
        Arc::new(mac::Mac::new(mac::Key::default())),
        Arc::new(
            Catalog::new(CatalogDto {
                resources: std::collections::BTreeMap::new(),
            })
            .unwrap(),
        ),
        Arc::new(Terms {
            network: Network::Preprod,
            script: subbit_core::Hash28::from([0u8; 28]),
            asset: Asset::Lovelace,
            provider: subbit_core::Hash28::from([0u8; 28]),
            close_period: Duration::from_secs(900),
            confirmation_depth: 3,
            min_iou_amount: 0,
            catalog: CatalogDto {
                resources: std::collections::BTreeMap::new(),
            },
            reference_script: None,
        }),
        Arc::new(crate::mutual::Unsupported),
        vec![],
        None,
        10,
    )
}

struct Chan {
    sk: [u8; 64],
    keytag: Keytag,
    tag: Tag,
}

impl Chan {
    fn seeded(ctx: &Ctx, seed: u8, committed: u64) -> Self {
        let (sk, pk) = cryptoxide::ed25519::keypair(&[seed; 32]);
        let tag = Tag::from(b"t".to_vec());
        let keytag = Keytag::new(VerifyingKey::from(pk), tag.clone());
        ctx.seed_channel_for_test(&keytag, committed);
        Self { sk, keytag, tag }
    }

    fn iou(&self, amount: u64) -> Iou {
        let tbs = subbit_core::TagTbs::new(self.tag.clone(), amount).to_vec();
        Iou::new(
            amount,
            Signature::from(cryptoxide::ed25519::signature(&tbs, &self.sk)),
        )
    }

    fn committed(&self, ctx: &Ctx) -> u64 {
        ctx.get(&self.keytag).unwrap().committed().unwrap()
    }

    fn spent(&self, ctx: &Ctx) -> u64 {
        ctx.get(&self.keytag).unwrap().spent()
    }
}

#[test]
fn concurrent_auth_only_spends_take_exactly_the_runway() {
    const R: u64 = 1_003;
    const C: u64 = 10;
    const THREADS: usize = 8;
    const PER_THREAD: usize = 50; // 400 attempts > R / C = 100
    for (name, buffer) in buffers() {
        let ctx = ctx_with(buffer);
        let chan = Chan::seeded(&ctx, 1, R);
        let barrier = Barrier::new(THREADS);
        let ok = AtomicU64::new(0);
        let broke = AtomicU64::new(0);
        thread::scope(|s| {
            for _ in 0..THREADS {
                s.spawn(|| {
                    barrier.wait();
                    for _ in 0..PER_THREAD {
                        match ctx.spend(&chan.keytag, None, C) {
                            Ok(_) => ok.fetch_add(1, Ordering::Relaxed),
                            Err(Error::InsufficientFunds) => broke.fetch_add(1, Ordering::Relaxed),
                            Err(e) => panic!("{name}: unexpected {e:?}"),
                        };
                    }
                });
            }
        });
        let won = R / C;
        assert_eq!(ok.load(Ordering::Relaxed), won, "{name}");
        assert_eq!(
            broke.load(Ordering::Relaxed),
            (THREADS * PER_THREAD) as u64 - won,
            "{name}"
        );
        assert_eq!(chan.spent(&ctx), won * C, "{name}");
        let (ious, iou_funds, spent, refunded) = ctx.metrics().funds_for_test();
        assert_eq!(
            (ious, iou_funds, spent, refunded),
            (0, 0, won * C, 0),
            "{name}"
        );
    }
}

#[test]
fn a_top_up_iou_never_loses_its_runway_to_racing_spenders() {
    const ROUNDS: u64 = 200;
    const SPENDERS: usize = 4;
    const ATTEMPTS: usize = 6;
    const C: u64 = 10;
    for (name, buffer) in buffers() {
        let ctx = ctx_with(buffer);
        let chan = Chan::seeded(&ctx, 2, 25);
        let initial = chan.committed(&ctx);
        for round in 0..ROUNDS {
            // Spenders hammer the channel dry; the IOU adds exactly one
            // request's worth, which only its own request may take.
            let iou = chan.iou(chan.committed(&ctx) + C);
            let barrier = Barrier::new(SPENDERS + 1);
            thread::scope(|s| {
                for _ in 0..SPENDERS {
                    s.spawn(|| {
                        barrier.wait();
                        for _ in 0..ATTEMPTS {
                            match ctx.spend(&chan.keytag, None, C) {
                                Ok(_) | Err(Error::InsufficientFunds) => {}
                                Err(e) => panic!("{name}: spender {e:?}"),
                            }
                        }
                    });
                }
                s.spawn(|| {
                    barrier.wait();
                    ctx.spend(&chan.keytag, Some(iou), C).unwrap_or_else(|e| {
                        panic!("{name}: round {round}: IOU request lost its runway: {e:?}")
                    });
                });
            });
        }
        let committed = chan.committed(&ctx);
        assert_eq!(committed, initial + ROUNDS * C, "{name}");
        assert!(chan.spent(&ctx) <= committed, "{name}");
        let (ious, iou_funds, spent, _) = ctx.metrics().funds_for_test();
        assert_eq!(ious, ROUNDS, "{name}");
        assert_eq!(iou_funds, ROUNDS * C, "{name}");
        assert_eq!(spent, chan.spent(&ctx), "{name}");
    }
}

#[test]
fn reordered_ious_leave_the_newer_one() {
    const ROUNDS: u64 = 200;
    const C: u64 = 1;
    for (name, buffer) in buffers() {
        let ctx = ctx_with(buffer);
        let chan = Chan::seeded(&ctx, 3, 100);
        let initial = chan.committed(&ctx);
        let (mut both, mut reordered) = (0u64, 0u64);
        let mut a_oks = 0u64;
        for _ in 0..ROUNDS {
            let base = chan.committed(&ctx);
            let (a, b) = (chan.iou(base + 10), chan.iou(base + 20));
            let barrier = Barrier::new(2);
            let (ra, rb) = thread::scope(|s| {
                let ha = s.spawn(|| {
                    barrier.wait();
                    ctx.spend(&chan.keytag, Some(a), C)
                });
                let hb = s.spawn(|| {
                    barrier.wait();
                    ctx.spend(&chan.keytag, Some(b), C)
                });
                (ha.join().unwrap(), hb.join().unwrap())
            });
            assert!(rb.is_ok(), "{name}: the newer IOU must land: {rb:?}");
            match ra {
                Ok(_) => {
                    both += 1;
                    a_oks += 1;
                }
                Err(Error::OldIou) => reordered += 1,
                Err(e) => panic!("{name}: older IOU got {e:?}"),
            }
            assert_eq!(chan.committed(&ctx), base + 20, "{name}");
        }
        assert_eq!(both + reordered, ROUNDS, "{name}");
        let (ious, iou_funds, _, _) = ctx.metrics().funds_for_test();
        assert_eq!(ious, ROUNDS + a_oks, "{name}");
        assert_eq!(iou_funds, chan.committed(&ctx) - initial, "{name}");
    }
}

#[test]
fn spends_interleaved_with_refunds_keep_only_the_unrefunded_charge() {
    const THREADS: usize = 8;
    const PER_THREAD: usize = 60;
    for (name, buffer) in buffers() {
        let ctx = ctx_with(buffer);
        // Tight enough that some spends fail, loose enough that many succeed.
        let chan = Chan::seeded(&ctx, 4, 1_500);
        let barrier = Barrier::new(THREADS);
        let kept = AtomicU64::new(0);
        let charged = AtomicU64::new(0);
        let refunded = AtomicU64::new(0);
        thread::scope(|s| {
            for t in 0..THREADS {
                let (ctx, chan, barrier) = (&ctx, &chan, &barrier);
                let (kept, charged, refunded) = (&kept, &charged, &refunded);
                s.spawn(move || {
                    barrier.wait();
                    for i in 0..PER_THREAD {
                        let c = 3 + ((t + i) % 5) as u64;
                        let r = (i % 4) as u64 % (c + 1);
                        match ctx.spend(&chan.keytag, None, c) {
                            Ok(_) => {
                                charged.fetch_add(c, Ordering::Relaxed);
                                if r > 0 {
                                    ctx.refund(&chan.keytag, r).unwrap();
                                    refunded.fetch_add(r, Ordering::Relaxed);
                                }
                                kept.fetch_add(c - r, Ordering::Relaxed);
                            }
                            Err(Error::InsufficientFunds) => {}
                            Err(e) => panic!("{name}: {e:?}"),
                        }
                    }
                });
            }
        });
        let kept = kept.load(Ordering::Relaxed);
        assert_eq!(chan.spent(&ctx), kept, "{name}");
        let (_, _, spent, refunds) = ctx.metrics().funds_for_test();
        assert_eq!(spent, charged.load(Ordering::Relaxed), "{name}");
        assert_eq!(refunds, refunded.load(Ordering::Relaxed), "{name}");
        assert_eq!(spent - refunds, kept, "{name}");
    }
}
