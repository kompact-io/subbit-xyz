//! One refresh as a value owning everything it needs: `Ctx::refresh_begin`
//! hands out a [`RefreshJob`], `run` does the I/O without touching the `Ctx`,
//! `Ctx::refresh_finish` folds the result in. Lets wasm (which can't hold a
//! `Ctx` borrow across an `await`) keep the `Ctx` readable meanwhile.
//!
//! Both lineage sources end in a [`Follower`]: index mode syncs against
//! `subbit-index`; Floe mode ticks a local `IndexState` (same
//! `subbit_index::ingest::tick` as the server) from Floe deltas and syncs
//! against it in-process.

use std::sync::{Arc, RwLock};

use floe_dto_http::query::Utxo;
use subbit_floe::ChannelSpec;
use subbit_index::ingest::{Fork, SharedState, tick};
use subbit_index::state::{IndexState, SearchError, StateConfig};
use subbit_index_client::Follower;

use crate::Error;

/// Nothing trimmed: the console shows whole lines, and a local state has no
/// clients to protect from big pages.
pub(crate) const LOCAL_STATE: StateConfig = StateConfig {
    retained_depth: u32::MAX as u64,
    reorg_margin: 10,
    max_page_size: 1000,
};

const LOCAL_PAGE: u32 = 1000;

pub(crate) fn spec() -> ChannelSpec {
    ChannelSpec {
        validator_hash: <[u8; 28]>::from(subbit_tx::VALIDATOR.hash),
        min_ada_buffer: subbit_tx::MIN_ADA_BUFFER,
    }
}

/// Floe mode's in-process cache. Cloning copies it.
#[derive(Default)]
pub(crate) struct LocalIndex(Option<SharedState>);

impl std::fmt::Debug for LocalIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "LocalIndex(..)"
        } else {
            "LocalIndex(empty)"
        })
    }
}

impl Clone for LocalIndex {
    fn clone(&self) -> Self {
        Self(
            self.0
                .as_ref()
                .map(|s| Arc::new(RwLock::new(s.read().expect("state lock").clone()))),
        )
    }
}

impl LocalIndex {
    pub(crate) fn clear(&mut self) {
        self.0 = None;
    }

    pub(crate) fn set(&mut self, state: IndexState) {
        self.0 = Some(Arc::new(RwLock::new(state)));
    }

    pub(crate) fn handle(&mut self) -> SharedState {
        Arc::clone(
            self.0
                .get_or_insert_with(|| Arc::new(RwLock::new(IndexState::new(spec(), LOCAL_STATE)))),
        )
    }

    pub(crate) fn snapshot(&self) -> Option<Vec<u8>> {
        self.0.as_ref()?.read().expect("state lock").snapshot()
    }
}

/// The request/apply loop `subbit_index_client::sync` runs, in-process. On
/// `Gone` it restarts from origin, once.
pub(crate) fn local_sync(state: &IndexState, follower: &mut Follower) -> Result<(), Error> {
    let mut reset = false;
    loop {
        match state.search(&follower.request(Some(LOCAL_PAGE))) {
            Ok(resp) => {
                let more = resp.more;
                follower.apply(resp);
                if !more {
                    return Ok(());
                }
            }
            Err(SearchError::Gone) if !reset => {
                reset = true;
                follower.reset();
            }
            Err(e) => return Err(Error::Index(e.to_string())),
        }
    }
}

pub(crate) enum LineageJob {
    /// A copy of the follower: the `Ctx` keeps serving its own meanwhile.
    Index { url: String, follower: Follower },
    Floe {
        state: SharedState,
        follower: Follower,
    },
}

impl LineageJob {
    pub(crate) fn into_follower(self) -> Follower {
        match self {
            Self::Index { follower, .. } | Self::Floe { follower, .. } => follower,
        }
    }
}

pub struct RefreshJob {
    pub(crate) epoch: u64,
    pub(crate) floe_url: String,
    pub(crate) validators: std::collections::BTreeSet<cardano_sdk::Hash<28>>,
    pub(crate) want_live: bool,
    /// Read with the live set: the known providers' reference scripts.
    pub(crate) reference_keys: Vec<floe_dto_http::query::TxoRef>,
    pub(crate) lineage: LineageJob,
    pub(crate) live: Option<Vec<Utxo>>,
    pub(crate) references: Vec<Utxo>,
    pub(crate) error: Option<Error>,
}

impl RefreshJob {
    pub fn floe_url(&self) -> &str {
        &self.floe_url
    }

    /// A failure before `run` could start (no client).
    pub fn fail(&mut self, message: String) {
        self.error = Some(Error::Floe(message));
    }

    /// With a `fork` (`None` for a client that can't be duplicated) the
    /// `ReadTx` calls run concurrently. A failure is kept and reported by
    /// `Ctx::refresh_finish` with whatever progress was made.
    pub async fn run<B: floe_client::Backend>(&mut self, backend: &mut B, fork: Option<Fork<B>>) {
        if let Err(e) = self.fetch(backend, fork).await {
            self.error = Some(e);
        }
    }

    async fn fetch<B: floe_client::Backend>(
        &mut self,
        backend: &mut B,
        fork: Option<Fork<B>>,
    ) -> Result<(), Error> {
        if self.want_live {
            let mut validators = self.validators.clone();
            if validators.is_empty() {
                validators.insert(subbit_tx::VALIDATOR.hash);
            }
            let floe = |e: floe_client::Error| Error::Floe(e.to_string());
            let live = crate::discover_live(backend, &validators)
                .await
                .map_err(floe)?;
            self.references = crate::read_unspent(backend, self.reference_keys.clone())
                .await
                .map_err(floe)?;
            self.live = Some(live);
        }
        match &mut self.lineage {
            LineageJob::Index { url, follower } => {
                let mut client = subbit_index_client::http::json::Client::new(url.trim())
                    .map_err(|e| Error::Index(e.to_string()))?;
                subbit_index_client::sync(follower, &mut client, None)
                    .await
                    .map_err(|e| Error::Index(e.to_string()))?;
            }
            LineageJob::Floe { state, follower } => {
                tick(backend, &spec(), state, None, fork)
                    .await
                    .map_err(|e| Error::Floe(e.to_string()))?;
                local_sync(&state.read().expect("state lock"), follower)?;
            }
        }
        Ok(())
    }
}

// 2: the follower export changed shape.
const ENVELOPE_VERSION: u8 = 2;
pub(crate) const MODE_INDEX: u8 = 0;
pub(crate) const MODE_FLOE: u8 = 1;

/// The sync state plus what it is the state of, so an import into another
/// setup is recognised.
#[derive(minicbor::Encode, minicbor::Decode)]
pub(crate) struct Envelope {
    #[n(0)]
    version: u8,
    #[n(1)]
    mode: u8,
    #[n(2)]
    key: String,
    /// `Follower::export` (index mode) or `IndexState::snapshot` (Floe).
    #[n(3)]
    #[cbor(with = "minicbor::bytes")]
    payload: Vec<u8>,
}

impl Envelope {
    pub(crate) fn new(mode: u8, key: String, payload: Vec<u8>) -> Self {
        Self {
            version: ENVELOPE_VERSION,
            mode,
            key,
            payload,
        }
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        minicbor::to_vec(self).expect("encoding to a Vec cannot fail")
    }

    /// `None` unless this version, `mode` and `key`.
    pub(crate) fn open(bytes: &[u8], mode: u8, key: &str) -> Option<Vec<u8>> {
        let e: Envelope = minicbor::decode(bytes).ok()?;
        (e.version == ENVELOPE_VERSION && e.mode == mode && e.key == key).then_some(e.payload)
    }
}

/// Empty before anything has synced.
pub(crate) fn export_state(
    index_mode: bool,
    key: String,
    follower: &Follower,
    local: &LocalIndex,
) -> Vec<u8> {
    let (mode, payload) = if index_mode {
        if follower.ledger_tip().is_none() {
            return Vec::new();
        }
        (MODE_INDEX, follower.export())
    } else {
        match local.snapshot() {
            Some(p) => (MODE_FLOE, p),
            None => return Vec::new(),
        }
    };
    Envelope::new(mode, key, payload).encode()
}

/// `None` for another mode or key, or bytes that don't decode.
pub(crate) fn import_state(
    bytes: &[u8],
    index_mode: bool,
    key: &str,
) -> Option<(Follower, Option<IndexState>)> {
    if bytes.is_empty() {
        return None;
    }
    let mode = if index_mode { MODE_INDEX } else { MODE_FLOE };
    let payload = Envelope::open(bytes, mode, key)?;
    if index_mode {
        Follower::import(&payload).ok().map(|f| (f, None))
    } else {
        let state = IndexState::restore(spec(), LOCAL_STATE, &payload).ok()?;
        let mut f = Follower::new();
        local_sync(&state, &mut f).ok()?;
        Some((f, Some(state)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SyncConfig {
    /// The index URL, or the Floe URL and network. `Ctx::sync_merge` ignores a
    /// [`Batch`] for another key.
    pub key: String,
    /// Index mode when set, else Floe mode.
    pub index_url: Option<String>,
    /// The live set comes from Floe in both modes.
    pub floe_url: String,
    pub validators: Vec<cardano_sdk::Hash<28>>,
}

/// From a [`Syncer`] to `Ctx::sync_merge`, as CBOR.
#[derive(Debug, Clone, minicbor::Encode, minicbor::Decode)]
pub struct Batch {
    #[n(0)]
    pub key: String,
    #[n(1)]
    pub delta: subbit_index_client::Delta,
    #[n(2)]
    pub live: Option<Vec<Utxo>>,
}

impl Batch {
    pub fn encode(&self) -> Vec<u8> {
        minicbor::to_vec(self).expect("encoding to a Vec cannot fail")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Progress {
    /// `"index"`, `"history"` (waiting on Floe's rows), `"spends"` (resolving
    /// end-markers' blocks), `"live"`, `"done"`.
    pub phase: &'static str,
    pub pages: usize,
    pub channels: usize,
    /// `"spends"`: resolved so far, of `total`.
    pub done: usize,
    pub total: usize,
    pub tip_height: u64,
    /// `"done"`: live txos fetched.
    pub txos: usize,
}

/// Small enough that merging one is a short task.
pub const BATCH_CHANNELS: usize = 200;

/// Hands the live set to `emit` as one `Batch`; returns its size.
async fn fetch_live<B: floe_client::Backend>(
    client: &mut B,
    validators: &std::collections::BTreeSet<cardano_sdk::Hash<28>>,
    key: &str,
    emit: &std::cell::RefCell<impl FnMut(Option<Progress>, Vec<Batch>)>,
) -> Result<usize, Error> {
    let utxos = crate::discover_live(client, validators)
        .await
        .map_err(|e| Error::Floe(e.to_string()))?;
    let n = utxos.len();
    let batch = Batch {
        key: key.to_string(),
        delta: subbit_index_client::Delta::default(),
        live: Some(utxos),
    };
    (emit.borrow_mut())(None, vec![batch]);
    Ok(n)
}

/// The lineage sync apart from the `Ctx` it feeds (the web app runs it in a
/// Web Worker). Owns only the sync state and hands the `Ctx` changes as
/// [`Batch`]es as it goes. The CLI uses `Ctx::refresh_all`; same follower,
/// local state and ingest.
pub struct Syncer {
    config: SyncConfig,
    follower: Follower,
    local: LocalIndex,
}

impl Syncer {
    pub fn new(config: SyncConfig) -> Self {
        Self {
            config,
            follower: Follower::new(),
            local: LocalIndex::default(),
        }
    }

    pub fn config(&self) -> &SyncConfig {
        &self.config
    }

    /// The synced state is dropped when the key changes; returns whether kept.
    pub fn configure(&mut self, config: SyncConfig) -> bool {
        let keep = config.key == self.config.key;
        if !keep {
            self.follower = Follower::new();
            self.local.clear();
        }
        self.config = config;
        keep
    }

    fn index_mode(&self) -> bool {
        self.config.index_url.is_some()
    }

    pub fn export(&self) -> Vec<u8> {
        export_state(
            self.index_mode(),
            self.config.key.clone(),
            &self.follower,
            &self.local,
        )
    }

    /// `false` (state untouched) for another setup or bytes that don't decode.
    pub fn import(&mut self, bytes: &[u8]) -> bool {
        let Some((follower, state)) = import_state(bytes, self.index_mode(), &self.config.key)
        else {
            return false;
        };
        self.follower = follower;
        match state {
            Some(s) => self.local.set(s),
            None => self.local.clear(),
        }
        true
    }

    pub fn has_view(&self) -> bool {
        self.follower.ledger_tip().is_some()
    }

    /// The whole view, for a `Ctx` holding none yet (reload, replaced store).
    pub fn full(&self) -> Vec<Batch> {
        if !self.has_view() {
            return Vec::new();
        }
        self.batches(self.follower.full())
    }

    fn batches(&self, delta: subbit_index_client::Delta) -> Vec<Batch> {
        delta
            .split(BATCH_CHANNELS)
            .into_iter()
            .map(|delta| Batch {
                key: self.config.key.clone(),
                delta,
                live: None,
            })
            .collect()
    }

    fn progress(&self, phase: &'static str) -> Progress {
        Progress {
            phase,
            channels: self.follower.view().len(),
            tip_height: self.follower.ledger_tip().map_or(0, |t| t.height),
            ..Progress::default()
        }
    }

    /// Lineage and (with `live`) Floe's live set, concurrently on a forked
    /// client if `fork` is given. `emit` gets each batch when ready (lineage
    /// progress `None` for the live set's). Whatever was emitted before a
    /// failure stands and is what `export` saves.
    pub async fn run<B: floe_client::Backend>(
        &mut self,
        floe: &mut B,
        fork: Option<Fork<B>>,
        live: bool,
        emit: impl FnMut(Option<Progress>, Vec<Batch>),
    ) -> Result<usize, Error> {
        let emit = std::cell::RefCell::new(emit);
        let key = self.config.key.clone();
        let mut validators: std::collections::BTreeSet<_> =
            self.config.validators.iter().copied().collect();
        if validators.is_empty() {
            validators.insert(subbit_tx::VALIDATOR.hash);
        }
        let mut lineage_emit = |p: Progress, b: Vec<Batch>| (emit.borrow_mut())(Some(p), b);
        let mut own = live.then(|| fork.map(|f| f(&*floe))).flatten();
        let (lineage, txos) = match own.as_mut() {
            Some(client) => {
                let (lineage, txos) = futures_util::future::join(
                    self.run_lineage(floe, fork, &mut lineage_emit),
                    fetch_live(client, &validators, &key, &emit),
                )
                .await;
                (lineage, Some(txos))
            }
            None => {
                let lineage = self.run_lineage(floe, fork, &mut lineage_emit).await;
                let txos = if live {
                    Some(fetch_live(floe, &validators, &key, &emit).await)
                } else {
                    None
                };
                (lineage, txos)
            }
        };
        lineage?;
        let txos = txos.transpose()?.unwrap_or(0);
        (emit.borrow_mut())(
            Some(Progress {
                txos,
                ..self.progress("done")
            }),
            Vec::new(),
        );
        Ok(txos)
    }

    async fn run_lineage<B: floe_client::Backend>(
        &mut self,
        floe: &mut B,
        fork: Option<Fork<B>>,
        emit: &mut impl FnMut(Progress, Vec<Batch>),
    ) -> Result<(), Error> {
        match self.config.index_url.clone() {
            Some(url) => {
                emit(self.progress("index"), Vec::new());
                let mut client = subbit_index_client::http::json::Client::new(url.trim())
                    .map_err(|e| Error::Index(e.to_string()))?;
                let key = self.config.key.clone();
                let mut pages = 0;
                let mut follower = std::mem::take(&mut self.follower);
                let synced = subbit_index_client::sync_pages(
                    &mut follower,
                    &mut client,
                    None,
                    |f, applied| {
                        pages += 1;
                        let batches = f
                            .delta(&applied.changed)
                            .split(BATCH_CHANNELS)
                            .into_iter()
                            .map(|delta| Batch {
                                key: key.clone(),
                                delta,
                                live: None,
                            })
                            .collect();
                        let progress = Progress {
                            phase: "index",
                            pages,
                            channels: f.view().len(),
                            tip_height: f.ledger_tip().map_or(0, |t| t.height),
                            ..Progress::default()
                        };
                        emit(progress, batches);
                    },
                )
                .await;
                self.follower = follower;
                synced.map(|_| ()).map_err(|e| Error::Index(e.to_string()))
            }
            None => {
                emit(self.progress("history"), Vec::new());
                let state = self.local.handle();
                let key = self.config.key.clone();
                let mut follower = std::mem::take(&mut self.follower);
                let mut failed = None;
                let ticked =
                    subbit_index::ingest::tick_in_steps(floe, &spec(), &state, fork, |step| {
                        // A resolved spend can move an end-marker back in time,
                        // which the follower's cursor protocol can't express
                        // (it only rewinds on rollback): re-read whole and diff.
                        let mut fresh = Follower::new();
                        if let Err(e) = local_sync(&state.read().expect("state lock"), &mut fresh) {
                            failed.get_or_insert(e);
                            return;
                        }
                        let delta = fresh.diff(&follower);
                        follower = fresh;
                        let (phase, done, total) = match step {
                            subbit_index::ingest::Step::Rows { .. } => ("spends", 0, 0),
                            subbit_index::ingest::Step::Spends { done, total } => {
                                ("spends", done, total)
                            }
                        };
                        let progress = Progress {
                            phase,
                            done,
                            total,
                            channels: follower.view().len(),
                            tip_height: follower.ledger_tip().map_or(0, |t| t.height),
                            ..Progress::default()
                        };
                        let batches = delta
                            .split(BATCH_CHANNELS)
                            .into_iter()
                            .map(|delta| Batch {
                                key: key.clone(),
                                delta,
                                live: None,
                            })
                            .collect::<Vec<_>>();
                        emit(progress, batches);
                    })
                    .await;
                self.follower = follower;
                if let Some(e) = failed {
                    return Err(e);
                }
                ticked.map(|_| ()).map_err(|e| Error::Floe(e.to_string()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::rc::Rc;

    use cardano_sdk::NetworkId;
    use floe_dto_http::cardano::{Datum as FloeDatum, TxOutput};
    use floe_dto_http::query::{
        ChainPoint, ReadTxRequest, ReadTxResponse, SearchUtxosRequest, SearchUtxosResponse, Tx,
        TxoRef,
    };
    use subbit_core::{Asset, Duration, Hash28, Tag, VerifyingKey};
    use subbit_l1_dto::{Constants, Datum, Stage};

    use crate::{Ctx, Error};

    fn cp(height: u64) -> ChainPoint {
        ChainPoint {
            slot: height * 10,
            hash: vec![height as u8; 32],
            height,
            timestamp: 0,
        }
    }

    fn channel(tag: u8, height: u64, spent_by: Option<[u8; 32]>) -> floe_dto_http::query::Utxo {
        let constants = Constants::new(
            Tag::from(vec![tag]),
            Asset::Lovelace,
            VerifyingKey::from([1u8; 32]),
            Hash28::from([2u8; 28]),
            Hash28::from([3u8; 28]),
            Duration::from_secs(60),
        );
        let datum = Datum::new(
            Hash28::from(<[u8; 28]>::from(subbit_tx::VALIDATOR.hash)),
            constants,
            Stage::Opened { subbed: 0 },
        );
        let address: cardano_sdk::Address<cardano_sdk::address::kind::Any> =
            subbit_tx::validator::address(
                NetworkId::from(cardano_sdk::PublicNetwork::Preprod),
                None,
            )
            .into();
        floe_dto_http::query::Utxo {
            txo_ref: TxoRef {
                hash: [tag; 32],
                index: 0,
            },
            output: TxOutput {
                address: floe_dto_http::query::Address(address.to_string().parse().unwrap()),
                coin: 5_000_000,
                assets: vec![],
                datum: Some(FloeDatum {
                    hash: [0; 32],
                    original_cbor: Some(minicbor::to_vec(datum).expect("datum")),
                }),
                script: None,
            },
            block_ref: cp(height),
            spent_by,
        }
    }

    /// A scripted Floe. Clones share it, as clones of a real client share a server.
    #[derive(Default)]
    struct World {
        rows: Vec<floe_dto_http::query::Utxo>,
        spend_blocks: BTreeMap<[u8; 32], u64>,
        tip: u64,
        searches: Vec<Option<u64>>,
        read_txs: Vec<[u8; 32]>,
        in_flight: usize,
        max_in_flight: usize,
        /// `Some(n)`: `n` more `read_tx` calls succeed, then they fail.
        read_budget: Option<usize>,
    }

    #[derive(Clone, Default)]
    struct Fake(Rc<RefCell<World>>);

    impl floe_client::Backend for Fake {
        async fn search_utxos(
            &mut self,
            req: SearchUtxosRequest,
        ) -> floe_client::Result<SearchUtxosResponse, floe_client::search_utxos::Error> {
            let mut w = self.0.borrow_mut();
            w.searches.push(req.since_slot);
            // Every unspent row, plus rows spent after `since_slot` (`None`: live set only).
            let items = w
                .rows
                .iter()
                .filter(|u| match (u.spent_by, req.since_slot) {
                    (None, _) => true,
                    (Some(_), None) => false,
                    (Some(by), Some(since)) => {
                        w.spend_blocks.get(&by).is_none_or(|b| b * 10 > since)
                    }
                })
                .cloned()
                .collect();
            Ok(SearchUtxosResponse {
                items,
                ledger_tip: cp(w.tip),
                next_token: None,
            })
        }
        async fn read_tx(
            &mut self,
            req: ReadTxRequest,
        ) -> floe_client::Result<Option<ReadTxResponse>> {
            {
                let mut w = self.0.borrow_mut();
                if let Some(n) = w.read_budget.as_mut() {
                    if *n == 0 {
                        return Err(floe_client::Error::msg("connection reset"));
                    }
                    *n -= 1;
                }
                w.read_txs.push(req.hash);
                w.in_flight += 1;
                w.max_in_flight = w.max_in_flight.max(w.in_flight);
            }
            tokio::task::yield_now().await;
            let mut w = self.0.borrow_mut();
            w.in_flight -= 1;
            Ok(w.spend_blocks.get(&req.hash).map(|h| ReadTxResponse {
                tx: Tx {
                    hash: req.hash,
                    block_ref: cp(*h),
                    inputs: vec![],
                    outputs: vec![],
                    successful: true,
                },
                ledger_tip: cp(w.tip),
            }))
        }
        async fn read_utxos(
            &mut self,
            _: floe_dto_http::query::ReadUtxosRequest,
        ) -> floe_client::Result<floe_dto_http::query::ReadUtxosResponse> {
            unimplemented!()
        }
        async fn read_data(
            &mut self,
            _: floe_dto_http::query::ReadDataRequest,
        ) -> floe_client::Result<Option<floe_dto_http::query::ReadDataResponse>> {
            unimplemented!()
        }
        async fn submit_tx(
            &mut self,
            _: Vec<u8>,
        ) -> floe_client::Result<
            floe_dto_http::submit::SubmitTxResponse,
            floe_client::submit_tx::Error,
        > {
            unimplemented!()
        }
        async fn get_health(
            &mut self,
        ) -> floe_client::Result<floe_dto_http::health::HealthResponse> {
            unimplemented!()
        }
        async fn get_metrics(
            &mut self,
        ) -> floe_client::Result<floe_dto_http::health::MetricsResponse> {
            unimplemented!()
        }
    }

    impl Fake {
        fn with(&self, f: impl FnOnce(&mut World)) {
            f(&mut self.0.borrow_mut());
        }
        fn take_calls(&self) -> (Vec<Option<u64>>, Vec<[u8; 32]>) {
            let mut w = self.0.borrow_mut();
            (
                std::mem::take(&mut w.searches),
                std::mem::take(&mut w.read_txs),
            )
        }
    }

    const SPENT: [u8; 32] = [0xEE; 32];

    /// Ten end-markers to resolve, one live channel; tip 200.
    fn world() -> Fake {
        let fake = Fake::default();
        fake.with(|w| {
            w.tip = 200;
            for i in 0..10u8 {
                let by = [0xE0 + i; 32];
                w.rows.push(channel(10 + i, 100 + i as u64, Some(by)));
                w.spend_blocks.insert(by, 150 + i as u64);
            }
            w.rows.push(channel(1, 120, None));
        });
        fake
    }

    #[tokio::test]
    async fn floe_mode_second_refresh_fetches_only_the_delta() {
        let mut fake = world();
        let mut ctx = Ctx::default();

        // First refresh: whole history, one ReadTx per end-marker.
        let n = ctx
            .refresh_lineage(&mut fake, Some(Clone::clone))
            .await
            .unwrap();
        assert_eq!(n, 11);
        let (searches, read_txs) = fake.take_calls();
        assert_eq!(searches, vec![Some(0)]);
        assert_eq!(read_txs.len(), 10);
        let peak = fake.0.borrow().max_in_flight;
        assert!(
            (2..=subbit_index::ingest::SPEND_CONCURRENCY).contains(&peak),
            "spends resolved {peak} at a time"
        );
        assert_eq!(ctx.lineage(3, None).unwrap().channels.len(), 11);

        // Second refresh: from a checkpoint, resolving just the new spend.
        fake.with(|w| {
            w.tip = 215;
            w.rows.push(channel(2, 210, Some(SPENT)));
            w.spend_blocks.insert(SPENT, 212);
        });
        let n = ctx
            .refresh_lineage(&mut fake, Some(Clone::clone))
            .await
            .unwrap();
        assert_eq!(n, 12);
        let (searches, read_txs) = fake.take_calls();
        assert_eq!(searches.len(), 1);
        assert!(
            searches[0].is_some_and(|s| s > 0),
            "delta from a checkpoint, got {searches:?}"
        );
        assert_eq!(read_txs, vec![SPENT]);
        assert_eq!(ctx.lineage(3, None).unwrap().tip_height, 215);

        // Checkpoint still within the reorg margin: Floe resends that spend.
        ctx.refresh_lineage(&mut fake, Some(Clone::clone))
            .await
            .unwrap();
        let (searches, read_txs) = fake.take_calls();
        assert_eq!(searches.len(), 1);
        assert_eq!(read_txs, vec![SPENT]);

        // Once the tip passes the margin (checkpoint is from the last-seen tip,
        // so one refresh later), nothing is re-read.
        fake.with(|w| w.tip = 240);
        ctx.refresh_lineage(&mut fake, Some(Clone::clone))
            .await
            .unwrap();
        fake.take_calls();
        ctx.refresh_lineage(&mut fake, Some(Clone::clone))
            .await
            .unwrap();
        let (searches, read_txs) = fake.take_calls();
        assert_eq!(searches.len(), 1);
        assert!(read_txs.is_empty(), "{searches:?} {read_txs:?}");
    }

    #[tokio::test]
    async fn export_import_resumes_with_a_delta() {
        let mut fake = world();
        let mut ctx = Ctx::default();
        ctx.refresh_lineage(&mut fake, Some(Clone::clone))
            .await
            .unwrap();
        fake.take_calls();
        let bytes = ctx.sync_state_export();
        assert!(!bytes.is_empty());

        let mut fresh = Ctx::default();
        assert!(fresh.sync_state_import(&bytes));
        assert_eq!(fresh.lineage(3, None).unwrap().channels.len(), 11);
        fake.with(|w| {
            w.tip = 215;
            w.rows.push(channel(2, 210, None));
        });
        assert_eq!(
            fresh
                .refresh_lineage(&mut fake, Some(Clone::clone))
                .await
                .unwrap(),
            12
        );
        let (searches, read_txs) = fake.take_calls();
        assert_eq!(searches.len(), 1);
        assert!(searches[0].is_some_and(|s| s > 0), "{searches:?}");
        assert!(read_txs.is_empty(), "resolved spends are not re-read");
    }

    #[tokio::test]
    async fn import_of_another_setup_or_garbage_is_ignored() {
        let mut fake = world();
        let mut ctx = Ctx::default();
        ctx.refresh_lineage(&mut fake, Some(Clone::clone))
            .await
            .unwrap();
        let bytes = ctx.sync_state_export();

        let mut other = Ctx::default();
        other
            .config_set_floe("http://elsewhere".into(), "preprod".into())
            .unwrap();
        assert!(!other.sync_state_import(&bytes));
        assert!(matches!(other.lineage(3, None), Err(Error::NotFetched)));

        let mut other = Ctx::default();
        let net = if other.config().network == "mainnet" {
            "preprod"
        } else {
            "mainnet"
        };
        let url = other.config().floe_url.clone();
        other.config_set_floe(url, net.into()).unwrap();
        assert!(!other.sync_state_import(&bytes));

        let mut other = Ctx::default();
        other.config_set_index("http://index".into());
        assert!(!other.sync_state_import(&bytes));
        assert!(matches!(other.lineage(3, None), Err(Error::NotFetched)));

        let mut other = Ctx::default();
        assert!(!other.sync_state_import(&[]));
        assert!(!other.sync_state_import(b"not cbor at all"));
        assert!(!other.sync_state_import(&bytes[..bytes.len() / 2]));
        assert!(matches!(other.lineage(3, None), Err(Error::NotFetched)));
    }

    #[tokio::test]
    async fn index_mode_state_round_trips_and_keys_on_the_url() {
        let mut ctx = Ctx::default();
        ctx.config_set_index("http://index-a".into());
        assert!(ctx.sync_state_export().is_empty());

        let mut job = ctx.refresh_begin(false).unwrap();
        if let super::LineageJob::Index { follower, .. } = &mut job.lineage {
            follower.apply(subbit_index_dto_http::SearchChannelsResponse {
                intersect: None,
                items: vec![],
                point: subbit_index_dto_http::Point {
                    slot: 10,
                    hash: [1u8; 32].into(),
                    height: 1,
                },
                more: false,
                ledger_tip: subbit_index_dto_http::Point {
                    slot: 10,
                    hash: [1u8; 32].into(),
                    height: 1,
                },
                retained_depth: 100,
            });
        } else {
            panic!("index mode");
        }
        ctx.refresh_finish(job).unwrap();
        let bytes = ctx.sync_state_export();
        assert!(!bytes.is_empty());

        let mut same = Ctx::default();
        same.config_set_index("http://index-a".into());
        assert!(same.sync_state_import(&bytes));
        assert!(same.lineage(3, None).is_ok());

        let mut other = Ctx::default();
        other.config_set_index("http://index-b".into());
        assert!(!other.sync_state_import(&bytes));
    }

    #[tokio::test]
    async fn one_refresh_at_a_time_and_a_source_change_drops_it() {
        let mut ctx = Ctx::default();
        let job = ctx.refresh_begin(false).unwrap();
        assert!(matches!(ctx.refresh_begin(false), Err(Error::RefreshBusy)));
        ctx.config_set_index("http://index".into());
        assert!(matches!(ctx.refresh_finish(job), Err(Error::RefreshStale)));
        assert!(ctx.refresh_begin(false).is_ok());
    }

    fn rows(ctx: &Ctx) -> String {
        serde_json::to_string(&ctx.lineage(3, None).unwrap().rows()).unwrap()
    }

    /// Rows reach the `Ctx` before any spend is resolved; the merged view ends
    /// equal to the in-`Ctx` refresh's.
    #[tokio::test]
    async fn a_syncer_feeds_a_ctx_rows_first_then_spends() {
        let mut fake = world();
        let mut ctx = Ctx::default();
        let mut syncer = crate::Syncer::new(ctx.sync_config());
        let mut steps: Vec<(&'static str, usize, usize, Vec<Vec<u8>>)> = Vec::new();
        syncer
            .run(&mut fake, Some(Clone::clone), false, |p, batches| {
                let p = p.expect("lineage progress");
                steps.push((
                    p.phase,
                    p.done,
                    p.total,
                    batches.iter().map(crate::Batch::encode).collect(),
                ))
            })
            .await
            .unwrap();
        let phases: Vec<_> = steps.iter().map(|s| (s.0, s.1, s.2)).collect();
        assert_eq!(
            phases,
            vec![
                ("history", 0, 0),
                ("spends", 0, 0),
                ("spends", 10, 10),
                ("done", 0, 0)
            ]
        );
        for b in &steps[1].3 {
            assert!(ctx.sync_merge(b).unwrap());
        }
        assert_eq!(ctx.lineage(3, None).unwrap().channels.len(), 11);
        for b in &steps[2].3 {
            assert!(ctx.sync_merge(b).unwrap());
        }

        let mut reference = Ctx::default();
        reference
            .refresh_lineage(&mut world(), Some(Clone::clone))
            .await
            .unwrap();
        assert_eq!(rows(&ctx), rows(&reference));

        // Reload: the worker resumes from its export; the next run is a delta.
        let bytes = syncer.export();
        let mut resumed = crate::Syncer::new(ctx.sync_config());
        assert!(resumed.import(&bytes));
        let mut fresh = Ctx::default();
        assert!(!fresh.sync_has_view());
        for b in resumed.full() {
            assert!(fresh.sync_merge(&b.encode()).unwrap());
        }
        assert_eq!(rows(&fresh), rows(&reference));
        fake.take_calls();
        resumed
            .run(&mut fake, Some(Clone::clone), false, |_, _| {})
            .await
            .unwrap();
        let (searches, read_txs) = fake.take_calls();
        assert!(searches[0].is_some_and(|s| s > 0), "{searches:?}");
        assert!(read_txs.is_empty());

        // A batch for another setup is ignored.
        let mut other = Ctx::default();
        other.config_set_index("http://index".into());
        assert!(!other.sync_merge(&steps[1].3[0]).unwrap());
        assert!(!other.sync_has_view());
        // A new key drops the syncer's state.
        assert!(!resumed.configure(other.sync_config()));
        assert!(!resumed.has_view());
    }

    /// A rebuild whose spend resolution fails part-way keeps what it resolved;
    /// a later delta tick still resolves the rest, across a snapshot/restore,
    /// ending where a one-shot `tick` does.
    #[tokio::test]
    async fn an_interrupted_resolution_is_finished_by_a_later_delta() {
        use super::{LOCAL_STATE, LocalIndex, spec, tick};
        use subbit_index::state::IndexState;
        let fake = world();
        fake.with(|w| w.read_budget = Some(4));
        let stepped = LocalIndex::default().handle();
        let r =
            subbit_index::ingest::tick_in_steps(&mut fake.clone(), &spec(), &stepped, None, |_| {})
                .await;
        assert!(r.is_err());
        assert_eq!(stepped.read().unwrap().unresolved_spends().len(), 6);

        // A reload in between: the gap survives the snapshot.
        let bytes = stepped.read().unwrap().snapshot().unwrap();
        let restored = IndexState::restore(spec(), LOCAL_STATE, &bytes).unwrap();
        assert_eq!(restored.unresolved_spends().len(), 6);
        let mut resumed = LocalIndex::default();
        resumed.set(restored);
        let resumed = resumed.handle();

        fake.with(|w| {
            w.read_budget = None;
            w.tip = 215;
        });
        fake.take_calls();
        let tick_kind =
            subbit_index::ingest::tick_in_steps(&mut fake.clone(), &spec(), &resumed, None, |_| {})
                .await
                .unwrap();
        assert_eq!(tick_kind, subbit_index::ingest::Tick::Delta);
        let (searches, read_txs) = fake.take_calls();
        assert!(searches[0].is_some_and(|s| s > 0), "a delta: {searches:?}");
        assert_eq!(read_txs.len(), 6, "only the unresolved ones");
        assert!(resumed.read().unwrap().unresolved_spends().is_empty());

        let oracle = LocalIndex::default().handle();
        tick(&mut fake.clone(), &spec(), &oracle, None, None)
            .await
            .unwrap();
        let all = subbit_index_dto_http::SearchChannelsRequest {
            points: vec![],
            max_items: Some(1000),
        };
        assert_eq!(
            resumed.read().unwrap().search(&all).unwrap(),
            oracle.read().unwrap().search(&all).unwrap()
        );
    }

    /// A spending tx Floe cannot find is asked for once, not every tick.
    #[tokio::test]
    async fn an_unfound_spend_is_not_asked_for_every_tick() {
        use super::{LocalIndex, spec};
        let fake = world();
        fake.with(|w| {
            w.spend_blocks.remove(&[0xE0; 32]);
        });
        let state = LocalIndex::default().handle();
        subbit_index::ingest::tick_in_steps(&mut fake.clone(), &spec(), &state, None, |_| {})
            .await
            .unwrap();
        fake.take_calls();
        subbit_index::ingest::tick_in_steps(&mut fake.clone(), &spec(), &state, None, |_| {})
            .await
            .unwrap();
        assert!(fake.take_calls().1.is_empty());
    }

    /// With `live`, Floe's live set arrives as its own batch (no lineage
    /// progress), lands in the queue, and is counted.
    #[tokio::test]
    async fn a_syncer_also_brings_the_live_set() {
        let mut fake = world();
        let mut ctx = Ctx::default();
        let mut syncer = crate::Syncer::new(ctx.sync_config());
        let mut live_batches = 0;
        let mut all = Vec::new();
        let txos = syncer
            .run(&mut fake, Some(Clone::clone), true, |p, batches| {
                if p.is_none() {
                    live_batches += 1;
                    assert!(batches.iter().all(|b| b.live.is_some()));
                }
                all.extend(batches.iter().map(crate::Batch::encode));
            })
            .await
            .unwrap();
        assert_eq!(live_batches, 1);
        assert_eq!(txos, 1, "one unspent channel");
        for b in &all {
            assert!(ctx.sync_merge(b).unwrap());
        }
        assert_eq!(ctx.queue_txos().len(), 1);
    }

    /// `tick_in_steps` ends where `tick` does.
    #[tokio::test]
    async fn stepped_and_atomic_ticks_agree() {
        use super::{LocalIndex, spec, tick};
        let stepped = LocalIndex::default().handle();
        let atomic = LocalIndex::default().handle();
        let mut steps = 0;
        subbit_index::ingest::tick_in_steps(
            &mut world(),
            &spec(),
            &stepped,
            Some(Clone::clone),
            |_| steps += 1,
        )
        .await
        .unwrap();
        assert_eq!(steps, 2);
        tick(&mut world(), &spec(), &atomic, None, None)
            .await
            .unwrap();
        let all = subbit_index_dto_http::SearchChannelsRequest {
            points: vec![],
            max_items: Some(1000),
        };
        assert_eq!(
            stepped.read().unwrap().search(&all).unwrap(),
            atomic.read().unwrap().search(&all).unwrap()
        );
    }
}
