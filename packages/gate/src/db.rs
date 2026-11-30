use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use minicbor::{Decode, Encode};
use redb::{Database, Durability, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use subbit_telemetry::Line;

use crate::{Channel, Keytag, buffer::Buffer, channel};

const TABLE: TableDefinition<'static, Keytag, Channel> = TableDefinition::new("values");

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(thiserror::Error, Debug)]
pub enum BackendError {
    #[error(transparent)]
    Database(#[from] redb::DatabaseError),
    #[error(transparent)]
    Transaction(#[from] redb::TransactionError),
    #[error(transparent)]
    Table(#[from] redb::TableError),
    #[error(transparent)]
    Storage(#[from] redb::StorageError),
    #[error(transparent)]
    Commit(#[from] redb::CommitError),
    #[error(transparent)]
    SetDurability(#[from] redb::SetDurabilityError),
}

#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error(transparent)]
    Backend(#[from] BackendError),
    #[error("key not found; use `upsert` for a new value")]
    NotFound,
    #[error("channel update failed")]
    Channel(channel::Error),
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Encode, Decode)]
pub struct Config {
    #[n(0)]
    pub db_path: String,
    #[n(1)]
    pub exposure: ExposureConfig,
    #[n(2)]
    pub buffer: BufferConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            db_path: "/tmp/subbit.redb".to_string(),
            exposure: Default::default(),
            buffer: Default::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Encode, Decode)]
pub struct BufferConfig {
    /// Cumulative pending amount across every buffered channel that
    /// forces a flush (same units as `ExposureConfig`'s thresholds).
    #[n(0)]
    pub max_pending: u64,
    /// Max time a write may sit buffered, unflushed.
    #[n(1)]
    pub max_buffer_interval: Duration,
}

/// Amounts are lovelace-scale (the asset's smallest unit), sized so the interval, not the
/// amount, is what usually triggers a flush.
impl Default for BufferConfig {
    fn default() -> Self {
        Self {
            max_pending: 10_000_000, // 10 ADA
            max_buffer_interval: Duration::from_secs(1),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Encode, Decode)]
pub struct ExposureConfig {
    /// Cumulative exposure above which the next `update_exposed` call
    /// forces a checkpoint.
    #[n(0)]
    pub max_cumulative_exposure: u64,
    /// Single-write exposure at or under this is never accumulated.
    #[n(1)]
    pub single_write_threshold: u64,
    /// Max staleness before a checkpoint is forced. Not self-enforcing,
    /// see `checkpoint()`.
    #[n(2)]
    pub max_checkpoint_interval: Duration,
}

/// Lovelace-scale like [`BufferConfig`]'s: the interval, not the amount, is what usually
/// triggers a checkpoint.
impl Default for ExposureConfig {
    fn default() -> Self {
        Self {
            max_cumulative_exposure: 10_000_000, // 10 ADA
            single_write_threshold: 1_000_000,   // 1 ADA
            max_checkpoint_interval: Duration::from_secs(1),
        }
    }
}

// ---------------------------------------------------------------------------
// Db
// ---------------------------------------------------------------------------

/// Exposure accumulated since the last checkpoint. Atomics, not a
/// mutex: this is touched on every exposed write. The reset after a
/// checkpoint races with concurrent adds exactly as the old mutex did
/// (it was released during the flush); the bound is a heuristic.
struct Exposure {
    at_risk: AtomicU64,
    start: Instant,
    last_checkpoint_millis: AtomicU64,
}

impl Exposure {
    fn new() -> Self {
        Self {
            at_risk: AtomicU64::new(0),
            start: Instant::now(),
            last_checkpoint_millis: AtomicU64::new(0),
        }
    }

    fn since_checkpoint(&self) -> Duration {
        let now = self.start.elapsed().as_millis() as u64;
        let last = self.last_checkpoint_millis.load(Ordering::Relaxed);
        Duration::from_millis(now.saturating_sub(last))
    }

    fn reset(&self) {
        self.at_risk.store(0, Ordering::Relaxed);
        self.last_checkpoint_millis
            .store(self.start.elapsed().as_millis() as u64, Ordering::Relaxed);
    }
}

/// Flush outcomes, for `/metrics`. Off the request path.
#[derive(Default)]
pub struct Stats {
    pub flushes_none_ok: Line,
    pub flushes_none_err: Line,
    pub flushes_immediate_ok: Line,
    pub flushes_immediate_err: Line,
}

/// One full scan of every channel, committed or buffered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChannelCounts {
    pub active_backed: u64,
    pub active_unbacked: u64,
    pub inactive_backed: u64,
    pub inactive_unbacked: u64,
    pub settleable: u64,
    pub committed: u64,
    pub spent: u64,
}

impl ChannelCounts {
    fn add(&mut self, channel: &Channel) {
        let backed = channel.backing().is_some();
        let slot = match (channel.aux().is_active(), backed) {
            (true, true) => &mut self.active_backed,
            (true, false) => &mut self.active_unbacked,
            (false, true) => &mut self.inactive_backed,
            (false, false) => &mut self.inactive_unbacked,
        };
        *slot += 1;
        if channel.safe_to_settle().is_some_and(|s| !s.is_empty()) {
            self.settleable += 1;
        }
        self.committed = self
            .committed
            .saturating_add(channel.committed().unwrap_or(0));
        self.spent = self.spent.saturating_add(channel.spent());
    }
}

/// All writes commit at `Durability::None`. Durability is instead
/// enforced by periodic `Immediate` checkpoints, triggered by:
///   1. `update_exposed` pushing cumulative exposure over
///      `max_cumulative_exposure`, or
///   2. an external caller invoking `checkpoint()` on a timer.
///
/// (2) is load-bearing, not optional: a buffered write only forces a
/// flush on its own via `BufferConfig`'s own thresholds, which bound
/// staleness, not durability. Without a periodic external call to
/// `checkpoint()`, a workload that never crosses `max_cumulative_exposure`
/// can stay non-durable indefinitely.
///
/// Every write funnels through `buffer` instead of `redb` directly:
/// `upsert`/`upsert_batch`/`update`/`update_exposed` all read their
/// baseline from the pending buffer (falling back to the last
/// committed `redb` value), merge in memory, and store the result back
/// into the buffer. `redb`'s write table is only ever touched by a
/// flush, draining the buffer in one transaction. This is what lets a
/// channel with many requests in one flush window cost exactly one
/// `redb` write for that window, not one per request.
#[derive(Clone)]
pub struct Db {
    inner: Arc<Database>,
    config: ExposureConfig,
    exposure: Arc<Exposure>,
    buffer: Arc<Buffer>,
    buffer_config: BufferConfig,
    stats: Arc<Stats>,
}

impl Db {
    pub fn open(config: Config) -> Result<Self, Error> {
        Ok(Self::open_inner(
            config.db_path,
            config.exposure,
            config.buffer,
        )?)
    }

    fn open_inner(
        path: impl AsRef<Path>,
        config: ExposureConfig,
        buffer_config: BufferConfig,
    ) -> Result<Self, BackendError> {
        let db = Database::create(path)?;
        {
            let write_txn = db.begin_write()?;
            {
                let _table = write_txn.open_table(TABLE)?;
            } // table handle dropped before commit
            write_txn.commit()?;
        }
        Ok(Self {
            inner: Arc::new(db),
            config,
            exposure: Arc::new(Exposure::new()),
            buffer: Arc::new(Buffer::new()),
            buffer_config,
            stats: Arc::new(Stats::default()),
        })
    }

    // Gauges and counters, read on a metrics scrape.

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    pub fn exposure_at_risk(&self) -> u64 {
        self.exposure.at_risk.load(Ordering::Relaxed)
    }

    pub fn buffer_pending(&self) -> u64 {
        self.buffer.pending()
    }

    pub fn buffer_entries(&self) -> usize {
        self.buffer.live_len()
    }

    pub fn buffer_draining(&self) -> bool {
        self.buffer.is_draining()
    }

    /// Every channel, committed or buffered, folded into counts. One
    /// read transaction over the whole table: O(channels). For metrics
    /// only, never on a request.
    pub fn scan_channels(&self) -> Result<ChannelCounts, Error> {
        let mut channels: BTreeMap<Keytag, Channel> = BTreeMap::new();
        {
            let tx = self.inner.begin_read().map_err(BackendError::from)?;
            let table = tx.open_table(TABLE).map_err(BackendError::from)?;
            for row in table.iter().map_err(BackendError::from)? {
                let (k, v) = row.map_err(BackendError::from)?;
                channels.insert(k.value(), v.value());
            }
        }
        for (k, v) in self.buffer.entries() {
            channels.insert(k, v);
        }
        let mut counts = ChannelCounts::default();
        for channel in channels.values() {
            counts.add(channel);
        }
        Ok(counts)
    }

    /// Only call site that touches exposure. Every other write path is
    /// exposure-blind by construction.
    fn note_exposed_write(&self, amount: u64) -> Result<(), BackendError> {
        let at_risk = if amount > self.config.single_write_threshold {
            self.exposure.at_risk.fetch_add(amount, Ordering::Relaxed) + amount
        } else {
            self.exposure.at_risk.load(Ordering::Relaxed)
        };
        let stale = self.exposure.since_checkpoint() > self.config.max_checkpoint_interval;
        if at_risk > self.config.max_cumulative_exposure || stale {
            self.force_checkpoint()?;
        }
        Ok(())
    }

    /// Drain the buffer's current generation into one `redb` write
    /// transaction at `durability`. Runs even when the buffer is empty:
    /// an `Immediate` flush with nothing to drain is still how an
    /// earlier `None` commit becomes durable.
    ///
    /// On any `?` the `Drained` drops uncommitted and `Buffer` retries
    /// its entries on the next flush (see `buffer.rs`).
    fn flush_with(&self, durability: Durability) -> Result<(), BackendError> {
        let result = self.flush_inner(durability);
        let immediate = matches!(durability, Durability::Immediate);
        match (&result, immediate) {
            (Ok(()), false) => self.stats.flushes_none_ok.inc(),
            (Err(_), false) => self.stats.flushes_none_err.inc(),
            (Ok(()), true) => self.stats.flushes_immediate_ok.inc(),
            (Err(_), true) => self.stats.flushes_immediate_err.inc(),
        }
        if let Err(e) = &result {
            tracing::error!(error = %e, ?durability, "buffer flush failed; entries kept for retry");
        }
        result
    }

    fn flush_inner(&self, durability: Durability) -> Result<(), BackendError> {
        let drained = self.buffer.take();
        let mut write_txn = self.inner.begin_write()?;
        write_txn.set_durability(durability)?;
        {
            let mut table = write_txn.open_table(TABLE)?;
            for entry in drained.iter() {
                table.insert(entry.key(), entry.value())?;
            }
        }
        write_txn.commit()?;
        drained.commit();
        Ok(())
    }

    /// Flush if this request's write pushed the buffer past its
    /// size or time trigger. Always `Durability::None`: durability is
    /// `note_exposed_write`/`checkpoint`'s job, not this one's.
    fn maybe_flush(&self) -> Result<(), BackendError> {
        if self.buffer.should_flush(
            self.buffer_config.max_pending,
            self.buffer_config.max_buffer_interval,
        ) {
            self.flush_with(Durability::None)?;
        }
        Ok(())
    }

    /// Flush the buffer at `Immediate` durability. Counters reset only
    /// on success, so a failed checkpoint leaves state such that the
    /// next write will retry it.
    fn force_checkpoint(&self) -> Result<(), BackendError> {
        self.flush_with(Durability::Immediate)?;
        self.exposure.reset();
        Ok(())
    }

    /// Call on a periodic timer (interval <= `max_checkpoint_interval`).
    /// This is the only staleness backstop for writes that never push
    /// `update_exposed`'s cumulative exposure over its own threshold.
    pub fn checkpoint(&self) -> Result<(), Error> {
        Ok(self.force_checkpoint()?)
    }

    /// Every key with committed or buffered state.
    pub fn keys(&self) -> Result<Vec<Keytag>, Error> {
        let mut keys: BTreeSet<Keytag> = self.keys_inner()?.into_iter().collect();
        keys.extend(self.buffer.keys());
        Ok(keys.into_iter().collect())
    }

    fn keys_inner(&self) -> Result<Vec<Keytag>, BackendError> {
        let tx = self.inner.begin_read()?;
        let table = tx.open_table(TABLE)?;
        table
            .iter()?
            .map(|r| {
                let (k, _v) = r?;
                Ok(k.value())
            })
            .collect()
    }

    /// The last committed `redb` value for `key`, or `default` if it
    /// was never created. Only ever called from inside a
    /// `Buffer::merge` closure, i.e. with that key's buffer slot
    /// locked -- see `Buffer::merge`'s own doc comment for why that
    /// matters.
    fn committed_or(&self, key: &Keytag, default: Option<Channel>) -> Result<Channel, Error> {
        match self.get_inner(key).map_err(Error::from)? {
            Some(channel) => Ok(channel),
            None => default.ok_or(Error::NotFound),
        }
    }

    pub fn upsert<F>(&self, default: Channel, key: &Keytag, f: F) -> Result<Channel, Error>
    where
        F: FnOnce(Channel) -> Result<Channel, channel::Error>,
    {
        let (result, _) = self.buffer.merge(key, |existing| {
            let existing = match existing {
                Some(channel) => channel,
                None => self.committed_or(key, Some(default))?,
            };
            Ok::<_, Error>((f(existing).map_err(Error::Channel)?, 0))
        })?;
        self.maybe_flush().map_err(Error::from)?;
        Ok(result)
    }

    pub fn upsert_batch<I, F>(&self, default: Channel, items: I) -> Result<Vec<Channel>, Error>
    where
        I: IntoIterator<Item = (Keytag, F)>,
        F: FnOnce(Channel) -> Result<Channel, channel::Error>,
        Channel: Clone,
    {
        let mut results = Vec::new();
        for (key, f) in items {
            let (result, _) = self.buffer.merge(&key, |existing| {
                let existing = match existing {
                    Some(channel) => channel,
                    None => self.committed_or(&key, Some(default.clone()))?,
                };
                Ok::<_, Error>((f(existing).map_err(Error::Channel)?, 0))
            })?;
            results.push(result);
        }
        self.maybe_flush().map_err(Error::from)?;
        Ok(results)
    }

    pub fn get(&self, key: &Keytag) -> Result<Option<Channel>, Error> {
        if let Some(channel) = self.buffer.get(key) {
            return Ok(Some(channel));
        }
        Ok(self.get_inner(key)?)
    }

    fn get_inner(&self, key: &Keytag) -> Result<Option<Channel>, BackendError> {
        let read_txn = self.inner.begin_read()?;
        let table = read_txn.open_table(TABLE)?;
        Ok(table.get(key)?.map(|guard| guard.value()))
    }

    /// Requires `key` to exist, use `upsert` to create.
    pub fn update<F>(&self, key: &Keytag, f: F) -> Result<Channel, Error>
    where
        F: FnOnce(Channel) -> Result<Channel, channel::Error>,
    {
        let (result, _) = self.buffer.merge(key, |existing| {
            let existing = match existing {
                Some(channel) => channel,
                None => self.committed_or(key, None)?,
            };
            Ok::<_, Error>((f(existing).map_err(Error::Channel)?, 0))
        })?;
        self.maybe_flush().map_err(Error::from)?;
        Ok(result)
    }

    /// The one write path with exposure. `f` returns the new state and
    /// the amount at risk for this specific change (e.g. an applied
    /// `Iou`), `Db` doesn't infer it from the value itself. Returns
    /// both. Requires `key` to exist.
    pub fn update_exposed<F>(&self, key: &Keytag, f: F) -> Result<(Channel, u64), Error>
    where
        F: FnOnce(Channel) -> Result<(Channel, u64), channel::Error>,
    {
        let (result, amount) = self.buffer.merge(key, |existing| {
            let existing = match existing {
                Some(channel) => channel,
                None => self.committed_or(key, None)?,
            };
            f(existing).map_err(Error::Channel)
        })?;
        self.note_exposed_write(amount).map_err(Error::from)?;
        self.maybe_flush().map_err(Error::from)?;
        Ok((result, amount))
    }
}

#[cfg(test)]
mod tests {
    use subbit_core::{Iou, Signature};
    use tempfile::NamedTempFile;

    use super::*;
    use crate::{Aux, Backing, Bucket, channel_ops::apply_spend};

    fn never_flushes() -> BufferConfig {
        BufferConfig {
            max_pending: u64::MAX,
            max_buffer_interval: Duration::from_secs(3600),
        }
    }

    fn never_checkpoints() -> ExposureConfig {
        ExposureConfig {
            max_cumulative_exposure: u64::MAX,
            single_write_threshold: u64::MAX,
            max_checkpoint_interval: Duration::from_secs(3600),
        }
    }

    fn open(exposure: ExposureConfig, buffer: BufferConfig) -> (NamedTempFile, Db) {
        let file = NamedTempFile::new().unwrap();
        let config = Config {
            db_path: file.path().to_str().unwrap().to_string(),
            exposure,
            buffer,
        };
        (file, Db::open(config).unwrap())
    }

    fn key(i: u8) -> Keytag {
        Keytag::from(vec![i; 35])
    }

    fn channel_with_iou(spent: u64, committed: u64) -> Channel {
        Channel::new(
            Some(Backing::new(1_000_000, 0)),
            Some(Iou::new(committed, Signature::from([0u8; 64]))),
            spent,
            Bucket::default(),
            Aux::default(),
            None,
        )
    }

    #[test]
    fn upsert_is_visible_through_get_before_any_flush() {
        let (_file, db) = open(never_checkpoints(), never_flushes());
        let channel = channel_with_iou(0, 100);
        db.upsert(channel.clone(), &key(1), Ok).unwrap();
        assert_eq!(db.get(&key(1)).unwrap(), Some(channel));
    }

    #[test]
    fn update_exposed_merges_against_the_buffered_baseline_not_a_stale_read() {
        let (_file, db) = open(never_checkpoints(), never_flushes());
        db.upsert(channel_with_iou(0, 1_000), &key(1), Ok).unwrap();

        // Two spends in a row, neither flushed: the second must see the
        // first's buffered result as its baseline, not the committed
        // pre-spend state, or it would double-charge (or under-charge).
        db.update_exposed(&key(1), apply_spend(30)).unwrap();
        let (after, exposed) = db.update_exposed(&key(1), apply_spend(20)).unwrap();
        assert_eq!(after.spent(), 50);
        assert_eq!(exposed, 20);
        assert_eq!(db.get(&key(1)).unwrap().unwrap().spent(), 50);
    }

    #[test]
    fn checkpoint_flushes_buffered_writes_into_redb() {
        let (file, db) = open(never_checkpoints(), never_flushes());
        db.upsert(channel_with_iou(0, 1_000), &key(1), Ok).unwrap();
        db.update_exposed(&key(1), apply_spend(40)).unwrap();

        db.checkpoint().unwrap();
        drop(db); // release the file lock so it can be reopened below

        // A fresh `Db` over the same file sees nothing buffered, so this
        // only passes if `checkpoint` actually drained the buffer into
        // the committed table rather than just resetting counters.
        let config = Config {
            db_path: file.path().to_str().unwrap().to_string(),
            exposure: never_checkpoints(),
            buffer: never_flushes(),
        };
        let reopened = Db::open(config).unwrap();
        assert_eq!(reopened.get(&key(1)).unwrap().unwrap().spent(), 40);
    }

    #[test]
    fn size_triggered_flush_persists_without_an_explicit_checkpoint() {
        let tiny_buffer = BufferConfig {
            max_pending: 10,
            max_buffer_interval: Duration::from_secs(3600),
        };
        let (_file, db) = open(never_checkpoints(), tiny_buffer);
        db.upsert(channel_with_iou(0, 1_000), &key(1), Ok).unwrap();
        // This spend's exposure (20) pushes cumulative pending (also 20,
        // since `update_exposed` feeds the same amount to both) over
        // `max_pending` (10), triggering a `maybe_flush` with nothing
        // left buffered afterward.
        db.update_exposed(&key(1), apply_spend(20)).unwrap();
        assert_eq!(db.buffer.keys(), Vec::<Keytag>::new());
    }

    #[test]
    fn scan_counts_committed_and_buffered_channels_once_each() {
        let (_file, db) = open(never_checkpoints(), never_flushes());
        db.upsert(channel_with_iou(0, 100), &key(1), Ok).unwrap();
        db.upsert(channel_with_iou(0, 200), &key(2), Ok).unwrap();
        db.checkpoint().unwrap();
        // Buffered update over a committed row: counted once, latest state.
        db.update_exposed(&key(1), apply_spend(40)).unwrap();
        // Buffered only.
        let mut inactive = channel_with_iou(0, 300);
        inactive = Channel::new(
            None,
            inactive.iou().cloned(),
            0,
            Bucket::default(),
            {
                let mut aux = Aux::default();
                aux.deactive();
                aux
            },
            Some(vec![]),
        );
        db.upsert(inactive, &key(3), Ok).unwrap();

        let counts = db.scan_channels().unwrap();
        assert_eq!(
            counts,
            ChannelCounts {
                active_backed: 2,
                active_unbacked: 0,
                inactive_backed: 0,
                inactive_unbacked: 1,
                settleable: 0,
                committed: 600,
                spent: 40,
            }
        );
    }

    #[test]
    fn flush_stats_count_each_durability() {
        let (_file, db) = open(never_checkpoints(), never_flushes());
        db.upsert(channel_with_iou(0, 100), &key(1), Ok).unwrap();
        db.checkpoint().unwrap();
        assert_eq!(db.stats().flushes_immediate_ok.get(), 1);
        assert_eq!(db.stats().flushes_none_ok.get(), 0);
        assert_eq!(db.exposure_at_risk(), 0);
    }

    #[test]
    fn update_requires_key_to_already_exist() {
        let (_file, db) = open(never_checkpoints(), never_flushes());
        let err = db.update(&key(1), Ok).unwrap_err();
        assert!(matches!(err, Error::NotFound));
    }

    /// Reproduces the race `l2_throughput`'s bench first caught: many
    /// threads spending against their own channels while flushes keep
    /// firing concurrently (small `max_pending` so a flush interleaves
    /// with nearly every spend) must never drop a spend or return
    /// `NotFound` for a key a flush is mid-drain on.
    #[test]
    fn concurrent_spends_across_many_channels_survive_concurrent_flushes() {
        let tiny_buffer = BufferConfig {
            max_pending: 3,
            max_buffer_interval: Duration::from_millis(1),
        };
        let (_file, db) = open(never_checkpoints(), tiny_buffer);

        const CHANNELS: u8 = 50;
        const SPENDS_PER_CHANNEL: u64 = 200;
        for i in 0..CHANNELS {
            db.upsert(channel_with_iou(0, u64::MAX / 2), &key(i), Ok)
                .unwrap();
        }

        std::thread::scope(|scope| {
            for i in 0..CHANNELS {
                let db = &db;
                scope.spawn(move || {
                    let mut history: Vec<(u64, u64, u64)> = Vec::new();
                    for n in 1..=SPENDS_PER_CHANNEL {
                        let (ch, _) = db
                            .update_exposed(&key(i), |mut ch| {
                                let baseline = ch.spent();
                                ch.apply_spend(1)?;
                                history.push((n, baseline, ch.spent()));
                                Ok((ch, 1))
                            })
                            .unwrap();
                        if ch.spent() != n {
                            eprintln!(
                                "channel {i} call #{n} returned spent={}, expected {n}; last 10 history entries: {:?}",
                                ch.spent(),
                                &history[history.len().saturating_sub(10)..]
                            );
                        }
                        assert_eq!(
                            ch.spent(),
                            n,
                            "channel {i} call #{n} returned spent={}, expected {n}",
                            ch.spent()
                        );
                    }
                });
            }
        });

        for i in 0..CHANNELS {
            assert_eq!(
                db.get(&key(i)).unwrap().unwrap().spent(),
                SPENDS_PER_CHANNEL,
                "channel {i} lost a spend to a racing flush"
            );
        }
    }
}
