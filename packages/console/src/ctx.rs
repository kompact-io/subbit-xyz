//! `Ctx`: the full application model every UI sits on. Methods take/
//! return already-typed domain values, never raw hex/JSON -- parsing
//! is each UI's own job.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use cardano_sdk::{
    Address, Credential, Hash, Input, NetworkId, Output, Transaction, address::kind,
    transaction::state::ReadyForSigning,
};
use floe_dto_http::query::Utxo;
use subbit_core::{Duration, Hash28, Tag, VerifyingKey};
use subbit_l1_dto::{Asset, Constants};
use subbit_tx::{
    Bounds, Channel, Open,
    queue::{BuildError, Queue},
    step::{Want, Will},
};

use crate::Config;
use crate::channels::{Match, Status};
use crate::{
    Consumers, Error, IouKeys, Keyring, ProviderEntry, Providers, SigningKeyHex, WalletView,
    Whitelist,
};

/// `BuildError::Empty` means "nothing eligible to pick," which includes
/// everything staged being not yet legal at `now` (see `Queue::pick`'s own
/// doc) -- indistinguishable, from a caller's perspective, from the queue
/// being empty outright. Mapped to `Error::NothingStaged` rather than the
/// generic `Error::Queue` so callers that already treat that variant as
/// benign (e.g. `canary::chain`'s own submit wrapper) keep doing so here
/// too, instead of this new not-yet-legal case surfacing as a hard error.
fn queue_error(e: BuildError) -> Error {
    match e {
        BuildError::Empty => Error::NothingStaged,
        other => Error::Queue(other.to_string()),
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
#[derive(Debug, Clone, serde::Serialize)]
pub struct QueueView {
    pub opens: BTreeMap<String, Open>,
    /// `opens`, flattened for display.
    pub open_rows: Vec<OpenRow>,
    /// Queued actions on existing channels (Add, Close, Elapse, End, Sub, Settle).
    pub actions: Vec<ActionRow>,
    /// Tx ids built and submitted, not yet confirmed.
    pub in_flight: Vec<Hash<32>>,
    /// Whether anything is staged to submit.
    pub ready: bool,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Ctx {
    keyring: Keyring,
    consumers: Consumers,
    iou_keys: IouKeys,
    providers: Providers,
    #[serde(default)]
    queue: Queue,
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
    /// Last Floe snapshot -- session-only, never persisted.
    #[serde(skip)]
    history: Option<floe_dto_http::query::SearchUtxosResponse>,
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

    pub fn queue_refresh_txos(&mut self, network: &str, utxos: impl IntoIterator<Item = Utxo>) {
        let network_parameters =
            subbit_tx::NetworkParameters::for_network(network).unwrap_or_else(|_| {
                subbit_tx::NetworkParameters::for_network("preprod").expect("preprod always parses")
            });
        let old_settings = self.queue.settings().clone();
        let mut settings = subbit_tx::queue::Settings::new(
            network_parameters,
            old_settings.build_config().clone(),
        );
        if let Some((input, output)) = old_settings.reference_utxo().cloned() {
            let _ = settings.set_reference_utxo(input, output);
        }
        if let Some(change_address) = old_settings.change_address().cloned() {
            settings.set_change_address(change_address);
        }

        let opens: Vec<Open> = self.queue.opens().values().cloned().collect();
        // Drained by `Ref`, not a frozen `Input` -- a want staged
        // `propose_by_id` (`Ref::ById`) re-resolves against whichever
        // utxo backs its channel in the *new* set below, surviving
        // that channel's own utxo having moved since it was staged
        // (e.g. a concurrent `subbit-claim` Sub/Settle on the same
        // channel). A want staged plain `propose` (`Ref::ByInput`)
        // keeps the old behavior: gone if that exact utxo is gone.
        let wants = self.queue.drain_wants();

        let mut queue = Queue::from_settings(settings);
        let mut map = BTreeMap::new();
        for utxo in utxos {
            if let Ok((input, output)) = crate::floe::to_input_output(&utxo) {
                map.insert(input, output);
            }
        }
        let _ = queue.add_utxos(map);
        for open in opens {
            queue.add_open(open);
        }
        for (r, want) in wants {
            let _ = queue.propose_ref(r, want);
        }
        self.queue = queue;
    }

    pub fn queue_txos(&self) -> &BTreeMap<Input, Channel> {
        self.queue.channels()
    }

    pub fn dashboard(&self) -> Vec<Status> {
        crate::statuses(
            self.queue.channels(),
            &self.consumers,
            &self.iou_keys,
            &self.keyring,
        )
    }

    pub fn channels_lineage(
        &self,
        items: Vec<Utxo>,
        ledger_tip: floe_dto_http::query::ChainPoint,
        default_confirmation_depth: u32,
        active_signer: Option<Hash28>,
    ) -> crate::LineageView {
        let output = subbit_index::lineage::reconstruct(
            items,
            ledger_tip,
            &subbit_floe::ChannelSpec {
                validator_hash: <[u8; 28]>::from(subbit_tx::VALIDATOR.hash),
                min_ada_buffer: subbit_tx::MIN_ADA_BUFFER,
            },
        );
        crate::channels::lineage::group(
            output,
            |constants| {
                self.providers
                    .by_provider(constants.provider())
                    .into_iter()
                    .find_map(|(_, entry)| entry.terms.as_ref().map(|t| t.confirmation_depth))
                    .unwrap_or(default_confirmation_depth)
            },
            |constants| {
                crate::channels::brief::brief(
                    constants,
                    &self.consumers,
                    &self.iou_keys,
                    &self.keyring,
                    &self.providers,
                    active_signer,
                )
            },
            |constants, n| self.amount_text(constants.asset(), n),
            self.queue.channels(),
        )
    }

    pub fn queue_opens(&self) -> &BTreeMap<String, Open> {
        self.queue.opens()
    }

    pub fn queue_wills(&self) -> BTreeMap<Input, Will> {
        self.queue.wills()
    }

    pub fn queue_picked_wills(&self) -> BTreeMap<Input, Will> {
        self.queue.picked_wills()
    }

    pub fn queue_picked_opens(&self) -> &BTreeMap<String, Open> {
        self.queue.picked_opens()
    }

    pub fn queue_propose(&mut self, input: Input, want: Want) -> Result<(), Error> {
        self.queue
            .propose(input, want)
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
        self.queue
            .propose_by_id(keytag, want)
            .map_err(|e| Error::Queue(e.to_string()))
    }

    /// Queues `want` on the channel `keytag`. A channel takes one action
    /// per transaction, so an action already queued for it is replaced;
    /// that earlier action's name is returned so a UI can say so.
    pub fn queue_want(&mut self, keytag: &str, want: Want) -> Result<Option<&'static str>, Error> {
        let replaced = self
            .queue
            .wants()
            .iter()
            .find(|(r, _)| self.want_target(r) == keytag)
            .map(|(_, w)| w.label());
        self.queue_propose_by_id(keytag.to_string(), want)?;
        Ok(replaced)
    }

    pub fn queue_drop_intent(&mut self, input: &Input) -> bool {
        self.queue.drop_intent(input).is_some()
    }

    pub fn queue_drop_all_intents(&mut self) {
        self.queue.drop_all_intents();
    }

    pub fn queue_evict_invalid(&mut self) -> BTreeMap<subbit_tx::queue::Ref, Want> {
        self.queue.evict_invalid()
    }

    /// Unlike `queue_wills().is_empty()`, this doesn't require resolving
    /// every staged want against a real `Bounds` -- a staged `Close`/
    /// `Elapse` (unresolvable before a real `pick`) still counts.
    pub fn queue_has_staged(&self) -> bool {
        self.queue.has_staged()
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
        self.queue
            .add_open(subbit_tx::Open::new(channel, delegation));
    }

    pub fn queue_drop_open(&mut self, keytag: &str) -> bool {
        self.queue.drop_open(keytag).is_some()
    }

    pub fn queue_drop_all_opens(&mut self) {
        self.queue.drop_all_opens();
    }

    pub fn queue_set_reference_utxo(&mut self, utxo: Utxo) -> Result<(), Error> {
        let (input, output) =
            crate::floe::to_input_output(&utxo).map_err(|e| Error::Queue(e.to_string()))?;
        self.queue
            .settings_mut()
            .set_reference_utxo(input, output)
            .map_err(|e| Error::Queue(e.to_string()))
    }

    pub fn queue_reference_utxo(&self) -> Option<&(Input, Output)> {
        self.queue.settings().reference_utxo()
    }

    pub fn queue_clear_reference_utxo(&mut self) {
        self.queue.settings_mut().clear_reference_utxo();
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
        self.queue.settings_mut().set_change_address(change_address);
    }

    pub fn queue_change_address(&self) -> Option<&Address<kind::Any>> {
        self.queue.settings().change_address()
    }

    pub fn queue_pick(&mut self, bounds: Bounds) -> Result<(), Error> {
        self.queue.pick(bounds).map_err(queue_error)
    }

    pub fn queue_unpick(&mut self) {
        self.queue.unpick();
    }

    pub fn queue_build(
        &mut self,
        fuel: &BTreeMap<Input, Output>,
    ) -> Result<Transaction<ReadyForSigning>, Error> {
        self.queue
            .build(fuel)
            .map_err(|e| Error::Queue(e.to_string()))
    }

    pub fn queue_pick_and_build(
        &mut self,
        bounds: Bounds,
        fuel: &BTreeMap<Input, Output>,
    ) -> Result<Transaction<ReadyForSigning>, Error> {
        self.queue.pick_and_build(bounds, fuel).map_err(queue_error)
    }

    pub fn queue_build_config(&self) -> &subbit_tx::queue::BuildConfig {
        self.queue.settings().build_config()
    }

    pub fn queue_set_build_config(&mut self, config: subbit_tx::queue::BuildConfig) {
        self.queue.settings_mut().set_build_config(config);
    }

    /// Every outstanding batch's own tx id, still awaiting
    /// `queue_finalize`/`queue_rollback`.
    pub fn queue_in_flight_ids(&self) -> Vec<Hash<32>> {
        self.queue.in_flight_ids().collect()
    }

    /// Whether any batch is still awaiting `queue_finalize`/
    /// `queue_rollback`.
    pub fn queue_in_flight(&self) -> bool {
        self.queue.in_flight()
    }

    /// Confirms `id`'s batch actually landed -- drops it for good.
    pub fn queue_finalize(&mut self, id: Hash<32>) -> bool {
        self.queue.finalize(id)
    }

    /// `id`'s batch was rejected or abandoned -- restages it back into
    /// the queue's own pending Wills/Opens.
    pub fn queue_rollback(&mut self, id: Hash<32>) -> bool {
        self.queue.rollback(id)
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
        self.config = candidate;
        Ok(())
    }

    pub fn config_set_provider_mode(&mut self, on: bool) {
        self.config.provider_mode = on;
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
            .queue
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

    // --- Per-channel extras ---------------------------------------------

    pub fn channel_meta(&self, keytag: &str) -> crate::ChannelMeta {
        self.metas.get(keytag)
    }

    /// Show this channel's tag as text (`true`) or hex.
    pub fn channel_set_tag_unicode(&mut self, keytag: &str, on: bool) {
        self.metas.update(keytag, |e| e.is_tag_unicode = on);
    }

    // --- Floe snapshot -----------------------------------------------------

    /// The one Floe fetch every view is computed from: full history at
    /// every whitelisted validator, kept as this session's snapshot, with
    /// its live subset loaded into the queue. Returns the live txo count.
    pub async fn refresh(
        &mut self,
        backend: &mut impl floe_client::Backend,
    ) -> Result<usize, Error> {
        let mut validators = self.whitelist.hashes().clone();
        if validators.is_empty() {
            validators.insert(subbit_tx::VALIDATOR.hash);
        }
        let (items, ledger_tip) = crate::discover_history(backend, &validators)
            .await
            .map_err(|e| Error::Floe(e.to_string()))?;
        let live: Vec<Utxo> = items
            .iter()
            .filter(|u| u.spent_by.is_none())
            .cloned()
            .collect();
        let n = live.len();
        let network = self.config.network.clone();
        self.queue_refresh_txos(&network, live);
        self.history = Some(floe_dto_http::query::SearchUtxosResponse {
            items,
            ledger_tip,
            next_token: None,
        });
        Ok(n)
    }

    /// Full lineage of the last `refresh`.
    pub fn lineage(
        &self,
        default_confirmation_depth: u32,
        active_signer: Option<Hash28>,
    ) -> Result<crate::LineageView, Error> {
        let h = self.history.as_ref().ok_or(Error::NotFetched)?;
        let mut view = self.channels_lineage(
            h.items.clone(),
            h.ledger_tip.clone(),
            default_confirmation_depth,
            active_signer,
        );
        for c in &mut view.channels {
            c.is_tag_unicode = self.metas.get(&c.keytag).meta.is_tag_unicode;
            c.tag_text = crate::tag_text(c.constants.tag(), c.is_tag_unicode);
        }
        Ok(view)
    }

    /// Points the queue at a reference script live in the last snapshot:
    /// a known provider's published one first, else one we host ourselves.
    pub fn resolve_reference(&mut self) -> Result<crate::ReferenceSource, Error> {
        let live: Vec<Utxo> = self
            .history
            .as_ref()
            .ok_or(Error::NotFetched)?
            .items
            .iter()
            .filter(|u| u.spent_by.is_none())
            .cloned()
            .collect();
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
        self.metas
            .update(&keytag, |e| e.is_tag_unicode = req.is_tag_unicode);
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
        let channels = self.queue.channels();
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
            .queue
            .wants()
            .keys()
            .filter(|r| self.want_target(r) == channel)
            .cloned()
            .collect();
        refs.iter()
            .filter(|r| self.queue.drop_want(r).is_some())
            .count()
    }

    fn action_rows(&self) -> Vec<ActionRow> {
        use subbit_tx::queue::Ref;
        let channels = self.queue.channels();
        self.queue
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
            .queue
            .opens()
            .iter()
            .map(|(keytag, o)| {
                let c = o.channel();
                OpenRow {
                    keytag: keytag.clone(),
                    tag_text: crate::tag_text(
                        c.constants().tag(),
                        self.metas.get(keytag).meta.is_tag_unicode,
                    ),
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
            opens: self.queue.opens().clone(),
            open_rows,
            actions: self.action_rows(),
            in_flight: self.queue.in_flight_ids().collect(),
            ready: self.queue.has_staged(),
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
    pub(crate) fn test_with_queue(queue: Queue) -> Self {
        Self {
            queue,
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
        assert!(restored.channel_meta(&keytag).meta.is_tag_unicode);
        assert!(
            !restored.channel_meta("unknown").meta.is_tag_unicode,
            "default is false"
        );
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
