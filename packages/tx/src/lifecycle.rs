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
use subbit_floe::{Rejection, Seen, Sighting};

use crate::Bounds;
use crate::Utxos;
use crate::queue::{Batch, BuildError, Forgotten, Queue, back_off};

mod footprint;
pub use footprint::{Footprint, Landed};

/// Default [`Config::max_in_flight`]: about half of what amaru's mempool holds (about 11
/// full-size txs), so our own txs never fill it.
pub const MAX_IN_FLIGHT: usize = 6;

/// Observations in a row an input must be absent from Floe before its tx is called dead. A
/// positive spend by another tx is conclusive at once.
const DEAD_AFTER: u8 = 2;

/// Blocks Floe's tip must move past the refusal of an accepted tx before it is given up as
/// never landing.
const ORPHAN_BLOCKS: u64 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Config {
    /// How many of our txs may sit in the mempool at once. The next one is built only below
    /// this.
    pub max_in_flight: usize,
    /// Blocks on top of a tx's own before it is final: `tip - height >= finality_depth`.
    pub finality_depth: u64,
    /// How often a tx in the mempool is submitted again, to learn whether it is still there.
    pub recheck: Duration,
    /// The wait before submitting again after the node had no room or could not be reached.
    pub retry: Duration,
    /// How often Floe is asked about what we sent.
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

/// A node's refusal of a submit, read once ([`subbit_floe::classify`]) plus its own words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected {
    pub rejection: Rejection,
    pub message: String,
}

/// Why next in line was scrapped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scrap {
    /// A channel input it spends left the view (a refresh showed it moved).
    ChannelMoved,
    /// A fuel input it spends is no longer the wallet's.
    FuelGone,
    /// A different want was staged for one of its channels (a fresher IOU, say).
    Fresher,
    /// The node did not know an input, and Floe shows it spent (or absent).
    InputsSpent(BTreeSet<Input>),
}

/// What happened, for the caller to log or count. Each is reported once.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A new next in line.
    Built {
        id: Hash<32>,
        size: usize,
    },
    Scrapped {
        id: Hash<32>,
        why: Scrap,
    },
    /// The node took next in line.
    Accepted {
        id: Hash<32>,
    },
    /// No room, or no answer: the same tx goes again after `Config::retry`.
    Busy {
        id: Hash<32>,
        message: String,
    },
    /// Valid only later: the same tx goes again then.
    NotYetValid {
        id: Hash<32>,
        wait: Duration,
    },
    /// The node did not know an input: Floe is asked whether it is spent.
    MissingInput {
        id: Hash<32>,
        message: String,
    },
    /// Too big for the node: back to staged, picked again under a smaller limit.
    Oversize {
        id: Hash<32>,
        limit: usize,
    },
    /// The node refused it for a reason building it again would not change. Its work is
    /// dropped (not staged again) and handed back here.
    Refused {
        id: Hash<32>,
        message: String,
        dropped: Batch,
    },
    /// A tx we sent is still in the mempool.
    StillThere {
        id: Hash<32>,
    },
    /// A tx we sent had dropped out of the mempool and went back in.
    Rebroadcast {
        id: Hash<32>,
    },
    /// A tx we sent is out of the mempool and the node will not take it back: it lands only
    /// if a block Floe has not shown yet holds it.
    Orphaned {
        id: Hash<32>,
        message: String,
    },
    /// An orphan did not land: its work goes back to staged.
    Abandoned {
        id: Hash<32>,
    },
    /// Seen on chain at `height`, `depth` blocks under Floe's tip. Once per landing: again
    /// only after a [`RolledBack`](Self::RolledBack). A tx first seen already final reports
    /// this just before its `Final`, so every landing is reported. `footprint` is read off
    /// the tx as sent (signed).
    InBlock {
        id: Hash<32>,
        depth: u64,
        height: u64,
        footprint: Footprint,
    },
    /// The block holding it was rolled back: back to the mempool.
    RolledBack {
        id: Hash<32>,
    },
    Final {
        id: Hash<32>,
    },
    /// Another tx spent `inputs`: its work goes back to staged and the spent utxos leave the
    /// view.
    Dead {
        id: Hash<32>,
        inputs: BTreeSet<Input>,
        forgotten: Forgotten,
    },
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
    /// While a `MissingInput` is checked against Floe: how many looks found an input absent.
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

/// The queue plus everything built from it. See the module doc.
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Lifecycle {
    queue: Queue,
    config: Config,
    /// The size limit picks and builds are held to: `BuildConfig::max_tx_size`, shrunk by a
    /// node size rejection until a tx is accepted. 0: not shrunk.
    #[cfg_attr(feature = "serde", serde(default))]
    limit: usize,
    next: Option<Next>,
    #[cfg_attr(feature = "serde", serde(with = "as_pairs"))]
    sent: BTreeMap<Hash<32>, Sent>,
    /// The wallet's utxos, as last passed to `set_fuel`.
    #[cfg_attr(feature = "serde", serde(skip))]
    fuel: Option<Utxos>,
    #[cfg_attr(feature = "serde", serde(skip))]
    next_observe: Duration,
    #[cfg_attr(feature = "serde", serde(skip))]
    tip: u64,
    /// The last build found nothing to build, and nothing has changed since that could let
    /// one through. Clear: a build is worth trying now.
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

    /// Floe's ledger tip (block height) at the last sighting this lifecycle was shown. 0 until
    /// the first one, and not persisted: a restored lifecycle reads 0 until it next observes.
    pub fn tip(&self) -> u64 {
        self.tip
    }

    pub fn set_config(&mut self, config: Config) {
        self.config = config;
    }

    /// Changes the queue: new wants, opens, utxos, settings. Whatever it does, next in line
    /// is checked against the result (and scrapped if it conflicts) before this returns.
    /// Never pick, build, finalize or roll back through here: those are this type's own.
    pub fn edit<R>(&mut self, f: impl FnOnce(&mut Queue) -> R) -> (R, Vec<Event>) {
        let r = f(&mut self.queue);
        self.idle_build = false;
        let events = self.revalidate();
        (r, events)
    }

    /// The wallet's utxos now. Next in line is scrapped if one of its fuel inputs is gone.
    pub fn set_fuel(&mut self, fuel: Utxos) -> Vec<Event> {
        if self.fuel.as_ref() != Some(&fuel) {
            self.idle_build = false;
        }
        self.fuel = Some(fuel);
        self.revalidate()
    }

    /// Every input (collateral included) a sent tx spends: never fuel for another build, and
    /// never a channel input to step again until that tx resolves.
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

    /// Txs built and not yet final: next in line and everything sent.
    pub fn in_flight(&self) -> usize {
        self.sent.len() + usize::from(self.next.is_some())
    }

    /// Ids of every tx sent and not yet final.
    pub fn sent_ids(&self) -> impl Iterator<Item = Hash<32>> + '_ {
        self.sent.keys().copied()
    }

    /// Nothing built and nothing sent. (Something may still be staged.)
    pub fn is_settled(&self) -> bool {
        self.next.is_none() && self.sent.is_empty()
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

    /// The next tx to submit, if one is due: next in line, built now from what is staged if
    /// there is none and the mempool has room. `bounds` is asked only when building.
    ///
    /// Nothing buildable is `Ok(None)`: nothing staged that can be picked, or no fuel or
    /// collateral free while our own txs hold it (they give it back as they land). A build
    /// that cannot work whatever lands is an error, and what it picked is staged again.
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

    /// Next in line, to sign, while it is not yet signed. Signed once: a scrapped tx is
    /// rebuilt and signed again, a refused one is not.
    pub fn next_unsigned(&mut self) -> Option<&mut Transaction<ReadyForSigning>> {
        self.next.as_mut().filter(|n| !n.signed).map(|n| &mut n.tx)
    }

    /// Next in line now carries its witnesses.
    pub fn signed(&mut self) {
        if let Some(next) = self.next.as_mut() {
            next.signed = true;
        }
    }

    /// Next in line could not be signed: its work goes back to staged.
    pub fn unsign(&mut self) {
        if let Some(next) = self.next.take() {
            self.queue.rollback(next.tx.id());
        }
    }

    /// Sent txs due a presence check (a resubmit).
    pub fn due_rechecks(&self, at: Duration) -> Vec<Hash<32>> {
        self.sent
            .iter()
            .filter(|(_, s)| matches!(s.stage, Stage::Mempool { due } if at >= due))
            .map(|(id, _)| *id)
            .collect()
    }

    /// How the node answered a submit of `id`: next in line's first (or a repeat), or a
    /// sent tx's recheck.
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
                Rejection::NotYetValid { wait } => {
                    self.next_mut().due = at + wait;
                    Event::NotYetValid { id, wait }
                }
                Rejection::MissingInput(_) => {
                    self.next_mut().checking = Some(0);
                    self.next_observe = at;
                    Event::MissingInput { id, message }
                }
                Rejection::Oversize { bytes } => {
                    let attempt = self.limit();
                    let limit = match bytes {
                        Some(o) => back_off(attempt, o.supplied as usize, o.limit as usize),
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
                Rejection::NotYetValid { wait } => {
                    sent.stage = Stage::Mempool { due: at + wait };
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

    /// Something new to watch: look within one poll, sooner if a look is already due for
    /// the rest. (Nothing else watched: an old due time means nothing.)
    fn watch_from(&mut self, at: Duration) {
        let first = self.sent.len() == 1 && self.next.as_ref().is_none_or(|n| n.checking.is_none());
        self.next_observe = if first {
            at + self.config.poll
        } else {
            self.next_observe.min(at + self.config.poll)
        };
    }

    /// Whether Floe should be asked now.
    pub fn observe_due(&self, at: Duration) -> bool {
        let watching =
            !self.sent.is_empty() || self.next.as_ref().is_some_and(|n| n.checking.is_some());
        watching && at >= self.next_observe
    }

    /// The utxos to ask Floe about: every sent tx's inputs and collateral and its output #0
    /// (whose creation height is the tx's block), and next in line's inputs while a missing
    /// input is checked.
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

    /// Floe could not be asked: nothing was learned, ask again after a poll.
    pub fn observe_failed(&mut self, at: Duration) {
        self.next_observe = at + self.config.poll;
    }

    /// What Floe showed about [`watch`](Self::watch)'s utxos.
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
        let seen = |i: &Input| sighting.utxos.get(i).copied();
        let inputs_where = |keep: &dyn Fn(Seen) -> bool| -> BTreeSet<Input> {
            sent.inputs
                .iter()
                .filter(|i| seen(i).is_some_and(keep))
                .cloned()
                .collect()
        };
        let spent_by_us =
            !inputs_where(&|s| matches!(s, Seen::Spent { by, .. } if by == id)).is_empty();
        let spent_by_other = inputs_where(&|s| matches!(s, Seen::Spent { by, .. } if by != id));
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
        if let Some(sent) = self.sent.remove(&id) {
            self.queue.finalize(id);
            // Spent by us: gone from the chain, so gone from the view. Their successors come
            // with the next refresh.
            self.queue.forget_spent(&sent.inputs);
        }
        Event::Final { id }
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
        let seen = |i: &Input| sighting.utxos.get(i).copied();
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

    /// A sent tx something else saw land (a host's own sync): final now.
    pub fn finalize_seen(&mut self, id: Hash<32>) -> Option<Event> {
        self.sent.contains_key(&id).then(|| self.finalize(id))
    }

    /// A build is worth trying now: nothing built, room in the mempool, and something changed
    /// since the last build found nothing (work staged again, a tx resolved, new fuel).
    pub fn wants_build(&self) -> bool {
        self.next.is_none() && self.in_mempool() < self.config.max_in_flight && !self.idle_build
    }

    /// The earliest time something is due, for the caller to sleep until. `None`: nothing is
    /// waiting on time (only new work or a new view can move things).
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
        // Room and nothing built, and something may have changed: build now.
        let build = self.wants_build().then_some(Duration::ZERO);
        next.into_iter()
            .chain(build)
            .chain(rechecks)
            .chain(observe)
            .min()
    }

    /// Checks next in line against the queue and the wallet, scrapping it on a conflict, and
    /// drops staged wants that only repeat one a built tx already carries.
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

    /// Drops every staged want or open identical to one a built tx (next in line or sent)
    /// already carries for the same channel: staging it again would step the channel twice.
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
