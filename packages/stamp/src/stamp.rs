//! Main stamp logic handling.
//!
//! # Pipelining
//!
//! Every request the stamp builds gets a [`Ticket`], and its cost is added to `spent`
//! up front. The caller settles the ticket when the request ends: with the server's
//! reply (`apply_reply_for`, through a dialect's `response_for`), or, if no protocol
//! reply ever came, as unknown ([`Stamp::settle_unknown`]).
//!
//! [`Stamp::try_request`] builds the next request, or says why it must wait
//! ([`Wait`]). The stamp is sync and runtime-agnostic: it only reports "must wait", and
//! the async caller (the reqwest middlewares) does the waiting.
//!
//! - At most `max_in_flight` requests are outstanding.
//! - At most one outstanding request carries an IOU, so IOUs reach the server in the
//!   order they were minted. Every other request is auth-only, against committed runway.
//! - A top-up IOU is minted once `committed < spent + max_in_flight * cost`. If one is
//!   due while another IOU is in flight, the request goes auth-only if the runway covers
//!   it, and otherwise waits for that IOU's reply.
//!
//! **Exposure.** What the provider could claim without having served grows from about one
//! request's cost to about `max_in_flight * max_cost`. That is the price of the window.

use subbit_core::{Duration, Instant};
use subbit_l2_dto::{Catalog as CatalogDto, ChannelStatus, Commit, MacTtl, PopMacTtl, Request};

use crate::catalog::{Catalog, CatalogError, Charge, MissDecision, MissPolicy};
use crate::{Cache, Config, Id, now};

#[derive(Debug, thiserror::Error)]
pub enum ResponseError {
    #[error("iou signature did not verify")]
    BadSignature,
}

/// A misconfigured stamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StampError {
    #[error("max_in_flight must be at least 1")]
    ZeroWindow,
    /// In ById mode every request carries an IOU that doubles as its authorization, and
    /// IOUs must arrive in order, so requests cannot overlap.
    #[error("ById mode cannot pipeline: max_in_flight must be 1, got {0}")]
    ByIdCannotPipeline(usize),
}

/// Why a request cannot be sent yet. Retry once some outstanding request settles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    /// `max_in_flight` requests are already outstanding.
    Capacity,
    /// The runway does not cover this request, and the IOU that would extend it is
    /// still in flight. A second IOU is never sent.
    IouInFlight,
}

/// Names one request the stamp built, until it settles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ticket(u64);

impl Ticket {
    pub fn id(self) -> u64 {
        self.0
    }

    #[cfg(test)]
    pub(crate) fn default_for_test() -> Self {
        Self(u64::MAX)
    }
}

/// Why a [`Stamp::apply_reply`] did not succeed. Each dialect's own `Error`
/// converts from it.
#[derive(Debug)]
pub enum ReplyError {
    /// A success that carried no channel status.
    Decode,
    /// The server rejected the request with this cause.
    Protocol(subbit_l2_dto::Error),
    /// A status in the reply failed verification.
    Core(ResponseError),
}

impl From<ResponseError> for ReplyError {
    fn from(e: ResponseError) -> Self {
        Self::Core(e)
    }
}

/// Behaviour of stamp output
#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Mode {
    /// Standard (default): send bare ByPopMac while committed covers the window;
    /// only mint a fresh Iou (ById) once that runway runs out.
    #[default]
    Standard,
    ById,
}

fn empty_catalog() -> Catalog {
    Catalog::new(CatalogDto {
        resources: Vec::new(),
    })
    .expect("an empty catalog never fails to index")
}

pub struct Stamp {
    id: Id,
    ttl_relative: Duration,
    cache: Cache,
    mode: Mode,
    catalog: Catalog,
    /// How many requests may be outstanding at once. Document exposure at the
    /// module level: about `max_in_flight * max_cost`.
    max_in_flight: usize,
    /// The largest IOU the server is known to hold: what an auth-only request can really
    /// spend against. `committed` runs ahead of it by any IOU still in flight (or rejected),
    /// and requests may reach the server in any order, so a bare request is only sent
    /// against runway the server has confirmed. Not persisted: after a restart it is
    /// taken to be `committed`, and the first status corrects it.
    confirmed: u64,
    /// Charges that settled without a status to match, as `(cost, next_ticket at the
    /// time)`. A later reply's status may predate them (replies arrive in any order), so
    /// its resync adds back those that settled after its own request was sent. Pruned
    /// to what an outstanding ticket can still need. Not persisted: after a restart
    /// every ticket is settled as unknown anyway.
    settled: Vec<(u64, u64)>,
}

impl Stamp {
    pub fn new(id: Id, ttl_relative: Duration) -> Self {
        Self {
            id,
            ttl_relative,
            cache: Cache::new(),
            mode: Mode::default(),
            catalog: empty_catalog(),
            max_in_flight: 1,
            confirmed: 0,
            settled: Vec::new(),
        }
    }

    /// Resume a session from persisted state, after a restart. Requests the cache still
    /// lists as outstanding got no reply in this process, and never will: they are
    /// settled as unknown (see [`Stamp::settle_unknown`]).
    pub fn from_parts(config: Config, cache: Cache) -> Self {
        let mut stamp = Self::resume(config, cache);
        // An IOU that was in flight may never have reached the server: do not spend
        // against runway it was to provide until a status confirms it.
        if stamp.iou_in_flight() {
            stamp.confirmed = 0;
        }
        stamp.abandon_in_flight();
        stamp
    }

    /// As [`Stamp::from_parts`], but keeps outstanding tickets, for a caller that sends
    /// and receives in separate processes (the CLI) and persists the cache between.
    pub fn resume(config: Config, cache: Cache) -> Self {
        let catalog = cache
            .catalog()
            .cloned()
            .map(|dto| Catalog::new(dto).unwrap_or_else(|_| empty_catalog()))
            .unwrap_or_else(empty_catalog);
        let confirmed = cache.committed().unwrap_or(0);
        Self {
            id: Id::from(config.id),
            ttl_relative: config.ttl_relative,
            cache,
            mode: Mode::default(),
            catalog,
            max_in_flight: 1,
            confirmed,
            settled: Vec::new(),
        }
    }

    /// Always send an IOU, never a bare `Pop`/`Mac`. One request in flight at a time.
    ///
    /// # Panics
    /// If `max_in_flight` is already above 1; see [`Stamp::try_by_id`].
    pub fn by_id(self) -> Self {
        self.try_by_id().expect("by_id on a pipelining stamp")
    }

    pub fn try_by_id(mut self) -> Result<Self, StampError> {
        if self.max_in_flight > 1 {
            return Err(StampError::ByIdCannotPipeline(self.max_in_flight));
        }
        self.mode = Mode::ById;
        Ok(self)
    }

    /// How many requests may be outstanding at once (default 1: strictly one at a
    /// time). Standard mode only.
    ///
    /// Committed-but-unspent funds, which the provider could claim without having
    /// served, grow to about `max_in_flight * max_cost`.
    pub fn with_max_in_flight(mut self, max_in_flight: usize) -> Result<Self, StampError> {
        if max_in_flight == 0 {
            return Err(StampError::ZeroWindow);
        }
        if max_in_flight > 1 && self.mode == Mode::ById {
            return Err(StampError::ByIdCannotPipeline(max_in_flight));
        }
        self.max_in_flight = max_in_flight;
        Ok(self)
    }

    pub fn max_in_flight(&self) -> usize {
        self.max_in_flight
    }

    pub fn id(&self) -> &Id {
        &self.id
    }

    pub fn ttl_relative(&self) -> Duration {
        self.ttl_relative
    }

    pub fn cache(&self) -> &Cache {
        &self.cache
    }

    pub fn spent(&self) -> u64 {
        self.cache.spent()
    }

    pub fn committed(&self) -> Option<u64> {
        self.cache.committed()
    }

    /// Declares the server holds an IOU of this amount.
    pub fn set_committed(&mut self, committed: u64) {
        self.cache.set_committed(committed);
        self.confirmed = self.confirmed.max(committed);
    }

    /// Requests built and not yet settled.
    pub fn in_flight(&self) -> usize {
        self.cache.in_flight().len()
    }

    /// Whether an outstanding request carries an IOU.
    pub fn iou_in_flight(&self) -> bool {
        self.cache.in_flight().values().any(|f| f.carries_iou)
    }

    /// Some request ended without a protocol reply and no later status has resynced.
    pub fn needs_resync(&self) -> bool {
        self.cache.needs_resync()
    }

    /// The longest-outstanding ticket. Replies that arrive without a ticket of their own
    /// (a caller that sends one request at a time) settle this one.
    pub fn oldest_ticket(&self) -> Option<Ticket> {
        self.cache.in_flight().keys().next().copied().map(Ticket)
    }

    pub fn catalog(&self) -> Option<&CatalogDto> {
        self.cache.catalog()
    }

    pub fn set_catalog(&mut self, catalog: CatalogDto) -> Result<(), CatalogError> {
        self.catalog = Catalog::new(catalog.clone())?;
        self.cache.set_catalog(catalog);
        Ok(())
    }

    pub fn resolve_charge(
        &mut self,
        path: &str,
        policy: &dyn MissPolicy,
    ) -> Result<Charge, CatalogError> {
        if let Some(cost) = self.catalog.cost(path) {
            return Ok(Charge::Priced(cost));
        }
        Ok(match policy.on_miss(path) {
            MissDecision::Reject => Charge::Reject,
            MissDecision::Unpriced => Charge::Unpriced,
            MissDecision::Once(amount) => Charge::Priced(amount),
            MissDecision::Learn(pattern, info) => {
                let cost = info.cost.quote();
                self.catalog.insert(pattern, info)?;
                Charge::Priced(cost)
            }
        })
    }

    fn now(&self) -> Instant {
        now().unwrap_or(Instant::from_secs(0))
    }

    pub fn auth(&self) -> PopMacTtl {
        match self.cache.mac() {
            Some(mac) => PopMacTtl::Mac(mac.clone()),
            None => PopMacTtl::Pop(self.id.pop(self.now() + self.ttl_relative)),
        }
    }

    // --- settling -------------------------------------------------------------------

    fn prune_settled(&mut self) {
        match self.cache.in_flight().keys().next().copied() {
            // An entry matters to ticket `t` only if its mark is above `t`.
            Some(min) => self.settled.retain(|&(_, mark)| mark > min),
            None => self.settled.clear(),
        }
    }

    fn remember_settled(&mut self, cost: u64) {
        self.settled.push((cost, self.cache.next_ticket()));
    }

    /// What may have reached the server by the time a reply to `ticket` was written, from
    /// other requests: those still outstanding, plus those that settled after `ticket`
    /// was built (so possibly after the server wrote its status).
    fn others_bound(&self, ticket: Option<Ticket>) -> u64 {
        let outstanding: u64 = self
            .cache
            .in_flight()
            .iter()
            .filter(|(id, _)| Some(**id) != ticket.map(|t| t.0))
            .map(|(_, f)| f.cost)
            .sum();
        let settled: u64 = match ticket {
            Some(t) => self
                .settled
                .iter()
                .filter(|&&(_, mark)| mark > t.0)
                .map(|&(c, _)| c)
                .sum(),
            None => 0,
        };
        outstanding.saturating_add(settled)
    }

    /// A request that ended with no protocol reply: a transport error, a timeout, a
    /// dropped future, a reply that did not decode, or a process that died with it
    /// outstanding. The server may or may not have charged it, so `spent` is left alone
    /// (the safe side: it only enlarges the next IOU) and the stamp is marked for a
    /// resync, which the next reply carrying the server's status does. If the request
    /// carried an IOU, the IOU gate is released with the ticket. Settling a ticket
    /// twice, or one that is not outstanding, does nothing.
    pub fn settle_unknown(&mut self, ticket: Ticket) {
        let Some(f) = self.cache.close_ticket(ticket.0) else {
            return;
        };
        self.remember_settled(f.cost);
        self.cache.set_needs_resync(true);
        self.prune_settled();
    }

    /// Settle every outstanding ticket as unknown.
    pub fn abandon_in_flight(&mut self) {
        let tickets: Vec<u64> = self.cache.in_flight().keys().copied().collect();
        for t in tickets {
            self.settle_unknown(Ticket(t));
        }
    }

    /// A request the server answered with a failure: hands its cost back. `committed` is
    /// left alone, because the IOU that went out may have reached the server, so the next
    /// one must still be newer than it: with an unchanged cost, `committed + 1`.
    pub(crate) fn settle_refused(&mut self, ticket: Option<Ticket>) {
        let Some(ticket) = ticket else { return };
        if let Some(f) = self.cache.close_ticket(ticket.0) {
            self.cache.set_spent(self.spent().saturating_sub(f.cost));
        }
        self.prune_settled();
    }

    fn settle_served(&mut self, ticket: Option<Ticket>) {
        let Some(ticket) = ticket else { return };
        if let Some(f) = self.cache.close_ticket(ticket.0) {
            self.remember_settled(f.cost);
        }
        self.prune_settled();
    }

    // --- building -------------------------------------------------------------------

    /// Mints an `Iou` covering the window (see `top_up_span`) on top
    /// of what's already spent, committing/spending `cost` of it eagerly (see
    /// `apply_status`'s own doc comment on why that's safe).
    ///
    /// The `Iou` doubles as the request's authorization (`ById` carries
    /// no `Pop`/`Mac`), so it must be *strictly newer* than the one the
    /// server already holds or it's an `OldIou` reject. Whenever what's
    /// already committed covers the amount (a resync off a server
    /// status can leave `spent` well below `committed`), the amount is
    /// bumped to `committed + 1` instead: one lovelace over-commit buys
    /// a fresh signature, and the runway it covers is still consumed by
    /// `spent` as normal.
    fn issue_by_id(&mut self, cost: u64) -> (Ticket, Request) {
        let required = self.spent().saturating_add(self.top_up_span(cost));
        let committed = self.committed().unwrap_or(0);
        let amount = if required > committed {
            required
        } else {
            committed + 1
        };
        let iou = self.id.iou(amount);
        self.cache.set_committed(amount);
        self.cache.set_spent(self.spent() + cost);
        let ticket = Ticket(self.cache.open_ticket(cost, true));
        let request = Request::ById {
            channel_id: self.id.channel_id(),
            commit: Commit::Iou(iou),
        };
        (ticket, request)
    }

    /// New iou not required
    fn issue_auth_only(&mut self, cost: u64) -> (Ticket, Request) {
        self.cache.set_spent(self.spent() + cost);
        let ticket = Ticket(self.cache.open_ticket(cost, false));
        let request = Request::ByPopMac {
            auth: self.auth(),
            commit: None,
        };
        (ticket, request)
    }

    /// What a top-up commits on top of `spent`: this request, plus runway for the rest of
    /// the window with slack to spare. A top-up is due once less than `window * cost` is
    /// left, so committing only that would make every request mint: with `3 * (window
    /// - 1)` extra requests of runway, one IOU serves a few windows. At a window of 1 this
    /// is just `cost`. Exposure is about `(3 * window - 2) * max_cost`.
    fn top_up_span(&self, cost: u64) -> u64 {
        let extra = 3 * (self.window() - 1);
        cost.saturating_mul(1 + extra)
    }

    /// The runway, in requests of the same cost, a top-up keeps ahead.
    fn window(&self) -> u64 {
        match self.mode {
            Mode::ById => 1,
            Mode::Standard => self.max_in_flight as u64,
        }
    }

    /// While some request ended with no reply, the server's `spent` is unknown: one
    /// request at a time until a status settles it.
    fn capacity(&self) -> usize {
        if self.mode == Mode::ById || self.needs_resync() {
            1
        } else {
            self.max_in_flight
        }
    }

    /// Builds the next request, charging `cost` to `spent` under a new [`Ticket`], or
    /// says why it must wait for an outstanding request to settle first. Never returns
    /// `Wait` while nothing is outstanding.
    pub fn try_request(&mut self, cost: u64) -> Result<(Ticket, Request), Wait> {
        if self.in_flight() >= self.capacity() {
            return Err(Wait::Capacity);
        }
        if self.mode == Mode::ById {
            return Ok(self.issue_by_id(cost));
        }
        let spent = self.spent();
        let committed = self.committed().unwrap_or(0);
        // A bare request spends against what the server has confirmed, not against an
        // IOU still on its way: it may reach the server first.
        let covered = self.confirmed >= spent.saturating_add(cost);
        let top_up_due = committed < spent.saturating_add(cost.saturating_mul(self.window()));
        if !self.iou_in_flight() && (top_up_due || !covered) {
            Ok(self.issue_by_id(cost))
        } else if covered {
            Ok(self.issue_auth_only(cost))
        } else {
            Err(Wait::IouInFlight)
        }
    }

    /// For a caller that sends one request at a time (the CLI, wasm): whatever is still
    /// outstanding got no reply and is settled as unknown, so this never waits.
    pub fn next_request_sequential(&mut self, cost: u64) -> (Ticket, Request) {
        self.abandon_in_flight();
        self.try_request(cost)
            .expect("nothing outstanding, so nothing to wait for")
    }

    pub fn by_id_request(&mut self, cost: u64) -> Request {
        self.issue_by_id(cost).1
    }

    pub(crate) fn next_request(&mut self, cost: u64) -> Request {
        self.next_request_sequential(cost).1
    }

    // --- replies --------------------------------------------------------------------

    #[cfg(test)]
    /// As [`Stamp::apply_reply_for`], settling the oldest outstanding ticket: for a caller
    /// that sends one request at a time.
    pub(crate) fn apply_reply(&mut self, reply: subbit_l2_dto::Response) -> Result<(), ReplyError> {
        let ticket = self.oldest_ticket();
        self.apply_reply_for(ticket, reply)
    }

    /// The one place a server's reply changes this stamp, whichever dialect
    /// carried it: dialects only decode their wire into a neutral
    /// `Response`, then call this. `ticket` is the request the reply answers (`None` if
    /// there is none, e.g. a first contact that carried no payment).
    ///
    /// A success must carry the channel's status. A failure may too (gate
    /// attaches one whenever there is a real, backed channel behind the
    /// error): it is adopted the same way, so the next attempt is sized off
    /// the server's truth instead of repeating a stale amount.
    /// `apply_status` verifies the iou's signature and only ever moves
    /// `committed` forward. `InvalidAuth` also drops the cached mac.
    pub(crate) fn apply_reply_for(
        &mut self,
        ticket: Option<Ticket>,
        reply: subbit_l2_dto::Response,
    ) -> Result<(), ReplyError> {
        let subbit_l2_dto::Status { channel, mac } = reply.status;
        let others = self.others_bound(ticket);
        if reply.success {
            // Served: the charge stands.
            self.settle_served(ticket);
            let Some(status) = channel else {
                // Served, but no status to resync from.
                self.cache.set_needs_resync(true);
                return Err(ReplyError::Decode);
            };
            return Ok(self.apply_status_with(status, mac, others)?);
        }
        // Not served: hand the charge back before any status resyncs `spent` outright.
        self.settle_refused(ticket);
        let err = reply.error.unwrap_or(subbit_l2_dto::Error::Other);
        if err == subbit_l2_dto::Error::InvalidAuth {
            self.clear_mac();
        }
        if let Some(status) = channel {
            self.apply_status_with(status, mac, others)?;
        }
        Err(ReplyError::Protocol(err))
    }

    #[cfg(test)]
    pub(crate) fn apply_status(
        &mut self,
        status: ChannelStatus,
        mac: Option<MacTtl>,
    ) -> Result<(), ResponseError> {
        let others = self.others_bound(None);
        self.apply_status_with(status, mac, others)
    }

    /// As [`Stamp::apply_status`], for a status that came on the reply to `ticket`.
    pub(crate) fn apply_status_for(
        &mut self,
        ticket: Option<Ticket>,
        status: ChannelStatus,
        mac: Option<MacTtl>,
    ) -> Result<(), ResponseError> {
        let others = self.others_bound(ticket);
        self.apply_status_with(status, mac, others)
    }

    /// Adopts a server status: `committed` moves forward only, and `spent` is set to the
    /// server's own `spent` plus `others`, what other requests may have added that the
    /// status does not show yet. That is an upper bound: it only ever enlarges an IOU.
    fn apply_status_with(
        &mut self,
        status: ChannelStatus,
        mac: Option<MacTtl>,
        others: u64,
    ) -> Result<(), ResponseError> {
        let current = self.cache.committed().unwrap_or(0);
        let amount = status.iou.amount();
        let is_new = amount > current;
        if is_new && !self.id.verify_iou(&status.iou) {
            return Err(ResponseError::BadSignature);
        }
        if is_new {
            self.cache.set_committed(amount);
        }
        self.confirmed = self.confirmed.max(amount);
        if let Some(spendable) = status.spendable {
            // The server's own `spent`: the IOU it holds, less what it says is spendable.
            // Not our `committed`, which runs ahead by any IOU the server has not accepted.
            self.cache
                .set_spent(amount.saturating_sub(spendable).saturating_add(others));
            self.cache.set_needs_resync(false);
        }
        if let Some(mac) = mac {
            self.cache.set_mac(mac);
        }
        Ok(())
    }

    pub(crate) fn clear_mac(&mut self) {
        self.cache.clear_mac();
    }
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::SigningKey;
    use subbit_core::{MacSig, Tag, VerifyingKey};
    use subbit_l2_dto::KeyTagTtl;

    use super::*;
    use crate::Id;

    fn id(seed: u8) -> Id {
        Id::new(
            SigningKey::from_bytes(&[seed; 32]),
            Tag::from(b"t".to_vec()),
        )
    }

    fn status_for(id: &Id, amount: u64, spendable: Option<u64>) -> ChannelStatus {
        ChannelStatus {
            iou: id.iou(amount),
            spendable,
            uncommitted: None,
        }
    }

    fn mac_ttl() -> MacTtl {
        MacTtl {
            body: KeyTagTtl {
                key: VerifyingKey::from([9u8; 32]),
                tag: Tag::from(b"t".to_vec()),
                expires_at: Instant::from_secs(60),
            },
            sig: MacSig::from([0u8; 20]),
        }
    }

    #[test]
    fn next_request_sends_an_iou_when_nothing_is_committed_yet() {
        let mut stamp = Stamp::new(id(1), Duration::from_secs(60));
        let payload = stamp.next_request(50);
        match payload {
            Request::ById {
                commit: Commit::Iou(iou),
                ..
            } => assert_eq!(iou.amount(), 50),
            other => panic!("expected ById Iou, got {other:?}"),
        }
        assert_eq!(stamp.spent(), 50);
    }

    #[test]
    fn next_request_sends_pop_once_committed_already_covers_the_cost() {
        let mut stamp = Stamp::new(id(1), Duration::from_secs(60));
        stamp.set_committed(1_000);
        let payload = stamp.next_request(100);
        assert!(matches!(payload, Request::ByPopMac { commit: None, .. }));
        assert_eq!(stamp.spent(), 100);
    }

    #[test]
    fn next_request_requests_a_fresh_iou_once_committed_is_exhausted() {
        let mut stamp = Stamp::new(id(1), Duration::from_secs(60));
        stamp.set_committed(100);
        let first = stamp.next_request(60);
        assert!(matches!(first, Request::ByPopMac { commit: None, .. }));
        let second = stamp.next_request(60);
        match second {
            Request::ById {
                commit: Commit::Iou(iou),
                ..
            } => assert_eq!(iou.amount(), 120),
            other => panic!("expected ById Iou, got {other:?}"),
        }
    }

    /// The loop `canary` hit live (`plan-canary-l2-oldiou-backoff.md`,
    /// 2026-11-12): a resync leaves `spent < committed`, and the next
    /// `ById` mint of `spent + cost` lands exactly on `committed`, which
    /// the server rejects as `OldIou` -- forever, since the rejection's
    /// status resyncs `spent` to the same place again.
    #[test]
    fn by_id_mints_a_strictly_newer_iou_when_committed_already_covers_the_cost() {
        let mut stamp = Stamp::new(id(1), Duration::from_secs(60)).by_id();
        // Server holds 200, of which 100 is spent.
        let status = status_for(stamp.id(), 200, Some(100));
        stamp.apply_status(status, None).unwrap();
        assert_eq!(stamp.spent(), 100);
        let payload = stamp.next_request(100);
        match payload {
            Request::ById {
                commit: Commit::Iou(iou),
                ..
            } => assert_eq!(iou.amount(), 201),
            other => panic!("expected ById Iou, got {other:?}"),
        }
        assert_eq!(stamp.committed(), Some(201));
        // The runway is consumed, not re-minted: spent tracks cost.
        assert_eq!(stamp.spent(), 200);
        // Once the runway is gone, the mint is sized by spent + cost again.
        match stamp.next_request(100) {
            Request::ById {
                commit: Commit::Iou(iou),
                ..
            } => assert_eq!(iou.amount(), 300),
            other => panic!("expected ById Iou, got {other:?}"),
        }
        assert_eq!(stamp.spent(), 300);
    }

    #[test]
    fn apply_status_rejects_a_signature_from_a_different_key() {
        let mut stamp = Stamp::new(id(1), Duration::from_secs(60));
        let bad_status = status_for(&id(2), 100, Some(100));
        let err = stamp.apply_status(bad_status, None).unwrap_err();
        assert!(matches!(err, ResponseError::BadSignature));
        assert_eq!(stamp.committed(), None);
    }

    #[test]
    fn apply_status_commits_amount_spendable_and_mac() {
        let mut stamp = Stamp::new(id(1), Duration::from_secs(60));
        let status = status_for(stamp.id(), 7_000, Some(3_000));
        stamp.apply_status(status, Some(mac_ttl())).unwrap();
        assert_eq!(stamp.committed(), Some(7_000));
        assert!(matches!(stamp.auth(), PopMacTtl::Mac(_)));
    }

    #[test]
    fn auth_uses_pop_until_a_mac_is_cached() {
        let mut stamp = Stamp::new(id(1), Duration::from_secs(60));
        assert!(matches!(stamp.auth(), PopMacTtl::Pop(_)));
        let status = status_for(stamp.id(), 100, Some(100));
        stamp.apply_status(status, Some(mac_ttl())).unwrap();
        assert!(matches!(stamp.auth(), PopMacTtl::Mac(_)));
    }

    #[test]
    fn clear_mac_falls_back_to_pop() {
        let mut stamp = Stamp::new(id(1), Duration::from_secs(60));
        let status = status_for(stamp.id(), 100, Some(100));
        stamp.apply_status(status, Some(mac_ttl())).unwrap();
        assert!(matches!(stamp.auth(), PopMacTtl::Mac(_)));
        stamp.clear_mac();
        assert!(matches!(stamp.auth(), PopMacTtl::Pop(_)));
    }

    fn failure(
        error: subbit_l2_dto::Error,
        channel: Option<ChannelStatus>,
    ) -> subbit_l2_dto::Response {
        subbit_l2_dto::Response {
            success: false,
            error: Some(error),
            status: subbit_l2_dto::Status { channel, mac: None },
        }
    }

    /// A rejected request's IOU went out, so `committed` stands; the request was not
    /// served, so `spent` does not. With the cost unchanged, the next IOU is only newer
    /// by the one lovelace it takes to be newer, not by another full cost.
    #[test]
    fn a_rejected_request_is_committed_but_not_spent() {
        let mut stamp = Stamp::new(id(1), Duration::from_secs(60)).by_id();
        stamp.by_id_request(30);
        assert_eq!((stamp.committed(), stamp.spent()), (Some(30), 30));

        let err = stamp.apply_reply(failure(subbit_l2_dto::Error::NoChannel, None));
        assert!(matches!(
            err,
            Err(ReplyError::Protocol(subbit_l2_dto::Error::NoChannel))
        ));
        assert_eq!((stamp.committed(), stamp.spent()), (Some(30), 0));

        stamp.by_id_request(30);
        assert_eq!((stamp.committed(), stamp.spent()), (Some(31), 30));
        // And again: a run of rejections grows `committed` by one each, not by the cost.
        stamp
            .apply_reply(failure(subbit_l2_dto::Error::NoChannel, None))
            .unwrap_err();
        stamp.by_id_request(30);
        assert_eq!((stamp.committed(), stamp.spent()), (Some(32), 30));
    }

    #[test]
    fn a_served_request_keeps_its_charge() {
        let mut stamp = Stamp::new(id(1), Duration::from_secs(60)).by_id();
        stamp.by_id_request(30);
        let ok = subbit_l2_dto::Response {
            success: true,
            error: None,
            status: subbit_l2_dto::Status {
                channel: Some(status_for(&id(1), 30, None)),
                mac: None,
            },
        };
        stamp.apply_reply(ok).unwrap();
        assert_eq!((stamp.committed(), stamp.spent()), (Some(30), 30));
        // Nothing left to hand back if a later reply fails without a request of its own.
        assert!(stamp.cache().in_flight().is_empty());
    }

    /// A failure that carries the server's status still resyncs `spent` outright; the
    /// handed-back charge must not be taken off a second time.
    #[test]
    fn a_rejection_with_a_status_resyncs_spent_from_the_server() {
        let mut stamp = Stamp::new(id(1), Duration::from_secs(60)).by_id();
        stamp.by_id_request(30);
        stamp
            .apply_reply(failure(
                subbit_l2_dto::Error::InsufficientFunds,
                Some(status_for(&id(1), 100, Some(40))),
            ))
            .unwrap_err();
        assert_eq!((stamp.committed(), stamp.spent()), (Some(100), 60));
    }

    /// `spendable` is the server's `committed - spent`, so `spent` is derived from the IOU
    /// the server holds, not from our own `committed`, which is ahead of it by any IOU the
    /// server rejected.
    #[test]
    fn spent_is_resynced_from_the_servers_iou_not_our_own_committed() {
        let mut stamp = Stamp::new(id(1), Duration::from_secs(60)).by_id();
        stamp.set_committed(100); // an IOU of 100 went out and was rejected
        stamp
            .apply_status(status_for(&id(1), 70, Some(20)), None)
            .unwrap();
        // The server holds 70 with 20 spendable: it has spent 50.
        assert_eq!((stamp.committed(), stamp.spent()), (Some(100), 50));
    }

    #[test]
    fn a_resync_saturates_rather_than_underflowing() {
        let mut stamp = Stamp::new(id(1), Duration::from_secs(60)).by_id();
        stamp
            .apply_status(status_for(&id(1), 100, Some(300)), None)
            .unwrap();
        assert_eq!(stamp.spent(), 0);
    }
}
