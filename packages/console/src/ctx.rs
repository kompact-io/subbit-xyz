//! `Ctx`: the application model every UI sits on. Takes and returns typed
//! values; parsing is each UI's job.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::VecDeque;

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
    // Via a `Value`, not an untagged enum: the queue's (de)serializers don't
    // survive serde's untagged buffering.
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

pub struct OpenRequest {
    pub tag: Tag,
    /// Its `Terms` must be known.
    pub provider: String,
    pub iou: String,
    pub consumer: Hash28,
    pub amount: u64,
    /// See `crate::parse_tag`.
    pub is_tag_unicode: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ProviderRow {
    pub label: String,
    pub base_url: String,
    pub has_terms: bool,
    /// `3m ago`; absent for terms entered by hand or never fetched.
    pub fetched_text: Option<String>,
}

/// Raw values alongside their text.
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
    /// Its keytag, or the utxo if the channel is gone.
    pub channel: String,
    pub action: &'static str,
    pub amount_text: Option<String>,
    /// A refresh can drop it.
    pub live: bool,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Ctx {
    keyring: Keyring,
    consumers: Consumers,
    iou_keys: IouKeys,
    providers: Providers,
    /// Pre-lifecycle stores hold a bare `Queue` under `queue`.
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
    /// Final and refused txs, newest first, at most `HISTORY_CAP`.
    #[serde(default)]
    history: VecDeque<crate::TxRecord>,
    /// Last Floe fetch. Session-only.
    #[serde(skip)]
    live: Option<Vec<Utxo>>,
    /// Known providers' published reference scripts, unspent, from the same fetch as `live`.
    #[serde(skip)]
    references: Vec<Utxo>,
    /// What `lineage()` reads, in either mode. Not stored: hosts carry it via
    /// `sync_state_export`/`sync_state_import`.
    #[serde(skip)]
    follower: subbit_index_client::Follower,
    /// Floe mode: the in-process `IndexState`. Carried like `follower`.
    #[serde(skip)]
    local: crate::refresh::LocalIndex,
    /// Bumped on lineage source change, so an earlier refresh can't land after.
    #[serde(skip)]
    sync_epoch: u64,
    #[serde(skip)]
    refreshing: bool,
    /// A submit works on a copy of the queue (`submit_begin`).
    #[serde(skip)]
    submitting: bool,
    /// Landings and rollbacks `submit` saw, until [`Ctx::take_landed`]. Session-only.
    #[serde(skip)]
    landed: Vec<Landing>,
}

/// One of our txs landing, or its block rolling back (same id), for a host
/// keeping its own record (canary telemetry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Landing {
    Landed(subbit_tx::lifecycle::Landed),
    RolledBack(Hash<32>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum LineageSource {
    Index,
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

    /// `seed`: host-supplied entropy; the engine never draws its own.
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

    /// For backup, like `wallet_reveal`.
    pub fn keyring_reveal(&self, label: &str) -> Option<&SigningKeyHex> {
        self.keyring.get(label)
    }

    /// A backup of only what nothing else can restore: keys, the address book,
    /// provider URLs (`Providers::essentials`) and settings. Channels come back
    /// from the chain and terms from the providers; the queue, asset symbols and
    /// channel display extras are dropped. Imports like a full export.
    pub fn essentials(&self) -> Ctx {
        Ctx {
            keyring: self.keyring.clone(),
            wallet: self.wallet.clone(),
            consumers: self.consumers.clone(),
            iou_keys: self.iou_keys.clone(),
            providers: self.providers.essentials(),
            whitelist: self.whitelist.clone(),
            config: self.config.clone(),
            ..Ctx::default()
        }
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

    // --- Whitelisted validators ------------------------------------------

    pub fn whitelist_add(&mut self, script_hash: Hash<28>) {
        self.whitelist.add(script_hash);
    }

    pub fn whitelist_remove(&mut self, script_hash: &Hash<28>) -> bool {
        self.whitelist.remove(script_hash)
    }

    pub fn whitelist(&self) -> &BTreeSet<Hash<28>> {
        self.whitelist.hashes()
    }

    // --- Queue -----------------------------------------------------------

    /// Through the lifecycle, which checks what is built against it; its
    /// reports are logged and dropped.
    fn edit<R>(&mut self, f: impl FnOnce(&mut Queue) -> R) -> R {
        let (r, events) = self.lifecycle.edit(f);
        for event in events {
            event.emit();
        }
        r
    }

    /// Since the last call, oldest first.
    pub fn take_landed(&mut self) -> Vec<Landing> {
        std::mem::take(&mut self.landed)
    }

    pub(crate) fn record_landed(&mut self, landings: Vec<Landing>) {
        self.landed.extend(landings);
    }

    /// 0 before the first sighting.
    pub fn lifecycle_tip(&self) -> u64 {
        self.lifecycle.tip()
    }

    pub(crate) fn lifecycle(&self) -> &Lifecycle {
        &self.lifecycle
    }

    pub(crate) fn lifecycle_mut(&mut self) -> &mut Lifecycle {
        &mut self.lifecycle
    }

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

    /// The queue is long-lived and owns replacing them (`Queue::replace_utxos`).
    pub fn queue_refresh_txos(&mut self, network: &str, utxos: impl IntoIterator<Item = Utxo>) {
        let network_parameters = if network == crate::config::DEVNET_NETWORK {
            // Never build private-network transactions with public parameters.
            let Some(profile) = self.config.devnet.as_ref() else {
                return;
            };
            profile.parameters.clone()
        } else {
            subbit_tx::NetworkParameters::for_network(network).unwrap_or_else(|_| {
                subbit_tx::NetworkParameters::for_network("preprod").expect("preprod always parses")
            })
        };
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

    /// Bound to whichever utxo backs `keytag` at each `queue_pick`, not frozen
    /// to one input.
    pub fn queue_propose_by_id(
        &mut self,
        keytag: impl Into<String>,
        want: Want,
    ) -> Result<(), Error> {
        self.edit(|q| q.propose_by_id(keytag, want))
            .map_err(|e| Error::Queue(e.to_string()))
    }

    /// A channel takes one action per tx, so an already-queued one is
    /// replaced; its name is returned.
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

    pub fn queue_pending_keytags(&self) -> std::collections::BTreeSet<String> {
        self.lifecycle.queue().pending_keytags()
    }

    /// Unlike `queue_wills().is_empty()`, needs no `Bounds`: a staged
    /// `Close`/`Elapse` counts.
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

    pub fn queue_set_reference_utxo_typed(
        &mut self,
        input: Input,
        output: Output,
    ) -> Result<(), Error> {
        self.edit(|q| q.settings_mut().set_reference_utxo(input, output))
            .map_err(|e| Error::Queue(e.to_string()))
    }

    /// `upload_reference_script` puts one at the wallet's address, which
    /// `resolve_reference`'s validator-address search never sees. `Err` if
    /// none of `utxos` carries the validator.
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

    /// Built and not yet final (next in line or sent).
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

    pub fn config_set_devnet(
        &mut self,
        floe: String,
        index: String,
        profile: crate::config::Devnet,
    ) {
        self.edit(|q| {
            q.settings_mut()
                .set_network_parameters(profile.parameters.clone());
        });
        self.config.devnet = Some(profile);
        self.config.network = crate::config::DEVNET_NETWORK.to_string();
        self.config.floe_url = floe;
        self.config.index_url = index;
        self.sync_reset();
    }

    /// The held view is dropped: it belongs to the old index.
    pub fn config_set_index(&mut self, url: String) {
        self.config.index_url = url.trim().to_string();
        self.sync_reset();
    }

    /// Also orphans any refresh still running.
    fn sync_reset(&mut self) {
        self.follower = subbit_index_client::Follower::new();
        self.local.clear();
        self.sync_epoch += 1;
    }

    /// The index server when an index URL is set, else Floe directly.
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

    /// Channels with their own choice keep it.
    pub fn config_set_tags_as_text(&mut self, on: bool) {
        self.config.display.tags_as_text = on;
    }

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

    // --- Asset classes ---------------------------------------------------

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

    pub fn assets_saved(&self) -> &[crate::AssetClass] {
        self.assets.saved()
    }

    /// See `fmt::parse_amount` for accepted forms.
    pub fn parse_amount(&self, asset: &subbit_core::Asset, input: &str) -> Result<u64, Error> {
        crate::fmt::parse_amount(&self.assets.class(asset), input)
    }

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

    /// e.g. `10.5 usd`.
    pub fn amount_text(&self, asset: &subbit_core::Asset, n: u64) -> String {
        crate::fmt::amount(&self.assets.class(asset), n)
    }

    /// Per display settings, for reading only; `amount_text` is exact.
    pub fn amount_display(&self, asset: &subbit_core::Asset, n: u64) -> String {
        let class = self.assets.class(asset);
        let d = &self.config.display;
        format!(
            "{} {}",
            crate::fmt::number(&class, n, d.precision, d.notation),
            class.symbol
        )
    }

    /// Its symbol, then what it is on chain.
    pub fn asset_text(&self, asset: &subbit_core::Asset) -> String {
        let symbol = self.assets.class(asset).symbol;
        match asset {
            subbit_core::Asset::Lovelace => format!("{symbol} (lovelace)"),
            subbit_core::Asset::Native { hash, name } => {
                format!("{symbol} ({hash}.{})", hex::encode(name))
            }
        }
    }

    // --- Per-channel extras -----------------------------------------------

    pub fn channel_meta(&self, keytag: &str) -> crate::ChannelMeta {
        self.metas.get(keytag)
    }

    /// Its own choice, else the global `config::Display::tags_as_text`.
    pub fn tag_as_text(&self, keytag: &str) -> bool {
        self.metas
            .get(keytag)
            .meta
            .tag_as_text
            .unwrap_or(self.config.display.tags_as_text)
    }

    pub fn tag_overridden(&self, keytag: &str) -> bool {
        self.tag_as_text(keytag) != self.config.display.tags_as_text
    }

    /// Choosing what the global default shows clears the override.
    pub fn channel_set_tag_unicode(&mut self, keytag: &str, on: bool) {
        let global = self.config.display.tags_as_text;
        self.metas
            .update(keytag, |e| e.tag_as_text = (on != global).then_some(on));
    }

    /// `id` is a `ChannelRow::id`. `tz_offset_min`: viewer's minutes east of
    /// UTC. `display`: partial `config::Display` JSON overriding settings for
    /// this view only (e.g. `{"time":"absolute"}`); nothing stored.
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
            let opened = |i: &Option<subbit_index_dto_http::Item>| {
                i.as_ref().is_some_and(|i| {
                    matches!(i.stage, subbit_index_dto_http::Stagish::Opened { .. })
                })
            };
            detail.stamp_setup = self
                .keyring
                .signing_key_for_iou(c.constants.iou_key())
                .is_some()
                && c.ordered_lines()
                    .first()
                    .is_some_and(|l| opened(&l.current) && opened(&l.finalized));
        }
        Ok(detail)
    }

    /// For a channel on `iou_key`/`tag` whose IOU signing key is held here.
    pub fn stamp_setup(
        &self,
        iou_key: &VerifyingKey,
        tag: Tag,
    ) -> Result<subbit_stamp::StampSetup, Error> {
        let key = self
            .keyring
            .signing_key_for_iou(iou_key)
            .ok_or_else(|| Error::Key(format!("no signing key held for IOU key {iou_key}")))?;
        Ok(subbit_stamp::StampSetup::new(key.to_bytes(), tag))
    }

    /// `stamp_setup` from a keytag: the IOU key's 64 hex chars, then the tag's hex.
    pub fn stamp_setup_for_keytag(&self, keytag: &str) -> Result<subbit_stamp::StampSetup, Error> {
        let bad = |why: String| Error::Key(format!("keytag {keytag:?}: {why}"));
        let (key, tag) = keytag
            .split_at_checked(64)
            .ok_or_else(|| bad("shorter than an IOU key".into()))?;
        let key: VerifyingKey = key.parse().map_err(|e| bad(format!("{e}")))?;
        let tag = Tag::from(hex::decode(tag).map_err(|e| bad(e.to_string()))?);
        self.stamp_setup(&key, tag)
    }

    /// Usually one; a keytag can recur under another consumer, provider or close period.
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

    /// `overrides`: partial `config::Display` JSON; nothing stored.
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

    /// Unix ms, using the network's own slot length and time origin.
    fn slot_clock(&self) -> Result<impl Fn(u64) -> u64, Error> {
        let params = self.config.network_parameters()?.protocol_parameters;
        Ok(move |slot: u64| u64::from(params.slot_to_posix(slot.into())))
    }

    // --- Floe + index snapshots ----------------------------------------

    /// The live txos at every whitelisted validator, loaded into the queue, and the known
    /// providers' reference scripts. Returns the live count. Lineage is `refresh_lineage`.
    pub async fn refresh(
        &mut self,
        backend: &mut impl floe_client::Backend,
    ) -> Result<usize, Error> {
        let mut validators = self.whitelist.hashes().clone();
        if validators.is_empty() {
            validators.insert(subbit_tx::VALIDATOR.hash);
        }
        let floe = |e: floe_client::Error| Error::Floe(e.to_string());
        let live = crate::discover_live(backend, &validators)
            .await
            .map_err(floe)?;
        self.references = crate::read_unspent(backend, self.reference_keys())
            .await
            .map_err(floe)?;
        let n = live.len();
        let network = self.config.network.clone();
        self.queue_refresh_txos(&network, live.clone());
        self.live = Some(live);
        Ok(n)
    }

    /// Where each known provider says its reference script is (`Terms::reference_script`).
    fn reference_keys(&self) -> Vec<floe_dto_http::query::TxoRef> {
        self.providers
            .iter()
            .filter_map(|(_, e)| e.terms.as_ref()?.reference_script)
            .filter_map(|r| {
                Some(floe_dto_http::query::TxoRef {
                    hash: r.tx_hash.to_bytes(),
                    index: u16::try_from(r.index).ok()?,
                })
            })
            .collect()
    }

    /// Copies out what the fetch needs so the `Ctx` isn't borrowed while it
    /// runs. Always hand the job back to `refresh_finish`, even on failure.
    /// `live` also refetches the live set. One at a time.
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
            reference_keys: self.reference_keys(),
            lineage,
            live: None,
            references: Vec::new(),
            error: None,
        })
    }

    /// Live set (if fetched) into the queue, follower replaced, a failed run's
    /// progress kept. Returns the live txo count (`0` lineage-only). A job
    /// begun before a source change is dropped (`Error::RefreshStale`).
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
            self.references = job.references;
        }
        self.follower = job.lineage.into_follower();
        match job.error {
            Some(e) => Err(e),
            None => Ok(n),
        }
    }

    /// Floe's live set (queue), then lineage from `lineage_source`. Returns the
    /// live txo count; the live half applies even if lineage fails. See the
    /// `refresh` module doc for the two lineage modes.
    pub async fn refresh_all<B: floe_client::Backend>(
        &mut self,
        backend: &mut B,
        fork: Option<subbit_index::ingest::Fork<B>>,
    ) -> Result<usize, Error> {
        let mut job = self.refresh_begin(true)?;
        job.run(backend, fork).await;
        self.refresh_finish(job)
    }

    /// Lineage only.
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

    /// For `sync_state_import` across reloads. Empty before anything has synced.
    pub fn sync_state_export(&self) -> Vec<u8> {
        crate::refresh::export_state(
            self.lineage_source() == LineageSource::Index,
            self.sync_key(),
            &self.follower,
            &self.local,
        )
    }

    /// Call before the first refresh; replaces whatever was synced. Returns
    /// whether the bytes were used (another source/URL/network, undecodable
    /// or stale: ignored, next refresh starts from scratch).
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

    /// For a `crate::Syncer` (e.g. in a Web Worker). Cheap; a host sends it
    /// with every refresh and the service drops its state when the key changes.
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

    /// View changes into the follower, live set into the queue; short and
    /// synchronous. `false` (no change) for a batch synced for another key
    /// (in flight from before a settings change).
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

    /// Clears in-flight txs whose channel txo the index now knows: if the
    /// submit that sent one never finished (page closed), nothing else would.
    /// Not during a submit. Returns how many were cleared.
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
        let steps: Vec<_> = ids
            .iter()
            .map(|id| {
                let batch = self.lifecycle.queue().in_flight_batch(id);
                batch.map(|b| crate::tx::steps_of(b, self.lifecycle.queue()))
            })
            .collect();
        for (id, steps) in ids.iter().zip(steps) {
            if let Some(e) = self.lifecycle.finalize_seen(*id) {
                e.emit();
                self.record_history([crate::TxRecord::new(
                    *id,
                    steps.unwrap_or_default(),
                    crate::Outcome::Final,
                )]);
            }
        }
        ids.len()
    }

    /// Without waiting (e.g. an end with no channel txo after it is never seen).
    pub fn queue_forget_in_flight(&mut self, id: Hash<32>) -> Result<bool, Error> {
        self.editable()?;
        let event = self.lifecycle.finalize_seen(id);
        if let Some(e) = &event {
            e.emit();
        }
        Ok(event.is_some())
    }

    /// Returns a working copy (not the synced view) for `sync_and_submit`, so
    /// this `Ctx` isn't borrowed across it; queue edits are refused
    /// (`Error::SubmitBusy`) until `submit_finish`. One at a time.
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
            history: self.history.clone(),
            live: self.live.clone(),
            references: self.references.clone(),
            follower: subbit_index_client::Follower::new(),
            local: crate::refresh::LocalIndex::default(),
            sync_epoch: self.sync_epoch,
            refreshing: false,
            submitting: false,
            landed: Vec::new(),
        })
    }

    /// The working copy's queue and live set replace this one's, success or not.
    pub fn submit_finish(&mut self, work: Ctx) {
        self.submitting = false;
        self.lifecycle = work.lifecycle;
        self.history = work.history;
        self.live = work.live;
        self.landed.extend(work.landed);
    }

    /// `Err(SubmitBusy)` while a submit holds a copy of the queue.
    pub fn editable(&self) -> Result<(), Error> {
        if self.submitting {
            Err(Error::SubmitBusy)
        } else {
            Ok(())
        }
    }

    /// See `Keyring::warm`.
    pub fn warm_keys(&self, max: usize) -> bool {
        self.keyring.warm(max)
    }

    /// A sync or merge has landed.
    pub fn sync_has_view(&self) -> bool {
        self.follower.ledger_tip().is_some()
    }

    /// The index URL, or the Floe URL and network.
    fn sync_key(&self) -> String {
        let source = match self.lineage_source() {
            LineageSource::Index => self.config.index_url.trim().to_string(),
            LineageSource::Floe => {
                format!("{} {}", self.config.floe_url.trim(), self.config.network)
            }
        };
        match &self.config.devnet {
            Some(profile) if self.config.network == crate::config::DEVNET_NETWORK => {
                format!("{source} {}", profile.scope)
            }
            _ => source,
        }
    }

    /// Nothing filtered: the view groups by `Constants` and flags ours via
    /// `Brief`. Reads the follower in place, cloning nothing.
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

    /// Per `config::Display::state`.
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

    /// From the last snapshot: a known provider's published one first, else our own.
    pub fn resolve_reference(&mut self) -> Result<crate::ReferenceSource, Error> {
        let live: Vec<Utxo> = self.live.clone().ok_or(Error::NotFetched)?;
        let published: Vec<Utxo> = self.references.iter().chain(&live).cloned().collect();
        let candidates: Vec<(String, subbit_l2_dto::Terms)> = self
            .providers
            .iter()
            .filter_map(|(l, e)| Some((l.clone(), e.terms.clone()?)))
            .collect();
        for (label, terms) in candidates {
            if self
                .queue_set_reference_utxo_from_terms(&terms, &published)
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

    /// What a host GETs for `providers_ingest`.
    pub fn providers_terms_url(base_url: &str) -> String {
        format!(
            "{}{}",
            base_url.trim_end_matches('/'),
            subbit_l2_dto::WELL_KNOWN_PATH
        )
    }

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

    /// The consumer under `label`, else the embedded wallet's key.
    pub fn resolve_consumer(&self, label: Option<&str>) -> Result<Hash28, Error> {
        match label {
            Some(l) => self.consumer_by_label(l),
            None => self.wallet_vkh().ok_or_else(|| {
                Error::Queue("no consumer given and no embedded wallet key".to_string())
            }),
        }
    }

    pub fn new_tag(entropy: [u8; 8]) -> Tag {
        Tag::from(entropy.to_vec())
    }

    /// Asset, provider key and close period come from the provider's `Terms`.
    /// Returns the new channel's keytag.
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

    /// The channel's keytag, or the raw reference if the channel is gone.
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

    /// `channel` is an `ActionRow::channel`.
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

    fn action_rows(&self, lifecycle: &Lifecycle) -> Vec<ActionRow> {
        use subbit_tx::queue::Ref;
        let channels = lifecycle.queue().channels();
        lifecycle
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

    fn queue_section(&self, lifecycle: &Lifecycle) -> crate::QueueSection {
        let open_rows = lifecycle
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
        crate::QueueSection {
            open_rows,
            actions: self.action_rows(lifecycle),
            ready: lifecycle.queue().has_staged(),
        }
    }

    // --- Tx tab -----------------------------------------------------------

    /// Queue, in flight, history. `tz_offset_min`: viewer's minutes east of UTC.
    pub fn tx_view(&self, tz_offset_min: i32) -> crate::TxView {
        self.tx_view_of(&self.lifecycle, &[], tz_offset_min)
    }

    /// For a `lifecycle` lent out of `self` (a running submit): `recent` are the records it has
    /// made since (oldest first), not yet in `history`.
    pub(crate) fn tx_view_of(
        &self,
        lifecycle: &Lifecycle,
        recent: &[crate::TxRecord],
        tz_offset_min: i32,
    ) -> crate::TxView {
        let history = recent
            .iter()
            .rev()
            .chain(&self.history)
            .take(crate::HISTORY_CAP);
        self.tx_rows(lifecycle, tz_offset_min).view(
            self.queue_section(lifecycle),
            lifecycle.queue(),
            &lifecycle.txs(),
            history,
        )
    }

    fn tx_rows(&self, lifecycle: &Lifecycle, tz_offset_min: i32) -> crate::tx::Rows<'_> {
        crate::tx::Rows {
            assets: &self.assets,
            display: &self.config.display,
            network: &self.config.network,
            finality_depth: self.config.finality_depth,
            tip: lifecycle
                .tip()
                .max(self.follower.ledger_tip().map_or(0, |t| t.height)),
            tz_offset_min,
        }
    }

    /// An in-flight or history tx by id.
    pub fn tx_detail(&self, id: &str, tz_offset_min: i32) -> Result<crate::TxRow, Error> {
        let rows = self.tx_rows(&self.lifecycle, tz_offset_min);
        let queue = self.lifecycle.queue();
        if let Some(tx) = self.lifecycle.txs().iter().find(|t| t.id.to_string() == id) {
            return Ok(rows.in_flight(tx, &crate::tx::steps_of(&tx.batch, queue)));
        }
        self.history
            .iter()
            .find(|r| r.id.to_string() == id)
            .map(|r| rows.record(r))
            .ok_or_else(|| Error::UnknownTx(id.to_string()))
    }

    /// Staged plus in flight: the Tx tab's count, without building rows.
    pub fn tx_count(&self) -> usize {
        let queue = self.lifecycle.queue();
        queue.opens().len() + queue.wants().len() + queue.in_flight_ids().count()
    }

    pub fn channel_txs(&self, keytag: &str, tz_offset_min: i32) -> crate::ChannelTxs {
        crate::ChannelTxs {
            queued: self
                .in_flight_by_keytag()
                .get(keytag)
                .is_some_and(|f| f.queued),
            txs: self.channel_tx_rows(keytag, tz_offset_min),
        }
    }

    fn channel_tx_rows(&self, keytag: &str, tz_offset_min: i32) -> Vec<crate::TxRow> {
        let rows = self.tx_rows(&self.lifecycle, tz_offset_min);
        let queue = self.lifecycle.queue();
        let flying = self.lifecycle.txs().into_iter().filter_map(|tx| {
            let steps = crate::tx::steps_of(&tx.batch, queue);
            steps
                .iter()
                .any(|s| s.keytag == keytag)
                .then(|| rows.in_flight(&tx, &steps))
        });
        let done = self
            .history
            .iter()
            .filter(|r| r.steps.iter().any(|s| s.keytag == keytag))
            .map(|r| rows.record(r));
        flying.chain(done).collect()
    }

    /// Oldest first; the newest end up first, `HISTORY_CAP` kept.
    pub(crate) fn record_history(&mut self, records: impl IntoIterator<Item = crate::TxRecord>) {
        for r in records {
            self.history.push_front(r);
        }
        self.history.truncate(crate::HISTORY_CAP);
    }

    // --- Embedded wallet --------------------------------------------------
    //
    // No `Embedded` here: it needs a live Floe connection; the skins build it
    // from `wallet_signing_key`/`wallet_delegation`.

    pub fn wallet_view(&self) -> WalletView {
        crate::settings::wallet::view(&self.wallet)
    }

    /// The caller must offer it for backup now; `wallet_reveal` can show it again.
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

    /// See `subbit_wallet::Store::scrub` for what this does and doesn't guarantee.
    pub fn wallet_scrub(&mut self) {
        crate::settings::wallet::scrub(&mut self.wallet);
    }

    /// For backup; `None` if no key is configured.
    pub fn wallet_reveal(&self) -> Option<cardano_sdk::LeakableSigningKey> {
        crate::settings::wallet::reveal(&self.wallet)
    }

    /// `None` if no key is configured.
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

    /// At the wallet's own address (where `upload_reference_script` puts it by default).
    fn own_utxos(with_script: bool) -> BTreeMap<Input, Output> {
        let address: cardano_sdk::Address<cardano_sdk::address::kind::Any> =
            cardano_sdk::Address::new(
                cardano_sdk::NetworkId::from(cardano_sdk::PublicNetwork::Preprod),
                cardano_sdk::Credential::from_key(Hash::<28>::from([3u8; 28])),
            )
            .into();
        let mut utxos = BTreeMap::new();
        // Must never be mistaken for the script.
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
        let view = ctx.tx_view(0).queue;
        assert_eq!(view.open_rows.len(), 1);
        assert_eq!(view.open_rows[0].keytag, keytag);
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
        let row = &ctx.tx_view(0).queue.open_rows[0];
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
        assert_eq!(ctx.tx_view(0).queue.open_rows[0].tag_text, "my-service");

        ctx.channel_set_tag_unicode(&keytag, false);
        assert_eq!(
            ctx.tx_view(0).queue.open_rows[0].tag_text,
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
        // Hex under a hex default: nothing to record.
        let a = open(&mut ctx, "aa", false);
        assert_eq!(ctx.channel_meta(&a).meta.tag_as_text, None);
        let b = open(&mut ctx, "bb", true);
        assert_eq!(ctx.channel_meta(&b).meta.tag_as_text, Some(true));
        assert!(ctx.tag_overridden(&b) && !ctx.tag_overridden(&a));

        // The global default moves every channel without its own choice.
        ctx.config_set_tags_as_text(true);
        assert!(ctx.tag_as_text(&a) && ctx.tag_as_text(&b));
        assert!(!ctx.tag_overridden(&a) && !ctx.tag_overridden(&b));
        let texts = |ctx: &Ctx| {
            let mut v: Vec<String> = ctx
                .tx_view(0)
                .queue
                .open_rows
                .into_iter()
                .map(|r| r.tag_text)
                .collect();
            v.sort();
            v
        };
        assert_eq!(texts(&ctx), vec!["aa", "bb"]);

        // Flipping away from the default records an override ...
        ctx.channel_set_tag_unicode(&a, false);
        assert_eq!(ctx.channel_meta(&a).meta.tag_as_text, Some(false));
        assert!(ctx.tag_overridden(&a));
        assert_eq!(texts(&ctx), vec![hex::encode("aa"), "bb".into()]);
        // ... and flipping back clears it.
        ctx.channel_set_tag_unicode(&a, true);
        assert_eq!(ctx.channel_meta(&a).meta.tag_as_text, None);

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
        // A pre-global-default store: `is_tag_unicode: true`, no `display`.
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
    fn devnet_profile_survives_save_and_refresh() {
        use crate::config::{DEVNET_NETWORK, Devnet};

        let mut ctx = Ctx::default();
        assert!(
            ctx.config_set_floe("http://floe".into(), DEVNET_NETWORK.into())
                .is_err()
        );
        let parameters = subbit_tx::NetworkParameters {
            network_id: NetworkId::TESTNET,
            protocol_parameters: cardano_sdk::ProtocolParameters::default()
                .with_start_time(1796752227043u64.into())
                .with_first_shelley_slot(0.into())
                .with_slot_length_ms(100u64.into()),
            forecast_horizon: subbit_core::Duration::from_secs(6),
        };
        ctx.config_set_devnet(
            "http://floe".into(),
            "http://index".into(),
            Devnet {
                scope: "first-run".into(),
                parameters,
            },
        );
        let mut ctx: Ctx = serde_json::from_slice(&serde_json::to_vec(&ctx).unwrap()).unwrap();
        assert_eq!(ctx.sync_key(), "http://index first-run");
        assert_eq!(ctx.config().l2_network(), subbit_l2_dto::Network::Devnet);
        assert_eq!(ctx.config().network_id().unwrap(), NetworkId::TESTNET);
        assert_eq!(ctx.slot_clock().unwrap()(2), 1796752227243);
        ctx.queue_refresh_txos(DEVNET_NETWORK, []);
        let params = &ctx
            .lifecycle
            .queue()
            .settings()
            .network_parameters()
            .protocol_parameters;
        assert_eq!(u64::from(params.slot_length_ms()), 100);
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

    /// A pre-lifecycle store (bare `Queue` under `queue`) loads, wants and all.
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
        let address: Address<kind::Any> = subbit_tx::validator::address(
            NetworkId::from(cardano_sdk::PublicNetwork::Preprod),
            None,
        )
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
            catalog: subbit_l2_dto::Catalog {
                resources: BTreeMap::new(),
            },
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
