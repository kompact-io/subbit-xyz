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
use subbit_l2_dto::{ChannelStatus, Commit, Error, KeyTagTtl, MacTtl, PopMacTtl, Request, Terms};

use crate::{
    Channel, ChannelSummary, Config, Db, Keytag, Metrics,
    catalog::{self, ResourceInfo},
    channel,
    channel_ops::{IouSpend, apply_index_decision, apply_iou_and_spend, apply_refund},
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

/// The one place a backend failure becomes opaque `Other`, so the one
/// place its text is logged.
impl From<db::Error> for Error {
    fn from(value: db::Error) -> Self {
        match value {
            db::Error::Backend(e) => {
                tracing::error!(error = %e, "db_backend_failed");
                Self::Other
            }
            db::Error::NotFound => Self::NoChannel,
            db::Error::Channel(error) => error.into(),
        }
    }
}

/// One classification driving span fields, `metrics::Kind` and response.
pub(crate) enum Outcome {
    Ok(Wire),
    Challenge(Wire),
    Decode(Wire),
    /// The client's fault.
    Rejected(Error, Wire),
    /// `Error::Other`: our fault.
    Failed(Wire),
    /// Index not serving: `index_pull` logs the transition, not each request.
    Unavailable(Wire),
}

impl Outcome {
    fn wire(&self) -> &Wire {
        match self {
            Outcome::Ok(w)
            | Outcome::Challenge(w)
            | Outcome::Decode(w)
            | Outcome::Rejected(_, w)
            | Outcome::Failed(w)
            | Outcome::Unavailable(w) => w,
        }
    }

    fn into_wire(self) -> Wire {
        match self {
            Outcome::Ok(w)
            | Outcome::Challenge(w)
            | Outcome::Decode(w)
            | Outcome::Rejected(_, w)
            | Outcome::Failed(w)
            | Outcome::Unavailable(w) => w,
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
    db: Arc<Db>,
    mac: Arc<mac::Mac>,
    catalog: Arc<catalog::Catalog>,
    terms: Arc<Terms>,
    mutual: Arc<dyn MutualService>,
    /// Priority order (see `Dialect`).
    dialects: Vec<Arc<dyn Dialect>>,
    public_base_url: Option<String>,
    finality_depth: u64,
    metrics: Arc<Metrics>,
    /// `Some` iff fed by the index pull loop: requests are refused unless
    /// the index was applied within this long and is not halted.
    index_max_staleness: Option<Duration>,
    /// Set by the pull loop when `retained_depth < finality_depth`.
    index_halted: AtomicBool,
}

impl Ctx {
    pub fn from_config(config: Config) -> Result<Self, FromConfigError> {
        let mac = Arc::new(mac::Mac::new(config.mac_key));
        let db = Arc::new(Db::open(config.db)?);
        let catalog = Arc::new(catalog::Catalog::new(config.terms.catalog.clone())?);
        let terms = Arc::new(config.terms);
        let mutual: Arc<dyn MutualService> = Arc::new(mutual::Unsupported);
        let dialects = Self::configured_dialects(config.dialects);
        let index_source = config.index.is_some();
        let max_staleness = config.health.max_index_staleness;

        // `config.limiter` isn't consumed yet: no `Limiter` is built and
        // `default_channel` never seeds a `Bucket`, so rate limiting is inert.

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

    /// x402 first: it wins when both headers are present, and has a real
    /// challenge shape to fall back to.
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

    // For tests/benches; `from_config` is the real entry point.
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

    pub fn with_index_source(mut self, max_staleness: Duration) -> Self {
        self.index_max_staleness = Some(max_staleness);
        self
    }

    pub fn set_index_halted(&self, halted: bool) {
        self.index_halted.store(halted, Ordering::Relaxed);
    }

    /// Always `Ok` without an index source.
    pub fn serving(&self) -> Result<(), String> {
        let Some(max) = self.index_max_staleness else {
            return Ok(());
        };
        self.ready(max)
    }

    /// Span is `debug`: one atomic load per call under the default filter.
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
                let reconcile = self.resource_info(url).cost.reconciles();
                Outcome::Ok(crate::wire::with_spent(
                    wire, &keytag, &status, reconcile, headers,
                ))
            }
            Err(err) => self.dialect_error(dialect, err, quote, &payload),
        }
    }

    fn not_serving(reason: String) -> Outcome {
        Outcome::Unavailable(Wire::text(
            http::StatusCode::SERVICE_UNAVAILABLE,
            format!("index unavailable: {reason}"),
        ))
    }

    fn finish(&self, verb: Verb, url: &str, outcome: Outcome) -> Wire {
        let kind = Kind::of(&outcome);
        self.metrics.request(verb, kind);
        let span = tracing::Span::current();
        span.record("url", url);
        span.record("status", outcome.wire().status.as_u16());
        span.record("outcome", kind.outcome());
        span.record("reason", kind.reason());
        tracing::debug!("request_handled");
        outcome.into_wire()
    }

    /// The amount is re-resolved from the catalog (a spend's cost is never
    /// recorded) against whatever `headers` the cost model reads
    /// (`catalog::actual_cost`).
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

    /// Attaches current status unless there is no backed channel to report
    /// (`NoChannel`, `Inactive`) or `Other`. Without it a client repeats a
    /// stale amount forever (see `subbit-stamp`'s `apply_status`).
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
                iou_amount = current.iou.amount(),
                "corrective_status_attached"
            );
        }
        let wire = dialect.error(err, quote, current);
        match err {
            Error::Other => Outcome::Failed(wire),
            err => Outcome::Rejected(err, wire),
        }
    }

    fn quote<'a>(&'a self, url: &'a str) -> Quote<'a> {
        Quote {
            resource_url: self.resource_url(url),
            cost: self.cost(url),
            terms: &self.terms,
            resource: self.resource_info(url),
        }
    }

    /// x402's `resource`. Without `public_base_url`, the bare path (not
    /// spec-compliant, but the only identifier available).
    fn resource_url(&self, url: &str) -> String {
        match &self.public_base_url {
            Some(base) => format!("{}{url}", base.trim_end_matches('/')),
            None => url.to_string(),
        }
    }

    /// Panics if `url` matches nothing: a missing catch-all (`"/{*rest}"`)
    /// is a provider config mistake, not a per-request failure.
    pub(crate) fn resource_info(&self, url: &str) -> ResourceInfo {
        Self::require_catalog(url, self.catalog.resolve(url).cloned())
    }

    /// See `resource_info` for why a miss panics.
    fn require_catalog<T>(url: &str, found: Option<T>) -> T {
        found.unwrap_or_else(|| panic!("no catalog entry for {url}; register a catch-all route"))
    }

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

    /// Verifies signature (Pop or Mac) and TTL. Shared by both dialects.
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

    /// Handed to a Pop-authenticated caller for cheaper follow-ups.
    pub(crate) fn issue_mac(&self, body: &KeyTagTtl) -> MacTtl {
        let sig = (*self.mac.sign(body.tbs().as_ref())).into();
        MacTtl {
            body: body.clone(),
            sig,
        }
    }

    /// Panics on a catalog miss (see `resource_info`).
    pub(crate) fn cost(&self, url: &str) -> u64 {
        Self::require_catalog(url, self.catalog.cost(url))
    }

    /// No actual cost found means nothing served: refund the full quote.
    /// Never more than the quote.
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

    /// For an external actor (e.g. a provider tx service) deciding what to
    /// claim on-chain; it only reads `is_active`.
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

    pub fn provider_filter(&self) -> index_output::ProviderFilter {
        index_output::ProviderFilter {
            provider: self.terms.provider,
            asset: self.terms.asset.clone(),
            close_period: self.terms.close_period,
        }
    }

    pub fn finality_depth(&self) -> u64 {
        self.finality_depth
    }

    /// Decide and store each keytag's `Backing`/`safe_to_settle`. A group is
    /// *every* view channel sharing the keytag; empty decides `None`/`[]`.
    /// The caller filters to this provider and picks the keytags; choosing
    /// is `index_output::choose_for_keytag`. Beats the index heartbeat.
    pub fn apply_decisions(
        &self,
        tip_height: u64,
        groups: &[(Keytag, Vec<&subbit_index_dto_http::Channel>)],
    ) -> Result<(), db::Error> {
        tracing::debug!(
            tip_height,
            keytags = groups.len(),
            finality_depth = self.finality_depth,
            "index_decisions_applying"
        );
        let mut decisions = Vec::with_capacity(groups.len());
        for (keytag, channels) in groups {
            let owed = self.db.get(keytag)?.and_then(|c| c.committed());
            decisions.push((
                keytag.clone(),
                index_output::choose_for_keytag(channels, tip_height, self.finality_depth, owed),
            ));
        }
        // A db read per decision, so only at debug.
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
                        %keytag,
                        tip_height,
                        previous_backing = previous.as_ref().map(tracing::field::display),
                        new_backing = decision.backing.as_ref().map(tracing::field::display),
                        "backing_changed"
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

    pub(crate) fn status(&self, keytag: &Keytag) -> Result<ChannelStatus, Error> {
        Self::channel_status(&self.get(keytag)?)
    }

    /// Callers authenticate (`Auth`) before this; an `Iou`'s signature is
    /// its own authorization.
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

    /// Internal accounting, not a payer-facing refund.
    pub(crate) fn refund(&self, keytag: &Keytag, cost: u64) -> Result<ChannelStatus, Error> {
        if cost != 0 {
            self.db
                .update(keytag, apply_refund(cost))
                .map_err(Error::from)?;
            self.metrics.refunded(cost);
        }
        Self::channel_status(&self.get(keytag)?)
    }

    /// The `Mac` is `Some` iff a Pop-authenticated `ByPopMac` was accepted.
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

    /// Unverified. For a refund this is the only identity check: a refund
    /// never verifies its caller.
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

    /// Unsigned `Iou` of `committed` (bypasses verification) and a backing
    /// large enough never to trip `apply_iou`'s check.
    #[cfg(test)]
    pub(crate) fn seed_channel_for_test(&self, keytag: &Keytag, committed: u64) {
        const TEST_BACKING: u64 = 1_000_000_000_000;
        let iou = Iou::new(committed, subbit_core::Signature::from([0u8; 64]));
        self.db
            .upsert(
                self.default_channel(),
                keytag,
                move |mut channel: Channel| {
                    channel.apply_backing(Some(crate::Backing::new(TEST_BACKING, 0)));
                    channel.apply_iou(iou)?;
                    Ok(channel)
                },
            )
            .unwrap();
    }
}

#[cfg(test)]
mod pipelining_tests;
