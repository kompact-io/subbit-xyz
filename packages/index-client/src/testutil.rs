//! Shared test fixtures.

use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use subbit_core::{Duration, Hash28, Hash32, Tag, VerifyingKey};
use subbit_index_dto_http::{
    Channel, ConstantsExt, Item, Line, OutputReference, Point, SearchChannelsResponse, Stagish,
};
use subbit_l1_dto::{Asset, Constants};

pub fn block_on<F: Future>(f: F) -> F::Output {
    let mut cx = Context::from_waker(Waker::noop());
    let mut f = pin!(f);
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

/// Block at `height`, slot `10 * height`.
pub fn point(height: u64) -> Point {
    let mut h = [0u8; 32];
    h[..8].copy_from_slice(&height.to_be_bytes());
    Point {
        slot: height * 10,
        hash: Hash32::from(h),
        height,
    }
}

pub fn key(n: u8) -> ConstantsExt {
    ConstantsExt {
        constants: Constants::new(
            Tag::from(b"t".as_slice()),
            Asset::Lovelace,
            VerifyingKey::from([0u8; 32]),
            Hash28::from([0u8; 28]),
            Hash28::from([n; 28]),
            Duration::from_millis(0),
        ),
        delegation: None,
    }
}

/// Item created at block `height`.
pub fn item(height: u64, stage: Stagish) -> Item {
    let mut h = [0u8; 32];
    h[0] = 0xAA;
    h[8..16].copy_from_slice(&height.to_be_bytes());
    Item {
        created_at: point(height),
        txo_ref: OutputReference {
            tx_hash: Hash32::from(h),
            index: 0,
        },
        stage,
    }
}

pub fn opened(height: u64) -> Item {
    item(
        height,
        Stagish::Opened {
            amount: 1,
            subbed: 0,
        },
    )
}

pub fn channel(n: u8, lines: Vec<Vec<Item>>) -> Channel {
    Channel {
        constants_ext: key(n),
        lines: lines.into_iter().map(Line).collect(),
    }
}

/// Response whose tip is `tip` and retained depth `depth`.
pub fn resp(
    intersect: Option<Point>,
    items: Vec<Channel>,
    at: u64,
    tip: u64,
    depth: u64,
    more: bool,
) -> SearchChannelsResponse {
    SearchChannelsResponse {
        intersect,
        items,
        point: point(at),
        more,
        ledger_tip: point(tip),
        retained_depth: depth,
    }
}
