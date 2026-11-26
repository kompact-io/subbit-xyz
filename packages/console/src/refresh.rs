//! One refresh as a value that owns everything it needs.
//!
//! `Ctx::refresh_begin` hands out a [`RefreshJob`]; [`RefreshJob::run`] does
//! all the network I/O against it and never touches the `Ctx`;
//! `Ctx::refresh_finish` folds the result back in one short synchronous
//! step. A host that cannot hold a borrow of the `Ctx` across an `await`
//! (the wasm bindings: a second call during the borrow is a panic) runs the
//! three steps separately, and the `Ctx` stays readable the whole time. A
//! host that can (the CLI, tests) uses `Ctx::refresh_all`, which is the same
//! three steps.
//!
//! Both lineage sources end in the same place, a [`Follower`]:
//! - Index mode: the follower syncs against the `subbit-index` server.
//! - Floe mode: a local `IndexState` (the very state the index server
//!   keeps, ticked by the very same `subbit_index::ingest::tick`) is brought
//!   up to date from Floe, then the follower syncs against that state
//!   in-process. After the first refresh only Floe deltas are fetched and
//!   only newly spent channels get a `ReadTx`.

use std::sync::{Arc, RwLock};

use floe_dto_http::query::Utxo;
use subbit_floe::ChannelSpec;
use subbit_index::ingest::{Fork, SharedState, tick};
use subbit_index::state::{IndexState, SearchError, StateConfig};
use subbit_index_client::Follower;

use crate::Error;

/// How the local state is configured. Nothing is trimmed (`retained_depth`
/// is "forever"): the console shows whole lines, and a local state has no
/// clients to protect from a big page.
pub(crate) const LOCAL_STATE: StateConfig = StateConfig {
    retained_depth: u32::MAX as u64,
    reorg_margin: 10,
    max_page_size: 1000,
};

/// Channels asked for per in-process page.
const LOCAL_PAGE: u32 = 1000;

pub(crate) fn spec() -> ChannelSpec {
    ChannelSpec {
        validator_hash: <[u8; 28]>::from(subbit_tx::VALIDATOR.hash),
        min_ada_buffer: subbit_tx::MIN_ADA_BUFFER,
    }
}

/// The in-process cache over Floe used in Floe mode. Cloning copies it.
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

    /// The shared handle, created empty on first use.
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

/// Brings `follower` up to date with `state`, in-process: the same
/// request/apply loop `subbit_index_client::sync` runs over a transport.
/// On `Gone` (the follower's points are unknown to the state) it starts
/// from origin, once.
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

/// Where a job pulls lineage from, with the state it advances.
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

/// One refresh in flight. See the module doc.
pub struct RefreshJob {
    pub(crate) epoch: u64,
    pub(crate) floe_url: String,
    pub(crate) validators: std::collections::BTreeSet<cardano_sdk::Hash<28>>,
    pub(crate) want_live: bool,
    pub(crate) lineage: LineageJob,
    pub(crate) live: Option<Vec<Utxo>>,
    pub(crate) error: Option<Error>,
}

impl RefreshJob {
    /// The Floe endpoint this job talks to, for a host that builds the
    /// client itself.
    pub fn floe_url(&self) -> &str {
        &self.floe_url
    }

    /// Records a failure that happened before `run` could start (no client).
    pub fn fail(&mut self, message: String) {
        self.error = Some(Error::Floe(message));
    }

    /// Does all the fetching. With a `fork` (typically `Clone::clone`; a
    /// client that cannot be duplicated passes `None`) the `ReadTx` calls run
    /// concurrently, up to `subbit_index::ingest::SPEND_CONCURRENCY` in flight.
    /// A failure is kept in the job and reported by `Ctx::refresh_finish`,
    /// together with whatever progress was made.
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
            let live = crate::discover_live(backend, &validators)
                .await
                .map_err(|e| Error::Floe(e.to_string()))?;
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

// --- persistence ---------------------------------------------------------

// 2: the follower export changed shape (see `Follower::export`).
const ENVELOPE_VERSION: u8 = 2;
pub(crate) const MODE_INDEX: u8 = 0;
pub(crate) const MODE_FLOE: u8 = 1;

/// What `Ctx::sync_state_export` writes: the sync state plus what it is
/// the state *of*, so an import into a different setup is recognised.
#[derive(minicbor::Encode, minicbor::Decode)]
pub(crate) struct Envelope {
    #[n(0)]
    version: u8,
    /// `MODE_INDEX` or `MODE_FLOE`.
    #[n(1)]
    mode: u8,
    /// The index URL, or the Floe URL and network.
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

    /// The payload, when `bytes` is an envelope of this version for
    /// exactly this `mode` and `key`.
    pub(crate) fn open(bytes: &[u8], mode: u8, key: &str) -> Option<Vec<u8>> {
        let e: Envelope = minicbor::decode(bytes).ok()?;
        (e.version == ENVELOPE_VERSION && e.mode == mode && e.key == key).then_some(e.payload)
    }
}

/// The sync state as an `Envelope` (empty before anything has synced):
/// the follower in index mode, the local Floe cache in Floe mode.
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

/// `export_state` bytes back as a follower (and, in Floe mode, the local
/// state it was synced from); `None` for bytes of another mode or key, or
/// that do not decode.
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

// --- the sync as a service ----------------------------------------------

/// What a [`Syncer`] syncs, from `Ctx::sync_config`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SyncConfig {
    /// What the state is the state of (the index URL, or the Floe URL and
    /// network). Every [`Batch`] carries it; `Ctx::sync_merge` ignores a
    /// batch for another key.
    pub key: String,
    /// Index mode when set, else Floe mode.
    pub index_url: Option<String>,
    /// The live set (the queue's source) comes from Floe in both modes.
    pub floe_url: String,
    pub validators: Vec<cardano_sdk::Hash<28>>,
}

/// One message from a [`Syncer`] to the `Ctx` it serves
/// (`Ctx::sync_merge`), as CBOR.
#[derive(Debug, Clone, minicbor::Encode, minicbor::Decode)]
pub struct Batch {
    #[n(0)]
    pub key: String,
    #[n(1)]
    pub delta: subbit_index_client::Delta,
    /// Floe's live set, when this batch carries it.
    #[n(2)]
    pub live: Option<Vec<Utxo>>,
}

impl Batch {
    pub fn encode(&self) -> Vec<u8> {
        minicbor::to_vec(self).expect("encoding to a Vec cannot fail")
    }
}

/// Where a running sync is, for a host to show.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Progress {
    /// `"index"` (pages from subbit-index), `"history"` (waiting on Floe's
    /// rows), `"spends"` (resolving end-markers' blocks), `"live"` (Floe's
    /// live set), `"done"`.
    pub phase: &'static str,
    /// Index pages applied so far.
    pub pages: usize,
    /// Channels in the view now.
    pub channels: usize,
    /// `"spends"`: resolved so far, of `total`.
    pub done: usize,
    pub total: usize,
    pub tip_height: u64,
    /// `"done"`: live txos fetched.
    pub txos: usize,
}

/// Upserts per [`Batch`]: small enough that merging one is a short task.
pub const BATCH_CHANNELS: usize = 200;

/// Floe's live set as one `Batch` (handed to `emit` the moment it is in);
/// returns its size.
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

/// The lineage sync on its own, for a host that runs it apart from the
/// `Ctx` it feeds (the web app: in a Web Worker, so neither the fetching nor
/// the decoding nor the local ingest runs on the page's thread). It owns
/// only the sync state (the follower, plus the local Floe cache in Floe
/// mode) and hands the `Ctx` what changed, as [`Batch`]es, as it goes:
/// each index page as it is applied; in Floe mode the rows before the
/// spending blocks are resolved, then the resolved blocks a step at a time.
///
/// The CLI keeps the in-`Ctx` path (`Ctx::refresh_all`); both run the same
/// follower, local state and ingest.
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

    /// Takes a new config; the synced state is dropped when its key
    /// changes. Returns whether the state was kept.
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

    /// The state to keep across reloads (empty before anything synced).
    pub fn export(&self) -> Vec<u8> {
        export_state(
            self.index_mode(),
            self.config.key.clone(),
            &self.follower,
            &self.local,
        )
    }

    /// Resumes from `export` bytes; `false` (state untouched) when they are
    /// for another setup or do not decode.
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

    /// The whole view, for a `Ctx` that holds none yet (a reload, a
    /// replaced store), in batches of [`BATCH_CHANNELS`].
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

    /// One sync: the lineage and (with `live`) Floe's live set, side by
    /// side on a forked client when `fork` is given (else the live set
    /// after). `emit` gets every batch the moment it is ready, with where
    /// the lineage sync is (`None` for the live set's batch). Returns the
    /// live txo count, or the first failure; whatever was emitted before it
    /// stands (and is what `export` saves).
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
                        // A resolved spend can move an end-marker back in
                        // time, which the follower's cursor protocol cannot
                        // express (it only rewinds on a rollback), so the
                        // view is re-read whole and diffed. In-process and
                        // off the page's thread, so cheap enough.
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

    /// A well-formed channel output at the real validator, created at
    /// `height`, spent by `spent_by` (no continuation) or not.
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
            subbit_tx::validator::address(NetworkId::from(cardano_sdk::Network::Preprod), None)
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

    /// A scripted Floe: a set of rows, the block each spending tx landed
    /// in, and a record of every call. Clones share it, as clones of a
    /// real client share a server.
    #[derive(Default)]
    struct World {
        rows: Vec<floe_dto_http::query::Utxo>,
        spend_blocks: BTreeMap<[u8; 32], u64>,
        tip: u64,
        /// `since_slot` of each `search_utxos`.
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
            // Floe: every unspent row, plus rows spent after `since_slot`
            // (`None` = the live set only).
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

    /// Ten channels spent without a continuation (10 end-markers to
    /// resolve), one live channel; tip 200.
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

        // First refresh: the whole history, and one ReadTx per end-marker,
        // up to SPEND_CONCURRENCY at once.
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

        // A new channel, and one more spent: the second refresh asks Floe
        // from a checkpoint (not genesis) and resolves just the new spend.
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

        // Nothing new, but the checkpoint still sits before that spend (it is
        // within the reorg margin, so Floe resends it and it is re-resolved).
        ctx.refresh_lineage(&mut fake, Some(Clone::clone))
            .await
            .unwrap();
        let (searches, read_txs) = fake.take_calls();
        assert_eq!(searches.len(), 1);
        assert_eq!(read_txs, vec![SPENT]);

        // Once the chain has moved on past the margin (the checkpoint is taken
        // from the tip the state last saw, so one refresh later), nothing is
        // re-read.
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

        // A reload: a fresh Ctx, the same setup.
        let mut fresh = Ctx::default();
        assert!(fresh.sync_state_import(&bytes));
        // The view is there before any network.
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

        // Another Floe URL.
        let mut other = Ctx::default();
        other
            .config_set_floe("http://elsewhere".into(), "preprod".into())
            .unwrap();
        assert!(!other.sync_state_import(&bytes));
        assert!(matches!(other.lineage(3, None), Err(Error::NotFetched)));

        // Another network.
        let mut other = Ctx::default();
        let net = if other.config().network == "mainnet" {
            "preprod"
        } else {
            "mainnet"
        };
        let url = other.config().floe_url.clone();
        other.config_set_floe(url, net.into()).unwrap();
        assert!(!other.sync_state_import(&bytes));

        // Another source: Floe state offered to an index-mode Ctx.
        let mut other = Ctx::default();
        other.config_set_index("http://index".into());
        assert!(!other.sync_state_import(&bytes));
        assert!(matches!(other.lineage(3, None), Err(Error::NotFetched)));

        // Garbage, and a truncated export.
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
        // Nothing synced yet: nothing to export.
        assert!(ctx.sync_state_export().is_empty());

        // Fake a synced follower the way a response would.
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
        // Finished (dropped), so another may start.
        assert!(ctx.refresh_begin(false).is_ok());
    }

    fn rows(ctx: &Ctx) -> String {
        serde_json::to_string(&ctx.lineage(3, None).unwrap().rows()).unwrap()
    }

    /// Floe mode through a `Syncer`: the rows reach the `Ctx` before any
    /// spend is resolved, the spends follow, and the merged view ends equal
    /// to the in-`Ctx` refresh's.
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
        // After the rows step alone, every channel is there.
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

        // A reload: the worker resumes from its export and hands a fresh
        // `Ctx` the whole view; the next run is a delta.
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

    /// A rebuild whose spend resolution fails part-way keeps what it
    /// resolved, and a later delta tick (whose rows no longer include the
    /// old spent ones) still resolves the rest, also across a snapshot and
    /// restore, ending where a one-shot `tick` does.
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
