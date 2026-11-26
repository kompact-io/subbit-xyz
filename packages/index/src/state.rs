//! The index's in-memory cache over Floe: pure and synchronous (the
//! caller does all I/O).
//!
//! Per `(Constants, stake)` partition it holds the parsed items and the
//! lines built from them (`lineage::build_lines`, with end-markers), the
//! partition's *change point* (the block of its newest item, markers
//! included), and a global *known points* set (every block that holds an
//! item or marker). It ingests Floe's `search_since` deltas and serves
//! `SearchChannels`.
//!
//! See `plan-index-incremental.md` ("API: SearchChannels", "Cache").
//!
//! Cost per tick: O(delta + touched partitions) -- the delta carries
//! every unspent row, so in practice O(live channels) plus the rebuild
//! of each touched partition (O(that partition's items)). Where it is
//! not:
//! - a full `rebuild` and a delta from `ORIGIN` are O(history);
//! - [`IndexState::prune`] is O(state).
//!
//! Two different cuts, not to be confused:
//! - *storage* ([`IndexState::prune`]): mirrors Floe's own pruning, so
//!   the state never holds more than a fresh `rebuild` from Floe would.
//!   Driven by the server only, never by `apply_delta`/`rebuild`.
//! - *serving* ([`trim_line`]): what a client is sent, `retained_depth`
//!   blocks behind the tip (far shallower than Floe's window).

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use floe_dto_http::query::{ChainPoint, Utxo};
use subbit_core::{Hash28, Hash32};
use subbit_floe::ChannelSpec;
use subbit_index_dto_http::{
    Channel, ConstantsExt, Line, OutputReference, Point, SearchChannelsRequest,
    SearchChannelsResponse,
};
use subbit_l1_dto::Constants;

use crate::lineage::{
    Parsed, build_lines, chain_point_to_point, index_by_ref, marker_spends, parse,
};

/// Page size when the request names none (still clamped by
/// `StateConfig::max_page_size`).
pub const DEFAULT_PAGE_SIZE: u32 = 100;

/// Partition key.
type Key = (Constants, Option<Hash28>);

/// The implicit, always-known start of the chain. A client sending it
/// (or no points) means "from origin".
///
/// A function, not a `const`: `Hash32` has no const constructor.
pub fn origin() -> Point {
    Point {
        slot: 0,
        hash: Hash32::new([0; 32]),
        height: 0,
    }
}

pub fn is_origin(p: &Point) -> bool {
    *p == origin()
}

/// Blocks after which a block can no longer be rolled back: Cardano's
/// security parameter `k` (mainnet and preprod).
pub const IMMUTABLE_DEPTH: u64 = 2160;

/// Which resolved spends a full fetch may reuse rather than resolve again
/// (`IndexState::known_spends`). A spending tx's block only changes if that
/// block is rolled back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    /// Nothing was rolled back (the checkpoint aged out of Floe's window):
    /// every resolved spend is still where it was.
    All,
    /// A rollback may have moved recent txs: only spends at least
    /// [`IMMUTABLE_DEPTH`] below the new tip are reused.
    Immutable,
}

#[derive(Debug, Clone, Copy)]
pub struct StateConfig {
    /// Blocks behind the ledger tip served to clients (`trim_line`) and
    /// that they can resume from. Serving only: storage follows Floe's
    /// window instead (`IndexState::prune`).
    pub retained_depth: u64,
    /// Blocks behind the ledger tip at which the delta checkpoint sits.
    pub reorg_margin: u64,
    /// Upper clamp on a page's channel count (soft: whole blocks).
    pub max_page_size: u32,
}

/// The delta contradicts the cache; the caller must `rebuild` from a
/// full fetch. The state is left untouched.
#[derive(Debug, thiserror::Error)]
#[error("cache inconsistent with delta: {0}")]
pub struct Inconsistent(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SearchError {
    /// No client point is usable: the client must start from scratch (410).
    #[error("gone: none of the points is known and retained")]
    Gone,
    /// No first build yet (503).
    #[error("not ready")]
    NotReady,
}

/// What one [`IndexState::prune`] dropped or forgot.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PruneStats {
    /// Items dropped (spent before the cutoff).
    pub items: usize,
    /// Items kept whose creation point was zeroed (block before the cutoff).
    pub zeroed: usize,
    /// `spends` entries dropped (no remaining item references them).
    pub spends: usize,
    /// Partitions dropped (no item left).
    pub partitions: usize,
}

const SNAPSHOT_VERSION: u8 = 1;

/// [`IndexState::snapshot`]'s wire form.
#[derive(minicbor::Encode, minicbor::Decode)]
struct Snapshot {
    #[n(0)]
    version: u8,
    #[n(1)]
    tip: Point,
    #[n(2)]
    items: Vec<StoredItem>,
    #[n(3)]
    spends: Vec<StoredSpend>,
}

#[derive(minicbor::Encode, minicbor::Decode)]
struct StoredSpend {
    #[n(0)]
    tx_hash: Hash32,
    #[n(1)]
    block: Point,
}

/// A cached `Parsed` item (`Parsed` itself stays free of wire concerns).
#[derive(minicbor::Encode, minicbor::Decode)]
struct StoredItem {
    #[n(0)]
    txo_ref: OutputReference,
    #[n(1)]
    created_at: Point,
    #[n(2)]
    spent_by: Option<Hash32>,
    #[n(3)]
    constants: Constants,
    #[n(4)]
    stake_hash: Option<Hash28>,
    #[n(5)]
    stage: subbit_l1_dto::Stage,
    #[n(6)]
    amount: u64,
}

impl From<&Parsed> for StoredItem {
    fn from(p: &Parsed) -> Self {
        Self {
            txo_ref: p.txo_ref,
            created_at: p.created_at,
            spent_by: p.spent_by.map(Hash32::new),
            constants: p.constants.clone(),
            stake_hash: p.stake_hash,
            stage: p.stage.clone(),
            amount: p.amount,
        }
    }
}

impl From<StoredItem> for Parsed {
    fn from(s: StoredItem) -> Self {
        Self {
            txo_ref: s.txo_ref,
            created_at: s.created_at,
            spent_by: s.spent_by.map(|h| h.to_bytes()),
            constants: s.constants,
            stake_hash: s.stake_hash,
            stage: s.stage,
            amount: s.amount,
        }
    }
}

#[derive(Clone)]
struct Partition {
    items: BTreeMap<OutputReference, Parsed>,
    lines: Vec<Line>,
    /// Point of the newest item or marker (valid when `lines` is
    /// non-empty).
    change: Point,
}

#[derive(Clone)]
pub struct IndexState {
    spec: ChannelSpec,
    config: StateConfig,
    ledger_tip: Option<Point>,
    parts: BTreeMap<Key, Partition>,
    /// Unspent cached items -> slot of their block.
    live: BTreeMap<OutputReference, u64>,
    /// Spending tx hash -> its block, for end-markers.
    spends: BTreeMap<[u8; 32], Point>,
    spends_by_slot: BTreeMap<u64, BTreeSet<[u8; 32]>>,
    /// Change-point slot -> (the block, partitions whose newest item is in it).
    by_change: BTreeMap<u64, (Point, BTreeSet<Key>)>,
    /// Slot -> (block, number of line items created in it).
    known: BTreeMap<u64, (Point, usize)>,
    /// Floe ledger tips seen, by height: the last `2 * reorg_margin` blocks
    /// of them, plus the newest at least `reorg_margin` deep. Where deltas resume
    /// (`checkpoint`). Facts about the chain, not cached channel data, so a
    /// rebuild keeps them.
    tips: BTreeMap<u64, Point>,
    /// Spending txs Floe could not find (`mark_unfound`), left out of
    /// `unresolved_spends` so they are not asked for every tick. Not
    /// persisted, and cleared by a `rebuild`, so they are retried then.
    unfound: BTreeSet<[u8; 32]>,
}

impl IndexState {
    pub fn new(spec: ChannelSpec, config: StateConfig) -> Self {
        Self {
            spec,
            config,
            ledger_tip: None,
            parts: BTreeMap::new(),
            live: BTreeMap::new(),
            spends: BTreeMap::new(),
            spends_by_slot: BTreeMap::new(),
            by_change: BTreeMap::new(),
            known: BTreeMap::new(),
            tips: BTreeMap::new(),
            unfound: BTreeSet::new(),
        }
    }

    pub fn config(&self) -> &StateConfig {
        &self.config
    }

    pub fn ledger_tip(&self) -> Option<Point> {
        self.ledger_tip
    }

    pub fn is_ready(&self) -> bool {
        self.ledger_tip.is_some()
    }

    pub fn partition_count(&self) -> usize {
        self.parts.len()
    }

    pub fn known_point_count(&self) -> usize {
        self.known.len()
    }

    /// Cached items, spent or not.
    pub fn item_count(&self) -> usize {
        self.parts.values().map(|p| p.items.len()).sum()
    }

    /// Resolved spending-tx blocks held for end-markers.
    pub fn spend_count(&self) -> usize {
        self.spends.len()
    }

    /// The newest known point (other than the origin) at or below
    /// `height`.
    pub fn known_point_at_or_below(&self, height: u64) -> Option<Point> {
        self.known
            .values()
            .rev()
            .map(|(p, _)| *p)
            .find(|p| p.height <= height && !is_origin(p))
    }

    // ---- ingest ----------------------------------------------------

    /// Where the next delta fetch starts: the newest recorded Floe tip at
    /// least `reorg_margin` blocks behind the current one, or the oldest
    /// recorded tip while none is that deep yet (a rollback past it costs a
    /// rebuild). `None` before the first build, `ORIGIN` once every tip was
    /// forgotten (`forget_tips_from`): either way, a full fetch.
    ///
    /// Floe accepts any block still on its chain, so this follows Floe's
    /// tip, polled every tick, rather than the blocks channels changed in:
    /// those stop moving on a quiet chain and age out of Floe's window.
    pub fn checkpoint(&self) -> Option<Point> {
        let tip = self.ledger_tip?;
        let bound = tip.height.saturating_sub(self.config.reorg_margin);
        Some(
            self.tips
                .range(..=bound)
                .next_back()
                .or_else(|| self.tips.first_key_value())
                .map(|(_, p)| *p)
                .unwrap_or_else(origin),
        )
    }

    /// Floe says `since` is no longer on its chain: forget it and every
    /// recorded tip above it, so `checkpoint` walks back to an older one.
    pub fn forget_tips_from(&mut self, since: &Point) {
        self.tips.retain(|h, _| *h < since.height);
    }

    fn record_tip(&mut self, tip: Point) {
        // Anything at or above the new tip is from an abandoned fork (or is
        // this tip again).
        self.tips.retain(|h, _| *h < tip.height);
        self.tips.insert(tip.height, tip);
        // Keep `2 * reorg_margin` blocks of them, so a rollback past the
        // checkpoint can walk back to an older one, and always the newest at
        // least `reorg_margin` deep (ticks may be sparser than blocks).
        let margin = self.config.reorg_margin;
        let bound = tip.height.saturating_sub(margin);
        let floor = tip.height.saturating_sub(2 * margin);
        let deep = self.tips.range(..=bound).next_back().map(|(h, _)| *h);
        self.tips.retain(|h, _| *h >= floor || Some(*h) == deep);
    }

    /// The blocks of `needed` spending txs this state already resolved and
    /// may keep through a rebuild to `tip`, per `keep`. A full fetch resolves
    /// only the rest, and passes these to `rebuild` alongside.
    pub fn known_spends(
        &self,
        needed: &BTreeSet<[u8; 32]>,
        tip: &ChainPoint,
        keep: Keep,
    ) -> BTreeMap<[u8; 32], Point> {
        needed
            .iter()
            .filter_map(|h| self.spends.get(h).map(|p| (*h, *p)))
            .filter(|(_, p)| match keep {
                Keep::All => true,
                Keep::Immutable => p.height + IMMUTABLE_DEPTH <= tip.height,
            })
            .collect()
    }

    /// Spending tx hashes whose block the caller must resolve (`ReadTx`)
    /// to place end-markers for `utxos`, minus those already resolved.
    ///
    /// Pass the `since` the delta was fetched with (`None` for a full
    /// fetch): cached entries after it are about to be purged and don't
    /// count as resolved (the same tx may land in another block on the
    /// new fork).
    pub fn spends_needed(&self, since: Option<&Point>, utxos: &[Utxo]) -> BTreeSet<[u8; 32]> {
        let items: Vec<Parsed> = utxos.iter().filter_map(|u| parse(u, &self.spec)).collect();
        self.spends_needed_parsed(since, items)
    }

    fn spends_needed_parsed(
        &self,
        since: Option<&Point>,
        items: Vec<Parsed>,
    ) -> BTreeSet<[u8; 32]> {
        let mut by_key: BTreeMap<Key, Vec<Parsed>> = BTreeMap::new();
        for p in items {
            by_key
                .entry((p.constants.clone(), p.stake_hash))
                .or_default()
                .push(p);
        }
        by_key
            .into_values()
            .flat_map(|v| marker_spends(&index_by_ref(v)))
            .filter(|h| match (since, self.spends.get(h)) {
                (Some(s), Some(known)) => known.slot > s.slot,
                _ => true,
            })
            .collect()
    }

    /// Replace everything from a full fetch.
    pub fn rebuild(
        &mut self,
        utxos: Vec<Utxo>,
        spends: BTreeMap<[u8; 32], Point>,
        ledger_tip: ChainPoint,
    ) {
        let items = utxos.iter().filter_map(|u| parse(u, &self.spec)).collect();
        self.rebuild_parsed(items, spends, chain_point_to_point(&ledger_tip));
    }

    /// Apply Floe's delta for `since`: every currently-unspent row plus
    /// rows spent after `since`. On `Err` the state is unchanged and the
    /// caller must do a full fetch and `rebuild`.
    pub fn apply_delta(
        &mut self,
        since: Point,
        utxos: Vec<Utxo>,
        spends: BTreeMap<[u8; 32], Point>,
        ledger_tip: ChainPoint,
    ) -> Result<(), Inconsistent> {
        let items = utxos.iter().filter_map(|u| parse(u, &self.spec)).collect();
        self.apply_parsed(since, items, spends, chain_point_to_point(&ledger_tip))
    }

    fn rebuild_parsed(
        &mut self,
        items: Vec<Parsed>,
        spends: BTreeMap<[u8; 32], Point>,
        tip: Point,
    ) {
        self.parts.clear();
        self.live.clear();
        self.spends.clear();
        self.spends_by_slot.clear();
        self.by_change.clear();
        self.known.clear();
        self.unfound.clear();
        self.ingest(None, items, spends, tip)
            .expect("no consistency check without a checkpoint");
    }

    fn apply_parsed(
        &mut self,
        since: Point,
        items: Vec<Parsed>,
        spends: BTreeMap<[u8; 32], Point>,
        tip: Point,
    ) -> Result<(), Inconsistent> {
        self.ingest(Some(since), items, spends, tip)
    }

    fn ingest(
        &mut self,
        since: Option<Point>,
        items: Vec<Parsed>,
        spends: BTreeMap<[u8; 32], Point>,
        tip: Point,
    ) -> Result<(), Inconsistent> {
        // 1. Consistency, before any mutation. A cached unspent item that
        // is not purged (created at/before `since`) must still be unspent,
        // so must be in the delta.
        if let Some(since) = &since {
            let delta: BTreeSet<OutputReference> = items.iter().map(|p| p.txo_ref).collect();
            if let Some((r, _)) = self
                .live
                .iter()
                .find(|(r, slot)| **slot <= since.slot && !delta.contains(*r))
            {
                return Err(Inconsistent(format!(
                    "cached unspent {}#{} created at or before slot {} missing from delta",
                    r.tx_hash, r.index, since.slot
                )));
            }
        }

        let mut touched: BTreeSet<Key> = BTreeSet::new();

        // 2. Purge everything after `since`.
        if let Some(since) = &since {
            let keys: Vec<Key> = self
                .by_change
                .range((Bound::Excluded(since.slot), Bound::Unbounded))
                .flat_map(|(_, (_, keys))| keys.iter().cloned())
                .collect();
            for key in keys {
                if let Some(part) = self.parts.get_mut(&key) {
                    let live = &mut self.live;
                    part.items.retain(|r, p| {
                        let keep = p.created_at.slot <= since.slot;
                        if !keep {
                            live.remove(r);
                        }
                        keep
                    });
                }
                touched.insert(key);
            }
            let stale: Vec<u64> = self
                .spends_by_slot
                .range((Bound::Excluded(since.slot), Bound::Unbounded))
                .map(|(s, _)| *s)
                .collect();
            for slot in stale {
                for h in self.spends_by_slot.remove(&slot).unwrap_or_default() {
                    self.spends.remove(&h);
                }
            }
        }

        // 3. Merge spends.
        let new_spends = self.merge_spends(spends);

        // 4. Upsert the delta.
        for p in items {
            let key: Key = (p.constants.clone(), p.stake_hash);
            if p.spent_by.is_some_and(|h| new_spends.contains(&h)) {
                touched.insert(key.clone());
            }
            if p.spent_by.is_none() {
                self.live.insert(p.txo_ref, p.created_at.slot);
            } else {
                self.live.remove(&p.txo_ref);
            }
            let part = self.parts.entry(key.clone()).or_insert_with(|| Partition {
                items: BTreeMap::new(),
                lines: Vec::new(),
                change: origin(),
            });
            let unchanged = part.items.get(&p.txo_ref).is_some_and(|o| {
                o.spent_by == p.spent_by
                    && o.created_at == p.created_at
                    && o.stage == p.stage
                    && o.amount == p.amount
            });
            if !unchanged {
                touched.insert(key);
                part.items.insert(p.txo_ref, p);
            }
        }

        // 5. Rebuild touched partitions.
        for key in touched {
            self.rebuild_partition(key, tip);
        }
        self.ledger_tip = Some(tip);
        self.record_tip(tip);
        Ok(())
    }

    /// Every end-marker's spending tx whose block is not known yet, over
    /// the whole state (not just one delta's rows): those markers sit at the
    /// ledger tip until resolved (`add_spends`). Excludes txs Floe could not
    /// find (`mark_unfound`) until the next rebuild. Lets a caller that
    /// applies rows before their spends (`ingest::tick_in_steps`) pick up
    /// whatever an earlier, interrupted resolution left, including after a
    /// `restore`.
    pub fn unresolved_spends(&self) -> BTreeSet<[u8; 32]> {
        self.parts
            .values()
            .flat_map(|part| marker_spends(&part.items))
            .filter(|h| !self.spends.contains_key(h) && !self.unfound.contains(h))
            .collect()
    }

    /// Floe has no such spending tx: stop asking for it (`unresolved_spends`)
    /// until the next rebuild. Its marker stays at the ledger tip.
    pub fn mark_unfound(&mut self, tx: [u8; 32]) {
        self.unfound.insert(tx);
    }

    /// Records resolved spending-tx blocks; returns their hashes.
    fn merge_spends(&mut self, spends: BTreeMap<[u8; 32], Point>) -> BTreeSet<[u8; 32]> {
        let hashes: BTreeSet<[u8; 32]> = spends.keys().copied().collect();
        for (h, p) in spends {
            if let Some(old) = self.spends.insert(h, p)
                && old.slot != p.slot
                && let Some(set) = self.spends_by_slot.get_mut(&old.slot)
            {
                set.remove(&h);
                if set.is_empty() {
                    self.spends_by_slot.remove(&old.slot);
                }
            }
            self.spends_by_slot.entry(p.slot).or_default().insert(h);
        }
        hashes
    }

    /// Places end-markers whose spending tx was resolved after the items
    /// were ingested (`rebuild`/`apply_delta` with those spends missing,
    /// whose markers fell back to the ledger tip). Ingesting the items and
    /// the spends in one call, or in these two steps, ends in the same
    /// state; the two steps let a caller show the lines before every
    /// spend is resolved. Returns how many partitions changed. A no-op
    /// before the first build.
    pub fn add_spends(&mut self, spends: BTreeMap<[u8; 32], Point>) -> usize {
        let Some(tip) = self.ledger_tip else {
            return 0;
        };
        let hashes = self.merge_spends(spends);
        let touched: BTreeSet<Key> = self
            .parts
            .iter()
            .filter(|(_, part)| {
                part.items
                    .values()
                    .any(|p| p.spent_by.is_some_and(|h| hashes.contains(&h)))
            })
            .map(|(key, _)| key.clone())
            .collect();
        let n = touched.len();
        for key in touched {
            self.rebuild_partition(key, tip);
        }
        n
    }

    fn rebuild_partition(&mut self, key: Key, tip: Point) {
        let Some(mut part) = self.parts.remove(&key) else {
            return;
        };
        // Retire the old derived data.
        if !part.lines.is_empty() {
            for item in part.lines.iter().flat_map(|l| &l.0) {
                if let Some((_, n)) = self.known.get_mut(&item.created_at.slot) {
                    *n -= 1;
                    if *n == 0 {
                        self.known.remove(&item.created_at.slot);
                    }
                }
            }
            if let Some((_, keys)) = self.by_change.get_mut(&part.change.slot) {
                keys.remove(&key);
                if keys.is_empty() {
                    self.by_change.remove(&part.change.slot);
                }
            }
        }
        if part.items.is_empty() {
            return;
        }
        part.lines = build_lines(part.items.values().cloned().collect(), &self.spends, tip);
        let mut change: Option<Point> = None;
        for item in part.lines.iter().flat_map(|l| &l.0) {
            // Latest wins: a retained entry may hold a purged fork's block
            // for this slot (another partition not yet rebuilt this tick).
            let e = self
                .known
                .entry(item.created_at.slot)
                .or_insert((item.created_at, 0));
            e.0 = item.created_at;
            e.1 += 1;
            if change.is_none_or(|c| item.created_at.slot > c.slot) {
                change = Some(item.created_at);
            }
        }
        let Some(change) = change else { return };
        part.change = change;
        let e = self
            .by_change
            .entry(change.slot)
            .or_insert_with(|| (change, BTreeSet::new()));
        e.0 = change; // latest wins, as for `known`
        e.1.insert(key.clone());
        self.parts.insert(key, part);
    }

    // ---- storage ---------------------------------------------------

    /// Forget what Floe forgets when it prunes at `cutoff` (the oldest
    /// block it retains), so the state matches a fresh `rebuild` from a
    /// Floe pruned there:
    /// - drop every item spent in a block before `cutoff` (Floe's
    ///   `spent_slot < cutoff_slot`);
    /// - zero the creation point of every kept item created before it
    ///   (Floe's unknown `block_ref` for a pruned block);
    /// - drop `spends` entries no kept item references, and partitions
    ///   left empty; rebuild the touched partitions' lines, change points
    ///   and known points as `apply_delta` does.
    ///
    /// An item's spending block is its `spends` entry, else the block of
    /// any cached item its spending tx created (a line's next item). A
    /// zero (unknown) block counts as before the cutoff: Floe has already
    /// pruned it. A spend whose block is unknown here (an unresolved
    /// end-marker, at the ledger tip) is kept: it may be recent, and a
    /// rebuild sorts it out.
    ///
    /// Only the server calls this; a client cache keeps its history.
    /// A no-op before the first build.
    pub fn prune(&mut self, cutoff: Point) -> PruneStats {
        let mut stats = PruneStats::default();
        let Some(tip) = self.ledger_tip else {
            return stats;
        };
        let created: BTreeMap<[u8; 32], u64> = self
            .parts
            .values()
            .flat_map(|p| p.items.values())
            .map(|p| (p.txo_ref.tx_hash.to_bytes(), p.created_at.slot))
            .collect();
        let spent_slot = |h: &[u8; 32]| {
            self.spends
                .get(h)
                .map(|p| p.slot)
                .or_else(|| created.get(h).copied())
        };
        let mut touched: Vec<Key> = Vec::new();
        let mut referenced: BTreeSet<[u8; 32]> = BTreeSet::new();
        for (key, part) in &mut self.parts {
            let before = part.items.len();
            part.items.retain(|_, p| {
                p.spent_by
                    .is_none_or(|h| spent_slot(&h).is_none_or(|s| s >= cutoff.slot))
            });
            let mut changed = part.items.len() != before;
            stats.items += before - part.items.len();
            for p in part.items.values_mut() {
                if p.created_at.slot < cutoff.slot && !is_origin(&p.created_at) {
                    p.created_at = origin();
                    stats.zeroed += 1;
                    changed = true;
                    if let Some(slot) = self.live.get_mut(&p.txo_ref) {
                        *slot = 0;
                    }
                }
                referenced.extend(p.spent_by);
            }
            if changed {
                touched.push(key.clone());
            }
        }
        let before = self.spends.len();
        self.spends.retain(|h, _| referenced.contains(h));
        stats.spends = before - self.spends.len();
        self.spends_by_slot.retain(|_, hs| {
            hs.retain(|h| referenced.contains(h));
            !hs.is_empty()
        });
        self.unfound.retain(|h| referenced.contains(h));
        for key in touched {
            stats.partitions += usize::from(self.parts[&key].items.is_empty());
            self.rebuild_partition(key, tip);
        }
        stats
    }

    // ---- persistence -----------------------------------------------

    /// The minimum to resume from: every cached item, the resolved
    /// spends and the ledger tip, as CBOR. Everything else (lines,
    /// change points, known points) is derived, so [`Self::restore`]
    /// rebuilds it. `None` before the first build.
    pub fn snapshot(&self) -> Option<Vec<u8>> {
        let tip = self.ledger_tip?;
        let snapshot = Snapshot {
            version: SNAPSHOT_VERSION,
            tip,
            items: self
                .parts
                .values()
                .flat_map(|p| p.items.values())
                .map(StoredItem::from)
                .collect(),
            spends: self
                .spends
                .iter()
                .map(|(h, p)| StoredSpend {
                    tx_hash: Hash32::new(*h),
                    block: *p,
                })
                .collect(),
        };
        Some(minicbor::to_vec(&snapshot).expect("encoding to a Vec cannot fail"))
    }

    /// A state resumed from [`Self::snapshot`] bytes. The next delta then
    /// starts from `checkpoint()`, not from genesis; if Floe no longer
    /// knows that point the caller's tick rebuilds, as for any stale cache.
    pub fn restore(
        spec: ChannelSpec,
        config: StateConfig,
        bytes: &[u8],
    ) -> Result<Self, minicbor::decode::Error> {
        let snapshot: Snapshot = minicbor::decode(bytes)?;
        if snapshot.version != SNAPSHOT_VERSION {
            return Err(minicbor::decode::Error::message("unknown snapshot version"));
        }
        let mut state = Self::new(spec, config);
        let items = snapshot.items.into_iter().map(Parsed::from).collect();
        let spends = snapshot
            .spends
            .into_iter()
            .map(|s| (s.tx_hash.to_bytes(), s.block))
            .collect();
        state.rebuild_parsed(items, spends, snapshot.tip);
        Ok(state)
    }

    // ---- query -----------------------------------------------------

    fn is_known(&self, p: &Point) -> bool {
        self.known
            .get(&p.slot)
            .is_some_and(|(k, _)| k.hash == p.hash && k.height == p.height)
    }

    /// `Ok(None)` is "from origin".
    fn select_intersect(&self, points: &[Point], floor: u64) -> Result<Option<Point>, SearchError> {
        let Some(first) = points.first() else {
            return Ok(None);
        };
        if is_origin(first) {
            return Ok(None);
        }
        if self.is_known(first) {
            return Ok(Some(*first));
        }
        for p in &points[1..] {
            if is_origin(p) {
                if floor == 0 {
                    return Ok(None);
                }
            } else if p.height >= floor && self.is_known(p) {
                return Ok(Some(*p));
            }
        }
        Err(SearchError::Gone)
    }

    pub fn search(
        &self,
        req: &SearchChannelsRequest,
    ) -> Result<SearchChannelsResponse, SearchError> {
        let tip = self.ledger_tip.ok_or(SearchError::NotReady)?;
        let retained = self.config.retained_depth;
        let floor = tip.height.saturating_sub(retained);
        let intersect = self.select_intersect(&req.points, floor)?;
        let start = intersect.map_or(0, |p| p.slot + 1);
        let limit = req
            .max_items
            .unwrap_or(DEFAULT_PAGE_SIZE)
            .min(self.config.max_page_size)
            .max(1) as usize;

        let mut items = Vec::new();
        let mut point = intersect.unwrap_or_else(origin);
        let mut more = false;
        let mut blocks = self.by_change.range(start..);
        for (_, (block, keys)) in blocks.by_ref() {
            for key in keys {
                let part = &self.parts[key];
                items.push(Channel {
                    constants_ext: ConstantsExt {
                        constants: key.0.clone(),
                        delegation: key.1,
                    },
                    lines: part.lines.iter().map(|l| trim_line(l, floor)).collect(),
                });
            }
            point = *block;
            // Never end a page on the origin group (items Floe could not place,
            // zero `block_ref`): a cursor at origin means "from origin", so the
            // client would be sent the same page forever.
            if items.len() >= limit && !is_origin(block) {
                break;
            }
        }
        if blocks.next().is_some() {
            more = true;
        }
        Ok(SearchChannelsResponse {
            intersect,
            items,
            point,
            more,
            ledger_tip: tip,
            retained_depth: retained,
        })
    }
}

/// Serve-time cut (`floor_height` = tip - `retained_depth`): a line keeps
/// every item at `height >= floor_height` plus the newest item older than
/// that, which preserves the gate's candidate (newest item at least
/// `finality_depth` deep) for any `finality_depth` up to the retained
/// depth. An item whose creation point Floe forgot (zero, height 0) is
/// as deep as can be, so it is that kept item when it is a line's newest
/// old one.
///
/// The stored lines are not touched; storage is bounded separately, to
/// Floe's window, by [`IndexState::prune`].
pub fn trim_line(line: &Line, floor_height: u64) -> Line {
    let first = line
        .0
        .partition_point(|i| i.created_at.height < floor_height);
    Line(line.0[first.saturating_sub(1)..].to_vec())
}

#[cfg(test)]
mod tests {
    use subbit_core::{Duration, Instant, Tag, VerifyingKey};
    use subbit_index_dto_http::{Item, Stagish};
    use subbit_l1_dto::{Asset, Stage};

    use super::*;

    const NCHAN: u8 = 4;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545F4914F6CDD1D)
        }
        fn below(&mut self, n: u64) -> u64 {
            (self.next() >> 11) % n
        }
    }

    fn spec() -> ChannelSpec {
        ChannelSpec {
            validator_hash: [0; 28],
            min_ada_buffer: 0,
        }
    }

    fn constants(id: u8) -> Constants {
        Constants::new(
            Tag::from([id].as_slice()),
            Asset::Lovelace,
            VerifyingKey::from([0u8; 32]),
            Hash28::from([0u8; 28]),
            Hash28::from([0u8; 28]),
            Duration::from_millis(0),
        )
    }

    fn stake(id: u8) -> Option<Hash28> {
        (id % 2 == 1).then(|| Hash28::from([id; 28]))
    }

    // ---- fake chain ----

    #[derive(Clone)]
    struct Out {
        chan: u8,
        stage: Stage,
        amount: u64,
    }

    #[derive(Clone)]
    struct Tx {
        hash: [u8; 32],
        spends: Vec<OutputReference>,
        outs: Vec<Out>,
    }

    #[derive(Clone)]
    struct Block {
        point: Point,
        txs: Vec<Tx>,
    }

    type TxPoints = BTreeMap<[u8; 32], Point>;

    struct World {
        blocks: Vec<Block>,
        fork: u64,
        txc: u64,
        rng: Rng,
        pending: Vec<Tx>,
    }

    fn bytes(a: u64, b: u64, tag: u8) -> [u8; 32] {
        let mut h = [tag; 32];
        h[..8].copy_from_slice(&a.to_le_bytes());
        h[8..16].copy_from_slice(&b.to_le_bytes());
        h
    }

    fn closed() -> Stage {
        Stage::Closed {
            subbed: 0,
            elapse_at: Instant::from_millis(0),
        }
    }

    impl World {
        fn new(seed: u64) -> Self {
            Self {
                blocks: vec![],
                fork: 0,
                txc: 0,
                rng: Rng(seed | 1),
                pending: vec![],
            }
        }

        fn tip(&self) -> Point {
            self.blocks.last().map_or_else(origin, |b| b.point)
        }

        fn is_canonical(&self, p: &Point) -> bool {
            is_origin(p)
                || p.height
                    .checked_sub(1)
                    .and_then(|i| self.blocks.get(i as usize))
                    .is_some_and(|b| b.point == *p)
        }

        /// All items (with channel id) and the block of every tx.
        fn items(&self) -> (Vec<(Parsed, u8)>, TxPoints) {
            let mut spent_by: BTreeMap<OutputReference, [u8; 32]> = BTreeMap::new();
            let mut tx_point = BTreeMap::new();
            for b in &self.blocks {
                for tx in &b.txs {
                    tx_point.insert(tx.hash, b.point);
                    for s in &tx.spends {
                        spent_by.insert(*s, tx.hash);
                    }
                }
            }
            let mut items = vec![];
            for b in &self.blocks {
                for tx in &b.txs {
                    for (i, o) in tx.outs.iter().enumerate() {
                        let r = OutputReference {
                            tx_hash: Hash32::new(tx.hash),
                            index: i as u64,
                        };
                        items.push((
                            Parsed {
                                txo_ref: r,
                                created_at: b.point,
                                spent_by: spent_by.get(&r).copied(),
                                constants: constants(o.chan),
                                stake_hash: stake(o.chan),
                                stage: o.stage.clone(),
                                amount: o.amount,
                            },
                            o.chan,
                        ));
                    }
                }
            }
            (items, tx_point)
        }

        fn all_items(&self) -> Vec<Parsed> {
            self.items().0.into_iter().map(|(p, _)| p).collect()
        }

        /// Floe's `search_since`: unspent rows plus rows spent after `since`.
        fn delta(&self, since: &Point) -> Vec<Parsed> {
            self.floe_delta(since, &origin())
        }

        /// What a Floe pruned at `cutoff` (its oldest retained block)
        /// holds: rows unspent or spent at/after it, with the creation
        /// point zeroed for blocks before it.
        fn floe_rows(&self, cutoff: &Point) -> Vec<Parsed> {
            let (items, txp) = self.items();
            items
                .into_iter()
                .map(|(p, _)| p)
                .filter(|p| p.spent_by.is_none_or(|h| txp[&h].slot >= cutoff.slot))
                .map(|mut p| {
                    if p.created_at.slot < cutoff.slot {
                        p.created_at = origin();
                    }
                    p
                })
                .collect()
        }

        /// That Floe's `search_since`.
        fn floe_delta(&self, since: &Point, cutoff: &Point) -> Vec<Parsed> {
            let txp = self.items().1;
            self.floe_rows(cutoff)
                .into_iter()
                .filter(|p| p.spent_by.is_none_or(|h| txp[&h].slot > since.slot))
                .collect()
        }

        /// Floe's prune cutoff for depth `k`: the block at `tip - k`
        /// (`ORIGIN`, pruning nothing, when there is none).
        fn cutoff(&self, k: u64) -> Point {
            match self.tip().height.checked_sub(k) {
                Some(h) if h > 0 => self.blocks[h as usize - 1].point,
                _ => origin(),
            }
        }

        fn gen_block(&mut self) {
            let height = self.blocks.len() as u64 + 1;
            let slot = height * 10 + self.rng.below(5);
            let point = Point {
                slot,
                hash: Hash32::new(bytes(self.fork, height, 0xb0)),
                height,
            };
            let (items, _) = self.items();
            let unspent: Vec<(Parsed, u8)> = items
                .into_iter()
                .filter(|(p, _)| p.spent_by.is_none())
                .collect();
            let mut used: BTreeSet<OutputReference> = BTreeSet::new();
            let mut txs = vec![];

            // Re-include a dropped tx (a reorg usually keeps most).
            for _ in 0..2 {
                if self.pending.is_empty() {
                    break;
                }
                let tx = self.pending.remove(0);
                let ok = tx.spends.iter().all(|s| {
                    unspent.iter().any(|(p, _)| p.txo_ref == *s)
                        || txs.iter().any(|t: &Tx| {
                            t.hash == s.tx_hash.to_bytes() && (s.index as usize) < t.outs.len()
                        })
                }) && tx.spends.iter().all(|s| used.insert(*s));
                if ok && self.rng.below(4) != 0 {
                    txs.push(tx);
                }
            }

            for _ in 0..self.rng.below(4) {
                self.txc += 1;
                let hash = bytes(self.txc, self.fork, 0x7a);
                let avail: Vec<&(Parsed, u8)> = unspent
                    .iter()
                    .filter(|(p, _)| !used.contains(&p.txo_ref))
                    .collect();
                let roll = self.rng.below(100);
                if roll < 25 || avail.is_empty() {
                    let chan = self.rng.below(NCHAN as u64) as u8;
                    txs.push(Tx {
                        hash,
                        spends: vec![],
                        outs: vec![Out {
                            chan,
                            stage: Stage::Opened { subbed: 0 },
                            amount: 100,
                        }],
                    });
                    continue;
                }
                let (p, chan) = avail[self.rng.below(avail.len() as u64) as usize];
                used.insert(p.txo_ref);
                let r = self.rng.below(100);
                let out = |stage: Stage, amount: u64| Out {
                    chan: *chan,
                    stage,
                    amount,
                };
                let outs = match &p.stage {
                    Stage::Opened { subbed } => match r {
                        0..50 => vec![out(Stage::Opened { subbed: subbed + 1 }, p.amount)],
                        50..65 => vec![out(closed(), p.amount)],
                        65..80 => vec![],
                        _ => vec![
                            out(Stage::Opened { subbed: subbed + 1 }, p.amount),
                            out(Stage::Opened { subbed: 99 }, 7),
                        ],
                    },
                    Stage::Closed { .. } if r < 50 => vec![out(Stage::Settled, p.amount)],
                    _ => vec![],
                };
                txs.push(Tx {
                    hash,
                    spends: vec![p.txo_ref],
                    outs,
                });
            }
            self.blocks.push(Block { point, txs });
        }

        /// Extend by `base + rand(below)` blocks.
        fn extend_rand(&mut self, below: u64, base: u64) {
            let n = base + self.rng.below(below);
            self.extend(n);
        }

        fn extend(&mut self, n: u64) {
            for _ in 0..n {
                self.gen_block();
            }
        }

        /// Drop the newest `d` blocks, start a new fork. Dropped txs may
        /// come back in later blocks.
        fn rollback(&mut self, d: usize) {
            let keep = self.blocks.len().saturating_sub(d);
            let dropped = self.blocks.split_off(keep);
            self.fork += 1;
            self.pending = dropped.into_iter().flat_map(|b| b.txs).collect();
        }
    }

    // ---- driving the state ----

    fn cfg() -> StateConfig {
        StateConfig {
            retained_depth: 12,
            reorg_margin: 6,
            max_page_size: 5,
        }
    }

    fn tick(state: &mut IndexState, w: &World) {
        tick_at(state, w, &origin())
    }

    /// A tick against a Floe pruned at `cutoff`: a checkpoint before it
    /// is too old (410), so a full rebuild.
    fn tick_at(state: &mut IndexState, w: &World, cutoff: &Point) {
        let tip = w.tip();
        let pts = w.items().1;
        let resolve = |need: BTreeSet<[u8; 32]>| -> BTreeMap<[u8; 32], Point> {
            need.into_iter().map(|h| (h, pts[&h])).collect()
        };
        match state.checkpoint() {
            Some(cp) if w.is_canonical(&cp) && (is_origin(&cp) || cp.slot >= cutoff.slot) => {
                let items = w.floe_delta(&cp, cutoff);
                let need = state.spends_needed_parsed(Some(&cp), items.clone());
                state
                    .apply_parsed(cp, items, resolve(need), tip)
                    .expect("consistent delta");
            }
            _ => {
                let items = w.floe_rows(cutoff);
                let need = state.spends_needed_parsed(None, items.clone());
                state.rebuild_parsed(items, resolve(need), tip);
            }
        }
    }

    fn assert_oracle(state: &IndexState, w: &World) {
        let tip = w.tip();
        let (items, txp) = w.items();
        let mut by_key: BTreeMap<Key, Vec<Parsed>> = BTreeMap::new();
        for (p, _) in items {
            by_key
                .entry((p.constants.clone(), p.stake_hash))
                .or_default()
                .push(p);
        }
        assert_eq!(
            state.parts.keys().collect::<Vec<_>>(),
            by_key.keys().collect::<Vec<_>>()
        );
        let mut known: BTreeMap<u64, usize> = BTreeMap::new();
        let mut change: BTreeMap<u64, BTreeSet<Key>> = BTreeMap::new();
        for (key, items) in by_key {
            let want = build_lines(items, &txp, tip);
            let got = &state.parts[&key];
            assert_eq!(got.lines, want, "lines for partition");
            let mut max = 0;
            for i in want.iter().flat_map(|l| &l.0) {
                *known.entry(i.created_at.slot).or_default() += 1;
                max = max.max(i.created_at.slot);
            }
            assert_eq!(got.change.slot, max);
            change.entry(max).or_default().insert(key);
        }
        assert_eq!(
            state
                .known
                .iter()
                .map(|(s, (_, n))| (*s, *n))
                .collect::<BTreeMap<_, _>>(),
            known
        );
        assert_eq!(
            state
                .by_change
                .iter()
                .map(|(s, (_, k))| (*s, k.clone()))
                .collect::<BTreeMap<_, _>>(),
            change
        );
        for (s, (p, _)) in &state.known {
            assert!(w.is_canonical(p), "known point {s} not canonical");
        }
        // The spend map holds only canonical blocks.
        for (h, p) in &state.spends {
            assert_eq!(txp.get(h), Some(p), "stale spend entry");
        }
    }

    // ---- 1. oracle ----

    #[test]
    fn oracle_matches_build_lines_over_random_chains() {
        for seed in 1..=20u64 {
            let mut w = World::new(seed * 7919);
            let mut st = IndexState::new(spec(), cfg());
            for _ in 0..60 {
                match w.rng.below(10) {
                    0 | 1 => {
                        let d = 1 + w.rng.below(9) as usize;
                        w.rollback(d.min(w.blocks.len()));
                        w.extend_rand(4, 0);
                    }
                    _ => w.extend_rand(3, 1),
                }
                if w.blocks.is_empty() {
                    w.extend(1);
                }
                tick(&mut st, &w);
                assert_oracle(&st, &w);
            }
        }
    }

    // ---- 2. client convergence ----

    #[derive(Default)]
    struct Client {
        view: BTreeMap<Key, Channel>,
        points: Vec<Point>,
        gone: usize,
    }

    #[derive(PartialEq, Debug)]
    enum Step {
        Reset,
        More,
        Done,
    }

    fn key_of(c: &Channel) -> Key {
        (
            c.constants_ext.constants.clone(),
            c.constants_ext.delegation,
        )
    }

    impl Client {
        fn select(&self, retained: u64) -> Vec<Point> {
            let Some(newest) = self.points.last().copied() else {
                return vec![];
            };
            let mut out = vec![newest];
            let mut d = 1u64;
            while d <= retained {
                if let Some(target) = newest.height.checked_sub(d)
                    && let Some(p) = self.points.iter().rev().find(|p| p.height <= target)
                    && out.last() != Some(p)
                {
                    out.push(*p);
                }
                d *= 2;
            }
            out
        }

        fn truncate(&mut self, at: Option<Point>) {
            let cut = at.map_or(0, |p| p.slot);
            for ch in self.view.values_mut() {
                for l in &mut ch.lines {
                    l.0.retain(|i| i.created_at.slot <= cut);
                }
                ch.lines.retain(|l| !l.0.is_empty());
            }
            self.view.retain(|_, c| !c.lines.is_empty());
            self.points.retain(|p| p.slot <= cut);
        }

        fn step(&mut self, st: &IndexState, max_items: Option<u32>) -> Step {
            let retained = st.config().retained_depth;
            let req = SearchChannelsRequest {
                points: self.select(retained),
                max_items,
            };
            let resp = match st.search(&req) {
                Err(SearchError::Gone) => {
                    self.view.clear();
                    self.points.clear();
                    self.gone += 1;
                    return Step::Reset;
                }
                Err(e) => panic!("{e}"),
                Ok(r) => r,
            };
            if resp.intersect != self.points.last().copied() {
                self.truncate(resp.intersect);
            }
            for c in resp.items {
                self.view.insert(key_of(&c), c);
            }
            if !is_origin(&resp.point) && self.points.last() != Some(&resp.point) {
                if let Some(l) = self.points.last() {
                    assert!(l.slot < resp.point.slot, "points must ascend");
                }
                self.points.push(resp.point);
            }
            // Prune below the retained range, but never the newest.
            let floor = resp.ledger_tip.height.saturating_sub(resp.retained_depth);
            let n = self.points.len();
            let mut i = 0;
            self.points.retain(|p| {
                i += 1;
                i == n || p.height >= floor
            });
            if resp.more { Step::More } else { Step::Done }
        }

        fn sync(&mut self, st: &IndexState, max_items: Option<u32>) {
            for _ in 0..10_000 {
                if self.step(st, max_items) == Step::Done {
                    return;
                }
            }
            panic!("sync does not terminate");
        }

        /// The view with every line trimmed to `st`'s current floor.
        fn normalized(&self, st: &IndexState) -> BTreeMap<Key, Channel> {
            let tip = st.ledger_tip().unwrap();
            let floor = tip.height.saturating_sub(st.config().retained_depth);
            self.view
                .iter()
                .map(|(k, c)| {
                    let mut c = c.clone();
                    c.lines = c.lines.iter().map(|l| trim_line(l, floor)).collect();
                    (k.clone(), c)
                })
                .collect()
        }
    }

    fn fresh(st: &IndexState) -> Client {
        let mut c = Client::default();
        c.sync(st, Some(3));
        c
    }

    /// Floe gives zero `block_ref` to UTxOs older than its pruning window, so
    /// they sit at the origin point. A client syncing in small pages must still
    /// terminate and converge, not loop on a cursor at origin.
    #[test]
    fn origin_items_beyond_page_size_terminate() {
        let mut st = IndexState::new(spec(), cfg());
        let mut items = vec![];
        for i in 0..20u8 {
            items.push(Parsed {
                txo_ref: OutputReference {
                    tx_hash: Hash32::new(bytes(i as u64, 0, 0x11)),
                    index: 0,
                },
                created_at: origin(),
                spent_by: None,
                constants: constants(i),
                stake_hash: stake(i),
                stage: Stage::Opened { subbed: 0 },
                amount: 5,
            });
        }
        // One placed item after the origin group.
        let tip = Point {
            slot: 100,
            hash: Hash32::new([7; 32]),
            height: 10,
        };
        items.push(Parsed {
            txo_ref: OutputReference {
                tx_hash: Hash32::new(bytes(99, 0, 0x12)),
                index: 0,
            },
            created_at: tip,
            spent_by: None,
            constants: constants(50),
            stake_hash: None,
            stage: Stage::Opened { subbed: 0 },
            amount: 5,
        });
        st.rebuild_parsed(items, BTreeMap::new(), tip);

        for max in [1, 2, 3, 7] {
            let mut c = Client::default();
            c.sync(&st, Some(max)); // panics if it does not terminate
            assert_eq!(c.view.len(), 21, "max_items={max}");
        }
    }

    #[test]
    fn client_converges_through_random_rollbacks() {
        let mut gone = 0;
        let mut truncated = 0;
        for seed in 1..=25u64 {
            let mut w = World::new(seed * 104729);
            let mut st = IndexState::new(spec(), cfg());
            let mut client = Client::default();
            w.extend(5);
            tick(&mut st, &w);
            for _ in 0..80 {
                match w.rng.below(8) {
                    0..=2 => {
                        let d = [1, 2, 3, 5, 8, 10, 14][w.rng.below(7) as usize];
                        w.rollback(d.min(w.blocks.len() - 1));
                        w.extend_rand(3, d as u64); // tip height never decreases
                    }
                    _ => w.extend_rand(3, 1),
                }
                tick(&mut st, &w);
                if w.rng.below(3) != 0 {
                    let before = client.points.clone();
                    let max = [None, Some(1), Some(2), Some(7)][w.rng.below(4) as usize];
                    client.sync(&st, max);
                    if !before.is_empty() && !client.points.starts_with(&before) {
                        truncated += 1;
                    }
                    let f = fresh(&st);
                    let (a, b) = (client.normalized(&st), f.normalized(&st));
                    if a != b {
                        panic!(
                            "seed {seed} tip {:?} points {:?}\nCLIENT\n{}\nFRESH\n{}",
                            st.ledger_tip().map(|t| (t.slot, t.height)),
                            client
                                .points
                                .iter()
                                .map(|p| (p.slot, p.height))
                                .collect::<Vec<_>>(),
                            debug_fmt::view(&a),
                            debug_fmt::view(&b)
                        );
                    }
                }
            }
            gone += client.gone;
        }
        // The scenario mix must actually exercise both paths.
        assert!(truncated > 0, "no truncation exercised");
        eprintln!("gone resets: {gone}, truncations: {truncated}");
    }

    /// Chain with a channel in nearly every block.
    fn busy_world(blocks: u64) -> World {
        let mut w = World::new(99);
        for i in 0..blocks {
            w.gen_block();
            // Force a fresh channel in each block so every block is a point.
            let last = w.blocks.last_mut().unwrap();
            w.txc += 1;
            last.txs.push(Tx {
                hash: bytes(w.txc, 1000 + i, 0x55),
                spends: vec![],
                outs: vec![Out {
                    chan: i as u8,
                    stage: Stage::Opened { subbed: 0 },
                    amount: 1,
                }],
            });
        }
        w
    }

    #[test]
    fn fork_with_channel_block_before_old_cursor() {
        // Old chain: ... 4, 5(old, slot 54). New fork: 5'(slot 50) with a
        // channel, before the client's old cursor slot. An index-chosen
        // "newest known <= cursor" would pick 5' and keep the orphan.
        let mut w = World::new(5);
        for _ in 0..4 {
            w.gen_block();
        }
        w.blocks.truncate(4);
        let push = |w: &mut World, slot, fork, tag, chan| {
            let h = w.blocks.len() as u64 + 1;
            w.txc += 1;
            let tx = Tx {
                hash: bytes(w.txc, 0, tag),
                spends: vec![],
                outs: vec![Out {
                    chan,
                    stage: Stage::Opened { subbed: 0 },
                    amount: 1,
                }],
            };
            w.blocks.push(Block {
                point: Point {
                    slot,
                    hash: Hash32::new(bytes(fork, h, 0xb0)),
                    height: h,
                },
                txs: vec![tx],
            });
        };
        let mut st = IndexState::new(spec(), cfg());
        // Make sure block 4's slot is below both fork blocks.
        w.blocks[3].point.slot = 40;
        push(&mut w, 54, 1, 0x61, 0); // old block 5
        tick(&mut st, &w);
        let mut client = Client::default();
        client.sync(&st, None);
        assert!(client.view.contains_key(&(constants(0), stake(0))));
        let old_cursor = *client.points.last().unwrap();
        assert_eq!(old_cursor.slot, 54);

        w.rollback(1);
        push(&mut w, 50, 2, 0x62, 2); // new block 5', different channel, slot < 54
        tick(&mut st, &w);
        client.sync(&st, None);
        assert_eq!(client.normalized(&st), fresh(&st).normalized(&st));
        assert!(
            !client.view.contains_key(&(constants(0), stake(0))) || {
                // channel 0 may also exist from blocks 1..4; then it must not
                // contain the orphan item.
                client.view[&(constants(0), stake(0))]
                    .lines
                    .iter()
                    .flat_map(|l| &l.0)
                    .all(|i| i.created_at.slot != 54)
            }
        );
        assert!(client.view.contains_key(&(constants(2), stake(2))));
    }

    #[test]
    fn rollback_deeper_than_retained_is_gone() {
        let mut w = busy_world(30);
        let mut st = IndexState::new(spec(), cfg());
        tick(&mut st, &w);
        let mut client = Client::default();
        client.sync(&st, None);
        let req = SearchChannelsRequest {
            points: client.select(12),
            max_items: None,
        };
        assert!(st.search(&req).is_ok());

        w.rollback(14); // deeper than retained_depth (12) and the margin
        w.fork += 10;
        // Different content on the new fork.
        for i in 0..14 {
            w.gen_block();
            let last = w.blocks.last_mut().unwrap();
            w.txc += 1;
            last.txs.push(Tx {
                hash: bytes(w.txc, 5000 + i, 0x56),
                spends: vec![],
                outs: vec![Out {
                    chan: 3,
                    stage: Stage::Opened { subbed: 0 },
                    amount: 2,
                }],
            });
        }
        tick(&mut st, &w);
        assert_oracle(&st, &w);
        assert_eq!(st.search(&req).unwrap_err(), SearchError::Gone);
        client.sync(&st, Some(4));
        assert_eq!(client.gone, 1);
        assert_eq!(client.normalized(&st), fresh(&st).normalized(&st));
    }

    #[test]
    fn intersect_selection_rules() {
        let w = busy_world(30);
        let mut st = IndexState::new(spec(), cfg());
        assert_eq!(
            st.search(&SearchChannelsRequest {
                points: vec![],
                max_items: None
            }),
            Err(SearchError::NotReady)
        );
        tick(&mut st, &w);
        let req = |points: Vec<Point>| SearchChannelsRequest {
            points,
            max_items: Some(1000),
        };
        let known = |h: u64| w.blocks[h as usize - 1].point;
        let unknown = Point {
            hash: Hash32::new([9; 32]),
            ..known(20)
        };
        let tip = w.tip().height; // 30; floor = 18
        // empty and ORIGIN: from origin
        assert_eq!(st.search(&req(vec![])).unwrap().intersect, None);
        assert_eq!(st.search(&req(vec![origin()])).unwrap().intersect, None);
        // newest known: used at any depth, even below the retained range
        assert_eq!(
            st.search(&req(vec![known(3)])).unwrap().intersect,
            Some(known(3))
        );
        // unknown newest: first known in range
        assert_eq!(
            st.search(&req(vec![unknown, known(25), known(3)]))
                .unwrap()
                .intersect,
            Some(known(25))
        );
        // unknown newest, known but too old: gone
        assert!(tip - 12 > 3);
        assert_eq!(
            st.search(&req(vec![unknown, known(3)])),
            Err(SearchError::Gone)
        );
        // same slot, wrong hash is unknown
        let r = st.search(&req(vec![unknown]));
        assert_eq!(r, Err(SearchError::Gone));
    }

    // ---- 3. paging ----

    fn change_slot(c: &Channel) -> u64 {
        c.lines
            .iter()
            .flat_map(|l| &l.0)
            .map(|i| i.created_at.slot)
            .max()
            .unwrap()
    }

    #[test]
    fn pages_break_on_block_boundaries_and_union_is_whole() {
        let w = busy_world(40);
        let mut small = IndexState::new(
            spec(),
            StateConfig {
                max_page_size: 3,
                ..cfg()
            },
        );
        let mut big = IndexState::new(
            spec(),
            StateConfig {
                max_page_size: 10_000,
                ..cfg()
            },
        );
        tick(&mut small, &w);
        tick(&mut big, &w);
        let whole = big
            .search(&SearchChannelsRequest {
                points: vec![],
                max_items: None,
            })
            .unwrap();
        assert!(!whole.more);

        let mut seen: Vec<Channel> = vec![];
        let mut pages = 0;
        let mut points = vec![];
        let mut last_slot = 0;
        loop {
            let r = small
                .search(&SearchChannelsRequest {
                    points: points.clone(),
                    max_items: Some(1),
                })
                .unwrap();
            pages += 1;
            // Every channel of the page is in (last_slot, point.slot], and
            // the block `point` is wholly included: no channel with that
            // change slot is left for a later page.
            assert!(r.items.iter().all(|c| {
                let s = change_slot(c);
                s > last_slot && s <= r.point.slot
            }));
            last_slot = r.point.slot;
            seen.extend(r.items);
            points = vec![r.point];
            if !r.more {
                break;
            }
        }
        assert!(pages > 3);
        // Ascending by change point, same channels in the same order.
        assert_eq!(seen, whole.items);
        let slots: Vec<u64> = seen.iter().map(change_slot).collect();
        assert!(slots.windows(2).all(|w| w[0] <= w[1]));
        // A page may exceed the limit only by finishing its block.
        let r = small
            .search(&SearchChannelsRequest {
                points: vec![],
                max_items: Some(1),
            })
            .unwrap();
        let same_block = seen
            .iter()
            .filter(|c| change_slot(c) == r.point.slot)
            .count();
        assert_eq!(r.items.len(), same_block);
    }

    #[test]
    fn channel_changing_between_pages_appears_later() {
        let mut w = busy_world(20);
        let mut st = IndexState::new(
            spec(),
            StateConfig {
                max_page_size: 3,
                ..cfg()
            },
        );
        tick(&mut st, &w);
        let mut c = Client::default();
        assert_eq!(c.step(&st, Some(1)), Step::More);
        let first_key = c.view.keys().next().unwrap().clone();
        // Step the first-page channel (spend its live tip).
        let (items, _) = w.items();
        let live = items
            .iter()
            .find(|(p, _)| p.spent_by.is_none() && (p.constants.clone(), p.stake_hash) == first_key)
            .unwrap()
            .clone();
        w.gen_block();
        w.txc += 1;
        let (p, chan) = live;
        w.blocks.last_mut().unwrap().txs = vec![Tx {
            hash: bytes(w.txc, 77, 0x99),
            spends: vec![p.txo_ref],
            outs: vec![Out {
                chan,
                stage: Stage::Opened { subbed: 5 },
                amount: 1,
            }],
        }];
        tick(&mut st, &w);
        assert_oracle(&st, &w);
        let before = c.view[&first_key].clone();
        c.sync(&st, Some(1));
        assert_ne!(c.view[&first_key], before, "the change must arrive later");
        assert_eq!(c.normalized(&st), fresh(&st).normalized(&st));
    }

    // ---- 4. trimming ----

    fn candidate(line: &Line, tip_height: u64, fd: u64) -> Option<&Item> {
        line.0
            .iter()
            .rev()
            .find(|i| tip_height.saturating_sub(i.created_at.height) >= fd)
    }

    #[test]
    fn trimming_preserves_the_gate_candidate() {
        let mut w = World::new(31337);
        w.extend(120);
        let mut st = IndexState::new(
            spec(),
            StateConfig {
                max_page_size: 10_000,
                ..cfg()
            },
        );
        tick(&mut st, &w);
        let tip = st.ledger_tip().unwrap();
        let resp = st
            .search(&SearchChannelsRequest {
                points: vec![],
                max_items: None,
            })
            .unwrap();
        let mut trimmed_something = false;
        for ch in &resp.items {
            let part = &st.parts[&(
                ch.constants_ext.constants.clone(),
                ch.constants_ext.delegation,
            )];
            assert_eq!(part.lines.len(), ch.lines.len());
            for (full, cut) in part.lines.iter().zip(&ch.lines) {
                trimmed_something |= cut.0.len() < full.0.len();
                assert_eq!(cut.0.last(), full.0.last(), "newest item always kept");
                for fd in 0..=st.config().retained_depth {
                    assert_eq!(
                        candidate(cut, tip.height, fd),
                        candidate(full, tip.height, fd),
                        "finality_depth {fd}"
                    );
                }
            }
        }
        assert!(trimmed_something, "scenario should trim something");
    }

    // ---- 5. consistency violation ----

    #[test]
    fn cached_unspent_missing_from_delta_is_an_error_and_leaves_state() {
        let mut w = World::new(8);
        w.extend(30);
        let mut st = IndexState::new(spec(), cfg());
        tick(&mut st, &w);
        let cp = st.checkpoint().unwrap();
        let live_before = st.live.clone();
        assert!(
            live_before.values().any(|s| *s <= cp.slot),
            "need a live item at or before the checkpoint"
        );
        // A delta that forgets every unspent row.
        let bad: Vec<Parsed> = w
            .delta(&cp)
            .into_iter()
            .filter(|p| p.spent_by.is_some())
            .collect();
        let lines_before: Vec<_> = st.parts.values().map(|p| p.lines.clone()).collect();
        let r = st.apply_parsed(cp, bad, BTreeMap::new(), w.tip());
        assert!(r.is_err());
        assert_eq!(st.live, live_before);
        assert_eq!(
            st.parts
                .values()
                .map(|p| p.lines.clone())
                .collect::<Vec<_>>(),
            lines_before
        );
        // And the caller's remedy works.
        tick_full(&mut st, &w);
        assert_oracle(&st, &w);
    }

    fn tick_full(st: &mut IndexState, w: &World) {
        let pts = w.items().1;
        let items = w.all_items();
        let need = st.spends_needed_parsed(None, items.clone());
        st.rebuild_parsed(
            items,
            need.into_iter().map(|h| (h, pts[&h])).collect(),
            w.tip(),
        );
    }

    #[test]
    fn checkpoint_none_before_build_then_follows_recorded_tips() {
        let mut w = World::new(3);
        w.extend(40);
        let mut st = IndexState::new(spec(), cfg());
        assert_eq!(st.checkpoint(), None);
        tick(&mut st, &w);
        // One build: the only recorded tip is its own.
        assert_eq!(st.checkpoint(), Some(w.tip()));
        // Once ticks have seen a tip `reorg_margin` deep, it is that one.
        for _ in 0..10 {
            w.extend(1);
            tick(&mut st, &w);
        }
        let cp = st.checkpoint().unwrap();
        let margin = cfg().reorg_margin;
        assert!(cp.height + margin <= w.tip().height);
        assert!(
            cp.height + margin + 1 > w.tip().height,
            "the newest that deep"
        );
        assert!(w.is_canonical(&cp));
    }

    // ---- 6. storage pruning ----

    /// Everything the state holds, stored and derived (not `unfound`,
    /// which a rebuild clears).
    fn dump(st: &IndexState) -> String {
        let mut s = format!("tip {:?}\n", st.ledger_tip);
        for (key, part) in &st.parts {
            s += &format!("part {:?} change {:?}\n", key.0.tag(), part.change);
            for p in part.items.values() {
                s += &format!("  item {p:?}\n");
            }
            for l in &part.lines {
                s += &format!("  line {l:?}\n");
            }
        }
        s += &format!("live {:?}\n", st.live);
        s += &format!("spends {:?}\n", st.spends);
        s += &format!("spends_by_slot {:?}\n", st.spends_by_slot);
        s += &format!("by_change {:?}\n", st.by_change);
        s += &format!("known {:?}\n", st.known);
        s
    }

    /// A fresh rebuild from a Floe pruned at `cutoff`.
    fn fresh_pruned(w: &World, cutoff: &Point) -> IndexState {
        let mut st = IndexState::new(spec(), cfg());
        tick_at(&mut st, w, cutoff);
        st
    }

    fn add(a: &mut PruneStats, b: PruneStats) {
        a.items += b.items;
        a.zeroed += b.zeroed;
        a.spends += b.spends;
        a.partitions += b.partitions;
    }

    /// Floe prunes every few rounds at depth `K`; the index prunes at
    /// Floe's cutoff less often, so between the two its deltas see rows
    /// Floe has already zeroed. Whenever the index has pruned at Floe's
    /// current cutoff, it holds exactly what a fresh rebuild would: right
    /// after the prune, and after every later delta or rebuild. A second
    /// prune at the same cutoff is a no-op.
    #[test]
    fn prune_matches_a_fresh_rebuild_from_a_pruned_floe() {
        const K: u64 = 15;
        let mut total = PruneStats::default();
        for seed in 1..=20u64 {
            let mut w = World::new(seed * 6151);
            let mut st = IndexState::new(spec(), cfg());
            let mut floe_cut = origin();
            let mut pruned_at = origin();
            for round in 0..80 {
                match w.rng.below(10) {
                    0 => {
                        // Never as deep as the cutoff (Floe's `k`).
                        let d = 1 + w.rng.below(6) as usize;
                        w.rollback(d.min(w.blocks.len()));
                        w.extend_rand(3, d as u64);
                    }
                    _ => w.extend_rand(3, 1),
                }
                if round % 5 == 4 {
                    floe_cut = w.cutoff(K);
                }
                tick_at(&mut st, &w, &floe_cut);
                if pruned_at == floe_cut {
                    assert_eq!(
                        dump(&st),
                        dump(&fresh_pruned(&w, &floe_cut)),
                        "seed {seed} round {round}: after a tick"
                    );
                }
                if round % 7 == 6 {
                    add(&mut total, st.prune(floe_cut));
                    pruned_at = floe_cut;
                    let after = dump(&st);
                    assert_eq!(
                        after,
                        dump(&fresh_pruned(&w, &floe_cut)),
                        "seed {seed} round {round}: after a prune"
                    );
                    assert_eq!(st.prune(floe_cut), PruneStats::default());
                    assert_eq!(dump(&st), after, "prune is idempotent");
                }
            }
        }
        eprintln!("pruned: {total:?}");
        assert!(total.items > 0, "no item dropped");
        assert!(total.zeroed > 0, "no creation point zeroed");
        assert!(total.spends > 0, "no spend dropped");
    }

    #[test]
    fn prune_at_or_below_the_oldest_block_drops_nothing() {
        let mut w = World::new(77);
        w.extend(60);
        let mut st = IndexState::new(spec(), cfg());
        assert_eq!(st.prune(origin()), PruneStats::default(), "before a build");
        tick(&mut st, &w);
        let before = dump(&st);
        for cutoff in [origin(), w.blocks[0].point] {
            assert_eq!(st.prune(cutoff), PruneStats::default());
            assert_eq!(dump(&st), before);
        }
    }

    fn txo(tx: u8) -> OutputReference {
        OutputReference {
            tx_hash: Hash32::new(bytes(tx as u64, 0, 0x33)),
            index: 0,
        }
    }

    fn pt(height: u64) -> Point {
        Point {
            slot: height * 10,
            hash: Hash32::new(bytes(height, 0, 0xb1)),
            height,
        }
    }

    fn opened(tx: u8, chan: u8, at: Point, spent_by: Option<u8>, subbed: u64) -> Parsed {
        Parsed {
            txo_ref: txo(tx),
            created_at: at,
            spent_by: spent_by.map(|s| txo(s).tx_hash.to_bytes()),
            constants: constants(chan),
            stake_hash: stake(chan),
            stage: Stage::Opened { subbed },
            amount: 100,
        }
    }

    fn lines_of(st: &IndexState, chan: u8) -> Vec<Line> {
        st.parts[&(constants(chan), stake(chan))].lines.clone()
    }

    /// Drop rules: spent before the cutoff (by `spends`, or by the block
    /// of the next item) goes, along with its spend entry and a partition
    /// left empty; spent at the cutoff stays; a spend whose block is
    /// unknown stays.
    #[test]
    fn prune_drops_spent_before_the_cutoff_and_keeps_unknown_spends() {
        let mut st = IndexState::new(spec(), cfg());
        let spends = BTreeMap::from([
            (txo(11).tx_hash.to_bytes(), pt(3)), // consumes chan 1
            (txo(31).tx_hash.to_bytes(), pt(5)), // consumes chan 3
        ]);
        let items = vec![
            // chan 1: opened at 1, consumed at 3 -> partition gone.
            opened(10, 1, pt(1), Some(11), 0),
            // chan 2: opened at 1, stepped at 4 (tx 21), still live.
            opened(20, 2, pt(1), Some(21), 0),
            opened(21, 2, pt(4), None, 1),
            // chan 3: opened at 2, consumed at 5 == the cutoff -> kept.
            opened(30, 3, pt(2), Some(31), 0),
            // chan 4: spent by a tx Floe could not find -> kept.
            opened(40, 4, pt(1), Some(41), 0),
        ];
        st.rebuild_parsed(items, spends, pt(30));
        let stats = st.prune(pt(5));
        assert_eq!(
            stats,
            PruneStats {
                items: 2,      // chan 1's, chan 2's first
                zeroed: 3,     // the rest: all created before the cutoff
                spends: 1,     // tx 11
                partitions: 1, // chan 1
            }
        );
        assert!(!st.parts.contains_key(&(constants(1), stake(1))));
        assert_eq!(st.spend_count(), 1);
        assert_eq!(lines_of(&st, 2)[0].0.len(), 1);
        assert_eq!(lines_of(&st, 2)[0].0[0].txo_ref, txo(21));
        // chan 3's end-marker still sits at its spend block.
        let l3 = lines_of(&st, 3);
        assert_eq!(l3[0].0.last().unwrap().created_at, pt(5));
        assert_eq!(l3[0].0.last().unwrap().stage, Stagish::Terminated);
        // chan 4's marker falls back to the tip, as before.
        let l4 = lines_of(&st, 4);
        assert_eq!(l4[0].0.len(), 2);
        assert_eq!(l4[0].0[1].created_at, pt(30));
    }

    /// An unspent item whose block Floe pruned arrives with the zero
    /// point. It survives prunes, deltas that return it again and one
    /// that spends it, and stays the gate's candidate after trimming.
    #[test]
    fn zero_point_item_through_prune_deltas_and_trim() {
        let mut st = IndexState::new(spec(), cfg());
        let a = || opened(10, 0, origin(), None, 0); // Floe-pruned block
        let b = |at| opened(20, 1, at, None, 0);
        let c = || opened(30, 2, pt(90), None, 0);
        let none = BTreeMap::new;

        // B was stored with its real point; then Floe pruned it too.
        st.rebuild_parsed(vec![a(), b(pt(50)), c()], none(), pt(100));
        let cp = st.checkpoint().unwrap();
        assert_eq!(cp, pt(100), "the only recorded tip");
        st.apply_parsed(cp, vec![a(), b(origin()), c()], none(), pt(100))
            .unwrap();
        assert_eq!(lines_of(&st, 1)[0].0[0].created_at, origin());
        assert_eq!(st.by_change[&0].1.len(), 2, "A and B both at origin");

        // Prune: nothing to drop, nothing left to zero but C.
        let stats = st.prune(pt(95));
        assert_eq!(stats.items, 0);
        assert_eq!(stats.zeroed, 1);
        assert_eq!(st.item_count(), 3);
        let c = || opened(30, 2, origin(), None, 0);

        // The same rows again: nothing changes.
        let before = dump(&st);
        let cp = st.checkpoint().unwrap_or_else(origin);
        st.apply_parsed(cp, vec![a(), b(origin()), c()], none(), pt(100))
            .unwrap();
        assert_eq!(dump(&st), before);

        // A is stepped at 101 (tx 11 creates A').
        let a_spent = || opened(10, 0, origin(), Some(11), 0);
        let a2 = |spent_by| opened(11, 0, pt(101), spent_by, 1);
        let cp = st.checkpoint().unwrap_or_else(origin);
        st.apply_parsed(
            cp,
            vec![a_spent(), a2(None), b(origin()), c()],
            none(),
            pt(102),
        )
        .unwrap();
        let line = &lines_of(&st, 0)[0];
        assert_eq!(line.0.len(), 2);
        assert_eq!(line.0[0].created_at, origin());
        // Trimmed at the serve floor (102 - 12), A is kept, and with A'
        // too young it is the candidate.
        let floor = 102 - cfg().retained_depth;
        let cut = trim_line(line, floor);
        assert_eq!(cut, *line);
        assert_eq!(candidate(&cut, 102, 10).unwrap().txo_ref, txo(10));
        assert_eq!(candidate(&cut, 102, 1).unwrap().txo_ref, txo(11));

        // A' is consumed at 103 (tx 12, no outputs): an end-marker.
        let spends = BTreeMap::from([(txo(12).tx_hash.to_bytes(), pt(103))]);
        let cp = st.checkpoint().unwrap_or_else(origin);
        st.apply_parsed(
            cp,
            vec![a_spent(), a2(Some(12)), b(origin()), c()],
            spends,
            pt(104),
        )
        .unwrap();
        let line = &lines_of(&st, 0)[0];
        assert_eq!(line.0.len(), 3);
        assert_eq!(line.0[2].stage, Stagish::Terminated);
        assert_eq!(line.0[2].created_at, pt(103));

        // Prune at 101: A was spent there (A' is in that block), so kept.
        assert_eq!(st.prune(pt(101)).items, 0);
        // Prune at 103: A goes (spent at 101), A' stays (spent at 103)
        // with its point zeroed; the marker stays at 103.
        let stats = st.prune(pt(103));
        assert_eq!((stats.items, stats.zeroed, stats.spends), (1, 1, 0));
        let line = &lines_of(&st, 0)[0];
        assert_eq!(line.0.len(), 2);
        assert_eq!(line.0[0].txo_ref, txo(11));
        assert_eq!(line.0[0].created_at, origin());
        assert_eq!(line.0[1].created_at, pt(103));

        // A small-page client still terminates and sees every channel.
        let mut client = Client::default();
        client.sync(&st, Some(1));
        assert_eq!(client.view.len(), 3);
    }
}

#[cfg(test)]
mod debug_fmt {
    use super::*;
    pub fn view(v: &BTreeMap<Key, Channel>) -> String {
        let mut s = String::new();
        for (k, c) in v {
            s += &format!("chan {:?}\n", k.0.tag());
            for l in &c.lines {
                s += "  line:";
                for i in &l.0 {
                    s += &format!(
                        " [s{} h{} t{}.{} {:?}]",
                        i.created_at.slot,
                        i.created_at.height,
                        i.txo_ref.tx_hash.to_bytes()[0],
                        i.txo_ref.index,
                        i.stage
                    );
                }
                s += "\n";
            }
        }
        s
    }
}
