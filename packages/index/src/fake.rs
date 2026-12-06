//! In-memory index for tests and benches, served over the real route.
//!
//! No chain: every channel is one `Opened` item at height 0, the tip far
//! above it (clearing any `finality_depth`), moving one block per change.
//! A client at the tip gets an empty page; any other gets everything from
//! origin, which a `Follower` takes as a restart.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use subbit_index_dto_http::{
    Channel, ConstantsExt, Item, Line, OutputReference, Point, SearchChannelsRequest,
    SearchChannelsResponse, Stagish,
};
use subbit_l1_dto::Constants;
use tokio::sync::watch;

use crate::metrics::Metrics;
use crate::server::{Source, router};
use crate::state::SearchError;

const BASE_HEIGHT: u64 = 1_000_000;

pub struct Fake {
    state: Mutex<State>,
    /// The newest point a request carried.
    applied: watch::Sender<Option<Point>>,
}

struct State {
    channels: BTreeMap<ConstantsExt, Channel>,
    version: u64,
    next_txo: u64,
}

impl Fake {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                channels: BTreeMap::new(),
                version: 0,
                next_txo: 0,
            }),
            applied: watch::Sender::new(None),
        })
    }

    /// Returns the bound address. Serves until the runtime stops.
    pub async fn serve(self: &Arc<Self>, listen: SocketAddr) -> std::io::Result<SocketAddr> {
        let listener = tokio::net::TcpListener::bind(listen).await?;
        let addr = listener.local_addr()?;
        let app = router(self.clone(), Arc::new(Metrics::default()));
        tokio::spawn(async move { axum::serve(listener, app).await });
        Ok(addr)
    }

    /// Replaces the channel. Returns the new tip, for [`Self::applied`].
    pub fn open(&self, constants: Constants, amount: u64, subbed: u64) -> Point {
        self.open_all([(constants, amount, subbed)])
    }

    pub fn open_all(&self, channels: impl IntoIterator<Item = (Constants, u64, u64)>) -> Point {
        let mut state = self.state.lock().expect("fake index lock");
        state.version += 1;
        let next = tip(state.version);
        for (constants, amount, subbed) in channels {
            let constants_ext = ConstantsExt {
                constants,
                delegation: None,
            };
            let index = state.next_txo;
            state.next_txo += 1;
            let item = Item {
                created_at: genesis(),
                txo_ref: OutputReference {
                    tx_hash: next.hash,
                    index,
                },
                stage: Stagish::Opened { amount, subbed },
            };
            state.channels.insert(
                constants_ext.clone(),
                Channel {
                    constants_ext,
                    lines: vec![Line(vec![item])],
                },
            );
        }
        next
    }

    /// Waits until a client asks from `point` or later.
    pub async fn applied(&self, point: Point) {
        self.applied
            .subscribe()
            .wait_for(|p| p.is_some_and(|p| p.height >= point.height))
            .await
            .expect("sender lives in self");
    }
}

impl Source for Fake {
    fn search(&self, req: &SearchChannelsRequest) -> Result<SearchChannelsResponse, SearchError> {
        let newest = req.points.first().copied();
        if newest.is_some() {
            self.applied.send_replace(newest);
        }
        let state = self.state.lock().expect("fake index lock");
        let tip = tip(state.version);
        let (intersect, items) = if newest == Some(tip) {
            (Some(tip), vec![])
        } else {
            (None, state.channels.values().cloned().collect())
        };
        Ok(SearchChannelsResponse {
            intersect,
            items,
            point: tip,
            more: false,
            ledger_tip: tip,
            retained_depth: tip.height,
        })
    }
}

fn genesis() -> Point {
    Point {
        slot: 0,
        hash: [0xff; 32].into(),
        height: 0,
    }
}

fn tip(version: u64) -> Point {
    let height = BASE_HEIGHT + version;
    let mut hash = [0u8; 32];
    hash[..8].copy_from_slice(&version.to_be_bytes());
    Point {
        slot: height,
        hash: hash.into(),
        height,
    }
}
