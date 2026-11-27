use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use http::HeaderMap;
use subbit_core::Iou;
use subbit_l2_dto::{
    ChannelStatus, Commit, Cost, Error, KeyTagTtl, MacTtl, PopMacTtl, Request, Terms,
};

use crate::{
    Backing, Channel, ChannelSummary, Config, Db, Keytag, Metrics,
    catalog::{self, ResourceInfo},
    channel,
    channel_ops::{
        IouSpend, apply_backing, apply_index_decision, apply_iou_and_spend, apply_refund,
    },
    crypto::mac,
    db,
    dialect::{Dialect, Quote},
    index_output,
    metrics::{Kind, Verb},
    mutual::{self, MutualError, MutualService},
    now,
    wire::Wire,
};

impl From<channel::Error> for Error {
    fn from(value: channel::Error) -> Self {
        match value {
            channel::Error::Other => Self::Other,
            channel::Error::Inactive => Self::Inactive,
            channel::Error::OldIou => Self::OldIou,
            channel::Error::InvalidIou => Self::InvalidIou,
            channel::Error::NoBacking => Self::NoChannel,
            channel::Error::InsufficientFunds => Self::InsufficientFunds,
        }
    }
}

/// The one place a backend failure becomes the wire's opaque `Other`,
/// so the one place its text is logged.
impl From<db::Error> for Error {
    fn from(value: db::Error) -> Self {
        match value {
            db::Error::Backend(e) => {
                tracing::error!(error = %e, "db backend error");
                Self::Other
            }
            db::Error::NotFound => Self::NoChannel,
            db::Error::Channel(error) => error.into(),
        }
    }
}

/// How one spend/refund ended. Drives the span fields, the metrics
/// slot (`metrics::Kind`), and the response, from one classification.
pub(crate) enum Outcome {
    Ok(Wire),
    /// No configured dialect recognised the headers.
    Challenge(Wire),
    /// A dialect recognised its header but could not parse it.
    Decode(Wire),
    /// Business-logic refusal: the client's fault.
    Rejected(Error, Wire),
    /// `Error::Other`: a backend failure, our fault.
    Failed(Wire),
}

impl Outcome {
    fn wire(&self) -> &Wire {
        match self {
            Outcome::Ok(w)
            | Outcome::Challenge(w)
            | Outcome::Decode(w)
            | Outcome::Rejected(_, w)
            | Outcome::Failed(w) => w,
        }
    }

    fn into_wire(self) -> Wire {
        match self {
            Outcome::Ok(w)
            | Outcome::Challenge(w)
            | Outcome::Decode(w)
            | Outcome::Rejected(_, w)
            | Outcome::Failed(w) => w,
        }
    }
}

impl From<MutualError> for Error {
    fn from(value: MutualError) -> Self {
        match value {
            MutualError::NotSupported => Self::MutualNotSupported,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FromConfigError {
    #[error(transparent)]
    Db(#[from] db::Error),
    #[error(transparent)]
    Catalog(#[from] catalog::Error),
}

pub struct Ctx {
    /// Db connector
    db: Arc<Db>,
    /// Mac secret
    mac: Arc<mac::Mac>,
    /// Cost + resource info, by path
    catalog: Arc<catalog::Catalog>,
    /// Provider Terms
    terms: Arc<Terms>,
    /// Mutual service: validate, complete, and submit mutual txs
    mutual: Arc<dyn MutualService>,
    /// Configured wire dialects, priority order: the first one that
    /// recognizes a request's headers handles it, and the first one
    /// overall speaks for the fallback "payment required" when none
    /// do. See `Self::handle_spend`/`Self::handle_refund`.
    dialects: Vec<Arc<dyn Dialect>>,
    /// This provider's own public URL, if configured. See
    /// `Self::resource_url`.
    public_base_url: Option<String>,
    /// See `Config::finality_depth`'s own doc.
    finality_depth: u64,
    metrics: Arc<Metrics>,
    /// `Some` when this gate is fed by the index pull loop
    /// (`Config::index`): spends and refunds are then refused unless
    /// the index was applied within this long and nothing halted it.
    /// `None`: no index source, nothing to wait for (the naive
    /// `/v1/a/backings` push route).
    index_max_staleness: Option<Duration>,
    /// Set by the pull loop when the index cannot be trusted right now
    /// (its `retained_depth` is below `finality_depth`).
    index_halted: AtomicBool,
}

impl Ctx {
    pub fn from_config(config: Config) -> Result<Self, FromConfigError> {
        let mac = Arc::new(mac::Mac::new(config.mac_key));
        let db = Arc::new(Db::open(config.db)?);
        let catalog = Arc::new(catalog::Catalog::new(config.terms.catalog.clone())?);
        let terms = Arc::new(config.terms);
        // No `MutualService` implementation exists yet, see
        // `mutual::Unsupported`'s own doc comment.
        let mutual: Arc<dyn MutualService> = Arc::new(mutual::Unsupported);
        let dialects = Self::configured_dialects(config.dialects);
        let index_source = config.index.is_some();
        let max_staleness = config.health.max_index_staleness;

        // `config.limiter` isn't consumed yet: no `Limiter` is built
        // here, and `default_channel` below never seeds a channel's
        // `Bucket` from it, so rate limiting is defined but inert.

        let ctx = Self::new(
            db,
            mac,
            catalog,
            terms,
            mutual,
            dialects,
            config.public_base_url,
            config.finality_depth,
        );
        Ok(if index_source {
            ctx.with_index_source(max_staleness)
        } else {
            ctx
        })
    }

    /// x402 first (it wins when both headers are present, and it's
    /// the one with a real discovery/challenge shape to fall back to),
    /// then vanilla; either or both may be disabled at build time (the
    /// Cargo feature) or run time (`config.dialects`).
    fn configured_dialects(dialects: crate::config::Dialects) -> Vec<Arc<dyn Dialect>> {
        let mut out: Vec<Arc<dyn Dialect>> = Vec::new();
        #[cfg(feature = "x402")]
        if dialects.x402 {
            out.push(Arc::new(crate::dialect::x402::X402));
        }
        #[cfg(feature = "vanilla")]
        if dialects.vanilla {
            out.push(Arc::new(crate::dialect::vanilla::Vanilla));
        }
        out
    }

    pub fn terms(&self) -> &Terms {
        &self.terms
    }

    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    /// `GET /metrics` body. See `Metrics::render` for what is cheap and
    /// what scans.
    pub fn render_metrics(&self, channel_scan_interval: Duration) -> String {
        let dialects: Vec<&str> = self.dialects.iter().map(|d| d.name()).collect();
        self.metrics
            .render(&self.db, &dialects, channel_scan_interval)
    }

    /// `GET /health/ready`: O(1), no db access.
    pub fn ready(&self, max_index_staleness: Duration) -> Result<(), String> {
        if self.index_halted.load(Ordering::Relaxed) {
            return Err("index: retained depth below finality depth".to_string());
        }
        self.metrics
            .index_applied
            .check("index applied", max_index_staleness)
    }

    // A plain field-for-field constructor (`from_config` is the real
    // entry point; this exists for tests/benches that need to swap in
    // a custom catalog/terms/dialects) -- no behavior to split out of,
    // so a builder would just move the same list of fields elsewhere.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: Arc<Db>,
        mac: Arc<mac::Mac>,
        catalog: Arc<catalog::Catalog>,
        terms: Arc<Terms>,
        mutual: Arc<dyn MutualService>,
        dialects: Vec<Arc<dyn Dialect>>,
        public_base_url: Option<String>,
        finality_depth: u64,
    ) -> Self {
        Self {
            db,
            mac,
            catalog,
            terms,
            mutual,
            dialects,
            public_base_url,
            finality_depth,
            metrics: Arc::new(Metrics::default()),
            index_max_staleness: None,
            index_halted: AtomicBool::new(false),
        }
    }

    /// Mark this gate as fed by an index source: from now on it only
    /// serves while `Self::serving` holds.
    pub fn with_index_source(mut self, max_staleness: Duration) -> Self {
        self.index_max_staleness = Some(max_staleness);
        self
    }

    /// The pull loop's verdict on whether the index can be trusted
    /// (`true` = halt serving).
    pub fn set_index_halted(&self, halted: bool) {
        self.index_halted.store(halted, Ordering::Relaxed);
    }

    /// May this gate serve spends right now? Always, without an index
    /// source. With one: not while halted, not before the first applied
    /// sync, not once the last one is older than `max_index_staleness`.
    fn serving(&self) -> Result<(), String> {
        let Some(max) = self.index_max_staleness else {
            return Ok(());
        };
        self.ready(max)
    }

    /// The HTTP boundary's one entry point for a spend: select a
    /// dialect from `headers` (falling back to the first configured
    /// one's "payment required" when none recognize it), decode its
    /// payload, resolve `url`'s cost off the catalog, and apply it.
    /// Everything past header-selection is dialect-agnostic business
    /// logic; `app.rs` does nothing but call this and translate the
    /// `Wire` it returns into a real HTTP response.
    ///
    /// The span is `debug`: under the default `info` filter it costs
    /// one atomic load per call. At `debug`, one line per request with
    /// url, status, outcome and reason.
    #[tracing::instrument(
        level = "debug",
        skip_all,
        fields(method = "spend", url, status, outcome, reason)
    )]
    pub fn handle_spend(&self, headers: &HeaderMap, url: &str) -> Wire {
        let outcome = self.spend_outcome(headers, url);
        self.finish(Verb::Spend, url, outcome)
    }

    fn spend_outcome(&self, headers: &HeaderMap, url: &str) -> Outcome {
        if let Err(reason) = self.serving() {
            return Self::not_serving(reason);
        }
        let Some(dialect) = self.dialect_for(headers) else {
            return Outcome::Challenge(self.fallback_challenge(url));
        };
        let quote = self.quote(url);
        let payload = match dialect.decode(headers, quote.clone()) {
            Ok(payload) => payload,
            Err(wire) => return Outcome::Decode(wire),
        };
        match self.handle_payload(&payload, quote.cost) {
            Ok((status, mac)) => {
                let keytag = Self::keytag_of(&payload);
                let wire = dialect.spend_ok(quote, &keytag, status.clone(), mac);
                let reconcile = !matches!(self.resource_info(url).cost, Cost::ByRequest(_));
                Outcome::Ok(crate::wire::with_spent(
                    wire, &keytag, &status, reconcile, headers,
                ))
            }
            Err(err) => self.dialect_error(dialect, err, quote, &payload),
        }
    }

    /// 503: the index source is not trustworthy right now, so no
    /// backing can be vouched for.
    fn not_serving(reason: String) -> Outcome {
        tracing::warn!(%reason, "refusing request: index not serving");
        Outcome::Failed(Wire::text(
            http::StatusCode::SERVICE_UNAVAILABLE,
            format!("index unavailable: {reason}"),
        ))
    }

    /// Record `outcome` on the current span and the metrics, then hand
    /// back its wire. Shared tail of `handle_spend`/`handle_refund`.
    fn finish(&self, verb: Verb, url: &str, outcome: Outcome) -> Wire {
        let kind = Kind::of(&outcome);
        self.metrics.request(verb, kind);
        let span = tracing::Span::current();
        span.record("url", url);
        span.record("status", outcome.wire().status.as_u16());
        span.record("outcome", kind.outcome());
        span.record("reason", kind.reason());
        tracing::debug!("handled");
        outcome.into_wire()
    }

    /// The HTTP boundary's one entry point for a refund: same dialect
    /// selection as `Self::handle_spend`, then resolve how much of the
    /// quote `url` already charged is actually owed back (off the
    /// catalog again, since a spend's exact cost is never recorded, see
    /// `Self::refund_amount`'s own doc comment) and give it back.
    /// Takes the same `headers` `Self::handle_spend` does, not a fixed
    /// set of pre-extracted fields: whatever a cost model needs to
    /// settle up (today, `ByEgress`'s `Content-Length` or `ByClaim`'s
    /// own claim header) is read straight off them, by `Catalog`
    /// itself (`Catalog::actual_cost`), so a future cost model needing
    /// yet another header never has to change this signature.
    #[tracing::instrument(
        level = "debug",
        skip_all,
        fields(method = "refund", url, status, outcome, reason)
    )]
    pub fn handle_refund(&self, headers: &HeaderMap, url: &str) -> Wire {
        let outcome = self.refund_outcome(headers, url);
        self.finish(Verb::Refund, url, outcome)
    }

    fn refund_outcome(&self, headers: &HeaderMap, url: &str) -> Outcome {
        if let Err(reason) = self.serving() {
            return Self::not_serving(reason);
        }
        let Some(dialect) = self.dialect_for(headers) else {
            return Outcome::Challenge(self.fallback_challenge(url));
        };
        let quote = self.quote(url);
        let payload = match dialect.decode(headers, quote.clone()) {
            Ok(payload) => payload,
            Err(wire) => return Outcome::Decode(wire),
        };
        let amount = self.refund_amount(url, headers);
        let keytag = Self::keytag_of(&payload);
        match self.refund(&keytag, amount) {
            Ok(status) => Outcome::Ok(dialect.refund_ok(quote, &keytag, status)),
            Err(err) => self.dialect_error(dialect, err, quote, &payload),
        }
    }

    fn dialect_for(&self, headers: &HeaderMap) -> Option<&Arc<dyn Dialect>> {
        let (i, dialect) = self
            .dialects
            .iter()
            .enumerate()
            .find(|(_, d)| d.recognizes(headers))?;
        self.metrics.dialect(i);
        Some(dialect)
    }

    fn fallback_challenge(&self, url: &str) -> Wire {
        match self.dialects.first() {
            Some(dialect) => dialect.challenge(self.quote(url)),
            None => Wire::no_supported_dialect(),
        }
    }

    /// `current` (the channel's standing right now) is looked up whenever
    /// `err` still has a real, backed channel behind it to report on --
    /// `NoChannel` (no channel at all) and `Inactive` (channel closed, not
    /// backed any more) don't, so there's nothing to look up; `Other` is
    /// too ambiguous to assume one either. Everything else (`OldIou`,
    /// `InvalidIou`, `OldAuth`, `InvalidAuth`, `NoIou`, `InsufficientFunds`,
    /// `RateLimited`, `MutualNotSupported`) does, and the client needs
    /// exactly this to resync instead of repeating the same now-stale
    /// amount forever (see `subbit-stamp`'s own `apply_status` callers).
    fn dialect_error(
        &self,
        dialect: &Arc<dyn Dialect>,
        err: Error,
        quote: Quote<'_>,
        payload: &Request,
    ) -> Outcome {
        let current = (!matches!(err, Error::NoChannel | Error::Inactive | Error::Other))
            .then(|| self.status(&Self::keytag_of(payload)).ok())
            .flatten();
        if let Some(current) = &current {
            tracing::debug!(
                current_amount = current.iou.amount(),
                "corrective status attached"
            );
        }
        let wire = dialect.error(err, quote, current);
        match err {
            Error::Other => Outcome::Failed(wire),
            err => Outcome::Rejected(err, wire),
        }
    }

    /// `url`'s catalog/terms data, bundled once for a `Dialect` to
    /// read from rather than passed as several loose parameters (see
    /// `Quote`'s own doc comment).
    fn quote<'a>(&'a self, url: &'a str) -> Quote<'a> {
        Quote {
            resource_url: self.resource_url(url),
            cost: self.cost(url),
            terms: &self.terms,
            resource: self.resource_info(url),
        }
    }

    /// `url` the way x402's own `resource` field wants it: prefixed
    /// with this provider's `public_base_url` into a fully qualified
    /// URL when one is configured, the bare local path otherwise (not
    /// spec-compliant, but still the only identifier available).
    fn resource_url(&self, url: &str) -> String {
        match &self.public_base_url {
            Some(base) => format!("{}{url}", base.trim_end_matches('/')),
            None => url.to_string(),
        }
    }

    /// The per-resource info a dialect needs beyond cost itself
    /// (x402's `description`/`mimeType`/`maxTimeoutSeconds`). Panics
    /// if `url` matches nothing in the catalog at all: every
    /// provider-configured `Catalog` is expected to register a
    /// catch-all (`"/{*rest}"`) for blanket coverage (see `Catalog`'s
    /// own doc comment) -- an unmatched `url` here means either a
    /// provider config that genuinely forgot one, or a route this
    /// server serves but never published pricing for, both startup-
    /// time configuration mistakes rather than a per-request failure
    /// mode worth a wire-level error of their own.
    pub(crate) fn resource_info(&self, url: &str) -> ResourceInfo {
        Self::require_catalog(url, self.catalog.resolve(url).cloned())
    }

    /// Unwraps a catalog lookup for `url`, panicking with a consistent
    /// message when it misses. See `resource_info`'s own doc comment
    /// on why an unmatched `url` panics rather than returning some
    /// fallback.
    fn require_catalog<T>(url: &str, found: Option<T>) -> T {
        found.unwrap_or_else(|| panic!("no catalog entry for {url}; register a catch-all route"))
    }

    /// Cooperatively close the channel `keytag` names, using the
    /// consumer-built `transaction` it sent. See `MutualService`.
    pub(crate) fn close_mutual(
        &self,
        keytag: &Keytag,
        transaction: &[u8],
    ) -> Result<(), MutualError> {
        self.mutual.close(keytag, transaction)
    }

    pub(crate) fn pop_body(&self, pop: &subbit_l2_dto::PopTtl) -> Result<KeyTagTtl, Error> {
        if !subbit_core::crypto::verify(&pop.body.key, pop.body.tbs().to_vec().as_ref(), &pop.sig) {
            return Err(Error::InvalidAuth);
        }
        Ok(pop.body.clone())
    }

    pub(crate) fn mac_body(&self, mac: &MacTtl) -> Result<KeyTagTtl, Error> {
        if !self
            .mac
            .verify(mac.body.tbs().to_vec().as_ref(), &mac.sig.to_bytes().into())
        {
            return Err(Error::InvalidAuth);
        }
        Ok(mac.body.clone())
    }

    /// Single entry point for authenticating a request body: verifies the
    /// signature (Pop or Mac) and checks the TTL. Returns the authenticated
    /// body. Shared by both dialects: vanilla's `Auth` and x402's `PopMac`
    /// payload are the exact same type (`subbit_l2_dto::PopMacTtl`), used
    /// here directly rather than through either dialect, since this is
    /// `Ctx`'s core, not an adapter.
    pub(crate) fn auth_body(&self, auth: &PopMacTtl) -> Result<KeyTagTtl, Error> {
        let body = match auth {
            PopMacTtl::Pop(pop) => self.pop_body(pop),
            PopMacTtl::Mac(mac) => self.mac_body(mac),
        }?;
        if now() > body.expires_at {
            return Err(Error::InvalidAuth);
        }
        Ok(body)
    }

    /// Sign a body into a server-issued Mac, so a Pop-authenticated caller
    /// can be handed a Mac for cheaper follow-up requests.
    pub(crate) fn issue_mac(&self, body: &KeyTagTtl) -> MacTtl {
        let sig = (*self.mac.sign(body.tbs().as_ref())).into();
        MacTtl {
            body: body.clone(),
            sig,
        }
    }

    /// What a request against `url` costs. See `resource_info`'s own
    /// doc comment on why an unmatched `url` panics rather than
    /// returning some fallback amount.
    pub(crate) fn cost(&self, url: &str) -> u64 {
        Self::require_catalog(url, self.catalog.cost(url))
    }

    /// How much to give back on a refund against `url`.
    /// `catalog::actual_cost` reads whatever header the resolved
    /// model needs straight off `headers`; nothing relevant present
    /// at all means nothing was served, refunding the full quote.
    /// Never refunds more than the quote.
    pub(crate) fn refund_amount(&self, url: &str, headers: &HeaderMap) -> u64 {
        let quoted = self.cost(url);
        match catalog::actual_cost(&self.catalog, url, headers) {
            None => quoted,
            Some(actual) => quoted.saturating_sub(actual.min(quoted)),
        }
    }

    fn get(&self, keytag: &Keytag) -> Result<Channel, Error> {
        self.db
            .get(keytag)
            .map_err(Error::from)?
            .ok_or(Error::NoChannel)
    }

    pub fn keytags(&self) -> Result<Vec<Keytag>, db::Error> {
        self.db.keys()
    }

    pub fn channels(&self) -> Result<BTreeMap<Keytag, Channel>, Error> {
        let keys = self.db.keys().map_err(Error::from)?;
        let mut x = BTreeMap::new();
        for k in keys.into_iter() {
            let v = self.get(&k)?;
            x.insert(k.clone(), v);
        }
        Ok(x)
    }

    pub fn ious(&self) -> Result<BTreeMap<Keytag, Option<Iou>>, Error> {
        Ok(self
            .channels()?
            .into_iter()
            .map(|(k, v)| (k, v.iou().cloned()))
            .collect())
    }

    /// Per-channel `{is_active, iou}`, for an external actor (e.g. a
    /// provider tx service) deciding what to claim on-chain -- it never
    /// writes `is_active` itself, only reads it.
    pub fn channel_summaries(&self) -> Result<BTreeMap<Keytag, ChannelSummary>, Error> {
        Ok(self
            .channels()?
            .into_iter()
            .map(|(k, v)| (k, v.summary()))
            .collect())
    }

    fn default_channel(&self) -> Channel {
        Channel::new(None, None, 0, Default::default(), Default::default(), None)
    }

    pub fn apply_backings(
        &self,
        backings: BTreeMap<Keytag, Option<Backing>>,
    ) -> Result<(), db::Error> {
        self.db.upsert_batch(
            self.default_channel(),
            backings.into_iter().map(|(k, v)| (k, apply_backing(v))),
        )?;
        Ok(())
    }

    /// This provider's own identity as `index_output` filters on it,
    /// read off `self.terms`.
    pub fn provider_filter(&self) -> index_output::ProviderFilter {
        index_output::ProviderFilter {
            provider: self.terms.provider,
            asset: self.terms.asset.clone(),
            close_period: self.terms.close_period,
        }
    }

    /// See `Config::finality_depth`.
    pub fn finality_depth(&self) -> u64 {
        self.finality_depth
    }

    /// Decide and store the `Backing`/`safe_to_settle` of each given
    /// keytag. Each group is *every* index channel of the view sharing
    /// that keytag (see `index_output::choose_backings` for why there can
    /// be several); an empty group (all its channels left the view)
    /// decides `None`/`[]`. The caller filters groups down to this
    /// provider's own (`Self::provider_filter`) and decides which
    /// keytags are worth recomputing; the choosing itself is
    /// `index_output::choose_for_keytag`, this server's own "Downstream"
    /// responsibility.
    ///
    /// Reads each keytag's current cumulative IOU off the db first --
    /// `choose_for_keytag` needs it to weigh claimable funds. A keytag
    /// may not have a row here yet (or one with no IOU committed yet),
    /// which is not an error, just nothing to add.
    ///
    /// Beats the index heartbeat on success: reaching here means a sync
    /// succeeded and its result is applied.
    pub fn apply_decisions(
        &self,
        tip_height: u64,
        groups: &[(Keytag, Vec<&subbit_index_dto_http::Channel>)],
    ) -> Result<(), db::Error> {
        tracing::debug!(
            tip_height,
            keytags = groups.len(),
            finality_depth = self.finality_depth,
            "applying index decisions"
        );
        let mut decisions = Vec::with_capacity(groups.len());
        for (keytag, channels) in groups {
            let owed = self.db.get(keytag)?.and_then(|c| c.committed());
            decisions.push((
                keytag.clone(),
                index_output::choose_for_keytag(channels, tip_height, self.finality_depth, owed),
            ));
        }
        // Diagnostic: log every backing transition. Costs a db read per
        // decision, so only when someone is listening.
        if tracing::enabled!(tracing::Level::DEBUG) {
            for (keytag, decision) in &decisions {
                let previous = self
                    .db
                    .get(keytag)
                    .ok()
                    .flatten()
                    .and_then(|c| c.backing().cloned());
                if previous.as_ref() != decision.backing.as_ref() {
                    tracing::debug!(
                        ?keytag,
                        tip_height,
                        previous_backing = ?previous,
                        new_backing = ?decision.backing,
                        "backing changed"
                    );
                }
            }
        }
        self.db.upsert_batch(
            self.default_channel(),
            decisions
                .into_iter()
                .map(|(k, d)| (k, apply_index_decision(d.backing, d.safe_to_settle))),
        )?;
        self.metrics.index_applied();
        Ok(())
    }

    fn channel_status(channel: &Channel) -> Result<ChannelStatus, Error> {
        Ok(ChannelStatus {
            iou: channel.iou().ok_or(Error::NoIou)?.clone(),
            spendable: channel.spendable(),
            uncommitted: channel.uncommitted(),
        })
    }

    /// Read a channel's current status without changing it. Used to
    /// build a corrective 402 after a `spend` was rejected: the client
    /// needs to see where it actually stands, not the rejected attempt.
    pub(crate) fn status(&self, keytag: &Keytag) -> Result<ChannelStatus, Error> {
        Self::channel_status(&self.get(keytag)?)
    }

    /// Verify-and-apply `iou` if present, then apply `cost` against the
    /// channel's spendable balance. Takes a bare `Keytag`: callers that
    /// need to prove liveness first (an `Auth`) do so before calling
    /// this; an `Iou`'s own signature is already its authorization.
    pub(crate) fn spend(
        &self,
        keytag: &Keytag,
        iou: Option<Iou>,
        cost: u64,
    ) -> Result<ChannelStatus, Error> {
        if let Some(iou) = &iou {
            let (key, tag) = keytag.clone().split();
            if !subbit_core::crypto::verify_iou(&key, &tag, iou) {
                return Err(Error::InvalidIou);
            }
        }

        // One merge: the IOU's runway can't be taken by a concurrent
        // spend on the same channel before this request is charged.
        let mut report = None;
        let (channel, _) = self
            .db
            .update_exposed(keytag, apply_iou_and_spend(iou, cost, &mut report))
            .map_err(Error::from)?;
        let IouSpend { delta, spend } = report.expect("set by every successful merge");
        if delta > 0 {
            self.metrics.iou(delta);
        }
        spend?;
        self.metrics.spent(cost);
        Self::channel_status(&channel)
    }

    /// Undo a previous `spend` of up to `cost` off the running spent
    /// total. Internal accounting only, not a payer-facing refund: used
    /// when the metered request failed, or cost less than what was
    /// pre-spent for it.
    pub(crate) fn refund(&self, keytag: &Keytag, cost: u64) -> Result<ChannelStatus, Error> {
        if cost != 0 {
            self.db
                .update(keytag, apply_refund(cost))
                .map_err(Error::from)?;
            self.metrics.refunded(cost);
        }
        Self::channel_status(&self.get(keytag)?)
    }

    /// Decode-and-apply one `Request`: the single dispatch both dialects'
    /// wire adapters feed into directly (vanilla re-exports the crate
    /// root's `Request` as-is; x402's own `Request` wraps it as its
    /// `payload` field). `Request` itself carries nothing dialect-
    /// specific. Returns the resulting status, plus a fresh session
    /// `Mac` when (and only when) a Pop-authenticated `ByPopMac`
    /// payload was accepted.
    pub(crate) fn handle_payload(
        &self,
        payload: &Request,
        cost: u64,
    ) -> Result<(ChannelStatus, Option<MacTtl>), Error> {
        let keytag = Self::keytag_of(payload);
        let (commit, mac) = match payload {
            Request::ById { commit, .. } => (Some(commit), None),
            Request::ByPopMac { auth, commit } => {
                let body = self.auth_body(auth)?;
                let mac = matches!(auth, PopMacTtl::Pop(_)).then(|| self.issue_mac(&body));
                (commit.as_ref(), mac)
            }
        };
        match commit {
            Some(Commit::Mutual(mutual)) => {
                self.close_mutual(&keytag, &mutual.transaction)?;
                unreachable!("no MutualService implementation exists yet to return Ok from")
            }
            Some(Commit::Iou(iou)) => {
                let status = self.spend(&keytag, Some(iou.clone()), cost)?;
                Ok((status, mac))
            }
            None => {
                let status = self.spend(&keytag, None, cost)?;
                Ok((status, mac))
            }
        }
    }

    /// The channel a `Request` names, read straight off it: no
    /// verification, just structure. Every `Request` names exactly one
    /// channel, directly (`ById`) or via `auth`'s own key/tag
    /// (`ByPopMac`). Used to build a corrective 402 after a rejected
    /// `spend` (the client needs *current* status, not the rejected
    /// attempt's) and, for a refund, as the only identity check that
    /// request gets: a refund never independently verifies its
    /// caller.
    pub(crate) fn keytag_of(payload: &Request) -> Keytag {
        match payload {
            Request::ById { channel_id, .. } => {
                Keytag::new(channel_id.iou_key, channel_id.tag.clone())
            }
            Request::ByPopMac { auth, .. } => {
                let body = match auth {
                    PopMacTtl::Pop(pop) => &pop.body,
                    PopMacTtl::Mac(mac) => &mac.body,
                };
                Keytag::new(body.key, body.tag.clone())
            }
        }
    }

    /// Test-only: create `keytag` with `committed` already on it (an
    /// `Iou` of that amount, no real signature needed, this bypasses
    /// `spend`'s verification, it's not exercising it). Dialect adapter
    /// tests use this to get a spendable channel without needing a real
    /// signed `Iou` just to set the fixture up. The channel gets a backing
    /// generous enough that no test's later `Iou` ever trips
    /// `apply_iou`'s own backing check -- that check has its own tests in
    /// `channel.rs`; here it's just fixture.
    #[cfg(test)]
    pub(crate) fn seed_channel_for_test(&self, keytag: &Keytag, committed: u64) {
        const TEST_BACKING: u64 = 1_000_000_000_000;
        let iou = Iou::new(committed, subbit_core::Signature::from([0u8; 64]));
        self.db
            .upsert(
                self.default_channel(),
                keytag,
                move |mut channel: Channel| {
                    channel.apply_backing(Some(Backing::new(TEST_BACKING, 0)));
                    channel.apply_iou(iou)?;
                    Ok(channel)
                },
            )
            .unwrap();
    }
}

#[cfg(test)]
mod pipelining_tests;
