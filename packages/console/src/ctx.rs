//! `Ctx`: the full application model every UI sits on. Methods take/
//! return already-typed domain values, never raw hex/JSON -- parsing
//! is each UI's own job.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use cardano_sdk::{Address, Credential, Hash, Input, NetworkId, Output, address::kind};
use floe_dto_http::query::Utxo;
use subbit_core::{Duration, Hash28, Tag, VerifyingKey};
use subbit_l1_dto::{Asset, Constants};
use subbit_tx::{
    Channel, Open,
    lifecycle::Lifecycle,
    queue::Queue,
    step::{Want, Will},
};

use crate::Config;
use crate::channels::{Match, Status};
use crate::{
    Consumers, Error, IouKeys, Keyring, ProviderEntry, Providers, SigningKeyHex, WalletView,
    Whitelist,
};

/// A stored lifecycle, or the bare `Queue` older stores hold.
fn lifecycle_or_queue<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Lifecycle, D::Error> {
    // Through a `Value`, not an untagged enum: the queue's own (de)serializers do not survive
    // serde's buffering of an untagged enum. (Stores are JSON.)
    use serde::Deserialize;
    let value = serde_json::Value::deserialize(d)?;
    match serde_json::from_value::<Lifecycle>(value.clone()) {
        Ok(lifecycle) => Ok(lifecycle),
        Err(e) => match serde_json::from_value::<Queue>(value) {
            Ok(queue) => Ok(Lifecycle::new(queue, Default::default())),
            Err(_) => Err(serde::de::Error::custom(e)),
        },
    }
}

/// What `Ctx::stage_open` needs, by label.
pub struct OpenRequest {
    pub tag: Tag,
    /// Provider label (its `Terms` must be known).
    pub provider: String,
    /// Label of the iou key.
    pub iou: String,
    pub consumer: Hash28,
    pub amount: u64,
    /// Whether the user gave the tag as text (see `crate::parse_tag`).
    pub is_tag_unicode: bool,
}

/// One provider, for display.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ProviderRow {
    pub label: String,
    pub base_url: String,
    pub has_terms: bool,
    /// `3m ago`; absent for terms entered by hand or never fetched.
    pub fetched_text: Option<String>,
}

/// One staged Open, for display (raw values alongside their text).
#[derive(Debug, Clone, serde::Serialize)]
pub struct OpenRow {
    pub keytag: String,
    pub tag_text: String,
    pub provider: String,
    pub amount: u64,
    pub amount_text: String,
    pub close_period_text: String,
}

/// One queued action on an existing channel, for display.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ActionRow {
    /// The channel it targets: its keytag, or the utxo if the channel is gone.
    pub channel: String,
    /// `Add`, `Close`, `Elapse`, `End`, `Sub` or `Settle`.
    pub action: &'static str,
    /// The amount involved, where there is one.
    pub amount_text: Option<String>,
    /// Whether the target channel is still known (a refresh can drop it).
    pub live: bool,
}

/// The staged queue, as one view.
/// A submitted tx not yet seen on chain.
#[derive(Debug, Clone, serde::Serialize)]
pub struct InFlightRow {
    pub id: String,
    pub tx_url: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct QueueView {
    pub opens: BTreeMap<String, Open>,
    /// `opens`, flattened for display.
    pub open_rows: Vec<OpenRow>,
    /// Queued actions on existing channels (Add, Close, Elapse, End, Sub, Settle).
    pub actions: Vec<ActionRow>,
    /// Tx ids built and submitted, not yet confirmed.
    pub in_flight: Vec<Hash<32>>,
    /// `in_flight`, each with a link to it in the chosen explorer.
    pub in_flight_rows: Vec<InFlightRow>,
    /// Whether anything is staged to submit.
    pub ready: bool,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Ctx {
    keyring: Keyring,
    consumers: Consumers,
    iou_keys: IouKeys,
    providers: Providers,
    /// The queue and every tx built from it. Stores saved before the lifecycle hold a bare
    /// `Queue` under `queue`.
    #[serde(default, alias = "queue", deserialize_with = "lifecycle_or_queue")]
    lifecycle: Lifecycle,
    #[serde(default)]
    whitelist: Whitelist,
    #[serde(default)]
    wallet: subbit_wallet::Store,
    #[serde(default)]
    config: Config,
    #[serde(default)]
    assets: crate::Assets,
    #[serde(default)]
    metas: crate::channels::meta::ChannelMetas,
    /// Live txos of the last Floe fetch -- session-only, never persisted.
    #[serde(skip)]
    live: Option<Vec<Utxo>>,
    /// The incremental view `lineage()` reads, whichever the source: synced
    /// from `subbit-index` in index mode, or from `local` in Floe mode.
    /// Not part of the store: a host carries it across reloads with
    /// `sync_state_export`/`sync_state_import`.
    #[serde(skip)]
    follower: subbit_index_client::Follower,
    /// Floe mode: the in-process `IndexState` ticked from Floe (the index
    /// server's own cache, run locally). Carried like `follower`.
    #[serde(skip)]
    local: crate::refresh::LocalIndex,
    /// Bumped whenever the lineage source changes, so a refresh begun before
    /// the change cannot land after it.
    #[serde(skip)]
    sync_epoch: u64,
    /// A `RefreshJob` is out and not yet finished.
    #[serde(skip)]
    refreshing: bool,
    /// A submit works on a copy of the queue (`submit_begin`).
    #[serde(skip)]
    submitting: bool,
    /// Landings and rollbacks `submit` saw, oldest first, until a host takes them
    /// ([`Ctx::take_landed`]). Session-only.
    #[serde(skip)]
    landed: Vec<Landing>,
}

/// One of our txs seen in a block, or the block holding one rolled back: what `submit`
/// collects for a host that keeps its own record of what landed (canary's block-fill
/// telemetry). A rollback retracts the landing with the same id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Landing {
    Landed(subbit_tx::lifecycle::Landed),
    RolledBack(Hash<32>),
}

/// Where `Ctx::lineage` is computed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum LineageSource {
    /// A `subbit-index` server at `config.index_url`.
    Index,
    /// Floe directly, reconstructed locally.
    Floe,
}

impl Ctx {
    // --- Keyring -----------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn keyring_add(
        &mut self,
        label: String,
        key: SigningKeyHex,
        is_consumer: bool,
        is_iou: bool,
        is_provider: bool,
    ) -> Result<(), Error> {
        self.keyring.insert(
            label,
            key,
            is_consumer,
            is_iou,
            is_provider,
            &self.consumers,
            &self.iou_keys,
        )
    }

    /// Mints a key from `seed` -- 32 bytes of entropy the *host* supplies
    /// (OS rng, `crypto.getRandomValues`, a fixed value in tests). The
    /// engine never draws randomness itself.
    pub fn keyring_generate(
        &mut self,
        label: String,
        is_consumer: bool,
        is_iou: bool,
        is_provider: bool,
        seed: [u8; 32],
    ) -> Result<SigningKeyHex, Error> {
        let key = SigningKeyHex::from_seed(seed);
        self.keyring_add(label, key.clone(), is_consumer, is_iou, is_provider)?;
        Ok(key)
    }

    pub fn keyring_remove(&mut self, label: &str) -> bool {
        self.keyring.remove(label).is_some()
    }

    pub fn keyring_labels(&self) -> Vec<&String> {
        self.keyring.labels().collect()
    }

    pub fn keyring_signing_key_for_consumer(
        &self,
        vkh: cardano_sdk::Hash<28>,
    ) -> Option<cardano_sdk::SigningKey> {
        self.keyring.signing_key_for_consumer(vkh)
    }

    pub fn keyring_signing_key_for_provider(
        &self,
        vkh: cardano_sdk::Hash<28>,
    ) -> Option<cardano_sdk::SigningKey> {
        self.keyring.signing_key_for_provider(vkh)
    }

    // --- Consumers -----------------------------------------------------

    pub fn consumers_add(&mut self, label: String, vkh: Hash28) -> Result<(), Error> {
        self.consumers.insert(label, vkh, &self.keyring)
    }

    pub fn consumers_remove(&mut self, label: &str) -> bool {
        self.consumers.remove(label).is_some()
    }

    pub fn consumers_effective(&self) -> Vec<(&String, Hash28)> {
        self.consumers.effective(&self.keyring).collect()
    }

    // --- IouKeys ---------------------------------------------------------

    pub fn iou_add(&mut self, label: String, key: VerifyingKey) -> Result<(), Error> {
        self.iou_keys.insert(label, key, &self.keyring)
    }

    pub fn iou_remove(&mut self, label: &str) -> bool {
        self.iou_keys.remove(label).is_some()
    }

    pub fn iou_effective(&self) -> Vec<(&String, VerifyingKey)> {
        self.iou_keys.effective(&self.keyring).collect()
    }

    // --- Providers ---------------------------------------------------

    pub fn providers_insert(&mut self, label: String, entry: ProviderEntry) -> Result<(), Error> {
        self.providers.insert(label, entry)
    }

    pub fn providers_set(&mut self, label: String, entry: ProviderEntry) {
        self.providers.set(label, entry);
    }

    pub fn providers_remove(&mut self, label: &str) -> bool {
        self.providers.remove(label).is_some()
    }

    pub fn providers_list(&self) -> Vec<(&String, &ProviderEntry)> {
        self.providers.iter().collect()
    }

    /// The provider book for display, with how stale each entry's terms are.
    pub fn providers_rows(&self) -> Vec<ProviderRow> {
        let now = (crate::time::now().as_millis() / 1000) as u64;
        self.providers
            .iter()
            .map(|(label, e)| ProviderRow {
                label: label.clone(),
                base_url: e.base_url.clone(),
                has_terms: e.terms.is_some(),
                fetched_text: e.fetched_at.map(|t| crate::fmt_ago(now, t)),
            })
            .collect()
    }

    pub fn providers_by_provider(&self, provider: &Hash28) -> Vec<(&String, &ProviderEntry)> {
        self.providers.by_provider(provider)
    }

    pub fn reconcile(&self, constants: &Constants) -> Vec<Match<'_>> {
        let matches = self.providers.by_provider(constants.provider());
        crate::reconcile(constants, matches)
    }

    // --- Whitelisted validators (plan section J/K) ----------------------

    pub fn whitelist_add(&mut self, script_hash: Hash<28>) {
        self.whitelist.add(script_hash);
    }

    pub fn whitelist_remove(&mut self, script_hash: &Hash<28>) -> bool {
        self.whitelist.remove(script_hash)
    }

    pub fn whitelist(&self) -> &BTreeSet<Hash<28>> {
        self.whitelist.hashes()
    }

    // --- Queue (plan section I) ----------------------------------------

    /// Changes the queue through the lifecycle (which checks what is built against it). What
    /// the lifecycle reports is logged and dropped.
    fn edit<R>(&mut self, f: impl FnOnce(&mut Queue) -> R) -> R {
        let (r, events) = self.lifecycle.edit(f);
        for event in events {
            tracing::debug!(?event, "lifecycle");
        }
        r
    }

    /// Everything `submit` saw land (or roll back) since the last call, oldest first.
    pub fn take_landed(&mut self) -> Vec<Landing> {
        std::mem::take(&mut self.landed)
    }

    pub(crate) fn record_landed(&mut self, landings: Vec<Landing>) {
        self.landed.extend(landings);
    }

    /// Floe's tip at the lifecycle's last sighting (0 before the first).
    pub fn lifecycle_tip(&self) -> u64 {
        self.lifecycle.tip()
    }

    /// The lifecycle, for the driver (`submit`).
    pub(crate) fn lifecycle_mut(&mut self) -> &mut Lifecycle {
        &mut self.lifecycle
    }

    /// Applies the configured `max_in_flight` and `finality_depth` to the lifecycle.
    pub(crate) fn apply_lifecycle_config(&mut self) {
        let mut config = *self.lifecycle.config();
        config.max_in_flight = self.config.max_in_flight;
        config.finality_depth = self.config.finality_depth;
        self.lifecycle.set_config(config);
    }

    pub fn config_set_max_in_flight(&mut self, n: usize) {
        self.config.max_in_flight = n.max(1);
        self.apply_lifecycle_config();
    }

    pub fn config_set_finality_depth(&mut self, depth: u64) {
        self.config.finality_depth = depth;
        self.apply_lifecycle_config();
    }

    /// Hands the queue the chain's current utxos. The queue is long-lived and owns replacing
    /// them (see `Queue::replace_utxos`); this never rebuilds it.
    pub fn queue_refresh_txos(&mut self, network: &str, utxos: impl IntoIterator<Item = Utxo>) {
        let network_parameters =
            subbit_tx::NetworkParameters::for_network(network).unwrap_or_else(|_| {
                subbit_tx::NetworkParameters::for_network("preprod").expect("preprod always parses")
            });
        let map: BTreeMap<_, _> = utxos
            .into_iter()
            .filter_map(|utxo| crate::floe::to_input_output(&utxo).ok())
            .collect();
        self.edit(|q| {
            q.settings_mut().set_network_parameters(network_parameters);
            let _ = q.replace_utxos(map);
        });
    }

    pub fn queue_txos(&self) -> &BTreeMap<Input, Channel> {
        self.lifecycle.queue().channels()
    }

    pub fn dashboard(&self) -> Vec<Status> {
        crate::statuses(
            self.lifecycle.queue().channels(),
            &self.consumers,
            &self.iou_keys,
            &self.keyring,
        )
    }

    pub fn channels_lineage<'a>(
        &self,
        tip_height: u64,
        channels: impl IntoIterator<Item = &'a subbit_index_dto_http::Channel>,
        default_confirmation_depth: u32,
        active_signer: Option<Hash28>,
    ) -> crate::LineageView {
        // Indexed once, not per channel: see `Known`.
        let known =
            crate::channels::brief::Known::new(&self.consumers, &self.iou_keys, &self.keyring);
        crate::channels::lineage::group(
            tip_height,
            channels,
            |constants| {
                self.providers
                    .by_provider(constants.provider())
                    .into_iter()
                    .find_map(|(_, entry)| entry.terms.as_ref().map(|t| t.confirmation_depth))
                    .unwrap_or(default_confirmation_depth)
            },
            |constants| known.brief(constants, &self.providers, active_signer),
            |constants, n| self.amount_display(constants.asset(), n),
            self.lifecycle.queue().channels(),
        )
    }

    pub fn queue_opens(&self) -> &BTreeMap<String, Open> {
        self.lifecycle.queue().opens()
    }

    pub fn queue_wills(&self) -> BTreeMap<Input, Will> {
        self.lifecycle.queue().wills()
    }

    pub fn queue_propose(&mut self, input: Input, want: Want) -> Result<(), Error> {
        self.edit(|q| q.propose(input, want))
            .map_err(|e| Error::Queue(e.to_string()))
    }

    /// Pairs `want` to whichever channel's utxo currently backs
    /// `keytag` (`iou_key`+`tag` identity, see `Constants::keytag`),
    /// re-resolved fresh on every `queue_pick` -- and carried across
    /// a `queue_refresh_txos` -- rather than frozen to one input.
    pub fn queue_propose_by_id(
        &mut self,
        keytag: impl Into<String>,
        want: Want,
    ) -> Result<(), Error> {
        self.edit(|q| q.propose_by_id(keytag, want))
            .map_err(|e| Error::Queue(e.to_string()))
    }

    /// Queues `want` on the channel `keytag`. A channel takes one action
    /// per transaction, so an action already queued for it is replaced;
    /// that earlier action's name is returned so a UI can say so.
    pub fn queue_want(&mut self, keytag: &str, want: Want) -> Result<Option<&'static str>, Error> {
        self.editable()?;
        let replaced = self
            .lifecycle
            .queue()
            .wants()
            .iter()
            .find(|(r, _)| self.want_target(r) == keytag)
            .map(|(_, w)| w.label());
        self.queue_propose_by_id(keytag.to_string(), want)?;
        Ok(replaced)
    }

    pub fn queue_drop_intent(&mut self, input: &Input) -> bool {
        self.edit(|q| q.drop_intent(input)).is_some()
    }

    pub fn queue_drop_all_intents(&mut self) {
        self.edit(|q| q.drop_all_intents());
    }

    pub fn queue_evict_invalid(&mut self) -> BTreeMap<subbit_tx::queue::Ref, Want> {
        self.edit(|q| q.evict_invalid())
    }

    /// See `Queue::pending_keytags`.
    pub fn queue_pending_keytags(&self) -> std::collections::BTreeSet<String> {
        self.lifecycle.queue().pending_keytags()
    }

    /// Unlike `queue_wills().is_empty()`, this doesn't require resolving
    /// every staged want against a real `Bounds` -- a staged `Close`/
    /// `Elapse` (unresolvable before a real `pick`) still counts.
    pub fn queue_has_staged(&self) -> bool {
        self.lifecycle.queue().has_staged()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn queue_add_open(
        &mut self,
        tag: Tag,
        asset: Asset,
        iou_key: VerifyingKey,
        consumer: Hash28,
        provider: Hash28,
        close_period: Duration,
        delegation: Option<Credential>,
        amount: u64,
    ) {
        let constants = Constants::new(tag, asset, iou_key, consumer, provider, close_period);
        let variables =
            subbit_tx::Variables::new(amount, subbit_l1_dto::Stage::Opened { subbed: 0 });
        let channel = Channel::new(constants, variables);
        self.edit(|q| q.add_open(subbit_tx::Open::new(channel, delegation)));
    }

    pub fn queue_drop_open(&mut self, keytag: &str) -> bool {
        self.edit(|q| q.drop_open(keytag)).is_some()
    }

    pub fn queue_drop_all_opens(&mut self) {
        self.edit(|q| q.drop_all_opens());
    }

    pub fn queue_set_reference_utxo(&mut self, utxo: Utxo) -> Result<(), Error> {
        let (input, output) =
            crate::floe::to_input_output(&utxo).map_err(|e| Error::Queue(e.to_string()))?;
        self.edit(|q| q.settings_mut().set_reference_utxo(input, output))
            .map_err(|e| Error::Queue(e.to_string()))
    }

    /// As `queue_set_reference_utxo`, for one already in typed form (found among the
    /// wallet's own utxos rather than a Floe snapshot).
    pub fn queue_set_reference_utxo_typed(
        &mut self,
        input: Input,
        output: Output,
    ) -> Result<(), Error> {
        self.edit(|q| q.settings_mut().set_reference_utxo(input, output))
            .map_err(|e| Error::Queue(e.to_string()))
    }

    /// Points the queue at a reference script among `utxos`, the wallet's own.
    ///
    /// `upload_reference_script` puts one at the wallet's own address by default, which
    /// the search over the validator's address (`resolve_reference`) never
    /// sees. `Err` if none of `utxos` carries the validator.
    pub fn resolve_reference_among(
        &mut self,
        utxos: &BTreeMap<Input, Output>,
    ) -> Result<(), Error> {
        let (input, output) =
            subbit_tx::validator::find_reference_script(utxos).ok_or_else(|| {
                Error::Queue("no reference script among the wallet's own utxos".to_string())
            })?;
        self.queue_set_reference_utxo_typed(input, output)
    }

    pub fn queue_reference_utxo(&self) -> Option<&(Input, Output)> {
        self.lifecycle.queue().settings().reference_utxo()
    }

    pub fn queue_clear_reference_utxo(&mut self) {
        self.edit(|q| q.settings_mut().clear_reference_utxo());
    }

    pub fn queue_set_reference_utxo_from_terms(
        &mut self,
        terms: &subbit_l2_dto::Terms,
        items: &[Utxo],
    ) -> Result<(), Error> {
        let output_ref = terms
            .reference_script
            .ok_or_else(|| Error::Queue("provider publishes no reference_script".to_string()))?;
        let hash = output_ref.tx_hash.to_bytes();
        let utxo = items
            .iter()
            .find(|u| u.txo_ref.hash == hash && u32::from(u.txo_ref.index) == output_ref.index)
            .cloned()
            .ok_or_else(|| {
                Error::Queue(
                    "provider's published reference_script wasn't found among the given utxos"
                        .to_string(),
                )
            })?;
        self.queue_set_reference_utxo(utxo)
    }

    pub fn queue_set_change_address(&mut self, change_address: Address<kind::Any>) {
        self.edit(|q| q.settings_mut().set_change_address(change_address));
    }

    pub fn queue_change_address(&self) -> Option<&Address<kind::Any>> {
        self.lifecycle.queue().settings().change_address()
    }

    pub fn queue_build_config(&self) -> &subbit_tx::queue::BuildConfig {
        self.lifecycle.queue().settings().build_config()
    }

    pub fn queue_set_build_config(&mut self, config: subbit_tx::queue::BuildConfig) {
        self.edit(|q| q.settings_mut().set_build_config(config));
    }

    /// Whether any tx is built and not yet final (next in line or sent).
    pub fn queue_in_flight(&self) -> bool {
        !self.lifecycle.is_settled()
    }

    // --- Config ------------------------------------------------------------

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn config_set_floe(&mut self, url: String, network: String) -> Result<(), Error> {
        let candidate = Config {
            floe_url: url.trim().to_string(),
            network,
            ..self.config.clone()
        };
        candidate.network_id()?;
        if candidate.floe_url != self.config.floe_url || candidate.network != self.config.network {
            self.sync_reset();
        }
        self.config = candidate;
        Ok(())
    }

    /// Where lineage is pulled from. The held view is dropped: it belongs
    /// to the old index.
    pub fn config_set_index(&mut self, url: String) {
        self.config.index_url = url.trim().to_string();
        self.sync_reset();
    }

    /// Forgets everything synced (view, points, the local Floe cache) and
    /// orphans any refresh still running.
    fn sync_reset(&mut self) {
        self.follower = subbit_index_client::Follower::new();
        self.local.clear();
        self.sync_epoch += 1;
    }

    /// Where `lineage()` comes from: the index server when an index URL is
    /// set, else Floe directly.
    pub fn lineage_source(&self) -> LineageSource {
        if self.config.index_url.trim().is_empty() {
            LineageSource::Floe
        } else {
            LineageSource::Index
        }
    }

    pub fn config_set_provider_mode(&mut self, on: bool) {
        self.config.provider_mode = on;
    }

    /// The global default for showing tags: text, best effort (`true`),
    /// or exact hex. Channels with their own choice keep it.
    pub fn config_set_tags_as_text(&mut self, on: bool) {
        self.config.display.tags_as_text = on;
    }

    /// How things are shown (`config::Display`), all at once.
    pub fn config_set_display(&mut self, display: crate::Display) {
        self.config.display = display;
    }

    pub(crate) fn require_provider_mode(&self) -> Result<(), Error> {
        if self.config.provider_mode {
            Ok(())
        } else {
            Err(Error::ProviderModeOff)
        }
    }

    // --- Asset classes (symbol + decimals, display only) -----------------

    pub fn assets_set(
        &mut self,
        asset: subbit_core::Asset,
        symbol: String,
        decimals: u8,
    ) -> Result<(), Error> {
        self.assets.set(crate::AssetClass {
            asset,
            symbol,
            decimals,
        })
    }

    pub fn assets_remove(&mut self, asset: &subbit_core::Asset) -> bool {
        self.assets.remove(asset)
    }

    /// The saved classes (built-in fallbacks excluded).
    pub fn assets_saved(&self) -> &[crate::AssetClass] {
        self.assets.saved()
    }

    /// What a person typed for an amount of `asset`, as base units
    /// (see `fmt::parse_amount` for the accepted forms).
    pub fn parse_amount(&self, asset: &subbit_core::Asset, input: &str) -> Result<u64, Error> {
        crate::fmt::parse_amount(&self.assets.class(asset), input)
    }

    /// `parse_amount` in the asset a provider's terms ask for (an Open's amount).
    pub fn parse_open_amount(&self, provider: &str, input: &str) -> Result<u64, Error> {
        let (_, entry) = self
            .providers
            .iter()
            .find(|(l, _)| l.as_str() == provider)
            .ok_or_else(|| Error::LabelNotFound(provider.to_string()))?;
        let terms = entry.terms.as_ref().ok_or_else(|| {
            Error::Queue(format!(
                "provider {provider:?} has no terms yet -- fetch them"
            ))
        })?;
        self.parse_amount(&terms.asset, input)
    }

    /// `parse_amount` in a known channel's asset (an Add's amount).
    pub fn parse_channel_amount(&self, keytag: &str, input: &str) -> Result<u64, Error> {
        let channel = self
            .lifecycle
            .queue()
            .channels()
            .values()
            .find(|c| c.keytag() == keytag)
            .ok_or_else(|| Error::Queue("unknown channel (refresh first)".to_string()))?;
        self.parse_amount(channel.constants().asset(), input)
    }

    /// `n` of `asset` as a person reads it, e.g. `10.5 usd`.
    pub fn amount_text(&self, asset: &subbit_core::Asset, n: u64) -> String {
        crate::fmt::amount(&self.assets.class(asset), n)
    }

    /// `n` of `asset` for reading in a view, per the display settings
    /// (precision, notation), e.g. `10.5 usd`. Not for anything parsed back:
    /// that is `amount_text`, which is exact.
    pub fn amount_display(&self, asset: &subbit_core::Asset, n: u64) -> String {
        let class = self.assets.class(asset);
        let d = &self.config.display;
        format!(
            "{} {}",
            crate::fmt::number(&class, n, d.precision, d.notation),
            class.symbol
        )
    }

    /// `asset` named for a person: its symbol, then what it is on chain.
    pub fn asset_text(&self, asset: &subbit_core::Asset) -> String {
        let symbol = self.assets.class(asset).symbol;
        match asset {
            subbit_core::Asset::Lovelace => format!("{symbol} (lovelace)"),
            subbit_core::Asset::Native { hash, name } => {
                format!("{symbol} ({hash}.{})", hex::encode(name))
            }
        }
    }

    // --- Per-channel extras ---------------------------------------------

    pub fn channel_meta(&self, keytag: &str) -> crate::ChannelMeta {
        self.metas.get(keytag)
    }

    /// Whether `keytag`'s tag is shown as text: its own choice if it made
    /// one, else the global `config::Display::tags_as_text`.
    pub fn tag_as_text(&self, keytag: &str) -> bool {
        self.metas
            .get(keytag)
            .meta
            .tag_as_text
            .unwrap_or(self.config.display.tags_as_text)
    }

    /// Whether `keytag` is shown differently from the global default.
    pub fn tag_overridden(&self, keytag: &str) -> bool {
        self.tag_as_text(keytag) != self.config.display.tags_as_text
    }

    /// Show this channel's tag as text (`true`) or hex. Choosing what the
    /// global default already shows clears the channel's override (and with
    /// it, its record), so it follows the default from then on.
    pub fn channel_set_tag_unicode(&mut self, keytag: &str, on: bool) {
        let global = self.config.display.tags_as_text;
        self.metas
            .update(keytag, |e| e.tag_as_text = (on != global).then_some(on));
    }

    /// One channel in full -- every line, every txo -- for a details view
    /// (`LineageView::detail`). `id` is a `ChannelRow::id`.
    ///
    /// Numbers and times follow `config::Display`; `tz_offset_min` is the
    /// viewer's minutes east of UTC, for absolute times. `display` overrides
    /// display settings for this view only (a partial `config::Display` as
    /// JSON, e.g. `{"time":"absolute","group_repeats":false}`); nothing is stored.
    pub fn channel_detail(
        &self,
        id: &str,
        default_confirmation_depth: u32,
        active_signer: Option<Hash28>,
        tz_offset_min: i32,
        display: Option<&str>,
    ) -> Result<crate::ChannelDetail, Error> {
        let view = self.lineage(default_confirmation_depth, active_signer)?;
        let d = &self.display_with(display)?;
        let now_ms = crate::time::now().as_millis() as u64;
        let slot_ms = self.slot_clock()?;
        let class = |a: &subbit_core::Asset| self.assets.class(a);
        let render = crate::channels::timeline::Render {
            number: &|a, n| crate::fmt::number(&class(a), n, d.precision, d.notation),
            delta: &|a, x, y| crate::fmt::delta(&class(a), x, y, d.precision, d.notation),
            when: &|ms| crate::fmt::when(ms, now_ms, d.time, tz_offset_min),
            datetime: &|ms| crate::fmt::datetime(ms, tz_offset_min),
            slot_ms: &slot_ms,
            tx_url: &|tx| d.explorer.tx_url(&self.config.network, tx),
            group_repeats: d.group_repeats,
        };
        let mut detail = view
            .timeline_detail(id, &render)
            .ok_or_else(|| Error::UnknownChannel(id.to_string()))?;
        if let Some(c) = view.channels.iter().find(|c| c.id() == id) {
            detail.asset_text = self.asset_text(c.constants.asset());
        }
        Ok(detail)
    }

    /// The channels whose keytag is `keytag`, as rows: usually one, but the
    /// same keytag can recur under another consumer, provider or close period.
    pub fn channels_with_keytag(
        &self,
        keytag: &str,
        default_confirmation_depth: u32,
        active_signer: Option<Hash28>,
    ) -> Result<Vec<crate::ChannelRow>, Error> {
        let view = self.lineage(default_confirmation_depth, active_signer)?;
        Ok(view
            .rows()
            .into_iter()
            .filter(|r| r.keytag == keytag)
            .collect())
    }

    /// The display settings with `overrides` (a partial `config::Display`,
    /// JSON) laid over them, without storing anything.
    fn display_with(&self, overrides: Option<&str>) -> Result<crate::Display, Error> {
        let Some(overrides) = overrides.filter(|o| !o.trim().is_empty()) else {
            return Ok(self.config.display.clone());
        };
        let bad = |e: serde_json::Error| Error::Display(e.to_string());
        let mut base = serde_json::to_value(&self.config.display).map_err(bad)?;
        let over: serde_json::Value = serde_json::from_str(overrides).map_err(bad)?;
        if let (Some(b), Some(o)) = (base.as_object_mut(), over.as_object()) {
            for (k, v) in o {
                b.insert(k.clone(), v.clone());
            }
        }
        serde_json::from_value(base).map_err(bad)
    }

    /// A slot's start in unix ms, for this network. Every channel txo is
    /// after Shelley, where a slot is a second, so it is `slot + offset`
    /// seconds, the offset read off the network's own `posix_to_slot`.
    fn slot_clock(&self) -> Result<impl Fn(u64) -> u64, Error> {
        let network = cardano_sdk::Network::try_from(self.config.network.as_str())
            .map_err(|e| Error::Network(e.to_string()))?;
        let params = cardano_sdk::ProtocolParameters::from(network);
        let t0 = 1_700_000_000u64; // any post-Shelley moment
        let offset = t0 as i64 - params.posix_to_slot(std::time::Duration::from_secs(t0)) as i64;
        Ok(move |slot: u64| ((slot as i64 + offset) as u64) * 1000)
    }

    // --- Floe + index snapshots ----------------------------------------

    /// The Floe fetch the queue is built from: the live txos at every
    /// whitelisted validator, kept as this session's snapshot and loaded
    /// into the queue. Returns the live txo count. (Lineage is separate:
    /// `refresh_lineage`.)
    pub async fn refresh(
        &mut self,
        backend: &mut impl floe_client::Backend,
    ) -> Result<usize, Error> {
        let mut validators = self.whitelist.hashes().clone();
        if validators.is_empty() {
            validators.insert(subbit_tx::VALIDATOR.hash);
        }
        let live = crate::discover_live(backend, &validators)
            .await
            .map_err(|e| Error::Floe(e.to_string()))?;
        let n = live.len();
        let network = self.config.network.clone();
        self.queue_refresh_txos(&network, live.clone());
        self.live = Some(live);
        Ok(n)
    }

    /// Starts a refresh: copies out what the fetching needs, so the `Ctx`
    /// is not borrowed while it runs. Run the job (`RefreshJob::run`), then
    /// hand it back to `refresh_finish`, always, even if the run failed.
    /// `live` also refetches Floe's live set (the queue's source), not just
    /// the lineage. One refresh at a time.
    pub fn refresh_begin(&mut self, live: bool) -> Result<crate::RefreshJob, Error> {
        if self.refreshing {
            return Err(Error::RefreshBusy);
        }
        let lineage = match self.lineage_source() {
            LineageSource::Index => crate::refresh::LineageJob::Index {
                url: self.config.index_url.trim().to_string(),
                follower: self.follower.clone(),
            },
            LineageSource::Floe => crate::refresh::LineageJob::Floe {
                state: self.local.handle(),
                follower: self.follower.clone(),
            },
        };
        self.refreshing = true;
        Ok(crate::RefreshJob {
            epoch: self.sync_epoch,
            floe_url: self.config.floe_url.clone(),
            validators: self.whitelist.hashes().clone(),
            want_live: live,
            lineage,
            live: None,
            error: None,
        })
    }

    /// Folds a finished job in. The live set (if fetched) loads into the
    /// queue and the lineage follower is replaced, with whatever progress a
    /// failed run made kept. Returns the live txo count (`0` for a
    /// lineage-only refresh), or the run's error. A job begun before the
    /// source was changed is dropped (`Error::RefreshStale`).
    pub fn refresh_finish(&mut self, job: crate::RefreshJob) -> Result<usize, Error> {
        self.refreshing = false;
        if job.epoch != self.sync_epoch {
            return Err(Error::RefreshStale);
        }
        let mut n = 0;
        if let Some(live) = job.live {
            n = live.len();
            let network = self.config.network.clone();
            self.queue_refresh_txos(&network, live.clone());
            self.live = Some(live);
        }
        self.follower = job.lineage.into_follower();
        match job.error {
            Some(e) => Err(e),
            None => Ok(n),
        }
    }

    /// Both fetches every UI refresh needs: Floe's live set (queue), then
    /// the lineage from the active source (`lineage_source`). Returns the
    /// live txo count. The live half is applied even if the lineage fetch
    /// fails. `fork` makes Floe-mode `ReadTx` calls concurrent (see
    /// `RefreshJob::run`).
    ///
    /// Index mode pulls channel changes from the configured `subbit-index`
    /// into the follower: a delta when it holds a view, a full sync
    /// otherwise or after `Gone`. Floe mode runs the index's own ingest
    /// locally (`subbit_index::ingest::tick`): the first refresh fetches the
    /// history and resolves each end-marker's spending tx (8 `ReadTx` in
    /// flight at once); later ones fetch only what changed since a point a
    /// few blocks behind the tip, and resolve only newly spent channels.
    pub async fn refresh_all<B: floe_client::Backend>(
        &mut self,
        backend: &mut B,
        fork: Option<subbit_index::ingest::Fork<B>>,
    ) -> Result<usize, Error> {
        let mut job = self.refresh_begin(true)?;
        job.run(backend, fork).await;
        self.refresh_finish(job)
    }

    /// `refresh_all` without the live set: lineage only.
    pub async fn refresh_lineage<B: floe_client::Backend>(
        &mut self,
        backend: &mut B,
        fork: Option<subbit_index::ingest::Fork<B>>,
    ) -> Result<usize, Error> {
        let mut job = self.refresh_begin(false)?;
        job.run(backend, fork).await;
        self.refresh_finish(job)?;
        Ok(self.follower.view().len())
    }

    /// The sync state as bytes, to keep across reloads (`sync_state_import`):
    /// the follower (index mode) or the local Floe cache (Floe mode), tagged
    /// with what it is the state of. Empty before anything has synced.
    /// Compact CBOR; its size is dominated by one entry per channel at the
    /// validator, not by anything of ours.
    pub fn sync_state_export(&self) -> Vec<u8> {
        crate::refresh::export_state(
            self.lineage_source() == LineageSource::Index,
            self.sync_key(),
            &self.follower,
            &self.local,
        )
    }

    /// Resumes from `sync_state_export` bytes. Returns whether they were
    /// used: bytes for another source, URL or network, or that do not decode
    /// (or are stale in any way), are ignored and the next refresh starts
    /// from scratch. Call it before the first refresh; it replaces whatever
    /// was synced.
    pub fn sync_state_import(&mut self, bytes: &[u8]) -> bool {
        if self.refreshing {
            return false;
        }
        let Some((follower, state)) = crate::refresh::import_state(
            bytes,
            self.lineage_source() == LineageSource::Index,
            &self.sync_key(),
        ) else {
            return false;
        };
        self.sync_reset();
        self.follower = follower;
        if let Some(state) = state {
            self.local.set(state);
        }
        true
    }

    /// What a sync service (`crate::Syncer`, e.g. in a Web Worker) needs to
    /// keep this console's view in step: the source, and the Floe endpoint
    /// and validators for the live set. Cheap; a host sends it with every
    /// refresh, and the service drops its state when the key changes.
    pub fn sync_config(&self) -> crate::SyncConfig {
        crate::SyncConfig {
            key: self.sync_key(),
            index_url: match self.lineage_source() {
                LineageSource::Index => Some(self.config.index_url.trim().to_string()),
                LineageSource::Floe => None,
            },
            floe_url: self.config.floe_url.clone(),
            validators: self.whitelist.hashes().iter().copied().collect(),
        }
    }

    /// Folds in one `crate::Batch` from a sync service (as bytes): view
    /// changes into the mirrored follower `lineage()` reads, and a live set
    /// (if any) into the queue. Short and synchronous, whatever the size of
    /// the sync. Returns `false`, changing nothing, for a batch synced for
    /// another source, URL or network (one still in flight from before a
    /// settings change).
    pub fn sync_merge(&mut self, bytes: &[u8]) -> Result<bool, Error> {
        let batch: crate::Batch =
            minicbor::decode(bytes).map_err(|e| Error::Index(format!("sync batch: {e}")))?;
        if batch.key != self.sync_key() {
            return Ok(false);
        }
        self.follower.merge(batch.delta);
        if let Some(live) = batch.live {
            let network = self.config.network.clone();
            self.queue_refresh_txos(&network, live.clone());
            self.live = Some(live);
        }
        self.finalize_seen_in_flight();
        Ok(true)
    }

    /// A submitted tx is tracked as in flight until the submit that sent it
    /// sees it land. If that submit never finishes (the page closed, the
    /// wait failed), nothing else clears it, and the queue is saved. So:
    /// any in-flight tx that made a channel txo the index now knows has
    /// landed, whoever saw it. Not during a submit: that one follows its own.
    /// Returns how many were cleared.
    pub fn finalize_seen_in_flight(&mut self) -> usize {
        if self.submitting || self.lifecycle.is_settled() {
            return 0;
        }
        let pending: BTreeSet<String> = self.lifecycle.sent_ids().map(|h| h.to_string()).collect();
        let seen: Vec<String> = self
            .follower
            .view()
            .values()
            .flat_map(|c| c.lines.iter())
            .flat_map(|l| l.0.iter())
            .map(|i| i.txo_ref.tx_hash.to_string())
            .filter(|h| pending.contains(h))
            .collect();
        let ids: Vec<Hash<32>> = self
            .lifecycle
            .sent_ids()
            .filter(|h| seen.contains(&h.to_string()))
            .collect();
        for id in &ids {
            if let Some(e) = self.lifecycle.finalize_seen(*id) {
                tracing::debug!(?e, "lifecycle");
            }
        }
        ids.len()
    }

    /// Stops tracking an in-flight tx without waiting for it (one that
    /// will never be seen, e.g. an end with no channel txo after it).
    pub fn queue_forget_in_flight(&mut self, id: Hash<32>) -> Result<bool, Error> {
        self.editable()?;
        let event = self.lifecycle.finalize_seen(id);
        if let Some(e) = &event {
            tracing::debug!(?e, "lifecycle");
        }
        Ok(event.is_some())
    }

    /// Starts a submit without borrowing this `Ctx` across it: returns a
    /// working copy (everything a submit reads and writes; not the synced
    /// view) for `sync_and_submit` to run on, and refuses queue edits here
    /// (`Error::SubmitBusy`, see `editable`) until `submit_finish` folds the
    /// copy back. One submit at a time.
    pub fn submit_begin(&mut self) -> Result<Ctx, Error> {
        self.editable()?;
        self.submitting = true;
        Ok(Ctx {
            keyring: self.keyring.clone(),
            consumers: self.consumers.clone(),
            iou_keys: self.iou_keys.clone(),
            providers: self.providers.clone(),
            lifecycle: self.lifecycle.clone(),
            whitelist: self.whitelist.clone(),
            wallet: self.wallet.clone(),
            config: self.config.clone(),
            assets: self.assets.clone(),
            metas: self.metas.clone(),
            live: self.live.clone(),
            follower: subbit_index_client::Follower::new(),
            local: crate::refresh::LocalIndex::default(),
            sync_epoch: self.sync_epoch,
            refreshing: false,
            submitting: false,
            landed: Vec::new(),
        })
    }

    /// Ends a submit: the working copy's queue (picks, in-flight txs,
    /// rollbacks) and live set replace this one's, whether it succeeded or not.
    pub fn submit_finish(&mut self, work: Ctx) {
        self.submitting = false;
        self.lifecycle = work.lifecycle;
        self.live = work.live;
        self.landed.extend(work.landed);
    }

    /// `Err(SubmitBusy)` while a submit holds a copy of the queue: a host
    /// checks it before any queue edit.
    pub fn editable(&self) -> Result<(), Error> {
        if self.submitting {
            Err(Error::SubmitBusy)
        } else {
            Ok(())
        }
    }

    /// `Keyring::warm`: derive up to `max` more keyring keys ahead of need;
    /// true once all are.
    pub fn warm_keys(&self, max: usize) -> bool {
        self.keyring.warm(max)
    }

    /// Whether `lineage()` has anything to show (a sync or a merge landed).
    pub fn sync_has_view(&self) -> bool {
        self.follower.ledger_tip().is_some()
    }

    /// What the synced state is the state of: the index URL, or the Floe
    /// URL and network.
    fn sync_key(&self) -> String {
        match self.lineage_source() {
            LineageSource::Index => self.config.index_url.trim().to_string(),
            LineageSource::Floe => {
                format!("{} {}", self.config.floe_url.trim(), self.config.network)
            }
        }
    }

    /// Full lineage as of the last refresh. The index serves every
    /// well-formed channel at the validator; nothing is filtered here, as
    /// the view groups by `Constants` and flags what is ours via `Brief`.
    /// Reads the follower in place: nothing of the synced view is cloned.
    pub fn lineage(
        &self,
        default_confirmation_depth: u32,
        active_signer: Option<Hash28>,
    ) -> Result<crate::LineageView, Error> {
        let tip = self.follower.ledger_tip().ok_or(Error::NotFetched)?;
        let mut view = self.channels_lineage(
            tip.height,
            self.follower.view().values(),
            default_confirmation_depth,
            active_signer,
        );
        let now_ms = crate::time::now().as_millis() as u64;
        for c in &mut view.channels {
            c.is_tag_unicode = self.tag_as_text(&c.keytag);
            c.tag_overridden = self.tag_overridden(&c.keytag);
            c.tag_text = crate::tag_text(c.constants.tag(), c.is_tag_unicode);
            let class = self.assets.class(c.constants.asset());
            for l in &mut c.lines {
                if let Some(item) = &l.current {
                    let elapsed = crate::channels::timeline::elapsed(&l.items);
                    l.cells =
                        self.state_cells(&item.stage, elapsed, l.can.is_some(), &class, now_ms);
                    l.state_text = l.cells.text();
                }
            }
        }
        Ok(view)
    }

    /// A line's state for the table, per `config::Display::state`.
    fn state_cells(
        &self,
        stage: &subbit_index_dto_http::Stagish,
        elapsed: bool,
        live: bool,
        class: &crate::settings::assets::AssetClass,
        now_ms: u64,
    ) -> crate::channels::lineage::StateCells {
        use crate::channels::timeline::{amounts, stage_name, stage_symbol};
        let d = &self.config.display;
        let st = &d.state;
        let num = |n| crate::fmt::number(class, n, d.precision, d.notation);
        let stage_text = if st.short_stage {
            if elapsed { "↩" } else { stage_symbol(stage) }
        } else if elapsed {
            "Elapsed"
        } else {
            stage_name(stage)
        };
        let (funds, subbed) = match amounts(stage) {
            Some((f, s)) => (st.funds.then(|| num(f)), st.subbed.then(|| num(s))),
            None => (None, None),
        };
        let unit =
            (st.currency && (funds.is_some() || subbed.is_some())).then(|| class.symbol.clone());
        let elapse = match stage {
            subbit_index_dto_http::Stagish::Closed { elapse_at, .. } if live && st.elapse => {
                Some(crate::fmt::when(*elapse_at, now_ms, d.time, 0))
            }
            _ => None,
        };
        crate::channels::lineage::StateCells {
            stage: stage_text.to_string(),
            funds,
            subbed,
            unit,
            elapse,
        }
    }

    /// Points the queue at a reference script live in the last snapshot:
    /// a known provider's published one first, else one we host ourselves.
    pub fn resolve_reference(&mut self) -> Result<crate::ReferenceSource, Error> {
        let live: Vec<Utxo> = self.live.clone().ok_or(Error::NotFetched)?;
        let candidates: Vec<(String, subbit_l2_dto::Terms)> = self
            .providers
            .iter()
            .filter_map(|(l, e)| Some((l.clone(), e.terms.clone()?)))
            .collect();
        for (label, terms) in candidates {
            if self
                .queue_set_reference_utxo_from_terms(&terms, &live)
                .is_ok()
            {
                return Ok(crate::ReferenceSource::Provider(label));
            }
        }
        let typed: BTreeMap<Input, Output> = live
            .iter()
            .filter_map(|u| crate::floe::to_input_output(u).ok())
            .collect();
        let (input, _) = subbit_tx::validator::find_reference_script(&typed).ok_or_else(|| {
            Error::Queue(
                "no reference script: add a provider that publishes one, or upload your own"
                    .to_string(),
            )
        })?;
        let utxo = live
            .into_iter()
            .find(|u| crate::floe::to_input(&u.txo_ref) == input)
            .expect("found among live");
        self.queue_set_reference_utxo(utxo)?;
        Ok(crate::ReferenceSource::SelfHosted)
    }

    // --- Providers: ingest / manual ---------------------------------------

    /// `<base_url>/.well-known/...` -- what a host GETs for `providers_ingest`.
    pub fn providers_terms_url(base_url: &str) -> String {
        format!(
            "{}{}",
            base_url.trim_end_matches('/'),
            subbit_l2_dto::WELL_KNOWN_PATH
        )
    }

    /// Saves a provider from the raw body a host fetched.
    pub fn providers_ingest(
        &mut self,
        label: String,
        base_url: String,
        body: &str,
        now_secs: u64,
    ) -> Result<(), Error> {
        let terms = serde_json::from_str(body)?;
        self.providers
            .set(label, ProviderEntry::fetched(base_url, terms, now_secs));
        Ok(())
    }

    pub fn providers_set_manual(
        &mut self,
        label: String,
        base_url: String,
        terms: crate::ManualTerms,
    ) {
        let terms = terms.into_terms(self.config.l2_network());
        self.providers
            .set(label, ProviderEntry::manual(base_url, terms));
    }

    // --- Staging by label --------------------------------------------------

    pub fn consumer_by_label(&self, label: &str) -> Result<Hash28, Error> {
        self.consumers_effective()
            .into_iter()
            .find(|(l, _)| l.as_str() == label)
            .map(|(_, v)| v)
            .ok_or_else(|| Error::LabelNotFound(label.to_string()))
    }

    pub fn iou_by_label(&self, label: &str) -> Result<VerifyingKey, Error> {
        self.iou_effective()
            .into_iter()
            .find(|(l, _)| l.as_str() == label)
            .map(|(_, v)| v)
            .ok_or_else(|| Error::LabelNotFound(label.to_string()))
    }

    /// Who an `Open` is for: the consumer under `label`, else (no label)
    /// the embedded wallet's own key.
    pub fn resolve_consumer(&self, label: Option<&str>) -> Result<Hash28, Error> {
        match label {
            Some(l) => self.consumer_by_label(l),
            None => self.wallet_vkh().ok_or_else(|| {
                Error::Queue("no consumer given and no embedded wallet key".to_string())
            }),
        }
    }

    /// A tag for a new channel, from host-supplied entropy.
    pub fn new_tag(entropy: [u8; 8]) -> Tag {
        Tag::from(entropy.to_vec())
    }

    /// Queues an `Open` from a provider's `Terms` (asset, provider key,
    /// close period all come from there). Returns the new channel's keytag.
    pub fn queue_open(&mut self, req: OpenRequest) -> Result<String, Error> {
        self.editable()?;
        let entry = self
            .providers
            .iter()
            .find(|(l, _)| l.as_str() == req.provider)
            .map(|(_, e)| e.clone())
            .ok_or_else(|| Error::LabelNotFound(req.provider.clone()))?;
        let terms = entry.terms.ok_or_else(|| {
            Error::Queue(format!(
                "provider {:?} has no terms yet -- fetch them",
                req.provider
            ))
        })?;
        if req.amount < terms.min_iou_amount {
            return Err(Error::Queue(format!(
                "amount {} is under this provider's minimum {}",
                req.amount, terms.min_iou_amount
            )));
        }
        let iou_key = self.iou_by_label(&req.iou)?;
        let keytag = iou_key.to_string() + &req.tag.to_string();
        self.channel_set_tag_unicode(&keytag, req.is_tag_unicode);
        self.queue_add_open(
            req.tag,
            terms.asset,
            iou_key,
            req.consumer,
            terms.provider,
            terms.close_period,
            None,
            req.amount,
        );
        Ok(keytag)
    }

    /// What a queued want is shown as targeting: its channel's keytag,
    /// or the raw reference if that channel is gone.
    fn want_target(&self, r: &subbit_tx::queue::Ref) -> String {
        use subbit_tx::queue::Ref;
        let channels = self.lifecycle.queue().channels();
        match r {
            Ref::ById(keytag) => keytag.clone(),
            Ref::ByInput(input) => channels
                .get(input)
                .map_or_else(|| input.to_string(), |c| c.keytag()),
        }
    }

    /// Drops every queued action targeting `channel` (an `ActionRow::channel`).
    pub fn queue_drop_action(&mut self, channel: &str) -> usize {
        let refs: Vec<_> = self
            .lifecycle
            .queue()
            .wants()
            .keys()
            .filter(|r| self.want_target(r) == channel)
            .cloned()
            .collect();
        refs.iter()
            .filter(|r| self.edit(|q| q.drop_want(r)).is_some())
            .count()
    }

    fn action_rows(&self) -> Vec<ActionRow> {
        use subbit_tx::queue::Ref;
        let channels = self.lifecycle.queue().channels();
        self.lifecycle
            .queue()
            .wants()
            .iter()
            .map(|(r, want)| {
                let channel = match r {
                    Ref::ById(keytag) => channels.values().find(|c| &c.keytag() == keytag),
                    Ref::ByInput(input) => channels.get(input),
                };
                let amount = match want {
                    Want::Add { amount } => Some(*amount),
                    Want::Sub { iou } | Want::Settle { iou } => Some(iou.amount()),
                    _ => None,
                };
                ActionRow {
                    channel: self.want_target(r),
                    action: want.label(),
                    amount_text: channel
                        .zip(amount)
                        .map(|(c, n)| self.amount_text(c.constants().asset(), n)),
                    live: channel.is_some(),
                }
            })
            .collect()
    }

    /// Everything staged and in flight, in one view.
    pub fn queue_view(&self) -> QueueView {
        let open_rows = self
            .lifecycle
            .queue()
            .opens()
            .iter()
            .map(|(keytag, o)| {
                let c = o.channel();
                OpenRow {
                    keytag: keytag.clone(),
                    tag_text: crate::tag_text(c.constants().tag(), self.tag_as_text(keytag)),
                    provider: c.constants().provider().to_string(),
                    amount: c.variables().amount(),
                    amount_text: self.amount_text(c.constants().asset(), c.variables().amount()),
                    close_period_text: crate::fmt::duration(
                        c.constants().close_period().as_millis() as u64,
                    ),
                }
            })
            .collect();
        QueueView {
            opens: self.lifecycle.queue().opens().clone(),
            open_rows,
            actions: self.action_rows(),
            in_flight: self.lifecycle.sent_ids().collect(),
            in_flight_rows: self
                .lifecycle
                .sent_ids()
                .map(|h| InFlightRow {
                    id: h.to_string(),
                    tx_url: self
                        .config
                        .display
                        .explorer
                        .tx_url(&self.config.network, &h.to_string()),
                })
                .collect(),
            ready: self.lifecycle.queue().has_staged(),
        }
    }

    // --- Embedded wallet (plan-embedded-wallet.md) -----------------------
    //
    // No `Embedded`/`Backend` here -- constructing a real embedded
    // wallet needs a live Floe connection, which `Ctx` never holds (same
    // I/O-free rule as everywhere else in this module). `wasm.rs` builds
    // the actual `subbit_wallet::Embedded` at submit time, using
    // `wallet_signing_key`/`wallet_delegation` below.

    pub fn wallet_view(&self) -> WalletView {
        crate::settings::wallet::view(&self.wallet)
    }

    /// Mints a fresh key, stores it, and returns it once -- the caller
    /// must offer this for backup immediately, since it is never
    /// retrievable again except via `wallet_reveal` (which is this
    /// exact value, just re-derivable later, not a one-time secret --
    /// unlike `Keyring::generate`'s own contract, a wallet has only one
    /// key, so there's nothing wrong with being able to look at it
    /// again). Returns the serializable key itself, not a pre-formatted
    /// string -- same reasoning as `keyring_generate` returning
    /// `SigningKeyHex` rather than a string: encoding is the caller's
    /// decision (`wasm.rs`'s `walletGenerate` picks hex, via
    /// `subbit_wallet::reveal_hex`).
    pub fn wallet_generate(&mut self, seed: [u8; 32]) -> cardano_sdk::LeakableSigningKey {
        crate::settings::wallet::generate(&mut self.wallet, seed)
    }

    pub fn wallet_import(&mut self, hex: &str) -> Result<(), Error> {
        crate::settings::wallet::import(&mut self.wallet, hex)
    }

    pub fn wallet_set_delegation(&mut self, credential: Credential) {
        crate::settings::wallet::set_delegation(&mut self.wallet, credential);
    }

    pub fn wallet_clear_delegation(&mut self) {
        crate::settings::wallet::clear_delegation(&mut self.wallet);
    }

    /// Clears both the key and the delegation. See `subbit_wallet::
    /// Store::scrub`'s own doc for exactly what this does and doesn't
    /// guarantee.
    pub fn wallet_scrub(&mut self) {
        crate::settings::wallet::scrub(&mut self.wallet);
    }

    /// The held signing key, for backup -- `None` if no key is
    /// configured. Same "return the serializable value, not a string"
    /// reasoning as `wallet_generate`.
    pub fn wallet_reveal(&self) -> Option<cardano_sdk::LeakableSigningKey> {
        crate::settings::wallet::reveal(&self.wallet)
    }

    /// This wallet's address on `network` -- `None` if no key is
    /// configured yet.
    pub fn wallet_address(&self, network: NetworkId) -> Option<Address<kind::Any>> {
        crate::settings::wallet::address(&self.wallet, network)
    }

    pub fn wallet_signing_key(&self) -> Option<cardano_sdk::SigningKey> {
        self.wallet
            .signing_key
            .clone()
            .map(|key| key.into_signing_key())
    }

    pub fn wallet_delegation(&self) -> Option<Credential> {
        self.wallet.delegation.clone()
    }

    pub fn wallet_vkh(&self) -> Option<Hash28> {
        let key = self.wallet_signing_key()?;
        let hash = Hash::<28>::new(key.to_verification_key());
        Some(Hash28::from(<[u8; 28]>::from(hash)))
    }

    pub fn wallet_export(&self) -> subbit_wallet::Store {
        self.wallet.clone()
    }

    #[cfg(test)]
    pub(crate) fn test_edit<R>(&mut self, f: impl FnOnce(&mut Queue) -> R) -> R {
        self.edit(f)
    }

    #[cfg(test)]
    pub(crate) fn test_with_queue(queue: Queue) -> Self {
        Self {
            lifecycle: Lifecycle::new(queue, Default::default()),
            config: Config {
                provider_mode: true,
                ..Config::default()
            },
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wallet's own address, where `upload_reference_script` puts the validator by
    /// default: a plain output carrying the script.
    fn own_utxos(with_script: bool) -> BTreeMap<Input, Output> {
        let address: cardano_sdk::Address<cardano_sdk::address::kind::Any> =
            cardano_sdk::Address::new(
                cardano_sdk::NetworkId::from(cardano_sdk::Network::Preprod),
                cardano_sdk::Credential::from_key(Hash::<28>::from([3u8; 28])),
            )
            .into();
        let mut utxos = BTreeMap::new();
        // An ordinary output, which must never be mistaken for the script.
        utxos.insert(
            Input::new(Hash::<32>::from([1u8; 32]), 0),
            Output::to(address.clone()),
        );
        if with_script {
            utxos.insert(
                Input::new(Hash::<32>::from([2u8; 32]), 0),
                Output::to(address).with_plutus_script(subbit_tx::VALIDATOR.script.clone()),
            );
        }
        utxos
    }

    #[test]
    fn a_reference_script_in_the_wallets_own_utxos_is_found() {
        let mut ctx = Ctx::default();
        assert!(ctx.queue_reference_utxo().is_none());
        ctx.resolve_reference_among(&own_utxos(true)).unwrap();
        let (input, _) = ctx.queue_reference_utxo().expect("reference set");
        assert_eq!(input.transaction_id(), Hash::<32>::from([2u8; 32]));
    }

    #[test]
    fn without_one_the_wallets_utxos_are_an_error_and_nothing_is_set() {
        let mut ctx = Ctx::default();
        assert!(ctx.resolve_reference_among(&own_utxos(false)).is_err());
        assert!(ctx.queue_reference_utxo().is_none());
    }
    #[test]
    fn json_roundtrips() {
        let mut ctx = Ctx::default();
        ctx.keyring_generate("alice".to_string(), true, true, false, [1u8; 32])
            .unwrap();
        ctx.whitelist_add(Hash::<28>::from([1u8; 28]));

        let json = serde_json::to_string(&ctx).unwrap();
        let restored: Ctx = serde_json::from_str(&json).unwrap();

        assert_eq!(ctx.keyring_labels(), restored.keyring_labels());
        assert_eq!(ctx.whitelist(), restored.whitelist());
    }

    fn ctx_with_provider() -> Ctx {
        let mut ctx = Ctx::default();
        ctx.keyring_generate("k".into(), false, true, false, [2u8; 32])
            .unwrap();
        ctx.providers_set_manual(
            "p".into(),
            "https://p.example".into(),
            crate::ManualTerms {
                provider: Hash28::from([2u8; 28]),
                asset: Asset::Lovelace,
                close_period_secs: 900,
                confirmation_depth: 3,
            },
        );
        ctx
    }

    #[test]
    fn queue_open_takes_everything_from_terms_and_labels() {
        let mut ctx = ctx_with_provider();
        let keytag = ctx
            .queue_open(OpenRequest {
                tag: Tag::from(b"t".to_vec()),
                provider: "p".into(),
                iou: "k".into(),
                consumer: Hash28::from([1u8; 28]),
                amount: 5_000_000,
                is_tag_unicode: false,
            })
            .unwrap();
        let view = ctx.queue_view();
        assert_eq!(view.opens.len(), 1);
        assert!(view.opens.contains_key(&keytag));
        assert!(view.ready);
    }

    #[test]
    fn queue_open_names_what_is_missing() {
        let mut ctx = ctx_with_provider();
        let req = |provider: &str, iou: &str| OpenRequest {
            tag: Tag::from(b"t".to_vec()),
            provider: provider.into(),
            iou: iou.into(),
            consumer: Hash28::from([1u8; 28]),
            amount: 1,
            is_tag_unicode: false,
        };
        assert!(
            matches!(ctx.queue_open(req("nope", "k")), Err(Error::LabelNotFound(l)) if l == "nope")
        );
        assert!(
            matches!(ctx.queue_open(req("p", "nope")), Err(Error::LabelNotFound(l)) if l == "nope")
        );
    }

    #[test]
    fn saved_asset_class_drives_amount_text_and_queue_rows() {
        let mut ctx = ctx_with_provider();
        assert_eq!(ctx.amount_text(&Asset::Lovelace, 5_500_000), "5.5 ₳");
        ctx.assets_set(Asset::Lovelace, "ada".into(), 6).unwrap();
        assert_eq!(ctx.amount_text(&Asset::Lovelace, 5_500_000), "5.5 ada");
        assert!(
            ctx.assets_set(Asset::Lovelace, "bad symbol".into(), 6)
                .is_err()
        );

        ctx.queue_open(OpenRequest {
            tag: Tag::from(b"t".to_vec()),
            provider: "p".into(),
            iou: "k".into(),
            consumer: Hash28::from([1u8; 28]),
            amount: 2_000_000,
            is_tag_unicode: false,
        })
        .unwrap();
        let row = &ctx.queue_view().open_rows[0];
        assert_eq!(
            (row.amount_text.as_str(), row.close_period_text.as_str()),
            ("2 ada", "15m")
        );
        assert_eq!(row.amount, 2_000_000);
    }

    #[test]
    fn tag_unicode_flag_is_stored_editable_and_persisted() {
        let mut ctx = ctx_with_provider();
        let (tag, is_tag_unicode) = crate::parse_tag("my-service", None).unwrap();
        assert!(is_tag_unicode);
        let keytag = ctx
            .queue_open(OpenRequest {
                tag,
                provider: "p".into(),
                iou: "k".into(),
                consumer: Hash28::from([1u8; 28]),
                amount: 1_000_000,
                is_tag_unicode,
            })
            .unwrap();
        assert_eq!(ctx.queue_view().open_rows[0].tag_text, "my-service");

        ctx.channel_set_tag_unicode(&keytag, false);
        assert_eq!(
            ctx.queue_view().open_rows[0].tag_text,
            hex::encode("my-service")
        );
        ctx.channel_set_tag_unicode(&keytag, true);

        let restored: Ctx = serde_json::from_str(&serde_json::to_string(&ctx).unwrap()).unwrap();
        assert_eq!(restored.channel_meta(&keytag).meta.tag_as_text, Some(true));
        assert!(restored.tag_as_text(&keytag));
        assert!(
            !restored.tag_as_text("unknown"),
            "the global default is hex"
        );
    }

    #[test]
    fn global_tag_default_with_per_channel_overrides() {
        let mut ctx = ctx_with_provider();
        assert!(!ctx.config().display.tags_as_text, "hex by default");
        let open = |ctx: &mut Ctx, tag: &str, is_tag_unicode| {
            ctx.queue_open(OpenRequest {
                tag: Tag::from(tag.as_bytes().to_vec()),
                provider: "p".into(),
                iou: "k".into(),
                consumer: Hash28::from([1u8; 28]),
                amount: 1_000_000,
                is_tag_unicode,
            })
            .unwrap()
        };
        // Opened as hex under a hex default: nothing to record.
        let a = open(&mut ctx, "aa", false);
        assert_eq!(ctx.channel_meta(&a).meta.tag_as_text, None);
        // Opened as text: an override.
        let b = open(&mut ctx, "bb", true);
        assert_eq!(ctx.channel_meta(&b).meta.tag_as_text, Some(true));
        assert!(ctx.tag_overridden(&b) && !ctx.tag_overridden(&a));

        // The global default moves every channel without its own choice.
        ctx.config_set_tags_as_text(true);
        assert!(ctx.tag_as_text(&a) && ctx.tag_as_text(&b));
        assert!(!ctx.tag_overridden(&a) && !ctx.tag_overridden(&b));
        let texts = |ctx: &Ctx| {
            let mut v: Vec<String> = ctx
                .queue_view()
                .open_rows
                .into_iter()
                .map(|r| r.tag_text)
                .collect();
            v.sort();
            v
        };
        assert_eq!(texts(&ctx), vec!["aa", "bb"]);

        // Flipping a channel away from the default records an override ...
        ctx.channel_set_tag_unicode(&a, false);
        assert_eq!(ctx.channel_meta(&a).meta.tag_as_text, Some(false));
        assert!(ctx.tag_overridden(&a));
        assert_eq!(texts(&ctx), vec![hex::encode("aa"), "bb".into()]);
        // ... and flipping it back to the default clears it.
        ctx.channel_set_tag_unicode(&a, true);
        assert_eq!(ctx.channel_meta(&a).meta.tag_as_text, None);

        // The global default persists with the store.
        let restored: Ctx = serde_json::from_str(&serde_json::to_string(&ctx).unwrap()).unwrap();
        assert!(restored.config().display.tags_as_text);
    }

    #[test]
    fn a_view_can_override_display_settings_without_storing_them() {
        let ctx = Ctx::default();
        let d = ctx
            .display_with(Some(r#"{"time":"absolute","group_repeats":false}"#))
            .unwrap();
        assert_eq!(d.time, crate::fmt::TimeStyle::Absolute);
        assert!(!d.group_repeats);
        assert_eq!(d.precision, ctx.config().display.precision, "the rest kept");
        assert!(ctx.config().display.group_repeats, "nothing stored");
        assert_eq!(ctx.display_with(None).unwrap(), ctx.config().display);
        assert!(ctx.display_with(Some(r#"{"time":"sideways"}"#)).is_err());
    }

    #[test]
    fn state_cells_follow_the_display_settings() {
        use subbit_index_dto_http::Stagish;
        let mut ctx = Ctx::default();
        let class = ctx.assets.class(&subbit_core::Asset::Lovelace);
        let opened = Stagish::Opened {
            amount: 2_239_000,
            subbed: 20_910_000,
        };
        let sym = &class.symbol;
        assert_eq!(
            ctx.state_cells(&opened, false, true, &class, 0).text(),
            format!("Opened 2.239 · 20.91 {sym}")
        );
        let mut d = ctx.config.display.clone();
        d.state.short_stage = true;
        d.state.currency = false;
        d.state.subbed = false;
        ctx.config_set_display(d.clone());
        assert_eq!(
            ctx.state_cells(&opened, false, true, &class, 0).text(),
            "● 2.239"
        );
        d.state.funds = false;
        ctx.config_set_display(d);
        assert_eq!(ctx.state_cells(&opened, false, true, &class, 0).text(), "●");
        assert_eq!(
            ctx.state_cells(&Stagish::Ended, true, false, &class, 0)
                .text(),
            "↩",
            "an end from Closed reads as elapsed"
        );
        let closed = Stagish::Closed {
            amount: 1,
            subbed: 0,
            elapse_at: 240_000,
        };
        assert_eq!(
            ctx.state_cells(&closed, false, true, &class, 0).text(),
            "○ ↩ in 4m"
        );
        assert_eq!(
            ctx.state_cells(&closed, false, false, &class, 0).text(),
            "○",
            "elapse only while live"
        );
    }

    #[test]
    fn old_store_text_flag_still_means_text() {
        // A store from before the global default: `is_tag_unicode: true`,
        // and no `display` in its config.
        let mut json = serde_json::to_value(Ctx::default()).unwrap();
        json["metas"] = serde_json::json!({
            "entries": [{ "channel": "kt", "meta": { "is_tag_unicode": true } }]
        });
        json["config"].as_object_mut().unwrap().remove("display");
        let ctx: Ctx = serde_json::from_value(json).unwrap();
        assert!(!ctx.config().display.tags_as_text);
        assert!(ctx.tag_as_text("kt") && ctx.tag_overridden("kt"));
        assert!(!ctx.tag_as_text("other"));
    }

    #[test]
    fn config_rejects_unknown_network_and_provider_mode_gates_admin() {
        let mut ctx = Ctx::default();
        assert!(
            ctx.config_set_floe("http://x".into(), "nonsense".into())
                .is_err()
        );
        assert_eq!(ctx.config().floe_url, "https://floe.kompact.io");
        ctx.config_set_floe(" http://x ".into(), "mainnet".into())
            .unwrap();
        assert_eq!(ctx.config().floe_url, "http://x");
        assert_eq!(ctx.lineage_source(), LineageSource::Floe);
        ctx.config_set_index(" http://i ".into());
        assert_eq!(ctx.config().index_url, "http://i");
        assert_eq!(ctx.lineage_source(), LineageSource::Index);
        let epoch = ctx.sync_epoch;
        ctx.config_set_index("".into());
        assert_eq!(ctx.lineage_source(), LineageSource::Floe);
        assert!(
            ctx.sync_epoch > epoch,
            "a source change orphans running refreshes"
        );
        assert!(ctx.config().matches_wallet_network(1));
        assert!(!ctx.config().matches_wallet_network(0));

        let sig = subbit_core::Signature::from([0u8; 64]);
        assert!(matches!(
            ctx.sub("k", None, 1, sig),
            Err(Error::ProviderModeOff)
        ));
    }

    #[test]
    fn providers_ingest_parses_terms_and_stamps_time() {
        let mut ctx = Ctx::default();
        let terms = serde_json::to_string(&terms_with_reference_script(None)).unwrap();
        ctx.providers_ingest("p".into(), "http://p".into(), &terms, 42)
            .unwrap();
        let (_, entry) = &ctx.providers_list()[0];
        assert_eq!(entry.fetched_at, Some(42));
        assert!(
            ctx.providers_ingest("q".into(), "http://q".into(), "{", 0)
                .is_err()
        );
    }

    #[test]
    fn keys_warm_up_a_slice_at_a_time() {
        let mut ctx = Ctx::default();
        for i in 1..=3u8 {
            ctx.keyring_add(
                format!("k{i}"),
                SigningKeyHex::from_seed([i; 32]),
                true,
                true,
                false,
            )
            .unwrap();
        }
        assert!(!ctx.warm_keys(2));
        assert!(ctx.warm_keys(2));
        assert!(ctx.warm_keys(0));
    }

    /// A store saved before the lifecycle holds a bare `Queue` under `queue`: it loads, wants
    /// and all.
    #[test]
    fn an_old_store_with_a_bare_queue_still_loads() {
        use crate::admin::tests::{ctx_with_channels, keytag, opened};
        let mut ctx = ctx_with_channels(vec![(1, opened(5_000_000)), (2, opened(5_000_000))]);
        ctx.queue_propose_by_id(keytag(1), Want::Close).unwrap();
        ctx.queue_propose_by_id(keytag(2), Want::Add { amount: 1 })
            .unwrap();
        let mut json = serde_json::to_value(&ctx).unwrap();
        let queue = json.as_object_mut().unwrap().remove("lifecycle").unwrap()["queue"].take();
        json["queue"] = queue;
        let restored: Ctx = serde_json::from_value(json).unwrap();
        let again: Ctx = serde_json::from_str(&serde_json::to_string(&ctx).unwrap()).unwrap();
        assert_eq!(again.queue_pending_keytags(), ctx.queue_pending_keytags());
        assert!(restored.queue_has_staged());
        assert_eq!(
            restored.queue_pending_keytags(),
            ctx.queue_pending_keytags()
        );
        assert_eq!(restored.queue_txos().len(), 2);
        assert!(!restored.queue_in_flight());
    }

    #[test]
    fn a_submit_works_on_a_copy_and_locks_the_queue_meanwhile() {
        let mut ctx = Ctx::default();
        let work = ctx.submit_begin().unwrap();
        assert!(matches!(ctx.submit_begin(), Err(Error::SubmitBusy)));
        assert!(matches!(
            ctx.queue_want("kt", Want::Close),
            Err(Error::SubmitBusy)
        ));
        assert!(work.editable().is_ok());
        ctx.submit_finish(work);
        assert!(ctx.editable().is_ok());
        assert!(ctx.submit_begin().is_ok());
    }

    #[test]
    fn lineage_needs_a_snapshot() {
        assert!(matches!(
            Ctx::default().lineage(3, None),
            Err(Error::NotFetched)
        ));
    }

    #[test]
    fn default_whitelist_is_this_builds_validator() {
        assert!(
            Ctx::default()
                .whitelist()
                .contains(&subbit_tx::VALIDATOR.hash)
        );
    }

    fn validator_utxo(tx_hash: [u8; 32], index: u32) -> Utxo {
        let address: Address<kind::Any> =
            subbit_tx::validator::address(NetworkId::from(cardano_sdk::Network::Preprod), None)
                .into();
        Utxo {
            txo_ref: floe_dto_http::query::TxoRef {
                hash: tx_hash,
                index: index as u16,
            },
            output: floe_dto_http::cardano::TxOutput {
                address: floe_dto_http::query::Address(address.to_string().parse().unwrap()),
                coin: 5_000_000,
                assets: vec![],
                datum: None,
                script: Some(floe_dto_http::cardano::Script {
                    lang: floe_dto_http::cardano::ScriptLang::PlutusV3,
                    cbor: subbit_tx::VALIDATOR.script.script().to_vec(),
                }),
            },
            block_ref: floe_dto_http::query::ChainPoint {
                slot: 0,
                hash: vec![],
                height: 0,
                timestamp: 0,
            },
            spent_by: None,
        }
    }

    fn terms_with_reference_script(
        output_ref: Option<subbit_l2_dto::OutputRef>,
    ) -> subbit_l2_dto::Terms {
        subbit_l2_dto::Terms {
            network: subbit_l2_dto::Network::Preprod,
            script: Hash28::from([1u8; 28]),
            asset: Asset::Lovelace,
            provider: Hash28::from([2u8; 28]),
            close_period: Duration::from_secs(900),
            confirmation_depth: 3,
            min_iou_amount: 500,
            catalog: subbit_l2_dto::Catalog { resources: vec![] },
            reference_script: output_ref,
        }
    }

    #[test]
    fn set_reference_utxo_from_terms_finds_and_sets_the_matching_utxo() {
        let output_ref = subbit_l2_dto::OutputRef {
            tx_hash: subbit_core::Hash32::from([9u8; 32]),
            index: 2,
        };
        let terms = terms_with_reference_script(Some(output_ref));
        let items = vec![validator_utxo([1u8; 32], 0), validator_utxo([9u8; 32], 2)];

        let mut ctx = Ctx::default();
        ctx.queue_set_reference_utxo_from_terms(&terms, &items)
            .expect("the matching utxo is right there in items");
        assert_eq!(
            ctx.queue_reference_utxo().unwrap().0.transaction_id(),
            Hash::<32>::from([9u8; 32])
        );
    }

    #[test]
    fn set_reference_utxo_from_terms_errors_without_a_published_reference_script() {
        let terms = terms_with_reference_script(None);
        let mut ctx = Ctx::default();
        assert!(
            ctx.queue_set_reference_utxo_from_terms(&terms, &[])
                .is_err()
        );
    }

    #[test]
    fn set_reference_utxo_from_terms_errors_when_not_among_the_given_items() {
        let output_ref = subbit_l2_dto::OutputRef {
            tx_hash: subbit_core::Hash32::from([9u8; 32]),
            index: 2,
        };
        let terms = terms_with_reference_script(Some(output_ref));
        let items = vec![validator_utxo([1u8; 32], 0)];

        let mut ctx = Ctx::default();
        assert!(
            ctx.queue_set_reference_utxo_from_terms(&terms, &items)
                .is_err()
        );
    }
}
