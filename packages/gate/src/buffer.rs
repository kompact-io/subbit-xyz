//! Write-behind buffer in front of `Db`'s `redb` table: latest state per
//! key, drained one generation per transaction. Reads go `map`, `draining`,
//! `redb`. See docs/design/gate.md (write buffer).

use std::{
    ops::Deref,
    sync::{
        Arc, Mutex, MutexGuard, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use dashmap::{DashMap, mapref::entry::Entry};

use crate::{Channel, Keytag};

type Generation = Arc<DashMap<Keytag, Channel>>;

pub struct Buffer {
    map: RwLock<Generation>,
    /// Detached by `take`, served until `Drained::commit`.
    draining: RwLock<Option<Generation>>,
    /// Held by the live `Drained`: one generation in flight at a time.
    flush: Mutex<()>,
    pending: AtomicU64,
    start: Instant,
    last_flush_millis: AtomicU64,
}

/// Dropped without `commit` = write failed: entries stay in `draining`,
/// `pending` is restored, and the next `take` retries them.
pub struct Drained<'a> {
    buffer: &'a Buffer,
    generation: Generation,
    pending: u64,
    committed: bool,
    _flush: MutexGuard<'a, ()>,
}

impl Deref for Drained<'_> {
    type Target = DashMap<Keytag, Channel>;

    fn deref(&self) -> &Self::Target {
        &self.generation
    }
}

impl Drained<'_> {
    /// The generation is in `redb`; stop serving it from `draining`.
    pub fn commit(mut self) {
        *self.buffer.draining.write().unwrap() = None;
        self.committed = true;
    }
}

impl Drop for Drained<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.buffer
                .pending
                .fetch_add(self.pending, Ordering::Relaxed);
        }
    }
}

impl Buffer {
    pub fn new() -> Self {
        Self {
            map: RwLock::new(Arc::new(DashMap::new())),
            draining: RwLock::new(None),
            flush: Mutex::new(()),
            pending: AtomicU64::new(0),
            start: Instant::now(),
            last_flush_millis: AtomicU64::new(0),
        }
    }

    pub fn get(&self, key: &Keytag) -> Option<Channel> {
        if let Some(channel) = self.map.read().unwrap().get(key).map(|g| g.value().clone()) {
            return Some(channel);
        }
        self.draining
            .read()
            .unwrap()
            .as_ref()
            .and_then(|draining| draining.get(key).map(|g| g.value().clone()))
    }

    pub fn keys(&self) -> Vec<Keytag> {
        let mut keys: Vec<Keytag> = self
            .map
            .read()
            .unwrap()
            .iter()
            .map(|e| e.key().clone())
            .collect();
        if let Some(draining) = self.draining.read().unwrap().as_ref() {
            for entry in draining.iter() {
                if !keys.contains(entry.key()) {
                    keys.push(entry.key().clone());
                }
            }
        }
        keys
    }

    /// Atomic per key. `f` falls back to `redb` on `None` while the shard
    /// is locked (via `entry`), so two requests can't read the same stale
    /// baseline. The outer read guard keeps `take` out mid-insert.
    pub fn merge<F, E>(&self, key: &Keytag, f: F) -> Result<(Channel, u64), E>
    where
        F: FnOnce(Option<Channel>) -> Result<(Channel, u64), E>,
    {
        let guard = self.map.read().unwrap();
        let entry = guard.entry(key.clone());
        let existing = match &entry {
            Entry::Occupied(occupied) => Some(occupied.get().clone()),
            Entry::Vacant(_) => self
                .draining
                .read()
                .unwrap()
                .as_ref()
                .and_then(|draining| draining.get(key).map(|g| g.value().clone())),
        };
        let (channel, amount) = f(existing)?;
        match entry {
            Entry::Occupied(mut occupied) => {
                occupied.insert(channel.clone());
            }
            Entry::Vacant(vacant) => {
                vacant.insert(channel.clone());
            }
        }
        if amount > 0 {
            self.pending.fetch_add(amount, Ordering::Relaxed);
        }
        Ok((channel, amount))
    }

    /// Live over draining. Clones everything: channel scan only.
    pub fn entries(&self) -> Vec<(Keytag, Channel)> {
        let mut entries: Vec<(Keytag, Channel)> = self
            .map
            .read()
            .unwrap()
            .iter()
            .map(|e| (e.key().clone(), e.value().clone()))
            .collect();
        if let Some(draining) = self.draining.read().unwrap().as_ref() {
            for entry in draining.iter() {
                if !entries.iter().any(|(k, _)| k == entry.key()) {
                    entries.push((entry.key().clone(), entry.value().clone()));
                }
            }
        }
        entries
    }

    // Gauges, read on a metrics scrape.

    pub fn pending(&self) -> u64 {
        self.pending.load(Ordering::Relaxed)
    }

    pub fn live_len(&self) -> usize {
        self.map.read().unwrap().len()
    }

    pub fn is_draining(&self) -> bool {
        self.draining.read().unwrap().is_some()
    }

    pub fn should_flush(&self, max_pending: u64, max_interval: Duration) -> bool {
        self.pending.load(Ordering::Relaxed) > max_pending
            || self.elapsed_since_last_flush() > max_interval
    }

    fn elapsed_since_last_flush(&self) -> Duration {
        let now_millis = self.start.elapsed().as_millis() as u64;
        let last = self.last_flush_millis.load(Ordering::Relaxed);
        Duration::from_millis(now_millis.saturating_sub(last))
    }

    /// Blocks while a previous `Drained` lives. Carries over an uncommitted
    /// predecessor's entries where the new generation lacks the key (live
    /// entries are at least as fresh: `merge` used `draining` as baseline).
    pub fn take(&self) -> Drained<'_> {
        let flush = self.flush.lock().unwrap();
        let mut map = self.map.write().unwrap();
        let generation = std::mem::replace(&mut *map, Arc::new(DashMap::new()));
        // Set `draining` before `map`'s guard drops, or a `merge` could
        // fall through to `redb`, which lacks this generation.
        {
            let mut draining = self.draining.write().unwrap();
            if let Some(previous) = draining.as_ref() {
                for entry in previous.iter() {
                    if !generation.contains_key(entry.key()) {
                        generation.insert(entry.key().clone(), entry.value().clone());
                    }
                }
            }
            *draining = Some(Arc::clone(&generation));
        }
        drop(map);
        let pending = self.pending.swap(0, Ordering::Relaxed);
        let now_millis = self.start.elapsed().as_millis() as u64;
        self.last_flush_millis.store(now_millis, Ordering::Relaxed);
        Drained {
            buffer: self,
            generation,
            pending,
            committed: false,
            _flush: flush,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::thread::sleep;

    use super::*;
    use crate::{Aux, Backing, Bucket};

    fn key(i: u8) -> Keytag {
        Keytag::from(vec![i; 35])
    }

    fn channel(spent: u64) -> Channel {
        Channel::new(
            Some(Backing::new(1_000_000, 0)),
            None,
            spent,
            Bucket::default(),
            Aux::default(),
            None,
        )
    }

    fn merge_set(buffer: &Buffer, key: &Keytag, amount: u64, channel: Channel) {
        buffer
            .merge::<_, std::convert::Infallible>(key, |_existing| Ok((channel, amount)))
            .unwrap();
    }

    fn value(generation: &DashMap<Keytag, Channel>, key: &Keytag) -> Option<Channel> {
        generation.get(key).map(|g| g.clone())
    }

    #[test]
    fn merge_collapses_to_latest() {
        let buffer = Buffer::new();
        merge_set(&buffer, &key(1), 5, channel(5));
        merge_set(&buffer, &key(1), 7, channel(12));
        assert_eq!(buffer.get(&key(1)), Some(channel(12)));
        assert_eq!(buffer.keys(), vec![key(1)]);
    }

    #[test]
    fn missing_key_reads_as_none() {
        let buffer = Buffer::new();
        assert_eq!(buffer.get(&key(1)), None);
    }

    #[test]
    fn merge_sees_its_own_prior_result_as_the_baseline() {
        let buffer = Buffer::new();
        merge_set(&buffer, &key(1), 0, channel(5));
        let (result, _) = buffer
            .merge::<_, std::convert::Infallible>(&key(1), |existing| {
                let spent = existing.map_or(0, |c| c.spent());
                Ok((channel(spent + 1), 0))
            })
            .unwrap();
        assert_eq!(result.spent(), 6);
    }

    #[test]
    fn should_flush_on_cumulative_amount() {
        let buffer = Buffer::new();
        assert!(!buffer.should_flush(100, Duration::from_secs(3600)));
        merge_set(&buffer, &key(1), 60, channel(60));
        merge_set(&buffer, &key(2), 60, channel(60));
        assert!(buffer.should_flush(100, Duration::from_secs(3600)));
    }

    #[test]
    fn should_flush_on_elapsed_time() {
        let buffer = Buffer::new();
        assert!(!buffer.should_flush(u64::MAX, Duration::from_millis(20)));
        sleep(Duration::from_millis(30));
        assert!(buffer.should_flush(u64::MAX, Duration::from_millis(20)));
    }

    #[test]
    fn take_drains_and_commit_retires() {
        let buffer = Buffer::new();
        merge_set(&buffer, &key(1), 50, channel(50));

        let drained = buffer.take();
        assert_eq!(value(&drained, &key(1)), Some(channel(50)));
        assert_eq!(buffer.get(&key(1)), Some(channel(50)));
        assert!(!buffer.should_flush(0, Duration::from_secs(3600)));

        drained.commit();
        assert_eq!(buffer.get(&key(1)), None);
    }

    #[test]
    fn a_dropped_take_restores_pending() {
        let buffer = Buffer::new();
        merge_set(&buffer, &key(1), 50, channel(50));
        drop(buffer.take());
        assert!(buffer.should_flush(49, Duration::from_secs(3600)));
        assert!(!buffer.should_flush(50, Duration::from_secs(3600)));
    }

    #[test]
    fn a_second_take_carries_forward_a_key_untouched_since_the_first() {
        let buffer = Buffer::new();
        merge_set(&buffer, &key(1), 50, channel(50));
        drop(buffer.take());
        merge_set(&buffer, &key(2), 10, channel(10));
        let second = buffer.take();

        assert_eq!(value(&second, &key(1)), Some(channel(50)));
        assert_eq!(value(&second, &key(2)), Some(channel(10)));
        assert_eq!(buffer.get(&key(1)), Some(channel(50)));
    }

    #[test]
    fn a_second_take_prefers_the_newer_generations_value_on_overlap() {
        let buffer = Buffer::new();
        merge_set(&buffer, &key(1), 50, channel(50));
        drop(buffer.take());
        merge_set(&buffer, &key(1), 10, channel(60));
        let second = buffer.take();

        assert_eq!(value(&second, &key(1)), Some(channel(60)));
    }

    #[test]
    fn insert_after_take_lands_in_the_new_generation_only() {
        let buffer = Buffer::new();
        merge_set(&buffer, &key(1), 1, channel(1));
        let drained = buffer.take();
        merge_set(&buffer, &key(2), 1, channel(1));

        assert!(value(&drained, &key(2)).is_none());
        assert_eq!(buffer.get(&key(2)), Some(channel(1)));
    }

    #[test]
    fn concurrent_merges_on_the_same_key_lose_nothing() {
        use std::thread;

        let buffer = Buffer::new();
        merge_set(&buffer, &key(1), 0, channel(0));

        const THREADS: usize = 16;
        const PER_THREAD: usize = 200;
        thread::scope(|scope| {
            for _ in 0..THREADS {
                scope.spawn(|| {
                    for _ in 0..PER_THREAD {
                        buffer
                            .merge::<_, std::convert::Infallible>(&key(1), |existing| {
                                let spent = existing.map_or(0, |c| c.spent());
                                Ok((channel(spent + 1), 1))
                            })
                            .unwrap();
                    }
                });
            }
        });

        assert_eq!(
            buffer.get(&key(1)).unwrap().spent(),
            (THREADS * PER_THREAD) as u64
        );
    }
}
