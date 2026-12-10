//! Every tx we build, from staged want to final, in one owner. Sans-io: the caller passes
//! `at` (a `Duration` since an epoch it chose), the node's answers and what Floe shows; this
//! decides. See `docs/design/submit-lifecycle.md`.
//!
//! - **Staged**: wants and opens in the [`Queue`].
//! - **Next in line**: at most one tx, built (and signed once), not yet accepted. Built only
//!   while fewer than [`Config::max_in_flight`] of ours may sit in the mempool. Scrapped and
//!   rebuilt only when something new conflicts with it: a channel input that left the view, a
//!   fuel input the wallet no longer holds, or a fresher want for one of its channels.
//! - **Mempool**: accepted. Floe has no mempool query, so presence is read off the node's
//!   answer to a resubmit every [`Config::recheck`].
//! - **Block**: seen on chain at some height; **final** once `finality_depth` deep.
//! - **Dead**: an input spent by another tx. Its work goes back to staged.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use cardano_sdk::{Hash, Input, Transaction, transaction::state::ReadyForSigning};
use floe_client::{Rejection, Seen, Sighting};
use subbit_floe::{not_yet_valid_wait, to_txo_ref};

use crate::Bounds;
use crate::Utxos;
use crate::queue::{Batch, BuildError, Forgotten, Queue, back_off};

mod footprint;
mod log;
pub use footprint::{Footprint, Landed};
pub use log::{input as log_input, inputs as log_inputs};

/// Default [`Config::max_in_flight`]: about half of what amaru's mempool holds (about 11
/// full-size txs), so our own txs never fill it.
pub const MAX_IN_FLIGHT: usize = 6;

/// Observations in a row an input must be absent from Floe before its tx is called dead. A
/// positive spend by another tx is conclusive at once.
const DEAD_AFTER: u8 = 2;

/// Blocks past an accepted tx's refusal before it is given up as never landing.
const ORPHAN_BLOCKS: u64 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Config {
    pub max_in_flight: usize,
    /// Final when `tip - height >= finality_depth`.
    pub finality_depth: u64,
    /// Resubmit interval for a tx in the mempool, to learn whether it is still there.
    pub recheck: Duration,
    /// After the node had no room or could not be reached.
    pub retry: Duration,
    pub poll: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_in_flight: MAX_IN_FLIGHT,
            finality_depth: 1,
            recheck: Duration::from_secs(20),
            retry: Duration::from_secs(5),
            poll: Duration::from_secs(5),
        }
    }
}

/// Classified once (`floe_client::Rejection::of`, or `subbit_floe::classify_message`), plus the node's own words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected {
    pub rejection: Rejection,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scrap {
    ChannelMoved,
    FuelGone,
    /// e.g. a fresher IOU.
    Fresher,
    /// The node did not know an input, and Floe shows it spent (or absent).
    InputsSpent(BTreeSet<Input>),
}

/// Each is reported once.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Built {
        id: Hash<32>,
        size: usize,
    },
    Scrapped {
        id: Hash<32>,
        why: Scrap,
    },
    Accepted {
        id: Hash<32>,
    },
    /// No room or no answer: retried after `Config::retry`.
    Busy {
        id: Hash<32>,
        message: String,
    },
    NotYetValid {
        id: Hash<32>,
        wait: Duration,
    },
    /// Floe is asked whether the input is spent.
    MissingInput {
        id: Hash<32>,
        message: String,
    },
    /// Back to staged, picked again under a smaller limit.
    Oversize {
        id: Hash<32>,
        limit: usize,
    },
    /// Rebuilding would not help: its work is dropped, not restaged, and handed back.
    Refused {
        id: Hash<32>,
        message: String,
        dropped: Batch,
    },
    StillThere {
        id: Hash<32>,
    },
    /// Had dropped out of the mempool and went back in.
    Rebroadcast {
        id: Hash<32>,
    },
    /// Out of the mempool and refused: lands only if a block Floe hasn't shown holds it.
    Orphaned {
        id: Hash<32>,
        message: String,
    },
    /// An orphan did not land: back to staged.
    Abandoned {
        id: Hash<32>,
    },
    /// Once per landing (again only after [`RolledBack`](Self::RolledBack)); a tx first
    /// seen already final reports this just before `Final`.
    InBlock {
        id: Hash<32>,
        depth: u64,
        height: u64,
        footprint: Footprint,
    },
    /// Back to the mempool.
    RolledBack {
        id: Hash<32>,
    },
    /// `done` is what it carried, handed back to report.
    Final {
        id: Hash<32>,
        done: Batch,
    },
    /// Another tx spent `inputs`: work back to staged, spent utxos leave the view.
    Dead {
        id: Hash<32>,
        inputs: BTreeSet<Input>,
        forgotten: Forgotten,
    },
}

/// Where a held tx stands. A `Block` tx is final once `tip - height >= finality_depth`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxStage {
    NextInLine { signed: bool },
    Mempool,
    Block { height: u64 },
    Orphan,
}

/// Read view of one tx we hold.
#[derive(Debug, Clone, PartialEq)]
pub struct TxState {
    pub id: Hash<32>,
    pub stage: TxStage,
    pub batch: Batch,
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct Next {
    tx: Transaction<ReadyForSigning>,
    signed: bool,
    channel_inputs: BTreeSet<Input>,
    /// Fuel and collateral.
    fuel_inputs: BTreeSet<Input>,
    #[cfg_attr(feature = "serde", serde(skip))]
    due: Duration,
    /// While checking a `MissingInput`: looks that found an input absent.
    checking: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
enum Stage {
    Mempool {
        #[cfg_attr(feature = "serde", serde(skip))]
        due: Duration,
    },
    Block {
        height: u64,
    },
    /// Refused on a recheck. `tip` is Floe's tip at the first look after the refusal.
    Orphan {
        tip: Option<u64>,
    },
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct Sent {
    tx: Transaction<ReadyForSigning>,
    stage: Stage,
    /// Inputs and collateral.
    inputs: BTreeSet<Input>,
    absent: u8,
}

#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Lifecycle {
    queue: Queue,
    config: Config,
    /// `BuildConfig::max_tx_size`, shrunk by node size rejections until a tx is accepted.
    /// 0: not shrunk.
    #[cfg_attr(feature = "serde", serde(default))]
    limit: usize,
    next: Option<Next>,
    #[cfg_attr(feature = "serde", serde(with = "as_pairs"))]
    sent: BTreeMap<Hash<32>, Sent>,
    #[cfg_attr(feature = "serde", serde(skip))]
    fuel: Option<Utxos>,
    #[cfg_attr(feature = "serde", serde(skip))]
    next_observe: Duration,
    #[cfg_attr(feature = "serde", serde(skip))]
    tip: u64,
    /// The last build found nothing, and nothing has changed since.
    #[cfg_attr(feature = "serde", serde(skip))]
    idle_build: bool,
}

impl Lifecycle {
    pub fn new(queue: Queue, config: Config) -> Self {
        Self {
            queue,
            config,
            ..Self::default()
        }
    }

    pub fn queue(&self) -> &Queue {
        &self.queue
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Block height at the last sighting. Not persisted: 0 until the first observe.
    pub fn tip(&self) -> u64 {
        self.tip
    }

    pub fn set_config(&mut self, config: Config) {
        self.config = config;
    }

    /// Next in line is revalidated (maybe scrapped) after `f`. Never pick, build, finalize
    /// or roll back through here: those are this type's own.
    pub fn edit<R>(&mut self, f: impl FnOnce(&mut Queue) -> R) -> (R, Vec<Event>) {
        let r = f(&mut self.queue);
        self.idle_build = false;
        let events = self.revalidate();
        (r, events)
    }

    /// Next in line is scrapped if one of its fuel inputs is gone.
    pub fn set_fuel(&mut self, fuel: Utxos) -> Vec<Event> {
        if self.fuel.as_ref() != Some(&fuel) {
            self.idle_build = false;
        }
        self.fuel = Some(fuel);
        self.revalidate()
    }

    /// Inputs (collateral included) of sent txs: not fuel, not steppable, until resolved.
    pub fn locked(&self) -> BTreeSet<Input> {
        self.sent
            .values()
            .flat_map(|s| s.inputs.iter().cloned())
            .collect()
    }

    /// Our txs that may be in the mempool.
    pub fn in_mempool(&self) -> usize {
        self.sent
            .values()
            .filter(|s| !matches!(s.stage, Stage::Block { .. }))
            .count()
    }

    /// Next in line plus everything sent.
    pub fn in_flight(&self) -> usize {
        self.sent.len() + usize::from(self.next.is_some())
    }

    pub fn sent_ids(&self) -> impl Iterator<Item = Hash<32>> + '_ {
        self.sent.keys().copied()
    }

    /// Something may still be staged.
    pub fn is_settled(&self) -> bool {
        self.next.is_none() && self.sent.is_empty()
    }

    /// Every tx we hold: next in line, then sent, with what each carries.
    pub fn txs(&self) -> Vec<TxState> {
        let batch = |id: &Hash<32>| self.queue.in_flight_batch(id).cloned().unwrap_or_default();
        let next = self.next.iter().map(|n| {
            let id = n.tx.id();
            TxState {
                id,
                stage: TxStage::NextInLine { signed: n.signed },
                batch: batch(&id),
            }
        });
        let sent = self.sent.iter().map(|(id, s)| TxState {
            id: *id,
            stage: match s.stage {
                Stage::Mempool { .. } => TxStage::Mempool,
                Stage::Block { height } => TxStage::Block { height },
                Stage::Orphan { .. } => TxStage::Orphan,
            },
            batch: batch(id),
        });
        next.chain(sent).collect()
    }

    /// Next in line or a sent tx.
    pub fn tx(&self, id: &Hash<32>) -> Option<&Transaction<ReadyForSigning>> {
        match &self.next {
            Some(next) if next.tx.id() == *id => Some(&next.tx),
            _ => self.sent.get(id).map(|s| &s.tx),
        }
    }

    fn limit(&self) -> usize {
        match self.limit {
            0 => self.queue.settings().build_config().max_tx_size,
            l => l,
        }
    }

    /// Next in line if due, built now from staged if none and the mempool has room.
    /// `bounds` is asked only when building.
    ///
    /// `Ok(None)`: nothing pickable, or fuel/collateral held by our own txs. A build that
    /// cannot work whatever lands is an error; what it picked is staged again.
    pub fn next_due(
        &mut self,
        bounds: impl FnOnce() -> Bounds,
        at: Duration,
    ) -> Result<(Option<Hash<32>>, Vec<Event>), BuildError> {
        if self.in_mempool() >= self.config.max_in_flight {
            return Ok((None, Vec::new()));
        }
        let mut events = Vec::new();
        if self.next.is_none() {
            match self.build(bounds(), at)? {
                Some(event) => events.push(event),
                None => return Ok((None, events)),
            }
        }
        let next = self.next.as_ref().expect("built above if it was missing");
        let due = next.checking.is_none() && at >= next.due;
        Ok((due.then(|| next.tx.id()), events))
    }

    fn build(&mut self, bounds: Bounds, at: Duration) -> Result<Option<Event>, BuildError> {
        let locked = self.locked();
        let fuel: Utxos = self
            .fuel
            .iter()
            .flatten()
            .filter(|(i, _)| !locked.contains(*i))
            .map(|(i, o)| (i.clone(), o.clone()))
            .collect();
        let limit = self.limit();
        match self.queue.pick_within(bounds, limit, &locked) {
            Ok(()) => {}
            Err(BuildError::Empty) => {
                self.idle_build = true;
                return Ok(None);
            }
            Err(e) => return Err(e),
        }
        let tx = match self.queue.build_within(&fuel, limit) {
            Ok(tx) => tx,
            Err(e) => {
                self.queue.unpick();
                return match e {
                    // Our own txs hold the fuel or the collateral; it comes back as they land.
                    BuildError::NoCollateral { .. } | BuildError::Fuel(_)
                        if !self.sent.is_empty() =>
                    {
                        self.idle_build = true;
                        Ok(None)
                    }
                    e => Err(e),
                };
            }
        };
        let channels = self.queue.channels();
        let (channel_inputs, mut fuel_inputs): (BTreeSet<Input>, BTreeSet<Input>) =
            tx.inputs().partition(|i| channels.contains_key(i));
        fuel_inputs.extend(tx.collaterals());
        let id = tx.id();
        let size = cardano_sdk::cbor::ToCbor::to_cbor(&tx).len();
        self.next = Some(Next {
            tx,
            signed: false,
            channel_inputs,
            fuel_inputs,
            due: at,
            checking: None,
        });
        Ok(Some(Event::Built { id, size }))
    }

    /// Signed once: a scrapped tx is rebuilt and signed again, a refused one is not.
    pub fn next_unsigned(&mut self) -> Option<&mut Transaction<ReadyForSigning>> {
        self.next.as_mut().filter(|n| !n.signed).map(|n| &mut n.tx)
    }

    pub fn signed(&mut self) {
        if let Some(next) = self.next.as_mut() {
            next.signed = true;
        }
    }

    /// Signing failed: its work goes back to staged.
    pub fn unsign(&mut self) {
        if let Some(next) = self.next.take() {
            self.queue.rollback(next.tx.id());
        }
    }

    /// Presence checks are resubmits.
    pub fn due_rechecks(&self, at: Duration) -> Vec<Hash<32>> {
        self.sent
            .iter()
            .filter(|(_, s)| matches!(s.stage, Stage::Mempool { due } if at >= due))
            .map(|(id, _)| *id)
            .collect()
    }

    /// For next in line's submit or a sent tx's recheck.
    pub fn answered(
        &mut self,
        id: Hash<32>,
        answer: Result<(), Rejected>,
        at: Duration,
    ) -> Vec<Event> {
        self.idle_build = false;
        if self.next.as_ref().is_some_and(|n| n.tx.id() == id) {
            self.answered_next(id, answer, at)
        } else if self.sent.contains_key(&id) {
            self.answered_sent(id, answer, at)
        } else {
            Vec::new()
        }
    }

    fn answered_next(
        &mut self,
        id: Hash<32>,
        answer: Result<(), Rejected>,
        at: Duration,
    ) -> Vec<Event> {
        let retry = self.config.retry;
        let event = match answer {
            Ok(())
            | Err(Rejected {
                rejection: Rejection::AlreadyKnown,
                ..
            }) => {
                let next = self.next.take().expect("checked by the caller");
                let inputs = next
                    .channel_inputs
                    .into_iter()
                    .chain(next.fuel_inputs)
                    .collect();
                self.sent.insert(
                    id,
                    Sent {
                        tx: next.tx,
                        stage: Stage::Mempool {
                            due: at + self.config.recheck,
                        },
                        inputs,
                        absent: 0,
                    },
                );
                self.limit = 0;
                self.watch_from(at);
                Event::Accepted { id }
            }
            Err(Rejected { rejection, message }) => match rejection {
                Rejection::AlreadyKnown => unreachable!("matched above"),
                Rejection::Busy | Rejection::Unavailable => {
                    self.next_mut().due = at + retry;
                    Event::Busy { id, message }
                }
                Rejection::NotYetValid { wait_slots } => {
                    let wait = not_yet_valid_wait(wait_slots);
                    self.next_mut().due = at + wait;
                    Event::NotYetValid { id, wait }
                }
                Rejection::MissingInput(_) => {
                    self.next_mut().checking = Some(0);
                    self.next_observe = at;
                    Event::MissingInput { id, message }
                }
                Rejection::Oversize { supplied, limit } => {
                    let attempt = self.limit();
                    let limit = match supplied.zip(limit).filter(|(s, l)| l < s) {
                        Some((s, l)) => back_off(attempt, s as usize, l as usize),
                        None => (attempt / 2).max(1),
                    };
                    let picked = self
                        .queue
                        .in_flight_batch(&id)
                        .map_or(0, |b| b.wants().len() + b.opens().len());
                    // One step too big can never fit: shrinking would only stall it.
                    if picked <= 1 {
                        return vec![self.refuse(id, message)];
                    }
                    self.next = None;
                    self.queue.rollback(id);
                    self.limit = limit;
                    Event::Oversize { id, limit }
                }
                Rejection::Refused => return vec![self.refuse(id, message)],
            },
        };
        vec![event]
    }

    fn refuse(&mut self, id: Hash<32>, message: String) -> Event {
        self.next = None;
        let dropped = self.queue.drop_in_flight(id).unwrap_or_default();
        Event::Refused {
            id,
            message,
            dropped,
        }
    }

    fn answered_sent(
        &mut self,
        id: Hash<32>,
        answer: Result<(), Rejected>,
        at: Duration,
    ) -> Vec<Event> {
        let (recheck, retry) = (self.config.recheck, self.config.retry);
        let sent = self.sent.get_mut(&id).expect("checked by the caller");
        let event = match answer {
            Ok(()) => {
                sent.stage = Stage::Mempool { due: at + recheck };
                Event::Rebroadcast { id }
            }
            Err(Rejected { rejection, message }) => match rejection {
                Rejection::AlreadyKnown => {
                    sent.stage = Stage::Mempool { due: at + recheck };
                    Event::StillThere { id }
                }
                Rejection::Busy | Rejection::Unavailable => {
                    sent.stage = Stage::Mempool { due: at + retry };
                    return Vec::new();
                }
                Rejection::NotYetValid { wait_slots } => {
                    sent.stage = Stage::Mempool {
                        due: at + not_yet_valid_wait(wait_slots),
                    };
                    return Vec::new();
                }
                // Most likely it landed and spent them: Floe says.
                Rejection::MissingInput(_) => {
                    sent.stage = Stage::Mempool { due: at + recheck };
                    self.next_observe = at;
                    return Vec::new();
                }
                Rejection::Oversize { .. } | Rejection::Refused => {
                    sent.stage = Stage::Orphan { tip: None };
                    Event::Orphaned { id, message }
                }
            },
        };
        vec![event]
    }

    fn next_mut(&mut self) -> &mut Next {
        self.next
            .as_mut()
            .expect("next in line, checked by the caller")
    }

    /// Look within one poll, sooner if already due. (Nothing else watched: an old due
    /// time means nothing.)
    fn watch_from(&mut self, at: Duration) {
        let first = self.sent.len() == 1 && self.next.as_ref().is_none_or(|n| n.checking.is_none());
        self.next_observe = if first {
            at + self.config.poll
        } else {
            self.next_observe.min(at + self.config.poll)
        };
    }

    pub fn observe_due(&self, at: Duration) -> bool {
        let watching =
            !self.sent.is_empty() || self.next.as_ref().is_some_and(|n| n.checking.is_some());
        watching && at >= self.next_observe
    }

    /// Sent txs' inputs, collateral and output #0 (its height is the tx's block), plus next
    /// in line's inputs while checking a missing input.
    pub fn watch(&self) -> BTreeSet<Input> {
        let mut utxos: BTreeSet<Input> = self
            .sent
            .iter()
            .flat_map(|(id, s)| s.inputs.iter().cloned().chain([Input::new(*id, 0)]))
            .collect();
        if let Some(next) = self.next.as_ref().filter(|n| n.checking.is_some()) {
            utxos.extend(next.channel_inputs.iter().cloned());
            utxos.extend(next.fuel_inputs.iter().cloned());
        }
        utxos
    }

    pub fn observe_failed(&mut self, at: Duration) {
        self.next_observe = at + self.config.poll;
    }

    pub fn observed(&mut self, sighting: &Sighting, at: Duration) -> Vec<Event> {
        self.tip = sighting.tip;
        // A tx resolved here may have freed fuel, collateral or a channel.
        self.idle_build = false;
        self.next_observe = at + self.config.poll;
        let mut events = Vec::new();
        for id in self.sent.keys().copied().collect::<Vec<_>>() {
            events.extend(self.observe_sent(id, sighting, at));
        }
        if let Some(event) = self.observe_next(sighting, at) {
            events.push(event);
        }
        events
    }

    fn observe_sent(&mut self, id: Hash<32>, sighting: &Sighting, at: Duration) -> Vec<Event> {
        let Some(sent) = self.sent.get_mut(&id) else {
            return Vec::new();
        };
        let seen = |i: &Input| sighting.utxos.get(&to_txo_ref(i)).copied();
        let inputs_where = |keep: &dyn Fn(Seen) -> bool| -> BTreeSet<Input> {
            sent.inputs
                .iter()
                .filter(|i| seen(i).is_some_and(keep))
                .cloned()
                .collect()
        };
        let spent_by_us =
            !inputs_where(&|s| matches!(s, Seen::Spent { by, .. } if Hash::from(by) == id))
                .is_empty();
        let spent_by_other =
            inputs_where(&|s| matches!(s, Seen::Spent { by, .. } if Hash::from(by) != id));
        let absent = inputs_where(&|s| s == Seen::Absent);
        let landed_at = seen(&Input::new(id, 0))
            .and_then(|s| s.height())
            .or(spent_by_us.then_some(sighting.tip));

        if let Some(height) = landed_at {
            sent.absent = 0;
            let depth = sighting.tip.saturating_sub(height);
            let first = !matches!(sent.stage, Stage::Block { .. });
            let in_block = first.then(|| Event::InBlock {
                id,
                depth,
                height,
                footprint: Footprint::of(&sent.tx),
            });
            if depth >= self.config.finality_depth {
                return in_block.into_iter().chain([self.finalize(id)]).collect();
            }
            sent.stage = Stage::Block { height };
            return in_block.into_iter().collect();
        }
        if !spent_by_other.is_empty() {
            return vec![self.dead(id, spent_by_other)];
        }
        if !absent.is_empty() {
            sent.absent = sent.absent.saturating_add(1);
            return (sent.absent >= DEAD_AFTER)
                .then(|| self.dead(id, absent))
                .into_iter()
                .collect();
        }
        sent.absent = 0;
        let event = match sent.stage.clone() {
            Stage::Block { .. } => {
                sent.stage = Stage::Mempool { due: at };
                Some(Event::RolledBack { id })
            }
            Stage::Orphan { tip: None } => {
                sent.stage = Stage::Orphan {
                    tip: Some(sighting.tip),
                };
                None
            }
            Stage::Orphan { tip: Some(tip) } if sighting.tip >= tip + ORPHAN_BLOCKS => {
                self.sent.remove(&id);
                self.queue.rollback(id);
                Some(Event::Abandoned { id })
            }
            Stage::Orphan { .. } | Stage::Mempool { .. } => None,
        };
        event.into_iter().collect()
    }

    fn finalize(&mut self, id: Hash<32>) -> Event {
        let mut done = Batch::default();
        if let Some(sent) = self.sent.remove(&id) {
            done = self.queue.finalize(id).unwrap_or_default();
            // Spent by us: gone from the chain, so gone from the view. Their successors come
            // with the next refresh.
            self.queue.forget_spent(&sent.inputs);
        }
        Event::Final { id, done }
    }

    fn dead(&mut self, id: Hash<32>, inputs: BTreeSet<Input>) -> Event {
        self.sent.remove(&id);
        self.queue.rollback(id);
        let forgotten = self.queue.forget_spent(&inputs);
        Event::Dead {
            id,
            inputs,
            forgotten,
        }
    }

    fn observe_next(&mut self, sighting: &Sighting, at: Duration) -> Option<Event> {
        let next = self.next.as_mut()?;
        let count = next.checking?;
        let inputs: Vec<Input> = next
            .channel_inputs
            .iter()
            .chain(&next.fuel_inputs)
            .cloned()
            .collect();
        let seen = |i: &Input| sighting.utxos.get(&to_txo_ref(i)).copied();
        let spent: BTreeSet<Input> = inputs
            .iter()
            .filter(|i| matches!(seen(i), Some(Seen::Spent { .. })))
            .cloned()
            .collect();
        let absent: BTreeSet<Input> = inputs
            .iter()
            .filter(|i| seen(i) == Some(Seen::Absent))
            .cloned()
            .collect();
        let gone = if !spent.is_empty() {
            spent
        } else if !absent.is_empty() {
            let count = count.saturating_add(1);
            if count < DEAD_AFTER {
                next.checking = Some(count);
                return None;
            }
            absent
        } else {
            next.checking = None;
            next.due = at;
            return None;
        };
        let id = next.tx.id();
        self.next = None;
        self.queue.rollback(id);
        self.queue.forget_spent(&gone);
        Some(Event::Scrapped {
            id,
            why: Scrap::InputsSpent(gone),
        })
    }

    /// Seen landed elsewhere (a host's own sync): final now.
    pub fn finalize_seen(&mut self, id: Hash<32>) -> Option<Event> {
        self.sent.contains_key(&id).then(|| self.finalize(id))
    }

    pub fn wants_build(&self) -> bool {
        self.next.is_none() && self.in_mempool() < self.config.max_in_flight && !self.idle_build
    }

    /// `None`: only new work or a new view can move things.
    pub fn next_wakeup(&self) -> Option<Duration> {
        let room = self.in_mempool() < self.config.max_in_flight;
        let next = self
            .next
            .as_ref()
            .filter(|n| room && n.checking.is_none())
            .map(|n| n.due);
        let rechecks = self.sent.values().filter_map(|s| match s.stage {
            Stage::Mempool { due } => Some(due),
            _ => None,
        });
        let watching =
            !self.sent.is_empty() || self.next.as_ref().is_some_and(|n| n.checking.is_some());
        let observe = watching.then_some(self.next_observe);
        let build = self.wants_build().then_some(Duration::ZERO);
        next.into_iter()
            .chain(build)
            .chain(rechecks)
            .chain(observe)
            .min()
    }

    fn revalidate(&mut self) -> Vec<Event> {
        self.drop_duplicates();
        let Some(next) = &self.next else {
            return Vec::new();
        };
        let id = next.tx.id();
        let why = if next
            .channel_inputs
            .iter()
            .any(|i| !self.queue.channels().contains_key(i))
        {
            Some(Scrap::ChannelMoved)
        } else if self
            .fuel
            .as_ref()
            .is_some_and(|fuel| next.fuel_inputs.iter().any(|i| !fuel.contains_key(i)))
        {
            Some(Scrap::FuelGone)
        } else if self.fresher_than_next(id, &next.channel_inputs) {
            Some(Scrap::Fresher)
        } else {
            None
        };
        match why {
            Some(why) => {
                self.next = None;
                self.queue.rollback(id);
                vec![Event::Scrapped { id, why }]
            }
            None => Vec::new(),
        }
    }

    /// A staged want for a channel next in line steps, or a staged open next in line opens.
    /// (Identical ones are gone by now: `drop_duplicates`.)
    fn fresher_than_next(&self, id: Hash<32>, channel_inputs: &BTreeSet<Input>) -> bool {
        let Some(batch) = self.queue.in_flight_batch(&id) else {
            return false;
        };
        let wants = self
            .queue
            .wants()
            .keys()
            .filter_map(|r| self.queue.resolve(r))
            .any(|input| channel_inputs.contains(&input));
        let opens = self
            .queue
            .opens()
            .keys()
            .any(|keytag| batch.opens().contains_key(keytag));
        wants || opens
    }

    /// Staged duplicates of what a built tx carries would step the channel twice.
    fn drop_duplicates(&mut self) {
        let ids: Vec<Hash<32>> = self
            .next
            .iter()
            .map(|n| n.tx.id())
            .chain(self.sent.keys().copied())
            .collect();
        let mut carried: BTreeMap<Input, crate::step::Want> = BTreeMap::new();
        let mut opens: BTreeMap<String, crate::Open> = BTreeMap::new();
        for id in &ids {
            let Some(batch) = self.queue.in_flight_batch(id) else {
                continue;
            };
            for (r, want) in batch.wants() {
                if let Some(input) = self.queue.resolve(r) {
                    carried.insert(input, want.clone());
                }
            }
            opens.extend(batch.opens().iter().map(|(k, o)| (k.clone(), o.clone())));
        }
        let wants: Vec<_> = self
            .queue
            .wants()
            .iter()
            .filter(|(r, want)| {
                self.queue
                    .resolve(r)
                    .is_some_and(|input| carried.get(&input) == Some(want))
            })
            .map(|(r, _)| r.clone())
            .collect();
        for r in wants {
            self.queue.drop_want(&r);
        }
        let dup_opens: Vec<String> = self
            .queue
            .opens()
            .iter()
            .filter(|(k, o)| opens.get(*k) == Some(o))
            .map(|(k, _)| k.clone())
            .collect();
        for k in dup_opens {
            self.queue.drop_open(&k);
        }
    }
}

/// serde_json cannot handle non-string map keys.
#[cfg(feature = "serde")]
mod as_pairs {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<K, V, S>(map: &BTreeMap<K, V>, s: S) -> Result<S::Ok, S::Error>
    where
        K: Serialize,
        V: Serialize,
        S: Serializer,
    {
        s.collect_seq(map.iter())
    }

    pub fn deserialize<'de, K, V, D>(d: D) -> Result<BTreeMap<K, V>, D::Error>
    where
        K: Deserialize<'de> + Ord,
        V: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        Ok(Vec::<(K, V)>::deserialize(d)?.into_iter().collect())
    }
}

#[cfg(test)]
mod tests;
