use std::collections::{BTreeMap, BTreeSet};

use subbit_index_dto_http::{
    Channel, ConstantsExt, Point, SearchChannelsRequest, SearchChannelsResponse,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// Every key whose view entry may differ: replaced, added, or removed by
    /// truncation (absent from `view()`). A restart includes every held key.
    /// The gate recomputes exactly these.
    pub changed: BTreeSet<ConstantsExt>,
    /// Rollback (`intersect` not our newest point) or index restart.
    pub truncated: bool,
}

/// `points` is kept ascending (newest last).
#[derive(Debug, Clone, Default)]
pub struct Follower {
    view: BTreeMap<ConstantsExt, Channel>,
    points: Vec<Point>,
    ledger_tip: Option<Point>,
    retained_depth: u64,
}

impl Follower {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn view(&self) -> &BTreeMap<ConstantsExt, Channel> {
        &self.view
    }

    pub fn ledger_tip(&self) -> Option<&Point> {
        self.ledger_tip.as_ref()
    }

    /// 0 before any response.
    pub fn retained_depth(&self) -> u64 {
        self.retained_depth
    }

    pub fn points(&self) -> &[Point] {
        &self.points
    }

    /// After `410 Gone`. Returns the keys that were held.
    pub fn reset(&mut self) -> BTreeSet<ConstantsExt> {
        self.points.clear();
        self.ledger_tip = None;
        std::mem::take(&mut self.view).into_keys().collect()
    }

    /// Points, newest first: the newest, then for d = 1, 2, 4, ... <=
    /// `retained_depth` the newest with `height <= newest.height - d`,
    /// de-duplicated. Empty (origin) when none are stored.
    pub fn request(&self, max_items: Option<u32>) -> SearchChannelsRequest {
        let mut points = Vec::new();
        if let Some(newest) = self.points.last() {
            points.push(*newest);
            let mut d: u64 = 1;
            while d <= self.retained_depth {
                let Some(target) = newest.height.checked_sub(d) else {
                    break;
                };
                if let Some(p) = self.points.iter().rev().find(|p| p.height <= target)
                    && points.last() != Some(p)
                {
                    points.push(*p);
                }
                let Some(next) = d.checked_mul(2) else { break };
                d = next;
            }
        }
        SearchChannelsRequest { points, max_items }
    }

    /// - `intersect` Some and != newest stored point: rollback. Items
    ///   with `created_at.slot > intersect.slot` are dropped from every
    ///   line, emptied lines and channels are dropped, stored points with
    ///   `slot > intersect.slot` are dropped.
    /// - `intersect` None while we held points: the index resumed from
    ///   origin (restart); view and points are cleared first.
    /// - Then each returned channel replaces the view entry, `point` is
    ///   recorded, tip/retained_depth updated, and points below
    ///   `ledger_tip.height - retained_depth` pruned (newest always kept).
    pub fn apply(&mut self, resp: SearchChannelsResponse) -> Applied {
        let mut applied = Applied::default();
        match resp.intersect {
            None => {
                if !self.points.is_empty() {
                    applied.truncated = true;
                    applied.changed.extend(self.view.keys().cloned());
                    self.view.clear();
                    self.points.clear();
                }
            }
            Some(i) if self.points.last() != Some(&i) => {
                applied.truncated = true;
                self.truncate_after(i.slot, &mut applied.changed);
                self.points.retain(|p| p.slot <= i.slot);
            }
            Some(_) => {}
        }
        for ch in resp.items {
            applied.changed.insert(ch.constants_ext.clone());
            self.view.insert(ch.constants_ext.clone(), ch);
        }
        if self.points.last() != Some(&resp.point) {
            self.points.push(resp.point);
        }
        self.ledger_tip = Some(resp.ledger_tip);
        self.retained_depth = resp.retained_depth;
        let floor = resp.ledger_tip.height.saturating_sub(resp.retained_depth);
        if let Some(newest) = self.points.last().copied() {
            self.points.retain(|p| p.height >= floor || *p == newest);
        }
        applied
    }

    fn truncate_after(&mut self, slot: u64, changed: &mut BTreeSet<ConstantsExt>) {
        self.view.retain(|key, ch| {
            let before: usize = ch.lines.iter().map(|l| l.0.len()).sum();
            for line in &mut ch.lines {
                line.0.retain(|it| it.created_at.slot <= slot);
            }
            ch.lines.retain(|l| !l.0.is_empty());
            let after: usize = ch.lines.iter().map(|l| l.0.len()).sum();
            if after != before {
                changed.insert(key.clone());
            }
            !ch.lines.is_empty()
        });
    }
}

/// A change to a follower's view, for a mirror kept elsewhere (e.g. another
/// thread); [`Follower::merge`] applies it. CBOR, to cross a boundary as bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
pub struct Delta {
    /// Drop the whole view before applying the rest.
    #[n(0)]
    pub reset: bool,
    #[n(1)]
    pub ledger_tip: Option<Point>,
    #[n(2)]
    pub upsert: Vec<Channel>,
    #[n(3)]
    pub remove: Vec<ConstantsExt>,
}

impl Delta {
    pub fn is_empty(&self) -> bool {
        !self.reset && self.upsert.is_empty() && self.remove.is_empty()
    }

    /// Chunks of at most `max` upserts, applied in order; the first carries
    /// the reset and removals. Keeps each piece quick to apply.
    pub fn split(mut self, max: usize) -> Vec<Delta> {
        let max = max.max(1);
        if self.upsert.len() <= max {
            return vec![self];
        }
        let rest = self.upsert.split_off(max);
        let mut out = vec![self.clone()];
        for chunk in rest.chunks(max) {
            out.push(Delta {
                reset: false,
                ledger_tip: self.ledger_tip,
                upsert: chunk.to_vec(),
                remove: Vec::new(),
            });
        }
        out
    }
}

impl Follower {
    /// `changed` (an [`Applied::changed`]): held keys upserted, the rest removed.
    pub fn delta<'a>(&self, changed: impl IntoIterator<Item = &'a ConstantsExt>) -> Delta {
        let mut d = Delta {
            ledger_tip: self.ledger_tip,
            ..Delta::default()
        };
        for key in changed {
            match self.view.get(key) {
                Some(ch) => d.upsert.push(ch.clone()),
                None => d.remove.push(key.clone()),
            }
        }
        d
    }

    pub fn full(&self) -> Delta {
        Delta {
            reset: true,
            ledger_tip: self.ledger_tip,
            upsert: self.view.values().cloned().collect(),
            remove: Vec::new(),
        }
    }

    /// What turns `old`'s view into this one's.
    pub fn diff(&self, old: &Follower) -> Delta {
        Delta {
            reset: false,
            ledger_tip: self.ledger_tip,
            upsert: self
                .view
                .iter()
                .filter(|(k, ch)| old.view.get(*k) != Some(*ch))
                .map(|(_, ch)| ch.clone())
                .collect(),
            remove: old
                .view
                .keys()
                .filter(|k| !self.view.contains_key(*k))
                .cloned()
                .collect(),
        }
    }

    /// A merged-into follower is a mirror, not a sync cursor: its points are
    /// dropped, so a [`Self::request`] from it starts from origin.
    pub fn merge(&mut self, d: Delta) {
        self.points.clear();
        if d.reset {
            self.view.clear();
        }
        for key in d.remove {
            self.view.remove(&key);
        }
        for ch in d.upsert {
            self.view.insert(ch.constants_ext.clone(), ch);
        }
        if d.ledger_tip.is_some() {
            self.ledger_tip = d.ledger_tip;
        }
    }
}

/// Bump when [`Follower::export`]'s layout changes.
const EXPORT_VERSION: u8 = 2;

impl Follower {
    /// For persisting between runs: after [`Self::import`] the next sync is a
    /// delta from `points`, not a full one.
    pub fn export(&self) -> Vec<u8> {
        let mut e = minicbor::Encoder::new(Vec::new());
        let wrote: Result<_, minicbor::encode::Error<std::convert::Infallible>> = (|| {
            e.array(5)?
                .u8(EXPORT_VERSION)?
                .encode(&self.points)?
                .encode(self.ledger_tip)?
                .u64(self.retained_depth)?
                .array(self.view.len() as u64)?;
            for ch in self.view.values() {
                e.encode(ch)?;
            }
            Ok(())
        })();
        wrote.expect("encoding to a Vec cannot fail");
        e.into_writer()
    }

    /// Rejects another version or shape; the caller then starts from scratch.
    pub fn import(bytes: &[u8]) -> Result<Self, minicbor::decode::Error> {
        use minicbor::decode::Error as E;
        let mut d = minicbor::Decoder::new(bytes);
        if d.array()? != Some(5) {
            return Err(E::message("not a follower export"));
        }
        if d.u8()? != EXPORT_VERSION {
            return Err(E::message("unknown follower export version"));
        }
        let points: Vec<Point> = d.decode()?;
        let ledger_tip: Option<Point> = d.decode()?;
        let retained_depth = d.u64()?;
        let n = d.array()?.ok_or_else(|| E::message("indefinite view"))?;
        let mut view = BTreeMap::new();
        for _ in 0..n {
            let ch: Channel = d.decode()?;
            view.insert(ch.constants_ext.clone(), ch);
        }
        Ok(Self {
            view,
            points,
            ledger_tip,
            retained_depth,
        })
    }
}

#[cfg(test)]
mod tests;
