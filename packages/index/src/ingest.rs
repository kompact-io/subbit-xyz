//! The poll loop's tick: keep an [`IndexState`] in step with Floe.
//!
//! All I/O happens outside the state's lock; the result is applied
//! under the write lock in one synchronous call, so readers never see a
//! half-applied tick. Generic over `floe_client::Backend`, so it is
//! tested against a scripted fake.
//!
//! [`tick`] is the whole algorithm as a free function over a borrowed
//! client, so the server ([`Ingest`], which owns its client) and the
//! console (which holds an in-process state and a `&mut` client per
//! refresh) run the same code.
//!
//! `ReadTx` calls (the blocks of spending txs, for end-markers): `Backend`
//! methods take `&mut self`, so running them concurrently needs one
//! client per request. Pass a `fork` (typically `Clone::clone`; every
//! floe-client client, `AnyClient` included, is a cheap `Clone` sharing one
//! connection) and up to [`SPEND_CONCURRENCY`] are in flight at once (a
//! `buffer_unordered`, so it works on single-threaded wasm32); without one
//! they are sequential. The number of calls is bounded by the *newly* spent
//! channels per tick (already-resolved spends are skipped by
//! `spends_needed`), so this only matters on a full rebuild or a first sync.
//!
//! TODO(upstream floe): this whole `ReadTx` path exists only because a
//! search row carries the spending tx's hash (`spent_by`) but not its block.
//! Once Floe serves the spending point on the row
//! (`notes/proposal-floe-upstream.md` item 1), end-markers come straight off
//! the rows and `resolve_spends`, `read_block`, `Fork` and the
//! `Step::Spends` phase go.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use floe_client::Backend;
use floe_dto_http::query::{ChainPoint, ReadTxRequest, Utxo};
use futures_util::{StreamExt, TryStreamExt, stream};
use subbit_floe::{ChannelSpec, SearchError, search_history, search_since};
use subbit_index_dto_http::Point;
use tracing::{info, warn};

use crate::config::DEFAULT_FLOE_K;
use crate::lineage::chain_point_to_point;
use crate::metrics::{Metrics, RebuildReason};
use crate::state::{IndexState, Keep, PruneStats, is_origin};

/// Metrics are optional: `Metrics` holds a `Heartbeat`, which reads a clock
/// that does not exist on wasm32, so the console passes none.
fn note(metrics: Option<&Metrics>, f: impl FnOnce(&Metrics)) {
    if let Some(m) = metrics {
        f(m);
    }
}

/// Spending-tx lookups in flight at once, when the client can be forked.
pub const SPEND_CONCURRENCY: usize = 16;

/// What a successful tick did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tick {
    Rebuilt(RebuildReason),
    Delta,
}

/// Shared handle on the cache; the server reads it, [`Ingest`] writes it.
pub type SharedState = Arc<RwLock<IndexState>>;

/// Makes an independent handle on the same Floe, for a concurrent request.
pub type Fork<B> = fn(&B) -> B;

pub struct Ingest<B> {
    client: B,
    spec: ChannelSpec,
    state: SharedState,
    metrics: Arc<Metrics>,
    fork: Option<Fork<B>>,
    /// See `Config::floe_k`.
    floe_k: u64,
}

impl<B: Backend> Ingest<B> {
    pub fn new(client: B, spec: ChannelSpec, state: SharedState, metrics: Arc<Metrics>) -> Self {
        Self {
            client,
            spec,
            state,
            metrics,
            fork: None,
            floe_k: DEFAULT_FLOE_K,
        }
    }

    /// Resolve spends [`SPEND_CONCURRENCY`] at a time, one `fork`ed client each.
    pub fn with_fork(mut self, fork: Fork<B>) -> Self {
        self.fork = Some(fork);
        self
    }

    /// Floe's prune depth, for [`Self::prune`] (default [`DEFAULT_FLOE_K`]).
    pub fn with_floe_k(mut self, floe_k: u64) -> Self {
        self.floe_k = floe_k;
        self
    }

    /// One poll. An `Err` leaves the state as it was; retry next tick.
    pub async fn tick(&mut self) -> floe_client::Result<Tick> {
        tick(
            &mut self.client,
            &self.spec,
            &self.state,
            Some(&self.metrics),
            self.fork,
        )
        .await
    }

    /// Drop from the state what Floe has pruned (`IndexState::prune`), so it
    /// holds no more than a fresh rebuild would. `None` (nothing done) when
    /// no cutoff can be told yet. For the server, every so often after a
    /// successful tick; never part of [`tick`], which a client cache shares.
    pub async fn prune(&mut self) -> Option<PruneStats> {
        let cutoff = self.prune_cutoff().await?;
        let stats = self.state.write().expect("state lock").prune(cutoff);
        self.metrics.pruned(&stats);
        self.metrics.state(&self.state.read().expect("state lock"));
        info!(
            cutoff_slot = cutoff.slot,
            cutoff_height = cutoff.height,
            items = stats.items,
            zeroed = stats.zeroed,
            spends = stats.spends,
            partitions = stats.partitions,
            "pruned"
        );
        Some(stats)
    }

    /// The oldest block Floe still holds, or an older one: the newest point
    /// the state knows at or below `tip - floe_k`. Floe cuts at its first
    /// block at least `its tip - k` high, and its tip is no older than ours,
    /// so this never cuts later than Floe; with sparse channel activity it
    /// lags (prunes less). `None` without such a point: right after a
    /// rebuild every point that deep is already zero, and there is nothing
    /// to prune until the tip moves past some.
    ///
    /// TODO(floe): Floe reports neither its cutoff nor its `k` yet, so this
    /// assumes `floe_k` is Floe's `--k`. Once it does, read it here (e.g.
    /// from `Backend::get_health`) and drop `floe_k`; nothing else changes.
    async fn prune_cutoff(&mut self) -> Option<Point> {
        let state = self.state.read().expect("state lock");
        let target = state.ledger_tip()?.height.checked_sub(self.floe_k)?;
        state.known_point_at_or_below(target)
    }
}

/// One poll of `client` into `state`. An `Err` leaves the state as it
/// was; retry next tick.
pub async fn tick<B: Backend>(
    client: &mut B,
    spec: &ChannelSpec,
    state: &SharedState,
    metrics: Option<&Metrics>,
    fork: Option<Fork<B>>,
) -> floe_client::Result<Tick> {
    let result = match fetch_delta(client, spec, state).await? {
        Ok((since, utxos, tip)) => {
            delta(client, spec, state, metrics, fork, since, utxos, tip).await?
        }
        Err(reason) => full(client, spec, state, metrics, fork, reason).await?,
    };
    if let Tick::Rebuilt(reason) = result {
        note(metrics, |m| m.rebuilt(reason));
    }
    note(metrics, |m| m.state(&state.read().expect("state lock")));
    Ok(result)
}

/// A tick's first fetch: Floe's delta since the state's checkpoint, or why a
/// full fetch is needed instead.
type Fetched = Result<(Point, Vec<Utxo>, ChainPoint), RebuildReason>;

/// Floe's delta since the state's checkpoint (`IndexState::checkpoint`, a
/// recorded Floe tip). Past a rollback it forgets the rejected tip and tries
/// the next older one (`IndexState::forget_tips_from`), so a rollback costs a
/// full fetch only once no recorded tip is left on Floe's chain. Each retry
/// forgets at least one tip, so this ends.
async fn fetch_delta<B: Backend>(
    client: &mut B,
    spec: &ChannelSpec,
    state: &SharedState,
) -> floe_client::Result<Fetched> {
    let mut reason = RebuildReason::Initial;
    loop {
        let checkpoint = state.read().expect("state lock").checkpoint();
        let Some(since) = checkpoint.filter(|p| !is_origin(p)) else {
            return Ok(Err(reason));
        };
        match search_since(client, spec.validator_hash, floe_point(&since)).await {
            Ok((utxos, tip)) => return Ok(Ok((since, utxos, tip))),
            Err(SearchError::RolledBack { .. }) => {
                warn!(
                    ?since,
                    "floe rolled back the checkpoint; trying an older tip"
                );
                state.write().expect("state lock").forget_tips_from(&since);
                reason = RebuildReason::RolledBack;
            }
            Err(SearchError::TooOld { .. }) => {
                warn!(?since, "floe no longer knows the checkpoint; full rebuild");
                return Ok(Err(RebuildReason::TooOld));
            }
            Err(SearchError::Other(e)) => return Err(e),
        }
    }
}

fn floe_point(p: &Point) -> ChainPoint {
    ChainPoint {
        slot: p.slot,
        hash: p.hash.to_bytes().to_vec(),
        height: p.height,
        timestamp: 0,
    }
}

/// Which resolved spends a full fetch for `reason` reuses: all of them
/// unless a rollback may have moved recent txs.
fn keep_for(reason: RebuildReason) -> Keep {
    match reason {
        RebuildReason::Initial | RebuildReason::TooOld => Keep::All,
        RebuildReason::RolledBack | RebuildReason::Inconsistent => Keep::Immutable,
    }
}

#[allow(clippy::too_many_arguments)]
async fn delta<B: Backend>(
    client: &mut B,
    spec: &ChannelSpec,
    state: &SharedState,
    metrics: Option<&Metrics>,
    fork: Option<Fork<B>>,
    since: Point,
    utxos: Vec<Utxo>,
    tip: ChainPoint,
) -> floe_client::Result<Tick> {
    let rows = utxos.len();
    let needed = state
        .read()
        .expect("state lock")
        .spends_needed(Some(&since), &utxos);
    let spends = fetch_spends(client, metrics, fork, needed).await?;
    let applied = state
        .write()
        .expect("state lock")
        .apply_delta(since, utxos, spends, tip);
    match applied {
        Ok(()) => {
            note(metrics, |m| m.delta(rows));
            Ok(Tick::Delta)
        }
        Err(e) => {
            warn!(error = %e, "delta contradicts the cache; full rebuild");
            full(
                client,
                spec,
                state,
                metrics,
                fork,
                RebuildReason::Inconsistent,
            )
            .await
        }
    }
}

async fn full<B: Backend>(
    client: &mut B,
    spec: &ChannelSpec,
    state: &SharedState,
    metrics: Option<&Metrics>,
    fork: Option<Fork<B>>,
    reason: RebuildReason,
) -> floe_client::Result<Tick> {
    let (utxos, tip) = search_history(client, spec.validator_hash, None).await?;
    let (kept, needed) = known_and_needed(state, &utxos, &tip, reason);
    let reused = kept.len();
    let mut spends = fetch_spends(client, metrics, fork, needed).await?;
    spends.extend(kept);
    info!(
        rows = utxos.len(),
        tip_height = tip.height,
        reason = reason.as_str(),
        reused_spends = reused,
        "rebuilding"
    );
    state
        .write()
        .expect("state lock")
        .rebuild(utxos, spends, tip);
    Ok(Tick::Rebuilt(reason))
}

/// For a full fetch of `utxos` at `tip`: the spending blocks the state
/// already knows and may reuse (`IndexState::known_spends`), and the
/// spending txs left to resolve.
fn known_and_needed(
    state: &SharedState,
    utxos: &[Utxo],
    tip: &ChainPoint,
    reason: RebuildReason,
) -> (BTreeMap<[u8; 32], Point>, BTreeSet<[u8; 32]>) {
    let state = state.read().expect("state lock");
    let mut needed = state.spends_needed(None, utxos);
    let kept = state.known_spends(&needed, tip, keep_for(reason));
    needed.retain(|h| !kept.contains_key(h));
    (kept, needed)
}

/// Spends folded into the state per [`Step::Spends`] in [`tick_in_steps`].
pub const SPEND_STEP: usize = 64;

/// What [`tick_in_steps`] has just applied to the state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Floe's rows are in (`rows` of them), with every end-marker whose
    /// spending block is not yet known placed at the ledger tip.
    Rows { rows: usize, tick: Tick },
    /// `done` of `total` spending blocks resolved so far, and placed.
    Spends { done: usize, total: usize },
}

/// [`tick`], applied in steps a caller can show as they land: Floe's rows
/// first ([`Step::Rows`]), then the spending blocks [`SPEND_STEP`] at a time
/// ([`Step::Spends`]). `on_step` runs after each step is applied, with the
/// state's lock released, so it can read the state.
///
/// Unlike [`tick`], readers see the intermediate states, in which an
/// unresolved end-marker sits at the ledger tip (so a line reads as ended
/// "now", never as final too early). An `Err` mid-way keeps what was
/// applied; the next tick resolves whatever is still missing anywhere in the
/// state (`IndexState::unresolved_spends`, so also after a restore), not
/// just among its own rows. A spending tx Floe cannot find is not asked for
/// again until the next rebuild (`IndexState::mark_unfound`). Ends in the
/// same state as [`tick`]. Meant for a client cache (the console), not a
/// server that others read.
pub async fn tick_in_steps<B: Backend>(
    client: &mut B,
    spec: &ChannelSpec,
    state: &SharedState,
    fork: Option<Fork<B>>,
    mut on_step: impl FnMut(Step),
) -> floe_client::Result<Tick> {
    let mut reason = RebuildReason::Initial;
    let mut applied = None;
    let fetched = match fetch_delta(client, spec, state).await? {
        Ok(found) => Some(found),
        Err(r) => {
            reason = r;
            None
        }
    };
    if let Some((since, utxos, tip)) = fetched {
        let rows = utxos.len();
        match state
            .write()
            .expect("state lock")
            .apply_delta(since, utxos, BTreeMap::new(), tip)
        {
            Ok(()) => applied = Some((rows, Tick::Delta)),
            Err(e) => {
                warn!(error = %e, "delta contradicts the cache; full rebuild");
                reason = RebuildReason::Inconsistent;
            }
        }
    }
    let (rows, tick) = match applied {
        Some(a) => a,
        None => {
            let (utxos, tip) = search_history(client, spec.validator_hash, None).await?;
            let rows = utxos.len();
            // Spends this state already resolved go in with the rows; the
            // rest are resolved below, like any other unresolved marker.
            let (kept, _) = known_and_needed(state, &utxos, &tip, reason);
            state.write().expect("state lock").rebuild(utxos, kept, tip);
            (rows, Tick::Rebuilt(reason))
        }
    };
    on_step(Step::Rows { rows, tick });

    // Everything still unresolved, not just this fetch's: what an earlier,
    // interrupted tick left is picked up here.
    let needed = state.read().expect("state lock").unresolved_spends();

    let total = needed.len();
    let mut done = 0;
    let mut batch = BTreeMap::new();
    let mut failed = None;
    let mut fold = |found: ([u8; 32], Option<Point>), on_step: &mut dyn FnMut(Step)| {
        done += 1;
        match found {
            (hash, Some(p)) => {
                batch.insert(hash, p);
            }
            (hash, None) => {
                warn!(
                    tx = %hex::encode(hash),
                    "spending tx not found; end-marker falls back to the ledger tip"
                );
                state.write().expect("state lock").mark_unfound(hash);
            }
        }
        if done % SPEND_STEP == 0 || done == total {
            state
                .write()
                .expect("state lock")
                .add_spends(std::mem::take(&mut batch));
            on_step(Step::Spends { done, total });
        }
    };
    match fork {
        Some(fork) => {
            let client = &*client;
            let mut found = stream::iter(needed)
                .map(|hash| {
                    let mut own = fork(client);
                    async move { read_block(&mut own, None, hash).await }
                })
                .buffer_unordered(SPEND_CONCURRENCY);
            while let Some(one) = found.next().await {
                match one {
                    Ok(one) => fold(one, &mut on_step),
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                }
            }
        }
        None => {
            for hash in needed {
                match read_block(client, None, hash).await {
                    Ok(one) => fold(one, &mut on_step),
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                }
            }
        }
    }
    match failed {
        // What resolved before the failure is kept; the rest stays in
        // `unresolved_spends` for the next tick.
        Some(e) => {
            if !batch.is_empty() {
                state.write().expect("state lock").add_spends(batch);
            }
            Err(e)
        }
        None => Ok(tick),
    }
}

/// The block of one spending tx; `None` when Floe can't find it.
async fn read_block<B: Backend>(
    client: &mut B,
    metrics: Option<&Metrics>,
    hash: [u8; 32],
) -> floe_client::Result<([u8; 32], Option<Point>)> {
    note(metrics, |m| m.read_txs(1));
    let found = client
        .read_tx(ReadTxRequest { hash })
        .await?
        .map(|resp| chain_point_to_point(&resp.tx.block_ref));
    Ok((hash, found))
}

/// The blocks of the `needed` spending txs. One Floe can't find is left
/// out (the ledger-tip fallback applies), with a warning.
async fn fetch_spends<B: Backend>(
    client: &mut B,
    metrics: Option<&Metrics>,
    fork: Option<Fork<B>>,
    needed: BTreeSet<[u8; 32]>,
) -> floe_client::Result<BTreeMap<[u8; 32], Point>> {
    let found: Vec<([u8; 32], Option<Point>)> = match fork {
        Some(fork) => {
            let client = &*client;
            stream::iter(needed)
                .map(|hash| {
                    let mut own = fork(client);
                    async move { read_block(&mut own, metrics, hash).await }
                })
                .buffer_unordered(SPEND_CONCURRENCY)
                .try_collect()
                .await?
        }
        None => {
            let mut found = Vec::with_capacity(needed.len());
            for hash in needed {
                found.push(read_block(client, metrics, hash).await?);
            }
            found
        }
    };
    let mut spends = BTreeMap::new();
    for (hash, block) in found {
        match block {
            Some(p) => {
                spends.insert(hash, p);
            }
            None => warn!(
                tx = %hex::encode(hash),
                "spending tx not found; end-marker falls back to the ledger tip"
            ),
        }
    }
    Ok(spends)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use amaru_kernel::Address;
    use floe_dto_http::cardano::{Datum as FloeDatum, TxOutput};
    use floe_dto_http::query::{
        Address as FloeAddress, ReadTxResponse, SearchUtxosRequest, SearchUtxosResponse, TxoRef,
    };
    use subbit_core::{Asset, Duration, Hash28, Tag, VerifyingKey};
    use subbit_l1_dto::{Constants, Datum, Stage};

    use super::*;
    use crate::state::StateConfig;

    const VALIDATOR: [u8; 28] = [9; 28];

    fn spec() -> ChannelSpec {
        ChannelSpec {
            validator_hash: VALIDATOR,
            min_ada_buffer: 0,
        }
    }

    fn cp(height: u64) -> ChainPoint {
        ChainPoint {
            slot: height * 10,
            hash: vec![height as u8; 32],
            height,
            timestamp: 0,
        }
    }

    /// An unspent, well-formed channel output created at `height`.
    fn channel_utxo(tag: u8, height: u64) -> Utxo {
        let constants = Constants::new(
            Tag::from(vec![tag]),
            Asset::Lovelace,
            VerifyingKey::from([1u8; 32]),
            Hash28::from([2u8; 28]),
            Hash28::from([3u8; 28]),
            Duration::from_secs(60),
        );
        let datum = Datum::new(
            Hash28::from(VALIDATOR),
            constants,
            Stage::Opened { subbed: 0 },
        );
        let mut addr = vec![0x70];
        addr.extend_from_slice(&VALIDATOR);
        Utxo {
            txo_ref: TxoRef {
                hash: [tag; 32],
                index: 0,
            },
            output: TxOutput {
                address: FloeAddress(Address::from_bytes(&addr).expect("address")),
                coin: 5_000_000,
                assets: vec![],
                datum: Some(FloeDatum {
                    hash: [0; 32],
                    original_cbor: Some(minicbor::to_vec(datum).expect("datum")),
                }),
                script: None,
            },
            block_ref: cp(height),
            spent_by: None,
        }
    }

    enum Step {
        Ok(Vec<Utxo>, ChainPoint),
        /// Floe's typed `SearchUtxos` error about `since`.
        Op(floe_client::search_utxos::Error),
        Err(&'static str),
    }

    /// Answers `search_utxos` from a script and records each call's
    /// `since_slot`.
    /// Also answers `read_tx` from `blocks`, recording each hash asked for.
    #[derive(Default)]
    struct Fake {
        script: VecDeque<Step>,
        calls: Vec<Option<u64>>,
        blocks: BTreeMap<[u8; 32], ChainPoint>,
        reads: Vec<[u8; 32]>,
    }

    fn rolled_back() -> Step {
        Step::Op(floe_client::search_utxos::Error::RolledBack {
            oldest_retained: ChainPoint::default(),
            message: String::new(),
        })
    }

    fn too_old() -> Step {
        Step::Op(floe_client::search_utxos::Error::TooOld {
            oldest_retained: ChainPoint::default(),
            message: String::new(),
        })
    }

    impl Backend for Fake {
        async fn search_utxos(
            &mut self,
            req: SearchUtxosRequest,
        ) -> floe_client::Result<SearchUtxosResponse, floe_client::search_utxos::Error> {
            self.calls.push(req.since_slot);
            match self.script.pop_front().expect("script exhausted") {
                Step::Ok(items, ledger_tip) => Ok(SearchUtxosResponse {
                    items,
                    ledger_tip,
                    next_token: None,
                }),
                Step::Op(e) => Err(floe_client::Error::Op(e)),
                Step::Err(msg) => Err(floe_client::Error::msg(msg)),
            }
        }
        async fn read_tx(
            &mut self,
            req: ReadTxRequest,
        ) -> floe_client::Result<Option<ReadTxResponse>> {
            self.reads.push(req.hash);
            Ok(self.blocks.get(&req.hash).map(|block| ReadTxResponse {
                tx: floe_dto_http::query::Tx {
                    hash: req.hash,
                    block_ref: block.clone(),
                    inputs: vec![],
                    outputs: vec![],
                    successful: true,
                },
                ledger_tip: block.clone(),
            }))
        }
        async fn read_utxos(
            &mut self,
            _: floe_dto_http::query::ReadUtxosRequest,
        ) -> floe_client::Result<floe_dto_http::query::ReadUtxosResponse> {
            Err(floe_client::Error::msg("unused"))
        }
        async fn read_data(
            &mut self,
            _: floe_dto_http::query::ReadDataRequest,
        ) -> floe_client::Result<Option<floe_dto_http::query::ReadDataResponse>> {
            Err(floe_client::Error::msg("unused"))
        }
        async fn submit_tx(
            &mut self,
            _: Vec<u8>,
        ) -> floe_client::Result<
            floe_dto_http::submit::SubmitTxResponse,
            floe_client::submit_tx::Error,
        > {
            Err(floe_client::Error::msg("unused"))
        }
        async fn get_health(
            &mut self,
        ) -> floe_client::Result<floe_dto_http::health::HealthResponse> {
            Err(floe_client::Error::msg("unused"))
        }
        async fn get_metrics(
            &mut self,
        ) -> floe_client::Result<floe_dto_http::health::MetricsResponse> {
            Err(floe_client::Error::msg("unused"))
        }
    }

    fn ingest(script: Vec<Step>) -> (Ingest<Fake>, SharedState, Arc<Metrics>) {
        let state = Arc::new(RwLock::new(IndexState::new(
            spec(),
            StateConfig {
                retained_depth: 100,
                reorg_margin: 10,
                max_page_size: 100,
            },
        )));
        let metrics = Arc::new(Metrics::default());
        let fake = Fake {
            script: script.into(),
            ..Fake::default()
        };
        (
            Ingest::new(fake, spec(), Arc::clone(&state), Arc::clone(&metrics)),
            state,
            metrics,
        )
    }

    fn channels(state: &SharedState) -> usize {
        state.read().unwrap().partition_count()
    }

    #[tokio::test]
    async fn first_tick_full_then_delta() {
        let (mut i, state, _) = ingest(vec![
            Step::Ok(vec![channel_utxo(1, 100)], cp(200)),
            Step::Ok(vec![channel_utxo(1, 100), channel_utxo(2, 195)], cp(205)),
        ]);
        assert_eq!(
            i.tick().await.unwrap(),
            Tick::Rebuilt(RebuildReason::Initial)
        );
        assert!(state.read().unwrap().is_ready());
        assert_eq!(channels(&state), 1);

        assert_eq!(i.tick().await.unwrap(), Tick::Delta);
        assert_eq!(channels(&state), 2);
        assert_eq!(
            i.client.calls,
            vec![Some(0), Some(2000)],
            "from the build's tip"
        );
        assert_eq!(state.read().unwrap().ledger_tip().unwrap().height, 205);
    }

    #[tokio::test]
    async fn prune_cuts_at_a_known_point_floe_k_deep() {
        let script = || {
            vec![Step::Ok(
                vec![channel_utxo(1, 100), channel_utxo(2, 150)],
                cp(200),
            )]
        };
        // Not enough history: no cutoff, nothing done.
        let (i, _, _) = ingest(script());
        let mut i = i.with_floe_k(250);
        assert_eq!(i.prune().await, None, "before a build");
        i.tick().await.unwrap();
        assert_eq!(i.prune().await, None, "tip below floe_k");
        // tip 200 - 60 = 140: the newest known point at or below is 100,
        // and nothing is older than it.
        let (i, _, m) = ingest(script());
        let mut i = i.with_floe_k(60);
        i.tick().await.unwrap();
        assert_eq!(i.prune().await, Some(PruneStats::default()));
        // tip 200 - 40 = 160: cut at 150, so 100's point is forgotten.
        let mut i = i.with_floe_k(40);
        let stats = i.prune().await.unwrap();
        assert_eq!((stats.items, stats.zeroed), (0, 1));
        let body = m.render();
        assert!(body.contains("subbit_index_items 2\n"), "{body}");
        assert!(body.contains("subbit_index_spends 0\n"));
        assert!(body.contains("subbit_index_pruned_items_total 0\n"));
    }

    #[tokio::test]
    async fn floe_rolled_back_rebuilds() {
        let (mut i, state, m) = ingest(vec![
            Step::Ok(vec![channel_utxo(1, 100)], cp(200)),
            rolled_back(),
            Step::Ok(vec![channel_utxo(3, 120)], cp(210)),
        ]);
        i.tick().await.unwrap();
        assert_eq!(
            i.tick().await.unwrap(),
            Tick::Rebuilt(RebuildReason::RolledBack)
        );
        assert_eq!(channels(&state), 1);
        assert_eq!(state.read().unwrap().ledger_tip().unwrap().height, 210);
        assert!(m.render().contains("reason=\"rolled_back\"} 1"));
    }

    #[tokio::test]
    async fn floe_too_old_rebuilds() {
        let (mut i, _, _) = ingest(vec![
            Step::Ok(vec![channel_utxo(1, 100)], cp(200)),
            too_old(),
            Step::Ok(vec![channel_utxo(1, 100)], cp(210)),
        ]);
        i.tick().await.unwrap();
        assert_eq!(
            i.tick().await.unwrap(),
            Tick::Rebuilt(RebuildReason::TooOld)
        );
    }

    #[tokio::test]
    async fn inconsistent_delta_rebuilds() {
        // The delta omits a still-cached unspent item that predates `since`.
        let (mut i, state, _) = ingest(vec![
            Step::Ok(vec![channel_utxo(1, 100)], cp(200)),
            Step::Ok(vec![], cp(205)),
            Step::Ok(vec![channel_utxo(1, 100)], cp(205)),
        ]);
        i.tick().await.unwrap();
        assert_eq!(
            i.tick().await.unwrap(),
            Tick::Rebuilt(RebuildReason::Inconsistent)
        );
        assert_eq!(i.client.calls, vec![Some(0), Some(2000), Some(0)]);
        assert_eq!(channels(&state), 1);
    }

    #[tokio::test]
    async fn other_error_is_a_tick_error_and_keeps_state() {
        let (mut i, state, _) = ingest(vec![
            Step::Ok(vec![channel_utxo(1, 100)], cp(200)),
            Step::Err("connection reset"),
        ]);
        i.tick().await.unwrap();
        assert!(i.tick().await.is_err());
        assert_eq!(channels(&state), 1);
        assert_eq!(state.read().unwrap().ledger_tip().unwrap().height, 200);
    }

    #[tokio::test]
    async fn snapshot_restores_and_resumes_with_a_delta() {
        let (mut i, state, _) = ingest(vec![Step::Ok(
            vec![channel_utxo(1, 100), channel_utxo(2, 150)],
            cp(200),
        )]);
        i.tick().await.unwrap();
        let bytes = state.read().unwrap().snapshot().expect("built");

        let config = StateConfig {
            retained_depth: 100,
            reorg_margin: 10,
            max_page_size: 100,
        };
        let restored = IndexState::restore(spec(), config, &bytes).unwrap();
        let req = subbit_index_dto_http::SearchChannelsRequest {
            points: vec![],
            max_items: None,
        };
        let a = state.read().unwrap().search(&req).unwrap();
        let b = restored.search(&req).unwrap();
        assert_eq!(a.items, b.items);
        assert_eq!(restored.checkpoint(), state.read().unwrap().checkpoint());
        assert!(IndexState::restore(spec(), config, &bytes[..bytes.len() / 2]).is_err());

        // Ticking a restored state fetches a delta, not the history.
        let mut j = Ingest::new(
            Fake {
                script: vec![Step::Ok(
                    vec![channel_utxo(1, 100), channel_utxo(2, 150)],
                    cp(205),
                )]
                .into(),
                ..Fake::default()
            },
            spec(),
            Arc::new(RwLock::new(restored)),
            Arc::new(Metrics::default()),
        );
        assert_eq!(j.tick().await.unwrap(), Tick::Delta);
        assert_eq!(j.client.calls, vec![Some(2000)], "from the snapshot's tip");
    }

    /// No channel changes for many blocks: deltas still resume from recent
    /// Floe tips, never from the old channel block (which would age out of
    /// Floe's window and force a rebuild every tick).
    #[tokio::test]
    async fn a_quiet_chain_resumes_from_recent_tips() {
        let script = (0..=16)
            .map(|k| Step::Ok(vec![channel_utxo(1, 100)], cp(200 + k)))
            .collect();
        let (mut i, _, _) = ingest(script);
        assert_eq!(
            i.tick().await.unwrap(),
            Tick::Rebuilt(RebuildReason::Initial)
        );
        for _ in 1..=16 {
            assert_eq!(i.tick().await.unwrap(), Tick::Delta);
        }
        let calls = &i.client.calls;
        assert!(calls[1..].iter().all(|c| *c >= Some(2000)), "{calls:?}");
        // Before the last tick the tip is 215: the newest tip 10 deep is 205.
        assert_eq!(calls.last(), Some(&Some(2050)));
    }

    /// Floe rejects the checkpoint: forget it and resume from an older
    /// recorded tip, with no rebuild.
    #[tokio::test]
    async fn a_rollback_walks_back_to_an_older_tip() {
        let rows = || vec![channel_utxo(1, 100)];
        let (mut i, _, _) = ingest(vec![
            Step::Ok(rows(), cp(200)),
            Step::Ok(rows(), cp(205)),
            Step::Ok(rows(), cp(210)),
            Step::Ok(rows(), cp(215)),
            Step::Ok(rows(), cp(220)),
            rolled_back(),
            Step::Ok(rows(), cp(219)),
        ]);
        for _ in 0..5 {
            i.tick().await.unwrap();
        }
        assert_eq!(i.tick().await.unwrap(), Tick::Delta);
        // Tip 220, margin 10: 210 first; rejected, so 205.
        assert_eq!(i.client.calls[5..], [Some(2100), Some(2050)]);
    }

    /// `channel_utxo`, spent by `tx`: its line ends at `tx`'s block.
    fn spent_utxo(tag: u8, height: u64, tx: [u8; 32]) -> Utxo {
        Utxo {
            spent_by: Some(tx),
            ..channel_utxo(tag, height)
        }
    }

    /// A rebuild after "too old" reuses every spend it already resolved.
    #[tokio::test]
    async fn a_too_old_rebuild_reuses_known_spends() {
        let tx = [9u8; 32];
        let (mut i, state, _) = ingest(vec![
            Step::Ok(vec![spent_utxo(1, 100, tx)], cp(200)),
            too_old(),
            Step::Ok(vec![spent_utxo(1, 100, tx)], cp(205)),
        ]);
        i.client.blocks.insert(tx, cp(150));
        i.tick().await.unwrap();
        assert_eq!(i.client.reads, vec![tx]);
        assert_eq!(
            i.tick().await.unwrap(),
            Tick::Rebuilt(RebuildReason::TooOld)
        );
        assert_eq!(i.client.reads, vec![tx], "not asked again");
        assert_eq!(state.read().unwrap().spend_count(), 1);
    }

    /// After a rollback only spends too deep to roll back are reused; a recent
    /// one is resolved again (its tx may have landed elsewhere).
    #[tokio::test]
    async fn a_rolled_back_rebuild_resolves_recent_spends_again() {
        let tx = [9u8; 32];
        let (mut i, _, _) = ingest(vec![
            Step::Ok(vec![spent_utxo(1, 100, tx)], cp(200)),
            rolled_back(),
            Step::Ok(vec![spent_utxo(1, 100, tx)], cp(205)),
        ]);
        i.client.blocks.insert(tx, cp(150));
        i.tick().await.unwrap();
        assert_eq!(
            i.tick().await.unwrap(),
            Tick::Rebuilt(RebuildReason::RolledBack)
        );
        assert_eq!(i.client.reads, vec![tx, tx]);
    }
}
