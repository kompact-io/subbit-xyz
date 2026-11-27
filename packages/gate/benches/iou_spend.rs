//! Cost of folding an IOU and its spend into one `Db` merge
//! (`apply_iou_and_spend`) versus the old two merges
//! (`apply_iou` then `apply_spend`), uncontended and contended, plus
//! the cost of `verify_iou` for scale.
//!
//! IOUs are unverified (zero signature): `Db` never checks signatures.
//!
//! Run with: `cargo bench -p subbit-gate --bench iou_spend`
use std::{
    cell::Cell,
    hint::black_box,
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

use criterion::{Criterion, criterion_group};
use tempfile::NamedTempFile;

use subbit_core::{Iou, Signature, Tag, VerifyingKey};
use subbit_gate::channel_ops::{IouSpend, apply_iou, apply_iou_and_spend, apply_spend};
use subbit_gate::db::{self, BufferConfig, Db, ExposureConfig};
use subbit_gate::{Aux, Backing, Bucket, Channel, Keytag};

const COST: u64 = 1;
const BASE: u64 = 1_000_000_000;
const POOL: usize = 256;
const CONTENDED_KEYS: usize = 4;
const CONTENDED_THREADS: &[usize] = &[4, 16];
const RUN_DURATION: Duration = Duration::from_secs(2);

fn key(i: usize) -> Keytag {
    let mut buf = vec![0u8; 35];
    buf[..8].copy_from_slice(&(i as u64).to_le_bytes());
    Keytag::from(buf)
}

fn iou(amount: u64) -> Iou {
    Iou::new(amount, Signature::from([0u8; 64]))
}

fn funded() -> Channel {
    Channel::new(
        Some(Backing::new(u64::MAX / 2, 0)),
        Some(iou(BASE)),
        0,
        Bucket::default(),
        Aux::default(),
        None,
    )
}

fn open_db(keys: usize) -> (NamedTempFile, Db, Vec<Keytag>) {
    let file = NamedTempFile::new().unwrap();
    let db = Db::open(db::Config {
        db_path: file.path().to_str().unwrap().to_string(),
        // Exposure checkpoints are a separate durability mechanism,
        // off here so only the merge path is measured.
        exposure: ExposureConfig {
            max_cumulative_exposure: u64::MAX,
            single_write_threshold: u64::MAX,
            max_checkpoint_interval: Duration::from_secs(3600),
        },
        buffer: BufferConfig::default(),
    })
    .unwrap();
    let keys: Vec<_> = (0..keys).map(key).collect();
    for k in &keys {
        db.upsert(funded(), k, Ok).unwrap();
    }
    (file, db, keys)
}

fn two_merges(db: &Db, k: &Keytag, amount: u64) -> Result<(), ()> {
    db.update_exposed(k, apply_iou(iou(amount)))
        .map_err(|_| ())?;
    db.update_exposed(k, apply_spend(COST)).map_err(|_| ())?;
    Ok(())
}

fn one_merge(db: &Db, k: &Keytag, amount: u64) -> Result<(), ()> {
    let mut report = None;
    db.update_exposed(k, apply_iou_and_spend(Some(iou(amount)), COST, &mut report))
        .map_err(|_| ())?;
    let IouSpend { spend, .. } = report.unwrap();
    spend.map_err(|_| ())
}

fn uncontended(c: &mut Criterion) {
    let mut g = c.benchmark_group("uncontended");
    g.warm_up_time(Duration::from_millis(500));
    g.measurement_time(Duration::from_secs(3));
    g.sample_size(30);

    // With an IOU: strictly increasing per channel, rotating the pool.
    for (name, f) in [
        (
            "two_merges/iou+spend",
            two_merges as fn(&Db, &Keytag, u64) -> Result<(), ()>,
        ),
        ("one_merge/iou+spend", one_merge),
    ] {
        let (_file, db, keys) = open_db(POOL);
        let next = Cell::new(0usize);
        let amounts: Vec<Cell<u64>> = (0..POOL).map(|_| Cell::new(BASE)).collect();
        g.bench_function(name, |b| {
            b.iter(|| {
                let i = next.get() % POOL;
                next.set(next.get() + 1);
                let amount = amounts[i].get() + 1;
                amounts[i].set(amount);
                f(&db, &keys[i], amount).unwrap();
            })
        });
    }

    // Auth only: the no-IOU path must not have regressed.
    {
        let (_file, db, keys) = open_db(POOL);
        let next = Cell::new(0usize);
        g.bench_function("spend_only/apply_spend", |b| {
            b.iter(|| {
                let i = next.get() % POOL;
                next.set(next.get() + 1);
                db.update_exposed(&keys[i], apply_spend(COST)).unwrap();
            })
        });
    }
    {
        let (_file, db, keys) = open_db(POOL);
        let next = Cell::new(0usize);
        g.bench_function("spend_only/apply_iou_and_spend_none", |b| {
            b.iter(|| {
                let i = next.get() % POOL;
                next.set(next.get() + 1);
                let mut report = None;
                db.update_exposed(&keys[i], apply_iou_and_spend(None, COST, &mut report))
                    .unwrap();
                black_box(report);
            })
        });
    }
    g.finish();
}

fn verify(c: &mut Criterion) {
    let (sk, pk) = cryptoxide::ed25519::keypair(&[7u8; 32]);
    let vk = VerifyingKey::from(pk);
    let tag = Tag::from(b"tag".to_vec());
    let tbs = subbit_core::TagTbs::new(tag.clone(), 123).to_vec();
    let signed = Iou::new(
        123,
        Signature::from(cryptoxide::ed25519::signature(&tbs, &sk)),
    );
    assert!(subbit_core::crypto::verify_iou(&vk, &tag, &signed));
    let mut g = c.benchmark_group("verify");
    g.warm_up_time(Duration::from_millis(500));
    g.measurement_time(Duration::from_secs(2));
    g.bench_function("verify_iou", |b| {
        b.iter(|| {
            black_box(subbit_core::crypto::verify_iou(
                &vk,
                &tag,
                black_box(&signed),
            ))
        })
    });
    g.finish();
}

/// `threads` hammering `CONTENDED_KEYS` channels for `RUN_DURATION`.
/// IOU amounts come from a shared per-key counter; a thread that loses
/// the race (`OldIou`) draws a fresh amount and retries, and only
/// completed requests count.
fn contended_run(f: fn(&Db, &Keytag, u64) -> Result<(), ()>, threads: usize) -> (u64, u64) {
    let (_file, db, keys) = open_db(CONTENDED_KEYS);
    let counters: Vec<AtomicU64> = (0..CONTENDED_KEYS).map(|_| AtomicU64::new(BASE)).collect();
    let done = AtomicU64::new(0);
    let retries = AtomicU64::new(0);
    let deadline = Instant::now() + RUN_DURATION;
    thread::scope(|s| {
        for t in 0..threads {
            let (db, keys, counters, done, retries) = (&db, &keys, &counters, &done, &retries);
            s.spawn(move || {
                let (mut ops, mut lost) = (0u64, 0u64);
                let mut n = t;
                while Instant::now() < deadline {
                    let i = n % CONTENDED_KEYS;
                    n += 1;
                    loop {
                        let amount = counters[i].fetch_add(1, Ordering::Relaxed) + 1;
                        if f(db, &keys[i], amount).is_ok() {
                            ops += 1;
                            break;
                        }
                        lost += 1;
                    }
                }
                done.fetch_add(ops, Ordering::Relaxed);
                retries.fetch_add(lost, Ordering::Relaxed);
            });
        }
    });
    (
        done.load(Ordering::Relaxed),
        retries.load(Ordering::Relaxed),
    )
}

fn contended() {
    println!("\ncontended: {CONTENDED_KEYS} keys, {RUN_DURATION:?} per run");
    for &threads in CONTENDED_THREADS {
        for (name, f) in [
            (
                "two_merges",
                two_merges as fn(&Db, &Keytag, u64) -> Result<(), ()>,
            ),
            ("one_merge", one_merge),
        ] {
            let (ops, lost) = contended_run(f, threads);
            println!(
                "{name:<12} threads={threads:<3} ops={ops:<10} req/s={:<10.0} oldiou_retries={lost}",
                ops as f64 / RUN_DURATION.as_secs_f64()
            );
        }
    }
}

criterion_group!(benches, uncontended, verify);

fn main() {
    benches();
    Criterion::default().configure_from_args().final_summary();
    contended();
}
